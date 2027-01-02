//! What seal does to each S3 operation. `s3s` checks signatures and parses requests, `s3s_aws` makes the
//! store's; README.md lists the operations. Those not here are refused.

use std::io;
use std::ops;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt, future, stream};
use s3s::dto::*;
use s3s::{S3, S3Error, S3ErrorCode, S3Request, S3Response, S3Result, s3_error};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::io::StreamReader;

use crate::object::{self, BLOCK, Keys, MAX_PART, Opener, STORED_BLOCK, Sealer, UploadId};

pub struct Proxy {
    pub keys: Arc<Keys>,
    pub store: s3s_aws::Proxy,
}

type Reply<T> = S3Result<S3Response<T>>;

#[async_trait::async_trait]
impl S3 for Proxy {
    async fn put_object(&self, mut req: S3Request<PutObjectInput>) -> Reply<PutObjectOutput> {
        let size = size(req.input.content_length)?;
        let name = req.input.key.clone();
        let sealer = Sealer::for_put(&self.keys, &name, size).map_err(invalid)?;
        req.input.content_length = Some(stored_size(size)?);
        upload(sealer, size, req.input.body.take(), async |sealed| {
            req.input.body = Some(sealed);
            self.store.put_object(req).await
        })
        .await
    }

    async fn upload_part(&self, mut req: S3Request<UploadPartInput>) -> Reply<UploadPartOutput> {
        let size = size(req.input.content_length)?;
        let name = req.input.key.clone();
        let id = upload_id(&req.input.upload_id)?;
        let part = u16::try_from(req.input.part_number).map_err(invalid)?;
        let sealer = Sealer::for_part(&self.keys, &name, &id, part, size).map_err(invalid)?;
        req.input.content_length = Some(stored_size(size)?);
        req.input.upload_id = id.store_id().to_owned();
        upload(sealer, size, req.input.body.take(), async |sealed| {
            req.input.body = Some(sealed);
            self.store.upload_part(req).await
        })
        .await
    }

    async fn get_object(&self, mut req: S3Request<GetObjectInput>) -> Reply<GetObjectOutput> {
        let (bucket, name) = (req.input.bucket.clone(), req.input.key.clone());
        let range = req.input.range.take();

        // The first block is always needed. For a range, a second request gets the others. One request
        // could do for a range that starts in the first block, and save a round trip, but that isn't
        // worth another case here.
        if range.is_some() {
            req.input.range = Some(Range::Int { first: 0, last: Some(STORED_BLOCK - 1) });
        }
        let mut answer = self.store.get_object(req).await?;
        let output = &mut answer.output;
        let stored = match &output.content_range {
            Some(range) => range.rsplit_once('/').and_then(|(_, size)| size.parse().ok()),
            None => output.content_length.and_then(|size| size.try_into().ok()),
        };
        let stored: u64 = stored.ok_or_else(|| unavailable("the store sent no size"))?;
        let mut body = reader(output.body.take());
        let first = read(&mut body, stored.min(STORED_BLOCK)).await.map_err(unavailable)?;
        let (opener, first) = Opener::first(&self.keys, &name, stored, &first).map_err(corrupt)?;

        let size = opener.size();
        let wanted = range.map_or(Ok(0..size), |range| wanted(range, size))?;
        output.content_length = Some(length(wanted.end - wanted.start)?);
        output.content_range =
            range.map(|_| format!("bytes {}-{}/{size}", wanted.start, wanted.end - 1));

        let next = (wanted.start / BLOCK).max(1);
        if range.is_some() && next * BLOCK < wanted.end {
            let last = wanted.end.div_ceil(BLOCK).saturating_mul(STORED_BLOCK).min(stored) - 1;
            let input = GetObjectInput {
                bucket,
                key: name,
                // Of the same version.
                if_match: Some(ETagCondition::ETag(
                    output.e_tag.clone().ok_or_else(|| unavailable("the store sent no ETag"))?,
                )),
                range: Some(Range::Int { first: next * STORED_BLOCK, last: Some(last) }),
                ..Default::default()
            };
            let rest = self.store.get_object(request(input)).await.map_err(unavailable)?;
            body = reader(rest.output.body);
        }

        // The wanted part of a block.
        let clip = move |block: Vec<u8>, index: u64| {
            let start = index * BLOCK;
            let within = |at: u64| at.saturating_sub(start).min(block.len() as u64) as usize;
            let part = within(wanted.start)..within(wanted.end);
            Bytes::from(block).slice(part)
        };
        let first = clip(first, 0);
        let keys = self.keys.clone();
        // Each block is read when the client wants it. A task that reads ahead could be faster, but
        // would have to notice when the client leaves.
        let rest = stream::try_unfold((body, next), move |(mut body, index)| {
            let (keys, opener) = (keys.clone(), opener.clone());
            async move {
                if index * BLOCK >= wanted.end {
                    return Ok(None);
                }
                let stored_block = (stored - index * STORED_BLOCK).min(STORED_BLOCK);
                let block = read(&mut body, stored_block).await?;
                let block = opener.open(&keys, index, &block).map_err(io::Error::other)?;
                Ok(Some((clip(block, index), (body, index + 1))))
            }
        });
        let rest = rest.inspect_err(|e| eprintln!("GET: {e}"));
        let blocks = stream::once(future::ready(Ok::<_, io::Error>(first))).chain(rest);
        output.body = Some(StreamingBlob::wrap(blocks));
        Ok(answer)
    }

    async fn head_object(&self, mut req: S3Request<HeadObjectInput>) -> Reply<HeadObjectOutput> {
        let range = req.input.range.take();
        let mut answer = self.store.head_object(req).await?;
        let output = &mut answer.output;
        plain_size(&mut output.content_length)?;
        if let (Some(range), Some(size)) = (range, output.content_length) {
            let wanted = wanted(range, size as u64)?;
            output.content_length = Some(length(wanted.end - wanted.start)?);
            output.content_range =
                Some(format!("bytes {}-{}/{size}", wanted.start, wanted.end - 1));
        }
        Ok(answer)
    }

    async fn list_objects_v2(
        &self,
        req: S3Request<ListObjectsV2Input>,
    ) -> Reply<ListObjectsV2Output> {
        let mut answer = self.store.list_objects_v2(req).await?;
        for object in answer.output.contents.iter_mut().flatten() {
            plain_size(&mut object.size)?;
        }
        Ok(answer)
    }

    async fn create_multipart_upload(
        &self,
        req: S3Request<CreateMultipartUploadInput>,
    ) -> Reply<CreateMultipartUploadOutput> {
        let mut answer = self.store.create_multipart_upload(req).await?;
        let id = answer.output.upload_id.take();
        let id = id.ok_or_else(|| unavailable("the store sent no upload ID"))?;
        answer.output.upload_id = Some(UploadId::new(&id).to_string());
        Ok(answer)
    }

    async fn list_parts(&self, mut req: S3Request<ListPartsInput>) -> Reply<ListPartsOutput> {
        let id = req.input.upload_id.clone();
        req.input.upload_id = upload_id(&id)?.store_id().to_owned();
        let mut answer = self.store.list_parts(req).await?;
        answer.output.upload_id = Some(id);
        for part in answer.output.parts.iter_mut().flatten() {
            plain_size(&mut part.size)?;
            // Without the store's checksums, which are of the ciphertext.
            *part = Part {
                e_tag: part.e_tag.take(),
                last_modified: part.last_modified.take(),
                part_number: part.part_number,
                size: part.size,
                ..Default::default()
            };
        }
        Ok(answer)
    }

    /// Checks the parts, as a wrong one would leave an object that can't be read.
    async fn complete_multipart_upload(
        &self,
        mut req: S3Request<CompleteMultipartUploadInput>,
    ) -> Reply<CompleteMultipartUploadOutput> {
        let input = &mut req.input;
        input.upload_id = upload_id(&input.upload_id)?.store_id().to_owned();
        let chosen = input.multipart_upload.as_mut().and_then(|upload| upload.parts.as_mut());
        let chosen = chosen.filter(|parts| !parts.is_empty());
        let chosen = chosen.ok_or_else(|| s3_error!(MalformedXML))?;
        for part in chosen.iter_mut() {
            // Without the client's checksums, which are of the plaintext.
            *part = CompletedPart {
                e_tag: part.e_tag.take(),
                part_number: part.part_number,
                ..Default::default()
            };
        }
        if !chosen.iter().zip(1..).all(|(part, i)| part.part_number == Some(i)) {
            let why = "parts must be numbered from 1, in order and without gaps";
            return Err(s3_error!(InvalidPartOrder, "{why}"));
        }

        let mut uploaded = Vec::new();
        let mut list = ListPartsInput {
            bucket: input.bucket.clone(),
            key: input.key.clone(),
            upload_id: input.upload_id.clone(),
            ..Default::default()
        };
        loop {
            let page = match self.store.list_parts(request(list.clone())).await {
                Ok(page) => page.output,
                Err(e) if *e.code() == S3ErrorCode::NoSuchUpload => break,
                Err(e) => return Err(e),
            };
            let before = uploaded.len();
            uploaded.extend(page.parts.into_iter().flatten());
            if page.is_truncated != Some(true) {
                break;
            }
            let next = page.next_part_number_marker;
            let is_further = uploaded.len() > before && next > list.part_number_marker;
            if !is_further || uploaded.len() >= MAX_PART.into() {
                return Err(unavailable("the store's list of parts doesn't end"));
            }
            list.part_number_marker = next;
        }

        // If the store doesn't list them all, it can't complete the upload, unless it already has: S3
        // answers a repeated request like the first. Either way, the answer is the store's.
        let listed = |part: &CompletedPart| {
            uploaded.iter().find(|p| p.part_number == part.part_number && p.e_tag == part.e_tag)
        };
        if let Some(parts) = chosen.iter().map(listed).collect::<Option<Vec<_>>>() {
            let mut sizes = Vec::new();
            for part in parts {
                let mut size = part.size;
                plain_size(&mut size)?;
                sizes.push(size.ok_or_else(|| unavailable("a part without a size"))? as u64);
            }
            object::check_parts(&sizes).map_err(invalid)?;
        }
        let mut answer = self.store.complete_multipart_upload(req).await?;
        let output = answer.output;
        // Without the store's checksums, which are of the ciphertext.
        answer.output = CompleteMultipartUploadOutput {
            bucket: output.bucket,
            bucket_key_enabled: output.bucket_key_enabled,
            e_tag: output.e_tag,
            expiration: output.expiration,
            key: output.key,
            location: output.location,
            request_charged: output.request_charged,
            ssekms_key_id: output.ssekms_key_id,
            server_side_encryption: output.server_side_encryption,
            version_id: output.version_id,
            ..Default::default()
        };
        Ok(answer)
    }

    async fn abort_multipart_upload(
        &self,
        mut req: S3Request<AbortMultipartUploadInput>,
    ) -> Reply<AbortMultipartUploadOutput> {
        req.input.upload_id = upload_id(&req.input.upload_id)?.store_id().to_owned();
        self.store.abort_multipart_upload(req).await
    }

    async fn delete_object(&self, req: S3Request<DeleteObjectInput>) -> Reply<DeleteObjectOutput> {
        self.store.delete_object(req).await
    }

    async fn create_bucket(&self, req: S3Request<CreateBucketInput>) -> Reply<CreateBucketOutput> {
        self.store.create_bucket(req).await
    }

    async fn delete_bucket(&self, req: S3Request<DeleteBucketInput>) -> Reply<DeleteBucketOutput> {
        self.store.delete_bucket(req).await
    }

    async fn head_bucket(&self, req: S3Request<HeadBucketInput>) -> Reply<HeadBucketOutput> {
        self.store.head_bucket(req).await
    }
}

/// Seals a client's body while `send` sends it to the store. If the store answers early, as it may with a
/// 412, the rest isn't needed. If the body is bad, the store never gets the last block, so it keeps nothing.
///
/// Not a stream that seals as it's read: hyper would write block after block without looking for an
/// answer, and if the store has answered and closed the connection, the next write fails and the answer is
/// lost. That can happen here too, but less often.
async fn upload<T>(
    mut sealer: Sealer<'_>,
    size: u64,
    body: Option<StreamingBlob>,
    send: impl AsyncFnOnce(StreamingBlob) -> Reply<T>,
) -> Reply<T> {
    let (blocks, sealed) = mpsc::channel(1);
    let seal = async move {
        let mut body = reader(body);
        let mut left = size;
        loop {
            let plain = read(&mut body, left.min(BLOCK)).await?;
            left -= plain.len() as u64;
            let block = sealer.seal(&plain).map_err(io::Error::other)?;
            // The body's signed hash is checked at its end, so before the last block.
            if left == 0 && body.read(&mut [0]).await? != 0 {
                return Err(io::Error::other("body longer than its Content-Length"));
            }
            // Fails if the store's request has.
            if blocks.send(Ok::<Bytes, io::Error>(block.into())).await.is_err() || left == 0 {
                return Ok(());
            }
        }
    };
    let sealed = StreamingBlob::wrap(ReceiverStream::new(sealed));
    tokio::select! {
        answer = send(sealed) => answer,
        Err(error) = seal => Err(invalid(error)),
    }
}

/// The plaintext that `range` asks for, of an object of `size` bytes. Never empty.
fn wanted(range: Range, size: u64) -> S3Result<ops::Range<u64>> {
    let wanted = range.check(size)?;
    // `check` takes the last bytes of an empty object for a valid range.
    if wanted.is_empty() { Err(s3_error!(InvalidRange)) } else { Ok(wanted) }
}

fn reader(body: Option<StreamingBlob>) -> impl AsyncRead + Unpin + Send + Sync {
    let body = body.unwrap_or_else(|| StreamingBlob::from_bytes(Bytes::new()));
    StreamReader::new(body.map_err(io::Error::other))
}

async fn read(body: &mut (impl AsyncRead + Unpin), length: u64) -> io::Result<Vec<u8>> {
    let mut block = vec![0; usize::try_from(length).map_err(io::Error::other)?];
    body.read_exact(&mut block).await?;
    Ok(block)
}

/// A request of seal's own.
fn request<T>(input: T) -> S3Request<T> {
    S3Request {
        input,
        method: Default::default(),
        uri: Default::default(),
        headers: Default::default(),
        extensions: Default::default(),
        credentials: None,
        region: None,
        service: None,
        trailing_headers: None,
    }
}

fn upload_id(id: &str) -> S3Result<UploadId> {
    id.parse().map_err(|e: object::Error| s3_error!(e, NoSuchUpload))
}

fn size(content_length: Option<i64>) -> S3Result<u64> {
    let size = content_length.ok_or_else(|| s3_error!(MissingContentLength))?;
    size.try_into().map_err(invalid)
}

fn length(size: u64) -> S3Result<i64> {
    size.try_into().map_err(invalid)
}

fn stored_size(plain: u64) -> S3Result<i64> {
    length(object::stored_size(plain).map_err(invalid)?)
}

fn plain_size(size: &mut Option<i64>) -> S3Result<()> {
    if let Some(size) = size {
        let stored = u64::try_from(*size).map_err(unavailable)?;
        *size = length(object::plain_size(stored).map_err(corrupt)?)?;
    }
    Ok(())
}

/// The request is wrong.
fn invalid(error: impl ToString) -> S3Error {
    s3_error!(InvalidRequest, "{}", error.to_string())
}

/// The store's data isn't what seal wrote.
fn corrupt(error: object::Error) -> S3Error {
    eprintln!("the store's data: {error}");
    s3_error!(InternalError, "{error}")
}

/// The store gave no usable answer.
fn unavailable(error: impl ToString) -> S3Error {
    s3_error!(ServiceUnavailable, "{}", error.to_string())
}

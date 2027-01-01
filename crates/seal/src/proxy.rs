//! What seal does for each S3 operation. README.md lists them.

use std::io;
use std::ops;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt, future, stream};
use http_body_util::{BodyDataStream, BodyExt, StreamBody};
use hyper::body::{Body as HttpBody, Frame};
use hyper::header::{CONTENT_LENGTH, CONTENT_RANGE, ETAG, HeaderValue, IF_MATCH, RANGE};
use hyper::{HeaderMap, Method, Response, StatusCode};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::io::StreamReader;

use crate::error::{Error, corrupt, invalid, unavailable};
use crate::object::{self, BLOCK, Keys, MAX_PART, Opener, STORED_BLOCK, Sealer, UploadId};
use crate::request::{Operation, Range, Target};
use crate::store::{Body, Exchange, full, read_whole, whole};
use crate::xml;

pub struct Proxy {
    pub keys: Arc<Keys>,
}

/// A client's request, checked.
pub struct Request {
    pub operation: Operation,
    pub target: Target,
    /// Those to pass on.
    pub headers: HeaderMap,
    pub range: Option<Range>,
    pub size: Option<u64>,
    /// Ends in an error if it isn't what was signed.
    pub body: Body,
}

type Answer = Result<Response<Body>, Error>;

impl Proxy {
    pub async fn answer(&self, request: Request, store: &Exchange<'_>) -> Answer {
        use Operation::*;
        match request.operation {
            PutObject => self.put_object(request, store).await,
            UploadPart => self.upload_part(request, store).await,
            GetObject => self.get_object(request, store).await,
            HeadObject => head_object(request, store).await,
            ListObjectsV2 => list_objects(request, store).await,
            CreateMultipartUpload => create_multipart_upload(request, store).await,
            ListParts => list_parts(request, store).await,
            CompleteMultipartUpload => complete_multipart_upload(request, store).await,
            AbortMultipartUpload => {
                let Request { mut target, headers, .. } = request;
                target.set("uploadId", upload_id(&target)?.store_id());
                pass(Method::DELETE, &target, headers, full(""), store).await
            }
            DeleteObject | DeleteBucket => {
                pass(Method::DELETE, &request.target, request.headers, full(""), store).await
            }
            HeadBucket => {
                pass(Method::HEAD, &request.target, request.headers, full(""), store).await
            }
            CreateBucket => {
                let body = read_whole(request.body).await.map_err(invalid)?;
                pass(Method::PUT, &request.target, request.headers, full(body), store).await
            }
        }
    }

    async fn put_object(&self, request: Request, store: &Exchange<'_>) -> Answer {
        let Request { target, headers, body, .. } = request;
        let size = size(request.size)?;
        let sealer = Sealer::for_put(&self.keys, &target.name, size).map_err(invalid)?;
        upload(sealer, size, body, &target, headers, store).await
    }

    async fn upload_part(&self, request: Request, store: &Exchange<'_>) -> Answer {
        let Request { mut target, headers, body, .. } = request;
        let size = size(request.size)?;
        let name = target.name.clone();
        let id = upload_id(&target)?;
        let part = target.get("partNumber").and_then(|part| part.parse().ok());
        let part = part.ok_or_else(|| invalid("no partNumber, or not a number"))?;
        let sealer = Sealer::for_part(&self.keys, &name, &id, part, size).map_err(invalid)?;
        target.set("uploadId", id.store_id());
        upload(sealer, size, body, &target, headers, store).await
    }

    async fn get_object(&self, request: Request, store: &Exchange<'_>) -> Answer {
        let Request { target, mut headers, range, .. } = request;

        // The first block is always needed. For a range, a second request gets the others. One request
        // could do for a range that starts in the first block, and save a round trip, but that isn't
        // worth another case here.
        if range.is_some() {
            headers.insert(RANGE, bytes(0..STORED_BLOCK));
        }
        let answer = store.send(Method::GET, &target, headers, full("")).await?;
        if !answer.status().is_success() {
            return Ok(whole(false, answer).await?.map(full));
        }
        let (mut head, body) = answer.into_parts();
        let stored = stored(&head.headers)?;
        let mut body = reader(body.map_err(io::Error::other));
        let first = read(&mut body, stored.min(STORED_BLOCK)).await.map_err(unavailable)?;
        let (opener, first) =
            Opener::first(&self.keys, &target.name, stored, &first).map_err(corrupt)?;

        let size = opener.size();
        let wanted = range.map_or(Ok(0..size), |range| range.of(size))?;
        head.status = describe(&mut head.headers, range.map(|_| &wanted), size);

        let next = (wanted.start / BLOCK).max(1);
        if range.is_some() && next * BLOCK < wanted.end {
            let last = wanted.end.div_ceil(BLOCK).saturating_mul(STORED_BLOCK).min(stored);
            let etag = head.headers.get(ETAG);
            let etag = etag.ok_or_else(|| unavailable("the store sent no ETag"))?;
            let mut headers = HeaderMap::new();
            // Of the same version.
            headers.insert(IF_MATCH, etag.clone());
            headers.insert(RANGE, bytes(next * STORED_BLOCK..last));
            let rest = store.send(Method::GET, &target, headers, full("")).await?;
            if rest.status() != StatusCode::PARTIAL_CONTENT {
                return Err(unavailable(format!("the store answered a range {}", rest.status())));
            }
            body = reader(rest.into_body().map_err(io::Error::other));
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
        let body = StreamBody::new(blocks.map_ok(Frame::data)).boxed_unsync();
        Ok(Response::from_parts(head, body))
    }
}

/// Passes on a request that has nothing to encrypt, and its answer.
async fn pass(
    method: Method,
    target: &Target,
    headers: HeaderMap,
    body: Body,
    store: &Exchange<'_>,
) -> Answer {
    Ok(store.ask(method, target, headers, body).await?.map(full))
}

async fn head_object(request: Request, store: &Exchange<'_>) -> Answer {
    let Request { target, headers, range, .. } = request;
    let mut answer = store.ask(Method::HEAD, &target, headers, full("")).await?;
    if answer.status().is_success() {
        let size = object::plain_size(stored(answer.headers())?).map_err(corrupt)?;
        let wanted = range.map(|range| range.of(size)).transpose()?;
        *answer.status_mut() = describe(answer.headers_mut(), wanted.as_ref(), size);
    }
    Ok(answer.map(full))
}

async fn list_objects(request: Request, store: &Exchange<'_>) -> Answer {
    let Request { target, headers, .. } = request;
    let answer = store.ask(Method::GET, &target, headers, full("")).await?;
    change(answer, "ListBucketResult", &["Size"], |_, size| plain_size(size))
}

async fn create_multipart_upload(request: Request, store: &Exchange<'_>) -> Answer {
    let Request { target, headers, .. } = request;
    let answer = store.ask(Method::POST, &target, headers, full("")).await?;
    let mut ids = 0;
    let answer = change(answer, "InitiateMultipartUploadResult", &["UploadId"], |_, id| {
        ids += usize::from(!id.is_empty());
        Ok(UploadId::new(id).to_string())
    })?;
    if answer.status().is_success() && ids != 1 {
        return Err(unavailable("the store sent no upload ID"));
    }
    Ok(answer)
}

async fn list_parts(request: Request, store: &Exchange<'_>) -> Answer {
    let Request { mut target, headers, .. } = request;
    let id = upload_id(&target)?;
    target.set("uploadId", id.store_id());
    let answer = store.ask(Method::GET, &target, headers, full("")).await?;
    change(answer, "ListPartsResult", &["Size", "UploadId"], |name, text| {
        if name == "Size" { plain_size(text) } else { Ok(id.to_string()) }
    })
}

/// Checks the parts, as a wrong one would leave an object that can't be read.
async fn complete_multipart_upload(request: Request, store: &Exchange<'_>) -> Answer {
    let Request { mut target, headers, body, .. } = request;
    target.set("uploadId", upload_id(&target)?.store_id());
    let malformed = |why: String| Error::new(StatusCode::BAD_REQUEST, "MalformedXML", why);
    let body = read_whole(body).await.map_err(invalid)?;
    let body = str::from_utf8(&body).map_err(|e| malformed(e.to_string()))?;
    let chosen = xml::parts(body, "CompleteMultipartUpload").map_err(malformed)?.parts;
    if chosen.is_empty() {
        return Err(malformed("no parts".into()));
    }
    if !chosen.iter().zip(1..).all(|(part, i)| part.number == i) {
        let why = "parts must be numbered from 1, in order and without gaps";
        return Err(Error::new(StatusCode::BAD_REQUEST, "InvalidPartOrder", why));
    }

    let mut uploaded = Vec::new();
    let mut list = target.clone();
    let mut marker = 0;
    loop {
        let page = store.ask(Method::GET, &list, HeaderMap::new(), full("")).await?;
        if page.status() == StatusCode::NOT_FOUND {
            break;
        }
        if !page.status().is_success() {
            return Ok(page.map(full));
        }
        let page = str::from_utf8(page.body()).map_err(unavailable)?;
        let page = xml::parts(page, "ListPartsResult").map_err(unavailable)?;
        let before = uploaded.len();
        uploaded.extend(page.parts);
        if !page.is_truncated {
            break;
        }
        let is_further = uploaded.len() > before && page.next > marker;
        if !is_further || uploaded.len() >= MAX_PART.into() {
            return Err(unavailable("the store's list of parts doesn't end"));
        }
        marker = page.next;
        list.set("part-number-marker", &marker.to_string());
    }

    // If the store doesn't list them all, it can't complete the upload, unless it already has: S3
    // answers a repeated request like the first. Either way, the answer is the store's.
    let listed =
        |part: &xml::Part| uploaded.iter().find(|p| p.number == part.number && p.etag == part.etag);
    if let Some(parts) = chosen.iter().map(listed).collect::<Option<Vec<_>>>() {
        let mut sizes = Vec::new();
        for part in parts {
            let size = part.size.ok_or_else(|| unavailable("a part without a size"))?;
            sizes.push(object::plain_size(size).map_err(corrupt)?);
        }
        object::check_parts(&sizes).map_err(invalid)?;
    }
    // Only what was checked, so without the client's checksums, which are of the plaintext.
    let chosen = full(xml::complete(&chosen));
    let answer = store.ask(Method::POST, &target, headers, chosen).await?;
    change(answer, "CompleteMultipartUploadResult", &[], |_, text| Ok(text.to_owned()))
}

/// Seals a client's body while it's sent to the store. If the store answers early, as it may with a
/// 412, the rest isn't needed. If the body is bad, the store never gets the last block, so it keeps nothing.
///
/// Not a stream that seals as it's read: hyper would write block after block without looking for an
/// answer, and if the store has answered and closed the connection, the next write fails and the answer is
/// lost. That can happen here too, but less often.
async fn upload(
    mut sealer: Sealer<'_>,
    size: u64,
    body: Body,
    target: &Target,
    mut headers: HeaderMap,
    store: &Exchange<'_>,
) -> Answer {
    headers.insert(CONTENT_LENGTH, object::stored_size(size).map_err(invalid)?.into());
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
    let sealed = StreamBody::new(ReceiverStream::new(sealed).map_ok(Frame::data)).boxed_unsync();
    tokio::select! {
        answer = pass(Method::PUT, target, headers, sealed, store) => answer,
        Err(error) = seal => Err(invalid(error)),
    }
}

/// The store's answer with its XML changed by `xml::change`, if it succeeded.
fn change(
    answer: Response<Bytes>,
    root: &str,
    names: &[&str],
    with: impl FnMut(&str, &str) -> Result<String, Error>,
) -> Answer {
    if !answer.status().is_success() {
        return Ok(answer.map(full));
    }
    let (head, body) = answer.into_parts();
    let body = xml::change(str::from_utf8(&body).map_err(unavailable)?, root, names, with)?;
    Ok(Response::from_parts(head, full(body)))
}

/// Makes the headers of an object's those of its plaintext, and answers the status.
fn describe(headers: &mut HeaderMap, wanted: Option<&ops::Range<u64>>, size: u64) -> StatusCode {
    headers.remove(CONTENT_RANGE);
    let Some(wanted) = wanted else {
        headers.insert(CONTENT_LENGTH, size.into());
        return StatusCode::OK;
    };
    headers.insert(CONTENT_LENGTH, (wanted.end - wanted.start).into());
    let range = format!("bytes {}-{}/{size}", wanted.start, wanted.end - 1);
    headers.insert(CONTENT_RANGE, range.try_into().expect("digits are valid in a header"));
    StatusCode::PARTIAL_CONTENT
}

/// The whole object's size in the store.
fn stored(headers: &HeaderMap) -> Result<u64, Error> {
    let size = match headers.get(CONTENT_RANGE) {
        Some(range) => range.to_str().ok().and_then(|range| Some(range.rsplit_once('/')?.1)),
        None => headers.get(CONTENT_LENGTH).and_then(|size| size.to_str().ok()),
    };
    let size = size.and_then(|size| size.parse().ok());
    size.ok_or_else(|| unavailable("the store sent no size"))
}

/// A `Range` header's value.
fn bytes(range: ops::Range<u64>) -> HeaderValue {
    let value = format!("bytes={}-{}", range.start, range.end - 1);
    value.try_into().expect("digits are valid in a header")
}

type Reader = StreamReader<BodyDataStream<Body>, Bytes>;

fn reader(body: impl HttpBody<Data = Bytes, Error = io::Error> + Send + 'static) -> Reader {
    StreamReader::new(body.boxed_unsync().into_data_stream())
}

async fn read(body: &mut (impl AsyncRead + Unpin), length: u64) -> io::Result<Vec<u8>> {
    let mut block = vec![0; usize::try_from(length).map_err(io::Error::other)?];
    body.read_exact(&mut block).await?;
    Ok(block)
}

fn upload_id(target: &Target) -> Result<UploadId, Error> {
    let id = target.get("uploadId").unwrap_or_default().parse();
    id.map_err(|e| Error::new(StatusCode::NOT_FOUND, "NoSuchUpload", e))
}

fn size(content_length: Option<u64>) -> Result<u64, Error> {
    let why = "send a Content-Length";
    content_length
        .ok_or_else(|| Error::new(StatusCode::LENGTH_REQUIRED, "MissingContentLength", why))
}

fn plain_size(stored: &str) -> Result<String, Error> {
    let stored = stored.parse().map_err(unavailable)?;
    Ok(object::plain_size(stored).map_err(corrupt)?.to_string())
}

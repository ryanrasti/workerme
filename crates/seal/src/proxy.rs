//! What seal does for each S3 operation. README.md lists them.

use std::io;
use std::ops;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt, future, stream};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use hyper::header::{
    CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, HeaderValue, IF_MATCH,
    RANGE,
};
use hyper::http::response;
use hyper::{HeaderMap, Method, Response, StatusCode};

use crate::access::Operation;
use crate::body::{Body, Outgoing, full, read, read_whole, reader};
use crate::error::{Error, corrupt, invalid, unavailable};
use crate::object::{self, BLOCK, Keys, MAX_PART, Opener, STORED_BLOCK, Sealer, UploadId};
use crate::request::{Range, Target};
use crate::store::{Exchange, whole};
use crate::xml::{Document, Part, Upload};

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
                pass(Method::DELETE, &target, headers, store).await
            }
            DeleteObject | DeleteBucket => {
                pass(Method::DELETE, &request.target, request.headers, store).await
            }
            HeadBucket => pass(Method::HEAD, &request.target, request.headers, store).await,
            CreateBucket => pass(Method::PUT, &request.target, request.headers, store).await,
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
        let answer = store.send(Method::GET, &target, headers, Outgoing::empty()).await?;
        if !answer.status().is_success() {
            return Ok(plain(whole(false, answer).await?));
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
            let rest = store.send(Method::GET, &target, headers, Outgoing::empty()).await?;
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

/// Passes on a request without a body, and its answer.
async fn pass(method: Method, target: &Target, headers: HeaderMap, store: &Exchange<'_>) -> Answer {
    Ok(plain(store.ask(method, target, headers, Outgoing::empty()).await?))
}

async fn head_object(request: Request, store: &Exchange<'_>) -> Answer {
    let Request { target, headers, range, .. } = request;
    let mut answer = store.ask(Method::HEAD, &target, headers, Outgoing::empty()).await?;
    if answer.status().is_success() {
        let size = object::plain_size(stored(answer.headers())?).map_err(corrupt)?;
        let wanted = range.map(|range| range.of(size)).transpose()?;
        *answer.status_mut() = describe(answer.headers_mut(), wanted.as_ref(), size);
    }
    Ok(plain(answer))
}

async fn list_objects(request: Request, store: &Exchange<'_>) -> Answer {
    let Request { target, headers, .. } = request;
    let answer = store.ask(Method::GET, &target, headers, Outgoing::empty()).await?;
    rewrite(answer, |document| {
        let Document::ListBucketResult(list) = document else { return Err(unexpected()) };
        list.contents.iter_mut().try_for_each(|object| plain_size(&mut object.size))
    })
}

async fn create_multipart_upload(request: Request, store: &Exchange<'_>) -> Answer {
    let Request { target, headers, .. } = request;
    let answer = store.ask(Method::POST, &target, headers, Outgoing::empty()).await?;
    rewrite(answer, |document| {
        let Document::InitiateMultipartUploadResult(upload) = document else {
            return Err(unexpected());
        };
        if upload.upload_id.is_empty() {
            return Err(unavailable("the store sent no upload ID"));
        }
        *upload = Upload {
            bucket: Some(target.bucket),
            key: Some(target.name),
            // Its random part must be seal's choice: with the store's, parts of two uploads could be mixed.
            upload_id: UploadId::new(&upload.upload_id).to_string(),
        };
        Ok(())
    })
}

async fn list_parts(request: Request, store: &Exchange<'_>) -> Answer {
    let Request { mut target, headers, .. } = request;
    let id = upload_id(&target)?;
    target.set("uploadId", id.store_id());
    let answer = store.ask(Method::GET, &target, headers, Outgoing::empty()).await?;
    rewrite(answer, |document| {
        let Document::ListPartsResult(list) = document else { return Err(unexpected()) };
        list.upload_id = Some(id.to_string());
        list.parts.iter_mut().try_for_each(|part| plain_size(&mut part.size))
    })
}

/// Checks the parts, as a wrong one would leave an object that can't be read.
async fn complete_multipart_upload(request: Request, store: &Exchange<'_>) -> Answer {
    let Request { mut target, headers, body, .. } = request;
    target.set("uploadId", upload_id(&target)?.store_id());
    let malformed = |why| Error::new(StatusCode::BAD_REQUEST, "MalformedXML", why);
    let body = read_whole(body).await.map_err(invalid)?;
    let chosen = match Document::read(&body).map_err(malformed)? {
        Document::CompleteMultipartUpload(complete) => {
            unquoted(complete.parts).map_err(malformed)?
        }
        _ => return Err(malformed("expected a CompleteMultipartUpload".into())),
    };
    if chosen.is_empty() {
        return Err(malformed("no parts".into()));
    }
    if !chosen.iter().zip(1..).all(|(part, i)| part.part_number == i) {
        let why = "parts must be numbered from 1, in order and without gaps";
        return Err(Error::new(StatusCode::BAD_REQUEST, "InvalidPartOrder", why));
    }

    let mut uploaded = Vec::new();
    let mut list = target.clone();
    let mut marker = 0;
    loop {
        let page = store.ask(Method::GET, &list, HeaderMap::new(), Outgoing::empty()).await?;
        if page.status() == StatusCode::NOT_FOUND {
            break;
        }
        if !page.status().is_success() {
            return Ok(plain(page));
        }
        let document = Document::read(page.body()).map_err(unavailable)?;
        let Document::ListPartsResult(page) = document else { return Err(unexpected()) };
        let before = uploaded.len();
        uploaded.extend(unquoted(page.parts).map_err(unavailable)?);
        if page.is_truncated != Some(true) {
            break;
        }
        let next = page.next_part_number_marker.and_then(|next| next.parse().ok()).unwrap_or(0);
        let is_further = uploaded.len() > before && next > marker;
        if !is_further || uploaded.len() >= MAX_PART.into() {
            return Err(unavailable("the store's list of parts doesn't end"));
        }
        marker = next;
        list.set("part-number-marker", &marker.to_string());
    }

    // If the store doesn't list them all, it can't complete the upload, unless it already has: S3
    // answers a repeated request like the first. Either way, the answer is the store's.
    let listed = |part: &Part| {
        uploaded.iter().find(|p| (p.part_number, &p.e_tag) == (part.part_number, &part.e_tag))
    };
    if let Some(parts) = chosen.iter().map(listed).collect::<Option<Vec<_>>>() {
        let mut sizes = Vec::new();
        for part in parts {
            let mut size = part.size;
            plain_size(&mut size)?;
            sizes.push(size.ok_or_else(|| unavailable("a part without a size"))?);
        }
        object::check_parts(&sizes).map_err(invalid)?;
    }
    let answer = store.ask(Method::POST, &target, headers, Outgoing::completion(&chosen)).await?;
    rewrite(answer, |document| match document {
        Document::CompleteMultipartUploadResult(_) => Ok(()),
        _ => Err(unexpected()),
    })
}

/// Seals a client's body while it's sent to the store. If the store answers early, as it may with a 412, the
/// rest isn't needed.
async fn upload(
    sealer: Sealer<'_>,
    size: u64,
    body: Body,
    target: &Target,
    headers: HeaderMap,
    store: &Exchange<'_>,
) -> Answer {
    let (sealed, seal) = Outgoing::sealed(sealer, size, body)?;
    tokio::select! {
        answer = store.ask(Method::PUT, target, headers, sealed) => Ok(plain(answer?)),
        Err(error) = seal => Err(invalid(error)),
    }
}

/// The store's answer to a request that gets no document: without a body, unless it's an error that `Document`
/// has. Its status and headers still say what any other was.
fn plain(answer: Response<Bytes>) -> Response<Body> {
    let (head, body) = answer.into_parts();
    match Document::read(&body) {
        Ok(error @ Document::Error(_)) if !head.status.is_success() => written(head, &error),
        _ => Response::from_parts(head, full("")),
    }
}

/// An answer with seal's own document, which is in no other encoding that the store may have named.
fn written(mut head: response::Parts, document: &Document) -> Response<Body> {
    head.headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/xml"));
    head.headers.remove(CONTENT_ENCODING);
    Response::from_parts(head, full(document.write()))
}

/// The store's answer, with its document changed by `with` if it succeeded.
fn rewrite(
    answer: Response<Bytes>,
    with: impl FnOnce(&mut Document) -> Result<(), Error>,
) -> Answer {
    if !answer.status().is_success() {
        return Ok(plain(answer));
    }
    let (head, body) = answer.into_parts();
    let mut document = Document::read(&body).map_err(unavailable)?;
    with(&mut document)?;
    Ok(written(head, &document))
}

/// Far longer than any, but 10,000 of them fit in memory.
const MAX_ETAG: usize = 1024;

/// What seal needs of them, with ETags that can be compared: their quotes are optional.
fn unquoted(parts: Vec<Part>) -> Result<Vec<Part>, String> {
    let unquoted = parts.into_iter().map(|part| {
        if part.e_tag.len() > MAX_ETAG {
            return Err(format!("the ETag of part {} is too long", part.part_number));
        }
        let e_tag = part.e_tag.trim().trim_matches('"').to_owned();
        Ok(Part { e_tag, last_modified: None, ..part })
    });
    unquoted.collect()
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

fn upload_id(target: &Target) -> Result<UploadId, Error> {
    let id = target.get("uploadId").unwrap_or_default().parse();
    id.map_err(|e| Error::new(StatusCode::NOT_FOUND, "NoSuchUpload", e))
}

fn size(content_length: Option<u64>) -> Result<u64, Error> {
    let why = "send a Content-Length";
    content_length
        .ok_or_else(|| Error::new(StatusCode::LENGTH_REQUIRED, "MissingContentLength", why))
}

fn plain_size(size: &mut Option<u64>) -> Result<(), Error> {
    if let Some(size) = size {
        *size = object::plain_size(*size).map_err(corrupt)?;
    }
    Ok(())
}

fn unexpected() -> Error {
    unavailable("the store sent another kind of document")
}

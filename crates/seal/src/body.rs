//! The bodies of requests and answers.

use std::io;

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyDataStream, BodyExt, Full, Limited, StreamBody};
use hyper::body::{Body as HttpBody, Frame};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::io::StreamReader;

use crate::error::{Error, invalid};
use crate::object::{self, BLOCK, Sealer};
use crate::xml::{Complete, Document, Part};

/// What a client sends, or gets. It's read, or sent, piece by piece.
pub type Body = UnsyncBoxBody<Bytes, io::Error>;

/// What the store gets. It can only be made in the three ways below, so what a client sends can't go to the
/// store as it is: `store` doesn't take a `Body`.
pub struct Outgoing {
    body: Body,
    length: u64,
}

impl Outgoing {
    pub fn empty() -> Self {
        Self { body: full(""), length: 0 }
    }

    /// The request to complete an upload of these parts, with their numbers and ETags alone.
    pub fn completion(parts: &[Part]) -> Self {
        let parts = parts.iter().map(|part| Part {
            part_number: part.part_number,
            e_tag: format!("\"{}\"", part.e_tag),
            ..Default::default()
        });
        let complete = Complete { parts: parts.collect() };
        let xml = Document::CompleteMultipartUpload(complete).write();
        Self { length: xml.len() as u64, body: full(xml) }
    }

    /// What `sealer` makes of the `size` bytes of `plain`, while the future runs. If `plain` is bad, the
    /// future fails, and the store never gets the last block, so it keeps nothing.
    ///
    /// Not a stream that seals as it's read: hyper would write block after block without looking for an
    /// answer, and if the store has answered and closed the connection, the next write fails and the answer is
    /// lost. That can happen here too, but less often.
    pub fn sealed(
        mut sealer: Sealer<'_>,
        size: u64,
        plain: Body,
    ) -> Result<(Self, impl Future<Output = io::Result<()>>), Error> {
        let length = object::stored_size(size).map_err(invalid)?;
        let (blocks, sealed) = mpsc::channel(1);
        let seal = async move {
            let mut plain = reader(plain);
            let mut left = size;
            loop {
                let block = read(&mut plain, left.min(BLOCK)).await?;
                left -= block.len() as u64;
                let block = sealer.seal(&block).map_err(io::Error::other)?;
                // The body's signed hash is checked at its end, so before the last block.
                if left == 0 && plain.read(&mut [0]).await? != 0 {
                    return Err(io::Error::other("body longer than its Content-Length"));
                }
                // Fails if the store's request has.
                if blocks.send(Ok(Frame::data(block.into()))).await.is_err() || left == 0 {
                    return Ok(());
                }
            }
        };
        let body = StreamBody::new(ReceiverStream::new(sealed)).boxed_unsync();
        Ok((Self { body, length }, seal))
    }

    pub fn into_parts(self) -> (Body, u64) {
        (self.body, self.length)
    }
}

pub fn full(body: impl Into<Bytes>) -> Body {
    Full::new(body.into()).map_err(|never| match never {}).boxed_unsync()
}

/// The largest body that seal holds in memory. Lists of 1,000 long names and requests to complete an upload of
/// 10,000 parts are smaller.
const MAX_HELD: usize = 16 << 20;

type AnyError = Box<dyn std::error::Error + Send + Sync>;

pub async fn read_whole(
    body: impl HttpBody<Data = Bytes, Error: Into<AnyError>>,
) -> Result<Bytes, AnyError> {
    Ok(Limited::new(body, MAX_HELD).collect().await?.to_bytes())
}

type Reader = StreamReader<BodyDataStream<Body>, Bytes>;

pub fn reader(body: impl HttpBody<Data = Bytes, Error = io::Error> + Send + 'static) -> Reader {
    StreamReader::new(body.boxed_unsync().into_data_stream())
}

pub async fn read(body: &mut (impl AsyncRead + Unpin), length: u64) -> io::Result<Vec<u8>> {
    let mut block = vec![0; usize::try_from(length).map_err(io::Error::other)?];
    body.read_exact(&mut block).await?;
    Ok(block)
}

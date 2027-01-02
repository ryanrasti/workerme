//! The HTTP service: takes a client's request apart, and answers it.

use std::convert::Infallible;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Body as HttpBody, Frame, Incoming, SizeHint};
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE, DATE, HOST, HeaderValue};
use hyper::http::request::Parts;
use hyper::{Request, Response};

use crate::access;
use crate::body::{Body, full};
use crate::error::{Error, denied, invalid};
use crate::object::Keys;
use crate::proxy::{self, Proxy};
use crate::request::{Range, Target};
use crate::signature::Signer;
use crate::store::{Exchange, Store};

/// How long a connection may wait for its next request, or for more of a body that nothing needs. Longer
/// than the 90 s after which hyper's clients, such as workerd, stop using an idle connection: a request
/// sent just as seal closes it may or may not have happened.
pub const IDLE: Duration = Duration::from_secs(120);

pub struct Credentials {
    pub id: String,
    pub secret: String,
}

pub struct Config {
    pub keys: Keys,
    /// `<scheme>://<host>[:<port>]`. Requests to it are path-style.
    pub endpoint: String,
    pub region: String,
    /// What both clients and seal sign with.
    pub credentials: Credentials,
}

pub struct Service {
    signer: Arc<Signer>,
    store: Store,
    proxy: Proxy,
}

impl Service {
    pub fn new(config: Config) -> io::Result<Self> {
        let Credentials { id, secret } = config.credentials;
        let signer = Arc::new(Signer::new(id, secret));
        let store = Store::new(config.endpoint, config.region, signer.clone())?;
        Ok(Self { signer, store, proxy: Proxy { keys: Arc::new(config.keys) } })
    }

    pub async fn call(&self, request: Request<Incoming>) -> Result<Response<Body>, Infallible> {
        let (head, body) = request.into_parts();
        let store = self.store.exchange();
        let answer = self.answer(head, ClientBody(Some(body)), &store).await;
        Ok(answer.unwrap_or_else(|error| {
            let status = error.status;
            let mut answer = Response::new(full(error.xml()));
            *answer.status_mut() = status;
            let headers = answer.headers_mut();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/xml"));
            headers.extend(store.date().map(|date| (DATE, date)));
            answer
        }))
    }

    /// Nothing reads the body, or reaches the store, before the signature and the request are checked.
    async fn answer(
        &self,
        head: Parts,
        body: ClientBody,
        store: &Exchange<'_>,
    ) -> Result<Response<Body>, Error> {
        let target = Target::parse(&head.uri)?;
        let payload = self.signer.verify(&head, SystemTime::now())?;
        let host = head.headers.get(HOST).map(HeaderValue::as_bytes).unwrap_or_default();
        if host.eq_ignore_ascii_case(self.store.host.as_bytes()) {
            // It's one of seal's own. Whoever saw it could send it here to have the object opened.
            return Err(denied("the request is signed for the store"));
        }
        let operation = access::operation(&head.method, &target, !body.is_end_stream())?;
        let size = head.headers.get(CONTENT_LENGTH).map(|size| size.to_str().map(str::parse));
        let request = proxy::Request {
            operation,
            headers: access::check(operation, &target, &head.headers)?,
            target,
            range: Range::parse(&head.headers)?,
            size: size.transpose().map_err(invalid)?.transpose().map_err(invalid)?,
            body: payload.check(body),
        };
        self.proxy.answer(request, store).await
    }
}

/// Read to its end even if seal answers before that: closing the connection on a client that still sends
/// could lose it the answer, and workerd would take a failed guard for a write that may have happened.
struct ClientBody(Option<Incoming>);

/// How much is read of a body that nothing needs.
const MAX_UNUSED: usize = 64 << 20;

impl HttpBody for ClientBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        self.0.as_mut().map_or(Poll::Ready(None), |body| Pin::new(body).poll_frame(context))
    }

    fn is_end_stream(&self) -> bool {
        self.0.as_ref().is_none_or(|body| body.is_end_stream())
    }

    fn size_hint(&self) -> SizeHint {
        self.0.as_ref().map_or(SizeHint::with_exact(0), |body| body.size_hint())
    }
}

impl Drop for ClientBody {
    fn drop(&mut self) {
        let Some(mut body) = self.0.take().filter(|body| !body.is_end_stream()) else { return };
        tokio::spawn(async move {
            let mut unused = 0;
            while let Ok(Some(Ok(frame))) = tokio::time::timeout(IDLE, body.frame()).await {
                unused += frame.data_ref().map_or(0, Bytes::len);
                if unused > MAX_UNUSED {
                    return;
                }
            }
        });
    }
}

//! Sends requests to the store.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Body as _, Incoming};
use hyper::header::{CONNECTION, CONTENT_LENGTH, DATE, HeaderName, HeaderValue, TRANSFER_ENCODING};
use hyper::{HeaderMap, Method, Request, Response, StatusCode};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioTimer};
use rustls::crypto::aws_lc_rs;
use rustls::{ClientConfig, RootCertStore};

use crate::error::{Error, invalid, unavailable};
use crate::request::Target;
use crate::signature::Signer;

/// Any body, sent as it's read.
pub type Body = UnsyncBoxBody<Bytes, io::Error>;

pub fn full(body: impl Into<Bytes>) -> Body {
    Full::new(body.into()).map_err(|never| match never {}).boxed_unsync()
}

/// The largest body that seal holds in memory. Lists of 1,000 long names and requests to complete an upload of
/// 10,000 parts are smaller.
const MAX_HELD: usize = 16 << 20;

pub async fn read_whole<B>(body: B) -> Result<Bytes, Box<dyn std::error::Error + Send + Sync>>
where
    B: hyper::body::Body<Data = Bytes, Error: Into<Box<dyn std::error::Error + Send + Sync>>>,
{
    Ok(Limited::new(body, MAX_HELD).collect().await?.to_bytes())
}

pub struct Store {
    /// `<scheme>://<host>[:<port>]`. Requests to it are path-style.
    endpoint: String,
    region: String,
    signer: Arc<Signer>,
    client: Client<HttpsConnector<HttpConnector>, Body>,
}

impl Store {
    pub fn new(endpoint: String, region: String, signer: Arc<Signer>) -> io::Result<Self> {
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_nodelay(true);
        http.set_connect_timeout(Some(Duration::from_secs(5)));
        let (tls, provider) = (HttpsConnectorBuilder::new(), aws_lc_rs::default_provider());
        let tls = if endpoint.starts_with("https:") {
            tls.with_provider_and_native_roots(provider)?
        } else {
            // The system's certificates aren't needed, and there may be none.
            let config = ClientConfig::builder_with_provider(provider.into())
                .with_safe_default_protocol_versions()
                .map_err(io::Error::other)?;
            let none = RootCertStore::empty();
            tls.with_tls_config(config.with_root_certificates(none).with_no_client_auth())
        };
        let connector = tls.https_or_http().enable_http1().wrap_connector(http);
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            // A conditional write sent again may fail against itself. workerd knows when it has sent one
            // twice, so only it may.
            .retry_canceled_requests(false)
            .build(connector);
        Ok(Self { endpoint, region, signer, client })
    }

    pub fn exchange(&self) -> Exchange<'_> {
        Exchange { store: self, date: Mutex::new(None) }
    }
}

/// The requests to the store for one of a client's.
pub struct Exchange<'a> {
    store: &'a Store,
    /// Of its last answer.
    date: Mutex<Option<HeaderValue>>,
}

impl Exchange<'_> {
    /// The `Date` of the store's last answer. workerd stops serving if its clock is far from the store's, and
    /// it must not take seal's clock, which is its own, for that.
    pub fn date(&self) -> Option<HeaderValue> {
        self.date.lock().unwrap().clone()
    }

    /// Answers as soon as the store does, even if it doesn't want the rest of `body`. The headers are the
    /// store's, but for those of the connection and the ciphertext's checksums.
    pub async fn send(
        &self,
        method: Method,
        target: &Target,
        mut headers: HeaderMap,
        body: Body,
    ) -> Result<Response<Incoming>, Error> {
        if matches!(method, Method::PUT | Method::POST)
            && let Some(length) = body.size_hint().exact()
        {
            headers.insert(CONTENT_LENGTH, length.into());
        }
        let uri = format!("{}{}", self.store.endpoint, target.encoded());
        let mut request = Request::builder().method(method).uri(uri).body(body).map_err(invalid)?;
        *request.headers_mut() = headers;
        self.store.signer.sign(&self.store.region, &mut request)?;

        let answer = self.store.client.request(request).await;
        let mut answer =
            answer.map_err(|e| unavailable(format!("the store didn't answer: {e:?}")))?;
        *self.date.lock().unwrap() = answer.headers().get(DATE).cloned();
        let status = answer.status();
        if status.is_redirection() && status != StatusCode::NOT_MODIFIED {
            // A client that followed it would go around seal, with credentials that the store takes.
            return Err(unavailable(format!("the store redirected, {status}")));
        }
        let headers = answer.headers_mut();
        let is_dropped = |name: &&HeaderName| {
            [CONNECTION, TRANSFER_ENCODING].contains(name)
                || name.as_str() == "keep-alive"
                || name.as_str().starts_with("x-amz-checksum-")
        };
        for name in headers.keys().filter(is_dropped).cloned().collect::<Vec<_>>() {
            headers.remove(name);
        }
        Ok(answer)
    }

    /// Like `send`, but waits for the whole answer: if the store's connection breaks, it's an error.
    pub async fn ask(
        &self,
        method: Method,
        target: &Target,
        headers: HeaderMap,
        body: Body,
    ) -> Result<Response<Bytes>, Error> {
        let is_head = method == Method::HEAD;
        whole(is_head, self.send(method, target, headers, body).await?).await
    }
}

pub async fn whole(is_head: bool, answer: Response<Incoming>) -> Result<Response<Bytes>, Error> {
    let (mut head, body) = answer.into_parts();
    let body = read_whole(body).await.map_err(unavailable)?;
    // hyper adds that of the body, which may change. To a HEAD, it's the object's.
    if !is_head {
        head.headers.remove(CONTENT_LENGTH);
    }
    Ok(Response::from_parts(head, body))
}

//! The HTTP service around `Proxy`: what it accepts, and what `s3s` and the AWS SDK leave out.

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use aws_sdk_s3::config::interceptors::{
    AfterDeserializationInterceptorContextRef, BeforeDeserializationInterceptorContextRef,
    BeforeTransmitInterceptorContextRef,
};
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{
    BehaviorVersion, ConfigBag, Intercept, Region, RequestChecksumCalculation,
    ResponseChecksumValidation, RuntimeComponents, StalledStreamProtectionConfig,
};
use aws_sdk_s3::error::BoxError;
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::header::{CONTENT_TYPE, DATE, HeaderValue};
use hyper::{Method, Request, StatusCode};
use s3s::auth::SimpleAuth;
use s3s::config::{S3Config, StaticConfigProvider};
use s3s::service::{S3Service, S3ServiceBuilder};
use s3s::{HttpError, HttpResponse, s3_error};

use crate::access::Known;
use crate::object::Keys;
use crate::proxy::Proxy;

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

pub struct Service(S3Service);

impl Service {
    pub fn new(config: Config) -> Self {
        let mut accepted = S3Config::default();
        accepted.sig_v4_allowed_services = vec!["s3".into()];
        accepted.allow_presigned_url = false;
        accepted.allow_post_signature = false;
        // Or `x-id` would choose the operation.
        accepted.operation_id_routing = false;

        let Credentials { id, secret } = config.credentials;
        let store = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .endpoint_url(config.endpoint)
            .force_path_style(true)
            .region(Region::new(config.region))
            .credentials_provider(aws_sdk_s3::config::Credentials::new(
                &id, &secret, None, None, "seal",
            ))
            // A conditional write sent again may fail against itself. workerd knows when it has sent one
            // twice, so only it may.
            .retry_config(RetryConfig::disabled())
            // Clients choose their own timeouts.
            .stalled_stream_protection(StalledStreamProtectionConfig::disabled())
            // Not every store takes them.
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .interceptor(Observer)
            .build();
        let store = s3s_aws::Proxy::builder(aws_sdk_s3::Client::from_conf(store)).build();
        let mut service = S3ServiceBuilder::new(Proxy { keys: Arc::new(config.keys), store });
        service.set_config(Arc::new(StaticConfigProvider::new(Arc::new(accepted))));
        service.set_auth(SimpleAuth::from_single(id, secret));
        service.set_access(Known);
        Self(service.build())
    }

    pub async fn call(&self, request: Request<Incoming>) -> Result<HttpResponse, HttpError> {
        let request = request.map(|body| s3s::Body::http_body(ClientBody(Some(body))));
        if is_form(&request) {
            // `s3s` would read it all into memory before it asked `Known`.
            let refusal = s3_error!(NotImplemented, "form uploads");
            return refusal.to_http_response().map_err(|e| HttpError::from_std_error(Box::new(e)));
        }
        let store_date = Arc::<Mutex<Option<HeaderValue>>>::default();
        let mut answer = STORE_DATE.scope(store_date.clone(), self.0.call(request)).await?;
        if let Some(date) = &*store_date.lock().unwrap() {
            answer.headers_mut().insert(DATE, date.clone());
        } else if answer.status() == StatusCode::INTERNAL_SERVER_ERROR {
            // The store didn't answer, or not properly, so whether the request had any effect isn't
            // known. Clients should hear that as a 503.
            *answer.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        }
        // They are of the ciphertext.
        let checksums =
            answer.headers().keys().filter(|name| name.as_str().starts_with("x-amz-checksum-"));
        for name in checksums.cloned().collect::<Vec<_>>() {
            answer.headers_mut().remove(name);
        }
        Ok(answer)
    }
}

/// Whether `s3s` would read the request as a form.
fn is_form<T>(request: &Request<T>) -> bool {
    let form = b"multipart/form-data";
    let is_form = |value: &HeaderValue| {
        value.as_bytes().get(..form.len()).is_some_and(|start| start.eq_ignore_ascii_case(form))
    };
    request.method() == Method::POST && request.headers().get_all(CONTENT_TYPE).iter().any(is_form)
}

/// Read to its end even if seal answers before that: closing the connection on a client that still sends
/// could lose it the answer, and workerd would take a failed guard for a write that may have happened.
struct ClientBody(Option<Incoming>);

/// How much is read of a body that nothing needs.
const MAX_UNUSED: usize = 64 << 20;

impl Body for ClientBody {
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

tokio::task_local! {
    /// The `Date` of the store's answer to the last request, if it has answered in full. workerd stops serving
    /// if its clock is far from the store's, and it must not take seal's clock, which is its own, for
    /// that.
    static STORE_DATE: Arc<Mutex<Option<HeaderValue>>>;
}

/// Keeps `STORE_DATE`, as the SDK's answers don't have it.
#[derive(Debug)]
struct Observer;

impl Intercept for Observer {
    fn name(&self) -> &'static str {
        "Observer"
    }

    fn read_before_transmit(
        &self,
        _: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let _ = STORE_DATE.try_with(|date| *date.lock().unwrap() = None);
        Ok(())
    }

    fn read_before_deserialization(
        &self,
        context: &BeforeDeserializationInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let date = context.response().headers().get("date").and_then(|date| date.parse().ok());
        let _ = STORE_DATE.try_with(|store_date| *store_date.lock().unwrap() = date);
        Ok(())
    }

    fn read_after_deserialization(
        &self,
        context: &AfterDeserializationInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        // An answer cut short is none, even if it began with a 200. An error from the store is an
        // answer, even with a 200, but then it has a code.
        let response = context.response();
        let body = response.body().bytes().unwrap_or_default();
        let is_error =
            !response.status().is_success() || body.windows(6).any(|text| text == b"<Code>");
        if context.output_or_error().is_err_and(|e| !(e.is_operation_error() && is_error)) {
            let _ = STORE_DATE.try_with(|date| *date.lock().unwrap() = None);
        }
        Ok(())
    }
}

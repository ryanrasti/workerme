//! AWS Signature Version 4. `aws-sigv4` does both ways: a client's signature is right if signing the same
//! request gives the same one.

use std::io;
use std::time::{Duration, SystemTime};

use aws_credential_types::Credentials;
use aws_sigv4::http_request::{
    PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningInstructions,
    SigningSettings, UriPathNormalizationMode, sign,
};
use aws_sigv4::{SigningOutput, sign::v4};
use bytes::Bytes;
use futures_util::{TryStreamExt, stream};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::{Body as HttpBody, Frame};
use hyper::http::request::Parts;
use hyper::{HeaderMap, Method, Request, StatusCode, Uri};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use time::PrimitiveDateTime;
use time::macros::format_description;

use crate::body::Body;
use crate::error::{Error, denied, invalid, unsupported};

/// How far a client's clock may be off, as in S3.
const MAX_SKEW: Duration = Duration::from_secs(15 * 60);
const UNSIGNED: &str = "UNSIGNED-PAYLOAD";

/// What both clients and seal sign with.
pub struct Signer {
    credentials: Credentials,
}

/// What a client's signature says of the body.
#[derive(Debug, PartialEq, Eq)]
pub enum Payload {
    /// Nothing, as workerd's: only the connection protects it.
    Unsigned,
    Sha256([u8; 32]),
}

impl Signer {
    pub fn new(id: String, secret: String) -> Self {
        Self { credentials: Credentials::new(id, secret, None, None, "seal") }
    }

    /// Checks that a client signed the request with these credentials. As in S3, `host` and all `x-amz-*`
    /// headers must be signed. Others needn't be: workerd leaves them out, conditions included.
    pub fn verify(&self, request: &Parts, now: SystemTime) -> Result<Payload, Error> {
        let malformed = |what| {
            Error::new(
                StatusCode::BAD_REQUEST,
                "AuthorizationHeaderMalformed",
                format!("no {what}"),
            )
        };
        let headers = &request.headers;
        // Or what's checked here might not be what's used later.
        if headers.keys_len() != headers.len() {
            return Err(invalid("a header is repeated"));
        }
        let authorization =
            text(headers, "authorization").ok_or_else(|| denied("the request isn't signed"))?;
        let fields = authorization.strip_prefix("AWS4-HMAC-SHA256 ");
        let fields = fields.ok_or_else(|| denied("the signature isn't SigV4"))?;
        let field = |name| {
            let value = fields.split(',').find_map(|field| field.trim().strip_prefix(name));
            value.ok_or_else(|| malformed(name))
        };
        let (signed, signature) = (field("SignedHeaders=")?, field("Signature=")?);

        let id = self.credentials.access_key_id();
        let scope = field("Credential=")?.strip_prefix(id).and_then(|rest| rest.strip_prefix('/'));
        let scope = scope.ok_or_else(|| {
            Error::new(StatusCode::FORBIDDEN, "InvalidAccessKeyId", "unknown access key")
        })?;
        let [date, region, "s3", "aws4_request"] = scope.split('/').collect::<Vec<_>>()[..] else {
            return Err(malformed("scope of S3"));
        };

        let signed: Vec<_> = signed.split(';').collect();
        // As SigV4 has it. Otherwise one could be repeated until the canonical request is huge.
        if !signed.is_sorted_by(|a, b| a < b) {
            return Err(malformed("sorted SignedHeaders"));
        }
        let must_be_signed = |name: &str| name == "host" || name.starts_with("x-amz-");
        let mut names = headers.keys().map(|name| name.as_str());
        if let Some(name) = names.find(|name| must_be_signed(name) && !signed.contains(name)) {
            return Err(denied(format!("the header {name} isn't signed")));
        }
        let required = |name| {
            text(headers, name).ok_or_else(|| denied(format!("the header {name} is missing")))
        };
        required("host")?;
        let date_time = required("x-amz-date")?;
        if !date_time.starts_with(date) {
            return Err(denied("the scope's date isn't that of x-amz-date"));
        }
        let sent = time(date_time).ok_or_else(|| denied("malformed x-amz-date"))?;
        let skew = now.duration_since(sent).unwrap_or_else(|ahead| ahead.duration());
        if skew > MAX_SKEW {
            let why = "the clocks differ by more than 15 minutes";
            return Err(Error::new(StatusCode::FORBIDDEN, "RequestTimeTooSkewed", why));
        }

        let payload = required("x-amz-content-sha256")?;
        let signed = signed.into_iter().map(|name| Ok((name, required(name)?)));
        let signed = signed.collect::<Result<Vec<_>, Error>>()?;
        let expected =
            self.sign_at(sent, region, &request.method, &request.uri, signed, payload)?;
        if !bool::from(expected.signature().as_bytes().ct_eq(signature.as_bytes())) {
            let why = "the signature isn't of this request, or is by another key";
            return Err(Error::new(StatusCode::FORBIDDEN, "SignatureDoesNotMatch", why));
        }

        if payload == UNSIGNED {
            return Ok(Payload::Unsigned);
        }
        let mut hash = [0; 32];
        hex::decode_to_slice(payload, &mut hash)
            .map_err(|_| unsupported(format!("x-amz-content-sha256: {payload}")))?;
        Ok(Payload::Sha256(hash))
    }

    /// Signs a request to the store with all its headers, but not its body: TLS protects it, and its tags
    /// protect the contents.
    pub fn sign<B>(&self, region: &str, request: &mut Request<B>) -> Result<(), Error> {
        let names = request.headers().keys().map(|name| name.as_str());
        let headers = names.map(|name| {
            let value = text(request.headers(), name);
            Ok((name, value.ok_or_else(|| invalid(format!("the header {name} isn't UTF-8")))?))
        });
        let headers = headers.collect::<Result<Vec<_>, Error>>()?;
        let (method, uri) = (request.method(), request.uri());
        let signed = self.sign_at(SystemTime::now(), region, method, uri, headers, UNSIGNED)?;
        signed.into_parts().0.apply_to_request_http1x(request);
        Ok(())
    }

    fn sign_at(
        &self,
        time: SystemTime,
        region: &str,
        method: &Method,
        uri: &Uri,
        headers: Vec<(&str, &str)>,
        payload: &str,
    ) -> Result<SigningOutput<SigningInstructions>, Error> {
        // As S3 has it. Every header given is signed.
        let mut settings = SigningSettings::default();
        settings.percent_encoding_mode = PercentEncodingMode::Single;
        settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
        settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
        settings.excluded_headers = None;
        let identity = self.credentials.clone().into();
        let params = v4::SigningParams::builder()
            .identity(&identity)
            .region(region)
            .name("s3")
            .time(time)
            .settings(settings)
            .build()
            .map_err(invalid)?
            .into();
        let body = SignableBody::Precomputed(payload.to_owned());
        let request =
            SignableRequest::new(method.as_str(), uri.to_string(), headers.into_iter(), body);
        sign(request.map_err(invalid)?, &params).map_err(invalid)
    }
}

impl Payload {
    /// `body`, with an error at its end if it isn't the one that was signed.
    pub fn check<B>(self, body: B) -> Body
    where
        B: HttpBody<Data = Bytes, Error = hyper::Error> + Send + Unpin + 'static,
    {
        let Self::Sha256(signed) = self else {
            return body.map_err(io::Error::other).boxed_unsync();
        };
        let start = (body.into_data_stream(), Sha256::new());
        let checked = stream::try_unfold(start, move |(mut body, mut hash)| async move {
            if let Some(data) = body.try_next().await.map_err(io::Error::other)? {
                hash.update(&data);
                return Ok(Some((Frame::data(data), (body, hash))));
            }
            if hash.finalize()[..] != signed {
                return Err(io::Error::other("the body doesn't match x-amz-content-sha256"));
            }
            Ok(None)
        });
        StreamBody::new(checked).boxed_unsync()
    }
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    str::from_utf8(headers.get(name)?.as_bytes()).ok()
}

fn time(text: &str) -> Option<SystemTime> {
    let format = format_description!("[year][month][day]T[hour][minute][second]Z");
    Some(PrimitiveDateTime::parse(text, format).ok()?.assume_utc().into())
}

#[cfg(test)]
mod tests {
    use http_body_util::Full;

    use super::*;

    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn signer() -> Signer {
        let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        Signer::new("AKIAIOSFODNN7EXAMPLE".into(), secret.into())
    }

    /// "GET Object" of AWS's examples:
    /// <https://docs.aws.amazon.com/AmazonS3/latest/API/sig-v4-header-based-auth.html>
    fn example() -> Parts {
        let authorization = "AWS4-HMAC-SHA256 \
            Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,\
            SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,\
            Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41";
        let request = Request::get("/test.txt")
            .header("host", "examplebucket.s3.amazonaws.com")
            .header("range", "bytes=0-9")
            .header("x-amz-content-sha256", EMPTY)
            .header("x-amz-date", "20130524T000000Z")
            .header("authorization", authorization);
        request.body(()).unwrap().into_parts().0
    }

    /// The code of the refusal of the example, changed.
    fn refusal(change: impl FnOnce(&mut Parts)) -> &'static str {
        let mut request = example();
        change(&mut request);
        let now = time("20130524T001000Z").unwrap();
        signer().verify(&request, now).unwrap_err().code
    }

    #[test]
    fn takes_a_known_signature() {
        for now in ["20130523T234500Z", "20130524T001500Z"] {
            let payload = signer().verify(&example(), time(now).unwrap()).unwrap();
            assert_eq!(payload, Payload::Sha256(Sha256::digest("").into()));
        }
    }

    #[test]
    fn refuses_what_was_not_signed() {
        let mismatch = "SignatureDoesNotMatch";
        assert_eq!(refusal(|r| r.method = Method::PUT), mismatch);
        assert_eq!(refusal(|r| r.uri = Uri::from_static("/other")), mismatch);
        assert_eq!(refusal(|r| r.uri = Uri::from_static("/test.txt?acl")), mismatch);
        let set = |name: &'static str, value: &'static str| {
            move |r: &mut Parts| _ = r.headers.insert(name, value.parse().unwrap())
        };
        assert_eq!(refusal(set("host", "other")), mismatch);
        assert_eq!(refusal(set("range", "bytes=0-8")), mismatch);
        assert_eq!(refusal(set("x-amz-content-sha256", UNSIGNED)), mismatch);
        assert_eq!(refusal(set("x-amz-date", "20130524T000001Z")), mismatch);
        assert_eq!(refusal(set("x-amz-copy-source", "/b/k")), "AccessDenied");
        let repeat = |r: &mut Parts| _ = r.headers.append("range", "bytes=0-9".parse().unwrap());
        assert_eq!(refusal(repeat), "InvalidRequest");
        for missing in ["authorization", "host", "range", "x-amz-date", "x-amz-content-sha256"] {
            assert_eq!(refusal(|r| _ = r.headers.remove(missing)), "AccessDenied", "{missing}");
        }
    }

    #[test]
    fn refuses_other_scopes_and_times() {
        let edit = |from: &'static str, to: &'static str| {
            move |r: &mut Parts| {
                let value = r.headers["authorization"].to_str().unwrap().replace(from, to);
                r.headers.insert("authorization", value.parse().unwrap());
            }
        };
        let (mismatch, malformed) = ("SignatureDoesNotMatch", "AuthorizationHeaderMalformed");
        assert_eq!(refusal(edit("20130524/", "20130525/")), "AccessDenied");
        assert_eq!(refusal(edit("us-east-1", "auto")), mismatch);
        assert_eq!(refusal(edit("/s3/", "/sts/")), malformed);
        assert_eq!(refusal(edit("aws4_request", "aws4")), malformed);
        assert_eq!(refusal(edit("EXAMPLE/", "OTHER/")), "InvalidAccessKeyId");
        assert_eq!(refusal(edit("EXAMPLE/", "/")), "InvalidAccessKeyId");
        assert_eq!(refusal(edit("host;", "")), "AccessDenied");
        assert_eq!(refusal(edit("host;", "host;host;")), malformed);
        assert_eq!(refusal(edit("host;range", "range;host")), malformed);
        assert_eq!(refusal(edit("AWS4-HMAC-SHA256", "AWS")), "AccessDenied");
        assert_eq!(refusal(edit("f0e8", "f0e9")), mismatch);
        assert_eq!(refusal(edit("Signature=", "Signature=,Signature=")), mismatch);

        for now in ["20130523T234459Z", "20130524T001501Z"] {
            let error = signer().verify(&example(), time(now).unwrap()).unwrap_err();
            assert_eq!(error.code, "RequestTimeTooSkewed");
        }
    }

    #[test]
    fn takes_its_own() {
        let mut request = Request::put("http://localhost:9000/b/a%20b?uploadId=a%2Fb&partNumber=1")
            .header("host", "localhost:9000")
            .header("x-amz-meta-a", " b   é ".as_bytes())
            .body(())
            .unwrap();
        signer().sign("auto", &mut request).unwrap();
        let mut request = request.into_parts().0;
        assert_eq!(signer().verify(&request, SystemTime::now()).unwrap(), Payload::Unsigned);
        request.headers.insert("x-amz-meta-a", "c".parse().unwrap());
        assert!(signer().verify(&request, SystemTime::now()).is_err());
    }

    #[tokio::test]
    async fn checks_bodies() {
        // `Incoming` can't be made here, so its error type is only borrowed.
        let body = |text: &'static str| Full::from(text).map_err(|never| match never {});
        let signed = || Payload::Sha256(Sha256::digest("body").into());
        assert_eq!(signed().check(body("body")).collect().await.unwrap().to_bytes(), "body");
        assert!(signed().check(body("bodi")).collect().await.is_err());
        assert!(signed().check(body("")).collect().await.is_err());
        assert!(Payload::Unsigned.check(body("bodi")).collect().await.is_ok());
    }
}

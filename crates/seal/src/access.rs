//! Which requests seal accepts.

use hyper::Method;
use s3s::access::{S3Access, S3AccessContext};
use s3s::path::S3Path;
use s3s::{S3Result, s3_error};

/// Refuses operations, parameters, headers and conditions that seal doesn't know. Ignoring one could
/// change what a request means, and `s3s` has defaults for some operations.
pub struct Known;

/// The query parameters of an operation, if seal has it.
fn parameters(operation: &str) -> Option<&'static [&'static str]> {
    Some(match operation {
        "PutObject" | "GetObject" | "HeadObject" | "DeleteObject" => &[],
        "CreateBucket" | "DeleteBucket" | "HeadBucket" => &[],
        "CreateMultipartUpload" => &["uploads"],
        "UploadPart" => &["partNumber", "uploadId"],
        "CompleteMultipartUpload" | "AbortMultipartUpload" => &["uploadId"],
        "ListParts" => &["uploadId", "max-parts", "part-number-marker"],
        "ListObjectsV2" => &[
            "continuation-token",
            "delimiter",
            "encoding-type",
            "fetch-owner",
            "list-type",
            "max-keys",
            "prefix",
            "start-after",
        ],
        _ => return None,
    })
}

/// The conditions that `s3s` passes on for an operation. It ignores the others.
fn conditions(operation: &str) -> &'static [&'static str] {
    match operation {
        "GetObject" | "HeadObject" => {
            &["if-match", "if-none-match", "if-modified-since", "if-unmodified-since"]
        }
        "PutObject" | "CompleteMultipartUpload" => &["if-match", "if-none-match"],
        "DeleteObject" => &["if-match"],
        _ => &[],
    }
}

#[async_trait::async_trait]
impl S3Access for Known {
    async fn check(&self, context: &mut S3AccessContext<'_>) -> S3Result<()> {
        if context.credentials().is_none() {
            return Err(s3_error!(AccessDenied, "the request isn't signed"));
        }
        let operation = context.s3_op().name();
        let known =
            parameters(operation).ok_or_else(|| s3_error!(NotImplemented, "{operation}"))?;
        for pair in context.uri().query().unwrap_or("").split('&').filter(|pair| !pair.is_empty()) {
            let name = pair.split_once('=').map_or(pair, |(name, _)| name);
            // SDKs name the operation in `x-id`. It has no effect, as `service` turns off
            // `operation_id_routing`.
            if name != "x-id" && !known.contains(&name) {
                return Err(s3_error!(NotImplemented, "the query parameter {name}"));
            }
        }
        if let S3Path::Object { key, .. } = context.s3_path()
            && key.trim().is_empty()
        {
            // The SDK can't send it.
            return Err(s3_error!(InvalidArgument, "the object's name is blank"));
        }
        if let S3Path::Object { key, .. } = context.s3_path()
            && matches!(operation, "PutObject" | "CreateMultipartUpload")
            && key.contains(|c| {
                c < ' ' && !"\t\n\r".contains(c) || matches!(c, '\u{FFFE}' | '\u{FFFF}')
            })
        {
            // Every list that has the object would fail.
            let why = "the object's name has a character that XML can't carry";
            return Err(s3_error!(InvalidArgument, "{why}"));
        }
        for (name, value) in context.headers() {
            let is_known = match name.as_str() {
                "x-amz-date" | "x-amz-content-sha256" => true,
                "x-amz-bypass-governance-retention" => context.method() == Method::DELETE,
                "x-amz-bucket-object-lock-enabled" => operation == "CreateBucket",
                "content-md5" => false,
                "content-encoding" => {
                    let value = value.to_str().unwrap_or("").to_ascii_lowercase();
                    !value.contains("aws-chunked")
                }
                // `s3s` ignores an empty one.
                name if name.starts_with("if-") => {
                    !value.is_empty() && conditions(operation).contains(&name)
                }
                name => !name.starts_with("x-amz-") || name.starts_with("x-amz-meta-"),
            };
            if !is_known {
                return Err(s3_error!(NotImplemented, "the header {name}"));
            }
        }
        Ok(())
    }
}

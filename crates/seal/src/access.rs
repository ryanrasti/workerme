//! Which requests seal accepts.

use hyper::HeaderMap;

use crate::error::{Error, invalid, unsupported};
use crate::request::Operation::{self, *};
use crate::request::Target;

/// The query parameters of an operation.
fn parameters(operation: Operation) -> &'static [&'static str] {
    match operation {
        PutObject | GetObject | HeadObject | DeleteObject => &[],
        CreateBucket | DeleteBucket | HeadBucket => &[],
        CreateMultipartUpload => &["uploads"],
        UploadPart => &["partNumber", "uploadId"],
        CompleteMultipartUpload | AbortMultipartUpload => &["uploadId"],
        ListParts => &["uploadId", "max-parts", "part-number-marker"],
        ListObjectsV2 => &[
            "continuation-token",
            "delimiter",
            "encoding-type",
            "fetch-owner",
            "list-type",
            "max-keys",
            "prefix",
            "start-after",
        ],
    }
}

/// The conditions that S3 has for an operation.
fn conditions(operation: Operation) -> &'static [&'static str] {
    match operation {
        GetObject | HeadObject => {
            &["if-match", "if-none-match", "if-modified-since", "if-unmodified-since"]
        }
        PutObject | CompleteMultipartUpload => &["if-match", "if-none-match"],
        DeleteObject => &["if-match"],
        _ => &[],
    }
}

/// Whether XML 1.0 can carry it: <https://www.w3.org/TR/xml/#charsets>.
fn is_xml(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='\u{FFFD}' | '\u{10000}'..)
}

/// Refuses parameters, headers and conditions that seal doesn't know, as ignoring one could change what a
/// request means. Answers the headers to pass on.
pub fn check(
    operation: Operation,
    target: &Target,
    headers: &HeaderMap,
) -> Result<HeaderMap, Error> {
    let known = parameters(operation);
    if let Some(name) = target.parameters().find(|name| !known.contains(name)) {
        return Err(unsupported(format!("the query parameter {name}")));
    }
    let name = &target.name;
    if !name.is_empty() && name.trim().is_empty() {
        // Many readers of XML would drop it from a list.
        return Err(invalid("the object's name is blank"));
    }
    if matches!(operation, PutObject | CreateMultipartUpload) && !name.chars().all(is_xml) {
        // Stores may take it, but then no list that has the object can be read.
        return Err(invalid("the object's name has a character that XML can't carry"));
    }
    let mut passed_on = HeaderMap::new();
    for (name, value) in headers {
        let is_known = match name.as_str() {
            // `signature` and `store` handle them.
            "x-amz-date" | "x-amz-content-sha256" => continue,
            "x-amz-bypass-governance-retention" => {
                matches!(operation, DeleteObject | AbortMultipartUpload | DeleteBucket)
            }
            "x-amz-bucket-object-lock-enabled" => operation == CreateBucket,
            "content-md5" => false,
            "content-encoding" => {
                let value = value.to_str().unwrap_or("").to_ascii_lowercase();
                !value.contains("aws-chunked")
            }
            "cache-control"
            | "content-disposition"
            | "content-language"
            | "content-type"
            | "expires" => true,
            // Stores may ignore an empty one.
            name if name.starts_with("if-") => {
                !value.is_empty() && conditions(operation).contains(&name)
            }
            name if name.starts_with("x-amz-") => name.starts_with("x-amz-meta-"),
            _ => continue,
        };
        if !is_known {
            return Err(unsupported(format!("the header {name}")));
        }
        passed_on.insert(name, value.clone());
    }
    Ok(passed_on)
}

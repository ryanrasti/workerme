//! Which requests seal accepts.

use hyper::{HeaderMap, Method};

use crate::error::{Error, invalid, unsupported};
use crate::request::Place::{self, *};
use crate::request::Target;
use Operation::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    PutObject,
    GetObject,
    HeadObject,
    DeleteObject,
    CreateBucket,
    DeleteBucket,
    HeadBucket,
    CreateMultipartUpload,
    UploadPart,
    CompleteMultipartUpload,
    AbortMultipartUpload,
    ListParts,
    ListObjectsV2,
}

/// A method and a place, and the parameters that a request must have and may have. `uploads=` must be empty, and
/// others that must be there must not.
struct Shape(Operation, Method, Place, &'static [&'static str], &'static [&'static str]);

const LIST: &[&str] = &[
    "continuation-token",
    "delimiter",
    "encoding-type",
    "fetch-owner",
    "max-keys",
    "prefix",
    "start-after",
];

/// All the requests that seal has.
static SHAPES: [Shape; 14] = [
    Shape(PutObject, Method::PUT, Object, &[], &[]),
    Shape(GetObject, Method::GET, Object, &[], &[]),
    Shape(HeadObject, Method::HEAD, Object, &[], &[]),
    Shape(DeleteObject, Method::DELETE, Object, &[], &[]),
    Shape(CreateBucket, Method::PUT, Bucket, &[], &[]),
    Shape(DeleteBucket, Method::DELETE, Bucket, &[], &[]),
    Shape(HeadBucket, Method::HEAD, Bucket, &[], &[]),
    Shape(CreateMultipartUpload, Method::POST, Object, &["uploads="], &[]),
    Shape(UploadPart, Method::PUT, Object, &["partNumber", "uploadId"], &[]),
    Shape(CompleteMultipartUpload, Method::POST, Object, &["uploadId"], &[]),
    Shape(AbortMultipartUpload, Method::DELETE, Object, &["uploadId"], &[]),
    Shape(ListParts, Method::GET, Object, &["uploadId"], &["max-parts", "part-number-marker"]),
    Shape(ListObjectsV2, Method::GET, Bucket, &["list-type=2"], LIST),
    // workerd lists so.
    Shape(ListObjectsV2, Method::GET, Nameless, &["list-type=2"], LIST),
];

/// Whether a parameter is the one that a shape must have.
fn is(required: &str, name: &str, value: &str) -> bool {
    match required.split_once('=') {
        Some((n, v)) => (n, v) == (name, value),
        None => required == name && !value.is_empty(),
    }
}

/// The operation that a request is exactly.
pub fn operation(method: &Method, target: &Target, has_body: bool) -> Result<Operation, Error> {
    let query = target.query();
    let found = SHAPES.iter().find(|Shape(_, m, place, required, optional)| {
        let has = |r: &&str| query.iter().any(|(name, value)| is(r, name, value));
        let is_known = |(name, value): &(String, String)| {
            optional.contains(&&**name) || required.iter().any(|r| is(r, name, value))
        };
        (m, *place) == (method, target.place)
            && required.iter().all(has)
            && query.iter().all(is_known)
    });
    let &Shape(operation, ..) = found.ok_or_else(|| {
        let names: Vec<_> = query.iter().map(|(name, _)| name).collect();
        unsupported(format!("{method} ({:?}) with the parameters {names:?}", target.place))
    })?;
    if has_body && !matches!(operation, PutObject | UploadPart | CompleteMultipartUpload) {
        return Err(unsupported(format!("a body for {operation:?}")));
    }
    Ok(operation)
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

/// Refuses names, headers and conditions that seal doesn't know, as ignoring one could change what a request
/// means. Answers the headers to pass on.
pub fn check(
    operation: Operation,
    target: &Target,
    headers: &HeaderMap,
) -> Result<HeaderMap, Error> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operations() {
        let operation = |method: &str, url: &str, has_body| {
            let target = Target::parse(&url.parse().unwrap()).unwrap();
            operation(&method.parse().unwrap(), &target, has_body).ok()
        };
        for (method, url, want) in [
            ("PUT", "/b/x", PutObject),
            ("PUT", "/b/x?x-id=UploadPart", PutObject),
            ("PUT", "/b/x?partNumber=1&uploadId=a", UploadPart),
            ("POST", "/b/x?uploadId=a", CompleteMultipartUpload),
        ] {
            assert_eq!(operation(method, url, true), Some(want), "{method} {url}");
        }
        for (method, url, want) in [
            ("GET", "/b/x", GetObject),
            ("HEAD", "/b/x", HeadObject),
            ("DELETE", "/b/x", DeleteObject),
            ("PUT", "/b", CreateBucket),
            ("DELETE", "/b", DeleteBucket),
            ("HEAD", "/b", HeadBucket),
            ("POST", "/b/x?uploads", CreateMultipartUpload),
            ("DELETE", "/b/x?uploadId=a", AbortMultipartUpload),
            ("GET", "/b/x?uploadId=a&max-parts=1", ListParts),
            ("GET", "/b?list-type=2", ListObjectsV2),
            ("GET", "/b/?prefix=&list-type=2", ListObjectsV2),
        ] {
            assert_eq!(operation(method, url, false), Some(want), "{method} {url}");
            assert_eq!(operation(method, url, true), None, "{method} {url} with a body");
        }
        for (method, url) in [
            ("GET", "/"),
            ("PUT", "//x"),
            ("PUT", "/b/"),
            ("DELETE", "/b/"),
            ("HEAD", "/b/"),
            ("GET", "/b"),
            ("GET", "/b?list-type=1"),
            ("GET", "/b?list-type=2&acl"),
            ("GET", "/b/x?list-type=2"),
            ("PUT", "/b/x?acl"),
            ("PUT", "/b/x?partNumber=1"),
            ("PUT", "/b/x?uploadId=a"),
            ("PUT", "/b/x?partNumber=1&uploadId"),
            ("PUT", "/b?uploads"),
            ("POST", "/b/x"),
            ("POST", "/b/x?uploads=1"),
            ("POST", "/b/x?uploads&uploadId=a"),
            ("POST", "/b?delete"),
            ("DELETE", "/b/x?uploadId="),
            ("PATCH", "/b/x"),
            ("put", "/b/x"),
        ] {
            assert_eq!(operation(method, url, false), None, "{method} {url}");
        }
    }
}

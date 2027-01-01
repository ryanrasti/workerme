//! What a request asks for, by its method and URL.

use std::ops;

use hyper::{HeaderMap, Method, StatusCode, Uri, header};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

use crate::error::{Error, invalid, unsupported};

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

/// A path-style URL, `/<bucket>[/<object's name>][?<query>]`. Both the client's signature and the request to
/// the store have the same path, as no other spelling of it is accepted.
#[derive(Clone, Debug)]
pub struct Target {
    path: String,
    /// Decoded, and each name once.
    query: Vec<(String, String)>,
    has_bucket: bool,
    /// Decoded, and empty for a bucket. An object's blocks are bound to it.
    pub name: String,
}

/// SigV4's encoding.
const ESCAPED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
const ESCAPED_IN_PATH: &AsciiSet = &ESCAPED.remove(b'/');

fn bad_url() -> Error {
    let why = "The specified URI couldn't be parsed.";
    Error::new(StatusCode::BAD_REQUEST, "InvalidURI", why)
}

fn decode(text: &str, escaped: &'static AsciiSet) -> Result<String, Error> {
    let decoded = percent_decode_str(text).decode_utf8().map_err(|_| bad_url())?;
    if utf8_percent_encode(&decoded, escaped).to_string() != text {
        return Err(bad_url());
    }
    Ok(decoded.into())
}

impl Target {
    pub fn parse(uri: &Uri) -> Result<Self, Error> {
        let path = decode(uri.path(), ESCAPED_IN_PATH)?;
        if path.split('/').any(|segment| matches!(segment, "." | "..")) {
            return Err(bad_url());
        }
        let mut query = Vec::<(String, String)>::new();
        for pair in uri.query().unwrap_or_default().split('&').filter(|pair| !pair.is_empty()) {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let (name, value) = (decode(name, ESCAPED)?, decode(value, ESCAPED)?);
            if query.iter().any(|(earlier, _)| *earlier == name) {
                return Err(bad_url());
            }
            query.push((name, value));
        }
        // SDKs name the operation in `x-id`, which has no effect.
        query.retain(|(name, _)| name != "x-id");

        let path_and_slash = path.strip_prefix('/').ok_or_else(bad_url)?;
        let (bucket, name) = path_and_slash.split_once('/').unwrap_or((path_and_slash, ""));
        let has_bucket = !bucket.is_empty();
        Ok(Self { path: uri.path().to_owned(), query, has_bucket, name: name.to_owned() })
    }

    /// Only parameters that `access` knows for it may follow: some make it another operation.
    pub fn operation(&self, method: &Method) -> Result<Operation, Error> {
        use Operation::*;
        let has = |name| self.get(name).is_some();
        if !self.has_bucket {
            return Err(unsupported("requests without a bucket"));
        }
        let is_object = !self.name.is_empty();
        Ok(match (method.as_str(), is_object) {
            ("PUT", true) if has("uploadId") || has("partNumber") => UploadPart,
            ("PUT", true) => PutObject,
            ("GET", true) if has("uploadId") => ListParts,
            ("GET", true) => GetObject,
            ("HEAD", true) => HeadObject,
            ("DELETE", true) if has("uploadId") => AbortMultipartUpload,
            ("DELETE", true) => DeleteObject,
            ("POST", true) if has("uploads") => CreateMultipartUpload,
            ("POST", true) if has("uploadId") => CompleteMultipartUpload,
            ("GET", false) if self.get("list-type") == Some("2") => ListObjectsV2,
            ("PUT", false) => CreateBucket,
            ("DELETE", false) => DeleteBucket,
            ("HEAD", false) => HeadBucket,
            _ => return Err(unsupported("this operation")),
        })
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(n, _)| n == name).map(|(_, value)| value.as_str())
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.query.retain(|(n, _)| n != name);
        self.query.push((name.to_owned(), value.to_owned()));
    }

    pub fn parameters(&self) -> impl Iterator<Item = &str> {
        self.query.iter().map(|(name, _)| name.as_str())
    }

    /// The path and query, encoded.
    pub fn encoded(&self) -> String {
        let mut url = self.path.clone();
        for (i, (name, value)) in self.query.iter().enumerate() {
            let encode = |text| utf8_percent_encode(text, ESCAPED);
            url += if i == 0 { "?" } else { "&" };
            url += &format!("{}={}", encode(name), encode(value));
        }
        url
    }
}

/// The `Range` header, of the plaintext.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    /// `last` is included.
    From { first: u64, last: Option<u64> },
    /// The last bytes, this many.
    Suffix(u64),
}

impl Range {
    pub fn parse(headers: &HeaderMap) -> Result<Option<Self>, Error> {
        let Some(value) = headers.get(header::RANGE) else { return Ok(None) };
        let range = value.to_str().ok().and_then(Self::from_value);
        range.map(Some).ok_or_else(|| invalid("malformed Range, or several"))
    }

    fn from_value(value: &str) -> Option<Self> {
        let number = |digits: &str| {
            let is_number = !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit());
            // Past any object's end, however large.
            is_number.then(|| digits.parse().unwrap_or(u64::MAX))
        };
        let (first, last) = value.strip_prefix("bytes=")?.split_once('-')?;
        if first.is_empty() {
            return Some(Self::Suffix(number(last)?));
        }
        let first = number(first)?;
        let last = if last.is_empty() { None } else { Some(number(last)?) };
        let is_backwards = last.is_some_and(|last| last < first);
        (!is_backwards).then_some(Self::From { first, last })
    }

    /// What it asks for, of an object of `size` bytes. Never empty.
    pub fn of(self, size: u64) -> Result<ops::Range<u64>, Error> {
        let wanted = match self {
            Self::From { first, last } => {
                first..last.map_or(size, |last| last.saturating_add(1).min(size))
            }
            Self::Suffix(length) => size.saturating_sub(length)..size,
        };
        if wanted.is_empty() {
            let status = StatusCode::RANGE_NOT_SATISFIABLE;
            return Err(Error::new(status, "InvalidRange", "the range has none of the object"));
        }
        Ok(wanted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(url: &str) -> Result<Target, Error> {
        Target::parse(&url.parse().unwrap())
    }

    #[test]
    fn urls() {
        let target = parse("/b/a/b%20d%2B%C3%A9?prefix=a%2Fb&uploads&x-id=X").unwrap();
        assert_eq!(target.name, "a/b d+é");
        assert_eq!(target.encoded(), "/b/a/b%20d%2B%C3%A9?prefix=a%2Fb&uploads=");
        assert_eq!(parse("/b").unwrap().name, "");
        assert_eq!(parse("/b/").unwrap().name, "");
        assert_eq!(parse("/b//x/").unwrap().name, "/x/");
        assert_eq!(parse("http://host/b/x").unwrap().name, "x");
    }

    #[test]
    fn operations() {
        let operation = |method, url| parse(url).unwrap().operation(&method).ok();
        assert_eq!(operation(Method::PUT, "/b/x?acl"), Some(Operation::PutObject));
        assert_eq!(operation(Method::PUT, "/b/x?partNumber=1"), Some(Operation::UploadPart));
        assert_eq!(operation(Method::POST, "/b/x?uploads"), Some(Operation::CreateMultipartUpload));
        assert_eq!(operation(Method::GET, "/b?list-type=2"), Some(Operation::ListObjectsV2));
        for (method, url) in [
            (Method::GET, "/"),
            (Method::GET, "//x"),
            (Method::GET, "/b"),
            (Method::GET, "/b?list-type=1"),
            (Method::POST, "/b?delete"),
            (Method::POST, "/b/x"),
            (Method::PATCH, "/b/x"),
        ] {
            assert_eq!(operation(method, url), None, "{url}");
        }
    }

    #[test]
    fn refuses_other_spellings() {
        for url in [
            "/b/a%2Fb",
            "/b/%c3%a9",
            "/b/%61",
            "/b/a+b",
            "/b/a:b",
            "/b/%",
            "/b/%zz",
            "/b/%FF",
            "/b/.",
            "/b/../c/x",
            "/b/a/./x",
            "/../b/x",
            "/b/%2E%2E/x",
            "/b?prefix=a/b",
            "/b?prefix=a+b",
            "/b?prefix=a%2fb",
            "/b?prefix=a=b",
            "/b?prefix=%FF",
            "/b?%70refix=a",
            "/b?prefix=a&prefix=a",
            "/b?x-id=a&x-id=b",
            "*",
            "host:80",
        ] {
            assert!(parse(url).is_err(), "{url}");
        }
    }

    #[test]
    fn ranges() {
        let of = |value, size| {
            let wanted = Range::from_value(value).expect(value).of(size).ok()?;
            Some((wanted.start, wanted.end))
        };
        assert_eq!(of("bytes=0-0", 10), Some((0, 1)));
        assert_eq!(of("bytes=5-", 10), Some((5, 10)));
        assert_eq!(of("bytes=5-99999999999999999999", 10), Some((5, 10)));
        assert_eq!(of("bytes=-3", 10), Some((7, 10)));
        assert_eq!(of("bytes=-30", 10), Some((0, 10)));
        for (value, size) in [("bytes=10-", 10), ("bytes=-0", 10), ("bytes=0-", 0), ("bytes=-1", 0)]
        {
            assert_eq!(of(value, size), None, "{value}");
        }
        for value in
            ["", "bytes=", "bytes=-", "bytes=5-4", "bytes=+1-2", "items=1-2", "bytes=1-2,4-5"]
        {
            assert_eq!(Range::from_value(value), None, "{value}");
        }
    }
}

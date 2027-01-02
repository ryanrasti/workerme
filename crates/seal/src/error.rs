//! The errors that seal itself answers, in S3's format.

use bytes::Bytes;
use hyper::StatusCode;

use crate::object;
use crate::xml::{Document, Failure};

#[derive(Debug)]
pub struct Error {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl Error {
    pub fn new(status: StatusCode, code: &'static str, message: impl ToString) -> Self {
        Self { status, code, message: message.to_string() }
    }

    pub fn xml(self) -> Bytes {
        let failure = Failure { code: self.code.to_owned(), message: Some(self.message) };
        Document::Error(failure).write()
    }
}

/// The request is wrong.
pub fn invalid(error: impl ToString) -> Error {
    Error::new(StatusCode::BAD_REQUEST, "InvalidRequest", error)
}

/// The request isn't signed as it must be.
pub fn denied(why: impl ToString) -> Error {
    Error::new(StatusCode::FORBIDDEN, "AccessDenied", why)
}

pub fn unsupported(what: impl ToString) -> Error {
    Error::new(StatusCode::NOT_IMPLEMENTED, "NotImplemented", what)
}

/// The store's data isn't what seal wrote.
pub fn corrupt(error: object::Error) -> Error {
    eprintln!("the store's data: {error}");
    Error::new(StatusCode::INTERNAL_SERVER_ERROR, "InternalError", error)
}

/// The store gave no usable answer, so whether the request had any effect isn't known.
pub fn unavailable(error: impl ToString) -> Error {
    Error::new(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", error)
}

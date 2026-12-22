use std::convert::Infallible;

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderValue};
use hyper::{Response, StatusCode};
use serde::Serialize;
use serde_json::json;

pub type Reply = Response<BoxBody<Bytes, Infallible>>;

pub fn json(status: StatusCode, body: &impl Serialize) -> Reply {
    let text = serde_json::to_vec(body).expect("a reply body is plain JSON");
    let mut reply = Response::new(Full::new(text.into()).boxed());
    *reply.status_mut() = status;
    reply
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    reply
}

pub fn error(status: StatusCode, why: &str) -> Reply {
    json(status, &json!({ "error": why }))
}

/// Bytes only this viewer may keep, and not for later.
pub fn private(kind: &str, bytes: Vec<u8>) -> Reply {
    let Ok(kind) = HeaderValue::from_str(kind) else {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "that file names no usable type",
        );
    };
    let mut reply = Response::new(Full::new(bytes.into()).boxed());
    let headers = reply.headers_mut();
    headers.insert(CONTENT_TYPE, kind);
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    reply
}

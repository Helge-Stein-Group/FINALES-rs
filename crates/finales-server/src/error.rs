//! Errors as the HTTP API reports them.

use crate::store::StoreError;
use finales_core::{obj, Json, JsonError};
use std::fmt;

/// An error with the HTTP status it maps to. The body is `{"detail": …}`,
/// the shape FastAPI gives FINALES2's errors.
#[derive(Clone, Debug, PartialEq)]
pub struct ApiError {
    pub status: u16,
    pub detail: Json,
}

impl ApiError {
    pub fn new(status: u16, message: impl Into<String>) -> ApiError {
        ApiError { status, detail: Json::Str(message.into()) }
    }

    /// The request was understood but cannot be carried out (FINALES2's
    /// `ValueError`).
    pub fn bad_request(message: impl Into<String>) -> ApiError {
        ApiError::new(400, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> ApiError {
        ApiError::new(401, message)
    }

    pub fn forbidden(message: impl Into<String>) -> ApiError {
        ApiError::new(403, message)
    }

    pub fn not_found(message: impl Into<String>) -> ApiError {
        ApiError::new(404, message)
    }

    pub fn conflict(message: impl Into<String>) -> ApiError {
        ApiError::new(409, message)
    }

    pub fn internal(message: impl Into<String>) -> ApiError {
        ApiError::new(500, message)
    }

    /// The request body or query has the wrong shape. Mirrors FastAPI's
    /// validation errors: a list of `{loc, msg, type}`.
    pub fn invalid(location: &[&str], message: impl Into<String>) -> ApiError {
        let entry = obj! { "loc" => location.to_vec(), "msg" => message.into(), "type" => "value_error" };
        ApiError { status: 422, detail: Json::Arr(vec![entry]) }
    }

    pub fn message(&self) -> String {
        match &self.detail {
            Json::Str(s) => s.clone(),
            Json::Arr(items) => items
                .iter()
                .map(|i| {
                    let location: Vec<&str> =
                        i["loc"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
                    format!("{}: {}", location.join("."), i["msg"].as_str().unwrap_or_default())
                })
                .collect::<Vec<_>>()
                .join("; "),
            other => other.to_compact(),
        }
    }

    pub fn body(&self) -> Json {
        obj! { "detail" => self.detail }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.status, self.message())
    }
}

impl std::error::Error for ApiError {}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> ApiError {
        ApiError::internal(format!("the store failed: {e}"))
    }
}

/// A body that decoded as JSON but not as the expected structure.
pub fn body_error(e: JsonError) -> ApiError {
    let mut location = vec!["body"];
    location.extend(e.path.iter().map(String::as_str));
    ApiError::invalid(&location, e.message.clone())
}

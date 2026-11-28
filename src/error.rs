//! Error Module
//!
//! Provides error types and Result alias for the framework.

use bytes::Bytes;
use thiserror::Error;

/// Normalize HTTP error status codes: invalid codes or non-error codes (< 400)
/// safely default to `500` so a failed `?` never returns `200 OK`.
#[inline]
fn normalize_error_status(status: u16) -> u16 {
    match hyper::StatusCode::from_u16(status) {
        Ok(code) if code.as_u16() >= 400 => code.as_u16(),
        _ => 500,
    }
}

/// Custom error type for Nitrox
#[derive(Error, Debug)]
pub enum Error {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("HTTP error: {0}")]
    Http(#[from] hyper::Error),

    #[error("HTTP error: {0}")]
    HyperHttp(#[from] hyper::http::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Database error: {0}")]
    Database(String),

    #[error("Validation error: {0}")]
    Validation(String),

    #[error("Not found: {0}")]
    NotFound(String),

    #[error("Unauthorized: {0}")]
    Unauthorized(String),

    #[error("Forbidden: {0}")]
    Forbidden(String),

    #[error("Bad request: {0}")]
    BadRequest(String),

    #[error("Internal error: {0}")]
    Internal(String),

    #[error("Parse error: {0}")]
    ParseError(String),

    #[error("{0}")]
    Custom(String),

    #[error("{0}")]
    External(#[from] anyhow::Error),

    #[error("{internal}")]
    HttpStatus {
        status: u16,
        internal: String,
        public_message: Option<String>,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// HTTP status code associated with this error.
    pub fn status_code(&self) -> u16 {
        match self {
            Error::NotFound(_) => 404,
            Error::Unauthorized(_) => 401,
            Error::Forbidden(_) => 403,
            Error::BadRequest(_) | Error::Validation(_) | Error::ParseError(_) => 400,
            Error::HttpStatus { status, .. } => normalize_error_status(*status),
            _ => 500,
        }
    }

    /// Safe client-facing error message.
    ///
    /// Never exposes raw internal error strings (`Display` / `to_string()`) unless the
    /// caller intentionally supplied an explicit message via `.or_nitrox_error_message(...)`.
    pub fn public_message(&self) -> &str {
        if let Error::HttpStatus {
            public_message: Some(msg),
            ..
        } = self
        {
            return msg.as_str();
        }

        hyper::StatusCode::from_u16(self.status_code())
            .ok()
            .and_then(|code| code.canonical_reason())
            .unwrap_or("Internal Server Error")
    }

    /// Create an error with a specific HTTP status code (`>= 400`, clamped to `500` otherwise).
    ///
    /// `internal` is preserved for server logs and `app.on_error`, while the default
    /// client response uses only the canonical HTTP reason phrase.
    pub fn from_status(status: u16, internal: impl Into<String>) -> Self {
        Error::HttpStatus {
            status: normalize_error_status(status),
            internal: internal.into(),
            public_message: None,
        }
    }

    /// Create an error with a specific HTTP status code and an explicit client-facing message.
    pub fn from_status_with_public_message(
        status: u16,
        internal: impl Into<String>,
        public_message: impl Into<String>,
    ) -> Self {
        Error::HttpStatus {
            status: normalize_error_status(status),
            internal: internal.into(),
            public_message: Some(public_message.into()),
        }
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Error::NotFound(msg.into())
    }
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Error::BadRequest(msg.into())
    }
    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Error::Unauthorized(msg.into())
    }
    pub fn forbidden(msg: impl Into<String>) -> Self {
        Error::Forbidden(msg.into())
    }
    pub fn database(msg: impl Into<String>) -> Self {
        Error::Database(msg.into())
    }
}

/// Extension trait adding `.or_nitrox_error(status)` and `.or_nitrox_error_message(status, msg)`
/// to both `Result<T, E>` and `Option<T>`.
///
/// Re-exported in `nitrox::prelude::*`.
pub trait NitroxResultExt<T> {
    /// Convert any `Err(e)` or `None` into a Nitrox [`Error`] with the given HTTP status code.
    ///
    /// On `Err(e)`, the full `e` is preserved for server logs and `app.on_error`, while
    /// the default HTTP response returns only a safe generic status message.
    fn or_nitrox_error(self, status: u16) -> Result<T>;

    /// Convert any `Err(e)` or `None` into a Nitrox [`Error`] with an intentional
    /// client-facing message while keeping the original `e` in server logs / `app.on_error`.
    fn or_nitrox_error_message(self, status: u16, message: impl Into<String>) -> Result<T>;
}

impl<T, E: std::fmt::Display> NitroxResultExt<T> for std::result::Result<T, E> {
    #[inline]
    fn or_nitrox_error(self, status: u16) -> Result<T> {
        self.map_err(|e| Error::from_status(status, e.to_string()))
    }

    #[inline]
    fn or_nitrox_error_message(self, status: u16, message: impl Into<String>) -> Result<T> {
        self.map_err(|e| {
            let public_msg = message.into();
            let internal = format!("{}: {}", public_msg, e);
            Error::from_status_with_public_message(status, internal, public_msg)
        })
    }
}

impl<T> NitroxResultExt<T> for Option<T> {
    #[inline]
    fn or_nitrox_error(self, status: u16) -> Result<T> {
        let code = normalize_error_status(status);
        self.ok_or_else(|| Error::from_status(code, format!("Missing value (HTTP {})", code)))
    }

    #[inline]
    fn or_nitrox_error_message(self, status: u16, message: impl Into<String>) -> Result<T> {
        self.ok_or_else(|| {
            let public_msg = message.into();
            Error::from_status_with_public_message(status, public_msg.clone(), public_msg)
        })
    }
}

impl From<Error> for crate::response::Response {
    fn from(error: Error) -> Self {
        let status = error.status_code();

        let res = crate::response::Response::new().status(status);
        let res = match &error {
            Error::HttpStatus {
                public_message: Some(msg),
                ..
            } => res.json(serde_json::json!({ "error": msg })),
            _ => match status {
                400 => res.with_static_json(Bytes::from_static(br#"{"error":"Bad Request"}"#)),
                401 => res.with_static_json(Bytes::from_static(br#"{"error":"Unauthorized"}"#)),
                403 => res.with_static_json(Bytes::from_static(br#"{"error":"Forbidden"}"#)),
                404 => res.with_static_json(Bytes::from_static(br#"{"error":"Not Found"}"#)),
                500 => res.with_static_json(Bytes::from_static(
                    br#"{"error":"Internal Server Error"}"#,
                )),
                _ => res.json(serde_json::json!({ "error": error.public_message() })),
            },
        };

        res.with_error(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_or_nitrox_error_sanitizes_client_body_and_preserves_internal() {
        let db_err: std::result::Result<(), &str> =
            Err("password auth failed for user admin@10.0.1.5:5432");
        let err = db_err.or_nitrox_error(500).unwrap_err();

        assert_eq!(err.status_code(), 500);
        assert_eq!(err.public_message(), "Internal Server Error");
        assert!(err.to_string().contains("10.0.1.5:5432"));

        let res: crate::response::Response = err.into();
        assert_eq!(res.get_status().as_u16(), 500);
        assert_eq!(
            std::str::from_utf8(res.get_body()).unwrap(),
            r#"{"error":"Internal Server Error"}"#
        );
    }

    #[test]
    fn test_or_nitrox_error_message_exposes_only_explicit_message() {
        let parse_err: std::result::Result<u32, _> = "abc".parse::<u32>();
        let err = parse_err
            .or_nitrox_error_message(400, "Age must be a valid number")
            .unwrap_err();

        assert_eq!(err.status_code(), 400);
        assert_eq!(err.public_message(), "Age must be a valid number");
        // Internal diagnostic still retains underlying ParseIntError
        assert!(err.to_string().contains("Age must be a valid number:"));

        let res: crate::response::Response = err.into();
        assert_eq!(res.get_status().as_u16(), 400);
        assert_eq!(
            std::str::from_utf8(res.get_body()).unwrap(),
            r#"{"error":"Age must be a valid number"}"#
        );
    }

    #[test]
    fn test_or_nitrox_error_on_option_and_status_clamping() {
        let missing: Option<u32> = None;
        let err_404 = missing.or_nitrox_error(404).unwrap_err();
        assert_eq!(err_404.status_code(), 404);
        assert_eq!(err_404.public_message(), "Not Found");

        let err_409 = None::<u32>.or_nitrox_error(409).unwrap_err();
        assert_eq!(err_409.status_code(), 409);
        assert_eq!(err_409.public_message(), "Conflict");

        let custom_opt = None::<u32>
            .or_nitrox_error_message(404, "User not found")
            .unwrap_err();
        assert_eq!(custom_opt.status_code(), 404);
        assert_eq!(custom_opt.public_message(), "User not found");

        // Invalid or non-error codes (< 400) clamp safely to 500
        assert_eq!(None::<u32>.or_nitrox_error(200).unwrap_err().status_code(), 500);
        assert_eq!(None::<u32>.or_nitrox_error(9999).unwrap_err().status_code(), 500);
    }

    #[test]
    fn test_anyhow_error_converts_via_question_mark_and_masks_internals() {
        fn failing_service() -> anyhow::Result<()> {
            anyhow::bail!("secret redis connection string leaked")
        }

        fn wrapper() -> Result<()> {
            failing_service()?;
            Ok(())
        }

        let err = wrapper().unwrap_err();
        assert_eq!(err.status_code(), 500);
        assert_eq!(err.public_message(), "Internal Server Error");
        assert!(err.to_string().contains("secret redis connection string leaked"));
    }
}

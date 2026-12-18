//! Response Module
//!
//! Provides the Response struct similar to Express's res object.

use bytes::Bytes;
use http_body_util::Full;
use hyper::{header, HeaderMap, StatusCode};
use serde::Serialize;

/// Response struct similar to Express's res object
pub struct Response {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
    pub(crate) error: Option<Box<crate::error::Error>>,
}

impl Response {
    /// Create a new Response with default values
    pub fn new() -> Self {
        Self {
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            body: Bytes::new(),
            error: None,
        }
    }

    /// Set the HTTP status code
    ///
    /// # Example
    ///
    /// ```rust
    /// use nitrox::{Response, response::CookieOptions};
    ///
    /// let res = Response::new().status(201);
    /// ```
    pub fn status(mut self, code: u16) -> Self {
        self.status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        self
    }

    /// Set a response header
    ///
    /// # Example
    ///
    /// ```rust
    /// use nitrox::{Response, response::CookieOptions};
    ///
    /// let res = Response::new()
    ///     .header("X-Custom-Header", "value");
    /// ```
    pub fn header(mut self, name: &str, value: &str) -> Self {
        if let Ok(name) = header::HeaderName::from_bytes(name.as_bytes()) {
            if let Ok(value) = header::HeaderValue::from_str(value) {
                self.headers.insert(name, value);
            }
        }
        self
    }

    /// Set the Content-Type header
    pub fn content_type(self, content_type: &str) -> Self {
        self.header("content-type", content_type)
    }

    /// Send a plain text response
    ///
    /// # Example
    ///
    /// ```rust
    /// use nitrox::{Response, response::CookieOptions};
    ///
    /// let res = Response::new().send("Hello, World!");
    /// ```
    pub fn send(mut self, body: impl Into<String>) -> Self {
        let body_string = body.into();
        self.body = Bytes::from(body_string);
        if !self.headers.contains_key(header::CONTENT_TYPE) {
            self = self.content_type("text/plain; charset=utf-8");
        }
        self
    }

    /// Send raw bytes as response body
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use nitrox::{Response, response::CookieOptions};
    ///
    /// let res = Response::new()
    ///     .header("Content-Type", "image/png")
    ///     .send_bytes(image_bytes);
    /// ```
    pub fn send_bytes(mut self, body: Vec<u8>) -> Self {
        self.body = Bytes::from(body);
        self
    }

    /// Send a JSON response
    ///
    /// # Example
    ///
    /// ```rust
    /// use nitrox::{Response, response::CookieOptions};
    /// use serde_json::json;
    ///
    /// let res = Response::new().json(json!({ "message": "Hello" }));
    /// ```
    pub fn json<T: Serialize>(mut self, data: T) -> Self {
        match serde_json::to_vec(&data) {
            Ok(json_bytes) => {
                self.body = Bytes::from(json_bytes);
                self = self.content_type("application/json; charset=utf-8");
            }
            Err(e) => {
                self.status = StatusCode::INTERNAL_SERVER_ERROR;
                self.body = Bytes::from_static(br#"{"error":"Internal Server Error"}"#);
                self = self.content_type("application/json; charset=utf-8");
                self.error = Some(Box::new(crate::error::Error::Internal(format!(
                    "JSON serialization error: {}",
                    e
                ))));
            }
        }
        self
    }

    /// Send an HTML response
    ///
    /// # Example
    ///
    /// ```rust
    /// use nitrox::{Response, response::CookieOptions};
    ///
    /// let res = Response::new().html("<h1>Hello, World!</h1>");
    /// ```
    pub fn html(mut self, html: impl Into<String>) -> Self {
        self.body = Bytes::from(html.into());
        self.content_type("text/html; charset=utf-8")
    }

    /// Send a redirect response
    ///
    /// # Example
    ///
    /// ```rust
    /// use nitrox::{Response, response::CookieOptions};
    ///
    /// let res = Response::new().redirect("/login");
    /// ```
    pub fn redirect(self, url: &str) -> Self {
        self.status(302).header("location", url)
    }

    /// Send a permanent redirect response (301)
    pub fn redirect_permanent(self, url: &str) -> Self {
        self.status(301).header("location", url)
    }

    /// Send a 404 Not Found response
    pub fn not_found(self) -> Self {
        self.status(404)
            .json(serde_json::json!({ "error": "Not Found" }))
    }

    /// Send a 400 Bad Request response
    pub fn bad_request(self, message: &str) -> Self {
        self.status(400)
            .json(serde_json::json!({ "error": message }))
    }

    /// Send a 401 Unauthorized response
    pub fn unauthorized(self) -> Self {
        self.status(401)
            .json(serde_json::json!({ "error": "Unauthorized" }))
    }

    /// Send a 403 Forbidden response
    pub fn forbidden(self) -> Self {
        self.status(403)
            .json(serde_json::json!({ "error": "Forbidden" }))
    }

    /// Send a 500 Internal Server Error response
    pub fn internal_error(self, message: &str) -> Self {
        self.status(500)
            .json(serde_json::json!({ "error": message }))
    }

    /// Send a 201 Created response with JSON data
    pub fn created<T: Serialize>(self, data: T) -> Self {
        self.status(201).json(data)
    }

    /// Send a 204 No Content response
    pub fn no_content(mut self) -> Self {
        self.status = StatusCode::NO_CONTENT;
        self.body = Bytes::new();
        self
    }

    /// Set CORS headers for the response
    ///
    /// # Example
    ///
    /// ```rust
    /// use nitrox::{Response, response::CookieOptions};
    ///
    /// let res = Response::new()
    ///     .cors("*")
    ///     .json(serde_json::json!({ "data": "value" }));
    /// ```
    pub fn cors(self, origin: &str) -> Self {
        self.header("access-control-allow-origin", origin)
            .header(
                "access-control-allow-methods",
                "GET, POST, PUT, DELETE, PATCH, OPTIONS",
            )
            .header(
                "access-control-allow-headers",
                "Content-Type, Authorization",
            )
    }

    /// Set a cookie
    ///
    /// # Example
    ///
    /// ```rust
    /// use nitrox::{Response, response::CookieOptions};
    ///
    /// let res = Response::new()
    ///     .cookie("session", "abc123", CookieOptions::default());
    /// ```
    pub fn cookie(self, name: &str, value: &str, options: CookieOptions) -> Self {
        let mut cookie = format!("{}={}", name, value);

        if let Some(max_age) = options.max_age {
            cookie.push_str(&format!("; Max-Age={}", max_age));
        }
        if let Some(ref path) = options.path {
            cookie.push_str(&format!("; Path={}", path));
        }
        if let Some(ref domain) = options.domain {
            cookie.push_str(&format!("; Domain={}", domain));
        }
        if options.secure {
            cookie.push_str("; Secure");
        }
        if options.http_only {
            cookie.push_str("; HttpOnly");
        }
        if let Some(ref same_site) = options.same_site {
            cookie.push_str(&format!("; SameSite={}", same_site));
        }

        self.header("set-cookie", &cookie)
    }

    /// Clear a cookie
    pub fn clear_cookie(self, name: &str) -> Self {
        self.cookie(
            name,
            "",
            CookieOptions {
                max_age: Some(0),
                ..Default::default()
            },
        )
    }

    /// Convert to hyper Response with zero-copy header move and automatic content-length
    pub fn into_hyper(mut self) -> hyper::Response<Full<Bytes>> {
        if self.status != StatusCode::SWITCHING_PROTOCOLS
            && self.status != StatusCode::NO_CONTENT
            && !self.headers.contains_key(header::CONTENT_LENGTH)
        {
            self.headers.insert(
                header::CONTENT_LENGTH,
                header::HeaderValue::from(self.body.len()),
            );
        }

        let mut response = hyper::Response::new(Full::new(self.body));
        *response.status_mut() = self.status;
        *response.headers_mut() = self.headers;
        response
    }

    /// Get the current status code
    pub fn get_status(&self) -> StatusCode {
        self.status
    }

    /// Get the current headers
    pub fn get_headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// Get the current body bytes
    pub fn get_body(&self) -> &Bytes {
        &self.body
    }

    #[inline]
    pub(crate) fn with_static_json(mut self, json: Bytes) -> Self {
        self.body = json;
        self.content_type("application/json; charset=utf-8")
    }

    #[inline]
    pub(crate) fn with_error(mut self, err: crate::error::Error) -> Self {
        self.error = Some(Box::new(err));
        self
    }

    #[inline]
    pub(crate) fn take_error(&mut self) -> Option<crate::error::Error> {
        self.error.take().map(|b| *b)
    }

    /// Preserve headers set by outer middlewares (CORS, request-id, helmet, etc.)
    /// while resetting body/content-type and pre-setting status for `app.on_error`.
    pub(crate) fn prepare_for_error_handler(mut self, status: u16) -> Self {
        self.status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        self.body = Bytes::new();
        self.headers.remove(header::CONTENT_TYPE);
        self.headers.remove(header::CONTENT_LENGTH);
        self.error = None;
        self
    }
}

impl Default for Response {
    fn default() -> Self {
        Self::new()
    }
}

/// Cookie options for setting cookies
#[derive(Debug, Clone, Default)]
pub struct CookieOptions {
    pub max_age: Option<i64>,
    pub path: Option<String>,
    pub domain: Option<String>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: Option<String>,
}

impl CookieOptions {
    /// Create a new CookieOptions with sensible defaults
    pub fn new() -> Self {
        Self {
            max_age: None,
            path: Some("/".to_string()),
            domain: None,
            secure: false,
            http_only: true,
            same_site: Some("Lax".to_string()),
        }
    }

    /// Set the max age in seconds
    pub fn max_age(mut self, seconds: i64) -> Self {
        self.max_age = Some(seconds);
        self
    }

    /// Set the cookie path
    pub fn path(mut self, path: &str) -> Self {
        self.path = Some(path.to_string());
        self
    }

    /// Set the cookie domain
    pub fn domain(mut self, domain: &str) -> Self {
        self.domain = Some(domain.to_string());
        self
    }

    /// Set the secure flag
    pub fn secure(mut self, secure: bool) -> Self {
        self.secure = secure;
        self
    }

    /// Set the HttpOnly flag
    pub fn http_only(mut self, http_only: bool) -> Self {
        self.http_only = http_only;
        self
    }

    /// Set the SameSite attribute
    pub fn same_site(mut self, same_site: &str) -> Self {
        self.same_site = Some(same_site.to_string());
        self
    }
}

/// Conversion trait allowing route handlers and middlewares to return either
/// [`Response`] directly or [`Result<Response>`](crate::error::Result).
///
/// Returning `Result<Response>` enables ergonomic `?` error propagation inside
/// handlers and middlewares; `Err(err)` is automatically converted into an HTTP
/// error response via `From<Error> for Response`.
pub trait IntoResponse {
    /// Convert this value into a [`Response`].
    fn into_response(self) -> Response;
}

impl IntoResponse for Response {
    #[inline]
    fn into_response(self) -> Response {
        self
    }
}

impl IntoResponse for crate::error::Result<Response> {
    #[inline]
    fn into_response(self) -> Response {
        match self {
            Ok(res) => res,
            Err(err) => err.into(),
        }
    }
}

impl IntoResponse for crate::error::Error {
    #[inline]
    fn into_response(self) -> Response {
        self.into()
    }
}

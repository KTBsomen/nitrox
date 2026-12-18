//! Request Module
//!
//! Provides the Request struct similar to Express's req object.

use crate::error::{Error, Result};

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Body, Incoming};
use hyper::http::Extensions;
use hyper::{header::HeaderValue, HeaderMap, Method, Uri, Version};
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

/// Request struct similar to Express's `req` object.
///
/// Generic over application state `S`. Defaults to `()` for stateless applications.
/// Access shared state directly via `req.state` or `req.state()`.
#[derive(Debug)]
pub struct Request<S = ()> {
    method: Method,
    uri: Uri,
    version: Version,
    headers: HeaderMap,
    body: Bytes,
    params: HashMap<String, String>,
    query: HashMap<String, String>,
    remote_addr: SocketAddr,
    /// Shared application state wrapped in an [`Arc`].
    ///
    /// Provides lock-free access to databases, connection pools, caches,
    /// configuration, and background channels without requiring closure captures
    /// or manual controller cloning.
    pub state: Arc<S>,
    /// Request-scoped custom data / extensions map.
    extensions: Extensions,
}

impl Request<()> {
    /// Create a new Request from a hyper request with size limit protection and default unit state
    pub async fn from_hyper(
        req: hyper::Request<Incoming>,
        remote_addr: SocketAddr,
    ) -> Result<Self> {
        Self::from_hyper_with_state(req, remote_addr, Arc::new(())).await
    }

    /// Create a mock stateless request for unit testing.
    pub fn mock_stateless(method: Method, path: &str) -> Self {
        Self::mock(method, path, Arc::new(()))
    }
}

impl<S> Request<S> {
    /// Create a mock request with application state attached for unit testing.
    pub fn mock(method: Method, path: &str, state: Arc<S>) -> Self {
        let uri: Uri = path.parse().unwrap_or_default();
        let query = Self::parse_query_map(&uri);
        Self {
            method,
            uri,
            version: Version::HTTP_11,
            headers: HeaderMap::new(),
            body: Bytes::new(),
            params: HashMap::new(),
            query,
            remote_addr: "127.0.0.1:8080".parse().unwrap(),
            state,
            extensions: Extensions::new(),
        }
    }

    fn parse_query_map(uri: &Uri) -> HashMap<String, String> {
        uri.query()
            .map(|q| {
                url::form_urlencoded::parse(q.as_bytes())
                    .into_owned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Create a new Request from a hyper request with application state attached
    pub async fn from_hyper_with_state(
        req: hyper::Request<Incoming>,
        remote_addr: SocketAddr,
        state: Arc<S>,
    ) -> Result<Self> {
        let (parts, body) = req.into_parts();

        // Parse query string only if present
        let query = Self::parse_query_map(&parts.uri);

        // Fast path: if the body stream is already at EOF (e.g. GET/HEAD/empty requests),
        // skip allocating and awaiting the stream collector entirely.
        let body_bytes = if body.is_end_stream() {
            Bytes::new()
        } else {
            const MAX_BODY_SIZE: usize = 10 * 1024 * 1024;
            let limited = http_body_util::Limited::new(body, MAX_BODY_SIZE);
            limited
                .collect()
                .await
                .map_err(|e| {
                    Error::BadRequest(format!("Failed to read request body (max 10MB): {}", e))
                })?
                .to_bytes()
        };

        Ok(Self {
            method: parts.method,
            uri: parts.uri,
            version: parts.version,
            headers: parts.headers,
            body: body_bytes,
            params: HashMap::new(),
            query,
            remote_addr,
            state,
            extensions: parts.extensions,
        })
    }

    /// Access a reference to the shared application state.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use nitrox::prelude::*;
    ///
    /// struct DatabaseConfig {
    ///     connection_string: String,
    /// }
    ///
    /// let app = Nitrox::with_state(DatabaseConfig {
    ///     connection_string: "postgres://localhost/db".into(),
    /// });
    ///
    /// app.get("/status", |req, res| async move {
    ///     let conn = &req.state.connection_string;
    ///     res.json(json!({ "connected_to": conn }))
    /// });
    /// ```
    pub fn state(&self) -> &S {
        &self.state
    }

    /// Get the HTTP method
    pub fn method(&self) -> &Method {
        &self.method
    }

    /// Get the request path
    pub fn path(&self) -> &str {
        self.uri.path()
    }

    /// Get the full URI
    pub fn uri(&self) -> &Uri {
        &self.uri
    }

    /// Get the HTTP version
    pub fn version(&self) -> Version {
        self.version
    }

    /// Get the request headers
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// Get a specific header value
    pub fn get_header(&self, name: &str) -> Option<&HeaderValue> {
        self.headers.get(name)
    }

    /// Get a header value as a string
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// Get the raw body bytes
    pub fn body(&self) -> &Bytes {
        &self.body
    }

    /// Borrow the body as a UTF-8 string slice with zero heap allocations.
    pub fn body_str(&self) -> Result<&str> {
        std::str::from_utf8(&self.body)
            .map_err(|_| Error::ParseError("Invalid UTF-8 in body".to_string()))
    }

    /// Get the body as an owned String, validating UTF-8 before allocating.
    pub fn body_string(&self) -> Result<String> {
        self.body_str().map(|s| s.to_string())
    }

    /// Parse the body as JSON
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// #[derive(Deserialize)]
    /// struct CreateUser {
    ///     name: String,
    ///     email: String,
    /// }
    ///
    /// let user: CreateUser = req.json()?;
    /// ```
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body)
            .map_err(|e| Error::ParseError(format!("JSON parse error: {}", e)))
    }

    /// Get route parameters
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// // For route "/users/:id"
    /// let id = req.params().get("id");
    /// ```
    pub fn params(&self) -> &HashMap<String, String> {
        &self.params
    }

    /// Get a specific route parameter
    pub fn param(&self, name: &str) -> Option<&String> {
        self.params.get(name)
    }

    /// Set route parameters (called internally by the router)
    pub fn set_params(&mut self, params: HashMap<String, String>) {
        self.params = params;
    }

    /// Parse query parameters into a typed struct.
    ///
    /// Mirrors [`Request::json`], supporting both type inference
    /// (`let q: MyQuery = req.query()?;`) and turbofish syntax (`req.query::<MyQuery>()`).
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// #[derive(Deserialize)]
    /// struct SearchQuery {
    ///     page: Option<u32>,
    ///     q: Option<String>,
    /// }
    ///
    /// let params: SearchQuery = req.query()?;
    /// ```
    pub fn query<T: DeserializeOwned>(&self) -> Result<T> {
        let raw = self.uri.query().unwrap_or("");
        serde_qs::from_str(raw)
            .map_err(|e| Error::ParseError(format!("Query parse error: {}", e)))
    }

    /// Get all query parameters as a key-value map.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// // For URL "/users?page=1&limit=10"
    /// let page = req.query_map().get("page");
    /// ```
    pub fn query_map(&self) -> &HashMap<String, String> {
        &self.query
    }

    /// Alias for [`Request::query_map`].
    #[inline]
    pub fn queries(&self) -> &HashMap<String, String> {
        self.query_map()
    }

    /// Get a specific query parameter
    pub fn query_param(&self, name: &str) -> Option<&str> {
        self.query.get(name).map(|s| s.as_str())
    }

    /// Get the remote address of the client
    pub fn remote_addr(&self) -> SocketAddr {
        self.remote_addr
    }

    /// Get the client's IP address
    pub fn ip(&self) -> std::net::IpAddr {
        self.remote_addr.ip()
    }

    /// Check if the request accepts a specific content type
    pub fn accepts(&self, content_type: &str) -> bool {
        self.header("accept")
            .map(|accept| accept.contains(content_type))
            .unwrap_or(false)
    }

    /// Get the Content-Type header
    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    /// Check if the request is JSON
    pub fn is_json(&self) -> bool {
        self.content_type()
            .map(|ct| ct.contains("application/json"))
            .unwrap_or(false)
    }

    /// Get the Content-Length
    pub fn content_length(&self) -> Option<usize> {
        self.header("content-length").and_then(|v| v.parse().ok())
    }

    /// Get the Host header
    pub fn host(&self) -> Option<&str> {
        self.header("host")
    }

    /// Get the User-Agent header
    pub fn user_agent(&self) -> Option<&str> {
        self.header("user-agent")
    }

    /// Check if the request is a XHR request
    pub fn is_xhr(&self) -> bool {
        self.header("x-requested-with")
            .map(|v| v.eq_ignore_ascii_case("xmlhttprequest"))
            .unwrap_or(false)
    }

    /// Get the Authorization header
    pub fn authorization(&self) -> Option<&str> {
        self.header("authorization")
    }

    /// Extract Bearer token from Authorization header
    pub fn bearer_token(&self) -> Option<&str> {
        self.authorization()
            .filter(|auth| auth.starts_with("Bearer "))
            .map(|auth| &auth[7..])
    }

    // ========================================================================
    // Custom Request Data / Extensions
    // ========================================================================

    /// Attach custom data or extension to the request.
    ///
    /// Values are stored by type (`TypeId`). Calling `set` with the same type
    /// overwrites the previous value for this request.
    pub fn set<T: Clone + Send + Sync + 'static>(&mut self, val: T) -> &mut Self {
        self.extensions.insert(val);
        self
    }

    /// Verbose alias for `set`. Attaches custom data to the request.
    #[inline]
    pub fn set_custom_data<T: Clone + Send + Sync + 'static>(&mut self, val: T) -> &mut Self {
        self.set(val)
    }

    /// Retrieve an optional reference to custom data or an extension previously attached to the request.
    ///
    /// Returns `None` if the requested type has not been set.
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.extensions.get::<T>()
    }

    /// Verbose alias for `get`.
    #[inline]
    pub fn get_custom_data<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.get::<T>()
    }

    /// Retrieve an optional mutable reference to custom data or an extension.
    pub fn get_mut<T: Send + Sync + 'static>(&mut self) -> Option<&mut T> {
        self.extensions.get_mut::<T>()
    }

    /// Retrieve custom data or panic with a clear diagnostic message and the caller's exact file and line number.
    ///
    /// Use this in route handlers protected by middleware where the data is guaranteed to exist.
    #[track_caller]
    pub fn must_get<T: Send + Sync + 'static>(&self) -> &T {
        self.get::<T>().unwrap_or_else(|| {
            panic!(
                "\n[Nitrox Error] Missing request extension `{}` on route `{} {}`.\n\
                 Hint: Did you forget to attach the middleware (e.g. `get_with` / `post_with`) that calls `req.set(...)`?\n",
                std::any::type_name::<T>(),
                self.method,
                self.path()
            )
        })
    }

    /// Verbose alias for `must_get`.
    #[track_caller]
    #[inline]
    pub fn must_get_custom_data<T: Send + Sync + 'static>(&self) -> &T {
        self.must_get::<T>()
    }

    /// Retrieve a mutable reference to custom data or panic with a clear diagnostic message.
    #[track_caller]
    pub fn must_get_mut<T: Send + Sync + 'static>(&mut self) -> &mut T {
        let method = self.method.clone();
        let path = self.path().to_string();
        self.get_mut::<T>().unwrap_or_else(|| {
            panic!(
                "\n[Nitrox Error] Missing request extension `{}` on route `{} {}`.\n\
                 Hint: Did you forget to attach the middleware (e.g. `get_with` / `post_with`) that calls `req.set(...)`?\n",
                std::any::type_name::<T>(),
                method,
                path
            )
        })
    }

    /// Access the raw underlying `Extensions` map.
    pub fn extensions(&self) -> &Extensions {
        &self.extensions
    }

    /// Access a mutable reference to the raw underlying `Extensions` map.
    pub fn extensions_mut(&mut self) -> &mut Extensions {
        &mut self.extensions
    }

    /// Consume the request into owned parts for zero-copy WebSocket upgrade handoff.
    pub(crate) fn into_ws_parts(
        self,
    ) -> (
        Uri,
        HeaderMap,
        HashMap<String, String>,
        HashMap<String, String>,
        SocketAddr,
        Arc<S>,
        Extensions,
    ) {
        (
            self.uri,
            self.headers,
            self.params,
            self.query,
            self.remote_addr,
            self.state,
            self.extensions,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_body_str_and_string() {
        let req = Request {
            method: Method::POST,
            uri: "/test".parse().unwrap(),
            version: Version::HTTP_11,
            headers: HeaderMap::new(),
            body: Bytes::from_static(b"{\"hello\":\"world\"}"),
            params: HashMap::new(),
            query: HashMap::new(),
            remote_addr: "127.0.0.1:8080".parse().unwrap(),
            state: Arc::new(()),
            extensions: Extensions::new(),
        };

        assert_eq!(req.body_str().unwrap(), "{\"hello\":\"world\"}");
        assert_eq!(
            req.body_string().unwrap(),
            "{\"hello\":\"world\"}".to_string()
        );
    }

    #[test]
    fn test_invalid_utf8_body() {
        let req = Request {
            method: Method::POST,
            uri: "/test".parse().unwrap(),
            version: Version::HTTP_11,
            headers: HeaderMap::new(),
            body: Bytes::from_static(&[0xFF, 0xFE, 0xFD]),
            params: HashMap::new(),
            query: HashMap::new(),
            remote_addr: "127.0.0.1:8080".parse().unwrap(),
            state: Arc::new(()),
            extensions: Extensions::new(),
        };

        assert!(req.body_str().is_err());
        assert!(req.body_string().is_err());
    }

    #[derive(Debug, PartialEq, Clone)]
    struct TestUser {
        id: u64,
        role: String,
    }

    #[derive(Debug, PartialEq, Clone)]
    struct RequestTraceId(String);

    #[test]
    fn test_custom_data_set_get_and_separation() {
        let mut req = Request::mock_stateless(Method::GET, "/api/test");

        // Initially empty
        assert_eq!(req.get::<TestUser>(), None);
        assert_eq!(req.get_custom_data::<TestUser>(), None);

        // Set TestUser
        req.set(TestUser {
            id: 42,
            role: "admin".into(),
        });

        // Set RequestTraceId (different type, should not collide)
        req.set_custom_data(RequestTraceId("trace-123".into()));

        // Both accessible independently
        assert_eq!(
            req.get::<TestUser>(),
            Some(&TestUser {
                id: 42,
                role: "admin".into()
            })
        );
        assert_eq!(
            req.must_get::<TestUser>(),
            &TestUser {
                id: 42,
                role: "admin".into()
            }
        );
        assert_eq!(
            req.must_get_custom_data::<TestUser>(),
            &TestUser {
                id: 42,
                role: "admin".into()
            }
        );
        assert_eq!(
            req.must_get::<RequestTraceId>(),
            &RequestTraceId("trace-123".into())
        );

        // Mutable modification
        if let Some(user) = req.get_mut::<TestUser>() {
            user.role = "superadmin".into();
        }
        assert_eq!(req.must_get::<TestUser>().role, "superadmin");
    }

    #[test]
    #[should_panic(expected = "Missing request extension")]
    fn test_must_get_panics_with_missing_extension() {
        let req = Request::mock_stateless(Method::GET, "/api/users/me");
        // Should panic with rich diagnostic message
        let _ = req.must_get::<TestUser>();
    }

    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct TypedQuerySample {
        user_id: Option<String>,
        reward_amount: Option<u64>,
        verified: Option<bool>,
    }

    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct NestedFilter {
        status: String,
        min: u32,
    }

    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct ComplexQsQuery {
        tags: Option<Vec<String>>,
        filter: Option<NestedFilter>,
    }

    #[test]
    fn test_typed_query_and_supporting_methods() {
        let req = Request::mock_stateless(
            Method::GET,
            "/ssv?user_id=alice%20smith&reward_amount=250&verified=true",
        );

        // 1. Type-inferred call (same convention as req.json())
        let inferred: TypedQuerySample = req.query().expect("query should deserialize");
        assert_eq!(inferred.user_id.as_deref(), Some("alice smith"));
        assert_eq!(inferred.reward_amount, Some(250));
        assert_eq!(inferred.verified, Some(true));

        // 2. Turbofish call
        let turbo = req.query::<TypedQuerySample>().expect("query should deserialize");
        assert_eq!(turbo, inferred);

        // 3. Supporting map/param methods
        assert_eq!(req.query_param("user_id"), Some("alice smith"));
        assert_eq!(
            req.query_map().get("reward_amount").map(String::as_str),
            Some("250")
        );
        assert_eq!(req.queries().get("verified").map(String::as_str), Some("true"));

        // 4. Empty query string cleanly yields None for optional fields
        let empty_req = Request::mock_stateless(Method::GET, "/ssv");
        let empty: TypedQuerySample = empty_req.query().expect("empty query should deserialize");
        assert_eq!(
            empty,
            TypedQuerySample {
                user_id: None,
                reward_amount: None,
                verified: None,
            }
        );

        // 5. Nested structs and arrays powered by serde_qs
        let qs_req = Request::mock_stateless(
            Method::GET,
            "/search?tags[]=rust&tags[]=web&filter[status]=active&filter[min]=10",
        );
        let parsed_qs: ComplexQsQuery = qs_req.query().expect("nested/array qs should deserialize");
        assert_eq!(
            parsed_qs,
            ComplexQsQuery {
                tags: Some(vec!["rust".to_string(), "web".to_string()]),
                filter: Some(NestedFilter {
                    status: "active".to_string(),
                    min: 10,
                }),
            }
        );

        // 6. Repeated keys without brackets into Vec
        let repeated_req = Request::mock_stateless(Method::GET, "/search?tags=a&tags=b");
        let parsed_repeated: ComplexQsQuery = repeated_req
            .query()
            .expect("repeated keys should deserialize into Vec");
        assert_eq!(
            parsed_repeated.tags,
            Some(vec!["a".to_string(), "b".to_string()])
        );

        // 7. Invalid typed field produces ParseError (HTTP 400)
        let bad_req = Request::mock_stateless(Method::GET, "/ssv?reward_amount=not_a_number");
        let err = bad_req.query::<TypedQuerySample>().unwrap_err();
        assert_eq!(err.status_code(), 400);
    }
}

//! Middleware Module
//!
//! Provides middleware functionality similar to Express middleware.

pub mod rate_limit;

use crate::request::Request;
use crate::response::{IntoResponse, Response};

use async_trait::async_trait;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tracing::info;

// Re-export rate limiting
pub use rate_limit::{rate_limiter, simple_rate_limit, RateLimiter, RateLimiterConfig};

/// Next function type for middleware chaining
pub type Next<S = ()> =
    Arc<dyn Fn(Request<S>, Response) -> Pin<Box<dyn Future<Output = Response> + Send>> + Send + Sync>;

/// Middleware function type
pub type MiddlewareFn<S = ()> = Arc<
    dyn Fn(Request<S>, Response, Next<S>) -> Pin<Box<dyn Future<Output = Response> + Send>> + Send + Sync,
>;

/// Trait for implementing middleware
#[async_trait]
pub trait Middleware<S: Send + Sync + 'static = ()>: Send + Sync {
    /// Process the request and optionally call the next middleware
    async fn handle(&self, req: Request<S>, res: Response, next: Next<S>) -> Response;
}

/// Stack of middleware functions
pub struct MiddlewareStack<S = ()> {
    pub(crate) stack: Vec<MiddlewareFn<S>>,
}

impl<S: Send + Sync + 'static> MiddlewareStack<S> {
    /// Create a new empty middleware stack
    pub fn new() -> Self {
        Self { stack: Vec::new() }
    }

    /// Push a middleware function onto the stack
    pub fn push(&mut self, middleware: MiddlewareFn<S>) {
        self.stack.push(middleware);
    }

    /// Take all middlewares from the stack
    pub fn take_middlewares(&mut self) -> Vec<MiddlewareFn<S>> {
        std::mem::take(&mut self.stack)
    }

    /// Get cloned list of middlewares
    pub fn get_middlewares(&self) -> Vec<MiddlewareFn<S>> {
        self.stack.clone()
    }

    /// Get the number of middleware in the stack
    pub fn len(&self) -> usize {
        self.stack.len()
    }

    /// Check if the stack is empty
    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }
}

impl<S: Send + Sync + 'static> Default for MiddlewareStack<S> {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Built-in Middleware
// ============================================================================

/// Logger middleware - logs all incoming requests
///
/// # Example
///
/// ```rust,ignore
/// use nitrox::middleware::logger;
///
/// app.use_middleware(logger());
/// ```
pub fn logger<S: Send + Sync + 'static>() -> impl Fn(Request<S>, Response, Next<S>) -> Pin<Box<dyn Future<Output = Response> + Send>>
       + Send
       + Sync
       + Clone {
    move |req: Request<S>, res: Response, next: Next<S>| {
        Box::pin(async move {
            let method = req.method().clone();
            let path = req.path().to_string();
            let start = std::time::Instant::now();

            let response = next(req, res).await;

            let duration = start.elapsed();
            let status = response.get_status();

            info!("{} {} {} - {:?}", method, path, status.as_u16(), duration);

            response
        })
    }
}

/// CORS middleware - adds CORS headers to all responses
///
/// # Example
///
/// ```rust,ignore
/// use nitrox::middleware::cors;
///
/// // Allow all origins
/// app.use_middleware(cors("*"));
///
/// // Allow specific origin
/// app.use_middleware(cors("https://example.com"));
/// ```
pub fn cors<S: Send + Sync + 'static>(
    origin: &'static str,
) -> impl Fn(Request<S>, Response, Next<S>) -> Pin<Box<dyn Future<Output = Response> + Send>>
       + Send
       + Sync
       + Clone {
    move |req: Request<S>, res: Response, next: Next<S>| {
        Box::pin(async move {
            // Handle preflight requests
            if req.method() == hyper::Method::OPTIONS {
                return res
                    .status(204)
                    .cors(origin)
                    .header("access-control-max-age", "86400");
            }

            let response = next(req, res).await;
            response
                .header("access-control-allow-origin", origin)
                .header(
                    "access-control-allow-methods",
                    "GET, POST, PUT, DELETE, PATCH, OPTIONS",
                )
                .header(
                    "access-control-allow-headers",
                    "Content-Type, Authorization",
                )
        })
    }
}

/// Advanced CORS options
#[derive(Clone)]
pub struct CorsOptions {
    pub origin: String,
    pub methods: Vec<String>,
    pub allowed_headers: Vec<String>,
    pub exposed_headers: Vec<String>,
    pub credentials: bool,
    pub max_age: u32,
}

impl Default for CorsOptions {
    fn default() -> Self {
        Self {
            origin: "*".to_string(),
            methods: vec!["GET", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            allowed_headers: vec!["Content-Type", "Authorization"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            exposed_headers: Vec::new(),
            credentials: false,
            max_age: 86400,
        }
    }
}

impl CorsOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn origin(mut self, origin: &str) -> Self {
        self.origin = origin.to_string();
        self
    }

    pub fn credentials(mut self, allow: bool) -> Self {
        self.credentials = allow;
        self
    }
}

/// Advanced CORS middleware with options
pub fn cors_with_options<S: Send + Sync + 'static>(
    options: CorsOptions,
) -> impl Fn(Request<S>, Response, Next<S>) -> Pin<Box<dyn Future<Output = Response> + Send>>
       + Send
       + Sync
       + Clone {
    move |req: Request<S>, res: Response, next: Next<S>| {
        let opts = options.clone();
        Box::pin(async move {
            if req.method() == hyper::Method::OPTIONS {
                let mut response = res.status(204);
                response = response.header("access-control-allow-origin", &opts.origin);
                response =
                    response.header("access-control-allow-methods", &opts.methods.join(", "));
                response = response.header(
                    "access-control-allow-headers",
                    &opts.allowed_headers.join(", "),
                );
                if opts.credentials {
                    response = response.header("access-control-allow-credentials", "true");
                }
                response = response.header("access-control-max-age", &opts.max_age.to_string());
                return response;
            }

            let response = next(req, res).await;
            let mut response = response.header("access-control-allow-origin", &opts.origin);
            if opts.credentials {
                response = response.header("access-control-allow-credentials", "true");
            }
            response
        })
    }
}

/// JSON body parser middleware options
#[derive(Clone)]
pub struct JsonOptions {
    pub limit: usize,
    pub strict: bool,
}

impl Default for JsonOptions {
    fn default() -> Self {
        Self {
            limit: 1024 * 1024, // 1MB
            strict: true,
        }
    }
}

/// JSON body parser middleware
pub fn json<S: Send + Sync + 'static>(
    options: JsonOptions,
) -> impl Fn(Request<S>, Response, Next<S>) -> Pin<Box<dyn Future<Output = Response> + Send>>
       + Send
       + Sync
       + Clone {
    move |req: Request<S>, res: Response, next: Next<S>| {
        let _options = options.clone();
        Box::pin(async move {
            // Check content type
            if let Some(content_type) = req.content_type() {
                if !content_type.contains("application/json") {
                    // Not JSON, pass through
                    return next(req, res).await;
                }
            }

            // Continue to next middleware/handler
            next(req, res).await
        })
    }
}

/// Compression middleware options
#[derive(Clone)]
pub struct CompressionOptions {
    pub level: u32,
    pub threshold: usize,
}

impl Default for CompressionOptions {
    fn default() -> Self {
        Self {
            level: 6,
            threshold: 1024, // Only compress responses > 1KB
        }
    }
}

/// Security headers middleware (Helmet)
///
/// Adds security headers to protect against common vulnerabilities.
///
/// # Example
///
/// ```rust,ignore
/// use nitrox::middleware::helmet;
///
/// app.use_middleware(helmet());
/// ```
pub fn helmet<S: Send + Sync + 'static>() -> impl Fn(Request<S>, Response, Next<S>) -> Pin<Box<dyn Future<Output = Response> + Send>>
       + Send
       + Sync
       + Clone {
    move |req: Request<S>, res: Response, next: Next<S>| {
        Box::pin(async move {
            let response = next(req, res).await;
            response
                .header("x-content-type-options", "nosniff")
                .header("x-frame-options", "DENY")
                .header("x-xss-protection", "1; mode=block")
                .header(
                    "strict-transport-security",
                    "max-age=31536000; includeSubDomains",
                )
                .header("content-security-policy", "default-src 'self'")
                .header("x-permitted-cross-domain-policies", "none")
                .header("referrer-policy", "strict-origin-when-cross-origin")
        })
    }
}

/// Request timeout middleware
///
/// # Example
///
/// ```rust,ignore
/// use nitrox::middleware::timeout;
///
/// // 30 second timeout
/// app.use_middleware(timeout(30000));
/// ```
pub fn timeout<S: Send + Sync + 'static>(
    duration_ms: u64,
) -> impl Fn(Request<S>, Response, Next<S>) -> Pin<Box<dyn Future<Output = Response> + Send>>
       + Send
       + Sync
       + Clone {
    move |req: Request<S>, res: Response, next: Next<S>| {
        Box::pin(async move {
            let timeout = tokio::time::Duration::from_millis(duration_ms);

            match tokio::time::timeout(timeout, next(req, res)).await {
                Ok(response) => response,
                Err(_) => Response::new()
                    .status(408)
                    .json(serde_json::json!({ "error": "Request Timeout" })),
            }
        })
    }
}

/// Request ID middleware - adds unique ID to each request
pub fn request_id<S: Send + Sync + 'static>(
) -> impl Fn(Request<S>, Response, Next<S>) -> Pin<Box<dyn Future<Output = Response> + Send>>
       + Send
       + Sync
       + Clone {
    move |req: Request<S>, res: Response, next: Next<S>| {
        Box::pin(async move {
            let request_id = uuid::Uuid::new_v4().to_string();
            let response = next(req, res).await;
            response.header("x-request-id", &request_id)
        })
    }
}

/// Response time middleware - adds X-Response-Time header
pub fn response_time<S: Send + Sync + 'static>(
) -> impl Fn(Request<S>, Response, Next<S>) -> Pin<Box<dyn Future<Output = Response> + Send>>
       + Send
       + Sync
       + Clone {
    move |req: Request<S>, res: Response, next: Next<S>| {
        Box::pin(async move {
            let start = std::time::Instant::now();
            let response = next(req, res).await;
            let duration = start.elapsed();
            response.header("x-response-time", &format!("{}ms", duration.as_millis()))
        })
    }
}

// ============================================================================
// Route-Level & Router-Level Middleware Composition
// ============================================================================

/// Trait for types that can be converted into an ordered sequence of middleware functions.
///
/// Enables passing a single middleware function, a tuple of multiple middlewares
/// `(mw1, mw2, ...)`, or a `Vec<MiddlewareFn<S>>` directly into route definitions.
pub trait IntoMiddlewareChain<S> {
    /// Convert the type into a vector of boxed middleware functions maintaining strict execution order.
    fn into_middleware_chain(self) -> Vec<MiddlewareFn<S>>;
}

impl<S, F, Fut, Res> IntoMiddlewareChain<S> for F
where
    S: Send + Sync + 'static,
    F: Fn(Request<S>, Response, Next<S>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Res> + Send + 'static,
    Res: IntoResponse,
{
    fn into_middleware_chain(self) -> Vec<MiddlewareFn<S>> {
        vec![Arc::new(move |req, res, next| {
            let fut = self(req, res, next);
            Box::pin(async move { fut.await.into_response() })
        })]
    }
}

impl<S: Send + Sync + 'static> IntoMiddlewareChain<S> for MiddlewareFn<S> {
    fn into_middleware_chain(self) -> Vec<MiddlewareFn<S>> {
        vec![self]
    }
}

impl<S: Send + Sync + 'static> IntoMiddlewareChain<S> for Vec<MiddlewareFn<S>> {
    fn into_middleware_chain(self) -> Vec<MiddlewareFn<S>> {
        self
    }
}

macro_rules! impl_into_middleware_chain_tuple {
    ($($idx:tt: $M:ident, $Fut:ident, $Res:ident),+) => {
        impl<S, $($M, $Fut, $Res),+> IntoMiddlewareChain<S> for ($($M),+)
        where
            S: Send + Sync + 'static,
            $(
                $M: Fn(Request<S>, Response, Next<S>) -> $Fut + Send + Sync + 'static,
                $Fut: Future<Output = $Res> + Send + 'static,
                $Res: IntoResponse,
            )+
        {
            fn into_middleware_chain(self) -> Vec<MiddlewareFn<S>> {
                vec![
                    $(
                        Arc::new(move |req, res, next| {
                            let fut = self.$idx(req, res, next);
                            Box::pin(async move { fut.await.into_response() })
                        }),
                    )+
                ]
            }
        }
    };
}

impl_into_middleware_chain_tuple!(0: M1, F1, R1, 1: M2, F2, R2);
impl_into_middleware_chain_tuple!(0: M1, F1, R1, 1: M2, F2, R2, 2: M3, F3, R3);
impl_into_middleware_chain_tuple!(0: M1, F1, R1, 1: M2, F2, R2, 2: M3, F3, R3, 3: M4, F4, R4);
impl_into_middleware_chain_tuple!(0: M1, F1, R1, 1: M2, F2, R2, 2: M3, F3, R3, 3: M4, F4, R4, 4: M5, F5, R5);
impl_into_middleware_chain_tuple!(0: M1, F1, R1, 1: M2, F2, R2, 2: M3, F3, R3, 3: M4, F4, R4, 4: M5, F5, R5, 5: M6, F6, R6);
impl_into_middleware_chain_tuple!(0: M1, F1, R1, 1: M2, F2, R2, 2: M3, F3, R3, 3: M4, F4, R4, 4: M5, F5, R5, 5: M6, F6, R6, 6: M7, F7, R7);
impl_into_middleware_chain_tuple!(0: M1, F1, R1, 1: M2, F2, R2, 2: M3, F3, R3, 3: M4, F4, R4, 4: M5, F5, R5, 5: M6, F6, R6, 6: M7, F7, R7, 7: M8, F8, R8);

/// Pre-composes an ordered list of middleware functions with a terminal route handler.
///
/// Execution runs in strict FIFO order: index 0 runs first, calls `next()` to run index 1,
/// and continues through to the terminal handler.
pub fn compose_middleware_chain<S: Send + Sync + 'static>(
    middlewares: Vec<MiddlewareFn<S>>,
    terminal: crate::app::HandlerFn<S>,
) -> crate::app::HandlerFn<S> {
    if middlewares.is_empty() {
        return terminal;
    }

    let mws = Arc::new(middlewares);
    Arc::new(move |req, res| {
        let mws = Arc::clone(&mws);
        let terminal = Arc::clone(&terminal);
        Box::pin(run_chain(mws, 0, req, res, terminal))
    })
}

fn run_chain<S: Send + Sync + 'static>(
    middlewares: Arc<Vec<MiddlewareFn<S>>>,
    index: usize,
    req: Request<S>,
    res: Response,
    terminal: crate::app::HandlerFn<S>,
) -> Pin<Box<dyn Future<Output = Response> + Send>> {
    if index < middlewares.len() {
        let mw = Arc::clone(&middlewares[index]);
        let next_mws = Arc::clone(&middlewares);
        let next_terminal = Arc::clone(&terminal);
        let next: Next<S> = Arc::new(move |req, res| {
            run_chain(
                Arc::clone(&next_mws),
                index + 1,
                req,
                res,
                Arc::clone(&next_terminal),
            )
        });
        mw(req, res, next)
    } else {
        terminal(req, res)
    }
}

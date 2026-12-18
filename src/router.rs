//! Router Module
//!
//! Provides routing functionality similar to Express Router.

use crate::app::HandlerFn;
use crate::middleware::{compose_middleware_chain, IntoMiddlewareChain, MiddlewareFn, Next};
use crate::request::Request;
use crate::response::{IntoResponse, Response};
use crate::websocket::{upgrade_request, WebSocket, WsConfig};

use hyper::Method;
use matchit::Router as MatchitRouter;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

/// Route handler with its matched parameters
pub struct RouteHandler<S = ()> {
    handler: HandlerFn<S>,
}

impl<S> Clone for RouteHandler<S> {
    fn clone(&self) -> Self {
        Self {
            handler: Arc::clone(&self.handler),
        }
    }
}

/// Express-style modular Router for mounting and grouping routes.
///
/// Generic over state type `S`. Defaults to `()` for stateless routers.
/// Use [`Router::with_state()`] to create sub-routers that access shared application state.
pub struct Router<S = ()> {
    routes: HashMap<Method, MatchitRouter<RouteHandler<S>>>,
    prefix: String,
    entries: Vec<(Method, String, HandlerFn<S>)>,
    middlewares: Vec<MiddlewareFn<S>>,
}

impl<S> Clone for Router<S> {
    fn clone(&self) -> Self {
        Self {
            routes: self.routes.clone(),
            prefix: self.prefix.clone(),
            entries: self.entries.clone(),
            middlewares: self.middlewares.clone(),
        }
    }
}

impl Router<()> {
    /// Create a new stateless Router instance (with unit state `()`).
    pub fn new() -> Self {
        Self::with_state()
    }
}

impl<S: Send + Sync + 'static> Router<S> {
    /// Create a new Router instance configured for application state `S`.
    ///
    /// # Example
    ///
    /// ```rust
    /// use nitrox::prelude::*;
    ///
    /// struct AppState {
    ///     db_name: String,
    /// }
    ///
    /// let mut user_router = Router::<AppState>::with_state();
    /// user_router.get("/users", |req, res| async move {
    ///     res.send(&format!("DB: {}", req.state.db_name))
    /// });
    /// ```
    pub fn with_state() -> Self {
        Self {
            routes: HashMap::new(),
            prefix: String::new(),
            entries: Vec::new(),
            middlewares: Vec::new(),
        }
    }

    /// Create a new Router with a path prefix
    pub fn with_prefix(prefix: &str) -> Self {
        Self {
            routes: HashMap::new(),
            prefix: prefix.to_string(),
            entries: Vec::new(),
            middlewares: Vec::new(),
        }
    }

    /// Register a router-level middleware that runs for all routes mounted on or added to this router.
    ///
    /// Router middlewares execute in the order they are registered (FIFO).
    pub fn use_middleware<F, Fut, Res>(&mut self, middleware: F) -> &mut Self
    where
        F: Fn(Request<S>, Response, Next<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.middlewares.push(Arc::new(move |req, res, next| {
            let fut = middleware(req, res, next);
            Box::pin(async move { fut.await.into_response() })
        }));
        self
    }

    /// Express-style alias for [`use_middleware`].
    pub fn r#use<F, Fut, Res>(&mut self, middleware: F) -> &mut Self
    where
        F: Fn(Request<S>, Response, Next<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.use_middleware(middleware)
    }

    /// Add a route to the router, automatically wrapping with any router-level middlewares.
    pub fn add_route(&mut self, method: Method, path: &str, handler: HandlerFn<S>) {
        let full_path = format!("{}{}", self.prefix, path);
        let full_handler = if self.middlewares.is_empty() {
            handler
        } else {
            compose_middleware_chain(self.middlewares.clone(), handler)
        };

        let router = self.routes.entry(method.clone()).or_insert_with(MatchitRouter::new);

        if let Err(e) = router.insert(&full_path, RouteHandler { handler: Arc::clone(&full_handler) }) {
            tracing::warn!("Failed to insert route {}: {:?}", full_path, e);
        }

        self.entries.push((method, full_path, full_handler));
    }

    /// Find a route handler for the given method and path
    pub fn find_route(
        &self,
        method: &Method,
        path: &str,
    ) -> Option<(&HandlerFn<S>, HashMap<String, String>)> {
        if let Some(router) = self.routes.get(method) {
            if let Ok(matched) = router.at(path) {
                let params = if matched.params.is_empty() {
                    HashMap::new()
                } else {
                    let mut params = HashMap::with_capacity(matched.params.len());
                    for (k, v) in matched.params.iter() {
                        params.insert(k.to_string(), v.to_string());
                    }
                    params
                };
                return Some((&matched.value.handler, params));
            }
        }
        None
    }

    /// Mount another router at a path prefix
    pub fn mount(&mut self, prefix: &str, other: Router<S>) {
        let clean_prefix = prefix.trim_end_matches('/');
        for (method, path, handler) in other.entries {
            self.add_route(method, &format!("{}{}", clean_prefix, path), handler);
        }
    }

    fn register_route<F, Fut, Res>(&mut self, method: Method, path: &str, handler: F) -> &mut Self
    where
        F: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.add_route(
            method,
            path,
            Arc::new(move |req, res| {
                let fut = handler(req, res);
                Box::pin(async move { fut.await.into_response() })
            }),
        );
        self
    }

    fn register_with<M, H, Fut, Res>(
        &mut self,
        method: Method,
        path: &str,
        middlewares: M,
        handler: H,
    ) -> &mut Self
    where
        M: IntoMiddlewareChain<S>,
        H: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        let terminal: HandlerFn<S> = Arc::new(move |req, res| {
            let fut = handler(req, res);
            Box::pin(async move { fut.await.into_response() })
        });
        let route_handler = compose_middleware_chain(middlewares.into_middleware_chain(), terminal);
        self.add_route(method, path, route_handler);
        self
    }

    /// Register a GET route
    pub fn get<F, Fut, Res>(&mut self, path: &str, handler: F) -> &mut Self
    where
        F: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_route(Method::GET, path, handler)
    }

    /// Register a POST route
    pub fn post<F, Fut, Res>(&mut self, path: &str, handler: F) -> &mut Self
    where
        F: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_route(Method::POST, path, handler)
    }

    /// Register a PUT route
    pub fn put<F, Fut, Res>(&mut self, path: &str, handler: F) -> &mut Self
    where
        F: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_route(Method::PUT, path, handler)
    }

    /// Register a DELETE route
    pub fn delete<F, Fut, Res>(&mut self, path: &str, handler: F) -> &mut Self
    where
        F: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_route(Method::DELETE, path, handler)
    }

    /// Register a PATCH route
    pub fn patch<F, Fut, Res>(&mut self, path: &str, handler: F) -> &mut Self
    where
        F: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_route(Method::PATCH, path, handler)
    }

    /// Register a GET route with route-level middleware(s).
    ///
    /// Accepts a single middleware, a tuple of middlewares `(mw1, mw2)`, or a `Vec<MiddlewareFn<S>>`.
    /// Preserves direct `|req, res|` closure type inference without requiring type annotations.
    pub fn get_with<M, H, Fut, Res>(&mut self, path: &str, middlewares: M, handler: H) -> &mut Self
    where
        M: IntoMiddlewareChain<S>,
        H: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_with(Method::GET, path, middlewares, handler)
    }

    /// Register a POST route with route-level middleware(s).
    pub fn post_with<M, H, Fut, Res>(&mut self, path: &str, middlewares: M, handler: H) -> &mut Self
    where
        M: IntoMiddlewareChain<S>,
        H: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_with(Method::POST, path, middlewares, handler)
    }

    /// Register a PUT route with route-level middleware(s).
    pub fn put_with<M, H, Fut, Res>(&mut self, path: &str, middlewares: M, handler: H) -> &mut Self
    where
        M: IntoMiddlewareChain<S>,
        H: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_with(Method::PUT, path, middlewares, handler)
    }

    /// Register a DELETE route with route-level middleware(s).
    pub fn delete_with<M, H, Fut, Res>(
        &mut self,
        path: &str,
        middlewares: M,
        handler: H,
    ) -> &mut Self
    where
        M: IntoMiddlewareChain<S>,
        H: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_with(Method::DELETE, path, middlewares, handler)
    }

    /// Register a PATCH route with route-level middleware(s).
    pub fn patch_with<M, H, Fut, Res>(
        &mut self,
        path: &str,
        middlewares: M,
        handler: H,
    ) -> &mut Self
    where
        M: IntoMiddlewareChain<S>,
        H: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_with(Method::PATCH, path, middlewares, handler)
    }

    /// Register a WebSocket route on this router (`ws://` / `wss://` on the same HTTP port).
    pub fn ws<F, Fut>(&mut self, path: &str, handler: F) -> &mut Self
    where
        F: Fn(WebSocket<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let handler = Arc::new(handler);
        self.register_route(Method::GET, path, move |req, _res| {
            let handler = Arc::clone(&handler);
            async move { upgrade_request(req, move |ws| handler(ws), WsConfig::default()) }
        })
    }

    /// Register a WebSocket route with route-level middleware(s) running before the `101` upgrade.
    pub fn ws_with<M, F, Fut>(&mut self, path: &str, middlewares: M, handler: F) -> &mut Self
    where
        M: IntoMiddlewareChain<S>,
        F: Fn(WebSocket<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let handler = Arc::new(handler);
        self.register_with(Method::GET, path, middlewares, move |req, _res| {
            let handler = Arc::clone(&handler);
            async move { upgrade_request(req, move |ws| handler(ws), WsConfig::default()) }
        })
    }

    /// Create a fluent route builder for attaching chained middlewares or multiple HTTP verbs on a path.
    pub fn route(&mut self, path: &str) -> RouteBuilder<'_, S> {
        RouteBuilder {
            router: self,
            path: path.to_string(),
            middlewares: Vec::new(),
        }
    }

    /// Create a route group with a common prefix
    pub fn group<F>(&mut self, prefix: &str, configure: F) -> &mut Self
    where
        F: FnOnce(&mut Router<S>),
    {
        let mut group_router = Router::with_state();
        configure(&mut group_router);
        self.mount(prefix, group_router);
        self
    }
}

/// Fluent builder for attaching multiple middlewares to a specific route.
pub struct RouteBuilder<'a, S> {
    router: &'a mut Router<S>,
    path: String,
    middlewares: Vec<MiddlewareFn<S>>,
}

impl<'a, S: Send + Sync + 'static> RouteBuilder<'a, S> {
    /// Attach a middleware to this route. Can be called repeatedly to chain middlewares in FIFO order.
    pub fn use_middleware<F, Fut, Res>(mut self, middleware: F) -> Self
    where
        F: Fn(Request<S>, Response, Next<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.middlewares.push(Arc::new(move |req, res, next| {
            let fut = middleware(req, res, next);
            Box::pin(async move { fut.await.into_response() })
        }));
        self
    }

    /// Attach one or more middlewares via an [`IntoMiddlewareChain`].
    pub fn wrap<M: IntoMiddlewareChain<S>>(mut self, middlewares: M) -> Self {
        self.middlewares.extend(middlewares.into_middleware_chain());
        self
    }

    fn register_verb<H, Fut, Res>(self, method: Method, handler: H) -> Self
    where
        H: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        let terminal: HandlerFn<S> = Arc::new(move |req, res| {
            let fut = handler(req, res);
            Box::pin(async move { fut.await.into_response() })
        });
        let route_handler = compose_middleware_chain(self.middlewares.clone(), terminal);
        self.router.add_route(method, &self.path, route_handler);
        self
    }

    /// Register a GET handler on this route.
    pub fn get<H, Fut, Res>(self, handler: H) -> Self
    where
        H: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_verb(Method::GET, handler)
    }

    /// Register a POST handler on this route.
    pub fn post<H, Fut, Res>(self, handler: H) -> Self
    where
        H: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_verb(Method::POST, handler)
    }

    /// Register a PUT handler on this route.
    pub fn put<H, Fut, Res>(self, handler: H) -> Self
    where
        H: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_verb(Method::PUT, handler)
    }

    /// Register a DELETE handler on this route.
    pub fn delete<H, Fut, Res>(self, handler: H) -> Self
    where
        H: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_verb(Method::DELETE, handler)
    }

    /// Register a PATCH handler on this route.
    pub fn patch<H, Fut, Res>(self, handler: H) -> Self
    where
        H: Fn(Request<S>, Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Res> + Send + 'static,
        Res: IntoResponse,
    {
        self.register_verb(Method::PATCH, handler)
    }

    /// Register a WebSocket handler on this route (preserving any middlewares added via `.use_middleware` / `.wrap`).
    pub fn ws<F, Fut>(self, handler: F) -> Self
    where
        F: Fn(WebSocket<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let handler = Arc::new(handler);
        self.register_verb(Method::GET, move |req, _res| {
            let handler = Arc::clone(&handler);
            async move { upgrade_request(req, move |ws| handler(ws), WsConfig::default()) }
        })
    }
}

impl<S: Send + Sync + 'static> Default for Router<S> {
    fn default() -> Self {
        Self::with_state()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_param_routing() {
        let mut router = Router::<()>::new();
        router.add_route(
            Method::GET,
            "/users/:id",
            Arc::new(|_req, res| Box::pin(async move { res })),
        );

        let (handler, params) = router.find_route(&Method::GET, "/users/123").expect("Route should match");
        assert_eq!(params.get("id"), Some(&"123".to_string()));
        let _ = handler;
    }

    #[test]
    fn test_group_routing() {
        let mut router = Router::<()>::new();
        router.group("/api", |api| {
            api.add_route(
                Method::GET,
                "/users",
                Arc::new(|_req, res| Box::pin(async move { res })),
            );
        });

        let found = router.find_route(&Method::GET, "/api/users");
        assert!(found.is_some());
    }
}

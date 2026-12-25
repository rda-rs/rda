//! The Durable Object that keeps Discord's REST rate limits for every
//! isolate. Because the Worker binds it as `RDA_RATE_LIMITS`, the REST
//! clients of `rda::workers` use it without further setup.

// `#[durable_object]` expands to code that names `wasm_bindgen`.
use worker::wasm_bindgen;
use worker::{DurableObject, Env, Request, Response, durable_object};

/// The class bound as `RDA_RATE_LIMITS` in `wrangler.toml`.
#[durable_object]
pub struct BotRateLimits(rda::workers::SharedRateLimits);

impl DurableObject for BotRateLimits {
    fn new(state: worker::State, env: Env) -> Self {
        rda::workers::init_logs(&env);
        Self(rda::workers::SharedRateLimits::new(state, env))
    }

    async fn fetch(&self, request: Request) -> worker::Result<Response> {
        self.0.fetch(request).await
    }
}

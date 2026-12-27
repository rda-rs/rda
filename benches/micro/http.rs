//! `micro-http`: instruction counts of the REST side under Valgrind's
//! Callgrind (with gungraun): building requests (route, path and JSON
//! body), reading rate limit headers, the rate limiter's bookkeeping for
//! one request, encoding interaction responses, and comparing command sets
//! as command sync and the command lock do.
//!
//! Linux only (Valgrind); elsewhere this builds to a stub. Run it through
//! the gate, `cargo xtask bench-gate` (see `benches/README.md`).

#[cfg(target_os = "linux")]
#[allow(dead_code)]
mod fixtures;

#[cfg(target_os = "linux")]
mod linux {
    use std::hint::black_box;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use bytes::Bytes;
    use gungraun::{library_benchmark, library_benchmark_group};
    use http::{HeaderMap, HeaderValue};
    use rda_base::rt::BoxFuture;
    use rda_base::time::Wall;
    use rda_http::api::{
        ApplicationCommandAutocompleteCallbackRequest, ApplicationCommandOptionStringChoice,
        CreateMessageInteractionCallbackRequest,
        InteractionApplicationCommandAutocompleteCallbackStringData,
    };
    use rda_http::builders::component::{Button, Component};
    use rda_http::builders::{Embed, Reply};
    use rda_http::client::{Body, Http, Priority};
    use rda_http::interaction::InteractionResponse;
    use rda_http::ratelimit::{
        DEFAULT_GLOBAL_PER_SECOND, RateLimitHeaders, RateLimiter, TooMany, classify_429,
    };
    use rda_http::route::{Method, Route, RouteKey};
    use rda_http::transport::{Transport, TransportError, TransportErrorKind};
    use rda_model::command::{ChoiceValue, CommandOption, CommandSpec, OptionKind};
    use rda_model::command_lock::{LockDiff, compare, render};
    use rda_model::id::ChannelId;
    use rda_model::interaction::InteractionCallbackType;
    use rda_model::json::FromJson;
    use rda_model::message::Message;
    use rda_model::secret::Token;
    use rda_model::user::Locale;
    use rda_rt::test::TestClock;
    use rda_rt::tokio::{TaskTracker, TokioRuntime};
    use tokio::runtime::Runtime;

    use crate::fixtures;

    /// A channel of the synthetic guild.
    const CHANNEL: u64 = 1_150_000_000_000_100_003;

    /// A transport that is never reached: the benchmarks only build
    /// requests.
    struct Unreachable;

    impl Transport for Unreachable {
        fn send(
            &self,
            _request: http::Request<Bytes>,
        ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
            Box::pin(async { Err(TransportError::new(TransportErrorKind::Other, None)) })
        }
    }

    /// A client on a current-thread runtime that is never driven, so its
    /// rate limiter task never runs. The runtime must outlive the client.
    fn client() -> (Runtime, Http) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        let http = {
            let _entered = runtime.enter();
            let (http, _limiter) = Http::builder(Token::new("bench.token").expect("a token"))
                .transport(Arc::new(Unreachable))
                .build(
                    &TokioRuntime::new(TaskTracker::new()),
                    Arc::new(TestClock::new(Wall::from_unix_millis(0))),
                )
                .expect("a client");
            http
        };
        (runtime, http)
    }

    /// A message with a rich embed and a row of three buttons.
    fn rich_reply() -> Reply {
        let embed = Embed::new()
            .title("Release 2.4")
            .description("Faster startup, a new settings page and many fixes.")
            .color(0x0058_65F2)
            .inline_field("Downloads", "12,408")
            .inline_field("Open issues", "37")
            .field(
                "Changes",
                "Startup is 40% faster; settings moved to one page.",
            )
            .footer("Build 2.4.0");
        Reply::new()
            .content("The release notes are ready.")
            .embed(embed)
            .component(Component::row([
                Button::primary("Subscribe", "release:subscribe"),
                Button::secondary("Changelog", "release:changelog"),
                Button::link("Download", "https://example.com/download"),
            ]))
    }

    fn rich_message() -> (Runtime, Http, Reply) {
        let (runtime, http) = client();
        (runtime, http, rich_reply())
    }

    // `POST /channels/{id}/messages`: the route with its bucket key and
    // path, and the body serialized to JSON.
    #[library_benchmark]
    #[bench::rich(args = (), setup = rich_message)]
    fn create_message(input: (Runtime, Http, Reply)) -> (Runtime, Http, RouteKey) {
        let (runtime, http, reply) = input;
        let channel = ChannelId::new(black_box(CHANNEL)).expect("not zero");
        let key = {
            let request = http
                .api()
                .create_message(channel, reply.into_message(None, false));
            request.route().key()
        };
        (runtime, http, key)
    }

    // A raw path mapped to its route, as the REST proxy does for every
    // request it forwards.
    #[library_benchmark]
    #[bench::channel_message(args = (Method::Post, "/channels/1150000000000100003/messages"))]
    #[bench::interaction_edit(args = (
        Method::Patch,
        "/webhooks/1150000000000900000/aW50ZXJhY3Rpb246MTE1MDAwMDAwMDAwMDkwMDAwMQ/messages/@original",
    ))]
    fn route_recognize(method: Method, path: &str) -> Option<Route> {
        Route::recognize(black_box(method), black_box(path))
    }

    /// The headers of a successful `POST` response, as Discord sends them.
    fn response_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("content-type", "application/json"),
            ("date", "Sat, 14 Mar 2026 15:09:26 GMT"),
            ("cf-ray", "8f1e2d3c4b5a6978-FRA"),
            ("server", "cloudflare"),
            ("via", "1.1 google"),
            ("x-ratelimit-bucket", "a06de0de4a1bd3b0c1ad5e2d4c4b8f17"),
            ("x-ratelimit-limit", "5"),
            ("x-ratelimit-remaining", "4"),
            ("x-ratelimit-reset", "1773500971.535"),
            ("x-ratelimit-reset-after", "5.000"),
            ("strict-transport-security", "max-age=31536000"),
            ("x-content-type-options", "nosniff"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        headers
    }

    fn global_limit() -> (HeaderMap, Vec<u8>) {
        let mut headers = response_headers();
        headers.insert("x-ratelimit-global", HeaderValue::from_static("true"));
        headers.insert("x-ratelimit-scope", HeaderValue::from_static("global"));
        headers.insert("retry-after", HeaderValue::from_static("1"));
        let body =
            br#"{"message":"You are being rate limited.","retry_after":0.651,"global":true}"#;
        (headers, body.to_vec())
    }

    // The bucket headers of a response, read after every request.
    #[library_benchmark]
    #[bench::success(args = (), setup = response_headers)]
    fn rate_limit_headers(headers: HeaderMap) -> (HeaderMap, Option<RateLimitHeaders>) {
        let parsed = RateLimitHeaders::parse(|name| headers.get(name)?.to_str().ok());
        (headers, parsed)
    }

    // A 429 classified from its headers and body.
    #[library_benchmark]
    #[bench::global(args = (), setup = global_limit)]
    fn too_many(input: (HeaderMap, Vec<u8>)) -> (HeaderMap, Vec<u8>, TooMany) {
        let (headers, body) = input;
        let verdict = classify_429(|name| headers.get(name)?.to_str().ok(), black_box(&body));
        (headers, body, verdict)
    }

    // Parsing the 2.4 KB response to creating a message (attachment, rich
    // embed, reaction, a row of buttons) into a `Message`, as the client
    // does with a response body.
    #[library_benchmark]
    #[bench::message(args = (), setup = fixtures::rest_message)]
    fn response_parse(mut body: Vec<u8>) -> (Vec<u8>, Message) {
        let message = Message::from_json(black_box(&mut body)).expect("parses");
        // Returned, so freeing the buffer and the message is not measured.
        (body, message)
    }

    library_benchmark_group!(
        name = rest;
        benchmarks = create_message, route_recognize, rate_limit_headers, too_many, response_parse
    );

    /// A transport that answers each request at once with a response
    /// prepared by the benchmark's setup.
    struct Prepared(Mutex<Vec<http::Response<Bytes>>>);

    impl Transport for Prepared {
        fn send(
            &self,
            _request: http::Request<Bytes>,
        ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
            let next = self.0.lock().expect("not poisoned").pop();
            Box::pin(async move {
                next.ok_or_else(|| TransportError::new(TransportErrorKind::Other, None))
            })
        }
    }

    /// Sends one request and lets the rate limiter task handle the report
    /// of its response.
    async fn typing(http: &Http) {
        let channel = ChannelId::new(CHANNEL).expect("not zero");
        http.api()
            .trigger_typing_indicator(channel)
            .optional()
            .await
            .expect("an answer");
        tokio::task::yield_now().await;
    }

    /// A client that has sent one request, so its rate limiter knows the
    /// route's bucket.
    fn warm_client() -> (Runtime, Http) {
        let responses = (0..2)
            .map(|_| {
                let mut response = http::Response::new(Bytes::new());
                *response.status_mut() = http::StatusCode::NO_CONTENT;
                *response.headers_mut() = response_headers();
                response
            })
            .collect();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a runtime");
        let http = {
            let _entered = runtime.enter();
            let (http, _limiter) = Http::builder(Token::new("bench.token").expect("a token"))
                .transport(Arc::new(Prepared(Mutex::new(responses))))
                .build(
                    &TokioRuntime::new(TaskTracker::new()),
                    Arc::new(TestClock::new(Wall::from_unix_millis(0))),
                )
                .expect("a client");
            http
        };
        runtime.block_on(typing(&http));
        (runtime, http)
    }

    // What the client itself adds to every request: the route, the checks
    // before sending (breakers, brakes, sublimits), the rate limiter's
    // permit, the HTTP request, and the headers of the response. The
    // request has no body, the answer neither, and the transport answers
    // at once.
    #[library_benchmark]
    #[bench::no_body(args = (), setup = warm_client)]
    fn send(input: (Runtime, Http)) -> (Runtime, Http) {
        input.0.block_on(typing(black_box(&input.1)));
        input
    }

    library_benchmark_group!(
        name = exchange;
        benchmarks = send
    );

    /// The rate limiter task of a client on a current-thread runtime, the
    /// route of `create_message` and the headers of its response.
    struct Limiter {
        runtime: Runtime,
        limiter: RateLimiter,
        route: Route,
        headers: RateLimitHeaders,
    }

    /// One request through the limiter: a permit for `route`, then the
    /// response's headers reported back. The limiter task runs until it is
    /// idle again, so both messages are processed.
    async fn request(limiter: &RateLimiter, route: &Route, headers: &RateLimitHeaders) {
        let permit = limiter
            .acquire(route, Priority::Realtime, Duration::ZERO)
            .await
            .expect("the bucket has room");
        permit.complete(Some(headers.clone()), None);
        // The task handles the report on its next turn.
        tokio::task::yield_now().await;
    }

    /// A limiter that has seen no request yet.
    fn new_limiter() -> Limiter {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a runtime");
        let (limiter, _task) = {
            let _entered = runtime.enter();
            RateLimiter::spawn(
                &TokioRuntime::new(TaskTracker::new()),
                Arc::new(TestClock::new(Wall::from_unix_millis(0))),
                DEFAULT_GLOBAL_PER_SECOND,
            )
        };
        let route = Route::recognize(Method::Post, &format!("/channels/{CHANNEL}/messages"))
            .expect("a known route");
        let headers = response_headers();
        let headers = RateLimitHeaders::parse(|name| headers.get(name)?.to_str().ok())
            .expect("bucket headers");
        Limiter {
            runtime,
            limiter,
            route,
            headers,
        }
    }

    /// A limiter that already learned the route's bucket from one response.
    fn warm_limiter() -> Limiter {
        let limiter = new_limiter();
        limiter
            .runtime
            .block_on(request(&limiter.limiter, &limiter.route, &limiter.headers));
        limiter
    }

    // The rate limiter's bookkeeping for one request: the permit asked of
    // the limiter task (bucket lookup, global and route limits), granted
    // over a oneshot channel, and the response's headers applied to the
    // bucket. `new_route` is the first request on the route (its bucket is
    // unknown, so only it may go, and the headers then map the route to
    // its bucket); `known_bucket` is a later one.
    #[library_benchmark]
    #[bench::new_route(args = (), setup = new_limiter)]
    #[bench::known_bucket(args = (), setup = warm_limiter)]
    fn rate_limiter(input: Limiter) -> Limiter {
        input.runtime.block_on(request(
            black_box(&input.limiter),
            black_box(&input.route),
            &input.headers,
        ));
        input
    }

    library_benchmark_group!(
        name = ratelimit;
        benchmarks = rate_limiter
    );

    fn message_response(reply: Reply) -> InteractionResponse {
        CreateMessageInteractionCallbackRequest::new(
            InteractionCallbackType::ChannelMessageWithSource,
        )
        .data(reply.into())
        .into()
    }

    fn text_reply() -> Reply {
        Reply::new()
            .content("Saved. The reminder goes off in 15 minutes.")
            .ephemeral()
    }

    // An interaction's message response: the reply checked against
    // Discord's limits, converted and encoded as the callback body.
    #[library_benchmark]
    #[bench::text(args = (), setup = text_reply)]
    #[bench::embed_and_buttons(args = (), setup = rich_reply)]
    fn message_reply(reply: Reply) -> Option<Body> {
        reply.validate().expect("a valid reply");
        message_response(black_box(reply)).to_body(&[])
    }

    // A deferred response (the user sees a loading state).
    #[library_benchmark]
    fn deferred() -> Option<Body> {
        let response: InteractionResponse = CreateMessageInteractionCallbackRequest::new(
            black_box(InteractionCallbackType::DeferredChannelMessageWithSource),
        )
        .into();
        response.to_body(&[])
    }

    fn suggestions() -> Vec<(String, String)> {
        (0..25)
            .map(|index| (format!("Project {index:02}"), format!("project-{index:02}")))
            .collect()
    }

    // An autocomplete answer with Discord's maximum of 25 choices.
    #[library_benchmark]
    #[bench::choices_25(args = (), setup = suggestions)]
    fn autocomplete(choices: Vec<(String, String)>) -> Option<Body> {
        let data = InteractionApplicationCommandAutocompleteCallbackStringData::new().choices(
            choices
                .into_iter()
                .map(|(name, value)| ApplicationCommandOptionStringChoice::new(name, value)),
        );
        let response: InteractionResponse =
            ApplicationCommandAutocompleteCallbackRequest::new(data).into();
        response.to_body(&[])
    }

    library_benchmark_group!(
        name = interaction;
        benchmarks = message_reply, deferred, autocomplete
    );

    /// `count` slash commands with three options each, one of them with
    /// choices, and a German name; with `changed`, every tenth command has
    /// a new description and every twentieth a new optional option.
    fn commands(count: usize, changed: bool) -> Vec<CommandSpec> {
        (0..count)
            .map(|index| {
                let edited = changed && index % 10 == 0;
                let description = if edited {
                    format!("Runs maintenance task {index}, now in the background")
                } else {
                    format!("Runs maintenance task {index}")
                };
                let mut spec = CommandSpec::slash(format!("task-{index:04}"), description)
                    .name_localization(Locale::De, format!("aufgabe-{index:04}"))
                    .option(CommandOption::string("target", "What to run it on").required())
                    .option(
                        CommandOption::new(OptionKind::Integer, "retries", "How often to retry")
                            .value_range(Some(0.0), Some(10.0)),
                    )
                    .option(
                        CommandOption::string("mode", "How to run it")
                            .choice("Fast", ChoiceValue::String("fast".into()))
                            .choice("Safe", ChoiceValue::String("safe".into()))
                            .choice("Dry run", ChoiceValue::String("dry-run".into())),
                    );
                if changed && index % 20 == 0 {
                    spec = spec.option(CommandOption::boolean("verbose", "Log every step"));
                }
                spec
            })
            .collect()
    }

    /// The saved lock of `count` commands and the current definitions.
    fn lock_and_commands(count: usize, changed: bool) -> (String, Vec<CommandSpec>) {
        (render(&commands(count, false)), commands(count, changed))
    }

    // The local command set compared with the registered (saved) one:
    // both sides normalized, matched by type and name and every
    // difference classified.
    #[library_benchmark]
    #[bench::unchanged_100(args = (100, false), setup = lock_and_commands)]
    #[bench::changed_100(args = (100, true), setup = lock_and_commands)]
    #[bench::unchanged_1000(args = (1000, false), setup = lock_and_commands)]
    #[bench::changed_1000(args = (1000, true), setup = lock_and_commands)]
    fn command_diff(input: (String, Vec<CommandSpec>)) -> (String, Vec<CommandSpec>, LockDiff) {
        let (lock, specs) = input;
        let diff = compare(black_box(&lock), black_box(&specs)).expect("a valid lock");
        (lock, specs, diff)
    }

    library_benchmark_group!(
        name = commands;
        benchmarks = command_diff
    );
}

#[cfg(target_os = "linux")]
use linux::{commands, exchange, interaction, ratelimit, rest};

#[cfg(target_os = "linux")]
gungraun::main!(
    library_benchmark_groups = rest,
    exchange,
    ratelimit,
    interaction,
    commands
);

#[cfg(not(target_os = "linux"))]
fn main() {
    // Valgrind runs on Linux only; `cargo xtask bench-gate` runs these
    // benchmarks there (WSL works).
}

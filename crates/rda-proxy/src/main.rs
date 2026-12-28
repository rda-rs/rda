//! `rda-proxy`: proxies for running RDA bots across multiple processes.
//!
//! `rda-proxy rest` forwards Discord REST requests of several bot
//! processes and owns their rate limits: one rate limiter per bot token
//! (buckets and the global limit) and one invalid request counter for the
//! IP address, optionally shared in Redis with other processes behind the
//! same address (`--redis`). With `--cluster-size`, several proxies share
//! the bots' buckets and global limits in Redis too, so they can run side
//! by side behind one service. Clients point their `Http` at it with
//! `HttpBuilder::rest_proxy`.
//!
//! `rda-proxy gateway` runs a range of shards and publishes their events to
//! a broker (Redis, NATS JetStream or Kafka), where worker processes consume
//! them: the gateway sessions survive worker deploys, and the proxy itself
//! resumes its sessions after a restart.
//!
//! `rda-proxy fatal status|clear`, with the options of `rda-proxy
//! gateway`, shows or deletes the fatal error marker that makes a restart
//! of the gateway proxy wait after a rejected token or refused intents.
//! `rda-proxy quarantine list|replay|discard` looks after the events the
//! workers could not finish.
//!
//! Exit codes: 0 after a clean shutdown, 1 when serving failed, 2 for a
//! usage error, 75 when `rda-proxy gateway` cannot start its shards before
//! the daily session start limit resets (start it again later), 78 for a
//! configuration error (a wrong setting, an unreadable secret, or a
//! non-loopback address without a proxy secret), so an orchestrator can
//! tell a crash from a setup that will never work.

mod cluster;
mod config;
mod forward;
mod gateway;
mod metrics;
mod reload;
mod server;
mod telemetry;
mod tls;

#[cfg(test)]
mod test_redis;
#[cfg(test)]
mod tests;

use std::process::ExitCode;
use std::sync::Arc;

use rda_base::metrics::{MetricsSink, Registry};
use rda_http::transport::{ReqwestTransport, TransportConfig};
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use tokio::net::TcpListener;

use crate::config::{ConfigError, OPTIONS, RestConfig, Sources};
use crate::forward::Proxy;
use crate::metrics::Metrics;
use crate::server::Management;
use rda_redis::{RedisSharedCounters, RedisStore};

/// Serving failed after start-up.
const EXIT_FAILED: u8 = 1;
/// The command line was wrong.
const EXIT_USAGE: u8 = 2;
/// `EX_TEMPFAIL` (sysexits.h): starting again later will work, such as
/// after the daily session start limit resets.
const EXIT_TEMPFAIL: u8 = 75;
/// A setting is wrong; restarting will not help.
const EXIT_CONFIG: u8 = 78;

/// The help text of `rda-proxy`.
const USAGE: &str = "\
rda-proxy: proxies for running RDA bots across multiple processes

Usage: rda-proxy <COMMAND> [OPTIONS]

Commands:
  rest     Forward Discord REST requests with shared rate limits
  gateway  Run shards and publish their events to a broker
  fatal    Show or delete the gateway proxy's fatal error marker
  quarantine
           List, replay or discard the events the workers could not finish
  help     Show this help

Run `rda-proxy <COMMAND> --help` for its options.";

fn main() -> ExitCode {
    // The Redis client's TLS takes the process's provider, and two are
    // compiled in. Fails only when one is installed, which nothing does.
    let _ = rda_rt::tls::TlsBackend::install_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("rest") if args[1..].iter().any(|arg| arg == "-h" || arg == "--help") => {
            say(&mut std::io::stdout(), format_args!("{}", rest_usage()));
            ExitCode::SUCCESS
        }
        Some("rest") => ExitCode::from(rest(&args[1..])),
        Some("gateway") if args[1..].iter().any(|arg| arg == "-h" || arg == "--help") => {
            say(&mut std::io::stdout(), format_args!("{}", gateway_usage()));
            ExitCode::SUCCESS
        }
        Some("gateway") => ExitCode::from(gateway(&args[1..])),
        Some("fatal") if args[1..].iter().any(|arg| arg == "-h" || arg == "--help") => {
            say(&mut std::io::stdout(), format_args!("{FATAL_USAGE}"));
            ExitCode::SUCCESS
        }
        Some("fatal") => ExitCode::from(fatal(&args[1..])),
        Some("quarantine") if args[1..].iter().any(|arg| arg == "-h" || arg == "--help") => {
            say(&mut std::io::stdout(), format_args!("{QUARANTINE_USAGE}"));
            ExitCode::SUCCESS
        }
        Some("quarantine") => ExitCode::from(quarantine(&args[1..])),
        Some("help" | "-h" | "--help") => {
            say(&mut std::io::stdout(), format_args!("{USAGE}"));
            ExitCode::SUCCESS
        }
        Some("-V" | "--version") => {
            say(
                &mut std::io::stdout(),
                format_args!("rda-proxy {}", env!("CARGO_PKG_VERSION")),
            );
            ExitCode::SUCCESS
        }
        Some(other) => {
            say(
                &mut std::io::stderr(),
                format_args!("error: unknown command `{other}`\n\n{USAGE}"),
            );
            ExitCode::from(EXIT_USAGE)
        }
        None => {
            say(
                &mut std::io::stderr(),
                format_args!("error: missing command\n\n{USAGE}"),
            );
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// The help text of `rda-proxy fatal`.
const FATAL_USAGE: &str = "\
rda-proxy fatal: show or delete the gateway proxy's fatal error marker

Usage: rda-proxy fatal <status|clear> [OPTIONS of rda-proxy gateway]

When `rda-proxy gateway` stops because of a setting (a rejected token,
intents Discord refuses, a wrong shard setting; exit code 78), it records
that in Redis, and the next start with the same token, --intents and
--shards waits before connecting to Discord: 1 minute, doubling up to
30 minutes. Fix the cause, then run `rda-proxy fatal clear` with the
proxy's settings (the same options and RDA_PROXY_* variables) so the next
start connects at once. `status` shows the marker. Only Redis is
contacted, never Discord. RDA clients with the same token and Redis
prefix share the marker.

Exit codes: 0 on success, 1 when Redis failed, 2 for a wrong command
line, 78 for a wrong setting.";

/// Runs `rda-proxy fatal status|clear` and returns the exit code.
fn fatal(args: &[String]) -> u8 {
    let action = match args.first().map(String::as_str) {
        Some("status") => gateway::fatal::Manage::Status,
        Some("clear") => gateway::fatal::Manage::Clear,
        Some(other) => {
            say(
                &mut std::io::stderr(),
                format_args!("error: unknown fatal command `{other}`\n\n{FATAL_USAGE}"),
            );
            return EXIT_USAGE;
        }
        None => {
            say(
                &mut std::io::stderr(),
                format_args!("error: missing the fatal command (status or clear)\n\n{FATAL_USAGE}"),
            );
            return EXIT_USAGE;
        }
    };
    let config = match load_gateway_config(&args[1..]) {
        Ok(config) => config,
        Err(code) => return code,
    };
    print_result(gateway::fatal::manage(&config, action))
}

/// The help text of `rda-proxy quarantine`.
const QUARANTINE_USAGE: &str = "\
rda-proxy quarantine: look after the events the workers could not finish

Usage: rda-proxy quarantine list [OPTIONS of rda-proxy gateway]
       rda-proxy quarantine replay <all | ID...> [OPTIONS]
       rda-proxy quarantine discard <all | ID...> [OPTIONS]

An event whose worker died on it several times is set aside in the
broker, so it cannot stop the workers for good. `list` shows these events
with their IDs. Once the cause is fixed, `replay` hands them to the
workers again; `discard` gives them up. Use the proxy's settings (the same
options and RDA_PROXY_* variables). Only Redis and the broker are
contacted, never Discord. `all` takes up to 1000 events at once.

Exit codes: 0 on success, 1 when Redis or the broker failed, 2 for a
wrong command line, 78 for a wrong setting.";

/// Runs `rda-proxy quarantine` and returns the exit code.
fn quarantine(args: &[String]) -> u8 {
    use gateway::quarantine::{Manage, Which};

    // The events come before the options.
    let options = args.iter().position(|arg| arg.starts_with("--"));
    let (words, options) = args.split_at(options.unwrap_or(args.len()));
    let action = match words {
        [list] if list == "list" => Ok(Manage::List),
        [replay, events @ ..] if replay == "replay" => Which::parse(events).map(Manage::Replay),
        [discard, events @ ..] if discard == "discard" => Which::parse(events).map(Manage::Discard),
        _ => Err("the quarantine command is `list`, `replay` or `discard`".to_owned()),
    };
    let action = match action {
        Ok(action) => action,
        Err(error) => {
            say(
                &mut std::io::stderr(),
                format_args!("error: {error}\n\n{QUARANTINE_USAGE}"),
            );
            return EXIT_USAGE;
        }
    };
    let config = match load_gateway_config(options) {
        Ok(config) => config,
        Err(code) => return code,
    };
    print_result(gateway::quarantine::manage(&config, &action))
}

/// Runs `command`, prints what it returns and gives the exit code.
fn print_result(command: impl Future<Output = Result<String, String>>) -> u8 {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            say(
                &mut std::io::stderr(),
                format_args!("error: cannot start the async runtime: {error}"),
            );
            return EXIT_FAILED;
        }
    };
    match runtime.block_on(command) {
        Ok(text) => {
            let _ = std::io::Write::write_all(&mut std::io::stdout(), text.as_bytes());
            0
        }
        Err(message) => {
            say(&mut std::io::stderr(), format_args!("error: {message}"));
            EXIT_FAILED
        }
    }
}

/// Writes one line to `stream`; a closed stream is not an error worth
/// reporting.
fn say(stream: &mut dyn std::io::Write, line: std::fmt::Arguments<'_>) {
    let _ = writeln!(stream, "{line}");
}

/// The help text of `rda-proxy rest`, from the option table.
fn rest_usage() -> String {
    let mut text = String::from(
        "rda-proxy rest: forward Discord REST requests with shared rate limits\n\n\
         Usage: rda-proxy rest [OPTIONS]\n\nOptions (each also read from its variable):\n",
    );
    for (flag, var, help) in OPTIONS {
        text.push_str(&format!(
            "  {flag} <VALUE>\n      {help}\n      [env: {var}]\n"
        ));
    }
    text.push_str(
        "\nLogs go to standard error; set RUST_LOG (default `info`) to change the level.\n\
         With --otlp-endpoint, spans, metrics and logs also go to that OpenTelemetry collector,\n\
         as service OTEL_SERVICE_NAME (default `rda-proxy-rest`).",
    );
    text
}

/// The help text of `rda-proxy gateway`, from the option table.
fn gateway_usage() -> String {
    let mut text = String::from(
        "rda-proxy gateway: run shards and publish their events to a broker\n\n\
         Usage: rda-proxy gateway [OPTIONS]\n\n\
         The bot token comes from RDA_TOKEN, RDA_TOKEN_FILE or DISCORD_TOKEN.\n\n\
         Options (each also read from its variable):\n",
    );
    for (flag, var, help) in gateway::config::OPTIONS {
        text.push_str(&format!(
            "  {flag} <VALUE>\n      {help}\n      [env: {var}]\n"
        ));
    }
    text.push_str(
        "\nLogs go to standard error; set RUST_LOG (default `info`) to change the level.\n\
         With --otlp-endpoint, spans, metrics and logs also go to that OpenTelemetry collector,\n\
         as service OTEL_SERVICE_NAME (default `rda-proxy-gateway`).\n\n\
         Exit codes: 0 after a clean shutdown, 1 when it failed, 2 for a wrong command line,\n\
         75 when the daily session start limit does not allow the shards to start before it\n\
         resets (start again later), 78 for a wrong setting.",
    );
    text
}

/// Runs `rda-proxy gateway` and returns the exit code.
fn gateway(args: &[String]) -> u8 {
    let config = match load_gateway_config(args) {
        Ok(config) => config,
        Err(code) => return code,
    };
    let Some(logs) = init_logs(config.otlp.as_ref()) else {
        return EXIT_CONFIG;
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "cannot start the async runtime");
            return EXIT_FAILED;
        }
    };
    let code = runtime.block_on(async {
        let clock = Arc::new(RealClock::new());
        // With OTLP export, every value served on /metrics is exported too.
        let registry = match logs.metrics_sink() {
            Some(sink) => Registry::new().with_forward(sink),
            None => Registry::new(),
        };
        let stats = Arc::new(gateway::GatewayStats::new(Arc::new(registry)));
        let management = match TcpListener::bind(config.metrics_listen).await {
            Ok(listener) => listener,
            Err(error) => {
                tracing::error!(%error, listen = %config.metrics_listen, "cannot listen on the metrics address");
                return EXIT_CONFIG;
            }
        };
        let cache = Arc::new(rda_cache::Cache::with_policy(gateway::minimal_policy()));
        let mut handler = gateway::GatewayManagement::new(Arc::clone(&stats));
        if config.serves_snapshots() {
            tracing::info!(metrics = %config.metrics_listen, "serving /healthz, /readyz, /metrics and /snapshot/{{partition}}");
            handler = handler.snapshots(gateway::health::Snapshots {
                cache: Arc::clone(&cache),
                partitions: config.partitions,
                secret: config.snapshot_secret.clone(),
                client_certificates: config.client_certificates(),
            });
        } else {
            tracing::warn!(
                metrics = %config.metrics_listen,
                "serving /healthz, /readyz and /metrics; /snapshot/{{partition}} is off: it needs \
                 `--snapshot-secret-file` (or RDA_PROXY_SNAPSHOT_SECRET_FILE) or \
                 `--tls-client-ca-file` off loopback, and \
                 workers that take a partition over start without its guilds"
            );
        }
        let connections = TaskTracker::new();
        let stop = connections.cancellation().child();
        let managing = tokio::spawn(server::serve(
            management,
            Arc::new(handler),
            64 * 1024,
            connections.clone(),
            stop.clone(),
            clock.clone(),
            config.tls.clone(),
        ));
        let stopped =
            gateway::run(config, cache, clock.clone(), stats, server::shutdown_signal()).await;
        stop.cancel();
        let _ = connections.shutdown(&*clock, std::time::Duration::from_secs(5)).await;
        let _ = managing.await;
        match stopped {
            gateway::Stopped::Clean => {
                tracing::info!("stopped");
                0
            }
            gateway::Stopped::Config(message) => {
                tracing::error!("{message}");
                EXIT_CONFIG
            }
            gateway::Stopped::Failed(message) => {
                tracing::error!("{message}");
                EXIT_FAILED
            }
            gateway::Stopped::RetryLater(message) => {
                tracing::error!("{message}");
                EXIT_TEMPFAIL
            }
        }
    });
    // The spans, metric values and log records of the last events,
    // before the process ends.
    logs.finish();
    code
}

/// Reads the settings of `rda-proxy gateway` from `args` and the
/// environment; on an error, prints it and returns the exit code.
fn load_gateway_config(args: &[String]) -> Result<gateway::GatewayConfig, u8> {
    let env = |name: &str| std::env::var(name).ok();
    gateway::GatewayConfig::load(
        args,
        &Sources {
            env: &env,
            env_names: std::env::vars_os()
                .filter_map(|(name, _)| name.into_string().ok())
                .collect(),
            read: &|path| std::fs::read_to_string(path),
        },
    )
    .map_err(|error| {
        say(&mut std::io::stderr(), format_args!("error: {error}"));
        match error {
            ConfigError::Usage(_) => EXIT_USAGE,
            ConfigError::Invalid(_) => EXIT_CONFIG,
        }
    })
}

/// Sends logs to standard error, filtered by `RUST_LOG`, and spans,
/// metrics and log records to the collector of `otlp`, if set; `None` (after logging why)
/// when the export cannot be set up.
fn init_logs(otlp: Option<&telemetry::Otlp>) -> Option<telemetry::Logs> {
    let (logs, failed) = telemetry::init(otlp);
    match failed {
        None => Some(logs),
        Some(error) => {
            tracing::error!("{error}");
            None
        }
    }
}

/// Runs `rda-proxy rest` and returns the exit code.
fn rest(args: &[String]) -> u8 {
    let env = |name: &str| std::env::var(name).ok();
    let config = RestConfig::load(
        args,
        &Sources {
            env: &env,
            env_names: std::env::vars_os()
                .filter_map(|(name, _)| name.into_string().ok())
                .collect(),
            read: &|path| std::fs::read_to_string(path),
        },
    );
    let config = match config {
        Ok(config) => config,
        Err(error) => {
            say(&mut std::io::stderr(), format_args!("error: {error}"));
            return match error {
                ConfigError::Usage(_) => EXIT_USAGE,
                ConfigError::Invalid(_) => EXIT_CONFIG,
            };
        }
    };
    let Some(logs) = init_logs(config.otlp.as_ref()) else {
        return EXIT_CONFIG;
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "cannot start the async runtime");
            return EXIT_FAILED;
        }
    };
    let code = runtime.block_on(run(config, logs.metrics_sink()));
    // The spans, metric values and log records of the last requests.
    logs.finish();
    code
}

/// Connects to the Redis server at `url`; the message of a failure otherwise.
async fn redis_store(url: &str, prefix: &str, tls: &tls::TlsFiles) -> Result<RedisStore, String> {
    let (roots, identity) = tls
        .read()
        .map_err(|error| format!("cannot use TLS for Redis: {error}"))?;
    let mut store = RedisStore::builder(url).prefix(prefix);
    if let Some(roots) = roots {
        store = store.tls_roots(roots);
    }
    if let Some(identity) = identity {
        store = store.tls_identity(identity);
    }
    // The error never holds the URL, so never its password.
    let store = store.connect().await;
    store.map_err(|error| format!("cannot connect to Redis: {error}"))
}

/// Serves until a shutdown signal, then drains. The proxy's counters are
/// forwarded to `metrics`, if set (the OTLP export).
async fn run(config: RestConfig, metrics: Option<Arc<dyn MetricsSink>>) -> u8 {
    let transport = match ReqwestTransport::new(&TransportConfig::default()) {
        Ok(transport) => Arc::new(transport),
        Err(error) => {
            tracing::error!(%error, "cannot create the HTTP client for Discord");
            return EXIT_CONFIG;
        }
    };
    let (data, management) = match (
        TcpListener::bind(config.listen).await,
        TcpListener::bind(config.metrics_listen).await,
    ) {
        (Ok(data), Ok(management)) => (data, management),
        (Err(error), _) | (_, Err(error)) => {
            tracing::error!(%error, "cannot listen on the configured addresses");
            return EXIT_CONFIG;
        }
    };
    let limiters = TokioRuntime::new(TaskTracker::new());
    let clock = Arc::new(RealClock::new());
    let tags: Vec<String> = config.tokens.iter().map(forward::token_tag).collect();
    let (proxy, _limiter_tasks) = Proxy::new(
        config.tokens,
        config.secret,
        config.upstream,
        config.global_limit,
        config.invalid_request_limit,
        transport,
        &limiters,
        clock.clone(),
    );
    let proxy = proxy.with_metrics(Metrics::new(metrics));
    let proxy = match &config.shared {
        Some(shared) => match redis_store(&shared.url, &shared.prefix, &shared.tls).await {
            Ok(store) => {
                tracing::info!(counter = %shared.name, "sharing the invalid request count in Redis");
                let proxy = match config.cluster {
                    Some(unavailable) => {
                        tracing::info!(
                            ?unavailable,
                            "sharing the bots' buckets and global limits in Redis"
                        );
                        proxy.with_cluster(&store, unavailable)
                    }
                    None => proxy,
                };
                proxy.with_shared_counters(Arc::new(RedisSharedCounters::new(store, &shared.name)))
            }
            Err(error) => {
                tracing::error!("{error}");
                return EXIT_FAILED;
            }
        },
        None => proxy,
    };
    let proxy = Arc::new(proxy);
    let connections = TaskTracker::new();
    let stop = connections.cancellation().child();
    tracing::info!(
        listen = %config.listen,
        metrics = %config.metrics_listen,
        bots = ?tags,
        tls = config.tls.is_some(),
        client_certificates = config.tls.as_ref().is_some_and(|tls| tls.client_ca),
        "rda-proxy rest is listening"
    );
    let serving = tokio::spawn(server::serve(
        data,
        proxy.clone(),
        config.max_body,
        connections.clone(),
        stop.clone(),
        clock.clone(),
        config.tls.clone(),
    ));
    let managing = tokio::spawn(server::serve(
        management,
        Arc::new(Management(proxy.clone())),
        64 * 1024,
        connections.clone(),
        stop.clone(),
        clock.clone(),
        None,
    ));
    let following = config.tokens_file.map(|file| {
        let (proxy, stop) = (proxy.clone(), stop.clone());
        let (limiters, clock) = (limiters.clone(), clock.clone());
        tokio::spawn(async move {
            let follow = reload::follow(&proxy, &file, &limiters, &*clock);
            tokio::select! {
                () = stop.cancelled() => {}
                () = follow => {}
            }
        })
    });
    let refreshing = tokio::spawn({
        let (proxy, stop) = (proxy.clone(), stop.clone());
        async move { proxy.refresh_shared(stop.cancelled()).await }
    });
    server::shutdown_signal().await;
    tracing::info!("shutting down: finishing requests in flight");
    proxy.stop_accepting();
    let drained = connections.shutdown(&*clock, config.shutdown_grace).await;
    let _ = (serving.await, managing.await, refreshing.await);
    if let Some(following) = following {
        let _ = following.await;
    }
    match drained {
        Ok(()) => {
            tracing::info!("stopped");
            0
        }
        Err(error) => {
            tracing::warn!(%error, "stopped with requests still in flight");
            EXIT_FAILED
        }
    }
}

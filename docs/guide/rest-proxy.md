# The REST proxy

You need this when several processes, or other programs, send requests
with the same bot token.

Discord's rate limits are per bot and per IP address, not per process:
the global limit (50 requests per second unless Discord raised it) and
the buckets belong to the bot token, and the limit of 10,000 invalid
requests (401, 403, 429) per ten minutes belongs to the IP address. Two
processes with their own rate limiters each think they have the whole
allowance. `rda-proxy rest` owns these limits for every process: the bot
processes send their REST requests to it, and it forwards them to
Discord in order.

Start it next to the bots:

```sh
RDA_TOKEN_FILE=/run/secrets/bot-token rda-proxy rest
```

It listens on `127.0.0.1:8080` and serves `/healthz`, `/readyz` and
`/metrics` (Prometheus text) on `127.0.0.1:9090`; the data port has no
management endpoints. `rda-proxy rest --help` lists every option; each
can also be set with its `RDA_PROXY_*` variable:

| Option | Variable | Default |
|---|---|---|
| `--listen` | `RDA_PROXY_LISTEN` | `127.0.0.1:8080` |
| `--metrics-listen` | `RDA_PROXY_METRICS_LISTEN` | `127.0.0.1:9090` |
| `--secret-file` | `RDA_PROXY_SECRET_FILE` | none |
| `--tls-cert-file` | `RDA_PROXY_TLS_CERT_FILE` | none: the data port speaks plain HTTP |
| `--tls-key-file` | `RDA_PROXY_TLS_KEY_FILE` | none (the private key of `--tls-cert-file`) |
| `--tls-client-ca-file` | `RDA_PROXY_TLS_CLIENT_CA_FILE` | none: no client certificates are asked for |
| `--tokens-file` | `RDA_PROXY_TOKENS_FILE` | the token from `RDA_TOKEN`, `RDA_TOKEN_FILE` or `DISCORD_TOKEN` |
| `--global-limit` | `RDA_PROXY_GLOBAL_LIMIT` | 50 requests per second per bot |
| `--invalid-request-limit` | `RDA_PROXY_INVALID_REQUEST_LIMIT` | 10,000 per ten minutes |
| `--max-body-mib` | `RDA_PROXY_MAX_BODY_MIB` | 100 |
| `--shutdown-grace` | `RDA_PROXY_SHUTDOWN_GRACE` | 30 seconds |
| `--redis` | `RDA_PROXY_REDIS_URL` | none: the invalid request count is not shared |
| `--redis-file` | `RDA_PROXY_REDIS_URL_FILE` | none (a file with the Redis URL, for one with a password) |
| `--redis-counter` | `RDA_PROXY_REDIS_COUNTER` | `default` |
| `--redis-prefix` | `RDA_PROXY_REDIS_PREFIX` | `rda:` |
| `--cluster-size` | `RDA_PROXY_CLUSTER_SIZE` | none: buckets and the global limit stay in this proxy |
| `--redis-unavailable` | `RDA_PROXY_REDIS_UNAVAILABLE` | `local` (only with `--cluster-size`) |

Security rules, all on by default:

- **Only the bot tokens it is given.** The proxy forwards requests that
  carry one of its configured bot tokens (`--tokens-file` holds one per
  line, at most 1000; lines starting with `#` are comments). A request
  without a token, with another token or with an OAuth2 bearer token is
  refused; the proxy never adds a token on its own.
- **A proxy secret or client certificates off loopback.** To listen on
  any other address, give it a secret with `--secret-file` (clients send
  it as `Proxy-Authorization: Bearer <secret>`), require client
  certificates with `--tls-client-ca-file` (see below), or both. With
  neither the proxy refuses to start (exit code 78). The secret is
  separate from the bot token, so leaking one does not leak the other.
- **Only Discord API routes.** Paths must start with `/api/v10` and match
  a route of Discord's API; anything else, including `..` segments and
  encoded slashes, is refused without reaching Discord.
- **Refused before the body is read.** A request without the secret or a
  known bot token is answered from its headers alone, so it cannot make
  the proxy hold a large upload in memory.
- **Nothing secret in logs.** Logs name requests by their route template
  and bots by a short hash of the token (`bot=1a2b3c4d`).

Point each bot at the proxy with `rest_proxy` on its client builder:

```rust
use rda::http::proxy::{ProxySecret, RestProxy};

let secret = ProxySecret::new(std::fs::read_to_string("/run/secrets/rda-proxy")?)?;
Client::from_env()?
    .rest_proxy(RestProxy::new("http://rest-proxy:8080/api/v10").secret(secret))
    .run()
    .await?;
```

A bot that builds its own REST client for `run_with_http` sets the proxy
with `HttpBuilder::rest_proxy` on that client instead.

The client then sends every request made with the bot token to the
proxy and does not rate limit them itself. Interaction responses
(callbacks and follow-ups) still go straight to Discord: they are exempt
from the global limit, and replies keep working while the proxy is down.
Requests with webhook or OAuth2 tokens go straight to Discord too.

When the proxy answers itself instead of Discord, its answer is marked
with an `X-Rda-Proxy` header and the client turns it into an error:
`HttpError::Proxy` for a refused secret or token (status 407, which,
unlike a 401 from Discord, never makes the client doubt the bot token),
an unknown route (404) or a proxy that is shutting down (503);
`HttpError::RateLimited` when the request would have waited longer than
the client allows, as it would without a proxy; `HttpError::InvalidRequestBrake` when the IP address
is close to the invalid request limit. When the proxy could not reach
Discord (502 or 504), the client retries as after a network error of its
own: idempotent requests, and after a 502 (nothing was sent) all others
too. The proxy never retries on its own, so retries are not
multiplied.

On `SIGTERM` or Ctrl-C the proxy stops taking new requests (`/readyz`
turns 503), lets requests in flight finish for up to the shutdown grace
period, and exits.

Things to know:

- **Bots come and go without a restart.** The proxy reads the tokens file
  every five seconds. Bots that stay keep their rate limits, and requests
  of a removed bot that are under way still finish. A file with a mistake
  is logged and changes nothing.
- **Share the invalid request count per IP address.** The invalid
  request limit is per address. Proxies behind one address (for example
  several proxies behind one NAT gateway) add up their counts in Redis
  with `--redis` and the same `--redis-counter` name; proxies behind
  different addresses use different names. Each proxy brakes on the
  larger of its own and the shared count and re-reads the shared count
  every five seconds. If Redis cannot be reached at start-up the proxy
  exits with code 1; if it fails later, the proxy logs a warning and
  goes on with its own count. Without Redis, give each proxy a share of
  the limit with `--invalid-request-limit`.
- **Several proxies side by side.** One proxy is a single point of
  failure, and above some traffic one is not enough. For high
  availability run at least two proxies, all active; there is no
  active/standby mode, because a standby would have to relearn every
  bucket when it takes over, while active proxies already share them. A
  single proxy needs no Redis. Run several with
  `--redis` and `--cluster-size <N>` (the number of proxies) and put them
  behind one service: they then share each bot's buckets and global
  limit in Redis, so together they stay within what Discord allows one
  bot. Every request asks Redis once before it goes out and reports its
  response once (two small atomic Lua scripts, timed by the Redis
  server's clock): a route's bucket is learned from Discord's
  `X-RateLimit-Bucket` header by one request across all proxies, a
  bucket's remaining requests are taken atomically, and a 429 one proxy
  gets (a bucket's or the global one) holds the others' requests too.
  The invalid request count is shared as described above. All proxies
  must use the same Redis database, the same tokens and the same
  `--global-limit`. All keys of one bot share a hash tag, so Redis
  Cluster works.
- **When Redis fails in a cluster.** Asking an unreachable Redis can
  take seconds, so after a failed call a proxy stops asking for one
  second and uses its fallback, then tries again. With
  `--redis-unavailable local` (the default) each proxy goes on with
  `1/N` of the global limit and its own view of the buckets: all of
  them together still stay within the global limit, but a bucket may be
  overrun up to `N` times until Discord's 429s (which every proxy
  learns from) close it. With `refuse` the proxies answer `503` with
  `X-Rda-Proxy: unavailable` until Redis answers again. The metrics
  `rda_proxy_shared_limits_up`, `rda_proxy_shared_limit_waits_total` and
  `rda_proxy_shared_limit_errors_total` show the state; alert on the
  first being 0.
- **Plain HTTP carries the token.** Clients send the bot token to the
  proxy in each request; over plain `http://` it crosses that network
  unencrypted. Keep the proxy on loopback, or serve TLS (next section);
  the client warns about plain `http://` off loopback.
- **Container image.** `crates/rda-proxy/Dockerfile` builds a small
  image that runs as a non-root user; build it from the repository root
  with `docker build -f crates/rda-proxy/Dockerfile .` and start it with
  `--listen 0.0.0.0:8080` and a secret file.

## TLS and client certificates

`--tls-cert-file` and `--tls-key-file` (PEM: the certificate followed by
any intermediates, and its private key in PKCS#8, PKCS#1 or SEC1 form)
make the data port speak HTTPS; the management port stays plain HTTP on
loopback. `--tls-client-ca-file` (PEM, one or more CA certificates) adds
mutual TLS: every client must present a certificate one of those CAs
issued, or the handshake fails and the request never reaches the proxy.
Client certificates can replace the proxy secret, or be added to it.
Certificates usually come from a private CA (cert-manager, Vault, a
service mesh); the files are read once at start-up, so restart the proxy
to load renewed ones.

The client needs `https://` and the matching settings:

```rust
# let builder: ClientBuilder = any();
use rda::http::proxy::{Identity, ProxyTls, RestProxy, TrustRoots};

let tls = ProxyTls::new()
    .trust(TrustRoots::from_pem(&std::fs::read("/run/certs/ca.pem")?)?)
    .identity(Identity::from_pem(
        &std::fs::read("/run/certs/bot.pem")?,
        &std::fs::read("/run/certs/bot-key.pem")?,
    )?);
let builder = builder.rest_proxy(RestProxy::new("https://rest-proxy:8443/api/v10").tls(tls));
# let _ = builder;
```

`trust` replaces the operating system's certificate store for the proxy
only; requests that go straight to Discord (interaction responses) keep
it, and never present the client certificate. Building the client fails
when TLS settings come with an `http://` proxy URL.

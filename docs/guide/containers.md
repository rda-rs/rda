# Containers and Kubernetes

The proxies as container images, and a Helm chart for a bot that runs in
several processes.

## Container image

`deploy/docker/bot.Dockerfile` builds a bot into a small image: a release
build on a distroless base, running as a non-root user. Copy it into the
bot's repository as `Dockerfile`, with `deploy/docker/bot.dockerignore`
beside it as `.dockerignore`, which keeps the token in `.env` and the
`target` folder out of the build. Build it with the binary's name:

```sh
docker build --build-arg BOT=my-bot -t my-bot .
```

The bot runs as user 65532, not as root. Give it a token file that this user
can read:

```sh
sudo install -d -o 65532 -m 700 /srv/secrets
sudo install -o 65532 -m 400 /dev/null /srv/secrets/bot-token
sudo nano /srv/secrets/bot-token   # paste the token
```

```sh
docker run -d --name my-bot --restart on-failure \
  --stop-timeout 30 --ulimit core=0 \
  -v /srv/secrets:/run/secrets:ro \
  -v my-bot-data:/home/nonroot/data \
  -e RDA_TOKEN_FILE=/run/secrets/bot-token my-bot
```

The bot runs in `/home/nonroot`. A store on disk, such as
`Store::local("data/bot.redb")`, is a file in the container, and **a new
container starts without it**: settings, jobs and saved sessions are gone
after an update. The volume `my-bot-data` keeps the `data` folder.
A bot without a store, or with one in Redis or Postgres, does not need it.
`--stop-timeout 30` gives the bot time to finish its work; Docker's default
is 10 seconds.

Give the token as a file (`RDA_TOKEN_FILE`), not as an environment
value, and keep core dumps off (`--ulimit core=0`) so a crash cannot
write the token to disk. The container stops with SIGTERM, which the
client handles with a [graceful shutdown](updating.md#graceful-shutdown); an
[HTTP bot](http-interactions.md) does when it is given
`rda::shutdown_signal()`. The REST proxy has its own image
(`crates/rda-proxy/Dockerfile`).

## Kubernetes with Helm

`deploy/helm/rda` is a Helm chart for either layout: a sharded bot, or
the gateway proxy with workers, each optionally with the REST proxy.
Create a Secret with the files first; the chart creates none, so the
token never lands in a values file:

```sh
kubectl create secret generic rda-secrets \
  --from-file=token=./bot-token \
  --from-file=proxy-secret=./proxy-secret \
  --from-file=snapshot-secret=./snapshot-secret
rm bot-token proxy-secret snapshot-secret   # never commit them
helm install my-bot deploy/helm/rda -f my-values.yaml
```

Every setting is described in `values.yaml`. Set the tag of your bot's
image (`bot.image.tag`, and `workers.image.tag` with workers); the chart
does not install without it. What the chart does:

- **Sharded bot.** A StatefulSet whose pod *k* runs shards
  `k × perPod` up to `perPod` more of `shards.total`; it starts as many
  pods as that needs. The pod gets its index from the
  `apps.kubernetes.io/pod-index` label (Kubernetes 1.28 or later) as
  `BOT_POD_ORDINAL`, and the chart's other settings as `BOT_*`
  environment values your `main` reads:

  ```rust,ignore
  let number = |name: &str| -> u32 { std::env::var(name).unwrap().parse().unwrap() };
  let shards = ShardRange::from_ordinal(
      number("BOT_POD_ORDINAL"),
      number("BOT_SHARDS_PER_POD"),
      number("BOT_SHARD_TOTAL"),
  )?;
  let listen: std::net::SocketAddr = std::env::var("BOT_HEALTH_LISTEN")?.parse()?;
  Client::from_env()? // the token from RDA_TOKEN_FILE
      .sharding(shards)
      .health_server(listen)
      .metrics_public()
      // BOT_REDIS_URL or BOT_REDIS_URL_FILE: the store; BOT_REST_PROXY_URL
      // and BOT_REST_PROXY_SECRET_FILE: the REST proxy, when enabled
  ```

  The startup probe allows 15 minutes for identify pacing, the liveness
  probe (`/healthz`) stays green through a Discord outage, and the
  readiness probe is `/readyz`. Pods get 45 seconds after `SIGTERM` for
  the [graceful shutdown](updating.md#graceful-shutdown), and a
  PodDisruptionBudget lets one pod go at a time. Pods start in order
  (`OrderedReady`); with identify pacing shared through Redis,
  `Parallel` is fine too.
- **Gateway proxy and workers.** `gatewayProxy.enabled` runs the proxies
  as a StatefulSet, ranged by pod index the same way (`--ordinal`,
  `--shards-per-proxy`), with the snapshot endpoint on its management
  port behind the snapshot secret. `workers.enabled` runs the workers as
  a Deployment (optionally autoscaled on CPU); they get
  `BOT_SNAPSHOT_URLS`, a comma-separated list of every proxy's address
  for `RedisSource::snapshots`, and `BOT_SNAPSHOT_SECRET_FILE`, next to
  `BOT_REDIS_URL`, `BOT_REDIS_PREFIX` and `BOT_PARTITIONS`. Both need
  `redis.url` (or `redis.urlFromSecret` for a URL with a password).
- **REST proxy.** One pod by default, replaced with `Recreate` so two
  rate limiters never run at once. With `restProxy.cluster.enabled` (and
  Redis) `restProxy.replicas` pods share each bot's limits in Redis
  (`--cluster-size` is the replica count) and are replaced one at a
  time without surge, so the fallback share of `1/replicas` per pod
  still adds up to the global limit; `restProxy.cluster.redisUnavailable`
  picks `local` or `refuse`. Bot and worker pods get its address as
  `BOT_REST_PROXY_URL`.
- **Cache projection.** `gatewayProxy.projection.enabled` turns on
  `--project-cache` with `membersPerGuild`, `voiceStates` and
  `ttlSeconds`.
- **Session starts.** `gatewayProxy.allowMassIdentify` and
  `gatewayProxy.sessionStartReserve` set `--allow-mass-identify` and
  `--session-start-reserve`. A proxy refused by the session start limit
  exits with code 75 and Kubernetes restarts it with its usual backoff,
  which keeps trying until the limit resets.
- **Locked down.** Containers run as the distroless `nonroot` user with
  a read-only root file system and no capabilities; secrets are files
  under `/run/secrets/rda`, never environment values.
  `networkPolicy.enabled` keeps the health, metrics and snapshot ports
  inside the release, and `serviceMonitor.enabled` adds Prometheus
  Operator ServiceMonitors.
- **No service variables.** The pods set `enableServiceLinks: false`:
  Kubernetes would otherwise give every pod variables named after the
  Services around it, such as `RDA_REST_SERVICE_HOST`. Do the same in
  manifests of your own.
- **OpenTelemetry.** Each component's `env` has commented examples of
  `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_SERVICE_NAME` and
  `OTEL_TRACES_SAMPLER` (a 10% ratio on the gateway proxy, parent-based
  everywhere else), for a collector such as `deploy/otel/collector.yaml`,
  and when to add `OTEL_LOGS_EXPORTER=none` or
  `OTEL_METRICS_EXPORTER=none`;
  see [Traces and OpenTelemetry](tracing.md).

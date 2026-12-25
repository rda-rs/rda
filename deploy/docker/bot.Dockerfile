# An image for an RDA bot: the bot built in release mode on a distroless
# base, run as a non-root user. Copy this file into your bot's repository
# (as `Dockerfile`), set BOT to the name of the bot's binary and build it
# from the repository root. Copy bot.dockerignore beside it (as
# `.dockerignore`), which keeps your .env and the build output out of the
# image's build:
#
#   docker build --build-arg BOT=my-bot -t my-bot .
#
# Give the bot its token as a file, never as a plain environment value
# (those show up in `docker inspect`), and turn core dumps off so a crash
# cannot write the token to disk:
#
#   docker run --ulimit core=0 \
#     -v /path/to/secrets:/run/secrets:ro \
#     -v my-bot-data:/home/nonroot/data \
#     -e RDA_TOKEN_FILE=/run/secrets/bot-token \
#     my-bot
#
# The bot runs in /home/nonroot. The volume keeps what it saves in `data`
# there (a store on disk, as in `Store::local("data/bot.redb")`); without
# one, a new container starts without those files. A bot that saves nothing
# on disk does not need it.
#
# A bot that calls `ClientBuilder::health_server(address)` answers
# /healthz and /readyz on that address (use 0.0.0.0 inside a container);
# publish that port only to the orchestrator.
#
# A bot built with the `otel-033` feature that calls `telemetry::init()`
# exports metrics, spans and logs to an OpenTelemetry collector (such as
# one set up from deploy/otel/collector.yaml) when the standard variables
# are set (OTEL_LOGS_EXPORTER=none keeps the logs on standard error only,
# OTEL_METRICS_EXPORTER=none leaves the metrics to a Prometheus scrape,
# OTEL_TRACES_EXPORTER=none turns span export off):
#
#   docker run ... \
#     -e OTEL_EXPORTER_OTLP_ENDPOINT=http://otel-collector:4318 \
#     -e OTEL_SERVICE_NAME=my-bot \
#     -e OTEL_TRACES_SAMPLER=parentbased_always_on \
#     my-bot

FROM rust:1.95-bookworm AS build
ARG BOT
# cmake builds the TLS library (aws-lc-rs).
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN test -n "$BOT" || (echo "set --build-arg BOT=<binary name>" && false)
RUN cargo build --release --locked --bin "$BOT" \
    && cp "target/release/$BOT" /bot \
    && mkdir /data

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /bot /usr/local/bin/bot
# A new volume mounted here belongs to the user the bot runs as.
COPY --from=build --chown=nonroot:nonroot /data /home/nonroot/data
WORKDIR /home/nonroot
USER nonroot:nonroot
# Stop gracefully: the client handles SIGTERM, saves sessions when
# `persist_sessions` is on and lets running handlers finish.
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/bot"]

# The `rda-proxy` image: the proxy binary on a distroless base, run as a
# non-root user. Build from the repository root:
#
#   docker build -f crates/rda-proxy/Dockerfile -t rda-proxy .
#
# Run it with a secret and the bot token as files, never as plain
# environment values (those show up in `docker inspect`), and with core
# dumps off so a crash cannot write the token to disk:
#
#   docker run --ulimit core=0 \
#     -v /path/to/secrets:/run/secrets:ro \
#     -e RDA_TOKEN_FILE=/run/secrets/bot-token \
#     -e RDA_PROXY_SECRET_FILE=/run/secrets/rda-proxy \
#     -p 8080:8080 rda-proxy rest --listen 0.0.0.0:8080
#
# The metrics port (9090) stays on loopback unless `--metrics-listen` says
# otherwise; publish it only to the monitoring network.
#
# To export spans, metrics and logs to an OpenTelemetry collector (such as
# one set up from deploy/otel/collector.yaml), add the standard variables:
#
#   docker run ... \
#     -e OTEL_EXPORTER_OTLP_ENDPOINT=http://otel-collector:4318 \
#     -e OTEL_SERVICE_NAME=rda-proxy-rest \
#     -e OTEL_TRACES_SAMPLER=parentbased_always_on \
#     rda-proxy rest --listen 0.0.0.0:8080
#
# On `rda-proxy gateway`, where every event's trace starts, sample there,
# for example OTEL_TRACES_SAMPLER=parentbased_traceidratio with
# OTEL_TRACES_SAMPLER_ARG=0.1. Add OTEL_LOGS_EXPORTER=none when a log
# shipper already collects the container's standard error, and
# OTEL_METRICS_EXPORTER=none when Prometheus scrapes /metrics instead
# (OTEL_TRACES_EXPORTER=none turns span export off).

FROM rust:1.95-bookworm AS build
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p rda-proxy \
    && cp target/release/rda-proxy /rda-proxy

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /rda-proxy /usr/local/bin/rda-proxy
USER nonroot:nonroot
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/rda-proxy"]
CMD ["rest", "--listen", "0.0.0.0:8080"]

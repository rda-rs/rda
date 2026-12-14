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

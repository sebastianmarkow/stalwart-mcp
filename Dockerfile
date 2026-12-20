# Build: docker build -t stalwart-mcp .
# Run:   docker run --rm -p 127.0.0.1:8080:8080 \
#          -v ./config.toml:/etc/stalwart-mcp/config.toml:ro \
#          -v ./stalwart-app-password:/etc/stalwart-mcp/stalwart-app-password:ro \
#          stalwart-mcp
# The config must set listen = "0.0.0.0:8080" inside the container and list
# the public host name in allowed_hosts. Put a TLS reverse proxy in front.

FROM docker.io/library/rust:1.100-slim-trixie@sha256:89b4a44d47a603663709ed1186c82b649bd61b0a6ad9607004b97975f8185599 AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked && strip target/release/stalwart-mcp

FROM docker.io/library/debian:trixie-slim@sha256:353279db7fe205451ab3aaf24621c31ce51c344b72fc8a1e9e8003dc03833747
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home --shell /usr/sbin/nologin stalwart-mcp
COPY --from=build /src/target/release/stalwart-mcp /usr/local/bin/stalwart-mcp
COPY LICENSE LICENSE-UNICODE /usr/share/doc/stalwart-mcp/
USER 10001
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/stalwart-mcp"]
CMD ["serve", "--config", "/etc/stalwart-mcp/config.toml"]

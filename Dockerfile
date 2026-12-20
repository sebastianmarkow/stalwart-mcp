# Build: docker build -t stalwart-mcp .
# Run:   docker run --rm -p 127.0.0.1:8080:8080 \
#          -v ./config.toml:/etc/stalwart-mcp/config.toml:ro \
#          -v ./stalwart-app-password:/etc/stalwart-mcp/stalwart-app-password:ro \
#          stalwart-mcp
# The config must set listen = "0.0.0.0:8080" inside the container and list
# the public host name in allowed_hosts. Put a TLS reverse proxy in front.

FROM docker.io/library/rust:1.100-slim-trixie@sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819 AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked && strip target/release/stalwart-mcp

FROM docker.io/library/debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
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

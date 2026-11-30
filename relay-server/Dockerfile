# syntax=docker/dockerfile:1

# Stage 1: Build stripped release binary
FROM rust:1-slim-bookworm AS builder

WORKDIR /usr/src/relay-server

ENV CARGO_PROFILE_RELEASE_STRIP=symbols \
    CARGO_PROFILE_RELEASE_LTO=thin \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1

# Cache dependency compilation separately from application source
COPY Cargo.toml Cargo.lock* ./
RUN mkdir -p src \
    && printf 'pub fn _dummy() {}\n' > src/lib.rs \
    && printf 'fn main() {}\n' > src/main.rs \
    && cargo build --release \
    && rm -rf src

# Build final application binary
COPY src ./src
RUN touch src/lib.rs src/main.rs \
    && cargo build --release

# Stage 2: Minimal non-root runtime image (zero disk state, zero extra tools)
FROM debian:bookworm-slim AS runtime

RUN groupadd --system --gid 10001 relay \
    && useradd --system --uid 10001 --gid relay --home-dir /nonexistent --shell /usr/sbin/nologin relay

COPY --from=builder --chown=relay:relay \
    /usr/src/relay-server/target/release/relay-server /usr/local/bin/relay-server

USER relay:relay

ENV RELAY_BIND_ADDR=0.0.0.0:8080 \
    RUST_LOG=relay_server=info

EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD ["/usr/local/bin/relay-server", "--healthcheck"]

ENTRYPOINT ["/usr/local/bin/relay-server"]

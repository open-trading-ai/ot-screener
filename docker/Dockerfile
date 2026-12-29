#
# Multi-binary image: ot-screener, ot-screener-mcp, ot-screener-tui.
# Default: TUI + MCP HTTP on :6790 (see ot-screener-entrypoint).
# Build context: repository root.
#
#   docker build -f docker/Dockerfile -t ghcr.io/open-trading-ai/ot-screener:latest .
#   make docker-build && make docker-push
#
# Builder: Debian 13 (trixie). Runtime: distroless cc-debian13 (no apt/perl/shell).
# Binary is stripped; rustls needs no OpenSSL packages.

ARG RUST_IMAGE=rust:slim-trixie
ARG RUNTIME_IMAGE=gcr.io/distroless/cc-debian13:nonroot

# ---------------------------------------------------------------------------
# Builder - release binaries (deps cached separately from app sources)
# ---------------------------------------------------------------------------
FROM ${RUST_IMAGE} AS builder

RUN apt-get update \
  && apt-get install -y --no-install-recommends \
    ca-certificates \
    binutils \
    pkg-config \
  && rm -rf /var/lib/apt/lists/*

WORKDIR /app

ENV CARGO_TERM_COLOR=never \
    CARGO_REGISTRIES_CRATES_IO_PROTOCOL=sparse \
    CARGO_INCREMENTAL=0

COPY Cargo.toml Cargo.lock ./

# Warm dependency layer (dummy crate; real sources overwrite next).
RUN mkdir -p src/bin/ot-screener \
  && printf 'fn main() {}\n' > src/bin/ot-screener/main.rs \
  && printf 'fn main() {}\n' > src/bin/ot-screener_mcp.rs \
  && printf 'fn main() {}\n' > src/bin/ot-screener_tui.rs \
  && printf 'fn main() {}\n' > src/bin/ot-screener_entrypoint.rs \
  && printf '// docker dep cache\n' > src/lib.rs \
  && cargo build --release --locked --features apps \
       --bin ot-screener --bin ot-screener-mcp --bin ot-screener-tui \
       --bin ot-screener-entrypoint \
  && rm -rf src target/release/deps/ot-screener* \
       target/release/.fingerprint/ot-screener* \
       target/release/ot-screener \
       target/release/ot-screener.d \
       target/release/ot-screener-mcp \
       target/release/ot-screener-mcp.d \
       target/release/ot-screener-tui \
       target/release/ot-screener-tui.d \
       target/release/ot-screener-entrypoint \
       target/release/ot-screener-entrypoint.d

COPY src ./src

RUN touch src/lib.rs \
      src/bin/ot-screener/main.rs \
      src/bin/ot-screener_mcp.rs \
      src/bin/ot-screener_tui.rs \
      src/bin/ot-screener_entrypoint.rs \
  && cargo build --release --locked --features apps \
       --bin ot-screener --bin ot-screener-mcp --bin ot-screener-tui \
       --bin ot-screener-entrypoint \
  && strip -s target/release/ot-screener \
       target/release/ot-screener-mcp \
       target/release/ot-screener-tui \
       target/release/ot-screener-entrypoint \
  && cp target/release/ot-screener /ot-screener \
  && cp target/release/ot-screener-mcp /ot-screener-mcp \
  && cp target/release/ot-screener-tui /ot-screener-tui \
  && cp target/release/ot-screener-entrypoint /ot-screener-entrypoint

# ---------------------------------------------------------------------------
# Runtime - distroless Debian 13, non-root, CA certs for HTTPS
# ---------------------------------------------------------------------------
FROM ${RUNTIME_IMAGE} AS runtime

ARG APP_VERSION=0.2.0

WORKDIR /app

COPY --from=builder /ot-screener /usr/local/bin/ot-screener
COPY --from=builder /ot-screener-mcp /usr/local/bin/ot-screener-mcp
COPY --from=builder /ot-screener-tui /usr/local/bin/ot-screener-tui
COPY --from=builder /ot-screener-entrypoint /usr/local/bin/ot-screener-entrypoint
COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt

USER nonroot:nonroot

ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt \
    SSL_CERT_DIR=/etc/ssl/certs \
    ENABLE_MCP=1 \
    OT_SCREENER_MCP_ADDR=0.0.0.0:6790

EXPOSE 6790

ARG APP_REVISION=""

LABEL org.opencontainers.image.title="ot-screener" \
      org.opencontainers.image.description="Rust market screener with CLI, MCP server and TUI (:6790)" \
      org.opencontainers.image.source="https://github.com/open-trading-ai/ot-screener" \
      org.opencontainers.image.url="https://open-trading-ai.github.io/ot-screener/" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.vendor="OpenTrading" \
      org.opencontainers.image.version="${APP_VERSION}" \
      org.opencontainers.image.revision="${APP_REVISION}"

ENTRYPOINT ["/usr/local/bin/ot-screener-entrypoint"]

# End-to-end test image for quant.
#
# Two stages: a builder that compiles the release binary from source (hermetic —
# nothing from the host's target/ is trusted), and a slim runtime that holds the
# binary plus curl and jq so the whole test suite runs *inside* the container.
#
# Running everything in one container keeps the server on loopback, which is
# what the serve command requires without TLS — a public bind is refused, by
# design (docs/security.md), so an e2e that reaches it over the host network
# would have to provision certs. Loopback-in-container sidesteps that.
#
#   docker build -f tests/e2e/Dockerfile -t quant-e2e .
#   docker run --rm quant-e2e

# ---------------------------------------------------------------------------
# Builder
# ---------------------------------------------------------------------------
# The crate's MSRV is 1.85, but some transitive deps in Cargo.lock now require a
# newer rustc; `rust:1` tracks the latest stable, which builds them cleanly.
FROM rust:1-slim-bookworm AS builder

# rusqlite is built with the bundled SQLite, which compiles C — hence a C
# toolchain. reqwest uses rustls, so no OpenSSL is needed.
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build

# Dependency layer: copy only the manifests and build a stub, so the (large,
# slow) dependency graph is cached and not recompiled on every source edit.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo 'fn main() {}' > src/main.rs \
    && echo '' > src/lib.rs \
    && cargo build --release \
    && rm -rf src

# Now the real sources. Touching them invalidates only the crate, not the deps.
COPY src ./src
COPY strategies ./strategies
RUN touch src/main.rs src/lib.rs && cargo build --release

# ---------------------------------------------------------------------------
# Runtime
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim

# ca-certificates for TLS to venues; curl and jq to drive the HTTP scenarios.
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates curl jq \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /build/target/release/quant /usr/local/bin/quant
COPY --from=builder /build/strategies /opt/quant/strategies
COPY tests/e2e/scenarios.sh /usr/local/bin/scenarios.sh
RUN chmod +x /usr/local/bin/scenarios.sh

# The default command IS the test suite: `docker run --rm quant-e2e` exits 0 iff
# every scenario passed.
CMD ["/usr/local/bin/scenarios.sh"]

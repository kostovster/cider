# cider: music, movie and TV library manager, one binary.
#
# Multi-stage, amd64-only: build the SPA, compile the shipped binary
# against the committed sqlx offline cache, then assemble a distroless runtime
# carrying only that binary.
#
#   web-builder   → web/dist (the embedded SPA bundle)
#   rust-builder  → /usr/local/bin/ciderd
#   runtime       → distroless cc-debian12:nonroot (UID 65532)
#
# Config is bind-mounted at runtime (no env-var overrides); the image embeds no
# secrets or config. See docker-compose.example.yml.

# ---- web-builder ----------------------------------------------------------
FROM node:22-bookworm-slim AS web-builder
WORKDIR /build
# corepack runs the pnpm version web/package.json's packageManager field names;
# web/package.json declares engines.node >=22.13, which this base satisfies.
RUN corepack enable
# Copy only the web/ tree so a Rust-only change does not bust the SPA layer.
COPY web/ ./web
RUN cd web \
    && corepack install \
    && pnpm install --frozen-lockfile \
    && pnpm build

# ---- rust-builder ---------------------------------------------------------
# Pin to the rust-toolchain.toml channel (1.95.0); a floating older image fails
# the edition-2024 / resolver=3 workspace.
FROM rust:1.95-slim-bookworm AS rust-builder
WORKDIR /build

# Workspace manifests + the toolchain pin. Copying the manifests first would let
# a future dependency-only rebuild reuse the source layer, but the workspace has
# no vendored dep cache here, so the source is copied wholesale below.
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates/ ./crates/
COPY apps/ ./apps/
COPY xtask/ ./xtask/

# The committed sqlx offline cache backs the compile-time `sqlx::query!` macros;
# without it (and SQLX_OFFLINE) the build would try to reach a live DATABASE_URL
# and fail. Both must be in place BEFORE any cargo build.
COPY .sqlx ./.sqlx
ENV SQLX_OFFLINE=true

# web/dist is gitignored, so it is absent from the source tree and must come
# from the web-builder stage. It lands at the WORKSPACE ROOT (web/dist) — the
# path cider-api's rust-embed folder resolves to ($CARGO_MANIFEST_DIR/../../web/dist).
# This COPY must precede the cargo build: a missing/mis-targeted bundle would
# compile a binary that silently embeds nothing.
COPY --from=web-builder /build/web/dist ./web/dist

RUN cargo build --release -p ciderd --features web-embedded

# ---- runtime --------------------------------------------------------------
# distroless cc-debian12 ships glibc + libgcc (the rustls/glibc binaries need no
# system OpenSSL or ca-certificates: TLS roots are bundled via webpki-roots).
# :nonroot runs as UID 65532.
FROM gcr.io/distroless/cc-debian12:nonroot AS runtime
COPY --from=rust-builder /build/target/release/ciderd /usr/local/bin/ciderd
USER nonroot
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/ciderd"]

# cider: music, movie and TV library manager, one binary.
#
# Multi-stage, amd64-only: build the SPA, compile ciderd against the committed
# sqlx offline cache, build the two media programs from source, then assemble a
# distroless runtime carrying these three programs.
#
#   web-builder    → web/dist (the embedded SPA bundle)
#   rust-builder   → /usr/local/bin/ciderd
#   media-sources  → the source archives of ffmpeg, zlib and LAME
#   media-builder  → ffmpeg and ffprobe, built from them
#   media-tools    → the two programs and their licence texts, nothing else
#   runtime        → distroless cc-debian12:nonroot (UID 65532)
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

# ---- media-sources --------------------------------------------------------
# What the two media programs are built from; each release carries these files.
# A version is raised here and in scripts/media-tools-sources.txt.
FROM scratch AS media-sources
ADD --checksum=sha256:1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433 https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz /
ADD --checksum=sha256:4f11c512053d7bab8d9e9b89bde3575add3e4c50a383b42ef6cb837035fc5a7c https://github.com/madler/zlib/releases/download/v1.4/zlib-1.4.tar.xz /
ADD --checksum=sha256:ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e https://downloads.sourceforge.net/project/lame/lame/3.100/lame-3.100.tar.gz /

# ---- media-builder --------------------------------------------------------
# Debian 12 like the runtime, whose C library the two programs load.
FROM debian:bookworm-slim AS media-builder
RUN apt-get update -qq \
    && apt-get install -y -qq --no-install-recommends gcc libc6-dev make nasm pkg-config xz-utils
COPY --from=media-sources / /archives/
COPY scripts/media-tools-sources.txt /archives/
# Unpacked by the list, so a version raised in only one of the two places fails here.
RUN while read -r name version _; do \
        mkdir -p "/src/$name" \
        && tar -xf "/archives/$name-$version".tar.* -C "/src/$name" --strip-components=1 \
        || exit 1; \
    done < /archives/media-tools-sources.txt
# The programs read files from strangers, so all three are built hardened (ffmpeg by its
# --toolchain). _FORTIFY_SOURCE needs optimised code, and LAME by itself builds without.
ENV LIBRARY_CFLAGS="-O3 -fstack-protector-strong -D_FORTIFY_SOURCE=2"
RUN cd /src/zlib \
    && CFLAGS="$LIBRARY_CFLAGS" ./configure --static --prefix=/deps \
    && make -j"$(nproc)" install
RUN cd /src/lame \
    && CFLAGS="$LIBRARY_CFLAGS" ./configure --disable-shared --disable-frontend --prefix=/deps \
    && make -j"$(nproc)" install
# Only what reads the tracks, the text, the captions and the sound of a video and
# finds the pauses in that sound (silencedetect and ametadata; the null muxer takes
# the PCM encoder), and no network protocol. Without --enable-gpl and
# --enable-nonfree the programs stay LGPL-2.1-or-later.
RUN cd /src/ffmpeg \
    && ./configure --toolchain=hardened \
        --disable-everything --disable-autodetect --disable-network \
        --disable-doc --disable-debug --disable-ffplay --enable-static --disable-shared \
        --extra-cflags=-I/deps/include --extra-ldflags=-L/deps/lib \
        --enable-zlib --enable-libmp3lame \
        --enable-protocol=file,pipe \
        --enable-demuxer=matroska,mov,srt,ass,webvtt \
        --enable-indev=lavfi \
        --enable-decoder=subrip,srt,ass,ssa,movtext,webvtt,ccaption,h264,hevc,eac3,ac3,aac,dca,truehd,mlp,flac,opus,vorbis,mp3,pcm_s16le,pcm_s24le,pcm_s16be,alac \
        --enable-parser=h264,hevc,aac,ac3,dca,mlp,flac,opus,vorbis,mpegaudio \
        --enable-bsf=extract_extradata \
        --enable-encoder=subrip,srt,libmp3lame,pcm_s16le \
        --enable-muxer=srt,mp3,null \
        --enable-filter=movie,pan,aresample,aformat,silencedetect,ametadata,anull,null,format,abuffer,abuffersink,buffer,buffersink \
    && make -j"$(nproc)" ffmpeg ffprobe \
    && strip ffmpeg ffprobe
RUN install -D -t /out/bin /src/ffmpeg/ffmpeg /src/ffmpeg/ffprobe \
    && install -D -m 644 -t /out/share/licenses/ffmpeg /src/ffmpeg/COPYING.LGPLv2.1 /src/ffmpeg/LICENSE.md \
    && install -D -m 644 -t /out/share/licenses/lame /src/lame/COPYING \
    && install -D -m 644 -t /out/share/licenses/zlib /src/zlib/LICENSE

# ---- media-tools ----------------------------------------------------------
FROM scratch AS media-tools
COPY --from=media-builder /out/ /

# ---- runtime --------------------------------------------------------------
# distroless cc-debian12 ships glibc + libgcc (the rustls/glibc binaries need no
# system OpenSSL or ca-certificates: TLS roots are bundled via webpki-roots).
# :nonroot runs as UID 65532.
FROM gcr.io/distroless/cc-debian12:nonroot AS runtime
COPY --from=rust-builder /build/target/release/ciderd /usr/local/bin/ciderd
COPY --from=media-tools /bin/ /usr/local/bin/
COPY --from=media-tools /share/licenses/ /usr/share/licenses/
USER nonroot
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/ciderd"]

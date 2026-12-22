# ==============================================================================
# Stage 1: Native Linux Release Builder (Debian 12 Bookworm / glibc 2.36)
# ==============================================================================
FROM rust:1-bookworm AS builder

WORKDIR /build

# 1. Install compact open-source metric-compatible font families (0 Microsoft fonts)
#    and collect .ttf/.otf faces into a clean read-only directory.
RUN apt-get update && apt-get install -y --no-install-recommends \
        fonts-liberation2 \
        fonts-crosextra-carlito \
        fonts-crosextra-caladea \
        fonts-dejavu-core \
        fonts-stix \
    && mkdir -p /opt/oxdocx-fonts \
    && find /usr/share/fonts/truetype /usr/share/fonts/opentype -type f \
        \( -iname '*.ttf' -o -iname '*.otf' \) \
        -exec cp -n {} /opt/oxdocx-fonts/ \; \
    && font_count="$(find /opt/oxdocx-fonts -maxdepth 1 -type f | wc -l)" \
    && echo "Bundled open-source font files: ${font_count}" \
    && test "${font_count}" -ge 24 \
    && chmod 0755 /opt/oxdocx-fonts \
    && chmod 0444 /opt/oxdocx-fonts/* \
    && rm -rf /var/lib/apt/lists/*

# 2. Copy workspace manifests, vendored crates, and pure Rust engine sources
COPY Cargo.toml Cargo.lock ./
COPY .cargo ./.cargo
COPY vendor ./vendor
COPY crates/oxdocx ./crates/oxdocx
COPY crates/oxdocx-wasm ./crates/oxdocx-wasm

# 3. Build pure Rust OxDocx v2.2 release CLI binary (~15 MB ELF, zero Typst)
ENV RUSTFLAGS="-D warnings"
RUN cargo build --release --locked --no-default-features --features cli -p oxdocx --bin oxdocx \
    && chmod 0555 target/release/oxdocx \
    && ldd target/release/oxdocx \
    && ls -lh target/release/oxdocx

# ==============================================================================
# Stage 2A: Minimal Hardened Distroless Runtime (~68 MB unpacked)
# ==============================================================================
FROM gcr.io/distroless/cc-debian12:nonroot AS runtime-distroless

LABEL org.opencontainers.image.title="oxdocx" \
      org.opencontainers.image.version="2.2.0" \
      org.opencontainers.image.description="Pure Rust headless DOCX (OOXML) to PDF / PDF/A-2b direct layout engine (distroless, 512 MiB RO)" \
      org.opencontainers.image.source="https://github.com/ZuyVladislav/oxdocx" \
      org.opencontainers.image.licenses="Apache-2.0"

ENV MALLOC_ARENA_MAX=2 \
    MALLOC_MMAP_THRESHOLD_=131072 \
    MALLOC_TRIM_THRESHOLD_=131072 \
    RAYON_NUM_THREADS=2 \
    OXDOCX_FONTS_DIR=/usr/share/fonts/oxdocx

COPY --from=builder /build/target/release/oxdocx /usr/local/bin/oxdocx
COPY --from=builder /opt/oxdocx-fonts /usr/share/fonts/oxdocx

WORKDIR /work
USER nonroot:nonroot

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/usr/local/bin/oxdocx", "--version"]

ENTRYPOINT ["/usr/local/bin/oxdocx", "--pure-rust", "--font-dir", "/usr/share/fonts/oxdocx"]
CMD ["--help"]

# ==============================================================================
# Stage 2B: Default Debian Bookworm Slim Runtime (~120 MB unpacked)
# ==============================================================================
FROM debian:bookworm-slim AS runtime-slim

LABEL org.opencontainers.image.title="oxdocx" \
      org.opencontainers.image.version="2.2.0" \
      org.opencontainers.image.description="Pure Rust headless DOCX (OOXML) to PDF / PDF/A-2b direct layout engine (debian-slim, 512 MiB RO)" \
      org.opencontainers.image.source="https://github.com/ZuyVladislav/oxdocx" \
      org.opencontainers.image.licenses="Apache-2.0"

ENV MALLOC_ARENA_MAX=2 \
    MALLOC_MMAP_THRESHOLD_=131072 \
    MALLOC_TRIM_THRESHOLD_=131072 \
    RAYON_NUM_THREADS=2 \
    OXDOCX_FONTS_DIR=/usr/share/fonts/oxdocx

RUN groupadd --gid 10001 --system oxdocx \
    && useradd --uid 10001 --gid 10001 --system --no-create-home --shell /usr/sbin/nologin oxdocx \
    && mkdir -p /usr/share/fonts/oxdocx /work \
    && chown oxdocx:oxdocx /work

COPY --from=builder /build/target/release/oxdocx /usr/local/bin/oxdocx
COPY --from=builder /opt/oxdocx-fonts /usr/share/fonts/oxdocx

WORKDIR /work
USER 10001:10001

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/usr/local/bin/oxdocx", "--version"]

ENTRYPOINT ["/usr/local/bin/oxdocx", "--pure-rust", "--font-dir", "/usr/share/fonts/oxdocx"]
CMD ["--help"]

ARG RUST_VERSION=1.100.1
FROM rust:${RUST_VERSION}-bookworm AS source
WORKDIR /src/semlar
COPY Cargo.toml Cargo.lock build.rs ./
COPY benches ./benches
COPY vendor ./vendor
COPY database ./database
COPY scripts ./scripts
COPY src ./src

FROM source AS package-build
ARG TARGETARCH
RUN apt-get update \
    && apt-get install -y --no-install-recommends python3 \
    && rm -rf /var/lib/apt/lists/*
COPY LICENSE THIRD_PARTY.md ./
ENV CARGO_TARGET_DIR=/build
RUN --mount=type=cache,id=semlar-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=semlar-build-${TARGETARCH},target=/build,sharing=locked \
    scripts/package-release --output-dir /packages

FROM scratch AS package
COPY --from=package-build /packages/ /

FROM source AS build
RUN RUSTC_WRAPPER=/src/semlar/scripts/release-rustc \
    RUSTFLAGS="--remap-path-scope=all --remap-path-prefix=/usr/local/cargo=/cargo" \
    CFLAGS="-ffile-prefix-map=/usr/local/cargo=/cargo" \
    CXXFLAGS="-ffile-prefix-map=/usr/local/cargo=/cargo" \
    cargo build --release --locked --bin semlar

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl libgcc-s1 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 semlar \
    && useradd --uid 10001 --gid 10001 --create-home semlar \
    && mkdir -p /data \
    && chown 10001:10001 /data
COPY --from=build /src/semlar/target/release/semlar /usr/local/bin/semlar
ENV HOME=/home/semlar \
    XDG_DATA_HOME=/data \
    SEMLAR_MODEL=potion-base-32M \
    SEMLAR_MODEL_DIR=/data/sem-rs/models/potion-base-32M
USER 10001:10001
WORKDIR /home/semlar
EXPOSE 8787
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
    CMD curl --fail --silent --show-error http://127.0.0.1:8787/ready || exit 1
ENTRYPOINT ["semlar", "--no-interaction"]
CMD ["serve", "--preload", "--host", "0.0.0.0", "--port", "8787"]

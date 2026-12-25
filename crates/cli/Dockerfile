# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS chef
RUN cargo install cargo-chef --locked
WORKDIR /app

FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS deps
COPY --from=planner /app/recipe.json recipe.json

FROM deps AS build-full
ENV FEATURES=import,tag,sqlite,remote
RUN cargo chef cook --release --locked --recipe-path recipe.json -p fulgorart-cli --no-default-features --features "$FEATURES"
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p fulgorart-cli --no-default-features --features "$FEATURES"

FROM deps AS build-importer
ENV FEATURES=import,sqlite,remote
RUN cargo chef cook --release --locked --recipe-path recipe.json -p fulgorart-cli --no-default-features --features "$FEATURES"
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p fulgorart-cli --no-default-features --features "$FEATURES"

FROM deps AS build-remote
ENV FEATURES=tag,remote
RUN cargo chef cook --release --locked --recipe-path recipe.json -p fulgorart-cli --no-default-features --features "$FEATURES"
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p fulgorart-cli --no-default-features --features "$FEATURES"

# BuildKit skips this stage for the importer.
FROM debian:bookworm-slim AS assets
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl unzip
# ONNX Runtime native library, taken from the official PyPI wheel: the
# github.com/microsoft/onnxruntime release downloads are gone (404). Pinned by
# version and sha256; keep ORT_VERSION in line with the `ort` crate's api-NN.
ARG ORT_VERSION=1.24.4
ARG ORT_WHEEL_URL=https://files.pythonhosted.org/packages/6d/ab/5b68110e0460d73fad814d5bd11c7b1ddcce5c37b10177eb264d6a36e331/onnxruntime-1.24.4-cp312-cp312-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl
ARG ORT_WHEEL_SHA256=0d640eb9f3782689b55cfa715094474cd5662f2f137be6a6f847a594b6e9705c
RUN curl -fLo /tmp/ort.whl "$ORT_WHEEL_URL" \
    && echo "$ORT_WHEEL_SHA256  /tmp/ort.whl" | sha256sum -c - \
    && mkdir -p lib \
    && unzip -j -o /tmp/ort.whl "onnxruntime/capi/libonnxruntime.so.$ORT_VERSION" -d lib \
    && ln -sf "libonnxruntime.so.$ORT_VERSION" lib/libonnxruntime.so.1 \
    && ln -sf "libonnxruntime.so.$ORT_VERSION" lib/libonnxruntime.so \
    && rm /tmp/ort.whl
RUN curl -fLo wd-swinv2.onnx \
    'https://huggingface.co/SmilingWolf/wd-swinv2-tagger-v3/resolve/main/model.onnx?download=true'
RUN curl -fLo selected_tags.csv \
    'https://huggingface.co/SmilingWolf/wd-swinv2-tagger-v3/resolve/main/selected_tags.csv?download=true'

FROM debian:bookworm-slim AS runtime
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && ln -s /usr/local/bin/fulgorart-cli /usr/local/bin/cli
ENTRYPOINT ["cli"]

FROM runtime AS importer
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build-importer /app/target/release/fulgorart-cli /usr/local/bin/

FROM runtime AS inference
RUN apt-get update && apt-get install -y --no-install-recommends libstdc++6 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=assets /app/ /app/
ENV ORT_DYLIB_PATH=/app/lib/libonnxruntime.so \
    WD14_MODEL_PATH=/app/wd-swinv2.onnx \
    WD14_LABELS_PATH=/app/selected_tags.csv

FROM tailscale/tailscale:stable AS tailscale
FROM inference AS remote-tagger
COPY --from=tailscale /usr/local/bin/tailscale /usr/local/bin/tailscaled /usr/local/bin/
COPY --from=build-remote /app/target/release/fulgorart-cli /usr/local/bin/
COPY --chmod=755 deploy/tailscale-entrypoint.sh /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/tailscale-entrypoint.sh"]
CMD ["tag"]

FROM inference AS full
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build-full /app/target/release/fulgorart-cli /usr/local/bin/

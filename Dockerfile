# syntax=docker/dockerfile:1.7
# The RefMD server image: an Elixir release with the protocol core as a NIF and
# the web client built to WebAssembly.
#
# Build:  docker build -t refmd .
# Run:    see docs/operations.md.
#
# Debian trixie provides OpenSSL 3.5, which the access token signatures
# (ML-DSA-87) require.

ARG ELIXIR_VERSION=1.20.5
ARG OTP_VERSION=29.1.2
ARG DEBIAN_VERSION=trixie-20261123-slim

ARG BUILDER_IMAGE="docker.io/hexpm/elixir:${ELIXIR_VERSION}-erlang-${OTP_VERSION}-debian-${DEBIAN_VERSION}"
ARG RUNNER_IMAGE="docker.io/debian:${DEBIAN_VERSION}"

# Default empty prebuilt assets stage for standalone `docker build`.
# CI overrides this via `--build-context prebuilt=...` with pre-compiled WASM
# and official plugins built once across architectures.
FROM ${RUNNER_IMAGE} AS prebuilt
RUN mkdir -p /prebuilt

FROM ${BUILDER_IMAGE} AS builder

ARG TARGETARCH
ARG PREBUILT_ASSETS=false

# install build dependencies: a C toolchain for the NIF and SQLCipher, and
# Clang for the WebAssembly build of the web client
RUN --mount=type=cache,target=/var/cache/apt,sharing=locked \
    --mount=type=cache,target=/var/lib/apt,sharing=locked \
    apt-get update \
  && apt-get install -y --no-install-recommends build-essential git curl ca-certificates clang \
     cmake pkg-config perl

# install Rust; the toolchain itself is pinned by rust-toolchain.toml
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
  | sh -s -- -y --no-modify-path --profile minimal --default-toolchain none

# prepare build dir
WORKDIR /app

# install hex + rebar
RUN mix local.hex --force \
  && mix local.rebar --force

# set build ENV
ENV MIX_ENV="prod"

# install mix dependencies
COPY mix.exs mix.lock ./
RUN mix deps.get --only $MIX_ENV
RUN mkdir config

# copy compile-time config files before we compile dependencies
# to ensure any relevant config change will trigger the dependencies
# to be re-compiled.
COPY config/config.exs config/${MIX_ENV}.exs config/
RUN mix deps.compile

# install the pinned Rust toolchain and asset tooling before copying workspace
# sources so code edits never invalidate toolchain or wasm-bindgen setup
COPY rust-toolchain.toml ./
RUN rustup show active-toolchain || rustup toolchain install
RUN if [ "$PREBUILT_ASSETS" != "true" ]; then mix assets.setup; fi

# the Rust workspace: the protocol core, the NIF, and the clients
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY sdk/rust sdk/rust
# the official plugins, which the web client fetches when it needs them
COPY plugins plugins
COPY native native

COPY priv priv
COPY lib lib

# Compile the release (with persistent Cargo caches so unchanged crates skip rebuilds)
RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=cargo-target-${TARGETARCH},target=/app/target,sharing=locked \
    --mount=type=cache,id=nif-target-${TARGETARCH},target=/app/native/refmd_nif/target,sharing=locked \
    mix compile

# Overlay prebuilt web assets when provided by CI, otherwise compile WASM and
# official plugins inside the container using persistent Cargo caches.
COPY --from=prebuilt /prebuilt/ /app/priv/static/
RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=cargo-target-${TARGETARCH},target=/app/target,sharing=locked \
    --mount=type=cache,id=plugins-target-${TARGETARCH},target=/app/plugins/target,sharing=locked \
    if [ "$PREBUILT_ASSETS" != "true" ]; then mix assets.deploy; fi

# Changes to config/runtime.exs don't require recompiling the code
COPY config/runtime.exs config/

RUN mix release \
  && strip --strip-unneeded /app/_build/${MIX_ENV}/rel/refmd/lib/refmd-*/priv/native/*.so 2>/dev/null || true \
  && rm -rf /app/_build/${MIX_ENV}/rel/refmd/erts-*/include \
            /app/_build/${MIX_ENV}/rel/refmd/erts-*/src \
            /app/_build/${MIX_ENV}/rel/refmd/erts-*/doc \
            /app/_build/${MIX_ENV}/rel/refmd/erts-*/man

# start a new build stage so that the final image will only contain
# the compiled release and other runtime necessities
FROM ${RUNNER_IMAGE} AS final

LABEL org.opencontainers.image.source="https://github.com/refmdio/refmd" \
      org.opencontainers.image.description="RefMD — end-to-end encrypted collaborative Markdown server and web client" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"

# Use Debian's built-in C.UTF-8 locale instead of installing the ~30MB locales package,
# and install only shared runtime libraries (libssl3t64 instead of full openssl CLI).
RUN apt-get update \
  && apt-get install -y --no-install-recommends libstdc++6 libssl3t64 libncurses6 libsctp1 ca-certificates tini \
  && rm -rf /var/lib/apt/lists/* /var/cache/apt/* /usr/share/doc/* /usr/share/man/*

ENV LANG=C.UTF-8
ENV LC_ALL=C.UTF-8

WORKDIR "/app"
RUN chown nobody /app \
  && mkdir -p /var/lib/refmd/storage \
  && chown nobody /var/lib/refmd/storage

# set runner ENV
ENV MIX_ENV="prod"
# The server starts with `bin/refmd start`; Erlang distribution stays off
# unless the deployment is clustered (Refmd.Cluster).
ENV PHX_SERVER=true
ENV RELEASE_DISTRIBUTION=none

# Only copy the final release from the build stage
COPY --from=builder --chown=nobody:root /app/_build/${MIX_ENV}/rel/refmd ./

USER nobody

VOLUME /var/lib/refmd/storage
EXPOSE 4000

ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["/app/bin/refmd", "start"]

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

FROM ${BUILDER_IMAGE} AS builder

# install build dependencies: a C toolchain for the NIF and SQLCipher, and
# Clang for the WebAssembly build of the web client
RUN apt-get update \
  && apt-get install -y --no-install-recommends build-essential git curl ca-certificates clang \
     cmake pkg-config perl \
  && rm -rf /var/lib/apt/lists/*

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

# the Rust workspace: the protocol core, the NIF, and the clients
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
COPY crates crates
# the official plugins, which the web client fetches when it needs them
COPY plugins plugins
COPY native native
RUN rustup show active-toolchain || rustup toolchain install

RUN mix assets.setup

COPY priv priv

COPY lib lib

# Compile the release
RUN mix compile


# compile assets
RUN mix assets.deploy

# Changes to config/runtime.exs don't require recompiling the code
COPY config/runtime.exs config/

RUN mix release

# start a new build stage so that the final image will only contain
# the compiled release and other runtime necessities
FROM ${RUNNER_IMAGE} AS final

LABEL org.opencontainers.image.source="https://github.com/refmdio/refmd" \
      org.opencontainers.image.description="RefMD — end-to-end encrypted collaborative Markdown server and web client" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"

RUN apt-get update \
  && apt-get install -y --no-install-recommends libstdc++6 openssl libncurses6 locales ca-certificates tini \
  && rm -rf /var/lib/apt/lists/*

# Set the locale
RUN sed -i '/en_US.UTF-8/s/^# //g' /etc/locale.gen \
  && locale-gen

ENV LANG=en_US.UTF-8
ENV LANGUAGE=en_US:en
ENV LC_ALL=en_US.UTF-8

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

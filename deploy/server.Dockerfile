# The codehub server, built from the repository root: docker build -f deploy/server.Dockerfile .
#
# Base images are pinned by digest, with the tag kept for the reader. The build stage is the
# Rust release rust-toolchain.toml names, and the web stage a release of the Node line
# web/.node-version names. Mover: the .github/ owner in CODEOWNERS (@sauce-git) moves the digests
# when a newer image is published.
FROM node:26.15.1-trixie-slim@sha256:a74d637856659a6f5bb7e8e815a0c9c0be1901711ae0d0279c1e8a53e8d0c27e AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM rust:1.100.1-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2 AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p codehub \
    && cp target/release/codehub /codehub

FROM debian:trixie-slim@sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2
RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home --shell /usr/sbin/nologin codehub
COPY --from=build /codehub /usr/local/bin/codehub
# The web role's static files (ADR 0127), at its --web-root default.
COPY --from=web /web/dist /usr/share/codehub/web
USER 10001
EXPOSE 8080
ARG IMAGE_VERSION
ARG IMAGE_REVISION
LABEL org.opencontainers.image.version="${IMAGE_VERSION}" \
      org.opencontainers.image.revision="${IMAGE_REVISION}"
ENTRYPOINT ["/usr/local/bin/codehub"]

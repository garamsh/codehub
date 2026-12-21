# The ch CLI as a release artefact (ADR 0086), built from the repository root:
# docker build -f deploy/ch.Dockerfile .
#
# The final stage holds two static binaries for other images to copy: `ch`, and `actions-to-checks`
# beside it (ADR 0104). The build stage is the musl
# image of the Rust release rust-toolchain.toml names, whose target links statically, pinned as in
# server.Dockerfile, with the same mover.
FROM rust:1.100.1-alpine@sha256:18f976945a72e7862f00f6aa3b3c96e4abb0db4316dbb098498b0eb1b936c915 AS build
RUN apk add --no-cache build-base
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p ch -p actions-to-checks \
    && cp target/release/ch /ch \
    && cp target/release/actions-to-checks /actions-to-checks

FROM scratch
COPY --from=build /ch /usr/local/bin/ch
COPY --from=build /actions-to-checks /usr/local/bin/actions-to-checks
USER 10001
ARG IMAGE_VERSION
ARG IMAGE_REVISION
LABEL org.opencontainers.image.version="${IMAGE_VERSION}" \
      org.opencontainers.image.revision="${IMAGE_REVISION}"
ENTRYPOINT ["/usr/local/bin/ch"]

# The codehub runner, built from the repository root: docker build -f deploy/runner.Dockerfile .
#
# The image also holds the job agent `job-agent`, which the host driver starts for each job
# (ADR 0096). The runtime stage keeps /bin/sh and coreutils, because the agent runs a job's
# command under /bin/sh -c. Base images are pinned as in server.Dockerfile, with the same mover.
FROM rust:1.100.1-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2 AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p codehub-runner -p job-agent \
    && cp target/release/codehub-runner /codehub-runner \
    && cp target/release/job-agent /job-agent

FROM debian:trixie-slim@sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2
RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home --shell /bin/sh codehub
COPY --from=build /codehub-runner /usr/local/bin/codehub-runner
COPY --from=build /job-agent /usr/local/bin/job-agent
USER 10001
ARG IMAGE_VERSION
ARG IMAGE_REVISION
LABEL org.opencontainers.image.version="${IMAGE_VERSION}" \
      org.opencontainers.image.revision="${IMAGE_REVISION}"
ENTRYPOINT ["/usr/local/bin/codehub-runner"]

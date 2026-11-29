# The finales-rs server as a container image. Works with Docker and Podman.
#
#   docker build -t finales-rs .
#   docker run -p 127.0.0.1:13371:13371 -v finales-data:/data -e FINALES_ADMIN_PASSWORD=<at least 10 characters> finales-rs
#
# The server speaks plain HTTP: publish the port on 127.0.0.1 as above and
# put a reverse proxy with TLS in front (packaging/compose.yaml shows one).
#
# The image is published by .github/workflows/container.yml as
# ghcr.io/helge-stein-group/finales-rs.

# Both base images are pinned by digest (the tag in front is for readers
# only). Dependabot proposes new digests; by hand, the current one is the
# `docker-content-digest` header of
#   https://registry-1.docker.io/v2/library/<image>/manifests/<tag>
# (with a pull token from auth.docker.io and an Accept header for
# application/vnd.oci.image.index.v1+json), or the "Index digest" shown on
# Docker Hub, or `docker buildx imagetools inspect <image>:<tag>`.
FROM rust:1-slim-bookworm@sha256:bb875b0f8ce726053e259034848c471840e96bfe591fd52556178ae9a05e6126 AS build
WORKDIR /src
# The interface and the guide are compiled into the binary, so the build
# needs them next to the crates.
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY crates crates
COPY ui ui
COPY docs docs
COPY examples examples
RUN cargo build --release --locked -p finales-cli

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
LABEL org.opencontainers.image.title="finales-rs" \
      org.opencontainers.image.description="A broker for laboratory work with a process engine: FINALES2 rewritten in Rust." \
      org.opencontainers.image.source="https://github.com/Helge-Stein-Group/FINALES-rs" \
      org.opencontainers.image.licenses="MIT"
# An unprivileged account that owns the data directory.
RUN useradd --system --uid 10001 --home-dir /data --shell /usr/sbin/nologin finales \
    && mkdir /data && chown finales:finales /data
COPY --from=build /src/target/release/finales /usr/local/bin/finales
COPY packaging/container-entrypoint.sh /usr/local/bin/container-entrypoint.sh
COPY LICENSE NOTICE.md AUTHORS.md SECURITY.md /usr/share/doc/finales/
USER finales
ENV FINALES_DATA_DIR=/data
VOLUME /data
EXPOSE 13371
# The server has nothing to finish when it is stopped: every change is in
# the journal before it is answered. Stopping at once saves the ten seconds
# a runtime otherwise waits.
STOPSIGNAL SIGKILL
# Inside a container the server has to listen on every interface of the
# container; which interfaces of the host reach it is decided by how the
# port is published (see above).
ENTRYPOINT ["/usr/local/bin/container-entrypoint.sh"]
CMD ["server", "start", "--ip", "0.0.0.0", "--port", "13371"]

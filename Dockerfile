# The finales-rs server as a container image. Works with Docker and Podman.
#
#   docker build -t finales-rs .
#   docker run -p 13371:13371 -v finales-data:/data -e FINALES_ADMIN_PASSWORD=<at least 8 characters> finales-rs
#
# The image is published by .github/workflows/container.yml as
# ghcr.io/helge-stein-group/finales-rs.

FROM rust:1-slim-bookworm AS build
WORKDIR /src
# The interface and the guide are compiled into the binary, so the build
# needs them next to the crates.
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY crates crates
COPY ui ui
COPY docs docs
COPY examples examples
RUN cargo build --release --locked -p finales-cli

FROM debian:bookworm-slim
LABEL org.opencontainers.image.title="finales-rs" \
      org.opencontainers.image.description="A broker for laboratory work with a process engine: FINALES2 rewritten in Rust." \
      org.opencontainers.image.source="https://github.com/Helge-Stein-Group/FINALES-rs" \
      org.opencontainers.image.licenses="MIT"
# An unprivileged account that owns the data directory.
RUN useradd --system --uid 10001 --home-dir /data --shell /usr/sbin/nologin finales \
    && mkdir /data && chown finales:finales /data
COPY --from=build /src/target/release/finales /usr/local/bin/finales
COPY packaging/container-entrypoint.sh /usr/local/bin/container-entrypoint.sh
COPY LICENSE NOTICE.md AUTHORS.md /usr/share/doc/finales/
USER finales
ENV FINALES_DATA_DIR=/data
VOLUME /data
EXPOSE 13371
# The server has nothing to finish when it is stopped: every change is in
# the journal before it is answered. Stopping at once saves the ten seconds
# a runtime otherwise waits.
STOPSIGNAL SIGKILL
ENTRYPOINT ["/usr/local/bin/container-entrypoint.sh"]
CMD ["server", "start", "--ip", "0.0.0.0", "--port", "13371"]

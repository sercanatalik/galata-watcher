# galata-watcher: the four binaries, the voice offer and the cereyan lane, in
# one image. (The voice service itself runs on the host, where the voice
# model is; only the tool that offers it a message is here.)
#
#   docker buildx build --platform linux/amd64,linux/arm64 -t galata-watcher .
#
# The binaries are built against glibc on Debian bookworm, the same release
# the runtime image is based on. (Not static musl: reqwest's rustls uses
# aws-lc-rs, whose C build is the fragile part on musl.)

FROM rust:1.98.1-bookworm AS build
WORKDIR /src
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked \
        -p galata-watcher-poll -p galata-watcher-stream -p galata-watcher-api -p galata-notify \
 && cargo build --release --locked -p galata-voice --bin galata-voice-offer \
 && mkdir /out \
 && cp target/release/galata-watcher-poll target/release/galata-watcher-stream \
       target/release/galata-watcher-api target/release/galata-notify \
       target/release/galata-voice-offer /out/

FROM python:3.12-slim-bookworm
COPY --from=ghcr.io/astral-sh/uv:0.13.8 /uv /usr/local/bin/uv
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 10001 --create-home watcher \
 && mkdir /data && chown watcher /data

WORKDIR /app/lane
COPY lane/pyproject.toml lane/uv.lock ./
RUN uv sync --frozen --no-dev
COPY lane/lane.toml lane/cereyan.toml ./
COPY lane/flows ./flows
COPY --from=build /out/ /usr/local/bin/

# cereyan 4 does not open a store written by 3.x, so it has a folder of its own;
# /data/cereyan, where there is one, is the 3.x run history. No flow reads it.
ENV CEREYAN_HOME=/data/cereyan-4 \
    PATH=/app/lane/.venv/bin:$PATH
USER watcher
# The lane. The API service in compose.yaml runs the same image with its
# own command. cereyan's UI listens only inside the container.
CMD ["cereyan", "serve", ".", "--host", "127.0.0.1", "--port", "4200", "--no-open"]

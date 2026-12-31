# Switchboard, its worker, the two MCP servers and the proxy. Build it from the repo's root:
# docker build -f examples/sandbox/Dockerfile .
FROM rust:1-slim-bookworm AS server
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p switchboard-server

FROM python:3.13-slim-bookworm
COPY --from=ghcr.io/astral-sh/uv:0.14 /uv /usr/local/bin/
COPY --from=server /src/target/release/switchboard-server /usr/local/bin/
WORKDIR /app
COPY . .
RUN uv sync --frozen --no-cache --no-dev --package switchboard-sandbox --package switchboard-langgraph
# Postgres won't run as root.
RUN useradd --create-home switchboard \
  && install --directory --owner switchboard --group switchboard /data
USER switchboard
WORKDIR /app/examples/sandbox
CMD ["/app/.venv/bin/supervisord", "-c", "/app/examples/sandbox/supervisord.conf"]

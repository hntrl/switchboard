FROM node:24-bookworm
RUN apt-get update \
  && apt-get install -y --no-install-recommends jq ripgrep \
  && rm -rf /var/lib/apt/lists/* \
  && corepack enable
RUN curl -fsSL https://cli.langsmith.com/install.sh | VERSION=v0.9.1 sh \
  && langsmith --version
WORKDIR /workspace

FROM node:24-bookworm
RUN apt-get update \
  && apt-get install -y --no-install-recommends jq ripgrep \
  && rm -rf /var/lib/apt/lists/* \
  && corepack enable
RUN git config --system user.name worker-agent \
  && git config --system user.email worker-agent@localhost
WORKDIR /workspace

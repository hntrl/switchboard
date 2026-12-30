FROM node:24-bookworm
RUN apt-get update \
  && apt-get install -y --no-install-recommends gh jq ripgrep \
  && rm -rf /var/lib/apt/lists/* \
  && corepack enable
# `gh` won't send a request without a token. The sandbox's proxy puts the real one in its place.
RUN mkdir -p /root/.config/gh \
  && printf 'github.com:\n    oauth_token: placeholder\n    user: x-access-token\n    git_protocol: https\n' \
    > /root/.config/gh/hosts.yml
RUN git config --system user.name blank-agent \
  && git config --system user.email blank-agent@localhost
WORKDIR /workspace

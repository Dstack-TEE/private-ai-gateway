FROM node:24-bookworm-slim@sha256:873f586f3794f52281bd039bf02c048a0be08fde619338f9941bad1eb6b34530 AS release

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl git gnupg gpgv jq openssh-client unzip \
    && rm -rf /var/lib/apt/lists/*

# Bookworm's GitHub CLI predates artifact attestation verification.
RUN set -eu; \
    version=2.106.0; \
    asset="gh_${version}_linux_amd64.tar.gz"; \
    curl --fail --silent --show-error --location --retry 3 --output "/tmp/$asset" \
        "https://github.com/cli/cli/releases/download/v$version/$asset"; \
    printf '%s  %s\n' a476449fa9625413c54a3734eded62e9e480e49f421ff08e7f3b3879c059a033 "/tmp/$asset" \
        | sha256sum --check; \
    tar -xzf "/tmp/$asset" --strip-components=2 -C /usr/local/bin "gh_${version}_linux_amd64/bin/gh"; \
    rm "/tmp/$asset"

WORKDIR /opt/desktop
COPY package.json package-lock.json ./
RUN npm ci --ignore-scripts
COPY scripts/ scripts/
COPY packaging/ packaging/
COPY src-tauri/tauri.conf.json src-tauri/tauri.conf.json
COPY src-tauri/installer/linux-preremove.sh src-tauri/installer/linux-preremove.sh

FROM release AS winget

RUN set -eu; \
    version=2.17.2; \
    asset="komac-$version-x86_64-unknown-linux-gnu.tar.gz"; \
    curl --fail --silent --show-error --location --retry 3 --output "/tmp/$asset" \
        "https://github.com/russellbanks/Komac/releases/download/v$version/$asset"; \
    printf '%s  %s\n' b03b020eec98acfb0b53e284a6e21815b884be33de6785b97e7a120f0e748966 "/tmp/$asset" \
        | sha256sum --check; \
    tar -xzf "/tmp/$asset" -C /usr/local/bin komac; \
    rm "/tmp/$asset"

FROM archlinux:base-devel@sha256:949ecb1661609ab7e8f6854ba03efd62792e7a796313738e94b040c095c20d91 AS aur-verify

WORKDIR /opt/desktop
COPY scripts/verify-aur.sh scripts/verify-aur.sh
COPY packaging/linux-signing-key.asc packaging/linux-signing-key.asc

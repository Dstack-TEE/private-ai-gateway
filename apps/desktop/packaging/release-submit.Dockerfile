FROM node:26-bookworm-slim@sha256:c54438ba7af5c051f986abcbd084d07111a0c442343f3c27941806a4dddcb57c AS release

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl gh git gnupg gpgv jq openssh-client unzip \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /opt/desktop
COPY package.json package-lock.json ./
RUN npm_package="$(node -p 'require("./package.json").packageManager')" \
    && npm install --global --ignore-scripts --no-audit --no-fund "$npm_package" \
    && npm ci --ignore-scripts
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

FROM archlinux:base-devel@sha256:25f10772416c8021a1a6bbdc2598c76b71645cc405335b52c02d13bdf37059a3 AS aur-verify

WORKDIR /opt/desktop
COPY scripts/verify-aur.sh scripts/verify-aur.sh
COPY packaging/linux-signing-key.asc packaging/linux-signing-key.asc

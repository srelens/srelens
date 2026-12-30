# syntax=docker/dockerfile:1

# ---- Stage 1: build the frontend bundle -------------------------------------
FROM node:26-slim@sha256:a74d637856659a6f5bb7e8e815a0c9c0be1901711ae0d0279c1e8a53e8d0c27e AS frontend
WORKDIR /src
# package.json alone, ahead of the lockfile: it names the pnpm version, and
# copying it by itself keeps the pnpm install layer cached when only the
# lockfile moves.
COPY package.json ./
# pnpm via npm, not corepack: Node 26 ships without corepack (it was unbundled
# upstream), so `corepack enable` is a command-not-found in this image. The
# version comes from `packageManager` -- the same field pnpm/action-setup reads
# in CI -- because a hardcoded one here is a second source of truth, and it was
# wrong: the image ran pnpm 9 against a lockfile written by 11, and pnpm 9
# cannot see the overrides in pnpm-workspace.yaml at all, so every frozen
# install failed with ERR_PNPM_LOCKFILE_CONFIG_MISMATCH.
RUN npm install -g "pnpm@$(node -p "require('./package.json').packageManager.split('@').pop()")"
COPY pnpm-workspace.yaml pnpm-lock.yaml ./
# Every workspace member's manifest must land before install: @srelens/desktop
# depends on @srelens/core as workspace:*, and pnpm cannot link a package whose
# package.json is not in the image.
COPY apps/desktop/package.json apps/desktop/package.json
COPY packages/core/package.json packages/core/package.json
COPY packages/ui-kit/package.json packages/ui-kit/package.json
COPY packages/ui-next/package.json packages/ui-next/package.json
RUN pnpm install --frozen-lockfile
# Sources after install, so a source-only change does not re-run install.
COPY packages/core packages/core
COPY packages/ui-kit packages/ui-kit
COPY packages/ui-next packages/ui-next
# Core validates native components against the canonical schema at build/runtime.
COPY schemas schemas
COPY apps/desktop apps/desktop
RUN pnpm --filter @srelens/desktop build

# ---- Stage 2: build the headless server binary ------------------------------
FROM rust:1-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS backend
WORKDIR /src
# Only C toolchain + perl are needed (no GTK/webkit — this binary isn't Tauri).
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config perl make && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates crates
COPY apps/desktop/src-tauri apps/desktop/src-tauri
# apps/tui is a workspace member too, and cargo loads every member's manifest
# even when a single package is being built -- with an explicit [[bin]] path
# it checks that src/main.rs is really where the manifest says. Nothing here
# builds or ships the TUI; the workspace just has to be whole, and without
# this the server build stops at "failed to load manifest for workspace
# member /src/apps/tui".
COPY apps/tui apps/tui
# So is apps/gpui, the 1.5 window (#1172), for the same reason: loaded, never
# built here.
COPY apps/gpui apps/gpui
# The sidecar protocol crate (#576) is a workspace member and a dependency of
# srelens-plugin-host, so the build needs it as well as the whole workspace.
COPY sdk/protocol sdk/protocol
COPY sdk/rust sdk/rust
COPY sdk/examples/hello-world/rust sdk/examples/hello-world/rust
# rust-embed reads apps/desktop/dist at compile time; copy the built bundle in.
COPY --from=frontend /src/apps/desktop/dist apps/desktop/dist
# Stripped by [profile.release] in the root Cargo.toml.
RUN cargo build --release -p srelens-server --bin srelens-server

# ---- Stage 3: slim runtime --------------------------------------------------
FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c AS runtime
ARG KUBECTL_VERSION=v1.36.3
# Helm is pinned to the 3.x line on purpose: Helm 4 has breaking CLI/behavior
# changes the helm capabilities aren't validated against yet.
ARG HELM_VERSION=v3.21.3
ARG TARGETARCH
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates bash curl jq tar \
    && rm -rf /var/lib/apt/lists/* \
    # kubectl (downloaded, then verified against upstream-published sha256 before chmod)
    && curl -fsSL "https://dl.k8s.io/release/${KUBECTL_VERSION}/bin/linux/${TARGETARCH}/kubectl" \
       -o /usr/local/bin/kubectl \
    && echo "$(curl -fsSL "https://dl.k8s.io/release/${KUBECTL_VERSION}/bin/linux/${TARGETARCH}/kubectl.sha256")  /usr/local/bin/kubectl" | sha256sum -c - \
    && chmod 0755 /usr/local/bin/kubectl \
    # helm (downloaded to a file, verified against upstream-published sha256sum, then extracted)
    && curl -fsSL "https://get.helm.sh/helm-${HELM_VERSION}-linux-${TARGETARCH}.tar.gz" -o /tmp/helm.tgz \
    && echo "$(curl -fsSL "https://get.helm.sh/helm-${HELM_VERSION}-linux-${TARGETARCH}.tar.gz.sha256sum" | awk '{print $1}')  /tmp/helm.tgz" | sha256sum -c - \
    && tar -xz -C /tmp -f /tmp/helm.tgz && mv "/tmp/linux-${TARGETARCH}/helm" /usr/local/bin/helm \
       && chmod 0755 /usr/local/bin/helm && rm -rf /tmp/helm.tgz "/tmp/linux-${TARGETARCH}" \
    # non-root user + owned data dir (GID pinned to match k8s runAsGroup/fsGroup)
    && groupadd -g 10001 srelens \
    && useradd --system --uid 10001 --gid 10001 --create-home --home-dir /home/srelens srelens \
    && mkdir -p /data && chown srelens:srelens /data
COPY --from=backend /src/target/release/srelens-server /usr/local/bin/srelens-server
USER srelens
ENV SRELENS_DATA=/data
# Belt-and-suspenders glibc arena cap (mostly moot with jemalloc as the
# binary's global allocator, but a safe default if that ever changes).
ENV MALLOC_ARENA_MAX=2
EXPOSE 8080
VOLUME ["/data"]
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1
ENTRYPOINT ["srelens-server", "serve", "0.0.0.0:8080"]

# syntax=docker/dockerfile:1.7
#
# Multi-stage Cloud Linux Sidecar image for `oms-ext-workspace` (`extensions/workspace`).
#
# Build from the repository root:
#   docker build -f deploy/workspace-sidecar/Dockerfile -t o-machine/workspace-sidecar:latest .
#
# Design notes:
# - Zero `--privileged`, zero `/var/run/docker.sock`, zero `bwrap`/`systemd` dependency.
# - Runs as unprivileged user `workspace` (UID 10001) compatible with `cap_drop: [ALL]`
#   and `security_opt: [no-new-privileges:true]`.
# - On Linux kernels >= 5.13, `oms-ext-workspace` automatically layers Landlock filesystem
#   confinement and `oom_score_adj = +1000` onto child commands via zero-`unsafe` self-reexec.

ARG RUST_IMAGE=rust:1-bookworm
FROM ${RUST_IMAGE} AS builder

WORKDIR /src

# Copy the full workspace to resolve path dependencies cleanly.
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY apps ./apps
COPY extensions ./extensions

RUN cargo build --release \
    -p om-ext-workspace \
    --no-default-features \
    --features host \
    --bin oms-ext-workspace

FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    bash \
    ca-certificates \
    curl \
    git \
    jq \
    python3 \
    python3-pip \
    python3-venv \
    ripgrep \
    && rm -rf /var/lib/apt/lists/*

RUN useradd --uid 10001 --create-home --home-dir /home/workspace --shell /bin/bash workspace \
    && mkdir -p /workspace /var/lib/om-workspace-spool \
    && chown -R workspace:workspace /workspace /var/lib/om-workspace-spool

COPY --from=builder /src/target/release/oms-ext-workspace /usr/local/bin/oms-ext-workspace

USER workspace:workspace
WORKDIR /workspace

ENV HOME=/home/workspace \
    OMACHINE_WORKSPACE_DIR=/workspace \
    OMACHINE_WORKSPACE_SPOOL_DIR=/var/lib/om-workspace-spool \
    OMACHINE_WORKSPACE_GROUP=ws \
    OMACHINE_WORKSPACE_SANDBOX=auto \
    RUST_LOG=info

ENTRYPOINT ["/usr/local/bin/oms-ext-workspace", "serve"]

# Everything that builds, checks and tests the project. Only Docker is needed.
ARG UBUNTU=ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09
# The install tests run on each Ubuntu that compose.yaml names.
ARG TEST_UBUNTU=$UBUNTU

# The toolchain alone. `make update` runs here, so that it works when Cargo.lock
# does not match the manifests, which the next stage cannot be built from.
FROM $UBUNTU AS toolchain

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl gcc jq libc6-dev \
 && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH

# rustup-init checks each part of the toolchain against the release manifest.
ARG RUSTUP_VERSION=1.29.4
ARG RUSTUP_SHA256=dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13
RUN curl -fsSL -o /tmp/rustup-init \
      "https://static.rust-lang.org/rustup/archive/$RUSTUP_VERSION/x86_64-unknown-linux-gnu/rustup-init" \
 && echo "$RUSTUP_SHA256  /tmp/rustup-init" | sha256sum -c - \
 && chmod +x /tmp/rustup-init \
 && /tmp/rustup-init -y --no-modify-path --profile minimal \
      --default-toolchain 1.99.1 --component clippy,rustfmt \
 && rm /tmp/rustup-init

# Run the command as whoever owns the folder it starts in, so that the files it
# writes belong to them. Under rootless Docker that owner appears as root, which
# is the invoking user. Under regular Docker it is their own user ID.
COPY --chmod=755 <<'SH' /usr/local/bin/as-owner
#!/bin/sh
set -eu
[ "$(id -u)" -eq 0 ] || exec "$@"
uid=$(stat -c %u .)
gid=$(stat -c %g .)
exec setpriv --reuid="$uid" --regid="$gid" --clear-groups -- "$@"
SH

WORKDIR /work
ENV HOME=/tmp
ENTRYPOINT ["as-owner"]

# Builds and checks. Download the crates now, so that they need no network. Cargo
# only needs each target to exist in order to read the manifests.
FROM toolchain AS tools
COPY Cargo.toml Cargo.lock ./
COPY hook/Cargo.toml hook/
COPY cli/Cargo.toml cli/
RUN mkdir -p hook/src cli/src \
 && touch hook/src/lib.rs hook/src/main.rs cli/src/main.rs \
 && cargo fetch --locked \
 && chmod -R a+rwX "$CARGO_HOME"

ENV CARGO_NET_OFFLINE=true

# A fresh machine for the install tests: an invented user with sudo, in the adm
# group, and a project folder. Sudo keeps the caller's limit on core files, which
# compose.yaml sets. It would otherwise set it to 0.
FROM $TEST_UBUNTU AS install-test
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      sudo logrotate faketime aptitude python3-apt procps \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home --shell /bin/bash --groups sudo,adm sam \
 && printf '%s\n' 'sam ALL=(ALL) NOPASSWD: ALL' 'Defaults rlimit_core=user' >/etc/sudoers.d/sam \
 && chmod 440 /etc/sudoers.d/sam \
 && install -d -o sam -g sam /home/sam/web \
 # The image deletes downloaded packages, which a real machine does not. The
 # timed test needs them kept.
 && rm /etc/apt/apt.conf.d/docker-clean
USER sam

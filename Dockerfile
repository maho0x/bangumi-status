# syntax=docker/dockerfile:1
# The probe as a static binary in an empty image. Cross-compiled on the build
# host with cargo-zigbuild (no emulation), so multi-arch builds stay fast.
# TLS roots are bundled in the binary; containers never self-update (pull a
# new image instead).

FROM --platform=$BUILDPLATFORM rust:1-slim-bookworm AS builder
ARG TARGETARCH
# The release tag (v2.1.0 → 2.1.0), so the probe reports the version it was
# released as; unset in local builds, which report the crate version.
ARG BGS_VERSION=
RUN apt-get update \
 && apt-get install -y --no-install-recommends python3-pip \
 && rm -rf /var/lib/apt/lists/* \
 && pip3 install --break-system-packages --no-cache-dir ziglang cargo-zigbuild
WORKDIR /src
COPY . .
RUN case "$TARGETARCH" in \
      amd64) T=x86_64-unknown-linux-musl ;; \
      arm64) T=aarch64-unknown-linux-musl ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
 && rustup target add "$T" \
 && if [ -n "$BGS_VERSION" ]; then export BGS_VERSION="${BGS_VERSION#v}"; else unset BGS_VERSION; fi \
 && SQLX_OFFLINE=true cargo zigbuild --locked --release --target "$T" -p bgs-probe \
 && cp "target/$T/release/bgs-probe" /probe

FROM scratch
COPY --from=builder /probe /probe
ENV BGS_IN_CONTAINER=1
USER 65534:65534
ENTRYPOINT ["/probe"]

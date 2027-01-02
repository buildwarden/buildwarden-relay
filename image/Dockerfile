# The relay's OCI image: the static relay alone, built by
# `cargo xtask conformance build` from target/conformance (the relay's M2
# design, OCI image) and tagged locally. A release saves that image as
# oci-image_<arch>.tar and pushes it to ghcr.io/buildwarden/relay
# (.github/workflows/release.yml); nothing else pushes it.
FROM scratch
ARG REVISION
ARG VERSION
COPY --chmod=0555 --chown=0:0 relay /relay
USER 65532:65532
ENTRYPOINT ["/relay"]
LABEL org.opencontainers.image.source="https://github.com/buildwarden/buildwarden-relay" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.title="buildwarden-relay" \
      org.opencontainers.image.version="${VERSION}"

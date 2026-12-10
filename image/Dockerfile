# The relay's OCI image: the static relay alone, built by
# `cargo xtask conformance build` from target/conformance (relay design,
# m2-relay-core: OCI image). It is tagged locally and never pushed.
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

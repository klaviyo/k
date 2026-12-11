# syntax=docker/dockerfile:1.7

FROM ironsh/iron-proxy:0.61.0@sha256:973b7adf44a12ded3b58cf67af35a80a8304d82bef0fb943e6467fe4f4020573

USER root
RUN --mount=type=cache,target=/var/cache/apk,sharing=locked \
    apk add --update-cache --cache-dir /var/cache/apk curl jq

COPY services/iron-proxy/iron-proxy.yaml /usr/local/share/iron-proxy/proxy.yaml.default
COPY services/iron-proxy/iron-proxy-tenancy.yaml /usr/local/share/iron-proxy/tenancy.yaml
COPY --chmod=755 services/iron-proxy/entrypoint.sh /entrypoint.sh

# Run as a fixed non-root user. USER root above is only for `apk add`. 65532 is
# the uid the upstream iron-proxy Helm chart runs the image as. The entrypoint
# writes only to /etc/iron-proxy and /certs; pods mount both as emptyDirs, and
# they are pre-created here so the image also starts without those mounts.
RUN addgroup -g 65532 -S iron-proxy \
    && adduser -u 65532 -S -D -H -G iron-proxy iron-proxy \
    && mkdir -p /etc/iron-proxy /certs \
    && chown -R 65532:65532 /etc/iron-proxy /certs
USER 65532:65532

EXPOSE 8080

ENTRYPOINT ["/entrypoint.sh"]

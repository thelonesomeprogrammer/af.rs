# syntax=docker/dockerfile:1
# af.rs: a static musl binary on an empty (scratch) image.

FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev gcc
WORKDIR /src

# Behind a TLS-intercepting proxy, pass its CA bundle as a build secret:
#   docker build --secret id=cacert,src=/path/to/ca.crt .
# Build the dependencies first so source changes do not rebuild them.
COPY Cargo.toml Cargo.lock ./
RUN --mount=type=secret,id=cacert,required=false \
    if [ -f /run/secrets/cacert ]; then export CARGO_HTTP_CAINFO=/run/secrets/cacert; fi \
    && mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
    && cargo build --release --locked \
    && rm -rf src

COPY src src
RUN touch src/main.rs src/lib.rs \
    && cargo build --release --locked --offline \
    && cp target/release/afrs /afrs \
    && mkdir -p /skel/config /skel/data

FROM scratch
LABEL org.opencontainers.image.title="af.rs" \
      org.opencontainers.image.description="Automatic file rename service: a headless, low-footprint FileBot alternative" \
      org.opencontainers.image.source="https://github.com/thelonesomeprogrammer/af.rs" \
      org.opencontainers.image.licenses="GPL-3.0-or-later"
COPY --from=build /afrs /afrs
# Writable mount points for the default non-root user (override with `user:` in compose).
COPY --from=build --chown=1000:1000 /skel/ /
USER 1000:1000
VOLUME ["/config"]
# Review web UI, when enabled with AF_WEB_LISTEN=0.0.0.0:8080.
EXPOSE 8080
ENTRYPOINT ["/afrs"]
CMD ["watch"]

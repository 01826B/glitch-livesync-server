FROM --platform=$BUILDPLATFORM node:26-alpine AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web ./
RUN npm run build

FROM rust:1.99.1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml build.rs ./
COPY src ./src
COPY schema.sql retire-legacy.sql ./
COPY --from=web /web/dist ./web/dist
ARG VERSION=v0.7.31
ARG COMMIT=unknown
ENV VERSION=$VERSION COMMIT=$COMMIT
RUN cargo build --release --locked
COPY LICENSE scripts/notices.py /licenses/
COPY --from=web /web/dist/licenses.md /licenses/web.md
RUN python3 /licenses/notices.py > /licenses/THIRD-PARTY.txt \
    && cp "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" /licenses/rust-standard-library.html \
    && rm /licenses/notices.py

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/mangayomi-livesync /mangayomi-livesync
COPY --from=build /licenses /licenses
USER 65532:65532
ENV LISTEN_ADDR=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["/mangayomi-livesync"]

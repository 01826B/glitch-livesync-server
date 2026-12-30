FROM rust:1.99.1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY src ./src
COPY schema.sql retire-legacy.sql account.html account.js account.css passkeys.html passkeys.js ./
ARG VERSION=v0.7.30
ARG COMMIT=unknown
ENV VERSION=$VERSION COMMIT=$COMMIT
RUN cargo build --release --locked
COPY LICENSE scripts/notices.py /licenses/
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

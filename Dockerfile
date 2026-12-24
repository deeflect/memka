FROM rust:1.89-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /build
COPY Cargo.toml Cargo.lock NOTICE ./
COPY src ./src
RUN cargo build --locked --release --bin memka \
    && test "$(wc -c < target/release/memka)" -le 4718592 \
    && mkdir /data \
    && chown 65532:65532 /data

FROM scratch
COPY --from=build --chown=65532:65532 /data /data
COPY --from=build /build/target/release/memka /memka
USER 65532:65532
EXPOSE 8000
ENTRYPOINT ["/memka", "serve", "--root", "/data", "--bind", "0.0.0.0:8000"]

FROM rust:alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /build
COPY Cargo.toml Cargo.lock NOTICE ./
COPY src ./src
RUN cargo build --locked --release --bin memka \
    && test "$(wc -c < target/release/memka)" -le 4718592 \
    && mkdir /data

FROM scratch
COPY --from=build /data /data
COPY --from=build /build/target/release/memka /memka
EXPOSE 8000
ENTRYPOINT ["/memka", "serve", "--root", "/data", "--bind", "0.0.0.0:8000"]

# syntax=docker/dockerfile:1
# Build from benchmarks/todo-server: docker build --platform linux/arm64 -f rust/Dockerfile -t todo-rust .
FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY schema.sql ./
COPY rust/Cargo.toml rust/Cargo.lock rust/
COPY rust/src rust/src
WORKDIR /src/rust
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/rust/target \
    cargo build --release --locked \
    && cp target/release/todo-server /todo-server \
    && mkdir /data

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /todo-server /usr/local/bin/todo-server
COPY --from=build --chown=nonroot:nonroot /data /data
ENV PORT=8080 DB_PATH=/data/todo.db
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/todo-server"]

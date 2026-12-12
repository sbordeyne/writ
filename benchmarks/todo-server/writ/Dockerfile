# Build from the repository root:
#   docker build --platform linux/arm64 -f benchmarks/todo-server/writ/Dockerfile -t todo-writ .

# 1. The writ compiler.
FROM rust:1-bookworm AS compiler
RUN apt-get update && apt-get install -y --no-install-recommends libsqlite3-dev && rm -rf /var/lib/apt/lists/*
WORKDIR /writ
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY std std
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/writ/target \
    cargo build --release && cp target/release/writ /usr/local/bin/writ

# 2. The app, compiled to a native binary (Cranelift) and linked with libsqlite3.
FROM compiler AS app
COPY benchmarks/todo-server/writ/app.writ /app/app.writ
RUN writ check /app/app.writ && writ build /app/app.writ -o /app/todo-writ

# 3. The runtime image.
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends libsqlite3-0 && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data
COPY --from=app /app/todo-writ /usr/local/bin/todo-writ
ENV PORT=8080 DB_PATH=/data/todo.db
EXPOSE 8080
CMD ["/usr/local/bin/todo-writ"]

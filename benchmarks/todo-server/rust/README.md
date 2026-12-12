# todo-server in Rust

The `../SPEC.md` app built with axum 0.8, tokio, serde, and rusqlite 0.43 (bundled SQLite) on a deadpool pool.
Reads use a pool of `max(4, 2 × CPUs)` connections. Writes go through one connection, because SQLite allows only one writer.
All SQLite calls run on tokio's blocking pool. Tokio uses one worker per CPU it may use, cgroup quota included.

Run natively (from this directory):

    PORT=18082 DB_PATH=/tmp/todo.db cargo run --release
    python3 ../conformance.py http://127.0.0.1:18082

Build and run the image (from `benchmarks/todo-server`):

    docker build --platform linux/arm64 -f rust/Dockerfile -t todo-rust .
    docker run --rm -d --platform linux/arm64 -p 18082:8080 --name todo-rust todo-rust

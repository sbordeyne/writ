# todo-server in Writ

`app.writ` implements [SPEC.md](../SPEC.md) with `std.http` (`Http.serve`, `Http.Router`), `std.json` and the
`Sql` capability (`std.sql`, SQLite through the system's `libsqlite3`). It is compiled to a native binary.

What differs from the Go and Rust versions: the server answers **one request at a time** on one connection to the
database, and closes each connection after its response (no keep-alive). That is how `Http.serve` works today;
the language has no concurrency yet.

Run it natively from the repository root (`writ run` interprets it; `writ build` compiles it):

```sh
PORT=8080 DB_PATH=/tmp/todo.db cargo run -- run benchmarks/todo-server/writ/app.writ
cargo run -- build benchmarks/todo-server/writ/app.writ -o /tmp/todo-writ && PORT=8080 DB_PATH=/tmp/todo.db /tmp/todo-writ
```

Build and run the image (context is the repository root):

```sh
docker build --platform linux/arm64 -f benchmarks/todo-server/writ/Dockerfile -t todo-writ .
docker run --platform linux/arm64 --rm -p 8080:8080 todo-writ
```

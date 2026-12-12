# todo-server in Go

Stack: Go 1.27, `net/http` (`ServeMux` patterns), `encoding/json`, `database/sql` with
`github.com/mattn/go-sqlite3` (cgo, bundled SQLite 3.55). One writer connection, a pool of readers (WAL).

Run natively (needs a C compiler for cgo):

    PORT=18081 DB_PATH=/tmp/todo.db go run .

Build and run the image, from `benchmarks/todo-server`:

    docker build -f go/Dockerfile -t todo-go .
    docker run --rm -p 8080:8080 todo-go

`schema.sql` here is a copy of `../schema.sql` for `go:embed`; `go generate` refreshes it, `go test` checks it.

# Build from benchmarks/todo-server: docker build -f go/Dockerfile -t todo-go .
FROM golang:1.27-trixie AS build
WORKDIR /src
COPY go/go.mod go/go.sum ./
RUN go mod download
COPY go/*.go ./
# The canonical schema overrides the local copy that go:embed reads.
COPY schema.sql ./schema.sql
RUN CGO_ENABLED=1 go build -trimpath -ldflags="-s -w" -o /out/todo-server . \
    && mkdir -p /out/data

# distroless/base has the glibc that the cgo SQLite driver links against.
FROM gcr.io/distroless/base-debian13:nonroot
COPY --from=build /out/todo-server /todo-server
COPY --from=build --chown=nonroot:nonroot /out/data /data
ENV PORT=8080 DB_PATH=/data/todo.db
EXPOSE 8080
ENTRYPOINT ["/todo-server"]

# The load generator, run on the benchmark's Docker network so host port forwarding is not measured.
FROM golang:1.25-bookworm AS build
RUN go install github.com/rakyll/hey@v0.1.5

FROM debian:bookworm-slim
COPY --from=build /go/bin/hey /usr/local/bin/hey
ENTRYPOINT ["hey"]

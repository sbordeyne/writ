# todo-server benchmark: Go, Rust and Writ

The same JSON API (users, todos, comments; see [SPEC.md](SPEC.md)) over the same SQLite schema
([schema.sql](schema.sql)), written three times, each by a separate agent that started fresh. Every
implementation passes [conformance.py](conformance.py) before it is measured.

| | Go | Rust | Writ |
|---|---|---|---|
| Code | [go/](go/) | [rust/](rust/) | [writ/](writ/) |
| HTTP | `net/http` | axum on tokio | `std.http` (`Http.serve`) |
| SQLite | `mattn/go-sqlite3` (cgo) | `rusqlite` | the `Sql` capability (libsqlite3) |

## How it is measured

```mermaid
flowchart LR
    hey["hey container<br/>(no limits, docker exec)"] -- "HTTP, Docker network" --> server["server container<br/>--cpus=1 --memory=2g<br/>no swap"]
    server --> db[("SQLite file<br/>inside the container")]
    bench["bench.py"] -. "docker stats, ~2 samples/s" .-> server
```

* Each server runs alone in Docker with **1 CPU** and **2 GiB of RAM, no swap**, on a fresh database seeded
  with 50 users, 500 todos and 1000 comments.
* [hey](https://github.com/rakyll/hey) v0.1.5 runs with `docker exec` in one long-lived container on the
  same Docker network, so Docker Desktop's port forwarding is not part of the measurement. (A container per
  run would drop its sockets without closing them when removed, and the dead connections would stall the
  next run of a server that serves one connection at a time.)
* All images are `linux/arm64`, native on the host; the shell's `DOCKER_DEFAULT_PLATFORM=linux/amd64` would
  otherwise have run them emulated.
* Before each run, the harness waits until `GET /health` answers within 0.5 s, so every run starts on an
  idle server; how long that took is kept as `settle_before_s` in benchmark.json.
* Three requests are measured: `read` (`GET /todos/1`), `list` (`GET /todos?owner_id=1`) and `create`
  (`POST /todos`). Each runs for 10 s at 1, 10, 50, 100, 250, 500 and 1000 concurrent connections, with a
  10 s request timeout.
* **Concurrent requests handled** is the highest concurrency at which every request got a 2xx answer.
* **RAM** and **CPU** are the container's figures from `docker stats`, sampled during each run; the peak
  is kept. CPU near 100% confirms the one-core limit holds.
* **Tokens** are the total tokens each implementation agent used, as reported when it finished.

Run it again with `python3 bench.py` from this directory (Docker running). Raw numbers are in
[benchmark.json](benchmark.json).

## Results

<!-- results:start -->
### Summary

| | go | rust | writ |
|---|---|---|---|
| Tokens to build the app | 69,687 | 95,354 | 288,149 |
| Agent tool calls / minutes | 16 / 7.3 | 32 / 9.5 | 86 / 20.1 |
| Image size (MiB) | 57.8 | 57.0 | 133.5 |
| Idle memory after seeding (MiB) | 10.7 | 3.5 | 2.4 |
| `read`: max concurrency with no error | ≥ 1000 (all tested) | ≥ 1000 (all tested) | 50 |
| `read`: best req/s (at concurrency) | 64,939.4 (50) | 28,668.7 (10) | 9,101.3 (10) |
| `read`: peak memory (MiB) | 93.8 | 34.7 | 3.2 |
| `read`: peak CPU (% of one core) | 104.0 | 105.2 | 98.7 |
| `list`: max concurrency with no error | ≥ 1000 (all tested) | ≥ 1000 (all tested) | 50 |
| `list`: best req/s (at concurrency) | 28,024.3 (50) | 14,153.4 (1000) | 4,858.2 (50) |
| `list`: peak memory (MiB) | 83.4 | 43.3 | 3.1 |
| `list`: peak CPU (% of one core) | 101.4 | 103.3 | 98.2 |
| `create`: max concurrency with no error | ≥ 1000 (all tested) | ≥ 1000 (all tested) | 50 |
| `create`: best req/s (at concurrency) | 25,660.1 (10) | 15,617.1 (250) | 5,999.0 (10) |
| `create`: peak memory (MiB) | 89.0 | 154.6 | 5.7 |
| `create`: peak CPU (% of one core) | 117.3 | 99.1 | 93.1 |

### `read`: GET /todos/1

| Concurrency | go req/s | go p99 ms | go errors | rust req/s | rust p99 ms | rust errors | writ req/s | writ p99 ms | writ errors |
|---|---|---|---|---|---|---|---|---|---|
| 1 | 13,995.6 | 0.2 | 0 | 10,922.1 | 0.2 | 0 | 2,780.5 | 0.7 | 0 |
| 10 | 55,080.9 | 0.4 | 0 | 28,668.7 | 0.5 | 0 | 9,101.3 | 1.8 | 0 |
| 50 | 64,939.4 | 12.4 | 0 | 27,989.3 | 50.6 | 0 | 9,066.1 | 8.5 | 0 |
| 100 | 60,689.9 | 45.6 | 0 | 28,066.0 | 52.9 | 0 | 2,878.9 | 20.8 | 21 |
| 250 | 56,710.1 | 56.7 | 0 | 28,343.6 | 58.4 | 0 | 2,847.1 | 268.5 | 172 |
| 500 | 50,493.5 | 64.2 | 0 | 28,555.4 | 64.2 | 0 | 2,530.6 | 269.3 | 431 |
| 1000 | 47,366.5 | 78.1 | 0 | 28,126.3 | 75.8 | 0 | 1,864.1 | 653.7 | 921 |

### `list`: GET /todos?owner_id=1

| Concurrency | go req/s | go p99 ms | go errors | rust req/s | rust p99 ms | rust errors | writ req/s | writ p99 ms | writ errors |
|---|---|---|---|---|---|---|---|---|---|
| 1 | 10,629.6 | 0.2 | 0 | 9,126.9 | 0.2 | 0 | 2,329.5 | 0.7 | 0 |
| 10 | 27,733.6 | 0.9 | 0 | 12,007.5 | 1.2 | 0 | 196.0 | 2.6 | 10 |
| 50 | 28,024.3 | 46.9 | 0 | 12,271.4 | 66.7 | 0 | 4,858.2 | 15.1 | 0 |
| 100 | 27,211.5 | 56.5 | 0 | 12,515.4 | 71.6 | 0 | 3,418.6 | 262.1 | 12 |
| 250 | 26,739.0 | 64.2 | 0 | 13,432.2 | 75.9 | 0 | 1,612.9 | 657.3 | 183 |
| 500 | 24,876.3 | 75.8 | 0 | 13,930.7 | 85.6 | 0 | 1,750.0 | 5122.2 | 408 |
| 1000 | 23,803.6 | 144.8 | 0 | 14,153.4 | 112.2 | 0 | 1,500.8 | 5369.6 | 1005 |

### `create`: POST /todos

| Concurrency | go req/s | go p99 ms | go errors | rust req/s | rust p99 ms | rust errors | writ req/s | writ p99 ms | writ errors |
|---|---|---|---|---|---|---|---|---|---|
| 1 | 11,248.0 | 0.2 | 0 | 8,721.0 | 0.2 | 0 | 2,445.6 | 0.8 | 0 |
| 10 | 25,660.1 | 4.6 | 0 | 11,453.8 | 1.4 | 0 | 5,999.0 | 5.7 | 0 |
| 50 | 25,407.4 | 9.9 | 0 | 15,550.0 | 12.6 | 0 | 5,986.4 | 13.6 | 0 |
| 100 | 24,982.6 | 19.4 | 0 | 14,617.1 | 20.4 | 0 | 2,276.1 | 26.3 | 21 |
| 250 | 23,525.6 | 49.7 | 0 | 15,617.1 | 33.7 | 0 | 1,899.4 | 650.0 | 176 |
| 500 | 23,858.0 | 98.0 | 0 | 10,932.0 | 987.5 | 0 | 2,921.0 | 647.3 | 370 |
| 1000 | 23,004.9 | 203.7 | 0 | 14,076.7 | 129.5 | 0 | 2,765.9 | 43.0 | 868 |

<!-- results:end -->

## What the numbers say

```mermaid
xychart-beta
    title "Best requests per second on one core"
    x-axis ["read", "list", "create"]
    y-axis "req/s" 0 --> 70000
    bar [64939, 28024, 25660]
    bar [28669, 14153, 15617]
    bar [9101, 4858, 5999]
```

Bars, left to right in each group: Go, Rust, Writ.

* **Go is fastest** on all three requests, 1.6–2.3 times Rust's throughput. Both hold every concurrency level
  tested (up to 1000 connections) without a single error, with the CPU pinned at the one-core limit.
  Rust's handlers move every SQLite call to a blocking thread (`spawn_blocking`), which costs a thread
  hand-off per request on a single core; Go's goroutines call SQLite directly.
* **Writ is slower, and breaks above 50 connections.** `Http.serve` answers one connection at a time, with
  no keep-alive, a listen backlog of 64 and a 30 s read timeout. Up to 50 clients it serves 5,000–9,000
  requests per second with no error. Beyond that, clients wait past hey's 10 s timeout. The cause is
  worse than queueing: HTTP clients (hey's Go client, like browsers) open spare connections that may never
  carry a request, and a one-at-a-time server waits on such a connection until its read timeout. One
  silent client stops everyone. That is also why one `list` run at 10 connections stalled (196 req/s,
  10 timeouts) and why the server sometimes needed 8–14 s to become responsive again after a heavy run
  (`settle_before_s`).
* **Writ uses the least memory by far**: 2–6 MiB at any load, against 35–155 MiB for Rust and 83–94 MiB
  for Go (Go's grows with connections; Rust's with pooled statements and buffers). None came near the
  2 GiB cap, and none was killed.
* **Tokens:** Writ cost about 3–4 times more, but its agent also had to add SQLite to the language first
  (`std.sql`, the interpreter and runtime support, tests and docs: decisions D178 and D179), since Writ
  had none. That share was not measured separately. Go took the fewest tokens.
* **Code size:** Go 777 lines, Rust 765, Writ 548 for the app (plus 299 in the new `std/sql.writ`).
  Writ's image is the largest (133 MiB, Debian slim with libsqlite3) because it is not distroless.

## What Writ needs, from this benchmark

1. **A concurrent server.** Accepting connections while others are being read (an event loop over
   `poll`, as the runtime already uses for processes) would remove the stall and let one core interleave
   requests. This is the single biggest gap.
2. **Keep-alive and a shorter header timeout**, so a quiet connection cannot hold the server.
3. **Prepared statement caching in `std.sql`**: every statement is prepared on each call today.

## Caveats

* One run per configuration, 10 s each, on a laptop (Docker Desktop on macOS, arm64). Differences of
  ~10% are noise; the large gaps are not.
* `docker stats` samples CPU over short windows, so peaks slightly above 100% are measurement noise.
* The agents' token counts include reading the spec, writing, debugging and verifying; each started fresh
  with the same brief.

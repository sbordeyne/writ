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
| Image size (MiB) | 57.8 | 57.0 | 133.4 |
| Idle memory after seeding (MiB) | 10.7 | 3.5 | 5.1 |
| `read`: max concurrency with no error | ≥ 1000 (all tested) | ≥ 1000 (all tested) | ≥ 1000 (all tested) |
| `read`: best req/s (at concurrency) | 64,939.4 (50) | 28,668.7 (10) | 21,827.4 (50) |
| `read`: peak memory (MiB) | 93.8 | 34.7 | 11.6 |
| `read`: peak CPU (% of one core) | 104.0 | 105.2 | 101.9 |
| `list`: max concurrency with no error | ≥ 1000 (all tested) | ≥ 1000 (all tested) | ≥ 1000 (all tested) |
| `list`: best req/s (at concurrency) | 28,024.3 (50) | 14,153.4 (1000) | 8,164.6 (10) |
| `list`: peak memory (MiB) | 83.4 | 43.3 | 10.1 |
| `list`: peak CPU (% of one core) | 101.4 | 103.3 | 101.2 |
| `create`: max concurrency with no error | ≥ 1000 (all tested) | ≥ 1000 (all tested) | ≥ 1000 (all tested) |
| `create`: best req/s (at concurrency) | 25,660.1 (10) | 15,617.1 (250) | 10,687.2 (10) |
| `create`: peak memory (MiB) | 89.0 | 154.6 | 16.1 |
| `create`: peak CPU (% of one core) | 117.3 | 99.1 | 91.9 |

### `read`: GET /todos/1

| Concurrency | go req/s | go p99 ms | go errors | rust req/s | rust p99 ms | rust errors | writ req/s | writ p99 ms | writ errors |
|---|---|---|---|---|---|---|---|---|---|
| 1 | 13,995.6 | 0.2 | 0 | 10,922.1 | 0.2 | 0 | 9,557.4 | 0.2 | 0 |
| 10 | 55,080.9 | 0.4 | 0 | 28,668.7 | 0.5 | 0 | 21,825.2 | 1.0 | 0 |
| 50 | 64,939.4 | 12.4 | 0 | 27,989.3 | 50.6 | 0 | 21,827.4 | 4.5 | 0 |
| 100 | 60,689.9 | 45.6 | 0 | 28,066.0 | 52.9 | 0 | 21,376.6 | 8.5 | 0 |
| 250 | 56,710.1 | 56.7 | 0 | 28,343.6 | 58.4 | 0 | 21,172.6 | 16.4 | 0 |
| 500 | 50,493.5 | 64.2 | 0 | 28,555.4 | 64.2 | 0 | 20,409.5 | 30.5 | 0 |
| 1000 | 47,366.5 | 78.1 | 0 | 28,126.3 | 75.8 | 0 | 19,647.0 | 73.5 | 0 |

### `list`: GET /todos?owner_id=1

| Concurrency | go req/s | go p99 ms | go errors | rust req/s | rust p99 ms | rust errors | writ req/s | writ p99 ms | writ errors |
|---|---|---|---|---|---|---|---|---|---|
| 1 | 10,629.6 | 0.2 | 0 | 9,126.9 | 0.2 | 0 | 5,347.0 | 0.3 | 0 |
| 10 | 27,733.6 | 0.9 | 0 | 12,007.5 | 1.2 | 0 | 8,164.6 | 2.4 | 0 |
| 50 | 28,024.3 | 46.9 | 0 | 12,271.4 | 66.7 | 0 | 8,132.0 | 12.1 | 0 |
| 100 | 27,211.5 | 56.5 | 0 | 12,515.4 | 71.6 | 0 | 8,127.6 | 23.1 | 0 |
| 250 | 26,739.0 | 64.2 | 0 | 13,432.2 | 75.9 | 0 | 8,087.6 | 39.1 | 0 |
| 500 | 24,876.3 | 75.8 | 0 | 13,930.7 | 85.6 | 0 | 7,891.1 | 75.1 | 0 |
| 1000 | 23,803.6 | 144.8 | 0 | 14,153.4 | 112.2 | 0 | 7,973.8 | 145.1 | 0 |

### `create`: POST /todos

| Concurrency | go req/s | go p99 ms | go errors | rust req/s | rust p99 ms | rust errors | writ req/s | writ p99 ms | writ errors |
|---|---|---|---|---|---|---|---|---|---|
| 1 | 11,248.0 | 0.2 | 0 | 8,721.0 | 0.2 | 0 | 6,485.3 | 0.3 | 0 |
| 10 | 25,660.1 | 4.6 | 0 | 11,453.8 | 1.4 | 0 | 10,687.2 | 4.4 | 0 |
| 50 | 25,407.4 | 9.9 | 0 | 15,550.0 | 12.6 | 0 | 10,614.8 | 10.0 | 0 |
| 100 | 24,982.6 | 19.4 | 0 | 14,617.1 | 20.4 | 0 | 10,462.9 | 15.1 | 0 |
| 250 | 23,525.6 | 49.7 | 0 | 15,617.1 | 33.7 | 0 | 10,294.9 | 34.4 | 0 |
| 500 | 23,858.0 | 98.0 | 0 | 10,932.0 | 987.5 | 0 | 9,936.9 | 68.2 | 0 |
| 1000 | 23,004.9 | 203.7 | 0 | 14,076.7 | 129.5 | 0 | 10,178.3 | 112.8 | 0 |

<!-- results:end -->

## What the numbers say

```mermaid
xychart-beta
    title "Best requests per second on one core"
    x-axis ["read", "list", "create"]
    y-axis "req/s" 0 --> 70000
    bar [64939, 28024, 25660]
    bar [28669, 14153, 15617]
    bar [21827, 8165, 10687]
```

Bars, left to right in each group: Go, Rust, Writ.

* **Go is fastest** on all three requests as built, 1.6–2.3 times Rust's throughput. Go, Rust and Writ all
  hold every concurrency level tested (up to 1000 connections) without a single error, with the CPU pinned
  at the one-core limit. Rust trails because of one choice in its app, not the language: every SQLite call
  goes to a blocking thread (`spawn_blocking`), a thread hand-off per query on a single core. Calling
  SQLite inline makes Rust the fastest by far (see the experiment below).
* **Writ reaches 55–76% of Rust's throughput** and a third of Go's, after two fixes made because of this
  benchmark (below). Its throughput stays flat from 10 to 1000 connections.
* **Writ uses the least memory**: 5 MiB idle and 10–16 MiB peak, against 35–155 MiB for Rust and
  83–94 MiB for Go. None came near the 2 GiB cap, and none was killed.
* **Tokens:** Writ cost about 3–4 times more, but its agent also had to add SQLite to the language first
  (`std.sql`, the interpreter and runtime support, tests and docs: decisions D178 and D179), since Writ
  had none. That share was not measured separately. Go took the fewest tokens.
* **Code size:** Go 777 lines, Rust 765, Writ 548 for the app (plus 299 in the new `std/sql.writ`).
  Writ's image is the largest (133 MiB, Debian slim with libsqlite3) because it is not distroless.

## Experiment: Rust without `spawn_blocking`

The Rust app was built the textbook way: SQLite is blocking, so every call runs on tokio's blocking pool.
On one core, that hand-off costs more than the query. Changing three lines in `rust/src/db.rs` to call
SQLite directly on the async worker (`f(&conn)` instead of `spawn_blocking(move || f(&conn))`) gives, at
50 connections, same limits, both images run back to back:

| req/s at 50 connections | Rust as built | Rust, SQLite inline | Go (main run) |
|---|---|---|---|
| read | 28,096 | **140,615** | 64,939 |
| list | 11,417 | **50,612** | 28,024 |
| create | 10,788 | 23,349 | 25,660 |

The trade-off: a slow query now blocks the worker, and with it every other request; on one core with
sub-millisecond queries that is cheaper than the hand-off. The committed `rust/` app and the tables above
are unchanged; this run is recorded under `experiments` in benchmark.json.

## How Writ got here

The first run was poor: 9.1k / 4.9k / 6.0k requests per second at best, and timeouts from 100
connections up. Profiling the native server showed why, and two changes to Writ (not to the app) fixed
it:

| Change | Decision | Effect |
|---|---|---|
| The hot `String` methods (`split`, `find`, `slice`, `trim`, ...) are native instead of Writ loops over a fresh list of code points. Half the time went to `Http.parse_request`. | D180 | 2.2 times the throughput |
| Built programs serve HTTP with an event loop and keep-alive. Before, the server took one connection at a time and closed it after each reply, and one idle connection (which HTTP clients open routinely) stalled every other client for up to 30 s. | D181 | no errors up to 1000 connections; no TCP handshake per request |

```mermaid
xychart-beta
    title "Writ, best requests per second"
    x-axis ["read", "list", "create"]
    y-axis "req/s" 0 --> 25000
    bar [9101, 4858, 5999]
    bar [21827, 8165, 10687]
```

Left bar: first run; right bar: after D180 and D181.

## What Writ needs next

1. **Cheaper rows and JSON.** A `GET` now spends most of its time turning SQLite rows into `Data`, then
   into records, then back into `Data` and JSON text, all in Writ. Native encoders and decoders for
   `Data` would remove most of that.
2. **Prepared statement caching in `std.sql`**: every statement is prepared on each call today.
3. **Fewer reference-count operations**: `writ_release` alone is about a fifth of the profile.

## Caveats

* One run per configuration, 10 s each, on a laptop (Docker Desktop on macOS, arm64). Differences of
  ~10% are noise; the large gaps are not.
* The Writ figures come from a second run, after D180 and D181; the Go and Rust figures from the first
  (their code did not change). The harness and limits were the same.
* `docker stats` samples CPU over short windows, so peaks slightly above 100% are measurement noise.
* The agents' token counts include reading the spec, writing, debugging and verifying; each started fresh
  with the same brief.

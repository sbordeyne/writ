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
| Image size (MiB) | 57.8 | 57.0 | 133.8 |
| Idle memory after seeding (MiB) | 10.7 | 3.5 | 5.2 |
| `read`: max concurrency with no error | ≥ 1000 (all tested) | ≥ 1000 (all tested) | ≥ 1000 (all tested) |
| `read`: best req/s (at concurrency) | 64,939.4 (50) | 28,668.7 (10) | 57,161.5 (50) |
| `read`: peak memory (MiB) | 93.8 | 34.7 | 12.0 |
| `read`: peak CPU (% of one core) | 104.0 | 105.2 | 99.9 |
| `list`: max concurrency with no error | ≥ 1000 (all tested) | ≥ 1000 (all tested) | ≥ 1000 (all tested) |
| `list`: best req/s (at concurrency) | 28,024.3 (50) | 14,153.4 (1000) | 29,748.9 (100) |
| `list`: peak memory (MiB) | 83.4 | 43.3 | 13.8 |
| `list`: peak CPU (% of one core) | 101.4 | 103.3 | 101.6 |
| `create`: max concurrency with no error | ≥ 1000 (all tested) | ≥ 1000 (all tested) | ≥ 1000 (all tested) |
| `create`: best req/s (at concurrency) | 25,660.1 (10) | 15,617.1 (250) | 22,053.0 (50) |
| `create`: peak memory (MiB) | 89.0 | 154.6 | 19.4 |
| `create`: peak CPU (% of one core) | 117.3 | 99.1 | 85.6 |

### `read`: GET /todos/1

| Concurrency | go req/s | go p99 ms | go errors | rust req/s | rust p99 ms | rust errors | writ req/s | writ p99 ms | writ errors |
|---|---|---|---|---|---|---|---|---|---|
| 1 | 13,995.6 | 0.2 | 0 | 10,922.1 | 0.2 | 0 | 13,852.7 | 0.1 | 0 |
| 10 | 55,080.9 | 0.4 | 0 | 28,668.7 | 0.5 | 0 | 56,764.7 | 0.4 | 0 |
| 50 | 64,939.4 | 12.4 | 0 | 27,989.3 | 50.6 | 0 | 57,161.5 | 1.8 | 0 |
| 100 | 60,689.9 | 45.6 | 0 | 28,066.0 | 52.9 | 0 | 55,976.5 | 3.4 | 0 |
| 250 | 56,710.1 | 56.7 | 0 | 28,343.6 | 58.4 | 0 | 53,195.8 | 7.3 | 0 |
| 500 | 50,493.5 | 64.2 | 0 | 28,555.4 | 64.2 | 0 | 52,193.7 | 18.0 | 0 |
| 1000 | 47,366.5 | 78.1 | 0 | 28,126.3 | 75.8 | 0 | 51,271.2 | 32.6 | 0 |

### `list`: GET /todos?owner_id=1

| Concurrency | go req/s | go p99 ms | go errors | rust req/s | rust p99 ms | rust errors | writ req/s | writ p99 ms | writ errors |
|---|---|---|---|---|---|---|---|---|---|
| 1 | 10,629.6 | 0.2 | 0 | 9,126.9 | 0.2 | 0 | 11,402.2 | 0.2 | 0 |
| 10 | 27,733.6 | 0.9 | 0 | 12,007.5 | 1.2 | 0 | 29,614.5 | 0.7 | 0 |
| 50 | 28,024.3 | 46.9 | 0 | 12,271.4 | 66.7 | 0 | 29,695.6 | 3.3 | 0 |
| 100 | 27,211.5 | 56.5 | 0 | 12,515.4 | 71.6 | 0 | 29,748.9 | 6.5 | 0 |
| 250 | 26,739.0 | 64.2 | 0 | 13,432.2 | 75.9 | 0 | 28,994.1 | 13.2 | 0 |
| 500 | 24,876.3 | 75.8 | 0 | 13,930.7 | 85.6 | 0 | 28,507.7 | 26.4 | 0 |
| 1000 | 23,803.6 | 144.8 | 0 | 14,153.4 | 112.2 | 0 | 27,219.0 | 53.4 | 0 |

### `create`: POST /todos

| Concurrency | go req/s | go p99 ms | go errors | rust req/s | rust p99 ms | rust errors | writ req/s | writ p99 ms | writ errors |
|---|---|---|---|---|---|---|---|---|---|
| 1 | 11,248.0 | 0.2 | 0 | 8,721.0 | 0.2 | 0 | 10,562.9 | 0.3 | 0 |
| 10 | 25,660.1 | 4.6 | 0 | 11,453.8 | 1.4 | 0 | 21,777.8 | 3.5 | 0 |
| 50 | 25,407.4 | 9.9 | 0 | 15,550.0 | 12.6 | 0 | 22,053.0 | 6.3 | 0 |
| 100 | 24,982.6 | 19.4 | 0 | 14,617.1 | 20.4 | 0 | 20,887.3 | 9.7 | 0 |
| 250 | 23,525.6 | 49.7 | 0 | 15,617.1 | 33.7 | 0 | 20,329.2 | 17.9 | 0 |
| 500 | 23,858.0 | 98.0 | 0 | 10,932.0 | 987.5 | 0 | 19,770.8 | 35.9 | 0 |
| 1000 | 23,004.9 | 203.7 | 0 | 14,076.7 | 129.5 | 0 | 19,232.2 | 72.0 | 0 |

<!-- results:end -->

## What the numbers say

```mermaid
xychart-beta
    title "Best requests per second on one core"
    x-axis ["read", "list", "create"]
    y-axis "req/s" 0 --> 70000
    bar [64939, 28024, 25660]
    bar [28669, 14153, 15617]
    bar [57162, 29749, 22053]
```

Bars, left to right in each group: Go, Rust, Writ.

* **Go is fastest** on reads and writes as built; **Writ is fastest on lists**. Go, Rust and Writ all hold every concurrency level
  tested (up to 1000 connections) without a single error, with the CPU pinned at the one-core limit.
* **Writ** reaches 86–88% of Go's throughput on reads and writes and 106% on lists, and is ahead of the
  Rust app as built on every request (1.4–2.1 times). That is after the changes to Writ listed below, all made because of this benchmark.
* **Rust trails because of one choice in its app, not the language**: every SQLite call goes to a blocking
  thread (`spawn_blocking`), a thread hand-off per query on a single core. Calling SQLite inline makes
  Rust the fastest by far (see the experiment below).
* **Writ uses the least memory**: 12–20 MiB at peak, against 35–155 MiB for Rust and 83–94 MiB for Go.
  None came near the 2 GiB cap, and none was killed.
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
connections up. Each step below was found by profiling the native server under load; none changed the
app, and each kept interpreted and compiled results identical (checked by the differential tests).

| Change | Decision | What it fixed |
|---|---|---|
| Native `String` primitives (`split`, `find`, `slice`, `trim`, ...) | D180 | Each call built and freed a list of code points; half the time was request parsing |
| Event-loop HTTP server with keep-alive | D181 | One idle connection stalled every client for up to 30 s; a TCP handshake per request |
| Inline reference counting | D182 | 9,040 runtime calls per request for 328 objects freed, 7,155 of them on null |
| Statement cache in `std.sql`; native `join`, `Bytes.find`, JSON quoting | D183 | Every query re-parsed its SQL; strings built character by character |
| `var` arguments handed to the callee | D184 | Appending to a `var` list copied the whole list each time (quadratic JSON writing) |
| Native compact JSON writer, with the Writ one as fallback | D185 | JSON writing was the largest cost of a list request |
| Records decoded from in-order tables by position | D186 | Decoding searched the whole row for every field |
| SQL rows built by the runtime; `eq_ignore_case`; percent-decoding and router fast paths | D187 | Each SQL cell took several allocations in Writ; headers were lower-cased on every lookup |
| A free list for small objects | D188 | `malloc` and `free` were about 15% of the profile |
| The router builds parameters once, for the chosen route; SQLite opened without its mutex | – | Every route matching the path built a parameter map |
| Object sizes for the free lists computed, not asked of malloc; unchanged strings shared | D189 | Asking macOS for block sizes was 8% of the profile |
| Scalar fields decoded in place | D190 | An `Ok` allocated and a call made per field per row |

```mermaid
xychart-beta
    title "Writ, best requests per second"
    x-axis ["read", "list", "create"]
    y-axis "req/s" 0 --> 50000
    bar [9101, 4858, 5999]
    bar [21827, 8165, 10687]
    bar [57162, 29749, 22053]
```

Bars: first run; after D180 and D181; after D182 to D190.

## What Writ needs next

1. **Fewer allocations**: `Option` and `Result` values and small records are still heap objects; keeping
   them on the stack or in registers would remove most of the remaining memory traffic.
2. **Request parsing** in Writ (headers, URL) is the largest Writ-level cost left on a read.

## Caveats

* One run per configuration, 10 s each, on a laptop (Docker Desktop on macOS, arm64). Runs of the same
  build differ by up to ~5%, so smaller differences are noise; the large gaps are not.
* The Writ figures come from a later run, after D180 to D190; the Go and Rust figures from the first
  (their code did not change). The harness and limits were the same.
* `docker stats` samples CPU over short windows, so peaks slightly above 100% are measurement noise.
* The agents' token counts include reading the spec, writing, debugging and verifying; each started fresh
  with the same brief.

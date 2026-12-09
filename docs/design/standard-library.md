# Design: the standard library

Status: **accepted** (Simon answered Q23–Q40 in Iteration 15). The package-survey additions are a proposal (Q48–Q54). Nothing here is implemented yet, except the modules already in
`std/` (`prelude`, `collections`, `sys`, `db`, `money`). Questions are at the end (Q23–Q40, then Q48–Q54; Q41–Q47 are in the algorithms document). They continue
the numbering of `docs/design/codegen.md`.

## Why this document

Writ should come **batteries included**. A program that reads a config file, calls an API, serves HTTP,
stores rows in SQLite, logs, and parses its command line should need **nothing but `std`**. Go and Python
show that a large, good standard library prevents most dependency trees. npm, PyPI and crates.io show what
happens without one: hundreds of transitive packages, version solving, supply-chain attacks, and abandoned
micro-packages.

Writ has a further reason. Its users are AI agents and the humans who review them. An agent that knows
one standard, well-specified API writes better code than one that picks among five packages. A reviewer
who reads `std.http` once does not re-learn the routing library of every project.

## Goals

1. **Coverage.** Everything Python's standard library does, and what Go's does for networked services:
   at least as many capabilities, by topic (see the coverage table).
2. **Simple APIs.** One obvious way to do each common thing, and the common case on one line.
3. **Data formats.** JSON, YAML, TOML, INI, CSV, XML, protobuf; base64, hex and the other encodings.
4. **Network services.** A simple HTTP client; an HTTP server with routing in the style of Go's
   `net/http`; protobuf and gRPC servers and clients.
5. **Writ's guarantees all the way down.**
   * Every effect goes through a capability.
   * Every capability has a deterministic test fake.
   * Every failure is a `Result`.
   * Contracts and refinements are part of each API.
6. **No third-party packages needed** for anything in this document.
7. **Everything people install anyway.** The capabilities of the most-downloaded packages on PyPI, crates.io,
   npm and Go (see [Coverage against popular packages](#coverage-against-popular-packages)), and the
   common algorithms ([`standard-library-algorithms.md`](standard-library-algorithms.md)).

## Non-goals

| Not in `std` | Why |
|---|---|
| GUI toolkits, game engines, 3D rendering | Large, fast-moving and platform-specific. Python's `tkinter` is the counter-example. Terminal UIs are in (`std.term`). |
| Deep learning (GPU tensors, automatic differentiation) | A framework of its own (algorithms Q44). Classic machine learning, arrays and small networks are in (`std.ml`, `std.array`). |
| Vendor SDKs: cloud provider APIs beyond S3-compatible storage, LLM APIs, payment and messaging services | Vendor APIs that change often. `std.http`, `std.data` and `std.jose` make a client a few lines (Q50). |
| ORMs | Typed rows, a query builder and migrations cover the need without hiding SQL (Q53). |
| A web framework beyond router, middleware and templates | Go shows that `net/http` + a router is enough; frameworks belong to packages. |
| Arbitrary object serialization (Python's `pickle`) | Unsafe, and unneeded with the shared data model (see Data formats). |
| `async`/`await` | Writ has no function colouring; effects may suspend inside the runtime (see Concurrency). |
| FTP, IMAP, Telnet, XML-RPC | Rare or obsolete. HTTP/3 is P3. |

## Principles

1. **Pure by default, effects through capabilities.** Parsing JSON, matching a regex or adding days to a
   date needs no capability. Reading a file, the clock, the network or the environment does. A
   capability is a parameter (D051, D052), so `writ caps` on `main` is still the program's whole
   authority.
2. **Every capability can be narrowed.** `fs.within(dir)`, `fs.read_only()`, `net.only(hosts)`,
   `process.only(programs)`, `env.only(names)`. A function asks for the least it needs.
3. **Every capability has a test fake.** It is deterministic and in memory, supplied to `test` blocks
   (D055, D081). A test can set up the fake through a test-only method (`net.stub`, `clock.advance`),
   which only `test` blocks may call (E0404).
4. **Failures are values.** Each module has its own error enum (`Json.Error`, `Http.Error`). It has
   precise variants and a location where it applies (line, column, path in the document). Nothing
   panics; a broken contract is a bug, not an error to handle (codegen Q20).
5. **Contracts are part of the API.** Refinements on parameters (`port: Int where 1..65_536`),
   preconditions, and postconditions where they are true. `writ verify` uses them, and agents read them.
   No contract is made about the outside world (io-capabilities principle 3).
6. **Whole values first, streaming without handles.** Read the whole file, send the whole request. For
   data too large for memory, use fold-style or scoped APIs (`fs.fold_lines`, `sql.transaction`), not
   open handles, until linear resource types exist (Q29).
7. **Immutable values, cheap updates.** `std` types are immutable, like everything in Writ. When a value
   is uniquely referenced, the runtime updates it in place (codegen memory model). So `out = out.push(x)`
   and `text = text + line` in a loop are linear, and no `StringBuilder` is needed.
8. **One obvious way.** No two modules do the same thing, and there are no aliases "for convenience".
   When an API changes, `writ fix` rewrites the callers.
9. **Written in Writ where possible.** `std` source is reviewable, content-hashed (D087) and verified
   like user code, crypto, TLS, compression and SQL included (Q30). `extern` only for primitives the
   language cannot express: memory layout, I/O, and constant-time operations for crypto.
10. **Versioned with the language.** `std` has no version of its own. A module is *stable* or
    *provisional*; a provisional API can change, with a `writ fix` migration.

### What belongs in `std`

A module joins `std` when **all** of these hold:

* Python or Go has it, or most services need it.
* It follows a stable specification (an RFC, a W3C or IETF standard, a de-facto format such as YAML 1.2
  or TOML 1.0).
* One design can serve nearly everyone.
* Or it is security-sensitive, so it is better written once, carefully: crypto, TLS, parsers of
  untrusted input.

### Packages, later

`std` makes packages rare, not forbidden. When Writ gets packages, they follow rules designed against
dependency hell (Q34):

* **Content-addressed.** A dependency is pinned by the hash of its declarations (D087), not a version
  range. There is no solver, and a "minor update" cannot sneak in a change.
* **Vendored by default** (`writ vendor`). The code is in the repository, so it is reviewed and diffed
  (`writ diff`) like the rest.
* **Confined by capabilities.** A package function can only do I/O through capabilities passed to it,
  and `writ caps` shows them. A JSON library that asks for `Net` stands out in review.
* **No build scripts, no install hooks.** Nothing runs at install time.

## Module map

```mermaid
flowchart TB
    subgraph core[Core: pure, P0]
        prelude[prelude: Int Float Bool String List Option Result]
        text[text: String methods, Text.Builder-free]
        math[math]
        collections[collections: Map Set SortedMap Deque Heap]
        bytes[bytes + binary]
        time[time: Instant Duration Date DateTime Zone]
        algo[algorithms: sort, graph, text, numeric, ml... see standard-library-algorithms.md]
        resilience[resilience + cache]
    end
    subgraph data[Data formats: pure]
        model[data: Data tree, ToData / FromData]
        json[json]
        yaml[yaml]
        toml[toml]
        ini[ini]
        csv[csv]
        xml[xml]
        proto[proto]
        encoding[encoding: base64 hex base32 percent varint]
    end
    subgraph effects[Capabilities: effects]
        console[console]
        fs[fs]
        env[env + process]
        net[net: DNS, IP, sockets]
        http[http: client + server]
        grpc[grpc]
        sql[sql: SQLite]
        log[log]
        tasks[tasks: concurrency]
        term[term: colours, tables, progress, prompts]
        config[config: .env, env, layered files]
        obs[metrics + trace]
        clients[redis, queue, objectstore, oauth]
    end
    model --> json & yaml & toml & ini & csv & xml & proto
    http --> json & encoding
    grpc --> proto & http
    sql --> model
    http --> net
```

### Modules, purposes and tiers

**Capability** says whether the module needs one; "no" means pure. **Tier**: P0 is needed for a real
service, P1 for parity with Python's everyday modules, P2 for the rest of the coverage, P3 for later.

| Module | Purpose | Python | Go | Capability | Tier |
|---|---|---|---|---|---|
| `std.prelude` | Core types, `Option`, `Result`, `List`, `String` basics | builtins | builtin | no | P0 (exists) |
| `std.text` | String operations, formatting, padding, wrapping | `str`, `string`, `textwrap` | `strings`, `fmt` | no | P0 |
| `std.unicode` | Normalization, categories, graphemes, case folding, width | `unicodedata` | `unicode`, `x/text` | no | P1 |
| `std.regex` | Linear-time regular expressions | `re` | `regexp` | no | P1 |
| `std.math` | Arithmetic, powers, roots, trigonometry, rounding, constants | `math`, `cmath` | `math` | no | P0 |
| `std.decimal` | Exact decimal arithmetic, rounding modes | `decimal` | – | no | P1 |
| `std.ratio` | Exact fractions | `fractions` | `math/big.Rat` | no | P2 |
| `std.stats` | Mean, median, variance, percentiles, histograms | `statistics` | – | no | P1 |
| `std.money` | Amounts in minor units, currencies (ISO 4217) | – | – | no | P1 (exists in part) |
| `std.collections` | `Map`, `Set`, `SortedMap`, `SortedSet`, `Deque`, `Heap`, `Counter` | `collections`, `heapq`, `bisect` | `container/*`, `maps`, `slices` | no | P0 (`Map` exists) |
| `std.bytes` | `Bytes`, binary reading and writing (endianness, varints) | `bytes`, `struct`, `array` | `bytes`, `encoding/binary` | no | P0 |
| `std.encoding` | base64, base32, hex, percent-encoding, UTF-16 | `base64`, `binascii`, `codecs` | `encoding/*` | no | P0 |
| `std.hash` | Non-cryptographic hashes: CRC-32, FNV, xxHash | `zlib.crc32` | `hash/*` | no | P1 |
| `std.time` | Instants, durations, dates, time zones, formatting, calendars | `datetime`, `time`, `zoneinfo`, `calendar` | `time` | `Clock` for "now" | P0 |
| `std.random` | Secure randomness (`Random`) and seeded generators (`Rng`) | `random`, `secrets` | `math/rand`, `crypto/rand` | `Random` | P0 (exists in part) |
| `std.id` | UUID (v4, v7; parse any), ULID, nanoid, xid, Snowflake | `uuid` | – | `Random`, `Clock` to generate | P1 |
| `std.data` | The shared data model: `Data` tree, `ToData`, `FromData` | – | `encoding` interfaces | no | P0 |
| `std.json` | JSON (RFC 8259) | `json` | `encoding/json` | no | P0 |
| `std.yaml` | YAML 1.2 (safe subset), editing that keeps comments | – | – | no | P1 |
| `std.toml` | TOML 1.0 | `tomllib` | – | no | P1 |
| `std.ini` | INI files | `configparser` | – | no | P1 |
| `std.csv` | CSV and TSV (RFC 4180) | `csv` | `encoding/csv` | no | P1 |
| `std.xml` | XML 1.0 with namespaces; no DTDs or external entities | `xml.etree` | `encoding/xml` | no | P2 |
| `std.cbor` | One compact binary format (CBOR, RFC 8949) | – | – | no | P2 (Q36) |
| `std.proto` | Protocol Buffers wire format and `.proto` code generation | – | `google.golang.org/protobuf` | no | P1 |
| `std.template` | Text and HTML templates with automatic escaping | `string.Template` | `text/template`, `html/template` | no | P1 |
| `std.html` | Escaping and entities; an HTML5 parser that follows the specification, CSS selectors, an allowlist sanitizer | `html`, `html.parser` | `html` | no | P1 |
| `std.diff` | Line and sequence diffs, unified format | `difflib` | – | no | P1 |
| `std.semver` | Semantic versions: parse, compare, ranges (`^1.2`, `>=1 <2`); PEP 440 and Cargo dialects | – | `x/mod/semver` | no | P1 |
| `std.glob` | Glob patterns and filename matching | `glob`, `fnmatch` | `path/filepath.Match` | no (matching) | P1 |
| `std.path` | Path joining, normalizing, splitting | `os.path`, `pathlib` | `path/filepath` | no | P0 |
| `std.fs` | Files and directories | `os`, `shutil`, `tempfile`, `pathlib` | `os`, `io/fs` | `Fs`, `Fs.Read` | P0 (exists in part) |
| `std.compress` | gzip, deflate, zlib, zstd, brotli, xz/LZMA, bzip2, LZ4, Snappy; both directions | `gzip`, `zlib`, `bz2`, `lzma` | `compress/*` | no | P0 (gzip, zstd) / P1 |
| `std.archive` | zip and tar | `zipfile`, `tarfile` | `archive/*` | no (bytes in, bytes out) | P1 |
| `std.console` | Standard input and output, terminal colours, prompts | `print`, `input`, `getpass` | `fmt`, `os.Stdin` | `Console` | P0 |
| `std.env` | Arguments, environment variables, exit codes | `sys.argv`, `os.environ` | `os.Args`, `os.Getenv` | `Env` | P0 |
| `std.cli` | Command-line parsing into a record, with generated help | `argparse` | `flag` | no (parses a list) | P1 |
| `std.process` | Run other programs | `subprocess` | `os/exec` | `Process` | P1 |
| `std.log` | Structured logging, levels, text or JSON lines | `logging` | `log/slog` | `Log` | P0 |
| `std.tasks` | Structured concurrency: run functions concurrently, time limits | `concurrent.futures`, `asyncio` | goroutines, `sync`, `context` | `Tasks` | P1 |
| `std.net` | IP addresses, CIDR, DNS; TCP and UDP sockets later | `socket`, `ipaddress` | `net`, `net/netip` | `Net`, `Net.Listen` | P0 (addresses, DNS) / P2 (sockets) |
| `std.url` | URL parsing (WHATWG), building, query strings | `urllib.parse` | `net/url` | no | P0 |
| `std.mime` | Media types, multipart bodies, form encoding | `mimetypes`, `email.mime` | `mime`, `mime/multipart` | no | P1 |
| `std.http` | HTTP/1.1 and HTTP/2 client and server, router, middleware, cookies | `urllib.request`, `http.server`, `http.cookies` | `net/http` | `Net`, `Net.Listen` | P0 |
| `std.websocket` | WebSocket client and server; Server-Sent Events | – | `x/net/websocket` | `Net`, `Net.Listen` | P1 |
| `std.tls` | Certificates, TLS configuration | `ssl` | `crypto/tls`, `crypto/x509` | `Fs.Read` to load | P1 |
| `std.crypto` | Hashes, HMAC, AEAD, signatures, key exchange, password hashing | `hashlib`, `hmac`, `secrets` | `crypto/*` | `Random` for keys | P1 |
| `std.grpc` | gRPC server and client over HTTP/2 | – | `google.golang.org/grpc` | `Net`, `Net.Listen` | P2 |
| `std.mail` | Email messages (MIME) and SMTP sending | `email`, `smtplib` | `net/mail`, `net/smtp` | `Net` to send | P2 |
| `std.db` | Typed key-value tables | `shelve`, `dbm` | – | `Db.Read`, `Db.Write` | exists (D081) |
| `std.sql` | SQLite, embedded; PostgreSQL client later | `sqlite3` | `database/sql` | `Sql.Read`, `Sql.Write` | P1 (SQLite) / P2 (Postgres) |
| `std.testing` | Assertions with diffs, golden files, generators, HTTP test client | `unittest`, `doctest` | `testing`, `httptest` | test fakes | P0 |
| `std.metrics` | Counters, gauges, histograms with labels; Prometheus exposition; OTLP export | – | `expvar` | `Metrics` | P1 |
| `std.trace` | OpenTelemetry tracing: spans, W3C trace context propagation, OTLP export | – | – | `Trace` | P1 |
| `std.term` | Terminal output: colours with `NO_COLOR` and TTY detection, ANSI-aware width, wrap and strip, tables, boxes, spinners, progress bars, prompts (select, confirm, password), raw mode | `curses` (partly) | `x/term` | `Console` | P1 (full-screen TUI P3) |
| `std.config` | `.env` files, environment into a typed record, layered configuration (defaults < file < env < flags), JSONC and JSON5, per-OS app directories, reload on change | – | – | `Env`, `Fs.Read` | P1 |
| `std.schema` | JSON Schema validation and export from records; format checks (email, URL, hostname, IP, UUID) as refinement predicates | – | – | no | P1 |
| `std.resilience` | Retry with backoff and jitter, rate limiting, circuit breaker, bulkhead ([algorithms](standard-library-algorithms.md#resilience-stdresilience)) | – | – | `Clock` to wait | P0 |
| `std.cache` | LRU, TTL, LFU caches, `memo`, single-flight ([algorithms](standard-library-algorithms.md#data-structures-stdcollections-stdsketch-stdspatial-stdcache)) | `functools.lru_cache` | – | `Clock` for TTL | P0 |
| `std.markdown` | CommonMark and GitHub-flavoured Markdown to HTML, with an AST | – | – | no | P1 |
| `std.jose` | JWT, JWS, JWE, JWK and JWKS; PASETO | – | – | no (`Net` to fetch JWKS) | P1 |
| `std.oauth` | OAuth 2.0 client flows (authorization code with PKCE, client credentials, device), OIDC discovery and ID tokens | – | `x/oauth2` | `Net` | P2 |
| `std.i18n` | CLDR plural rules, ICU MessageFormat, locale formatting of numbers, dates and currencies, language tags | `gettext`, `locale` | `x/text/message` | no | P2 |
| `std.graphql` | GraphQL parser, schema, execution and HTTP server | – | – | no (server: `Net.Listen`) | P2 (Q51) |
| `std.msgpack` | MessagePack | – | – | no | P2 (Q48) |
| `std.redis` | Redis client (RESP 3) | – | – | `Net` | P2 (Q49) |
| `std.queue` | Message queue clients: AMQP 0-9-1, MQTT 5, NATS; Kafka later | – | – | `Net` | P2 / P3 (Q49) |
| `std.objectstore` | S3-compatible object storage (AWS S3, Google Cloud Storage interop, Cloudflare R2, MinIO), SigV4 signing | – | – | `Net` | P2 (Q50) |
| `std.xlsx` | Read and write spreadsheets | – | – | no | P2 (Q52) |
| `std.pdf` | Generate simple documents; extract text | – | – | no | P3 (Q52) |
| `std.system` | CPU, memory, disk and network statistics; process list | – | `runtime` (partly) | `System` | P2 |
| `std.ssh` | SSH client: commands, SFTP | – | `x/crypto/ssh` | `Net` | P3 |
| `std.image`, `std.array`, `std.graph`, `std.ml` and the other algorithm modules | See [`standard-library-algorithms.md`](standard-library-algorithms.md) | `heapq`, `bisect`, `difflib` | `sort`, `container/*` | no | P0–P3 |

### Coverage against Python and Go

| Python module | Writ | Note |
|---|---|---|
| `os`, `os.path`, `pathlib`, `shutil`, `tempfile`, `glob`, `fnmatch` | `fs`, `path`, `glob` | Temporary directories through `fs.temp()`. |
| `sys` | `env`, `console`, `process` | No ambient `sys.exit`: `main` returns its exit status. |
| `io` | `bytes`, `fs` | No stream objects (principle 6). |
| `json`, `csv`, `configparser`, `tomllib`, `xml.*`, `plistlib` | `json`, `csv`, `ini`, `toml`, `xml` | Plus YAML, which Python lacks. Writing TOML too. `plistlib` is out. |
| `base64`, `binascii`, `codecs`, `struct`, `array` | `encoding`, `bytes` | |
| `hashlib`, `hmac`, `secrets` | `crypto`, `random` | |
| `random`, `statistics`, `math`, `cmath`, `decimal`, `fractions` | `random`, `stats`, `math`, `decimal`, `ratio` | Complex numbers in `math`. |
| `datetime`, `time`, `zoneinfo`, `calendar` | `time` | |
| `re`, `string`, `textwrap`, `difflib`, `unicodedata` | `regex`, `text`, `diff`, `unicode` | |
| `collections`, `heapq`, `bisect`, `enum`, `dataclasses`, `itertools`, `functools`, `operator`, `copy` | `collections`, `prelude` | Records, enums, immutability and `List` methods replace most of these. |
| `logging`, `argparse`, `getpass` | `log`, `cli`, `console` | |
| `subprocess`, `signal` | `process` | Signals are handled by `http.serve` and `tasks`. |
| `threading`, `asyncio`, `concurrent.futures`, `queue` | `tasks` | |
| `socket`, `ssl`, `select`, `ipaddress` | `net`, `tls` | |
| `http.client`, `urllib`, `http.server`, `http.cookies` | `http`, `url` | A production server, not a development one. |
| `email`, `smtplib`, `mimetypes` | `mail`, `mime` | |
| `uuid` | `uuid` | |
| `zlib`, `gzip`, `bz2`, `lzma`, `zipfile`, `tarfile` | `compress`, `archive` | |
| `sqlite3`, `shelve`, `dbm` | `sql`, `db` | |
| `unittest`, `doctest`, `timeit` | `testing`, `writ test` | Benchmarks come later, as `writ bench`. |
| `pickle`, `marshal` | – | Use `data` with a format. |
| `tkinter`, `turtle`, `curses`, `wave`, `audioop`, `ftplib`, `imaplib`, `xmlrpc` | – | Non-goals. |
| `ctypes` | – | A language feature (FFI), not `std`. |
| `locale`, `gettext` | – | P3: internationalisation needs its own design. |

Go's `net/http`, `crypto/tls`, `encoding/*`, `html/template`, `log/slog`, `context` and `testing/httptest`
map to `http`, `tls`, `data` + formats, `template`, `log`, `tasks` and `testing`.

## Coverage against popular packages

The test of "batteries included" is what people install anyway. In Iteration 15 we took the most-used
packages of four ecosystems, dropped build tooling, polyfills and internals, and checked each remaining
capability against this design:

* **PyPI:** top 100 by downloads over 30 days (hugovk's top-pypi-packages, December 2026), plus ranks 101 to 300.
* **crates.io:** top 100 by all-time and by recent downloads, plus ranks 101 to 300.
* **npm:** top 100 by weekly downloads (from `npm-high-impact`, counts from the npm API), plus about 230
  libraries that applications import directly.
* **Go:** top 100 modules by "imported by" on pkg.go.dev (test libraries corrected with GitHub dependents,
  since pkg.go.dev does not count test imports).

```mermaid
flowchart LR
    pkgs[top packages: PyPI, crates.io, npm, Go] --> drop[drop tooling, polyfills, internals]
    drop --> caps[about 45 capability categories]
    caps --> have[already in this design]
    caps --> added[added below: 20 modules or extensions]
    caps --> out[deliberately out: vendor SDKs, ORMs, deep learning]
```

### What people install, and where it lives in Writ

| Capability | Most-used packages | Writ | Tier |
|---|---|---|---|
| HTTP client: pooling, timeouts, retries, JSON, multipart, proxies from env, cookie jar | requests, httpx, urllib3 · reqwest, hyper · undici, axios, got · resty, retryablehttp | `std.http` client, `std.resilience` | P0 |
| HTTP server, routing, middleware (CORS, compression, sessions, body parsing, errors with a status) | fastapi, starlette, flask, uvicorn · axum, tower · express, hono, fastify, cors, helmet · gin, echo, chi, gorilla/mux, rs/cors, gorilla/sessions | `std.http` server | P0 |
| HTTP helpers: cookies, nested query strings, content negotiation, MIME types, status texts | multidict, python-multipart · http, mime · cookie, qs, negotiator, mime-types, statuses | `std.http`, `std.mime`, `std.url` | P0 |
| WebSocket, Server-Sent Events | websockets · tungstenite · ws, socket.io · gorilla/websocket | `std.websocket` | P1 |
| gRPC, protobuf | grpcio, protobuf · prost, tonic · @grpc/grpc-js, protobufjs · grpc, protobuf, grpc-gateway | `std.proto`, `std.grpc` | P1 / P2 |
| GraphQL | graphql · gqlgen, gqlparser | `std.graphql` | P2 |
| URL, IDNA, public suffix list | idna, yarl · url, idna · whatwg-url, tr46 · x/net/idna, publicsuffix | `std.url` | P0 |
| TLS, certificates, system trust store | certifi, truststore · rustls, webpki-roots | `std.tls` | P1 |
| JSON, YAML (with comments), TOML (editing), JSONC/JSON5, JSON path queries | pyyaml, tomlkit, jmespath · serde_json, toml_edit · js-yaml, yaml, json5, strip-json-comments · yaml.v3, BurntSushi/toml, gjson | `std.json`, `std.yaml`, `std.toml`, `std.config`, `Data.query` | P0 / P1 |
| msgpack, CBOR | msgpack · msgpackr · vmihailenco/msgpack | `std.msgpack`, `std.cbor` | P2 |
| Typed models, validation, JSON Schema | pydantic, attrs, jsonschema · serde, schemars · zod, ajv, typebox, joi · go-playground/validator | records with refinements, `std.data`, `std.schema` | P0 / P1 |
| Configuration: `.env`, env to typed record, layering, app directories | python-dotenv, pydantic-settings, platformdirs · dotenv · viper, godotenv, envconfig | `std.config` | P1 |
| CLI parsing | click, typer · clap · commander, yargs · cobra, pflag, urfave/cli | `std.cli` | P1 |
| Terminal output: colours, width, tables, spinners, progress bars, prompts | rich, tqdm, colorama · anstyle, unicode-width · chalk, string-width, ora, inquirer, cli-table3 · fatih/color, lipgloss, tablewriter, promptui | `std.term` | P1 |
| Full-screen terminal UI | prompt-toolkit · ratatui · ink · bubbletea | `std.term` | P3 |
| Logging: structured, JSON, levels from env, rotation | structlog · log, tracing, env_logger · debug, pino, winston · logrus, zap, zerolog, lumberjack | `std.log` | P0 |
| Metrics and tracing | prometheus-client, opentelemetry · tracing · prom-client, @opentelemetry/api · client_golang, otel | `std.metrics`, `std.trace` | P1 |
| Errors with context, combined errors | – · anyhow, thiserror · http-errors · pkg/errors, multierror | `Result.context(...)`, error enums, `Error.all(list)` in the prelude | P0 |
| Dates: time zones, ISO 8601, lenient parsing, month arithmetic, `"2h"` durations, relative time, cron | dateutil, pytz, tzdata · chrono, time · date-fns, dayjs, luxon, ms, cron-parser · robfig/cron, go-humanize | `std.time` (`Duration.parse`, `Date.parse_lenient`, `Cron`, `Rrule`), `Text.relative_time` | P0 / P1 |
| IDs | uuid · uuid · uuid, nanoid · google/uuid, rs/xid, ulid | `std.id` | P1 |
| Versions | packaging · semver · semver · Masterminds/semver, go-version | `std.semver` | P1 |
| Globs, gitignore, file walking | pathspec · glob, walkdir · minimatch, picomatch, ignore, fast-glob · doublestar | `std.glob` (braces, negation, `**`, gitignore rules), `fs.walk` | P0 |
| File system helpers: temp files, atomic write, copy tree, find upward, locks, watching | filelock, watchfiles · tempfile · fs-extra, find-up, chokidar · fsnotify | `std.fs` (`temp`, `write_atomic`, `copy_tree`, `find_up`, `lock`, `watch`) | P0 / P2 (watch) |
| Subprocesses, `which`, shell quoting, open a URL | – · shlex · execa, cross-spawn, which, open | `std.process` (`which`, `Shell.split`, `Shell.quote`, `open`) | P1 |
| Concurrency: task groups, limits, semaphores, single-flight, channels | anyio · tokio, futures, rayon · p-limit, p-map, p-queue · x/sync (errgroup, semaphore, singleflight) | `std.tasks` | P1 |
| Retries, backoff, rate limits, circuit breakers | tenacity, backoff · tower · p-retry, bottleneck · cenkalti/backoff, x/time/rate, gobreaker | `std.resilience` | P0 |
| Caches with TTL and size limits, debounce, throttle, once | cachetools · hashlink · lru-cache, onetime · golang-lru, go-cache, ristretto | `std.cache`, `std.tasks` | P0 |
| Collections and functional helpers | more-itertools, sortedcontainers · itertools, indexmap · lodash, immer, deepmerge · samber/lo, go-cmp | `List` methods, `std.collections`; deep equality is `==` and values are immutable, so clone and immer are not needed | P0 |
| Text: case conversion, slugify, pluralize, humanize, regex escape, display width | – · heck · camelcase, slugify, string-width · strcase, go-humanize, go-runewidth | `std.text` | P0 |
| Fuzzy matching, string similarity | rapidfuzz · strsim | `std.text.distance`, `std.text.fuzzy` | P0 / P1 |
| Charsets: detection and legacy encodings | charset-normalizer, chardet · encoding_rs · iconv-lite · x/text | `std.encoding.Charset` | P1 |
| Unicode: normalization, graphemes, width | – · unicode-segmentation, unicode-normalization · emoji-regex · x/text | `std.unicode` | P0 |
| Crypto: AEAD, signatures, password hashing, JWT, OAuth | cryptography, pyjwt, bcrypt, authlib · sha2, ring, rustls · jose, jsonwebtoken, bcryptjs, node-forge · x/crypto, golang-jwt, x/oauth2 | `std.crypto`, `std.jose`, `std.oauth` | P1 / P2 |
| Fast non-cryptographic hashes, checksums | xxhash, google-crc32c · crc32fast, rustc-hash · – · xxhash | `std.hash` | P1 |
| Compression and archives | zstandard, brotli · flate2, zstd · pako, fflate, tar, archiver, jszip · klauspost/compress, snappy, brotli | `std.compress`, `std.archive` | P0 / P1 |
| Decimals and big numbers | – · num-bigint · decimal.js, bignumber.js · shopspring/decimal | `Int` (unbounded), `std.decimal` | P0 / P1 |
| Arrays, scientific computing, data frames | numpy, scipy, pandas, pyarrow · ndarray, polars | `std.array`, `std.linalg`, `std.numeric`, `std.stats`, `std.frame` | P2 / P3 (algorithms Q43) |
| Images, QR codes | pillow · image · sharp, qrcode · imaging | `std.image` | P2 (algorithms Q45) |
| Spreadsheets, PDF | openpyxl, xlsxwriter, pypdf, reportlab · exceljs, pdfkit · excelize, gofpdf | `std.xlsx`, `std.pdf` | P2 / P3 (Q52) |
| Markdown, syntax highlighting | markdown-it-py, pygments · pulldown-cmark · marked, markdown-it · goldmark | `std.markdown`; highlighting P3 | P1 |
| Templates | jinja2, markupsafe · tera, askama · ejs, handlebars · sprig, templ | `std.template` (inheritance, blocks, filters, auto-escaping) | P1 |
| HTML: parsing, selectors, sanitizing | beautifulsoup4, lxml · scraper · parse5, cheerio, jsdom, dompurify · goquery, bluemonday | `std.html` | P1 |
| SQL: drivers, row mapping, query builder, migrations | sqlalchemy, psycopg, asyncpg · sqlx, diesel · pg, mysql2, drizzle-orm, prisma · pq, pgx, mysql, gorm, sqlx, golang-migrate | `std.sql` (SQLite engine, Postgres and MySQL clients, typed rows, `Sql.Query` builder, migrations) | P1 / P2 (Q49, Q53) |
| Embedded key-value store | – · sled · – · bbolt, goleveldb | `std.db` (D081), on a B+tree file store | P2 |
| Redis, message queues | redis · redis · ioredis, bullmq, amqplib, kafkajs · go-redis, amqp091, nats.go, kafka-go | `std.redis`, `std.queue` | P2 / P3 (Q49) |
| Object storage, cloud | boto3, fsspec · aws-sdk · @aws-sdk · aws-sdk-go, minio-go | `std.objectstore` (S3-compatible); other vendor SDKs out | P2 (Q50) |
| Email: build and send | – · lettre · nodemailer · gomail | `std.mail` | P2 |
| i18n: plural rules, ICU messages, locale formatting | babel · fluent · i18next, intl-messageformat · go-i18n | `std.i18n` | P2 |
| DNS, sockets, proxies (HTTP, SOCKS) | dnspython · socket2, mio · https-proxy-agent · miekg/dns, x/net/proxy | `std.net` | P1 / P2 |
| System statistics | psutil · sysinfo · – · gopsutil | `std.system` | P2 |
| SSH | paramiko · ssh2 · ssh2 · x/crypto/ssh | `std.ssh` | P3 |
| Testing: assertions with diffs, snapshots, fake data, HTTP mocks, property tests | pytest, hypothesis · insta, proptest · jest, msw, nock, chai · testify, gomock, go-cmp | `std.testing`, `writ test --properties`, capability fakes (no mocking library needed) | P0 / P2 (fake data) |
| Event emitters | – · – · eventemitter3 · – | Not needed: functions and `std.tasks` channels | – |

### What the survey changed

* **Raised to P0 or P1:** `std.resilience` and `std.cache` (top 10 on npm, and missing from both Python and
  Go), `std.term`, `std.config`, `std.schema`, `std.markdown`, `std.websocket`, `std.metrics` and
  `std.trace`, `std.semver`, `std.html` with selectors and a sanitizer, brotli, LZ4 and the rest of
  `std.compress`.
* **New modules:** `std.term`, `std.config`, `std.schema`, `std.resilience`, `std.cache`, `std.markdown`,
  `std.jose`, `std.oauth`, `std.i18n`, `std.trace`, `std.id`, `std.graphql`, `std.msgpack`, `std.redis`,
  `std.queue`, `std.objectstore`, `std.xlsx`, `std.pdf`, `std.system`, `std.ssh`, and the algorithm modules.
* **Out of the non-goals:** arrays, images, Markdown, GraphQL and Redis are now in `std`; vendor SDKs,
  ORMs and deep learning stay out.
* **Not needed in Writ** because the language already does it: deep equality and cloning (structural `==`,
  immutable values), mocking libraries (capabilities have fakes, interfaces can be implemented in a test),
  `immer` (immutable updates are the default), error-wrapping libraries (`Result` with `context`), event
  emitters, `once_cell`, polyfills.

### Sketches of the new modules

```writ
pub fn main(console: Console, env: Env, fs: Fs.Read) -> Result<Unit, Config.Error>
    intent "Load settings from defaults, config.toml, .env and the environment, in that order."
do
    let settings: Settings = Config.load(
        env: env,
        fs: fs,
        sources: [Config.file("config.toml"), Config.dotenv(".env"), Config.env(prefix: "APP_")],
    )?
    console.print(Term.green("listening on port ") + settings.port.to_string())
    Ok(Unit)
end main
```

```writ
pub record Signup
    intent "A sign-up form, validated by its refinements; `Schema.of` exports it as JSON Schema."
    email: String where valid_email
    age: Int where 13..150
    website: Option<String where valid_url>
end Signup
```

`std.term` writes styled text through `Console`, so a test sees the plain text and the styles separately.
It turns colour off when the output is not a terminal or `NO_COLOR` is set. `Term.progress(total)` returns
a bar value that `console.update(bar.advance(n))` redraws in place. Prompts (`Term.select`,
`Term.confirm`, `Term.password`) read through `Console`, and their test fake answers from
`console.feed(...)`.

`std.trace` and `std.metrics` are capabilities. `std.http` and `std.grpc` record spans and request
metrics on their own when given them, and propagate W3C trace context headers.

## Capabilities

The capabilities `std` declares, and how each can be narrowed:

```mermaid
flowchart TB
    main["main(...): only what it asks for"]
    main --> Console
    main --> Clock
    main --> Random
    main --> Env
    main --> Fs
    main --> Process
    main --> Net
    main --> Listen[Net.Listen]
    main --> Sql[Sql.Write]
    main --> Db[Db.Write]
    main --> Log
    main --> Tasks
    Fs -->|read_only| FsRead[Fs.Read]
    Fs -->|within dir| FsW[Fs, scoped]
    Net -->|only hosts| NetH[Net, some hosts]
    Listen -->|port n| ListenP[Net.Listen, one port]
    Sql -->|read_only| SqlR[Sql.Read]
    Db -->|read_only| DbR[Db.Read]
    Env -->|only names| EnvN[Env, some variables]
    Process -->|only programs| ProcP[Process, some programs]
    Console -->|output_only| Out[Console.Out]
```

| Capability | Grants | Narrowing | Test fake |
|---|---|---|---|
| `Console` | stdin, stdout, stderr, terminal size | `output_only() -> Console.Out` | Records output; input set by `console.feed(text)` (test-only) |
| `Clock` | Current time, local time zone, monotonic time | – | Starts at 2024-01-01T00:00:00Z, advances 1 ms per reading; `clock.advance(d)` (test-only) |
| `Random` | Secure random numbers | `seeded(n) -> Rng` (a pure generator) | Seeded, reproducible |
| `Env` | Arguments, environment variables | `only(names)` | Empty; `env.set(name, value)`, `env.args(list)` (test-only) |
| `Fs`, `Fs.Read` | Files under a root | `within(dir)`, `read_only()` | In-memory tree |
| `Process` | Run programs | `only(programs)` | Answers set by `process.stub(program, output)` (test-only) |
| `Net` | Outbound connections: HTTP, DNS, SMTP, gRPC calls | `only(hosts)` | Answers set by `net.stub` (exists, D081) |
| `Net.Listen` | Accept inbound connections | `port(n)` | Serving is tested without sockets (see HTTP server) |
| `Sql.Read`, `Sql.Write` | An SQLite database | `read_only()` | A real SQLite database in memory |
| `Db.Read`, `Db.Write` | Typed key-value tables | `read_only()` | In-memory tables (exists) |
| `Log` | Write log records | `with(fields)` (adds context; not a narrowing) | Records entries; `log.entries()` (test-only) |
| `Tasks` | Run functions concurrently | – | Runs tasks one after the other, in a seeded order |
| `Metrics` | Publish metrics | – | Records values |

`Clock` keeps `now() -> Int` (D069) and gains `instant() -> Time.Instant`. `Net` keeps `get` and `post`
(D081) as shortcuts for `http`.

---

## Core: text, numbers, collections, bytes

### `std.text`

Methods on `String`, in `std.prelude` so they need no `use`. Positions count Unicode scalar values, as
`len` does.

```writ
impl String
    pub extern fn is_empty(self) -> Bool
        ensures result == (self.len() == 0)

    pub extern fn contains(self, part: String) -> Bool
    pub extern fn starts_with(self, prefix: String) -> Bool
    pub extern fn ends_with(self, suffix: String) -> Bool
    pub extern fn find(self, part: String) -> Option<Int where >= 0>

    pub extern fn slice(self, from: Int, to: Int) -> String
        requires 0 <= from and from <= to and to <= self.len()
        ensures result.len() == to - from

    pub extern fn split(self, separator: String) -> List<String>
        requires separator.len() > 0
    pub extern fn lines(self) -> List<String>
    pub extern fn words(self) -> List<String>
    pub extern fn trim(self) -> String
    pub extern fn replace(self, old: String, new: String) -> String
        requires old.len() > 0
    pub extern fn to_upper(self) -> String
    pub extern fn to_lower(self) -> String
    pub extern fn repeat(self, times: Int where >= 0) -> String
    pub extern fn pad_left(self, width: Int where >= 0, fill: String) -> String
        requires fill.len() == 1
    pub extern fn to_int(self) -> Result<Int, String>
    pub extern fn to_float(self) -> Result<Float, String>
    pub extern fn to_bytes(self) -> Bytes
        intent "The UTF-8 encoding."
end impl

impl List<String>
    pub extern fn join(self, separator: String) -> String
end impl
```

`std.text` also has `Text.wrap(text, width:)`, `Text.indent`, `Text.dedent`, and number formatting:
`n.format(group: "_")`, `x.format(decimals: 2)`, `Text.bytes_size(n)` ("1.5 MiB").

### `std.regex`

A linear-time engine (RE2 syntax: no backreferences, no look-around), so a regex on untrusted input cannot
take exponential time (Q40). A pattern is compiled once; a literal pattern that does not compile is a
compile-time error through a refinement predicate.

```writ
pub extern type Regex
    intent "A compiled regular expression. Matching takes linear time."

pub record Regex.Match
    text: String
    start: Int where >= 0
    end: Int where >= 0
    groups: List<Option<String>>
    named: Map<String, String>
    invariant self.start <= self.end
end Match

impl Regex
    pub extern fn new(pattern: String where valid_regex) -> Regex
    pub extern fn parse(pattern: String) -> Result<Regex, Regex.Error>
    pub extern fn matches(self, text: String) -> Bool
    pub extern fn find(self, text: String) -> Option<Regex.Match>
    pub extern fn find_all(self, text: String) -> List<Regex.Match>
    pub extern fn replace_all(self, text: String, with: String) -> String
    pub extern fn split(self, text: String) -> List<String>
end impl
```

### `std.math`, `std.decimal`, `std.ratio`, `std.stats`

* `Int` is already unbounded (D057). It gains `abs`, `pow`, `gcd`, `lcm`, `mod_pow`, `sqrt` (floor),
  `bits`, `min`, `max` and `clamp`, with contracts:

  ```writ
  pub extern fn clamp(self, low: Int, high: Int) -> Int
      requires low <= high
      ensures result >= low and result <= high
  ```

* `Float` gains `sqrt`, `exp`, `ln`, `log10`, the trigonometric functions, `floor`, `ceil`, `round`,
  `is_nan`, `is_finite` and `to_int` (`Result`, since NaN has no integer).
* `Math.pi` and `Math.e` are constants.
* `Complex`, for parity with `cmath`.
* `Decimal`: arbitrary precision, with explicit rounding.

  ```writ
  pub extern fn divide(self, by: Decimal, scale: Int where >= 0, rounding: Decimal.Rounding) -> Decimal
      requires not by.is_zero()
  ```

* `Ratio`: exact fractions.
* `Stats`: `mean`, `median`, `mode`, `variance`, `stdev`, `percentile` and `histogram`, over
  `List<Float> where nonempty`. The refinement makes "mean of nothing" a contract error, not a NaN.

### `std.money`

`Money` is an amount in minor units (exists). `std.money` adds:

* `Currency`, the ISO 4217 codes with their minor-unit digits;
* `Amount { value: Money, currency: Currency }`, whose `+` requires the same currency;
* `allocate`, which splits an amount by ratios without losing a cent, and
  `ensures result.fold(0, add) == self.value`.

### `std.collections`

| Type | Operations | Note |
|---|---|---|
| `List<T>` (prelude) | `len`, `at`, `get`, `push`, `concat`, `slice`, `map`, `filter`, `fold`, `find`, `any`, `all`, `sort`, `sort_by`, `reverse`, `zip`, `enumerate`, `chunks`, `windows`, `group_by`, `dedup`, `binary_search`, `sum`, `min`, `max` | Eager; immutable. `get` returns `Option`; `at` requires a valid index. |
| `Map<K, V>` | `get`, `insert`, `remove`, `contains`, `keys`, `values`, `entries`, `update`, `merge` | Insertion order is kept (as the interpreter does). |
| `Set<T>` | `contains`, `insert`, `remove`, `union`, `intersection`, `difference`, `is_subset` | Insertion order. |
| `SortedMap<K, V>`, `SortedSet<T>` | Same, plus `range(lo, hi)`, `first`, `last`, `floor`, `ceiling` | Keys need `Ord`. |
| `Deque<T>` | `push_front`, `push_back`, `pop_front`, `pop_back` | `pop_*` return the item and the rest. |
| `Heap<T>` | `push`, `peek`, `pop` | A min-heap; `Heap.by(key)` for others. |
| `Counter<T>` | `add`, `count`, `most_common(n)` | A `Map<T, Int where >= 0>`. |

Contracts make the common properties checkable, for example:

```writ
impl<K, V> Map<K, V>
    pub extern fn insert(self, key: K, value: V) -> Map<K, V>
        ensures result.get(key) == Some(value)
        ensures result.len() == self.len() + (if self.contains(key) then 0 else 1 end if)
end impl
```

Lazy sequences (`Seq<T>`) are left for later. Eager lists, updated in place when unique, cover the usual
cases.

### `std.bytes` and `std.encoding`

```writ
pub extern type Bytes
    intent "Immutable sequence of bytes."

impl Bytes
    pub extern fn len(self) -> Int where >= 0
    pub extern fn at(self, index: Int) -> Int where 0..256
        requires index >= 0 and index < self.len()
    pub extern fn slice(self, from: Int, to: Int) -> Bytes
        requires 0 <= from and from <= to and to <= self.len()
    pub extern fn concat(self, other: Bytes) -> Bytes
        ensures result.len() == self.len() + other.len()
    pub extern fn to_text(self) -> Result<String, Bytes.NotUtf8>
end impl

pub record Binary.Reader
    intent "A position in some bytes, for parsing binary formats."
    bytes: Bytes
    at: Int where >= 0
    invariant self.at <= self.bytes.len()
end Reader

impl Binary.Reader
    pub extern fn u32_le(var self) -> Result<Int where 0..4_294_967_296, Binary.Error>
    pub extern fn varint(var self) -> Result<Int, Binary.Error>
    pub extern fn take(var self, count: Int where >= 0) -> Result<Bytes, Binary.Error>
end impl
```

`Binary.Writer` mirrors `Binary.Reader`. Both use `var self` (D054), the Writ form of a cursor.

`std.encoding` provides `Base64`, `Base32`, `Hex`, `Percent`, `Utf16` and `Varint`. Each has `encode`
and `decode`, and `decode` returns `Result`. The round trip is a postcondition:

```writ
impl Hex
    pub extern fn encode(bytes: Bytes) -> String
        ensures Hex.decode(result) == Ok(bytes)
    pub extern fn decode(text: String) -> Result<Bytes, Hex.Error>
end impl
```

### `std.time`

```mermaid
flowchart LR
    Clock -->|instant| Instant
    Instant -->|in zone| DateTime
    DateTime -->|date| Date
    DateTime -->|time| TimeOfDay
    Instant -- "+ Duration" --> Instant
    Date -- "+ days / months" --> Date
```

| Type | Meaning |
|---|---|
| `Time.Instant` | A point in time: nanoseconds since 1970 UTC. |
| `Time.Duration` | Signed nanoseconds; `Time.seconds(5)`, `Time.ms(250)`. |
| `Time.Date` | A calendar date (proleptic Gregorian), with refinements on month and day. |
| `Time.TimeOfDay` | Hours, minutes, seconds, nanoseconds. |
| `Time.DateTime` | A date and time in a zone. |
| `Time.Zone` | An IANA zone (`Time.zone("Europe/Paris")`), or a fixed offset. |

```writ
pub record Time.Date
    year: Int where -9_999..10_000
    month: Int where 1..13
    day: Int where 1..32
    invariant self.day <= Time.days_in_month(year: self.year, month: self.month)
end Date

impl Time.Date
    pub extern fn add_days(self, days: Int) -> Time.Date
    pub extern fn add_months(self, months: Int, overflow: Time.Overflow) -> Time.Date
        intent "Clamp (Jan 31 + 1 month = Feb 28) or roll over, as the caller decides."
    pub extern fn weekday(self) -> Time.Weekday
    pub extern fn days_until(self, other: Time.Date) -> Int
end impl
```

* **Formatting and parsing.** RFC 3339 by default (`dt.to_rfc3339()`, `Time.parse_rfc3339(text)`), plus
  patterns (`dt.format("YYYY-MM-DD HH:mm")`) with one documented pattern language.
* **Zone data.** IANA tzdata is embedded in the program, only if a zone is used (Q39). So a program
  behaves the same on a scratch container and a laptop.
* **The current time** needs `Clock`. `clock.instant()`, `clock.zone()` (the local zone) and
  `clock.monotonic()`, for measuring durations.

### `std.random` and `std.uuid`

* `Random` is the capability, always a cryptographically secure source:
  * `int(low:, high:)` exists;
  * also `float()`, `bytes(n)`, `pick(list)`, `shuffle(list)`, `token(bytes:)`.
* `Rng` is a pure, seeded generator value for simulations and tests:
  * `rng.int(var self, low:, high:)`;
  * created with `Rng.seeded(n)`, or `random.rng()` to seed one securely.
* `Uuid`:
  * `Uuid.v4(random)` and `Uuid.v7(clock, random)`;
  * `Uuid.parse(text) -> Result<Uuid, Uuid.Error>` and `uuid.to_string()`;
  * `Uuid.nil`.

---

## Data formats

### One data model for every format

Writ has no macros and no `derive`. A typed JSON API therefore needs a way to turn any record into JSON
and back. The proposal (Q23) has three parts:

1. **`Data`**, one dynamic tree that every format reads and writes.
2. **`ToData` and `FromData`**, two interfaces that the compiler implements **automatically** for every
   record and enum whose fields are themselves convertible. This is structural: no annotation is needed.
3. **Hand-written `impl`s override the automatic ones**, for the unusual cases: a date as a string, a
   renamed field.

```mermaid
flowchart LR
    text[JSON / YAML / TOML / INI / CSV / XML text] -->|Format.parse| tree[Data]
    tree -->|Format.write| text
    value[typed value: record, enum, List, Map] -->|to_data, automatic| tree
    tree -->|from_data: checks types, refinements, invariants| value
    tree -.->|errors carry a path: users[3].email| err[Data.Error]
```

```writ
pub enum Data
    intent "A document in any format: the common tree that formats read and write."
    Null
    Bool(Bool)
    Int(Int)
    Float(Float)
    Text(String)
    Bytes(Bytes)
    Time(Time.DateTime)
    List(List<Data>)
    Table(List<Data.Entry>)
end Data

pub record Data.Entry
    key: String
    value: Data
end Entry

pub interface ToData
    fn to_data(self) -> Data
end ToData

pub interface FromData
    fn from_data(data: Data, options: Data.Options) -> Result<Self, Data.Error>
end FromData

pub record Data.Error
    intent "Why a document does not fit the type: where, and what was expected."
    path: String
    expected: String
    found: String
end Error
```

**Decoding checks refinements and invariants.** Decoding `{"port": 70000}` into a record whose field is
`port: Int where 1..65_536` fails with `Data.Error { path: "port", expected: "Int where 1..65_536",
found: "70000" }`. Validation is the type. No schema library is needed, and no separate validator can
drift from the code.

**The mapping is fixed and documented.**

| Writ | `Data` | Note |
|---|---|---|
| record | `Table`, fields in declaration order | Unknown keys are ignored unless `options.strict`. |
| `Option<T>` field | absent or `Null` ↔ `None` | Encoding omits `None` fields. |
| enum, unit variant | `Text("AccountFrozen")` | |
| enum with payload | `Table [ { "LimitExceeded": { ... } } ]` (externally tagged) | `options.tag = Data.Tag.Field("type")` for `{"type": "LimitExceeded", ...}`. |
| `List<T>` | `List` | |
| `Map<String, V>` | `Table` | Other key types encode as a list of pairs. |
| `Int` | `Int`, exact at any size | |
| `Float` | `Float` | NaN and infinities are an encoding error in JSON. |
| `Bytes` | `Bytes`; base64 text in JSON and YAML | |
| `Time.*` | `Time`; RFC 3339 text in JSON | Native in TOML and YAML. |

**Names.** Fields are `snake_case`. A field takes another name in documents with an attribute (Q24):

```writ
pub record User
    intent "A user as the accounts API sends it."
    @data(name: "userId")
    user_id: Int where > 0
    @data(skip_if_none: true)
    nickname: Option<String>
end User
```

Attributes are new syntax: `@name(label: value, ...)` on the line before a field (and later a record or
variant), with literal arguments only. They change how a value is encoded, never what it means, and
`writ diff` reports them as a change of format.

### Format modules

Every format module has the same shape, so learning one teaches all of them:

```writ
impl Json
    pub extern fn parse(text: String) -> Result<Data, Json.Error>
    pub extern fn write(data: Data, style: Json.Style) -> String
    pub extern fn decode<T: FromData>(text: String) -> Result<T, Json.Error>
    pub extern fn encode<T: ToData>(value: T) -> String
    pub extern fn pretty<T: ToData>(value: T) -> String
end impl

pub enum Json.Error
    Syntax { line: Int where >= 1, column: Int where >= 1, message: String }
    Shape(Data.Error)
end Error
```

`Json.decode<Config>(text)?` is the one-liner. `Json.parse` and `Data` are for documents without a fixed
shape.

| Module | Standard | Specifics |
|---|---|---|
| `std.json` | RFC 8259 | Exact big integers. Duplicate keys are an error. Optional JSON Lines (`Json.lines`). |
| `std.yaml` | YAML 1.2, core schema | **Safe only.** No custom tags that build objects. Anchors and aliases are expanded with a size limit (no "billion laughs"). Multiple documents: `Yaml.parse_all`. `Yaml.Document` edits a file and **keeps its comments and formatting** (like `ruamel.yaml`): `doc.set("server.port", Data.Int(8080))`, then `doc.to_text()`. |
| `std.toml` | TOML 1.0 | Reads and writes. Dates map to `std.time`. |
| `std.ini` | the common `configparser` dialect | Sections become tables, values stay text unless decoded into a typed record. `Ini.Document` keeps comments, like `Yaml.Document`. |
| `std.csv` | RFC 4180, plus TSV | `Csv.decode<Row>(text, header: true)` gives `List<Row>`; `Csv.encode(rows)`; delimiter and quoting options. Errors carry the row number. |
| `std.xml` | XML 1.0 + Namespaces | A tree of `Xml.Element { name, attributes, children }`; mapping to `Data` for typed decoding. **No DTDs, no external entities** (immune to XXE). |
| `std.cbor` | RFC 8949 | One compact binary format, P2 (Q36). |
| `std.proto` | Protocol Buffers (proto3, editions) | See Protobuf and gRPC. |

---

## Files, environment and processes

### `std.path` and `std.fs`

Paths stay `String` (D081, Q12). `std.path` has pure functions over them: `Path.join`, `Path.parent`,
`Path.name`, `Path.extension`, `Path.normalize`. `Path.normalize` resolves `.` and `..` and never escapes
its first segment.

`Fs` keeps its whole-value methods (D081) and gains:

```writ
impl Fs
    pub extern fn read_bytes(self, path: String) -> Result<Bytes, Fs.Error>
    pub extern fn write_bytes(self, path: String, bytes: Bytes) -> Result<Unit, Fs.Error>
    pub extern fn append(self, path: String, text: String) -> Result<Unit, Fs.Error>
    pub extern fn info(self, path: String) -> Result<Fs.Info, Fs.Error>
    pub extern fn exists(self, path: String) -> Bool
    pub extern fn make_dir(self, path: String) -> Result<Unit, Fs.Error>
    pub extern fn copy(self, from: String, to: String) -> Result<Unit, Fs.Error>
    pub extern fn rename(self, from: String, to: String) -> Result<Unit, Fs.Error>
    pub extern fn remove_tree(self, path: String) -> Result<Unit, Fs.Error>
    pub extern fn walk(self, dir: String) -> Result<List<Fs.Entry>, Fs.Error>
    pub extern fn glob(self, pattern: String) -> Result<List<String>, Fs.Error>
    pub extern fn temp(self) -> Result<Fs, Fs.Error>
        intent "A new empty directory, as a capability scoped to it; removed when the program ends."
    pub extern fn fold_lines<A>(self, path: String, start: A, step: fn(A, String) -> A) -> Result<A, Fs.Error>
        intent "Read a file of any size one line at a time, without loading it whole."
end impl
```

`write` replaces a file atomically: write to a temporary file, then rename. A reader never sees half a
file.

### `std.console`

```writ
impl Console
    pub extern fn print(self, text: String)
    pub extern fn error(self, text: String)
        intent "Write a line to standard error."
    pub extern fn read_line(self) -> Option<String>
    pub extern fn read_all(self) -> String
    pub extern fn prompt(self, question: String) -> Option<String>
    pub extern fn secret(self, question: String) -> Option<String>
        intent "Read without echo, for passwords."
    pub extern fn is_terminal(self) -> Bool
    pub extern fn output_only(self) -> Console.Out
end impl
```

Colours and styles are pure: `Style.bold(text)` and `Style.red(text)`. `console.print` drops them when the
output is not a terminal. `Table.render(rows)` draws aligned text tables.

### `std.env` and exit codes

`main`'s parameters must be capabilities (D056). Arguments and variables therefore come from `Env` (Q33).

```writ
impl Env
    pub extern fn args(self) -> List<String>
        intent "The command-line arguments, without the program name."
    pub extern fn get(self, name: String) -> Option<String>
    pub extern fn all(self) -> Map<String, String>
    pub extern fn only(self, names: List<String>) -> Env
end impl
```

`main` returns `Unit`, `Result<Unit, E>` (D056) or `Env.Exit`:

* `Err(e)` prints `e` (through `ToData`, as YAML-like text) to stderr and exits with 1.
* `Env.Exit.Code(n)` exits with `n`.

### `std.cli`

The command line is parsed **into a record**, using the data model:

* fields become `--flags`;
* `Bool` is a switch;
* `Option<T>` is optional;
* `List<T>` repeats;
* an enum is a choice or a subcommand;
* refinements validate the values.

```writ
record Args
    intent "Serve the static files of a directory."
    dir: String
    port: Int where 1..65_536
    verbose: Bool
    open: Option<String>
end Args

pub fn main(env: Env, console: Console, listen: Net.Listen, fs: Fs.Read) -> Result<Unit, Cli.Error>
do
    let args = Cli.parse<Args>(env.args())?
    ...
end main
```

* `--help` is generated from the record's `intent` and the fields' types and refinements, and per-field
  descriptions if records get field intents (Q25).
* `Cli.Error` renders as a usage message.
* Subcommands are an enum of records.

### `std.process`

Whole-value, like `Fs` (principle 6):

```writ
pub record Process.Command
    program: String
    args: List<String>
    env: Map<String, String>
    dir: Option<String>
    stdin: Bytes
    timeout: Time.Duration
end Command

pub record Process.Output
    status: Int
    stdout: Bytes
    stderr: Bytes
end Output

impl Process
    pub extern fn run(self, command: Process.Command) -> Result<Process.Output, Process.Error>
    pub extern fn only(self, programs: List<String>) -> Process
end impl
```

* There is no shell, so arguments cannot be injected. `Process.Command.shell(text)` exists, but it reads
  as what it is.
* Long-running children and pipes wait for `tasks` and scoped capabilities (Q29).

### `std.log`

Structured logging, after Go's `slog`:

```writ
impl Log
    pub extern fn debug(self, message: String, fields: List<Log.Field>)
    pub extern fn info(self, message: String, fields: List<Log.Field>)
    pub extern fn warn(self, message: String, fields: List<Log.Field>)
    pub extern fn error(self, message: String, fields: List<Log.Field>)
    pub extern fn with(self, fields: List<Log.Field>) -> Log
        intent "A logger that adds fields to every record: a request id, a user."
end impl
```

* A field is `Log.field("user", user_id)`, for any `ToData` value.
* The runtime chooses the format: text on a terminal, JSON lines otherwise. The level and format are set
  by `WRIT_LOG=info,json`, read by the runtime, not the program.
* The test fake records entries, and `log.entries()` returns them (test-only).

---

## Networking

### `std.net` and `std.url`

* **IP addresses.** `Net.Ip` (v4 or v6), `Net.Cidr`, `Net.Address { ip, port: Int where 0..65_536 }`.
  Parsing, formatting and containment are pure.
* **DNS.** `net.resolve(host) -> Result<List<Net.Ip>, Net.Error>` needs `Net`.
* **Sockets.** TCP and UDP are P2. They are handles, so they wait for scoped capabilities or linear
  resource types (Q29):

  ```writ
  net.connect(address, fn(conn: Net.Conn) do ... end fn)
  ```

  Here `conn` cannot outlive the call.
* **URLs.** `Url` is a record:

  ```writ
  pub record Url
      scheme: String
      user: Option<String>
      host: String
      port: Option<Int where 1..65_536>
      path: String
      query: Url.Query
      fragment: Option<String>
  end Url
  ```

  * `Url.parse(text) -> Result<Url, Url.Error>` follows WHATWG.
  * `url.to_string()`, `url.join(relative)`, `url with { path: ... }`.
  * `Url.Query` is an ordered multimap: `get(name)`, `all(name)`, `with(name, value)`, and
    `decode<T: FromData>()`.

### HTTP client

The client is a few functions, not a client object to configure (Q14 kept: every call has a timeout).

```writ
impl Http
    pub extern fn get(net: Net, url: String, timeout: Time.Duration) -> Result<Http.Response, Http.Error>
    pub extern fn send(net: Net, request: Http.Request, options: Http.Options) -> Result<Http.Response, Http.Error>
end impl

pub record Http.Options
    timeout: Time.Duration
    follow_redirects: Int where 0..21
    max_body: Int where > 0
    retry: Http.Retry
end Options
```

One line for the common case:

```writ
let user = Http.get(net, "https://api.example.com/users/42", Time.seconds(5))?.json<User>()?
```

Building a request:

```writ
let request = Http.Request.post("https://api.example.com/users")
    .header("Authorization", "Bearer " + token)
    .json(NewUser { name, email })
let response = Http.send(net, request, Http.Options.default(Time.seconds(10)))?
```

Behaviour:

* HTTP/1.1 and HTTP/2, chosen by ALPN.
* TLS is verified against the system roots by default. Turning verification off needs
  `Tls.insecure_for_tests()`, which only `test` blocks may call.
* `Http.Retry` retries idempotent methods with exponential backoff and jitter, and is off by default.
* `net.get` stays the one-line shortcut, but its `Net.Response.body` becomes `Bytes`, like
  `Http.Response.body`; both have `text()` and `json<T>()` (Q35, revises D081). `writ fix` rewrites
  `response.body` to `response.text()?` in existing code.

### HTTP server

The server follows Go's `net/http`:

* a handler is a function;
* a router matches method and path patterns;
* middleware is a function from handler to handler;
* serving is one call that runs until shutdown.

```mermaid
sequenceDiagram
    participant C as Client
    participant S as Server (runtime)
    participant M as Middleware chain
    participant R as Router
    participant H as Handler fn
    C->>S: TCP / TLS, HTTP/1.1 or HTTP/2
    S->>S: parse, apply limits (headers, body, timeouts)
    S->>M: Http.Request
    M->>R: request (logged, recovered, CORS, compression)
    R->>R: match "GET /users/{id}" (most specific pattern wins)
    alt no path matches
        R-->>M: 404
    else path matches, method does not
        R-->>M: 405 with Allow header
    else match
        R->>H: request with path params
        H-->>R: Http.Response
    end
    M-->>S: response (headers added, body compressed)
    S-->>C: write response, keep-alive
```

#### Types

```writ
pub enum Http.Method
    Get
    Head
    Post
    Put
    Patch
    Delete
    Options
    Other(String)
end Method

pub record Http.Request
    intent "An HTTP request, as a handler receives it or a client sends it."
    method: Http.Method
    url: Url
    headers: Http.Headers
    body: Bytes
    params: Map<String, String>
    remote: Option<Net.Address>
end Request

pub record Http.Response
    status: Int where 100..600
    headers: Http.Headers
    body: Http.Body
end Response

pub enum Http.Body
    Bytes(Bytes)
    File { path: String }
    Stream(fn(Http.Sink) -> Unit)
end Body

pub type Http.Handler = fn(Http.Request) -> Http.Response
pub type Http.Middleware = fn(Http.Handler) -> Http.Handler
```

`Http.Headers` is case-insensitive and ordered, with `get`, `all`, `with` and `without`.

#### Reading a request

| Need | Call | Result |
|---|---|---|
| Path parameter `{id}` | `req.param("id")` | `String` (always present when the pattern has it) |
| Typed path parameters | `req.params_as<UserPath>()` | `Result<UserPath, Http.Problem>`; a bad value is a 400 |
| Query value | `req.url.query.get("page")` | `Option<String>` |
| Repeated query value | `req.url.query.all("tag")` | `List<String>` |
| Typed query | `req.query_as<Search>()` | `Result<Search, Http.Problem>`; refinements checked, 400 with the field path |
| Header | `req.headers.get("Accept")` | `Option<String>` |
| Cookie | `req.cookie("session")` | `Option<String>` |
| Signed cookie | `req.signed_cookie("session", key)` | `Option<String>`: `None` if tampered |
| JSON body | `req.json<NewUser>()` | `Result<NewUser, Http.Problem>`: 415 on a wrong content type, 400 on bad JSON, 422 on a refinement |
| Form body | `req.form<Login>()` | URL-encoded or multipart |
| Uploaded files | `req.multipart()` | `Result<List<Mime.Part>, Http.Problem>` |
| Fragment | `req.url.fragment` | Always `None` on a server: browsers never send it. It exists for clients and for building redirect URLs. |

Typed extraction is the "traits" of query parameters. `record Search { q: String, page: Int where >= 1,
tags: List<String> }` *is* the specification of the query string. Its refinements are the validation, and
the 400 message names the failing field.

#### Writing a response

```writ
Http.Response.text(200, "hello")
Http.Response.json(201, user)
Http.Response.redirect(303, "/users/42")
Http.Response.empty(204)
Http.Response.problem(Http.Problem.not_found("no user 42"))
    note "RFC 9457 application/problem+json"
Http.Response.file(fs, "report.pdf")
    note "ETag, Last-Modified, Range and conditional requests handled"
response.with_header("Cache-Control", "no-store").with_cookie(Http.Cookie.new("session", id))
```

* `Http.Cookie.new` defaults to `HttpOnly`, `Secure`, `SameSite=Lax` and `Path=/`. Weakening a default
  is explicit.
* Status codes are named constants (`Http.ok`, `Http.not_found`, `Http.too_many_requests`) and refined
  `Int`s.
* Handlers that can fail write `Http.respond(result)`. It maps `Ok(response)` to itself and `Err(problem)`
  to its problem response (Q38). So a handler can use `?` all the way down:

  ```writ
  fn show_user(req: Http.Request, users: Db.Table<UserId, User>, db: Db.Read) -> Http.Response
  do
      Http.respond(find_user(req, users, db))
  end show_user

  fn find_user(req: Http.Request, users: Db.Table<UserId, User>, db: Db.Read) -> Result<Http.Response, Http.Problem>
  do
      let path = req.params_as<UserPath>()?
      match users.get(db, path.id)
      case Ok(Some(user)) then
          Ok(Http.Response.json(200, user))
      case Ok(None) then
          Err(Http.Problem.not_found("no user " + path.id.to_string()))
      case Err(_) then
          Err(Http.Problem.unavailable("database unavailable"))
      end match
  end find_user
  ```

#### Routing

Patterns follow Go 1.22's `ServeMux`, which is precise and needs no regex:

| Pattern | Matches |
|---|---|
| `GET /users/{id}` | `GET` and `HEAD` on `/users/42`; `id = "42"`. |
| `POST /users` | `POST /users` only. |
| `/files/{path...}` | Any method; `path` is the rest of the URL, possibly with slashes. |
| `GET /{$}` | Exactly `/`, not every path. |
| `GET /users/me` beside `GET /users/{id}` | The more specific pattern wins; two equally specific patterns are an error when the router is built. |
| `GET api.example.com/` | Host-specific routes. |

```writ
pub fn main(listen: Net.Listen, db: Db.Write, fs: Fs.Read, log: Log) -> Result<Unit, Http.Error>
do
    let users = Db.Table<UserId, User> { name: "users" }
    let api = Http.Router.new()
        .route("GET /users/{id}", fn(req) do show_user(req, users, db.read_only()) end fn)
        .route("POST /users", fn(req) do create_user(req, users, db) end fn)
        .route("GET /health", fn(_) do Http.Response.text(200, "ok") end fn)
        .mount("/static/", Http.files(fs.within("public")))
    let app = Http.chain(api, [Http.logging(log), Http.recover(log), Http.cors(Http.Cors.same_origin()), Http.compress()])
    Http.serve(listen.port(8080), Http.Server.defaults(), app)
end main
```

* A pattern is `String where http_pattern`. A literal pattern that does not parse is reported when
  checking, not at startup.
* The router answers 404 and 405 with `Allow`, serves `HEAD` from `GET`, and answers `OPTIONS`.
* Trailing slashes are never silently redirected; `Http.Router.redirect_slashes()` turns that on.
* Routers nest with `mount(prefix, handler)`.
* Handlers are **closures that capture capabilities** (`db` above). D052 allows this: the capability is
  still a parameter of `main`, so `writ caps main` lists it. The router only stores function values, so
  no capability is stored in data (Q27 discusses whether that loophole needs closing).

#### Middleware in `std`

| Middleware | What it does |
|---|---|
| `Http.logging(log)` | One structured record per request: method, path, status, duration, bytes. |
| `Http.recover(log)` | A contract failure in a handler becomes a 500 for that request, logged with its location, instead of stopping the server (Q20 applies per request). |
| `Http.timeout(d)` | Answers 503 if the handler runs longer than `d`. |
| `Http.cors(policy)` | CORS headers and preflight. |
| `Http.compress()` | gzip or zstd when the client accepts it. |
| `Http.limit_body(n)` | 413 above `n` bytes. |
| `Http.request_id()` | Adds `X-Request-Id`, and passes it to `log.with`. |
| `Http.basic_auth(check)`, `Http.bearer(check)` | Authentication hooks; `check` is the caller's function. |
| `Http.csrf(key)` | Double-submit tokens for forms (P2). |
| `Http.rate_limit(policy, clock)` | Token bucket per key (P2). |

Middleware is ordinary Writ: `fn(next: Http.Handler) -> Http.Handler`.

#### Server configuration and lifecycle

```writ
pub record Http.Server
    read_header_timeout: Time.Duration
    read_timeout: Time.Duration
    write_timeout: Time.Duration
    idle_timeout: Time.Duration
    max_header_bytes: Int where > 0
    max_body_bytes: Int where > 0
    tls: Option<Tls.Config>
    http2: Bool
    shutdown_grace: Time.Duration
end Server
```

* `Http.Server.defaults()` has safe limits:
  * header reads time out after 10 s, so a slow client cannot hold a connection open;
  * request bodies are limited to 10 MiB.
* `Http.serve` runs until the process gets `SIGTERM` or `SIGINT`. It then stops accepting connections,
  lets in-flight requests finish for `shutdown_grace`, and returns `Ok(Unit)`. No signal code is needed.
* TLS: `Tls.Config.files(fs, cert: "cert.pem", key: "key.pem")`. HTTP/2 is negotiated by ALPN, and h2c
  is used for gRPC behind a proxy.
* Server-sent events and streaming responses use `Http.Body.Stream`. The function receives a sink (a
  scoped capability, Q29) and writes chunks.
* WebSockets are P2, in `std.websocket`. They use the same scoped design.

#### Testing a handler without a network

A handler is a function, so a test calls it:

```writ
test "unknown user is 404"(db: Db.Write) do
    let users = Db.Table<UserId, User> { name: "users" }
    let app = routes(users, db)
    let response = app(Http.Request.get("/users/7"))
    assert response.status == 404
    assert response.json<Http.Problem>().unwrap().title == "Not Found"
end test
```

`Http.Test.client(app)` adds cookies kept across calls and redirects followed, for multi-step tests. `Net`
stubs (D081) cover handlers that call other services.

---

## Protobuf and gRPC

### Protobuf: `.proto` files stay the source of truth

Protobuf exists for cross-language contracts, so the schema lives in `.proto` files that other services
also compile (Q26):

```mermaid
flowchart LR
    proto[users.proto] -->|writ proto gen| gen[gen/users.writ: records, enums, service interface, client]
    gen -->|committed, hashed, diffed like any code| app[your code]
    gen --> rt[std.proto: wire format]
    gen --> grpc[std.grpc: server and client]
```

* `writ proto gen api/users.proto --out gen/` parses `.proto` files itself, so no `protoc` is needed. It
  writes ordinary Writ: a record per message, an enum per enum and per `oneof`, plus a schema value that
  maps fields to numbers.
* The generated files are checked in and reviewed. `writ diff` shows a schema change as typed
  declarations.
* Validation annotations (`buf.validate`) become refinements: `[(buf.validate.field).int32.gt = 0]` turns
  into `Int where > 0`. So protovalidate rules are checked at decoding, and proved by `writ verify` where
  possible.
* Mapping:
  * proto3 scalars map to Writ types refined to their range (`int32` → `Int where -2_147_483_648..2_147_483_648`);
  * `optional` maps to `Option<T>`;
  * `repeated` maps to `List<T>`;
  * `map<K, V>` maps to `Map<K, V>`;
  * well-known types: `Timestamp` → `Time.Instant`, `Duration` → `Time.Duration`.
* Unknown fields are kept on decode and re-emitted on encode, as protobuf requires.
* `Proto.encode(message) -> Bytes` and `Proto.decode<T>(bytes) -> Result<T, Proto.Error>`. Messages also
  implement `ToData`, so they print as JSON with the canonical proto3 JSON mapping.

### gRPC server

A service becomes a Writ interface. A server is an implementation of it:

```writ
note "generated from: service Users { rpc GetUser(GetUserRequest) returns (User); }"
pub interface UsersService
    fn get_user(self, request: GetUserRequest, call: Grpc.Call) -> Result<User, Grpc.Status>
    fn list_users(self, request: ListUsersRequest, call: Grpc.Call, out: Grpc.Sink<User>) -> Result<Unit, Grpc.Status>
end UsersService
```

```writ
pub fn main(listen: Net.Listen, db: Db.Write, log: Log) -> Result<Unit, Grpc.Error>
do
    let service = users_service(db)
    let server = Grpc.Server.new()
        .add(UsersService.register(service))
        .with(Grpc.logging(log))
        .health()
        .reflection()
    Grpc.serve(listen.port(50051), Grpc.Server.Config.defaults(), server)
end main
```

```mermaid
sequenceDiagram
    participant C as gRPC client
    participant S as Grpc.Server (HTTP/2)
    participant I as Interceptors
    participant U as UsersService impl
    C->>S: HEADERS :path=/users.Users/GetUser, DATA (length-prefixed protobuf)
    S->>S: decode GetUserRequest (refinements checked)
    alt decoding fails
        S-->>C: status INVALID_ARGUMENT, field path in message
    else
        S->>I: call with metadata, deadline
        I->>U: get_user(request, call)
        U-->>I: Ok(User) or Err(Grpc.Status)
        I-->>S: result (logged)
        S-->>C: DATA (User), TRAILERS grpc-status=0
    end
```

| Feature | Design |
|---|---|
| Unary RPCs | `fn method(self, request, call) -> Result<Reply, Grpc.Status>` |
| Server streaming | An extra `out: Grpc.Sink<Reply>`, a scoped capability: `out.send(item)` |
| Client streaming, bidirectional | P2: `input: Grpc.Source<Req>`, read with `input.fold(...)` |
| Deadlines | `call.deadline`, propagated to outbound calls made with `call` |
| Metadata | `call.metadata.get("authorization")` |
| Status | `Grpc.Status { code: Grpc.Code, message, details }`; `Grpc.Code` is the standard enum |
| Interceptors | `fn(Grpc.Handler) -> Grpc.Handler`, like HTTP middleware |
| Health checking, reflection | Built in: `.health()`, `.reflection()` |
| gRPC-Web, JSON transcoding | P3 |
| Testing | Call the implementation directly, or `Grpc.Test.client(server)` in memory, with no sockets |

The generated **client** is a set of functions taking `Net`:

```writ
let user = UsersClient.get_user(net, Grpc.Target.parse("dns:///users:50051")?, GetUserRequest { id: 42 }, Grpc.Options.deadline(Time.seconds(2)))?
```

---

## Security: crypto and TLS

* **`std.crypto`**. Each family has one current algorithm, and old ones are clearly named:

  | Family | Algorithms |
  |---|---|
  | Hashes | `Sha256`, `Sha512`, `Sha3`, `Blake3`; `Md5` and `Sha1` only for compatibility |
  | MACs | `Hmac` |
  | Authenticated encryption | `Aead.ChaCha20Poly1305`, `Aead.Aes256Gcm` |
  | Signatures and key exchange | `Ed25519`, `X25519`, `EcdsaP256`; `Rsa` to verify and for compatibility |
  | Key derivation | `Hkdf` |
  | Passwords | `Password.hash(random, password) -> String` (Argon2id, encoded parameters) and `Password.verify(stored, password) -> Bool` |
  | Comparison | `Crypto.equal(a, b)`, constant-time |

  * Key generation takes `Random`.
  * Nonces for AEAD are generated by `seal` unless explicitly given: the API makes reuse hard.
  * No ciphers without authentication.
* **`std.tls`**.
  * Configurations: `Tls.Config.client()` and `Tls.Config.files(...)`.
  * Certificate parsing and inspection (X.509, PEM).
  * The system root store; mutual TLS.
  * TLS 1.2 and 1.3 only.
  * ACME certificates are P3.
* **Where this code comes from.** Written in Writ (Q30), on a handful of runtime primitives that the
  optimiser must not touch: constant-time comparison, selection and zeroing. Every algorithm is checked
  against official test vectors (NIST CAVP, Wycheproof) in `writ test`, and its contracts are verified
  like any other code. TLS comes after the primitives it builds on, so it moves to a later step.

## Templates, HTML, diff, mail

* **`std.template`**.
  * Syntax: `{{ name }}`, `{{ for item in items }}...{{ end }}`, `{{ if x }}...{{ end }}`, plus a few
    filters.
  * The data is any `ToData` value, typically a record.
  * `Template.html(text)` escapes **by context**, as Go's `html/template` does: HTML text, attributes,
    URLs and JavaScript strings. `Template.text(text)` escapes nothing.
  * Errors include the line, and so do missing fields.
* **`std.html`** has `Html.escape` and `Html.unescape` (P1), and a tolerant parser into a tree (P2).
* **`std.diff`**.
  * `Diff.lines(old, new) -> List<Diff.Edit>` (Myers), `Diff.unified(old, new, context: 3) -> String`.
  * `Diff.ratio` for similarity, as Python's `difflib.SequenceMatcher`.
* **`std.mail`** (P2).
  * `Mail.Message` with text, HTML and attachments; `Mail.parse(bytes)`; address parsing.
  * `Mail.send(net, Mail.Smtp { host, port, auth, tls }, message)`.
* **`std.compress` and `std.archive`**. They work on whole values:
  * `Gzip.compress(bytes, level:)` and `Gzip.decompress(bytes, max_size:) -> Result<Bytes, ...>`.
    `max_size` is required, against decompression bombs.
  * `Zip.read(bytes) -> Result<List<Zip.Entry>, ...>` refuses entries whose paths escape the archive
    ("zip slip").
  * `Tar.write(entries)`.

## SQL

SQLite comes with the runtime, so a program gets a real SQL database with no server and no package.

```writ
impl Sql.Write
    pub extern fn execute(self, sql: String, params: List<Data>) -> Result<Int, Sql.Error>
        intent "Run a statement; the number of rows changed."
    pub extern fn transaction<T, E>(self, body: fn(Sql.Write) -> Result<T, E>) -> Result<T, Sql.Failure<E>>
        intent "Commit if body returns Ok, roll back otherwise."
    pub extern fn read_only(self) -> Sql.Read
end impl

impl Sql.Read
    pub extern fn query<Row: FromData>(self, sql: String, params: List<Data>) -> Result<List<Row>, Sql.Error>
    pub extern fn query_one<Row: FromData>(self, sql: String, params: List<Data>) -> Result<Option<Row>, Sql.Error>
end impl
```

* **Queries are text with `?` parameters.** There is no string concatenation API, so injection needs
  deliberate effort.
* **Typed rows.** Rows decode into records through `FromData`, so a column with a bad value fails with
  the column name.
* **Transactions are scoped by a closure.** The transaction's capability cannot outlive it (Q29), so no
  transaction is left open by mistake.
* **Migrations.** `Sql.migrate(db, migrations: List<Sql.Migration>)` applies numbered migrations once,
  in a transaction.
* **Opening a database.** `main` asks for `Sql.Write`, and the runtime opens the database named by
  `WRIT_SQL`, default `./data.sqlite`. Tests get a fresh in-memory SQLite.
* **PostgreSQL** (P2) uses the same `Sql.Read` and `Sql.Write` API, over its own wire protocol
  implemented in Writ.

`std.db` (typed key-value tables, D081) stays the verifiable, simple store. `std.sql` is for real queries.

## Concurrency

Writ has no `async`/`await` (non-goal) and no threads in user code for now (codegen Q19). The runtime
provides concurrency in two forms.

1. **Inside the runtime.** `Http.serve` and `Grpc.serve` run each request as a lightweight task (a fiber).
   A capability call (a database read, an outbound request) suspends the fiber instead of blocking. The
   handler is ordinary sequential Writ. Values are immutable, so requests cannot race on data.
2. **In user code, structured, through `Tasks`** (Q27):

   ```writ
   impl Tasks
       pub extern fn all<T>(self, jobs: List<fn() -> T>) -> List<T>
           ensures result.len() == jobs.len()
           intent "Run the jobs concurrently and wait for every result, in order."
       pub extern fn first<T>(self, jobs: List<fn() -> T>) -> T
           requires jobs.len() > 0
           intent "Run the jobs concurrently; the first result wins and the others are cancelled."
       pub extern fn within<T>(self, limit: Time.Duration, job: fn() -> T) -> Option<T>
           intent "None if job does not finish in time; it is then cancelled."
   end impl
   ```

   * A job is a closure, and it may capture capabilities.
   * No task outlives the call that started it, so there are no leaked goroutines.
   * Channels (`Tasks.Channel`) are P2, as a scoped capability.
   * The `Tasks` test fake runs jobs one after the other, in an order chosen by the seed. A test is
     reproducible, and `--seed` explores other orders.

```mermaid
flowchart TB
    serve[Http.serve] -->|one fiber per request| h1[handler] & h2[handler] & h3[handler]
    h1 -->|db.get suspends| rt[runtime I/O loop]
    rt -->|result ready| h1
    h2 --> all["tasks.all([fetch a, fetch b])"]
    all --> a[job a] & b[job b]
    a & b -->|both done| h2
```

**Memory.** Codegen recommends reference counts that are not atomic (Q19 A). That holds if all fibers of
a process run on **one OS thread** per heap. Scaling then uses either several processes behind the
listener (`SO_REUSEPORT`) or isolated workers with their own heaps (Q28). Values captured by handlers are
immutable, so each worker can copy them once at start-up.

## `std.testing`

Tests are already `test` blocks with fakes (D055). `std.testing` adds:

| Helper | What it does |
|---|---|
| `expect_equal(actual, expected)` | A failure shows a structured diff of the two values, through `ToData` and `std.diff`. |
| `Golden.check(fs, name, value)` | Compares with `testdata/<name>.golden`. `writ test --update-golden` rewrites the files. |
| `Gen<T>` | Custom generators for `writ test --properties`, when refinements are not enough. |
| Fake controls | `clock.advance(d)`, `net.stub(url, response)`, `process.stub`, `console.feed(text)`, `log.entries()`, `env.set`. Test-only (E0404). |
| `Http.Test.client(app)`, `Grpc.Test.client(server)` | In-memory clients, with no sockets. |
| `Tls.insecure_for_tests()` | Test-only. |

Benchmarks (`writ bench`) are tooling, not `std`. They are left for later.

---

## Implementation

| Layer | In Writ | Native (runtime) |
|---|---|---|
| Text, collections algorithms, time arithmetic, formats (JSON, YAML, TOML, INI, CSV, XML), URL, router, middleware, templates, diff, CLI, protobuf wire format | Yes: reviewable, verified, content-hashed | – |
| `String`, `List`, `Map`, `Bytes` primitives; number formatting | – | Yes, for speed and memory layout |
| Regex engine | Yes (compiled to an automaton) | Possibly, later, for speed |
| Crypto, TLS | Yes (Q30) | Constant-time primitives only |
| Compression | Yes | – |
| SQL database | Yes: a SQLite-compatible engine, a large project (Q30) | – |
| HTTP/1.1, HTTP/2 framing | Yes | The I/O loop and fibers are native |
| Time zone data, Unicode tables | Generated Writ data | – |

* Only what a program reaches is compiled. Lowering already emits only reachable functions, so
  batteries do not make every binary heavy.
* No native library: everything above the primitives is Writ code (Q30), reviewed and verified like user
  code. Until the SQL engine exists, `Db.Table` (D081) is the embedded store.
* In `writ test`, the interpreter implements the `extern fn`s first. Compiled programs get them as the
  runtime grows (codegen prototype steps 3 and 4).

## Delivery roadmap

Iteration 15 is the Cranelift prototype. The standard library work interleaves with code generation: an
API ships in the interpreter (`writ test`) first, and in compiled programs once the runtime has the
values it needs (strings, lists, records).

```mermaid
flowchart LR
    P0a[S1: Console, Env, text, math, Bytes, encoding] --> P0b[S2: Data model + JSON, time, Log]
    P0b --> P0c[S3: Url, HTTP client, HTTP server + router + middleware, testing]
    P0c --> P1a[S4: YAML, TOML, INI, CSV, regex, unicode, cli]
    P1a --> P1b[S5: crypto, TLS, uuid, compress, archive, SQLite, templates, diff, process, tasks]
    P1b --> P2a[S6: protobuf, HTTP/2, gRPC]
    P2a --> P2b[S7: XML, CBOR, mail, websocket, sockets, Postgres, metrics, decimal/ratio extras]
```

| Step | Iterations (estimate) | Tier | Contents | Depends on |
|---|---|---|---|---|
| S1 | 16 | P0 | `Console`, `Env` + exit codes, `std.text` (case, slugify, humanize), `std.math`, `Bytes`, `std.encoding`, `Int`/`Float` methods; reorganise `std.sys` (Q31); algorithms A1 | – |
| S2 | 17 | P0 | `Data`, automatic `ToData`/`FromData` (compiler support), `std.json`, `std.time` with tzdata, `std.log`, `std.resilience`, `std.cache`; algorithms A2 | Q23, Q39 |
| S3 | 18–19 | P0 | `Url` with IDNA, HTTP/1.1 client and server, router, middleware, cookies, static files, `std.testing`, gzip and zstd | S2; runtime fibers for real serving (Q27, Q28) |
| S4 | 20 | P1 | YAML (with comment-keeping edits), TOML, INI, CSV, JSONC, `std.regex`, `std.unicode`, `std.cli`, `std.term`, `std.config`, `std.schema`, `std.semver`, `std.id`, `std.path`, `std.glob`, more `Fs`; algorithms A3 | S2; Q25 for help text |
| S5 | 21–22 | P1 | `std.crypto` (hashes, HMAC, AEAD, signatures, in Writ), `std.jose`, `std.compress` (all formats), `std.markdown`, `std.html`, `std.metrics`, `std.trace`, `std.websocket`; algorithms A4; `std.archive`, `std.template`, `std.diff`, `std.process`, `std.tasks`, `std.decimal`, `std.stats`, `std.collections` additions | constant-time primitives in the runtime |
| S6 | 23–25 | P1/P2 | `std.tls` (in Writ), `std.proto` + `writ proto gen`, HTTP/2, `std.grpc` server and client, health, reflection | S5 crypto |
| S7 | 26+ | P2 | `std.sql` (SQLite-compatible engine in Writ, Postgres and MySQL clients, migrations), `std.xml`, `std.cbor`, `std.msgpack`, `std.mail`, TCP/UDP sockets, `std.redis`, `std.queue`, `std.objectstore`, `std.oauth`, `std.i18n`, `std.graphql`, `std.xlsx`, `std.system`, `std.ratio`; algorithms A5 | Q29 scoped capabilities or resource types |
| S8 | later | P3 | `std.pdf`, `std.ssh`, full-screen TUI, Kafka, HTTP/3, syntax highlighting; algorithms A6 | – |

## Questions

| # | Question | Options | Recommended |
|---|----------|---------|-------------|
| Q23 | How do typed values become JSON, YAML, etc., without macros? | **A.** Only the dynamic `Data` tree; users convert by hand. **B.** `Data` plus `ToData`/`FromData` implemented automatically by the compiler for every record and enum (structural), overridable by a hand-written `impl`. **C.** Hand-written `impl`s only. | **Answered (Simon):** B. |
| Q24 | Field renames (`userId`) without attributes | **A.** Whole-document key styles (`Data.Keys.Camel`) plus a hand-written `impl` for exceptions. **B.** Add attribute syntax (`@data(name: "userId")`). | **Answered (Simon):** B, attributes. |
| Q25 | Field-level `intent` in records | **A.** Allow `intent "..."` after a field, used by CLI help, API docs and JSON Schema. **B.** No; descriptions live elsewhere. | **Answered (Simon):** A. |
| Q26 | Protobuf source of truth | **A.** `.proto` files; `writ proto gen` writes Writ code that is committed. **B.** Writ records as the schema, with field numbers (needs attributes). **C.** Import `.proto` at build time (`use proto "..."`, new syntax). | **Answered (Simon):** A. |
| Q27 | Concurrency in user code | **A.** None: only the runtime runs requests concurrently. **B.** A `Tasks` capability with structured `all`, `first` and `within`, on runtime fibers. **C.** `async`/`await`. | **Answered (Simon):** B; closures stored in a router are not storing a capability. |
| Q28 | Threads and memory for servers (extends codegen Q19) | **A.** One OS thread per process, fibers on it, scale with processes. **B.** Worker isolates with their own heaps; immutable captured values copied per worker. **C.** Atomic counts and a shared heap. | **Answered (Simon):** A, then B. |
| Q29 | Streaming and handles before linear types | **A.** Fold-style APIs (`fold_lines`, `fold_chunks`). **B.** Scoped capabilities: a handle passed to a closure that cannot return or store it (a new E04xx rule). **C.** Wait for linear resource types. | **Answered (Simon):** A and B now, C later. |
| Q30 | Native code inside `std` | **A.** Vetted libraries in the runtime for crypto, TLS, compression and SQLite, each with a decision line. **B.** Everything written in Writ. | **Answered (Simon):** B, everything in Writ, on constant-time runtime primitives. |
| Q31 | Layout of the existing `std.sys` | **A.** One module per topic (`std.fs`, `std.http`, `std.time`, `std.random`). `std.sys` re-exports them for a while, then goes, with a `writ fix` rewrite. **B.** Keep the capabilities in `std.sys`. | **Answered (Simon):** A. |
| Q32 | Printing | **A.** A `Console` capability. **B.** An ambient `print`. | **Answered (Simon):** A. |
| Q33 | Arguments, environment and exit status | **A.** From the `Env` capability; `main` returns `Result` or `Env.Exit`. **B.** Arguments as a non-capability parameter of `main` (revises D056). | **Answered (Simon):** A. |
| Q34 | Packages | **A.** None, ever. **B.** Content-addressed, vendored, capability-confined, no version solver, no build scripts. **C.** A conventional registry with semver ranges. | **Answered (Simon):** B. |
| Q35 | `Net.Response.body`: `String` or `Bytes`? | **A.** Change to `Bytes` with `text()` and `json<T>()`, rewritten by `writ fix`. **B.** Keep `String`; add `Http.Response` with `Bytes`. | **Answered (Simon):** A, `Bytes` everywhere. |
| Q36 | A compact binary format | **A.** CBOR (RFC 8949). **B.** MessagePack. **C.** None besides protobuf. | **Answered (Simon):** A, as P2. |
| Q37 | Are the `ensures` of `std`'s `extern fn`s checked at runtime? | **A.** In `writ test`, not in compiled programs. **B.** Never: they are trusted facts for `writ verify`. **C.** Always. | **Answered (Simon):** A. |
| Q38 | HTTP handler shape | **A.** `fn(Http.Request) -> Http.Response`, with `Http.respond(result)` for handlers that return `Result<Http.Response, Http.Problem>`. **B.** Handlers return `Result` directly. | **Answered (Simon):** A. |
| Q39 | Time zone data | **A.** Embed IANA tzdata in programs that use zones. **B.** Read the system's `/usr/share/zoneinfo`. | **Answered (Simon):** A. |
| Q40 | Regex engine | **A.** Linear time (RE2: no backreferences, no look-around). **B.** Backtracking (PCRE features). | **Answered (Simon):** A. |
| Q48 | msgpack besides CBOR (revisits Q36) | **A.** Both, as P2. **B.** CBOR only. | **A**: msgpack has more users (msgpackr, Redis, Fluentd); both map onto `Data`, so the second costs little. |
| Q49 | Network database and queue clients | **A.** Open, documented protocols in `std`, in Writ: Postgres, MySQL, Redis (RESP 3), AMQP 0-9-1, MQTT 5, NATS (P2); Kafka later (P3). **B.** Packages. | **A**: drivers are the biggest gap in both Python's and Go's `std`, and the protocols are stable. |
| Q50 | Cloud storage | **A.** An S3-compatible client (`std.objectstore`); other vendor SDKs stay out. **B.** No cloud code at all. | **A**: the S3 API is the de facto standard (S3, R2, MinIO, GCS interoperability), and boto3 is PyPI's #1 package. |
| Q51 | GraphQL | **A.** `std.graphql` (P2): parser, schema, execution, server. **B.** A package. | **A**: `graphql` has 79M weekly downloads on npm and gqlgen is a top-100 Go module. |
| Q52 | Office documents | **A.** `std.xlsx` (P2) and `std.pdf` (P3: generate, extract text); Word and PowerPoint out. **B.** None. | **A**: spreadsheets and PDFs are everyday business I/O; Word and PowerPoint formats are much larger for less use. |
| Q53 | ORM | **A.** No ORM: typed rows into records, a query builder (`Sql.Query`) and migrations. **B.** An ORM. | **A**: SQL stays visible to reviewers; records already give the mapping. |
| Q54 | Terminal UI | **A.** `std.term` widgets and prompts (P1); full-screen, Elm-style TUI later (P3). **B.** Prompts only. | **A**: bubbletea and ink show demand; the widgets come first. |

### Points that touch existing decisions

* **D052 (no capability stored in data).** Routers and middleware store closures that capture
  capabilities. D052 already allows the capture. Q27 asks to confirm that storing such a closure in a
  record (the router) is acceptable: yes (Q27).
* **D055 / D091 (fakes).** The table of fakes extends them to every new capability. The new test-only
  controls follow E0404.
* **D056 (`main` takes only capabilities).** It is kept: arguments come from `Env` (Q33). `main` may also
  return `Env.Exit`, which extends E0403's list.
* **D069 (`Clock.now() -> Int`).** It is kept; `instant()` is added beside it.
* **D081 (`Net.get`/`post`, `String` paths, `Db.Table`).** Kept, except that response bodies become
  `Bytes` (Q35). `Http` is a separate, fuller API.
* **Codegen Q19 (non-atomic counts).** Q28 shows that it is compatible with a production HTTP server, if
  fibers share one thread per heap.

# Design: the `Fs`, `Db` and `Net` capabilities

Status: **implemented with the recommended answers** (D081, Provisional), waiting for Simon's
confirmation of Q11–Q16 at the end. `Clock` and `Random` already have methods (D069).

## What we already have

* A capability is a type that implements `Capability`. Only `std` declares them (D051).
* A capability travels only through parameters, never inside data (D052). So a function's signature lists
  every effect it can have, and `writ caps` reports them.
* `main` asks for the capabilities the program needs (D056). Tests ask for theirs and get deterministic
  fakes (D055).

```mermaid
flowchart LR
    runtime[runtime] -->|creates only what main asks for| main["main(fs: Fs, db: Db.Write, net: Net)"]
    main -->|passes a capability down| f["load_config(fs: Fs)"]
    main --> g["save_order(db: Db.Write)"]
    test["test 'x'(db: Db.Write)"] -->|fake: in-memory| g
```

## Principles for the three APIs

1. **Whole-value operations first.** Read a whole file, run one query, make one request. No handles
   (open files, connections, transactions) until the memory model exists (M8). Handles need resource
   (linear) types to be closed exactly once.
2. **Every operation can fail, and says how.** Each method returns `Result<T, X.Error>`. `X.Error` is an
   enum in `std`, so callers `match` on it and the exhaustiveness check helps.
3. **No contracts about the outside world.** Other processes share files, databases and the network, so
   an `ensures` such as "after `write`, `read` returns the same text" would be false. The methods state
   their preconditions only.
4. **Least authority.** A read-only capability for each one that can write, like `Db.Read` and
   `Db.Write`, so a signature shows what is only read.
5. **Fakes are simple and deterministic.** An in-memory tree for `Fs`, in-memory tables for `Db`, and
   recorded responses for `Net`.

## Proposed API

```text
impl Fs
    read(self, path: String) -> Result<String, Fs.Error>
    write(self, path: String, text: String) -> Result<Unit, Fs.Error>
    list(self, dir: String) -> Result<List<String>, Fs.Error>
    remove(self, path: String) -> Result<Unit, Fs.Error>
    read_only(self) -> Fs.Read                     note "attenuation: give a callee less"
end impl

enum Fs.Error: NotFound { path }  PermissionDenied { path }  NotText { path }  Other { message }

impl Net
    get(self, url: String, timeout_ms: Int where > 0) -> Result<Net.Response, Net.Error>
    post(self, url: String, body: String, timeout_ms: Int where > 0) -> Result<Net.Response, Net.Error>
end impl

record Net.Response: status: Int where 100..600, body: String
enum Net.Error: Timeout  Unreachable { message }  InvalidUrl { url }

impl<K, V> Db.Table<K, V>          note "typed key-value tables (Q3)"
    get(self, db: Db.Read, key: K) -> Result<Option<V>, Db.Error>
    put(self, db: Db.Write, key: K, value: V) -> Result<Unit, Db.Error>
    delete(self, db: Db.Write, key: K) -> Result<Unit, Db.Error>
    scan(self, db: Db.Read) -> Result<List<V>, Db.Error>
end impl
```

`Db.Error` stops being an extern type and becomes an enum: `Unavailable`, `Conflict` and
`Other { message }`.

## Questions

| # | Question | Options | Recommended |
|---|----------|---------|-------------|
| Q11 | Split `Fs` like `Db`? | **A.** `Fs.Read` and `Fs` (read and write), with `fs.read_only()` to attenuate. **B.** One `Fs`. **C.** A and B, plus `fs.within(dir)`, which limits a capability to a directory. | **C**: scoping to a directory is the most common way to grant less, and it costs one method. |
| Q12 | Paths: `String` or a `Path` type? | **A.** `String`. **B.** A `Path` record with `join`, `parent` and refinements. | **A** for now. `Path` can come later without breaking calls if it is an alias at first. |
| Q13 | What is a database query? | **A.** SQL text with parameters (`db.query(sql:, params:)`), returning rows. **B.** Typed key-value tables (`Db.Table<K, V>`), above. **C.** Both: B now, A later as another capability. | **C**: B is typed, verifiable (a table is a map) and trivially faked; SQL cannot be checked. |
| Q14 | `Net` timeouts | **A.** A required `timeout_ms` on each call. **B.** A default timeout in the runtime. | **A**: a hidden default is the kind of thing reviewers miss. |
| Q15 | How do tests control fakes? | **A.** Fakes start empty; tests set them up with the normal API (`fs.write(...)`, `table.put(...)`). **B.** Test-only methods, such as `net.stub(url:, response:)`, only callable in `test` blocks. | **A** for `Fs` and `Db`, **B** for `Net` only: there is no normal API that sets a response. |
| Q16 | Can a function return a capability (attenuation)? | **A.** Yes, but only as a result type, never stored (D052 unchanged). **B.** No: attenuate with methods only at call sites. | **A**: `fs.within("data")` needs it, and it keeps D052's guarantee. |

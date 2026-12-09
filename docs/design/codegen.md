# Design: code generation and the memory model (M8)

Status: **proposal**, for Simon's review before any dependency is added (Iteration 13). Questions are at
the end.

## Goals

1. **Same meaning as `writ test`.** The interpreter is the reference semantics. Compiled code must agree with
   it, including contract failures, integer precision and float rounding.
2. **Fast debug builds first.** Use Cranelift, which compiles quickly; LLVM can come later for release
   builds.
3. **Proofs pay off at runtime.** A check that `writ verify` proved is not compiled, as `writ test --verified`
   already skips it (D064).
4. **Recompile only what changed.** Compiled code is cached by declaration hash (D087).

## Pipeline

```mermaid
flowchart LR
    src[source] --> check[parse, resolve, type check]
    check --> verify[writ verify: proved obligations]
    check --> ir[Writ IR: typed, monomorphised, explicit checks]
    verify -->|drop proved checks| ir
    ir --> clif[Cranelift IR]
    clif --> jit[JIT: writ run / writ test --compiled]
    clif --> obj[object file + runtime: writ build]
```

The **Writ IR** sits between the AST and Cranelift. It is a small typed language where everything implicit
becomes explicit:

* the contract checks that remain after verification;
* `old(e)` evaluated on entry;
* reference-count operations;
* copies made before an in-place update.

It is also where differential testing happens: the interpreter and the compiled code run the same tests and
property cases, and must agree.

## Memory model

Writ values are **immutable**, and only `var` bindings, `var` parameters and `var self` can change, by being
replaced. So a value can never refer to itself: every value is built from values that already exist. That
makes plain **reference counting complete**: there are no cycles, and no tracing collector is needed.

```mermaid
flowchart TD
    v[value] --> small{fits in a register?}
    small -->|Int in its proved range, Bool, Float, unit variants| reg[unboxed, no count]
    small -->|String, List, Map, records, enums with payloads, closures| heap[heap cell: count + payload]
    heap --> unique{count == 1 when updated?}
    unique -->|yes| inplace[update in place: push, with, field assignment]
    unique -->|no| copy[copy, then update]
```

* **Counts are not atomic.** Writ has no threads yet. Concurrency would bring its own design (Q19).
* **Updates in place when unique** (as in Koka's Perceus and Lean). `out = out.push(x)` in a loop is then
  linear, not quadratic, though the semantics stay immutable.
* **`var` parameters** are passed by reference to the caller's slot: the callee replaces the value, and the
  caller sees it when the call returns (D054).
* **Capabilities** are pointers to runtime services, created by the runtime for `main` (D056). A narrowed
  capability (`fs.within(dir)`) is a new service object with the narrower scope.
* **Resource types** (file handles, connections, transactions) are not needed while the I/O APIs work on
  whole values (D081). When they come, they will be linear: used exactly once, closed explicitly, and checked
  by the type checker. Reference counting never frees a resource silently.

## Values

| Writ type | Representation |
|-----------|----------------|
| `Int` | When its refinement fits in 64 bits (`Int where 0..65_536`, proved or checked on entry), an `i64`. Otherwise a tagged word: a 63-bit integer, or a pointer to a big integer on overflow (D057). |
| `Bool`, `Float` | `i8`, `f64` (IEEE, as at runtime and in the verifier) |
| `String` | counted, immutable UTF-8 buffer |
| `List<T>` | counted vector, updated in place when unique |
| `Map<K, V>` | counted hash map (insertion order kept, as in the interpreter) |
| record | counted cell with the fields in declaration order; no cell for a record of one register-sized field |
| enum | unit variants as a tag; others as a counted cell with a tag |
| `fn(T) -> U` | counted closure: code pointer + captured values |
| capability | pointer to a runtime service |

**Generics are monomorphised**: each instantiation is compiled separately, as the verifier already does for
datatypes (D072). Code is larger but simpler and faster, and Cranelift compiles quickly.

## Contracts at runtime

A failed check (`requires`, `ensures`, a refinement, an invariant, `assert`, `unwrap` on `None`) stops the
program with the same message `writ test` prints, and the source location. It is not a `Result`: a broken
contract is a bug, not an outcome to handle (Q20).

## Prototype plan

1. Writ IR for `Int`/`Bool` functions, `if`, `match` on literals, loops and calls; `Int` as `i64` with an
   overflow trap for now.
2. Cranelift JIT behind `writ test --compiled`. It runs the same tests as the interpreter and must agree on
   every example.
3. Records, enums and `String` with reference counting, plus the runtime library (allocation, counts,
   strings, lists).
4. `writ build`: object files, linked with the runtime into an executable, with `main` and real capabilities.

Dependencies: `cranelift-codegen`, `cranelift-frontend`, `cranelift-module`, `cranelift-jit` and
`cranelift-native`. These are the first large ones, and need a line in `docs/DECISIONS.md` each, once Simon
approves.

## Questions

| # | Question | Options | Recommended |
|---|----------|---------|-------------|
| Q18 | Unbounded `Int` | **A.** Tagged word, with a big integer on overflow (exact, as the interpreter). **B.** `i64` that traps on overflow (simple and fast; differs from the interpreter beyond 64 bits). | **A**, with `i64` wherever the refinement fits: exact everywhere, fast where it matters. |
| Q19 | Threads | **A.** None for now: non-atomic counts. **B.** Plan for them now: atomic counts, or per-thread heaps. | **A**: concurrency deserves its own design (structured, through capabilities). |
| Q20 | A failed contract at runtime | **A.** Stop the program with the message and location. **B.** Turn it into an error value the caller can handle. | **A**: a contract failure is a bug; the reviewer reads the contracts, not error handling for them. |
| Q21 | Generics | **A.** Monomorphise. **B.** One compiled body over boxed values. | **A**: matches the verifier; Cranelift keeps builds fast despite larger code. |
| Q22 | Add Cranelift and start the prototype (steps 1–2)? | Yes / not yet | Yes, after this note is reviewed. |

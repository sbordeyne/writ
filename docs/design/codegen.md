# Design: code generation and the memory model (M8)

Status: **in progress.** Simon approved Cranelift first, with LLVM as an optional later backend chosen by
`writ build --compiler cranelift|llvm` (Q22, D095). Iteration 15 built prototype steps 1, 2 and the core of
4 (see [Where it stands](#where-it-stands)). Questions are at the end.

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
    ir --> clif[Cranelift]
    ir --> llvm[LLVM IR text, clang -O2]
    clif --> obj[object file]
    llvm --> obj
    obj --> link[cc: link with runtime.c]
    link --> exe[writ build: executable running main]
    link --> tests[writ test --compiled: one process per test]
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
| `Int` | A tagged word: `n << 1` for a 63-bit integer, or a counted big integer's address plus 1 (D110). Later, a plain `i64` where a refinement proves it fits. |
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

1. ✅ Writ IR for `Int`/`Bool` functions, `if`, `match` on literals, loops and calls; `Int` as `i64` with an
   overflow failure for now (D097).
2. ✅ `writ test --compiled`. It runs the same tests as the interpreter and must agree: a differential fuzzer
   checks it. Built ahead of time and run one process per test, rather than in a JIT: it tests the same
   path as `writ build`, and needs no `cranelift-jit`.
3. ✅ Records, enums and `String` with reference counting, plus the runtime library (allocation, counts,
   strings, lists) (D108); exact `Int` (D110); lambdas, generic functions, `var` parameters,
   interfaces, `Map` and in-place `push` (D111). Next: in-place `with` and `Map.insert`.
4. ✅ `writ build`: object files, linked with the runtime into an executable running `main`, with
   `Console`, `Env`, `Clock` and `Random`. `Fs` and `Net` come next.
5. ✅ LLVM behind `--compiler llvm`, compiling the same Writ IR (D130): LLVM IR text, compiled by clang.

Dependencies: `cranelift-codegen`, `cranelift-frontend`, `cranelift-module`, `cranelift-object` and
`cranelift-native` (D095).

## Where it stands

```mermaid
flowchart LR
    ast[checked AST] --> lower[lower.rs: AST to Writ IR]
    lower -->|construct not supported| e0600[E0600, or a skipped test]
    lower --> ir[ir.rs: Writ IR]
    ir --> clif[clif.rs: Cranelift]
    ir --> llvm[llvm.rs: LLVM IR text]
    llvm --> clang[clang -O2]
    clif --> o[program.o]
    clang --> o
    rt[runtime.c: messages, entry point] --> cc[cc]
    o --> cc
    cc --> exe[executable]
```

* **Compiled:** `Int` (exact), `Float`, `Bool`, `Unit`, `String`, records, enums, `List`, `Map`,
  function values and capabilities: contracts (`requires`, `ensures`, `old`), refinements on
  parameters, results, fields and `let`s, record invariants, `if`, `match` with nested patterns and
  guards, loops, `?`, methods, `var` parameters and `var self`, interfaces, lambdas, generic functions
  and types, constants and recursion (D098, D108, D110, D111), and every capability, with their fakes
  in tests (D112, D114, D121, D127).
* **Memory:** reference counting, inserted by the backend from one ownership rule; the test runtime
  checks that every passing compiled test frees everything it allocated.
* **Same behaviour as `writ test`:** every check the interpreter runs is compiled, in the same order, with
  the same message and location. Floats print as the interpreter prints them; NaN fails `cannot compare`;
  calls nested deeper than 2,000 fail. `Int` is exact, as in the interpreter (D110).
* **Proofs pay off:** `writ build --verified` and `writ test --compiled --verified` leave proved checks out.
* **Speed:** a Collatz loop runs about 220 times faster compiled than interpreted (132 million iterations
  in about 0.46 s with Cranelift and 0.35 s with LLVM; 0.22 s when `Int` was 64 bits). The LLVM backend
  is as fast or faster on every benchmark (D130).
* **In place:** `push`, `Map.insert`, `Set.insert`, `with` and field assignment update a value nobody else
  holds (D111, D115, D118); the backend releases temporaries after their last read so values become
  unique again.
* **Two backends:** Cranelift by default, LLVM with `--compiler llvm`; both pass the same fixtures.
* **Next:** faster runtime paths (heaps and sorted maps spend their time in the C runtime).

## Questions

| # | Question | Options | Recommended |
|---|----------|---------|-------------|
| Q18 | Unbounded `Int` | **A.** Tagged word, with a big integer on overflow (exact, as the interpreter). **B.** `i64` that traps on overflow (simple and fast; differs from the interpreter beyond 64 bits). | **Answered (Simon):** A, exact, with `i64` wherever a refinement proves it fits. Comes with heap values; until then D097. |
| Q19 | Threads | **A.** None for now: non-atomic counts. **B.** Plan for them now: atomic counts, or per-thread heaps. | **Answered (Simon, via Q28):** A, non-atomic counts; one thread per heap, worker isolates later. |
| Q20 | A failed contract at runtime | **A.** Stop the program with the message and location. **B.** Turn it into an error value the caller can handle. | **Adopted (default):** A. |
| Q21 | Generics | **A.** Monomorphise. **B.** One compiled body over boxed values. | **Adopted (default):** A. |
| Q22 | Add Cranelift and start the prototype (steps 1–2)? | Yes / not yet | **Answered (Simon):** yes, Cranelift first, LLVM later behind `--compiler` (D095). |

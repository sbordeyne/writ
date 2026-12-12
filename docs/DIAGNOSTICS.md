# Semantic diagnostics

Syntax diagnostics (`E00xx`, `E01xx`) are listed in [GRAMMAR.md §5](../GRAMMAR.md). This file lists the
codes reported after parsing. Codes are stable and never reused.

Name resolution only runs on a file without syntax errors, so a typo never causes a cascade of bogus
"unknown name" errors.

```mermaid
flowchart LR
    src[source files] --> parse
    std[std stubs] --> parse
    parse -->|syntax errors| report
    parse -->|clean AST| items[collect items per module]
    items --> scope[build each module's scope: prelude, own items, imports]
    scope --> walk[walk bodies and resolve every name]
    walk --> types[type check bodies against signatures]
    types --> report[diagnostics + resolution side table + typed holes]
```

Type checking only runs on a module that resolved without errors. Its signatures are still used by the
modules that import it.

## Name resolution (M1)

| Code | Severity | Rule | Fix provided |
|------|----------|------|--------------|
| `E0200` | error | Unknown name: a value, constructor, record field, variant, or an item of a module. Also a private item used from another module, and `self` outside a method or record invariant. | replace with the closest name in scope, when exactly one is close |
| `E0201` | error | A binding shadows a name already visible: a variable, parameter, function, constant or import. Writ has no shadowing, even in nested blocks. | – |
| `E0202` | error | Unknown type | replace with the closest type in scope, when exactly one is close |
| `E0203` | error | Conflicting or ambiguous name: an import that clashes with a declaration or with another import, or an unqualified pattern constructor that is a variant of several enums in scope | – |
| `E0204` | error | Unknown module, in a `use` or as a path prefix | replace with the closest module, when exactly one is close |
| `E0205` | error | Duplicate definition in one scope: two items, two fields of a record or variant | – |
| `E0206` | error | Assignment, `var self` call or `var` argument, inside a lambda, changing a variable the lambda captured: the lambda has its own copy, so the change is lost | – |
| `W0200` | warning | Unused import | remove the `use` line |
| `W0201` | warning | Unused variable: `let`, `var`, a `for` variable or a pattern binding. Parameters are part of a signature and are never reported. | replace a pattern or loop binding with `_`; a `let` has no automatic fix, since removing it could drop a side effect |
| `W0202` | warning | A statement calls a function that only computes its result (no `var self` or `var` parameter, no capability, no function parameter) and drops it: `xs.push(1)` does not change `xs`. | – (keep the result, e.g. `xs = xs.push(1)`, or remove the call) |

Warnings do not fail `writ check` unless `--deny-warnings` is given.

## Type checking (M2)

| Code | Severity | Rule | Fix provided |
|------|----------|------|--------------|
| `E0300` | error | Mismatched types, including a contract (`requires`, `ensures`, `invariant`, `assert`) that is not `Bool`, a pattern of the wrong type, and a `for` over something that is not a `List` or a range | – |
| `E0301` | error | No such field: field access or `with` on a record that lacks it | replace with the closest field; add `()` when the name is a method |
| `E0302` | error | Missing fields: a record literal must set every field; a record pattern lists every field or ends with `..` | add the missing fields as `?` holes; add `..` to a pattern |
| `E0303` | error | `match` is not exhaustive | add the missing `case ... then ?` arms |
| `E0304` | error | Wrong number of arguments: missing or extra arguments, or a method with a different arity than its interface | add the missing arguments as `?` holes |
| `E0305` | error | Unknown or repeated argument label | replace with the closest parameter name |
| `E0306` | error | `?` on something that is not a `Result` or `Option`, or in a function whose return type cannot carry the failure | – |
| `E0307` | error | No such method, or a method called on a type instead of a value | replace with the closest method name |
| `E0308` | error | Operator not defined for the operand type (`+` on `Bool`, `*` on `String`...) | – |
| `E0309` | error | Change through something that is not a `var`: an assignment, a `var self` method call, or an argument for a `var` parameter, on a `let` binding, a plain parameter, a constant, a temporary value, or `self` in a method without `var self` | `let` becomes `var`; a parameter gets `var`; `self` becomes `var self` |
| `E0310` | error | An `impl` of an interface lacks some of its methods | add the missing methods with `?` bodies |
| `E0311` | error | A method in an interface `impl` that the interface does not declare | – |
| `E0312` | error | Call of something that is not a function | – |
| `E0314` | error | The type of an unannotated `let` cannot be inferred (`let xs = List.empty()` with no later use that fixes the item type). Writ has no type arguments in expressions: annotate the binding. | – |
| `W0300` | warning | Unreachable `match` arm: the arms above already match every value it matches | – |
| `E0313` | error | A generic parameter's bound does not hold: the type given for `T: Show` does not implement `Show` (records, enums and lists implement `Ord` and `Eq` when their fields do) | – |
| `E0317` | error | An attribute other than `@data(name: "...")` on a record field, a second `@data`, or an argument other than a non-empty `name` | remove the attribute |
| `E0315` | error | A value given the type of an interface whose methods mention `Self` (`Ord`): such an interface relates values of one type, so it can only be a bound | write `fn f<T: Ord>(x: T)` |

Every fix that cannot know the right value inserts a typed hole `?`. `writ holes` then lists each hole with
the type it must have and the local values of exactly that type:

```text
$ writ holes main.writ
main.writ:12:9 ?todo: Int  (in scope: total, count)
```

### What the checker knows

* Signatures are mandatory, so each function is checked on its own. Inside a body, types flow both ways: an
  expected type is pushed into lambdas, list literals, `if` and `match`, and inference variables solve
  generic arguments and unannotated lambda parameters. Lambda arguments are checked after the other
  arguments, so `map(items: xs, transform: fn(x) do x * 2 end fn)` knows `x` from `xs`.
* Refinements are erased to their base type: `Money where >= 0` is checked as `Int`.
* A value whose type implements an interface can be passed where the interface is expected. There is no
  other subtyping.
* A function returning `Unit` ignores the value of its last expression.
* `match` exhaustiveness uses the usefulness algorithm (Maranget): nested patterns, records, `Bool` and
  literals are all taken into account, and each missing case is reported as a concrete pattern
  (`Some(false)`, `Pair { a: Green, b: false, .. }`). Guarded arms cover nothing. An arm that no value can
  reach is warning `W0300`.
* A value of a generic type `T: Show` can call the methods of `Show`, and can be passed where `Show` is
  expected. Bounds are checked once the function's inference is done.
* Refinements are type checked: in `T where > v` and `T where lo..hi`, the values have type `T`, and `T` must
  be ordered (a range needs `Int` or `Float`). A predicate (`where sorted`, `where between(low: 1, high: 9)`)
  is a function returning `Bool` whose first parameter is the refined value; the arguments fill the others.
* A `var` argument must have exactly the parameter's type (E0300, with a fix that annotates the binding), so the value written back always fits it (D068).
* A value changes only through a `var` binding or parameter, or through `self` in a `var self` method (D054). Calling a `var self` method or passing an argument to a `var` parameter needs such a place too.

## Capabilities (M3)

A capability is a type that implements the marker interface `Capability`: `Console` (`std.console`), `Env`
(`std.env`), `Db.Read`, `Db.Write` (`std.db`), `Fs` (`std.fs`), `Net` (`std.net`), `Clock` (`std.time`) and `Random`
(`std.random`). No Writ code can construct one, so a function can only use an
effect it receives as a parameter: its signature lists every effect it can have.

| Code | Severity | Rule | Fix provided |
|------|----------|------|--------------|
| `E0400` | error | A capability stored in a record field, an enum variant or a constant (also inside `List<...>` and other type arguments) | – |
| `E0401` | error | `impl Capability for ...` outside the standard library | – |
| `E0402` | error | A parameter of a `test` or of `main` that is not a capability: the runtime can only supply capabilities | – |
| `E0403` | error | `main` returns something other than `Unit`, `Result<Unit, E>` or `Env.Exit` | – |
| `E0404` | error | A test-only method (`Net.stub`, `Console.feed`, `Console.output`, `Console.errors`, `Env.set`, `Env.set_args`) called outside a `test` block | – |
| `E0500` | error | A `for` over a list whose invariant mentions the loop variable (an item): loop over positions instead | – |
| `W0400` | warning | A capability parameter that the function never uses. Not reported for methods of an interface `impl`, which keep the interface's parameters. | – |
| `W0500` | warning | A contract the SMT solver refuted (`writ check --verify`, and `writ lsp` on open and save), with a counterexample; its runtime check still runs | – |

## Native code (M8)

`writ build` compiles `main`, and `writ test --compiled` compiles tests, through Writ IR and Cranelift. Code the
backend cannot compile yet is an error for `writ build`; `writ test --compiled` skips the test instead, with
the same reason.

| Code | Severity | Rule | Fix provided |
|------|----------|------|--------------|
| `E0600` | error | `writ build` reached a construct the backend cannot compile yet: lambdas and function values, generic functions, `var` parameters and `var self` methods, `Map`, and the `Fs`, `Net` and `Db` capabilities (D108). | – |

Tests and `main` receive capabilities as parameters: `test "saves"(db: Db.Write) do` and
`pub fn main(net: Net, fs: Fs) -> Result<Unit, Error>`. The runtime creates only what they ask for; the
test runner passes deterministic fakes.

`writ caps file.writ [--json]` lists the capability parameters of every function, method and test, and for each one the calls it is passed to (`save: db: Db.Write (passed to log, store)`). Since
capabilities only travel through parameters, that list is also everything the function's callees can do.

## Scopes

* Every module implicitly sees the public items of `std.prelude`: `Int`, `Float`, `Bool`, `String`, `Unit`,
  `List`, `Option` (`Some`, `None`), `Result` (`Ok`, `Err`), and the refinement predicates `sorted` and
  `nonempty`. A module's own items and its imports override the prelude.
* A module sees all of its own items, public or not, including the variants of its own enums, unqualified.
* `use a.b.Item` imports one item. `use a.b` imports the module as `b`, so its items are written `b.Item`.
  Importing an enum does not import its variants: write `Enum.Variant`. In a `match` pattern, an
  unqualified variant is also looked up among the variants of every enum in scope.
* A nested type is written `Owner.Name` (`Db.Write`). Its owner must be declared in the same module.
* Members of values (`account.balance`, `items.len()`) depend on types and are checked by the type checker.

## Resolution output

`writ parse --json` adds a `"resolution"` object (or `null` when the file has syntax errors):

* `defs`: the module's declarations: items, variants, fields and methods, each with a stable `id`;
* `locals`: parameters, variables, pattern bindings and type parameters;
* `references`: every resolved name, with its span and the `id` it points to.

| Definition | `id` format | Example |
|------------|-------------|---------|
| Module-level item | `module::Name` | `bank::withdraw` |
| Variant, field, method | `module::Owner::name` | `bank::WithdrawError::AccountFrozen` |
| Local binding | `local:<byte offset>` | `local:812` |
| `result`, `old` in `ensures` | `builtin::name` | `builtin::result` |
| Module | its path | `std.collections` |

## Running tests (M4)

`writ test file.writ|dir` checks the files, and if none has an error, runs every `test` block. A test fails
when a contract is broken; the message names the promise and the place:

| Failure | Reported at |
|---------|-------------|
| `requires` violated | the call |
| argument breaks a parameter refinement (`n: Int where > 0`) | the call |
| `ensures` violated (`result`, `old(e)` available) | the `ensures` clause |
| result breaks the return type's refinement | the return type |
| record field breaks its refinement, invariant false after building or changing a record | the field or invariant |
| `assert` false, unfilled hole reached, `unwrap` on `None`/`Err`, division by zero | the expression |
| more than 10 million steps, or more than 2,000 nested calls | where it stopped |

Tests receive fake capabilities. `clock.now()` starts at 2024-01-01T00:00:00Z (in milliseconds) and advances
1 ms per reading; `random.int(low:, high:)` is seeded, so a test run is reproducible. `Fs` and `Db` have no
methods yet. A test that takes `Net` gets a fake that only answers URLs the test stubbed with `net.stub`.

### Properties

`writ test --properties [--cases N] [--seed N]` also calls every `pub fn` with generated inputs. Inputs
that break a parameter refinement or a `requires` are discarded, and generation aims at the constants in
those refinements and `requires` (boundaries such as `0`, `1`, `65_536`). A valid input must never make the
call fail: the function's `ensures` and result refinement, its callees' `requires`, `assert` and `unwrap`
must all hold. A failing input is shrunk (towards `0`, `""`, `[]`) before it is reported:

```text
property `abs_diff` ... FAILED
    main.writ:1:34: the result must satisfy `>= 0`, but it is -1 (with a: 0, b: 1)
```

An unbounded type parameter is tested at `Int`, and one input in twenty is an integer far beyond 64 bits.
An input that only runs into the interpreter's limits (step budget, recursion depth, a range too large to
iterate) is discarded rather than reported. Functions taking an interface, a function, an opaque `extern`
type or a bounded type parameter are skipped with the reason. The same seed reproduces the same run.

## Static verification (M5)

`writ verify file.writ|dir` proves contracts with an SMT solver (`z3` on the `PATH`, or `$WRIT_SMT`).
`--smt` prints the SMT-LIB instead. Each obligation is reported as proved, failed (with a counterexample),
unknown, or not verified because the function uses something the translation does not support yet.

```mermaid
flowchart LR
    fn[function] --> o1[result refinement]
    fn --> o2[each ensures]
    fn --> o3[each call: callee's requires and parameter refinements]
    o1 & o2 & o3 --> smt[SMT-LIB: assume parameter refinements, requires, callee contracts; assert NOT goal]
    smt --> z3{z3}
    z3 -->|unsat| proved
    z3 -->|sat| failed[failed + counterexample]
```

Supported so far:

* values of type `Int`, `Bool`, `String`, records, enums (generic ones included), `List`, interfaces and
  extern types;
* bodies made of `let`, `var`, assignment (to fields and `self` too), `if`, `match`, `while`, `for` over a
  range or a list, `break`, `continue`, `return`, `?`, `assert`, arithmetic (`/` and `%` truncate, as at
  runtime), string concatenation and f-strings, comparisons, logic, constants, calls and method calls;
* functions and methods (`self` or `var self`), with or without `var` parameters.

The types come from the type checker. The body is executed symbolically:

* A call is verified modularly: the callee's preconditions become obligations under the conditions that
  lead to the call, and its `ensures` and result refinement are assumed where those preconditions hold. A
  call that changes nothing is an uninterpreted function of its arguments, so `ledger.find(acct)` means the
  same in `requires` and in the body. This is how a recursive function such as `gcd` is proved.
* A `var` argument, or the receiver of a `var self` method, gets a fresh value after the call, described by
  the callee's `ensures`; `old(e)` is `e` on entry.
* A loop is cut at its `invariant` clauses. They must hold on entry and be preserved by one iteration from
  any state that satisfies them; after the loop, only the invariants and the negated condition are known.
  A loop without invariants is still sound, but nothing is known about the variables it changes. A
  `return` inside a loop must establish the postconditions where it happens (`ensures (return in a loop)`).
  The invariants must also hold at each `continue`; a `break` leaves the loop in the state it reached.
* An `assert` is an obligation, then a fact for the rest of the body. Every obligation only assumes the
  facts established before it: what follows (an `assert`, the facts after a loop) cannot prove it.
* An integer `/` or `%` must have a nonzero divisor (`nonzero divisor`), as the runtime stops otherwise.
* A proof is of partial correctness: loops and recursion are not proved to terminate.
* Records and non-generic enums are SMT datatypes: field access, record literals, `with`, variant values and
  `match` with constructor patterns are supported. A parameter's records are assumed valid (field
  refinements and invariants hold); building a record or variant is an obligation (`record invariants`).
  Counterexamples print as Writ values: `a = Account { balance: 0, limit: 7 }`, `s = Circle(-1)`,
  `items = [2, 5]`.
* A generic record or enum becomes one datatype per instantiation (`Option<Int>`), a `List` an SMT sequence.
  The methods of `List`, `Option` and `Result` have their exact meaning (`len`, `at`, `push`, `first`,
  `is_some`, `unwrap`, ...); `sorted` and `nonempty` are formulas over the list.
* Interfaces and extern types are opaque: their values can be compared and passed to methods, whose results
  are uninterpreted functions described by the methods' contracts.
* Strings use the SMT string theory; counterexamples print as Writ literals (`name = ""`).
* A generic function is proved for every type: its type parameters are uninterpreted sorts (`P_T`), and a
  call instantiates the callee's contract. Function values are SMT arrays; a lambda whose body is one
  expression without calls is an SMT `lambda`.
* `Float` is an IEEE 754 double (`Float64`), with the runtime's rounding, infinities and `NaN`.
* Capabilities are opaque values; a call that receives one gets a fresh result each time, known only
  through the callee's contract (`random.int(low:, high:)` is in range, but two draws may differ).
* Not yet: `%` on floats, and lambdas whose body has statements or calls.

```mermaid
flowchart LR
    tc[type checker] -->|type of each expression| sorts
    sorts{sort} -->|Int, Bool| prim[SMT Int, Bool]
    sorts -->|record, enum| dt["datatype per instantiation (D_Option_Int)"]
    sorts -->|List| seq[SMT sequence]
    sorts -->|interface, extern| opaque[uninterpreted sort]
    sorts -->|String| str[SMT string]
    sorts -->|Float, capability| unsupported[not verified]
```

Results are cached in `.writ-cache/verify/`, next to the checked files, keyed by a hash of each obligation's
SMT-LIB script. The script contains the function, the contracts of its callees and the types it uses, so any
relevant change is a cache miss; editing one function only solves that function's obligations again.
`--no-cache` recomputes everything.

`writ test --verified` proves first, then skips at runtime every check whose obligation was proved (an
`ensures`, a result refinement, or the preconditions at a call site), and reports how many it skipped.
Checks that were not proved still run, so a test still fails on an unproved contract.

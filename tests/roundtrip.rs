//! The formatter is the definition of canonical form. These tests check that it
//! preserves meaning (same AST after re-parsing) and is idempotent, and that the
//! parser and the resolver terminate without panicking on broken input.

mod common;

use common::{parse_ok, shape};
use writ::{format_module, lex, parse};

const EXAMPLES: &[&str] = &["examples/bank.writ", "examples/algorithms.writ"];

/// AST shape with `use` declarations sorted and deduplicated, since the
/// formatter normalises their order.
fn normalised_shape(module: &writ::ast::Module) -> serde_json::Value {
    let mut value = shape(module);
    if let Some(uses) = value["uses"].as_array_mut() {
        uses.sort_by_key(|u| u.to_string());
        uses.dedup();
    }
    value
}

fn assert_round_trip(src: &str) -> String {
    let module = parse_ok(src);
    let formatted = format_module(&module);
    let reparsed = parse_ok(&formatted);
    assert_eq!(
        normalised_shape(&module),
        normalised_shape(&reparsed),
        "AST changed after formatting:\n{formatted}"
    );
    assert_eq!(
        format_module(&reparsed),
        formatted,
        "formatter is not idempotent"
    );
    formatted
}

#[test]
fn examples_are_canonical() {
    for path in EXAMPLES {
        let src = std::fs::read_to_string(path).unwrap();
        assert_eq!(
            assert_round_trip(&src),
            src,
            "{path} is not in canonical form"
        );
    }
}

#[test]
fn messy_input_is_normalised() {
    let messy = "\
use std.z.Last
use std.a.First
use std.a.First


fn   f(a: Int,b: Int,) -> Int
    intent \"Adds.\"
    requires a > 0
    ensures result > 0
do
    let total = ((a) + (b * 2))
    let r = Point { x: x, y: y, }
    if total > 0 then
        total
    else
        0
    end if
end f
";
    let expected = "\
use std.a.First
use std.z.Last

fn f(a: Int, b: Int) -> Int
    requires a > 0
    ensures result > 0
    intent \"Adds.\"
do
    let total = a + b * 2
    let r = Point { x, y }
    if total > 0 then total else 0 end if
end f
";
    assert_eq!(assert_round_trip(messy), expected);
}

#[test]
fn parentheses_are_kept_exactly_where_needed() {
    let cases = [
        "(a + b) * c",
        "a - (b - c)",
        "a - b - c",
        "-(a + b)",
        "(-a).abs()",
        "not (a and b)",
        "(a or b) and c",
        "a and (b and c)",
        "(a => b) => c",
        "a => b => c",
        "(a < b) == c",
        "a..b + 1",
        "(a..b).len()",
        "(a + b) with { x: 1 }",
        "a == -1",
        "a - -1",
    ];
    for case in cases {
        let src = common::in_fn(case);
        let formatted = assert_round_trip(&src);
        assert!(
            formatted.contains(&format!("    {case}\n")),
            "{case} became:\n{formatted}"
        );
    }
}

#[test]
fn layout_of_blocks() {
    let src = "\
fn f() -> Int
do
    let short = if a then 1 else 2 end if
    let long = if condition_one then some_function(argument: value) else other_function(argument: value) end if
    let squares = xs.map(fn(x) do x * x end fn)
    let nested = xs.map(fn(x) do
        let y = x + 1
        y * y
    end fn)
    let kind = match n
    case 0 then
        \"zero\"
    case _ then
        \"many\"
    end match
    kind
end f
";
    let formatted = assert_round_trip(src);
    assert!(formatted.contains("let short = if a then 1 else 2 end if\n"));
    assert!(formatted.contains("let long = if condition_one then\n        some_function"));
    assert!(formatted.contains("xs.map(fn(x) do x * x end fn)"));
    assert!(
        formatted.contains("xs.map(fn(x) do\n        let y = x + 1\n        y * y\n    end fn)")
    );
}

#[test]
fn strings_and_types_round_trip() {
    let src = "\
type Port = Int where 1..65_536 and not reserved

type Odd = Int where (> 0 and < 10) or == -1

type Callback = fn(Int, String) -> Result<Unit where valid, Error>

extern type Map<K, V>
    intent \"Immutable hash map.\"

extern type Map.Entry<K, V>

type Map.Key = String
    intent \"Key of a string map.\"

extern fn sqrt(x: Float where >= 0) -> Float
    ensures result >= 0

const greeting: String = \"line\\n\\ttab \\\"quoted\\\" \\\\ \\u{1}\"

const report: String = f\"{name}: {total + 1} {{braces}} \\\"q\\\" {\"inner\"}\"

fn g<T: Eq + Hash>(xs: List<T> where nonempty) -> Option<T>
do
    match xs.first()
    case Some(x) if x != ? then
        Some(x)
    case None then
        ?todo
    end match
end g

impl<T> List<T>
    pub extern fn len(self) -> Int
        intent \"Number of items.\"

    fn first_or(self, fallback: T) -> T
    do
        fallback
    end first_or
end impl

impl Counter
    fn bump(var self, var log: List<Int>) -> Int
    do
        self.n
    end bump
end impl

test \"uses the clock\"(clock: Clock, db: Db.Write) do
    assert true
end test

record Counter.Snapshot
    n: Int
end Snapshot

enum Counter.Error
    Overflow { at: Int }
end Error

fn snapshot(c: Counter) -> Result<Counter.Snapshot, Counter.Error>
do
    if c.n > 10 then
        Err(Counter.Error.Overflow { at: c.n })
    else
        Ok(Counter.Snapshot { n: c.n })
    end if
end snapshot

fn loops(n: Int) -> Int
    decreases n
do
    var i = 0
    while i < n
        invariant i >= 0
        invariant i <= n
        decreases n - i
    do
        i = i + 1
    end while
    while i > 0
        decreases i
    do
        i = i - 1
    end while
    for _ in 0..n
        invariant i >= 0
    do
        i = i - 1
    end for
    i
end loops

fn h(account: bank.Account) -> Int
do
    match account
    case bank.Account { balance, .. } then
        balance
    end match
end h
";
    assert_eq!(assert_round_trip(src), src);
}

#[test]
fn parser_terminates_on_every_prefix() {
    for path in EXAMPLES {
        let src = std::fs::read_to_string(path).unwrap();
        let boundaries: Vec<usize> = src.char_indices().map(|(i, _)| i).step_by(3).collect();
        for end in boundaries {
            let _ = parse(&src[..end]);
        }
    }
}

#[test]
fn parser_terminates_when_any_token_is_deleted() {
    for path in EXAMPLES {
        let src = std::fs::read_to_string(path).unwrap();
        let mutants: Vec<String> = lex(&src)
            .tokens
            .iter()
            .map(|t| format!("{}{}", &src[..t.span.lo], &src[t.span.hi..]))
            .collect();
        in_parallel(&mutants, |mutated| {
            let _ = parse(mutated);
            let _ = writ::check_source("main", mutated);
        });
    }
}

#[test]
fn parser_terminates_when_any_token_is_duplicated() {
    for path in EXAMPLES {
        let src = std::fs::read_to_string(path).unwrap();
        for token in lex(&src).tokens {
            let text = &src[token.span.lo..token.span.hi];
            let mutated = format!("{}{text} {}", &src[..token.span.lo], &src[token.span.lo..]);
            let _ = parse(&mutated);
        }
    }
}

#[test]
fn parser_survives_random_mutations() {
    // Deterministic xorshift so failures are reproducible.
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let fragments = [
        "record A.B",
        "enum A.B",
        "end",
        "end if",
        "if",
        "then",
        "else",
        "do",
        "match",
        "case",
        "fn",
        "(",
        ")",
        "{",
        "}",
        "[",
        "]",
        "<",
        ">",
        ",",
        ".",
        "..",
        "?",
        "\"",
        "'",
        "//",
        "&&",
        ";",
        "\n",
        "  ",
        "=",
        "==",
        "=>",
        ">=",
        "bank.",
        "extern",
        "impl<T>",
        "Db.",
        "var ",
        "var self",
        "invariant",
        "decreases",
        "@data(name: \"x\")",
        "f\"",
        "{",
        "}}",
        "where",
        "not",
        "and",
        "or",
        "pub",
        "record",
        "_",
        "-",
        "0x",
        "1_",
        "é",
    ];
    for path in EXAMPLES {
        let src = std::fs::read_to_string(path).unwrap();
        let boundaries: Vec<usize> = src.char_indices().map(|(i, _)| i).collect();
        let mut mutants = Vec::new();
        for _ in 0..1500 {
            let mut mutated = src.clone();
            for _ in 0..(1 + next() % 4) {
                let at = boundaries[(next() as usize) % boundaries.len()].min(mutated.len());
                let at = (0..=at)
                    .rev()
                    .find(|i| mutated.is_char_boundary(*i))
                    .unwrap_or(0);
                if next() % 3 == 0 {
                    let end = (at + (next() % 12) as usize).min(mutated.len());
                    let end = (end..=mutated.len())
                        .find(|i| mutated.is_char_boundary(*i))
                        .unwrap();
                    mutated.replace_range(at..end, "");
                } else {
                    let fragment = fragments[(next() as usize) % fragments.len()];
                    mutated.insert_str(at, fragment);
                }
            }
            mutants.push(mutated);
        }
        in_parallel(&mutants, |mutated| {
            let parsed = parse(mutated);
            let checked = writ::check_source("main", mutated);
            // Any diagnostics must point inside the file.
            for d in parsed.diagnostics.iter().chain(&checked.diagnostics) {
                assert!(d.span.lo <= d.span.hi && d.span.hi <= mutated.len());
            }
        });
    }
}

/// Runs `check` on every input, spread over a few threads.
fn in_parallel(inputs: &[String], check: impl Fn(&str) + Sync) {
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let chunk = inputs.len().div_ceil(workers).max(1);
    std::thread::scope(|scope| {
        for part in inputs.chunks(chunk) {
            let check = &check;
            scope.spawn(move || part.iter().for_each(|s| check(s)));
        }
    });
}

#[test]
fn long_signatures_and_calls_wrap_at_120_columns() {
    let src = "\
fn transfer_between_accounts(source_account: AccountId, destination_account: AccountId, amount: Money where > 0) -> Result<Unit, Error>
do
    record_transfer(source_account: source_account, destination_account: destination_account, amount: amount, at: current_time)
end transfer_between_accounts
";
    let expected = "\
fn transfer_between_accounts(
    source_account: AccountId,
    destination_account: AccountId,
    amount: Money where > 0
) -> Result<Unit, Error>
do
    record_transfer(
        source_account: source_account,
        destination_account: destination_account,
        amount: amount,
        at: current_time
    )
end transfer_between_accounts
";
    assert_eq!(assert_round_trip(src), expected);
    assert_eq!(assert_round_trip(expected), expected);
}

#[test]
fn long_lines_wrap_where_they_end() {
    let long = "a_rather_long_argument_name";
    let src = format!(
        "fn f() -> Int\ndo\n    if true then\n        let total = combine(first: {long}, second: {long}, third: {long})\n        let items = [{long}, {long}, {long}, {long}]\n        let p = Point {{ x: {long}, y: {long}, z: {long}, w: {long} }}\n        let s = f\"{{combine(first: {long}, second: {long}, third: {long})}}\"\n        total.unwrap()\n    end if\nend f\n"
    );
    let out = assert_round_trip(&src);
    assert!(
        out.contains(&format!("combine(\n            first: {long},\n")),
        "{out}"
    );
    assert!(out.contains(&format!("[\n            {long},\n")), "{out}");
    assert!(
        out.contains(&format!("Point {{\n            x: {long},\n")),
        "{out}"
    );
    assert!(
        out.contains(&format!("f\"{{combine(first: {long}, ")),
        "{out}"
    );
    assert!(out.contains("total.unwrap()\n"), "{out}");
}

#[test]
fn long_operator_chains_wrap_in_parentheses() {
    let long = "a_rather_long_condition_name";
    let src = format!(
        "fn f() -> Bool\ndo\n    let total = {long} + {long} - {long} + {long} + {long}\n    {long} and ({long} or {long} or {long}) and {long} and {long}\nend f\n"
    );
    let out = assert_round_trip(&src);
    assert!(
        out.contains(&format!(
            "let total = (\n        {long}\n        + {long}\n        - {long}\n"
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "    (\n        {long}\n        and ({long} or {long} or {long})\n        and {long}\n"
        )),
        "{out}"
    );
}

mod common;

use common::{codes, in_fn};
use writ::{apply_fixes, parse};

fn first_fix(src: &str) -> String {
    let parsed = parse(src);
    assert!(
        !parsed.diagnostics.is_empty(),
        "expected a diagnostic for:\n{src}"
    );
    apply_fixes(src, &parsed.diagnostics)
}

#[test]
fn wrong_end_label_is_fixed() {
    let src = "fn f() -> Int\ndo\n    while x do\n        x = 1\n    end for\n    1\nend g\n";
    assert_eq!(codes(src), vec!["E0101", "E0101"]);
    let fixed = first_fix(src);
    assert!(fixed.contains("end while") && fixed.contains("end f"));
    assert!(parse(&fixed).is_ok());
}

#[test]
fn missing_end_label_is_inserted() {
    let src = "fn f() -> Int\ndo\n    1\nend\n";
    assert_eq!(codes(src), vec!["E0101"]);
    assert_eq!(first_fix(src), "fn f() -> Int\ndo\n    1\nend f\n");
}

#[test]
fn multi_argument_calls_need_labels() {
    // A bare-name callee may be a function value: the resolver checks it.
    assert!(codes(&in_fn("transfer(a, b)")).is_empty());
    assert_eq!(codes(&in_fn("bank.transfer(a, b)")), vec!["E0102"]);
    assert_eq!(codes(&in_fn("Bank.transfer(from: a, b)")), vec!["E0102"]);
    assert!(codes(&in_fn("transfer(from: a, to: b)")).is_empty());
    assert!(codes(&in_fn("print(x)")).is_empty());
}

#[test]
fn and_or_cannot_mix() {
    assert_eq!(codes(&in_fn("a and b or c")), vec!["E0103"]);
    assert!(codes(&in_fn("(a and b) or c")).is_empty());
    assert!(codes(&in_fn("a and b and c")).is_empty());
    assert_eq!(
        codes("type T = Int where > 0 and < 5 or == 9\n"),
        vec!["E0103"]
    );
}

#[test]
fn comparisons_do_not_chain() {
    assert_eq!(codes(&in_fn("a < b < c")), vec!["E0104"]);
    assert_eq!(codes(&in_fn("a..b..c")), vec!["E0104"]);
}

#[test]
fn only_places_are_assignable() {
    assert_eq!(codes(&in_fn("f(x) = 3\n1")), vec!["E0105"]);
    assert!(codes(&in_fn("var x = 1\nx = 2\nself.y.z = 3\nx")).is_empty());
}

#[test]
fn equals_in_condition_suggests_double_equals() {
    let src = in_fn("if a = b then\n    1\nelse\n    2\nend if");
    assert_eq!(codes(&src), vec!["E0100"]);
    let fixed = first_fix(&src);
    assert!(fixed.contains("if a == b then"));
    assert!(parse(&fixed).is_ok());
}

#[test]
fn naming_conventions_with_linked_end_label() {
    let src = "fn getBalance(AccountId: Int) -> int\ndo\n    1\nend getBalance\n";
    assert_eq!(codes(src), vec!["E0106", "E0106", "E0106"]);
    let fixed = first_fix(src);
    assert_eq!(
        fixed,
        "fn get_balance(account_id: Int) -> Int\ndo\n    1\nend get_balance\n"
    );
    assert!(parse(&fixed).is_ok());

    let types = "record account\n    Balance: Int\nend account\n";
    assert_eq!(
        apply_fixes(types, &parse(types).diagnostics),
        "record Account\n    balance: Int\nend Account\n"
    );
}

#[test]
fn public_items_need_an_intent() {
    assert_eq!(
        codes("pub fn f() -> Int\ndo\n    1\nend f\n"),
        vec!["E0107"]
    );
    assert_eq!(codes("pub type Id = Int\n"), vec!["E0107"]);
    assert_eq!(
        codes("pub type Id = Int\n    intent \"  \"\n"),
        vec!["E0107"]
    );
    assert!(codes("pub type Id = Int\n    intent \"Row id.\"\n").is_empty());
    assert!(codes("fn private() -> Int\ndo\n    1\nend private\n").is_empty());
    let method = "impl A\n    pub fn m(self) -> Int\n    do\n        1\n    end m\nend impl\n";
    assert_eq!(codes(method), vec!["E0107"]);
}

#[test]
fn duplicate_intent_is_removable() {
    let src = "fn f() -> Int\n    intent \"a\"\n    intent \"b\"\ndo\n    1\nend f\n";
    assert_eq!(codes(src), vec!["E0108"]);
    assert!(parse(&first_fix(src)).is_ok());
}

#[test]
fn duplicate_or_misplaced_decreases_is_removable() {
    let src = "fn f(n: Int) -> Int\n    decreases n\n    decreases n + 1\ndo\n    1\nend f\n";
    assert_eq!(codes(src), vec!["E0112"]);
    let fixed = first_fix(src);
    assert!(parse(&fixed).is_ok());
    assert_eq!(fixed.matches("decreases").count(), 1);
    let src =
        in_fn("for i in 0..3\n        decreases i\n    do\n        assert i >= 0\n    end for");
    assert_eq!(codes(&src), vec!["E0110"]);
    assert!(parse(&first_fix(&src)).is_ok());
}

#[test]
fn self_parameter_placement() {
    assert_eq!(
        codes("fn f(self) -> Int\ndo\n    1\nend f\n"),
        vec!["E0109"]
    );
    assert_eq!(
        codes("impl A\n    fn m(x: Int, self) -> Int\n    do\n        1\n    end m\nend impl\n"),
        vec!["E0109"]
    );
}

#[test]
fn misplaced_items() {
    let pub_impl = "pub impl A\n    fn m(self) -> Int\n    do\n        1\n    end m\nend impl\n";
    assert_eq!(codes(pub_impl), vec!["E0110"]);
    assert!(parse(&first_fix(pub_impl)).is_ok());
    assert_eq!(
        codes(
            "interface I\n    fn m(self) -> Int\n        intent \"M.\"\n    do\n        1\n    end m\nend I\n"
        ),
        vec!["E0110"]
    );
    assert_eq!(
        codes(&in_fn("fn helper(x: Int) -> Int do x end fn\n1")),
        vec!["E0110"]
    );
    assert_eq!(codes("enum E\n    Pair(Int, Int)\nend E\n"), vec!["E0110"]);
}

#[test]
fn missing_types_at_boundaries() {
    assert_eq!(
        codes("fn f(amount) -> Int\ndo\n    amount\nend f\n"),
        vec!["E0111"]
    );
    assert_eq!(codes("record R\n    balance\nend R\n"), vec!["E0111"]);
    assert_eq!(codes("const limit = 3\n"), vec!["E0111"]);
}

#[test]
fn recovery_reports_every_broken_function() {
    let src = "\
fn a() -> Int
do
    let = 1
    2
end a

fn b() -> Int
do
    if x then
        1
    end while
end b

fn c() -> Int
do
    (1 +
end c

fn good() -> Int
do
    42
end good
";
    let parsed = parse(src);
    let lines: Vec<usize> = parsed
        .diagnostics
        .iter()
        .map(|d| writ::LineIndex::new(src).position(d.span.lo).line)
        .collect();
    assert!(lines.contains(&3), "{lines:?}");
    assert!(lines.contains(&11), "{lines:?}");
    assert!(lines.iter().any(|l| (16..=17).contains(l)), "{lines:?}");
    let names: Vec<String> = parsed
        .module
        .decls
        .iter()
        .filter_map(|d| d.kind.name().map(|n| n.name.clone()))
        .collect();
    assert!(names.contains(&"good".to_string()), "{names:?}");
}

#[test]
fn json_diagnostics_carry_positions_and_fixes() {
    let src = "fn f() -> Int\ndo\n    a && b\nend f\n";
    let parsed = parse(src);
    let json = parsed.diagnostics[0].to_json(&writ::LineIndex::new(src));
    assert_eq!(json["code"], "E0006");
    assert_eq!(json["span"]["start"]["line"], 3);
    assert_eq!(json["span"]["start"]["col"], 7);
    assert_eq!(json["fix"]["edits"][0]["replacement"], "and");
}

#[test]
fn every_fix_converges_on_a_typical_ai_mistake_file() {
    let src = "\
fn Transfer(from: Int, to: Int) -> Int
do
    // ensure accounts differ
    if from = to then
        return 0;
    end if
    let ok = !blocked && 'yes' == answer
    ok::value
end
";
    let fixed = apply_fixes(src, &parse(src).diagnostics);
    let remaining = parse(&fixed);
    assert!(remaining.is_ok(), "{fixed}\n{:?}", remaining.diagnostics);
}

fn fix_at(lo: usize, hi: usize, replacement: &str) -> writ::Diagnostic {
    writ::Diagnostic::error("E0100", writ::Span::new(lo, hi), "test").with_replacement(
        writ::Span::new(lo, hi),
        replacement,
        "test fix",
    )
}

#[test]
fn overlapping_fixes_are_skipped_whole_and_counted() {
    let src = "abcdef";
    let mut second = fix_at(2, 4, "Y");
    second
        .fix
        .as_mut()
        .unwrap()
        .edits
        .push(writ::diagnostic::Edit {
            span: writ::Span::new(5, 6),
            replacement: "Z".to_string(),
        });
    let diags = [fix_at(1, 3, "X"), second, fix_at(0, 0, ">")];
    let outcome = writ::apply_fixes_counted(src, &diags);
    assert_eq!(
        outcome.text, ">aXdef",
        "the skipped fix left no partial edit"
    );
    assert_eq!((outcome.applied, outcome.skipped), (2, 1));

    let same = [fix_at(1, 2, "B"), fix_at(1, 2, "B")];
    let outcome = writ::apply_fixes_counted(src, &same);
    assert_eq!(outcome.text, "aBcdef");
    assert_eq!(outcome.skipped, 0, "an identical edit is not a conflict");
}

#[test]
fn diagnostics_are_capped_and_flagged() {
    let body = "x;\n".repeat(writ::MAX_DIAGNOSTICS + 20);
    let parsed = parse(&in_fn(&body));
    assert_eq!(parsed.diagnostics.len(), writ::MAX_DIAGNOSTICS);
    assert!(parsed.truncated);
    assert!(!parse(&in_fn("x;")).truncated);
}

#[test]
fn warnings_have_their_own_severity() {
    use writ::diagnostic::{fails, summary};
    let src = "let x = 1\n";
    let warning = writ::Diagnostic::warning("W0201", writ::Span::new(4, 5), "unused variable `x`");
    let index = writ::LineIndex::new(src);
    assert!(
        warning
            .render(&index, "f.writ")
            .starts_with("warning[W0201]: ")
    );
    assert_eq!(warning.to_json(&index)["severity"], "warning");
    let error = writ::Diagnostic::error("E0100", writ::Span::new(0, 3), "bad");
    assert_eq!(error.to_json(&index)["severity"], "error");

    assert!(!fails(std::slice::from_ref(&warning), false));
    assert!(fails(std::slice::from_ref(&warning), true));
    assert!(fails(std::slice::from_ref(&error), false));
    assert!(!fails(&[], true));

    assert_eq!(summary(&[]), None);
    assert_eq!(
        summary(std::slice::from_ref(&warning)).as_deref(),
        Some("1 warning")
    );
    let both = [error.clone(), error, warning.clone(), warning];
    assert_eq!(summary(&both).as_deref(), Some("2 errors, 2 warnings"));
}

#[test]
fn warnings_do_not_make_a_parse_fail() {
    let warning = writ::Diagnostic::warning("W0201", writ::Span::new(0, 1), "unused");
    let parsed = writ::ParseResult {
        module: writ::ast::Module {
            uses: Vec::new(),
            decls: Vec::new(),
        },
        diagnostics: vec![warning],
        truncated: false,
    };
    assert!(parsed.is_ok());
}

#[test]
fn extern_declarations_are_bodiless() {
    let body = "extern fn f() -> Int\ndo\n    1\nend f\n";
    assert_eq!(codes(body), vec!["E0110"]);
    assert_eq!(codes("extern type T = Int\n"), vec!["E0110"]);
    assert_eq!(codes("pub extern fn f() -> Int\n"), vec!["E0107"]);
    assert_eq!(codes("pub extern type T\n"), vec!["E0107"]);
    assert_eq!(codes("extern record R\nend R\n"), vec!["E0100"]);
}

#[test]
fn interface_methods_need_an_intent() {
    let src = "interface I\n    fn m(self) -> Int\nend I\n";
    assert_eq!(codes(src), vec!["E0107"]);
    assert!(codes("interface I\n    fn m(self) -> Int\n        intent \"M.\"\nend I\n").is_empty());
}

#[test]
fn extern_methods_are_bodiless() {
    let src = "impl A\n    extern fn m(self) -> Int\n    do\n        1\n    end m\nend impl\n";
    assert_eq!(codes(src), vec!["E0110"]);
    assert!(codes("impl<T> A<T>\n    extern fn m(self) -> T\nend impl\n").is_empty());
}

#[test]
fn fstring_mistakes() {
    assert_eq!(codes(&in_fn(r#"f"a } b""#)), vec!["E0008"]);
    assert_eq!(first_fix(&in_fn(r#"f"a } b""#)), in_fn(r#"f"a }} b""#));
    assert_eq!(codes(&in_fn(r#"f"empty {}""#)), vec!["E0008"]);
    assert_eq!(codes(&in_fn(r#"f"open {x""#)), vec!["E0002"]);
    let src = in_fn(r#"f"x is {a && b}""#);
    let parsed = parse(&src);
    assert_eq!(codes(&src), vec!["E0006"]);
    let d = &parsed.diagnostics[0];
    assert_eq!(
        &src[d.span.lo..d.span.hi],
        "&&",
        "spans point into the file"
    );
    assert_eq!(codes(&in_fn(r#"f"{a b}""#)), vec!["E0100"]);
}

#[test]
fn attributes_round_trip_and_only_data_names_exist() {
    let src =
        "record User\n    @data(name: \"userId\")\n    user_id: Int\n    name: String\nend User\n";
    let parsed = parse(src);
    assert!(parsed.is_ok());
    assert_eq!(writ::format_module(&parsed.module), src);
    let report = writ::check_source(
        "main",
        "record U\n    @json(x: 1)\n    a: Int\n    @data(name: \"\")\n    b: Int\nend U\n",
    );
    let codes: Vec<_> = report.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(codes, vec!["E0317", "E0317"]);
}

//! Name resolution (M1): modules, scopes, imports and the E02xx / W02xx codes.

use writ::program::{FileReport, SourceFile, check, check_source};
use writ::{LineIndex, apply_fixes};

fn rendered(report: &FileReport) -> String {
    let index = LineIndex::new(&report.src);
    report
        .diagnostics
        .iter()
        .map(|d| d.render(&index, &report.path))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Diagnostic codes for `src` checked as module `main`.
fn codes(src: &str) -> Vec<&'static str> {
    check_source("main", src)
        .diagnostics
        .iter()
        .map(|d| d.code)
        .collect()
}

/// `src` after applying every fix, then checked again.
fn fixed(src: &str) -> (String, FileReport) {
    let report = check_source("main", src);
    let text = apply_fixes(src, &report.diagnostics);
    let again = check_source("main", &text);
    (text, again)
}

fn file(module: &str, src: &str) -> SourceFile {
    SourceFile {
        module: module.to_string(),
        path: format!("{module}.writ"),
        src: src.to_string(),
    }
}

#[test]
fn examples_and_std_resolve_cleanly() {
    for (module, path) in [
        ("bank", "examples/bank.writ"),
        ("algorithms", "examples/algorithms.writ"),
    ] {
        let src = std::fs::read_to_string(path).unwrap();
        let report = check_source(module, &src);
        assert!(report.diagnostics.is_empty(), "{}", rendered(&report));
        assert!(report.resolution.is_some());
    }
    for report in check(Vec::new()) {
        assert!(report.is_std);
        assert!(report.diagnostics.is_empty(), "{}", rendered(&report));
    }
}

fn target_of(report: &FileReport, name: &str) -> Vec<String> {
    let resolution = report.resolution.as_ref().expect("resolved");
    resolution
        .references
        .iter()
        .filter(|r| r.name == name)
        .map(|r| r.target.0.clone())
        .collect()
}

#[test]
fn references_point_at_their_definitions() {
    let src = std::fs::read_to_string("examples/bank.writ").unwrap();
    let report = check_source("bank", &src);
    assert!(
        target_of(&report, "max_daily_withdrawal")
            .contains(&"bank::max_daily_withdrawal".to_string())
    );
    assert!(
        target_of(&report, "AccountFrozen")
            .contains(&"bank::WithdrawError::AccountFrozen".to_string())
    );
    assert!(target_of(&report, "Map").contains(&"std.collections::Map".to_string()));
    assert!(target_of(&report, "Some").contains(&"std.prelude::Option::Some".to_string()));
    assert!(target_of(&report, "Unit").contains(&"std.prelude::Unit::Unit".to_string()));
    assert!(
        target_of(&report, "limit")
            .iter()
            .any(|t| t == "bank::WithdrawError::LimitExceeded::limit")
    );
    assert!(
        target_of(&report, "result")
            .iter()
            .all(|t| t == "builtin::result")
    );
    let resolution = report.resolution.as_ref().unwrap();
    let account = resolution
        .locals
        .iter()
        .find(|l| l.name == "account" && l.kind == "let")
        .unwrap();
    assert!(target_of(&report, "account").contains(&account.id.0));
    assert!(
        resolution
            .defs
            .iter()
            .any(|d| d.id.0 == "bank::Account::balance" && d.kind == "field")
    );
    assert!(
        resolution
            .defs
            .iter()
            .any(|d| d.id.0 == "bank::MemoryLedger::find" && d.kind == "method")
    );
}

#[test]
fn unknown_names_suggest_a_fix() {
    let src = "fn f(account: Int) -> Int\ndo\n    acount + 1\nend f\n";
    assert_eq!(codes(src), vec!["E0200"]);
    let (text, again) = fixed(src);
    assert!(text.contains("    account + 1"), "{text}");
    assert!(again.diagnostics.is_empty(), "{}", rendered(&again));

    assert_eq!(
        codes("fn f() -> Int\ndo\n    zebra\nend f\n"),
        vec!["E0200"]
    );
    let fields = "record P\n    x: Int\nend P\n\nfn f() -> P\ndo\n    P { xx: 1 }\nend f\n";
    assert_eq!(codes(fields), vec!["E0200"]);
    let variant = "enum E\n    Alpha\nend E\n\nfn f() -> E\ndo\n    E.Alpah\nend f\n";
    assert_eq!(codes(variant), vec!["E0200"]);
    assert!(fixed(variant).0.contains("E.Alpha"));
    assert_eq!(
        codes("fn f() -> Int\ndo\n    self.x\nend f\n"),
        vec!["E0200"]
    );
    assert_eq!(codes("use std.collections.Mapp\n"), vec!["E0200"]);
}

#[test]
fn shadowing_is_rejected() {
    assert_eq!(
        codes("fn f(x: Int) -> Int\ndo\n    let x = 1\n    x\nend f\n"),
        vec!["E0201"]
    );
    let nested = "fn f() -> Int\ndo\n    let a = 1\n    if a > 0 then\n        let a = 2\n        a\n    else\n        a\n    end if\nend f\n";
    assert_eq!(codes(nested), vec!["E0201"]);
    let global =
        "fn g() -> Int\ndo\n    1\nend g\n\nfn f() -> Int\ndo\n    let g = 2\n    g\nend f\n";
    assert_eq!(codes(global), vec!["E0201"]);
    let siblings = "fn f(o: Option<Int>) -> Int\ndo\n    match o\n    case Some(v) then\n        v\n    case None then\n        let v = 0\n        v\n    end match\nend f\n";
    assert!(codes(siblings).is_empty(), "{:?}", codes(siblings));
}

#[test]
fn unknown_types_suggest_a_fix() {
    let src = "fn f(x: Strng) -> Int\ndo\n    1\nend f\n";
    assert_eq!(codes(src), vec!["E0202"]);
    let (text, again) = fixed(src);
    assert!(text.contains("x: String"), "{text}");
    assert!(again.diagnostics.is_empty());
    assert_eq!(
        codes("fn f<T>(x: U) -> T\ndo\n    x\nend f\n"),
        vec!["E0202"]
    );
    assert!(codes("fn f<T>(x: T) -> T\ndo\n    x\nend f\n").is_empty());
}

#[test]
fn conflicting_imports() {
    let a = file(
        "a",
        "pub record Thing\n    intent \"A.\"\n    x: Int\nend Thing\n",
    );
    let b = file(
        "b",
        "pub record Thing\n    intent \"B.\"\n    y: Int\nend Thing\n",
    );
    let main = file(
        "main",
        "use a.Thing\nuse b.Thing\n\nfn f(t: Thing) -> Thing\ndo\n    t\nend f\n",
    );
    let reports = check(vec![a, b, main]);
    let codes: Vec<_> = reports[2].diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(codes, vec!["E0203"]);
    let local = "use std.collections.Map\n\nrecord Map\n    x: Int\nend Map\n";
    assert!(self::codes(local).contains(&"E0203"));
    let ambiguous_variant = "enum A\n    Same\nend A\n\nenum B\n    Same\nend B\n\nfn f(a: A) -> Int\ndo\n    match a\n    case Same then\n        1\n    end match\nend f\n";
    assert!(
        self::codes(ambiguous_variant).contains(&"E0205"),
        "{:?}",
        self::codes(ambiguous_variant)
    );
}

#[test]
fn unknown_modules() {
    assert_eq!(codes("use nowhere.Thing\n"), vec!["E0204"]);
    let (text, _) = fixed("use std.colections.Map\n\nconst m: Map<Int, Int> = Map.empty()\n");
    assert!(text.starts_with("use std.collections.Map\n"), "{text}");
    assert_eq!(
        codes("fn f(x: nowhere.Thing) -> Int\ndo\n    1\nend f\n"),
        vec!["E0204"]
    );
}

#[test]
fn duplicate_definitions() {
    assert_eq!(
        codes("fn f() -> Int\ndo\n    1\nend f\n\nfn f() -> Int\ndo\n    2\nend f\n"),
        vec!["E0205"]
    );
    assert_eq!(
        codes("record R\n    x: Int\n    x: Int\nend R\n"),
        vec!["E0205"]
    );
}

#[test]
fn unused_imports_are_removable() {
    let src = "use std.collections.Map\nuse std.money.Money\n\nfn f(m: Money) -> Money\ndo\n    m\nend f\n";
    let report = check_source("main", src);
    let codes: Vec<_> = report.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(codes, vec!["W0200"]);
    assert!(report.is_ok(), "a warning is not an error");
    let (text, again) = fixed(src);
    assert_eq!(
        text,
        "use std.money.Money\n\nfn f(m: Money) -> Money\ndo\n    m\nend f\n"
    );
    assert!(again.diagnostics.is_empty());
}

#[test]
fn unused_variables_are_warnings() {
    let src = "fn f(o: Option<Int>) -> Int\ndo\n    let unused = 1\n    match o\n    case Some(v) then\n        0\n    case None then\n        1\n    end match\nend f\n";
    assert_eq!(codes(src), vec!["W0201", "W0201"]);
    let (text, again) = fixed(src);
    assert!(text.contains("case Some(_) then"), "{text}");
    let left: Vec<_> = again.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(left, vec!["W0201"], "a `let` has no automatic fix");
    let shorthand = "enum E\n    V { a: Int, b: Int }\nend E\n\nfn f(e: E) -> Int\ndo\n    match e\n    case V { a, b } then\n        a\n    end match\nend f\n";
    assert_eq!(codes(shorthand), vec!["W0201"]);
    assert!(fixed(shorthand).0.contains("case V { a, b: _ } then"));
    assert!(codes("fn f(unused_param: Int) -> Int\ndo\n    1\nend f\n").is_empty());
}

#[test]
fn modules_across_files() {
    let accounts = file(
        "bank.accounts",
        "pub enum Status\n    intent \"S.\"\n    Open\n    Frozen\nend Status\n\nfn hidden() -> Int\ndo\n    1\nend hidden\n",
    );
    let main = file(
        "main",
        "use bank.accounts\nuse bank.accounts.Status\n\nfn f(s: Status) -> Int\ndo\n    match s\n    case Frozen then\n        0\n    case bank.accounts.Status.Open then\n        1\n    end match\nend f\n\nfn g() -> accounts.Status\ndo\n    accounts.Status.Open\nend g\n\nfn h() -> Int\ndo\n    accounts.hidden()\nend h\n",
    );
    let reports = check(vec![accounts, main]);
    let codes: Vec<_> = reports[1].diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(codes, vec!["E0204", "E0200"], "{}", rendered(&reports[1]));
    assert!(rendered(&reports[1]).contains("`hidden` is private to module `bank.accounts`"));
}

#[test]
fn files_with_syntax_errors_are_not_resolved() {
    let report = check_source("main", "fn f() -> Int\ndo\n    zebra +\nend f\n");
    assert!(report.diagnostics.iter().all(|d| d.code.starts_with("E01")));
    assert!(report.resolution.is_none());
}

#[test]
fn a_variant_of_several_imported_enums_is_ambiguous() {
    let a = file("a", "pub enum A\n    intent \"A.\"\n    Same\nend A\n");
    let b = file("b", "pub enum B\n    intent \"B.\"\n    Same\nend B\n");
    let main = file(
        "main",
        "use a.A\nuse b.B\n\nfn f(x: A, y: B) -> Int\ndo\n    match x\n    case Same then\n        1\n    end match\nend f\n",
    );
    let reports = check(vec![a, b, main]);
    let codes: Vec<_> = reports[2].diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(codes, vec!["E0203"], "{}", rendered(&reports[2]));
    assert!(rendered(&reports[2]).contains("a::A::Same, b::B::Same"));
}

#[test]
fn nested_types() {
    let src = "use std.db.Db\n\nfn f(db: Db.Write) -> Db.Error\ndo\n    ?\nend f\n";
    let report = check_source("main", src);
    assert!(report.is_ok(), "{}", rendered(&report));
    assert!(target_of(&report, "Write").contains(&"std.db::Db::Write".to_string()));

    let typo = "use std.db.Db\n\nfn f(db: Db.Wrte) -> Int\ndo\n    1\nend f\n";
    assert_eq!(codes(typo), vec!["E0202"]);
    assert!(fixed(typo).0.contains("db: Db.Write"));
    assert_eq!(codes("type Nope.Inner = Int\n"), vec!["E0202"]);
    assert!(
        codes(
            "record Outer\n    x: Int\nend Outer\n\ntype Outer.Id = Int\n\nconst o: Outer.Id = 1\n"
        )
        .is_empty()
    );
    let deep = "use std.db.Db\n\nfn f(db: Db.Write.Deep) -> Int\ndo\n    1\nend f\n";
    assert_eq!(codes(deep), vec!["E0202"]);
}

#[test]
fn generic_impls_and_extern_methods_resolve() {
    let src = "record Box<T>\n    item: T\nend Box\n\nimpl<T> Box<T>\n    extern fn get(self) -> T\n\n    fn get_or(self, fallback: T) -> T\n    do\n        fallback\n    end get_or\nend impl\n";
    let report = check_source("main", src);
    assert!(report.diagnostics.is_empty(), "{}", rendered(&report));
}

#[test]
fn names_inside_fstrings_resolve() {
    let src = "fn f(total: Int) -> String\ndo\n    f\"total: {totl}\"\nend f\n";
    assert_eq!(codes(src), vec!["E0200"]);
    assert!(fixed(src).0.contains("f\"total: {total}\""));
}

#[test]
fn variants_of_an_imported_types_nested_enum_need_no_qualification() {
    let src = "use std.fs.Fs\n\nfn f(r: Result<String, Fs.Error>) -> Int\ndo\n    match r\n    case Err(NotFound { .. }) then\n        1\n    case _ then\n        0\n    end match\nend f\n";
    assert_eq!(codes(src), Vec::<&str>::new());
    assert_eq!(
        codes(&src.replace("use std.fs.Fs\n\n", "")),
        ["E0202", "E0200"]
    );
}

#[test]
fn assigning_a_captured_variable_is_an_error() {
    let lambda = |body: &str| {
        format!(
            "fn f() -> Int\ndo\n    var calls = 0\n    let g = fn() do\n{body}\n    end fn\n    g() + calls\nend f\n"
        )
    };
    assert_eq!(
        codes(&lambda("        calls = calls + 1\n        calls")),
        vec!["E0206"]
    );
    assert!(
        codes(&lambda(
            "        var own = calls\n        own = own + 1\n        own"
        ))
        .is_empty()
    );
    let nested = "fn f() -> Int\ndo\n    let g = fn() do\n        var n = 0\n        let h = fn() do\n            n = 1\n            n\n        end fn\n        h()\n    end fn\n    g()\nend f\n";
    assert_eq!(codes(nested), vec!["E0206"]);
}

#[test]
fn changing_a_captured_variable_through_var_self_is_an_error() {
    let src = "record C\n    n: Int\nend C\n\nimpl C\n    fn bump(var self)\n    do\n        self.n = self.n + 1\n    end bump\nend impl\n\nfn f() -> Int\ndo\n    var c = C { n: 0 }\n    let g = fn() do\n        c.bump()\n        var own = c\n        own.bump()\n        own.n\n    end fn\n    g() + c.n\nend f\n";
    assert_eq!(codes(src), vec!["E0206"], "{src}");
}

#[test]
fn function_values_are_called_without_labels() {
    let src = "fn add(a: Int, b: Int) -> Int\ndo\n    a + b\nend add\n\nfn f(combine: fn(Int, Int) -> Int) -> Int\ndo\n    let g = fn(x, y) do x * y end fn\n    combine(1, 2) + g(3, 4) + add(a: 1, b: 2)\nend f\n";
    assert!(codes(src).is_empty(), "{:?}", codes(src));
    let named = src.replace("add(a: 1, b: 2)", "add(1, 2)");
    assert_eq!(codes(&named), vec!["E0102"]);
}

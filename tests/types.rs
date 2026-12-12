//! Type checking (M2): the E03xx codes, their fixes, inference and typed holes.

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

fn codes(src: &str) -> Vec<&'static str> {
    check_source("main", src)
        .diagnostics
        .iter()
        .map(|d| d.code)
        .filter(|c| !c.starts_with('W'))
        .collect()
}

fn ok(src: &str) {
    let report = check_source("main", src);
    assert!(report.is_ok(), "{}\n{src}", rendered(&report));
}

/// Applies every fix, then returns the new text and its remaining error codes.
fn fixed(src: &str) -> (String, Vec<&'static str>) {
    let report = check_source("main", src);
    let text = apply_fixes(src, &report.diagnostics);
    (text.clone(), codes(&text))
}

const SHAPES: &str = "record Point\n    x: Int\n    y: Int\nend Point\n\nenum Shape\n    Circle(Int)\n    Square { side: Int }\n    Empty\nend Shape\n\n";

fn with_shapes(rest: &str) -> String {
    format!("{SHAPES}{rest}")
}

#[test]
fn examples_and_std_type_check() {
    for (module, path) in [
        ("bank", "examples/bank.writ"),
        ("algorithms", "examples/algorithms.writ"),
    ] {
        let src = std::fs::read_to_string(path).unwrap();
        let report = check_source(module, &src);
        assert!(report.diagnostics.is_empty(), "{}", rendered(&report));
    }
    for report in check(Vec::new()) {
        assert!(report.diagnostics.is_empty(), "{}", rendered(&report));
    }
}

#[test]
fn mismatched_types() {
    assert_eq!(
        codes("fn f() -> Int\ndo\n    \"text\"\nend f\n"),
        vec!["E0300"]
    );
    assert_eq!(
        codes("fn f(x: Int) -> Bool\n    requires x\ndo\n    true\nend f\n"),
        vec!["E0300"]
    );
    assert_eq!(
        codes("fn f(x: Int) -> Int\ndo\n    if x then 1 else 2 end if\nend f\n"),
        vec!["E0300"]
    );
    assert_eq!(
        codes("fn f() -> List<Int>\ndo\n    [1, \"two\"]\nend f\n"),
        vec!["E0300"]
    );
    assert_eq!(
        codes(
            "fn f() -> Int\ndo\n    var t = 0\n    for c in \"abc\" do\n        t = t + 1\n    end for\n    t\nend f\n"
        ),
        vec!["E0300"]
    );
    ok("fn f(x: Int) -> Int\ndo\n    if x > 0 then\n        return 1\n    end if\n    2\nend f\n");
}

#[test]
fn fields_and_records() {
    assert_eq!(
        codes(&with_shapes("fn f(p: Point) -> Int\ndo\n    p.z\nend f\n")),
        vec!["E0301"]
    );
    let typo = with_shapes("fn f(p: Point) -> Int\ndo\n    p.yy\nend f\n");
    let (text, left) = fixed(&typo);
    assert!(text.contains("    p.y\n"), "{text}");
    assert!(left.is_empty());
    assert_eq!(
        codes(&with_shapes(
            "fn f(p: Point) -> Point\ndo\n    p with { z: 1 }\nend f\n"
        )),
        vec!["E0301"]
    );
    let method = "fn f(xs: List<Int>) -> Int\ndo\n    xs.len\nend f\n";
    assert_eq!(codes(method), vec!["E0301"]);
    assert!(fixed(method).0.contains("xs.len()"));

    let missing = with_shapes("fn f() -> Point\ndo\n    Point { x: 1 }\nend f\n");
    assert_eq!(codes(&missing), vec!["E0302"]);
    let (text, left) = fixed(&missing);
    assert!(text.contains("Point { x: 1, y: ? }"), "{text}");
    assert!(left.is_empty(), "{left:?}");
    let empty = with_shapes("fn f() -> Shape\ndo\n    Square {}\nend f\n");
    assert!(fixed(&empty).0.contains("Square { side: ? }"));
    let pattern = with_shapes(
        "fn f(p: Point) -> Int\ndo\n    match p\n    case Point { x } then\n        x\n    end match\nend f\n",
    );
    assert_eq!(codes(&pattern), vec!["E0302"]);
    assert!(fixed(&pattern).0.contains("case Point { x, .. } then"));
}

#[test]
fn match_must_be_exhaustive() {
    let src = with_shapes(
        "fn f(s: Shape) -> Int\ndo\n    match s\n    case Circle(r) then\n        r\n    end match\nend f\n",
    );
    assert_eq!(codes(&src), vec!["E0303"]);
    let (text, left) = fixed(&src);
    assert!(
        text.contains(
            "    case Square { .. } then\n        ?\n    case Empty then\n        ?\n    end match"
        ),
        "{text}"
    );
    assert!(left.is_empty(), "{left:?}");
    ok(&with_shapes(
        "fn f(s: Shape) -> Int\ndo\n    match s\n    case Circle(r) then\n        r\n    case _ then\n        0\n    end match\nend f\n",
    ));
    let guarded = with_shapes(
        "fn f(s: Shape) -> Int\ndo\n    match s\n    case Circle(r) if r > 0 then\n        r\n    case Square { .. } then\n        1\n    case Empty then\n        0\n    end match\nend f\n",
    );
    assert_eq!(
        codes(&guarded),
        vec!["E0303"],
        "a guarded arm covers nothing"
    );
    assert_eq!(
        codes(
            "fn f(b: Bool) -> Int\ndo\n    match b\n    case true then\n        1\n    end match\nend f\n"
        ),
        vec!["E0303"]
    );
    assert_eq!(
        codes(
            "fn f(n: Int) -> Int\ndo\n    match n\n    case 0 then\n        1\n    end match\nend f\n"
        ),
        vec!["E0303"]
    );
    assert_eq!(
        codes(
            "fn f(o: Option<Int>) -> Int\ndo\n    match o\n    case Some(0) then\n        1\n    case None then\n        0\n    end match\nend f\n"
        ),
        vec!["E0303"]
    );
}

#[test]
fn arity_and_labels() {
    let fns = "fn add(a: Int, b: Int) -> Int\ndo\n    a + b\nend add\n\n";
    let missing = format!("{fns}fn f() -> Int\ndo\n    add(a: 1)\nend f\n");
    assert_eq!(codes(&missing), vec!["E0304"]);
    assert!(fixed(&missing).0.contains("add(a: 1, b: ?)"));
    let typo = format!("{fns}fn f() -> Int\ndo\n    add(a: 1, bb: 2)\nend f\n");
    assert_eq!(codes(&typo), vec!["E0305"]);
    let (text, left) = fixed(&typo);
    assert!(text.contains("add(a: 1, b: 2)"), "{text}");
    assert!(left.is_empty());
    assert_eq!(
        codes(&format!(
            "{fns}fn f() -> Int\ndo\n    add(a: 1, a: 2)\nend f\n"
        )),
        vec!["E0304", "E0305"]
    );
    assert_eq!(
        codes("fn one(x: Int) -> Int\ndo\n    x\nend one\n\nfn f() -> Int\ndo\n    one()\nend f\n"),
        vec!["E0304"]
    );
    assert_eq!(
        codes("fn f(g: fn(Int) -> Int) -> Int\ndo\n    g(1)\nend f\n"),
        Vec::<&str>::new()
    );
}

#[test]
fn question_mark_needs_a_compatible_return_type() {
    assert_eq!(
        codes("fn f(s: String) -> Int\ndo\n    s.to_int()?\nend f\n"),
        vec!["E0306"]
    );
    assert_eq!(
        codes(
            "enum E\n    Bad\nend E\n\nfn f(s: String) -> Result<Int, E>\ndo\n    Ok(s.to_int()?)\nend f\n"
        ),
        vec!["E0306"]
    );
    assert_eq!(
        codes("fn f(x: Int) -> Result<Int, String>\ndo\n    Ok(x?)\nend f\n"),
        vec!["E0306"]
    );
    ok("fn f(s: String) -> Result<Int, String>\ndo\n    Ok(s.to_int()? + 1)\nend f\n");
    ok("fn f(xs: List<Int>) -> Option<Int>\ndo\n    Some(xs.first()? + 1)\nend f\n");
}

#[test]
fn methods_operators_and_calls() {
    let typo = "fn f(xs: List<Int>) -> Int\ndo\n    xs.lenn()\nend f\n";
    assert_eq!(codes(typo), vec!["E0307"]);
    assert!(fixed(typo).0.contains("xs.len()"));
    assert_eq!(
        codes("fn f() -> List<Int>\ndo\n    List.len()\nend f\n"),
        vec!["E0307"]
    );
    assert_eq!(
        codes("fn f() -> Bool\ndo\n    true + false\nend f\n"),
        vec!["E0308"]
    );
    assert_eq!(
        codes("fn f() -> Bool\ndo\n    \"a\" * \"b\" == \"ab\"\nend f\n"),
        vec!["E0308"]
    );
    assert_eq!(
        codes("fn f() -> Int\ndo\n    let x = 1\n    x(2)\nend f\n"),
        vec!["E0312"]
    );
}

#[test]
fn only_var_bindings_can_be_assigned() {
    let src = "fn f() -> Int\ndo\n    let k = 1\n    k = 2\n    k\nend f\n";
    assert_eq!(codes(src), vec!["E0309"]);
    let (text, left) = fixed(src);
    assert!(text.contains("    var k = 1\n"), "{text}");
    assert!(left.is_empty());
    assert_eq!(
        codes("fn f(k: Int) -> Int\ndo\n    k = 2\n    k\nend f\n"),
        vec!["E0309"]
    );
}

const LEDGER: &str = "interface Store\n    fn get(self, key: Int) -> Int\n        intent \"G.\"\n\n    fn put(self, key: Int, value: Int) -> Store\n        intent \"P.\"\nend Store\n\nrecord Memory\n    items: List<Int>\nend Memory\n\n";

#[test]
fn impls_define_every_interface_method() {
    let src = format!(
        "{LEDGER}impl Store for Memory\n    fn get(self, key: Int) -> Int\n    do\n        key\n    end get\nend impl\n"
    );
    assert_eq!(codes(&src), vec!["E0310"]);
    let (text, left) = fixed(&src);
    assert!(
        text.contains("    end get\n\n    fn put(self, key: Int, value: Int) -> Store\n    do\n        ?\n    end put\nend impl\n"),
        "{text}"
    );
    assert!(left.is_empty(), "{left:?}\n{text}");
    let extra = format!(
        "{LEDGER}impl Store for Memory\n    fn get(self, key: Int) -> Int\n    do\n        key\n    end get\n\n    fn put(self, key: Int, value: Int) -> Store\n    do\n        self\n    end put\n\n    fn more(self) -> Int\n    do\n        1\n    end more\nend impl\n"
    );
    assert_eq!(codes(&extra), vec!["E0311"]);
}

#[test]
fn values_coerce_to_the_interfaces_they_implement() {
    let impl_block = "impl Store for Memory\n    fn get(self, key: Int) -> Int\n    do\n        key\n    end get\n\n    fn put(self, key: Int, value: Int) -> Store\n    do\n        self\n    end put\nend impl\n\n";
    let use_it = "fn read(store: Store) -> Int\ndo\n    store.get(1)\nend read\n\nfn f(m: Memory) -> Int\ndo\n    read(m)\nend f\n";
    ok(&format!("{LEDGER}{impl_block}{use_it}"));
    assert_eq!(codes(&format!("{LEDGER}{use_it}")), vec!["E0300"]);
}

#[test]
fn generics_are_inferred() {
    ok(
        "fn twice<T>(x: T, f: fn(T) -> T) -> T\ndo\n    f(f(x))\nend twice\n\nfn g() -> Int\ndo\n    twice(x: 1, f: fn(n) do n + 1 end fn)\nend g\n",
    );
    ok(
        "fn g(xs: List<Int>) -> List<String>\ndo\n    xs.map(fn(n) do n.to_string() end fn)\nend g\n",
    );
    assert_eq!(
        codes(
            "fn g(xs: List<Int>) -> List<Int>\ndo\n    xs.map(fn(n) do n.to_string() end fn)\nend g\n"
        ),
        vec!["E0300"]
    );
    ok("fn g() -> Int\ndo\n    let xs: List<Int> = List.empty()\n    xs.len()\nend g\n");
    ok(
        "use std.collections.Map\n\nfn g() -> Option<String>\ndo\n    Map.empty().insert(key: 1, value: \"one\").get(1)\nend g\n",
    );
    ok("fn g(name: String, n: Int) -> String\ndo\n    f\"{name} has {n + 1} items\"\nend g\n");
}

#[test]
fn holes_report_their_expected_type() {
    let src =
        "fn f(a: Int, label: String, b: Int) -> Int\ndo\n    let c = a + 1\n    ?todo\nend f\n";
    let report = check_source("main", src);
    assert!(report.is_ok(), "{}", rendered(&report));
    assert_eq!(report.holes.len(), 1);
    let hole = &report.holes[0];
    assert_eq!(hole.name.as_deref(), Some("todo"));
    assert_eq!(hole.expected, "Int");
    assert_eq!(hole.candidates, vec!["c", "b", "a"]);
    let nested = check_source(
        "main",
        "fn f(xs: List<Int>) -> List<String>\ndo\n    xs.map(fn(n) do ? end fn)\nend f\n",
    );
    assert_eq!(nested.holes[0].expected, "String");
    assert!(nested.holes[0].candidates.is_empty());
}

#[test]
fn errors_in_other_modules_do_not_block_signatures() {
    let lib = SourceFile {
        module: "lib".to_string(),
        path: "lib.writ".to_string(),
        src: "pub fn answer() -> Int\n    intent \"A.\"\ndo\n    \"wrong\"\nend answer\n"
            .to_string(),
    };
    let main = SourceFile {
        module: "main".to_string(),
        path: "main.writ".to_string(),
        src: "use lib.answer\n\nfn f() -> String\ndo\n    answer()\nend f\n".to_string(),
    };
    let reports = check(vec![lib, main]);
    let lib_codes: Vec<_> = reports[0].diagnostics.iter().map(|d| d.code).collect();
    let main_codes: Vec<_> = reports[1].diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(lib_codes, vec!["E0300"]);
    assert_eq!(
        main_codes,
        vec!["E0300"],
        "main still sees `answer() -> Int`"
    );
}

const SHOW: &str = "interface Show\n    fn show(self) -> String\n        intent \"S.\"\nend Show\n\nrecord Label\n    text: String\nend Label\n\nimpl Show for Label\n    fn show(self) -> String\n    do\n        self.text\n    end show\nend impl\n\nfn render<T: Show>(item: T) -> String\ndo\n    item.show()\nend render\n\n";

#[test]
fn generic_bounds_are_checked() {
    ok(&format!(
        "{SHOW}fn f(l: Label) -> String\ndo\n    render(l)\nend f\n"
    ));
    assert_eq!(
        codes(&format!(
            "{SHOW}fn f() -> String\ndo\n    render(1)\nend f\n"
        )),
        vec!["E0313"]
    );
    ok(&format!(
        "{SHOW}fn twice<U: Show>(item: U) -> String\ndo\n    render(item) + item.show()\nend twice\n"
    ));
    assert_eq!(
        codes(&format!(
            "{SHOW}fn loose<U>(item: U) -> String\ndo\n    render(item)\nend loose\n"
        )),
        vec!["E0313"]
    );
    assert_eq!(
        codes(&format!(
            "{SHOW}fn g<U: Show>(item: U) -> String\ndo\n    item.shw()\nend g\n"
        )),
        vec!["E0307"]
    );
    ok(&format!(
        "{SHOW}fn as_show(l: Label) -> Show\ndo\n    l\nend as_show\n\nfn up<U: Show>(item: U) -> Show\ndo\n    item\nend up\n"
    ));
}

#[test]
fn refinements_are_type_checked() {
    ok(
        "const limit: Int = 10\n\ntype Small = Int where 0..limit and != 5\n\ntype Names = List<String> where nonempty\n",
    );
    assert_eq!(codes("type T = Int where > \"zero\"\n"), vec!["E0300"]);
    assert_eq!(codes("type T = Bool where > true\n"), vec!["E0308"]);
    assert_eq!(
        codes("type T = String where 0..10\n"),
        vec!["E0300", "E0308", "E0300"]
    );
    assert_eq!(codes("type T = Int where sorted\n"), vec!["E0300"]);
    assert_eq!(
        codes("const n: Int = 1\n\ntype T = Int where n\n"),
        vec!["E0312"]
    );
    let with_args = "fn between(x: Int, low: Int, high: Int) -> Bool\ndo\n    x >= low and x < high\nend between\n\n";
    ok(&format!(
        "{with_args}type T = Int where between(low: 1, high: 9)\n"
    ));
    assert_eq!(
        codes(&format!("{with_args}type T = Int where between(low: 1)\n")),
        vec!["E0304"]
    );
    assert_eq!(
        codes("fn f(x: Int where > \"a\") -> Int\ndo\n    x\nend f\n"),
        vec!["E0300"]
    );
    assert_eq!(
        codes("fn f() -> Int\ndo\n    let x: Int where >= 1.5 = 2\n    x\nend f\n"),
        vec!["E0300"]
    );
}

fn all_codes(src: &str) -> Vec<&'static str> {
    check_source("main", src)
        .diagnostics
        .iter()
        .map(|d| d.code)
        .collect()
}

fn message_of(src: &str, code: &str) -> String {
    let report = check_source("main", src);
    let d = report
        .diagnostics
        .iter()
        .find(|d| d.code == code)
        .expect("diagnostic");
    d.message.clone()
}

#[test]
fn exhaustiveness_is_precise() {
    let complete = "fn f(o: Option<Bool>) -> Int\ndo\n    match o\n    case Some(true) then\n        1\n    case Some(false) then\n        2\n    case None then\n        0\n    end match\nend f\n";
    assert!(all_codes(complete).is_empty(), "{:?}", all_codes(complete));
    let partial = "fn f(o: Option<Bool>) -> Int\ndo\n    match o\n    case Some(true) then\n        1\n    case None then\n        0\n    end match\nend f\n";
    assert_eq!(
        message_of(partial, "E0303"),
        "`match` does not cover `Some(false)`"
    );
    let (text, left) = fixed(partial);
    assert!(
        text.contains("    case Some(false) then\n        ?\n    end match"),
        "{text}"
    );
    assert!(left.is_empty());

    let nested = "enum Light\n    Red\n    Green\nend Light\n\nrecord Pair\n    a: Light\n    b: Bool\nend Pair\n\nfn f(p: Pair) -> Int\ndo\n    match p\n    case Pair { a: Red, b } then\n        1\n    case Pair { a: Green, b: true } then\n        2\n    end match\nend f\n";
    assert_eq!(
        message_of(nested, "E0303"),
        "`match` does not cover `Pair { a: Green, b: false, .. }`"
    );
    assert_eq!(
        message_of(
            "fn f(n: Int) -> Int\ndo\n    match n\n    case 0 then\n        1\n    case 1 then\n        2\n    end match\nend f\n",
            "E0303"
        ),
        "`match` does not cover `_`"
    );
}

#[test]
fn unreachable_arms_are_warnings() {
    let src = "fn f(o: Option<Int>) -> Int\ndo\n    match o\n    case Some(x) then\n        x\n    case None then\n        0\n    case Some(1) then\n        1\n    end match\nend f\n";
    assert_eq!(all_codes(src), vec!["W0300"]);
    let after_wild = "fn f(n: Int) -> Int\ndo\n    match n\n    case _ then\n        0\n    case 1 then\n        1\n    end match\nend f\n";
    assert_eq!(all_codes(after_wild), vec!["W0300"]);
    let guarded = "fn f(n: Int) -> Int\ndo\n    match n\n    case x if x > 0 then\n        x\n    case 1 then\n        1\n    case _ then\n        0\n    end match\nend f\n";
    assert!(all_codes(guarded).is_empty(), "a guarded arm hides nothing");
}

#[test]
fn mutation_is_declared_with_var() {
    let rec = "record Counter\n    n: Int\nend Counter\n\n";
    ok(&format!(
        "{rec}fn f() -> Int\ndo\n    var c = Counter {{ n: 0 }}\n    c.n = 1\n    c.n\nend f\n"
    ));
    let let_bound = format!(
        "{rec}fn f() -> Int\ndo\n    let c = Counter {{ n: 0 }}\n    c.n = 1\n    c.n\nend f\n"
    );
    assert_eq!(codes(&let_bound), vec!["E0309"]);
    assert!(message_of(&let_bound, "E0309").starts_with("cannot assign to a field of `c`"));
    assert!(
        fixed(&let_bound).1.is_empty(),
        "the fix declares `c` with `var`"
    );
    assert_eq!(
        codes("const k: Int = 1\n\nfn f() -> Int\ndo\n    k = 2\n    k\nend f\n"),
        vec!["E0309"]
    );

    let param = format!("{rec}fn f(c: Counter) -> Int\ndo\n    c.n = 1\n    c.n\nend f\n");
    assert_eq!(codes(&param), vec!["E0309"]);
    let (text, left) = fixed(&param);
    assert!(text.contains("fn f(var c: Counter)"), "{text}");
    assert!(left.is_empty());

    let bump = "impl Counter\n    fn bump(self) -> Int\n    do\n        self.n = self.n + 1\n        self.n\n    end bump\nend impl\n";
    let src = format!("{rec}{bump}");
    assert_eq!(codes(&src), vec!["E0309"]);
    let (text, left) = fixed(&src);
    assert!(text.contains("fn bump(var self) -> Int"), "{text}");
    assert!(left.is_empty());
}

#[test]
fn callers_of_mutating_functions_pass_var_places() {
    let rec = "record Counter\n    n: Int\nend Counter\n\nimpl Counter\n    fn bump(var self) -> Int\n    do\n        self.n = self.n + 1\n        self.n\n    end bump\n\n    fn peek(self) -> Int\n    do\n        self.n\n    end peek\nend impl\n\nfn reset(var c: Counter) -> Unit\ndo\n    c.n = 0\nend reset\n\n";
    ok(&format!(
        "{rec}fn f() -> Int\ndo\n    var c = Counter {{ n: 0 }}\n    reset(c)\n    c.bump()\nend f\n"
    ));
    let let_recv =
        format!("{rec}fn f() -> Int\ndo\n    let c = Counter {{ n: 0 }}\n    c.bump()\nend f\n");
    assert_eq!(codes(&let_recv), vec!["E0309"]);
    assert!(
        message_of(&let_recv, "E0309")
            .starts_with("`bump` changes its receiver (`var self`), but `c` cannot change")
    );
    assert_eq!(
        codes(&format!(
            "{rec}fn f(c: Counter) -> Unit\ndo\n    reset(c)\nend f\n"
        )),
        vec!["E0309"]
    );
    assert_eq!(
        codes(&format!(
            "{rec}fn f() -> Int\ndo\n    Counter {{ n: 0 }}.bump()\nend f\n"
        )),
        vec!["E0309"]
    );
    let in_method = format!(
        "{rec}impl Counter\n    fn twice(self) -> Int\n    do\n        self.bump()\n    end twice\nend impl\n"
    );
    assert_eq!(codes(&in_method), vec!["E0309"]);
    ok(&format!(
        "{rec}impl Counter\n    fn twice(var self) -> Int\n    do\n        self.bump()\n        self.peek()\n    end twice\nend impl\n"
    ));
}

#[test]
fn uninferable_lets_need_an_annotation() {
    let src = "fn f() -> Int\ndo\n    let xs = List.empty()\n    xs.len()\nend f\n";
    assert_eq!(codes(src), vec!["E0314"]);
    assert_eq!(
        message_of(src, "E0314"),
        "cannot infer the type of `xs`: so far it is `List<_>`"
    );
    ok("fn f() -> Int\ndo\n    let xs: List<Int> = List.empty()\n    xs.len()\nend f\n");
    ok("fn f() -> List<Int>\ndo\n    var xs = List.empty()\n    xs = xs.push(1)\n    xs\nend f\n");
    ok("fn f() -> Int\ndo\n    let x = ?\n    1\nend f\n");
}

#[test]
fn var_arguments_have_exactly_the_parameter_type() {
    let src = format!(
        "{LEDGER}impl Store for Memory\n    fn get(self, key: Int) -> Int\n    do\n        key\n    end get\n\n    fn put(self, key: Int, value: Int) -> Store\n    do\n        self\n    end put\nend impl\n\nfn reset(var s: Store) -> Unit\ndo\n    s = s.put(key: 0, value: 0)\nend reset\n\nfn f() -> Unit\ndo\n    var m = Memory {{ items: [] }}\n    reset(m)\nend f\n"
    );
    assert_eq!(codes(&src), vec!["E0300"]);
    let (text, left) = fixed(&src);
    assert!(
        text.contains("    var m: Store = Memory { items: [] }"),
        "{text}"
    );
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_list_loop_invariant_cannot_mention_the_item() {
    let src = "fn f(xs: List<Int>) -> Int\ndo\n    var t = 0\n    for x in xs\n        invariant x >= 0\n    do\n        t = t + x\n    end for\n    t\nend f\n";
    let report = writ::check_source("main", src);
    let codes: Vec<&str> = report.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(codes, ["E0500"]);
    assert!(
        report.diagnostics[0]
            .help
            .as_ref()
            .unwrap()
            .contains("0..items.len()")
    );
}

const BIGGER: &str = "interface Sized\n    fn bigger(self, other: Self) -> Bool\n        intent \"Larger than other.\"\nend Sized\n\nrecord Box\n    side: Int\nend Box\n\nimpl Sized for Box\n    fn bigger(self, other: Self) -> Bool\n    do\n        self.side > other.side\n    end bigger\nend impl\n\nfn largest<T: Sized>(a: T, b: T) -> T\ndo\n    if a.bigger(b) then a else b end if\nend largest\n\n";

#[test]
fn self_stands_for_the_implementing_type() {
    ok(&format!(
        "{BIGGER}fn main_box() -> Box\ndo\n    largest(a: Box {{ side: 1 }}, b: Box {{ side: 2 }})\nend main_box\n"
    ));
    // `other: Self` in the impl is `Box`: a `Box` field is reachable, an Int is not a `Box`.
    assert_eq!(
        codes(&format!(
            "{BIGGER}fn wrong(b: Box) -> Bool\ndo\n    b.bigger(3)\nend wrong\n"
        )),
        ["E0300"]
    );
}

#[test]
fn an_interface_using_self_is_only_a_bound() {
    assert_eq!(
        codes(&format!(
            "{BIGGER}fn hold(s: Sized) -> Sized\ndo\n    s\nend hold\n\nfn make() -> Sized\ndo\n    hold(Box {{ side: 1 }})\nend make\n"
        )),
        ["E0315"]
    );
    let report = check_source(
        "main",
        "fn first<T: Ord>(xs: List<T> where nonempty) -> T\ndo\n    xs.sort().at(0)\nend first\n\nfn f() -> Ord\ndo\n    3\nend f\n",
    );
    let d = report
        .diagnostics
        .iter()
        .find(|d| d.code == "E0315")
        .expect("E0315");
    assert!(
        d.message
            .contains("`Ord` relates a value to others of its own type")
    );
}

#[test]
fn records_and_enums_are_ordered_when_their_fields_are() {
    ok(
        "record P\n    x: Int\n    name: String\nend P\n\nenum E\n    A(P)\n    B { items: List<Float> }\nend E\n\nfn sorted_ps(ps: List<P>) -> List<P>\ndo\n    ps.sort()\nend sorted_ps\n\nfn sorted_es(es: List<E>) -> List<E>\ndo\n    es.sort()\nend sorted_es\n\nfn order(a: Option<P>, b: Option<P>) -> Ordering\ndo\n    a.compare(b)\nend order\n",
    );
    assert_eq!(
        codes(
            "record F\n    f: fn(Int) -> Int\nend F\n\nfn bad(fs: List<F>) -> List<F>\ndo\n    fs.sort()\nend bad\n"
        ),
        ["E0313"]
    );
    assert_eq!(
        codes(
            "record F\n    f: fn(Int) -> Int\nend F\n\nfn bad(a: F, b: F) -> Ordering\ndo\n    a.compare(b)\nend bad\n"
        ),
        ["E0313"]
    );
}

#[test]
fn the_standard_library_checks_cleanly() {
    // A std error is never shown to users, but leaves its code untyped.
    for report in check(Vec::new()) {
        let codes: Vec<_> = report
            .diagnostics
            .iter()
            .map(|d| (d.code, d.span))
            .collect();
        assert!(codes.is_empty(), "{}: {codes:?}", report.path);
    }
}

#[test]
fn a_variant_named_like_a_type_matches_unqualified() {
    ok(
        "use std.data.Data\n\nfn kind(d: Data) -> Int\ndo\n    match d\n    case Null then\n        0\n    case Bool(_) then\n        1\n    case Int(n) then\n        n\n    case Float(_) then\n        2\n    case Text(_) then\n        3\n    case Bytes(_) then\n        4\n    case List(_) then\n        5\n    case Table(_) then\n        6\n    case Time(_) then\n        7\n    end match\nend kind\n",
    );
}

#[test]
fn dropping_a_pure_result_is_a_warning() {
    let src = "use std.console.Console\n\nfn f(console: Console) -> Int\ndo\n    var xs = [1]\n    xs.push(2)\n    xs = xs.push(3)\n    xs.map(fn(x) do x end fn)\n    console.print(\"x\")\n    xs.len()\nend f\n";
    let report = check_source("main", src);
    let warnings: Vec<&str> = report.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(warnings, vec!["W0202"], "{}", rendered(&report));
    assert!(rendered(&report).contains("`xs = xs.push(...)`"));
}

//! Capabilities (M3): only the standard library declares them, they are never
//! stored in data, and `writ caps` lists what each function receives.

use writ::program::check_source;

fn codes(src: &str) -> Vec<&'static str> {
    check_source("main", src)
        .diagnostics
        .iter()
        .map(|d| d.code)
        .collect()
}

const IMPORTS: &str = "use std.db.Db\nuse std.time.Clock\n\n";

#[test]
fn capabilities_cannot_be_stored() {
    assert_eq!(
        codes(&format!(
            "{IMPORTS}record R\n    db: Db.Write\n    t: List<Clock>\nend R\n"
        )),
        vec!["E0400", "E0400"]
    );
    assert_eq!(
        codes(&format!(
            "{IMPORTS}enum E\n    Writer(Db.Write)\n    Timer {{ clock: Clock }}\nend E\n"
        )),
        vec!["E0400", "E0400"]
    );
    assert!(
        codes(&format!(
            "{IMPORTS}record R\n    run: fn(Db.Write) -> Int\nend R\n"
        ))
        .contains(&"W0200"),
        "a function type is not a stored capability"
    );
}

#[test]
fn only_std_declares_capabilities() {
    assert_eq!(
        codes("extern type Mine\n\nimpl Capability for Mine\nend impl\n"),
        vec!["E0401"]
    );
}

#[test]
fn unused_capabilities_are_warnings() {
    let src = format!(
        "{IMPORTS}fn f(db: Db.Write, clock: Clock) -> Int\ndo\n    g(db)\nend f\n\nfn g(db: Db.Write) -> Int\ndo\n    let x = db\n    1\nend g\n"
    );
    let report = check_source("main", &src);
    let codes: Vec<_> = report.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(codes, vec!["W0400", "W0201"]);
    assert!(report.diagnostics[0].message.contains("`clock`"));
    let iface = format!(
        "{IMPORTS}interface Store\n    fn put(self, db: Db.Write) -> Int\n        intent \"P.\"\nend Store\n\nrecord S\n    n: Int\nend S\n\nimpl Store for S\n    fn put(self, db: Db.Write) -> Int\n    do\n        1\n    end put\nend impl\n"
    );
    assert!(
        !self::codes(&iface).contains(&"W0400"),
        "an interface method keeps its parameters"
    );
}

#[test]
fn caps_lists_each_function() {
    let src = format!(
        "{IMPORTS}fn f(db: Db.Write, n: Int) -> Int\ndo\n    g(db)\nend f\n\nfn g(db: Db.Write) -> Int\ndo\n    let unused = db\n    n_pure()\nend g\n\nfn n_pure() -> Int\ndo\n    1\nend n_pure\n"
    );
    let report = check_source("main", &src);
    let shown: Vec<(String, Vec<String>)> = report
        .caps
        .iter()
        .map(|f| {
            (
                f.name.clone(),
                f.capabilities
                    .iter()
                    .map(|c| format!("{}: {}", c.param, c.ty))
                    .collect(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        vec![
            ("f".to_string(), vec!["db: Db.Write".to_string()]),
            ("g".to_string(), vec!["db: Db.Write".to_string()]),
            ("n_pure".to_string(), Vec::new()),
        ]
    );
}

#[test]
fn tests_and_main_take_only_capabilities() {
    let ok = format!(
        "{IMPORTS}test \"writes\"(db: Db.Write, clock: Clock) do\n    let d = db\n    let c = clock\n    assert true\nend test\n"
    );
    let report = check_source("main", &ok);
    assert!(report.is_ok(), "{:?}", codes(&ok));
    let names: Vec<&str> = report.caps.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["test \"writes\""]);
    assert_eq!(report.caps[0].capabilities.len(), 2);
    assert_eq!(
        codes(&format!(
            "{IMPORTS}test \"t\"(n: Int) do\n    assert n > 0\nend test\n"
        )),
        vec!["W0200", "W0200", "E0402"]
    );
    assert_eq!(
        codes(&format!(
            "{IMPORTS}test \"t\"(db: Db.Write) do\n    assert true\nend test\n"
        )),
        vec!["W0200", "W0400"]
    );

    let main_ok = "use std.time.Clock\n\npub fn main(clock: Clock) -> Result<Unit, String>\n    intent \"Entry point.\"\ndo\n    let c = clock\n    Ok(Unit)\nend main\n";
    assert!(
        check_source("main", main_ok).is_ok(),
        "{:?}",
        codes(main_ok)
    );
    assert_eq!(
        codes("pub fn main(n: Int) -> Unit\n    intent \"E.\"\ndo\n    note \"x\"\nend main\n"),
        vec!["E0402"]
    );
    assert_eq!(
        codes("pub fn main() -> Int\n    intent \"E.\"\ndo\n    1\nend main\n"),
        vec!["E0403"]
    );
}

#[test]
fn caps_show_where_each_capability_goes() {
    let src = format!(
        "{IMPORTS}fn save(db: Db.Write, clock: Clock) -> Int\ndo\n    log(db)\n    if true then\n        store(db: db, at: clock)\n    end if\n    1\nend save\n\nfn log(db: Db.Write) -> Unit\ndo\n    let x = db\nend log\n\nfn store(db: Db.Write, at: Clock) -> Unit\ndo\n    let x = db\n    let y = at\nend store\n"
    );
    let report = check_source("main", &src);
    let save = &report.caps[0];
    assert_eq!(save.capabilities[0].passed_to, vec!["log", "store"]);
    assert_eq!(save.capabilities[1].passed_to, vec!["store"]);
}

#[test]
fn stubs_are_only_for_tests_and_capabilities_can_be_returned() {
    let src = "use std.fs.Fs\nuse std.net.Net\n\nfn fake(net: Net) -> Unit\ndo\n    net.stub(url: \"u\", response: Net.Response { status: 200, body: \"\".to_bytes() })\nend fake\n\nfn data(fs: Fs) -> Fs\ndo\n    fs.within(\"data\")\nend data\n\ntest \"t\"(net: Net) do\n    net.stub(url: \"u\", response: Net.Response { status: 200, body: \"\".to_bytes() })\nend test\n";
    assert_eq!(codes(src), vec!["E0404"]);
}

#[test]
fn old_std_sys_imports_are_fixed_to_their_new_modules() {
    let src = "use std.sys.Fs\nuse std.sys.Random\n\nfn f(fs: Fs, random: Random) -> Int\ndo\n    let files = fs\n    random.int(low: 1, high: 3)\nend f\n";
    let report = check_source("main", src);
    let messages: Vec<&str> = report
        .diagnostics
        .iter()
        .filter(|d| d.code == "E0200")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(
        messages,
        vec![
            "`std.sys.Fs` moved to `std.fs.Fs`",
            "`std.sys.Random` moved to `std.random.Random`"
        ]
    );
    let fixed = writ::apply_fixes(src, &report.diagnostics);
    assert!(
        fixed.starts_with("use std.fs.Fs\nuse std.random.Random\n"),
        "{fixed}"
    );
    let codes: Vec<_> = check_source("main", &fixed)
        .diagnostics
        .iter()
        .map(|d| d.code)
        .filter(|c| c.starts_with('E'))
        .collect();
    assert!(codes.is_empty(), "{codes:?}");
}

#[test]
fn a_text_body_is_fixed_to_read_the_bytes_as_text() {
    let src = "use std.net.Net\n\nfn page(r: Net.Response) -> Result<String, Net.Error>\ndo\n    let text: String = r.body\n    Ok(text)\nend page\n";
    assert_eq!(codes(src), vec!["E0300"]);
    let report = check_source("main", src);
    let fixed = writ::apply_fixes(src, &report.diagnostics);
    assert!(fixed.contains("let text: String = r.text()?"), "{fixed}");
    assert!(check_source("main", &fixed).diagnostics.is_empty());
}

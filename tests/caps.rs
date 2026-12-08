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

const IMPORTS: &str = "use std.db.Db\nuse std.sys.Clock\n\n";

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

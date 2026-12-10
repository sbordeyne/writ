//! `Console` and `Env`: their test fakes, the rules for `main`, and `writ run`
//! with the real terminal, environment and files.

use std::io::Write;
use std::process::{Command, Output, Stdio};
use writ::program::{SourceFile, TestOutcome, check_source, run_tests};

fn codes(src: &str) -> Vec<&'static str> {
    check_source("main", src)
        .diagnostics
        .iter()
        .map(|d| d.code)
        .collect()
}

/// Each test's name, and its failure message if it failed.
fn tests(src: &str) -> Vec<(String, Option<String>)> {
    let file = SourceFile {
        module: "main".to_string(),
        path: "main.writ".to_string(),
        src: src.to_string(),
    };
    let (reports, run) = run_tests(vec![file]);
    let Some(run) = run else {
        panic!("does not check: {:?}", reports[0].diagnostics);
    };
    run.into_iter()
        .map(|r| {
            let failure = match r.outcome {
                TestOutcome::Failed { message, .. } => Some(message),
                _ => None,
            };
            (r.name, failure)
        })
        .collect()
}

const GREET: &str = r#"use std.console.Console
use std.env.Env

pub fn main(console: Console, env: Env) -> Env.Exit
    intent "Greet each argument, then the name read from input; exit 3 without arguments."
do
    let args = env.args()
    if args.len() == 0 then
        console.error("usage: greet NAME...")
        return Env.Exit { code: 3 }
    end if
    for i in 0..args.len() do
        console.print("hello " + args.at(i))
    end for
    let name = console.read_line()
    if name.is_some() then
        console.print("and hello " + name.unwrap())
    end if
    Env.Exit { code: 0 }
end main
"#;

#[test]
fn console_and_env_fakes_record_and_answer() {
    let src = format!(
        "{GREET}\ntest \"greets\"(console: Console, env: Env) do\n    env.set_args([\"ada\", \"bob\"])\n    console.feed(\"cy\\nignored\")\n    assert main(console: console, env: env).code == 0\n    assert console.output() == \"hello ada\\nhello bob\\nand hello cy\\n\"\nend test\n\ntest \"usage\"(console: Console, env: Env) do\n    assert main(console: console, env: env).code == 3\n    assert console.errors() == \"usage: greet NAME...\\n\"\n    assert console.output() == \"\"\nend test\n\ntest \"fresh fakes\"(console: Console, env: Env) do\n    assert env.args().len() == 0\n    assert console.read_line().is_none()\nend test\n"
    );
    for (name, failure) in tests(&src) {
        assert_eq!(failure, None, "test {name}");
    }
}

#[test]
fn env_only_hides_the_other_variables() {
    let src = "use std.env.Env\n\nfn home(env: Env) -> Option<String>\n    intent \"The HOME variable.\"\ndo\n    env.get(\"HOME\")\nend home\n\ntest \"narrowed\"(env: Env) do\n    env.set(name: \"HOME\", value: \"/h\")\n    env.set(name: \"TOKEN\", value: \"t\")\n    let narrow = env.only([\"HOME\"])\n    assert home(narrow) == Some(\"/h\")\n    assert narrow.get(\"TOKEN\").is_none()\n    assert env.get(\"TOKEN\") == Some(\"t\")\n    assert narrow.only([\"TOKEN\"]).get(\"TOKEN\").is_none()\nend test\n";
    assert_eq!(tests(src), vec![("narrowed".to_string(), None)]);
}

#[test]
fn test_only_controls_stay_in_tests_and_main_may_return_an_exit() {
    let feed = "use std.console.Console\n\nfn f(console: Console) -> Unit\ndo\n    console.feed(\"x\")\nend f\n";
    assert_eq!(codes(feed), vec!["E0404"]);
    let set = "use std.env.Env\n\nfn f(env: Env) -> Unit\ndo\n    env.set(name: \"A\", value: \"b\")\nend f\n";
    assert_eq!(codes(set), vec!["E0404"]);
    assert!(codes(GREET).is_empty(), "{:?}", codes(GREET));
    let int = "pub fn main() -> Int\n    intent \"E.\"\ndo\n    1\nend main\n";
    assert_eq!(codes(int), vec!["E0403"]);
}

// ------------------------------------------------------------ writ run

fn writ_run(dir: &std::path::Path, src: &str, args: &[&str], stdin: &str) -> Output {
    let path = dir.join("app.writ");
    std::fs::write(&path, src).expect("the source is written");
    let mut child = Command::new(env!("CARGO_BIN_EXE_writ"))
        .current_dir(dir)
        .arg("run")
        .arg("app.writ")
        .arg("--")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writ runs");
    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(stdin.as_bytes())
        .expect("stdin accepts input");
    child.wait_with_output().expect("writ exits")
}

struct Dir(std::path::PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("writ-run-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temporary directory");
        Dir(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn run_uses_the_real_terminal_arguments_and_exit_status() {
    let dir = Dir::new("greet");
    let out = writ_run(&dir.0, GREET, &["ada", "bob"], "zed\n");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "hello ada\nhello bob\nand hello zed\n");
    let out = writ_run(&dir.0, GREET, &[], "");
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(text(&out.stderr), "usage: greet NAME...\n");
}

#[test]
fn run_reports_errors_and_broken_contracts() {
    let dir = Dir::new("errors");
    let err = "pub fn main() -> Result<Unit, String>\n    intent \"Fails.\"\ndo\n    Err(\"no config\")\nend main\n";
    let out = writ_run(&dir.0, err, &[], "");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stderr), "error: no config\n");
    let broken = "fn half(n: Int) -> Int\n    requires n % 2 == 0\n    intent \"Half.\"\ndo\n    n / 2\nend half\n\npub fn main()\n    intent \"Halves 7.\"\ndo\n    assert half(7) == 3\nend main\n";
    let out = writ_run(&dir.0, broken, &[], "");
    assert_eq!(out.status.code(), Some(101));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("error: `half` requires `n % 2 == 0`, which this call violates"),
        "{stderr}"
    );
    assert!(stderr.contains("--> app.writ:11:12"), "{stderr}");
}

#[test]
fn run_reads_and_writes_real_files_within_the_capability() {
    let dir = Dir::new("files");
    let src = "use std.console.Console\nuse std.sys.Fs\n\npub fn main(console: Console, fs: Fs) -> Result<Unit, Fs.Error>\n    intent \"Copy a file inside out/, and show that the capability cannot leave it.\"\ndo\n    let text = fs.read(\"in.txt\")?\n    let out = fs.within(\"out\")\n    out.write(path: \"copy.txt\", text: text)?\n    console.print(out.read(\"copy.txt\")?)\n    let escaped = out.read(\"../in.txt\")\n    console.print(if escaped.is_err() then \"confined\" else \"escaped\" end if)\n    Ok(Unit)\nend main\n";
    std::fs::write(dir.0.join("in.txt"), "data").expect("input file");
    let out = writ_run(&dir.0, src, &[], "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "data\nconfined\n");
    let copied = std::fs::read_to_string(dir.0.join("out/copy.txt")).expect("the copy");
    assert_eq!(copied, "data");
}

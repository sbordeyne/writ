//! Native code generation: a compiled program must behave exactly as
//! `writ test` runs it, with the same failures at the same places.
//! `WRIT_FUZZ=<n>` runs n random programs instead of the default.

mod common;

use common::fuzz::{Rng, function, looping};
use std::path::{Path, PathBuf};
use std::process::Command;
use writ::codegen::Compiler;
use writ::program::{SourceFile, TestOptions, TestOutcome, run_tests_with};

fn have_cc() -> bool {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let found = Command::new(cc)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !found {
        eprintln!("skipped: no C compiler to link with");
    }
    found
}

/// The backends to compare with the interpreter: LLVM too when clang is there.
fn backends() -> Vec<Compiler> {
    let clang = std::env::var("CLANG").unwrap_or_else(|_| "clang".to_string());
    let found = Command::new(clang)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if found {
        vec![Compiler::Cranelift, Compiler::Llvm]
    } else {
        eprintln!("LLVM backend skipped: no clang");
        vec![Compiler::Cranelift]
    }
}

fn file(src: &str) -> SourceFile {
    SourceFile {
        module: "main".to_string(),
        path: "main.writ".to_string(),
        src: src.to_string(),
    }
}

/// Each test's name and outcome, as text that can be compared: interpreted,
/// or compiled by `compiler`.
fn outcomes(src: &str, compiler: Option<Compiler>) -> Vec<(String, String)> {
    let options = TestOptions {
        compiled: compiler.is_some(),
        compiler: compiler.unwrap_or_default(),
        ..TestOptions::default()
    };
    let (reports, run) = run_tests_with(vec![file(src)], options);
    let Some(run) = run else {
        let codes: Vec<_> = reports[0].diagnostics.iter().map(|d| d.code).collect();
        panic!("the program does not check ({codes:?}):\n{src}");
    };
    run.into_iter()
        .map(|r| {
            let outcome = match r.outcome {
                TestOutcome::Passed => "passed".to_string(),
                TestOutcome::Failed { message, span, .. } => {
                    format!("failed at {}..{}: {message}", span.lo, span.hi)
                }
                TestOutcome::Skipped(why) => format!("skipped: {why}"),
            };
            (r.name, outcome)
        })
        .collect()
}

#[test]
fn compiled_tests_fail_exactly_where_interpreted_ones_do() {
    if !have_cc() {
        return;
    }
    let fixtures = [
        "tests/fixtures/compiled.writ",
        "tests/fixtures/compiled_heap.writ",
        "tests/fixtures/compiled_int.writ",
        "tests/fixtures/compiled_fn.writ",
        "tests/fixtures/compiled_dyn.writ",
        "tests/fixtures/compiled_ord.writ",
        "tests/fixtures/compiled_fakes.writ",
        "tests/fixtures/compiled_hash.writ",
        "tests/fixtures/compiled_algo.writ",
        "tests/fixtures/compiled_decreases.writ",
        "tests/fixtures/compiled_inplace.writ",
        "tests/fixtures/compiled_bytes.writ",
        "tests/fixtures/compiled_heap_deque.writ",
        "tests/fixtures/compiled_json.writ",
        "tests/fixtures/compiled_decode.writ",
        "tests/fixtures/compiled_graph.writ",
        "tests/fixtures/compiled_sorted.writ",
        "tests/fixtures/compiled_encoding.writ",
        "tests/fixtures/compiled_csv.writ",
        "tests/fixtures/compiled_toml.writ",
        "tests/fixtures/compiled_time.writ",
        "tests/fixtures/compiled_random.writ",
        "tests/fixtures/compiled_text.writ",
        "tests/fixtures/compiled_math.writ",
        "tests/fixtures/compiled_regex.writ",
        "tests/fixtures/compiled_url.writ",
        "tests/fixtures/compiled_crypto.writ",
        "tests/fixtures/compiled_ini_glob.writ",
        "tests/fixtures/compiled_diff_stats.writ",
        "tests/fixtures/compiled_binary.writ",
        "tests/fixtures/compiled_log.writ",
        "tests/fixtures/compiled_semver.writ",
        "tests/fixtures/compiled_config.writ",
        "tests/fixtures/compiled_cache.writ",
        "tests/fixtures/compiled_compress.writ",
        "tests/fixtures/compiled_http.writ",
        "examples/notes.writ",
        "tests/fixtures/compiled_yaml.writ",
        "tests/fixtures/compiled_process.writ",
        "tests/fixtures/compiled_resilience.writ",
        "tests/fixtures/compiled_cli.writ",
        "tests/fixtures/compiled_testing.writ",
        "tests/fixtures/compiled_fail.writ",
        "tests/fixtures/compiled_strings.writ",
        "tests/fixtures/compiled_tasks.writ",
        "tests/fixtures/compiled_options.writ",
        "tests/fixtures/compiled_parsing.writ",
        "tests/fixtures/compiled_websocket.writ",
        "tests/fixtures/compiled_net_stream.writ",
        "tests/fixtures/compiled_net_address.writ",
        "tests/fixtures/compiled_sql.writ",
    ];
    // Fixtures are independent: check them on a few threads at a time.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(fixture) = fixtures.get(i) else {
                        break;
                    };
                    check_fixture(fixture);
                }
            });
        }
    });
}

/// Runs one fixture interpreted and compiled by each backend: same outcomes.
fn check_fixture(fixture: &str) {
    let src = std::fs::read_to_string(fixture).expect("the fixture");
    let interpreted = outcomes(&src, None);
    for backend in backends() {
        let compiled = outcomes(&src, Some(backend));
        let skipped = compiled.iter().any(|(_, o)| o.starts_with("skipped"));
        assert!(!skipped, "{compiled:#?}");
        assert!(compiled.iter().filter(|(_, o)| o == "passed").count() >= 2);
        assert_eq!(interpreted, compiled, "{fixture} with {backend:?}");
    }
}

#[test]
fn tests_outside_the_compiled_subset_are_skipped_with_the_reason() {
    if !have_cc() {
        return;
    }
    let src = "interface Bumped\n    intent \"Can grow.\"\n\n    fn bump(var self)\n        intent \"One more.\"\nend Bumped\n\nimpl Bumped for Int\n    fn bump(var self)\n    do\n        self = self + 1\n    end bump\nend impl\n\ntest \"values\" do\n    var x: Bumped = 3\n    x.bump()\nend test\n\ntest \"numbers\" do\n    assert 1 + 1 == 2\nend test\n";
    let compiled = outcomes(src, Some(Compiler::Cranelift));
    assert_eq!(compiled[0].0, "values");
    assert!(
        compiled[0].1.starts_with("skipped: not compiled: "),
        "{compiled:?}"
    );
    assert!(compiled[0].1.contains("main.writ:"), "{compiled:?}");
    assert_eq!(compiled[1], ("numbers".to_string(), "passed".to_string()));
}

/// Random functions called with random inputs: compiled and interpreted
/// runs must pass and fail alike. `probe` fails on purpose to print a value,
/// so results are compared too.
#[test]
fn random_programs_run_the_same_compiled() {
    if !have_cc() {
        return;
    }
    let programs: u64 = std::env::var("WRIT_FUZZ")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(6);
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    for _ in 0..programs {
        let mut src: Vec<String> = (0..3)
            .map(|k| match rng.below(2) {
                0 => function(&mut rng, k),
                _ => looping(&mut rng, k),
            })
            .collect();
        src.push(
            "pub fn probe(v: Int) -> Int where == 987_654_321\n    intent \"Shows v in its failure.\"\ndo\n    v\nend probe\n"
                .to_string(),
        );
        for k in 0..3 {
            let name = if src[k].starts_with("pub fn f") {
                "f"
            } else {
                "g"
            };
            for case in 0..4 {
                let a = rng.below(13) as i64 - 6;
                let b = rng.below(13) as i64 - 6;
                src.push(format!(
                    "test \"{name}{k} case {case}\" do\n    assert probe({name}{k}(a: {a}, b: {b})) == 0\nend test\n"
                ));
            }
        }
        let src = src.join("\n");
        let interpreted = outcomes(&src, None);
        for backend in backends() {
            let compiled = outcomes(&src, Some(backend));
            assert_eq!(interpreted, compiled, "{backend:?}\n{src}");
        }
    }
}

// ------------------------------------------------------------ writ build

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("writ-codegen-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temporary directory");
        Dir(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn writ_build(dir: &Path, src: &str, extra: &[&str]) -> std::process::Output {
    let path = dir.join("app.writ");
    std::fs::write(&path, src).expect("the source is written");
    Command::new(env!("CARGO_BIN_EXE_writ"))
        .arg("build")
        .arg(&path)
        .arg("-o")
        .arg(dir.join("app"))
        .args(extra)
        .output()
        .expect("writ runs")
}

const APP: &str = "pub fn half(n: Int where >= 0) -> Int\n    requires n % 2 == 0\n    intent \"Half of an even number.\"\ndo\n    n / 2\nend half\n\npub fn main()\n    intent \"Halves 10, then 7.\"\ndo\n    assert half(10) == 5\n    assert half(7) == 3\nend main\n";

#[test]
fn build_writes_an_executable_that_stops_on_a_broken_contract() {
    if !have_cc() {
        return;
    }
    for backend in backends() {
        let dir = Dir::new(&format!("app-{backend:?}"));
        let name = if backend == Compiler::Llvm {
            "llvm"
        } else {
            "cranelift"
        };
        let out = writ_build(&dir.0, APP, &["--compiler", name]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let run = Command::new(dir.0.join("app"))
            .output()
            .expect("the program runs");
        assert_eq!(run.status.code(), Some(101));
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(
            stderr.contains("error: `half` requires `n % 2 == 0`, which this call violates"),
            "{stderr}"
        );
        assert!(stderr.contains("app.writ:12:12"), "{stderr}");
    }
}

#[test]
fn build_reports_what_it_cannot_compile_as_e0600() {
    if !have_cc() {
        return;
    }
    let dir = Dir::new("net");
    let src = "interface Bumped\n    intent \"Can grow.\"\n\n    fn bump(var self)\n        intent \"One more.\"\nend Bumped\n\nimpl Bumped for Int\n    fn bump(var self)\n    do\n        self = self + 1\n    end bump\nend impl\n\npub fn main()\n    intent \"Bumps.\"\ndo\n    var x: Bumped = 3\n    x.bump()\nend main\n";
    let out = writ_build(&dir.0, src, &[]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(
            "error[E0600]: `writ build` cannot compile a `var self` method of a primitive through an interface yet"
        ),
        "{stderr}"
    );
    assert!(!dir.0.join("app").exists());
}

#[test]
fn build_needs_a_main_and_a_known_compiler() {
    let dir = Dir::new("nomain");
    let out = writ_build(
        &dir.0,
        "pub fn one() -> Int\n    intent \"One.\"\ndo\n    1\nend one\n",
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no `pub fn main` to build"));
    let out = writ_build(&dir.0, APP, &["--compiler", "gcc"]);
    assert_eq!(out.status.code(), Some(2));
}

/// The program `writ run` interprets, built: same output, same exit status.
#[test]
fn built_programs_do_io_like_writ_run() {
    if !have_cc() {
        return;
    }
    let dir = Dir::new("io");
    let src = "use std.console.Console\nuse std.env.Env\n\nrecord Greeting\n    intent \"Whom to greet, and how often.\"\n    name: String\n    times: Int where 1..10\nend Greeting\n\npub fn main(console: Console, env: Env) -> Result<Unit, String>\n    intent \"Greet each argument; fail without any.\"\ndo\n    let args = env.args()\n    if args.len() == 0 then\n        return Err(\"no names\")\n    end if\n    for name in args do\n        let g = Greeting { name: name, times: 2 }\n        for _ in 0..g.times do\n            console.print(f\"hello {g.name}\")\n        end for\n    end for\n    let line = console.read_line()\n    if line.is_some() then\n        console.error(\"read: \" + line.unwrap())\n    end if\n    Ok(Unit)\nend main\n";
    let out = writ_build(&dir.0, src, &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = |args: &[&str]| {
        use std::io::Write;
        let mut child = Command::new(dir.0.join("app"))
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("the program runs");
        let mut stdin = child.stdin.take().expect("stdin");
        stdin.write_all(b"line\n").expect("input");
        drop(stdin);
        child.wait_with_output().expect("the program exits")
    };
    let out = run(&["ada", "bob"]);
    assert_eq!(out.status.code(), Some(0));
    let expected = "hello ada\nhello ada\nhello bob\nhello bob\n";
    assert_eq!(String::from_utf8_lossy(&out.stdout), expected);
    assert_eq!(String::from_utf8_lossy(&out.stderr), "read: line\n");
    let out = run(&[]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "error: no names\n");
}

#[test]
fn built_programs_use_files_like_writ_run() {
    if !have_cc() {
        return;
    }
    let src = r#"use std.console.Console
use std.fs.Fs

fn show(r: Result<String, Fs.Error>) -> String
    intent "A read, as text."
do
    match r
    case Ok(text) then
        "ok " + text
    case Err(e) then
        f"err {e}"
    end match
end show

pub fn main(console: Console, fs: Fs) -> Result<Unit, Fs.Error>
    intent "Writes, reads, lists and removes files."
do
    fs.write(path: "notes/a.txt", text: "first")?
    fs.write(path: "notes/deep/b.txt", text: "second")?
    console.print(show(fs.read("notes/a.txt")))
    console.print(show(fs.read("/notes/./deep/../a.txt")))
    console.print(show(fs.read("missing.txt")))
    console.print(show(fs.read("notes")))
    console.print(show(fs.read("bin.dat")))
    console.print(show(fs.read("../outside.txt")))
    let notes = fs.within("notes")
    console.print(show(notes.read("a.txt")))
    console.print(show(notes.read("../bin.dat")))
    console.print(f"{fs.list("notes")}")
    console.print(f"{notes.read_only().list("deep")}")
    console.print(f"{fs.list("nowhere")}")
    fs.remove("notes/a.txt")?
    console.print(f"{fs.remove("notes/a.txt")}")
    notes.within("..")
    Ok(Unit)
end main
"#;
    let build_dir = Dir::new("files");
    let out = writ_build(&build_dir.0, src, &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = |cmd: &mut Command, name: &str| {
        let dir = Dir::new(name);
        std::fs::write(dir.0.join("bin.dat"), [0xff, 0xfe]).expect("a binary file");
        let out = cmd.current_dir(&dir.0).output().expect("the program runs");
        let listed = std::fs::read_dir(dir.0.join("notes/deep"))
            .map(|d| d.count())
            .unwrap_or(0);
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            listed,
        )
    };
    let app = build_dir.0.join("app");
    let compiled = run(&mut Command::new(&app), "files-compiled");
    let source = build_dir.0.join("app.writ");
    let interpreted = run(
        Command::new(env!("CARGO_BIN_EXE_writ"))
            .arg("run")
            .arg(&source),
        "files-interpreted",
    );
    assert_eq!(compiled.0, Some(101), "{compiled:?}");
    assert_eq!(compiled.1, interpreted.1);
    assert_eq!(compiled.3, 1);
    assert_eq!(compiled.0, interpreted.0, "{interpreted:?}");
    let first_line = |s: &str| s.lines().next().unwrap_or("").to_string();
    assert_eq!(first_line(&compiled.2), first_line(&interpreted.2));
    assert!(
        compiled.1.contains("err NotText { path: bin.dat }"),
        "{}",
        compiled.1
    );
}

/// Serves `responses` in order, one connection each.
fn serve(responses: Vec<&'static [u8]>) -> (u16, std::thread::JoinHandle<()>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a local port");
    let port = listener.local_addr().expect("an address").port();
    let handle = std::thread::spawn(move || {
        for response in responses {
            let (stream, _) = listener.accept().expect("a connection");
            let mut reader = BufReader::new(stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(n) = line.strip_prefix("Content-Length: ") {
                    length = n.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).expect("the request body");
            if response.is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(600));
            } else {
                let _ = reader.get_mut().write_all(response);
            }
        }
    });
    (port, handle)
}

#[test]
fn built_programs_talk_http_like_writ_run() {
    if !have_cc() {
        return;
    }
    let responses = || {
        vec![
            &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello"[..],
            &b"HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"[..],
            &b"HTTP/1.1 404 Not Found\r\n\r\n\xffgone"[..],
            &b""[..],
        ]
    };
    let program = |port: u16| {
        format!(
            "use std.console.Console\nuse std.net.Net\n\nfn show(r: Result<Net.Response, Net.Error>) -> String\n    intent \"A response, as text.\"\ndo\n    match r\n    case Ok(response) then\n        f\"{{response.status}} {{response.body}} {{response.text()}}\"\n    case Err(e) then\n        f\"{{e}}\"\n    end match\nend show\n\npub fn main(console: Console, net: Net)\n    intent \"Talks to a local server.\"\ndo\n    let base = \"http://127.0.0.1:{port}\"\n    console.print(show(net.get(url: base + \"/a?x=1\", timeout_ms: 2_000)))\n    console.print(show(net.post(url: base + \"/b\", body: \"ping\", timeout_ms: 2_000)))\n    console.print(show(net.get(url: base + \"/c\", timeout_ms: 2_000)))\n    console.print(show(net.get(url: base + \"/slow\", timeout_ms: 200)))\n    console.print(show(net.get(url: \"ftp://x\", timeout_ms: 100)))\n    console.print(show(net.get(url: \"https://example.com\", timeout_ms: 100)))\n    console.print(show(net.get(url: \"http://127.0.0.1:1/\", timeout_ms: 1_000)))\nend main\n"
        )
    };
    let (port, server) = serve(responses());
    let dir = Dir::new("http");
    let out = writ_build(&dir.0, &program(port), &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let compiled = Command::new(dir.0.join("app"))
        .output()
        .expect("the program runs");
    server.join().expect("the server");
    let (port2, server) = serve(responses());
    let path = dir.0.join("interpreted.writ");
    std::fs::write(&path, program(port2)).expect("the source");
    let interpreted = Command::new(env!("CARGO_BIN_EXE_writ"))
        .arg("run")
        .arg(&path)
        .output()
        .expect("writ runs");
    server.join().expect("the server");
    let text = |o: &std::process::Output| String::from_utf8_lossy(&o.stdout).into_owned();
    assert_eq!(text(&compiled), text(&interpreted));
    assert!(
        text(&compiled).starts_with("200 Bytes(68 65 6c 6c 6f) Ok(hello)\n201 "),
        "{}",
        text(&compiled)
    );
    assert!(
        text(&compiled).contains("Err(NotText)"),
        "{}",
        text(&compiled)
    );
}

#[test]
fn built_tasks_run_in_other_processes_and_report_failures() {
    if !have_cc() {
        return;
    }
    let dir = Dir::new("tasks");
    let src = "use std.console.Console\nuse std.tasks.Tasks\n\npub fn main(console: Console)\n    intent \"Runs tasks.\"\ndo\n    console.print(f\"{Tasks.map(items: [1, 2, 3, 4], transform: fn(x) do x * x end fn)}\")\n    let failed = Tasks.all([fn() do 1 end fn, fn() do fail(\"no luck\") end fn])\n    console.print(f\"{failed}\")\nend main\n";
    let out = writ_build(&dir.0, src, &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(dir.0.join("app"))
        .output()
        .expect("the program runs");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(stdout.contains("Ok([1, 4, 9, 16])"), "{stdout}");
    assert!(
        stdout.contains("Err(Error { index: 1, message: the task stopped with exit status 101 })"),
        "{stdout}"
    );
    assert!(String::from_utf8_lossy(&run.stderr).contains("no luck"));
}

#[test]
fn built_servers_split_into_workers() {
    if !have_cc() {
        return;
    }
    let dir = Dir::new("workers");
    let port = 20_000 + std::process::id() % 10_000;
    let src = format!(
        "use std.console.Console\nuse std.net.Net\n\npub fn main(console: Console, listen: Net.Listen) -> Result<Unit, String>\n    intent \"Splits into workers.\"\ndo\n    let n = listen.workers(port: {port}, count: 3)?\n    console.print(f\"worker {{n}}\")\n    Ok(Unit)\nend main\n"
    );
    let out = writ_build(&dir.0, &src, &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(dir.0.join("app"))
        .output()
        .expect("the program runs");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let mut lines: Vec<&str> = stdout.lines().collect();
    lines.sort_unstable();
    assert_eq!(lines, vec!["worker 0", "worker 1", "worker 2"], "{stdout}");
}

/// Echoes what one connection sends, until it closes.
fn echo_once() -> (u16, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a local port");
    let port = listener.local_addr().expect("an address").port();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("a connection");
        let mut chunk = [0u8; 1024];
        while let Ok(n) = stream.read(&mut chunk) {
            if n == 0 || stream.write_all(&chunk[..n]).is_err() {
                break;
            }
        }
    });
    (port, handle)
}

/// Runs `program(port)` built and under `writ run`, each against a fresh
/// server from `serve`: their outputs.
fn built_and_run(
    name: &str,
    serve: fn() -> (u16, std::thread::JoinHandle<()>),
    program: &dyn Fn(u16) -> String,
) -> (String, String) {
    let (port, server) = serve();
    let dir = Dir::new(name);
    let out = writ_build(&dir.0, &program(port), &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let compiled = Command::new(dir.0.join("app"))
        .output()
        .expect("the program runs");
    server.join().expect("the server");
    let (port2, server) = serve();
    let path = dir.0.join("interpreted.writ");
    std::fs::write(&path, program(port2)).expect("the source");
    let interpreted = Command::new(env!("CARGO_BIN_EXE_writ"))
        .arg("run")
        .arg(&path)
        .output()
        .expect("writ runs");
    server.join().expect("the server");
    let text = |o: &std::process::Output| {
        String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)
    };
    (text(&compiled), text(&interpreted))
}

#[test]
fn built_programs_use_tcp_streams_like_writ_run() {
    if !have_cc() {
        return;
    }
    let program = |port: u16| {
        format!(
            "use std.console.Console\nuse std.net.Net\n\npub fn main(console: Console, net: Net)\n    intent \"Talks to a local echo server.\"\ndo\n    console.print(f\"literal: {{net.resolve(\"[::1]\")}}\")\n    console.print(f\"lookup: {{net.resolve(\"localhost\").is_ok()}}\")\n    console.print(f\"closed port: {{net.connect(host: \"127.0.0.1\", port: 1, timeout_ms: 1_000).is_err()}}\")\n    let stream = net.connect(host: \"127.0.0.1\", port: {port}, timeout_ms: 2_000).unwrap()\n    console.print(f\"sent: {{stream.send(net: net, bytes: \"hello\\nworld\".to_bytes(), timeout_ms: 2_000)}}\")\n    var reader = Net.Reader.of(stream)\n    console.print(f\"line: {{reader.read_until(net: net, delimiter: \"\\n\".to_bytes(), limit: 100, timeout_ms: 2_000)}}\")\n    console.print(f\"rest: {{reader.read_exactly(net: net, count: 5, timeout_ms: 2_000)}}\")\n    console.print(f\"silence: {{reader.read_some(net: net, max: 10, timeout_ms: 100)}}\")\n    stream.close(net)\n    console.print(f\"closed: {{stream.receive(net: net, max: 10, timeout_ms: 100)}}\")\nend main\n"
        )
    };
    let (compiled, interpreted) = built_and_run("tcp", echo_once, &program);
    assert_eq!(compiled, interpreted);
    assert_eq!(
        compiled,
        "literal: Ok([V6(1)])\nlookup: true\nclosed port: true\nsent: Ok(Unit)\nline: Ok(Bytes(68 65 6c 6c 6f))\nrest: Ok(Bytes(77 6f 72 6c 64))\nsilence: Err(Timeout)\nclosed: Err(Closed)\n"
    );
}

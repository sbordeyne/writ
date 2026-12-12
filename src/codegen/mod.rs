//! Native code generation (M8). The checked program is lowered to Writ IR
//! (`lower`), compiled by a backend (`clif` for Cranelift, `llvm` through
//! clang) into an object file, and linked with a small C runtime by the
//! system C compiler (`cc`, or `$CC`). See docs/design/codegen.md.

pub mod clif;
pub mod ir;
pub mod llvm;
pub(crate) mod lower;
pub(crate) mod run;

pub use lower::Unsupported;
use std::path::{Path, PathBuf};
use std::process::Command;

const RUNTIME: &str = include_str!("runtime.c");

/// The code generator `writ build` uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Compiler {
    #[default]
    Cranelift,
    Llvm,
}

impl Compiler {
    pub fn parse(name: &str) -> Option<Compiler> {
        match name {
            "cranelift" => Some(Compiler::Cranelift),
            "llvm" => Some(Compiler::Llvm),
            _ => None,
        }
    }
}

/// Compiles `program` with `compiler` into an object file.
pub fn object(program: &ir::Program, compiler: Compiler) -> Result<Vec<u8>, String> {
    match compiler {
        Compiler::Cranelift => clif::object(program),
        Compiler::Llvm => llvm::object(program),
    }
}

/// A fresh directory for intermediate files, removed when dropped.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new() -> std::io::Result<Scratch> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("writ-build-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Links `object` with the runtime into the executable `out`. `tests`
/// selects the test runtime, which runs one test per process; `sqlite`
/// links the system's SQLite for the `Sql` capability.
pub fn link(object: &[u8], tests: bool, sqlite: bool, out: &Path) -> Result<(), String> {
    let scratch = Scratch::new().map_err(|e| format!("cannot create a build directory: {e}"))?;
    let obj = scratch.0.join("program.o");
    let rt = scratch.0.join("runtime.c");
    std::fs::write(&obj, object).map_err(|e| format!("cannot write {}: {e}", obj.display()))?;
    std::fs::write(&rt, RUNTIME).map_err(|e| format!("cannot write {}: {e}", rt.display()))?;
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let mut cmd = Command::new(&cc);
    // The whole runtime is compiled in; what the program does not reach is dropped at link time.
    let dead_strip = if cfg!(target_os = "macos") {
        "-Wl,-dead_strip"
    } else {
        "-Wl,--gc-sections"
    };
    cmd.arg("-O2")
        .args(["-ffunction-sections", "-fdata-sections", dead_strip])
        .arg(&rt)
        .arg(&obj)
        .arg("-o")
        .arg(out)
        .arg("-lm");
    if tests {
        cmd.arg("-DWRIT_TESTS");
    }
    if sqlite {
        cmd.arg("-DWRIT_SQLITE").arg("-lsqlite3");
    }
    let output = cmd
        .output()
        .map_err(|e| format!("cannot run the C compiler `{cc}` to link: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "linking failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

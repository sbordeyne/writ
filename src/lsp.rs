//! A Language Server Protocol server over stdio (M6, `writ lsp`), built on
//! `writ query`: diagnostics on open and change, hover (type and definition),
//! go to definition, find references, quick fixes (the diagnostics' fixes,
//! one by one or all at once) and formatting. On open and save, contracts are
//! verified too: a refuted one is a W0500 warning with its counterexample. Messages are JSON-RPC with
//! `Content-Length` framing; positions are converted to and from UTF-16 code
//! units, as LSP counts them.
//!
//! A request checks the program the document belongs to: the open documents,
//! with the other modules of the workspace root when the document is under
//! it. The last check is reused until a document opens, changes or closes.

use crate::diagnostic::Severity;
use crate::program::{self, FileReport, SourceFile};
use crate::query;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

/// Serves requests from `input` until `exit` or the end of the input.
pub fn serve(mut input: impl BufRead, mut output: impl Write) -> std::io::Result<()> {
    let mut server = Server::default();
    while let Some(message) = read_message(&mut input)? {
        let method = message["method"].as_str().unwrap_or_default().to_string();
        if method == "exit" {
            break;
        }
        for reply in server.handle(&method, &message) {
            write_message(&mut output, &reply)?;
        }
    }
    Ok(())
}

type Checked = std::rc::Rc<(Vec<FileReport>, usize)>;

#[derive(Default)]
struct Server {
    root: Option<PathBuf>,
    /// Text of each open document, by URI.
    docs: HashMap<String, String>,
    /// Bumped whenever a document opens, changes or closes.
    generation: u64,
    /// The last check: the document, the generation it saw, the result.
    cache: std::cell::RefCell<Option<(String, u64, Checked)>>,
    /// Refuted contracts of each document, from its last open or save.
    refuted: HashMap<String, Vec<crate::Diagnostic>>,
}

impl Server {
    /// The replies to one message: a response for a request, notifications
    /// (diagnostics) for a change.
    fn handle(&mut self, method: &str, message: &Value) -> Vec<Value> {
        let id = message.get("id").cloned();
        let params = &message["params"];
        if method.starts_with("textDocument/did") {
            self.generation += 1;
        }
        let result = match method {
            "initialize" => {
                self.root = params["rootUri"].as_str().and_then(uri_path);
                Some(json!({
                    "capabilities": {
                        "textDocumentSync": { "openClose": true, "change": 1, "save": true },
                        "hoverProvider": true,
                        "definitionProvider": true,
                        "referencesProvider": true,
                        "codeActionProvider": { "codeActionKinds": ["quickfix", "source.fixAll"] },
                        "documentFormattingProvider": true,
                    },
                    "serverInfo": { "name": "writ" },
                }))
            }
            "shutdown" => Some(Value::Null),
            "textDocument/didOpen" => {
                let doc = &params["textDocument"];
                let uri = doc["uri"].as_str().unwrap_or_default().to_string();
                self.docs
                    .insert(uri.clone(), doc["text"].as_str().unwrap_or_default().into());
                self.verify(&uri);
                return vec![self.diagnostics(&uri)];
            }
            "textDocument/didChange" => {
                let uri = params["textDocument"]["uri"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let changes = params["contentChanges"].as_array();
                if let Some(text) = changes
                    .and_then(|c| c.last())
                    .and_then(|c| c["text"].as_str())
                {
                    self.docs.insert(uri.clone(), text.to_string());
                }
                // Their spans no longer match the text: verified again on save.
                self.refuted.remove(&uri);
                return vec![self.diagnostics(&uri)];
            }
            "textDocument/didSave" => {
                let uri = params["textDocument"]["uri"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                self.verify(&uri);
                return vec![self.diagnostics(&uri)];
            }
            "textDocument/didClose" => {
                let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
                self.docs.remove(uri);
                self.refuted.remove(uri);
                return vec![publish(uri, Vec::new())];
            }
            "textDocument/hover" => Some(self.at(params, |reports, file, offset| {
                let found = query::at(reports, file, offset);
                let mut lines = Vec::new();
                if let Some(t) = &found.ty {
                    lines.push(format!("```writ\n{t}\n```"));
                }
                if let Some(target) = &found.target {
                    lines.push(format!("`{target}`"));
                }
                match lines.is_empty() {
                    true => Value::Null,
                    false => {
                        json!({ "contents": { "kind": "markdown", "value": lines.join("\n\n") } })
                    }
                }
            })),
            "textDocument/definition" => Some(self.at(params, |reports, file, offset| {
                let found = query::at(reports, file, offset);
                found
                    .definition
                    .map_or(Value::Null, |d| lsp_location(reports, &d))
            })),
            "textDocument/references" => Some(self.at(params, |reports, file, offset| {
                let Some(target) = query::at(reports, file, offset).target else {
                    return json!([]);
                };
                let mut found: Vec<Value> = query::uses(reports, &target)
                    .iter()
                    .map(|u| lsp_location(reports, &u.at))
                    .collect();
                if params["context"]["includeDeclaration"] == true
                    && let Some(d) = query::definition(reports, file, &target)
                {
                    found.insert(0, lsp_location(reports, &d));
                }
                Value::Array(found)
            })),
            "textDocument/codeAction" => Some(self.code_actions(params)),
            "textDocument/formatting" => Some(self.formatting(params)),
            _ if id.is_some() => {
                return vec![json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": format!("unsupported method `{method}`") },
                })];
            }
            _ => None,
        };
        match (id, result) {
            (Some(id), Some(result)) => {
                vec![json!({ "jsonrpc": "2.0", "id": id, "result": result })]
            }
            _ => Vec::new(),
        }
    }

    /// Checks the program a document belongs to: the reports, and the index
    /// of the document's report.
    fn check(&self, uri: &str) -> Option<Checked> {
        if let Some((cached, generation, checked)) = &*self.cache.borrow()
            && cached == uri
            && *generation == self.generation
        {
            return Some(checked.clone());
        }
        let checked = std::rc::Rc::new(self.check_now(uri)?);
        *self.cache.borrow_mut() = Some((uri.to_string(), self.generation, checked.clone()));
        Some(checked)
    }

    fn check_now(&self, uri: &str) -> Option<(Vec<FileReport>, usize)> {
        let (files, module) = self.sources(uri)?;
        let reports = program::check(files);
        let index = reports
            .iter()
            .position(|r| r.module == module && !r.is_std)?;
        Some((reports, index))
    }

    /// Verifies the program of a document, caching solver results under the
    /// workspace root (or the document's directory).
    fn verify(&mut self, uri: &str) {
        let Some(path) = uri_path(uri) else {
            return;
        };
        let Some((files, _)) = self.sources(uri) else {
            return;
        };
        let base = match &self.root {
            Some(root) if path.starts_with(root) => root.clone(),
            _ => path.parent().map(Path::to_path_buf).unwrap_or_default(),
        };
        let cache = base.join(".writ-cache").join("verify");
        let found = program::refuted(files, Some(&cache))
            .and_then(|mut by_path| by_path.remove(&path.display().to_string()))
            .unwrap_or_default();
        self.refuted.insert(uri.to_string(), found);
    }

    /// The modules to check for a document, and the document's module name.
    fn sources(&self, uri: &str) -> Option<(Vec<SourceFile>, String)> {
        let path = uri_path(uri)?;
        let text = self.docs.get(uri)?.clone();
        let display = path.display().to_string();
        let in_root = self
            .root
            .as_ref()
            .filter(|root| path.starts_with(root))
            .and_then(|root| Some((root, program::module_name_in_root(root, &path).ok()?)));
        let mut files = match in_root {
            Some((root, _)) => program::load_dir(root).unwrap_or_default(),
            None => Vec::new(),
        };
        let module = match &in_root {
            Some((_, module)) => module.clone(),
            None => program::module_name_of_file(&path),
        };
        // Open documents replace what is on disk.
        files.retain(|f| f.module != module);
        for f in &mut files {
            if let Some(text) = self.docs.get(&format!("file://{}", f.path)) {
                f.src = text.clone();
            }
        }
        files.push(SourceFile {
            module: module.clone(),
            path: display,
            src: text,
        });
        Some((files, module))
    }

    fn diagnostics(&self, uri: &str) -> Value {
        let Some(checked) = self.check(uri) else {
            return publish(uri, Vec::new());
        };
        let (reports, file) = (&checked.0, checked.1);
        let r = &reports[file];
        let refuted = self.refuted.get(uri).into_iter().flatten();
        let found = r
            .diagnostics
            .iter()
            .chain(refuted)
            .map(|d| lsp_diagnostic(&r.src, d))
            .collect();
        publish(uri, found)
    }

    /// The fixes of the diagnostics in the requested range, and one action
    /// that applies every fix of the document (`writ fix`).
    fn code_actions(&self, params: &Value) -> Value {
        let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
        let Some(checked) = self.check(uri) else {
            return json!([]);
        };
        let r = &checked.0[checked.1];
        let at = |p: &Value| {
            let line = p["line"].as_u64().unwrap_or(0) as usize;
            let character = p["character"].as_u64().unwrap_or(0) as usize;
            offset(&r.src, line, character).unwrap_or(0)
        };
        let (lo, hi) = (at(&params["range"]["start"]), at(&params["range"]["end"]));
        let mut actions = Vec::new();
        for d in &r.diagnostics {
            let Some(fix) = &d.fix else {
                continue;
            };
            if d.span.lo > hi || d.span.hi < lo {
                continue;
            }
            let edits: Vec<Value> = fix
                .edits
                .iter()
                .map(|e| json!({ "range": range(&r.src, e.span.lo, e.span.hi), "newText": e.replacement }))
                .collect();
            actions.push(json!({
                "title": fix.message,
                "kind": "quickfix",
                "diagnostics": [lsp_diagnostic(&r.src, d)],
                "edit": { "changes": { uri: edits } },
            }));
        }
        let fixed = crate::diagnostic::apply_fixes_counted(&r.src, &r.diagnostics);
        if fixed.applied > 0 {
            actions.push(json!({
                "title": format!("Apply all {} fixes", fixed.applied),
                "kind": "source.fixAll",
                "edit": { "changes": { uri: [whole(&r.src, fixed.text)] } },
            }));
        }
        Value::Array(actions)
    }

    /// The canonical form of the document, as `writ fmt` prints it; nothing
    /// when it has syntax errors.
    fn formatting(&self, params: &Value) -> Value {
        let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
        let Some(text) = self.docs.get(uri) else {
            return Value::Null;
        };
        let parsed = crate::parse(text);
        if !parsed.is_ok() {
            return Value::Null;
        }
        let formatted = crate::format_module(&parsed.module);
        match formatted == *text {
            true => json!([]),
            false => json!([whole(text, formatted)]),
        }
    }

    /// Runs `f` on the program and the byte offset of the request's position.
    fn at(&self, params: &Value, f: impl Fn(&[FileReport], usize, usize) -> Value) -> Value {
        let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
        let Some(checked) = self.check(uri) else {
            return Value::Null;
        };
        let (reports, file) = (&checked.0, checked.1);
        let pos = &params["position"];
        let (line, character) = (
            pos["line"].as_u64().unwrap_or(0) as usize,
            pos["character"].as_u64().unwrap_or(0) as usize,
        );
        match offset(&reports[file].src, line, character) {
            Some(offset) => f(reports, file, offset),
            None => Value::Null,
        }
    }
}

fn lsp_diagnostic(src: &str, d: &crate::Diagnostic) -> Value {
    let mut message = d.message.clone();
    if let Some(help) = &d.help {
        message.push_str(&format!("\nhelp: {help}"));
    }
    json!({
        "range": range(src, d.span.lo, d.span.hi),
        "severity": if d.severity == Severity::Error { 1 } else { 2 },
        "code": d.code,
        "source": "writ",
        "message": message,
    })
}

/// An edit replacing the whole of `src` with `text`.
fn whole(src: &str, text: String) -> Value {
    json!({ "range": range(src, 0, src.len()), "newText": text })
}

fn publish(uri: &str, diagnostics: Vec<Value>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/publishDiagnostics",
        "params": { "uri": uri, "diagnostics": diagnostics },
    })
}

/// A `query::Location` as an LSP location.
fn lsp_location(reports: &[FileReport], l: &query::Location) -> Value {
    let src = reports
        .iter()
        .find(|r| r.path == l.file)
        .map(|r| r.src.as_str())
        .unwrap_or_default();
    let uri = match Path::new(&l.file).canonicalize() {
        Ok(p) => format!("file://{}", p.display()),
        Err(_) => l.file.clone(),
    };
    json!({ "uri": uri, "range": range(src, l.bytes[0], l.bytes[1]) })
}

/// The path of a `file://` URI, with `%XX` escapes decoded.
fn uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok().map(PathBuf::from)
}

/// An LSP position (line, UTF-16 character) for a byte offset.
fn position(src: &str, offset: usize) -> Value {
    let offset = offset.min(src.len());
    let before = &src[..src.floor_char_boundary(offset)];
    let line = before.matches('\n').count();
    let start = before.rfind('\n').map_or(0, |i| i + 1);
    let character: usize = before[start..].chars().map(char::len_utf16).sum();
    json!({ "line": line, "character": character })
}

fn range(src: &str, lo: usize, hi: usize) -> Value {
    json!({ "start": position(src, lo), "end": position(src, hi) })
}

/// The byte offset of an LSP position, if it is inside the text.
fn offset(src: &str, line: usize, character: usize) -> Option<usize> {
    let start = if line == 0 {
        0
    } else {
        src.match_indices('\n').nth(line - 1)?.0 + 1
    };
    let mut units = 0;
    for (i, c) in src[start..].char_indices() {
        if units >= character || c == '\n' {
            return Some(start + i);
        }
        units += c.len_utf16();
    }
    Some(src.len())
}

fn read_message(input: &mut impl BufRead) -> std::io::Result<Option<Value>> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some(n) = line.strip_prefix("Content-Length:") {
            length = n.trim().parse::<usize>().ok();
        }
    }
    let Some(length) = length else {
        return Ok(Some(Value::Null));
    };
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

fn write_message(output: &mut impl Write, message: &Value) -> std::io::Result<()> {
    let body = message.to_string();
    write!(output, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    output.flush()
}

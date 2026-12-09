//! The language server (M6): requests in, framed JSON-RPC replies out.

use serde_json::{Value, json};

fn frame(message: Value) -> String {
    let body = message.to_string();
    format!("Content-Length: {}\r\n\r\n{body}", body.len())
}

/// Sends `messages` to the server; returns every message it wrote.
fn session(messages: &[Value]) -> Vec<Value> {
    let input: String = messages.iter().cloned().map(frame).collect();
    let mut output = Vec::new();
    writ::lsp::serve(input.as_bytes(), &mut output).expect("the server runs");
    let text = String::from_utf8(output).unwrap();
    let mut replies = Vec::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("\r\n\r\n") {
        let length: usize = rest["Content-Length: ".len()..at].parse().unwrap();
        let body = &rest[at + 4..at + 4 + length];
        replies.push(serde_json::from_str(body).unwrap());
        rest = &rest[at + 4 + length..];
    }
    replies
}

fn reply(replies: &[Value], id: u64) -> &Value {
    &replies.iter().find(|r| r["id"] == id).expect("a reply")["result"]
}

#[test]
fn the_server_answers_editor_requests() {
    let root = std::fs::canonicalize("examples").unwrap();
    let path = root.join("bank.writ");
    let uri = format!("file://{}", path.display());
    let text = std::fs::read_to_string(&path).unwrap();
    let doc = json!({ "uri": uri });
    let at = |id: u64, method: &str, line: u64, character: u64| {
        json!({
            "jsonrpc": "2.0", "id": id, "method": method,
            "params": {
                "textDocument": doc, "position": { "line": line, "character": character },
                "context": { "includeDeclaration": false },
            },
        })
    };
    let broken = text.replace("account.frozen", "account.frozne");
    let replies = session(&[
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "rootUri": format!("file://{}", root.display()) } }),
        json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": { "uri": uri, "text": text } } }),
        at(2, "textDocument/hover", 44, 19),
        at(3, "textDocument/definition", 44, 19),
        at(4, "textDocument/references", 30, 8),
        json!({ "jsonrpc": "2.0", "method": "textDocument/didChange", "params": { "textDocument": doc, "contentChanges": [{ "text": broken }] } }),
        json!({ "jsonrpc": "2.0", "id": 5, "method": "shutdown" }),
        json!({ "jsonrpc": "2.0", "method": "exit" }),
    ]);
    assert_eq!(reply(&replies, 1)["capabilities"]["hoverProvider"], true);
    let published: Vec<&Value> = replies
        .iter()
        .filter(|r| r["method"] == "textDocument/publishDiagnostics")
        .collect();
    assert_eq!(published.len(), 2);
    assert_eq!(published[0]["params"]["diagnostics"], json!([]));
    let errors = published[1]["params"]["diagnostics"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(
        errors[0]["range"]["start"],
        json!({ "line": 44, "character": 15 })
    );

    let hover = reply(&replies, 2)["contents"]["value"].as_str().unwrap();
    assert!(
        hover.contains("Bool") && hover.contains("bank::Account::frozen"),
        "{hover}"
    );
    let definition = reply(&replies, 3);
    assert_eq!(
        definition["range"]["start"],
        json!({ "line": 15, "character": 4 })
    );
    assert!(
        definition["uri"]
            .as_str()
            .unwrap()
            .ends_with("examples/bank.writ")
    );
    let refs = reply(&replies, 4).as_array().unwrap();
    assert_eq!(
        refs.len(),
        4,
        "find is used in the interface and three times in withdraw"
    );
    assert_eq!(reply(&replies, 5), &Value::Null);
}

#[test]
fn positions_count_utf16_code_units() {
    let uri = "file:///tmp/unicode.writ";
    let line = "    \"é😀\" + y";
    let text = format!("fn f() -> String\ndo\n{line}\nend f\n");
    let replies = session(&[
        json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": { "uri": uri, "text": text } } }),
    ]);
    let diagnostics = replies[0]["params"]["diagnostics"].as_array().unwrap();
    let unknown = diagnostics
        .iter()
        .find(|d| d["code"] == "E0200")
        .expect("E0200");
    // `😀` is two UTF-16 units: `y` is at character 12, though it is the 12th character.
    assert_eq!(
        unknown["range"]["start"],
        json!({ "line": 2, "character": 12 })
    );
}

#[test]
fn quick_fixes_and_formatting() {
    let uri = "file:///tmp/fixes.writ";
    let text = "fn f(amount: Int) -> Int\ndo\n    amuont+1\nend f\n";
    let doc = json!({ "uri": uri });
    let replies = session(&[
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
        json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": { "uri": uri, "text": text } } }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "textDocument/codeAction", "params": {
            "textDocument": doc,
            "range": { "start": { "line": 2, "character": 4 }, "end": { "line": 2, "character": 4 } },
            "context": { "diagnostics": [] },
        } }),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "textDocument/formatting", "params": { "textDocument": doc, "options": {} } }),
    ]);
    let caps = &reply(&replies, 1)["capabilities"];
    assert_eq!(caps["documentFormattingProvider"], true);
    let actions = reply(&replies, 2).as_array().unwrap();
    let quick = actions
        .iter()
        .find(|a| a["kind"] == "quickfix")
        .expect("a quick fix");
    let edit = &quick["edit"]["changes"][uri][0];
    assert_eq!(edit["newText"], "amount");
    assert_eq!(edit["range"]["start"], json!({ "line": 2, "character": 4 }));
    let all = actions
        .iter()
        .find(|a| a["kind"] == "source.fixAll")
        .expect("fix all");
    assert!(
        all["edit"]["changes"][uri][0]["newText"]
            .as_str()
            .unwrap()
            .contains("amount+1")
    );
    let formatted = &reply(&replies, 3)[0];
    assert_eq!(
        formatted["newText"],
        "fn f(amount: Int) -> Int\ndo\n    amuont + 1\nend f\n"
    );
}

#[test]
fn contracts_are_verified_on_open_and_save() {
    if writ::verify::solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let path = std::fs::canonicalize("tests/fixtures/floats.writ").unwrap();
    let uri = format!("file://{}", path.display());
    let text = std::fs::read_to_string(&path).unwrap();
    let doc = json!({ "uri": uri });
    let replies = session(&[
        json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": { "uri": uri, "text": text } } }),
        json!({ "jsonrpc": "2.0", "method": "textDocument/didChange", "params": { "textDocument": doc, "contentChanges": [{ "text": text }] } }),
        json!({ "jsonrpc": "2.0", "method": "textDocument/didSave", "params": { "textDocument": doc } }),
    ]);
    let codes = |i: usize| -> Vec<String> {
        replies[i]["params"]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["code"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(codes(0), ["W0500"], "refuted on open");
    assert!(codes(1).is_empty(), "dropped while editing");
    assert_eq!(codes(2), ["W0500"], "verified again on save");
}

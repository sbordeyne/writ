//! Native versions of the prelude's `String` methods for the interpreter.
//! They follow the prelude's definitions exactly (positions count Unicode
//! scalars), as the C runtime's `writ_str_*` functions do for built programs.

/// The `String` methods implemented natively rather than in Writ.
pub(crate) fn is_native(method: &str) -> bool {
    matches!(
        method,
        "position"
            | "eq_ignore_case"
            | "starts_with"
            | "ends_with"
            | "slice"
            | "split"
            | "lines"
            | "trim"
            | "trim_start"
            | "trim_end"
            | "replace"
            | "to_upper"
            | "to_lower"
    )
}

/// The scalar position of the first occurrence of `part`, or -1.
pub(crate) fn position(s: &str, part: &str) -> i128 {
    s.find(part)
        .map_or(-1, |byte| s[..byte].chars().count() as i128)
}

/// The scalars from `from` up to, not including, `to`.
pub(crate) fn slice(s: &str, from: usize, to: usize) -> String {
    s.chars().skip(from).take(to.saturating_sub(from)).collect()
}

/// The lines without their LF or CRLF; a final line break starts no line.
pub(crate) fn lines(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, b) in s.bytes().enumerate() {
        if b == b'\n' {
            let stop = if i > start && s.as_bytes()[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            out.push(s[start..stop].to_string());
            start = i + 1;
        }
    }
    if start < s.len() {
        out.push(s[start..].to_string());
    }
    out
}

/// Unicode White_Space, as the prelude defines it.
pub(crate) fn white(c: char) -> bool {
    matches!(u32::from(c), 9..=13 | 32 | 133 | 160 | 5760 | 8192..=8202 | 8232 | 8233 | 8239 | 8287 | 12288)
}

/// The prelude's simple upper-case mapping: Latin-1, Greek (with tonos), Cyrillic.
pub(crate) fn upper(c: char) -> char {
    let n = u32::from(c);
    let m = match n {
        97..=122 | 945..=969 | 1072..=1103 if n != 962 => n - 32,
        224..=254 if n != 247 => n - 32,
        962 => 931,
        940 => 902,
        941..=943 => n - 37,
        972 => 908,
        973 | 974 => n - 63,
        1104..=1119 => n - 80,
        _ => n,
    };
    char::from_u32(m).unwrap_or(c)
}

/// The prelude's simple lower-case mapping.
pub(crate) fn lower(c: char) -> char {
    let n = u32::from(c);
    let m = match n {
        65..=90 | 913..=937 | 1040..=1071 if n != 930 => n + 32,
        192..=222 if n != 215 => n + 32,
        902 => 940,
        904..=906 => n + 37,
        908 => 972,
        910 | 911 => n + 63,
        1024..=1039 => n + 80,
        _ => n,
    };
    char::from_u32(m).unwrap_or(c)
}

/// `Json.quote`: in quotes, with `"`, `\\` and control characters escaped.
pub(crate) fn json_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 32 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `Http.head_parts`: as the C runtime's `writ_http_head` (see there).
pub(crate) fn http_head(head: &str) -> Vec<String> {
    let lines: Vec<&str> = head.split("\r\n").collect();
    let first: Vec<&str> = lines[0].split(' ').collect();
    if first.len() != 3 || !first[2].starts_with("HTTP/1.") {
        return Vec::new();
    }
    let mut out: Vec<String> = first.iter().map(|p| p.to_string()).collect();
    for line in &lines[1..] {
        let Some(colon) = line.find(':') else {
            return vec![line.to_string()];
        };
        out.push(line[..colon].trim_matches(white).to_string());
        out.push(line[colon + 1..].trim_matches(white).to_string());
    }
    out
}

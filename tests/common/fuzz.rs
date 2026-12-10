//! Random Writ programs over `Int`, for the soundness and codegen fuzzers.

pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    pub fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
}

pub fn atom(rng: &mut Rng, vars: &[&str]) -> String {
    match rng.below(10) {
        0..=2 => (rng.below(7) as i64 - 3).to_string(),
        // Around the edges of a machine word, where exact `Int` must carry on.
        3 => rng
            .pick(&[
                "4611686018427387903",
                "4611686018427387904",
                "9223372036854775807",
                "(0 - 9223372036854775807 - 1)",
                "100000000000000000000",
            ])
            .to_string(),
        _ => rng.pick(vars).to_string(),
    }
}

/// An `Int` expression over `vars`, `depth` levels deep at most.
pub fn expr(rng: &mut Rng, vars: &[&str], depth: u32) -> String {
    if depth == 0 || rng.below(3) == 0 {
        return atom(rng, vars);
    }
    match rng.below(6) {
        0 => format!(
            "(if {} then {} else {} end if)",
            cond(rng, vars, depth - 1),
            expr(rng, vars, depth - 1),
            expr(rng, vars, depth - 1)
        ),
        _ => {
            let op = rng.pick(&["+", "-", "*", "/", "%", "+", "-"]);
            format!(
                "({} {op} {})",
                expr(rng, vars, depth - 1),
                expr(rng, vars, depth - 1)
            )
        }
    }
}

pub fn cond(rng: &mut Rng, vars: &[&str], depth: u32) -> String {
    let op = rng.pick(&["<", "<=", ">", ">=", "==", "!="]);
    format!("{} {op} {}", expr(rng, vars, depth), expr(rng, vars, depth))
}

pub fn function(rng: &mut Rng, k: usize) -> String {
    let refinement = rng.pick(&["", " where >= 0", " where > -5", " where 0..10"]);
    let ret = rng.pick(&["", " where >= 0", " where != 0"]);
    let mut out = format!("pub fn f{k}(a: Int{refinement}, b: Int) -> Int{ret}\n");
    if rng.below(2) == 0 {
        out.push_str(&format!("    requires {}\n", cond(rng, &["a", "b"], 1)));
    }
    for _ in 0..rng.below(3) {
        let c = cond(rng, &["a", "b", "result"], 1);
        out.push_str(&format!("    ensures {c}\n"));
    }
    out.push_str("    intent \"Fuzzed.\"\ndo\n");
    out.push_str(&format!("    let x = {}\n", expr(rng, &["a", "b"], 2)));
    out.push_str(&format!(
        "    {}\nend f{k}\n",
        expr(rng, &["a", "b", "x"], 3)
    ));
    out
}

/// A function with a counted loop: random invariants, and a random `break`,
/// `continue` or `return` inside.
pub fn looping(rng: &mut Rng, k: usize) -> String {
    let ret = rng.pick(&["", " where >= 0"]);
    let mut out = format!("pub fn g{k}(a: Int, b: Int) -> Int{ret}\n");
    for _ in 0..rng.below(2) {
        let c = cond(rng, &["a", "b", "result"], 1);
        out.push_str(&format!("    ensures {c}\n"));
    }
    out.push_str("    intent \"Fuzzed.\"\ndo\n");
    out.push_str(&format!("    var s = {}\n", expr(rng, &["a", "b"], 1)));
    out.push_str("    for i in 0..a % 6\n");
    for _ in 0..rng.below(3) {
        let c = cond(rng, &["s", "i", "a", "b"], 1);
        out.push_str(&format!("        invariant {c}\n"));
    }
    out.push_str("    do\n");
    out.push_str(&format!(
        "        s = s + {}\n",
        expr(rng, &["i", "s", "b"], 2)
    ));
    let exit = match rng.below(4) {
        0 => "break".to_string(),
        1 => "continue".to_string(),
        2 => format!("return {}", expr(rng, &["i", "s"], 1)),
        _ => String::new(),
    };
    if !exit.is_empty() {
        let c = cond(rng, &["s", "i", "b"], 1);
        out.push_str(&format!(
            "        if {c} then\n            {exit}\n        end if\n"
        ));
        out.push_str("        s = s - 1\n");
    }
    out.push_str(&format!("    end for\n    s\nend g{k}\n"));
    out
}

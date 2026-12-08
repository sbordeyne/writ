//! "Did you mean" suggestions, ranked by edit distance.

/// Optimal string alignment distance: insertions, deletions, substitutions and
/// adjacent transpositions each cost 1.
pub fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }
    d[a.len()][b.len()]
}

/// The single closest candidate within a budget that grows with the name's
/// length. `None` when nothing is close enough or two candidates tie, because
/// an ambiguous suggestion must not become a machine-applied fix.
pub fn closest<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let budget = (name.chars().count() / 3).max(1);
    let mut best: Option<(usize, &str)> = None;
    let mut tied = false;
    for candidate in candidates {
        if candidate == name {
            continue;
        }
        let d = distance(name, candidate);
        if d > budget {
            continue;
        }
        match best {
            Some((bd, _)) if d > bd => {}
            Some((bd, bc)) if d == bd => tied |= bc != candidate,
            _ => {
                best = Some((d, candidate));
                tied = false;
            }
        }
    }
    if tied { None } else { best.map(|(_, c)| c) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances_and_suggestions() {
        assert_eq!(distance("acount", "account"), 1);
        assert_eq!(distance("lenght", "length"), 1);
        assert_eq!(distance("abc", "xyz"), 3);
        assert_eq!(closest("acount", ["account", "balance"]), Some("account"));
        assert_eq!(
            closest("acount", ["account", "amount"]),
            None,
            "both one edit away"
        );
        assert_eq!(closest("cat", ["bat", "hat"]), None, "tie");
        assert_eq!(closest("zebra", ["account"]), None, "too far");
        assert_eq!(
            closest("x", ["x"]),
            None,
            "an exact match is not a suggestion"
        );
    }
}

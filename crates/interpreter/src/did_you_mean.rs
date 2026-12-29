//! Edit-distance "did you mean?" suggestions.
//!
//! Shared by typechecker diagnostics and by package/builtin discovery, which
//! needs the same candidate matching outside the typechecker.

pub fn closest_match<'a>(
    query: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let threshold = (query.len() / 3).max(2);
    let mut best: Option<(usize, &'a str)> = None;
    for c in candidates {
        let d = levenshtein(query, c);
        if d > threshold {
            continue;
        }
        match best {
            Some((bd, _)) if bd <= d => {}
            _ => best = Some((d, c)),
        }
    }
    best.map(|(_, c)| c)
}

/// Keeps `candidate` only when TypeScript would suggest it for `name` too, for
/// its own "Did you mean" sentences. [`closest_match`] is more lenient, which
/// suits a help line: it takes `v` for `s`.
///
/// Follows `getSpellingSuggestion` in TypeScript's `core.ts`, which counts a
/// changed letter as two edits and a change of case as a tenth of one.
pub(crate) fn typescript_suggestion<'a>(name: &str, candidate: Option<&'a str>) -> Option<&'a str> {
    let candidate = candidate?;
    let from: Vec<char> = name.chars().collect();
    let to: Vec<char> = candidate.chars().collect();
    let same_letter = |a: char, b: char| a.to_lowercase().eq(b.to_lowercase());
    let differs_by_case =
        from.len() == to.len() && from.iter().zip(&to).all(|(&a, &b)| same_letter(a, b));
    if candidate == name
        || from.len().abs_diff(to.len()) > (from.len() * 34 / 100).max(2)
        || (to.len() < 3 && !differs_by_case)
    {
        return None;
    }
    // Distances are in tenths of an edit.
    let limit = (from.len() * 4 / 10 + 1) * 10;
    let mut previous: Vec<usize> = (0..=to.len()).map(|edits| edits * 10).collect();
    for (row, &a) in from.iter().enumerate() {
        let mut current = vec![(row + 1) * 10];
        for (column, &b) in to.iter().enumerate() {
            let substituted = previous[column]
                + if a == b {
                    0
                } else if same_letter(a, b) {
                    1
                } else {
                    20
                };
            current.push(
                substituted
                    .min(previous[column + 1] + 10)
                    .min(current[column] + 10),
            );
        }
        previous = current;
    }
    (previous[to.len()] < limit).then_some(candidate)
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    // Make `a` the shorter side so the row vec is O(min(len)).
    let (a, b) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut prev: Vec<usize> = (0..=a.len()).collect();
    let mut curr: Vec<usize> = vec![0; a.len() + 1];
    for (j, &bc) in b.iter().enumerate() {
        curr[0] = j + 1;
        for (i, &ac) in a.iter().enumerate() {
            let cost = if ac == bc { 0 } else { 1 };
            curr[i + 1] = (curr[i] + 1).min(prev[i + 1] + 1).min(prev[i] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[a.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_char_typo_matches() {
        assert_eq!(
            closest_match("consol", ["console", "context", "main"]),
            Some("console"),
        );
    }

    #[test]
    fn transposition_matches() {
        assert_eq!(
            closest_match("numbre", ["number", "string", "boolean"]),
            Some("number"),
        );
    }

    #[test]
    fn unrelated_returns_none() {
        assert_eq!(closest_match("xyz", ["console", "string", "number"]), None,);
    }

    #[test]
    fn empty_candidates_returns_none() {
        let v: Vec<&str> = vec![];
        assert_eq!(closest_match("anything", v), None);
    }

    #[test]
    fn ties_break_by_first_iteration_order() {
        assert_eq!(closest_match("aa", ["ab", "ac"]), Some("ab"));
    }

    #[test]
    fn threshold_scales_with_length() {
        assert_eq!(
            closest_match("consoel", ["console", "xyzabcd"]),
            Some("console"),
        );
    }

    #[test]
    fn exact_match_returns_self() {
        assert_eq!(closest_match("foo", ["foo", "bar"]), Some("foo"));
    }

    #[test]
    fn longer_query_allows_more_edits() {
        assert_eq!(
            closest_match("prevDestnce", ["prevDistance", "unrelated"]),
            Some("prevDistance"),
        );
    }

    /// Each answer is what `tsc` 6.0.3 gives for a property read.
    #[test]
    fn typescript_suggestions_follow_tsc() {
        for (name, candidate, suggested) in [
            ("s", "v", false),
            ("ab", "AB", true),
            ("orign", "origin", true),
            ("foo", "fop", false),
            ("foo", "fooo", true),
            ("toNumber", "Number", true),
            ("length", "length", false),
            ("colour", "color", true),
        ] {
            assert_eq!(
                typescript_suggestion(name, Some(candidate)).is_some(),
                suggested,
                "`{name}` against `{candidate}`"
            );
        }
        assert_eq!(typescript_suggestion("name", None), None);
    }

    #[test]
    fn levenshtein_basic_cases() {
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("", "abc"), 3);
        assert_eq!(levenshtein("abc", ""), 3);
        assert_eq!(levenshtein("foo", "foo"), 0);
    }
}

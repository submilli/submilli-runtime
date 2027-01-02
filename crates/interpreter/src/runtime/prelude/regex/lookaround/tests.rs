use super::*;
use crate::runtime::limits::TenantLimits;
use crate::runtime::prelude::regex::engine::{Matcher, build_regex, translate_js_pattern};

/// A run with `fuel` left.
struct TestHost {
    fuel: u64,
    limits: TenantLimits,
}

impl TestHost {
    fn new(fuel: u64) -> Self {
        Self {
            fuel,
            limits: TenantLimits::new(1 << 30),
        }
    }
}

impl Host for TestHost {
    fn charge(&mut self, rate: Rate, units: u64) -> wasmtime::Result<()> {
        self.fuel = self
            .fuel
            .checked_sub(rate.cost(units))
            .ok_or_else(|| wasmtime::Error::msg("out of fuel"))?;
        Ok(())
    }

    fn reserve(&mut self, bytes: u64) -> wasmtime::Result<HostBytes> {
        Ok(HostBytes::new(&self.limits, bytes)?)
    }
}

fn lookaround(pattern: &str) -> std::sync::Arc<LookaroundRegex> {
    match build_regex(pattern, "").expect("compiles").0 {
        Matcher::Lookaround(regex) => regex,
        Matcher::Plain(_) => panic!("{pattern} has no lookaround"),
    }
}

/// The fuel a search of the whole text takes.
fn cost(pattern: &str, text: &str) -> u64 {
    const FUEL: u64 = 1 << 40;
    let regex = lookaround(pattern);
    let mut host = TestHost::new(FUEL);
    let positions = regex.positions(&mut host, text).expect("decides");
    regex.exec(&mut host, text, &positions, 0).expect("matches");
    FUEL - host.fuel
}

type Spans = Vec<Option<(usize, usize)>>;

fn spans(hit: ExecSnapshot) -> Spans {
    let mut spans = vec![Some((hit.match_start, hit.match_end))];
    spans.extend(hit.numbered);
    spans
}

/// The rest of a pattern means the same with a lookaround in it as without.
#[test]
fn matches_as_the_regex_crate_does() {
    let patterns = [
        "a|ab",
        "(a|ab)(c|bcd)(d*)",
        "(a*)(a+?)b??",
        "(?:a(b)?|c)+",
        "(a?b??)*",
        "(a|)+",
        "a{2,3}?|b{2,}",
        "(a{0,2}){2}",
        "^.$|\\b\\w|\\B.",
        "[^a]\\s*$",
        "(?<x>[a-c])|(é|😀)+",
        "\\d{0}a",
    ];
    let texts = ["", "a", "abcd", "aaab", "cabab", "b b\na", "é😀c", "\r\nab"];
    for pattern in patterns {
        for flags in ["", "i", "m", "s"] {
            let (Matcher::Plain(plain), flag_set) = build_regex(pattern, flags).expect("compiles")
            else {
                panic!("{pattern} has a lookaround");
            };
            let translated = translate_js_pattern(pattern, flags).expect("translates");
            let ours = LookaroundRegex::new(
                &translated.pattern,
                flag_set,
                &LookaroundNames::new(),
                usize::MAX,
            )
            .expect("compiles");
            for text in texts {
                let mut host = TestHost::new(u64::MAX);
                let positions = ours.positions(&mut host, text).expect("decides");
                for start in (0..=text.len()).filter(|at| text.is_char_boundary(*at)) {
                    let expected: Option<Spans> = plain.captures_at(text, start).map(|found| {
                        found
                            .iter()
                            .map(|group| group.map(|group| (group.start(), group.end())))
                            .collect()
                    });
                    let hit = ours
                        .exec(&mut host, text, &positions, start)
                        .expect("matches");
                    let bounds = ours
                        .find(&mut host, text, &positions, start)
                        .expect("matches");
                    assert_eq!(
                        bounds,
                        hit.as_ref().map(|hit| (hit.match_start, hit.match_end))
                    );
                    assert_eq!(
                        hit.map(spans),
                        expected,
                        "/{pattern}/{flags} on {text:?} at {start}"
                    );
                }
            }
        }
    }
}

/// Patterns that take a backtracking engine exponential or quadratic time.
#[test]
fn work_grows_with_the_input_and_no_faster() {
    for pattern in [
        "(?=(a+)+$)b",
        "(?!(?:a|a)*b)c",
        "(?<=^(?:a+)+)b",
        "(?=.*(?=.*(?!.*c)))b",
        "(?=(?:a?){30}a{30}b)a",
    ] {
        let short = cost(pattern, &"a".repeat(2_000));
        let long = cost(pattern, &"a".repeat(4_000));
        assert!(long <= 2 * short + 1_000, "{pattern}: {short} then {long}");
    }
}

/// Each position clears the slots for a new thread, and stores one thread.
#[test]
fn work_on_slots_is_charged() {
    let groups = 1_000;
    let text = "a".repeat(2_000);
    // The lookahead is read backwards, so its own scan stops at the `b`.
    let pattern = |groups: usize| format!("(?!{}b)a+$", "()".repeat(groups));
    let slots = cost(&pattern(groups), &text) - cost(&pattern(0), &text);
    let one_copy = fuel::SCAN.cost((2 * groups * text.len()) as u64);
    assert!(slots >= 2 * one_copy, "{slots} for {one_copy}");
}

#[test]
fn a_run_short_of_fuel_stops_inside_a_search() {
    let regex = lookaround("(?!b)c");
    let text = "a".repeat(1_000_000);
    let mut host = TestHost::new(10_000);
    assert!(regex.positions(&mut host, &text).is_err());
    let positions = regex
        .positions(&mut TestHost::new(u64::MAX), &text)
        .expect("decides");
    let mut host = TestHost::new(10_000);
    assert!(regex.find(&mut host, &text, &positions, 0).is_err());
}

#[test]
fn working_memory_is_admitted_and_refunded() {
    let regex = lookaround("(?=(a))(?<!b)a");
    let text = "a".repeat(64_000);
    let mut host = TestHost::new(u64::MAX);
    let positions = regex.positions(&mut host, &text).expect("decides");
    let held = 2 * Bits::bytes(text.len()) as u64;
    assert_eq!(host.limits.host_attached_bytes(), held);
    regex
        .exec(&mut host, &text, &positions, 0)
        .expect("matches");
    assert_eq!(host.limits.host_attached_bytes(), held);
    drop(positions);
    assert_eq!(host.limits.host_attached_bytes(), 0);

    host.limits = TenantLimits::new(held - 1);
    assert!(regex.positions(&mut host, &text).is_err());
    assert_eq!(host.limits.host_attached_bytes(), 0);
}

#[test]
fn a_pattern_that_compiles_too_large_is_refused() {
    for pattern in [
        "(?=a{100}{100}{100})",
        "(?:(?:(?=a){100}a){1000}){1000}",
        "(?<!\\w{200000})",
    ] {
        let error = build_regex(pattern, "").expect_err("too large");
        assert!(error.to_string().contains("size limit"), "{error}");
    }
    // A repeated lookaround is compiled once.
    assert_eq!(lookaround("(?:(?=(a)b)a){100}").lookarounds.len(), 1);
}

/// Parts that add nothing to a program don't grow the size that bounds it.
#[test]
fn a_pattern_that_takes_too_long_to_compile_is_refused() {
    for pattern in [
        format!("(?:{}a){{40000}}", "(?=)*".repeat(20_000)),
        format!("(?:(?:{}|)*a){{20000}}", "(?=)".repeat(10_000)),
    ] {
        let error = build_regex(&pattern, "").expect_err("too much work");
        assert!(error.to_string().contains("too long to compile"), "{error}");
    }
}

#[test]
fn lookarounds_nest_as_deep_as_the_parser_allows() {
    let nested = |depth: usize| format!("{}a{}", "(?=".repeat(depth), ")".repeat(depth));
    assert_eq!(lookaround(&nested(249)).lookarounds.len(), 249);
    build_regex(&nested(251), "").expect_err("nested too deep");
}

#[test]
fn inline_flags_reach_into_a_lookaround() {
    for (pattern, text, at) in [
        ("(?i:(?=A)a)(?-i:b)", "ab", 0),
        ("(?m:(?<=^)b)", "a\nb", 2),
        ("(?s:a(?=.))", "a\n", 0),
    ] {
        let regex = lookaround(pattern);
        let mut host = TestHost::new(u64::MAX);
        let positions = regex.positions(&mut host, text).expect("decides");
        let found = regex.find(&mut host, text, &positions, 0).expect("runs");
        assert_eq!(found.map(|(start, _)| start), Some(at), "{pattern}");
    }
}

#[test]
fn a_syntax_error_does_not_show_the_translated_pattern() {
    for (pattern, flags, message) in [
        ("(?=a", "", "unclosed group"),
        ("(?<!a)[b", "", "unclosed character class"),
        ("(?<=a)+", "", "a lookbehind can't be repeated"),
        (
            "(?!a){2}",
            "u",
            "a lookahead can't be repeated under the `u` flag",
        ),
    ] {
        let error = build_regex(pattern, flags)
            .expect_err("invalid")
            .to_string();
        assert!(error.contains(message), "{error}");
        assert!(!error.contains("look."), "{error}");
    }
}

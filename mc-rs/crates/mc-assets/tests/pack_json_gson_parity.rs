//! The pack JSON reader accepts and reads exactly what vanilla 1.8.9's Gson 2.2.4 does.
//!
//! The fixture `tests/fixtures/pack_json_ref.tsv` comes from `javaref/PackJsonRef.java`, which
//! runs Gson 2.2.4's `JsonParser.parse` over a corpus of small documents read as UTF-8 bytes, the
//! way vanilla reads `pack.mcmeta` (regenerate with `javaref/generate-pack-json.ps1`). It pins the
//! byte order mark, comments, lenient names, strings and separators, empty array elements,
//! keyword case, number tokens, escapes, the non-execute prefix, and the strict check of the end
//! of the document.
//!
//! Numbers are compared as serde writes them (`1E2` as `1e+2`): the same value.
//!
//! Two deliberate differences, checked as such:
//!
//! * a lone surrogate from a `\u` escape: a Java string holds it, a Rust string cannot, so it
//!   reads as U+FFFD;
//! * a number 1024 or more characters long in a document that is strict JSON: serde reads a
//!   number, where Gson's reader, its 1024-char buffer full, reads an unquoted string. Only text
//!   serde refuses goes through the Gson rules, and there such a number is a string too.

use mc_assets::pack_json;
use serde_json::{Number, Value};

const FIXTURE: &str = include_str!("fixtures/pack_json_ref.tsv");

/// (case, Java's tree, ours) for the documented differences.
const DIFFERENCES: &[(&str, &str, &str)] = &[
    ("lone_surrogate_escape", "[s:\\ud800x]", "[s:\\ufffdx]"),
    ("long_number_1024", "[s:", "[n:"),
    ("long_fraction_1024", "[s:", "[n:"),
];

struct Case {
    name: &'static str,
    input: Vec<u8>,
    accept: bool,
    tree: &'static str,
}

fn hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "odd hex: {text}");
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex byte"))
        .collect()
}

fn cases() -> Vec<Case> {
    FIXTURE
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            assert_eq!(fields.len(), 4, "malformed fixture line: {line}");
            Case {
                name: fields[0],
                input: hex(fields[1]),
                accept: match fields[2] {
                    "ACCEPT" => true,
                    "REJECT" => false,
                    other => panic!("unknown verdict {other}"),
                },
                tree: fields[3],
            }
        })
        .collect()
}

/// java: `PackJsonRef.escape`: UTF-16 units outside printable ASCII, and the backslash, as
/// `\uXXXX`.
fn escape(text: &str) -> String {
    let mut out = String::new();
    for unit in text.encode_utf16() {
        match u8::try_from(unit) {
            Ok(byte) if (0x20..=0x7e).contains(&byte) && byte != b'\\' => {
                out.push(char::from(byte))
            }
            _ => out.push_str(&format!("\\u{unit:04x}")),
        }
    }
    out
}

/// java: `PackJsonRef.canonical`. serde's map sorts names by UTF-8 bytes and Java's `TreeMap` by
/// UTF-16 units; the two orders agree for every name in the corpus.
fn canonical(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => format!("n:{value}"),
        Value::String(value) => format!("s:{}", escape(value)),
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(canonical).collect();
            format!("[{}]", items.join(","))
        }
        Value::Object(members) => {
            let members: Vec<String> = members
                .iter()
                .map(|(name, value)| format!("{}={}", escape(name), canonical(value)))
                .collect();
            format!("{{{}}}", members.join(","))
        }
    }
}

/// Each `n:` number in a canonical tree as serde writes it.
fn serde_numbers(tree: &str) -> String {
    let mut out = String::new();
    let mut rest = tree;
    while let Some(at) = rest.find("n:") {
        // Only a token start: after `[`, `,` or `=`, or at the very start.
        let token_start =
            at == 0 && out.is_empty() || matches!(rest[..at].chars().last(), Some('[' | ',' | '='));
        out.push_str(&rest[..at + 2]);
        rest = &rest[at + 2..];
        if !token_start {
            continue;
        }
        let len = rest
            .find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E'))
            .unwrap_or(rest.len());
        let (text, tail) = rest.split_at(len);
        match text.parse::<Number>() {
            Ok(number) => out.push_str(&number.to_string()),
            Err(_) => out.push_str(text),
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn expected_tree(case: &Case) -> String {
    let mut tree = case.tree.to_owned();
    for (name, java, ours) in DIFFERENCES {
        if case.name == *name {
            assert!(
                tree.contains(java),
                "{name}: the fixture no longer shows {java}"
            );
            tree = tree.replacen(java, ours, 1);
        }
    }
    serde_numbers(&tree)
}

#[test]
fn pack_json_reads_what_gson_reads() {
    let cases = cases();
    assert!(cases.len() >= 80, "the fixture lost cases: {}", cases.len());
    let mut failures = Vec::new();
    for case in &cases {
        let rust = pack_json::parse(&case.input).map(|value| canonical(&value));
        match (case.accept, rust) {
            (true, Ok(tree)) => {
                let expected = expected_tree(case);
                if tree != expected {
                    failures.push(format!(
                        "{}: read differently\n  java: {expected}\n  rust: {tree}",
                        case.name
                    ));
                }
            }
            (true, Err(error)) => {
                failures.push(format!(
                    "{}: gson accepts, rust rejects: {error}",
                    case.name
                ));
            }
            (false, Ok(tree)) => failures.push(format!(
                "{}: gson rejects ({}), rust accepts: {tree}",
                case.name, case.tree
            )),
            (false, Err(_)) => {}
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The cases packs need are really in the fixture, with Gson's verdict, so a regenerated fixture
/// cannot silently drop them.
#[test]
fn the_fixture_pins_the_cases_packs_need() {
    let cases = cases();
    let verdict = |name: &str| {
        cases
            .iter()
            .find(|case| case.name == name)
            .unwrap_or_else(|| panic!("fixture lacks {name}"))
            .accept
    };
    for accepted in [
        "bom_crlf_section",
        "bom_then_comment",
        "invalid_utf8_in_string",
        "comments_inside",
        "hand_written_mcmeta",
        "trailing_comma_array",
        "semicolons_in_object",
        "arrow",
        "keywords_any_case",
        "raw_newline_in_string",
        "non_execute_prefix",
        "animation_trailing_comma",
        "sounds_json_lenient",
    ] {
        assert!(verdict(accepted), "{accepted} must be a Gson accept");
    }
    for rejected in [
        "two_boms",
        "trailing_comma_object",
        "comment_after_value",
        "garbage_after_value",
        "not_json",
        "unterminated_comment_only",
        "bad_unicode_escape",
    ] {
        assert!(!verdict(rejected), "{rejected} must be a Gson reject");
    }
}

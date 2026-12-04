//! `regex:` and `iregex:` values, anchored to the whole text.
//!
//! `iregex:` works as the format's own matcher does: the pattern is lowercased once, when it
//! compiles, and the text before each search, and then they are matched case-sensitively. Each is
//! lowercased as a whole string the way Java's `String.toLowerCase` does in the root locale, which
//! Rust's `str::to_lowercase` follows, as for `ipattern:`. The pattern's escapes are lowercased
//! with the rest, as that matcher lowercases them, so `\W`, `\D`, `\S` and `\B` become `\w`,
//! `\d`, `\s` and `\b`.
//!
//! Each pattern compiles to a Thompson NFA, which the `regex` crate's NFA engine (the PikeVM)
//! searches in time linear in the text times the NFA's size, whatever the pattern. A small NFA
//! also gets a DFA, built when the pack loads, which searches in time linear in the text alone:
//! most real patterns get one. A DFA cannot place a Unicode word boundary (`\b`) next to a
//! non-ASCII character, so for a pattern with one it stops at the first non-ASCII byte and the
//! NFA engine reads the text instead.
//!
//! The format's regexes are Java's (`java.util.regex`), and its `\d`, `\s` and `\w` are ASCII
//! only, where the `regex` crate's are Unicode: each pattern's are made ASCII before it compiles
//! ([`java_classes`]), after `iregex:` has lowercased it. `.`, `\b` and everything else keep the
//! `regex` crate's meaning.
//!
//! Regexes come from resource packs, which servers can push. One regex may use at most
//! [`REGEX_SIZE_LIMIT`] of heap for its NFA and [`DFA_SIZE_LIMIT`] for its DFA; all the regexes
//! of one load share a [`CompileBudget`]; and every search is charged to its lookup's [`Work`]
//! before it runs.

use std::sync::Arc;

use regex_automata::dfa::{dense, Automaton, StartKind};
use regex_automata::nfa::thompson::{self, pikevm::PikeVM, WhichCaptures, NFA};
use regex_automata::{Anchored, Input};
use regex_syntax::ast::{
    self, Ast, ClassAscii, ClassAsciiKind, ClassBracketed, ClassPerl, ClassPerlKind, ClassSet,
    ClassSetItem,
};

use super::work::{self, Work};

/// The most heap compiling one regex's NFA may use. Each `.` (any character but a newline, in
/// UTF-8) takes about 420 bytes, so `.{150}` fits and `.{160}` does not.
pub(crate) const REGEX_SIZE_LIMIT: usize = 64 * 1024;

/// What the regexes of one load may cost together: each regex's NFA and DFA, and
/// [`REGEX_SIZE_LIMIT`] for each compile that failed on its size (work done for nothing). A
/// typical rule regex costs 5 to 30 KiB of it, most of that its DFA.
pub(crate) const REGEX_BUDGET: usize = 32 * 1024 * 1024;

/// Charged on top of a regex's NFA: its shared parts.
const REGEX_OVERHEAD: usize = 2 * 1024;

/// The most heap one regex's DFA may use, and the most its building may use besides. Real
/// patterns' DFAs take 2 to 30 KiB.
const DFA_SIZE_LIMIT: usize = 64 * 1024;

/// The biggest NFA, in states, a DFA is built from: building one takes time in proportion to its
/// size times the NFA's states. Real patterns have 15 to 80.
const DFA_MAX_NFA_STATES: usize = 128;

/// What compiling the `regex:`/`iregex:` tests of one load may still cost.
///
/// One budget is shared by every rule file of a load, so a file rejected after its regexes
/// compiled still counts. Once it is spent, further regex tests are refused, which skips their
/// rules; the loader logs that once. A quarter of it may go to building DFAs, each charged its
/// size or, when it fails, both its limits: about a third of a second of building at most. A
/// regex without a DFA still works, more slowly.
#[derive(Debug)]
pub(crate) struct CompileBudget {
    left: usize,
    dfa_left: usize,
    refused: usize,
}

impl Default for CompileBudget {
    fn default() -> Self {
        CompileBudget::new(REGEX_BUDGET)
    }
}

impl CompileBudget {
    /// A budget of `bytes`.
    pub(crate) fn new(bytes: usize) -> CompileBudget {
        CompileBudget {
            left: bytes,
            dfa_left: bytes / 4,
            refused: 0,
        }
    }

    /// How many regex tests were refused because the budget was spent.
    pub(crate) fn refused(&self) -> usize {
        self.refused
    }

    /// What is left of the budget.
    #[cfg(test)]
    pub(crate) fn left(&self) -> usize {
        self.left
    }

    fn charge(&mut self, bytes: usize) {
        self.left = self.left.saturating_sub(bytes);
    }
}

/// A compiled `regex:` or `iregex:` value.
#[derive(Debug, Clone)]
pub(crate) struct Regex {
    nfa: PikeVM,
    /// Shared, as the NFA is, so a copy costs no memory.
    dfa: Option<Arc<dense::DFA<Vec<u32>>>>,
    /// What the NFA engine is charged per byte of text: the NFA's size over
    /// [`work::NFA_BYTES_PER_UNIT`].
    nfa_byte: u64,
    /// `iregex:`: the text is lowercased before it is searched (the pattern already is).
    lower: bool,
}

impl Regex {
    /// Compile `source` (for `iregex:`, with `lower`), anchored to the whole text, and charge it
    /// to `budget`.
    pub(crate) fn compile(
        source: &str,
        lower: bool,
        budget: &mut CompileBudget,
    ) -> Result<Regex, String> {
        if budget.left < REGEX_SIZE_LIMIT {
            budget.refused += 1;
            return Err("the pack's regex budget is spent".into());
        }
        let lowered;
        let pattern = if lower {
            // As Java's `String.toLowerCase` in the root locale, escapes and all; see the
            // module's documentation.
            lowered = source.to_lowercase();
            lowered.as_str()
        } else {
            source
        };
        let java = match java_classes(pattern) {
            Ok(java) => java,
            Err(error) => {
                budget.charge(source.len() + REGEX_OVERHEAD);
                return Err(format!("regex {source:?} not supported: {error}"));
            }
        };
        let built = thompson::Compiler::new()
            .configure(
                NFA::config()
                    .nfa_size_limit(Some(REGEX_SIZE_LIMIT))
                    .which_captures(WhichCaptures::None),
            )
            .build(&format!("^(?:{java})$"));
        let nfa = match built {
            Ok(nfa) => nfa,
            Err(error) => {
                // A compile that hit the size limit did that much work for nothing; a syntax
                // error stops early.
                budget.charge(if error.size_limit().is_some() {
                    REGEX_SIZE_LIMIT
                } else {
                    source.len() + REGEX_OVERHEAD
                });
                return Err(format!("regex {source:?} not supported: {error}"));
            }
        };
        budget.charge(nfa.memory_usage() + REGEX_OVERHEAD);
        let dfa = build_dfa(&nfa, budget);
        let nfa_byte = (nfa.memory_usage() as u64 / work::NFA_BYTES_PER_UNIT).max(1);
        let nfa = PikeVM::new_from_nfa(nfa)
            .map_err(|error| format!("regex {source:?} not supported: {error}"))?;
        Ok(Regex {
            nfa,
            dfa,
            nfa_byte,
            lower,
        })
    }

    /// Whether the whole of `text` matches. What that costs is charged to `work` before it runs:
    /// for `iregex:`, lowercasing the text, then each search of what that gives. `false` when it
    /// does not fit.
    pub(crate) fn is_match(&self, text: &str, work: &mut Work) -> bool {
        let lowered;
        let text = if self.lower {
            if !work.charge(work::lowercase(text)) {
                return false;
            }
            lowered = text.to_lowercase();
            lowered.as_str()
        } else {
            text
        };
        // Every search also reads the end of the text.
        let bytes = text.len() as u64 + 1;
        let input = Input::new(text).anchored(Anchored::Yes);
        if let Some(dfa) = &self.dfa {
            if !work.charge(work::TEXT + bytes * work::DFA_BYTE) {
                return false;
            }
            // An error is the DFA stopping at a non-ASCII byte, for a Unicode `\b`.
            if let Ok(found) = dfa.try_search_fwd(&input) {
                return found.is_some();
            }
        }
        work.charge(work::TEXT.saturating_add(bytes.saturating_mul(self.nfa_byte)))
            && self.nfa.is_match(&mut self.nfa.create_cache(), input)
    }
}

/// A DFA for `nfa`, when the NFA is small enough and the load can still afford building one.
fn build_dfa(nfa: &NFA, budget: &mut CompileBudget) -> Option<Arc<dense::DFA<Vec<u32>>>> {
    if nfa.states().len() > DFA_MAX_NFA_STATES
        || budget.dfa_left < 2 * DFA_SIZE_LIMIT
        || budget.left < DFA_SIZE_LIMIT
    {
        return None;
    }
    let built = dense::Builder::new()
        .configure(
            dense::Config::new()
                .start_kind(StartKind::Anchored)
                .unicode_word_boundary(true)
                .dfa_size_limit(Some(DFA_SIZE_LIMIT))
                .determinize_size_limit(Some(DFA_SIZE_LIMIT)),
        )
        .build_from_nfa(nfa);
    match built {
        Ok(dfa) => {
            budget.charge(dfa.memory_usage());
            budget.dfa_left = budget.dfa_left.saturating_sub(dfa.memory_usage());
            Some(Arc::new(dfa))
        }
        Err(_) => {
            budget.dfa_left -= 2 * DFA_SIZE_LIMIT;
            None
        }
    }
}

/// `source` with Java's meaning of `\d`, `\s` and `\w`: ASCII only, `[0-9]`, `[ \t\n\x0B\f\r]`
/// and `[a-zA-Z_0-9]`. Each of these and of `\D`, `\S` and `\W`, inside brackets too, is
/// replaced by the matching ASCII class in brackets of its own: `\d` by `[[:digit:]]`, `\D` by
/// `[^[:digit:]]`. A negated bracket is case-folded before it is negated, so `\W` under the `i`
/// flag still matches no ASCII letter.
///
/// The pattern is parsed alone, so one that would close the group it is wrapped in is an error.
fn java_classes(source: &str) -> Result<String, String> {
    let mut parsed = ast::parse::Parser::new()
        .parse(source)
        .map_err(|error| error.kind().to_string())?;
    // The parser limits how deeply the pattern nests, which bounds this recursion.
    ascii_in_ast(&mut parsed);
    let mut java = String::with_capacity(source.len() + 16);
    // Printing to a `String` does not fail.
    let _ = ast::print::Printer::new().print(&parsed, &mut java);
    Ok(java)
}

fn ascii_in_ast(ast: &mut Ast) {
    match ast {
        Ast::ClassPerl(perl) => {
            let class = ascii_class(perl);
            *ast = Ast::ClassBracketed(Box::new(class));
        }
        Ast::ClassBracketed(class) => ascii_in_set(&mut class.kind),
        Ast::Repetition(repetition) => ascii_in_ast(&mut repetition.ast),
        Ast::Group(group) => ascii_in_ast(&mut group.ast),
        Ast::Alternation(alternation) => alternation.asts.iter_mut().for_each(ascii_in_ast),
        Ast::Concat(concat) => concat.asts.iter_mut().for_each(ascii_in_ast),
        Ast::Empty(_)
        | Ast::Flags(_)
        | Ast::Literal(_)
        | Ast::Dot(_)
        | Ast::Assertion(_)
        | Ast::ClassUnicode(_) => {}
    }
}

fn ascii_in_set(set: &mut ClassSet) {
    match set {
        ClassSet::Item(item) => ascii_in_item(item),
        ClassSet::BinaryOp(op) => {
            ascii_in_set(&mut op.lhs);
            ascii_in_set(&mut op.rhs);
        }
    }
}

fn ascii_in_item(item: &mut ClassSetItem) {
    match item {
        ClassSetItem::Perl(perl) => {
            let class = ascii_class(perl);
            *item = ClassSetItem::Bracketed(Box::new(class));
        }
        ClassSetItem::Bracketed(class) => ascii_in_set(&mut class.kind),
        ClassSetItem::Union(union) => union.items.iter_mut().for_each(ascii_in_item),
        ClassSetItem::Empty(_)
        | ClassSetItem::Literal(_)
        | ClassSetItem::Range(_)
        | ClassSetItem::Ascii(_)
        | ClassSetItem::Unicode(_) => {}
    }
}

/// The bracketed ASCII class that Java's `perl` stands for.
fn ascii_class(perl: &ClassPerl) -> ClassBracketed {
    let kind = match perl.kind {
        ClassPerlKind::Digit => ClassAsciiKind::Digit,
        ClassPerlKind::Space => ClassAsciiKind::Space,
        ClassPerlKind::Word => ClassAsciiKind::Word,
    };
    ClassBracketed {
        span: perl.span,
        negated: perl.negated,
        kind: ClassSet::Item(ClassSetItem::Ascii(ClassAscii {
            span: perl.span,
            kind,
            negated: false,
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compiled(source: &str, lower: bool) -> Regex {
        Regex::compile(source, lower, &mut CompileBudget::default()).expect("compiles")
    }

    /// Ten rarity words, as a pack might test a lore line for any of them.
    const RARITIES: &str = ".*(?:Common|Uncommon|Rare|Epic|Legendary|Mythic|Divine|Special|\
                            Very Special|Supreme).*";

    fn matches(regex: &Regex, text: &str) -> bool {
        regex.is_match(text, &mut Work::lookup())
    }

    #[test]
    fn real_patterns_get_a_dfa_that_agrees_with_the_nfa() {
        let texts = [
            "",
            "Sword",
            "Aspect of the Void Sword 12",
            "\u{a7}6Hyperion \u{a7}d(+8)",
            "une \u{e9}p\u{e9}e",
            "a sword",
            "a swords",
            "\u{a7}7a SWORD of",
            "x\ny",
        ];
        for (source, lower) in [
            (".*Sword.*", false),
            (".*sword.*", true),
            ("(?:\u{a7}[0-9a-fk-or])*Hyperion(?: .*)?", false),
            (".*(Rare|Epic|Legendary) [0-9]+", false),
            (RARITIES, true),
            (".*\\bsword\\b.*", true),
            (".*\\Bword.*", false),
            ("x.y", false),
            ("(?s)x.y", false),
            ("", false),
        ] {
            let regex = compiled(source, lower);
            assert!(regex.dfa.is_some(), "{source:?} gets a DFA");
            let nfa_only = Regex {
                dfa: None,
                ..regex.clone()
            };
            for text in texts {
                assert_eq!(
                    matches(&regex, text),
                    matches(&nfa_only, text),
                    "{source:?} on {text:?}"
                );
            }
        }
        let regex = compiled(".*\\bsword\\b.*", true);
        assert!(
            matches(&regex, "\u{a7}7a SWORD of"),
            "past a non-ASCII byte"
        );
        assert!(!matches(&regex, "\u{a7}7swordfish"));
        assert!(matches(
            &compiled(".*Sword.*", false),
            "Aspect of the Void Sword 12"
        ));
        assert!(!matches(&compiled(".*Sword.*", false), "a sword"));
    }

    #[test]
    fn big_or_exploding_patterns_use_the_nfa_alone() {
        // 813 states: too many to build from.
        assert!(compiled(".*[a-z]{800}9", false).dfa.is_none());
        // 33 states, but a DFA of 2^21 states.
        let regex = compiled(".*a[ab]{20}", false);
        assert!(regex.dfa.is_none());
        assert!(matches(&regex, &format!("a{}", "b".repeat(20))));
        assert!(!matches(&regex, &"b".repeat(21)));
    }

    #[test]
    fn dfa_builds_have_an_allowance_of_their_own() {
        // A failed build is charged both limits: a budget with room for three of them.
        let mut budget = CompileBudget::new(4 * 6 * DFA_SIZE_LIMIT);
        let mut built = 0;
        for i in 0..10 {
            let regex = Regex::compile(&format!(".*a[ab]{{20}}{i}"), false, &mut budget).unwrap();
            assert!(regex.dfa.is_none());
            built += 1;
        }
        assert_eq!(built, 10, "the regexes all work without one");
        assert!(budget.dfa_left < 2 * DFA_SIZE_LIMIT);
        let regex = Regex::compile(".*Sword.*", false, &mut budget).unwrap();
        assert!(regex.dfa.is_none(), "the allowance is spent");
        assert!(matches(&regex, "My Sword"));
    }

    #[test]
    fn a_search_is_charged_before_it_runs() {
        let regex = compiled(".*Sword.*", false);
        let text = "My Sword";
        let cost = work::TEXT + (text.len() as u64 + 1) * work::DFA_BYTE;
        let mut work = Work::new(cost);
        assert!(regex.is_match(text, &mut work));
        assert_eq!(work.left(), 0);
        assert!(!work.over());
        assert!(!regex.is_match(text, &mut work), "nothing left");
        assert!(work.over());

        // On the NFA engine, the text's length times the NFA's size.
        let regex = compiled(".*[a-z]{800}9", false);
        assert!(regex.nfa_byte > 5_000);
        let text = format!("{}9", "a".repeat(800));
        let cost = work::TEXT + (text.len() as u64 + 1) * regex.nfa_byte;
        assert!(!regex.is_match(&text, &mut Work::new(cost - 1)));
        assert!(regex.is_match(&text, &mut Work::new(cost)));

        // `iregex:` lowercases the text first, and each `İ` lowercases to three bytes: the
        // search is charged for what lowercasing gives.
        let regex = compiled(".*sword", true);
        let text = format!("{} SWORD", "\u{130}".repeat(10));
        let lowered = text.to_lowercase().len() as u64;
        assert_eq!(lowered, text.len() as u64 + 10);
        let cost = work::lowercase(&text) + work::TEXT + (lowered + 1) * work::DFA_BYTE;
        assert!(!regex.is_match(&text, &mut Work::new(cost - 1)));
        assert!(regex.is_match(&text, &mut Work::new(cost)));
    }

    /// `source` (with `lower`, for `iregex:`) matches each of `yes` and none of `no`.
    fn check(source: &str, lower: bool, yes: &[&str], no: &[&str]) {
        let regex = compiled(source, lower);
        for text in yes {
            assert!(matches(&regex, text), "{source:?} on {text:?}");
        }
        for text in no {
            assert!(!matches(&regex, text), "{source:?} not on {text:?}");
        }
    }

    #[test]
    fn digits_spaces_and_word_characters_are_ascii_as_in_java() {
        let (arabic_three, fullwidth_one, e_acute) = ("\u{663}", "\u{ff11}", "\u{e9}");
        let (nbsp, em_space, next_line) = ("\u{a0}", "\u{2003}", "\u{85}");
        check(
            r"\d",
            false,
            &["0", "9"],
            &[arabic_three, fullwidth_one, "a"],
        );
        check(r"\D", false, &["a", arabic_three], &["5"]);
        let java_spaces = [" ", "\t", "\n", "\u{b}", "\u{c}", "\r"];
        check(
            r"\s",
            false,
            &java_spaces,
            &[nbsp, em_space, next_line, "a"],
        );
        check(
            r"\S",
            false,
            &["a", nbsp, em_space, next_line],
            &java_spaces,
        );
        check(
            r"\w",
            false,
            &["a", "Z", "0", "_"],
            &[e_acute, "\u{416}", arabic_three, "-"],
        );
        check(r"\W", false, &[e_acute, "-", " "], &["a", "Z", "_", "7"]);
        // In brackets, negated or not, and in set operations.
        check(r"[\w-]+", false, &["a-b_c"], &[e_acute]);
        check(r"[^\w]", false, &[e_acute, "-"], &["a"]);
        check(r"[^\W]", false, &["a", "_"], &[e_acute]);
        check(r"[\W\d]", false, &["5", e_acute], &["a"]);
        check(r"[\w&&[^\d]]", false, &["a"], &["5", e_acute]);
        check(r"[[\s]x]", false, &["\t", "x"], &[nbsp]);
        check(r"[\s\S]", false, &[nbsp, " ", "a"], &[]);
        // Under the `i` flag, a negated class is folded before it is negated.
        check(r"(?i)\w+", false, &["aZ"], &[e_acute]);
        check(r"(?i)\W", false, &[e_acute, "-"], &["k", "K", "s", "S"]);
        check(r"(?i)[^\w]", false, &["-"], &["k", "S"]);
        // `iregex:` makes them ASCII after lowercasing the pattern, which turns `\W` into `\w`
        // and `\D` into `\d`, as the format's matcher does.
        check(r"\w+", true, &["aZ"], &[e_acute]);
        check(r"\W", true, &["k", "K", "s", "S"], &[e_acute, "-"]);
        check(r"\D", true, &["5"], &["a", arabic_three]);
        check(r"[^\W]", true, &[e_acute, "-"], &["k", "S"]);
        // `.`, `\b` and escapes keep their meaning; `\b` is Unicode, as Java's is.
        check(".", false, &[e_acute], &["\n"]);
        let word = "\\b\u{e9}p\u{e9}e\\b";
        check(
            &format!(".*{word}.*"),
            false,
            &["une \u{e9}p\u{e9}e"],
            &["x\u{e9}p\u{e9}e"],
        );
        check(r"\\w", false, &["\\w"], &["a", "\\"]);
        check(r"\x41B\t", false, &["AB\t"], &["AB "]);
    }

    #[test]
    fn iregex_lowercases_the_pattern_and_the_text_as_the_format_does() {
        // The format's own example.
        check(
            "Letter (to|from) .*",
            true,
            &["letter to Herobrine", "LETTER FROM Steve"],
            &["Letter by Herobrine"],
        );
        check(
            "Letter (to|from) .*",
            false,
            &["Letter to Herobrine"],
            &["letter to Herobrine"],
        );
        // A class of capitals is lowercased with the rest of the pattern.
        check("[A-Z]+", true, &["abc", "ABC"], &["123"]);
        check("[A-Z]+", false, &["ABC"], &["abc"]);
        // Lowercased, not case-folded: the long s is already lowercase, the Kelvin sign is not.
        check("s", true, &["S"], &["\u{17f}"]);
        check("k", true, &["K", "\u{212a}"], &[]);
        // Whole strings, as Java lowercases them: `İ` becomes `i` and a combining dot.
        check("\u{130}.*", true, &["\u{130}STANBUL"], &["ISTANBUL"]);
        check("i\u{307}stanbul", true, &["\u{130}STANBUL"], &["istanbul"]);
        // A case-insensitive alternation of many words is as small as a case-sensitive one.
        assert!(compiled(RARITIES, true).dfa.is_some());
        check(
            RARITIES,
            true,
            &["\u{a7}6\u{a7}lLEGENDARY SWORD", "\u{a7}9RARE"],
            &["\u{a7}9UNUSUAL"],
        );
    }

    #[test]
    fn a_pattern_is_parsed_alone_and_printed_back_whole() {
        // It cannot close the group it is wrapped in to escape the anchors.
        let mut budget = CompileBudget::default();
        assert!(Regex::compile("a)|(b", false, &mut budget).is_err());
        assert!(Regex::compile("a)(b", false, &mut budget).is_err());
        // Groups, repetitions, alternations, flags and comments survive the round trip.
        check(
            r"(?i:(sword|axe))\s\d{2,3}(?-i: of \w+)?",
            false,
            &["SWORD 12", "axe 123 of Doom"],
            &["sword 1", "sword 12 OF Doom", "sword\u{a0}12"],
        );
        check(
            "(?x) Sword \\# [0-9]+ # the sword's number",
            false,
            &["Sword#12"],
            &["Sword #12"],
        );
    }
}

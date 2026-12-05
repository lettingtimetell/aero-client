//! `regex:` and `iregex:` values, anchored to the whole text.
//!
//! `iregex:` works as the format's own matcher does: the pattern is lowercased once, when it
//! compiles, and the text before it is searched (by the caller, once per lookup for a string of
//! the stack's), and then they are matched case-sensitively. Each is lowercased as a whole string
//! the way Java's `String.toLowerCase` does in the root locale, which Rust's `str::to_lowercase`
//! follows, as for `ipattern:`. The pattern's escapes are lowercased with the rest, as that
//! matcher lowercases them, so `\W`, `\D`, `\S` and `\B` become `\w`, `\d`, `\s` and `\b`.
//!
//! Each pattern compiles to a Thompson NFA, which the `regex` crate's NFA engine (the PikeVM)
//! searches in time linear in the text times the NFA's size, whatever the pattern. A small NFA
//! also gets a DFA, built when the pack loads, which searches in time linear in the text alone:
//! most real patterns get one. A DFA cannot place a Unicode word boundary (`\b`) next to a
//! non-ASCII character, so for a pattern with one it stops at the first non-ASCII byte. Such a
//! pattern also gets a second DFA whose word boundaries are ASCII's, for texts where the two
//! kinds of boundary are the same: those without word characters outside ASCII, such as most
//! text with colour codes ([`has_non_ascii_word`]). On any other text the NFA engine reads it.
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
    /// For a pattern with a Unicode word boundary: a DFA of the same pattern with ASCII word
    /// boundaries, which gives the same answers on a text without word characters outside ASCII.
    ascii_words: Option<Arc<dense::DFA<Vec<u32>>>>,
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
        let (java, ascii_words) = match java_classes(pattern) {
            Ok(java) => java,
            Err(error) => {
                budget.charge(source.len() + REGEX_OVERHEAD);
                return Err(format!("regex {source:?} not supported: {error}"));
            }
        };
        let nfa = match build_nfa(&java) {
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
        // Its NFA is only built from and dropped: the pattern's own NFA has already been paid
        // for, and this one is about the same size. Its DFA comes out of the same allowance.
        let ascii_words = ascii_words
            .filter(|_| nfa.look_set_any().contains_word_unicode())
            .and_then(|ascii| build_nfa(&ascii).ok())
            .filter(|ascii| !ascii.look_set_any().contains_word_unicode())
            .and_then(|ascii| build_dfa(&ascii, budget));
        let nfa_byte = (nfa.memory_usage() as u64 / work::NFA_BYTES_PER_UNIT).max(1);
        let nfa = PikeVM::new_from_nfa(nfa)
            .map_err(|error| format!("regex {source:?} not supported: {error}"))?;
        Ok(Regex {
            nfa,
            dfa,
            ascii_words,
            nfa_byte,
            lower,
        })
    }

    /// `iregex:`: the text must be lowercased before [`Regex::is_match`] reads it.
    pub(crate) fn lowers(&self) -> bool {
        self.lower
    }

    /// Whether the whole of `text`, already lowercased for `iregex:` ([`Regex::lowers`]),
    /// matches. Each search is charged to `work` before it runs; `false` when one does not fit.
    pub(crate) fn is_match(&self, text: &str, work: &mut Work<'_>) -> bool {
        // Every search also reads the end of the text.
        let bytes = text.len() as u64 + 1;
        let input = Input::new(text).anchored(Anchored::Yes);
        // The pattern's own DFA reads an ASCII text to the end. Telling one apart, a machine word
        // at a time, is a small part of what reading the text is charged, as counting its
        // non-ASCII bytes for a charge is.
        if let (Some(ascii_words), false) = (&self.ascii_words, text.is_ascii()) {
            if !work.charge(work::word_check(text)) {
                return false;
            }
            if !has_non_ascii_word(text) {
                if !work.charge(work::TEXT + bytes * work::DFA_BYTE) {
                    return false;
                }
                // It has no quit bytes, so it always answers.
                if let Ok(found) = ascii_words.try_search_fwd(&input) {
                    return found.is_some();
                }
            }
        }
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

/// Whether `text` has a word character outside ASCII, as the NFA engine's Unicode `\b` sees one:
/// a character of the `regex` crate's Unicode `\w`, which is Unicode Technical Standard #18's
/// (`Alphabetic`, `Mark`, `Decimal_Number`, `Connector_Punctuation` and `Join_Control`), looked
/// up in the same table. Inside ASCII it is `[0-9A-Za-z_]`, as ASCII's `\w` is, so on a text
/// without one, every character is a word character under both or neither, and a Unicode and an
/// ASCII word boundary fall in the same places: `§` and the other symbols are not word
/// characters, and `é`, `٣` and the combining marks are.
fn has_non_ascii_word(text: &str) -> bool {
    !text.is_ascii()
        && text.chars().any(|c| {
            // Without the Unicode tables, every character counts, which keeps the NFA engine.
            !c.is_ascii() && regex_syntax::try_is_word_character(c).unwrap_or(true)
        })
}

/// The Thompson NFA for `pattern`, anchored to the whole text, within [`REGEX_SIZE_LIMIT`].
fn build_nfa(pattern: &str) -> Result<NFA, Box<thompson::BuildError>> {
    thompson::Compiler::new()
        .configure(
            NFA::config()
                .nfa_size_limit(Some(REGEX_SIZE_LIMIT))
                .which_captures(WhichCaptures::None),
        )
        .build(&format!("^(?:{pattern})$"))
        .map_err(Box::new)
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
///
/// With it, when the pattern has a word boundary assertion, comes the same pattern with each
/// such assertion made ASCII's: `\b` as `(?-u:\b)`.
fn java_classes(source: &str) -> Result<(String, Option<String>), String> {
    let mut parsed = ast::parse::Parser::new()
        .parse(source)
        .map_err(|error| error.kind().to_string())?;
    // The parser limits how deeply the pattern nests, which bounds these recursions.
    ascii_in_ast(&mut parsed);
    let print = |parsed: &Ast| {
        let mut out = String::with_capacity(source.len() + 16);
        // Printing to a `String` does not fail.
        let _ = ast::print::Printer::new().print(parsed, &mut out);
        out
    };
    let java = print(&parsed);
    let ascii_words = ascii_word_boundaries(&mut parsed).then(|| print(&parsed));
    Ok((java, ascii_words))
}

/// Makes every word boundary assertion in `ast` ASCII's, by wrapping it in `(?-u:...)`; whether
/// there was one.
fn ascii_word_boundaries(ast: &mut Ast) -> bool {
    match ast {
        Ast::Assertion(assertion) if is_word_boundary(&assertion.kind) => {
            let span = assertion.span;
            let assertion = std::mem::replace(ast, Ast::empty(span));
            let not_unicode = |kind| ast::FlagsItem { span, kind };
            *ast = Ast::group(ast::Group {
                span,
                kind: ast::GroupKind::NonCapturing(ast::Flags {
                    span,
                    items: vec![
                        not_unicode(ast::FlagsItemKind::Negation),
                        not_unicode(ast::FlagsItemKind::Flag(ast::Flag::Unicode)),
                    ],
                }),
                ast: Box::new(assertion),
            });
            true
        }
        Ast::Repetition(repetition) => ascii_word_boundaries(&mut repetition.ast),
        Ast::Group(group) => ascii_word_boundaries(&mut group.ast),
        Ast::Alternation(alternation) => ascii_word_boundaries_in(&mut alternation.asts),
        Ast::Concat(concat) => ascii_word_boundaries_in(&mut concat.asts),
        Ast::Empty(_)
        | Ast::Flags(_)
        | Ast::Literal(_)
        | Ast::Dot(_)
        | Ast::Assertion(_)
        | Ast::ClassUnicode(_)
        | Ast::ClassPerl(_)
        | Ast::ClassBracketed(_) => false,
    }
}

/// [`ascii_word_boundaries`] for each of `asts`, every one of them; whether any had one.
fn ascii_word_boundaries_in(asts: &mut [Ast]) -> bool {
    let mut found = false;
    for ast in asts {
        found |= ascii_word_boundaries(ast);
    }
    found
}

/// Whether `kind` is one of the word boundary assertions: `\b`, `\B`, `\<`, `\>`, `\b{start}`
/// and the like.
fn is_word_boundary(kind: &ast::AssertionKind) -> bool {
    use ast::AssertionKind as Kind;
    match kind {
        Kind::StartLine | Kind::EndLine | Kind::StartText | Kind::EndText => false,
        Kind::WordBoundary
        | Kind::NotWordBoundary
        | Kind::WordBoundaryStart
        | Kind::WordBoundaryEnd
        | Kind::WordBoundaryStartAngle
        | Kind::WordBoundaryEndAngle
        | Kind::WordBoundaryStartHalf
        | Kind::WordBoundaryEndHalf => true,
    }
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

    /// Whether `text` matches, lowercased first for `iregex:`, within a whole lookup's work.
    fn matches(regex: &Regex, text: &str) -> bool {
        let lowered;
        let text = if regex.lowers() {
            lowered = text.to_lowercase();
            lowered.as_str()
        } else {
            text
        };
        regex.is_match(text, &mut Work::lookup())
    }

    /// `regex` searched by the NFA engine alone, which places every Unicode word boundary.
    fn nfa_only(regex: &Regex) -> Regex {
        Regex {
            dfa: None,
            ascii_words: None,
            ..regex.clone()
        }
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
            let nfa_only = nfa_only(&regex);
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

        // With a word boundary, an ASCII text is read by the pattern's own DFA, as any other
        // pattern's.
        let regex = compiled(".*\\bSword\\b.*", false);
        assert!(regex.ascii_words.is_some());
        let text = "My Sword [+5]";
        let cost = work::TEXT + (text.len() as u64 + 1) * work::DFA_BYTE;
        assert!(!regex.is_match(text, &mut Work::new(cost - 1)));
        assert!(regex.is_match(text, &mut Work::new(cost)));
        // On any other text, the check for word characters outside ASCII comes first: on a text
        // without one, the ASCII word boundaries' DFA reads it.
        let text = "\u{a7}7My Sword \u{a7}8[+5]";
        let dfa = work::TEXT + (text.len() as u64 + 1) * work::DFA_BYTE;
        let cost = work::word_check(text) + dfa;
        assert!(!regex.is_match(text, &mut Work::new(cost - 1)));
        assert!(regex.is_match(text, &mut Work::new(cost)));
        // On a text with one, the pattern's own DFA stops at the first non-ASCII byte, and the
        // NFA engine reads the text.
        let text = "\u{e9}p\u{e9}e Sword";
        let cost = work::word_check(text)
            + work::TEXT
            + (text.len() as u64 + 1) * work::DFA_BYTE
            + work::TEXT
            + (text.len() as u64 + 1) * regex.nfa_byte;
        assert!(!regex.is_match(text, &mut Work::new(cost - 1)));
        assert!(regex.is_match(text, &mut Work::new(cost)));
    }

    #[test]
    fn word_characters_are_the_unicode_ones_and_ascii_inside_ascii() {
        // Inside ASCII, Unicode's word characters are ASCII's: `[0-9A-Za-z_]`.
        for byte in 0..=0x7f_u8 {
            let c = char::from(byte);
            assert_eq!(
                regex_syntax::try_is_word_character(c).expect("the Unicode tables"),
                byte.is_ascii_alphanumeric() || byte == b'_',
                "{c:?}"
            );
        }
        // Letters, decimal digits and combining marks are word characters; `§`, other symbols,
        // punctuation and spaces are not.
        for c in [
            '\u{e9}', '\u{df}', '\u{663}', '\u{301}', '\u{3a3}', '\u{212a}',
        ] {
            assert!(has_non_ascii_word(&format!("a{c}")), "{c:?}");
        }
        for c in [
            '\u{a7}', '\u{a0}', '\u{2022}', '\u{272a}', '\u{2741}', '\u{2014}',
        ] {
            assert!(!has_non_ascii_word(&format!("a{c}b")), "{c:?}");
        }
        assert!(!has_non_ascii_word("plain ASCII text_09"));
    }

    #[test]
    fn ascii_word_boundaries_agree_with_unicode_ones_where_they_are_used() {
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        // ASCII letters, digits and punctuation; colour codes; accented letters, which are word
        // characters; non-ASCII digits, a combining mark, symbols and a no-break space.
        let alphabet = [
            "a", "b", "w", "o", "r", "d", "W", "O", "R", "D", "S", "7", "0", "_", " ", " ", "-",
            ".", "\u{a7}", "\u{a7}7", "\u{a7}l", "\u{e9}", "\u{c9}", "\u{df}", "\u{663}",
            "\u{301}", "\u{a0}", "\u{272a}", "\u{130}", "\u{212a}", "word", "Word", "WORD",
        ];
        let patterns = [
            (".*\\bword\\b.*", false),
            (".*\\bword\\b.*", true),
            (".*\\Bor\\B.*", false),
            (".*\\Bor.*", true),
            ("(?:\u{a7}[0-9a-fk-or])*\\bword.*", true),
            (".*\\b[0-9]+\\b.*", false),
            ("\\b.*\\b", false),
            (".*\\b\\w+\\b.*", false),
            (".*[^a]\\bw.*", false),
            (".*\\<word\\>.*", false),
            (".*\\b{start}w.*", false),
            (".*d\\b{end}.*", true),
        ];
        let regexes: Vec<(Regex, Regex)> = patterns
            .iter()
            .map(|&(source, lower)| {
                let regex = compiled(source, lower);
                assert!(regex.ascii_words.is_some(), "{source:?} gets an ASCII DFA");
                let reference = nfa_only(&regex);
                (regex, reference)
            })
            .collect();
        // Texts read by the ASCII DFA, and texts where it would have answered otherwise than the
        // NFA engine: all of those have a word character outside ASCII, so it never reads them.
        // It is checked on ASCII texts too, which the pattern's own DFA reads.
        let (mut read_by_ascii, mut would_differ) = (0, 0);
        for _ in 0..4_000 {
            let text: String = (0..next(12))
                .map(|_| alphabet[next(alphabet.len())])
                .collect();
            for ((source, lower), (regex, reference)) in patterns.iter().zip(&regexes) {
                let text = if *lower {
                    text.to_lowercase()
                } else {
                    text.clone()
                };
                let want = reference.is_match(&text, &mut Work::lookup());
                assert_eq!(
                    regex.is_match(&text, &mut Work::lookup()),
                    want,
                    "{source:?} on {text:?}"
                );
                let ascii = regex.ascii_words.as_ref().expect("an ASCII DFA");
                let input = Input::new(&text).anchored(Anchored::Yes);
                let ascii_says = ascii.try_search_fwd(&input).expect("never quits").is_some();
                if has_non_ascii_word(&text) {
                    would_differ += usize::from(ascii_says != want);
                } else {
                    assert_eq!(ascii_says, want, "{source:?} on {text:?}, ASCII DFA");
                    read_by_ascii += usize::from(!text.is_ascii());
                }
            }
        }
        eprintln!(
            "{read_by_ascii} searches read by the ASCII DFA; {would_differ} where it would have \
             answered otherwise, all kept from it"
        );
        assert!(
            read_by_ascii > 5_000,
            "{read_by_ascii} texts read by the ASCII DFA"
        );
        assert!(
            would_differ > 100,
            "{would_differ} texts the check kept from it"
        );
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

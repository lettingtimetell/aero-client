//! `regex:` and `iregex:` values, anchored to the whole text.
//!
//! Each pattern compiles to a Thompson NFA, which the `regex` crate's NFA engine (the PikeVM)
//! searches in time linear in the text times the NFA's size, whatever the pattern. A small NFA
//! also gets a DFA, built when the pack loads, which searches in time linear in the text alone:
//! most real patterns get one, though a case-insensitive alternation of many words may be too
//! big. A DFA cannot place a Unicode word boundary (`\b`) next to a non-ASCII character, so for a
//! pattern with one it stops at the first non-ASCII byte and the NFA engine reads the text
//! instead.
//!
//! Regexes come from resource packs, which servers can push. One regex may use at most
//! [`REGEX_SIZE_LIMIT`] of heap for its NFA and [`DFA_SIZE_LIMIT`] for its DFA; all the regexes
//! of one load share a [`CompileBudget`]; and every search is charged to its lookup's [`Work`]
//! before it runs.

use std::sync::Arc;

use regex_automata::dfa::{dense, Automaton, StartKind};
use regex_automata::nfa::thompson::{self, pikevm::PikeVM, WhichCaptures, NFA};
use regex_automata::util::syntax;
use regex_automata::{Anchored, Input};

use super::work::{self, Work};

/// The most heap one regex's NFA may use. A single `\w` (Unicode) costs about 18 KiB, so this
/// still fits three of them.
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
}

impl Regex {
    /// Compile `source` (with `fold`, case-insensitively), anchored to the whole text, and
    /// charge it to `budget`.
    pub(crate) fn compile(
        source: &str,
        fold: bool,
        budget: &mut CompileBudget,
    ) -> Result<Regex, String> {
        if budget.left < REGEX_SIZE_LIMIT {
            budget.refused += 1;
            return Err("the pack's regex budget is spent".into());
        }
        let built = thompson::Compiler::new()
            .syntax(syntax::Config::new().case_insensitive(fold))
            .configure(
                NFA::config()
                    .nfa_size_limit(Some(REGEX_SIZE_LIMIT))
                    .which_captures(WhichCaptures::None),
            )
            .build(&format!("^(?:{source})$"));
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
        Ok(Regex { nfa, dfa, nfa_byte })
    }

    /// Whether the whole of `text` matches. Each search is charged to `work` before it runs;
    /// `false` when it does not fit.
    pub(crate) fn is_match(&self, text: &str, work: &mut Work) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn compiled(source: &str, fold: bool) -> Regex {
        Regex::compile(source, fold, &mut CompileBudget::default()).expect("compiles")
    }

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
        for (source, fold) in [
            (".*Sword.*", false),
            (".*sword.*", true),
            ("(?:\u{a7}[0-9a-fk-or])*Hyperion(?: .*)?", false),
            (".*(Rare|Epic|Legendary) [0-9]+", false),
            (".*\\bsword\\b.*", true),
            (".*\\Bword.*", false),
            ("x.y", false),
            ("(?s)x.y", false),
            ("", false),
        ] {
            let regex = compiled(source, fold);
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
    }
}

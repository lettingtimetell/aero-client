//! The work one lookup may do: matching one stack against the rules for its item.
//!
//! Servers can push packs and they choose the stacks those packs test, and some tests take time
//! in proportion to the text they read. A regex on the NFA engine takes the text's length times
//! the regex's size: a third of a second for the biggest regex on the longest string, and a pack
//! can hold hundreds of them. So each lookup gets a fixed [`LOOKUP`] budget, in units of about a
//! nanosecond of the slowest work found for each kind of test on a 2026 desktop CPU.
//!
//! Every rule and every test charges its cost before it runs, and so does each step along a
//! test's path. Once a charge does not fit, the lookup ends without a rule: the rule being tested
//! does not match, whatever its tests' negations say, and neither does any rule after it, so the
//! stack is drawn as if no rule matched it. Which rule a stack gets is still decided by its pack
//! and the stack alone, and it is remembered like any other answer, so a stack pays at most once.
//!
//! The costs are upper bounds: real packs use a small part of the budget (see the tests).
//!
//! A lookup also keeps the stack's strings that `ipattern:` and `iregex:` tests have lowercased,
//! so many rules testing one name or lore line lowercase it once. It keeps them for that lookup
//! only.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::rc::Rc;

/// What one lookup may cost: at most about 16 ms, and every cost below is an upper bound.
pub(crate) const LOOKUP: u64 = 16_000_000;

/// Any rule, and each tag a test's path reaches.
pub(crate) const STEP: u64 = 32;

/// Per key looked up in a compound (each its own allocation, so often a cache miss), and per
/// byte of a path step's key or index read.
pub(crate) const KEY: u64 = 512;
pub(crate) const KEY_BYTE: u64 = 2;

/// Per text test that reads a string's bytes (a regex, a wildcard, or a plain value of the same
/// length), on top of what it reads.
pub(crate) const TEXT: u64 = 128;

/// Per range a `damage`, `stackSize`, `enchantments`, `enchantmentLevels` or `range:` test
/// compares.
pub(crate) const RANGE: u64 = 1;

/// Per byte of a plain value read as a number, and per 8 bytes of one compared with a string of
/// its length.
pub(crate) const COMPARE_BYTE: u64 = 1;

/// Per byte a regex's DFA reads: 1.2 to 1.4 ns measured.
pub(crate) const DFA_BYTE: u64 = 2;

/// The NFA engine reads each byte of text with every state of the regex in the worst case, at
/// up to 0.3 ns per byte of the compiled NFA measured; it is charged 0.5 ns. So a byte of text
/// costs the NFA's size over this.
pub(crate) const NFA_BYTES_PER_UNIT: u64 = 2;

/// Per byte a wildcard piece without `?` is searched for with the standard library's substring
/// search.
pub(crate) const GLOB_BYTE: u64 = 1;

/// Per byte a wildcard piece with `?` is scanned for, per machine word of the piece and per step
/// finding the character among the piece's (up to 11 ns per byte measured for 250 different
/// characters).
pub(crate) const GLOB_WILD_STEP: u64 = 2;

/// Per character of a wildcard piece with `?`, for setting up its scan.
pub(crate) const GLOB_SETUP_CHAR: u64 = 16;

/// Per byte `ipattern:` and `iregex:` lowercase, and on top of that per non-ASCII byte. Once
/// lowercasing meets a non-ASCII character it goes one character at a time: up to 1.9 ns per
/// ASCII byte after one, and up to 14 ns per non-ASCII byte (for a run of capital sigmas, which
/// each look at their neighbours) were measured.
pub(crate) const LOWER_BYTE: u64 = 3;
pub(crate) const LOWER_NON_ASCII_BYTE: u64 = 16;

/// Per byte a regex with a word boundary checks for word characters outside ASCII, before its
/// ASCII DFA may read the text, and on top of that per non-ASCII byte. The check looks each
/// non-ASCII character up in a Unicode table, as lowercasing does, and is charged the same per
/// non-ASCII byte.
pub(crate) const WORD_CHECK_BYTE: u64 = 1;
pub(crate) const WORD_CHECK_NON_ASCII_BYTE: u64 = 16;

/// Per tag a `raw:` test prints, and per byte of string or key in it.
pub(crate) const RAW_TAG: u64 = 64;
pub(crate) const RAW_BYTE: u64 = 2;

/// Per float or double printed as Java prints it: up to 1 us measured, for extreme exponents.
pub(crate) const FLOAT: u64 = 2_000;

/// Per enchantment read from the stack's list: the entry and its two keys, each entry a tag of
/// its own (up to 300 ns measured in a long list).
pub(crate) const ENCHANTMENT: u64 = 512;

/// What lowercasing `text` costs.
pub(crate) fn lowercase(text: &str) -> u64 {
    text.len() as u64 * LOWER_BYTE + non_ascii(text) * LOWER_NON_ASCII_BYTE
}

/// What checking `text` for word characters outside ASCII costs.
pub(crate) fn word_check(text: &str) -> u64 {
    text.len() as u64 * WORD_CHECK_BYTE + non_ascii(text) * WORD_CHECK_NON_ASCII_BYTE
}

fn non_ascii(text: &str) -> u64 {
    text.bytes().filter(|byte| !byte.is_ascii()).count() as u64
}

/// What the current lookup may still cost, and the stack's strings it has lowercased.
///
/// `'s` is how long the stack lives, which is longer than the lookup: a string of the stack's is
/// known by its address while the lookup lasts.
#[derive(Debug)]
pub(crate) struct Work<'s> {
    left: u64,
    over: bool,
    /// The stack's strings lowercased so far, by address and length.
    lowered: HashMap<(usize, usize), Rc<str>>,
    stack: PhantomData<&'s str>,
}

impl<'s> Work<'s> {
    /// A whole lookup's budget.
    pub(crate) fn lookup() -> Work<'s> {
        Work::new(LOOKUP)
    }

    /// A budget of `units`.
    pub(crate) fn new(units: u64) -> Work<'s> {
        Work {
            left: units,
            over: false,
            lowered: HashMap::new(),
            stack: PhantomData,
        }
    }

    /// `text`, a string of the stack's, lowercased for `ipattern:` and `iregex:`. The first time
    /// a lookup asks for a string, lowercasing it is charged and the result kept; after that it
    /// costs nothing. `None` once a charge has not fitted.
    pub(crate) fn lowered(&mut self, text: &'s str) -> Option<Rc<str>> {
        if self.over {
            return None;
        }
        // The stack outlives the lookup, so no other string can have this address meanwhile.
        let key = (text.as_ptr() as usize, text.len());
        if let Some(lowered) = self.lowered.get(&key) {
            return Some(Rc::clone(lowered));
        }
        if !self.charge(lowercase(text)) {
            return None;
        }
        let lowered: Rc<str> = text.to_lowercase().into();
        self.lowered.insert(key, Rc::clone(&lowered));
        Some(lowered)
    }

    /// Take `units`, if that much is left. Once a charge does not fit, every later one fails too.
    #[must_use]
    pub(crate) fn charge(&mut self, units: u64) -> bool {
        if self.over || units > self.left {
            self.over = true;
            return false;
        }
        self.left -= units;
        true
    }

    /// Whether a charge did not fit: the lookup's tests no longer run.
    pub(crate) fn over(&self) -> bool {
        self.over
    }

    /// What is left.
    #[cfg(test)]
    pub(crate) fn left(&self) -> u64 {
        self.left
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_string_is_lowercased_once_per_lookup() {
        let stack = String::from("SWORD OF THE END");
        let mut work = Work::new(lowercase(&stack));
        let lowered = work.lowered(&stack).expect("fits");
        assert_eq!(&*lowered, "sword of the end");
        assert_eq!(work.left(), 0);
        // Asked again, it costs nothing.
        assert!(work.lowered(&stack).is_some());
        assert!(!work.over());
        // The same text elsewhere is another string, lowercased and charged on its own.
        let copy = stack.clone();
        assert!(work.lowered(&copy).is_none());
        assert!(work.over());
        // A new lookup starts with none.
        let mut work = Work::new(lowercase(&stack) - 1);
        assert!(work.lowered(&stack).is_none());
    }
}

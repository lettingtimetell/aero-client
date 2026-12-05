//! `pattern:` and `ipattern:` values: `*` matches any run of characters (or none), `?` exactly
//! one character, and `\` makes the next character literal.
//!
//! `ipattern:` lowercases the pattern once and the text before it is matched (by the caller, once
//! per lookup for a string of the stack's), then matches them as `pattern:` does, as the format's
//! own matcher does. Each is lowercased as a whole string the way Java's `String.toLowerCase`
//! does in the root locale, which Rust's `str::to_lowercase` follows: `Σ` at the end of a word
//! becomes `ς`, and `İ` becomes `i` and a combining dot. (The format's matcher uses the player's
//! default locale: this is what it does in English, not in Turkish, where `I` lowercases to a
//! dotless `ı`.)
//!
//! Matching takes time linear in the text. The pattern is split at its `*`s into pieces. The piece
//! before the first `*` must start the text, the piece after the last `*` must end it, and each
//! piece between is searched for after the one before. Taking the leftmost place for each piece
//! never loses a match, so nothing is retried. A piece without `?` is searched for with the
//! standard library's substring search; one with `?` with a bit-parallel scan (shift-and) that
//! follows every position of the piece at once.

use super::held;
use super::work::{self, Work};

/// The longest pattern accepted, in characters. Real patterns are a few dozen; this keeps the
/// scan for a piece with `?` to at most four machine words per character of text.
pub(crate) const MAX_PATTERN_CHARS: usize = 256;

const WORDS: usize = MAX_PATTERN_CHARS / 64;

/// A compiled `pattern:` or `ipattern:` value.
///
/// Its pieces are parts of one string, so a pattern of many short pieces keeps a few bytes for
/// each.
#[derive(Debug, Clone)]
pub(crate) struct Glob {
    /// `ipattern:`: the text is lowercased before matching (the pattern already is).
    fold: bool,
    /// Whether the pattern has a `*`. Without one, `head` is the whole pattern.
    star: bool,
    /// The pattern's characters without its `*`s and escaping `\`s, with a `?` in each
    /// wildcard's place.
    chars: Box<str>,
    /// Which characters of `chars` are wildcards (a `?` written without `\`), by position.
    wild: [u64; WORDS],
    /// The piece before the first `*`, which must start the text.
    head: Option<Span>,
    /// The piece after the last `*`, which must end the text.
    tail: Option<Span>,
    /// The pieces between, found in order.
    middle: Box<[Span]>,
    /// What a match costs besides reading the text, in lookup work units.
    setup: u64,
    /// What a match costs per byte of text, lowercasing aside.
    per_byte: u64,
}

/// A run of literal characters and `?`s between `*`s: a part of [`Glob::chars`].
#[derive(Debug, Clone, Copy)]
struct Span {
    /// Where it is in `chars`, in bytes.
    start: u16,
    end: u16,
    /// Its first character's position among the pattern's characters.
    first: u16,
    /// How many characters.
    len: u16,
}

impl Span {
    /// The span from `from` to `to`, each a `(byte, character)` position in `chars`. A pattern
    /// has at most [`MAX_PATTERN_CHARS`] characters, of at most four bytes each.
    fn new(from: (usize, usize), to: (usize, usize)) -> Span {
        let narrow = |at: usize| u16::try_from(at).expect("a pattern is at most 1 KiB");
        Span {
            start: narrow(from.0),
            end: narrow(to.0),
            first: narrow(from.1),
            len: narrow(to.1 - from.1),
        }
    }
}

/// A piece of the pattern, as it is matched.
#[derive(Clone, Copy)]
struct Piece<'a> {
    /// The characters, with a `?` in each wildcard's place.
    text: &'a str,
    /// The pattern's wildcards, and where this piece starts among its characters.
    wild: &'a [u64; WORDS],
    first: usize,
    /// How many characters.
    len: usize,
}

impl Glob {
    /// Compile `pattern` (the value after `pattern:`, or after `ipattern:` with `fold`).
    pub(crate) fn new(pattern: &str, fold: bool) -> Result<Glob, String> {
        let lowered;
        let pattern = if fold {
            // As Java's `String.toLowerCase` in the root locale; see the module's documentation.
            lowered = pattern.to_lowercase();
            lowered.as_str()
        } else {
            pattern
        };
        let count = pattern.chars().count();
        if count > MAX_PATTERN_CHARS {
            return Err(format!(
                "pattern of {count} characters; at most {MAX_PATTERN_CHARS} are supported"
            ));
        }
        let mut chars = String::with_capacity(pattern.len());
        let mut wild = [0; WORDS];
        let mut spans = Vec::new();
        // Where the piece being read starts, and how far `chars` has got: (byte, character).
        let mut from = (0, 0);
        let mut at = 0;
        let mut input = pattern.chars();
        while let Some(c) = input.next() {
            let c = match c {
                '*' => {
                    spans.push(Span::new(from, (chars.len(), at)));
                    from = (chars.len(), at);
                    continue;
                }
                '?' => {
                    wild[at / 64] |= 1 << (at % 64);
                    '?'
                }
                '\\' => input.next().unwrap_or('\\'),
                c => c,
            };
            chars.push(c);
            at += 1;
        }
        spans.push(Span::new(from, (chars.len(), at)));
        let chars: Box<str> = chars.into();
        if spans.len() == 1 {
            return Ok(Glob {
                fold,
                star: false,
                chars,
                wild,
                head: spans.pop(),
                tail: None,
                middle: Box::default(),
                setup: 0,
                per_byte: work::GLOB_BYTE,
            });
        }
        let tail = spans.pop().filter(|span| span.len > 0);
        let mut spans = spans.into_iter();
        let head = spans.next().filter(|span| span.len > 0);
        let middle: Box<[Span]> = spans.filter(|span| span.len > 0).collect();
        // A piece between stars with a `?` is scanned for bit by bit, after a setup per
        // character; the others are found by the standard library.
        let mut setup = 0;
        let mut per_byte = work::GLOB_BYTE;
        for span in middle.iter() {
            let piece = Piece::of(&chars, &wild, *span);
            if piece.has_wildcard() {
                setup += piece.len as u64 * work::GLOB_SETUP_CHAR;
                per_byte = per_byte.max(work::GLOB_WILD_STEP * piece.scan_steps());
            }
        }
        Ok(Glob {
            fold,
            star: true,
            chars,
            wild,
            head,
            tail,
            middle,
            setup,
            per_byte,
        })
    }

    /// `ipattern:`: the text must be lowercased before [`Glob::is_match`] reads it.
    pub(crate) fn folds(&self) -> bool {
        self.fold
    }

    /// Whether the whole of `text`, already lowercased for `ipattern:` ([`Glob::folds`]),
    /// matches. The scan is charged to `work` before it runs; `false` when it does not fit.
    pub(crate) fn is_match(&self, text: &str, work: &mut Work<'_>) -> bool {
        work.charge(work::TEXT + self.setup + text.len() as u64 * self.per_byte)
            && self.matches_lowered(text)
    }

    /// Whether `text` matches, lowercased first for `ipattern:`, within a whole lookup's work.
    #[cfg(test)]
    pub(crate) fn matches(&self, text: &str) -> bool {
        let lowered;
        let text = if self.fold {
            lowered = text.to_lowercase();
            lowered.as_str()
        } else {
            text
        };
        self.is_match(text, &mut Work::lookup())
    }

    /// Whether the whole of `text`, already lowercased for `ipattern:`, matches.
    fn matches_lowered(&self, text: &str) -> bool {
        if !self.star {
            return self
                .head
                .is_some_and(|head| self.piece(head).prefix(text) == Some(text.len()));
        }
        let mut from = 0;
        if let Some(head) = self.head {
            let Some(end) = self.piece(head).prefix(text) else {
                return false;
            };
            from = end;
        }
        let mut to = text.len();
        if let Some(tail) = self.tail {
            let Some(start) = self.piece(tail).suffix(&text[from..]) else {
                return false;
            };
            to = from + start;
        }
        for span in self.middle.iter() {
            let Some(end) = self.piece(*span).find(&text[from..to]) else {
                return false;
            };
            from += end;
        }
        true
    }

    /// What this pattern keeps besides its own size, for its rule's memory estimate.
    pub(crate) fn held(&self) -> usize {
        held::block(self.chars.len()) + held::block(std::mem::size_of_val(&*self.middle))
    }

    fn piece(&self, span: Span) -> Piece<'_> {
        Piece::of(&self.chars, &self.wild, span)
    }
}

impl<'a> Piece<'a> {
    fn of(chars: &'a str, wild: &'a [u64; WORDS], span: Span) -> Piece<'a> {
        Piece {
            text: &chars[usize::from(span.start)..usize::from(span.end)],
            wild,
            first: usize::from(span.first),
            len: usize::from(span.len),
        }
    }

    fn is_wild(&self, index: usize) -> bool {
        let at = self.first + index;
        (self.wild[at / 64] >> (at % 64)) & 1 != 0
    }

    /// Which of the piece's characters are wildcards, by their position in the piece.
    fn mask(&self) -> [u64; WORDS] {
        let (word, shift) = (self.first / 64, self.first % 64);
        let mut out = [0; WORDS];
        for (index, slot) in out.iter_mut().enumerate() {
            let low = self.wild.get(word + index).map_or(0, |bits| bits >> shift);
            let high = match shift {
                0 => 0,
                _ => self
                    .wild
                    .get(word + index + 1)
                    .map_or(0, |bits| bits << (64 - shift)),
            };
            // Only the piece's own characters.
            let keep = match self.len.saturating_sub(index * 64) {
                0 => 0,
                left @ 1..64 => (1 << left) - 1,
                _ => u64::MAX,
            };
            *slot = (low | high) & keep;
        }
        out
    }

    fn has_wildcard(&self) -> bool {
        self.mask() != [0; WORDS]
    }

    /// What scanning for this piece takes per character of text: a step per machine word of the
    /// piece, and one per step of the binary search among its different literal characters.
    fn scan_steps(&self) -> u64 {
        let mut literals: Vec<char> = self
            .text
            .chars()
            .enumerate()
            .filter(|&(index, _)| !self.is_wild(index))
            .map(|(_, c)| c)
            .collect();
        literals.sort_unstable();
        literals.dedup();
        let search = usize::BITS - literals.len().leading_zeros();
        (self.len.div_ceil(64) + search as usize) as u64
    }

    /// If `text` starts with this piece, the byte length of that start.
    fn prefix(&self, text: &str) -> Option<usize> {
        let mut rest = text.char_indices();
        for (index, want) in self.text.chars().enumerate() {
            let (_, got) = rest.next()?;
            if got != want && !self.is_wild(index) {
                return None;
            }
        }
        Some(rest.next().map_or(text.len(), |(at, _)| at))
    }

    /// If `text` ends with this piece, the byte offset where that end starts.
    fn suffix(&self, text: &str) -> Option<usize> {
        let mut rest = text.char_indices().rev();
        let mut start = text.len();
        for (back, want) in self.text.chars().rev().enumerate() {
            let (at, got) = rest.next()?;
            if got != want && !self.is_wild(self.len - 1 - back) {
                return None;
            }
            start = at;
        }
        Some(start)
    }

    /// The leftmost place this piece occurs in `text`: the byte offset just after it.
    fn find(&self, text: &str) -> Option<usize> {
        let wild = self.mask();
        if wild == [0; WORDS] {
            return text.find(self.text).map(|at| at + self.text.len());
        }
        // For each literal character of the piece, the positions it may stand at: its own and
        // every wildcard's. Any other character may stand only at the wildcards.
        let mut literals: Vec<(char, usize)> = self
            .text
            .chars()
            .enumerate()
            .filter(|&(index, _)| !self.is_wild(index))
            .map(|(index, c)| (c, index))
            .collect();
        literals.sort_unstable();
        let mut masks: Vec<(char, [u64; WORDS])> = Vec::new();
        for (c, index) in literals {
            if masks.last().is_none_or(|(last, _)| *last != c) {
                masks.push((c, wild));
            }
            if let Some((_, mask)) = masks.last_mut() {
                mask[index / 64] |= 1 << (index % 64);
            }
        }
        // Bit i of `state` is set while the text read so far ends with the piece's first i + 1
        // characters.
        let words = self.len.div_ceil(64);
        let last = self.len - 1;
        let mut state = [0u64; WORDS];
        for (at, c) in text.char_indices() {
            let mask = masks
                .binary_search_by_key(&c, |(key, _)| *key)
                .map_or(&wild, |found| &masks[found].1);
            let mut carry = 1;
            for (word, mask) in state.iter_mut().zip(mask).take(words) {
                let next = *word >> 63;
                *word = ((*word << 1) | carry) & mask;
                carry = next;
            }
            if (state[last / 64] >> (last % 64)) & 1 != 0 {
                return Some(at + c.len_utf8());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn glob(pattern: &str) -> Glob {
        Glob::new(pattern, false).expect("compiles")
    }

    fn iglob(pattern: &str) -> Glob {
        Glob::new(pattern, true).expect("compiles")
    }

    #[test]
    fn stars_wildcards_and_escapes() {
        assert!(glob("Letter to *").matches("Letter to Herobrine"));
        assert!(glob("Letter to *").matches("Letter to "));
        assert!(!glob("Letter to *").matches("letter to Herobrine"));
        assert!(glob("*").matches(""));
        assert!(glob("**").matches("anything"));
        assert!(glob("").matches(""));
        assert!(!glob("").matches("a"));
        assert!(glob("a?c").matches("abc"));
        assert!(!glob("a?c").matches("ac"));
        assert!(glob("*b*d*").matches("abcde"));
        assert!(!glob("*b*d*").matches("adcbe"));
        assert!(glob("ab*bc").matches("abbc"));
        assert!(
            !glob("ab*bc").matches("abc"),
            "head and tail may not overlap"
        );
        assert!(glob("a\\*b").matches("a*b"));
        assert!(!glob("a\\*b").matches("axb"));
        assert!(glob("a\\?").matches("a?"));
        assert!(!glob("a\\?").matches("ab"));
        assert!(
            glob("a\\").matches("a\\"),
            "a trailing backslash is literal"
        );
        assert!(
            glob("?é?").matches("aéb"),
            "? is one character, not one byte"
        );
    }

    #[test]
    fn ipattern_lowercases_both_sides_like_java() {
        assert!(iglob("Letter to *").matches("letter TO Herobrine"));
        assert!(iglob("LETTER ?O*").matches("Letter to Herobrine"));
        // Java lowercases a whole string: a final capital sigma becomes a final small sigma.
        assert!(iglob("ΟΔΟΣ").matches("οδος"));
        assert!(iglob("ΟΔΟΣ").matches("ΟΔΟΣ"));
        // `İ` lowercases to `i` and a combining dot, on both sides.
        assert!(iglob("İ*").matches("İstanbul"));
        assert!(!iglob("İ*").matches("Istanbul"));
        // Lowercased, not case-folded: the long s is already lowercase, the Kelvin sign is not.
        assert!(!iglob("s").matches("\u{17f}"));
        assert!(iglob("k").matches("\u{212a}"));
    }

    #[test]
    fn a_match_is_charged_before_it_runs() {
        // The scan is charged for the text it reads: for `ipattern:` the lowercased one, where
        // each `İ` takes three bytes. (Lowercasing is charged where the text is read.)
        let text = "\u{130}".repeat(10);
        let lowered = text.to_lowercase();
        assert_eq!(lowered.len(), 30);
        let glob = iglob("*i\u{307}");
        assert!(glob.folds());
        let cost = work::TEXT + glob.setup + 30 * glob.per_byte;
        let mut work = Work::new(cost);
        assert!(glob.is_match(&lowered, &mut work));
        assert_eq!(work.left(), 0);
        assert!(!glob.is_match(&lowered, &mut Work::new(cost - 1)));
        // `pattern:` reads the text as it is.
        let glob = Glob::new("*\u{130}", false).expect("compiles");
        assert!(!glob.folds());
        let cost = work::TEXT + glob.setup + 20 * glob.per_byte;
        assert!(glob.is_match(&text, &mut Work::new(cost)));
        assert!(!glob.is_match(&text, &mut Work::new(cost - 1)));
    }

    #[test]
    fn longer_patterns_are_refused() {
        assert!(Glob::new(&"a".repeat(MAX_PATTERN_CHARS), false).is_ok());
        assert!(Glob::new(&"a".repeat(MAX_PATTERN_CHARS + 1), false).is_err());
    }

    /// Plain backtracking, to check the linear matcher against.
    fn reference(pattern: &[Option<char>], star: &[bool], text: &[char]) -> bool {
        match pattern.split_first() {
            None => text.is_empty(),
            Some(_) if star[0] => {
                (0..=text.len()).any(|skip| reference(&pattern[1..], &star[1..], &text[skip..]))
            }
            Some((want, rest)) => {
                !text.is_empty()
                    && want.is_none_or(|want| want == text[0])
                    && reference(rest, &star[1..], &text[1..])
            }
        }
    }

    /// The pattern as tokens: `None` for `?`, with `star` marking the `*`s.
    fn tokens(pattern: &str) -> (Vec<Option<char>>, Vec<bool>) {
        let (mut out, mut star) = (Vec::new(), Vec::new());
        let mut chars = pattern.chars();
        while let Some(c) = chars.next() {
            match c {
                '*' => {
                    out.push(None);
                    star.push(true);
                }
                '?' => {
                    out.push(None);
                    star.push(false);
                }
                '\\' => {
                    out.push(Some(chars.next().unwrap_or('\\')));
                    star.push(false);
                }
                c => {
                    out.push(Some(c));
                    star.push(false);
                }
            }
        }
        (out, star)
    }

    #[test]
    fn agrees_with_backtracking_on_random_inputs() {
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let alphabet = ['a', 'b', '?', '*', '\\'];
        for _ in 0..100_000 {
            let pattern: String = (0..next(9)).map(|_| alphabet[next(5)]).collect();
            let text: String = (0..next(11)).map(|_| alphabet[next(5)]).collect();
            let (want, star) = tokens(&pattern);
            let chars: Vec<char> = text.chars().collect();
            assert_eq!(
                glob(&pattern).matches(&text),
                reference(&want, &star, &chars),
                "pattern {pattern:?} against {text:?}"
            );
        }
    }

    /// Whether `text` matches, by dynamic programming over the pattern's tokens: for long
    /// patterns, where backtracking would take too long.
    fn reference_long(pattern: &[Option<char>], star: &[bool], text: &[char]) -> bool {
        // `matched[j]`: the tokens so far match the first `j` characters of the text.
        let mut matched = vec![false; text.len() + 1];
        matched[0] = true;
        for (want, star) in pattern.iter().zip(star) {
            let mut next = vec![false; text.len() + 1];
            if *star {
                let mut any = false;
                for (next, matched) in next.iter_mut().zip(&matched) {
                    any |= *matched;
                    *next = any;
                }
            } else {
                for ((next, matched), got) in next[1..].iter_mut().zip(&matched).zip(text) {
                    *next = *matched && want.is_none_or(|want| want == *got);
                }
            }
            matched = next;
        }
        matched[text.len()]
    }

    /// Pieces up to 100 characters long, whose wildcards fall in every machine word of the
    /// scan, against texts made from the pattern (which often match) and changed in one place.
    #[test]
    fn long_pieces_agree_with_the_reference() {
        let mut seed = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        // How many texts did not match, and how many did.
        let mut outcomes = [0; 2];
        for _ in 0..2_000 {
            let mut pattern = String::new();
            for piece in 0..1 + next(4) {
                if piece > 0 {
                    pattern.push('*');
                }
                for _ in 0..next(100) {
                    pattern.push(['a', 'b', '?', 'a', 'b', 'c'][next(6)]);
                }
            }
            let pattern: String = pattern.chars().take(MAX_PATTERN_CHARS).collect();
            let mut text: Vec<char> = Vec::new();
            for c in pattern.chars() {
                match c {
                    '?' => text.push(['a', 'b', 'c'][next(3)]),
                    '*' => text.extend((0..next(8)).map(|_| ['a', 'b', 'c'][next(3)])),
                    c => text.push(c),
                }
            }
            if !text.is_empty() && next(2) == 0 {
                let at = next(text.len());
                text[at] = ['a', 'b', 'c', 'd'][next(4)];
            }
            let (want, star) = tokens(&pattern);
            let line: String = text.iter().collect();
            let matched = glob(&pattern).matches(&line);
            assert_eq!(
                matched,
                reference_long(&want, &star, &text),
                "pattern {pattern:?} against {line:?}"
            );
            outcomes[usize::from(matched)] += 1;
        }
        assert!(outcomes.iter().all(|&count| count > 200), "{outcomes:?}");
    }

    /// The longest pattern against the longest string an item tag can hold, in shapes that made
    /// a backtracking matcher do one step per pattern character per text character.
    #[test]
    fn the_longest_pattern_against_the_longest_text_is_linear() {
        let text = "a".repeat(65_535);
        let cases = [
            format!("*{}b", "a".repeat(254)),
            format!("*{}b*", "a".repeat(253)),
            format!("*{}b*", "a?".repeat(126)),
            format!("{}*b", "?".repeat(254)),
            format!("*{}*b*", "a*".repeat(126)),
        ];
        let started = Instant::now();
        for pattern in &cases {
            assert!(pattern.chars().count() <= MAX_PATTERN_CHARS);
            assert!(!glob(pattern).matches(&text), "{pattern}");
        }
        let seconds = started.elapsed().as_secs_f64();
        eprintln!(
            "{} worst-case patterns: {:.1} ms",
            cases.len(),
            seconds * 1e3
        );
        assert!(seconds < 1.0, "{seconds} s");
    }
}

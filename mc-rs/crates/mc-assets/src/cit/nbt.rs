//! `nbt.<path>=<value>` rules: one test against an item stack's tag.
//!
//! A path is the property key after `nbt.`, split on `.`: compound keys, list indices (`0`), `*`
//! for any list element or compound entry, and `count` for a list's size. The value is a
//! [`ValueTest`], optionally negated by one leading `!`.
//!
//! Strings are compared as written and, failing that, with their `§` formatting codes removed, so
//! a rule matches whether or not the pack wrote the colour codes of a coloured name. `raw:`
//! compares the tag's SNBT form exactly instead.
//!
//! Regexes come from resource packs, which servers can push. Each one may use at most
//! [`REGEX_SIZE_LIMIT`] of heap, and all the regexes of one load share a [`CompileBudget`].

use mc_nbt::{Nbt, NbtCompound};
use regex_automata::meta::Regex;

/// The most heap one compiled regex may use. A single `\w` (Unicode) costs about 18 KiB, so this
/// still fits three of them.
pub(crate) const REGEX_SIZE_LIMIT: usize = 64 * 1024;

/// What the regexes of one load may cost together: each compiled regex's heap and about as much
/// again for the search cache it keeps, and [`REGEX_SIZE_LIMIT`] for each compile that failed
/// on its size (work done for nothing). A typical rule regex costs 4 to 8 KiB of it.
pub(crate) const REGEX_BUDGET: usize = 32 * 1024 * 1024;

/// Charged on top of a regex's own heap: its shared parts and an empty search cache.
const REGEX_OVERHEAD: usize = 2 * 1024;

/// What compiling the `regex:`/`iregex:` tests of one load may still cost.
///
/// One budget is shared by every rule file of a load, so a file rejected after its regexes
/// compiled still counts. Once it is spent, further regex tests are refused, which skips their
/// rules; the loader logs that once.
#[derive(Debug)]
pub(crate) struct CompileBudget {
    left: usize,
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

/// One compiled `nbt.` rule.
#[derive(Debug, Clone)]
pub struct NbtRule {
    path: Vec<String>,
    test: ValueTest,
    negate: bool,
}

/// How a tag's value is tested.
#[derive(Debug, Clone)]
enum ValueTest {
    /// A plain value: strings by text, numbers by value.
    Exact(String),
    /// `pattern:`/`ipattern:`: `*` any run, `?` one character, `\` escapes.
    Wildcard { pattern: Vec<WildToken>, fold: bool },
    /// `regex:`/`iregex:`, anchored to the whole string.
    Regex(Regex),
    /// `range:`: integer values and ranges.
    Range(Vec<(i64, i64)>),
    /// `exists:true`/`exists:false`.
    Exists(bool),
    /// `raw:`: the tag's SNBT form, exactly.
    Raw(String),
}

#[derive(Debug, Clone, PartialEq)]
enum WildToken {
    Char(char),
    One,
    Any,
}

impl NbtRule {
    /// Compile `nbt.<path>=<value>`; `path` is the key without `nbt.`. `None` (with the reason)
    /// for a value that cannot be compiled, such as a regex this engine does not support.
    ///
    /// A regex is charged to a budget of its own; the loader shares one budget across a load.
    pub fn parse(path: &str, value: &str) -> Result<NbtRule, String> {
        NbtRule::compile(path, value, &mut CompileBudget::default())
    }

    /// [`NbtRule::parse`], charging a regex to `budget`.
    pub(crate) fn compile(
        path: &str,
        value: &str,
        budget: &mut CompileBudget,
    ) -> Result<NbtRule, String> {
        let path: Vec<String> = path.split('.').map(str::to_owned).collect();
        if path.iter().any(String::is_empty) {
            return Err(format!("empty step in nbt path {path:?}"));
        }
        let (negate, value) = match value.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, value),
        };
        let test = if let Some(rest) = value.strip_prefix("pattern:") {
            ValueTest::Wildcard {
                pattern: wildcard(rest, false),
                fold: false,
            }
        } else if let Some(rest) = value.strip_prefix("ipattern:") {
            ValueTest::Wildcard {
                pattern: wildcard(rest, true),
                fold: true,
            }
        } else if let Some(rest) = value.strip_prefix("regex:") {
            ValueTest::Regex(compile_regex(rest, false, budget)?)
        } else if let Some(rest) = value.strip_prefix("iregex:") {
            ValueTest::Regex(compile_regex(rest, true, budget)?)
        } else if let Some(rest) = value.strip_prefix("range:") {
            ValueTest::Range(
                super::parse_ranges(rest, i64::from(u16::MAX))
                    .ok_or_else(|| format!("bad range {rest:?}"))?,
            )
        } else if let Some(rest) = value.strip_prefix("exists:") {
            match rest.trim() {
                "true" => ValueTest::Exists(true),
                "false" => ValueTest::Exists(false),
                other => return Err(format!("exists: wants true or false, not {other:?}")),
            }
        } else if let Some(rest) = value.strip_prefix("raw:") {
            ValueTest::Raw(rest.to_owned())
        } else {
            ValueTest::Exact(value.to_owned())
        };
        Ok(NbtRule { path, test, negate })
    }

    /// Whether `root` (the stack's tag, `None` for a stack without one) passes.
    #[must_use]
    pub fn matches(&self, root: Option<&NbtCompound>) -> bool {
        let found = match &self.test {
            ValueTest::Exists(want) => {
                let exists = root
                    .is_some_and(|root| any_at(&self.path, Node::Compound(root), &mut |_| true));
                exists == *want
            }
            _ => root.is_some_and(|root| {
                any_at(&self.path, Node::Compound(root), &mut |tag| {
                    self.test.check(tag)
                })
            }),
        };
        found != self.negate
    }
}

/// A position in the tag tree: the root compound or any tag below it.
#[derive(Clone, Copy)]
enum Node<'a> {
    Compound(&'a NbtCompound),
    Tag(&'a Nbt),
}

/// Whether any tag reached by `path` from `node` passes `test`. `*` branches; a list's `count`
/// step yields its size as an int.
fn any_at(path: &[String], node: Node<'_>, test: &mut dyn FnMut(&Nbt) -> bool) -> bool {
    let Some((step, rest)) = path.split_first() else {
        return match node {
            Node::Tag(tag) => test(tag),
            Node::Compound(_) => false,
        };
    };
    let compound = match node {
        Node::Compound(compound) => Some(compound),
        Node::Tag(tag) => tag.as_compound(),
    };
    if let Some(compound) = compound {
        if step == "*" {
            return compound
                .as_slice()
                .iter()
                .any(|(_, tag)| any_at(rest, Node::Tag(tag), test));
        }
        return compound
            .get(step)
            .is_some_and(|tag| any_at(rest, Node::Tag(tag), test));
    }
    let Node::Tag(tag) = node else {
        return false;
    };
    if let Some(list) = tag.as_list() {
        if step == "*" {
            return list.iter().any(|item| any_at(rest, Node::Tag(item), test));
        }
        if step == "count" && rest.is_empty() {
            return test(&Nbt::Int(i32::try_from(list.len()).unwrap_or(i32::MAX)));
        }
        return step
            .parse::<usize>()
            .ok()
            .and_then(|index| list.get(index))
            .is_some_and(|item| any_at(rest, Node::Tag(item), test));
    }
    if let Some(values) = tag.as_ints() {
        let index = step.parse::<usize>().ok();
        return match (step.as_str(), index) {
            ("count", _) if rest.is_empty() => {
                test(&Nbt::Int(i32::try_from(values.len()).unwrap_or(i32::MAX)))
            }
            ("*", _) if rest.is_empty() => values.iter().any(|v| test(&Nbt::Int(*v))),
            (_, Some(index)) if rest.is_empty() => {
                values.get(index).is_some_and(|v| test(&Nbt::Int(*v)))
            }
            _ => false,
        };
    }
    false
}

impl ValueTest {
    fn check(&self, tag: &Nbt) -> bool {
        match self {
            ValueTest::Exact(want) => match tag {
                Nbt::String(text) => text_either(text, |text| text == want),
                _ => numeric(tag).is_some_and(|value| exact_number(want, value)),
            },
            ValueTest::Wildcard { pattern, fold } => string_or_number(tag, |text| {
                text_either(text, |text| wild_match(pattern, text, *fold))
            }),
            ValueTest::Regex(regex) => {
                string_or_number(tag, |text| text_either(text, |text| regex.is_match(text)))
            }
            ValueTest::Range(ranges) => integer(tag)
                .is_some_and(|value| ranges.iter().any(|(lo, hi)| (*lo..=*hi).contains(&value))),
            ValueTest::Exists(_) => true,
            ValueTest::Raw(want) => snbt(tag) == *want,
        }
    }
}

/// `test` on the text as written, then on it without `§` formatting codes.
fn text_either(text: &str, test: impl Fn(&str) -> bool) -> bool {
    if test(text) {
        return true;
    }
    if text.contains('§') {
        return test(&strip_formatting(text));
    }
    false
}

/// The text without `§x` pairs.
#[must_use]
pub fn strip_formatting(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '§' {
            chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

fn string_or_number(tag: &Nbt, test: impl Fn(&str) -> bool) -> bool {
    match tag {
        Nbt::String(text) => test(text),
        _ => match numeric(tag) {
            Some(Number::Int(value)) => test(&value.to_string()),
            Some(Number::Float(value)) => test(&value.to_string()),
            None => false,
        },
    }
}

#[derive(Debug, Clone, Copy)]
enum Number {
    Int(i64),
    Float(f64),
}

fn numeric(tag: &Nbt) -> Option<Number> {
    Some(match tag {
        Nbt::Byte(v) => Number::Int(i64::from(*v)),
        Nbt::Short(v) => Number::Int(i64::from(*v)),
        Nbt::Int(v) => Number::Int(i64::from(*v)),
        Nbt::Long(v) => Number::Int(*v),
        Nbt::Float(v) => Number::Float(f64::from(*v)),
        Nbt::Double(v) => Number::Float(*v),
        _ => return None,
    })
}

fn integer(tag: &Nbt) -> Option<i64> {
    match numeric(tag)? {
        Number::Int(value) => Some(value),
        Number::Float(_) => None,
    }
}

/// A plain value against a number: decimal or `#RRGGBB` for integers (a type suffix such as
/// `5s` or `1.5f` is accepted and ignored; `true`/`false` are 1 and 0).
fn exact_number(want: &str, value: Number) -> bool {
    let want = want.trim();
    match value {
        Number::Int(value) => {
            if let Some(hex) = want.strip_prefix('#') {
                return i64::from_str_radix(hex, 16).is_ok_and(|w| w == value);
            }
            let want = match want {
                "true" => "1",
                "false" => "0",
                other => other.trim_end_matches(['b', 'B', 's', 'S', 'l', 'L']),
            };
            want.parse::<i64>().is_ok_and(|w| w == value)
        }
        Number::Float(value) => want
            .trim_end_matches(['f', 'F', 'd', 'D'])
            .parse::<f64>()
            .is_ok_and(|w| (w - value).abs() <= f64::EPSILON * w.abs().max(1.0)),
    }
}

/// The tag's compact SNBT form: no spaces, type suffixes on numbers, quoted strings.
fn snbt(tag: &Nbt) -> String {
    fn quote(text: &str) -> String {
        let mut out = String::with_capacity(text.len() + 2);
        out.push('"');
        for c in text.chars() {
            if c == '"' || c == '\\' {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
        out
    }
    match tag {
        Nbt::End => String::new(),
        Nbt::Byte(v) => format!("{v}b"),
        Nbt::Short(v) => format!("{v}s"),
        Nbt::Int(v) => v.to_string(),
        Nbt::Long(v) => format!("{v}L"),
        Nbt::Float(v) => format!("{v}f"),
        Nbt::Double(v) => format!("{v}d"),
        Nbt::ByteArray(bytes) => {
            let items: Vec<String> = bytes.iter().map(|b| format!("{}b", *b as i8)).collect();
            format!("[B;{}]", items.join(","))
        }
        Nbt::IntArray(ints) => {
            let items: Vec<String> = ints.iter().map(i32::to_string).collect();
            format!("[I;{}]", items.join(","))
        }
        Nbt::String(text) => quote(text),
        Nbt::List(_) => {
            let items: Vec<String> = tag.as_list().unwrap_or(&[]).iter().map(snbt).collect();
            format!("[{}]", items.join(","))
        }
        Nbt::Compound(compound) => {
            let items: Vec<String> = compound
                .as_slice()
                .iter()
                .map(|(key, value)| format!("{key}:{}", snbt(value)))
                .collect();
            format!("{{{}}}", items.join(","))
        }
    }
}

fn wildcard(pattern: &str, fold: bool) -> Vec<WildToken> {
    let mut out = Vec::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => WildToken::Char(chars.next().unwrap_or('\\')),
            '*' => WildToken::Any,
            '?' => WildToken::One,
            c => WildToken::Char(c),
        });
    }
    if fold {
        for token in &mut out {
            if let WildToken::Char(c) = token {
                *c = c.to_lowercase().next().unwrap_or(*c);
            }
        }
    }
    out
}

/// Glob match with backtracking over the last `*` only: linear in practice, never exponential.
fn wild_match(pattern: &[WildToken], text: &str, fold: bool) -> bool {
    let text: Vec<char> = if fold {
        text.chars().flat_map(char::to_lowercase).collect()
    } else {
        text.chars().collect()
    };
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(WildToken::Any) => {
                star = Some((p, t));
                p += 1;
            }
            Some(WildToken::One) => {
                p += 1;
                t += 1;
            }
            Some(WildToken::Char(c)) if *c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    p = sp + 1;
                    t = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|token| *token == WildToken::Any)
}

/// Compile a `regex:` (or, with `fold`, `iregex:`) value, anchored to the whole string, and
/// charge it to `budget`. Only the `regex` crate's linear-time NFA engine searches: the DFAs and
/// the backtracker are off whatever crate features other dependencies turn on, so a regex costs
/// what [`Regex::memory_usage`] reports plus a search cache no bigger than that.
fn compile_regex(source: &str, fold: bool, budget: &mut CompileBudget) -> Result<Regex, String> {
    if budget.left < REGEX_SIZE_LIMIT {
        budget.refused += 1;
        return Err("the pack's regex budget is spent".into());
    }
    let built = Regex::builder()
        .syntax(regex_automata::util::syntax::Config::new().case_insensitive(fold))
        .configure(
            Regex::config()
                .nfa_size_limit(Some(REGEX_SIZE_LIMIT))
                .hybrid(false)
                .dfa(false)
                .onepass(false)
                .backtrack(false),
        )
        .build(&format!("^(?:{source})$"));
    match built {
        Ok(regex) => {
            // Its heap, and about as much again for the cache a search keeps.
            budget.charge(2 * regex.memory_usage() + REGEX_OVERHEAD);
            Ok(regex)
        }
        Err(error) => {
            // A compile that hit the size limit did that much work for nothing; a syntax error
            // stops early.
            budget.charge(if error.size_limit().is_some() {
                REGEX_SIZE_LIMIT
            } else {
                source.len() + REGEX_OVERHEAD
            });
            Err(format!("regex {source:?} not supported: {error}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(entries: Vec<(&str, Nbt)>) -> NbtCompound {
        let mut compound = NbtCompound::new();
        for (key, value) in entries {
            compound.insert(key, value);
        }
        compound
    }

    fn named(name: &str) -> NbtCompound {
        tag(vec![(
            "display",
            Nbt::Compound(tag(vec![
                ("Name", Nbt::String(name.into())),
                (
                    "Lore",
                    Nbt::list(vec![
                        Nbt::String("first".into()),
                        Nbt::String("§7second line".into()),
                    ]),
                ),
            ])),
        )])
    }

    fn rule(path: &str, value: &str) -> NbtRule {
        NbtRule::parse(path, value).expect("compiles")
    }

    #[test]
    fn names_match_with_or_without_their_colour_codes() {
        let stack = named("§4§oMy Sword");
        assert!(rule("display.Name", "§4§oMy Sword").matches(Some(&stack)));
        assert!(rule("display.Name", "My Sword").matches(Some(&stack)));
        assert!(!rule("display.Name", "My Axe").matches(Some(&stack)));
        assert!(rule("display.Name", "!My Axe").matches(Some(&stack)));
        assert!(!rule("display.Name", "My Sword").matches(None));
    }

    #[test]
    fn wildcards_regexes_and_raw() {
        let stack = named("Excalibur II");
        assert!(rule("display.Name", "pattern:Excal*").matches(Some(&stack)));
        assert!(rule("display.Name", "pattern:Excalibur I?").matches(Some(&stack)));
        assert!(!rule("display.Name", "pattern:excal*").matches(Some(&stack)));
        assert!(rule("display.Name", "ipattern:excal*").matches(Some(&stack)));
        assert!(rule("display.Name", "regex:Excalibur I+").matches(Some(&stack)));
        assert!(
            !rule("display.Name", "regex:Excal").matches(Some(&stack)),
            "anchored"
        );
        assert!(rule("display.Name", "iregex:excalibur i+").matches(Some(&stack)));
        assert!(rule("display.Name", "raw:\"Excalibur II\"").matches(Some(&stack)));
        assert!(rule("display.Name", "pattern:a\\*b").matches(Some(&named("a*b"))));
        assert!(!rule("display.Name", "pattern:a\\*b").matches(Some(&named("axb"))));
        assert!(NbtRule::parse("display.Name", "regex:(?<=a)b").is_err());
    }

    #[test]
    fn lists_counts_indices_and_existence() {
        let stack = named("x");
        assert!(rule("display.Lore.*", "second line").matches(Some(&stack)));
        assert!(rule("display.Lore.0", "first").matches(Some(&stack)));
        assert!(!rule("display.Lore.0", "second line").matches(Some(&stack)));
        assert!(rule("display.Lore.count", "2").matches(Some(&stack)));
        assert!(rule("display.Lore", "exists:true").matches(Some(&stack)));
        assert!(rule("display.Color", "exists:false").matches(Some(&stack)));
        assert!(rule("display.Color", "exists:false").matches(None));
    }

    #[test]
    fn numbers_ranges_and_colours() {
        let stack = tag(vec![
            ("Unbreakable", Nbt::Byte(1)),
            ("RepairCost", Nbt::Int(7)),
            (
                "display",
                Nbt::Compound(tag(vec![("color", Nbt::Int(0xff99cc))])),
            ),
            (
                "ench",
                Nbt::list(vec![Nbt::Compound(tag(vec![
                    ("id", Nbt::Short(16)),
                    ("lvl", Nbt::Short(5)),
                ]))]),
            ),
        ]);
        assert!(rule("Unbreakable", "1").matches(Some(&stack)));
        assert!(rule("Unbreakable", "true").matches(Some(&stack)));
        assert!(rule("Unbreakable", "1b").matches(Some(&stack)));
        assert!(rule("RepairCost", "range:1 5-9").matches(Some(&stack)));
        assert!(!rule("RepairCost", "range:1-5").matches(Some(&stack)));
        assert!(rule("display.color", "#ff99cc").matches(Some(&stack)));
        assert!(rule("ench.*.id", "16").matches(Some(&stack)));
        assert!(rule("ench.0.lvl", "range:4-").matches(Some(&stack)));
        assert!(rule("RepairCost", "pattern:?").matches(Some(&stack)));
    }

    #[test]
    fn wildcard_matching_never_backtracks_badly() {
        let pattern = wildcard(&"*a".repeat(30), false);
        let text = "a".repeat(29);
        assert!(!wild_match(&pattern, &text, false));
    }
}

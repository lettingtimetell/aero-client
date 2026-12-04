//! `nbt.<path>=<value>` rules: one test against an item stack's tag.
//!
//! A path is the property key after `nbt.`, split on `.`: compound keys, list indices (`0`), `*`
//! for any list element or compound entry, and `count` for a list's size. The value is a
//! [`ValueTest`], optionally negated by one leading `!`.
//!
//! Strings are compared as written, `§` formatting codes included. `raw:`, alone or in front of
//! another prefix (`raw:pattern:`), tests the tag's text form instead: vanilla's
//! `NBTBase.toString()`, so a whole compound or list can be matched at once.
//!
//! Regexes come from resource packs, which servers can push. Each one may use at most
//! [`REGEX_SIZE_LIMIT`] of heap, and all the regexes of one load share a [`CompileBudget`].

use mc_nbt::{Nbt, NbtCompound};
use regex_automata::meta::Regex;

use super::glob::Glob;

/// The most heap one compiled regex may use. A single `\w` (Unicode) costs about 18 KiB, so this
/// still fits three of them.
pub(crate) const REGEX_SIZE_LIMIT: usize = 64 * 1024;

/// What the regexes of one load may cost together: each compiled regex's heap and about as much
/// again for the search cache it keeps, and [`REGEX_SIZE_LIMIT`] for each compile that failed
/// on its size (work done for nothing). A typical rule regex costs 4 to 8 KiB of it.
pub(crate) const REGEX_BUDGET: usize = 32 * 1024 * 1024;

/// Charged on top of a regex's own heap: its shared parts and an empty search cache.
const REGEX_OVERHEAD: usize = 2 * 1024;

/// How many levels of nesting a `raw:` test prints. Printing recurses once per level, so a tag
/// nested deeper (vanilla reads up to 512) matches no `raw:` test rather than using up the stack.
const MAX_RAW_DEPTH: usize = 64;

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
    /// `raw:`: the text tests see the tag's text form rather than its value.
    raw: bool,
    negate: bool,
}

/// How a tag's value is tested.
#[derive(Debug, Clone)]
enum ValueTest {
    /// A plain value: strings by text, numbers by value.
    Exact(String),
    /// `pattern:`/`ipattern:`: `*` any run, `?` one character, `\` escapes.
    Wildcard(Glob),
    /// `regex:`/`iregex:`, anchored to the whole string.
    Regex(Regex),
    /// `range:`: integer values and ranges.
    Range(Vec<(i64, i64)>),
    /// `exists:true`/`exists:false`.
    Exists(bool),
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
        let (raw, value) = match value.strip_prefix("raw:") {
            Some(rest) => (true, rest),
            None => (false, value),
        };
        let test = if let Some(rest) = value.strip_prefix("pattern:") {
            ValueTest::Wildcard(Glob::new(rest, false)?)
        } else if let Some(rest) = value.strip_prefix("ipattern:") {
            ValueTest::Wildcard(Glob::new(rest, true)?)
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
        } else {
            ValueTest::Exact(value.to_owned())
        };
        Ok(NbtRule {
            path,
            test,
            raw,
            negate,
        })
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
                    self.test.check(tag, self.raw)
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
    /// Whether `tag` passes. With `raw`, the text tests (plain, wildcard, regex) see the tag's
    /// text form; `range:` and `exists:` test the value either way.
    fn check(&self, tag: &Nbt, raw: bool) -> bool {
        match self {
            ValueTest::Exact(want) if raw => raw_text(tag).is_some_and(|text| text == *want),
            ValueTest::Exact(want) => match tag {
                Nbt::String(text) => text == want,
                _ => numeric(tag).is_some_and(|value| exact_number(want, value)),
            },
            ValueTest::Wildcard(glob) => text_of(tag, raw, |text| glob.matches(text)),
            ValueTest::Regex(regex) => text_of(tag, raw, |text| regex.is_match(text)),
            ValueTest::Range(ranges) => integer(tag)
                .is_some_and(|value| ranges.iter().any(|(lo, hi)| (*lo..=*hi).contains(&value))),
            ValueTest::Exists(_) => true,
        }
    }
}

/// `test` on the text a wildcard or regex sees: with `raw`, the tag's text form; otherwise a
/// string as written, or a number as Java prints it (no type suffix).
fn text_of(tag: &Nbt, raw: bool, test: impl Fn(&str) -> bool) -> bool {
    if raw {
        return raw_text(tag).is_some_and(|text| test(&text));
    }
    match tag {
        Nbt::String(text) => test(text),
        // The text form is Java's `Float.toString`/`Double.toString` and a type letter.
        Nbt::Float(_) | Nbt::Double(_) => {
            let text = tag.to_string();
            test(&text[..text.len() - 1])
        }
        _ => integer(tag).is_some_and(|value| test(&value.to_string())),
    }
}

/// The tag's text form, as vanilla's `NBTBase.toString()` prints it; `None` for a tag nested
/// more than [`MAX_RAW_DEPTH`] levels deep.
fn raw_text(tag: &Nbt) -> Option<String> {
    (!nested_deeper_than(tag, MAX_RAW_DEPTH)).then(|| tag.to_string())
}

/// Whether `tag` nests more than `limit` levels deep (a tag that holds no others is one
/// level), found without recursion.
fn nested_deeper_than(tag: &Nbt, limit: usize) -> bool {
    let mut pending = vec![(tag, 1)];
    while let Some((tag, depth)) = pending.pop() {
        if depth > limit {
            return true;
        }
        if let Some(items) = tag.as_list() {
            pending.extend(items.iter().map(|item| (item, depth + 1)));
        } else if let Some(compound) = tag.as_compound() {
            pending.extend(
                compound
                    .as_slice()
                    .iter()
                    .map(|(_, value)| (value, depth + 1)),
            );
        }
    }
    false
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
    fn names_match_as_written_colour_codes_included() {
        let stack = named("§4§oMy Sword");
        let matches = |value: &str| rule("display.Name", value).matches(Some(&stack));
        assert!(matches("§4§oMy Sword"));
        assert!(!matches("My Sword"));
        assert!(matches("!My Sword"), "a negated plain name stays true");
        assert!(!matches("My Axe"));
        assert!(matches("!My Axe"));
        assert!(!matches("pattern:My*"));
        assert!(matches("pattern:*My Sword"));
        assert!(!matches("regex:My Sword"));
        assert!(matches("regex:§4§o.*"));
        assert!(!rule("display.Name", "My Sword").matches(None));
    }

    #[test]
    fn raw_tests_the_text_form_with_any_prefix() {
        let stack = named("Chopper");
        let matches = |path: &str, value: &str| rule(path, value).matches(Some(&stack));
        assert!(matches("display.Name", "raw:\"Chopper\""));
        assert!(!matches("display.Name", "raw:Chopper"));
        assert!(matches("display.Name", "raw:pattern:*Chop*"));
        assert!(
            !matches("display.Name", "raw:pattern:Chop*"),
            "the text is quoted"
        );
        assert!(matches("display.Name", "raw:ipattern:\"chop*"));
        assert!(matches("display.Name", "raw:regex:\"Chop+er\""));
        assert!(matches("display.Name", "raw:iregex:\"CHOPPER\""));
        assert!(matches("display.Name", "!raw:pattern:*Axe*"));
        assert!(!matches("display.Name", "!raw:pattern:*Chop*"));
        // A whole branch, as vanilla prints it: list entries carry their index.
        assert!(matches(
            "display",
            "raw:{Name:\"Chopper\",Lore:[0:\"first\",1:\"§7second line\"]}"
        ));
        assert!(matches("display.Lore", "raw:pattern:*1:\"§7second*"));

        let numbers = tag(vec![
            ("Unbreakable", Nbt::Byte(1)),
            ("RepairCost", Nbt::Int(7)),
            ("Speed", Nbt::Float(0.1)),
            ("Ids", Nbt::IntArray(vec![1, 2])),
        ]);
        let matches = |path: &str, value: &str| rule(path, value).matches(Some(&numbers));
        assert!(matches("Unbreakable", "raw:1b"));
        assert!(!matches("Unbreakable", "raw:1"));
        assert!(matches("Speed", "raw:0.1f"));
        assert!(matches("Ids", "raw:[1,2,]"));
        // `range:` and `exists:` test the value either way.
        assert!(matches("RepairCost", "raw:range:5-9"));
        assert!(matches("RepairCost", "raw:exists:true"));
        // Without `raw:`, a wildcard or regex sees a number as Java prints it.
        assert!(matches("Speed", "pattern:0.1"));
        assert!(matches("Speed", r"regex:0\.1"));
        assert!(matches("Unbreakable", "pattern:1"));
    }

    #[test]
    fn raw_tests_stop_at_a_bounded_depth() {
        fn nested(depth: usize) -> Nbt {
            let mut tag = Nbt::String("x".into());
            for _ in 1..depth {
                tag = Nbt::list(vec![tag]);
            }
            tag
        }
        let deep = tag(vec![
            ("limit", nested(MAX_RAW_DEPTH)),
            ("over", nested(MAX_RAW_DEPTH + 1)),
            ("vanilla_limit", nested(512)),
        ]);
        let found = |path: &str| rule(path, "raw:pattern:*\"x\"*").matches(Some(&deep));
        // Printed on a small stack: the depth bound is what keeps it from overflowing.
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(256 * 1024)
                .spawn_scoped(scope, || {
                    assert!(found("limit"));
                    assert!(!found("over"));
                    assert!(!found("vanilla_limit"));
                    assert!(found("*"), "a shallow enough branch still matches");
                })
                .unwrap()
                .join()
                .unwrap();
        });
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
        assert!(rule("display.Lore.*", "§7second line").matches(Some(&stack)));
        assert!(!rule("display.Lore.*", "second line").matches(Some(&stack)));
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
        let pattern = format!("pattern:{}", "*a".repeat(30));
        assert!(!rule("display.Name", &pattern).matches(Some(&named(&"a".repeat(29)))));
        let too_long = format!(
            "pattern:{}",
            "a".repeat(super::super::glob::MAX_PATTERN_CHARS + 1)
        );
        assert!(NbtRule::parse("display.Name", &too_long).is_err());
    }
}

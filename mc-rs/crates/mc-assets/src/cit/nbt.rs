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
//! Regexes ([`Regex`]) come from resource packs, which servers can push, and are compiled within
//! a [`CompileBudget`] per load.
//!
//! Each step along a test's path and each text test is charged to the lookup's [`Work`]. A test
//! cut short by it fails, negated or not. `ipattern:` and `iregex:` read each of the stack's
//! strings lowercased once per lookup, however many tests read it.

use std::ops::Deref;
use std::rc::Rc;

use mc_nbt::{Nbt, NbtCompound};

use super::glob::Glob;
use super::held;
use super::regex::{CompileBudget, Regex};
use super::work::{self, Work};

/// How many levels of nesting a `raw:` test prints. Printing recurses once per level, so a tag
/// nested deeper (vanilla reads up to 512) matches no `raw:` test rather than using up the stack.
const MAX_RAW_DEPTH: usize = 64;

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
            ValueTest::Regex(Regex::compile(rest, false, budget)?)
        } else if let Some(rest) = value.strip_prefix("iregex:") {
            ValueTest::Regex(Regex::compile(rest, true, budget)?)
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

    /// Whether `root` (the stack's tag, `None` for a stack without one) passes, within a whole
    /// lookup's work.
    #[must_use]
    pub fn matches(&self, root: Option<&NbtCompound>) -> bool {
        self.matches_within(root, &mut Work::lookup())
    }

    /// What this test keeps besides its own size, for its rule's memory estimate: its path and
    /// its value. A regex is charged to the regex budget instead, as it compiles.
    pub(crate) fn held(&self) -> usize {
        let value = match &self.test {
            ValueTest::Exact(text) => held::string(text),
            ValueTest::Wildcard(glob) => glob.held(),
            ValueTest::Range(ranges) => held::list(ranges),
            ValueTest::Regex(_) | ValueTest::Exists(_) => 0,
        };
        held::list(&self.path) + self.path.iter().map(held::string).sum::<usize>() + value
    }

    /// [`NbtRule::matches`], charging `work`. A test cut short by it fails, negated or not.
    pub(crate) fn matches_within<'s>(
        &self,
        root: Option<&'s NbtCompound>,
        work: &mut Work<'s>,
    ) -> bool {
        let found = match &self.test {
            ValueTest::Exists(want) => {
                let exists = root.is_some_and(|root| {
                    any_at(&self.path, Node::Compound(root), work, &mut |_, _| true)
                });
                exists == *want
            }
            _ => root.is_some_and(|root| {
                any_at(
                    &self.path,
                    Node::Compound(root),
                    work,
                    &mut |found, work| self.test.check(found, self.raw, work),
                )
            }),
        };
        !work.over() && found != self.negate
    }
}

/// A position in the tag tree: the root compound or any tag below it.
#[derive(Clone, Copy)]
enum Node<'a> {
    Compound(&'a NbtCompound),
    Tag(&'a Nbt),
}

/// What a test's path reaches: one of the stack's tags, or a number read from one (a list's
/// size, an element of an int array).
#[derive(Clone, Copy)]
enum Found<'s> {
    Tag(&'s Nbt),
    Int(i32),
}

/// Whether any tag reached by `path` from `node` passes `test`. `*` branches; a list's `count`
/// step yields its size as an int. Each tag reached and each key or index read is charged to
/// `work`.
fn any_at<'s>(
    path: &[String],
    node: Node<'s>,
    work: &mut Work<'s>,
    test: &mut dyn FnMut(Found<'s>, &mut Work<'s>) -> bool,
) -> bool {
    if !work.charge(work::STEP) {
        return false;
    }
    let Some((step, rest)) = path.split_first() else {
        return match node {
            Node::Tag(tag) => test(Found::Tag(tag), work),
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
                .any(|(_, tag)| any_at(rest, Node::Tag(tag), work, test));
        }
        return work.charge(work::KEY + step.len() as u64 * work::KEY_BYTE)
            && compound
                .get(step)
                .is_some_and(|tag| any_at(rest, Node::Tag(tag), work, test));
    }
    let Node::Tag(tag) = node else {
        return false;
    };
    if let Some(list) = tag.as_list() {
        if step == "*" {
            return list
                .iter()
                .any(|item| any_at(rest, Node::Tag(item), work, test));
        }
        if step == "count" && rest.is_empty() {
            return test(
                Found::Int(i32::try_from(list.len()).unwrap_or(i32::MAX)),
                work,
            );
        }
        return work.charge(step.len() as u64 * work::KEY_BYTE)
            && step
                .parse::<usize>()
                .ok()
                .and_then(|index| list.get(index))
                .is_some_and(|item| any_at(rest, Node::Tag(item), work, test));
    }
    if let Some(values) = tag.as_ints() {
        if !work.charge(step.len() as u64 * work::KEY_BYTE) {
            return false;
        }
        let index = step.parse::<usize>().ok();
        let mut one = |value: i32, work: &mut Work<'s>| {
            work.charge(work::STEP) && test(Found::Int(value), work)
        };
        return match (step.as_str(), index) {
            ("count", _) if rest.is_empty() => {
                one(i32::try_from(values.len()).unwrap_or(i32::MAX), work)
            }
            ("*", _) if rest.is_empty() => values.iter().any(|v| one(*v, work)),
            (_, Some(index)) if rest.is_empty() => values.get(index).is_some_and(|v| one(*v, work)),
            _ => false,
        };
    }
    false
}

impl ValueTest {
    /// Whether `found` passes. With `raw`, the text tests (plain, wildcard, regex) see the tag's
    /// text form; `range:` and `exists:` test the value either way. The text tests charge
    /// `work` for what they read.
    fn check<'s>(&self, found: Found<'s>, raw: bool, work: &mut Work<'s>) -> bool {
        let number;
        let tag = match found {
            Found::Tag(tag) => tag,
            Found::Int(value) => {
                number = Nbt::Int(value);
                &number
            }
        };
        match self {
            ValueTest::Exact(want) if raw => raw_text(tag, work).is_some_and(|text| text == *want),
            ValueTest::Exact(want) => match tag {
                Nbt::String(text) => {
                    // Only strings of the same length are compared byte by byte.
                    (text.len() != want.len()
                        || work.charge(work::TEXT + want.len() as u64 / 8 * work::COMPARE_BYTE))
                        && text == want
                }
                _ => numeric(tag).is_some_and(|value| {
                    work.charge(want.len() as u64 * work::COMPARE_BYTE) && exact_number(want, value)
                }),
            },
            ValueTest::Wildcard(glob) => text_of(found, raw, glob.folds(), work)
                .is_some_and(|text| glob.is_match(&text, work)),
            ValueTest::Regex(regex) => text_of(found, raw, regex.lowers(), work)
                .is_some_and(|text| regex.is_match(&text, work)),
            ValueTest::Range(ranges) => integer(tag).is_some_and(|value| {
                work.charge(ranges.len() as u64 * work::RANGE)
                    && ranges.iter().any(|(lo, hi)| (*lo..=*hi).contains(&value))
            }),
            ValueTest::Exists(_) => true,
        }
    }
}

/// A text a wildcard or regex reads.
enum Text<'s> {
    /// One of the stack's strings, as written.
    Stack(&'s str),
    /// One of the stack's strings, lowercased once for the whole lookup.
    Lowered(Rc<str>),
    /// Printed for this test: a number, or a tag's text form.
    Printed(String),
}

impl Deref for Text<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        match self {
            Text::Stack(text) => text,
            Text::Lowered(text) => text,
            Text::Printed(text) => text,
        }
    }
}

/// The text a wildcard or regex sees, lowercased with `lower` (for `ipattern:` and `iregex:`):
/// with `raw`, the tag's text form; otherwise a string as written, or a number as Java prints it
/// (no type suffix). A string of the stack's is lowercased once per lookup ([`Work::lowered`]); a
/// printed text is printed and lowercased for each test. `None` when the work does not fit.
fn text_of<'s>(found: Found<'s>, raw: bool, lower: bool, work: &mut Work<'s>) -> Option<Text<'s>> {
    let printed = match found {
        Found::Tag(Nbt::String(text)) if !raw => {
            return if lower {
                work.lowered(text).map(Text::Lowered)
            } else {
                Some(Text::Stack(text))
            };
        }
        Found::Tag(tag) => printed(tag, raw, work)?,
        Found::Int(value) => printed(&Nbt::Int(value), raw, work)?,
    };
    if !lower {
        return Some(Text::Printed(printed));
    }
    work.charge(work::lowercase(&printed))
        .then(|| Text::Printed(printed.to_lowercase()))
}

/// A tag's text printed: with `raw`, its text form; otherwise a number as Java prints it. `None`
/// for any other tag, or when the work does not fit.
fn printed(tag: &Nbt, raw: bool, work: &mut Work<'_>) -> Option<String> {
    if raw {
        return raw_text(tag, work);
    }
    match tag {
        // The text form is Java's `Float.toString`/`Double.toString` and a type letter.
        Nbt::Float(_) | Nbt::Double(_) => work.charge(work::FLOAT).then(|| {
            let mut text = tag.to_string();
            text.pop();
            text
        }),
        _ => integer(tag).map(|value| value.to_string()),
    }
}

/// The tag's text form, as vanilla's `NBTBase.toString()` prints it, charged to `work` before it
/// is printed; `None` for a tag nested more than [`MAX_RAW_DEPTH`] levels deep (found without
/// recursion) or one that costs more than is left.
fn raw_text(tag: &Nbt, work: &mut Work) -> Option<String> {
    /// The tags still to visit in one list or compound.
    enum Below<'a> {
        List(std::slice::Iter<'a, Nbt>),
        Compound(std::slice::Iter<'a, (String, Nbt)>),
    }
    /// Charges printing `tag`, stored under a key of `key` bytes, without what it holds.
    fn charge(tag: &Nbt, key: usize, work: &mut Work) -> bool {
        // Every printed byte but the punctuation and short numbers: strings, keys and the
        // elements of an int array (up to 11 characters each).
        let (unit, bytes) = match tag {
            Nbt::String(text) => (work::RAW_TAG, text.len()),
            Nbt::IntArray(values) => (work::RAW_TAG, values.len() * 12),
            Nbt::Float(_) | Nbt::Double(_) => (work::FLOAT, 0),
            _ => (work::RAW_TAG, 0),
        };
        work.charge(unit + (key + bytes) as u64 * work::RAW_BYTE)
    }
    fn below(tag: &Nbt) -> Option<Below<'_>> {
        if let Some(items) = tag.as_list() {
            return Some(Below::List(items.iter()));
        }
        tag.as_compound()
            .map(|compound| Below::Compound(compound.as_slice().iter()))
    }

    if !charge(tag, 0, work) {
        return None;
    }
    // One entry per open list or compound, outermost first: never more than the depth limit.
    let mut open: Vec<Below<'_>> = below(tag).into_iter().collect();
    while let Some(last) = open.last_mut() {
        let next = match last {
            Below::List(items) => items.next().map(|item| (item, 0)),
            Below::Compound(entries) => entries.next().map(|(key, value)| (value, key.len())),
        };
        let Some((item, key)) = next else {
            open.pop();
            continue;
        };
        // `item` is one level below the last open list or compound.
        if open.len() + 1 > MAX_RAW_DEPTH || !charge(item, key, work) {
            return None;
        }
        open.extend(below(item));
    }
    Some(tag.to_string())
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
    fn a_test_cut_short_by_its_lookup_fails_negated_or_not() {
        let stack = named("My Sword");
        for value in ["regex:My.*", "!regex:Axe.*", "pattern:My*", "!exists:false"] {
            let rule = rule("display.Name", value);
            assert!(rule.matches(Some(&stack)), "{value}");
            // Room for the first step of the path, not for the key lookup after it.
            let mut work = Work::new(work::STEP + 1);
            assert!(!rule.matches_within(Some(&stack), &mut work), "{value}");
            assert!(work.over());
        }
        // A test like a real pack's uses a small part of a lookup.
        let mut work = Work::lookup();
        let lore = rule("display.Lore.*", "regex:.*second.*");
        assert!(lore.matches_within(Some(&stack), &mut work));
        assert!(work::LOOKUP - work.left() < work::LOOKUP / 1000);
    }

    #[test]
    fn a_lookup_lowercases_each_string_of_the_stack_once() {
        let name = "\u{a7}6\u{a7}lHEROIC \u{130}STANBUL SWORD";
        let stack = named(name);
        let first = rule("display.Name", "iregex:.*sword");
        let second = rule("display.Name", "ipattern:*i\u{307}stanbul*");
        // Within one lookup, the second test reads the name as the first lowercased it.
        let mut work = Work::lookup();
        assert!(first.matches_within(Some(&stack), &mut work));
        let after_first = work.left();
        assert!(second.matches_within(Some(&stack), &mut work));
        let second_cost = after_first - work.left();
        // In a lookup of its own, the second pays for lowercasing the name too.
        let mut alone = Work::lookup();
        assert!(second.matches_within(Some(&stack), &mut alone));
        assert_eq!(
            work::LOOKUP - alone.left(),
            second_cost + work::lowercase(name)
        );
        // A number is printed for each test, and lowercased with it.
        let numbers = tag(vec![("Speed", Nbt::Float(1e10))]);
        let speed = rule("Speed", "ipattern:1.0e10");
        assert!(speed.matches(Some(&numbers)));
        assert!(!rule("Speed", "pattern:1.0e10").matches(Some(&numbers)));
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

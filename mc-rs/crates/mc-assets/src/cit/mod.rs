//! Custom item textures: the resource pack's `optifine/cit/**.properties` and
//! `mcpatcher/cit/**.properties` rules, which give an item stack its own texture, model or
//! armor texture by item, damage, stack size, enchantments and NBT.
//!
//! The behaviour is the documented format's, written from its public documentation and checked
//! against real packs; no third-party code is used. 1.8.9 has no off hand and no elytra, so
//! `hand=off` never matches and `type=elytra` rules are skipped. Enchantment glints stay
//! vanilla's: `type=enchantment` rules and `cit.properties` are skipped too.
//!
//! # Pipeline
//! 1. [`CitRules::load`] lists each pack's rule files (highest-priority pack first, then path
//!    order), parses them and compiles every test once: item ids, ranges, regexes.
//! 2. The bake stitches [`CitRules::atlas_textures`] into the atlas and bakes each item rule's
//!    replacement models (`model::cit`).
//! 3. At draw time, [`CitRules::item_rule`] and [`CitRules::armor_rule`] pick the rules for
//!    one stack. Rules are indexed by item id, so a stack
//!    whose item has no rule costs one slice lookup, and no rule allocates.

mod glob;
mod held;
mod nbt;
mod regex;
mod work;

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use mc_data::ItemId;
use mc_nbt::{Nbt, NbtCompound};

use crate::{AssetError, ResourceLocation, ResourceManager};

pub use nbt::NbtRule;
use regex::CompileBudget;
use work::Work;

/// Where rule files are looked for, under `assets/minecraft/`.
pub const RULE_DIRS: [&str; 2] = ["mcpatcher/cit/", "optifine/cit/"];

/// A pack cannot make the bake allocate without bound.
const MAX_RULES: usize = 4096;

/// The largest rule file read, in bytes. Real ones are a few KiB at most; a larger file is
/// skipped unread past this, so parsing one rule handles a bounded amount of text.
const MAX_RULE_FILE: u64 = 64 * 1024;

/// The most rule files one load reads, and the most bytes it reads from them. Every file read
/// counts, kept or rejected, with what was read of it: one byte past [`MAX_RULE_FILE`] for a
/// file too large. A pack's files past either are skipped unread. Real packs have up to a few
/// thousand files of one to a few KiB.
const MAX_FILES_READ: usize = 16_384;
const MAX_BYTES_READ: u64 = 64 * 1024 * 1024;

/// What the rules of one load may keep together, as [`CitRule::held`] estimates it: their lists,
/// paths, names and locations. Real rules keep one to a few KiB each. Their regexes are charged
/// to a budget of their own.
const RULE_MEMORY: usize = 64 * 1024 * 1024;

/// What a rule's entry in the item index keeps, per item: the entry, and room for the index's
/// lists to grow.
const INDEX_ENTRY: usize = 2 * std::mem::size_of::<u32>();

/// The most `nbt.*` tests one rule may have. Real rules have one to a few; a file with more is
/// skipped before any of them is compiled.
const MAX_NBT_TESTS: usize = 32;

/// The stack a rule is tested against.
#[derive(Debug, Clone, Copy)]
pub struct CitStack<'a> {
    /// The item.
    pub item: ItemId,
    /// Damage / metadata.
    pub damage: i16,
    /// Stack size.
    pub count: i32,
    /// The stack's tag.
    pub nbt: Option<&'a NbtCompound>,
}

/// What a rule replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CitKind {
    /// The item's own texture or model.
    Item,
    /// The armor texture drawn on whoever wears it.
    Armor,
}

/// One compiled rule file.
#[derive(Debug, Clone)]
pub struct CitRule {
    /// What it replaces.
    pub kind: CitKind,
    /// Its file, e.g. `mcpatcher/cit/egg/egg_2.properties`: the tie-break and the log name.
    pub file: String,
    /// Its pack, 0 = highest priority.
    pub pack: usize,
    /// `weight`: the highest matching weight wins.
    pub weight: i32,
    /// The items it applies to; never empty.
    pub items: Vec<ItemId>,
    damage: Option<DamageTest>,
    damage_mask: i32,
    /// The potion shortcuts' test that the stack is not a water bottle (damage 0).
    nonzero_damage: bool,
    stack_size: Option<Vec<(i64, i64)>>,
    /// `enchantments` (or `enchantmentIDs`): ids and id ranges.
    enchantment_ids: Option<Vec<(i64, i64)>>,
    enchantment_levels: Option<Vec<(i64, i64)>>,
    nbt: Vec<NbtRule>,
    /// `hand=off`: never true in 1.8.9.
    off_hand_only: bool,
    /// `texture` (or the file's own name): the atlas location, without `.png`.
    pub texture: Option<ResourceLocation>,
    /// `texture.<name>`: replaces the texture whose file name (no folder, no `.png`) is `name`.
    pub textures: Vec<(String, ResourceLocation)>,
    /// `model`: a block-model JSON location, without `.json`.
    pub model: Option<ResourceLocation>,
    /// `model.<name>`: replaces the model variant named `name` (e.g. `bow_pulling_0`).
    pub models: Vec<(String, ResourceLocation)>,
    /// A rule made from the `potion/` folder shortcut rather than a properties file.
    pub potion_shortcut: bool,
}

#[derive(Debug, Clone)]
enum DamageTest {
    Values(Vec<(i64, i64)>),
    /// Percent of the item's maximum damage.
    Percent(Vec<(i64, i64)>),
}

impl CitRule {
    /// The texture to use instead of the one named `name` (a file name without folder or
    /// `.png`), if the rule replaces it: `texture.<name>`, else `texture`.
    #[must_use]
    pub fn texture_for(&self, name: &str) -> Option<&ResourceLocation> {
        self.textures
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, location)| location)
            .or(self.texture.as_ref())
    }

    /// The model to use instead of the variant named `name`: `model.<name>`, else `model`.
    #[must_use]
    pub fn model_for(&self, name: &str) -> Option<&ResourceLocation> {
        self.models
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, location)| location)
            .or(self.model.as_ref())
    }

    /// What this rule keeps in memory, estimated from what it holds ([`held`]): itself, its
    /// entries in the item index, and every list, path, string and location it has. Its regexes
    /// are charged to their own budget as they compile.
    fn held(&self) -> usize {
        let ranges = |ranges: Option<&Vec<(i64, i64)>>| ranges.map_or(0, held::list);
        let damage = match &self.damage {
            Some(DamageTest::Values(ranges) | DamageTest::Percent(ranges)) => Some(ranges),
            None => None,
        };
        let named = |entries: &Vec<(String, ResourceLocation)>| {
            held::list(entries)
                + entries
                    .iter()
                    .map(|(name, location)| held::string(name) + held::location(location))
                    .sum::<usize>()
        };
        std::mem::size_of::<CitRule>()
            + held::string(&self.file)
            + held::list(&self.items)
            + self.items.len() * INDEX_ENTRY
            + ranges(damage)
            + ranges(self.stack_size.as_ref())
            + ranges(self.enchantment_ids.as_ref())
            + ranges(self.enchantment_levels.as_ref())
            + held::list(&self.nbt)
            + self.nbt.iter().map(NbtRule::held).sum::<usize>()
            + self.texture.as_ref().map_or(0, held::location)
            + self.model.as_ref().map_or(0, held::location)
            + named(&self.textures)
            + named(&self.models)
    }

    /// Whether every test passes for `stack`, within a whole lookup's work. The item list is
    /// checked by the caller's index.
    #[must_use]
    pub fn matches(&self, stack: &CitStack<'_>) -> bool {
        self.matches_within(stack, &mut Work::lookup())
    }

    /// [`CitRule::matches`], charging `work`. A rule whose tests do not fit in it does not match.
    fn matches_within<'s>(&self, stack: &CitStack<'s>, work: &mut Work<'s>) -> bool {
        let ranges = |test: Option<&Vec<(i64, i64)>>| test.map_or(0, Vec::len) as u64;
        let damage_ranges = match &self.damage {
            Some(DamageTest::Values(ranges) | DamageTest::Percent(ranges)) => Some(ranges),
            None => None,
        };
        if !work.charge(
            work::STEP + (ranges(damage_ranges) + ranges(self.stack_size.as_ref())) * work::RANGE,
        ) {
            return false;
        }
        if self.off_hand_only || (self.nonzero_damage && stack.damage == 0) {
            return false;
        }
        if let Some(test) = &self.damage {
            let ok = match test {
                DamageTest::Values(ranges) => {
                    let damage = if self.damage_mask != 0 {
                        i64::from(i32::from(stack.damage) & self.damage_mask)
                    } else {
                        i64::from(stack.damage)
                    };
                    in_ranges(ranges, damage)
                }
                DamageTest::Percent(ranges) => {
                    let max = i64::from(mc_data::item_props(stack.item).max_damage);
                    max > 0 && in_ranges(ranges, i64::from(stack.damage) * 100 / max)
                }
            };
            if !ok {
                return false;
            }
        }
        if let Some(ranges) = &self.stack_size {
            if !in_ranges(ranges, i64::from(stack.count)) {
                return false;
            }
        }
        if !self.enchantments_match(stack, work) {
            return false;
        }
        self.nbt
            .iter()
            .all(|rule| rule.matches_within(stack.nbt, work))
    }

    /// Whether `stack`'s enchantments pass the rule's enchantment tests. With `enchantments`,
    /// one of the listed enchantments must be on it, at a level `enchantmentLevels` accepts if
    /// that is given too; with `enchantmentLevels` alone, the levels of all its enchantments
    /// together. A stack with no enchantments passes no enchantment test. Each entry read is
    /// charged to `work`.
    fn enchantments_match(&self, stack: &CitStack<'_>, work: &mut Work) -> bool {
        let accepts = |ranges: &Option<Vec<(i64, i64)>>, value: i64| {
            ranges
                .as_ref()
                .is_none_or(|ranges| in_ranges(ranges, value))
        };
        if self.enchantment_ids.is_none() && self.enchantment_levels.is_none() {
            return true;
        }
        let per_entry = work::ENCHANTMENT
            + (self.enchantment_ids.as_ref().map_or(0, Vec::len) as u64) * work::RANGE;
        let mut found = false;
        let mut total = 0_i64;
        for entry in enchantments(stack.nbt) {
            if !work.charge(per_entry) {
                return false;
            }
            let Some((id, level)) = entry else {
                continue;
            };
            match &self.enchantment_ids {
                Some(ids) => {
                    if in_ranges(ids, i64::from(id))
                        && accepts(&self.enchantment_levels, i64::from(level))
                    {
                        return true;
                    }
                }
                None => {
                    found = true;
                    total += i64::from(level);
                }
            }
        }
        // With `enchantmentLevels` alone, the levels of all of them together.
        let levels = self.enchantment_levels.as_ref().map_or(0, Vec::len) as u64;
        self.enchantment_ids.is_none()
            && found
            && work.charge(levels * work::RANGE)
            && accepts(&self.enchantment_levels, total)
    }
}

/// The `(id, level)` of each entry in a stack's `ench` (or an enchanted book's
/// `StoredEnchantments`) list; `None` for an entry without both.
fn enchantments(nbt: Option<&NbtCompound>) -> impl Iterator<Item = Option<(i16, i16)>> + '_ {
    let list = nbt.and_then(|nbt| {
        nbt.get("ench")
            .or_else(|| nbt.get("StoredEnchantments"))
            .and_then(Nbt::as_list)
    });
    list.into_iter().flatten().map(|entry| {
        let entry = entry.as_compound()?;
        let id = entry.get("id")?.as_primitive_i16()?;
        let level = entry.get("lvl")?.as_primitive_i16()?;
        Some((id, level))
    })
}

fn in_ranges(ranges: &[(i64, i64)], value: i64) -> bool {
    ranges.iter().any(|(lo, hi)| (*lo..=*hi).contains(&value))
}

/// A list of values and ranges: `1 3 5-9 12-` (open end = `max`); a negative bound is written in
/// parentheses, `(-9)-(-5)`. `None` if any token is malformed or the list is empty.
#[must_use]
pub fn parse_ranges(text: &str, max: i64) -> Option<Vec<(i64, i64)>> {
    fn bound(text: &str) -> Option<i64> {
        let text = text.trim();
        let text = text
            .strip_prefix('(')
            .and_then(|t| t.strip_suffix(')'))
            .unwrap_or(text);
        text.parse().ok()
    }
    let mut out = Vec::new();
    for token in text.split([' ', ',', '\t']).filter(|t| !t.is_empty()) {
        // Split at the `-` that separates two bounds, not at a minus inside parentheses.
        let mut depth = 0i32;
        let mut split = None;
        for (index, c) in token.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                '-' if depth == 0 && index > 0 => {
                    split = Some(index);
                    break;
                }
                _ => {}
            }
        }
        let (lo, hi) = match split {
            Some(index) => {
                let lo = bound(&token[..index])?;
                let rest = &token[index + 1..];
                let hi = if rest.is_empty() { max } else { bound(rest)? };
                (lo, hi)
            }
            None => {
                let value = bound(token)?;
                (value, value)
            }
        };
        out.push((lo.min(hi), lo.max(hi)));
    }
    (!out.is_empty()).then_some(out)
}

/// 1.8.9's enchantment registry names, by id.
const ENCHANTMENT_NAMES: [(&str, i16); 25] = [
    ("protection", 0),
    ("fire_protection", 1),
    ("feather_falling", 2),
    ("blast_protection", 3),
    ("projectile_protection", 4),
    ("respiration", 5),
    ("aqua_affinity", 6),
    ("thorns", 7),
    ("depth_strider", 8),
    ("sharpness", 16),
    ("smite", 17),
    ("bane_of_arthropods", 18),
    ("knockback", 19),
    ("fire_aspect", 20),
    ("looting", 21),
    ("efficiency", 32),
    ("silk_touch", 33),
    ("unbreaking", 34),
    ("fortune", 35),
    ("power", 48),
    ("punch", 49),
    ("flame", 50),
    ("infinity", 51),
    ("luck_of_the_sea", 61),
    ("lure", 62),
];

fn enchantment_id(name: &str) -> Option<i16> {
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    if let Ok(id) = name.parse::<i16>() {
        return Some(id);
    }
    ENCHANTMENT_NAMES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, id)| *id)
}

/// Every rule in the pack stack, compiled and indexed.
#[derive(Debug, Default)]
pub struct CitRules {
    rules: Vec<CitRule>,
    /// Item rules by item id: rule indices, best first. Every rule names its items.
    item_index: Vec<Vec<u32>>,
    /// Armor rules, likewise.
    armor_index: Vec<Vec<u32>>,
    /// The rule each recently looked-up stack got.
    memo: Memo,
    /// Whether a lookup has run out of work since the rules were loaded, which is logged once.
    over_logged: AtomicBool,
}

/// The most stacks [`Memo`] holds an answer for. When it is full it forgets them all.
const MEMO_CAPACITY: usize = 4096;

/// The rule chosen for recently looked-up stacks, so a stack drawn every frame is matched
/// against the rules once. Rules are loaded anew for every bake, which starts an empty memo.
///
/// A stack is remembered by its item, damage, count and a hash of its whole tag: everything a
/// rule tests. The hash is the standard library's, with a random key per load, so a pack or
/// server cannot pick tags that collide. Lookups never wait: when another thread holds the
/// memo, the stack is matched without it.
#[derive(Debug, Default)]
struct Memo {
    hasher: RandomState,
    answers: Mutex<HashMap<MemoKey, Option<u32>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct MemoKey {
    kind: CitKind,
    item: u16,
    damage: i16,
    count: i32,
    tag: Option<u64>,
}

impl Memo {
    fn key(&self, kind: CitKind, stack: &CitStack<'_>) -> MemoKey {
        MemoKey {
            kind,
            item: stack.item.0,
            damage: stack.damage,
            count: stack.count,
            tag: stack.nbt.map(|tag| self.digest(tag)),
        }
    }

    fn get(&self, key: &MemoKey) -> Option<Option<u32>> {
        self.answers.try_lock().ok()?.get(key).copied()
    }

    fn put(&self, key: MemoKey, answer: Option<u32>) {
        if let Ok(mut answers) = self.answers.try_lock() {
            if answers.len() >= MEMO_CAPACITY {
                answers.clear();
            }
            answers.insert(key, answer);
        }
    }

    /// A keyed hash of `root` and everything in it, in order. Walks the tag with its own stack,
    /// so a tag nested hundreds deep cannot overflow the thread's.
    fn digest(&self, root: &NbtCompound) -> u64 {
        enum Step<'a> {
            Compound(&'a NbtCompound),
            Key(&'a str),
            Tag(&'a Nbt),
        }
        let mut state = self.hasher.build_hasher();
        let mut pending = vec![Step::Compound(root)];
        while let Some(step) = pending.pop() {
            match step {
                Step::Compound(compound) => {
                    state.write_usize(compound.len());
                    for (key, value) in compound.as_slice().iter().rev() {
                        pending.push(Step::Tag(value));
                        pending.push(Step::Key(key));
                    }
                }
                Step::Key(key) => key.hash(&mut state),
                Step::Tag(tag) => {
                    state.write_u8(tag.tag_type() as u8);
                    match tag {
                        Nbt::End => {}
                        Nbt::Byte(value) => state.write_i8(*value),
                        Nbt::Short(value) => state.write_i16(*value),
                        Nbt::Int(value) => state.write_i32(*value),
                        Nbt::Long(value) => state.write_i64(*value),
                        Nbt::Float(value) => state.write_u32(value.to_bits()),
                        Nbt::Double(value) => state.write_u64(value.to_bits()),
                        Nbt::ByteArray(bytes) => bytes.hash(&mut state),
                        Nbt::String(text) => text.hash(&mut state),
                        Nbt::IntArray(values) => values.hash(&mut state),
                        Nbt::Compound(compound) => pending.push(Step::Compound(compound)),
                        Nbt::List(_) => {
                            let items = tag.as_list().unwrap_or(&[]);
                            state.write_usize(items.len());
                            pending.extend(items.iter().rev().map(Step::Tag));
                        }
                    }
                }
            }
        }
        state.finish()
    }
}

/// What the rules of one load may still keep ([`RULE_MEMORY`] in all). The first rule that does
/// not fit spends it: that rule and every one after it are skipped, their files unread.
struct RuleMemory {
    left: usize,
    spent: bool,
}

impl RuleMemory {
    /// Keep `rule` in `rules` if what it holds fits in what is left.
    fn keep(&mut self, rule: CitRule, rules: &mut Vec<CitRule>) {
        let held = rule.held();
        if self.spent || held > self.left {
            self.spent = true;
            return;
        }
        self.left -= held;
        rules.push(rule);
    }
}

/// What one load has read of the packs' rule files ([`MAX_FILES_READ`], [`MAX_BYTES_READ`]).
#[derive(Debug, Default)]
struct Reads {
    files: usize,
    bytes: u64,
    /// Whether a file was left unread for want of room.
    stopped: bool,
}

impl Reads {
    /// Whether another file may be read: one more file, and the most a read can take (one byte
    /// past [`MAX_RULE_FILE`]), fit.
    fn room(&self) -> bool {
        self.files < MAX_FILES_READ && self.bytes + MAX_RULE_FILE < MAX_BYTES_READ
    }

    /// Count a file read, and what was read of it: the file, or the one byte past the cap that
    /// shows a file is too large, or for a read that failed, the most a read takes.
    fn count(&mut self, read: &Result<Vec<u8>, AssetError>) {
        self.files += 1;
        self.bytes += match read {
            Ok(bytes) => bytes.len() as u64,
            Err(AssetError::TooLarge { limit, .. }) => limit + 1,
            Err(_) => MAX_RULE_FILE + 1,
        };
    }
}

/// The rule-file text and location a rule is parsed from, for [`parse_rule`].
struct Source<'a> {
    /// e.g. `mcpatcher/cit/egg/egg_2.properties`.
    path: &'a str,
    /// The `cit/` root it was found under, e.g. `mcpatcher/cit/`.
    root: &'a str,
    pack: usize,
}

impl CitRules {
    /// Every rule file in `rm`'s pack stack, parsed. A bad rule is skipped with one warning; a
    /// rule whose texture is missing is skipped too, never drawn as a missing texture.
    #[must_use]
    pub fn load(rm: &ResourceManager) -> CitRules {
        CitRules::load_within(rm, RULE_MEMORY)
    }

    /// [`CitRules::load`], keeping rules that hold at most `bytes` together.
    fn load_within(rm: &ResourceManager, bytes: usize) -> CitRules {
        let mut per_pack: Vec<Vec<(String, &'static str)>> = Vec::new();
        for dir in RULE_DIRS {
            for (index, files) in rm
                .list_files_by_pack("minecraft", dir)
                .into_iter()
                .enumerate()
            {
                if per_pack.len() <= index {
                    per_pack.resize_with(index + 1, Vec::new);
                }
                per_pack[index].extend(files.into_iter().map(|f| (f, dir)));
            }
        }
        let listed: HashSet<&str> = per_pack
            .iter()
            .flatten()
            .map(|(path, _)| path.as_str())
            .collect();
        let exists = |location: &ResourceLocation| {
            (location.namespace == "minecraft" && listed.contains(location.path.as_str()))
                || rm.contains(location)
        };

        let mut out = CitRules::default();
        // Shared by every file of the load, the rejected ones too.
        let mut budget = CompileBudget::default();
        // Rule files over the size cap: how many, and the first, for one warning.
        let mut oversized = 0_usize;
        let mut first_oversized = None;
        let mut memory = RuleMemory {
            left: bytes,
            spent: false,
        };
        let mut reads = Reads::default();
        for (pack, listing) in per_pack.iter().enumerate() {
            let mut files: Vec<&(String, &str)> = listing.iter().collect();
            files.sort();
            files.dedup();
            for (path, root) in files {
                if memory.spent {
                    break;
                }
                // `cit.properties` only configures enchantment glints, which stay vanilla's.
                let is_global = path
                    .strip_prefix(root)
                    .is_some_and(|rest| rest == "cit.properties");
                if !path.ends_with(".properties") || is_global {
                    continue;
                }
                if !reads.room() {
                    reads.stopped = true;
                    break;
                }
                let location = ResourceLocation::minecraft(path.clone());
                let read = rm.load_from_pack_within(pack, &location, MAX_RULE_FILE);
                reads.count(&read);
                let text = match read {
                    Ok(bytes) => decode_rule_file(&bytes),
                    // Logged once for the whole load, below.
                    Err(AssetError::TooLarge { .. }) => {
                        oversized += 1;
                        first_oversized.get_or_insert(location);
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(rule = %location, %error, "item texture rule unreadable; skipped");
                        continue;
                    }
                };
                let properties = crate::custom_sky::parse_properties(&text);
                if out.rules.len() >= MAX_RULES {
                    tracing::warn!(rule = %location, "too many item texture rules; the rest are skipped");
                    break;
                }
                let source = Source { path, root, pack };
                let refused = budget.refused();
                match parse_rule(&source, &properties, &exists, &mut budget) {
                    Ok(Some(rule)) => memory.keep(rule, &mut out.rules),
                    Ok(None) => {}
                    // Logged once for the whole load, below.
                    Err(_) if budget.refused() > refused => {}
                    Err(why) => {
                        tracing::warn!(rule = %location, reason = %why, "item texture rule skipped");
                    }
                }
            }
            if memory.spent {
                break;
            }
            // The potion shortcuts are made from the pack's listing, without reading a file.
            for rule in potion_shortcuts(pack, listing) {
                memory.keep(rule, &mut out.rules);
            }
        }
        if let Some(first) = first_oversized {
            tracing::warn!(
                files = oversized,
                %first,
                "custom item textures: rule files over 64 KiB are skipped"
            );
        }
        if reads.stopped {
            tracing::warn!(
                files = reads.files,
                bytes = reads.bytes,
                "custom item textures: the packs have more rule files than one load reads \
                 (16,384 files or 64 MiB); the rest are skipped"
            );
        }
        if budget.refused() > 0 {
            tracing::warn!(
                refused = budget.refused(),
                "custom item textures: the packs' regexes used up their memory budget; the rules \
                 with the refused regex tests are skipped"
            );
        }
        if memory.spent {
            tracing::warn!(
                kept = out.rules.len(),
                "custom item textures: the packs' rules used up their memory budget; the rest \
                 are skipped"
            );
        }
        out.rules.shrink_to_fit();
        out.build_index();
        if !out.rules.is_empty() {
            tracing::info!(rules = out.rules.len(), "custom item texture rules loaded");
        }
        out
    }

    /// Rules built from parsed text, for tests: `(path, text)` pairs in one pack, every texture
    /// treated as present.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn from_texts(files: &[(&str, &str)]) -> CitRules {
        let mut out = CitRules::default();
        let mut budget = CompileBudget::default();
        for (path, text) in files {
            let root = RULE_DIRS
                .iter()
                .find(|root| path.starts_with(*root))
                .copied()
                .unwrap_or(RULE_DIRS[1]);
            let properties = crate::custom_sky::parse_properties(text);
            if path.strip_prefix(root) == Some("cit.properties") {
                continue;
            }
            let source = Source {
                path,
                root,
                pack: 0,
            };
            if let Ok(Some(rule)) = parse_rule(&source, &properties, &|_| true, &mut budget) {
                out.rules.push(rule);
            }
        }
        out.build_index();
        out
    }

    /// Sort each kind's candidates best first ([`rank`]).
    fn build_index(&mut self) {
        let rules = &self.rules;
        let order = |a: &u32, b: &u32| rank(&rules[*a as usize], &rules[*b as usize]);
        let max_item = rules
            .iter()
            .flat_map(|rule| rule.items.iter())
            .map(|item| usize::from(item.0) + 1)
            .max()
            .unwrap_or(0);
        let mut item_index = vec![Vec::new(); max_item];
        let mut armor_index = vec![Vec::new(); max_item];
        for (index, rule) in rules.iter().enumerate() {
            let by_item = match rule.kind {
                CitKind::Item => &mut item_index,
                CitKind::Armor => &mut armor_index,
            };
            for item in &rule.items {
                by_item[usize::from(item.0)].push(index as u32);
            }
        }
        for list in item_index.iter_mut().chain(armor_index.iter_mut()) {
            list.sort_by(order);
            list.dedup();
        }
        self.item_index = item_index;
        self.armor_index = armor_index;
    }

    /// No rules at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Every rule, by index.
    #[must_use]
    pub fn rules(&self) -> &[CitRule] {
        &self.rules
    }

    /// The rule at `index`.
    #[must_use]
    pub fn rule(&self, index: u32) -> &CitRule {
        &self.rules[index as usize]
    }

    /// Whether any rule of `kind` could apply to `item`: one slice lookup.
    #[must_use]
    pub fn has_rules_for(&self, kind: CitKind, item: ItemId) -> bool {
        !self.candidates(kind, item).is_empty()
    }

    /// The rules of `kind` that name `item`, best first ([`rank`]).
    fn candidates(&self, kind: CitKind, item: ItemId) -> &[u32] {
        let by_item = match kind {
            CitKind::Item => &self.item_index,
            CitKind::Armor => &self.armor_index,
        };
        by_item.get(usize::from(item.0)).map_or(&[], Vec::as_slice)
    }

    /// The best rule of `kind` for `stack`, as [`rank`] orders them. Remembered per stack
    /// ([`Memo`]).
    fn best(&self, kind: CitKind, stack: &CitStack<'_>) -> Option<u32> {
        let candidates = self.candidates(kind, stack.item);
        if candidates.is_empty() {
            return None;
        }
        let key = self.memo.key(kind, stack);
        if let Some(answer) = self.memo.get(&key) {
            return answer;
        }
        let answer = self.search(candidates, stack);
        self.memo.put(key, answer);
        answer
    }

    /// [`CitRules::best`] without the memo: the first of `candidates` that `stack` passes, within
    /// one lookup's work.
    fn search(&self, candidates: &[u32], stack: &CitStack<'_>) -> Option<u32> {
        let mut work = Work::lookup();
        let found = self.search_within(candidates, stack, &mut work);
        if work.over() && !self.over_logged.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                item = stack.item.0,
                "custom item textures: matching a stack against the packs' rules ran out of time; \
                 it is drawn as if no rule matched it (logged once per load)"
            );
        }
        found
    }

    /// The first of `candidates` that `stack` passes, charging `work`; none once it runs out.
    fn search_within<'s>(
        &self,
        candidates: &[u32],
        stack: &CitStack<'s>,
        work: &mut Work<'s>,
    ) -> Option<u32> {
        for &index in candidates {
            if self.rules[index as usize].matches_within(stack, work) {
                return Some(index);
            }
            if work.over() {
                return None;
            }
        }
        None
    }

    /// The item rule that retextures `stack`, if any.
    #[must_use]
    pub fn item_rule(&self, stack: &CitStack<'_>) -> Option<u32> {
        self.best(CitKind::Item, stack)
    }

    /// The armor rule that retextures `stack` (a worn armor piece), if any.
    #[must_use]
    pub fn armor_rule(&self, stack: &CitStack<'_>) -> Option<u32> {
        self.best(CitKind::Armor, stack)
    }

    /// Every texture an item rule draws from the item atlas, deduplicated. Armor textures
    /// are drawn from their own textures and are not listed.
    #[must_use]
    pub fn atlas_textures(&self) -> Vec<ResourceLocation> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for rule in self.rules.iter().filter(|rule| rule.kind == CitKind::Item) {
            for location in rule
                .texture
                .iter()
                .chain(rule.textures.iter().map(|(_, location)| location))
            {
                if seen.insert(location.clone()) {
                    out.push(location.clone());
                }
            }
        }
        out
    }
}

/// Best first, as the format sorts rules: the higher weight, then by file name, which is the
/// folder and then the name in it, whatever pack the file is in. At equal weight a rule file
/// comes before a potion shortcut image, and the same file in two packs goes by pack priority.
pub(crate) fn rank(a: &CitRule, b: &CitRule) -> std::cmp::Ordering {
    b.weight
        .cmp(&a.weight)
        .then(a.potion_shortcut.cmp(&b.potion_shortcut))
        .then_with(|| folder_and_name(&a.file).cmp(&folder_and_name(&b.file)))
        .then(a.pack.cmp(&b.pack))
}

/// A rule's file as rules are sorted by it: its folder, then its name without the extension.
fn folder_and_name(file: &str) -> (&str, &str) {
    let (folder, name) = file.rsplit_once('/').unwrap_or(("", file));
    (folder, name.rsplit_once('.').map_or(name, |(stem, _)| stem))
}

/// Parse one rule file. `Ok(None)` for a rule that can never apply in 1.8.9 (elytra) or a
/// custom enchantment glint (glints stay vanilla's).
///
/// Its `nbt.*` tests are compiled last, charged to `budget`, so a file rejected for a cheaper
/// reason (a missing texture) costs no regex compile.
fn parse_rule(
    source: &Source<'_>,
    properties: &HashMap<String, String>,
    exists: &dyn Fn(&ResourceLocation) -> bool,
    budget: &mut CompileBudget,
) -> Result<Option<CitRule>, String> {
    // Older packs' key names.
    let get = |key: &str| -> Option<&str> {
        let legacy = match key {
            "items" => "matchItems",
            "texture" => "tile",
            _ => "",
        };
        properties
            .get(key)
            .or_else(|| {
                (!legacy.is_empty())
                    .then(|| properties.get(legacy))
                    .flatten()
            })
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    };
    let kind = match get("type").unwrap_or("item") {
        "item" => CitKind::Item,
        "armor" => CitKind::Armor,
        "elytra" | "enchantment" => return Ok(None),
        other => return Err(format!("unknown type {other:?}")),
    };
    let mut items = Vec::new();
    if let Some(list) = get("items") {
        let mut ranges = Vec::new();
        for name in list.split_whitespace() {
            // `280-281`: every item whose id is in the range.
            if let Some(range) = id_range(name) {
                ranges.push(range);
                continue;
            }
            // A name or a numeric id; anything else (such as `373:16`) names no item.
            match mc_data::item_by_name(name) {
                Some(item) => items.push(item),
                None => tracing::debug!(rule = source.path, item = name, "unknown item ignored"),
            }
        }
        // Merged first, so each item is read once however many ranges the list has.
        let ranges = merge_ranges(ranges);
        if !ranges.is_empty() {
            items.extend(
                mc_data::items()
                    .iter()
                    .filter(|props| props.registered && in_merged_ranges(&ranges, props.id.0))
                    .map(|props| props.id),
            );
        }
        if items.is_empty() {
            return Err("none of its items exist in 1.8.9".into());
        }
    } else {
        return Err("no items".into());
    }
    items.sort_by_key(|item| item.0);
    items.dedup();
    items.shrink_to_fit();

    let damage = match get("damage") {
        None => None,
        Some(text) if text.contains('%') => Some(DamageTest::Percent(
            parse_ranges(&text.replace('%', ""), 100).ok_or("bad damage")?,
        )),
        Some(text) => Some(DamageTest::Values(
            parse_ranges(text, i64::from(u16::MAX)).ok_or("bad damage")?,
        )),
    };
    let damage_mask = match get("damageMask") {
        None => 0,
        Some(text) => text.parse::<i32>().map_err(|_| "bad damageMask")?,
    };
    let stack_size = get("stackSize")
        .map(|text| parse_ranges(text, i64::from(u16::MAX)).ok_or("bad stackSize"))
        .transpose()?;
    let enchantment_ids = get("enchantmentIDs")
        .or_else(|| get("enchantments"))
        .map(|text| {
            // Names, ids and id ranges; the ones that name nothing are left out.
            let ids: Vec<(i64, i64)> = text
                .split_whitespace()
                .filter_map(|token| match enchantment_id(token) {
                    Some(id) => Some(vec![(i64::from(id), i64::from(id))]),
                    None => parse_ranges(token, i64::from(i16::MAX)),
                })
                .flatten()
                .collect();
            if ids.is_empty() {
                Err("no known enchantment")
            } else {
                Ok(ids)
            }
        })
        .transpose()?;
    let enchantment_levels = get("enchantmentLevels")
        .map(|text| parse_ranges(text, 255).ok_or("bad enchantmentLevels"))
        .transpose()?;
    let weight = get("weight").and_then(|w| w.parse().ok()).unwrap_or(0);
    let off_hand_only = get("hand") == Some("off");

    let dir = source
        .path
        .rfind('/')
        .map_or("", |slash| &source.path[..=slash]);
    let stem = source.path[dir.len()..]
        .strip_suffix(".properties")
        .unwrap_or(&source.path[dir.len()..]);
    let resolve_texture = |value: &str| resolve(value, dir, source.root, ".png", exists);
    let resolve_model = |value: &str| resolve(value, dir, source.root, ".json", exists);

    let mut textures = Vec::new();
    let mut models = Vec::new();
    let mut keyed: Vec<(&String, &String)> = properties.iter().collect();
    keyed.sort();
    for (key, value) in keyed {
        if let Some(name) = key.strip_prefix("texture.") {
            let location = resolve_texture(value.trim())
                .ok_or_else(|| format!("texture {:?} not found", value.trim()))?;
            textures.push((texture_key(name), location));
        } else if let Some(name) = key.strip_prefix("model.") {
            let location = resolve_model(value.trim())
                .ok_or_else(|| format!("model {:?} not found", value.trim()))?;
            models.push((texture_key(name), location));
        }
    }
    let model = get("model")
        .map(|value| resolve_model(value).ok_or_else(|| format!("model {value:?} not found")))
        .transpose()?;
    let texture = match get("texture") {
        Some(value) => {
            Some(resolve_texture(value).ok_or_else(|| format!("texture {value:?} not found"))?)
        }
        // Unnamed: the texture named like the file, beside it.
        None => {
            let path = format!("{dir}{stem}");
            exists(&ResourceLocation::minecraft(format!("{path}.png")))
                .then(|| ResourceLocation::minecraft(path))
        }
    };
    // An armor rule's `texture` alone is every sheet its items wear.
    if texture.is_none() && textures.is_empty() && model.is_none() && models.is_empty() {
        return Err("no texture or model".into());
    }

    let mut nbt_keys: Vec<(&String, &String)> = properties
        .iter()
        .filter(|(key, _)| key.starts_with("nbt."))
        .collect();
    if nbt_keys.len() > MAX_NBT_TESTS {
        return Err(format!(
            "{} nbt tests; a rule may have at most {MAX_NBT_TESTS}",
            nbt_keys.len()
        ));
    }
    nbt_keys.sort();
    let mut nbt = Vec::with_capacity(nbt_keys.len());
    for (key, value) in nbt_keys {
        nbt.push(NbtRule::compile(
            &key["nbt.".len()..],
            value.trim(),
            budget,
        )?);
    }

    Ok(Some(CitRule {
        kind,
        file: source.path.to_owned(),
        pack: source.pack,
        weight,
        items,
        damage,
        damage_mask,
        nonzero_damage: false,
        stack_size,
        enchantment_ids,
        enchantment_levels,
        nbt,
        off_hand_only,
        texture,
        textures,
        model,
        models,
        potion_shortcut: false,
    }))
}

/// A rule file's text: UTF-8 when the bytes are valid UTF-8, else ISO-8859-1, the encoding
/// Java's `Properties.load` reads (an editor saving a raw `§` in Latin-1 writes the byte `A7`).
fn decode_rule_file(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => bytes.iter().copied().map(char::from).collect(),
    }
}

/// An `items` entry that is a range of numeric ids, `280-281` (either way round).
fn id_range(token: &str) -> Option<(u16, u16)> {
    let (low, high) = token.split_once('-')?;
    let low: u32 = low.parse().ok()?;
    let high: u32 = high.parse().ok()?;
    let clamp = |id: u32| u16::try_from(id).unwrap_or(u16::MAX);
    Some((clamp(low.min(high)), clamp(low.max(high))))
}

/// `ranges` in order, with the ones that overlap or touch made one.
fn merge_ranges(mut ranges: Vec<(u16, u16)>) -> Vec<(u16, u16)> {
    ranges.sort_unstable();
    let mut merged: Vec<(u16, u16)> = Vec::with_capacity(ranges.len());
    for (low, high) in ranges {
        match merged.last_mut() {
            Some(last) if low <= last.1.saturating_add(1) => last.1 = last.1.max(high),
            _ => merged.push((low, high)),
        }
    }
    merged
}

/// Whether `id` is in one of `ranges`, which [`merge_ranges`] made.
fn in_merged_ranges(ranges: &[(u16, u16)], id: u16) -> bool {
    let at = ranges.partition_point(|&(_, high)| high < id);
    ranges.get(at).is_some_and(|&(low, _)| low <= id)
}

/// A `texture.<name>` key's name: a file name without folder or extension.
fn texture_key(name: &str) -> String {
    let name = name.rsplit('/').next().unwrap_or(name);
    name.strip_suffix(".png").unwrap_or(name).to_owned()
}

/// Resolve a texture or model reference from a rule in `dir` (e.g. `mcpatcher/cit/egg/`) to an
/// existing resource, as a location without `extension`. The first existing candidate wins:
///
/// * `namespace:path` names it exactly; `./x` is in the rule's folder; `~/x` under `optifine/`
///   (or the older `mcpatcher/`);
/// * a bare name is looked for in the rule's folder, then the `cit/` root, then `optifine/`;
/// * a path with folders is tried under `assets/minecraft/`, then the rule's folder and root;
/// * a model may also be named like a vanilla one: `item/x` is `models/item/x`.
fn resolve(
    value: &str,
    dir: &str,
    root: &str,
    extension: &str,
    exists: &dyn Fn(&ResourceLocation) -> bool,
) -> Option<ResourceLocation> {
    let value = value.trim().replace('\\', "/");
    if value.is_empty() || value.split('/').any(|part| part == "..") {
        return None;
    }
    let bare = value.strip_suffix(extension).unwrap_or(&value).to_owned();
    let found = |location: &ResourceLocation| {
        exists(&ResourceLocation::new(
            &location.namespace,
            format!("{}{extension}", location.path),
        ))
    };
    if let Some((namespace, path)) = bare.split_once(':') {
        let location = ResourceLocation::new(namespace, path.to_owned());
        return found(&location).then_some(location);
    }
    let mut candidates: Vec<String> = Vec::new();
    if let Some(rest) = bare.strip_prefix("./") {
        candidates.push(format!("{dir}{rest}"));
    } else if let Some(rest) = bare.strip_prefix("~/") {
        candidates.push(format!("optifine/{rest}"));
        candidates.push(format!("mcpatcher/{rest}"));
    } else if bare.contains('/') {
        candidates.push(bare.clone());
        if extension == ".json" {
            candidates.push(format!("models/{bare}"));
        }
        candidates.push(format!("{dir}{bare}"));
        candidates.push(format!("{root}{bare}"));
    } else {
        candidates.push(format!("{dir}{bare}"));
        candidates.push(format!("{root}{bare}"));
        candidates.push(format!("optifine/{bare}"));
        if extension == ".png" {
            candidates.push(format!("textures/items/{bare}"));
        } else {
            candidates.push(format!("models/item/{bare}"));
        }
    }
    candidates
        .into_iter()
        .map(ResourceLocation::minecraft)
        .find(found)
}

/// 1.8.9's names for potions with no effect, by [`potion_prefix_index`].
const NO_EFFECT_NAMES: [&str; 32] = [
    "mundane",
    "uninteresting",
    "bland",
    "clear",
    "milky",
    "diffuse",
    "artless",
    "thin",
    "awkward",
    "flat",
    "bulky",
    "bungling",
    "buttered",
    "smooth",
    "suave",
    "debonair",
    "thick",
    "elegant",
    "fancy",
    "charming",
    "dashing",
    "refined",
    "cordial",
    "sparkling",
    "potent",
    "foul",
    "odorless",
    "rank",
    "harsh",
    "acrid",
    "gross",
    "stinky",
];

/// Which no-effect name a potion's damage value gets: damage bits 5..1, high to low.
fn potion_prefix_index(damage: i32) -> usize {
    [5_u32, 4, 3, 2, 1].into_iter().fold(0, |index, bit| {
        (index << 1) | usize::from(damage & (1 << bit) != 0)
    })
}

/// The `potion/normal/` and `potion/splash/` shortcut file a potion with `damage` uses, without
/// folder or `.png`: its first effect's name, `water` for a water bottle, or its no-effect name.
#[must_use]
pub fn potion_shortcut_name(damage: i16) -> String {
    let damage = i32::from(damage);
    if damage == 0 {
        return "water".into();
    }
    match mc_data::potion_effects_from_damage_cached(damage).first() {
        Some(effect) => mc_data::potion(effect.id).map_or_else(
            || "other".into(),
            |info| {
                info.name
                    .strip_prefix("potion.")
                    .unwrap_or(info.name)
                    .to_ascii_lowercase()
            },
        ),
        None => NO_EFFECT_NAMES[potion_prefix_index(damage)].into(),
    }
}

/// The damage bits a potion's shortcut name depends on: the effect bits 0..=6 (which also hold
/// the no-effect name's bits 1..=5) and the splash bit 14.
const POTION_NAME_BITS: i32 = 0x407F;

/// The rules the `potion/` shortcut folders make for one pack: `potion/normal/<name>.png` and
/// `potion/splash/<name>.png`, `<name>` as [`potion_shortcut_name`] gives it, plus
/// `normal/empty.png` for the glass bottle, `normal/other.png` for every potion with no effect
/// that no other file covers, and `splash/other.png` for every splash potion no other file
/// covers. They lose to every rule file of the same weight.
fn potion_shortcuts(pack: usize, listing: &[(String, &'static str)]) -> Vec<CitRule> {
    let (Some(potion), Some(bottle)) = (
        mc_data::item_by_name("potion"),
        mc_data::item_by_name("glass_bottle"),
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut paths: Vec<&str> = listing.iter().map(|(path, _)| path.as_str()).collect();
    paths.sort_unstable();
    for path in paths {
        let Some(rest) = RULE_DIRS
            .iter()
            .find_map(|root| path.strip_prefix(root)?.strip_prefix("potion/"))
        else {
            continue;
        };
        let Some((folder, name)) = rest
            .split_once('/')
            .and_then(|(folder, file)| Some((folder, file.strip_suffix(".png")?)))
        else {
            continue;
        };
        let splash = match folder {
            "normal" => false,
            "splash" => true,
            _ => continue,
        };
        if name.contains('/') || !seen.insert((splash, name.to_owned())) {
            continue;
        }
        let mut rule = CitRule {
            kind: CitKind::Item,
            file: path.to_owned(),
            pack,
            weight: 0,
            items: vec![potion],
            damage: None,
            damage_mask: 0,
            nonzero_damage: false,
            stack_size: None,
            enchantment_ids: None,
            enchantment_levels: None,
            nbt: Vec::new(),
            off_hand_only: false,
            texture: Some(ResourceLocation::minecraft(
                path.strip_suffix(".png").unwrap_or(path).to_owned(),
            )),
            textures: Vec::new(),
            model: None,
            models: Vec::new(),
            potion_shortcut: true,
        };
        match (name, splash) {
            ("empty", false) => rule.items = vec![bottle],
            ("water", false) => rule.damage = Some(DamageTest::Values(vec![(0, 0)])),
            ("water" | "empty", true) => continue,
            // Below every named file. `normal/other.png` is for the potions with no effect;
            // `splash/other.png`, which the format does not describe, for any splash potion.
            ("other", false) => {
                rule.weight = -1;
                let mut patterns: Vec<(i64, i64)> = NO_EFFECT_NAMES
                    .iter()
                    .flat_map(|name| shortcut_patterns(name, false))
                    .collect();
                patterns.sort_unstable();
                rule.damage = Some(DamageTest::Values(patterns));
                rule.damage_mask = POTION_NAME_BITS;
                rule.nonzero_damage = true;
            }
            ("other", true) => {
                rule.weight = -1;
                rule.damage = Some(DamageTest::Values(vec![(16384, 16384)]));
                rule.damage_mask = 16384;
                rule.nonzero_damage = true;
            }
            _ => {
                let patterns = shortcut_patterns(name, splash);
                if patterns.is_empty() {
                    tracing::debug!(
                        file = path,
                        "potion shortcut names no 1.8.9 potion; ignored"
                    );
                    continue;
                }
                rule.damage = Some(DamageTest::Values(patterns));
                rule.damage_mask = POTION_NAME_BITS;
                rule.nonzero_damage = true;
            }
        }
        out.push(rule);
    }
    out
}

/// The masked damage values ([`POTION_NAME_BITS`]) whose shortcut name is `name`.
fn shortcut_patterns(name: &str, splash: bool) -> Vec<(i64, i64)> {
    (0..=0x7F_i32)
        .map(|low| low | if splash { 16384 } else { 0 })
        .filter(|&pattern| {
            // A pattern of 0 is a non-water potion with no name bits: stand it in by a damage
            // with only an inert bit set, so it is not taken for a water bottle.
            let representative = if pattern & 0x7F == 0 {
                pattern | 8192
            } else {
                pattern
            };
            potion_shortcut_name(representative as i16) == name
        })
        .map(|pattern| (i64::from(pattern), i64::from(pattern)))
        .collect()
}

#[cfg(test)]
mod tests;

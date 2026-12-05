//! Custom item textures against hostile resource packs. Servers can push packs and the option is
//! on by default, so nothing a pack's `cit` folder holds may pin unbounded memory or make loading
//! or drawing slow.
//!
//! This binary counts the bytes live on the test's own thread (a counting global allocator; the
//! library is unchanged), so the memory bounds below are measured, not estimated.
//!
//! The bake tests need the vanilla jar (see `tests/common/mod.rs`).

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use mc_assets::cit::{CitRules, CitStack};
use mc_assets::model::{bake_all_with_extras, BakeExtras, CitTable};
use mc_assets::{BakedAssets, ResourceLocation, ResourceManager, ResourcePack, ZipResourcePack};
use mc_nbt::{Nbt, NbtCompound};

struct Counting;

thread_local! {
    static LIVE: Cell<i64> = const { Cell::new(0) };
    static PEAK: Cell<i64> = const { Cell::new(0) };
}

fn grew(bytes: usize) {
    let _ = LIVE.try_with(|live| {
        live.set(live.get() + bytes as i64);
        let _ = PEAK.try_with(|peak| peak.set(peak.get().max(live.get())));
    });
}

fn shrank(bytes: usize) {
    let _ = LIVE.try_with(|live| live.set(live.get() - bytes as i64));
}

// SAFETY: forwards every call to the system allocator unchanged; only counts on the side.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: the caller's contract is passed through.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: as above.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        grew(new_size);
        shrank(layout.size());
        // SAFETY: as above.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        shrank(layout.size());
        // SAFETY: as above.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MIB: i64 = 1 << 20;

fn live() -> i64 {
    LIVE.with(Cell::get)
}

/// What has been read from a pack: the files opened, and the bytes read from them.
#[derive(Default)]
struct Reads {
    files: AtomicUsize,
    bytes: AtomicU64,
}

impl Reads {
    fn files(&self) -> usize {
        self.files.load(Ordering::Relaxed)
    }

    fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

/// A reader that counts what is read through it.
struct Counted<R> {
    inner: R,
    reads: Arc<Reads>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.reads.bytes.fetch_add(read as u64, Ordering::Relaxed);
        Ok(read)
    }
}

/// An in-memory pack, so a test costs no disk access. Opening a file shares its bytes, so
/// reading part of a big file allocates only what is read. It counts what is read from it.
#[derive(Clone, Default)]
struct MemPack {
    files: BTreeMap<(String, String), Arc<[u8]>>,
    reads: Arc<Reads>,
}

impl MemPack {
    fn with(mut self, path: &str, bytes: impl Into<Vec<u8>>) -> Self {
        self.files.insert(
            ("minecraft".to_owned(), path.to_owned()),
            bytes.into().into(),
        );
        self
    }

    fn into_manager(self) -> ResourceManager {
        let mut manager = ResourceManager::new();
        manager.push_pack(Box::new(self));
        manager
    }

    fn key(l: &ResourceLocation) -> (String, String) {
        (l.namespace.clone(), l.path.clone())
    }
}

impl ResourcePack for MemPack {
    fn open(&self, l: &ResourceLocation) -> Option<Box<dyn Read>> {
        let bytes = self.files.get(&Self::key(l))?;
        self.reads.files.fetch_add(1, Ordering::Relaxed);
        Some(Box::new(Counted {
            inner: Cursor::new(Arc::clone(bytes)),
            reads: Arc::clone(&self.reads),
        }))
    }

    fn contains(&self, l: &ResourceLocation) -> bool {
        self.files.contains_key(&Self::key(l))
    }

    fn lists(&self, l: &ResourceLocation) -> Option<bool> {
        Some(self.contains(l))
    }

    fn name(&self) -> &str {
        "in-memory test pack"
    }

    fn namespaces(&self) -> Vec<String> {
        let mut namespaces: Vec<String> = self.files.keys().map(|(ns, _)| ns.clone()).collect();
        namespaces.dedup();
        namespaces
    }

    fn list_files(&self, namespace: &str, dir_prefix: &str) -> Vec<String> {
        self.files
            .keys()
            .filter(|(ns, path)| ns == namespace && path.starts_with(dir_prefix))
            .map(|(_, path)| path.clone())
            .collect()
    }
}

fn png() -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(16, 16, image::Rgba([200, 10, 10, 255]))
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("encode a test PNG");
    out.into_inner()
}

fn sword(nbt: Option<&NbtCompound>) -> CitStack<'_> {
    CitStack {
        item: mc_data::item_by_name("diamond_sword").expect("diamond_sword"),
        damage: 0,
        count: 1,
        nbt,
    }
}

/// Load `pack`'s rules, and the bytes still live on this thread afterwards.
fn load(pack: MemPack) -> (CitRules, i64, f64) {
    let rm = pack.into_manager();
    let before = live();
    let started = Instant::now();
    let rules = CitRules::load(&rm);
    let seconds = started.elapsed().as_secs_f64();
    (rules, live() - before, seconds)
}

// ---------------------------------------------------------------------------------------------
// Rule files: a size cap per file.

/// A 32 MiB rule file is skipped after its first 64 KiB, without reading the rest.
#[test]
fn a_huge_rule_file_is_skipped_after_its_first_64_kib() {
    let text = format!(
        "items=diamond_sword\ntexture=t\ndamage={}\n",
        "1 ".repeat(16 << 20)
    );
    let pack = MemPack::default()
        .with("optifine/cit/huge.properties", text)
        .with("optifine/cit/t.png", png());
    let rm = pack.into_manager();
    let before = live();
    PEAK.with(|peak| peak.set(before));
    let rules = CitRules::load(&rm);
    let peak = PEAK.with(Cell::get) - before;
    eprintln!(
        "a 32 MiB rule file: {:.1} KiB at the peak",
        peak as f64 / 1024.0
    );
    assert!(rules.is_empty());
    assert!(peak < MIB, "{peak} bytes at the peak");
}

/// 32 rule files of 64 KiB, each listing a range of every item id 9,000 times over. Each range
/// added every item again: 3 million entries per file, all kept by its rule (8 MiB). Now the
/// ranges are merged first, and each item is read once.
#[test]
fn overlapping_item_ranges_are_read_once() {
    let ranges = " 0-9999".repeat(9_000);
    let mut pack = MemPack::default().with("optifine/cit/t.png", png());
    for file in 0..32 {
        pack = pack.with(
            &format!("optifine/cit/r{file:02}.properties"),
            format!("items={ranges}\ntexture=t\n"),
        );
    }
    let rm = pack.into_manager();
    let before = live();
    PEAK.with(|peak| peak.set(before));
    let started = Instant::now();
    let rules = CitRules::load(&rm);
    let seconds = started.elapsed().as_secs_f64();
    let peak = PEAK.with(Cell::get) - before;
    let retained = live() - before;
    eprintln!(
        "32 files of 9,000 item ranges: {} rules of {} items, {:.1} KiB at the peak, {:.1} KiB \
         retained, {seconds:.2} s",
        rules.rules().len(),
        rules.rules()[0].items.len(),
        peak as f64 / 1024.0,
        retained as f64 / 1024.0
    );
    assert_eq!(rules.rules().len(), 32);
    assert!(rules.rules()[0].items.len() > 300, "every item");
    assert!(peak < 4 * MIB, "{peak} bytes at the peak");
    assert!(retained < MIB, "{retained} bytes retained");
}

// ---------------------------------------------------------------------------------------------
// Rule files: a cap on what one load reads.

/// The most rule files and bytes one load reads.
const MAX_FILES_READ: usize = 16_384;
const MAX_BYTES_READ: u64 = 64 << 20;

/// 20,000 small rule files: a load reads 16,384 of them and no more.
#[test]
fn a_load_reads_at_most_16384_rule_files() {
    let mut pack = MemPack::default().with("optifine/cit/t.png", png());
    for file in 0..20_000 {
        pack = pack.with(
            &format!("optifine/cit/f{file:05}.properties"),
            "# Nothing but a comment.\n",
        );
    }
    let reads = Arc::clone(&pack.reads);
    let (rules, _, _) = load(pack);
    eprintln!(
        "20,000 small rule files: {} read, {} bytes",
        reads.files(),
        reads.bytes()
    );
    assert!(rules.is_empty());
    assert_eq!(reads.files(), MAX_FILES_READ);
}

/// A pack wrapped to count what it hands out: each reader it opens is read to its end first, so
/// for a zip, which decompresses an entry before it hands out a reader, this counts every byte
/// decompressed.
struct Drained<P> {
    inner: P,
    reads: Arc<Reads>,
}

impl<P: ResourcePack> Drained<P> {
    fn drain(&self, reader: Option<Box<dyn Read>>) -> Option<Box<dyn Read>> {
        let mut bytes = Vec::new();
        reader?.read_to_end(&mut bytes).ok()?;
        self.reads.files.fetch_add(1, Ordering::Relaxed);
        self.reads
            .bytes
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        Some(Box::new(Cursor::new(bytes)))
    }
}

impl<P: ResourcePack> ResourcePack for Drained<P> {
    fn open(&self, l: &ResourceLocation) -> Option<Box<dyn Read>> {
        self.drain(self.inner.open(l))
    }

    fn open_within(&self, l: &ResourceLocation, limit: u64) -> Option<Box<dyn Read>> {
        self.drain(self.inner.open_within(l, limit))
    }

    fn contains(&self, l: &ResourceLocation) -> bool {
        self.inner.contains(l)
    }

    fn lists(&self, l: &ResourceLocation) -> Option<bool> {
        self.inner.lists(l)
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn namespaces(&self) -> Vec<String> {
        self.inner.namespaces()
    }

    fn list_files(&self, namespace: &str, dir_prefix: &str) -> Vec<String> {
        self.inner.list_files(namespace, dir_prefix)
    }
}

/// A zip in Cargo's directory for test files, named `name`, of `files` rule files that each
/// decompress to `size` bytes of comments: a few KiB each in the archive.
fn zip_of_large_rule_files(name: &str, files: usize, size: usize) -> PathBuf {
    let deflated = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    // One entry, compressed once and copied under every name.
    let mut one = zip::ZipWriter::new(Cursor::new(Vec::new()));
    one.start_file("one", deflated).expect("entry");
    let line = "# Nothing but comments, again and again.\n";
    let text = line.repeat(size / line.len() + 1);
    one.write_all(&text.as_bytes()[..size]).expect("write");
    let one = one.finish().expect("finish").into_inner();
    let mut source = zip::ZipArchive::new(Cursor::new(one)).expect("read back");
    let path =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}.zip", std::process::id()));
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).expect("create the zip"));
    for file in 0..files {
        let entry = source.by_name("one").expect("the entry");
        zip.raw_copy_file_rename(
            entry,
            format!("assets/minecraft/optifine/cit/f{file:05}.properties"),
        )
        .expect("copy");
    }
    zip.finish().expect("finish");
    path
}

/// A zip of 1,200 rule files that each decompress to 4 MiB, about 4 KiB each in the archive. A
/// zip entry is decompressed before it is read, so each could cost 4 MiB of work and memory just
/// to be skipped as too large. A load decompresses 64 KiB and one byte of each, and stops once
/// another file could take it past 64 MiB.
#[test]
fn large_rule_files_in_a_zip_are_decompressed_only_up_to_the_caps() {
    let path = zip_of_large_rule_files("cit-large-rule-files", 1_200, 4 << 20);
    let zip = ZipResourcePack::open(&path).expect("open the zip");
    let reads = Arc::new(Reads::default());
    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(Drained {
        inner: zip,
        reads: Arc::clone(&reads),
    }));
    let before = live();
    PEAK.with(|peak| peak.set(before));
    let rules = CitRules::load(&rm);
    let peak = PEAK.with(Cell::get) - before;
    drop(rm);
    let _ = std::fs::remove_file(&path);
    eprintln!(
        "1,200 rule files of 4 MiB in a zip: {} opened, {:.2} MiB decompressed, {:.1} KiB at \
         the peak",
        reads.files(),
        reads.bytes() as f64 / MIB as f64,
        peak as f64 / 1024.0
    );
    assert!(rules.is_empty());
    // Each file is decompressed up to one byte past 64 KiB, and no file is begun that could take
    // the load past 64 MiB.
    let per_file = (64 << 10) + 1;
    assert_eq!(reads.files(), (MAX_BYTES_READ / per_file) as usize);
    assert_eq!(reads.bytes(), reads.files() as u64 * per_file);
    assert!(reads.bytes() <= MAX_BYTES_READ);
    assert!(peak < MIB, "{peak} bytes at the peak");
}

// ---------------------------------------------------------------------------------------------
// Regex tests: a size limit per regex, a cap per rule, a memory budget per load.

/// 9 KB of `nbt.kN=regex:.{150}` lines, each regex just under the size limit: more tests than a
/// rule may have, so none of them is compiled.
#[test]
fn a_rule_file_with_hundreds_of_regex_tests_compiles_none_of_them() {
    let mut text = String::from("items=diamond_sword\ntexture=t\n");
    for i in 0..400 {
        text.push_str(&format!("nbt.k{i}=regex:.{{150}}\n"));
    }
    let pack = MemPack::default()
        .with("optifine/cit/a.properties", text.as_bytes())
        .with("optifine/cit/t.png", png());
    let (rules, retained, seconds) = load(pack);
    eprintln!(
        "{} bytes of rule text: {} rules, {:.1} KiB retained, {:.3} s",
        text.len(),
        rules.rules().len(),
        retained as f64 / 1024.0,
        seconds
    );
    assert!(rules.is_empty(), "more nbt tests than a rule may have");
    assert!(retained < MIB, "{retained} bytes retained");
}

/// Hundreds of rule files, each with the most tests a rule may have, every one a regex just
/// under the size limit: without a budget, about 2 GiB. Matching a stack against them keeps
/// nothing: each search's cache is dropped after it.
#[test]
fn near_limit_regexes_stay_within_the_load_budget() {
    let files = 600;
    let mut pack = MemPack::default().with("optifine/cit/t.png", png());
    for file in 0..files {
        let mut text = String::from("items=diamond_sword\ntexture=t\n");
        for test in 0..32 {
            // An optional run of 150 `.` (about 40 KiB of NFA), and a literal that keeps the
            // regexes apart.
            text.push_str(&format!("nbt.k{test}=regex:(?:.{{150}})?{file}x{test}\n"));
        }
        pack = pack.with(&format!("optifine/cit/f{file:04}.properties"), text);
    }
    let (rules, retained, seconds) = load(pack);
    // A tag the first file's tests all accept: the first rule searches all 32 of its regexes.
    let mut tag = NbtCompound::new();
    for test in 0..32 {
        tag.insert(format!("k{test}"), Nbt::String(format!("0x{test}")));
    }
    let before = live();
    let chosen = rules.item_rule(&sword(Some(&tag)));
    let searched = live() - before;
    assert_eq!(
        chosen.map(|index| rules.rule(index).file.as_str()),
        Some("optifine/cit/f0000.properties")
    );
    eprintln!(
        "{files} files x 32 near-limit regexes: {} rules kept, {:.1} MiB retained, {:.1} MiB more \
         after matching a stack, {:.2} s",
        rules.rules().len(),
        retained as f64 / MIB as f64,
        searched as f64 / MIB as f64,
        seconds
    );
    assert!(!rules.is_empty(), "the budget's worth of rules still load");
    assert!(
        rules.rules().len() < files,
        "the budget stops the rest ({} kept)",
        rules.rules().len()
    );
    assert!(
        retained + searched < 40 * MIB,
        "{retained} + {searched} bytes for the load's regexes"
    );
}

// ---------------------------------------------------------------------------------------------
// Wildcards: linear-time matching, and a length limit on the pattern.

/// The longest strings an item tag holds against the longest patterns, each test passing only
/// at the end of its text: a backtracking matcher took one step per pattern character per text
/// character, for every test of the rule. Now matching is linear, and a lookup's work is bounded
/// on top of that: on the longest strings, a rule's 32 such tests are more than it may do.
#[test]
fn wildcard_tests_on_the_longest_strings_stay_linear() {
    let pattern = format!("*{}b*", "a?".repeat(126));
    let mut text = String::from("items=diamond_sword\ntexture=t\n");
    for test in 0..32 {
        text.push_str(&format!("nbt.k{test}=pattern:{pattern}\n"));
    }
    text.push_str(&format!("nbt.long=pattern:*{}*\n", "a".repeat(300)));
    let pack = MemPack::default()
        .with("optifine/cit/long.properties", text.as_bytes())
        .with(
            "optifine/cit/ok.properties",
            text.lines()
                .filter(|line| !line.starts_with("nbt.long"))
                .map(|line| format!("{line}\n"))
                .collect::<String>(),
        )
        .with("optifine/cit/t.png", png());
    let (rules, _, _) = load(pack);
    assert_eq!(
        rules.rules().len(),
        1,
        "the rule with a 302-character pattern is skipped"
    );

    let tag_of = |chars: usize| {
        let long = format!("{}b", "a".repeat(chars - 1));
        let mut tag = NbtCompound::new();
        for test in 0..32 {
            tag.insert(format!("k{test}"), Nbt::String(long.clone()));
        }
        tag
    };
    for (chars, expected) in [(8_192, Some("optifine/cit/ok.properties")), (65_535, None)] {
        let tag = tag_of(chars);
        let started = Instant::now();
        let chosen = rules.item_rule(&sword(Some(&tag)));
        let seconds = started.elapsed().as_secs_f64();
        eprintln!(
            "32 wildcard tests on {chars}-character strings: {:.1} ms",
            seconds * 1e3
        );
        assert_eq!(
            chosen.map(|index| rules.rule(index).file.as_str()),
            expected
        );
        assert!(seconds < 2.0, "{seconds} s");
    }
}

/// 256 rules of 32 wildcard tests, each with the most pieces a pattern can have: a test keeps a
/// few bytes per piece (about 9 KiB per test before, 35 times its text).
#[test]
fn wildcards_of_many_pieces_keep_a_few_bytes_per_piece() {
    let pattern = "*a".repeat(126);
    let mut pack = MemPack::default().with("optifine/cit/t.png", png());
    for file in 0..256 {
        let mut text = String::from("items=diamond_sword\ntexture=t\n");
        for test in 0..32 {
            text.push_str(&format!("nbt.k{test}=pattern:{pattern}{file}\n"));
        }
        pack = pack.with(&format!("optifine/cit/g{file:03}.properties"), text);
    }
    let (rules, retained, seconds) = load(pack);
    let per_test = retained / (256 * 32);
    eprintln!(
        "256 rules x 32 wildcards of 127 pieces: {} rules, {:.1} MiB retained, {per_test} bytes \
         per test, {seconds:.2} s",
        rules.rules().len(),
        retained as f64 / MIB as f64
    );
    assert_eq!(rules.rules().len(), 256);
    assert!(per_test < 2048, "{per_test} bytes per test");
}

/// 500 files whose four regexes all fail (too big), each costing a compile before the file was
/// rejected: before the limits, seconds of loading. Rejected files are charged too.
#[test]
fn failing_regex_files_are_charged_to_the_same_budget() {
    let mut pack = MemPack::default().with("optifine/cit/t.png", png());
    for file in 0..500 {
        let mut text = String::from("items=diamond_sword\ntexture=t\n");
        for test in 0..4 {
            text.push_str(&format!("nbt.k{test}=regex:.{{300}}x{file}\n"));
        }
        pack = pack.with(&format!("optifine/cit/f{file:03}.properties"), text);
    }
    let (rules, retained, seconds) = load(pack);
    eprintln!(
        "500 files x 4 failing regexes: {} rules, {:.1} KiB retained, {:.2} s",
        rules.rules().len(),
        retained as f64 / 1024.0,
        seconds
    );
    assert!(rules.is_empty());
    assert!(retained < MIB, "{retained} bytes retained");
}

// ---------------------------------------------------------------------------------------------
// Rules: what the rules of a load keep, besides their regexes, has a budget.

/// The memory budget of a load's rules, besides their regexes.
const RULE_MEMORY: i64 = 64 * MIB;

/// Load `files` rule files of at most 64 KiB, each `rule(number)`, which together would keep
/// more than the budget: the rules kept stay within it, and use much of it.
fn rules_stay_within_their_budget(label: &str, files: usize, rule: impl Fn(usize) -> String) {
    let mut pack = MemPack::default().with("optifine/cit/t.png", png());
    for file in 0..files {
        let text = rule(file);
        assert!(text.len() <= 64 * 1024, "{} bytes", text.len());
        pack = pack.with(&format!("optifine/cit/f{file:04}.properties"), text);
    }
    let (rules, retained, seconds) = load(pack);
    eprintln!(
        "{label}: {} of {files} rules kept, {:.1} MiB retained, {seconds:.2} s",
        rules.rules().len(),
        retained as f64 / MIB as f64
    );
    assert!(rules.rules().len() < files, "the budget skips some rules");
    assert!(
        retained < RULE_MEMORY + 4 * MIB,
        "{retained} bytes retained"
    );
    assert!(retained > RULE_MEMORY / 4, "{retained} bytes retained");
}

/// A rule up to 64 KiB long: `head`, then `line(i)` for i = 0, 1, ... while it fits.
fn padded_rule(head: &str, line: impl Fn(usize) -> String, tail: &str) -> String {
    let mut text = format!("items=diamond_sword\ntexture=t\n{head}");
    for i in 0.. {
        let next = line(i);
        if text.len() + next.len() + tail.len() > 64 * 1024 {
            break;
        }
        text.push_str(&next);
    }
    text.push_str(tail);
    text
}

/// One nbt path of 32,000 steps per file, about 820 KiB kept per rule: 128 such files kept
/// 100 MiB, and 4,096 of them 3 GiB.
#[test]
fn rules_with_long_nbt_paths_stay_within_the_budget() {
    let rule = padded_rule("nbt.a", |_| ".a".to_owned(), "=x\n");
    rules_stay_within_their_budget("32,000-step nbt paths", 128, |_| rule.clone());
}

/// 32,000 damage values per file, 512 KiB kept per rule: 2 GiB for 4,096 rules.
#[test]
fn rules_with_many_ranges_stay_within_the_budget() {
    let rule = padded_rule("damage=1", |_| " 1".to_owned(), "\n");
    rules_stay_within_their_budget("32,000 damage values", 192, |_| rule.clone());
}

/// 4,000 `texture.<name>` entries per file, about 740 KiB kept per rule: 3 GiB for 4,096 rules.
#[test]
fn rules_with_many_texture_entries_stay_within_the_budget() {
    let rule = padded_rule("", |i| format!("texture.a{i}=t\n"), "");
    rules_stay_within_their_budget("4,000 texture entries", 128, |_| rule.clone());
}

/// 32 wildcard tests of the most pieces a pattern may have, about 45 KiB kept per rule: 180 MiB
/// for 4,096 rules.
#[test]
fn rules_with_many_wildcards_stay_within_the_budget() {
    let pattern = "*a".repeat(126);
    rules_stay_within_their_budget("32 wildcards of 127 pieces", 2_000, |file| {
        let mut text = String::from("items=diamond_sword\ntexture=t\n");
        for test in 0..32 {
            text.push_str(&format!("nbt.k{test}=pattern:{pattern}{file}\n"));
        }
        text
    });
}

/// 2,000 rule files like a big server pack's, about 1 KB each with their comments: every rule
/// loads, and they keep a small part of the budget.
#[test]
fn a_big_real_pack_loads_with_room_to_spare() {
    let mut pack = MemPack::default().with("optifine/cit/items/t.png", png());
    let mut text_bytes = 0;
    for i in 0..2_000 {
        let mut text = format!(
            "# The texture of custom item {i}, for the server's own items: the id below is the\n\
             # one the server gives the item.\n"
        );
        while text.len() < 700 {
            text.push_str("# Made for the pack; see its readme for the credits and the licence.\n");
        }
        text.push_str(
            "type=item\nitems=minecraft:diamond_sword minecraft:iron_sword \
             minecraft:golden_sword minecraft:stone_sword minecraft:wooden_sword\n",
        );
        text.push_str(&format!("texture=./t\nweight={}\n", i % 3));
        text.push_str(&format!("nbt.ExtraAttributes.id=CUSTOM_ITEM_{i}\n"));
        // One in ten tests the name with a regex, one in ten the lore with a wildcard.
        match i % 10 {
            0 => text.push_str(&format!(
                "nbt.display.Name=iregex:(?:\u{a7}[0-9a-fk-or])*(?:heroic |fabled )?item {i}(?: .*)?\n"
            )),
            1 => text.push_str(&format!(
                "nbt.display.Lore.*=ipattern:*ability: item {i} *\n"
            )),
            _ => {}
        }
        text_bytes += text.len();
        pack = pack.with(&format!("optifine/cit/items/i{i:04}.properties"), text);
    }
    let reads = Arc::clone(&pack.reads);
    let (rules, retained, seconds) = load(pack);
    eprintln!(
        "2,000 real-sized rule files ({:.2} MiB): {} rules, {:.2} MiB retained with their \
         regexes; {} files and {:.2} MiB read; {seconds:.2} s",
        text_bytes as f64 / MIB as f64,
        rules.rules().len(),
        retained as f64 / MIB as f64,
        reads.files(),
        reads.bytes() as f64 / MIB as f64
    );
    assert_eq!(rules.rules().len(), 2_000);
    assert!(retained < RULE_MEMORY / 4, "{retained} bytes retained");
    // Far from what one load reads: an eighth of the files, a sixteenth of the bytes.
    assert_eq!(reads.files(), 2_000);
    assert_eq!(reads.bytes(), text_bytes as u64);
    assert!(reads.files() <= MAX_FILES_READ / 8);
    assert!(reads.bytes() <= MAX_BYTES_READ / 16);
}

// ---------------------------------------------------------------------------------------------
// Baked models: equal replacements are baked once and shared.

/// Every registered 1.8.9 item, as an `items=` list.
fn every_item() -> String {
    mc_data::items()
        .iter()
        .filter(|props| props.registered)
        .map(|props| props.name)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Bake the jar with `pack` on top and custom item textures on, and the seconds it took.
fn bake(pack: MemPack) -> (BakedAssets, f64) {
    let jar = common::vanilla_jar("cit_hostile_packs (jars/versions/1.8.9/1.8.9.jar)");
    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(
        ZipResourcePack::open(&jar).expect("open 1.8.9.jar"),
    ));
    rm.push_pack(Box::new(pack));
    let started = Instant::now();
    let (baked, report) = bake_all_with_extras(
        &rm,
        8192,
        4,
        BakeExtras {
            connected_textures: false,
            custom_items: true,
        },
    )
    .expect("bake");
    let seconds = started.elapsed().as_secs_f64();
    assert!(report.is_clean(), "the pack breaks nothing");
    (baked, seconds)
}

fn table(baked: &BakedAssets) -> &CitTable {
    baked.cit().expect("asked for custom items")
}

/// The model key of `name`'s first item model.
fn key(name: &str) -> u32 {
    u32::from(mc_data::item_by_name(name).expect("a 1.8.9 item").0) << 16
}

/// One rule drawing every item with one texture: one model per set of display transforms, not
/// one per item (271 before).
#[test]
fn a_texture_rule_for_every_item_shares_its_models() {
    let pack = MemPack::default()
        .with(
            "optifine/cit/all.properties",
            format!("items={}\ntexture=t\n", every_item()),
        )
        .with("optifine/cit/t.png", png());
    let (baked, seconds) = bake(pack);
    let table = table(&baked);
    eprintln!(
        "a texture for every item: {} models, {} quads, {} items, bake {seconds:.2} s",
        table.model_count(),
        table.quad_count(),
        table.slot_count()
    );
    assert!(
        table.slot_count() > 200,
        "every flat item draws the texture"
    );
    assert!(table.model_count() < 16, "{} models", table.model_count());
    let sword = table.model(0, key("diamond_sword")).expect("a sword model");
    let other = table.model(0, key("iron_sword")).expect("a sword model");
    assert!(std::ptr::eq(sword, other), "two swords share one model");
    let flat = table.model(0, key("paper")).expect("a flat model");
    assert!(!std::ptr::eq(sword, flat), "held like a tool, unlike paper");
}

/// One `model=` rule over every item: the model is baked once (515 copies and 16 s before).
#[test]
fn a_model_rule_for_every_item_bakes_its_model_once() {
    let mut elements = Vec::new();
    for i in 0..200 {
        let (x, y) = ((i % 16) as f32, (i / 16) as f32);
        let face = r##"{"texture":"#t"}"##;
        elements.push(format!(
            r#"{{"from":[{x},{y},7],"to":[{},{},9],"faces":{{"north":{face},"south":{face},"east":{face},"west":{face},"up":{face},"down":{face}}}}}"#,
            x + 1.0,
            y + 1.0
        ));
    }
    let model = format!(
        r#"{{"textures":{{"t":"./tex","particle":"./tex"}},"elements":[{}]}}"#,
        elements.join(",")
    );
    let pack = MemPack::default()
        .with(
            "optifine/cit/m/all.properties",
            format!("items={}\nmodel=./heavy\n", every_item()),
        )
        .with("optifine/cit/m/heavy.json", model)
        .with("optifine/cit/m/tex.png", png());
    let (baked, seconds) = bake(pack);
    let table = table(&baked);
    eprintln!(
        "a 1,200-quad model for every item: {} models, {} quads, {} item models, bake {seconds:.2} s",
        table.model_count(),
        table.quad_count(),
        table.slot_count()
    );
    assert_eq!(table.model_count(), 1);
    assert_eq!(table.quad_count(), 1200);
    assert!(table.slot_count() > 300);
    let sword = table.model(0, key("diamond_sword")).expect("drawn");
    let stone = table.model(0, key("stone")).expect("drawn");
    assert!(std::ptr::eq(sword, stone));
}

// ---------------------------------------------------------------------------------------------
// Lookups: a stack drawn every frame is matched once, within a bounded amount of work.

/// 300 regex rules for one item, none matching the stack: each frame drew every stack through
/// all 300 regexes.
#[test]
fn a_stack_drawn_every_frame_is_matched_against_the_rules_once() {
    let mut pack = MemPack::default().with("optifine/cit/t.png", png());
    for i in 0..300 {
        pack = pack.with(
            &format!("optifine/cit/r{i:03}.properties"),
            format!("items=diamond_sword\nnbt.display.Name=regex:.*Sword {i}.*\ntexture=t\n"),
        );
    }
    let (rules, _, _) = load(pack);
    assert_eq!(rules.rules().len(), 300);
    let mut display = NbtCompound::new();
    display.insert(
        "Name",
        Nbt::String("§6Aspect of the Void §d(+8)".to_owned()),
    );
    let mut tag = NbtCompound::new();
    tag.insert("display", Nbt::Compound(display));
    let stack = sword(Some(&tag));

    let started = Instant::now();
    assert_eq!(rules.item_rule(&stack), None);
    let first = started.elapsed().as_secs_f64();
    let frames = 1000;
    let started = Instant::now();
    for _ in 0..frames {
        assert_eq!(rules.item_rule(&stack), None);
    }
    let again = started.elapsed().as_secs_f64() / f64::from(frames);
    eprintln!(
        "300 regex rules: first lookup {:.1} us, then {:.2} us per lookup",
        first * 1e6,
        again * 1e6
    );
    assert!(again * 20.0 < first, "{again} s per remembered lookup");
}

/// 300 regexes too big for a DFA, against a long name: the NFA engine reads the name once per
/// state of the regex, and one new stack took seconds to match (minutes for the most such rules
/// a pack could load, on the longest name). Now each lookup has a bounded amount of work: once
/// that is spent the lookup ends, without a rule, even the plain rule after the regexes.
#[test]
fn matching_a_new_stack_against_slow_regexes_is_bounded() {
    let mut pack = MemPack::default().with("optifine/cit/t.png", png()).with(
        "optifine/cit/z.properties",
        "items=diamond_sword\ntexture=t\n",
    );
    for i in 0..300 {
        pack = pack.with(
            &format!("optifine/cit/r{i:03}.properties"),
            format!("items=diamond_sword\nnbt.display.Name=regex:.*[a-z]{{800}}{i}\ntexture=t\n"),
        );
    }
    let (rules, _, _) = load(pack);
    assert_eq!(rules.rules().len(), 301);
    let mut display = NbtCompound::new();
    display.insert("Name", Nbt::String("a".repeat(1_500)));
    let mut tag = NbtCompound::new();
    tag.insert("display", Nbt::Compound(display));

    let started = Instant::now();
    let chosen = rules.item_rule(&sword(Some(&tag)));
    let seconds = started.elapsed().as_secs_f64();
    eprintln!(
        "300 slow regex rules on a 1,500-character name: {:.1} ms",
        seconds * 1e3
    );
    assert_eq!(chosen, None, "the lookup ends before the plain rule");
    assert!(seconds < 2.0, "{seconds} s");
}

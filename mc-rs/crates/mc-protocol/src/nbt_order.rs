//! The order vanilla writes an NBT compound's keys in.
//!
//! `NBTTagCompound` keeps its tags in a `java.util.HashMap` (java17 `nbt/NBTTagCompound.java:20`,
//! java18 `:17`) and writes them in that map's iteration order (`write`, java17 `:23-25`, java18
//! `:22-24`). [`mc_nbt::NbtCompound`] keeps insertion order instead, which is what files need.
//! For the compounds the client sends, [`java_hash_map_order`] gives the order a Java 8 `HashMap`
//! iterates the same keys in, put into a new map in the compound's insertion order, as vanilla
//! builds a compound when it reads one or creates one. [`in_java_order`] applies it to a whole tag.
//!
//! **Copies.** `NBTTagCompound.copy` (java17 `:337-349`, java18 `:453-463`) puts the source's keys
//! into a new map in the source's *iteration* order, and the stack in a C08, C0E or C10 is always a
//! copy: their constructors call `ItemStack.copy` (java18 `C08PacketPlayerBlockPlacement.java:33`,
//! `C0EPacketClickWindow.java:38`, `C10PacketCreativeInventoryAction.java:21`; java17 `:30`, `:28`,
//! `:21`). A copy keeps the order of a compound that has at most 48 keys, never had nine keys in
//! one bucket and never lost keys after its table grew: the copy gets the same table, with every
//! bucket a list in the same order. Real item tags have a handful of keys and are far from all
//! three. Past them a copy can put the keys in another order: the source's table grew early, kept
//! a size its keys no longer need, or holds a tree (see below); or, past 48 keys, the copy's table,
//! still at 64 buckets, collects nine keys in one bucket that the source keeps in two (5 + 4 is
//! enough), makes them a tree and keeps the tree's chain order when it splits. So the order
//! vanilla sends such a compound in can depend on how often its stack was copied along the way;
//! this module gives the order of the compound itself and does not model copies.
//!
//! The map's behaviour that decides the order, all of it reproduced:
//!
//! - A key's bucket is `(h ^ h >>> 16) & (capacity - 1)`, `h` being `String.hashCode` over UTF-16
//!   code units. The table starts at 16 buckets and doubles when the size passes three quarters of
//!   it; it never shrinks. Iteration visits buckets in ascending order.
//! - A bucket is a list in insertion order. On doubling, each list splits into the half that stays
//!   and the half that moves up, each keeping its order.
//! - A list reaching nine nodes doubles the table instead while it is smaller than 64 buckets; from
//!   64 on, the bucket becomes a red-black tree ordered by hash, then `String.compareTo`. A tree
//!   bucket still iterates as a chain: the root first, then the rest in their previous order, and a
//!   node added to the tree is chained right after its tree parent. When the table doubles, a tree
//!   splits into two chains in order; a half of at most six nodes becomes a list again, a larger
//!   half becomes a new tree (unless nothing moved, which keeps the tree as it was).
//!
//! Removing a key leaves the table's size as it was in Java; a compound that once held more keys
//! than it does now is ordered here as if built with the keys it has.

use std::cmp::Ordering;

use mc_nbt::{Nbt, NbtCompound};

/// A new map's table size and the size that makes it double (16 * 0.75).
const INITIAL_CAPACITY: usize = 16;
const INITIAL_THRESHOLD: usize = 12;
/// A list bucket that already holds this many nodes becomes a tree (or doubles the table) when
/// one more is added.
const TREEIFY_THRESHOLD: usize = 8;
/// A tree half of at most this many nodes becomes a list when the table doubles.
const UNTREEIFY_THRESHOLD: usize = 6;
/// The smallest table whose long buckets become trees instead of doubling the table.
const MIN_TREEIFY_CAPACITY: usize = 64;

/// Java's `String.hashCode`: `31 * h + c` over the UTF-16 code units, wrapping.
fn string_hash(key: &str) -> i32 {
    key.encode_utf16().fold(0i32, |h, unit| {
        h.wrapping_mul(31).wrapping_add(i32::from(unit))
    })
}

/// `HashMap.hash`: the high half folded into the low half.
fn spread_hash(key: &str) -> i32 {
    let h = string_hash(key);
    h ^ ((h as u32) >> 16) as i32
}

/// Java's `String.compareTo`: lexicographic over UTF-16 code units (not UTF-8 bytes).
fn compare_keys(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// One entry: its spread hash, its key's index, its place in the bucket's chain and, while the
/// bucket is a tree, its tree links.
struct Node {
    hash: i32,
    key: usize,
    next: Option<usize>,
    prev: Option<usize>,
    parent: Option<usize>,
    left: Option<usize>,
    right: Option<usize>,
    red: bool,
}

struct Table<'k> {
    keys: &'k [&'k str],
    nodes: Vec<Node>,
    /// The first node of each bucket's chain.
    heads: Vec<Option<usize>>,
    /// Whether each bucket is a tree.
    trees: Vec<bool>,
    threshold: usize,
    size: usize,
}

impl<'k> Table<'k> {
    fn new(keys: &'k [&'k str]) -> Table<'k> {
        Table {
            keys,
            nodes: Vec::with_capacity(keys.len()),
            heads: Vec::new(),
            trees: Vec::new(),
            threshold: 0,
            size: 0,
        }
    }

    fn bucket(&self, hash: i32) -> usize {
        hash as u32 as usize & (self.heads.len() - 1)
    }

    /// Put a key that is not in the map yet.
    fn put(&mut self, key: usize) {
        let hash = spread_hash(self.keys[key]);
        if self.heads.is_empty() {
            self.resize();
        }
        let node = self.nodes.len();
        self.nodes.push(Node {
            hash,
            key,
            next: None,
            prev: None,
            parent: None,
            left: None,
            right: None,
            red: false,
        });
        let bucket = self.bucket(hash);
        match self.heads[bucket] {
            None => self.heads[bucket] = Some(node),
            Some(head) if self.trees[bucket] => self.put_in_tree(bucket, head, node),
            Some(head) => {
                let mut tail = head;
                let mut count = 1;
                while let Some(next) = self.nodes[tail].next {
                    tail = next;
                    count += 1;
                }
                self.nodes[tail].next = Some(node);
                if count >= TREEIFY_THRESHOLD {
                    self.treeify_bucket(hash);
                }
            }
        }
        self.size += 1;
        if self.size > self.threshold {
            self.resize();
        }
    }

    /// Make the table 16 buckets, or double it, splitting every bucket.
    fn resize(&mut self) {
        let old = self.heads.len();
        let (capacity, threshold) = if old == 0 {
            (INITIAL_CAPACITY, INITIAL_THRESHOLD)
        } else {
            (old * 2, self.threshold * 2)
        };
        let heads = std::mem::replace(&mut self.heads, vec![None; capacity]);
        let trees = std::mem::replace(&mut self.trees, vec![false; capacity]);
        self.threshold = threshold;
        for (bucket, head) in heads.into_iter().enumerate() {
            let Some(head) = head else { continue };
            if self.nodes[head].next.is_none() {
                let to = self.bucket(self.nodes[head].hash);
                self.heads[to] = Some(head);
                self.trees[to] = trees[bucket];
            } else if trees[bucket] {
                self.split_tree(head, bucket, old);
            } else {
                let (low, high) = self.split_chain(head, old);
                self.heads[bucket] = low.first().copied();
                self.heads[bucket + old] = high.first().copied();
            }
        }
    }

    /// The chain from `head`, split by `bit` into the nodes that stay and those that move up, each
    /// relinked in its old order.
    fn split_chain(&mut self, head: usize, bit: usize) -> (Vec<usize>, Vec<usize>) {
        let (mut low, mut high) = (Vec::new(), Vec::new());
        let mut node = Some(head);
        while let Some(x) = node {
            node = self.nodes[x].next;
            if self.nodes[x].hash as u32 as usize & bit == 0 {
                low.push(x);
            } else {
                high.push(x);
            }
        }
        self.relink(&low);
        self.relink(&high);
        (low, high)
    }

    /// Chain `nodes` in the given order (next and prev links).
    fn relink(&mut self, nodes: &[usize]) {
        for (i, &x) in nodes.iter().enumerate() {
            self.nodes[x].prev = i.checked_sub(1).map(|p| nodes[p]);
            self.nodes[x].next = nodes.get(i + 1).copied();
        }
    }

    fn split_tree(&mut self, head: usize, bucket: usize, bit: usize) {
        let (low, high) = self.split_chain(head, bit);
        for (half, to, other_empty) in [
            (&low, bucket, high.is_empty()),
            (&high, bucket + bit, low.is_empty()),
        ] {
            let Some(&first) = half.first() else { continue };
            self.heads[to] = Some(first);
            if half.len() <= UNTREEIFY_THRESHOLD {
                self.trees[to] = false;
            } else {
                self.trees[to] = true;
                // A tree none of whose nodes moved keeps its shape.
                if !other_empty {
                    self.treeify(to);
                }
            }
        }
    }

    /// A ninth node in a list bucket: double a table under 64 buckets, else make it a tree.
    fn treeify_bucket(&mut self, hash: i32) {
        if self.heads.len() < MIN_TREEIFY_CAPACITY {
            self.resize();
            return;
        }
        let bucket = self.bucket(hash);
        let Some(head) = self.heads[bucket] else {
            return;
        };
        let mut chain = Vec::new();
        let mut node = Some(head);
        while let Some(x) = node {
            chain.push(x);
            node = self.nodes[x].next;
        }
        self.relink(&chain);
        self.trees[bucket] = true;
        self.treeify(bucket);
    }

    /// Whether `x` sorts left of `p`: a smaller hash, or an equal hash and a key not greater.
    fn goes_left(&self, x: usize, p: usize) -> bool {
        let (xh, ph) = (self.nodes[x].hash, self.nodes[p].hash);
        ph > xh
            || (ph == xh
                && compare_keys(self.keys[self.nodes[x].key], self.keys[self.nodes[p].key])
                    != Ordering::Greater)
    }

    /// The leaf slot under `root` where `x` belongs: (parent, whether it is the left child).
    fn tree_slot(&self, root: usize, x: usize) -> (usize, bool) {
        let mut p = root;
        loop {
            let left = self.goes_left(x, p);
            match if left {
                self.nodes[p].left
            } else {
                self.nodes[p].right
            } {
                Some(child) => p = child,
                None => return (p, left),
            }
        }
    }

    /// Build a tree from the bucket's chain, inserting in chain order, then chain the root first.
    fn treeify(&mut self, bucket: usize) {
        let mut root: Option<usize> = None;
        let mut node = self.heads[bucket];
        while let Some(x) = node {
            node = self.nodes[x].next;
            self.nodes[x].left = None;
            self.nodes[x].right = None;
            match root {
                None => {
                    self.nodes[x].parent = None;
                    self.nodes[x].red = false;
                    root = Some(x);
                }
                Some(r) => {
                    let (parent, left) = self.tree_slot(r, x);
                    self.nodes[x].parent = Some(parent);
                    if left {
                        self.nodes[parent].left = Some(x);
                    } else {
                        self.nodes[parent].right = Some(x);
                    }
                    root = Some(self.balance_insertion(r, x));
                }
            }
        }
        if let Some(r) = root {
            self.move_root_to_front(bucket, r);
        }
    }

    /// Add `x` to the tree bucket whose chain starts at `head`: into the tree, and into the chain
    /// right after its tree parent.
    fn put_in_tree(&mut self, bucket: usize, head: usize, x: usize) {
        let mut root = head;
        while let Some(parent) = self.nodes[root].parent {
            root = parent;
        }
        let (parent, left) = self.tree_slot(root, x);
        let after = self.nodes[parent].next;
        if left {
            self.nodes[parent].left = Some(x);
        } else {
            self.nodes[parent].right = Some(x);
        }
        self.nodes[parent].next = Some(x);
        self.nodes[x].next = after;
        self.nodes[x].parent = Some(parent);
        self.nodes[x].prev = Some(parent);
        if let Some(after) = after {
            self.nodes[after].prev = Some(x);
        }
        let root = self.balance_insertion(root, x);
        self.move_root_to_front(bucket, root);
    }

    /// Unlink `root` from its place in the chain and make it the chain's first node.
    fn move_root_to_front(&mut self, bucket: usize, root: usize) {
        let first = self.heads[bucket];
        if first == Some(root) {
            return;
        }
        self.heads[bucket] = Some(root);
        let (prev, next) = (self.nodes[root].prev, self.nodes[root].next);
        if let Some(next) = next {
            self.nodes[next].prev = prev;
        }
        if let Some(prev) = prev {
            self.nodes[prev].next = next;
        }
        if let Some(first) = first {
            self.nodes[first].prev = Some(root);
        }
        self.nodes[root].next = first;
        self.nodes[root].prev = None;
    }

    /// Rotate `p` down to the left; returns the root.
    fn rotate_left(&mut self, mut root: usize, p: usize) -> usize {
        let Some(r) = self.nodes[p].right else {
            return root;
        };
        let inner = self.nodes[r].left;
        self.nodes[p].right = inner;
        if let Some(inner) = inner {
            self.nodes[inner].parent = Some(p);
        }
        let up = self.nodes[p].parent;
        self.nodes[r].parent = up;
        match up {
            None => {
                root = r;
                self.nodes[r].red = false;
            }
            Some(up) if self.nodes[up].left == Some(p) => self.nodes[up].left = Some(r),
            Some(up) => self.nodes[up].right = Some(r),
        }
        self.nodes[r].left = Some(p);
        self.nodes[p].parent = Some(r);
        root
    }

    /// Rotate `p` down to the right; returns the root.
    fn rotate_right(&mut self, mut root: usize, p: usize) -> usize {
        let Some(l) = self.nodes[p].left else {
            return root;
        };
        let inner = self.nodes[l].right;
        self.nodes[p].left = inner;
        if let Some(inner) = inner {
            self.nodes[inner].parent = Some(p);
        }
        let up = self.nodes[p].parent;
        self.nodes[l].parent = up;
        match up {
            None => {
                root = l;
                self.nodes[l].red = false;
            }
            Some(up) if self.nodes[up].right == Some(p) => self.nodes[up].right = Some(l),
            Some(up) => self.nodes[up].left = Some(l),
        }
        self.nodes[l].right = Some(p);
        self.nodes[p].parent = Some(l);
        root
    }

    fn red(&self, node: Option<usize>) -> bool {
        node.is_some_and(|n| self.nodes[n].red)
    }

    /// Restore the red-black rules after inserting the leaf `x`; returns the root.
    fn balance_insertion(&mut self, mut root: usize, mut x: usize) -> usize {
        self.nodes[x].red = true;
        loop {
            let Some(parent) = self.nodes[x].parent else {
                self.nodes[x].red = false;
                return x;
            };
            if !self.nodes[parent].red {
                return root;
            }
            let Some(grand) = self.nodes[parent].parent else {
                return root;
            };
            let parent_is_left = self.nodes[grand].left == Some(parent);
            let uncle = if parent_is_left {
                self.nodes[grand].right
            } else {
                self.nodes[grand].left
            };
            if self.red(uncle) {
                if let Some(uncle) = uncle {
                    self.nodes[uncle].red = false;
                }
                self.nodes[parent].red = false;
                self.nodes[grand].red = true;
                x = grand;
                continue;
            }
            let (mut parent, mut grand) = (Some(parent), Some(grand));
            let inner = if parent_is_left {
                self.nodes[parent.unwrap_or(x)].right == Some(x)
            } else {
                self.nodes[parent.unwrap_or(x)].left == Some(x)
            };
            if inner {
                if let Some(p) = parent {
                    x = p;
                    root = if parent_is_left {
                        self.rotate_left(root, x)
                    } else {
                        self.rotate_right(root, x)
                    };
                    parent = self.nodes[x].parent;
                    grand = parent.and_then(|p| self.nodes[p].parent);
                }
            }
            if let Some(p) = parent {
                self.nodes[p].red = false;
                if let Some(g) = grand {
                    self.nodes[g].red = true;
                    root = if parent_is_left {
                        self.rotate_right(root, g)
                    } else {
                        self.rotate_left(root, g)
                    };
                }
            }
        }
    }

    /// The keys' indices in iteration order: buckets ascending, each chain from its head.
    fn iteration_order(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.size);
        for &head in &self.heads {
            let mut node = head;
            while let Some(x) = node {
                order.push(self.nodes[x].key);
                node = self.nodes[x].next;
            }
        }
        order
    }
}

/// The order a Java 8 `java.util.HashMap<String, _>` iterates `keys` in, after they were put into a
/// new map in the order given: indices into `keys`. The keys must be distinct (a compound's are).
#[must_use]
pub fn java_hash_map_order(keys: &[&str]) -> Vec<usize> {
    if keys.len() < 2 {
        return (0..keys.len()).collect();
    }
    let mut table = Table::new(keys);
    for key in 0..keys.len() {
        table.put(key);
    }
    table.iteration_order()
}

/// `compound` with every compound in it (at any depth, in lists too) reordered as vanilla writes
/// it ([`java_hash_map_order`] of its insertion order).
#[must_use]
pub fn in_java_order(compound: &NbtCompound) -> NbtCompound {
    let entries = compound.as_slice();
    let keys: Vec<&str> = entries.iter().map(|(key, _)| key.as_str()).collect();
    let mut out = NbtCompound::with_capacity(entries.len());
    for index in java_hash_map_order(&keys) {
        let (key, value) = &entries[index];
        out.insert(key.clone(), value_in_java_order(value));
    }
    out
}

/// A list element that can hold a compound.
fn nests(value: &Nbt) -> bool {
    matches!(value, Nbt::Compound(_) | Nbt::List(_))
}

fn value_in_java_order(value: &Nbt) -> Nbt {
    match value {
        Nbt::Compound(compound) => Nbt::Compound(in_java_order(compound)),
        Nbt::List(items) if items.iter().any(nests) => {
            let mut list = items.clone();
            for item in list.iter_mut() {
                *item = value_in_java_order(item);
            }
            Nbt::List(list)
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order<'a>(keys: &[&'a str]) -> Vec<&'a str> {
        java_hash_map_order(keys)
            .into_iter()
            .map(|i| keys[i])
            .collect()
    }

    #[test]
    fn string_hash_is_javas() {
        assert_eq!(string_hash(""), 0);
        assert_eq!(string_hash("display"), 1_671_764_162);
        assert_eq!(string_hash("Aa"), string_hash("BB"));
        // A supplementary character hashes as its two UTF-16 surrogates.
        assert_eq!(string_hash("\u{1F600}"), 31 * 0xD83D + 0xDE00);
    }

    #[test]
    fn utf16_order_is_not_utf8_order() {
        // U+E000 sorts after any surrogate pair in UTF-16, before it in UTF-8.
        assert_eq!(compare_keys("\u{E000}", "\u{10000}"), Ordering::Greater);
        assert!("\u{E000}" < "\u{10000}");
    }

    #[test]
    fn common_item_tags_come_out_in_bucket_order() {
        // Buckets at 16: RepairCost 3, display 7; ench 1; pages 3, author 6, title 12.
        assert_eq!(order(&["display", "RepairCost"]), ["RepairCost", "display"]);
        assert_eq!(order(&["RepairCost", "display"]), ["RepairCost", "display"]);
        assert_eq!(
            order(&["display", "RepairCost", "ench"]),
            ["ench", "RepairCost", "display"]
        );
        assert_eq!(
            order(&["author", "title", "pages"]),
            ["pages", "author", "title"]
        );
    }

    #[test]
    fn a_shared_bucket_keeps_insertion_order() {
        // "Aa" and "BB" share every bucket.
        assert_eq!(order(&["Aa", "BB"]), ["Aa", "BB"]);
        assert_eq!(order(&["BB", "Aa"]), ["BB", "Aa"]);
    }

    fn table_for<'a>(keys: &'a [&'a str]) -> Table<'a> {
        let mut table = Table::new(keys);
        for key in 0..keys.len() {
            table.put(key);
        }
        table
    }

    /// Every string of four blocks "Aa" or "BB": sixteen keys with one hash code.
    fn same_hash_keys() -> Vec<String> {
        (0..16u32)
            .map(|bits| {
                (0..4)
                    .map(|i| if bits >> i & 1 == 0 { "Aa" } else { "BB" })
                    .collect()
            })
            .collect()
    }

    /// The first `n` keys `prefix{i}` whose spread hash has `bits` under `mask`.
    fn keys_with_bits(prefix: &str, mask: i32, bits: i32, n: usize) -> Vec<String> {
        (0..)
            .map(|i| format!("{prefix}{i}"))
            .filter(|k| spread_hash(k) & mask == bits)
            .take(n)
            .collect()
    }

    #[test]
    fn eleven_colliding_keys_make_a_tree_bucket() {
        let keys = same_hash_keys();
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        // The 9th and 10th double the table instead (16 -> 32 -> 64), the 11th makes the tree.
        let ten = table_for(&keys[..10]);
        assert_eq!(ten.heads.len(), 64);
        assert!(!ten.trees.contains(&true));
        let eleven = table_for(&keys[..11]);
        assert_eq!(eleven.heads.len(), 64);
        assert!(eleven.trees.contains(&true));
        let mut order = java_hash_map_order(&keys);
        order.sort_unstable();
        assert_eq!(order, (0..16).collect::<Vec<_>>(), "every key exactly once");
    }

    #[test]
    fn doubling_splits_a_tree_into_trees_or_lists() {
        // Equal low six bits (bucket 17 up to 64 buckets), split at 128 by bit 64.
        let (low, high): (Vec<String>, Vec<String>) = keys_with_bits("m", 63, 17, 80)
            .into_iter()
            .partition(|k| spread_hash(k) & 64 == 0);
        let fillers: Vec<String> = (0..)
            .map(|i| format!("f{i}"))
            .filter(|k| spread_hash(k) & 63 != 17)
            .take(40)
            .collect();
        for (lows, highs, low_tree, high_tree) in [
            (10, 9, true, true),
            (12, 5, true, false),
            (6, 6, false, false),
        ] {
            let keys: Vec<&str> = low[..lows]
                .iter()
                .chain(&high[..highs])
                .chain(&fillers)
                .map(String::as_str)
                .collect();
            let table = table_for(&keys);
            assert_eq!(table.heads.len(), 128);
            assert_eq!(
                (table.trees[17], table.trees[17 + 64]),
                (low_tree, high_tree),
                "{lows}/{highs}"
            );
            let mut order = java_hash_map_order(&keys);
            order.sort_unstable();
            assert_eq!(order, (0..keys.len()).collect::<Vec<_>>());
        }
    }

    #[test]
    fn short_inputs_and_nested_tags() {
        assert!(java_hash_map_order(&[]).is_empty());
        assert_eq!(java_hash_map_order(&["only"]), [0]);
        let mut inner = NbtCompound::new();
        inner.insert("display", Nbt::Int(1));
        inner.insert("RepairCost", Nbt::Int(2));
        let mut root = NbtCompound::new();
        root.insert("list", Nbt::list(vec![Nbt::Compound(inner.clone())]));
        root.insert("tag", Nbt::Compound(inner));
        let ordered = in_java_order(&root);
        let Some(Nbt::Compound(tag)) = ordered.get("tag") else {
            panic!("tag");
        };
        assert_eq!(
            tag.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            ["RepairCost", "display"]
        );
        let Some(Nbt::List(list)) = ordered.get("list") else {
            panic!("list");
        };
        let Some(Nbt::Compound(first)) = list.iter().next() else {
            panic!("element");
        };
        assert_eq!(
            first.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            ["RepairCost", "display"]
        );
        assert_eq!(ordered, root, "the same tag, only reordered");
    }
}

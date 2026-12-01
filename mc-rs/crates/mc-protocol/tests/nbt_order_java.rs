//! NBT compound key order on the wire, against the real `NBTTagCompound`.
//!
//! Vanilla keeps a compound's tags in a `java.util.HashMap` and writes them in that map's
//! iteration order (java17 `nbt/NBTTagCompound.java:20, 23-25`; java18 `:17, 22-24`).
//! `javaref/NbtOrderRef.java` (run by `javaref/generate-nbt-order.ps1` once against each version's
//! classes) builds compounds with `setTag` in a known insertion order and writes each one twice: in
//! that insertion order, and as `CompressedStreamTools.write` writes it. After each compound comes
//! the real C10 frame carrying it, and a few C0E and C10 frames close the file. The client keeps a
//! compound in insertion order; every compound it sends must come out in Java's order, in both
//! versions.
//!
//! Vanilla's C08, C0E and C10 write a copy of the stack, and a copy can reorder a compound one of
//! whose buckets became a tree (`mc_protocol::nbt_order` explains): the `tree_*` cases are checked
//! as compounds (both writers) but not inside packets.

use std::collections::BTreeMap;

use mc_nbt::NbtCompound;
use mc_protocol::nbt_order::in_java_order;
use mc_protocol::play::{c2s, C2SPlay};
use mc_protocol::v5::{c2s as c5, nbt::write_compound_java17, C2SPlay5};
use mc_protocol::{ItemStack, PacketBuffer};

const REF17: &str = include_str!("../javaref/nbt_order_ref17.txt");
const REF18: &str = include_str!("../javaref/nbt_order_ref18.txt");

/// The compound cases built to hold a tree bucket at some point (here the only ones a copy
/// reorders).
fn holds_a_tree(name: &str) -> bool {
    name.starts_with("tree_")
}

struct Row<'a> {
    kind: &'a str,
    name: &'a str,
    insertion: Vec<u8>,
    java: Vec<u8>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("hex"))
        .collect()
}

fn rows(text: &str) -> Vec<Row<'_>> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .map(|line| {
            let cells: Vec<&str> = line.split('\t').collect();
            assert_eq!(cells.len(), 5, "{line}");
            Row {
                kind: cells[0],
                name: cells[1],
                insertion: unhex(cells[2]),
                java: unhex(cells[3]),
            }
        })
        .collect()
}

/// The compound in the insertion order NbtOrderRef built it in.
fn compound(bytes: &[u8]) -> NbtCompound {
    let (name, compound) = mc_nbt::read_compound(&mut &bytes[..]).expect("an NBT compound");
    assert!(name.is_empty());
    compound
}

/// Each compound case's tag (insertion order) and Java-written bytes, by name.
fn compound_cases<'a>(rows: &'a [Row<'a>]) -> BTreeMap<&'a str, (NbtCompound, &'a [u8])> {
    rows.iter()
        .filter(|r| r.kind == "nbt")
        .map(|r| (r.name, (compound(&r.insertion), r.java.as_slice())))
        .collect()
}

fn stack(item_id: i16, nbt: NbtCompound) -> ItemStack {
    ItemStack {
        item_id,
        count: 1,
        damage: 0,
        nbt: Some(nbt),
    }
}

fn frame47(packet: &C2SPlay) -> Vec<u8> {
    let mut buf = PacketBuffer::new();
    buf.write_varint(packet.id());
    packet.write(&mut buf);
    buf.finish_write().expect("encodable");
    buf.as_slice().to_vec()
}

fn frame5(packet: &C2SPlay5) -> Vec<u8> {
    let mut buf = PacketBuffer::new();
    buf.write_varint(packet.id());
    packet.write(&mut buf);
    buf.finish_write().expect("encodable");
    buf.as_slice().to_vec()
}

#[test]
fn both_versions_order_compounds_alike() {
    let (r17, r18) = (rows(REF17), rows(REF18));
    assert_eq!(r17.len(), r18.len());
    assert!(r17.len() > 100, "only {} rows", r17.len());
    for (a, b) in r17.iter().zip(&r18) {
        assert_eq!((a.kind, a.name), (b.kind, b.name));
        if a.kind == "nbt" {
            assert_eq!(
                (&a.insertion, &a.java),
                (&b.insertion, &b.java),
                "{}",
                a.name
            );
        }
    }
}

#[test]
fn protocol_5_nbt_is_written_in_javas_order() {
    let rows = rows(REF17);
    let cases = compound_cases(&rows);
    assert_eq!(cases.len(), 51);
    for (name, (tag, java)) in &cases {
        let ours = write_compound_java17(tag).expect("writable");
        assert_eq!(hex(&ours), hex(java), "{name}");
    }
}

#[test]
fn outbound_1_8_9_tags_are_written_in_javas_order() {
    let rows = rows(REF18);
    for (name, (tag, java)) in compound_cases(&rows) {
        let mut ours = Vec::new();
        mc_nbt::write_compound(&mut ours, "", &in_java_order(&tag)).expect("writable");
        assert_eq!(hex(&ours), hex(java), "{name}");
    }
}

#[test]
fn outbound_1_7_10_items_are_written_in_javas_order() {
    let rows = rows(REF17);
    let cases = compound_cases(&rows);
    let (mut packets, mut skipped) = (0, 0);
    for row in rows.iter().filter(|r| r.kind != "nbt") {
        let packet = match row.kind {
            "c10nbt" if holds_a_tree(row.name) => {
                skipped += 1;
                continue;
            }
            "c10nbt" => C2SPlay5::CreativeInventoryAction(c5::CreativeInventoryAction {
                slot_id: 36,
                stack: Some(stack(1, cases[row.name].0.clone())),
            }),
            "c0e" => C2SPlay5::ClickWindow(c5::ClickWindow {
                window_id: 1,
                slot_id: 2,
                used_button: 0,
                action_number: 7,
                mode: 0,
                clicked_item: Some(stack(276, compound(&row.insertion))),
            }),
            "c10" => C2SPlay5::CreativeInventoryAction(c5::CreativeInventoryAction {
                slot_id: 36,
                stack: Some(stack(387, compound(&row.insertion))),
            }),
            other => panic!("unknown case kind {other}"),
        };
        assert_eq!(hex(&frame5(&packet)), hex(&row.java), "{}", row.name);
        packets += 1;
    }
    assert_eq!((packets, skipped), (41 + 3, 10));
}

#[test]
fn outbound_1_8_9_items_are_written_in_javas_order() {
    let rows = rows(REF18);
    let cases = compound_cases(&rows);
    let (mut packets, mut skipped) = (0, 0);
    for row in rows.iter().filter(|r| r.kind != "nbt") {
        let packet = match row.kind {
            "c10nbt" if holds_a_tree(row.name) => {
                skipped += 1;
                continue;
            }
            "c10nbt" => C2SPlay::CreativeInventoryAction(c2s::CreativeInventoryAction {
                slot_id: 36,
                stack: Some(stack(1, cases[row.name].0.clone())),
            }),
            "c0e" => C2SPlay::ClickWindow(c2s::ClickWindow {
                window_id: 1,
                slot_id: 2,
                used_button: 0,
                action_number: 7,
                mode: 0,
                clicked_item: Some(stack(276, compound(&row.insertion))),
            }),
            "c10" => C2SPlay::CreativeInventoryAction(c2s::CreativeInventoryAction {
                slot_id: 36,
                stack: Some(stack(387, compound(&row.insertion))),
            }),
            other => panic!("unknown case kind {other}"),
        };
        assert_eq!(hex(&frame47(&packet)), hex(&row.java), "{}", row.name);
        packets += 1;
    }
    assert_eq!((packets, skipped), (41 + 3, 10));
}

/// Why the tree cases stay out of the packet checks: vanilla's C10 copies the stack, and the copy
/// reorders some of them (and none of the others).
#[test]
fn vanillas_stack_copy_reorders_only_tree_compounds() {
    let rows = rows(REF18);
    let cases = compound_cases(&rows);
    let mut reordered = Vec::new();
    for row in rows.iter().filter(|r| r.kind == "c10nbt") {
        // id 0x10, slot 36, stone x1, damage 0, then the tag as the uncopied compound writes it.
        let mut uncopied = vec![0x10, 0x00, 0x24, 0x00, 0x01, 0x01, 0x00, 0x00];
        uncopied.extend_from_slice(cases[row.name].1);
        if row.java != uncopied {
            reordered.push(row.name);
        }
    }
    assert!(!reordered.is_empty());
    assert!(
        reordered.iter().all(|name| holds_a_tree(name)),
        "{reordered:?}"
    );
}

//! [`Nbt::heap_bytes`] against what the allocator hands out (counted here, for this binary only):
//! the estimate a queue of decoded packets relies on must not be far below the truth.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use mc_nbt::{Nbt, NbtCompound};

struct Counting;

thread_local! {
    static LIVE: Cell<usize> = const { Cell::new(0) };
}

fn count(change: impl Fn(usize) -> usize) {
    let _ = LIVE.try_with(|live| live.set(change(live.get())));
}

// SAFETY: forwards every call to the system allocator unchanged; only counts on the side.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(|live| live.wrapping_add(layout.size()));
        // SAFETY: the caller's contract is passed through.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(|live| live.wrapping_sub(layout.size()));
        // SAFETY: as above.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// What `make`'s value holds on the heap, and its own estimate of it.
fn measured(make: impl FnOnce() -> Nbt) -> (usize, usize) {
    let before = LIVE.with(Cell::get);
    let value = make();
    let held = LIVE.with(Cell::get).wrapping_sub(before);
    (held, value.heap_bytes())
}

fn compound(entries: usize) -> Nbt {
    let mut compound = NbtCompound::new();
    for entry in 0..entries {
        compound.insert(format!("k{entry}"), Nbt::Byte(1));
    }
    Nbt::Compound(compound)
}

#[test]
fn the_estimate_is_close_to_what_is_allocated() {
    type Make = fn() -> Nbt;
    let cases: [(&str, Make); 8] = [
        ("a byte", || Nbt::Byte(1)),
        ("a text", || Nbt::String("x".repeat(100))),
        ("bytes", || Nbt::ByteArray(vec![0; 5_000])),
        ("ints", || Nbt::IntArray(vec![0; 5_000])),
        ("a list of bytes", || Nbt::list(vec![Nbt::Byte(0); 10_000])),
        ("a list of empty lists", || {
            Nbt::list((0..10_000).map(|_| Nbt::list(Vec::new())).collect())
        }),
        ("a list of small compounds", || {
            Nbt::list((0..2_000).map(|_| compound(1)).collect())
        }),
        ("a large compound", || compound(10_000)),
    ];
    for (what, make) in cases {
        let (held, estimate) = measured(make);
        // Never far below; above, the allocator's own overhead, which is not counted here.
        assert!(
            estimate * 10 >= held * 9 && estimate <= held * 2 + 64,
            "{what}: {held} bytes held, estimated {estimate}"
        );
    }
}

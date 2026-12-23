//! What says of itself that it can run in an audio callback must not ask for memory there: this
//! program counts every time its thread does.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use mc_voice::acoustics::{Echo, Muffle, Room, Walls};

struct Counting;

thread_local! {
    static CALLS: Cell<u32> = const { Cell::new(0) };
}

fn count() {
    let _ = CALLS.try_with(|calls| calls.set(calls.get() + 1));
}

// SAFETY: forwards every call to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller's contract is passed through.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: as above.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        // SAFETY: as above.
        unsafe { System.realloc(block, layout, size) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        count();
        // SAFETY: as above.
        unsafe { System.dealloc(block, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// How often `run` asks for memory or gives some back.
fn calls(run: impl FnOnce()) -> u32 {
    let before = CALLS.with(Cell::get);
    run();
    CALLS.with(Cell::get) - before
}

#[test]
fn the_echo_and_the_walls_for_any_sound_never_allocate() {
    let counted = calls(|| drop(std::hint::black_box(vec![1u8; 100])));
    assert_eq!(counted, 2, "the counter counts");

    let rooms = [
        Room {
            decay: [2.4, 1.9, 1.1],
            size: 8.0,
            nearest: 5.0,
            strength: 1.0,
        },
        Room {
            decay: [0.4, 0.3, 0.2],
            size: 2.5,
            nearest: 1.0,
            strength: 0.8,
        },
    ];
    let mut echo = Echo::new(44_100);
    let mut muffle = Muffle::new(44_100);
    let mut slept = 0;
    let counted = calls(|| {
        for round in 0..1200 {
            // Another room now and then, and pauses that are long enough to fall asleep in.
            echo.set_room(&rooms[round / 50 % 2]);
            let dry = [if round % 600 < 200 { 0.3 } else { 0.0 }; 1024];
            let mut out = [[0.0; 2]; 1024];
            let length = 1 + round * 37 % 1024;
            echo.process(&dry[..length], &mut out[..length]);
            slept += u32::from(echo.is_silent());
            let gain = if round % 80 < 40 { 1.0 } else { 0.1 };
            muffle.process(&mut out[..length], Walls { gain: [gain; 3] });
            std::hint::black_box(&out);
        }
        echo.clear();
        muffle.reset(Walls::NONE);
    });
    assert_eq!(counted, 0);
    assert!(slept > 0, "it never slept");
}

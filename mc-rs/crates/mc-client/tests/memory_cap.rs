//! The memory limit's cap on the real operating system, with the allocator that the game uses.
//!
//! Every scenario runs in a process of its own (this test binary started again), because a process
//! cannot leave its job again and some of them end by running out of memory on purpose. They need
//! about half a gigabyte for a moment.

#![cfg(all(windows, feature = "mimalloc"))]

use std::process::{Command, Output, Stdio};
use std::time::Duration;

use mc_render::memory_limit::cap::{self, Woken};
use mc_render::memory_limit::MIB;
use mc_render::w21_mb;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Names the scenario for the process that plays it.
const SCENARIO: &str = "MC_MEMORY_CAP_SCENARIO";

/// `memory allocation of N bytes failed`, then an abort: how Rust ends a process whose allocation
/// was refused.
const ABORTED: i32 = 0xC000_0409_u32 as i32;
/// Now and then the abort does not get that far: Windows refuses the thread its next page of stack
/// too, and ends the process for that.
const NO_STACK: i32 = 0xC000_00FD_u32 as i32;

fn committed() -> u64 {
    w21_mb::process_memory()
        .expect("Windows says what this process has committed")
        .private
}

/// Take `megabytes` from the game's allocator in blocks of one, and use them.
fn take(megabytes: usize) -> Vec<Vec<u8>> {
    (0..megabytes).map(|_| vec![1_u8; 1 << 20]).collect()
}

/// Take up to `megabytes` past the allocator; how many the system gave.
fn take_outside(megabytes: usize) -> usize {
    (0..megabytes)
        .take_while(|_| cap::take_outside_the_allocator(1 << 20))
        .count()
}

/// Play `scenario` in a process of its own.
fn play(scenario: &str) -> Output {
    Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", "scenario", "--ignored", "--nocapture"])
        .env(SCENARIO, scenario)
        .stdin(Stdio::null())
        .output()
        .expect("the scenario starts")
}

fn plays_to_the_end(scenario: &str) {
    let output = play(scenario);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("played to the end"),
        "{scenario}: {:?}\n{text}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The part of the test that runs in a process of its own.
#[test]
#[ignore = "started by the tests below"]
fn scenario() {
    let Ok(scenario) = std::env::var(SCENARIO) else {
        return;
    };
    cap::install().expect("this process may join a job");
    match scenario.as_str() {
        "ours" => ours(),
        "outside" => outside(),
        "beyond" => beyond(),
        "far" => far_away(),
        "children" => children(),
        "moved" => moved(),
        other => panic!("no scenario {other}"),
    }
    println!("played to the end");
}

/// A leak from the game's own allocator runs into the cap: nothing fails, because the refused
/// allocation raises the cap by its reserve and is tried again, and the watch thread is told.
fn ours() {
    cap::set(Some(committed() + 100 * MIB), 200 * MIB);
    let first = cap::current().expect("a cap");
    assert!(!cap::raised());
    let held = take(180);
    assert!(cap::raised(), "the allocator raised it");
    assert_eq!(cap::current(), Some(first + 200 * MIB));
    assert!(committed() > first, "past the first cap");
    // The job's message or the allocator's own call, whichever is read first.
    assert_ne!(cap::wait(Duration::from_secs(5)), Woken::Time);
    drop(held);
    // Memory that is free again: the cap goes back down.
    w21_mb::collect_on_thread();
    cap::set(Some(first), 200 * MIB);
    assert!(!cap::raised());
    assert_eq!(cap::current(), Some(first));
}

/// A leak past the game's allocator, as a driver's would be: the system refuses it at the cap and
/// nobody else; the watch thread hears about it and raises the cap, once. Windows reports only the
/// first refusal: from then on the watch thread goes by its own looks.
fn outside() {
    cap::set(Some(committed() + 60 * MIB), 60 * MIB);
    let given = take_outside(200);
    assert!((40..=64).contains(&given), "{given} MB given");
    assert!(!cap::raised(), "that is the watch thread's part");
    assert_eq!(cap::wait(Duration::from_secs(5)), Woken::CapHit);
    let at = cap::current().expect("a cap");
    cap::raise_from(at, 60 * MIB);
    assert!(cap::raised());
    let more = take_outside(200);
    assert!((40..=64).contains(&more), "{more} MB more given");
    assert!(cap::raise(), "raised already: it stays where it is");
    assert_eq!(cap::current(), Some(at + 60 * MIB));
}

/// Beyond the raised cap there is nothing left: the game ends, and the PC does not.
fn beyond() {
    cap::set(Some(committed() + 60 * MIB), 60 * MIB);
    let held = take(400);
    println!("{} blocks, which the cap does not allow", held.len());
}

/// Far from the cap nothing happens, however often everything free is given back: leaving a world
/// asks the allocator for that, and so does every thread that ends.
fn far_away() {
    cap::set(Some(committed() + 400 * MIB), 100 * MIB);
    let at = cap::current();
    for _ in 0..3 {
        drop(take(50));
        w21_mb::collect_on_thread();
        std::thread::spawn(|| drop(take(20)))
            .join()
            .expect("the thread ends");
    }
    assert!(!cap::raised());
    assert_eq!(cap::current(), at);
    assert_eq!(cap::wait(Duration::from_millis(50)), Woken::Time);
    cap::wake();
    assert_eq!(cap::wait(Duration::from_secs(5)), Woken::Called);
}

/// A program the game starts is not in its job: the updater and a restarted game may use what they
/// like.
fn children() {
    cap::set(Some(committed() + 60 * MIB), 60 * MIB);
    let child = play("moved");
    assert!(child.status.success(), "{child:?}");
}

/// Without a cap there is none, and one that lies below what is in use only refuses more.
fn moved() {
    cap::set(None, 0);
    assert_eq!(cap::current(), None);
    assert!(!cap::raise(), "nothing to raise");
    let held = take(150);
    cap::set(Some(committed() - 50 * MIB), 10 * MIB);
    assert_eq!(take_outside(1), 0, "nothing more is given");
    cap::set(None, 0);
    assert_eq!(take_outside(20), 20);
    drop(held);
}

#[test]
fn a_leak_of_the_games_own_gets_the_reserve() {
    plays_to_the_end("ours");
}

#[test]
fn a_leak_past_the_allocator_is_refused_and_reported() {
    plays_to_the_end("outside");
}

#[test]
fn past_the_reserve_the_process_ends() {
    let output = play("beyond");
    let errors = String::from_utf8_lossy(&output.stderr);
    let code = output.status.code();
    assert!(
        code == Some(ABORTED) || code == Some(NO_STACK),
        "{code:?}: {errors}"
    );
    assert!(errors.contains("memory allocation of 1048576 bytes failed"));
}

#[test]
fn far_from_the_cap_nothing_happens() {
    plays_to_the_end("far");
}

#[test]
fn a_started_program_is_not_capped() {
    plays_to_the_end("children");
}

#[test]
fn the_cap_can_move_and_go() {
    plays_to_the_end("moved");
}

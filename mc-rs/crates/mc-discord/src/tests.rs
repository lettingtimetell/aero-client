//! The presence end to end against the mock Discord ([`crate::mock`]): a real named pipe (a Unix
//! socket on Linux and macOS) under a name Discord never uses, so these tests never reach a
//! Discord app on the machine that runs them (`Endpoint::discord` panics in tests).

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::activity::{Look, DEFAULT_LARGE_IMAGE};
use crate::frame::{OP_FRAME, OP_HANDSHAKE, OP_PONG};
use crate::mock::{MockDiscord, Script, Seen};
use crate::pipe::Endpoint;
use crate::worker::{Timing, COUNT_PASSES_FOR_TEST, PANIC_FOR_TEST, PASSES_FOR_TEST};
use crate::{Presence, Status, DEFAULT_APP_ID};

/// Fast clocks, and no rate limit to speak of.
const FAST: Timing = Timing {
    retry: Duration::from_millis(20),
    backoff_max: Duration::from_millis(160),
    poll: Duration::from_millis(20),
    reply: Duration::from_secs(3),
    clear_reply: Duration::from_secs(3),
    burst: 100,
    window: Duration::from_secs(1),
};

/// Long enough for anything that should happen to happen, on a busy machine.
const PATIENCE: Duration = Duration::from_secs(10);

fn look() -> Look {
    Look {
        app_id: DEFAULT_APP_ID.to_owned(),
        large_image: DEFAULT_LARGE_IMAGE.to_owned(),
        start_ms: Some(1_764_370_000_000),
    }
}

/// The frames of op `op`, as (connection, JSON).
fn frames(seen: &[Seen], op: u32) -> Vec<(usize, Value)> {
    seen.iter()
        .filter_map(|seen| match seen {
            Seen::Frame {
                conn,
                op: frame_op,
                json,
                ..
            } if *frame_op == op => Some((*conn, json.clone())),
            _ => None,
        })
        .collect()
}

/// The `SET_ACTIVITY` commands, as (connection, the state line or `None` for a clear).
fn activities(seen: &[Seen]) -> Vec<(usize, Option<String>)> {
    frames(seen, OP_FRAME)
        .into_iter()
        .filter(|(_, json)| json["cmd"] == "SET_ACTIVITY")
        .map(|(conn, json)| {
            let state = json["args"]
                .get("activity")
                .map(|activity| activity["state"].as_str().expect("a state").to_owned());
            (conn, state)
        })
        .collect()
}

fn connections(seen: &[Seen]) -> usize {
    seen.iter()
        .filter(|seen| matches!(seen, Seen::Connected(_)))
        .count()
}

fn closed(seen: &[Seen], conn: usize) -> bool {
    seen.contains(&Seen::Closed(conn))
}

fn some(state: &str) -> Option<String> {
    Some(state.to_owned())
}

/// The whole conversation, in order: the handshake (version 1, the application id), the
/// activity for the first status with this process's id, a changed status, nothing for a status
/// Discord already shows, and on stop the clear (no activity) and the pipe closed.
#[test]
fn handshake_activity_change_and_clear_reach_discord_in_order() {
    let mock = MockDiscord::start(Script::default());
    let presence = Presence::start(look(), mock.endpoint(), FAST, Status::Menus).expect("thread");
    let seen = mock.wait_for("the first activity", PATIENCE, |seen| {
        activities(seen).len() == 1
    });
    assert_eq!(seen[0], Seen::Connected(1));
    assert_eq!(
        frames(&seen, OP_HANDSHAKE),
        [(1, json!({ "v": 1, "client_id": "1576376946198188084" }))]
    );
    let first = &frames(&seen, OP_FRAME)[0].1;
    assert_eq!(first["args"]["pid"], json!(std::process::id()));
    assert_eq!(first["args"]["activity"]["state"], "In the menus");
    assert_eq!(
        first["args"]["activity"]["assets"]["large_image"],
        "aero_logo"
    );
    assert!(first["nonce"].is_string());

    presence.set(Status::InGame);
    let seen = mock.wait_for("the changed status", PATIENCE, |seen| {
        activities(seen).len() == 2
    });
    assert_eq!(activities(&seen)[1], (1, some("In game")));

    // The same status again: Discord shows it already, so nothing is sent.
    presence.set(Status::InGame);
    presence.set(Status::InGame);
    std::thread::sleep(FAST.poll * 10);
    assert_eq!(activities(&mock.seen()).len(), 2, "{:#?}", mock.seen());

    assert!(presence.stop(PATIENCE), "the thread ends");
    let seen = mock.wait_for("the close", PATIENCE, |seen| closed(seen, 1));
    assert_eq!(
        activities(&seen),
        [(1, some("In the menus")), (1, some("In game")), (1, None)],
        "the clear comes last"
    );
    assert_eq!(
        frames(&seen, OP_FRAME).last().expect("the clear").1["args"],
        json!({ "pid": std::process::id() })
    );
    assert_eq!(connections(&seen), 1);
}

/// With no Discord, the presence keeps quiet (no pipe, nothing to see); when Discord starts it
/// connects and shows the status it has then. Dropping the handle (the mod switched off) clears
/// the activity at once.
#[test]
fn quiet_without_discord_then_connects_when_it_starts_and_a_drop_clears() {
    let prefix = MockDiscord::unique_prefix();
    let presence = Presence::start(
        look(),
        Endpoint::test(prefix.clone(), 3),
        FAST,
        Status::InGame,
    )
    .expect("thread");
    // Several tries at 20 ms find no pipe.
    std::thread::sleep(Duration::from_millis(200));
    let mock = MockDiscord::start_at(prefix, Script::default());
    let seen = mock.wait_for("the activity once Discord is up", PATIENCE, |seen| {
        !activities(seen).is_empty()
    });
    assert_eq!(activities(&seen), [(1, some("In game"))]);
    assert_eq!(frames(&seen, OP_HANDSHAKE).len(), 1);

    drop(presence);
    let seen = mock.wait_for("the clear and the close", PATIENCE, |seen| closed(seen, 1));
    assert_eq!(activities(&seen), [(1, some("In game")), (1, None)]);
}

/// Discord quitting closes the pipe. The presence notices, finds no Discord for a while, and when
/// Discord is back shows the status of now, changed while it was away: a new handshake, then that
/// status first (the one Discord showed before is not sent again).
#[test]
fn after_discord_quits_and_comes_back_the_new_status_is_shown() {
    let prefix = MockDiscord::unique_prefix();
    let first = MockDiscord::start_at(prefix.clone(), Script::default());
    let presence = Presence::start(
        look(),
        Endpoint::test(prefix.clone(), 3),
        FAST,
        Status::Menus,
    )
    .expect("thread");
    first.wait_for("the first activity", PATIENCE, |seen| {
        activities(seen).len() == 1
    });
    drop(first);
    presence.set(Status::Replay);
    std::thread::sleep(Duration::from_millis(200));
    let second = MockDiscord::start_at(prefix, Script::default());
    let seen = second.wait_for("the activity after the restart", PATIENCE, |seen| {
        !activities(seen).is_empty()
    });
    assert_eq!(frames(&seen, OP_HANDSHAKE).len(), 1, "a new handshake");
    assert_eq!(activities(&seen), [(1, some("Watching a replay"))]);
    assert!(presence.stop(PATIENCE));
    let seen = second.wait_for("the close", PATIENCE, |seen| closed(seen, 1));
    assert_eq!(activities(&seen).last(), Some(&(1, None)));
}

/// Discord ending the connection while it keeps running: the presence connects again and shows
/// its status again on the new connection.
#[test]
fn a_connection_discord_ends_is_made_again_with_the_status_shown_again() {
    let mock = MockDiscord::start(Script::default());
    let presence = Presence::start(look(), mock.endpoint(), FAST, Status::InGame).expect("thread");
    mock.wait_for("the first activity", PATIENCE, |seen| {
        activities(seen).len() == 1
    });
    mock.hang_up();
    let seen = mock.wait_for("the second connection's activity", PATIENCE, |seen| {
        activities(seen).iter().any(|(conn, _)| *conn == 2)
    });
    assert!(closed(&seen, 1));
    assert_eq!(
        frames(&seen, OP_HANDSHAKE)
            .iter()
            .map(|(conn, _)| *conn)
            .collect::<Vec<_>>(),
        [1, 2],
        "a new handshake"
    );
    assert_eq!(
        activities(&seen),
        [(1, some("In game")), (2, some("In game"))]
    );
    assert!(presence.stop(PATIENCE));
    let seen = mock.wait_for("the close", PATIENCE, |seen| closed(seen, 2));
    assert_eq!(activities(&seen).last(), Some(&(2, None)));
}

/// A Discord that refuses the handshake (an unknown application) gets no activity, and is asked
/// again later and later: about 6 tries in a second with the wait doubling from 20 ms, where a
/// fixed 20 ms would make about 50.
#[test]
fn a_refused_handshake_is_retried_later_and_later() {
    let mock = MockDiscord::start(Script {
        refuse: true,
        ..Script::default()
    });
    let timing = Timing {
        backoff_max: Duration::from_secs(5),
        ..FAST
    };
    let presence =
        Presence::start(look(), mock.endpoint(), timing, Status::InGame).expect("thread");
    mock.wait_for("a second try", PATIENCE, |seen| connections(seen) >= 2);
    std::thread::sleep(Duration::from_secs(1));
    let seen = mock.seen();
    let tries = connections(&seen);
    assert!((2..=8).contains(&tries), "{tries} tries in about a second");
    assert!(activities(&seen).is_empty(), "nothing after a refusal");
    assert!(presence.stop(PATIENCE));
}

/// Discord's `PING` gets a `PONG` with the same body.
#[test]
fn a_ping_is_answered_with_its_own_body() {
    let mock = MockDiscord::start(Script {
        ping: true,
        ..Script::default()
    });
    let presence = Presence::start(look(), mock.endpoint(), FAST, Status::Menus).expect("thread");
    let seen = mock.wait_for("the pong", PATIENCE, |seen| {
        !frames(seen, OP_PONG).is_empty()
    });
    assert_eq!(frames(&seen, OP_PONG), [(1, json!({ "ping": 7 }))]);
    mock.wait_for("the activity", PATIENCE, |seen| activities(seen).len() == 1);
    assert!(presence.stop(PATIENCE));
}

/// A Discord that never answers is given up on after the reply time and tried again.
#[test]
fn a_silent_discord_is_given_up_on_and_tried_again() {
    let mock = MockDiscord::start(Script {
        silent: true,
        ..Script::default()
    });
    let timing = Timing {
        reply: Duration::from_millis(100),
        ..FAST
    };
    let presence = Presence::start(look(), mock.endpoint(), timing, Status::Menus).expect("thread");
    let seen = mock.wait_for("a second connection", PATIENCE, |seen| {
        connections(seen) >= 2
    });
    assert!(closed(&seen, 1), "the first one was closed");
    assert!(activities(&seen).is_empty(), "no READY, no activity");
    // A stop while Discord is silent still ends the thread in time.
    let started = Instant::now();
    assert!(presence.stop(PATIENCE));
    assert!(started.elapsed() < PATIENCE);
}

/// Beyond the rate window (here 2 updates in 600 ms) an update waits, and only the newest status
/// is sent when the window opens: the ones in between never are.
#[test]
fn updates_beyond_the_rate_window_wait_and_the_newest_wins() {
    let mock = MockDiscord::start(Script::default());
    let timing = Timing {
        burst: 2,
        window: Duration::from_millis(600),
        ..FAST
    };
    let presence = Presence::start(look(), mock.endpoint(), timing, Status::Menus).expect("thread");
    mock.wait_for("the first activity", PATIENCE, |seen| {
        activities(seen).len() == 1
    });
    presence.set(Status::InGame);
    mock.wait_for("the second activity", PATIENCE, |seen| {
        activities(seen).len() == 2
    });
    presence.set(Status::Replay);
    presence.set(Status::Menus);
    let seen = mock.wait_for("the third activity", PATIENCE, |seen| {
        activities(seen).len() == 3
    });
    assert_eq!(
        activities(&seen),
        [
            (1, some("In the menus")),
            (1, some("In game")),
            (1, some("In the menus"))
        ]
    );
    let times: Vec<Instant> = seen
        .iter()
        .filter_map(|seen| match seen {
            Seen::Frame {
                op: OP_FRAME, at, ..
            } => Some(*at),
            _ => None,
        })
        .collect();
    assert!(
        times[2].duration_since(times[0]) >= Duration::from_millis(400),
        "the third waited for the window: {:?}",
        times[2].duration_since(times[0])
    );
    assert!(presence.stop(PATIENCE));
}

/// The times of the `SET_ACTIVITY` commands, as the mock read them.
fn activity_times(seen: &[Seen]) -> Vec<Instant> {
    seen.iter()
        .filter_map(|seen| match seen {
            Seen::Frame { op, json, at, .. }
                if *op == OP_FRAME && json["cmd"] == "SET_ACTIVITY" =>
            {
                Some(*at)
            }
            _ => None,
        })
        .collect()
}

/// `stop` waits for the thread: when it says the thread finished, the clear is already in
/// Discord's hands. Against a Discord that never answers, it gives up at its limit instead.
#[test]
fn stop_waits_for_the_clear_and_gives_up_at_its_limit() {
    let mock = MockDiscord::start(Script::default());
    let presence = Presence::start(look(), mock.endpoint(), FAST, Status::Menus).expect("thread");
    mock.wait_for("the activity", PATIENCE, |seen| activities(seen).len() == 1);
    assert!(presence.stop(PATIENCE));
    assert_eq!(
        activities(&mock.seen()).last(),
        Some(&(1, None)),
        "the clear reached Discord before stop returned"
    );

    let silent = MockDiscord::start(Script {
        silent: true,
        ..Script::default()
    });
    let timing = Timing {
        reply: Duration::from_secs(3),
        ..FAST
    };
    let presence =
        Presence::start(look(), silent.endpoint(), timing, Status::Menus).expect("thread");
    silent.wait_for("the handshake", PATIENCE, |seen| {
        !frames(seen, OP_HANDSHAKE).is_empty()
    });
    let started = Instant::now();
    assert!(
        !presence.stop(Duration::from_millis(100)),
        "the thread still waits for Discord's READY"
    );
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(100) && took < Duration::from_secs(2),
        "{took:?}"
    );
}

/// Statuses that queue up while the thread waits for Discord are taken together: only the
/// newest is sent.
#[test]
fn queued_statuses_are_taken_together_and_only_the_newest_is_sent() {
    let mock = MockDiscord::start(Script {
        hold_answers: true,
        ..Script::default()
    });
    let presence = Presence::start(look(), mock.endpoint(), FAST, Status::Menus).expect("thread");
    mock.wait_for("the first activity", PATIENCE, |seen| {
        activities(seen).len() == 1
    });
    // The mock holds its answer, so the thread is still waiting: all of these queue up.
    for status in [
        Status::Replay,
        Status::InGame,
        Status::Replay,
        Status::InGame,
    ] {
        presence.set(status);
    }
    mock.release();
    let seen = mock.wait_for("the second activity", PATIENCE, |seen| {
        activities(seen).len() == 2
    });
    assert_eq!(
        activities(&seen),
        [(1, some("In the menus")), (1, some("In game"))]
    );
    assert!(presence.stop(PATIENCE));
    assert_eq!(
        activities(&mock.seen()),
        [(1, some("In the menus")), (1, some("In game")), (1, None)],
        "nothing in between, then the clear"
    );
}

/// A switch-off (or a stop) that comes while the thread waits for Discord's READY is taken
/// before anything is sent: the activity never shows, not even for a moment.
#[test]
fn a_switch_off_or_a_stop_during_the_handshake_sends_nothing() {
    let mock = MockDiscord::start(Script {
        ready_delay: Duration::from_millis(300),
        ..Script::default()
    });
    let presence = Presence::start(look(), mock.endpoint(), FAST, Status::Menus).expect("thread");
    mock.wait_for("the handshake", PATIENCE, |seen| {
        !frames(seen, OP_HANDSHAKE).is_empty()
    });
    presence.hide();
    mock.wait_for("the close", PATIENCE, |seen| closed(seen, 1));
    assert!(activities(&mock.seen()).is_empty(), "{:#?}", mock.seen());

    presence.set(Status::InGame);
    mock.wait_for("the second handshake", PATIENCE, |seen| {
        frames(seen, OP_HANDSHAKE).len() == 2
    });
    assert!(presence.stop(PATIENCE));
    mock.wait_for("the second close", PATIENCE, |seen| closed(seen, 2));
    assert!(activities(&mock.seen()).is_empty(), "{:#?}", mock.seen());
}

/// Once Discord takes an update, a later failure starts the waits from the shortest again:
/// after six refused handshakes (waits growing to 640 ms here) and a good session, a dropped
/// connection is tried again within the shortest wait, not 1.28 s later.
#[test]
fn after_discord_takes_an_update_the_waits_start_from_the_shortest() {
    let mock = MockDiscord::start(Script {
        refuse_first: 6,
        ..Script::default()
    });
    let timing = Timing {
        backoff_max: Duration::from_secs(5),
        ..FAST
    };
    let presence =
        Presence::start(look(), mock.endpoint(), timing, Status::InGame).expect("thread");
    mock.wait_for("the activity after six refusals", PATIENCE, |seen| {
        activities(seen).iter().any(|(conn, _)| *conn == 7)
    });
    mock.hang_up();
    mock.wait_for("the hang-up", PATIENCE, |seen| closed(seen, 7));
    let dropped = Instant::now();
    mock.wait_for("the next connection", PATIENCE, |seen| {
        seen.contains(&Seen::Connected(8))
    });
    let again = dropped.elapsed();
    assert!(
        again < Duration::from_millis(600),
        "tried again after {again:?}"
    );
    assert!(presence.stop(PATIENCE));
}

/// A hidden thread has no timer: it sleeps until the game says something, with no pass of its
/// loop in between.
#[test]
fn a_hidden_thread_has_no_timer() {
    let mock = MockDiscord::start(Script::default());
    let counted = Look {
        app_id: COUNT_PASSES_FOR_TEST.to_owned(),
        ..look()
    };
    let presence = Presence::start(counted, mock.endpoint(), FAST, Status::Menus).expect("thread");
    mock.wait_for("the activity", PATIENCE, |seen| activities(seen).len() == 1);
    presence.hide();
    mock.wait_for("the clear and the close", PATIENCE, |seen| closed(seen, 1));
    std::thread::sleep(Duration::from_millis(100));
    let before = PASSES_FOR_TEST.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(1));
    let after = PASSES_FOR_TEST.load(Ordering::SeqCst);
    assert_eq!(after - before, 0, "passes while hidden");
    presence.set(Status::InGame);
    mock.wait_for("the activity again", PATIENCE, |seen| {
        activities(seen).iter().any(|(conn, _)| *conn == 2)
    });
    assert!(
        PASSES_FOR_TEST.load(Ordering::SeqCst) > after,
        "awake again"
    );
    assert!(presence.stop(PATIENCE));
}

/// An answer counts only with its command's nonce: an event and an answer to another command
/// that come first are passed over, so the clear (and the stop) wait for the real answer, which
/// this Discord sends 300 ms later.
#[test]
fn only_the_answer_with_the_commands_nonce_counts() {
    let mock = MockDiscord::start(Script {
        stale_first: true,
        answer_delay: Duration::from_millis(300),
        ..Script::default()
    });
    let presence = Presence::start(look(), mock.endpoint(), FAST, Status::Menus).expect("thread");
    mock.wait_for("the first activity", PATIENCE, |seen| {
        activities(seen).len() == 1
    });
    let started = Instant::now();
    assert!(presence.stop(PATIENCE));
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(250), "{took:?}");
    assert_eq!(activities(&mock.seen()).last(), Some(&(1, None)));
}

/// A server that takes the handshake but drops every update (a program in Discord's place, say)
/// is tried later and later, as a refusing one is: about 6 tries in a second, not 50.
#[test]
fn a_server_that_drops_every_update_is_tried_later_and_later() {
    let mock = MockDiscord::start(Script {
        drop_activity: true,
        ..Script::default()
    });
    let timing = Timing {
        backoff_max: Duration::from_secs(5),
        ..FAST
    };
    let presence =
        Presence::start(look(), mock.endpoint(), timing, Status::InGame).expect("thread");
    mock.wait_for("a second try", PATIENCE, |seen| connections(seen) >= 2);
    std::thread::sleep(Duration::from_secs(1));
    let tries = connections(&mock.seen());
    assert!((2..=8).contains(&tries), "{tries} tries in about a second");
    assert!(presence.stop(PATIENCE));
}

/// A panic on the presence's thread is contained there: the thread ends cleanly (the client's
/// panic hook would otherwise take it for the game's crash).
#[test]
fn a_panic_in_the_thread_ends_the_presence_not_the_game() {
    let failing = Look {
        app_id: PANIC_FOR_TEST.to_owned(),
        ..look()
    };
    let endpoint = Endpoint::test(MockDiscord::unique_prefix(), 1);
    let mut presence = Presence::start(failing, endpoint, FAST, Status::Menus).expect("thread");
    assert!(presence.join_for_test().is_ok(), "the panic was contained");
}

/// Off takes the activity down and closes the pipe; the same thread then waits with no
/// connection, and on again connects anew and shows the status of the moment.
#[test]
fn hide_clears_and_closes_and_a_later_status_connects_again() {
    let mock = MockDiscord::start(Script::default());
    let presence = Presence::start(look(), mock.endpoint(), FAST, Status::Menus).expect("thread");
    mock.wait_for("the activity", PATIENCE, |seen| activities(seen).len() == 1);
    presence.hide();
    let seen = mock.wait_for("the clear and the close", PATIENCE, |seen| closed(seen, 1));
    assert_eq!(activities(&seen), [(1, some("In the menus")), (1, None)]);
    std::thread::sleep(FAST.retry * 10);
    assert_eq!(connections(&mock.seen()), 1, "hidden: no new connection");
    presence.set(Status::InGame);
    let seen = mock.wait_for("the activity on a new connection", PATIENCE, |seen| {
        activities(seen).iter().any(|(conn, _)| *conn == 2)
    });
    assert_eq!(activities(&seen).last(), Some(&(2, some("In game"))));
    assert!(presence.stop(PATIENCE));
}

/// Switching off and on stays within Discord's update limit (here 2 in 600 ms): the clear
/// counts, so the next status waits for the window.
#[test]
fn switching_off_and_on_keeps_within_the_update_limit() {
    let mock = MockDiscord::start(Script::default());
    let timing = Timing {
        burst: 2,
        window: Duration::from_millis(600),
        ..FAST
    };
    let presence = Presence::start(look(), mock.endpoint(), timing, Status::Menus).expect("thread");
    mock.wait_for("the activity", PATIENCE, |seen| activities(seen).len() == 1);
    presence.hide();
    mock.wait_for("the clear and the close", PATIENCE, |seen| closed(seen, 1));
    presence.set(Status::InGame);
    let seen = mock.wait_for("the activity after the switch", PATIENCE, |seen| {
        activities(seen).len() == 3
    });
    let times = activity_times(&seen);
    assert!(
        times[2].duration_since(times[0]) >= Duration::from_millis(400),
        "the third waited for the window: {:?}",
        times[2].duration_since(times[0])
    );
    assert!(presence.stop(PATIENCE));
}

/// The pipe is opened for identification only: whoever serves it (Discord, or a program that took
/// its name) may learn who the player is, but never act as them. (Windows: a Unix socket gives
/// its server no way to act as the client.)
#[cfg(windows)]
#[test]
fn the_pipe_lets_its_server_identify_the_player_never_act_as_them() {
    let mock = MockDiscord::start(Script {
        check_level: true,
        ..Script::default()
    });
    let presence = Presence::start(look(), mock.endpoint(), FAST, Status::Menus).expect("thread");
    let seen = mock.wait_for("the client's level", PATIENCE, |seen| {
        seen.iter().any(|seen| matches!(seen, Seen::Level(..)))
    });
    assert!(
        seen.contains(&Seen::Level(1, 1)),
        "SecurityIdentification (1): {seen:#?}"
    );
    assert!(presence.stop(PATIENCE));
}

//! The limits of the connection task and of a frame's drain.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mc_protocol::connection::Connection;
use mc_protocol::packet::Packet as _;
use mc_protocol::play::{c2s, s2c, C2SPlay, S2CPlay};
use mc_protocol::PacketBuffer;

use super::backlog::MAX_BYTES;
use super::capture::CaptureSink;
use super::task::{play_loop, READ_TIMEOUT};
use super::{DisconnectReason, NetHandle, ToGame};
use crate::session::{JoinSettings, Session};

/// A play pump over an in-memory pipe of `pipe` bytes, with compression on, that waits `budget`
/// for a write and reads on until `limit` bytes wait for the game: the game's handle, the server's
/// end and the running task.
fn pump(
    pipe: usize,
    budget: Duration,
    limit: usize,
) -> (
    NetHandle,
    Connection<tokio::io::DuplexStream>,
    tokio::task::JoinHandle<DisconnectReason>,
) {
    let (client, server) = tokio::io::duplex(pipe);
    let (mut handle, to_game, immediate, from_game) = NetHandle::new_live_pair();
    let backlog = handle.limit_backlog(limit);
    let mut client = Connection::new(client);
    let mut server = Connection::new(server);
    client.set_compression_threshold(256);
    server.set_compression_threshold(256);
    let (reader, writer) = client.split();
    let task = tokio::spawn(async move {
        // Nothing reports reads here: the read timeout counts from the start.
        let (_activity, activity) = tokio::sync::mpsc::unbounded_channel();
        play_loop(
            reader,
            writer,
            &to_game,
            &immediate,
            from_game,
            activity,
            budget,
            &backlog,
            &mut CaptureSink::disabled(),
        )
        .await
    });
    (handle, server, task)
}

/// A plugin message of `bytes` zeros.
fn plugin_message(bytes: usize) -> PacketBuffer {
    let mut payload = PacketBuffer::new();
    payload.write_varint(s2c::PluginMessage::ID);
    S2CPlay::PluginMessage(s2c::PluginMessage {
        channel: "a".to_owned(),
        data: vec![0; bytes],
    })
    .write(&mut payload);
    payload
}

/// While the game applies nothing, the packets waiting for it hold a bounded amount of memory:
/// the task leaves the rest on the socket, and goes on once the game catches up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packets_waiting_for_the_game_hold_a_bounded_amount_of_memory() {
    const PACKETS: usize = 200;
    const EACH: usize = 1 << 20;
    const LIMIT: usize = 8 << 20;
    let (mut handle, mut server, task) = pump(1 << 14, READ_TIMEOUT, LIMIT);
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&sent);
    let sender = tokio::spawn(async move {
        let payload = plugin_message(EACH);
        for _ in 0..PACKETS {
            server.send_payload(payload.as_slice()).await.expect("send");
            count.fetch_add(1, Ordering::SeqCst);
        }
        server
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let held = handle.backlog().bytes();
    assert!(
        (LIMIT..LIMIT + 2 * EACH).contains(&held),
        "{held} bytes wait for the game"
    );
    // The pipe holds a few more of these small frames.
    let taken = sent.load(Ordering::SeqCst);
    assert!(taken < PACKETS / 2, "{taken} MiB left the server");
    let mut applied = 0;
    let deadline = Instant::now() + Duration::from_secs(20);
    while applied < PACKETS && Instant::now() < deadline {
        match handle.try_recv() {
            Some(ToGame::Packet(S2CPlay::PluginMessage(message))) => {
                assert_eq!(message.data.len(), EACH);
                applied += 1;
            }
            Some(other) => panic!("{other:?}"),
            None => tokio::time::sleep(Duration::from_millis(1)).await,
        }
    }
    assert_eq!(applied, PACKETS, "every packet arrives, in the end");
    assert_eq!(handle.backlog().bytes(), 0);
    drop(sender.await.expect("sender"));
    drop(handle);
    let _ = task.await;
}

/// The task ends when the player leaves, although a packet is half written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_reads_nothing_does_not_hold_the_task_after_leaving() {
    let (handle, server, task) = pump(64, READ_TIMEOUT, MAX_BYTES);
    for key in 0..200 {
        handle
            .send(C2SPlay::KeepAlive(c2s::KeepAlive { key }))
            .expect("queued");
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    handle.disconnect().expect("queued");
    drop(handle);
    let ended = tokio::time::timeout(Duration::from_secs(3), task).await;
    let reason = ended.expect("the task ends").expect("no panic");
    assert_eq!(reason, DisconnectReason::ClosedByClient);
    drop(server);
}

/// The same while the player stays: the connection times out like one that says nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_reads_nothing_times_out() {
    let (handle, server, task) = pump(64, Duration::from_millis(500), MAX_BYTES);
    for key in 0..200 {
        handle
            .send(C2SPlay::KeepAlive(c2s::KeepAlive { key }))
            .expect("queued");
    }
    let ended = tokio::time::timeout(Duration::from_secs(3), task).await;
    let reason = ended.expect("the task ends").expect("no panic");
    assert!(
        reason.to_component_json().contains("disconnect.timeout"),
        "{reason:?}"
    );
    drop((handle, server));
}

/// A frame's drain comes to its end although more packets arrive.
#[test]
fn a_frame_ends_although_packets_keep_arriving() {
    let (handle, to_game, _immediate, _from_game) = NetHandle::new_live_pair();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    let flood = std::thread::spawn(move || {
        let time = || {
            ToGame::Packet(S2CPlay::TimeUpdate(s2c::TimeUpdate {
                total_world_time: 1,
                world_time: 1,
            }))
        };
        while !stopped.load(Ordering::Relaxed) {
            let _ = to_game.try_send(time());
        }
    });
    let (done, ended) = std::sync::mpsc::channel();
    let frame = std::thread::spawn(move || {
        let mut session = Session::new(handle, JoinSettings::default());
        while session.poll_all().is_empty() {}
        let started = Instant::now();
        session.poll_all();
        let _ = done.send(started.elapsed());
    });
    let took = ended.recv_timeout(Duration::from_secs(5));
    stop.store(true, Ordering::Relaxed);
    flood.join().expect("flood");
    frame.join().expect("frame");
    assert!(took.is_ok(), "the frame never ended");
}

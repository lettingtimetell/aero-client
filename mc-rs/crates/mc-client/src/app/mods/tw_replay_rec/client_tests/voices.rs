//! The voice chat through the real recorder: whose voices a file keeps, when, and what else it says
//! about them. The lists of people and groups come from a voice chat session of its own, the frames
//! from the test; nothing is opened, played or sent.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mc_mods::OptionValue;
use mc_parity::capture::{Capture, CaptureMeta, Direction, Recorder};
use mc_protocol::play::{s2c, S2CPlay};
use mc_protocol::State as ProtocolState;
use mc_replay::voice::{
    Person, Reason, Roster, Rules as KeptRules, Speaker, VoiceFrame, VoiceRecord, KIND,
};
use mc_replay::{Library, Reader, Record, StreamId};
use mc_voice::wire::{ListChange, ServerMessage, Welcome, CHANNEL};
use mc_voice::{Falloff, Group, KeptFrame, Kind, Player, Rules, Settings, State, Status};
use uuid::Uuid;

use super::super::ids;
use super::super::voices::test_voices::{TestVoices, BUG};
use super::{chatty_capture, client, drive, frame, open};
use crate::app::Client;

const ROBIN: Uuid = Uuid::from_u128(0xA1_0000_0000_0000_0000_0000_0000_0001);
const KIM: Uuid = Uuid::from_u128(0xA2_0000_0000_0000_0000_0000_0000_0002);
const TEAM: u16 = 5;
/// The player's own voice id.
const OWN: u16 = 1;

fn player(id: u16, uuid: Uuid, name: &str) -> Player {
    Player {
        id,
        uuid,
        entity: 900 + i32::from(id),
        name: name.to_owned(),
        state: State::default(),
    }
}

fn robin() -> Player {
    player(2, ROBIN, "Robin")
}

fn kim() -> Player {
    player(3, KIM, "Kim")
}

fn team() -> Group {
    Group {
        id: TEAM,
        name: "Blue team".to_owned(),
        flags: Group::MEMBER | Group::MAY_TALK,
        owner: OWN,
        count: 3,
        members: vec![OWN, 2, 3],
    }
}

fn voice_says(client: &mut Client, message: &ServerMessage) {
    client
        .voice
        .chat
        .on_plugin_message(CHANNEL, &message.encode(), Instant::now());
}

/// The client takes part in a voice chat with `players` and `groups`.
fn join_voice(client: &mut Client, players: Vec<Player>, groups: Vec<Group>) {
    let now = Instant::now();
    let chat = &mut client.voice.chat;
    chat.apply_settings(&Settings {
        enabled: true,
        ..Settings::default()
    });
    chat.on_join_game(None, now);
    chat.on_plugin_message("REGISTER", CHANNEL.as_bytes(), now);
    let welcome = Welcome {
        protocol: 1,
        session: 7,
        key_up: [1; 16],
        key_down: [2; 16],
        udp_port: 0,
        udp_host: String::new(),
        transport: 1,
        own_id: OWN,
        rules: Rules {
            flags: Rules::MAY_SPEAK | Rules::NEARBY | Rules::WHISPER | Rules::GROUPS,
            range: 40,
            whisper_range: 6,
            falloff: Falloff::Linear,
            kbps: 32,
            frame_bytes: 1000,
            notice: String::new(),
        },
    };
    voice_says(client, &ServerMessage::Welcome(Box::new(welcome)));
    voice_says(
        client,
        &ServerMessage::Players(ListChange::Replace(players)),
    );
    voice_says(client, &ServerMessage::Groups(ListChange::Replace(groups)));
    assert_eq!(*client.voice.chat.status(), Status::Connected);
}

/// Bytes as hard to squeeze as an Opus packet, different for every frame of every speaker.
fn packet(seed: u64, bytes: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..bytes)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

/// A frame of `player` (`None`: the client's own voice) that begins at `at`.
fn said(player: Option<&Player>, sequence: u16, at: Instant) -> KeptFrame {
    let speaker = player.map_or(OWN, |player| player.id);
    KeptFrame {
        at,
        own: player.is_none(),
        speaker,
        account: player.map(|player| player.uuid),
        name: player.map_or("", |player| &player.name).into(),
        sequence,
        kind: Kind::Nearby,
        whisper: false,
        last: false,
        group: 0,
        group_name: "".into(),
        range: 40,
        position: None,
        opus: packet(u64::from(speaker) << 32 | u64::from(sequence), 80),
    }
}

/// The session's clock and time in this frame of [`drive`].
fn clock(client: &Client) -> (Instant, u64) {
    let conn = client
        .rec
        .conn
        .as_deref()
        .expect("the recorder follows the session");
    (conn.started, conn.now)
}

/// The session time that is 0 in the file being recorded.
fn file_zero(client: &Client) -> Option<u64> {
    let recording = client.rec.conn.as_deref()?.recording.as_ref()?;
    Some(recording.base)
}

fn choose(client: &mut Client, choice: usize) {
    client
        .mods
        .settings
        .set_value("replay", ids::VOICE_CHAT, OptionValue::Choice(choice));
}

/// A client that records every game, with `whose` voices of the voice chat.
fn recording_client(whose: usize) -> Option<(Client, tempfile::TempDir, TestVoices)> {
    let (mut client, dir) = client()?;
    client.mods.settings.set_enabled("replay", true);
    assert_eq!(
        client.mods.settings.choice("replay", ids::VOICE_CHAT),
        0,
        "everybody, unless the player chooses otherwise"
    );
    choose(&mut client, whose);
    let voices = TestVoices::default();
    client.rec.test_voices = Some(voices.clone());
    Some((client, dir, voices))
}

/// The game ends: every file is finished.
fn leave(client: &mut Client) {
    client.session = None;
    client.rec_frame(Instant::now() + Duration::from_secs(600));
    assert!(client.rec.conn.is_none());
    client.rec_shutdown();
}

fn recordings(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Library::new(dir)
        .list_dir(false)
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    files.sort();
    files
}

fn records(path: &Path) -> (Reader, Vec<Record>) {
    let reader = Reader::open(path).expect("the replay opens");
    assert!(!reader.recovered());
    let records = reader.records().map(|r| r.expect("a record")).collect();
    (reader, records)
}

fn is_voice(record: &Record) -> bool {
    record.stream == StreamId::Client(KIND)
}

/// One frame as a file has it, with the file time its sound begins at.
#[derive(Debug, Clone, PartialEq)]
struct Heard {
    at: i64,
    speaker: Speaker,
    sequence: u16,
    reason: Reason,
    group: u16,
    packet: Vec<u8>,
}

/// The frames of a file, and who was there after its last one.
fn heard(records: &[Record]) -> (Vec<Heard>, Roster) {
    let mut frames = Vec::new();
    let mut there = Roster::default();
    for record in records.iter().filter(|record| is_voice(record)) {
        let time = record.time as i64;
        match VoiceRecord::decode(&record.payload).expect("a voice record") {
            VoiceRecord::Frame(frame) => {
                let VoiceFrame {
                    speaker,
                    offset,
                    sequence,
                    reason,
                    group,
                    packet,
                    ..
                } = frame;
                assert!(
                    speaker == Speaker::Own || there.people.contains_key(&speaker),
                    "whoever speaks was named before"
                );
                assert!(group == 0 || there.groups.contains_key(&group));
                frames.push(Heard {
                    at: time + offset,
                    speaker,
                    sequence,
                    reason,
                    group,
                    packet: packet.to_vec(),
                });
            }
            state => there.apply(&state),
        }
    }
    (frames, there)
}

/// Robin near, Kim and the player in the team, all at once for two seconds, five frames of 20 ms
/// a game frame of 100 ms: `each` gets what was said.
fn all_three_talk(client: &Client, voices: &TestVoices, frame: usize, each: &mut Vec<KeptFrame>) {
    if !(20..40).contains(&frame) {
        return;
    }
    let (started, now) = clock(client);
    for step in 0..5 {
        let sequence = ((frame - 20) * 5 + step) as u16;
        let from = |micros: i64| {
            let at = now as i64 + step as i64 * 20_000 + micros;
            started + Duration::from_micros(at as u64)
        };
        // The others are heard a little later, the player was heard a little earlier.
        let near = said(Some(&robin()), sequence, from(35_000));
        let grouped = KeptFrame {
            kind: Kind::Group,
            group: TEAM,
            group_name: "Blue team".into(),
            range: 0,
            ..said(Some(&kim()), sequence, from(12_345))
        };
        let own = KeptFrame {
            kind: Kind::Group,
            group: TEAM,
            group_name: "Blue team".into(),
            last: sequence == 99,
            ..said(None, sequence, from(-90_000))
        };
        for kept in [near, grouped, own] {
            each.push(kept.clone());
            voices.say(kept);
        }
    }
}

fn speaker_of(kept: &KeptFrame) -> Speaker {
    kept.account
        .map_or(Speaker::Own, |account| Speaker::Account(account.as_u128()))
}

/// "Everybody": every frame as it came, at the time it was heard or said, each voice under its
/// owner's account, with who was there, the group and the rules.
#[test]
fn a_recording_keeps_every_voice_on_its_own() {
    let Some((mut client, dir, voices)) = recording_client(0) else {
        return;
    };
    join_voice(&mut client, vec![robin(), kim()], vec![team()]);
    open(
        &mut client,
        &chatty_capture(8),
        Path::new("voices.mccap"),
        100_000,
    );
    let mut said = Vec::new();
    let mut zero = None;
    drive(
        &mut client,
        90,
        Duration::from_millis(100),
        |client, frame| {
            zero = file_zero(client).map(|base| clock(client).0 + Duration::from_micros(base));
            all_three_talk(client, &voices, frame, &mut said);
            if frame == 50 {
                // Kim mutes herself, and somebody new joins the voice chat.
                let mut kim = kim();
                kim.state = State(State::MUTED);
                let list = ListChange::Update(vec![kim, player(4, Uuid::from_u128(4), "Alex")]);
                voice_says(client, &ServerMessage::Players(list));
            }
            if frame == 65 {
                voice_says(client, &ServerMessage::Players(ListChange::Remove(vec![4])));
            }
        },
    );
    let zero = zero.expect("a recording");
    leave(&mut client);
    assert_eq!(voices.waiting(), 0);

    let files = recordings(dir.path());
    assert_eq!(files.len(), 1);
    let (reader, records) = records(&files[0]);
    let (frames, there) = heard(&records);
    assert_eq!(frames.len(), 300);
    assert_eq!(said.len(), 300);
    for (kept, said) in frames.iter().zip(&said) {
        let expected = Heard {
            at: said.at.duration_since(zero).as_micros() as i64,
            speaker: speaker_of(said),
            sequence: said.sequence,
            reason: if said.kind == Kind::Nearby {
                Reason::Nearby
            } else {
                Reason::Group
            },
            group: said.group,
            packet: said.opus.clone(),
        };
        assert_eq!(*kept, expected);
    }
    // Every voice keeps its own pace exactly.
    for speaker in [&robin(), &kim()] {
        let speaker = Speaker::Account(speaker.uuid.as_u128());
        let at: Vec<i64> = frames
            .iter()
            .filter(|frame| frame.speaker == speaker)
            .map(|frame| frame.at)
            .collect();
        assert!(at.windows(2).all(|pair| pair[1] - pair[0] == 20_000));
    }
    // Who was there.
    let person = |player: &Player, state| Person {
        name: player.name.clone(),
        state,
        entity: Some(player.entity),
    };
    let people = &there.people;
    assert_eq!(
        people[&Speaker::Account(ROBIN.as_u128())],
        person(&robin(), Person::IN_VOICE)
    );
    assert_eq!(
        people[&Speaker::Account(KIM.as_u128())],
        person(&kim(), Person::IN_VOICE | Person::MUTED)
    );
    assert_eq!(
        people[&Speaker::Account(4)],
        Person {
            name: "Alex".to_owned(),
            ..Person::default()
        },
        "came and went"
    );
    assert_eq!(people[&Speaker::Own].state, Person::IN_VOICE);
    assert_eq!(people.len(), 4);
    let group = &there.groups[&TEAM];
    assert_eq!(group.name, "Blue team");
    assert_eq!(group.members, [ROBIN.as_u128(), KIM.as_u128()]);
    assert_eq!(
        there.rules,
        Some(KeptRules {
            linear: true,
            range: 40,
            whisper_range: 6,
        })
    );
    // Nothing else about the file changes: older builds read it as ever.
    let meta = reader.meta();
    assert_eq!(meta.format_version, mc_replay::FORMAT_VERSION);
    assert!(!meta.has_mic && !meta.has_desktop);
    assert!(records.iter().filter(|record| is_voice(record)).count() < 300 + 12);
}

/// Whether `needle` is anywhere in the file's records.
fn holds(records: &[Record], needle: &[u8]) -> bool {
    records.iter().any(|record| {
        record
            .payload
            .windows(needle.len())
            .any(|window| window == needle)
    })
}

/// "Only my voice": the player's frames, and nothing at all about anybody else.
#[test]
fn only_my_voice_says_nothing_about_the_others() {
    let Some((mut client, dir, voices)) = recording_client(1) else {
        return;
    };
    let quiet = Group {
        id: 6,
        name: "Secret".to_owned(),
        ..team()
    };
    join_voice(&mut client, vec![robin(), kim()], vec![team(), quiet]);
    open(
        &mut client,
        &chatty_capture(8),
        Path::new("voices.mccap"),
        100_000,
    );
    let mut said = Vec::new();
    drive(
        &mut client,
        90,
        Duration::from_millis(100),
        |client, frame| {
            all_three_talk(client, &voices, frame, &mut said);
            if frame == 50 {
                client.voice.chat.set_muted(true);
            }
        },
    );
    leave(&mut client);
    let files = recordings(dir.path());
    let (_, records) = records(&files[0]);
    let (frames, there) = heard(&records);
    let own: Vec<&KeptFrame> = said.iter().filter(|kept| kept.own).collect();
    assert_eq!((frames.len(), own.len()), (100, 100));
    for (kept, said) in frames.iter().zip(own) {
        assert_eq!(kept.speaker, Speaker::Own);
        assert_eq!((kept.sequence, &kept.packet), (said.sequence, &said.opus));
    }
    let people: Vec<_> = there.people.iter().collect();
    assert_eq!(people.len(), 1);
    assert_eq!(*people[0].0, Speaker::Own);
    assert_eq!(people[0].1.state, Person::IN_VOICE | Person::MUTED);
    // The group the player talked in has a name, but nobody in it; the other one is not there.
    assert_eq!(there.groups.len(), 1);
    assert_eq!(there.groups[&TEAM].name, "Blue team");
    assert!(there.groups[&TEAM].members.is_empty());
    for player in [robin(), kim()] {
        assert!(!holds(&records, player.name.as_bytes()));
        assert!(!holds(&records, player.uuid.as_bytes()));
        let frame = said
            .iter()
            .find(|kept| kept.account == Some(player.uuid))
            .expect("they talked");
        assert!(!holds(&records, &frame.opus[..16]));
    }
    assert!(!holds(&records, b"Secret"));
}

/// "Nobody": the file is the one a player without voice chat gets. So is that of a player who
/// keeps everybody, as long as nobody says a word.
#[test]
fn a_file_without_voices_holds_no_trace_of_the_voice_chat() {
    let mut files = Vec::new();
    // (whose voices, in a voice chat, somebody talks)
    for (whose, in_voice, talks) in [
        (0, false, false),
        (0, true, false),
        (2, true, true),
        (2, false, false),
    ] {
        let Some((mut client, dir, voices)) = recording_client(whose) else {
            return;
        };
        client.mods.settings.set_key("replay", ids::KEY_CLIP, 88);
        if in_voice {
            join_voice(&mut client, vec![robin(), kim()], vec![team()]);
        }
        open(
            &mut client,
            &chatty_capture(8),
            Path::new("voices.mccap"),
            100_000,
        );
        let mut said = Vec::new();
        drive(
            &mut client,
            90,
            Duration::from_millis(100),
            |client, frame| {
                if talks {
                    all_three_talk(client, &voices, frame, &mut said);
                }
            },
        );
        client.rec.clip_key();
        leave(&mut client);
        assert_eq!(voices.waiting(), said.len(), "not even asked for");
        let library = Library::new(dir.path());
        for clip in [false, true] {
            let list = library.list_dir(clip);
            assert_eq!(list.len(), 1);
            let (reader, records) = records(&list[0].path);
            assert!(!records.iter().any(is_voice));
            let meta = serde_json::to_string(reader.meta()).expect("JSON");
            assert!(!meta.to_lowercase().contains("voice"));
            files.push((clip, records));
        }
    }
    for clip in [false, true] {
        let alike: Vec<&Vec<Record>> = files
            .iter()
            .filter(|(kind, _)| *kind == clip)
            .map(|(_, records)| records)
            .collect();
        assert!(alike.iter().all(|records| *records == alike[0]));
    }
}

/// What is said during a pause is not in the file, and what comes after it is where it belongs.
#[test]
fn a_pause_leaves_out_what_is_said_in_it() {
    let Some((mut client, dir, voices)) = recording_client(0) else {
        return;
    };
    join_voice(&mut client, vec![robin()], Vec::new());
    open(
        &mut client,
        &chatty_capture(8),
        Path::new("voices.mccap"),
        100_000,
    );
    // When each frame is heard, and the pause, on the session's clock.
    let mut all = Vec::new();
    let mut pause = Vec::new();
    let mut zero = None;
    drive(
        &mut client,
        90,
        Duration::from_millis(100),
        |client, frame| {
            zero = file_zero(client).or(zero);
            let (started, now) = clock(client);
            if frame == 30 || frame == 50 {
                client.rec.pause_key();
                pause.push(now);
            }
            if !(5..88).contains(&frame) {
                return;
            }
            // Heard a while before the recorder gets it: what was still said in the pause does
            // not slip in after it.
            for step in 0..5 {
                let at = now - 100_000 + step * 20_000;
                let sequence = all.len() as u16;
                let at_instant = started + Duration::from_micros(at);
                voices.say(said(Some(&robin()), sequence, at_instant));
                all.push(at);
            }
        },
    );
    leave(&mut client);
    let files = recordings(dir.path());
    let (reader, records) = records(&files[0]);
    let (frames, _) = heard(&records);
    let duration = reader.meta().duration as i64;
    let (from, to) = (pause[0], pause[1]);
    let zero = zero.expect("a recording");
    let kept: Vec<usize> = frames.iter().map(|f| usize::from(f.sequence)).collect();
    // Two game frames of 100 ms are the most that is lost on either side of the pause.
    for (sequence, at) in all.iter().enumerate() {
        let is_kept = kept.contains(&sequence);
        if (from..to).contains(at) {
            assert!(!is_kept, "said in the pause: {at}");
        } else if at + 200_000 < from || *at > to + 200_000 {
            assert!(is_kept, "said while it recorded: {at}");
        }
    }
    for frame in &frames {
        let at = all[usize::from(frame.sequence)];
        let cut = if at >= to { to - from } else { 0 };
        assert_eq!(frame.at, (at - cut - zero) as i64);
        assert!((0..=duration).contains(&frame.at));
    }
    assert!(kept.len() > 280, "{}", kept.len());
}

/// A lobby, then a switch to the game's world after 25 s.
fn switching_capture() -> Capture {
    let join = S2CPlay::JoinGame(s2c::JoinGame {
        entity_id: 7,
        hardcore_mode: false,
        game_mode: 0,
        dimension: 0,
        difficulty: 1,
        max_players: 20,
        level_type: "default".into(),
        reduced_debug_info: false,
    });
    let respawn = |dimension: i32| {
        S2CPlay::Respawn(s2c::Respawn {
            dimension,
            difficulty: 2,
            game_mode: 0,
            level_type: "default".into(),
        })
    };
    let mut recorder = Recorder::new(CaptureMeta {
        protocol: 47,
        address: "switch".into(),
        started_at_unix_millis: 0,
    });
    for (micros, packet) in [
        (0, join),
        (25_000_000, respawn(-1)),
        (25_050_000, respawn(0)),
        (50_000_000, super::chat("the end")),
    ] {
        recorder.record_at(
            Direction::Clientbound,
            ProtocolState::Play,
            micros,
            &frame(&packet),
        );
    }
    recorder.finish()
}

/// Each file of a session names everybody itself, also when the talk goes on over the change of
/// worlds.
#[test]
fn every_file_of_a_session_says_who_speaks() {
    let Some((mut client, dir, voices)) = recording_client(0) else {
        return;
    };
    join_voice(&mut client, vec![robin(), kim()], vec![team()]);
    open(
        &mut client,
        &switching_capture(),
        Path::new("switch.mccap"),
        100_000,
    );
    let mut sequence = 0;
    drive(
        &mut client,
        520,
        Duration::from_millis(100),
        |client, frame| {
            if !(230..=290).contains(&frame) {
                return;
            }
            let (started, now) = clock(client);
            for step in 0..5 {
                let at = started + Duration::from_micros(now + step * 20_000);
                voices.say(said(Some(&robin()), sequence, at));
                sequence += 1;
            }
        },
    );
    leave(&mut client);
    let files = recordings(dir.path());
    assert_eq!(files.len(), 2, "the lobby and the game");
    let mut kept = 0;
    let mut lowest = Vec::new();
    for file in &files {
        let (_, records) = records(file);
        let (frames, there) = heard(&records);
        kept += frames.len();
        lowest.push(frames.first().expect("a talk in both").at);
        let robin = &there.people[&Speaker::Account(ROBIN.as_u128())];
        assert_eq!((robin.name.as_str(), robin.entity), ("Robin", Some(902)));
        assert_eq!(there.people.len(), 3);
        assert!(there.rules.is_some());
    }
    assert!(lowest[1] >= 0, "nothing from before the file began");
    assert!(
        (usize::from(sequence) - 10..=usize::from(sequence)).contains(&kept),
        "{kept} of {sequence} frames, in one file or the other"
    );
}

/// The clip key without a recording: the voices of the clip's stretch, with who was there at its
/// start and a short run-up for a talk that was going on.
#[test]
fn a_clip_has_the_voices_of_its_stretch() {
    let Some((mut client, dir, voices)) = recording_client(0) else {
        return;
    };
    client
        .mods
        .settings
        .set_bool("replay", ids::AUTO_START, false);
    client.mods.settings.set_key("replay", ids::KEY_CLIP, 88);
    client
        .mods
        .settings
        .set_f32("replay", ids::CLIP_LENGTH, 10.0);
    join_voice(&mut client, vec![robin(), kim()], vec![team()]);
    open(
        &mut client,
        &chatty_capture(44),
        Path::new("voices.mccap"),
        100_000,
    );
    let mut all = Vec::new();
    let mut ended = 0;
    drive(
        &mut client,
        450,
        Duration::from_millis(100),
        |client, frame| {
            let (started, now) = clock(client);
            ended = now;
            if frame == 100 {
                // Long before the clip: Kim leaves the voice chat.
                voice_says(client, &ServerMessage::Players(ListChange::Remove(vec![3])));
            }
            if frame == 400 {
                let mut muted = robin();
                muted.state = State(State::MUTED);
                voice_says(
                    client,
                    &ServerMessage::Players(ListChange::Update(vec![muted])),
                );
            }
            if frame < 5 || frame == 449 {
                return;
            }
            for step in 0..5u64 {
                let at = now + step * 20_000;
                let sequence = all.len() as u16;
                all.push(at);
                voices.say(said(
                    Some(&robin()),
                    sequence,
                    started + Duration::from_micros(at),
                ));
            }
        },
    );
    client.rec.clip_key();
    leave(&mut client);
    let clips = Library::new(dir.path()).list_dir(true);
    assert_eq!(clips.len(), 1);
    let (reader, records) = records(&clips[0].path);
    let (start, end) = reader.meta().window();
    assert_eq!(end - start, 10_000_000);
    let (frames, there) = heard(&records);
    // The clip's clock beside the session's.
    let zero = ended as i64 - end as i64;
    for frame in &frames {
        assert_eq!(frame.at + zero, all[usize::from(frame.sequence)] as i64);
        assert_eq!(
            frame.packet,
            said(Some(&robin()), frame.sequence, Instant::now()).opus
        );
    }
    assert!(frames
        .windows(2)
        .all(|pair| pair[1].sequence == pair[0].sequence + 1));
    let first = frames.first().expect("a talk").at - start as i64;
    assert!(
        (-200_000..=-60_000).contains(&first),
        "a run-up before the clip: {first}"
    );
    let last = end as i64 - frames.last().expect("a talk").at;
    assert!((0..=220_000).contains(&last), "up to its end: {last}");
    let kim = &there.people[&Speaker::Account(KIM.as_u128())];
    assert_eq!((kim.name.as_str(), kim.state), ("Kim", 0), "she had left");
    let robin = &there.people[&Speaker::Account(ROBIN.as_u128())];
    assert_eq!(robin.state, Person::IN_VOICE | Person::MUTED);
    assert!(
        records.windows(2).all(|pair| pair[0].time <= pair[1].time),
        "merged in order"
    );
}

/// What the player does not want kept any more is not in the next clip either.
#[test]
fn changing_the_option_forgets_the_voices_of_the_others() {
    for whose in [1, 2] {
        let Some((mut client, dir, voices)) = recording_client(0) else {
            return;
        };
        client.mods.settings.set_key("replay", ids::KEY_CLIP, 88);
        join_voice(&mut client, vec![robin(), kim()], vec![team()]);
        open(
            &mut client,
            &chatty_capture(8),
            Path::new("voices.mccap"),
            100_000,
        );
        let mut said = Vec::new();
        drive(
            &mut client,
            90,
            Duration::from_millis(100),
            |client, frame| {
                all_three_talk(client, &voices, frame, &mut said);
                if frame == 60 {
                    choose(client, whose);
                    client.rec.sync(&client.mods.settings);
                }
            },
        );
        client.rec.clip_key();
        leave(&mut client);
        let clips = Library::new(dir.path()).list_dir(true);
        let (_, clip) = records(&clips[0].path);
        assert!(!clip.iter().any(is_voice));
        // The recording keeps what it had.
        let (_, recording) = records(&recordings(dir.path())[0]);
        assert_eq!(heard(&recording).0.len(), 300);
    }
}

/// A bug while keeping a voice ends the voices of this connection's replays, and nothing else: the
/// recording and the clip key go on, and so does the voice chat.
#[test]
fn a_bug_in_the_voices_costs_only_the_voices() {
    let Some((mut client, dir, voices)) = recording_client(0) else {
        return;
    };
    client.mods.settings.set_key("replay", ids::KEY_CLIP, 88);
    join_voice(&mut client, vec![robin(), kim()], vec![team()]);
    open(
        &mut client,
        &chatty_capture(8),
        Path::new("voices.mccap"),
        100_000,
    );
    let mut said_before = Vec::new();
    let mut said_after = Vec::new();
    let mut zero = None;
    let mut broke_at = 0;
    drive(
        &mut client,
        90,
        Duration::from_millis(100),
        |client, frame| {
            zero = file_zero(client).or(zero);
            match frame {
                0..30 => all_three_talk(client, &voices, frame, &mut said_before),
                30 => {
                    broke_at = clock(client).1;
                    let mut bug = said(Some(&kim()), 0, Instant::now());
                    bug.speaker = BUG;
                    voices.say(bug);
                }
                _ => all_three_talk(client, &voices, frame, &mut said_after),
            }
        },
    );
    assert_eq!(*client.voice.chat.status(), Status::Connected);
    assert_eq!(voices.waiting(), said_after.len(), "not asked again");
    client.rec.clip_key();
    leave(&mut client);
    let (_, recording) = records(&recordings(dir.path())[0]);
    assert_eq!(heard(&recording).0.len(), said_before.len());
    let last = recording.last().expect("records").time;
    let broke_at = broke_at - zero.expect("a recording");
    assert!(last > broke_at + 3_000_000, "{last} after {broke_at}");
    let clips = Library::new(dir.path()).list_dir(true);
    let (_, clip) = records(&clips[0].path);
    assert!(!clip.is_empty() && !clip.iter().any(is_voice));
}

/// What a minute of speech takes: the Opus packets and little more.
#[test]
fn a_minute_of_speech_costs_little_more_than_its_packets() {
    let mut sizes = Vec::new();
    for talks in [false, true] {
        let Some((mut client, dir, voices)) = recording_client(0) else {
            return;
        };
        join_voice(&mut client, vec![robin()], Vec::new());
        open(
            &mut client,
            &chatty_capture(60),
            Path::new("voices.mccap"),
            20_000,
        );
        let mut sequence = 0u16;
        // 60 frames a second, as uneven as a real queue: one, then none, then two.
        drive(
            &mut client,
            62 * 60,
            Duration::from_micros(16_667),
            |client, _| {
                let (started, now) = clock(client);
                while talks && u64::from(sequence) * 20_000 < now.min(60_000_000) {
                    let at = u64::from(sequence) * 20_000 + 47_000;
                    voices.say(said(
                        Some(&robin()),
                        sequence,
                        started + Duration::from_micros(at),
                    ));
                    sequence += 1;
                }
            },
        );
        leave(&mut client);
        let file = &recordings(dir.path())[0];
        let frames = heard(&records(file).1).0.len();
        assert!(if talks { frames >= 2_990 } else { frames == 0 });
        sizes.push(std::fs::metadata(file).expect("the file").len());
    }
    let [silent, talking] = sizes[..] else {
        return;
    };
    let speech = 3_000 * 80;
    let more = talking - silent;
    println!(
        "a minute of speech of 32 kbit/s: {:.0} KB ({:.0} KB of it Opus, {:.1} % on top); \
         the same minute in silence: {:.1} KB in all",
        more as f64 / 1e3,
        speech as f64 / 1e3,
        (more as f64 / speech as f64 - 1.0) * 100.0,
        silent as f64 / 1e3
    );
    assert!(
        more < speech * 112 / 100,
        "{more} bytes for {speech} of Opus"
    );
}

/// The voice chat hands over what it has: the recorder's packet limit is the voice chat's.
#[test]
fn both_crates_agree_on_the_longest_packet() {
    assert_eq!(mc_replay::voice::MAX_PACKET, mc_voice::wire::MAX_OPUS);
}

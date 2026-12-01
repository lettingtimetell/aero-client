//! Every family of state a clip's state keeps, one case each: the SkyWars scene with a few
//! packets (or client records) of that family put in before the clip's start, the clip cut there
//! as the clip key cuts it (in memory), and both opened: the clip shows what the recording shows
//! (the digest of [`super::seen`], the drawing rules of [`super::assert_same`], and the objects
//! and turns a case watches).

use mc_protocol::play::{s2c, S2CPlay};
use mc_protocol::{Angle, PacketBuffer};
use mc_replay::{
    Library, Reader, Record, RecordRef, RecordSource, ReplayKind, ReplayMeta, ReplayTime,
    SnapshotBuilder, StreamId,
};

use super::super::super::super::tw_replay_play::clip_state::ClipStateBuilder;
use super::super::super::super::tw_replay_play::codec::{
    EventRecord, TickRecord, KIND_EVENT, KIND_TICK,
};
use super::{first_difference, quiet_client, record_scene, seen, Seen};

/// A recording's records, for the builder.
struct Held<'a>(&'a [Record]);

impl RecordSource for Held<'_> {
    fn scan(
        &mut self,
        first: usize,
        visit: &mut dyn FnMut(usize, RecordRef<'_>) -> bool,
    ) -> Result<(), mc_replay::ReplayError> {
        for (index, record) in self.0.iter().enumerate().skip(first) {
            let view = RecordRef {
                time: record.time,
                stream: record.stream,
                payload: &record.payload,
            };
            if !visit(index, view) {
                break;
            }
        }
        Ok(())
    }
}

fn encode(packet: &S2CPlay) -> Vec<u8> {
    let mut buf = PacketBuffer::new();
    buf.write_varint(packet.id());
    packet.write(&mut buf);
    buf.as_slice().to_vec()
}

/// What the viewer shows at `time` in a replay held in memory.
fn seen_in(meta: &ReplayMeta, records: &[Record], time: ReplayTime) -> Seen {
    let Some((mut viewer, _dir)) = quiet_client() else {
        panic!("the vanilla jar went missing");
    };
    viewer
        .replay_open_records(meta.clone(), records.to_vec())
        .expect("the replay opens");
    viewer.replay_render_at(time);
    let seen = seen(&viewer);
    viewer.replay_close();
    seen
}

/// The clip the clip key cuts from `records` at `start` (to `end`), built in memory: its
/// metadata, its records and its start in its own clock.
fn clip_of(
    meta: &ReplayMeta,
    records: &[Record],
    start: ReplayTime,
    end: ReplayTime,
) -> (ReplayMeta, Vec<Record>, ReplayTime) {
    let cut = ClipStateBuilder::default()
        .build(&mut Held(records), (start, end), start)
        .expect("a start");
    let base = cut.base;
    let retimed = |record: &Record| Record {
        time: record.time - base,
        ..record.clone()
    };
    let mut out = cut.state;
    out.extend(cut.lead.iter().map(retimed));
    out.extend(
        records[cut.keep_from..]
            .iter()
            .filter(|record| record.time <= end + 1_000_000)
            .map(retimed),
    );
    let mut clip = meta.clone();
    clip.kind = ReplayKind::Clip {
        start: start - base,
        end: end - base,
    };
    clip.view_start = start - base;
    clip.clock_base = meta.clock_base + base;
    clip.world_resets = vec![0];
    clip.duration = end - base;
    (clip, out, start - base)
}

/// `records` with `packets` put in at `time` (after the records already at it).
fn with(records: &[Record], time: ReplayTime, packets: &[S2CPlay]) -> Vec<Record> {
    let at = records.partition_point(|record| record.time <= time);
    let mut out = records[..at].to_vec();
    out.extend(packets.iter().map(|packet| Record {
        time,
        stream: StreamId::Packet,
        payload: encode(packet),
    }));
    out.extend_from_slice(&records[at..]);
    out
}

/// What differs between the recording (`a`) and a clip that starts from a state (`b`) at the
/// clip's start: the digest's text, mobs and players drawn as [`super::assert_same`] has them
/// (where they stand, or at their last server position while still gliding), biomes (but cells
/// generated on first read), and the objects and turns of the ids in `watched`.
fn differences(a: &Seen, b: &Seen, watched: &[i32]) -> Vec<String> {
    let mut out = Vec::new();
    if a.text != b.text {
        out.push(first_difference(&a.text, &b.text));
    }
    for (id, (living, settled, drawn, server)) in &a.entities {
        if !living {
            continue;
        }
        if let Some((_, _, clip_drawn, _)) = b.entities.get(id) {
            let want = if *settled { drawn } else { server };
            if clip_drawn != want {
                out.push(format!("{id} drawn at {clip_drawn:?}, not {want:?}"));
            }
        }
    }
    for (column, cells) in &a.biomes {
        if let Some(other) = b.biomes.get(column) {
            let differ = cells
                .iter()
                .zip(other)
                .any(|(x, y)| x != y && *x != u8::MAX && *y != u8::MAX);
            if differ {
                out.push(format!("column {column:?} has another biome"));
            }
        }
    }
    for id in watched {
        if a.objects.get(id) != b.objects.get(id) {
            out.push(format!(
                "object {id}: {:?} against {:?}",
                a.objects.get(id),
                b.objects.get(id)
            ));
        }
        if a.rotations.get(id) != b.rotations.get(id) {
            out.push(format!(
                "{id} turns to {:?} against {:?}",
                a.rotations.get(id),
                b.rotations.get(id)
            ));
        }
    }
    out
}

/// One 16x16x16 section of `block` (a packed block state), full light: a partial chunk update's
/// data for one section.
fn section_of(block: u16) -> Vec<u8> {
    let mut data = Vec::with_capacity(4096 * 2 + 2048 * 2);
    for _ in 0..4096 {
        data.extend_from_slice(&block.to_le_bytes());
    }
    data.resize(data.len() + 2048 * 2, 0xFF);
    data
}

/// The scene, then per case a few packets of one family before the clip's start: the clip cut
/// there shows what the recording shows. Every case is run; the failures are listed together.
#[test]
fn every_family_of_state_comes_out_as_recorded() {
    let Some(dir) = record_scene() else {
        return;
    };
    let library = Library::new(dir.path());
    let recording = library.list_dir(false)[0].path.clone();
    let clip = library.list_dir(true)[0].path.clone();
    let clip_meta = Reader::open(&clip).expect("the clip opens").meta().clone();
    let ReplayKind::Clip { start, end } = clip_meta.kind else {
        panic!("a clip: {:?}", clip_meta.kind);
    };
    let (s, e) = (clip_meta.clock_base + start, clip_meta.clock_base + end);
    let reader = Reader::open(&recording).expect("the recording opens");
    let meta = reader.meta().clone();
    let records: Vec<Record> = reader
        .records()
        .map(|record| record.expect("a record"))
        .collect();

    // The scene at the clip's start: two players there, and the column the player stands in.
    let scene = seen_in(&meta, &records, s);
    let players: Vec<i32> = scene
        .entities
        .iter()
        .filter(|(_, (living, ..))| *living)
        .map(|(id, _)| *id)
        .collect();
    assert!(players.len() >= 2, "players at the start: {players:?}");
    let (p, q) = (players[0], players[1]);
    let (cx, cz) = scene.player_column.expect("the player stands in a column");
    let (x, z) = (cx * 16 + 8, cz * 16 + 8);
    let at = |x: i32, y: i32, z: i32| mc_math::BlockPos::new(x, y, z);
    let text = |t: &str| format!("{{\"text\":\"{t}\"}}");
    let stone: u16 = 1 << 4;
    let (t1, t2, t3) = (s - 1_000_000, s - 2_000_000, s - 3_000_000);

    let mut cases: Vec<(&str, Vec<Record>, Vec<i32>)> =
        vec![("nothing added", records.clone(), Vec::new())];

    // ---- the world ----
    cases.push((
        "a partial chunk update",
        with(
            &records,
            t2,
            &[S2CPlay::ChunkData(mc_protocol::chunk::ChunkData {
                chunk_x: cx,
                chunk_z: cz,
                ground_up_continuous: false,
                primary_bit_mask: 1 << 15,
                data: section_of(stone),
            })],
        ),
        Vec::new(),
    ));
    cases.push((
        "a multi-block change",
        with(
            &records,
            t2,
            &[S2CPlay::MultiBlockChange(s2c::MultiBlockChange {
                chunk_x: cx,
                chunk_z: cz,
                changes: vec![
                    s2c::MultiBlockChangeEntry {
                        rel_x: 3,
                        y: 251,
                        rel_z: 4,
                        block_state_id: i32::from(stone),
                    },
                    s2c::MultiBlockChangeEntry {
                        rel_x: 5,
                        y: 252,
                        rel_z: 6,
                        block_state_id: i32::from(stone),
                    },
                ],
            })],
        ),
        Vec::new(),
    ));
    let placed = with(
        &records,
        t3,
        &[
            S2CPlay::BlockChange(s2c::BlockChange {
                position: at(x, 253, z),
                block_state_id: i32::from(stone),
            }),
            S2CPlay::BlockChange(s2c::BlockChange {
                position: at(x + 1, 253, z),
                block_state_id: i32::from(stone),
            }),
        ],
    );
    cases.push((
        "an explosion",
        with(
            &placed,
            t2,
            &[S2CPlay::Explosion(s2c::Explosion {
                x: f64::from(x) + 0.5,
                y: 253.5,
                z: f64::from(z) + 0.5,
                strength: 1.0,
                affected_blocks: vec![s2c::ExplosionAffectedBlock {
                    dx: 0,
                    dy: 0,
                    dz: 0,
                }],
                motion_x: 0.0,
                motion_y: 0.0,
                motion_z: 0.0,
            })],
        ),
        Vec::new(),
    ));
    cases.push((
        "sign updates where no sign is, loaded or not",
        with(
            &records,
            t2,
            &[
                S2CPlay::UpdateSign(s2c::UpdateSign {
                    position: at(x, 254, z),
                    lines: [text("a"), text("b"), text("c"), text("d")],
                }),
                S2CPlay::UpdateSign(s2c::UpdateSign {
                    position: at(x + 3200, 70, z),
                    lines: [text("e"), text("f"), text("g"), text("h")],
                }),
            ],
        ),
        Vec::new(),
    ));
    cases.push((
        "a block crack",
        with(
            &records,
            t1,
            &[S2CPlay::BlockBreakAnimation(s2c::BlockBreakAnimation {
                breaker_id: 900_001,
                position: at(x, 60, z),
                progress: 5,
            })],
        ),
        Vec::new(),
    ));
    cases.push((
        "a map, painted whole then in part",
        with(
            &records,
            t2,
            &[
                S2CPlay::Maps(s2c::Maps {
                    map_id: 4_242,
                    scale: 0,
                    icons: vec![s2c::MapIcon {
                        icon_type: 1,
                        x: 10,
                        z: -5,
                        direction: 3,
                    }],
                    update: Some(s2c::MapPixelUpdate {
                        width: 128,
                        height: 128,
                        min_x: 0,
                        min_y: 0,
                        data: vec![34; 128 * 128],
                    }),
                }),
                S2CPlay::Maps(s2c::Maps {
                    map_id: 4_242,
                    scale: 0,
                    icons: Vec::new(),
                    update: Some(s2c::MapPixelUpdate {
                        width: 4,
                        height: 4,
                        min_x: 20,
                        min_y: 30,
                        data: vec![18; 16],
                    }),
                }),
            ],
        ),
        Vec::new(),
    ));

    // ---- entities ----
    cases.push((
        "a player's look",
        with(
            &records,
            s,
            &[S2CPlay::EntityLook(s2c::EntityLook {
                entity_id: p,
                yaw: Angle(64),
                pitch: Angle(10),
                on_ground: true,
            })],
        ),
        vec![p],
    ));
    cases.push((
        "a bare entity packet (the player stands no more)",
        with(
            &records,
            s,
            &[S2CPlay::Entity(s2c::Entity { entity_id: p })],
        ),
        Vec::new(),
    ));
    cases.push((
        "a player's attributes",
        with(
            &records,
            s,
            &[S2CPlay::EntityProperties(s2c::EntityProperties {
                entity_id: p,
                properties: vec![s2c::AttributePropertySnapshot {
                    key: "generic.movementSpeed".into(),
                    base_value: 0.2,
                    modifiers: Vec::new(),
                }],
            })],
        ),
        Vec::new(),
    ));
    cases.push((
        "a player riding another",
        with(
            &records,
            s,
            &[S2CPlay::EntityAttach(s2c::EntityAttach {
                entity_id: p,
                vehicle_entity_id: q,
                attach_type: s2c::AttachType::Vehicle,
            })],
        ),
        Vec::new(),
    ));
    let zombie = S2CPlay::SpawnMob(s2c::SpawnMob {
        entity_id: 900_002,
        entity_type: 54,
        x: x * 32,
        y: 120 * 32,
        z: z * 32,
        yaw: Angle(0),
        pitch: Angle(0),
        head_yaw: Angle(0),
        velocity_x: 0,
        velocity_y: 0,
        velocity_z: 0,
        metadata: Vec::new(),
    });
    cases.push((
        "a mob on a player's lead",
        with(
            &with(&records, t2, &[zombie]),
            s,
            &[S2CPlay::EntityAttach(s2c::EntityAttach {
                entity_id: 900_002,
                vehicle_entity_id: p,
                attach_type: s2c::AttachType::Leash,
            })],
        ),
        Vec::new(),
    ));
    let bed = S2CPlay::UseBed(s2c::UseBed {
        player_id: p,
        bed_position: at(x, 70, z),
    });
    cases.push((
        "a player in bed",
        with(&records, s, std::slice::from_ref(&bed)),
        Vec::new(),
    ));
    cases.push((
        "a player in bed, then up",
        with(
            &with(&records, t1, &[bed]),
            s,
            &[S2CPlay::Animation(s2c::Animation {
                entity_id: p,
                animation_type: 2,
            })],
        ),
        Vec::new(),
    ));
    let item = |id: i32| {
        [
            S2CPlay::SpawnObject(s2c::SpawnObject {
                entity_id: id,
                object_type: 2,
                x: x * 32,
                y: 100 * 32,
                z: z * 32,
                pitch: Angle(0),
                yaw: Angle(0),
                data: 1,
                velocity: Some((0, 0, 0)),
            }),
            S2CPlay::EntityMetadata(s2c::EntityMetadata {
                entity_id: id,
                metadata: vec![mc_protocol::MetadataEntry {
                    index: 10,
                    value: mc_protocol::MetadataValue::ItemStack(Some(mc_protocol::ItemStack {
                        item_id: 1,
                        count: 3,
                        damage: 0,
                        nbt: None,
                    })),
                }],
            }),
        ]
    };
    cases.push((
        "objects: a dropped item and an experience orb",
        with(
            &records,
            t2,
            &[
                item(900_003)[0].clone(),
                item(900_003)[1].clone(),
                S2CPlay::SpawnExperienceOrb(s2c::SpawnExperienceOrb {
                    entity_id: 900_004,
                    x: x * 32,
                    y: 100 * 32,
                    z: z * 32 + 32,
                    xp_value: 7,
                }),
            ],
        ),
        vec![900_003, 900_004],
    ));
    cases.push((
        "an item picked up",
        with(
            &with(&records, t2, &item(900_005)),
            t1,
            &[S2CPlay::CollectItem(s2c::CollectItem {
                collected_entity_id: 900_005,
                collector_entity_id: p,
            })],
        ),
        vec![900_005],
    ));

    // ---- what the server sets whole ----
    cases.push((
        "the difficulty",
        with(
            &records,
            t2,
            &[S2CPlay::ServerDifficulty(s2c::ServerDifficulty {
                difficulty: s2c::ServerDifficultyLevel::Hard,
            })],
        ),
        Vec::new(),
    ));
    cases.push((
        "the camera on a player",
        with(
            &records,
            s,
            &[S2CPlay::Camera(s2c::Camera { entity_id: p })],
        ),
        Vec::new(),
    ));
    let game_state =
        |reason, value| S2CPlay::ChangeGameState(s2c::ChangeGameState { reason, value });
    cases.push((
        "rain, thunder and a game mode",
        with(
            &records,
            t2,
            &[
                game_state(s2c::GameStateReason::BeginRaining, 0.0),
                game_state(s2c::GameStateReason::RainLevelChange, 0.6),
                game_state(s2c::GameStateReason::ThunderLevelChange, 0.4),
                game_state(s2c::GameStateReason::ChangeGameMode, 2.0),
            ],
        ),
        Vec::new(),
    ));
    let mut brand = PacketBuffer::new();
    brand.write_string("test server");
    cases.push((
        "the server's brand",
        with(
            &records,
            t2,
            &[S2CPlay::PluginMessage(s2c::PluginMessage {
                channel: "MC|Brand".into(),
                data: brand.as_slice().to_vec(),
            })],
        ),
        Vec::new(),
    ));

    // ---- titles and teams ----
    let times = |fade_in_ticks, stay_ticks, fade_out_ticks| {
        S2CPlay::Title(s2c::Title::SetTimes {
            fade_in_ticks,
            stay_ticks,
            fade_out_ticks,
        })
    };
    let titled = with(
        &records,
        t3,
        &[
            times(10, 70, 20),
            S2CPlay::Title(s2c::Title::SetSubtitle { text: text("sub") }),
            S2CPlay::Title(s2c::Title::SetTitle { text: text("one") }),
        ],
    );
    let titled = with(&titled, t2, &[S2CPlay::Title(s2c::Title::Reset)]);
    cases.push((
        "titles: shown, reset, cleared, timed again",
        with(
            &with(&titled, t1, &[S2CPlay::Title(s2c::Title::Clear)]),
            s,
            &[
                S2CPlay::Title(s2c::Title::SetTitle { text: text("two") }),
                times(5, 50, 5),
            ],
        ),
        Vec::new(),
    ));
    let team = |name: &str, action| {
        S2CPlay::Teams(s2c::Teams {
            team_name: name.into(),
            action,
        })
    };
    let info = |prefix: &str| s2c::TeamInfo {
        display_name: "team".into(),
        prefix: prefix.into(),
        suffix: String::new(),
        friendly_flags: 0,
        name_tag_visibility: "always".into(),
        color: -1,
    };
    cases.push((
        "teams: a player taken by a team that then goes",
        with(
            &with(
                &records,
                t3,
                &[
                    team(
                        "red",
                        s2c::TeamsAction::Create {
                            info: info(""),
                            players: Vec::new(),
                        },
                    ),
                    team(
                        "blue",
                        s2c::TeamsAction::Create {
                            info: info(""),
                            players: vec!["Steve".into(), "Alex".into()],
                        },
                    ),
                ],
            ),
            t2,
            &[
                team(
                    "red",
                    s2c::TeamsAction::AddPlayers {
                        players: vec!["Steve".into()],
                    },
                ),
                team("red", s2c::TeamsAction::Remove),
                team("blue", s2c::TeamsAction::UpdateInfo { info: info("[B] ") }),
            ],
        ),
        Vec::new(),
    ));

    // ---- the recording client's own records ----
    let mut hidden = Vec::new();
    EventRecord::HudHidden(true).encode_into(&mut hidden);
    let mut with_f1 = records.clone();
    let index = with_f1.partition_point(|record| record.time <= t1);
    with_f1.insert(
        index,
        Record {
            time: t1,
            stream: StreamId::Client(KIND_EVENT),
            payload: hidden,
        },
    );
    cases.push(("the HUD hidden (F1)", with_f1, Vec::new()));
    let mut turned = records.clone();
    let last_tick = turned
        .iter()
        .rposition(|record| record.time <= s && record.stream == StreamId::Client(KIND_TICK))
        .expect("a tick before the start");
    let mut tick = TickRecord::decode(&turned[last_tick].payload).expect("a tick record");
    tick.third_person_view = 1;
    tick.held_slot = (tick.held_slot + 4) % 9;
    turned[last_tick].payload = tick.encode();
    cases.push((
        "the view and the held slot of the last tick",
        turned,
        Vec::new(),
    ));

    // Each case: the recording seeked to the start, and the clip.
    let mut failures = Vec::new();
    for (name, case, watched) in &cases {
        let recorded = seen_in(&meta, case, s);
        let changed = recorded.text != scene.text
            || watched.iter().any(|id| {
                recorded.objects.get(id) != scene.objects.get(id)
                    || recorded.rotations.get(id) != scene.rotations.get(id)
            });
        let (clip_meta, clip, clip_start) = clip_of(&meta, case, s, e);
        let in_clip = seen_in(&clip_meta, &clip, clip_start);
        let differences = differences(&recorded, &in_clip, watched);
        println!(
            "{name}: {}{}",
            if differences.is_empty() {
                "as recorded"
            } else {
                "DIFFERS"
            },
            if changed || *name == "nothing added" {
                ""
            } else {
                " (the recording shows no change at the start)"
            }
        );
        if !differences.is_empty() {
            failures.push(format!("{name}:{}", differences.join("\n  ")));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

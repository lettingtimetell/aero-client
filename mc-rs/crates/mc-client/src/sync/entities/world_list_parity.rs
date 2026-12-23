//! The world's list of entities ([`super::world_list`]) against the real 1.8.9 client.
//!
//! `javaref/EntityListRef.java` sends the game's own classes random packets: entities spawn, move,
//! mount, die and go, and columns come and go under them. After every tick it writes down which
//! entities are in the list, in its order, how many updates each has had, where it stands, and who
//! is out of the list. Here the same packets go through `sync::dispatch`, and every tick must leave
//! the same. The head of the recorder explains the file, and what is not in it.

use std::collections::HashMap;

use mc_math::DVec3;
use mc_protocol::play::{s2c, S2CPlay};
use mc_protocol::{Angle, ItemStack, MetadataEntry, MetadataValue};

use super::TrackedEntity;
use crate::sync::dispatch;
use crate::sync::state::ClientState;

const RECORDED: &str = include_str!("../../../tests/fixtures/entity_list.txt");

/// Where everything spawns and is moved to, along the row of columns, in 32nds of a block.
const Y: i32 = 70 * 32;
const Z: i32 = 8 * 32 + 16;

/// One scenario on this side.
struct Replay {
    state: ClientState,
    ticks: u32,
    /// The tick in which an entity came back into the list; none for one a packet put there.
    came_back: HashMap<i32, u32>,
    /// Where the game's entities stand: the file tells only when that changes.
    places: HashMap<i32, DVec3>,
}

impl Replay {
    fn new() -> Self {
        let mut replay = Self {
            state: ClientState::new(),
            ticks: 0,
            came_back: HashMap::new(),
            places: HashMap::new(),
        };
        replay.apply(S2CPlay::JoinGame(s2c::JoinGame {
            entity_id: 77,
            hardcore_mode: false,
            game_mode: 1,
            dimension: 0,
            difficulty: 2,
            max_players: 20,
            level_type: "default".into(),
            reduced_debug_info: false,
        }));
        replay
    }

    fn apply(&mut self, packet: S2CPlay) {
        dispatch::apply(&mut self.state, packet, &mut Vec::new()).expect("a valid packet");
    }

    /// Play a line of the file. An error tells what a tick left that the game's did not.
    fn step(&mut self, line: &str) -> Result<(), String> {
        let words: Vec<&str> = line.split(' ').collect();
        let number = |at: usize| words[at].parse::<i32>().expect("a number");
        match words[0] {
            "=" => return self.tick(line),
            "spawn" => self.spawn(number(1), words[2], number(3)),
            "load" => self.apply(column(number(1), true)),
            "unload" => self.apply(column(number(1), false)),
            "move" => self.apply(S2CPlay::EntityTeleport(s2c::EntityTeleport {
                entity_id: number(1),
                x: number(2),
                y: Y,
                z: Z,
                yaw: Angle(0),
                pitch: Angle(0),
                on_ground: true,
            })),
            "destroy" => self.apply(S2CPlay::DestroyEntities(s2c::DestroyEntities {
                entity_ids: vec![number(1)],
            })),
            "kill" => self.apply(S2CPlay::EntityStatus(s2c::EntityStatus {
                entity_id: number(1),
                opcode: 3,
            })),
            "mount" => self.apply(S2CPlay::EntityAttach(s2c::EntityAttach {
                entity_id: number(1),
                vehicle_entity_id: number(2),
                attach_type: s2c::AttachType::Vehicle,
            })),
            other => panic!("unknown step {other}"),
        }
        Ok(())
    }

    fn spawn(&mut self, entity_id: i32, kind: &str, x: i32) {
        self.came_back.remove(&entity_id);
        let zero = Angle(0);
        let mob = |entity_type: u8| {
            S2CPlay::SpawnMob(s2c::SpawnMob {
                entity_id,
                entity_type,
                x,
                y: Y,
                z: Z,
                yaw: zero,
                pitch: zero,
                head_yaw: zero,
                velocity_x: 0,
                velocity_y: 0,
                velocity_z: 0,
                metadata: vec![MetadataEntry {
                    index: 6,
                    value: MetadataValue::Float(10.0),
                }],
            })
        };
        let object = |object_type: i8| {
            S2CPlay::SpawnObject(s2c::SpawnObject {
                entity_id,
                object_type,
                x,
                y: Y,
                z: Z,
                pitch: zero,
                yaw: zero,
                data: 0,
                velocity: None,
            })
        };
        self.apply(match kind {
            "player" => S2CPlay::SpawnPlayer(s2c::SpawnPlayer {
                entity_id,
                player_uuid: uuid::Uuid::from_u128(entity_id as u128),
                x,
                y: Y,
                z: Z,
                yaw: zero,
                pitch: zero,
                current_item: 0,
                metadata: Vec::new(),
            }),
            "zombie" => mob(54),
            "pig" => mob(90),
            "orb" => S2CPlay::SpawnExperienceOrb(s2c::SpawnExperienceOrb {
                entity_id,
                x,
                y: Y,
                z: Z,
                xp_value: 1,
            }),
            "boat" => object(1),
            "item" => object(2),
            "cart" => object(10),
            "tnt" => object(50),
            "snowball" => object(61),
            "eye" => object(72),
            "stand" => object(78),
            other => panic!("unknown kind {other}"),
        });
        if kind == "item" {
            self.apply(S2CPlay::EntityMetadata(s2c::EntityMetadata {
                entity_id,
                metadata: vec![MetadataEntry {
                    index: 10,
                    value: MetadataValue::ItemStack(Some(ItemStack {
                        item_id: 260,
                        count: 1,
                        damage: 0,
                        nbt: None,
                    })),
                }],
            }));
        }
        // The constructors of an item, of primed TNT and of an orb throw them at random.
        self.apply(S2CPlay::EntityVelocity(s2c::EntityVelocity {
            entity_id,
            motion_x: 0,
            motion_y: 0,
            motion_z: 0,
        }));
    }

    /// A tick, and what the file says of it: `= ID,AGE,FLAGS[,X,Y,Z]... | ID...`.
    fn tick(&mut self, line: &str) -> Result<(), String> {
        let waiting = self.state.entities.reentry.clone();
        self.state
            .entities
            .tick_interpolation(&mut self.state.world);
        self.ticks += 1;

        let tracker = &self.state.entities;
        let mut list: Vec<(i32, &TrackedEntity)> = tracker.iter().collect();
        for (id, _) in list.iter().filter(|(id, _)| waiting.contains(id)) {
            self.came_back.insert(*id, self.ticks);
        }
        // Those that came back in one tick stand by id in the file.
        let back = |id: i32| self.came_back.get(&id);
        for together in list.chunk_by_mut(|a, b| back(a.0).is_some() && back(a.0) == back(b.0)) {
            together.sort_unstable_by_key(|(id, _)| *id);
        }
        let mut out: Vec<i32> = tracker.reentry.iter().copied().collect();
        out.sort_unstable();

        let (entries, queue) = line[1..].split_once(" |").expect("a list and a queue");
        let entries: Vec<Vec<&str>> = entries
            .split_whitespace()
            .map(|entry| entry.split(',').collect())
            .collect();
        let ours: Vec<i32> = list.iter().map(|(id, _)| *id).collect();
        let theirs = ids(entries.iter().map(|entry| entry[0]));
        if ours != theirs {
            return Err(format!("the list is {ours:?}, the original's {theirs:?}"));
        }
        let theirs = ids(queue.split_whitespace());
        if out != theirs {
            return Err(format!("out of the list are {out:?}, there {theirs:?}"));
        }
        for ((id, tracked), entry) in list.iter().zip(&entries) {
            if let [x, y, z] = entry[3..] {
                let bits = |word| u64::from_str_radix(word, 16).expect("the bits of a double");
                let place = [x, y, z].map(|word| f64::from_bits(bits(word)));
                self.places.insert(*id, DVec3::from_array(place));
            }
            let ours = (
                tracked.render.ticks_existed,
                tracked.in_column,
                tracked.position(&self.state.world),
            );
            let theirs = (
                entry[1].parse::<u32>().expect("an age"),
                entry[2].contains('c'),
                self.places[id],
            );
            if ours != theirs {
                let kind = tracked.kind;
                return Err(format!(
                    "{id} ({kind:?}): its age, whether its column is there and its place are \
                     {ours:?}, the original's {theirs:?}"
                ));
            }
        }
        Ok(())
    }
}

fn ids<'a>(words: impl Iterator<Item = &'a str>) -> Vec<i32> {
    words.map(|id| id.parse().expect("an id")).collect()
}

/// The column at chunk (`x`, 0), air over a stone floor at y 63, or its unload.
fn column(x: i32, loaded: bool) -> S2CPlay {
    let mut data = Vec::new();
    if loaded {
        data.resize(mc_world::expected_chunk_data_len(1 << 3, true, true), 0);
        for block in data[15 * 256 * 2..16 * 256 * 2].chunks_exact_mut(2) {
            block[0] = 1 << 4;
        }
    }
    S2CPlay::ChunkData(mc_protocol::chunk::ChunkData {
        chunk_x: x,
        chunk_z: 0,
        ground_up_continuous: true,
        primary_bit_mask: if loaded { 1 << 3 } else { 0 },
        data,
    })
}

/// Play a recording: how many scenarios it has, and ticks.
fn play(recorded: &str) -> (u32, u32) {
    let (mut scenarios, mut ticks) = (0, 0);
    let mut wrong = Vec::new();
    for scenario in recorded.split("scenario ").skip(1) {
        let mut lines = scenario.lines().enumerate();
        let (_, name) = lines.next().expect("its number");
        let mut replay = Replay::new();
        for (step, line) in lines {
            if let Err(what) = replay.step(line) {
                let tick = replay.ticks;
                wrong.push(format!("scenario {name}, step {step}, tick {tick}: {what}"));
                break;
            }
        }
        scenarios += 1;
        ticks += replay.ticks;
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    (scenarios, ticks)
}

#[test]
fn the_list_is_the_originals_after_every_tick() {
    let (scenarios, ticks) = play(RECORDED);
    assert!(scenarios > 20 && ticks > 1000, "{scenarios} and {ticks}");
}

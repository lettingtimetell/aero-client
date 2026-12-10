//! A clip starts from the state at its start.
//!
//! The SkyWars scene, recorded by the real recorder with the frame loop's replay hooks (the
//! packets, one tick and its record, a frame record and the screen records every 50 ms), with
//! "Record every game" and the clip key; the clip key 60 s in keeps 40-60 s. Then:
//!
//! 1. **The clip holds no earlier packet:** every packet record before the clip's start is in its
//!    state (its prefix blocks), and the state holds no packet that only happens (a move, a
//!    sound, particles, an animation).
//! 2. **It shows what the recording shows there:** the recording seeked to the clip's start and
//!    the clip opened (each in a fresh viewer) have the same world (every block and biome of
//!    every loaded column), the same mobs and players (kind, server position, ground, head,
//!    equipment, metadata, rider; drawn exactly where the recording draws each one that finished
//!    gliding, the others at their last server position), the same player, the same HUD state
//!    (health, food, experience, effects, hotbar, inventory, titles, chat, tab list,
//!    scoreboard), the same world clock, weather and border; and again after the clip played to
//!    its end and was sought back to its start. What only the client's own simulation changes
//!    (light it corrects, objects it moves) is compared and printed.
//! 3. **Older clips still play:** a clip cut the old way (every record from the world's join)
//!    opens at its window with the same state, every mob and player drawn exactly where the
//!    recording draws it.
//!
//! Needs the vanilla jar (`MC_JARS_DIR`) and the SkyWars capture (in the tree, or
//! `MC_SKYWARS_CAPTURE`); no GPU, no network (skin downloads off).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::time::{Duration, Instant};

use mc_math::DVec3;
use mc_physics::state::MoveInput;
use mc_render::KeyBindings;
use mc_replay::{Library, Reader, Record, ReplayKind, StreamId};

use super::super::super::super::Client;
use super::super::ids;
use super::{client, open, skywars_capture};

// Every family of state a clip's state keeps, case by case.
mod families;
// A full recording's saved states: written, used by a viewer's seek, and
// kept away from exact seeks.
mod saved_states;

/// The scene's frames are 50 ms of capture and of frame clock each: one tick a frame.
const STEP_MICROS: u64 = 50_000;
/// The clip key's frame (60 s in) and the clip's length (20 s).
const CLIP_FRAME: usize = 1_200;
const CLIP_SECONDS: f32 = 20.0;

/// A client for these tests: offline, its game dir in a temp folder, and no skin downloads
/// (the scene's players are real accounts; nothing may be fetched for them).
fn quiet_client() -> Option<(Client, tempfile::TempDir)> {
    let (mut client, dir) = client()?;
    client.set_skin_downloads(false);
    Some((client, dir))
}

/// Record the scene; returns the game dir with the recording and the clip in it.
fn record_scene() -> Option<tempfile::TempDir> {
    let (mut client, dir) = quiet_client()?;
    let Some((path, capture)) = skywars_capture() else {
        panic!("the SkyWars bench capture is missing (set MC_SKYWARS_CAPTURE)");
    };
    client.mods.settings.set_enabled("replay", true);
    client.mods.settings.set_key("replay", ids::KEY_CLIP, 88); // F12
    client
        .mods
        .settings
        .set_f32("replay", ids::CLIP_LENGTH, CLIP_SECONDS);
    let frames = open(&mut client, &capture, &path, STEP_MICROS);
    assert!(frames > CLIP_FRAME + 200, "the scene is about 80 s");
    let keys = KeyBindings::vanilla();
    let start = Instant::now();
    client.rec.sync(&client.mods.settings);
    for frame in 0..frames {
        // `before_ticks`: the recorder's frame, then the packets.
        client.rec_frame(start + Duration::from_micros(STEP_MICROS) * frame as u32);
        client.poll_in_place();
        // `tick`: the tick record around `Client::tick`.
        let (yaw, pitch) = client
            .session
            .as_ref()
            .and_then(crate::session::Session::predictor)
            .map_or((0.0, 0.0), |predictor| {
                (predictor.state.yaw, predictor.state.pitch)
            });
        client.tw_rb_tick_begin(&keys);
        let input = MoveInput {
            yaw,
            pitch,
            ..MoveInput::default()
        };
        Client::tick(&mut client, &input);
        client.tw_rb_tick_end();
        // `frame`: the frame record and the screen records.
        client.tw_rb_frame_begin(0.0);
        client.nw_rb_gui_begin(854, 480);
        if frame == CLIP_FRAME {
            client.rec.clip_key();
        }
    }
    // Leave: the recording is finished; wait for it and the clip.
    client.session = None;
    client.rec_frame(Instant::now() + Duration::from_secs(120));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !client.rec.jobs.is_empty() {
        assert!(Instant::now() < deadline, "the files were not written");
        std::thread::sleep(Duration::from_millis(10));
        client.rec_poll_jobs();
    }
    client.rec_shutdown();
    Some(dir)
}

/// A clip's records, split into its state (the records of its prefix blocks) and its own.
fn split_state(path: &Path) -> (Reader, Vec<Record>, Vec<Record>) {
    let reader = Reader::open(path).expect("the clip opens");
    let mut state = Vec::new();
    let mut own = Vec::new();
    let mut cursor = reader.cursor();
    let mut block_records = reader
        .blocks()
        .iter()
        .flat_map(|block| std::iter::repeat_n(block.prefix, block.records as usize))
        .collect::<Vec<_>>()
        .into_iter();
    while let Some(record) = cursor.next().expect("record") {
        if block_records.next().unwrap_or(false) {
            state.push(record.to_record());
        } else {
            own.push(record.to_record());
        }
    }
    (reader, state, own)
}

fn packet_id(payload: &[u8]) -> u8 {
    payload.first().copied().unwrap_or(0xFF)
}

/// Whether a recorded packet only happens (a move, a sound, particles, an animation, a
/// keep-alive): state never needs one. The state's one move is the zero step that tells a
/// spawned mob or player it stands on the ground (`0x15` with no delta).
fn is_moment(payload: &[u8]) -> bool {
    match packet_id(payload) {
        0x15 => {
            // id, entity id (varint), dx, dy, dz, on ground.
            let at = 1 + payload[1..]
                .iter()
                .position(|byte| byte & 0x80 == 0)
                .map_or(payload.len(), |end| end + 1);
            payload.get(at..at + 3) != Some(&[0, 0, 0][..])
        }
        id => matches!(
            id,
            0x00 | 0x0B | 0x14 | 0x16..=0x18 | 0x28 | 0x29 | 0x2A | 0x2C
        ),
    }
}

/// What the viewer shows at its current time, as text (exact) and the entities' drawn places.
struct Seen {
    /// Compared exactly.
    text: String,
    /// `(living, finished gliding, drawn position, server position / 32)` by network id.
    entities: BTreeMap<i32, (bool, bool, DVec3, DVec3)>,
    /// Each loaded column's light (block and sky light), by column.
    light: BTreeMap<(i32, i32), u64>,
    /// Each loaded column's biome array, by column (`0xFF`: not generated yet).
    biomes: BTreeMap<(i32, i32), [u8; 256]>,
    /// Each loaded column's sections that hold anything but air, for the message when the
    /// columns differ.
    sections: BTreeMap<(i32, i32), Solid>,
    /// The objects the client moves itself (every entity but mobs and players), by network id.
    objects: BTreeMap<i32, String>,
    /// The column the player stands in.
    player_column: Option<(i32, i32)>,
    /// Where each mob and player is turning to (the server's last look), by network id.
    rotations: BTreeMap<i32, (f32, f32)>,
    /// The player's collision box `(min, max)` (also in `text`).
    player_box: Option<(DVec3, DVec3)>,
}

/// The attributes the digest prints for an entity that has them.
const ATTRIBUTES: [&str; 5] = [
    "generic.maxHealth",
    "generic.followRange",
    "generic.knockbackResistance",
    "generic.movementSpeed",
    "generic.attackDamage",
];

/// A column's sections that hold anything but air: `(index, block ids)`.
type Solid = Vec<(usize, Vec<u16>)>;

/// What a clip starts from, and so where it draws a mob or player still gliding in the
/// recording.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Start {
    /// A state: at the entity's last server position.
    State,
    /// The world's history (an old-style clip): exactly where the recording draws it.
    History,
    /// A saved state some ticks before (a viewer's jump): it glides from
    /// where the state put it, so it is drawn near where the recording draws it (how near is
    /// printed); one that finished gliding, exactly there.
    Jump,
}

/// Drop every `index: {...}` map from a Debug dump (an NBT compound's name lookup, printed in a
/// different order each time it is decoded; the entries themselves stay).
fn without_hash_indexes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("index: {") {
        out.push_str(&rest[..at]);
        let mut depth = 0usize;
        let mut end = rest.len();
        for (offset, ch) in rest[at..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = at + offset + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        out.push_str("index: _");
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Replace the number after each `name: ` with `_` (process-wide revision counters: identities,
/// not state).
fn without_numbers_after(text: &str, names: &[&str]) -> String {
    let mut out = text.to_owned();
    for name in names {
        let key = format!("{name}: ");
        let mut result = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(at) = rest.find(&key) {
            let value_start = at + key.len();
            result.push_str(&rest[..value_start]);
            let value_len = rest[value_start..]
                .find(|c: char| !(c.is_ascii_digit() || c == '-'))
                .unwrap_or(rest.len() - value_start);
            result.push('_');
            rest = &rest[value_start + value_len..];
        }
        result.push_str(rest);
        out = result;
    }
    out
}

fn seen(client: &Client) -> Seen {
    let mut out = String::new();
    let mut entities = BTreeMap::new();
    let mut light = BTreeMap::new();
    let mut biomes = BTreeMap::new();
    let mut sections = BTreeMap::new();
    let mut objects = BTreeMap::new();
    let mut player_column = None;
    let mut rotations = BTreeMap::new();
    let mut player_box = None;
    let _ = writeln!(
        out,
        "tick {} hud {}",
        client.tick, client.hud.update_counter
    );
    let Some(session) = client.session.as_ref() else {
        out.push_str("no session\n");
        return Seen {
            text: out,
            entities,
            light,
            biomes,
            sections,
            objects,
            player_column,
            rotations,
            player_box,
        };
    };
    let state = session.state();
    if let Some(predictor) = session.predictor() {
        let _ = writeln!(out, "player {:?}", predictor.state);
        let bb = predictor.state.aabb();
        player_box = Some((bb.min, bb.max));
        let feet = predictor.state.pos;
        player_column = Some(((feet.x.floor() as i32) >> 4, (feet.z.floor() as i32) >> 4));
    }
    // The player's metadata in index order, without its change counter (neither the order
    // indices were first set in nor how often they changed is state).
    let mut local = state.local.clone();
    let mut entries = local.metadata.0.clone();
    entries.sort_by_key(|(index, _)| *index);
    local.metadata = mc_world::entity::Metadata::from(entries);
    // What the recording client last sent the server about its position (the next movement
    // packet's baseline): a replay sends nothing, and a clip starts without that history.
    local.packet_position = DVec3::ZERO;
    local.packet_yaw = 0.0;
    local.packet_pitch = 0.0;
    let _ = writeln!(out, "local {local:?}");
    let _ = writeln!(out, "env {:?}", state.env);
    // The world: every loaded column's blocks and biomes (exactly), and its light.
    let mut columns: Vec<_> = state.world.loaded_chunks().collect();
    columns.sort_by_key(|(pos, _)| (pos.x, pos.z));
    let _ = writeln!(out, "columns {}", columns.len());
    for (pos, chunk) in columns {
        let mut blocks = std::collections::hash_map::DefaultHasher::new();
        let mut solid = Vec::new();
        let mut lights = std::collections::hash_map::DefaultHasher::new();
        for (index, section) in chunk.sections().iter().enumerate() {
            let Some(section) = section else {
                continue;
            };
            index.hash(&mut lights);
            let mut ids = Vec::with_capacity(4096);
            for y in 0..16u8 {
                for z in 0..16u8 {
                    for x in 0..16u8 {
                        ids.push(section.block(x, y, z).id);
                        section.block_light(x, y, z).hash(&mut lights);
                        section.sky_light(x, y, z).hash(&mut lights);
                    }
                }
            }
            // A section of air reads like a missing one (light updates create such sections to
            // store their light in).
            if ids.iter().any(|id| *id != 0) {
                index.hash(&mut blocks);
                ids.hash(&mut blocks);
                solid.push((index, ids));
            }
        }
        let _ = writeln!(out, "column {} {} {:016x}", pos.x, pos.z, blocks.finish());
        light.insert((pos.x, pos.z), lights.finish());
        biomes.insert((pos.x, pos.z), *chunk.biomes());
        sections.insert((pos.x, pos.z), solid);
    }
    // The entities: what the server says about each, and where it is drawn.
    let mut ids: Vec<i32> = state.entities.iter().map(|(id, _)| id).collect();
    ids.sort_unstable();
    for id in ids {
        let Some(tracked) = state.entities.get(id) else {
            continue;
        };
        let mut metadata = state
            .world
            .ecs
            .get::<&mc_world::entity::Metadata>(tracked.entity)
            .map(|metadata| metadata.0.clone())
            .unwrap_or_default();
        metadata.sort_by_key(|(index, _)| *index);
        let living = tracked.kind.is_living();
        let attributes: Vec<(&str, f64)> = ATTRIBUTES
            .iter()
            .filter_map(|key| tracked.attribute_value(key).map(|value| (*key, value)))
            .collect();
        let mut line = String::new();
        let _ = writeln!(
            line,
            "entity {id} {:?} server {:?} head {} ground {} equipment {:?} riding {:?} \
             leash {:?} sleeping {} attributes {attributes:?} metadata {:?}",
            tracked.kind,
            tracked.server_pos,
            // A head only turns on a mob or a player.
            if living {
                tracked.head_yaw.to_string()
            } else {
                "-".to_owned()
            },
            // A remote mob or player is told whether it stands; objects work it out.
            if living {
                tracked.on_ground.to_string()
            } else {
                "-".to_owned()
            },
            tracked.equipment,
            tracked.riding_entity,
            tracked.leashed_to(),
            tracked.sleeping,
            metadata,
        );
        if living {
            out.push_str(&line);
            rotations.insert(id, (tracked.target_yaw, tracked.target_pitch));
        } else {
            objects.insert(id, without_hash_indexes(&line));
        }
        let server = DVec3::new(
            f64::from(tracked.server_pos[0]) / 32.0,
            f64::from(tracked.server_pos[1]) / 32.0,
            f64::from(tracked.server_pos[2]) / 32.0,
        );
        entities.insert(
            id,
            (
                living,
                tracked.interpolation_steps == 0,
                tracked.position(&state.world),
                server,
            ),
        );
    }
    // What the server put in the world besides blocks: sign texts and how many players hold
    // each chest open (not the lid's animation), block cracks, maps; and the camera and brand.
    let mut tiles: Vec<String> = state
        .world
        .tile_entities()
        .filter_map(|(pos, tile)| match &tile.data {
            mc_world::tileent::TileData::Sign(sign) => {
                Some(format!("sign {pos:?} {:?}", sign.components))
            }
            mc_world::tileent::TileData::Chest(chest) => {
                Some(format!("chest {pos:?} {}", chest.num_players_using))
            }
            _ => None,
        })
        .collect();
    tiles.sort();
    let _ = writeln!(out, "tiles {tiles:?}");
    let mut cracks: Vec<_> = client
        .damaged_blocks
        .iter()
        .map(|(breaker, crack)| (*breaker, crack.pos, crack.stage))
        .collect();
    cracks.sort_by_key(|(breaker, _, _)| *breaker);
    let _ = writeln!(out, "cracks {cracks:?}");
    let mut maps: Vec<String> = state
        .world
        .map_data_records()
        .map(|(id, map)| {
            let mut colors = std::collections::hash_map::DefaultHasher::new();
            map.colors.hash(&mut colors);
            format!(
                "map {id} scale {} colors {:016x} {:?}",
                map.scale,
                colors.finish(),
                map.decorations
            )
        })
        .collect();
    maps.sort();
    let _ = writeln!(out, "maps {maps:?}");
    let camera = match session.render_view_target() {
        crate::session::RenderViewTarget::Local => None,
        crate::session::RenderViewTarget::Entity { network_id, .. } => Some(network_id),
    };
    let _ = writeln!(out, "camera {camera:?} brand {:?}", client.server_brand());
    // The tab list and the scoreboard, in a fixed order (they are hash maps).
    let mut players: Vec<_> = state.players.iter().collect();
    players.sort_by_key(|info| info.uuid);
    let _ = writeln!(
        out,
        "tab {} header {:?} footer {:?}",
        players.len(),
        state.players.header,
        state.players.footer
    );
    for info in players {
        let _ = writeln!(
            out,
            "tab {} {} {:?} {} {:?} {:?}",
            info.uuid,
            info.username,
            info.game_mode,
            info.ping_ms,
            info.display_name,
            info.properties
        );
    }
    let board = &state.scoreboard;
    for slot in 0..crate::sync::scoreboard::DISPLAY_SLOTS {
        if let Some(objective) = board.objective_in_display_slot(slot) {
            let _ = writeln!(
                out,
                "display {slot} {objective:?} {:?}",
                board.sorted_scores(&objective.name)
            );
        }
    }
    let mut teams: Vec<_> = board.teams().collect();
    teams.sort_by(|a, b| a.name.cmp(&b.name));
    for team in teams {
        let _ = writeln!(out, "team {team:?}");
    }
    // The HUD the mods read.
    let hud = &client.hud;
    let _ = writeln!(
        out,
        "title {:?} {:?} {} times {} {} {} action bar {:?} {} {}",
        hud.title,
        hud.subtitle,
        hud.title_timer,
        hud.title_fade_in,
        hud.title_display,
        hud.title_fade_out,
        hud.record_playing,
        hud.record_ticks,
        hud.record_is_playing,
    );
    let _ = writeln!(out, "player hud {:?}", client.player_hud);
    let mut effects: Vec<_> = client.active_effects.iter().collect();
    effects.sort_by_key(|(id, _)| **id);
    let _ = writeln!(out, "effects {effects:?}");
    let slots: Vec<_> = (0..client.player_container.slots().len())
        .map(|slot| client.player_container.slot_stack(slot))
        .collect();
    let _ = writeln!(out, "inventory {slots:?} held {}", client.held_slot());
    let _ = writeln!(out, "chat {}", client.chat.lines().len());
    for line in client.chat.lines() {
        let _ = writeln!(out, "chat {line:?}");
    }
    if let Some(playback) = client.tw_play.playback.as_deref() {
        let gui = &playback.gui;
        let _ = writeln!(
            out,
            "screen {:?} pointer {:?} container {:?} carried {:?} layout {:?}",
            gui.screen, gui.pointer, gui.container, gui.carried, gui.layout
        );
        let _ = writeln!(
            out,
            "third person {} hidden {}",
            client.third_person_view, client.hide_gui
        );
    }
    let text = without_numbers_after(
        &without_hash_indexes(&out),
        &["revision", "scores_revision", "teams_revision"],
    );
    Seen {
        text,
        entities,
        light,
        biomes,
        sections,
        objects,
        player_column,
        rotations,
        player_box,
    }
}

/// `text` with the player's collision box left out of its `player` line, and the signals the
/// tick before the start left there for the client to act on in that tick (a footstep, the block
/// stood on): a jump runs no tick there, and the client acted on them before the start.
fn without_player_box(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        if line.starts_with("player ") {
            let mut line = match line.find(", bb: Aabb {") {
                Some(at) => format!("{}, bb: _ }}", &line[..at]),
                None => line.to_owned(),
            };
            for field in ["ground_contact", "step_sound"] {
                line = without_field(&line, field);
            }
            out.push_str(&line);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// `line` (a `Debug` text) with the value of its field `field` written `_`.
fn without_field(line: &str, field: &str) -> String {
    let key = format!(", {field}: ");
    let Some(at) = line.find(&key) else {
        return line.to_owned();
    };
    let start = at + key.len();
    let mut depth = 0u32;
    let mut end = line.len();
    for (offset, ch) in line[start..].char_indices() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => {
                end = start + offset;
                break;
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                end = start + offset;
                break;
            }
            _ => {}
        }
    }
    format!("{}_{}", &line[..start], &line[end..])
}

/// Every line that differs (up to 40), then the line counts if they differ.
fn first_difference(a: &str, b: &str) -> String {
    let mut out = String::new();
    let mut shown = 0;
    for (index, (x, y)) in a.lines().zip(b.lines()).enumerate() {
        if x != y && shown < 40 {
            shown += 1;
            let _ = write!(out, "\nline {index}:\n  recording: {x}\n  clip:      {y}");
        }
    }
    let (left, right) = (a.lines().count(), b.lines().count());
    if left != right {
        let _ = write!(out, "\nlength: {left} vs {right} lines");
    }
    out
}

/// The viewer's state at `time` in the replay at `path`.
fn seen_at(path: &Path, time: Option<u64>) -> Seen {
    let Some((mut viewer, _dir)) = quiet_client() else {
        panic!("the vanilla jar went missing");
    };
    viewer.replay_open(path).expect("the replay opens");
    let time = time.unwrap_or_else(|| viewer.replay_view_range().0);
    viewer.replay_render_at(time);
    let seen = seen(&viewer);
    viewer.replay_close();
    seen
}

/// The viewer's state at the start of the window of the replay at `path`, sought back to after
/// showing its end (the seek back rebuilds the world from the file's start or a checkpoint).
fn seen_back_at_start(path: &Path) -> Seen {
    let Some((mut viewer, _dir)) = quiet_client() else {
        panic!("the vanilla jar went missing");
    };
    viewer.replay_open(path).expect("the replay opens");
    let (start, end) = viewer.replay_view_range();
    viewer.replay_render_at(end);
    assert!(viewer.replay_time() > start, "it went to the end");
    viewer.replay_render_at(start);
    let seen = seen(&viewer);
    viewer.replay_close();
    seen
}

/// `a` (the recording) and `b` (a clip) show the same thing. Every mob and player the recording
/// draws where it stands (it finished gliding toward its last server position) is drawn exactly
/// there in the clip; a clip that starts from a state draws the others at that last server
/// position, one cut the old way exactly where the recording draws them.
fn assert_same(a: &Seen, b: &Seen, start: Start, what: &str) {
    // Where the first columns that differ differ (block ids, `y` within the section).
    let mut blocks = String::new();
    for (column, mine) in &a.sections {
        let theirs = b.sections.get(column).cloned().unwrap_or_default();
        if *mine == theirs || blocks.len() > 4000 {
            continue;
        }
        let indices = |list: &[(usize, Vec<u16>)]| list.iter().map(|(i, _)| *i).collect::<Vec<_>>();
        let _ = write!(
            blocks,
            "\ncolumn {column:?}: sections {:?} against {:?}",
            indices(mine),
            indices(&theirs)
        );
        for ((index, ids), (_, other)) in mine.iter().zip(&theirs) {
            if let Some(cell) = (0..ids.len()).find(|&cell| ids[cell] != other[cell]) {
                let _ = write!(
                    blocks,
                    "; section {index} cell {cell} (y {}, z {}, x {}): {} against {}",
                    cell >> 8,
                    (cell >> 4) & 15,
                    cell & 15,
                    ids[cell],
                    other[cell]
                );
                break;
            }
        }
    }
    if start == Start::Jump {
        // A jump puts the player's box around its feet
        // (`set_position`); playing from the start moves the box every tick since the last
        // teleport, so the last bits of its float rounding differ. The box must still be the
        // same one; everything else in the text exactly the same, but for the last tick's
        // signals the client already acted on ([`without_player_box`]).
        if let (Some(mine), Some(theirs)) = (a.player_box, b.player_box) {
            let off = (mine.0 - theirs.0)
                .abs()
                .max_element()
                .max((mine.1 - theirs.1).abs().max_element());
            assert!(off < 1e-9, "{what}: the player's box is {off} blocks off");
            println!("{what}: the player's box at most {off:e} blocks off");
        }
        let (left, right) = (without_player_box(&a.text), without_player_box(&b.text));
        assert!(
            left == right,
            "{what}: {}{blocks}",
            first_difference(&left, &right)
        );
    } else {
        assert!(
            a.text == b.text,
            "{what}: {}{blocks}",
            first_difference(&a.text, &b.text)
        );
    }
    let (mut living, mut gliding) = (0, 0);
    let (mut farthest_living, mut farthest_object) = (0.0f64, 0.0f64);
    for (id, (is_living, settled, drawn, server)) in &a.entities {
        let Some((_, _, clip_drawn, _)) = b.entities.get(id) else {
            // An object only the recording has (counted with the objects below).
            assert!(!is_living, "{what}: entity {id} is missing");
            continue;
        };
        let off = (*clip_drawn - *drawn).length();
        if !is_living {
            farthest_object = farthest_object.max(off);
            continue;
        }
        living += 1;
        if !settled {
            gliding += 1;
            farthest_living = farthest_living.max(off);
        }
        if *settled || start == Start::History {
            assert_eq!(drawn, clip_drawn, "{what}: entity {id} is drawn elsewhere");
        } else if start == Start::State {
            assert_eq!(
                *clip_drawn, *server,
                "{what}: entity {id} at its server position"
            );
        }
    }
    println!(
        "{what}: {living} mobs and players, {gliding} of them still gliding in the recording, \
         drawn at most {farthest_living:.3} blocks from where the recording draws them; objects \
         at most {farthest_object:.3} blocks"
    );
    // Biomes: the same, except cells the client generates the first time it reads them (a
    // `0xFF` from the server): the recording's ticks read those around the player already.
    let mut generated = 0;
    for (column, cells) in &a.biomes {
        let other = b
            .biomes
            .get(column)
            .unwrap_or_else(|| panic!("{what}: column {column:?} is missing"));
        for (x, y) in cells.iter().zip(other) {
            if x != y {
                assert!(
                    *x == u8::MAX || *y == u8::MAX,
                    "{what}: column {column:?} has another biome"
                );
                generated += 1;
            }
        }
    }
    println!("{what}: {generated} biome cells generated in only one of them");
    // What only the client's own simulation changes: report it.
    let light_columns: Vec<(i32, i32)> = a
        .light
        .iter()
        .filter(|(column, hash)| b.light.get(*column) != Some(*hash))
        .map(|(column, _)| *column)
        .collect();
    println!(
        "{what}: light differs in columns {light_columns:?} (the player stands in {:?})",
        a.player_column
    );
    let light_columns = light_columns.len();
    let ids: std::collections::BTreeSet<i32> =
        a.objects.keys().chain(b.objects.keys()).copied().collect();
    let (mut only_recording, mut only_clip, mut changed) = (Vec::new(), Vec::new(), Vec::new());
    for id in &ids {
        match (a.objects.get(id), b.objects.get(id)) {
            (Some(x), Some(y)) if x != y => changed.push(*id),
            (Some(_), None) => only_recording.push(*id),
            (None, Some(_)) => only_clip.push(*id),
            _ => {}
        }
    }
    println!(
        "{what}: light differs in {light_columns} of {} columns; of {} objects, {} only in the \
         recording {only_recording:?}, {} only in the clip {only_clip:?}, {} differ {changed:?}",
        a.light.len(),
        ids.len(),
        only_recording.len(),
        only_clip.len(),
        changed.len()
    );
    for id in changed.iter().take(3) {
        print!(
            "{what}: object {id}\n  recording: {}  clip:      {}",
            a.objects[id], b.objects[id]
        );
    }
    for id in only_recording.iter().take(2) {
        print!("{what}: only in the recording: {}", a.objects[id]);
    }
    for id in only_clip.iter().take(2) {
        print!("{what}: only in the clip: {}", b.objects[id]);
    }
}

/// The whole proof (see the module docs).
#[test]
fn a_clip_from_the_middle_starts_from_the_state_at_its_start() {
    let Some(dir) = record_scene() else {
        return;
    };
    let library = Library::new(dir.path());
    let recordings = library.list_dir(false);
    assert_eq!(recordings.len(), 1, "{recordings:?}");
    let recording = recordings[0].path.clone();
    let clips = library.list_dir(true);
    assert_eq!(clips.len(), 1, "{clips:?}");
    let clip = clips[0].path.clone();

    // 1. No earlier packet.
    let (reader, state, own) = split_state(&clip);
    let meta = reader.meta().clone();
    let ReplayKind::Clip { start, end } = meta.kind else {
        panic!("a clip: {:?}", meta.kind);
    };
    assert_eq!(end - start, (CLIP_SECONDS * 1e6) as u64);
    let early: Vec<(u64, u8)> = own
        .iter()
        .filter(|record| record.stream == StreamId::Packet && record.time <= start)
        .map(|record| (record.time, packet_id(&record.payload)))
        .collect();
    assert!(
        early.is_empty(),
        "the clip holds {} packets from before its start ({start} µs) outside its state, the \
         first {:?}",
        early.len(),
        &early[..early.len().min(5)]
    );
    assert_eq!(
        meta.tags.get(mc_replay::STATE_TAG).map(String::as_str),
        Some("1"),
        "it says it starts from a state"
    );
    let moments: Vec<u8> = state
        .iter()
        .filter(|record| record.stream == StreamId::Packet && is_moment(&record.payload))
        .map(|record| packet_id(&record.payload))
        .collect();
    assert!(moments.is_empty(), "the state holds moments: {moments:?}");
    let state_packets = state
        .iter()
        .filter(|record| record.stream == StreamId::Packet)
        .count();
    let own_packets = own
        .iter()
        .filter(|record| record.stream == StreamId::Packet)
        .count();

    // Sizes: this clip, and the same window cut the old way from the recording.
    let source = Reader::open(&recording).expect("the recording opens");
    let start_in_recording = meta.clock_base + start;
    let old_clip = dir.path().join("old-style.aeroreplay");
    let cut = mc_replay::cut_file(
        &source,
        (start_in_recording, meta.clock_base + end),
        &old_clip,
        |_| true,
    )
    .expect("the old cut");
    let new_bytes = std::fs::metadata(&clip).expect("clip").len();
    let recording_packets = source
        .records()
        .filter(|record| record.as_ref().is_ok_and(|r| r.stream == StreamId::Packet))
        .count();
    println!(
        "clip of {CLIP_SECONDS} s at {:.1} s: {new_bytes} bytes ({state_packets} state packets \
         in {} bytes + {own_packets} of its own) against {} bytes cut the old way \
         ({recording_packets} packets in the recording, {} bytes)",
        start_in_recording as f64 / 1e6,
        reader
            .blocks()
            .iter()
            .filter(|block| block.prefix)
            .map(|block| u64::from(block.stored_len))
            .sum::<u64>(),
        cut.finished.bytes,
        source.file_len(),
    );
    // What the viewer applies before the window's first frame, in each.
    let old_reader = Reader::open(&old_clip).expect("the old cut opens");
    let old_start = old_reader.meta().window().0;
    let old_lead_in = old_reader
        .records()
        .filter(|record| record.as_ref().is_ok_and(|r| r.time <= old_start))
        .count();
    let new_lead_in = state.len() + own.iter().filter(|r| r.time <= start).count();
    println!(
        "records applied before the first frame: {new_lead_in} from the state against \
         {old_lead_in} in the old cut"
    );
    assert!(new_lead_in < old_lead_in);
    assert!(
        new_bytes < cut.finished.bytes,
        "smaller than the old cut: {new_bytes} vs {}",
        cut.finished.bytes
    );

    // 2. The same state at its first frame as the recording seeked there.
    let in_recording = seen_at(&recording, Some(start_in_recording));
    let in_clip = seen_at(&clip, None);
    assert_same(&in_recording, &in_clip, Start::State, "the clip");
    // The same after playing to the clip's end and seeking back to its start.
    let back_in_clip = seen_back_at_start(&clip);
    assert_same(
        &in_recording,
        &back_in_clip,
        Start::State,
        "the clip, sought back to its start",
    );

    // 3. A clip cut the old way still opens at its window, showing the same.
    let in_old_clip = seen_at(&old_clip, None);
    assert_same(
        &in_recording,
        &in_old_clip,
        Start::History,
        "the old-style clip",
    );
}

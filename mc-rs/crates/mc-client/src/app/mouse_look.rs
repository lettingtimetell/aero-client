//! Mouse look: each frame's turn from the mouse, and each tick's smooth-camera filter.
//!
//! java: vanilla 1.8.9's `EntityRenderer.updateCameraAndRender` (from `mouseXYChange` to
//! `thePlayer.setAngles(f2, f3 * (float)i)`), `EntityRenderer.updateRenderer` (the smooth
//! camera's `MouseFilter`s), `Entity.setAngles`. Vanilla 1.7.10 does the same arithmetic; only
//! its smooth camera leaves the filters alone while the setting is off
//! ([`Client::smooth_camera_kept_v5`]).
//!
//! The tests replay `javaref/mouse_look_ref.txt` (`javaref/MouseLookRef.java`, Java's own float
//! and double arithmetic on the Java 8 runtime) through these two functions and require every
//! frame's yaw and pitch to the bit, in both versions.

use mc_render::{Camera, InputState};

use super::Client;

impl Client {
    /// One frame's mouse look: the counts since the last frame, through the sensitivity curve,
    /// the smooth camera and invert-Y, turn the local player.
    pub(super) fn mouse_look_frame(
        &mut self,
        input: &mut InputState,
        camera: &mut Camera,
        partial_ticks: f32,
    ) {
        // Zoom's "sensitivity while zoomed" is a vanilla `mouseSensitivity`
        // (`look_sensitivity`), never a scale on the finished delta. The arguments are
        // vanilla's own (`deltaY` up), so the filters and `setAngles` see vanilla's numbers,
        // the signs of zeros included.
        let (yaw, pitch) = input.look_arguments(self.look_sensitivity());
        let smooth = self.smooth_camera_on();
        // 1.7.10 passes the delta through without touching the filters while its smooth
        // camera setting is off (`app/ui_v5.rs`).
        let (yaw, pitch) = if self.smooth_camera_kept_v5(smooth) {
            (yaw, pitch)
        } else {
            self.smooth_camera.apply(yaw, pitch, partial_ticks, smooth)
        };
        // java applies `invertMouse` after the smooth filter, immediately before setAngles
        // (`f3 * (float)i`). Keeping the sign out of MouseFilter state matters when the setting
        // changes.
        let invert = if self.settings.invert_mouse {
            -1.0
        } else {
            1.0
        };
        let pitch = pitch * invert;
        // java: `EntityRenderer` calls `thePlayer.setAngles`, even when the render-view
        // entity is foreign; `place_camera` then derives the render pose.
        self.turn_local_player(camera, yaw, pitch);
    }

    /// The tick's smooth-camera step: vanilla's `EntityRenderer.updateRenderer` filters every
    /// raw smooth-camera delta collected by render frames exactly once per game tick, then
    /// resets `smoothCamPartialTicks` to zero.
    pub(super) fn smooth_camera_tick(&mut self) {
        let smooth = self.smooth_camera_on();
        // 1.7.10 leaves the filters alone while its smooth camera setting is off
        // (`app/ui_v5.rs`).
        if self.smooth_camera_kept_v5(smooth) {
            return;
        }
        // The same `mouseSensitivity` as the frame's look.
        self.smooth_camera.tick(self.look_sensitivity(), smooth);
    }
}

#[cfg(test)]
mod tests {
    use mc_assets::Language;
    use mc_protocol::connection::LoginOutcome;
    use mc_protocol::play::{s2c as s2c47, S2CPlay};
    use mc_protocol::v5::{s2c as s2c5, S2CPlay5};
    use mc_render::input::CursorMode;
    use mc_render::{Camera, GameSettings, InputState, SmoothCamera};
    use mc_ui::screens::options::OptionId;
    use mc_version::GameVersion;
    use tokio::sync::mpsc::{Sender, UnboundedReceiver};

    use super::super::ui_v5::SmoothCameraV5;
    use crate::app::config::{ClientConfig, LoginMode};
    use crate::app::driver::Client;
    use crate::net::{NetHandle, ToGame, ToNet};
    use crate::session::{JoinSettings, Session};

    /// Vanilla's rotation after every frame of a table of mouse counts, in both versions.
    const VECTORS: &str = include_str!("../../javaref/mouse_look_ref.txt");

    type Harness = (
        Client,
        tempfile::TempDir,
        Sender<ToGame>,
        UnboundedReceiver<ToNet>,
    );

    fn bits(field: &str) -> u32 {
        u32::from_str_radix(field, 16).expect("hex bits")
    }

    /// A client with an offline `version` session that has joined a world, or `None` (a
    /// "skip:" line) without the vanilla jar.
    fn joined(version: GameVersion) -> Option<Harness> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
            return None;
        }
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        let (handle, to_game, to_net) = NetHandle::new_pair();
        client.session = Some(Session::with_version(
            handle,
            JoinSettings::default(),
            version,
        ));
        to_game
            .try_send(ToGame::Connected(LoginOutcome {
                uuid: uuid::Uuid::from_u128(7),
                username: "Dev".to_owned(),
                compression_threshold: None,
                encrypted: false,
            }))
            .expect("room");
        let join = match version {
            GameVersion::V1_7_10 => {
                ToGame::PacketV5(Box::new(S2CPlay5::JoinGame(s2c5::JoinGame {
                    entity_id: 27,
                    hardcore_mode: false,
                    game_mode: 0,
                    dimension: 0,
                    difficulty: 2,
                    max_players: 60,
                    level_type: "flat".to_owned(),
                })))
            }
            GameVersion::V1_8_9 => ToGame::Packet(S2CPlay::JoinGame(s2c47::JoinGame {
                entity_id: 27,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 60,
                level_type: "flat".to_owned(),
                reduced_debug_info: false,
            })),
        };
        to_game.try_send(join).expect("room");
        client.poll_in_place();
        client.drain_v5_before_world(&mut Camera::default());
        assert!(
            client
                .session
                .as_ref()
                .is_some_and(|session| session.phase().is_live()),
            "joined"
        );
        Some((client, dir, to_game, to_net))
    }

    /// The local player's rotation, as the server is told it.
    fn look(client: &Client) -> (f32, f32) {
        let state = client
            .session
            .as_ref()
            .and_then(Session::predictor)
            .expect("joined predictor")
            .state;
        (state.yaw, state.pitch)
    }

    /// Every case of the reference, frame by frame, through the client's own look path: the
    /// counts go into a grabbed [`InputState`] as winit's raw motion (downward `y`), each `t` is
    /// the tick's [`Client::smooth_camera_tick`], each `f` a [`Client::mouse_look_frame`] at its
    /// partial tick, and the player's yaw and pitch must then be vanilla's to the bit. The cases
    /// cover the sensitivities a player sets (0, 0.5, 1, 53 % as Aero's slider and as vanilla's
    /// stores it) and odd and out-of-range values from `options.txt`, counts from one to tens of
    /// thousands, the pitch clamp from both sides, invert-Y, a zero pitch of either sign, a
    /// far-out yaw, frame rates from 8 to 260, and the smooth camera on, off and toggled
    /// mid-turn, which is where the two versions differ.
    fn replay(version: GameVersion) -> Option<usize> {
        let (mut client, _dir, _to_game, _to_net) = joined(version)?;
        let wanted = match version {
            GameVersion::V1_7_10 => "1710",
            GameVersion::V1_8_9 => "189",
        };
        let mut camera = Camera::default();
        let mut input = InputState::new();
        let mut name = String::new();
        let mut ours = false;
        let mut frames = 0;
        let mut cases = 0;
        let mut mismatches = Vec::new();
        for line in VECTORS.lines() {
            let fields: Vec<&str> = line.split(' ').collect();
            match fields[0] {
                "case" => {
                    ours = fields[2] == wanted;
                    if !ours {
                        continue;
                    }
                    cases += 1;
                    name = fields[1].to_owned();
                    client.settings.mouse_sensitivity = f32::from_bits(bits(fields[3]));
                    client.settings.invert_mouse = fields[4] == "1";
                    client.settings.smooth_camera = false;
                    client.smooth_camera = SmoothCamera::default();
                    client.smooth_camera_v5 = SmoothCameraV5::default();
                    let predictor = client
                        .session
                        .as_mut()
                        .and_then(Session::predictor_mut)
                        .expect("joined predictor");
                    predictor.state.yaw = f32::from_bits(bits(fields[5]));
                    predictor.state.pitch = f32::from_bits(bits(fields[6]));
                    input = InputState::new();
                    input.request_cursor(CursorMode::Grabbed);
                }
                "s" if ours => client.settings.smooth_camera = fields[1] == "1",
                "t" if ours => client.smooth_camera_tick(),
                "f" if ours => {
                    let dx: i32 = fields[1].parse().expect("dx");
                    let dy: i32 = fields[2].parse().expect("dy");
                    let partial = f32::from_bits(bits(fields[3]));
                    // LWJGL's deltaY points up; winit's raw motion points down.
                    input.on_raw_motion(f64::from(dx), -f64::from(dy));
                    client.mouse_look_frame(&mut input, &mut camera, partial);
                    let (yaw, pitch) = look(&client);
                    let want = (bits(fields[4]), bits(fields[5]));
                    if (yaw.to_bits(), pitch.to_bits()) != want && mismatches.len() < 12 {
                        mismatches.push(format!(
                            "{name} frame {frames}: {line} gave yaw {yaw:?} ({:08x}) pitch \
                             {pitch:?} ({:08x})",
                            yaw.to_bits(),
                            pitch.to_bits()
                        ));
                    }
                    frames += 1;
                }
                _ => {}
            }
        }
        assert!(cases > 20, "{wanted}: every case ran: {cases}");
        assert!(
            mismatches.is_empty(),
            "{wanted}: frames off vanilla's rotation:\n{}",
            mismatches.join("\n")
        );
        Some(frames)
    }

    #[test]
    fn the_1_8_9_mouse_look_turns_to_vanillas_bits() {
        if let Some(frames) = replay(GameVersion::V1_8_9) {
            assert!(frames > 4_000, "the whole table ran: {frames}");
        }
    }

    #[test]
    fn the_1_7_10_mouse_look_turns_to_vanillas_bits() {
        if let Some(frames) = replay(GameVersion::V1_7_10) {
            assert!(frames > 4_000, "the whole table ran: {frames}");
        }
    }

    /// The sensitivity setting itself, against Java's `Float.toString`, `Float.parseFloat` and
    /// vanilla's button label (`GameSettings.getKeyBinding`: `(int)(value * 200.0F) + "%"`,
    /// `*yawn*` at 0 and `HYPERSPEED!!!` at 1 after clamping), for every value vanilla's
    /// 150-pixel slider can store (`k / 142`), every whole percentage and the float above it,
    /// and odd values: `options.txt` must print each as Java does and read it back to the same
    /// bits, and the button must read the same.
    ///
    /// One exception, a subnormal float (below 1.2E-38; no slider stores one): Java prints at
    /// least two digits where one reads back to the same float (`1.4E-45` for the smallest),
    /// and `options.txt` gets the one (`1.0E-45`). Both texts read back to the same bits in
    /// Java and here, which is checked instead.
    #[test]
    fn the_sensitivity_prints_reads_and_labels_as_java_does() {
        let mut lang = Language::new("en_US");
        for (key, value) in [
            ("options.sensitivity", "Sensitivity"),
            ("options.sensitivity.min", "*yawn*"),
            ("options.sensitivity.max", "HYPERSPEED!!!"),
        ] {
            lang.insert(key, value);
        }
        let mut checked = 0;
        let mut wrong = Vec::new();
        for line in VECTORS.lines().filter(|line| line.starts_with("fmt ")) {
            let fields: Vec<&str> = line.split(' ').collect();
            let value = f32::from_bits(bits(fields[1]));
            let (java, label) = (fields[2], fields[3]);
            let settings = GameSettings {
                mouse_sensitivity: value,
                ..GameSettings::default()
            };
            let printed = settings.to_options_txt();
            let printed = printed
                .lines()
                .find_map(|row| row.strip_prefix("mouseSensitivity:"))
                .unwrap_or("(none)");
            let subnormal = value != 0.0 && value.abs() < f32::MIN_POSITIVE;
            if subnormal {
                let again = GameSettings::parse(&format!("mouseSensitivity:{printed}\n"));
                if again.mouse_sensitivity.to_bits() != value.to_bits() {
                    wrong.push(format!("{line}: printed {printed}, which reads back wrong"));
                }
            } else if printed != java {
                wrong.push(format!("{line}: printed {printed}"));
            }
            let read = GameSettings::parse(&format!("mouseSensitivity:{java}\n"));
            if read.mouse_sensitivity.to_bits() != value.to_bits() {
                wrong.push(format!("{line}: read back {:?}", read.mouse_sensitivity));
            }
            let shown = OptionId::Sensitivity.display_string(&settings, &lang);
            if shown != format!("Sensitivity: {label}") {
                wrong.push(format!("{line}: labelled {shown}"));
            }
            checked += 1;
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        assert!(checked > 500, "every value ran: {checked}");
    }
}

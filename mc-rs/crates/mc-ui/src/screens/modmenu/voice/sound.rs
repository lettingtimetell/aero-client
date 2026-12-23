//! The pages about sound: how loud voices are and where they play, and the player's microphone.
//! Their settings are the Voice Chat mod's, drawn by the menu's own rows.

use mc_mods::mods::aero_voice as options;
use mc_mods::{OptionDescriptor, OptionKind};

use super::super::layout::Area;
use super::super::paint::{black, white, Fill, Painter, Rect};
use super::super::{MenuEnv, ModMenuScreen};
use super::draw::{Body, Can, BAD, BUTTON_H, GOOD};
use super::{mod_index, VoiceSlider, VoiceTarget, VoiceTest, VoiceView};

impl ModMenuScreen {
    /// These settings of the Voice Chat mod, as window 3 shows them for a mod. Returns the y
    /// below them.
    fn voice_options(&mut self, body: &mut Body<'_, '_, '_>, y: f32, ids: &[&str]) -> f32 {
        let settings = body.env.settings;
        let Some(m) = mod_index(settings) else {
            return y;
        };
        let descriptor = settings.catalog()[m];
        let mut y = y;
        for id in ids {
            let Some(o) = descriptor.option_index(id) else {
                continue;
            };
            if let Some(why) = self.option_shown(settings, m, o) {
                let area = body.area;
                let (painter, env) = (&mut *body.painter, &mut *body.env);
                y = self.draw_option_row(painter, env, m, o, &area, y, why, &mut None);
            }
        }
        y
    }

    /// Window 2 of the Sound page.
    pub(super) fn voice_volumes(&mut self, body: &mut Body<'_, '_, '_>) -> f32 {
        let s = body.area.s;
        let mut y = body.section("Volumes", body.area.y);
        y = self.voice_options(
            body,
            y,
            &[
                options::VOLUME,
                options::NEARBY_VOLUME,
                options::GROUP_VOLUME,
                options::ANNOUNCEMENT_VOLUME,
            ],
        );
        y = body.section("All together", y + 8.0 * s);
        self.voice_options(body, y, &[options::EVEN_OUT, options::DUCKING])
    }

    /// Window 3 of the Sound page.
    pub(super) fn voice_rooms(&mut self, body: &mut Body<'_, '_, '_>, view: &VoiceView) -> f32 {
        let s = body.area.s;
        let mut y = body.section("Rooms and walls", body.area.y);
        y = self.voice_options(
            body,
            y,
            &[
                options::ECHO,
                options::ECHO_STRENGTH,
                options::MUFFLING,
                options::DIRECTION,
            ],
        );
        y = body.section("Play voices through", y + 8.0 * s);
        let chosen = body
            .env
            .settings
            .text(options::ID, options::OUTPUT_DEVICE)
            .to_owned();
        let usual = "The same as the game";
        y = self.voice_devices(body, y, usual, &view.outputs, &chosen, VoiceTarget::Output);
        if !view.output_trouble.is_empty() {
            y = body.paragraph(&view.output_trouble, y, 11.0, BAD) + 6.0 * s;
        }
        let text = "Another output keeps voices apart from the game, for example for a stream.";
        body.paragraph(text, y + 2.0 * s, 11.0, white(0.55))
    }

    /// The list under a device's setting in window 3, where the mod's other settings are.
    pub(in super::super) fn draw_device_list(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        area: Area,
        option: &OptionDescriptor,
        y: f32,
    ) -> f32 {
        let OptionKind::Device { usual, .. } = option.kind else {
            return y;
        };
        let inset = 16.0 * area.s;
        let area = Area {
            x: area.x + inset,
            w: area.w - inset,
            ..area
        };
        let chosen = env.settings.text(options::ID, option.id).to_owned();
        let view = &self.voice.view;
        let (names, trouble, target): (_, _, fn(usize) -> VoiceTarget) =
            if option.id == options::INPUT_DEVICE {
                let trouble = view.microphone.trouble.clone();
                (view.inputs.clone(), trouble, VoiceTarget::Input)
            } else {
                let trouble = view.output_trouble.clone();
                (view.outputs.clone(), trouble, VoiceTarget::Output)
            };
        let mut body = Body { painter, env, area };
        let y = self.voice_devices(&mut body, y, usual, &names, &chosen, target);
        if trouble.is_empty() {
            y
        } else {
            body.paragraph(&trouble, y, 11.0, BAD) + 8.0 * area.s
        }
    }

    /// A list of devices, the usual one first.
    fn voice_devices(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        usual: &str,
        names: &[String],
        chosen: &str,
        target: fn(usize) -> VoiceTarget,
    ) -> f32 {
        let s = body.area.s;
        let mut y = self.voice_choice(body, y, (usual, ""), chosen.is_empty(), target(0));
        for (at, name) in names.iter().enumerate() {
            let picked = name == chosen;
            y = self.voice_choice(body, y, (name, ""), picked, target(at + 1));
        }
        if !chosen.is_empty() && !names.iter().any(|name| name == chosen) {
            let missing = (chosen, "not connected");
            y = self.voice_choice(body, y, missing, true, VoiceTarget::Nothing);
        }
        let at = (body.area.x + 4.0 * s, y + 4.0 * s);
        self.voice_button(
            body,
            at,
            "Refresh list",
            Can::Yes,
            VoiceTarget::LookForDevices,
        );
        y + (BUTTON_H + 12.0) * s
    }

    /// Window 2 of the Microphone page: its level, the test, which one it is.
    pub(super) fn voice_microphone(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        view: &VoiceView,
    ) -> f32 {
        let s = body.area.s;
        let microphone = &view.microphone;
        let mut y = body.section("Level", body.area.y);
        y = self.voice_meter(body, y, view);
        let (text, color) = if !microphone.trouble.is_empty() {
            (microphone.trouble.as_str(), BAD)
        } else if microphone.sending {
            ("The others hear you now.", GOOD)
        } else if microphone.test == VoiceTest::Hear {
            (
                "You hear yourself as the others would. Nobody else does.",
                GOOD,
            )
        } else if microphone.open {
            ("Your microphone is open. Nobody hears you now.", white(0.6))
        } else {
            ("Your microphone is closed.", white(0.6))
        };
        y = body.paragraph(text, y, 11.0, color) + 8.0 * s;
        let left = body.area.x + 4.0 * s;
        let (first, second) = match microphone.test {
            VoiceTest::Off => (("Test it", VoiceTest::Level), true),
            VoiceTest::Level => (("Stop the test", VoiceTest::Off), true),
            VoiceTest::Hear => (("Stop the test", VoiceTest::Off), false),
        };
        let target = VoiceTarget::Test(first.1);
        let x = self.voice_button(body, (left, y), first.0, Can::Yes, target) + 7.0 * s;
        if second {
            let target = VoiceTarget::Test(VoiceTest::Hear);
            self.voice_button(body, (x, y), "Hear yourself", Can::Yes, target);
        }
        y = body.section("Your microphone", y + (BUTTON_H + 10.0) * s);
        let chosen = body
            .env
            .settings
            .text(options::ID, options::INPUT_DEVICE)
            .to_owned();
        let usual = "System default";
        self.voice_devices(body, y, usual, &view.inputs, &chosen, VoiceTarget::Input)
    }

    /// The microphone's level. With voice activation the threshold is a line on it that can be
    /// moved.
    fn voice_meter(&mut self, body: &mut Body<'_, '_, '_>, y: f32, view: &VoiceView) -> f32 {
        let area = body.area;
        let s = area.s;
        let settings = body.env.settings;
        let id = options::ID;
        let by_voice = settings.choice(id, options::ACTIVATION) == options::VOICE_ACTIVATION;
        let threshold = (settings.f32(id, options::THRESHOLD) / 60.0 + 1.0).clamp(0.0, 1.0);
        let track = Rect::new(area.x + 6.0 * s, y + 7.0 * s, area.w - 12.0 * s, 12.0 * s);
        let radius = 6.0 * s;
        let level = view.microphone.level.clamp(0.0, 1.0);
        let painter = &mut *body.painter;
        painter.round_rect(track, radius, Fill::Solid(black(0.30)));
        if view.microphone.open && level > 0.0 {
            let heard = view.microphone.sending || (by_voice && level >= threshold);
            let fill = if heard { GOOD } else { white(0.62) };
            let w = (track.w * level).max(track.h);
            painter.round_rect(Rect { w, ..track }, radius, Fill::Solid(fill));
        }
        painter.round_rect_stroke(track, radius, 1.0, 0.5, white(0.28));
        if by_voice {
            let x = track.x + track.w * threshold;
            let line = Rect::new(x - 1.0 * s, track.y - 5.0 * s, 2.0 * s, track.h + 10.0 * s);
            painter.rect(line, white(0.95));
            painter.circle(x, line.y, 3.0 * s, white(0.95));
            let grab = Rect::new(
                track.x - 6.0 * s,
                track.y - 8.0 * s,
                track.w + 12.0 * s,
                track.h + 16.0 * s,
            );
            if let Some(hit) = area.hit(painter, grab) {
                let (ox, oy) = painter.offset;
                let slider = VoiceTarget::Slider(VoiceSlider::Threshold, track.offset(ox, oy));
                self.hits.push((hit, slider.into()));
                if self.drag.is_none() && hit.contains(self.cursor.0, self.cursor.1) {
                    let text = "Move the line: only what is louder than it is heard.";
                    self.set_tooltip(text, self.cursor);
                }
            }
        }
        track.bottom() + 10.0 * s
    }

    /// Window 3 of the Microphone page: when the player is heard, and how.
    pub(super) fn voice_talking(&mut self, body: &mut Body<'_, '_, '_>) -> f32 {
        let s = body.area.s;
        let settings = body.env.settings;
        let text = match settings.choice(options::ID, options::ACTIVATION) {
            options::MUTED => {
                "You hear the others, and your microphone stays closed. To talk, choose something \
                 else under \"Talk with\"."
            }
            options::VOICE_ACTIVATION => {
                "While you're on a server with voice chat, Aero Client keeps your microphone \
                 ready, but only sends what is louder than the threshold."
            }
            options::TOGGLE_KEY => {
                "While you're on a server with voice chat, Aero Client keeps your microphone \
                 ready, but only sends what you say from one press of the key to the next."
            }
            _ => {
                "While you're on a server with voice chat, Aero Client keeps your microphone \
                 ready, but only sends what you say while you hold the key."
            }
        };
        let mut y = body.paragraph(text, body.area.y, 11.0, white(0.6)) + 6.0 * s;
        y = self.voice_options(
            body,
            y,
            &[
                options::ACTIVATION,
                options::THRESHOLD,
                options::HOLD,
                options::KEY_TALK,
                options::KEY_GROUP,
                options::KEY_WHISPER,
                options::TALK_TO,
            ],
        );
        y = body.section("Your voice", y + 8.0 * s);
        y = self.voice_options(
            body,
            y,
            &[
                options::MICROPHONE_VOLUME,
                options::AUTO_VOLUME,
                options::NOISE_SUPPRESSION,
            ],
        );
        y = body.section("More keys", y + 8.0 * s);
        self.voice_options(
            body,
            y,
            &[options::KEY_MUTE, options::KEY_DEAFEN, options::KEY_SCREEN],
        )
    }
}

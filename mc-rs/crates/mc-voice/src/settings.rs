//! What the player can set, and the values the sound chain gets from it.

/// Everything the player sets for the voice chat, except volumes of single people and groups
/// ([`crate::VoiceChat::set_person`], [`crate::VoiceChat::set_group_volume`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Settings {
    /// The mod is on. Off (the default): nothing is sent, no thread runs, no device is open.
    pub enabled: bool,
    /// The microphone and what decides when it is heard.
    pub microphone: MicrophoneSettings,
    /// How the others sound.
    pub sound: SoundSettings,
}

/// What opens the microphone to the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Activation {
    /// While a key is held.
    #[default]
    PushToTalk,
    /// While the player speaks louder than the threshold.
    Voice,
    /// Nothing: the player only listens. The microphone stays closed, whatever the keys say, and
    /// the others see that the player is muted.
    Muted,
}

/// The microphone's settings.
#[derive(Debug, Clone, PartialEq)]
pub struct MicrophoneSettings {
    /// The device, by its name in [`crate::DeviceNames::inputs`]; empty: the system's default.
    pub device: String,
    /// Push to talk, voice activation, or nothing at all.
    pub activation: Activation,
    /// Voice activation: the level that counts as speech, in dBFS. The number to compare it with
    /// on a meter is [`crate::MicrophoneReading::level_db`].
    pub threshold_db: f32,
    /// Voice activation: how long the microphone stays open after the last speech, in
    /// milliseconds.
    pub hold_ms: u32,
    /// Push to talk: how long the microphone stays open after the key is released, in
    /// milliseconds.
    pub tail_ms: u32,
    /// The microphone's volume, 1 = 100 %, at most [`MAX_VOLUME`].
    pub volume: f32,
    /// Bring the player's voice to one common loudness by itself.
    pub auto_volume: bool,
    /// Remove steady and sudden background noise.
    pub noise_suppression: bool,
}

impl Default for MicrophoneSettings {
    fn default() -> Self {
        MicrophoneSettings {
            device: String::new(),
            activation: Activation::PushToTalk,
            threshold_db: -45.0,
            hold_ms: 400,
            tail_ms: 200,
            volume: 1.0,
            auto_volume: true,
            noise_suppression: true,
        }
    }
}

/// How the others sound.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundSettings {
    /// The output device, by its name in [`crate::DeviceNames::outputs`]; empty: the system's
    /// default.
    pub device: String,
    /// The volume of all voices, 1 = 100 %, at most [`MAX_VOLUME`].
    pub volume: f32,
    /// The volume of voices nearby.
    pub nearby: f32,
    /// The volume of groups.
    pub groups: f32,
    /// The volume of announcements.
    pub announcements: f32,
    /// Bring everybody to one common loudness.
    pub even_out: bool,
    /// How strongly rooms echo: 0 = off, 1 = as the room is, up to 2.
    pub echo: f32,
    /// Walls muffle voices.
    pub muffling: bool,
    /// Voices come from where the speaker is.
    pub direction: bool,
}

impl Default for SoundSettings {
    fn default() -> Self {
        SoundSettings {
            device: String::new(),
            volume: 1.0,
            nearby: 1.0,
            groups: 1.0,
            announcements: 1.0,
            even_out: true,
            echo: 1.0,
            muffling: true,
            direction: true,
        }
    }
}

/// The highest volume of anything the player can set: 200 %.
pub const MAX_VOLUME: f32 = 2.0;

/// What the player set for one person.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Person {
    /// The person's volume, 1 = 100 %, at most [`MAX_VOLUME`].
    pub volume: f32,
    /// Not heard at all.
    pub muted: bool,
}

impl Default for Person {
    fn default() -> Self {
        Person {
            volume: 1.0,
            muted: false,
        }
    }
}

impl Person {
    /// The gain of the person's voice.
    #[must_use]
    pub fn gain(self) -> f32 {
        if self.muted {
            0.0
        } else {
            volume_gain(self.volume)
        }
    }
}

/// The gain of a volume a player set (1 = 100 %): the square of it, because loudness grows about
/// so; half the slider then sounds about half as loud. Clamped to 0 ..= [`MAX_VOLUME`]; a value
/// that is no number counts as 100 %.
#[must_use]
pub fn volume_gain(volume: f32) -> f32 {
    if volume.is_nan() {
        return 1.0;
    }
    let volume = volume.clamp(0.0, MAX_VOLUME);
    volume * volume
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_are_clamped_and_never_nonsense() {
        assert_eq!(volume_gain(1.0), 1.0);
        assert_eq!(volume_gain(0.0), 0.0);
        assert_eq!(volume_gain(-3.0), 0.0);
        assert_eq!(volume_gain(0.5), 0.25);
        assert_eq!(volume_gain(99.0), 4.0);
        assert_eq!(volume_gain(f32::INFINITY), 4.0);
        assert_eq!(volume_gain(f32::NAN), 1.0);
        assert_eq!(Person::default().gain(), 1.0);
        let muted = Person {
            volume: 1.0,
            muted: true,
        };
        assert_eq!(muted.gain(), 0.0);
    }
}

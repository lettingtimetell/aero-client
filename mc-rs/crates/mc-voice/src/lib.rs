//! Voice chat for servers that run the AeroVoice plugin: everything that does not need the game.
//!
//! ```text
//! microphone > volume > noise suppression > levelling > push to talk or activation > Opus
//!                                                                                     |
//!                 UDP, encrypted, or the game connection  <  the server  <------------+
//!                                    |
//! jitter buffer > Opus > even out loudness > volumes > distance > walls > direction --+--> mix
//!                                                                  \-> echo of the room -/  |
//!                                                                       limiter > the output
//! ```
//!
//! # For the game
//!
//! [`VoiceChat`] is the whole interface. It lives on the game's thread and never waits:
//!
//! ```no_run
//! use std::time::Instant;
//! use mc_voice::{acoustics::Surroundings, Devices, Event, Settings, Talk, VoiceChat};
//!
//! let mut voice = VoiceChat::new(Devices::System);
//! let mut surroundings = Surroundings::new();
//! voice.apply_settings(&Settings { enabled: true, ..Settings::default() });
//!
//! // When these packets arrive:
//! voice.on_join_game(Some([127, 0, 0, 1].into()), Instant::now());
//! voice.on_plugin_message("REGISTER", b"aero:voice", Instant::now());
//!
//! // Every frame:
//! # let (listener, blocks) = (Default::default(), |_: i32, _: i32, _: i32| 0u16);
//! voice.set_talk(Talk { pressed: true, nearby: true, ..Talk::default() });
//! voice.set_listener(listener);
//!
//! // Every tick:
//! if voice.needs_scene() {
//!     let places = Vec::new(); // the heads of everybody in voice.talking() with a range
//!     voice.set_scene(surroundings.step(&blocks, listener, &places));
//! }
//! voice.tick(Instant::now());
//! for message in voice.take_messages() {
//!     // send message.data on message.channel
//! }
//! for event in voice.take_events() {
//!     if let Event::Invited(invitation) = event {
//!         // show it
//!     }
//! }
//! ```
//!
//! # For replays
//!
//! [`VoiceChat::keep_voices`] hands every frame that is played or sent to whoever records, still
//! packed and with the time it was heard at. [`Playback`] plays them again through the same chain,
//! as fast as the computer can, in one mix and each voice alone.
//!
//! # Rules this crate keeps
//!
//! - The microphone is open only while the player takes part in a voice chat and may speak, or
//!   during the microphone test. [`NO_AUDIO_ENV`] keeps every real device closed.
//! - Nothing from the network can panic, block or fill memory.
//! - The audio callbacks neither lock nor allocate.
//! - A bug on the voice thread ends the voice chat, never the game.
//! - It never writes keys, passwords or anything that is said to a log or a file.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod acoustics;
mod chat;
mod codec;
mod datagram;
mod devices;
mod direction;
#[cfg(test)]
mod end_to_end;
#[cfg(test)]
mod figures;
mod filter;
mod kept;
mod link;
pub mod loudness;
mod mic;
mod mixer;
mod noise;
mod playback;
mod resample;
mod reverb;
mod session;
mod settings;
mod stream;
mod testing;
mod udp;
pub mod wire;
mod worker;

pub use chat::{MicrophoneReading, MicrophoneTest, Talk, Talking, Transport, VoiceChat};
pub use devices::{
    no_audio_requested, DeviceNames, DeviceState, Devices, TestDevices, TestMicrophone,
    NO_AUDIO_ENV,
};
pub use kept::{KeepVoices, KeptFrame, KeptVoices};
pub use playback::{PacketMeter, Playback, PlaybackFrame, Rendered, RenderedVoice};
pub use session::{Event, Invitation, Message, RequestError, RequestId, Status};
pub use settings::{
    volume_gain, Activation, MicrophoneSettings, Person, Settings, SoundSettings, MAX_VOLUME,
};
pub use wire::{
    ByeReason, Falloff, Group, GroupChange, GroupOptions, Kind, Player, RefusedReason, ResultCode,
    Rules, State, Target,
};

/// Where a level belongs on a meter that shows -60 to 0 dBFS as 0 to 1: the same for the
/// microphone's level, the threshold beside it and [`Talking::level`].
#[must_use]
pub fn meter(level_db: f32) -> f32 {
    if level_db.is_nan() {
        return 0.0;
    }
    ((level_db + 60.0) / 60.0).clamp(0.0, 1.0)
}

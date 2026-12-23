//! Opus: 20 ms of mono sound at 48 kHz in a packet.
//!
//! The packets come from other players, so a decoder trusts nothing: only packets of the
//! protocol's one format reach the library, a panic in there costs the stream a fresh decoder
//! and 20 ms of silence, and what comes out is always finite and within -1 to 1.

use mc_core::panic_scope::contain;
use opus_rs::{Application, OpusDecoder, OpusEncoder, Signal};

/// Samples per second, everywhere between the devices.
pub(crate) const RATE: usize = 48_000;
/// Samples in a packet: 20 ms.
pub(crate) const FRAME: usize = RATE / 50;

/// More than this many kbit/s add nothing to one voice.
const MOST_KBPS: u16 = 48;
const LEAST_KBPS: u16 = 8;
/// The longest packet Opus allows.
const LONGEST: usize = 1276;

/// Packs the player's voice.
pub(crate) struct Encoder {
    inner: OpusEncoder,
    /// The most bytes a packet may have.
    most: usize,
    packet: Vec<u8>,
}

impl Encoder {
    /// `None` only if the library refuses its own defaults.
    pub(crate) fn new() -> Option<Encoder> {
        let mut inner = contain(|| OpusEncoder::new(RATE as i32, 1, Application::Voip))
            .ok()?
            .ok()?;
        // Constant quality, sizes near the target: a frame's size says little about its words.
        inner.use_cbr = false;
        inner.set_vbr_constraint(true);
        // Always a voice, whatever it sounds like: only packets made for voices can hold a copy
        // of the one before, and nothing changes in the middle of a word.
        inner.set_signal(Signal::Voice);
        inner.complexity = 9;
        let mut encoder = Encoder {
            inner,
            most: LONGEST,
            packet: vec![0; LONGEST],
        };
        encoder.set_limits(MOST_KBPS, 400);
        Some(encoder)
    }

    /// What the server allows: kbit/s, and bytes of one packet.
    pub(crate) fn set_limits(&mut self, kbps: u16, most: u16) {
        let kbps = kbps.clamp(LEAST_KBPS, MOST_KBPS);
        self.inner.bitrate_bps = i32::from(kbps) * 1000;
        self.most = usize::from(most).clamp(40, LONGEST);
    }

    /// Whether datagrams may get lost: then every packet also holds a rough copy of the one
    /// before.
    pub(crate) fn set_lossy(&mut self, lossy: bool) {
        self.inner.use_inband_fec = lossy;
        self.inner.packet_loss_perc = if lossy { 5 } else { 0 };
    }

    /// One packet. Empty if the library failed (the frame is lost, the next one is not).
    pub(crate) fn encode(&mut self, sound: &[f32; FRAME]) -> &[u8] {
        let Encoder {
            inner,
            most,
            packet,
        } = self;
        let length = contain(|| inner.encode(sound, FRAME, &mut packet[..*most]));
        match length {
            Ok(Ok(length)) if length <= *most => &self.packet[..length],
            _ => {
                if let Some(fresh) = Encoder::new() {
                    let settings = (
                        self.inner.bitrate_bps,
                        self.inner.use_inband_fec,
                        self.inner.packet_loss_perc,
                    );
                    self.inner = fresh.inner;
                    (
                        self.inner.bitrate_bps,
                        self.inner.use_inband_fec,
                        self.inner.packet_loss_perc,
                    ) = settings;
                }
                &[]
            }
        }
    }
}

/// What packets hold, unpacked one after the other as if none was ever late or lost.
#[cfg(test)]
pub(crate) fn unpacked<'a>(packets: impl IntoIterator<Item = &'a Vec<u8>>) -> Vec<f32> {
    let mut decoder = Decoder::new().expect("a decoder");
    let mut sound = Vec::new();
    for packet in packets {
        let mut frame = [0.0; FRAME];
        decoder.decode(packet, &mut frame);
        sound.extend(frame);
    }
    sound
}

/// Unpacks one speaker's voice.
pub(crate) struct Decoder {
    inner: OpusDecoder,
}

impl Decoder {
    /// `None` only if the library refuses its own defaults.
    pub(crate) fn new() -> Option<Decoder> {
        let inner = contain(|| OpusDecoder::new(RATE as i32, 1)).ok()?.ok()?;
        Some(Decoder { inner })
    }

    /// Unpacks a packet. A broken one is concealed like a lost one.
    pub(crate) fn decode(&mut self, packet: &[u8], out: &mut [f32; FRAME]) {
        if fits(packet) {
            self.run(out, |inner, out| inner.decode(packet, FRAME, out));
        } else {
            self.conceal(out);
        }
    }

    /// Goes on for 10 or 20 ms as if the voice did, a little quieter every time.
    pub(crate) fn conceal(&mut self, out: &mut [f32]) {
        let samples = out.len();
        self.run(out, |inner, out| inner.decode(&[], samples, out));
    }

    /// The packet before `next` is lost: rebuilds it from the copy in `next`, or conceals it when
    /// there is none. `next` itself is still to be decoded.
    pub(crate) fn recover(&mut self, next: &[u8], out: &mut [f32; FRAME]) {
        if fits(next) {
            self.run(out, |inner, out| inner.decode_fec(next, FRAME, out));
        } else {
            self.conceal(out);
        }
    }

    fn run(
        &mut self,
        out: &mut [f32],
        work: impl FnOnce(&mut OpusDecoder, &mut [f32]) -> Result<usize, &'static str>,
    ) {
        let inner = &mut self.inner;
        match contain(|| work(inner, out)) {
            Ok(Ok(samples)) if samples == out.len() => {
                // The library limits most of what it gives, but not the short extra frames that
                // lead from one mode to another: they are as loud as a packet says, up to 16384.
                for sample in out.iter_mut() {
                    *sample = if sample.is_finite() {
                        sample.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                }
            }
            Ok(_) => out.fill(0.0),
            Err(_) => {
                // Whatever the panic left behind is not used again.
                out.fill(0.0);
                if let Some(fresh) = Decoder::new() {
                    *self = fresh;
                }
            }
        }
    }
}

/// Whether a packet has the protocol's format: Opus, mono, 20 ms in all.
pub(crate) fn fits(packet: &[u8]) -> bool {
    let Some(&toc) = packet.first() else {
        return false;
    };
    // Eighths of a millisecond per Opus frame.
    let frame = match toc >> 3 {
        config @ 0..=11 => [80, 160, 320, 480][usize::from(config % 4)],
        config @ 12..=15 => [80, 160][usize::from(config % 2)],
        config => [20, 40, 80, 160][usize::from(config % 4)],
    };
    let frames = match (toc & 3, packet.get(1)) {
        (0, _) => 1,
        (1 | 2, _) => 2,
        (_, Some(count)) => usize::from(count & 0x3F),
        (_, None) => return false,
    };
    toc & 4 == 0 && packet.len() <= LONGEST && frame * frames == 160
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{largest_bend, level_db, MadeUpVoice, Noise};

    /// The pitch of the test's tone.
    const PITCH: f32 = 170.0;

    /// A rich tone, in frames.
    fn tone(frames: usize) -> Vec<[f32; FRAME]> {
        let mut at = 0usize;
        (0..frames)
            .map(|_| {
                std::array::from_fn(|_| {
                    at += 1;
                    let t = at as f32 / RATE as f32;
                    let mut sum = 0.0;
                    for partial in 1..=8 {
                        let partial = partial as f32;
                        sum += (std::f32::consts::TAU * PITCH * partial * t).sin() / partial;
                    }
                    sum * 0.2
                })
            })
            .collect()
    }

    /// How strong a frequency is in a sound, in dB.
    fn strength_db(sound: &[f32], hz: f32) -> f32 {
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (at, sample) in sound.iter().enumerate() {
            let window = (std::f64::consts::PI * at as f64 / sound.len() as f64).sin();
            let turn = std::f64::consts::TAU * f64::from(hz) * at as f64 / RATE as f64;
            re += f64::from(*sample) * window * turn.cos();
            im += f64::from(*sample) * window * turn.sin();
        }
        (10.0 * (re * re + im * im).log10()) as f32
    }

    #[test]
    fn a_voice_comes_back() {
        let mut encoder = Encoder::new().expect("an encoder");
        let mut decoder = Decoder::new().expect("a decoder");
        encoder.set_limits(40, 400);
        let said = tone(40);
        let mut heard = Vec::new();
        let mut bytes = 0;
        for frame in &said {
            let packet = encoder.encode(frame).to_vec();
            assert!(fits(&packet));
            assert!(packet.len() <= 400);
            bytes += packet.len();
            let mut out = [0.0; FRAME];
            decoder.decode(&packet, &mut out);
            heard.extend_from_slice(&out);
        }
        let said = said.concat();
        for partial in 1..=8 {
            let hz = PITCH * partial as f32;
            let change = strength_db(&heard[5 * FRAME..], hz) - strength_db(&said[5 * FRAME..], hz);
            assert!(change.abs() < 2.5, "partial {partial}: {change} dB");
        }
        // 40 kbit/s are 100 bytes a frame.
        assert!((60..=130).contains(&(bytes / 40)), "{bytes}");
    }

    #[test]
    fn the_servers_limits_hold() {
        let mut encoder = Encoder::new().expect("an encoder");
        let mut noise = Noise::new(3);
        for (kbps, most) in [(8, 40), (24, 100), (40, 400), (500, 1000), (0, 0)] {
            encoder.set_limits(kbps, most);
            let mut bytes = 0;
            for _ in 0..50 {
                let frame = std::array::from_fn(|_| noise.sample() * 0.5);
                let packet = encoder.encode(&frame);
                assert!(packet.len() <= usize::from(most.max(40)));
                bytes += packet.len();
            }
            let sent = bytes * 8 / 1000;
            let allowed = usize::from(kbps.clamp(LEAST_KBPS, MOST_KBPS));
            assert!(
                sent <= allowed * 5 / 4 + 2,
                "{sent} of {allowed} kbit/s sent"
            );
        }
    }

    #[test]
    fn a_copy_brings_a_lost_packet_back() {
        let said = MadeUpVoice::new(2).speak(8.0);
        // Every tenth packet is lost. How much what replaces it is like it, where it was loud.
        let alike = |lossy: bool| -> f32 {
            let mut encoder = Encoder::new().expect("an encoder");
            encoder.set_limits(40, 400);
            encoder.set_lossy(lossy);
            let (frames, _) = said.as_chunks::<FRAME>();
            let packets: Vec<Vec<u8>> = frames
                .iter()
                .map(|frame| encoder.encode(frame).to_vec())
                .collect();
            let whole = unpacked(&packets);
            let mut decoder = Decoder::new().expect("a decoder");
            let mut heard = Vec::new();
            let mut alike = Vec::new();
            for (at, packet) in packets.iter().enumerate() {
                let mut out = [0.0; FRAME];
                if at % 10 == 7 {
                    decoder.recover(&packets[at + 1], &mut out);
                    let lost = &whole[at * FRAME..(at + 1) * FRAME];
                    if level_db(lost) > -30.0 {
                        let both: f32 = lost.iter().zip(&out).map(|(a, b)| a * b).sum();
                        let energy = |sound: &[f32]| sound.iter().map(|x| x * x).sum::<f32>();
                        alike.push(both / (energy(lost) * energy(&out)).sqrt().max(1e-9));
                    }
                } else {
                    decoder.decode(packet, &mut out);
                }
                heard.extend(out);
            }
            let (bend, usual) = (largest_bend(&heard), largest_bend(&whole));
            assert!(
                bend < 2.0 * usual,
                "{bend}, usually {usual}, a copy: {lossy}"
            );
            assert!(alike.len() > 10, "{}", alike.len());
            alike.iter().sum::<f32>() / alike.len() as f32
        };
        let (with, without) = (alike(true), alike(false));
        assert!(
            with > 0.8 && with > without + 0.1,
            "{with}, without {without}"
        );
    }

    #[test]
    fn concealing_goes_on_and_never_gets_louder() {
        let mut encoder = Encoder::new().expect("an encoder");
        let mut decoder = Decoder::new().expect("a decoder");
        let mut out = [0.0; FRAME];
        for frame in tone(10) {
            decoder.decode(encoder.encode(&frame), &mut out);
        }
        // For 100 ms: nobody asks for more. (Later the reference library starts again with noise.)
        let usual = level_db(&out);
        let mut levels = Vec::new();
        for _ in 0..10 {
            decoder.conceal(&mut out[..FRAME / 2]);
            levels.push(level_db(&out[..FRAME / 2]) - usual);
        }
        assert!(levels[0] > -6.0, "{levels:?}");
        for two in levels.windows(2) {
            assert!(two[1] < two[0] + 1.5, "{levels:?}");
        }
    }

    #[test]
    fn nothing_comes_out_louder_than_1() {
        let given = [
            16_384.0,
            -16_384.0,
            1.5,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            0.5,
            -1.0,
        ];
        let mut decoder = Decoder::new().expect("a decoder");
        let mut out = [0.0; FRAME];
        decoder.run(&mut out, |_, out| {
            for (at, sample) in out.iter_mut().enumerate() {
                *sample = given[at % given.len()];
            }
            Ok(out.len())
        });
        let wanted = [1.0, -1.0, 1.0, 0.0, 0.0, 0.0, 0.5, -1.0];
        assert!(out.chunks_exact(8).all(|part| part == wanted));
    }

    #[test]
    fn only_mono_packets_of_20_ms_fit() {
        assert!(!fits(&[]));
        // CELT, 20 ms, one frame.
        assert!(fits(&[0b1111_1000, 1, 2, 3]));
        // The same in stereo.
        assert!(!fits(&[0b1111_1100, 1, 2, 3]));
        // Two frames of 10 ms, and three.
        assert!(fits(&[0b1111_0001, 1, 2]));
        assert!(fits(&[0b1111_0011, 2, 1, 2]));
        assert!(!fits(&[0b1111_0011, 3, 1, 2, 3]));
        assert!(!fits(&[0b1111_0011]));
        // SILK: 10, 20, 40 and 60 ms.
        assert!(!fits(&[0, 1]));
        assert!(fits(&[1 << 3, 1]));
        assert!(!fits(&[2 << 3, 1]));
        assert!(!fits(&[3 << 3, 1]));
        // Hybrid: 10 and 20 ms.
        assert!(!fits(&[12 << 3, 1]));
        assert!(fits(&[13 << 3, 1]));
        assert!(!fits(&[0b1111_1000; LONGEST + 1]));
    }

    #[test]
    fn made_up_packets_do_no_harm() {
        let mut noise = Noise::new(11);
        let mut decoder = Decoder::new().expect("a decoder");
        let mut out = [0.0; FRAME];
        for round in 0..3000 {
            let length =
                (noise.sample().abs() * if round % 5 == 0 { 1275.0 } else { 120.0 }) as usize;
            let mut packet: Vec<u8> = (0..length)
                .map(|_| ((noise.sample() + 1.0) * 128.0) as u8)
                .collect();
            if round % 3 > 0 {
                // The right format, with nonsense inside.
                if let Some(toc) = packet.first_mut() {
                    *toc = [0b0000_1000, 0b0110_1000, 0b1111_1000][round % 9 / 3];
                }
            }
            if round % 7 == 0 {
                decoder.recover(&packet, &mut out);
            } else {
                decoder.decode(&packet, &mut out);
            }
            assert!(out.iter().all(|sample| sample.abs() <= 1.0));
        }
    }
}

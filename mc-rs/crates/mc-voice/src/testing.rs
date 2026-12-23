//! Sound for tests: numbers that look random, a made-up voice, and WAV files.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::codec::RATE;

/// Numbers that look random and are the same every time.
#[derive(Debug, Clone)]
pub(crate) struct Noise(u64);

impl Noise {
    pub(crate) fn new(seed: u64) -> Noise {
        // Any seed but zero works; small ones need a stir.
        let mut noise = Noise(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for _ in 0..4 {
            noise.bits();
        }
        noise
    }

    fn bits(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// Evenly spread over -1 to 1.
    pub(crate) fn sample(&mut self) -> f32 {
        (self.bits() >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    }

    /// Evenly spread over 0 to 1.
    pub(crate) fn share(&mut self) -> f32 {
        (self.sample() + 1.0) * 0.5
    }

    /// From `least` to `most`.
    pub(crate) fn between(&mut self, least: f32, most: f32) -> f32 {
        least + (most - least) * self.share()
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[(self.bits() % from.len() as u64) as usize]
    }
}

/// The level of a piece of sound, in dBFS (a full square wave has 0).
#[cfg(test)]
pub(crate) fn level_db(sound: &[f32]) -> f32 {
    let energy: f64 = sound.iter().map(|sample| f64::from(*sample).powi(2)).sum();
    (10.0 * (energy / sound.len().max(1) as f64 + 1e-20).log10()) as f32
}

/// How much later `heard` is than `said`, in milliseconds, and how alike they are then (1 = the
/// same but for their loudness). Looks at `length` seconds from `from` seconds on, and for
/// delays up to `most` milliseconds, in steps of a sixth of one.
#[cfg(test)]
pub(crate) fn delay(said: &[f32], heard: &[f32], from: f32, length: f32, most: f32) -> (f32, f32) {
    const STEP: usize = 8;
    let coarse = |sound: &[f32]| -> Vec<f32> {
        sound
            .chunks(STEP)
            .map(|chunk| chunk.iter().sum::<f32>() / STEP as f32)
            .collect()
    };
    let rate = (RATE / STEP) as f32;
    let (from, length) = ((from * rate) as usize, (length * rate) as usize);
    let said = coarse(&said[from * STEP..((from + length) * STEP).min(said.len())]);
    let heard = coarse(&heard[from * STEP..]);
    let energy = |sound: &[f32]| sound.iter().map(|sample| sample * sample).sum::<f32>();
    let own = energy(&said);
    let mut best = (0.0, f32::NEG_INFINITY);
    for lag in 0..(most * rate / 1000.0) as usize {
        let Some(part) = heard.get(lag..lag + said.len()) else {
            break;
        };
        let both: f32 = said.iter().zip(part).map(|(a, b)| a * b).sum();
        let likeness = both / (own * energy(part)).sqrt().max(1e-9);
        if likeness > best.1 {
            best = (lag as f32 * 1000.0 / rate, likeness);
        }
    }
    best
}

/// How long the octave around `hz` needs to get 60 dB quieter, in seconds: from the time in which
/// the energy that is still to come (Schroeder's method) falls from -5 to -35 dB.
#[cfg(test)]
pub(crate) fn decay_time(sound: &[f32], hz: f64) -> f32 {
    let mut band: Vec<f64> = sound.iter().map(|sample| f64::from(*sample)).collect();
    for _ in 0..2 {
        // A band-pass filter with the octave between its -3 dB points.
        let turn = std::f64::consts::TAU * hz / RATE as f64;
        let wide = turn.sin() / (2.0 * std::f64::consts::SQRT_2);
        let (gain, a1, a2) = (
            wide / (1.0 + wide),
            -2.0 * turn.cos() / (1.0 + wide),
            (1.0 - wide) / (1.0 + wide),
        );
        let mut held = [0.0; 2];
        for sample in &mut band {
            let out = gain * *sample + held[0];
            held = [held[1] - a1 * out, -gain * *sample - a2 * out];
            *sample = out;
        }
    }
    let mut ahead = 0.0;
    for sample in band.iter_mut().rev() {
        ahead += *sample * *sample;
        *sample = ahead;
    }
    // A straight line through the level over time.
    let whole = ahead.max(1e-300);
    let level = |energy: f64| 10.0 * (energy / whole + 1e-30).log10();
    let points: Vec<(f64, f64)> = band
        .iter()
        .enumerate()
        .step_by(16)
        .map(|(at, energy)| (at as f64 / RATE as f64, level(*energy)))
        .filter(|(_, level)| (-35.0..=-5.0).contains(level))
        .collect();
    let count = points.len().max(1) as f64;
    let middle = |pick: fn(&(f64, f64)) -> f64| points.iter().map(pick).sum::<f64>() / count;
    let (time, height) = (middle(|point| point.0), middle(|point| point.1));
    let (both, square) = points.iter().fold((0.0, 0.0), |(both, square), (t, db)| {
        (
            both + (t - time) * (db - height),
            square + (t - time).powi(2),
        )
    });
    (-60.0 * square / both) as f32
}

/// The largest bend in a sound: the difference between a sample and the straight line through its
/// neighbours. A click bends, the voice of low tones hardly does.
#[cfg(test)]
pub(crate) fn largest_bend(sound: &[f32]) -> f32 {
    sound
        .windows(3)
        .map(|three| (three[0] - 2.0 * three[1] + three[2]).abs())
        .fold(0.0, f32::max)
}

/// A soft low chord without any high sound: every click in it stands out.
#[cfg(test)]
pub(crate) fn chord(samples: usize) -> Vec<f32> {
    (0..samples)
        .map(|at| {
            let t = at as f32 / RATE as f32;
            [(130.0, 0.5f32), (260.0, 0.3), (390.0, 0.15), (520.0, 0.05)]
                .iter()
                .map(|(hz, part)| part * (std::f32::consts::TAU * hz * t).sin())
                .sum::<f32>()
                * 0.25
        })
        .collect()
}

/// One sound of the made-up voice.
#[derive(Debug, Clone, Copy)]
struct Phone {
    /// The first three resonances, in Hz.
    formants: [f32; 3],
    /// How much of the voice, and of the breath, is in it.
    voice: f32,
    breath: f32,
    /// The middle of the breath's band, in Hz.
    breath_at: f32,
    /// Seconds.
    length: f32,
}

const VOWELS: [[f32; 3]; 7] = [
    [270.0, 2290.0, 3010.0],
    [390.0, 1990.0, 2550.0],
    [530.0, 1840.0, 2480.0],
    [730.0, 1090.0, 2440.0],
    [570.0, 840.0, 2410.0],
    [300.0, 870.0, 2240.0],
    [500.0, 1500.0, 2500.0],
];

/// A made-up voice: syllables of vowels and consonants, in sentences with pauses between them.
/// It says nothing, but it has the pitch, the resonances, the hisses and the rhythm of speech.
#[derive(Debug, Clone)]
pub(crate) struct MadeUpVoice {
    noise: Noise,
    /// The middle pitch, in Hz, and the size of the head: 1 = average.
    pitch: f32,
    size: f32,
    loudness: f32,
    /// Where the vocal cords are in their swing, 0 to 1.
    swing: f32,
    /// What is said next, the last one first.
    ahead: Vec<Phone>,
    phone: Phone,
    /// Samples left of the phone.
    left: usize,
    /// Samples since the sentence began, and its length.
    said: f32,
    sentence: f32,
    accent: f32,
    /// What the mouth does now, on its way to what the phone wants.
    formants: [f32; 3],
    voice: f32,
    breath: f32,
    breath_at: f32,
    resonators: [Resonator; 4],
    hiss: Resonator,
    tilt: f32,
}

#[derive(Debug, Clone, Copy, Default)]
struct Resonator {
    before: [f32; 2],
}

impl Resonator {
    /// A resonance at `hz`, `wide` Hz wide, that passes the lowest sound unchanged.
    fn run(&mut self, input: f32, hz: f32, wide: f32) -> f32 {
        let radius = (-std::f32::consts::PI * wide / RATE as f32).exp();
        let turn = std::f32::consts::TAU * hz / RATE as f32;
        let (a, b) = (2.0 * radius * turn.cos(), -radius * radius);
        let out = (1.0 - a - b) * input + a * self.before[0] + b * self.before[1];
        self.before = [out, self.before[0]];
        out
    }
}

const PAUSE: Phone = Phone {
    formants: [500.0, 1500.0, 2500.0],
    voice: 0.0,
    breath: 0.0,
    breath_at: 3000.0,
    length: 0.0,
};

impl MadeUpVoice {
    /// Another number is another voice.
    pub(crate) fn new(number: u32) -> MadeUpVoice {
        let mut noise = Noise::new(u64::from(number) + 1);
        // Half of the voices are deep, half are high.
        let high = number.is_multiple_of(2);
        let pitch = if high {
            noise.between(180.0, 240.0)
        } else {
            noise.between(95.0, 135.0)
        };
        let size = if high {
            noise.between(1.1, 1.2)
        } else {
            noise.between(0.95, 1.05)
        };
        let mut voice = MadeUpVoice {
            noise,
            pitch,
            size,
            loudness: 0.1,
            swing: 0.0,
            ahead: Vec::new(),
            phone: PAUSE,
            left: RATE / 4,
            said: 0.0,
            sentence: 1.0,
            accent: 1.0,
            formants: PAUSE.formants,
            voice: 0.0,
            breath: 0.0,
            breath_at: 3000.0,
            resonators: [Resonator::default(); 4],
            hiss: Resonator::default(),
            tilt: 0.0,
        };
        // Everybody is as loud as the others: -20 dBFS while they speak.
        let mut trial = voice.clone();
        let (mut energy, mut blocks) = (0.0f32, 0.0f32);
        for _ in 0..300 {
            let block: f32 = (0..RATE / 100).map(|_| trial.sample().powi(2)).sum();
            let power = block / (RATE / 100) as f32;
            if power > 1e-6 {
                energy += power;
                blocks += 1.0;
            }
        }
        voice.loudness *= (0.01 * blocks / energy.max(1e-9)).sqrt();
        voice
    }

    /// Thinks of the next sentence: a pause and 5 to 12 syllables.
    fn think(&mut self) {
        let noise = &mut self.noise;
        let mut words = vec![Phone {
            length: noise.between(0.4, 1.1),
            ..PAUSE
        }];
        let syllables = noise.between(5.0, 13.0) as usize;
        let mut length = 0.0;
        for _ in 0..syllables {
            let vowel = *noise.pick(&VOWELS);
            match (noise.share() * 6.0) as u32 {
                // A hiss: s, sh, f.
                0 | 1 => words.push(Phone {
                    formants: vowel,
                    voice: 0.0,
                    breath: noise.between(0.12, 0.3),
                    breath_at: *noise.pick(&[6500.0, 3200.0, 5000.0]),
                    length: noise.between(0.06, 0.12),
                }),
                // A stop: closed lips, then a puff.
                2 | 3 => {
                    words.push(Phone {
                        length: noise.between(0.04, 0.07),
                        formants: vowel,
                        ..PAUSE
                    });
                    words.push(Phone {
                        formants: vowel,
                        voice: 0.0,
                        breath: 0.5,
                        breath_at: *noise.pick(&[900.0, 2000.0, 4000.0]),
                        length: 0.012,
                    });
                }
                // Through the nose: m, n.
                4 => words.push(Phone {
                    formants: [250.0, 1100.0, 2200.0],
                    voice: 0.3,
                    breath: 0.0,
                    breath_at: 3000.0,
                    length: noise.between(0.05, 0.09),
                }),
                // Nothing before the vowel.
                _ => {}
            }
            words.push(Phone {
                formants: vowel,
                voice: noise.between(0.6, 1.0),
                breath: 0.01,
                breath_at: 3500.0,
                length: noise.between(0.09, 0.22),
            });
            length += 0.22;
        }
        words.reverse();
        self.ahead = words;
        self.said = 0.0;
        self.sentence = length * RATE as f32;
    }

    /// The next sample, at 48 kHz, about -20 dBFS while it speaks.
    pub(crate) fn sample(&mut self) -> f32 {
        if self.left == 0 {
            if self.ahead.is_empty() {
                self.think();
            }
            self.phone = self.ahead.pop().unwrap_or(PAUSE);
            self.left = (self.phone.length * RATE as f32) as usize + 1;
            self.accent = self.noise.between(0.92, 1.1);
        }
        self.left -= 1;
        self.said += 1.0;

        // The mouth moves within some 10 ms.
        let glide = |now: &mut f32, to: f32, speed: f32| *now += (to - *now) * speed;
        for (now, to) in self.formants.iter_mut().zip(self.phone.formants) {
            glide(now, to * self.size, 0.0025);
        }
        glide(&mut self.voice, self.phone.voice, 0.003);
        glide(&mut self.breath, self.phone.breath, 0.008);
        glide(&mut self.breath_at, self.phone.breath_at, 0.02);

        // The pitch falls over the sentence, and trembles a little.
        let fall = 1.12 - 0.25 * (self.said / self.sentence).min(1.2);
        let pitch = self.pitch * fall * self.accent * (1.0 + 0.004 * self.noise.sample());
        self.swing += pitch / RATE as f32;
        if self.swing >= 1.0 {
            self.swing -= 1.0;
        }
        // The cords open slowly and close fast.
        let open = 0.6;
        let flow = if self.swing < open {
            let at = self.swing / open;
            at * at * (3.0 - 2.0 * at) * 2.0 - 1.0
        } else {
            1.0 - 2.0 * ((self.swing - open) / (1.0 - open)).sqrt()
        };
        // Lips let the changes out more than the flow itself.
        let edge = flow - self.tilt;
        self.tilt = flow;
        let source = (flow * 0.04 + edge) * self.voice;

        let mut sound = source;
        for (resonator, (hz, wide)) in self.resonators.iter_mut().zip([
            (self.formants[0], 70.0),
            (self.formants[1], 100.0),
            (self.formants[2], 140.0),
            (3500.0 * self.size, 220.0),
        ]) {
            sound = resonator.run(sound, hz, wide);
        }
        let breath = self.noise.sample() * self.breath;
        let hiss = self.hiss.run(breath, self.breath_at, self.breath_at * 0.5) * 0.35;
        ((sound * 1.1 + hiss + breath * 0.05) * self.loudness).clamp(-1.0, 1.0)
    }

    /// The next `seconds` of it.
    #[cfg(test)]
    pub(crate) fn speak(&mut self, seconds: f32) -> Vec<f32> {
        (0..(seconds * RATE as f32) as usize)
            .map(|_| self.sample())
            .collect()
    }
}

/// The longest WAV file that is read: 200 MB.
const LONGEST_FILE: u64 = 200 << 20;

/// Reads a WAV file (16, 24 or 32 bit, or float): its rate and its channels' average.
pub(crate) fn read_wav(path: &Path) -> io::Result<(u32, Vec<f32>)> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let mut data = Vec::new();
    File::open(path)?
        .take(LONGEST_FILE)
        .read_to_end(&mut data)?;
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(bad("not a WAV file"));
    }
    let number = |from: &[u8], at: usize, bytes: usize| {
        from.get(at..at + bytes).map_or(0, |bytes| {
            bytes
                .iter()
                .rev()
                .fold(0u32, |value, byte| value << 8 | u32::from(*byte))
        })
    };
    let mut format = None;
    let mut rest = &data[12..];
    while rest.len() >= 8 {
        let name = &rest[..4];
        let length = number(rest, 4, 4) as usize;
        let body = &rest[8..];
        let body = &body[..length.min(body.len())];
        if name == b"fmt " {
            let kind = match number(body, 0, 2) {
                // "Extensible": the real kind comes later.
                0xFFFE => number(body, 24, 2),
                kind => kind,
            };
            format = Some((
                kind,
                number(body, 2, 2) as usize,
                number(body, 4, 4),
                number(body, 14, 2),
            ));
        } else if name == b"data" {
            let (kind, channels, rate, bits) = format.ok_or_else(|| bad("no format"))?;
            let bytes = bits as usize / 8;
            if channels == 0 || channels > 64 || !(4000..=768_000).contains(&rate) {
                return Err(bad("strange format"));
            }
            let sample = |bytes: &[u8]| match (kind, bytes) {
                (1, &[a, b]) => Some(f32::from(i16::from_le_bytes([a, b])) / 32_768.0),
                (1, &[a, b, c]) => {
                    Some((i32::from_le_bytes([0, a, b, c]) as f64 / 2_147_483_648.0) as f32)
                }
                (1, &[a, b, c, d]) => {
                    Some((f64::from(i32::from_le_bytes([a, b, c, d])) / 2_147_483_648.0) as f32)
                }
                (3, &[a, b, c, d]) => {
                    let sample = f32::from_le_bytes([a, b, c, d]);
                    Some(if sample.is_finite() { sample } else { 0.0 })
                }
                _ => None,
            };
            if sample(&body[..bytes.min(body.len())]).is_none() {
                return Err(bad("not 16, 24, 32 bit or float"));
            }
            let sound = body
                .chunks_exact(bytes * channels)
                .map(|frame| {
                    frame.chunks_exact(bytes).filter_map(sample).sum::<f32>() / channels as f32
                })
                .collect();
            return Ok((rate, sound));
        }
        // Chunks are padded to an even length.
        let next = (8 + length + length % 2).min(rest.len());
        rest = &rest[next..];
    }
    Err(bad("no sound"))
}

/// Writes 16-bit WAV files that are whole at any moment, also when the program is killed.
pub(crate) struct WavWriter {
    file: BufWriter<File>,
    rate: u32,
    channels: u16,
    bytes: u32,
    /// Bytes since the header was brought up to date.
    since: u32,
}

/// The longest file written: 1.5 GB, more than two hours of stereo.
const MOST_WRITTEN: u32 = 1_500_000_000;

impl WavWriter {
    pub(crate) fn create(path: &Path, rate: u32, channels: u16) -> io::Result<WavWriter> {
        let mut writer = WavWriter {
            file: BufWriter::new(File::create(path)?),
            rate,
            channels,
            bytes: 0,
            since: 0,
        };
        writer.update()?;
        Ok(writer)
    }

    /// Adds samples, the channels by turns.
    pub(crate) fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        if self.bytes > MOST_WRITTEN {
            return Ok(());
        }
        for sample in samples {
            let sample = (sample.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
            self.file.write_all(&sample.to_le_bytes())?;
        }
        let bytes = 2 * samples.len() as u32;
        self.bytes += bytes;
        self.since += bytes;
        if self.since > self.rate * u32::from(self.channels) {
            self.update()?;
        }
        Ok(())
    }

    /// Brings the header up to date.
    pub(crate) fn update(&mut self) -> io::Result<()> {
        let frame = 2 * self.channels;
        let mut header = Vec::with_capacity(44);
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&(36 + self.bytes).to_le_bytes());
        header.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0");
        header.extend_from_slice(&self.channels.to_le_bytes());
        header.extend_from_slice(&self.rate.to_le_bytes());
        header.extend_from_slice(&(self.rate * u32::from(frame)).to_le_bytes());
        header.extend_from_slice(&frame.to_le_bytes());
        header.extend_from_slice(&16u16.to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&self.bytes.to_le_bytes());
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&header)?;
        self.file.seek(SeekFrom::End(0))?;
        self.file.flush()?;
        self.since = 0;
        Ok(())
    }
}

impl Drop for WavWriter {
    fn drop(&mut self) {
        let _ = self.update();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wav_file_comes_back() {
        let folder = std::env::temp_dir().join(format!("mc-voice-wav-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let path = folder.join("two-channels.wav");
        let mut writer = WavWriter::create(&path, 44_100, 2).expect("a file");
        writer
            .write(&[0.5, -0.5, 1.0, 0.0, -1.0, -1.0, 7.0, 7.0])
            .expect("written");
        writer.update().expect("written");
        // Whole while it is still open.
        let (rate, sound) = read_wav(&path).expect("a WAV file");
        assert_eq!(rate, 44_100);
        let expected = [0.0, 0.5, -1.0, 1.0];
        assert_eq!(sound.len(), expected.len());
        for (sample, expected) in sound.iter().zip(expected) {
            assert!((sample - expected).abs() < 1e-3, "{sample}");
        }
        drop(writer);

        // Cut off or changed anywhere, it is an error or other sound, never a panic.
        let good = std::fs::read(&path).expect("the file");
        let broken = folder.join("broken.wav");
        for length in 0..good.len() {
            std::fs::write(&broken, &good[..length]).expect("written");
            let _ = read_wav(&broken);
        }
        let mut noise = Noise::new(5);
        for _ in 0..500 {
            let mut bad = good.clone();
            let at = (noise.share() * 44.0) as usize;
            bad[at] = (noise.share() * 255.0) as u8;
            std::fs::write(&broken, &bad).expect("written");
            let _ = read_wav(&broken);
        }
        std::fs::remove_dir_all(&folder).expect("the folder is ours");
    }

    #[test]
    fn the_made_up_voice_speaks_with_pauses() {
        for number in 1..=6 {
            let sound = MadeUpVoice::new(number).speak(12.0);
            assert!(sound.iter().all(|sample| sample.is_finite()));
            let levels: Vec<f32> = sound.chunks(RATE / 50).map(level_db).collect();
            let spoken: Vec<f32> = levels.iter().copied().filter(|db| *db > -45.0).collect();
            let share = spoken.len() as f32 / levels.len() as f32;
            assert!((0.4..0.95).contains(&share), "voice {number}: {share}");
            let power = spoken.iter().map(|db| 10f32.powf(db / 10.0)).sum::<f32>();
            let level = 10.0 * (power / spoken.len() as f32).log10();
            assert!(
                (-23.0..-17.0).contains(&level),
                "voice {number}: {level} dB"
            );
            let peak = sound
                .iter()
                .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
            assert!(peak < 0.99, "voice {number}: {peak}");
        }
    }
}

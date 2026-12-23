//! Measures the crate, prints what it finds, and makes sounds to listen to. Nothing in here runs
//! with the usual tests:
//!
//! ```text
//! cargo test -p mc-voice --profile perf-ab figures -- --ignored --nocapture --test-threads 1
//! ```
//!
//! With `MC_VOICE_FIGURES` set to a folder, the measured sounds are written there: `.f32` files
//! hold bare 32-bit samples for a program, `.wav` files are for ears. Speech is read from the
//! `.wav` files in the folder `speech` in there, if there are any; otherwise the made-up voice
//! speaks.

use std::cell::Cell;
use std::f32::consts::TAU;
use std::path::PathBuf;
use std::time::Instant;

use crate::acoustics::{Listener, Place, Room, Scene, SpeakerScene, Surroundings, Walls, BAND_HZ};
use crate::codec::{Decoder, Encoder, FRAME, RATE};
use crate::loudness::Leveller;
use crate::mic::{Gate, Mic};
use crate::mixer::BLOCK;
use crate::noise::Denoiser;
use crate::playback::{Playback, PlaybackFrame};
use crate::resample::Resampler;
use crate::reverb::{Echo, Shape, Tail, STEP};
use crate::settings::{MicrophoneSettings, SoundSettings};
use crate::testing::{decay_time, level_db, read_wav, MadeUpVoice, Noise, WavWriter};
use crate::wire::{Kind, Target};

type Point = [f64; 3];

fn folder() -> Option<PathBuf> {
    let folder = PathBuf::from(std::env::var_os("MC_VOICE_FIGURES")?);
    std::fs::create_dir_all(&folder).expect("the folder for the figures");
    Some(folder)
}

fn write_raw(name: &str, samples: impl Iterator<Item = f32>) {
    if let Some(folder) = folder() {
        let bytes: Vec<u8> = samples.flat_map(f32::to_le_bytes).collect();
        std::fs::write(folder.join(name), bytes).expect("written");
    }
}

fn write_wav(name: &str, sound: &[[f32; 2]]) {
    if let Some(folder) = folder() {
        let path = folder.join(name);
        let mut writer = WavWriter::create(&path, RATE as u32, 2).expect("a file");
        writer.write(sound.as_flattened()).expect("written");
    }
}

/// Speech for the samples: from a file, or made up.
fn speech(name: &str, number: u32) -> Vec<f32> {
    let file = folder().map(|folder| folder.join("speech").join(format!("{name}.wav")));
    let Some((rate, sound)) = file.and_then(|file| read_wav(&file).ok()) else {
        return MadeUpVoice::new(number).speak(9.0);
    };
    let mut speech = Vec::new();
    let mut resampler = Resampler::new(rate, RATE as u32);
    resampler.process(&sound, &mut speech);
    speech.resize(speech.len().next_multiple_of(FRAME), 0.0);
    speech
}

fn pack(sound: &[f32], lossy: bool) -> Vec<Vec<u8>> {
    let mut encoder = Encoder::new().expect("an encoder");
    encoder.set_limits(40, 400);
    encoder.set_lossy(lossy);
    let (frames, _) = sound.as_chunks::<FRAME>();
    frames
        .iter()
        .map(|frame| encoder.encode(frame).to_vec())
        .collect()
}

// ---- Places -------------------------------------------------------------------------------------

/// The block at a place.
type BlockAt = fn(i32, i32, i32) -> u16;

/// Where somebody is after so many seconds.
type Walk = fn(f64) -> Point;

/// A place made of blocks, with two heads in it.
struct Scenery {
    name: &'static str,
    blocks: BlockAt,
    listener: Point,
    speaker: Point,
}

const AIR: u16 = 0;

/// A number that looks random for a place in the world.
fn rough(x: i32, y: i32, z: i32) -> u32 {
    let mut value = (x as u32).wrapping_mul(0x9E37_79B1)
        ^ (y as u32).wrapping_mul(0x85EB_CA77)
        ^ (z as u32).wrapping_mul(0xC2B2_AE3D);
    value ^= value >> 15;
    value = value.wrapping_mul(0x2C1B_3C6D);
    value ^ value >> 13
}

/// 8 by 6 blocks and 3 high, of planks, with windows, a door and some furniture.
fn house(x: i32, y: i32, z: i32) -> u16 {
    let inside = (0..8).contains(&x) && (0..6).contains(&z) && (64..67).contains(&y);
    let walls = (-1..=8).contains(&x) && (-1..=6).contains(&z) && (63..=67).contains(&y);
    match (x, y, z) {
        _ if inside => match (x, y, z) {
            (0, 64, 4) => 26 << 4,
            (0, 64, 5) => 26 << 4 | 8,
            (7, 64, 0) => 54 << 4,
            (7, 64 | 65, 5) => 47 << 4,
            (3 | 4, 64, 2 | 3) => 171 << 4,
            _ => AIR,
        },
        (-1 | 8, 65, 2 | 3) => 102 << 4,
        (3, 64, -1) => 64 << 4 | 1,
        (3, 65, -1) => 64 << 4 | 8,
        _ if walls => 5 << 4,
        (_, ..=63, _) => 2 << 4,
        _ => AIR,
    }
}

/// 22 by 34 blocks and 12 high, of stone bricks, with pillars and a carpet.
fn hall(x: i32, y: i32, z: i32) -> u16 {
    let inside = (0..22).contains(&x) && (0..34).contains(&z) && (64..76).contains(&y);
    match (x, y, z) {
        _ if !inside => 98 << 4,
        (4 | 17, _, _) if z % 6 == 3 => 155 << 4,
        (10 | 11, 64, _) => 171 << 4,
        _ => AIR,
    }
}

/// 3 wide, 3 high and 80 long, dug through stone, with rough walls.
fn tunnel(x: i32, y: i32, z: i32) -> u16 {
    let bend = if z.rem_euclid(24) < 12 { 0 } else { 1 };
    let (x, y) = (x - bend, y - 64);
    let dug = (0..3).contains(&x) && (0..3).contains(&y);
    let rough = (-1..=3).contains(&x) && (0..=3).contains(&y) && rough(x, y, z).is_multiple_of(5);
    if (dug || rough) && z.abs() < 40 {
        AIR
    } else if y < 0 && rough_floor(x, z) {
        13 << 4
    } else {
        1 << 4
    }
}

fn rough_floor(x: i32, z: i32) -> bool {
    rough(x, 0, z).is_multiple_of(6)
}

/// A big cavern with some gravel and a pond.
fn cavern(x: i32, y: i32, z: i32) -> u16 {
    let [a, b, c] = [
        f64::from(x) / 14.0,
        f64::from(y - 69) / 7.5,
        f64::from(z) / 17.0,
    ];
    let bumps = f64::from(rough(x / 2, y / 2, z / 2) % 100) / 400.0;
    let dug = a * a + b * b + c * c + bumps < 1.0 && y >= 64;
    match y {
        _ if dug => AIR,
        63 if x > 3 && x < 9 && z > 2 && z < 9 => 9 << 4,
        63 if rough_floor(x / 3, z / 3) => 13 << 4,
        _ => 1 << 4,
    }
}

/// 8 by 6 blocks and 3 high, of wool.
fn wool_room(x: i32, y: i32, z: i32) -> u16 {
    if (0..8).contains(&x) && (0..6).contains(&z) && (64..67).contains(&y) {
        AIR
    } else {
        35 << 4
    }
}

fn field(_x: i32, y: i32, _z: i32) -> u16 {
    if y < 64 {
        2 << 4
    } else {
        AIR
    }
}

const PLACES: [Scenery; 6] = [
    Scenery {
        name: "wooden house",
        blocks: house,
        listener: [2.5, 65.62, 1.5],
        speaker: [5.5, 65.62, 3.5],
    },
    Scenery {
        name: "stone hall",
        blocks: hall,
        listener: [7.5, 65.62, 8.5],
        speaker: [13.5, 65.62, 15.5],
    },
    Scenery {
        name: "cave tunnel",
        blocks: tunnel,
        listener: [1.5, 65.62, 3.5],
        speaker: [1.5, 65.62, 10.5],
    },
    Scenery {
        name: "big cave",
        blocks: cavern,
        listener: [-3.5, 65.62, -4.5],
        speaker: [2.5, 65.62, 1.5],
    },
    Scenery {
        name: "wool room",
        blocks: wool_room,
        listener: [2.5, 65.62, 1.5],
        speaker: [5.5, 65.62, 3.5],
    },
    Scenery {
        name: "open field",
        blocks: field,
        listener: [0.5, 65.62, 0.5],
        speaker: [4.5, 65.62, 2.5],
    },
];

/// The scene after some seconds.
fn settled(blocks: fn(i32, i32, i32) -> u16, listener: Listener, speaker: Point) -> Scene {
    let mut surroundings = Surroundings::new();
    let speakers = [Place {
        id: 1,
        position: speaker,
    }];
    let mut scene = Scene::default();
    for _ in 0..60 {
        scene = surroundings.step(&blocks, listener, &speakers);
    }
    scene
}

fn at(position: Point) -> Listener {
    Listener {
        position,
        ..Listener::default()
    }
}

fn show(room: &Room) -> String {
    format!(
        "decay {:5.2} {:5.2} {:5.2} s   mean way {:4.1}   nearest {:4.1}   strength {:4.2}",
        room.decay[0], room.decay[1], room.decay[2], room.size, room.nearest, room.strength
    )
}

#[test]
#[ignore = "prints figures"]
fn figures_rooms_from_blocks() {
    println!("The room around the listener, from blocks:");
    for place in &PLACES {
        let scene = settled(place.blocks, at(place.listener), place.speaker);
        println!("  {:13} {}", place.name, show(&scene.room));
    }
    println!("With one wall taken away:");
    let house_without_a_wall = |x: i32, y: i32, z: i32| {
        if x == 8 && y >= 64 {
            AIR
        } else {
            house(x, y, z)
        }
    };
    let hall_without_a_wall = |x: i32, y: i32, z: i32| {
        if x >= 22 && y >= 64 {
            AIR
        } else {
            hall(x, y, z)
        }
    };
    let wool_without_a_wall = |x: i32, y: i32, z: i32| {
        if x >= 8 && y >= 64 {
            AIR
        } else {
            wool_room(x, y, z)
        }
    };
    let opened: [(&str, BlockAt, Point); 3] = [
        ("wooden house", house_without_a_wall, [2.5, 65.62, 1.5]),
        ("stone hall", hall_without_a_wall, [7.5, 65.62, 8.5]),
        ("wool room", wool_without_a_wall, [2.5, 65.62, 1.5]),
    ];
    for (name, blocks, listener) in opened {
        let scene = settled(blocks, at(listener), listener);
        println!("  {name:13} {}", show(&scene.room));
    }
}

// ---- The echo by itself -------------------------------------------------------------------------

/// What a room answers to a sound.
fn answer(room: &Room, sound: impl Iterator<Item = f32>, seconds: f32) -> Vec<[f32; 2]> {
    let mut shape = Shape::new(RATE as f32);
    shape.set(room);
    shape.settle();
    let mut tail = Tail::new(RATE as f32);
    let mut out = vec![[0.0; 2]; (seconds * RATE as f32) as usize];
    let mut sound = sound;
    for out in out.chunks_mut(STEP) {
        let said: Vec<f32> = (0..out.len())
            .map(|_| sound.next().unwrap_or(0.0))
            .collect();
        let step = shape.step(out.len());
        tail.step(&step, &said, [1.0; 2], out);
    }
    out
}

#[test]
#[ignore = "prints figures"]
fn figures_echo_of_rooms() {
    println!("Reverberation times in s: wanted, got (left and right ear, and the difference)");
    for place in &PLACES {
        let room = settled(place.blocks, at(place.listener), place.speaker).room;
        let longest = room.decay.iter().fold(0.0f32, |most, now| most.max(*now));
        let seconds = 1.5 * longest + 0.3;
        let heard = answer(&room, [1.0].into_iter(), seconds);
        let name = place.name.replace(' ', "-");
        write_raw(
            &format!("answer-{name}.f32"),
            heard.iter().flatten().copied(),
        );
        println!("  {:13} {}", place.name, show(&room));
        for side in 0..2 {
            let ear: Vec<f32> = heard.iter().map(|sample| sample[side]).collect();
            let times: Vec<String> = room
                .decay
                .iter()
                .zip(BAND_HZ)
                .map(|(wanted, hz)| {
                    let got = decay_time(&ear, hz.into());
                    format!("{got:5.2} ({:+5.1} %)", 100.0 * (got / wanted - 1.0))
                })
                .collect();
            println!("      {} {}", ["left ", "right"][side], times.join("  "));
        }
        // From 20 Hz to 20 kHz in 6 seconds.
        let sweep = (0..6 * RATE).map(|at| {
            let t = at as f32 / RATE as f32;
            let k = 1000f32.ln() / 6.0;
            let edge = (t * 20.0).min((6.0 - t) * 20.0).min(1.0);
            0.25 * edge * (TAU * 20.0 * ((k * t).exp() - 1.0) / k).sin()
        });
        let heard = answer(&room, sweep, 6.0 + seconds);
        write_raw(&format!("sweep-{name}.f32"), heard.iter().map(|s| s[0]));
    }
}

#[test]
#[ignore = "takes minutes"]
fn figures_echo_for_hours() {
    let mut noise = Noise::new(77);
    let mut echo = Echo::new(RATE as u32);
    let mut out = [[0.0f32; 2]; 480];
    let mut loudest = 0.0f32;
    let mut times = Vec::new();
    let hours = 3;
    for minute in 0..hours * 60 {
        let start = Instant::now();
        for second in 0..60 {
            // Another room every second, now and then a strange one.
            let strange = noise.share() < 0.1;
            let mut any = |least: f32, most: f32| {
                if strange {
                    noise.between(-10.0, 1000.0)
                } else {
                    noise.between(least, most)
                }
            };
            echo.set_room(&Room {
                decay: [any(0.05, 6.0), any(0.05, 6.0), any(0.05, 6.0)],
                size: any(0.5, 40.0),
                nearest: any(0.5, 20.0),
                strength: any(0.0, 1.0),
            });
            let loudness = if (minute + second) % 7 < 4 {
                noise.share()
            } else {
                0.0
            };
            for _ in 0..100 {
                let sound: [f32; 480] = std::array::from_fn(|_| noise.sample() * loudness);
                out.fill([0.0; 2]);
                echo.process(&sound, &mut out);
                for sample in out.iter().flatten() {
                    assert!(sample.is_finite());
                    loudest = loudest.max(sample.abs());
                }
            }
        }
        times.push(start.elapsed().as_secs_f64());
    }
    // And the end: it dies away, and that is not slower than sound.
    echo.set_room(&Room {
        decay: [6.0; 3],
        size: 20.0,
        nearest: 5.0,
        strength: 1.0,
    });
    echo.process(&[0.5; 480], &mut out);
    let mut slowest = 0.0f64;
    let mut seconds = 0;
    while !echo.is_silent() {
        let start = Instant::now();
        for _ in 0..100 {
            echo.process(&[0.0; 480], &mut out);
        }
        slowest = slowest.max(start.elapsed().as_secs_f64());
        seconds += 1;
        assert!(seconds < 60);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{hours} hours of noise in changing rooms: loudest sample {loudest:.2}; a minute takes \
         {:.0} ms (median), {:.0} ms (slowest). A 6 s echo dies away in {seconds} s, its slowest \
         second takes {:.2} ms.",
        1e3 * times[times.len() / 2],
        1e3 * times[times.len() - 1],
        1e3 * slowest,
    );
}

// ---- Walls --------------------------------------------------------------------------------------

/// What gets lost between two heads after three seconds, in dB.
fn lost(blocks: &dyn Fn(i32, i32, i32) -> u16, from: Point, to: Point) -> [f32; 3] {
    let mut surroundings = Surroundings::new();
    let speakers = [Place {
        id: 1,
        position: from,
    }];
    let mut scene = Scene::default();
    for _ in 0..60 {
        scene = surroundings.step(&|x, y, z| blocks(x, y, z), at(to), &speakers);
    }
    scene.speakers[0]
        .walls
        .gain
        .map(|gain| -20.0 * gain.log10())
}

#[test]
#[ignore = "prints figures"]
fn figures_walls() {
    println!("What gets lost, in dB (low, middle, high sound):");
    for (name, id) in [
        ("stone", 1u16),
        ("wood", 5),
        ("glass", 20),
        ("wool", 35),
        ("dirt", 3),
        ("iron", 42),
        ("leaves", 18),
        ("glass pane", 102),
        ("fence", 85),
    ] {
        for thick in 1..=4 {
            let blocks = |x: i32, y: i32, _z: i32| match (x, y) {
                (_, ..=63) => 1 << 4,
                (5.., _) if x < 5 + thick => id << 4,
                _ => AIR,
            };
            let to = [7.5 + f64::from(thick), 65.62, 0.5];
            let [low, middle, high] = lost(&blocks, [2.5, 65.62, 0.5], to);
            println!("  {thick} x {name:10} {low:5.1} {middle:5.1} {high:5.1}");
        }
    }
    let wall_with = |hole: &dyn Fn(i32, i32) -> u16, x: i32, y: i32, z: i32| match (x, y, z) {
        (_, ..=63, _) => 1 << 4,
        (5, 64..=65, 4) => hole(y, z),
        (5, _, _) => 1 << 4,
        _ => AIR,
    };
    let (from, to) = ([2.5, 65.62, 0.5], [8.5, 65.62, 0.5]);
    for (name, lower, upper) in [
        (
            "stone wall, a closed door 4 blocks aside",
            64 << 4,
            64 << 4 | 8,
        ),
        ("the same with the door open", 64 << 4 | 4, 64 << 4 | 8),
        ("the same without a door", 0, 0),
    ] {
        let hole = |y: i32, _z: i32| if y == 64 { lower } else { upper };
        let [low, middle, high] = lost(&|x, y, z| wall_with(&hole, x, y, z), from, to);
        println!("  {name:42} {low:5.1} {middle:5.1} {high:5.1}");
    }
    println!("Around a corner of a stone wall, by how far the speaker is behind it:");
    let corner = |x: i32, y: i32, z: i32| match (x, y, z) {
        (_, ..=63, _) => 1 << 4,
        (5, 64..=70, ..=0) => 1 << 4,
        _ => AIR,
    };
    for behind in [-2.0, 0.0, 1.0, 2.0, 4.0, 8.0, 12.0] {
        let [low, middle, high] = lost(&corner, [8.5, 65.62, 1.0 - behind], [2.5, 65.62, 2.5]);
        println!("  {behind:5.1} blocks {low:5.1} {middle:5.1} {high:5.1}");
    }
}

#[test]
#[ignore = "prints figures"]
fn figures_cost_of_the_surroundings() {
    println!("One step of the surroundings (one a game tick):");
    for place in &PLACES {
        for count in [0u16, 1, 4, 8, 16] {
            let looked = Cell::new(0u64);
            let counted = |x: i32, y: i32, z: i32| {
                looked.set(looked.get() + 1);
                (place.blocks)(x, y, z)
            };
            let mut surroundings = Surroundings::new();
            let mut times = Vec::new();
            let mut most = 0;
            for step in 0..600u32 {
                let walked = f64::from(step % 100) * 0.02;
                let speakers: Vec<Place> = (0..count)
                    .map(|id| Place {
                        id,
                        position: [
                            place.speaker[0] + 3.0 * f64::from(id % 4),
                            place.speaker[1],
                            place.speaker[2] - walked + 2.0 * f64::from(id / 4),
                        ],
                    })
                    .collect();
                let mut listener = place.listener;
                listener[2] += walked;
                looked.set(0);
                let start = Instant::now();
                std::hint::black_box(surroundings.step(&counted, at(listener), &speakers));
                times.push(start.elapsed().as_secs_f64() * 1e6);
                most = most.max(looked.get());
            }
            times.sort_by(f64::total_cmp);
            println!(
                "  {:13} {count:2} speakers: median {:6.1} us, 99 % {:6.1} us, slowest {:6.1} us, \
                 at most {most} blocks",
                place.name,
                times[times.len() / 2],
                times[times.len() * 99 / 100],
                times[times.len() - 1],
            );
        }
    }
}

// ---- The whole chain ----------------------------------------------------------------------------

/// Sixteen people around the listener, each in a room and behind something.
fn crowd(count: u16) -> Scene {
    let room = Room {
        decay: [3.0, 2.4, 1.4],
        size: 6.0,
        nearest: 3.0,
        strength: 1.0,
    };
    Scene {
        listener: Listener::default(),
        room,
        speakers: (1..=count)
            .map(|id| SpeakerScene {
                id,
                position: [f64::from(id % 5) - 2.0, 0.0, f64::from(id % 7) - 3.0],
                walls: Walls {
                    gain: [0.6, 0.3, 0.1],
                },
                room,
            })
            .collect(),
    }
}

/// Gives a playback some seconds of `count` voices who all talk at once.
fn feed_crowd(playback: &mut Playback, count: u16, frames: &[Vec<Vec<u8>>]) {
    for voice in 1..=count {
        for (at, opus) in frames[usize::from(voice) % frames.len()].iter().enumerate() {
            let frame = PlaybackFrame {
                voice,
                sequence: at as u16,
                kind: Kind::Nearby,
                whisper: false,
                last: false,
                group: 0,
                range: 48,
                position: None,
                opus,
            };
            assert!(playback.feed(0.1 + at as f64 * 0.02, &frame));
        }
    }
}

#[test]
#[ignore = "prints figures"]
fn figures_cost_of_the_chain() {
    let seconds = 20.0;
    let frames: Vec<Vec<Vec<u8>>> = (1..=8)
        .map(|voice| pack(&MadeUpVoice::new(voice).speak(seconds), false))
        .collect();
    let run = |count: u16, sound: &SoundSettings, each_voice: bool| {
        let mut playback = Playback::new();
        playback.set_settings(sound);
        feed_crowd(&mut playback, count, &frames);
        let scene = crowd(count);
        let blocks = (seconds * 100.0) as usize;
        let start = Instant::now();
        for block in 0..blocks {
            if block % 5 == 0 {
                playback.set_scene(&scene);
            }
            std::hint::black_box(playback.render_block(each_voice));
        }
        start.elapsed().as_secs_f64() / f64::from(seconds)
    };
    // The unpacking alone.
    let mut decoder = Decoder::new().expect("a decoder");
    let mut out = [0.0; FRAME];
    let start = Instant::now();
    for packet in frames.iter().flatten() {
        decoder.decode(packet, &mut out);
        std::hint::black_box(&out);
    }
    let unpacking = start.elapsed().as_secs_f64() / f64::from(seconds) / 8.0;
    println!(
        "Shares of one core. Unpacking one voice: {:.3} %",
        100.0 * unpacking
    );
    let all = SoundSettings::default();
    let nothing = SoundSettings {
        even_out: false,
        echo: 0.0,
        muffling: false,
        direction: false,
        ..SoundSettings::default()
    };
    let variants = [
        ("everything", all.clone()),
        (
            "without echo",
            SoundSettings {
                echo: 0.0,
                ..all.clone()
            },
        ),
        (
            "without muffling",
            SoundSettings {
                muffling: false,
                ..all.clone()
            },
        ),
        (
            "without direction",
            SoundSettings {
                direction: false,
                ..all.clone()
            },
        ),
        (
            "without evening out",
            SoundSettings {
                even_out: false,
                ..all.clone()
            },
        ),
        ("nothing but mixing", nothing),
    ];
    for count in [1u16, 4, 16] {
        for (name, sound) in &variants {
            let mut shares: Vec<f64> = (0..5).map(|_| run(count, sound, false)).collect();
            shares.sort_by(f64::total_cmp);
            println!("  {count:2} voices, {name:20} {:6.3} %", 100.0 * shares[2]);
        }
        for each_voice in [false, true] {
            let mut shares: Vec<f64> = (0..5).map(|_| run(count, &all, each_voice)).collect();
            shares.sort_by(f64::total_cmp);
            println!(
                "  {count:2} voices for a replay{}: {:.0} times as fast as real time",
                if each_voice { ", each also alone" } else { "" },
                1.0 / shares[2]
            );
        }
    }
}

#[test]
#[ignore = "prints figures"]
fn figures_cost_of_the_microphone() {
    let seconds = 20.0;
    let said = MadeUpVoice::new(1).speak(seconds);
    let (blocks, _) = said.as_chunks::<BLOCK>();
    println!("Shares of one core for the microphone, with the packing:");
    for (name, noise_suppression, key) in [
        ("talking, with noise suppression", true, true),
        ("talking, without it", false, true),
        ("not talking", true, false),
    ] {
        let mut shares: Vec<f64> = (0..5)
            .map(|_| {
                let mut mic = Mic::new(0).expect("a microphone");
                mic.set_settings(&MicrophoneSettings {
                    noise_suppression,
                    ..MicrophoneSettings::default()
                });
                mic.set_limits(40, 400, true);
                let gate = Gate {
                    key,
                    target: Target {
                        nearby: true,
                        ..Target::default()
                    },
                    ..Gate::default()
                };
                let mut packets = Vec::new();
                let start = Instant::now();
                for block in blocks {
                    mic.process(block, &gate, &mut packets);
                    std::hint::black_box(&packets);
                    packets.clear();
                }
                start.elapsed().as_secs_f64() / f64::from(seconds)
            })
            .collect();
        shares.sort_by(f64::total_cmp);
        println!("  {name:32} {:6.3} %", 100.0 * shares[2]);
    }
}

/// Every `.f32` file in the folder `noise`, cleaned: `fan.f32` becomes `fan.ours.f32`.
#[test]
#[ignore = "reads and writes files"]
fn figures_noise() {
    let folder = folder().expect("MC_VOICE_FIGURES").join("noise");
    for entry in std::fs::read_dir(&folder)
        .expect("the folder noise")
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(name) = name.strip_suffix(".f32").filter(|name| !name.contains('.')) else {
            continue;
        };
        let bytes = std::fs::read(entry.path()).expect("a sound");
        let (samples, _) = bytes.as_chunks::<4>();
        let mut sound: Vec<f32> = samples.iter().map(|b| f32::from_le_bytes(*b)).collect();
        let mut denoiser = Denoiser::new();
        for block in sound.as_chunks_mut::<BLOCK>().0 {
            denoiser.process(block, true);
        }
        write_raw(&format!("noise/{name}.ours.f32"), sound.into_iter());
    }
}

#[test]
#[ignore = "prints figures"]
fn figures_loudness() {
    println!("Speakers of different loudness, after 5 s of speech (dBFS while they speak):");
    let spoken = |sound: &[f32]| {
        let levels: Vec<f32> = sound.chunks(RATE / 50).map(level_db).collect();
        let loudest = levels.iter().fold(-200.0f32, |most, now| most.max(*now));
        let energy: Vec<f32> = levels
            .iter()
            .filter(|db| **db > loudest - 25.0)
            .map(|db| 10f32.powf(db / 10.0))
            .collect();
        10.0 * (energy.iter().sum::<f32>() / energy.len() as f32).log10()
    };
    for voice in 1..=4u32 {
        for level in [-38.0f32, -30.0, -20.0, -10.0] {
            let gain = 10f32.powf((level + 20.0) / 20.0);
            let sound: Vec<f32> = MadeUpVoice::new(voice)
                .speak(10.0)
                .iter()
                .map(|sample| (sample * gain).clamp(-1.0, 1.0))
                .collect();
            let mut leveller = Leveller::new(12.0, 20.0);
            let mut out = sound.clone();
            for block in out.chunks_mut(480) {
                leveller.process(block, true);
            }
            // What the pauses get compared with the words around them.
            let from = 5 * RATE;
            let gains: Vec<f32> = sound[from..]
                .chunks(480)
                .zip(out[from..].chunks(480))
                .filter(|(before, _)| level_db(before) > -90.0)
                .map(|(before, after)| level_db(after) - level_db(before))
                .collect();
            let (least, most) = gains.iter().fold((99.0f32, -99.0f32), |(a, b), now| {
                (a.min(*now), b.max(*now))
            });
            println!(
                "  voice {voice}, {:6.1} before, {:6.1} after; its gain moves between {least:5.1} \
                 and {most:5.1} dB",
                spoken(&sound[from..]),
                spoken(&out[from..]),
            );
        }
    }
}

// ---- Against another Opus -----------------------------------------------------------------------

/// Packets in a file: a length of 16 bits before each.
fn write_packets(name: &str, packets: &[Vec<u8>]) {
    if let Some(folder) = folder() {
        let mut bytes = Vec::new();
        for packet in packets {
            bytes.extend_from_slice(&(packet.len() as u16).to_le_bytes());
            bytes.extend_from_slice(packet);
        }
        std::fs::write(folder.join(name), bytes).expect("written");
    }
}

#[test]
#[ignore = "writes files for another program"]
fn figures_packets_for_another_opus() {
    for (name, sound) in [
        ("made-up", MadeUpVoice::new(1).speak(10.0)),
        ("speech", speech("one", 2)),
    ] {
        for lossy in [false, true] {
            let kind = if lossy { "with-copies" } else { "plain" };
            let packets = pack(&sound, lossy);
            let bytes: usize = packets.iter().map(Vec::len).sum();
            println!(
                "{name}, {kind}: {} packets, {:.1} kbit/s",
                packets.len(),
                bytes as f64 * 8.0 / (packets.len() as f64 * 0.02) / 1000.0
            );
            write_packets(&format!("packets-{name}-{kind}.bin"), &packets);
            let mut decoder = Decoder::new().expect("a decoder");
            let mut heard = Vec::new();
            for packet in &packets {
                let mut out = [0.0; FRAME];
                decoder.decode(packet, &mut out);
                heard.extend(out);
            }
            write_raw(&format!("ours-{name}-{kind}.f32"), heard.into_iter());
        }
        write_raw(&format!("said-{name}.f32"), sound.into_iter());
    }
}

#[test]
#[ignore = "reads files of another program"]
fn figures_packets_from_another_opus() {
    let folder = folder().expect("MC_VOICE_FIGURES");
    for entry in std::fs::read_dir(&folder).expect("the folder").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(name) = name
            .strip_prefix("theirs-")
            .and_then(|name| name.strip_suffix(".bin"))
        else {
            continue;
        };
        let bytes = std::fs::read(entry.path()).expect("the packets");
        let mut rest = &bytes[..];
        let mut decoder = Decoder::new().expect("a decoder");
        let mut heard = Vec::new();
        let (mut packets, mut strange) = (0, 0);
        while let [a, b, after @ ..] = rest {
            let length = usize::from(u16::from_le_bytes([*a, *b]));
            let (packet, after) = after.split_at(length);
            rest = after;
            packets += 1;
            strange += usize::from(!crate::codec::fits(packet));
            let mut out = [0.0; FRAME];
            decoder.decode(packet, &mut out);
            heard.extend(out);
        }
        println!("{name}: {packets} packets, {strange} of them not in our format");
        write_raw(&format!("decoded-{name}.f32"), heard.into_iter());
    }
}

// ---- To listen to -------------------------------------------------------------------------------

/// Somebody in a sample.
struct Actor {
    frames: Vec<Vec<u8>>,
    kind: Kind,
    /// Where they are at a time.
    place: fn(f64) -> Point,
    /// When they begin.
    from: f64,
}

/// Plays somebody's voice in a place, as the game does it: 20 steps of the surroundings a second.
fn play(
    blocks: impl Fn(f64, i32, i32, i32) -> u16,
    listener: impl Fn(f64) -> Listener,
    actors: &[Actor],
    sound: &SoundSettings,
    seconds: f64,
) -> Vec<[f32; 2]> {
    let mut playback = Playback::new();
    playback.set_settings(sound);
    for (at, actor) in actors.iter().enumerate() {
        for (sequence, opus) in actor.frames.iter().enumerate() {
            let frame = PlaybackFrame {
                voice: at as u16 + 1,
                sequence: sequence as u16,
                kind: actor.kind,
                whisper: false,
                last: sequence + 1 == actor.frames.len(),
                group: 0,
                range: 48,
                position: None,
                opus,
            };
            playback.feed(actor.from + sequence as f64 * 0.02, &frame);
        }
    }
    let mut surroundings = Surroundings::new();
    let mut heard = Vec::new();
    for block in 0..(seconds * 100.0) as usize {
        let time = block as f64 * 0.01;
        if block % 5 == 0 {
            let places: Vec<Place> = actors
                .iter()
                .enumerate()
                .map(|(at, actor)| Place {
                    id: at as u16 + 1,
                    position: (actor.place)(time),
                })
                .collect();
            let now = |x: i32, y: i32, z: i32| blocks(time, x, y, z);
            playback.set_scene(&surroundings.step(&now, listener(time), &places));
        }
        heard.extend(playback.render_block(false).mix);
    }
    heard
}

#[test]
#[ignore = "writes sounds"]
fn figures_sounds_to_listen_to() {
    let one = pack(&speech("one", 2), true);
    let two = pack(&speech("two", 3), true);
    let three = pack(&speech("three", 4), true);
    let all = SoundSettings::default();
    let seconds = one.len() as f64 * 0.02 + 2.5;
    let still = |frames: &Vec<Vec<u8>>, kind: Kind, place: fn(f64) -> Point| Actor {
        frames: frames.clone(),
        kind,
        place,
        from: 0.3,
    };

    // The same words in every place.
    let places: [(&str, &Scenery, Walk); 6] = [
        ("02 small wooden house", &PLACES[0], |_| PLACES[0].speaker),
        ("03 large stone hall", &PLACES[1], |_| PLACES[1].speaker),
        ("04 long cave tunnel", &PLACES[2], |_| PLACES[2].speaker),
        ("05 big cave", &PLACES[3], |_| PLACES[3].speaker),
        ("06 wool room", &PLACES[4], |_| PLACES[4].speaker),
        ("07 open field", &PLACES[5], |_| PLACES[5].speaker),
    ];
    let group = [still(&one, Kind::Group, |_| [0.0; 3])];
    let plain = play(
        |_, x, y, z| field(x, y, z),
        |_| at([0.0; 3]),
        &group,
        &all,
        seconds,
    );
    write_wav("01 the voice itself.wav", &plain);
    for (name, place, speaker) in places {
        let listener = at(place.listener);
        let actors = [still(&one, Kind::Nearby, speaker)];
        let blocks = place.blocks;
        let heard = play(
            |_, x, y, z| blocks(x, y, z),
            |_| listener,
            &actors,
            &all,
            seconds,
        );
        println!("{name}: {:.1} dB", level_db(heard.as_flattened()));
        write_wav(&format!("{name}.wav"), &heard);
    }

    // The same again, far away in the hall.
    let far = [still(&one, Kind::Nearby, |_| [13.5, 65.62, 31.5])];
    let heard = play(
        |_, x, y, z| hall(x, y, z),
        |_| at([7.5, 65.62, 3.5]),
        &far,
        &all,
        seconds,
    );
    write_wav("08 large stone hall, 28 blocks away.wav", &heard);

    // Behind a wall. After half of the time a door opens in it, three blocks aside.
    let half = seconds / 2.0;
    let behind_a_door = move |time: f64, x: i32, y: i32, z: i32| match (x, y, z) {
        (_, ..=63, _) => 2 << 4,
        (5, 64, 4) => 64 << 4 | if time > half { 4 } else { 0 },
        (5, 65, 4) => 64 << 4 | 8,
        (5, 64..=67, _) => 1 << 4,
        _ => AIR,
    };
    let actors = [still(&one, Kind::Nearby, |_| [8.5, 65.62, 1.5])];
    let listener = Listener {
        yaw: -90.0,
        ..at([2.5, 65.62, 1.5])
    };
    let heard = play(behind_a_door, |_| listener, &actors, &all, seconds);
    write_wav(
        "09 behind a stone wall, then a door beside opens.wav",
        &heard,
    );

    // Walking around a corner and back.
    let corner = |_: f64, x: i32, y: i32, z: i32| match (x, y, z) {
        (_, ..=63, _) => 2 << 4,
        (5, 64..=70, ..=0) => 1 << 4,
        _ => AIR,
    };
    let walker = [still(&one, Kind::Nearby, |time| {
        let way = 0.5 - 0.5 * (time * 0.7).cos();
        [8.5, 65.62, 5.0 - 13.0 * way]
    })];
    let listener = Listener {
        yaw: -90.0,
        ..at([2.5, 65.62, 2.5])
    };
    let heard = play(corner, |_| listener, &walker, &all, seconds);
    write_wav("10 walking behind a wall and back.wav", &heard);

    // Once around the listener.
    let round = [still(&one, Kind::Nearby, |time| {
        [3.0 * (time * 0.8).sin(), 65.62, 3.0 * (time * 0.8).cos()]
    })];
    let heard = play(
        |_, x, y, z| field(x, y, z),
        |_| at([0.0, 65.62, 0.0]),
        &round,
        &all,
        seconds,
    );
    write_wav("11 walking around the listener.wav", &heard);

    // Three people in the wooden house.
    let talk = [
        still(&one, Kind::Nearby, |_| [5.5, 65.62, 3.5]),
        Actor {
            from: 2.0,
            ..still(&two, Kind::Nearby, |_| [1.5, 65.62, 4.5])
        },
        Actor {
            from: 4.0,
            ..still(&three, Kind::Nearby, |_| [6.5, 65.62, 0.8])
        },
    ];
    let heard = play(
        |_, x, y, z| house(x, y, z),
        |_| at([3.5, 65.62, 1.5]),
        &talk,
        &all,
        seconds + 4.0,
    );
    write_wav("12 three people in the wooden house.wav", &heard);
}

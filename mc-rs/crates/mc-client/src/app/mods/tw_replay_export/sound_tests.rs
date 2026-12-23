//! What an export's mix, its tracks and its files hold when every channel is on.

use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use mc_video::mix::{Clip, Limiter, Voice};

use super::audio::{PlacedSound, Placement, CEILING, RATE};
use super::files::tests::{samples, Folder};
use super::voices::tests::{field, strength, three, Talk};
use super::voices::ChatMix;
use super::AudioPlan;

/// The encoder takes this much at a time (samples of both sides).
const CHUNK: usize = 4096 * 2;

/// The range of the tests: everybody of [`three`] talks in all of it.
const RANGE: Range<u64> = 3_000_000..4_024_000;

/// The names of all channels with their tones.
const CHANNELS: [(&str, f64); 6] = [
    ("Game sound", 550.0),
    ("Microphone", 1100.0),
    ("Desktop", 1500.0),
    ("Alex", 700.0),
    ("Robin", 300.0),
    ("Kim", 400.0),
];

/// How an export is asked for.
#[derive(Clone, Copy)]
struct Asked {
    tracks: bool,
    files: bool,
    plain: bool,
}

fn clip(hz: f64) -> Arc<Clip> {
    let turn = |n: u32| f64::from(n) * hz * std::f64::consts::TAU / f64::from(RATE);
    Arc::new(Clip {
        sample_rate: RATE,
        channels: 1,
        samples: (0..2 * RATE)
            .map(|n| (turn(n).sin() * 0.05) as f32)
            .collect(),
    })
}

/// An export with the game, a microphone, desktop audio and three people, each with a tone.
fn plan(talk: &Talk, asked: Asked, video: &Path) -> AudioPlan {
    let voice = |hz| Voice {
        clip: clip(hz),
        start_frame: 0,
        pitch: 1.0,
        gain: 1.0,
        looping: false,
        end_frame: None,
    };
    let mut plan = AudioPlan {
        sounds: vec![PlacedSound {
            time: RANGE.start,
            clip: clip(CHANNELS[0].1),
            gain: 1.0,
            pitch: 1.0,
            placement: Placement {
                position: None,
                linear: false,
                volume: 1.0,
            },
        }],
        listeners: vec![mc_audio::Listener::origin()],
        mic: Some(voice(CHANNELS[1].1)),
        desktop: Some(voice(CHANNELS[2].1)),
        game: true,
        game_gain: 1.0,
        tracks: asked.tracks,
        chat: talk.plan(RANGE, |wanted| {
            wanted.tracks = if asked.tracks { 9 } else { 0 };
            wanted.files = if asked.files { 9 } else { 0 };
            wanted.plain = asked.plain;
        }),
        files: None,
        kept: None,
    };
    if asked.files {
        plan.add_files(video);
    }
    plan
}

/// One pass of the export: the mix, and the first `tracks` tracks after it.
fn pass(talk: &Talk, plan: &AudioPlan, tracks: usize) -> Vec<Vec<i16>> {
    let mut source = plan.source(RANGE.start).expect("the files can be written");
    let chat = plan.chat.as_ref().expect("they talk");
    chat.scenes().note(RANGE.start, &field(talk, 1.0));
    let mut sounds = vec![Vec::new(); tracks + 1];
    let samples = ((RANGE.end - RANGE.start) * u64::from(RATE) / 1_000_000) as usize * 2;
    let mut chunk = vec![0; CHUNK];
    while sounds[0].len() < samples {
        source.fill(&mut chunk);
        sounds[0].extend(&chunk);
        for (track, sound) in sounds[1..].iter_mut().enumerate() {
            chunk.fill(1);
            source.fill_track(track, &mut chunk);
            sound.extend(&chunk);
        }
    }
    sounds
}

fn left(stereo: &[i16]) -> Vec<i16> {
    stereo.iter().step_by(2).copied().collect()
}

fn floats(sound: &[i16]) -> Vec<f32> {
    sound.iter().map(|s| f32::from(*s) / 32_768.0).collect()
}

/// `sound` has the tone `hz` and none of the other channels'.
fn has_only(sound: &[i16], hz: f64, name: &str) {
    let sound = floats(sound);
    for (_, other) in CHANNELS {
        let level = strength(&sound, other);
        if other == hz {
            assert!(level > 0.01, "{level} of {other} Hz in {name}");
        } else {
            assert!(level < 0.0008, "{level} of {other} Hz in {name}");
        }
    }
}

#[test]
fn every_sound_and_every_person_has_a_track_and_a_file() {
    let talk = three();
    let folder = Folder::new("channels");
    let asked = Asked {
        tracks: true,
        files: true,
        plain: false,
    };
    let mut plan = plan(&talk, asked, &folder.0.join("Fight.mp4"));
    assert_eq!(plan.track_names(), CHANNELS.map(|(name, _)| name));
    let sounds = pass(&talk, &plan, CHANNELS.len());
    plan.keep_files();
    assert_eq!(plan.kept, Some(Ok("Fight audio".to_owned())));

    for ((name, hz), track) in std::iter::zip(CHANNELS, &sounds[1..]) {
        has_only(track, hz, name);
        // The file has the same samples; of a sound without sides it has one.
        let file = folder.0.join("Fight audio").join(format!("{name}.wav"));
        let one_side = matches!(name, "Microphone" | "Desktop");
        let expected = if one_side { left(track) } else { track.clone() };
        assert!(samples(&file) == expected, "the file of {name}");
    }
    assert_eq!(folder.all().len(), 1 + CHANNELS.len());

    // A person's track is what the voices' mixer gives for them, through a limiter of its own.
    let chat = plan.chat.as_ref().expect("they talk");
    let mut alone = ChatMix::new(chat, RANGE.start);
    chat.scenes().note(RANGE.start, &field(&talk, 1.0));
    let mut limiters = [(); 3].map(|()| Limiter::new(CEILING));
    let mut done = 0;
    while done < sounds[0].len() {
        alone.add_to(&mut [0.0; CHUNK]);
        for (person, limiter) in limiters.iter_mut().enumerate() {
            let mut expected = [0; CHUNK];
            limiter.process(alone.sound_of(person), &mut expected);
            let track = &sounds[4 + person][done..][..CHUNK];
            assert!(track == expected, "person {person} at {done}");
        }
        done += CHUNK;
    }

    // Too quiet for a limiter: the mix is the sum of all of them.
    for (n, mixed) in sounds[0].iter().enumerate() {
        let sum: i32 = sounds[1..].iter().map(|track| i32::from(track[n])).sum();
        let off = (sum - i32::from(*mixed)).abs();
        assert!(off <= CHANNELS.len() as i32, "{off} off at {n}");
    }
}

/// Files without tracks: the video has the mix alone. Plain voices have no sides.
#[test]
fn files_go_without_tracks_and_plain_voices_have_one_side() {
    let talk = three();
    let folder = Folder::new("plain");
    let asked = Asked {
        tracks: false,
        files: true,
        plain: true,
    };
    let mut plan = plan(&talk, asked, &folder.0.join("Fight.mp4"));
    assert!(plan.track_names().is_empty());
    let sounds = pass(&talk, &plan, 1);
    assert!(
        sounds[1].iter().all(|sample| *sample == 0),
        "there is no track"
    );
    plan.keep_files();
    let file = |name: &str| samples(&folder.0.join(format!("Fight audio/{name}.wav")));
    for (name, hz) in CHANNELS {
        let sound = file(name);
        let sides = if name == "Game sound" { 2 } else { 1 };
        assert_eq!(sound.len() * 2, sounds[0].len() * sides, "{name}");
        if sides == 2 {
            has_only(&sound, hz, name);
        } else {
            let both: Vec<i16> = sound.iter().flat_map(|sample| [*sample; 2]).collect();
            has_only(&both, hz, name);
        }
    }
    // The mix does not know about any of this.
    let asked = Asked {
        tracks: false,
        files: false,
        plain: false,
    };
    let other = self::plan(&talk, asked, Path::new("nowhere.mp4"));
    assert!(pass(&talk, &other, 0)[0] == sounds[0], "the same video");
}

/// A pass that is done again (the video was too big) and another export write the same bytes.
#[test]
fn every_pass_writes_the_same_files() {
    let talk = three();
    let folder = Folder::new("again");
    let asked = Asked {
        tracks: true,
        files: true,
        plain: false,
    };
    let mut kept = Vec::new();
    for passes in [1, 2] {
        let video = folder.0.join(format!("{passes}.mp4"));
        let mut plan = plan(&talk, asked, &video);
        for _ in 0..passes {
            pass(&talk, &plan, 0);
        }
        plan.keep_files();
        let audio = folder.0.join(format!("{passes} audio"));
        kept.push(
            CHANNELS.map(|(name, _)| {
                std::fs::read(audio.join(format!("{name}.wav"))).expect("the file")
            }),
        );
    }
    assert!(kept[0] == kept[1], "the same bytes");
}

/// An export that is stopped leaves nothing of its files.
#[test]
fn a_stopped_export_has_no_files() {
    let talk = three();
    let folder = Folder::new("stopped-export");
    let asked = Asked {
        tracks: false,
        files: true,
        plain: false,
    };
    let plan = plan(&talk, asked, &folder.0.join("Fight.mp4"));
    pass(&talk, &plan, 0);
    assert_eq!(folder.all().len(), 1 + CHANNELS.len());
    drop(plan);
    assert!(folder.all().is_empty());
}

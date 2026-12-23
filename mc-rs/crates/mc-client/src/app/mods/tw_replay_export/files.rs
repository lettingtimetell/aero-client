//! The sound files beside an exported video: a WAV file for each sound channel and for each person
//! of the voice chat.
//!
//! Every file begins with the video and is as long as it, so an editor puts them under it as they
//! are. They lie in a folder that is named after the video. As long as the video is not done, the
//! folder ends in `.partial`; an export that fails or is stopped takes it away again.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mc_video::wav::WavWriter;

use super::audio::RATE;
use super::safe_file_name;

/// How often the finished folder tries to get its name, and the pause in between: another program
/// may be looking at the new files.
const RENAME_TRIES: u32 = 20;
const RENAME_PAUSE: Duration = Duration::from_millis(25);

/// What went wrong with one of the files.
type Trouble = Arc<Mutex<Option<String>>>;

/// One of the files, while its sound comes.
#[derive(Debug)]
pub(super) struct SoundFile {
    /// `None` once something went wrong with it.
    wav: Option<WavWriter>,
    /// Left and right are the same: one channel is enough.
    mono: bool,
    trouble: Trouble,
}

impl SoundFile {
    /// The next samples, left and right in turns.
    pub(super) fn write(&mut self, stereo: &[i16]) {
        let step = if self.mono { 2 } else { 1 };
        let samples = stereo.iter().step_by(step).copied();
        let written = self.wav.as_mut().map(|wav| wav.write(samples));
        if let Some(Err(error)) = written {
            self.wav = None;
            self.broke(&error);
        }
    }

    fn broke(&self, error: &io::Error) {
        let mut trouble = self.trouble.lock().unwrap_or_else(PoisonError::into_inner);
        trouble.get_or_insert_with(|| error.to_string());
    }
}

/// The sound is over.
impl Drop for SoundFile {
    fn drop(&mut self) {
        if let Some(Err(error)) = self.wav.take().map(WavWriter::finish) {
            self.broke(&error);
        }
    }
}

/// The files of a running export.
#[derive(Debug)]
pub(super) struct SoundFiles {
    /// Where they lie in the end, and where they are until then.
    folder: PathBuf,
    partial: PathBuf,
    /// Their names, and which of them are the same left and right.
    files: Vec<(String, bool)>,
    trouble: Trouble,
}

impl SoundFiles {
    /// Files for the video at `video`, one for each of `channels`: `(name, the same left and
    /// right)`.
    pub(super) fn new<'a>(
        video: &Path,
        channels: impl IntoIterator<Item = (&'a str, bool)>,
    ) -> SoundFiles {
        let stem = video.file_stem().unwrap_or_default().to_string_lossy();
        let beside = |name: String| video.with_file_name(name);
        let (folder, partial) = (1..1000)
            .map(|n| match n {
                1 => format!("{stem} audio"),
                _ => format!("{stem} audio ({n})"),
            })
            .map(|name| (beside(name.clone()), beside(format!("{name}.partial"))))
            .find(|(folder, partial)| !folder.exists() && !partial.exists())
            .unwrap_or_else(|| {
                (
                    beside("audio".to_owned()),
                    beside("audio.partial".to_owned()),
                )
            });
        let mut files: Vec<(String, bool)> = Vec::new();
        for (name, mono) in channels {
            let name = safe_file_name(name);
            let mut file = format!("{name}.wav");
            let mut again = 1;
            // Two people of one name, or one who is called "Microphone".
            let taken = |file: &String| files.iter().any(|(is, _)| is.to_lowercase() == *file);
            while taken(&file.to_lowercase()) {
                again += 1;
                file = format!("{name} ({again}).wav");
            }
            files.push((file, mono));
        }
        SoundFiles {
            folder,
            partial,
            files,
            trouble: Trouble::default(),
        }
    }

    /// Begin all of them, in their order: for the first time, or over what an earlier pass wrote.
    ///
    /// # Errors
    /// A message for the player.
    pub(super) fn open(&self) -> Result<Vec<SoundFile>, String> {
        let begin = || {
            std::fs::create_dir_all(&self.partial)?;
            let mut open = Vec::with_capacity(self.files.len());
            for (name, mono) in &self.files {
                let channels = if *mono { 1 } else { 2 };
                open.push(SoundFile {
                    wav: Some(WavWriter::create(&self.partial.join(name), RATE, channels)?),
                    mono: *mono,
                    trouble: Arc::clone(&self.trouble),
                });
            }
            Ok(open)
        };
        let open: io::Result<_> = begin();
        open.map_err(|error| format!("Could not create the sound files: {error}"))
    }

    /// The video is done: give the folder its name. Afterwards the files are there, or none of
    /// them is.
    ///
    /// # Errors
    /// Why there are none.
    pub(super) fn keep(mut self) -> Result<PathBuf, String> {
        let trouble = self.trouble.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(trouble) = trouble.clone() {
            return Err(trouble);
        }
        drop(trouble);
        // Nothing is to be taken away any more.
        self.files.clear();
        for _ in 0..RENAME_TRIES {
            if std::fs::rename(&self.partial, &self.folder).is_ok() {
                return Ok(self.folder.clone());
            }
            std::thread::sleep(RENAME_PAUSE);
        }
        // They are whole, only the folder's name is not.
        Ok(self.partial.clone())
    }
}

/// The export was stopped, or it failed.
impl Drop for SoundFiles {
    fn drop(&mut self) {
        if self.files.is_empty() {
            return;
        }
        // Only what was made here, one by one.
        for (name, _) in &self.files {
            let _ = std::fs::remove_file(self.partial.join(name));
        }
        let _ = std::fs::remove_dir(&self.partial);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A folder for a test, which takes it away afterwards.
    pub(in super::super) struct Folder(pub(in super::super) PathBuf);

    impl Folder {
        pub(in super::super) fn new(name: &str) -> Folder {
            let folder = format!("mc-sound-files-{}-{name}", std::process::id());
            let folder = std::env::temp_dir().join(folder);
            std::fs::create_dir_all(&folder).expect("a folder");
            Folder(folder)
        }

        /// What is in it, folders with a `/`.
        pub(in super::super) fn all(&self) -> Vec<String> {
            fn look(folder: &Path, before: &str, all: &mut Vec<String>) {
                for entry in std::fs::read_dir(folder).expect("a folder") {
                    let entry = entry.expect("an entry");
                    let name = format!("{before}{}", entry.file_name().to_string_lossy());
                    if entry.path().is_dir() {
                        all.push(format!("{name}/"));
                        look(&entry.path(), &format!("{name}/"), all);
                    } else {
                        all.push(name);
                    }
                }
            }
            let mut all = Vec::new();
            look(&self.0, "", &mut all);
            all.sort();
            all
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const CHANNELS: [(&str, bool); 3] =
        [("Game sound", false), ("Microphone", true), ("Kim", true)];

    /// The samples of a WAV file.
    pub(in super::super) fn samples(path: &Path) -> Vec<i16> {
        let bytes = std::fs::read(path).expect("the file");
        let length = u32::from_le_bytes(bytes[40..44].try_into().expect("four")) as usize;
        assert_eq!(length, bytes.len() - 44, "the header says how long it is");
        let pairs = bytes[44..].chunks_exact(2);
        pairs.map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
    }

    #[test]
    fn the_files_are_there_when_the_video_is() {
        let folder = Folder::new("done");
        let video = folder.0.join("Sky Wars.mp4");
        let files = SoundFiles::new(&video, CHANNELS);
        // Two passes: the second one writes over the first.
        for pass in [7, 1] {
            let mut open = files.open().expect("files");
            for (n, file) in (0i16..).zip(&mut open) {
                for _ in 0..3 {
                    file.write(&[n, -n, pass, -pass].repeat(pass as usize));
                }
            }
            assert_eq!(folder.all()[0], "Sky Wars audio.partial/");
        }
        let kept = files.keep().expect("kept");
        assert_eq!(kept, folder.0.join("Sky Wars audio"));
        assert_eq!(
            folder.all(),
            [
                "Sky Wars audio/",
                "Sky Wars audio/Game sound.wav",
                "Sky Wars audio/Kim.wav",
                "Sky Wars audio/Microphone.wav",
            ]
        );
        assert_eq!(
            samples(&kept.join("Game sound.wav")),
            [0, 0, 1, -1].repeat(3)
        );
        // The left side alone.
        assert_eq!(samples(&kept.join("Kim.wav")), [2, 1].repeat(3));
    }

    #[test]
    fn a_stopped_export_leaves_nothing() {
        let folder = Folder::new("stopped");
        let video = folder.0.join("Sky Wars.mp4");
        let files = SoundFiles::new(&video, CHANNELS);
        let open = files.open().expect("files");
        assert_eq!(folder.all().len(), 4);
        // Something of somebody else's in there stays, and so does the folder then.
        drop(open);
        let own = folder.0.join("Sky Wars audio.partial").join("notes.txt");
        std::fs::write(&own, "mine").expect("written");
        drop(files);
        assert_eq!(
            folder.all(),
            [
                "Sky Wars audio.partial/",
                "Sky Wars audio.partial/notes.txt"
            ]
        );
        std::fs::remove_file(own).expect("removed");
        // Its name is not used again as long as it is there.
        let files = SoundFiles::new(&video, CHANNELS);
        drop(files.open().expect("files"));
        assert!(folder
            .all()
            .contains(&"Sky Wars audio (2).partial/".to_owned()));
        drop(files);
        assert_eq!(folder.all(), ["Sky Wars audio.partial/"]);
    }

    /// Names of players and of channels can be the same, and names can hold anything.
    #[test]
    fn every_file_has_a_name_of_its_own() {
        let names = ["Microphone", "Kim", "KIM", "microphone", "a/b", "nul", ""];
        let files = SoundFiles::new(Path::new("v.mp4"), names.map(|name| (name, true)));
        let made: Vec<_> = files.files.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            made,
            [
                "Microphone.wav",
                "Kim.wav",
                "KIM (2).wav",
                "microphone (2).wav",
                "a_b.wav",
                "_nul.wav",
                "Replay.wav",
            ]
        );
    }

    /// One file cannot be written: the others are not kept either, and the export hears why.
    #[test]
    fn trouble_with_one_file_is_told() {
        let folder = Folder::new("trouble");
        let video = folder.0.join("Sky Wars.mp4");
        let files = SoundFiles::new(&video, CHANNELS);
        let open = files.open().expect("files");
        open[1].broke(&io::Error::other("the disk is full"));
        open[2].broke(&io::Error::other("something else"));
        drop(open);
        assert_eq!(files.keep(), Err("the disk is full".to_owned()));
        assert!(folder.all().is_empty());
    }
}

//! What the voice chat keeps between runs that is no setting: the volume of each person, whether
//! the player is muted, and that they agreed to be heard and recorded.
//!
//! It is a file of its own, `<gameDir>/mc-rs-voice.json`, beside the mod settings and not in them:
//! a setup that players share must not carry other people's accounts, and "Reset to defaults" must
//! not switch a muted microphone on. Nothing in it is ever sent.
//!
//! People are kept by account id, with the last name seen for them, only while their volume is
//! not the ordinary one: whoever is put back to 100% is forgotten.
//!
//! That the player agreed to be heard is not in it either: a game folder that came from somebody
//! else must not open the microphone. It is in [`AGREED_FILE`] in the player's own folder on this
//! computer, beside their accounts. Older versions kept it in the game folder. The first start
//! takes it from there once, on a computer where the player has signed in before, and what a game
//! folder says about it later does not count.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mc_auth::accounts::ACCOUNTS_FILE_NAME;
use mc_voice::Person;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use super::super::SettingsWriter;

/// The file in the game folder.
pub(crate) const FILE_NAME: &str = "mc-rs-voice.json";
/// The file in the player's own folder that says whether they agreed to be heard.
pub(crate) const AGREED_FILE: &str = "voice.json";
/// The most people kept; the one set longest ago is forgotten first.
pub(crate) const MOST_PEOPLE: usize = 1000;
/// A larger file is not ours.
const MOST_BYTES: u64 = 1024 * 1024;
/// The longest name kept, in characters.
const LONGEST_NAME: usize = 32;
/// The highest volume, in percent.
pub(crate) const MOST_PERCENT: u16 = 200;
/// Written this long after the last change, or after the first one while the changes go on.
const QUIET: Duration = Duration::from_millis(750);
const LATEST: Duration = Duration::from_secs(3);

/// Somebody whose voice the player set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KnownPerson {
    /// The account.
    pub(crate) account: Uuid,
    /// The name they had when the player last saw them.
    pub(crate) name: String,
    /// Their volume in percent.
    pub(crate) percent: u16,
    /// Not heard at all.
    pub(crate) muted: bool,
}

impl KnownPerson {
    /// What the voice chat makes of it.
    pub(crate) fn person(&self) -> Person {
        Person {
            volume: f32::from(self.percent) / 100.0,
            muted: self.muted,
        }
    }

    fn is_ordinary(&self) -> bool {
        self.percent == 100 && !self.muted
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct State {
    /// Only read, from the file of an older version.
    agreed: bool,
    muted: bool,
    deafened: bool,
    /// The one set last is the last one.
    people: Vec<KnownPerson>,
}

/// What is kept, and its file.
#[derive(Debug)]
pub(crate) struct Kept {
    path: PathBuf,
    state: State,
    /// The player agreed to be heard, on this computer.
    agreed: bool,
    /// Where that is kept; `None` without a folder of the player's own: then for this run.
    agreed_path: Option<PathBuf>,
    agreed_writer: SettingsWriter,
    /// Grows with every change.
    revision: u64,
    /// The first and the last change that is not written yet.
    unsaved: Option<(Instant, Instant)>,
    writer: SettingsWriter,
}

impl Kept {
    /// Read the file in `game_dir`. Without one, or with one that makes no sense (a copy is then
    /// kept beside it), nothing is set. `own_dir` is the player's own folder on this computer.
    pub(crate) fn load(game_dir: &Path, own_dir: Option<&Path>) -> Kept {
        let path = game_dir.join(FILE_NAME);
        let state = match read(&path) {
            Ok(state) => state,
            Err(Unreadable::Missing) => State::default(),
            Err(Unreadable::Broken(why)) => {
                tracing::warn!("the voice chat's file is not readable: {why}");
                let mut bad = path.as_os_str().to_owned();
                bad.push(".bad");
                if let Err(error) = std::fs::copy(&path, PathBuf::from(bad)) {
                    tracing::warn!(%error, "could not keep a copy of it");
                }
                State::default()
            }
        };
        let mut kept = Kept {
            path,
            agreed: false,
            agreed_path: own_dir.map(|dir| dir.join(AGREED_FILE)),
            agreed_writer: SettingsWriter::default(),
            state,
            revision: 1,
            unsaved: None,
            writer: SettingsWriter::default(),
        };
        match kept.agreed_path.as_deref().map(read_agreed) {
            Some(Some(agreed)) => kept.agreed = agreed,
            // The first start of a version with this file.
            Some(None) => {
                let was_here = own_dir.is_some_and(|dir| dir.join(ACCOUNTS_FILE_NAME).is_file());
                kept.agreed = kept.state.agreed && was_here;
                if let Some(Err(error)) = own_dir.map(std::fs::create_dir_all) {
                    tracing::warn!(%error, "no folder for the voice chat's answer");
                }
                kept.save_agreed();
            }
            None => {}
        }
        kept
    }

    /// Grows with every change; the first one is 1.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// The player confirmed that others can hear and record them.
    pub(crate) fn agreed(&self) -> bool {
        self.agreed
    }

    pub(crate) fn set_agreed(&mut self, agreed: bool) {
        if std::mem::replace(&mut self.agreed, agreed) != agreed {
            // The voice chat reads the settings again.
            self.revision += 1;
            self.save_agreed();
        }
    }

    fn save_agreed(&mut self) {
        if let Some(path) = &self.agreed_path {
            let text = format!("{}\n", json!({ "format": 1, "agreed": self.agreed }));
            self.agreed_writer.submit(path.clone(), text);
        }
    }

    /// The player's microphone is muted.
    pub(crate) fn muted(&self) -> bool {
        self.state.muted
    }

    pub(crate) fn set_muted(&mut self, muted: bool) {
        if std::mem::replace(&mut self.state.muted, muted) != muted {
            self.changed();
        }
    }

    /// The player mutes everyone.
    pub(crate) fn deafened(&self) -> bool {
        self.state.deafened
    }

    pub(crate) fn set_deafened(&mut self, deafened: bool) {
        if std::mem::replace(&mut self.state.deafened, deafened) != deafened {
            self.changed();
        }
    }

    /// Everybody whose voice the player set, the one set last at the end.
    pub(crate) fn people(&self) -> &[KnownPerson] {
        &self.state.people
    }

    /// The volume in percent of `account`, and whether it is muted.
    pub(crate) fn person(&self, account: Uuid) -> (u16, bool) {
        self.state
            .people
            .iter()
            .find(|known| known.account == account)
            .map_or((100, false), |known| (known.percent, known.muted))
    }

    /// Set somebody's volume and whether they are muted. `None` when nothing changed, otherwise
    /// what the voice chat gets.
    pub(crate) fn set_person(
        &mut self,
        account: Uuid,
        name: &str,
        percent: u16,
        muted: bool,
    ) -> Option<Person> {
        let percent = percent.min(MOST_PERCENT);
        if self.person(account) == (percent, muted) {
            return None;
        }
        let name = tidy_name(name).or_else(|| {
            let known = self.state.people.iter().find(|p| p.account == account)?;
            Some(known.name.clone())
        });
        let known = KnownPerson {
            account,
            name: name.unwrap_or_default(),
            percent,
            muted,
        };
        let person = known.person();
        self.state.people.retain(|other| other.account != account);
        if !known.is_ordinary() {
            self.state.people.push(known);
            let surplus = self.state.people.len().saturating_sub(MOST_PEOPLE);
            self.state.people.drain(..surplus);
        }
        self.changed();
        Some(person)
    }

    /// Note the name somebody has now, if they are kept and it changed.
    pub(crate) fn note_name(&mut self, account: Uuid, name: &str) {
        let Some(known) = self
            .state
            .people
            .iter_mut()
            .find(|known| known.account == account)
        else {
            return;
        };
        if known.name == name {
            return;
        }
        if let Some(name) = tidy_name(name).filter(|name| *name != known.name) {
            known.name = name;
            self.changed();
        }
    }

    fn changed(&mut self) {
        let now = Instant::now();
        self.revision += 1;
        let first = self.unsaved.map_or(now, |(first, _)| first);
        self.unsaved = Some((first, now));
    }

    /// Write what changed once the player leaves it alone for a moment. Off the game's thread.
    pub(crate) fn save_when_due(&mut self, now: Instant) {
        let Some((first, last)) = self.unsaved else {
            return;
        };
        if now.saturating_duration_since(last) >= QUIET
            || now.saturating_duration_since(first) >= LATEST
        {
            self.save();
        }
    }

    fn save(&mut self) {
        self.unsaved = None;
        let mut text = to_json(&self.state).to_string();
        text.push('\n');
        self.writer.submit(self.path.clone(), text);
    }

    /// Write what is left and wait for it (the end of the game).
    pub(crate) fn flush(&mut self) {
        if self.unsaved.is_some() {
            self.save();
        }
        self.writer.wait_idle();
        self.agreed_writer.wait_idle();
    }
}

/// Whether the player agreed, as the file in their own folder says: only a clear yes counts.
/// `None` when there is no such file.
fn read_agreed(path: &Path) -> Option<bool> {
    let bytes = match std::fs::metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Ok(about) if about.len() <= MOST_BYTES => std::fs::read(path).unwrap_or_default(),
        _ => Vec::new(),
    };
    let value: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    Some(value.get("agreed").and_then(Value::as_bool) == Some(true))
}

enum Unreadable {
    Missing,
    Broken(String),
}

fn read(path: &Path) -> Result<State, Unreadable> {
    let broken = |error: &dyn std::fmt::Display| Unreadable::Broken(error.to_string());
    match std::fs::metadata(path) {
        Ok(about) if about.len() > MOST_BYTES => {
            return Err(Unreadable::Broken("it is too long".to_owned()));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Unreadable::Missing);
        }
        Err(error) => return Err(broken(&error)),
    }
    let bytes = std::fs::read(path).map_err(|error| broken(&error))?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| broken(&error))?;
    let Value::Object(root) = value else {
        return Err(Unreadable::Broken("it is no object".to_owned()));
    };
    Ok(from_json(&root))
}

/// Everything that makes sense; the rest is left out.
fn from_json(root: &Map<String, Value>) -> State {
    let flag = |name: &str| root.get(name).and_then(Value::as_bool).unwrap_or(false);
    let mut people: Vec<KnownPerson> = Vec::new();
    for entry in root
        .get("people")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let Some(account) = entry
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            continue;
        };
        let percent = entry
            .get("volume")
            .and_then(Value::as_f64)
            .filter(|volume| volume.is_finite())
            .map_or(100, |volume| {
                volume.round().clamp(0.0, f64::from(MOST_PERCENT)) as u16
            });
        let known = KnownPerson {
            account,
            name: entry
                .get("name")
                .and_then(Value::as_str)
                .and_then(tidy_name)
                .unwrap_or_default(),
            percent,
            muted: entry.get("muted").and_then(Value::as_bool).unwrap_or(false),
        };
        people.retain(|other| other.account != account);
        if !known.is_ordinary() {
            people.push(known);
        }
    }
    let surplus = people.len().saturating_sub(MOST_PEOPLE);
    people.drain(..surplus);
    State {
        agreed: flag("agreed"),
        muted: flag("muted"),
        deafened: flag("deafened"),
        people,
    }
}

fn to_json(state: &State) -> Value {
    let people: Vec<Value> = state
        .people
        .iter()
        .map(|known| {
            json!({
                "id": known.account.hyphenated().to_string(),
                "name": known.name,
                "volume": known.percent,
                "muted": known.muted,
            })
        })
        .collect();
    json!({
        "format": 1,
        "muted": state.muted,
        "deafened": state.deafened,
        "people": people,
    })
}

/// A name fit to be kept and shown: no control characters or colours, at most [`LONGEST_NAME`]
/// characters. `None` when nothing is left.
fn tidy_name(name: &str) -> Option<String> {
    let name: String = name
        .chars()
        .filter(|c| !c.is_control() && *c != '\u{a7}')
        .take(LONGEST_NAME)
        .collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// The game folder `dir`, and the player's own folder in it.
    fn load(dir: &tempfile::TempDir) -> Kept {
        Kept::load(dir.path(), Some(&dir.path().join("own")))
    }

    /// What an older version wrote into the game folder when the player had agreed.
    fn agreed_in_the_game_folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a folder");
        let text = r#"{"format":1,"agreed":true,"muted":false,"deafened":false,"people":[]}"#;
        std::fs::write(dir.path().join(FILE_NAME), text).expect("written");
        dir
    }

    /// Somebody else's game folder says nothing about this player.
    #[test]
    fn a_shared_game_folder_agrees_to_nothing() {
        // A computer that never saw the game: the folder was there before the first start.
        let shared = agreed_in_the_game_folder();
        let own = tempfile::tempdir().expect("a folder");
        for _ in 0..2 {
            let mut kept = Kept::load(shared.path(), Some(own.path()));
            assert!(!kept.agreed());
            kept.flush();
            // Signing in changes nothing about it.
            std::fs::write(own.path().join(ACCOUNTS_FILE_NAME), "{}").expect("written");
        }
        // Without a folder of the player's own nobody knows.
        assert!(!Kept::load(shared.path(), None).agreed());
        // Somebody who plays already, never agreed, and gets the folder later.
        let own = tempfile::tempdir().expect("a folder");
        std::fs::write(own.path().join(ACCOUNTS_FILE_NAME), "{}").expect("written");
        let before = tempfile::tempdir().expect("a folder");
        Kept::load(before.path(), Some(own.path())).flush();
        assert!(!Kept::load(shared.path(), Some(own.path())).agreed());
        // And who agreed here has not agreed for whoever gets their game folder.
        let dir = tempfile::tempdir().expect("a folder");
        let mut kept = load(&dir);
        kept.set_agreed(true);
        kept.set_muted(true);
        kept.flush();
        let text = std::fs::read_to_string(dir.path().join(FILE_NAME)).expect("the file");
        assert!(!text.contains("agreed"), "{text}");
    }

    /// Whoever agreed in an older version is not asked again.
    #[test]
    fn an_update_keeps_the_answer() {
        let game = agreed_in_the_game_folder();
        let own = tempfile::tempdir().expect("a folder");
        std::fs::write(own.path().join(ACCOUNTS_FILE_NAME), "{}").expect("written");
        let mut kept = Kept::load(game.path(), Some(own.path()));
        assert!(kept.agreed());
        kept.set_muted(true);
        kept.flush();
        assert!(Kept::load(game.path(), Some(own.path())).agreed());
        // The answer is about the player, not about one of their game folders.
        let other = tempfile::tempdir().expect("a folder");
        assert!(Kept::load(other.path(), Some(own.path())).agreed());
    }

    #[test]
    fn a_broken_answer_is_a_no() {
        for text in [
            "",
            "{",
            "[true]",
            "true",
            r#"{"agreed":"yes"}"#,
            r#"{"agreed":1}"#,
        ] {
            let game = agreed_in_the_game_folder();
            let own = tempfile::tempdir().expect("a folder");
            std::fs::write(own.path().join(ACCOUNTS_FILE_NAME), "{}").expect("written");
            std::fs::write(own.path().join(AGREED_FILE), text).expect("written");
            assert!(
                !Kept::load(game.path(), Some(own.path())).agreed(),
                "{text}"
            );
        }
    }

    #[test]
    fn it_survives_a_restart() {
        let dir = tempfile::tempdir().expect("a folder");
        let mut kept = load(&dir);
        assert!(!kept.agreed() && !kept.muted() && !kept.deafened());
        assert!(kept.people().is_empty());
        kept.set_agreed(true);
        kept.set_muted(true);
        kept.set_person(account(1), "Robin", 150, false);
        kept.set_person(account(2), "Kim", 100, true);
        kept.flush();
        let again = load(&dir);
        assert!(again.agreed() && again.muted() && !again.deafened());
        assert_eq!(again.person(account(1)), (150, false));
        assert_eq!(again.person(account(2)), (100, true));
        assert_eq!(again.person(account(3)), (100, false), "nobody set them");
        let names: Vec<&str> = again.people().iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Robin", "Kim"]);
    }

    /// Nothing is written while nothing changes: a player who never uses the voice chat has no
    /// file.
    #[test]
    fn no_file_without_a_change() {
        let dir = tempfile::tempdir().expect("a folder");
        let mut kept = load(&dir);
        kept.set_muted(false);
        kept.set_agreed(false);
        assert_eq!(kept.set_person(account(1), "Robin", 100, false), None);
        kept.note_name(account(1), "Robin");
        assert_eq!(kept.revision(), 1);
        kept.save_when_due(Instant::now() + Duration::from_secs(60));
        kept.flush();
        assert!(!dir.path().join(FILE_NAME).exists());
    }

    /// Back to the ordinary volume: the person is forgotten.
    #[test]
    fn whoever_is_ordinary_again_is_forgotten() {
        let dir = tempfile::tempdir().expect("a folder");
        let mut kept = load(&dir);
        let set = kept.set_person(account(1), "Robin", 40, false);
        assert_eq!(
            set,
            Some(Person {
                volume: 0.4,
                muted: false
            })
        );
        assert_eq!(
            kept.set_person(account(1), "Robin", 100, false),
            Some(Person::default()),
            "the voice chat is told"
        );
        assert!(kept.people().is_empty());
        kept.flush();
        let text = std::fs::read_to_string(dir.path().join(FILE_NAME)).expect("the file");
        assert!(!text.contains("Robin"));
    }

    #[test]
    fn the_last_name_is_kept_and_names_are_tidy() {
        let dir = tempfile::tempdir().expect("a folder");
        let mut kept = load(&dir);
        kept.set_person(account(1), "Rob\u{a7}4in\n", 40, false);
        assert_eq!(kept.people()[0].name, "Rob4in");
        kept.note_name(account(1), "Robin_New");
        assert_eq!(kept.people()[0].name, "Robin_New");
        // An empty name keeps the last one.
        kept.set_person(account(1), "", 60, false);
        assert_eq!(kept.people()[0].name, "Robin_New");
        kept.note_name(account(1), &"x".repeat(500));
        assert_eq!(kept.people()[0].name.len(), LONGEST_NAME);
        kept.note_name(account(9), "Nobody");
        assert_eq!(kept.people().len(), 1);
    }

    #[test]
    fn there_is_an_end_to_the_people_and_to_the_volume() {
        let dir = tempfile::tempdir().expect("a folder");
        let mut kept = load(&dir);
        for n in 0..(MOST_PEOPLE as u128 + 5) {
            kept.set_person(account(n + 1), "Somebody", 50, false);
        }
        assert_eq!(kept.people().len(), MOST_PEOPLE);
        assert_eq!(kept.person(account(1)), (100, false), "the oldest is gone");
        kept.set_person(account(7000), "Loud", 9000, false);
        assert_eq!(kept.person(account(7000)), (MOST_PERCENT, false));
    }

    #[test]
    fn nonsense_in_the_file_costs_only_itself() {
        let dir = tempfile::tempdir().expect("a folder");
        let path = dir.path().join(FILE_NAME);
        let one = account(1).hyphenated().to_string();
        std::fs::write(
            &path,
            format!(
                r#"{{"format": 7, "agreed": "yes", "muted": true, "more": [1], "people": [
                    5, {{"id": "no id"}}, {{"name": "No Id"}},
                    {{"id": "{one}", "volume": 1e300}},
                    {{"id": "{}", "volume": "loud", "muted": true}},
                    {{"id": "{one}", "name": "Robin", "volume": -4}}]}}"#,
                account(2).hyphenated()
            ),
        )
        .expect("written");
        let kept = load(&dir);
        assert!(!kept.agreed(), "only a clear yes counts");
        assert!(kept.muted());
        assert_eq!(kept.person(account(1)), (0, false), "the last entry counts");
        assert_eq!(kept.person(account(2)), (100, true));
        assert_eq!(kept.people().len(), 2);
        assert!(!dir.path().join("mc-rs-voice.json.bad").exists());
    }

    #[test]
    fn a_broken_file_is_kept_aside() {
        for text in ["{ this is not json", "[]", "", "\"text\""] {
            let dir = tempfile::tempdir().expect("a folder");
            std::fs::write(dir.path().join(FILE_NAME), text).expect("written");
            let kept = load(&dir);
            assert!(!kept.agreed() && kept.people().is_empty());
            let aside = std::fs::read_to_string(dir.path().join("mc-rs-voice.json.bad"));
            assert_eq!(aside.expect("a copy"), text);
        }
    }

    /// Dragging a slider writes the file once it rests, and now and then on the way.
    #[test]
    fn changes_are_written_together() {
        let dir = tempfile::tempdir().expect("a folder");
        let mut kept = load(&dir);
        kept.set_person(account(1), "Robin", 40, false);
        kept.save_when_due(Instant::now());
        assert!(kept.unsaved.is_some(), "not yet");
        kept.save_when_due(Instant::now() + QUIET);
        assert!(kept.unsaved.is_none());
        kept.flush();
        assert!(dir.path().join(FILE_NAME).exists());
    }
}

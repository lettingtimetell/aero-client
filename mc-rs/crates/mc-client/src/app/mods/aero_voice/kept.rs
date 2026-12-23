//! What the voice chat keeps between runs that is no setting: the volume of each person, whether
//! the player is muted, and that they agreed to be heard and recorded.
//!
//! It is a file of its own, `<gameDir>/mc-rs-voice.json`, beside the mod settings and not in them:
//! a setup that players share must not carry other people's accounts, and "Reset to defaults" must
//! not switch a muted microphone on. Nothing in it is ever sent.
//!
//! People are kept by account id, with the last name seen for them, only while their volume is
//! not the ordinary one: whoever is put back to 100% is forgotten.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mc_voice::Person;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use super::super::SettingsWriter;

/// The file in the game folder.
pub(crate) const FILE_NAME: &str = "mc-rs-voice.json";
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
    /// Grows with every change.
    revision: u64,
    /// The first and the last change that is not written yet.
    unsaved: Option<(Instant, Instant)>,
    writer: SettingsWriter,
}

impl Kept {
    /// Read the file in `game_dir`. Without one, or with one that makes no sense (a copy is then
    /// kept beside it), nothing is set.
    pub(crate) fn load(game_dir: &Path) -> Kept {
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
        Kept {
            path,
            state,
            revision: 1,
            unsaved: None,
            writer: SettingsWriter::default(),
        }
    }

    /// Grows with every change; the first one is 1.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// The player confirmed that others can hear and record them.
    pub(crate) fn agreed(&self) -> bool {
        self.state.agreed
    }

    pub(crate) fn set_agreed(&mut self, agreed: bool) {
        if std::mem::replace(&mut self.state.agreed, agreed) != agreed {
            self.changed();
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
    }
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
        "agreed": state.agreed,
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

    #[test]
    fn it_survives_a_restart() {
        let dir = tempfile::tempdir().expect("a folder");
        let mut kept = Kept::load(dir.path());
        assert!(!kept.agreed() && !kept.muted() && !kept.deafened());
        assert!(kept.people().is_empty());
        kept.set_agreed(true);
        kept.set_muted(true);
        kept.set_person(account(1), "Robin", 150, false);
        kept.set_person(account(2), "Kim", 100, true);
        kept.flush();
        let again = Kept::load(dir.path());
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
        let mut kept = Kept::load(dir.path());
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
        let mut kept = Kept::load(dir.path());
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
        let mut kept = Kept::load(dir.path());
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
        let mut kept = Kept::load(dir.path());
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
        let kept = Kept::load(dir.path());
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
            let kept = Kept::load(dir.path());
            assert!(!kept.agreed() && kept.people().is_empty());
            let aside = std::fs::read_to_string(dir.path().join("mc-rs-voice.json.bad"));
            assert_eq!(aside.expect("a copy"), text);
        }
    }

    /// Dragging a slider writes the file once it rests, and now and then on the way.
    #[test]
    fn changes_are_written_together() {
        let dir = tempfile::tempdir().expect("a folder");
        let mut kept = Kept::load(dir.path());
        kept.set_person(account(1), "Robin", 40, false);
        kept.save_when_due(Instant::now());
        assert!(kept.unsaved.is_some(), "not yet");
        kept.save_when_due(Instant::now() + QUIET);
        assert!(kept.unsaved.is_none());
        kept.flush();
        assert!(dir.path().join(FILE_NAME).exists());
    }
}

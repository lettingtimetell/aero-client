//! The voice chat's keys, and to whom the player talks.

use mc_voice::{Group, Talk};

/// The keys, in the order of [`mc_mods::mods::aero_voice::KEYS`].
pub(crate) const KEY_COUNT: usize = mc_mods::mods::aero_voice::KEYS.len();
const TALK: usize = 0;
const GROUP: usize = 1;
const WHISPER: usize = 2;
const MUTE: usize = 3;
const DEAFEN: usize = 4;
const SCREEN: usize = 5;

/// Which keys to talk are held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Held {
    /// Push to talk.
    pub(crate) talk: bool,
    /// Talk to the group only.
    pub(crate) group: bool,
    /// Whisper.
    pub(crate) whisper: bool,
}

/// Which keys were pressed just now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Pressed {
    /// The key to talk.
    pub(crate) talk: bool,
    /// Mute the microphone, or switch it on again.
    pub(crate) mute: bool,
    /// Mute everyone, or hear them again.
    pub(crate) deafen: bool,
    /// Open the Voice screen.
    pub(crate) screen: bool,
}

/// Where the keys count at this moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Here {
    /// Everywhere the player does not type.
    Counts,
    /// F3 is held: a press belongs to F3. A key that was held before goes on.
    BelongsToF3,
    /// The player types, or picks a key.
    No,
}

/// The state of the keys at the last look.
#[derive(Debug, Default)]
pub(crate) struct Keys {
    down: [bool; KEY_COUNT],
    /// The keys to talk that were pressed where they count and have been held there since. A key
    /// held while a screen with text closes is not one of them, so the last letter of a message
    /// never opens the microphone.
    held: [bool; 3],
    /// False until the first look since the mod was switched on: a key held then is no press.
    armed: bool,
}

impl Keys {
    /// One look at the keys: `down` is whether each is held.
    pub(crate) fn look(&mut self, down: [bool; KEY_COUNT], here: Here) -> (Held, Pressed) {
        let armed = std::mem::replace(&mut self.armed, true);
        let mut pressed = [false; KEY_COUNT];
        for (index, pressed) in pressed.iter_mut().enumerate() {
            *pressed = armed && down[index] && !self.down[index] && here == Here::Counts;
        }
        for (index, held) in self.held.iter_mut().enumerate() {
            *held = down[index] && here != Here::No && (*held || pressed[index]);
        }
        self.down = down;
        let held = Held {
            talk: self.held[TALK],
            group: self.held[GROUP],
            whisper: self.held[WHISPER],
        };
        let pressed = Pressed {
            talk: pressed[TALK],
            mute: pressed[MUTE],
            deafen: pressed[DEAFEN],
            screen: pressed[SCREEN],
        };
        (held, pressed)
    }

    /// Forget everything: the mod was switched off.
    pub(crate) fn reset(&mut self) {
        *self = Keys::default();
    }
}

/// How the player talks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TalkWith {
    /// While they hold the key.
    Key,
    /// While they are loud enough.
    Voice,
    /// From one press of the key to the next.
    Toggle,
    /// Not at all: they only listen.
    #[default]
    Nothing,
}

/// To whom the player talks when no key says otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TalkTo {
    /// The players nearby and the group.
    #[default]
    Both,
    /// The players nearby.
    Nearby,
    /// The group.
    Group,
}

/// What the held keys and the settings ask for. `open` is a microphone that the player switched
/// on with the toggle key, `group` the group the player talks to ([`GroupChoice`]).
///
/// The key for the group and the key to whisper narrow the circle while they are held, whatever
/// the settings say. Without a group, talking to the group reaches nobody: what was meant for a
/// few must not go to everybody nearby instead.
pub(crate) fn talk(held: Held, open: bool, to: TalkTo, group: Option<u16>) -> Talk {
    if held.whisper {
        return Talk {
            pressed: true,
            open,
            whisper: true,
            nearby: true,
            group: None,
        };
    }
    if held.group {
        return Talk {
            pressed: true,
            open,
            whisper: false,
            nearby: false,
            group,
        };
    }
    Talk {
        pressed: held.talk,
        open,
        whisper: false,
        nearby: to != TalkTo::Group,
        group: group.filter(|_| to != TalkTo::Nearby),
    }
}

/// The group the player talks to.
///
/// A group the player makes or joins becomes it at once: that is why they joined. A group the
/// server puts them in (a team) only does when there is no other. When they are out of the
/// chosen one, the newest of the others takes its place, one of their own first.
#[derive(Debug, Default)]
pub(crate) struct GroupChoice {
    /// The groups the player may talk to, the newest last: the id, and whether the server made it.
    known: Vec<(u16, bool)>,
    chosen: Option<u16>,
    /// Room for the next look.
    next: Vec<(u16, bool)>,
}

impl GroupChoice {
    /// The group.
    pub(crate) fn chosen(&self) -> Option<u16> {
        self.chosen
    }

    /// The player picks a group. One they may not talk to is not taken.
    pub(crate) fn choose(&mut self, group: u16) {
        if self.known.iter().any(|(id, _)| *id == group) {
            self.chosen = Some(group);
        }
    }

    /// Follow the player's groups.
    pub(crate) fn follow<'a>(&mut self, groups: impl Iterator<Item = &'a Group>) {
        self.next.clear();
        self.next.extend(
            groups
                .filter(|group| group.may_talk())
                .map(|group| (group.id, group.by_server())),
        );
        if self.next.len() == self.known.len()
            && self.next.iter().all(|entry| self.known.contains(entry))
        {
            return;
        }
        let next = &self.next;
        self.known.retain(|entry| next.contains(entry));
        for &(id, by_server) in next {
            if !self.known.contains(&(id, by_server)) {
                self.known.push((id, by_server));
                if !by_server {
                    self.chosen = Some(id);
                }
            }
        }
        let still = |id: u16| self.known.iter().any(|(known, _)| *known == id);
        if !self.chosen.is_some_and(still) {
            let own = self.known.iter().rev().find(|(_, by_server)| !by_server);
            self.chosen = own.or(self.known.last()).map(|(id, _)| *id);
        }
    }

    /// Another server, or none.
    pub(crate) fn reset(&mut self) {
        *self = GroupChoice::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: [bool; KEY_COUNT] = [false; KEY_COUNT];

    fn down(keys: &[usize]) -> [bool; KEY_COUNT] {
        let mut down = NONE;
        for key in keys {
            down[*key] = true;
        }
        down
    }

    /// The keys' order is the catalog's.
    #[test]
    fn the_order_is_the_catalogs() {
        use mc_mods::mods::aero_voice as options;
        let order = [TALK, GROUP, WHISPER, MUTE, DEAFEN, SCREEN];
        let ids = [
            options::KEY_TALK,
            options::KEY_GROUP,
            options::KEY_WHISPER,
            options::KEY_MUTE,
            options::KEY_DEAFEN,
            options::KEY_SCREEN,
        ];
        for (index, id) in order.into_iter().zip(ids) {
            assert_eq!(options::KEYS[index], id);
        }
    }

    #[test]
    fn a_key_to_talk_counts_while_it_is_held() {
        let mut keys = Keys::default();
        keys.look(NONE, Here::Counts);
        let (held, _) = keys.look(down(&[TALK]), Here::Counts);
        assert!(held.talk);
        // Into an inventory and out again: still held.
        assert!(keys.look(down(&[TALK]), Here::Counts).0.talk);
        assert!(!keys.look(NONE, Here::Counts).0.talk);
        let (held, _) = keys.look(down(&[WHISPER, GROUP]), Here::Counts);
        assert!(held.whisper && held.group && !held.talk);
    }

    /// A key that types a letter never opens the microphone, also not when the chat closes while
    /// it is still held; and opening the chat with it held ends the talk.
    #[test]
    fn typing_never_talks() {
        let mut keys = Keys::default();
        keys.look(NONE, Here::Counts);
        assert!(!keys.look(down(&[TALK]), Here::No).0.talk);
        assert!(
            !keys.look(down(&[TALK]), Here::Counts).0.talk,
            "chat closed"
        );
        keys.look(NONE, Here::Counts);
        assert!(keys.look(down(&[TALK]), Here::Counts).0.talk);
        assert!(!keys.look(down(&[TALK]), Here::No).0.talk, "chat opened");
        assert!(!keys.look(down(&[TALK]), Here::Counts).0.talk);
    }

    /// F3's own combinations press nothing, but a key held before goes on.
    #[test]
    fn f3_keeps_its_presses() {
        let mut keys = Keys::default();
        keys.look(NONE, Here::Counts);
        let (held, pressed) = keys.look(down(&[TALK, MUTE]), Here::BelongsToF3);
        assert_eq!((held, pressed), (Held::default(), Pressed::default()));
        keys.look(NONE, Here::Counts);
        assert!(keys.look(down(&[TALK]), Here::Counts).0.talk);
        assert!(keys.look(down(&[TALK]), Here::BelongsToF3).0.talk);
    }

    #[test]
    fn the_other_keys_act_once_per_press() {
        let mut keys = Keys::default();
        // Held when the mod was switched on: no press.
        assert!(!keys.look(down(&[MUTE]), Here::Counts).1.mute);
        assert!(!keys.look(down(&[MUTE]), Here::Counts).1.mute);
        keys.look(NONE, Here::Counts);
        let (_, pressed) = keys.look(down(&[MUTE, DEAFEN, SCREEN]), Here::Counts);
        assert!(pressed.mute && pressed.deafen && pressed.screen);
        let (_, pressed) = keys.look(down(&[MUTE, DEAFEN, SCREEN]), Here::Counts);
        assert_eq!(pressed, Pressed::default(), "held");
        keys.look(NONE, Here::Counts);
        assert!(!keys.look(down(&[MUTE]), Here::No).1.mute, "typed");
        assert!(
            !keys.look(down(&[MUTE]), Here::Counts).1.mute,
            "no new press"
        );
        keys.reset();
        assert!(!keys.look(down(&[MUTE]), Here::Counts).1.mute, "armed anew");
    }

    #[test]
    fn who_hears_the_player() {
        let key = Held {
            talk: true,
            ..Held::default()
        };
        let both = talk(key, false, TalkTo::Both, Some(3));
        assert!(both.pressed && both.nearby && !both.whisper);
        assert_eq!(both.group, Some(3));
        let nearby = talk(key, false, TalkTo::Nearby, Some(3));
        assert!(nearby.nearby);
        assert_eq!(nearby.group, None);
        let group = talk(key, false, TalkTo::Group, Some(3));
        assert!(!group.nearby);
        assert_eq!(group.group, Some(3));
        // Voice activation needs the circle without a key.
        let silent = talk(Held::default(), false, TalkTo::Both, Some(3));
        assert!(!silent.pressed && silent.nearby);
        assert_eq!(silent.group, Some(3));
    }

    /// Without a group, what was meant for the group reaches nobody.
    #[test]
    fn words_for_the_group_never_go_to_everybody() {
        let key = Held {
            talk: true,
            ..Held::default()
        };
        let on = talk(Held::default(), true, TalkTo::Both, Some(3));
        assert!(on.open && !on.pressed && on.nearby, "switched on");
        assert_eq!(on.group, Some(3));
        let lonely = talk(key, false, TalkTo::Group, None);
        assert!(!lonely.nearby && lonely.group.is_none());
        let group_key = Held {
            group: true,
            ..Held::default()
        };
        for to in [TalkTo::Both, TalkTo::Nearby, TalkTo::Group] {
            let only = talk(group_key, false, to, Some(9));
            assert!(only.pressed && !only.nearby && !only.whisper);
            assert_eq!(only.group, Some(9));
            let lonely = talk(group_key, false, to, None);
            assert!(!lonely.nearby && lonely.group.is_none());
        }
    }

    #[test]
    fn a_whisper_is_for_those_nearby_alone() {
        for to in [TalkTo::Both, TalkTo::Nearby, TalkTo::Group] {
            let whisper = Held {
                whisper: true,
                talk: true,
                group: true,
            };
            let said = talk(whisper, false, to, Some(9));
            assert!(said.pressed && said.whisper && said.nearby);
            assert_eq!(said.group, None);
        }
    }

    fn group(id: u16, by_server: bool, may_talk: bool) -> Group {
        super::super::tests::group(id, by_server, may_talk)
    }

    #[test]
    fn the_group_the_player_joins_is_where_they_talk() {
        let mut choice = GroupChoice::default();
        choice.follow([].iter());
        assert_eq!(choice.chosen(), None);
        // A team from the server: there is no other.
        let team = group(1, true, true);
        choice.follow([team.clone()].iter());
        assert_eq!(choice.chosen(), Some(1));
        // The player joins a group of players.
        let party = group(5, false, true);
        choice.follow([team.clone(), party.clone()].iter());
        assert_eq!(choice.chosen(), Some(5));
        // Another team changes nothing.
        let other_team = group(2, true, true);
        choice.follow([other_team.clone(), party.clone()].iter());
        assert_eq!(choice.chosen(), Some(5));
        // Out of the party: the team is left.
        choice.follow([other_team.clone()].iter());
        assert_eq!(choice.chosen(), Some(2));
        choice.follow([].iter());
        assert_eq!(choice.chosen(), None);
    }

    #[test]
    fn the_player_picks_among_their_groups() {
        let mut choice = GroupChoice::default();
        let groups = [
            group(1, true, true),
            group(5, false, true),
            group(6, false, true),
        ];
        choice.follow(groups.iter());
        assert_eq!(choice.chosen(), Some(6), "the newest of their own");
        choice.choose(1);
        assert_eq!(choice.chosen(), Some(1));
        choice.choose(77);
        assert_eq!(choice.chosen(), Some(1), "not one of theirs");
        choice.follow(groups.iter());
        assert_eq!(choice.chosen(), Some(1), "kept while nothing changes");
        choice.reset();
        assert_eq!(choice.chosen(), None);
    }

    /// A group the player may only listen to is never the one they talk to.
    #[test]
    fn a_group_to_listen_to_is_not_talked_to() {
        let mut choice = GroupChoice::default();
        let briefing = group(3, true, false);
        choice.follow([briefing.clone()].iter());
        assert_eq!(choice.chosen(), None);
        choice.choose(3);
        assert_eq!(choice.chosen(), None);
        // The server lets them talk: now it is.
        let allowed = group(3, true, true);
        choice.follow([allowed].iter());
        assert_eq!(choice.chosen(), Some(3));
        choice.follow([briefing].iter());
        assert_eq!(choice.chosen(), None);
    }
}

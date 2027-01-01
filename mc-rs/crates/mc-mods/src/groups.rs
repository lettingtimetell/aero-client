//! Mods of the menu that are made of several parts: Shaders, Image Quality, Sky, Vanilla HUD, Bed
//! Wars and Chat Messages.
//!
//! The menu lists a group as one mod. Its parts keep everything they had as mods of their own:
//! their id, their settings, their HUD elements and their entry in the settings file. Only the
//! menu shows them inside the group, each under its own heading with its own switch, and
//! [`crate::ModSettings`] ties the switches together:
//!
//! * **Off, every part does what it does out of the box** ([`GroupPart::rest`]): nothing for most
//!   of them, the vanilla look for the two that are named after a part of the game (the vanilla sky
//!   and the held item's name). What was picked is kept for the next time the group is on.
//! * **Turning a part on turns its group on** (with that part alone), and a group with nothing left
//!   to do turns itself off, so the switch in the list always says whether the group does anything.
//! * **[`GroupKind::OneOf`]** (Shaders): one part at a time. Picking one replaces the other.
//!
//! The client asks for a part by its id (`settings.enabled("anti_aliasing")`) and gets what is in
//! force, so it needs to know nothing about groups.
//!
//! [`BUILT_IN`] is the other half of a short list: behaviours that are always on, with nothing to
//! set, which the menu therefore does not list at all.

use crate::category::Category;
use crate::descriptor::ModDescriptor;

/// How a group's parts go together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    /// Each part has its own switch.
    Parts,
    /// One part at a time: the group shows a choice between them.
    OneOf,
}

/// One part of a group.
#[derive(Debug)]
pub struct GroupPart {
    /// The part's catalog id.
    pub id: &'static str,
    /// Its short name in the choice of a [`GroupKind::OneOf`] group.
    pub label: &'static str,
    /// Whether the part is at work while its group is off. It is the part's switch out of the box
    /// too, so a fresh install and a group that is off play the same.
    pub rest: bool,
}

/// A mod of the menu made of several parts.
#[derive(Debug)]
pub struct ModGroup {
    /// The group's own catalog id: what the menu lists, pins and counts.
    pub id: &'static str,
    /// How the parts go together.
    pub kind: GroupKind,
    /// The parts, in the order the settings window shows them.
    pub parts: &'static [GroupPart],
    /// The parts that turning the group on turns on while none is picked yet.
    pub first: &'static [&'static str],
}

const fn part(id: &'static str) -> GroupPart {
    GroupPart {
        id,
        label: "",
        rest: false,
    }
}

const fn vanilla(id: &'static str) -> GroupPart {
    GroupPart {
        id,
        label: "",
        rest: true,
    }
}

const fn choice(id: &'static str, label: &'static str) -> GroupPart {
    GroupPart {
        id,
        label,
        rest: false,
    }
}

/// Every group.
pub static GROUPS: &[ModGroup] = &[
    ModGroup {
        id: "shaders",
        kind: GroupKind::OneOf,
        parts: &[
            choice("shaders_classic", "Classic"),
            choice("shaders_dreamy", "Dreamy"),
            choice("shaders_underwater", "Underwater"),
            choice("shaders_raytraced", "Ray Traced"),
        ],
        first: &["shaders_classic"],
    },
    ModGroup {
        id: "image_quality",
        kind: GroupKind::Parts,
        parts: &[
            part("anti_aliasing"),
            part("anisotropic_filtering"),
            part("ambient_occlusion"),
            part("render_scale"),
            part("entity_distance"),
        ],
        first: &[
            "anti_aliasing",
            "anisotropic_filtering",
            "ambient_occlusion",
        ],
    },
    ModGroup {
        id: "skies",
        kind: GroupKind::Parts,
        parts: &[part("custom_sky"), vanilla("sky")],
        first: &["custom_sky"],
    },
    ModGroup {
        id: "vanilla_hud",
        kind: GroupKind::Parts,
        parts: &[
            part("boss_bar"),
            part("titles"),
            part("action_bar"),
            vanilla("held_item_name"),
            part("saturation"),
        ],
        // At their defaults the three look like vanilla's, and Edit HUD can move them.
        first: &["boss_bar", "titles", "action_bar"],
    },
    ModGroup {
        id: "bed_wars",
        kind: GroupKind::Parts,
        parts: &[part("bedwars_resources"), part("build_height")],
        first: &["bedwars_resources", "build_height"],
    },
    ModGroup {
        id: "chat_messages",
        kind: GroupKind::Parts,
        parts: &[part("chat_macros"), part("auto_gg")],
        first: &["chat_macros", "auto_gg"],
    },
];

/// Behaviours that are always on and have nothing to set, by id: the menu does not list them. Every
/// one is in [`crate::settings::ALWAYS_ON`] too.
pub const BUILT_IN: &[&str] = &[
    "aim_delay_fix",
    "xp_orb_fix",
    "slim_arm_fix",
    "modern_keybinds",
    "safe_chat_links",
    "discord_presence",
];

/// The group with this id.
#[must_use]
pub fn group(id: &str) -> Option<&'static ModGroup> {
    GROUPS.iter().find(|group| group.id == id)
}

/// The group that `id` is a part of.
#[must_use]
pub fn group_of(id: &str) -> Option<&'static ModGroup> {
    GROUPS
        .iter()
        .find(|group| group.parts.iter().any(|part| part.id == id))
}

/// The id the menu lists `id` under: its group's, or its own.
#[must_use]
pub fn home_id(id: &str) -> &str {
    group_of(id).map_or(id, |group| group.id)
}

/// Whether `id` is in [`BUILT_IN`].
#[must_use]
pub fn is_built_in(id: &str) -> bool {
    BUILT_IN.contains(&id)
}

/// Whether the menu lists `id` as a mod: not a part of a group and not built in.
#[must_use]
pub fn is_listed(id: &str) -> bool {
    group_of(id).is_none() && !is_built_in(id)
}

const fn group_descriptor(
    id: &'static str,
    name: &'static str,
    category: Category,
    description: &'static str,
) -> ModDescriptor {
    ModDescriptor {
        id,
        name,
        category,
        description,
        default_enabled: false,
        options: &[],
        hud_elements: &[],
    }
}

/// Shaders: one of the shader packs.
pub static SHADERS: ModDescriptor = group_descriptor(
    "shaders",
    "Shaders",
    Category::Graphics,
    "A new look for the whole world: shadows, light, water and more. Pick one of the packs; each \
     has its own settings. Shaders stay off while MSAA (Multisample) is on.",
);

/// Image Quality: anti-aliasing, anisotropic filtering, ambient occlusion, the world's own
/// resolution and how far entities are drawn.
pub static IMAGE_QUALITY: ModDescriptor = group_descriptor(
    "image_quality",
    "Image Quality",
    Category::Graphics,
    "Smoother edges, sharper block textures in the distance, and soft shading in corners. For slow \
     graphics, 3D Resolution draws the world smaller and Entity Distance leaves out what is far \
     away. Use any of them together.",
);

/// Sky: the resource pack's sky, and which parts of the vanilla one stay.
pub static SKIES: ModDescriptor = group_descriptor(
    "skies",
    "Sky",
    Category::World,
    "Your resource pack's own sky, and which parts of the vanilla sky you see. Off is the vanilla \
     sky.",
);

/// Vanilla HUD: the game's own boss bar, titles, action bar, item names and hunger bar.
pub static VANILLA_HUD: ModDescriptor = group_descriptor(
    "vanilla_hud",
    "Vanilla HUD",
    Category::Interface,
    "The game's own boss bar, titles, action bar, item name and hunger bar. Hide them, resize \
     them, or drag them in Edit HUD. Off is the vanilla HUD.",
);

/// Bed Wars: the resources you carry and the build limit.
pub static BED_WARS: ModDescriptor = group_descriptor(
    "bed_wars",
    "Bed Wars",
    Category::Hud,
    "Two readouts for Bed Wars: the resources you carry, and how far up you can still build.",
);

/// Chat Messages: chat macros and Auto GG.
pub static CHAT_MESSAGES: ModDescriptor = group_descriptor(
    "chat_messages",
    "Chat Messages",
    Category::Chat,
    "Sends chat messages for you: with a key you pick, or when a match ends.",
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog;
    use std::collections::HashSet;

    /// A group and all its parts are in the catalog, every part belongs to one group, and out of
    /// the box a part does what it does while its group is off.
    #[test]
    fn groups_and_parts_are_in_the_catalog_and_agree_with_it() {
        let mut parts = HashSet::new();
        for group in GROUPS {
            let host = catalog::find(group.id).unwrap_or_else(|| panic!("{}", group.id));
            assert!(!host.default_enabled, "{}: off is the default", group.id);
            assert!(
                host.options.is_empty() && host.hud_elements.is_empty(),
                "{}: the settings are the parts'",
                group.id
            );
            assert!(group.parts.len() >= 2, "{}", group.id);
            for part in group.parts {
                let descriptor = catalog::find(part.id).unwrap_or_else(|| panic!("{}", part.id));
                assert!(parts.insert(part.id), "{} is in two groups", part.id);
                assert!(super::group(part.id).is_none(), "{}: no nesting", part.id);
                assert_eq!(descriptor.default_enabled, part.rest, "{}", part.id);
                assert_eq!(descriptor.category, host.category, "{}", part.id);
                assert_eq!(home_id(part.id), group.id);
                assert!(!is_listed(part.id));
                let picked = group.kind == GroupKind::OneOf;
                assert_eq!(!part.label.is_empty(), picked, "{}", part.id);
                assert!(!(picked && part.rest), "{}: none is on while off", part.id);
            }
            assert!(!group.first.is_empty());
            for id in group.first {
                let first = group.parts.iter().find(|part| part.id == *id);
                assert!(first.is_some_and(|part| !part.rest), "{}: {id}", group.id);
            }
            if group.kind == GroupKind::OneOf {
                assert_eq!(group.first.len(), 1, "{}: one at a time", group.id);
            }
            assert!(is_listed(group.id));
        }
    }

    /// Nothing in [`BUILT_IN`] has a setting (there would be no place to change it), and each is
    /// always on.
    #[test]
    fn built_in_behaviours_have_nothing_to_set() {
        for id in BUILT_IN {
            let descriptor = catalog::find(id).unwrap_or_else(|| panic!("{id}"));
            assert!(descriptor.default_enabled, "{id}");
            assert!(
                descriptor.options.is_empty() && descriptor.hud_elements.is_empty(),
                "{id}"
            );
            assert!(crate::settings::is_always_on(id), "{id}");
            assert!(!is_listed(id) && group_of(id).is_none(), "{id}");
        }
    }

    /// The list the player scrolls through.
    #[test]
    fn the_menu_lists_63_mods() {
        let listed = catalog::all().iter().filter(|d| is_listed(d.id)).count();
        assert_eq!(listed, 63);
    }
}

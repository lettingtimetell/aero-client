//! Saturation: the hunger bar shows the player's saturation in yellow.
//!
//! Keep the `id` stable (it is the settings-file key); the `category` line must name the mod's
//! home in `crate::menu_layout`, which decides where the menu lists it (a test keeps the two in
//! step).
//!
//! Vanilla's `FoodStats` keeps a hidden buffer beside the food level. Sprinting, jumping,
//! attacking, taking damage, mining and swimming add exhaustion; each time it passes 4, one
//! saturation point goes, and only while saturation is 0 does the food level (the hunger bar)
//! drop a point instead. The server sends both numbers (`S06PacketUpdateHealth`) but never the
//! exhaustion, so the mod shows what the server sent and estimates nothing. The server sends
//! them when the health or the food level changes and when the saturation reaches or leaves 0
//! (`EntityPlayerMP.onUpdateEntity`), not on every saturation point: at full health with the
//! food level unchanged, the yellow can show more than is left, and it goes when the saturation
//! reaches 0.
//!
//! On, the food icons the saturation covers get a yellow outline: one saturation point per half
//! icon, from the bar's right end, where the food points fill from. A fraction left over counts
//! as a whole point, because it still absorbs a whole 4 of exhaustion, so the yellow half icons
//! are the rounds of exhaustion left before the bar drops. Vanilla never has more saturation than
//! food; a server that sends more is shown up to the food level. The outline is the icons
//! sheet's white food outline tinted yellow, drawn in place of the black one, so a resource
//! pack's own sheet is used and the drumsticks stay as they are, the Hunger effect's green ones
//! too. Everything else about the bar stays vanilla: where it sits (the hotbar's own scale
//! included), its shake at 0 saturation, and its absence in creative and spectator mode. 1.7.10
//! mode draws the same bar.
//!
//! "Show the number" writes the saturation, to one decimal, to the right of the bar.
//!
//! Off is vanilla. Renderer half: `mc_ui::screens::hud` (`Hud::saturation_overlay`,
//! `saturation_points`). Client half: `mc-client/src/app/mods/saturation.rs`.

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// The option id of "Show the number".
pub const SHOW_NUMBER: &str = "show_number";

static OPTIONS: [OptionDescriptor; 1] = [OptionDescriptor {
    id: SHOW_NUMBER,
    label: "Show the number",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(false),
    description: "Your saturation as a number, to the right of the hunger bar.",
}];

/// The catalog entry's description.
const DESCRIPTION: &str = "Shows your saturation in yellow on the hunger bar: the food you use \
                           up before the bar starts to drop. Once the yellow is gone, \
                           sprinting, jumping and fighting cost hunger.";

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "saturation",
    name: "Saturation",
    category: Category::Interface,
    description: DESCRIPTION,
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &[],
};

//! Slim Arm Fix: slim (Alex-style) arms hang from the shoulder at the classic arm's height, and
//! an item in a slim hand sits in the middle of it.
//!
//! New in 1.2.0. Keep the `id` stable (it is the settings-file key); the `category` line must
//! name the mod's home in `crate::menu_layout`, which decides where the menu lists it (a test
//! keeps the two in step).
//!
//! **ON by default**, an exception to "a mod starts off". Vanilla 1.8.9's `ModelPlayer` builds
//! the slim arms and their sleeve layers around the rotation point `y = 2.5`, half a pixel below
//! the classic arm's `2.0` (and below the armour's sleeves, which keep `ModelBiped`'s `2.0`), so
//! the top of a slim arm sits under the shoulder. Its `postRenderArm` also moves the held item a
//! whole pixel toward the body for slim arms, although the narrower arm's middle is only half a
//! pixel in. ON gives slim arms the classic `2.0` and moves the held item half a pixel, to the
//! middle of the hand; OFF is vanilla 1.8.9.
//!
//! Rendering only, nothing is sent: every view of the player model follows (other players, F5,
//! the inventory, the first-person arm, the sleeves, the 3D Skins mod's voxels and arrows stuck
//! in an arm).
//! 1.7.10 has no slim arms; the switch acts wherever this client draws them. The render side is
//! `mc_render::entity::models::biped::set_slim_arm_fix`, pushed every frame by `mc-client`'s
//! `app/mods/slim_arm_fix.rs`. A saved settings file keeps its switch; one without this entry,
//! as every earlier build wrote, takes ON (`tests/default_on_since_1_2_0.rs`).

use crate::category::Category;
use crate::descriptor::ModDescriptor;

/// The catalog entry's description.
const DESCRIPTION: &str = "On: slim (Alex-style) arms hang from the shoulder like classic \
                           arms, and a held item sits in the middle of the hand. Off: like \
                           vanilla 1.8.9, slim arms sit half a pixel too low and a held item \
                           sits off-center. Only how players look changes.";

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "slim_arm_fix",
    name: "Slim Arm Fix",
    category: Category::Players,
    description: DESCRIPTION,
    default_enabled: true,
    options: &[],
    hud_elements: &[],
};

//! The 1.7.10 local player's eye-level checks and portal rule on the client.
//!
//! * Head in water: java17's `Entity.isInsideOfMaterial` samples 0.12 above the eye `posY`
//!   (`mc_physics::v5::eye`). The HUD's bubbles and air countdown and the underwater overlay all
//!   read [`Client::eye_medium`], which asks [`eye_medium_v5`] first; the fog and the FOV take
//!   their medium 0.12 above the camera ([`Client::fog_medium_point`]), so the four still switch
//!   together.
//! * A dead player's air goes back to 300 ([`Client::reset_dead_player_air_v5`]).
//! * Standing in a portal closes every vanilla screen ([`Client::close_screen_for_portal_v5`]).
//! * Effects placed at `posY` or `posY + getEyeHeight()` use the 1.7.10 heights through
//!   `Predictor::entity_position` (the drowning bubbles, java17
//!   `entity/EntityLivingBase.java:219`) and `Predictor::eye_level_position` (the arrow-hit sound,
//!   `client/network/NetHandlerPlayClient.java:1248`; the eating crumbs,
//!   `entity/player/EntityPlayer.java:357`; the broken-item particles,
//!   `entity/EntityLivingBase.java:876`), in `mc_physics::v5::eye`.

use mc_data::Material;
use mc_math::DVec3;
use mc_physics::prediction::Predictor;
use mc_physics::v5::eye::EYE_HEIGHT;
use mc_render::sky::CameraMedium;
use mc_world::entity::MetadataValue;
use mc_world::World;

use super::{Client, Ui};

/// What a 1.7.10 player's eye is in, at java17's test point: water, else lava, else air. `None`
/// for a 1.8.9 player.
pub(super) fn eye_medium_v5(world: &World, predictor: &Predictor) -> Option<CameraMedium> {
    let v5 = predictor.v5()?;
    let state = &predictor.state;
    Some(if v5.is_inside_of_material(world, state, Material::Water) {
        CameraMedium::Water
    } else if v5.is_inside_of_material(world, state, Material::Lava) {
        CameraMedium::Lava
    } else {
        CameraMedium::Air
    })
}

impl Client {
    /// Where the fog and the FOV take their medium for the camera at `camera_pos`. java18's
    /// `ActiveRenderInfo.projectViewFromEntity` returns the camera
    /// (`client/renderer/ActiveRenderInfo.java:73-82`); java17's adds the view entity's
    /// `getEyeHeight()` (`client/renderer/ActiveRenderInfo.java:53-62`), 0.12F for the 1.7.10
    /// player, whose camera is at its eye `posY`. So a 1.7.10 session samples 0.12 above the
    /// camera, the height of its head-in-water test. Both add the camera's offset to the entity's
    /// `prevPos` lerp, which is ahead of the drawn camera between an S08 and the next tick
    /// ([`Client::view_lead`]).
    pub(super) fn fog_medium_point(&self, camera_pos: DVec3) -> DVec3 {
        let camera_pos = camera_pos + self.view_lead;
        if !self.plays_1_7_10() {
            return camera_pos;
        }
        DVec3::new(
            camera_pos.x,
            camera_pos.y + f64::from(EYE_HEIGHT),
            camera_pos.z,
        )
    }

    /// java17 `EntityLivingBase.onEntityUpdate` (`entity/EntityLivingBase.java:204-234`) tests
    /// `isEntityAlive() && isInsideOfMaterial(Material.water)` and has `setAir(300)` as its
    /// `else`, so a dead player's air goes back to 300, here and in the watched value. A 1.8.9
    /// session leaves it where it was: java18 tests `isEntityAlive()` around the whole block
    /// (`entity/EntityLivingBase.java:295-326`).
    pub(super) fn reset_dead_player_air_v5(&mut self) {
        if !self.plays_1_7_10() {
            return;
        }
        self.player_hud.air = 300;
        if let Some(session) = &mut self.session {
            session
                .state_mut()
                .local
                .metadata
                .set(1, MetadataValue::Short(300));
        }
    }

    /// java17 `EntityPlayerSP.onLivingUpdate` (`client/entity/EntityPlayerSP.java:120-125`):
    /// standing in a portal, `if (mc.currentScreen != null) mc.displayGuiScreen(null)`, whatever
    /// the screen; java18 closes only one whose `doesGuiPauseGame()` is false
    /// ([`Client::close_non_pausing_screen_for_portal`]).
    ///
    /// `displayGuiScreen(null)` (`client/Minecraft.java:750-788`) sends nothing itself. A
    /// container closes locally without a C0D, as in 1.8.9 (only
    /// `EntityClientPlayerMP.closeScreen` sends one,
    /// `client/entity/EntityClientPlayerMP.java:202-206`); the sign editor's `onGuiClosed` sends
    /// its C12 (`client/gui/inventory/GuiEditSign.java:37-48`),
    /// inside the player's tick and so before the tick's movement packet; a dead player gets a
    /// new death screen. A server pack's progress screen (`GuiScreenWorking`) closes too while
    /// its download goes on, and an options screen's chain of parents goes with it.
    ///
    /// Left alone: the terrain screen, which the first S08 dismisses (as in 1.8.9), and the
    /// client's own screens (the mod menu, the replay browser, the accounts screen and the pause
    /// menu's server list), which keep 1.8.9's rule. Not called while a replay plays back: the
    /// screens then are the viewer's, not the recorded player's.
    pub(super) fn close_screen_for_portal_v5(&mut self) {
        match &self.ui {
            Ui::Container(_) | Ui::Creative(_) => self.close_container_without_packet(),
            Ui::Loading if self.server_pack_progress.is_some() => {
                self.drop_server_resource_pack_progress();
                self.show_screen(None);
            }
            Ui::Options(_)
            | Ui::OptionList(..)
            | Ui::Controls(_)
            | Ui::SoundOptions(_)
            | Ui::Language(_)
            | Ui::ResourcePacks(_) => {
                self.options_parents.clear();
                self.show_screen(None);
            }
            Ui::Pause(_)
            | Ui::Demo(_)
            | Ui::Chat(_)
            | Ui::Sleep(_)
            | Ui::EditSign(_)
            | Ui::CommandBlock(_)
            | Ui::Book(_)
            | Ui::GameOver(_)
            | Ui::Achievements(_)
            | Ui::Stats(_)
            | Ui::ConfirmOpenLink(..)
            | Ui::ConfirmServerResourcePack(..) => self.show_screen(None),
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "eye_v5_tests.rs"]
mod tests;

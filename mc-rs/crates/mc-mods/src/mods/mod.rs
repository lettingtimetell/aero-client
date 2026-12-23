//! One file per mod. Each holds that mod's `DESCRIPTOR`; the lane that implements the mod
//! owns the file. [`crate::catalog::all`] lists them in menu order.

// The Aero title screen.
pub mod aero_title;
// Clicks and the block outline aim where the crosshair points.
pub mod aim_delay_fix;
pub mod armor_status;
pub mod auto_gg;
// Bed Wars: the resources you carry, and the build limit.
pub mod bedwars_resources;
pub mod block_overlay;
pub mod borderless_fullscreen;
pub mod boss_bar;
pub mod build_height;
pub mod centered_inventory;
pub mod chat;
pub mod color_grading;
pub mod connected_textures;
pub mod coordinates;
pub mod cps;
pub mod crosshair;
pub mod custom_sky;
pub mod discord_presence;
pub mod dynamic_fov;
pub mod fire_height;
pub mod fog;
pub mod fps;
pub mod fullbright;
// 2026-11-28: vanilla's item name above the hotbar, as a switch.
pub mod held_item_name;
pub mod independent_gui;
pub mod item_info;
// How held items are drawn.
pub mod item_renderer;
pub mod keystrokes;
pub mod motion_blur;
pub mod no_hurt_cam;
pub mod old_animations;
pub mod particles;
pub mod ping;
// The healing potions you carry.
pub mod pot_counter;
pub mod potion_status;
pub mod raw_input;
pub mod reach_display;
// The hunger bar's saturation, in yellow.
pub mod saturation;
pub mod scoreboard;
pub mod spotify;
pub mod tall_grass;
pub mod time_changer;
// A key that hides or shows the chat.
pub mod toggle_chat;
pub mod toggle_sprint;
// The 60 TPS PvP mode's switch.
pub mod tps60_pvp;
// 2026-11-28: how strongly the view bobs.
pub mod view_bobbing;
pub mod vignette;
pub mod waypoints;
pub mod zoom;
// One file per mods.
pub mod action_bar;
// Voice chat on servers that have it.
pub mod aero_voice;
pub mod ambient_occlusion;
pub mod anisotropic_filtering;
pub mod anti_aliasing;
pub mod cape_physics;
pub mod chat_macros;
pub mod hitboxes;
pub mod hitfix;
pub mod markers;
pub mod menu_blur;
pub mod modern_keybinds;
pub mod nametags;
pub mod scrollable_tooltips;
pub mod skins_3d;
pub mod sky;
pub mod stuck_arrows;
pub mod super_secret_settings;
pub mod tab_list;
pub mod titles;
pub mod volumetric_clouds;
// One file per mod.
pub mod replay;
pub mod shaders_classic;
pub mod shaders_dreamy;
pub mod shaders_underwater;
// The Ray Traced shader pack.
pub mod shaders_raytraced;
// The pause menu's Disconnect asks first.
pub mod smart_disconnect;
// A low frame cap while the game window is in the background.
pub mod background_fps;
// The weather you see, whatever the server's.
pub mod weather_changer;
// New in 1.2.0: four small fixes, each with its own switch, on by default.
pub mod quick_respawn;
pub mod safe_chat_links;
pub mod slim_arm_fix;
pub mod xp_orb_fix;

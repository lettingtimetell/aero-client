//! Pot Counter in the catalog, the menu and the settings file: listed under HUD › Gear, found by
//! the words fighters use, its settings saved and loaded, its look the shared HUD style's, and
//! its box color dimmed while the box is off.

use mc_mods::menu_rules::{option_state_by_id, OptionState};
use mc_mods::menu_search::{Hit, SearchIndex};
use mc_mods::mods::pot_counter::{COUNT, COUNT_ALL, COUNT_SPLASH, HIDE_EMPTY, ID};
use mc_mods::{catalog, hud_style, menu_layout, Category, HudAnchor, ModSettings};

#[test]
fn the_menu_lists_it_under_hud_gear() {
    let descriptor = catalog::find(ID).expect("in the catalog");
    assert_eq!(descriptor.name, "Pot Counter");
    assert_eq!(descriptor.category, Category::Hud);
    assert!(
        !descriptor.default_enabled,
        "off until the player turns it on"
    );
    let hud = menu_layout::category("hud").expect("HUD");
    assert_eq!(menu_layout::home_category(ID).map(|c| c.id), Some("hud"));
    let gear = hud
        .sections
        .iter()
        .find(|section| section.title == "Gear")
        .expect("a Gear section");
    assert!(gear.mods.contains(&ID));
    let meta = menu_layout::meta(ID).expect("a summary");
    assert_eq!(meta.summary, "How many healing potions you carry");
    let element = &descriptor.hud_elements[0];
    assert_eq!(element.name, "Pot Counter");
    assert_eq!(element.default_placement.anchor, HudAnchor::BottomLeft);
}

#[test]
fn search_finds_it_by_the_words_fighters_use() {
    let index = SearchIndex::new(catalog::all());
    let best = |query: &str| match index.search(query, &[]).best() {
        Some(Hit::Mod(hit)) => Some(catalog::all()[hit.mod_index].id),
        Some(Hit::Setting(hit)) => Some(catalog::all()[hit.mod_index].id),
        None => None,
    };
    for query in [
        "pot counter",
        "pots",
        "potpvp",
        "pot pvp",
        "healing potions",
        "instant health",
        "nodebuff",
    ] {
        assert_eq!(best(query), Some(ID), "{query}");
    }
    // The effects list keeps the plain word.
    assert_eq!(best("potion"), Some("potion_status"));
    let potion = index.search("potion", &[]);
    let pot_counter = catalog::index_of(ID).expect("indexed");
    assert!(potion.shows_mod(pot_counter), "listed for potion too");
}

#[test]
fn its_settings_survive_a_save_and_load() {
    let mut settings = ModSettings::new();
    assert_eq!(settings.choice(ID, COUNT), COUNT_SPLASH);
    assert!(!settings.bool(ID, HIDE_EMPTY));
    assert_eq!(settings.choice_label(ID, COUNT), "Splash only");
    settings.set_enabled(ID, true);
    assert!(settings.set_choice(ID, COUNT, COUNT_ALL));
    assert!(settings.set_bool(ID, HIDE_EMPTY, true));
    let (loaded, report) = ModSettings::from_json_str(&settings.to_json_string());
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert!(loaded.enabled(ID));
    assert_eq!(loaded.choice(ID, COUNT), COUNT_ALL);
    assert_eq!(loaded.choice_label(ID, COUNT), "Splash and drinkable");
    assert!(loaded.bool(ID, HIDE_EMPTY));
}

#[test]
fn it_takes_the_hud_style_and_its_box_color_needs_the_box() {
    assert!(hud_style::is_readout(ID));
    let descriptor = catalog::find(ID).expect("in the catalog");
    assert!(hud_style::uses_hud_style_by_default(descriptor));
    let mut settings = ModSettings::new();
    let index = settings.index_of(ID).expect("indexed");
    assert!(settings.uses_hud_style_at(index));
    assert_eq!(
        option_state_by_id(&settings, ID, "background_color"),
        OptionState::Shown
    );
    assert!(settings.set_uses_hud_style_at(index, false));
    assert!(settings.set_bool(ID, "background", false));
    assert!(matches!(
        option_state_by_id(&settings, ID, "background_color"),
        OptionState::Dimmed(_)
    ));
}

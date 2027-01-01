//! A mod's home category, as a tag on its descriptor. The menu lays the mods out from
//! [`crate::menu_layout::CATEGORIES`]; a test keeps the two in step.

/// The category a mod belongs to ([`Category::menu_id`]), in the menu's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    /// Readouts drawn over the game.
    Hud,
    /// Hits, timing and what helps in a fight.
    Pvp,
    /// Keys, mouse, camera and the game window.
    Controls,
    /// How players, items and effects look, and what blocks the view.
    Visuals,
    /// Light, weather, sky, blocks, and marks on places.
    World,
    /// Shader packs, image quality and effects on the whole picture.
    Graphics,
    /// Chat & Replay: chat, voice chat and recordings.
    Chat,
    /// The game's own HUD, inventories and menus.
    Interface,
}

impl Category {
    /// Every category, in the menu's order.
    pub const ALL: [Category; 8] = [
        Category::Hud,
        Category::Pvp,
        Category::Controls,
        Category::Visuals,
        Category::World,
        Category::Graphics,
        Category::Chat,
        Category::Interface,
    ];

    /// Position in [`Category::ALL`].
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Stable lower-case id: the id of the menu category that is this category's
    /// ([`crate::menu_layout::category`]).
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Category::Hud => "hud",
            Category::Pvp => "pvp",
            Category::Controls => "controls",
            Category::Visuals => "visuals",
            Category::World => "world",
            Category::Graphics => "graphics",
            Category::Chat => "chat",
            Category::Interface => "interface",
        }
    }

    /// The same as [`Category::id`].
    #[must_use]
    pub const fn menu_id(self) -> &'static str {
        self.id()
    }

    /// The category's name in the menu (the same as its [`crate::menu_layout::MenuCategory`]).
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Category::Hud => "HUD",
            Category::Pvp => "PvP",
            Category::Controls => "Controls",
            Category::Visuals => "Visuals",
            Category::World => "World",
            Category::Graphics => "Graphics",
            Category::Chat => "Chat & Replay",
            Category::Interface => "Interface",
        }
    }

    /// The menu category's one-line description, the rule for placing future mods there.
    #[must_use]
    pub fn subtitle(self) -> &'static str {
        crate::menu_layout::category(self.menu_id()).map_or("", |category| category.description)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_category_names_its_menu_category() {
        for category in Category::ALL {
            let menu = crate::menu_layout::category(category.menu_id())
                .unwrap_or_else(|| panic!("{category:?} has no menu category"));
            assert_eq!(category.title(), menu.title);
            assert_eq!(category.subtitle(), menu.description);
            assert_eq!(Category::ALL[category.index()], category);
        }
    }
}

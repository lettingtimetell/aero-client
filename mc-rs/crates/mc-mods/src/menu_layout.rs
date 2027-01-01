//! Where the mod menu lists every mod, with its one-line summary and search keywords.
//!
//! [`MOD_META`] holds each mod's menu wording, and a completeness test checks that every catalog
//! mod is placed, so the menu can never drift back into a catch-all "More" section.
//!
//! Nothing here is persisted: mod ids and `mc-rs-mods.json` are unchanged by the layout.

/// A category in window 1.
#[derive(Debug)]
pub struct MenuCategory {
    /// Stable id, used by the menu's state (never written to disk).
    pub id: &'static str,
    /// The name in window 1.
    pub title: &'static str,
    /// One line at the top of window 2. It is also the rule for placing future mods.
    pub description: &'static str,
    /// The sections of window 2, in order.
    pub sections: &'static [MenuSection],
}

/// A titled run of mods in window 2.
#[derive(Debug)]
pub struct MenuSection {
    /// The section title, drawn in capitals.
    pub title: &'static str,
    /// Mod ids, in order. A mod in an [`ALSO_HERE`] section has its home in another category. A mod
    /// made of parts is listed once, by its own id ([`crate::groups`]).
    pub mods: &'static [&'static str],
}

/// The menu's own text for one mod.
#[derive(Debug)]
pub struct ModMeta {
    /// The catalog id.
    pub id: &'static str,
    /// The line under the name in window 2: what the mod does, in at most 40 characters.
    pub summary: &'static str,
    /// Words people type for this mod, lower case. Search ignores spaces and accepts both
    /// spellings (color/colour), so keywords need not repeat either.
    pub keywords: &'static [&'static str],
}

/// The title of a section with mods whose home is another category.
pub const ALSO_HERE: &str = "Also here";

/// The categories, in the wheel's order: clockwise from the top.
pub static CATEGORIES: &[MenuCategory] = &[
    MenuCategory {
        id: "hud",
        title: "HUD",
        description: "Readouts over the game while you play. Move them with Edit HUD.",
        sections: &[
            MenuSection {
                title: "Counters",
                mods: &["fps", "cps", "ping", "coordinates"],
            },
            MenuSection {
                title: "Gear",
                mods: &["armor_status", "potion_status", "item_info", "pot_counter"],
            },
            MenuSection {
                title: "Overlays",
                mods: &["keystrokes", "spotify", "bed_wars"],
            },
        ],
    },
    MenuCategory {
        id: "pvp",
        title: "PvP",
        description: "Hits, timing and what helps you in a fight.",
        sections: &[
            MenuSection {
                title: "Feel",
                mods: &["old_animations", "tps60_pvp", "hitfix"],
            },
            MenuSection {
                title: "Fights",
                mods: &["hitboxes", "reach_display"],
            },
            MenuSection {
                title: ALSO_HERE,
                mods: &["crosshair"],
            },
        ],
    },
    MenuCategory {
        id: "controls",
        title: "Controls",
        description: "Keys, mouse, camera and the game window.",
        sections: &[
            MenuSection {
                title: "Movement & camera",
                mods: &[
                    "toggle_sprint",
                    "zoom",
                    "dynamic_fov",
                    "view_bobbing",
                    "no_hurt_cam",
                ],
            },
            MenuSection {
                title: "Mouse & window",
                mods: &["raw_input", "borderless_fullscreen", "background_fps"],
            },
        ],
    },
    MenuCategory {
        id: "visuals",
        title: "Visuals",
        description: "How players, items and effects look, and what blocks your view.",
        sections: &[
            MenuSection {
                title: "Players",
                mods: &["nametags", "skins_3d", "cape_physics"],
            },
            MenuSection {
                title: "Items & blocks",
                mods: &["item_renderer", "block_overlay"],
            },
            MenuSection {
                title: "Clear view",
                mods: &["particles", "fire_height", "stuck_arrows", "vignette"],
            },
        ],
    },
    MenuCategory {
        id: "world",
        title: "World",
        description: "Light, weather, sky, blocks, and marks on places.",
        sections: &[
            MenuSection {
                title: "Light, time & weather",
                mods: &["fullbright", "time_changer", "weather_changer"],
            },
            MenuSection {
                title: "Sky & fog",
                mods: &["skies", "volumetric_clouds", "fog"],
            },
            MenuSection {
                title: "Blocks",
                mods: &["connected_textures", "tall_grass"],
            },
            MenuSection {
                title: "Places",
                mods: &["waypoints", "markers"],
            },
        ],
    },
    MenuCategory {
        id: "graphics",
        title: "Graphics",
        description: "Shader packs, image quality, and effects on the whole picture.",
        sections: &[
            MenuSection {
                title: "Shaders & quality",
                mods: &["shaders", "image_quality"],
            },
            MenuSection {
                title: "Effects",
                mods: &["motion_blur", "color_grading", "super_secret_settings"],
            },
        ],
    },
    MenuCategory {
        id: "chat",
        title: "Chat & Replay",
        description: "Chat, voice chat and your recordings.",
        sections: &[
            MenuSection {
                title: "Chat",
                mods: &["chat", "chat_messages"],
            },
            MenuSection {
                title: "Voice & recording",
                mods: &["aero_voice", "replay"],
            },
        ],
    },
    MenuCategory {
        id: "interface",
        title: "Interface",
        description: "The game's own HUD, inventories and menus.",
        sections: &[
            MenuSection {
                title: "Game HUD",
                mods: &["crosshair", "scoreboard", "tab_list", "vanilla_hud"],
            },
            MenuSection {
                title: "Inventory & menus",
                mods: &[
                    "centered_inventory",
                    "independent_gui",
                    "scrollable_tooltips",
                    "menu_blur",
                    "smart_disconnect",
                    "quick_respawn",
                    "aero_title",
                ],
            },
        ],
    },
];

/// Summaries and keywords, one entry per catalog mod, in window order.
///
/// A summary says what the mod does in plain words (at most [`SUMMARY_MAX`] characters). The
/// keywords are the words people type that are not already in the name or summary: other names
/// people use for the feature ("rtx", "blockhit", "f3+b"), the thing it changes ("gamma",
/// "coords"), what they want to be rid of ("no rain"), common misnamings and misspellings. They
/// never name another program or mod. A test checks that every catalog mod has exactly one entry.
/// A part of a group ([`crate::groups`]) has its own, and its words find the group.
pub static MOD_META: &[ModMeta] = &[
    meta_row(
        "fps",
        "Frames per second",
        &[
            "framerate",
            "frame rate",
            "frame time",
            "ms",
            "counter",
            "performance",
            "frames",
            "frame counter",
            "fps counter",
            "fps display",
            "frametime",
            "refresh rate",
        ],
    ),
    meta_row(
        "cps",
        "Clicks per second",
        &[
            "clicks",
            "click counter",
            "clicking",
            "jitter",
            "butterfly",
            "counter",
            "click speed",
            "cps counter",
            "cps display",
            "double click",
            "drag click",
        ],
    ),
    meta_row(
        "ping",
        "Your latency to the server",
        &[
            "latency",
            "lag",
            "ms",
            "connection",
            "counter",
            "delay",
            "network",
            "internet",
            "response time",
            "ping display",
            "ping counter",
        ],
    ),
    meta_row(
        "reach_display",
        "How far away your last hit landed",
        &[
            "reach",
            "distance",
            "range",
            "hit distance",
            "counter",
            "reach counter",
            "combat range",
            "blocks away",
            "hit range",
        ],
    ),
    meta_row(
        "coordinates",
        "Your position and the way you face",
        &[
            "coords",
            "xyz",
            "position",
            "location",
            "f3",
            "direction",
            "facing",
            "compass",
            "coordinate",
            "xyz hud",
            "where am i",
            "north",
            "south",
            "east",
            "west",
        ],
    ),
    meta_row(
        "armor_status",
        "Armor and held item durability",
        &[
            "armor hud",
            "durability",
            "gear",
            "helmet",
            "chestplate",
            "leggings",
            "boots",
            "arrow count",
            "armor display",
            "equipment",
            "armor durability",
            "breaking",
            "item durability",
            "held item",
        ],
    ),
    meta_row(
        "potion_status",
        "Your potion effects and the time left",
        &[
            "potion",
            "potions",
            "effects",
            "potion effects",
            "buffs",
            "status",
            "timer",
            "potion hud",
            "potion timer",
            "effect hud",
            "effect timer",
            "speed timer",
            "strength timer",
            "absorption",
            "regeneration",
        ],
    ),
    meta_row(
        "item_info",
        "Your held item's enchantments and damage",
        &[
            "enchant",
            "enchants",
            "enchantments",
            "damage",
            "item info",
            "sharpness",
            "protection",
            "item stats",
            "hand item",
            "enchantment display",
            "held item info",
        ],
    ),
    meta_row(
        "pot_counter",
        "How many healing potions you carry",
        &[
            "pots",
            "potion counter",
            "pot count",
            "instant health",
            "splash",
            "health pots",
            "heals",
            "potpvp",
            "pot pvp",
            "nodebuff",
            "refill",
            "healing",
            "healing potions",
            "health potions",
            "instant health potions",
            "pots left",
            "soup",
        ],
    ),
    meta_row(
        "keystrokes",
        "WASD and mouse clicks as you press them",
        &[
            "keys",
            "wasd",
            "key display",
            "cps",
            "keystroke",
            "inputs",
            "key strokes",
            "input display",
            "keyboard",
            "mouse buttons",
            "key overlay",
            "keypresses",
            "key presses",
        ],
    ),
    meta_row(
        "spotify",
        "Now playing, with cover and controls",
        &[
            "spotify",
            "music",
            "song",
            "now playing",
            "media",
            "player",
            "play",
            "pause",
            "skip",
            "track",
            "album",
            "artist",
            "song name",
            "album cover",
            "music player",
            "tunes",
            "mp3",
            "lyrics",
            "now playing hud",
            "next song",
        ],
    ),
    meta_row(
        "bed_wars",
        "Resources you carry and the build limit",
        &["bedwars", "bw", "bed wars hud"],
    ),
    meta_row(
        "bedwars_resources",
        "Your iron, gold, diamonds and emeralds",
        &[
            "bedwars",
            "resource counter",
            "item counter",
            "ingots",
            "currency",
            "money",
            "hypixel",
            "bw",
            "bed wars",
            "resources",
            "iron",
            "gold",
            "diamonds",
            "emeralds",
            "generator",
            "shop",
        ],
    ),
    meta_row(
        "build_height",
        "Blocks left to the Bed Wars build limit",
        &[
            "bedwars",
            "build height",
            "height limit",
            "max height",
            "build cap",
            "pillar",
            "tower",
            "darken",
            "top layer",
            "hypixel",
            "bw",
            "bed wars",
            "height cap",
            "world height",
            "build limit",
            "y level",
            "how high",
            "max build height",
        ],
    ),
    meta_row(
        "crosshair",
        "Shape, size and color of the crosshair",
        &[
            "reticle",
            "cursor",
            "aim",
            "dot",
            "custom crosshair",
            "cross hair",
            "reticule",
            "aim dot",
            "pointer",
            "sight",
            "center dot",
            "change crosshair",
        ],
    ),
    meta_row(
        "scoreboard",
        "Restyle, hide or move the sidebar",
        &[
            "sidebar",
            "scores",
            "board",
            "score",
            "side bar",
            "score board",
            "objective",
            "leaderboard",
            "right side",
        ],
    ),
    meta_row(
        "vanilla_hud",
        "Boss bar, titles, item names, hunger",
        &[
            "hide hud",
            "default hud",
            "minecraft hud",
            "game hud",
            "move hud",
        ],
    ),
    meta_row(
        "boss_bar",
        "Hide or move the boss bar",
        &[
            "bossbar",
            "boss health",
            "wither",
            "ender dragon",
            "adverts",
            "ads",
            "boss",
            "dragon",
            "dragon bar",
            "bar at the top",
            "withers",
            "boss bars",
        ],
    ),
    meta_row(
        "titles",
        "Resize, hide or move the big titles",
        &[
            "title",
            "subtitle",
            "subtitles",
            "big text",
            "announcements",
            "title text",
            "screen text",
            "big letters",
            "title size",
            "hide titles",
        ],
    ),
    meta_row(
        "action_bar",
        "Hide or move the text above the hotbar",
        &[
            "actionbar",
            "overlay message",
            "hotbar text",
            "now playing",
            "action text",
            "bar text",
            "text above hotbar",
            "hide action bar",
        ],
    ),
    meta_row(
        "held_item_name",
        "The item's name above the hotbar",
        &[
            "tooltip",
            "held item tooltip",
            "item tooltip",
            "selected item",
            "switch item",
            "hotbar name",
            "item name",
            "item names",
            "tool name",
            "hotbar text",
        ],
    ),
    meta_row(
        "saturation",
        "Saturation in yellow on the hunger bar",
        &[
            "food",
            "food bar",
            "food level",
            "drumstick",
            "drumsticks",
            "exhaustion",
            "starving",
            "hunger overlay",
            "hunger bar",
            "hidden hunger",
            "hunger",
            "food saturation",
            "shanks",
        ],
    ),
    meta_row(
        "old_animations",
        "1.7 block-hit, item poses and red armor",
        &[
            "1.7",
            "old animations",
            "blockhit",
            "block hit",
            "animations",
            "sword block",
            "red armor",
            "1.7 animations",
            "blockhitting",
            "block hitting",
            "block-hitting",
            "sword blocking",
            "legacy animations",
            "1.7.10 animations",
            "swing",
            "rod position",
            "item position",
            "bow position",
            "drinking animation",
            "armor turns red",
            "smooth sneak",
            "punching",
        ],
    ),
    meta_row(
        "no_hurt_cam",
        "No camera shake when you take damage",
        &[
            "hurtcam",
            "hurt camera",
            "damage shake",
            "screen shake",
            "camera shake",
            "tilt",
            "hurt cam",
            "hurt shake",
            "hurt animation",
            "damage tilt",
            "damage animation",
            "hit shake",
            "less shake",
            "remove hurt cam",
            "red screen",
        ],
    ),
    meta_row(
        "tps60_pvp",
        "PvP at 60 ticks a second where offered",
        &[
            "60 tps",
            "tps",
            "tick rate",
            "ticks per second",
            "60 hz",
            "sub-tick",
            "hit registration",
            "latency",
            "60tps",
            "60 tick",
            "60tick",
            "tickrate",
            "tick",
            "smooth pvp",
            "fast ticks",
            "60 fps pvp",
            "20 tps",
        ],
    ),
    meta_row(
        "hitfix",
        "1.7.10 packets applied every frame",
        &[
            "hit fix",
            "hit delay",
            "hit registration",
            "1.7.10",
            "1.7",
            "packets",
            "latency",
            "hitreg",
            "hit reg",
            "ghost hits",
            "hits don't register",
            "no hit delay",
            "hit registration fix",
            "1.7 hits",
        ],
    ),
    meta_row(
        "hitboxes",
        "Outlines around players, mobs and items",
        &[
            "hitbox",
            "f3+b",
            "bounding box",
            "boxes",
            "hit box",
            "hit boxes",
            "f3b",
            "entity boxes",
            "entity outline",
            "mob outline",
            "player outline",
            "eye line",
            "show hitboxes",
        ],
    ),
    meta_row(
        "particles",
        "Every particle type: off, fewer or more",
        &[
            "crits",
            "crit",
            "crit particles",
            "sharpness",
            "particle multiplier",
            "potion",
            "splash",
            "lava",
            "explosion",
            "block breaking",
            "particle settings",
            "all particles",
            "bubbles",
            "drips",
            "smoke",
            "torch",
            "portal",
            "ender pearl",
            "redstone",
            "fireworks",
            "dust",
            "footsteps",
            "poof",
            "hearts",
            "notes",
            "villager",
            "bone meal",
            "enchanting",
            "witch",
            "elder guardian",
            "snow",
            "slime",
            "food",
            "item break",
            "void",
            "spores",
            "mycelium",
            "particle",
            "particle effects",
            "effects",
            "damage particles",
            "enchant particles",
            "crit multiplier",
            "more crits",
            "particles mod",
            "blood",
            "hit effects",
            "no particles",
            "sweat",
        ],
    ),
    meta_row(
        "fire_height",
        "Lower or fade the fire on your screen",
        &[
            "low fire",
            "burning",
            "fire overlay",
            "flames",
            "fire",
            "lowered fire",
            "burn",
            "on fire",
            "short fire",
            "small fire",
            "fire size",
            "fire opacity",
        ],
    ),
    meta_row(
        "stuck_arrows",
        "Arrows stuck in players",
        &[
            "arrows",
            "arrow",
            "stuck",
            "invisible",
            "arrows in body",
            "arrows in players",
            "remove arrows",
            "arrow layer",
            "arrows sticking out",
        ],
    ),
    meta_row(
        "xp_orb_fix",
        "XP orbs fly to your body, not your eyes",
        &[
            "experience",
            "exp",
            "xp orbs",
            "experience orbs",
            "orb height",
            "eye height",
            "face",
            "kills",
            "xp",
            "experience orb",
            "orbs in face",
        ],
    ),
    meta_row(
        "item_renderer",
        "How items are drawn",
        &[
            "custom item textures",
            "potion",
            "potions",
            "glint",
            "shiny",
            "shiny pots",
            "enchant glint",
            "1.7",
            "items",
            "item render",
            "item textures",
            "custom items",
            "cit",
            "potion glint",
            "enchantment glint",
            "shiny potions",
            "item glow",
            "held item look",
        ],
    ),
    meta_row(
        "fullbright",
        "See in the dark",
        &[
            "gamma",
            "brightness",
            "night vision",
            "bright",
            "light",
            "dark",
            "full bright",
            "lighting",
            "cave vision",
            "no dark",
            "always bright",
            "max brightness",
            "see at night",
            "darkness",
            "lightmap",
            "bright caves",
            "full brightness",
        ],
    ),
    meta_row(
        "time_changer",
        "Pick the time of day you see",
        &[
            "time",
            "day",
            "night",
            "noon",
            "midnight",
            "sunset",
            "clock",
            "daytime",
            "morning",
            "evening",
            "always day",
            "always night",
            "freeze time",
            "lock time",
            "time lock",
            "sunrise",
            "dawn",
            "dusk",
            "day time",
            "night time",
            "set time",
            "time set",
            "perma day",
        ],
    ),
    meta_row(
        "weather_changer",
        "Pick the weather you see",
        &[
            "weather",
            "rain",
            "raining",
            "snow",
            "snowing",
            "clear",
            "storm",
            "thunder",
            "thunderstorm",
            "lightning",
            "sunny",
            "no rain",
            "stop rain",
            "disable rain",
            "remove rain",
            "blizzard",
            "climate",
            "no weather",
            "clear weather",
            "clear sky",
            "lightning storm",
        ],
    ),
    meta_row(
        "skies",
        "Your pack's sky, sun, moon and stars",
        &["skybox", "vanilla sky"],
    ),
    meta_row(
        "sky",
        "The vanilla sky, sun, moon and stars",
        &[
            "sun",
            "moon",
            "stars",
            "sunrise",
            "sunset",
            "horizon",
            "blue sky",
            "sun and moon",
            "night sky",
            "hide sun",
            "hide moon",
        ],
    ),
    meta_row(
        "custom_sky",
        "Your resource pack's custom sky",
        &[
            "skybox",
            "sky pack",
            "resource pack",
            "texture pack",
            "custom sky",
            "sky box",
            "better sky",
            "sky overlay",
            "galaxy",
            "space sky",
            "sky texture",
            "anime sky",
            "overlay pack",
            "skies",
        ],
    ),
    meta_row(
        "volumetric_clouds",
        "3D clouds with real light and shadow",
        &[
            "clouds",
            "cloud",
            "3d clouds",
            "volumetric",
            "realistic clouds",
            "weather",
            "fluffy clouds",
            "puffy clouds",
            "cloudy",
            "better clouds",
            "shader clouds",
            "fancy clouds",
        ],
    ),
    meta_row(
        "fog",
        "Distance fog at the edge of your view",
        &[
            "render distance",
            "haze",
            "water fog",
            "lava fog",
            "mist",
            "no fog",
            "remove fog",
            "disable fog",
            "clear water",
            "clear lava",
            "see through water",
            "see further",
            "view distance",
            "draw distance",
            "foggy",
            "nether fog",
            "blindness",
        ],
    ),
    meta_row(
        "block_overlay",
        "Outline of the block you look at",
        &[
            "block outline",
            "selection box",
            "outline",
            "highlight",
            "block highlight",
            "selection",
            "block border",
            "block selection",
            "outline color",
            "wireframe",
            "black lines",
            "block outline color",
            "hovered block",
            "target block",
        ],
    ),
    meta_row(
        "connected_textures",
        "Seamless glass from your resource pack",
        &[
            "ctm",
            "connected glass",
            "glass",
            "seamless",
            "framed glass",
            "clear glass",
            "connected blocks",
            "borderless glass",
            "glass panes",
            "better glass",
            "bookshelf",
            "bookshelves",
            "sandstone",
            "glass borders",
        ],
    ),
    meta_row(
        "tall_grass",
        "Show or hide grass and ferns",
        &[
            "grass",
            "ferns",
            "plants",
            "foliage",
            "hide grass",
            "bushes",
            "long grass",
            "remove grass",
            "weeds",
            "no grass",
            "disable grass",
            "fern",
            "dead bush",
            "shrubs",
            "flowers",
        ],
    ),
    meta_row(
        "shaders",
        "Classic, Dreamy, Underwater, Ray Traced",
        &[
            "shader",
            "shader pack",
            "shaderpack",
            "shader packs",
            "graphics",
            "realistic graphics",
            "better graphics",
            "beautiful",
        ],
    ),
    meta_row(
        "shaders_classic",
        "Sun shadows, warm light and shiny water",
        &[
            "shader",
            "shaders",
            "shaderpack",
            "shader pack",
            "shadows",
            "bloom",
            "god rays",
            "light rays",
            "reflections",
            "waving plants",
            "realistic",
            "god ray",
            "sunlight",
            "water shader",
            "shiny water",
            "sun shadows",
            "dynamic shadows",
            "wavy leaves",
            "waving leaves",
            "waving grass",
            "classic",
            "water reflections",
        ],
    ),
    meta_row(
        "shaders_dreamy",
        "Moody colors, soft glow and ground fog",
        &[
            "shader",
            "shaders",
            "shaderpack",
            "shader pack",
            "dreamy",
            "moody",
            "atmospheric",
            "ground fog",
            "mist",
            "lut",
            "color grading",
            "glow",
            "haze",
            "vaporwave",
            "pastel",
            "aesthetic",
            "cinematic",
            "foggy",
            "cozy",
            "soft",
            "fairy",
            "purple",
            "pink",
            "dream",
            "lofi",
            "vibes",
            "aesthetics",
        ],
    ),
    meta_row(
        "shaders_underwater",
        "The world as if under the sea",
        &[
            "shader",
            "shaders",
            "shaderpack",
            "shader pack",
            "underwater",
            "ocean",
            "sea",
            "caustics",
            "water",
            "aquatic",
            "marine",
            "under water",
            "fish",
            "aquarium",
            "blue",
            "waves",
            "deep sea",
            "atlantis",
        ],
    ),
    meta_row(
        "shaders_raytraced",
        "Neon nights, colored lights, wet streets",
        &[
            "shader",
            "shaders",
            "shaderpack",
            "shader pack",
            "ray tracing",
            "raytracing",
            "rt",
            "neon",
            "night",
            "colored lights",
            "puddles",
            "wet",
            "reflections",
            "path tracing",
            "pathtracing",
            "global illumination",
            "gi",
            "bounce light",
            "labpbr",
            "pbr",
            "normal maps",
            "preset",
            "rtx",
            "rtx on",
            "raytraced",
            "ray traced",
            "ray trace",
            "raytrace",
            "path traced",
            "rt shaders",
            "rays",
            "realistic",
            "realistic lighting",
            "realistic shadows",
            "realistic reflections",
            "light bounce",
            "emissive",
            "nvidia",
            "gpu shaders",
            "mirror",
            "mirrors",
            "specular",
        ],
    ),
    meta_row(
        "image_quality",
        "Smooth edges, sharp textures, shading",
        &[
            "graphics quality",
            "picture quality",
            "image",
            "quality",
            "sharper picture",
            "cleaner picture",
        ],
    ),
    meta_row(
        "anti_aliasing",
        "Smooths jagged edges",
        &[
            "aa",
            "taa",
            "fxaa",
            "antialiasing",
            "jaggies",
            "jagged",
            "smoothing",
            "msaa",
            "smooth edges",
            "smaa",
            "ssaa",
            "supersampling",
            "super sampling",
            "anti alias",
            "aliasing",
            "antialising",
            "anti-alising",
            "edges",
            "pixel edges",
            "pixelated",
            "stair steps",
            "staircase",
            "shimmer",
            "shimmering",
            "flickering edges",
            "temporal",
            "smooth lines",
            "crisp",
        ],
    ),
    meta_row(
        "anisotropic_filtering",
        "Sharper textures at shallow angles",
        &[
            "af",
            "aniso",
            "anisotropy",
            "texture filtering",
            "blurry textures",
            "mipmap",
            "16x",
            "8x",
            "filtering",
            "anistropic",
            "anisotropic",
            "blurry floor",
            "blurry ground",
            "blurry distance",
            "texture quality",
            "sharp textures",
            "distant textures",
            "far textures",
            "hd textures",
        ],
    ),
    meta_row(
        "render_scale",
        "Draws the world smaller, for slow PCs",
        &[
            "render scale",
            "resolution",
            "resolution scale",
            "3d resolution",
            "internal resolution",
            "lower resolution",
            "fps",
            "fps boost",
            "more fps",
            "performance",
            "faster",
            "lag",
            "laptop",
            "slow pc",
            "low end",
            "weak gpu",
            "integrated graphics",
            "built-in graphics",
            "intel graphics",
            "upscaling",
            "upscale",
            "downscale",
        ],
    ),
    meta_row(
        "entity_distance",
        "Leaves out far players, mobs and items",
        &[
            "entities",
            "player distance",
            "mob distance",
            "hide players",
            "dropped items",
            "armor stands",
            "npc",
            "crowd",
            "lobby",
            "fps boost",
            "lag",
            "slow pc",
        ],
    ),
    meta_row(
        "ambient_occlusion",
        "Soft shading in corners and crevices",
        &[
            "ao",
            "ssao",
            "gtao",
            "shading",
            "occlusion",
            "smooth lighting",
            "hbao",
            "corner shadows",
            "contact shadows",
            "depth",
            "soft shadows",
            "ambient",
            "shadows in corners",
            "ambiant occlusion",
        ],
    ),
    meta_row(
        "motion_blur",
        "Blurs the picture as things move",
        &[
            "blur",
            "motion",
            "trail",
            "smear",
            "motionblur",
            "ghosting",
            "blurry",
            "frame blending",
            "smooth motion",
            "trails",
            "camera blur",
            "after image",
        ],
    ),
    meta_row(
        "color_grading",
        "Tune contrast, color and saturation",
        &[
            "grading",
            "cdl",
            "saturation",
            "contrast",
            "filter",
            "tint",
            "look",
            "vibrance",
            "vibrant",
            "vivid",
            "color filter",
            "color correction",
            "hue",
            "exposure",
            "temperature",
            "warmth",
            "sepia",
            "black and white",
            "colors",
            "color",
            "dull",
            "gamma curve",
            "color changer",
            "more color",
            "brighter colors",
        ],
    ),
    meta_row(
        "vignette",
        "Dark shading at the screen edges",
        &[
            "dark edges",
            "edges",
            "screen edges",
            "corners",
            "shadow",
            "dark corners",
            "dark border",
            "black edges",
            "darkened edges",
            "screen border",
        ],
    ),
    meta_row(
        "super_secret_settings",
        "Vanilla's hidden post-processing effects",
        &[
            "super secret",
            "secret settings",
            "post shaders",
            "vanilla shaders",
            "post processing",
            "creeper",
            "notch",
            "pencil",
            "invert",
            "wobble",
            "ntsc",
            "vanilla shader",
            "shader button",
            "filters",
            "f4",
            "fun shaders",
            "green screen",
            "flip",
            "desaturate",
            "spider",
            "enderman vision",
            "bits",
            "art",
            "old tv",
        ],
    ),
    meta_row(
        "menu_blur",
        "Blurs the game behind menus",
        &[
            "blur",
            "background blur",
            "pause menu",
            "inventory blur",
            "gui blur",
            "blurred background",
            "gaussian",
            "gui background",
            "inventory background",
            "blurry menu",
            "background",
            "pause screen",
            "chest blur",
            "menu background blur",
        ],
    ),
    meta_row(
        "chat",
        "Timestamps, stacking, copy and history",
        &[
            "timestamps",
            "stack",
            "spam",
            "copy",
            "history",
            "chat history",
            "compact chat",
            "messages",
            "scrollback",
            "anti spam",
            "antispam",
            "message history",
            "unlimited chat",
            "infinite chat",
            "longer chat",
            "chat time",
            "chat copy",
            "copy chat",
            "clear chat",
            "stacked messages",
            "repeated messages",
            "text shadow",
            "duplicate messages",
            "chat hud",
        ],
    ),
    meta_row(
        "safe_chat_links",
        "Shows what a chat link or command does",
        &[
            "url",
            "urls",
            "web address",
            "phishing",
            "scam",
            "click event",
            "hover",
            "run command",
            "suggest command",
            "fake link",
            "chat links",
            "link preview",
            "url preview",
        ],
    ),
    meta_row(
        "aero_voice",
        "Talk to players near you and in groups",
        &[
            "voicechat",
            "vc",
            "proximity chat",
            "proximity",
            "microphone",
            "mic",
            "push to talk",
            "ptt",
            "speak",
            "call",
            "party",
            "whisper",
            "deafen",
            "mute",
            "echo",
            "reverb",
            "muffle",
            "voip",
            "talk",
            "talking",
            "voice",
            "voices",
            "walkie talkie",
            "prox chat",
            "prox",
            "voice chat",
            "audio chat",
            "headset",
            "mic settings",
            "speaking",
            "group chat",
            "team chat",
            "hear players",
        ],
    ),
    meta_row(
        "chat_messages",
        "Chat macros and Auto GG",
        &[
            "automatic messages",
            "auto chat",
            "send messages",
            "message",
        ],
    ),
    meta_row(
        "chat_macros",
        "Send a message or command with one key",
        &[
            "macro",
            "macros",
            "command",
            "hotkey",
            "keybind",
            "bind",
            "auto text",
            "quick chat",
            "/play",
            "requeue",
            "macro key",
            "text macro",
            "command bind",
            "command key",
            "bind command",
            "command keybind",
            "shortcut",
            "shortcuts",
            "auto command",
            "text hotkeys",
            "hotkeys",
            "play again",
            "auto type",
            "autotext",
            "preset messages",
            "chat hotkeys",
            "spam message",
        ],
    ),
    meta_row(
        "auto_gg",
        "Says gg when a match ends",
        &[
            "gg",
            "good game",
            "match end",
            "auto message",
            "good fight",
            "gf",
            "glhf",
            "end of game",
            "end game message",
            "after game message",
            "win message",
            "say gg",
            "auto message after game",
        ],
    ),
    meta_row(
        "discord_presence",
        "Aero Client on your Discord profile",
        &[
            "rpc",
            "activity",
            "activity status",
            "game activity",
            "status",
            "playing",
            "discord",
            "rich presence",
            "discord status",
        ],
    ),
    meta_row(
        "tab_list",
        "Restyle the player list",
        &[
            "tab",
            "tablist",
            "player list",
            "players",
            "ping",
            "header",
            "footer",
            "tab menu",
            "tab overlay",
            "online players",
            "playerlist",
            "player heads",
            "ping numbers",
            "numerical ping",
            "tab ping",
            "tab key",
            "who is online",
        ],
    ),
    meta_row(
        "scrollable_tooltips",
        "Scroll tooltips that don't fit",
        &[
            "tooltip",
            "tooltips",
            "scroll",
            "lore",
            "long tooltips",
            "item tooltip",
            "scroll items",
            "scroll lore",
            "item description",
            "hover text",
            "long lore",
            "cut off tooltip",
            "enchant description",
            "big tooltips",
        ],
    ),
    meta_row(
        "centered_inventory",
        "Keeps the inventory centered",
        &[
            "inventory",
            "center",
            "potion shift",
            "inventory shift",
            "gui",
            "centered",
            "inventory fix",
            "inventory moves",
            "inventory position",
            "potion effects inventory",
            "middle",
            "inventory in the middle",
        ],
    ),
    meta_row(
        "independent_gui",
        "Separate inventory and hotbar sizes",
        &[
            "gui scale",
            "inventory scale",
            "hotbar scale",
            "hotbar size",
            "inventory size",
            "scale",
            "gui size",
            "ui scale",
            "hud scale",
            "interface scale",
            "interface size",
            "smaller inventory",
            "bigger inventory",
            "smaller hotbar",
            "bigger hotbar",
            "small hotbar",
            "scale inventory",
            "gui size mod",
            "chest size",
            "ui size",
        ],
    ),
    meta_row(
        "aero_title",
        "Aero title and loading screens",
        &[
            "title screen",
            "main menu",
            "menu",
            "loading screen",
            "logo",
            "greenhouse",
            "start screen",
            "home screen",
            "splash",
            "background",
            "menu background",
            "wallpaper",
            "panorama",
            "title",
            "theme",
            "accounts",
            "account switcher",
            "switch account",
            "alt manager",
            "game version",
            "version slider",
            "switch version",
            "update",
            "updates",
            "updater",
            "check for updates",
            "aero",
            "cover art",
        ],
    ),
    meta_row(
        "smart_disconnect",
        "Asks before you leave a server",
        &[
            "confirm disconnect",
            "confirmation",
            "are you sure",
            "accidental disconnect",
            "leave server",
            "quit",
            "pause menu",
            "escape menu",
            "safe disconnect",
            "leave",
            "leaving",
            "exit",
            "quit confirmation",
            "logout",
            "log out",
            "misclick",
            "rage quit",
            "disconnect button",
            "disconnect",
            "confirm leave",
        ],
    ),
    meta_row(
        "quick_respawn",
        "Respawn works the moment you die",
        &[
            "death screen",
            "you died",
            "game over",
            "respawn button",
            "respawn delay",
            "instant respawn",
            "fast respawn",
            "dead",
            "death",
            "die",
            "died",
            "dying",
            "auto respawn",
            "respawn fast",
            "respawn cooldown",
            "respawn wait",
        ],
    ),
    meta_row(
        "toggle_sprint",
        "Sprint without holding the key",
        &[
            "toggle sneak",
            "auto sprint",
            "sprint",
            "sneak",
            "crouch",
            "shift",
            "auto run",
            "always sprint",
            "perma sprint",
            "sprinting",
            "sneaking",
            "run",
            "running",
            "walk",
            "toggle shift",
            "toggle crouch",
            "togglesneak",
            "ctrl",
            "hold sprint",
            "hold sneak",
        ],
    ),
    meta_row(
        "modern_keybinds",
        "Held keys keep working after menus",
        &[
            "keybinds",
            "held keys",
            "wasd",
            "1.13",
            "movement",
            "keys stuck",
            "walk after inventory",
            "inventory walk",
        ],
    ),
    meta_row(
        "zoom",
        "Hold a key to zoom in",
        &[
            "magnify",
            "spyglass",
            "scope",
            "binoculars",
            "binocular",
            "telescope",
            "closer",
            "zoom in",
            "smooth zoom",
            "sniper",
            "zooming",
            "zoom out",
            "scroll zoom",
            "magnifier",
            "see far",
            "cinematic camera",
        ],
    ),
    meta_row(
        "dynamic_fov",
        "FOV from sprinting, potions and flying",
        &[
            "fov",
            "field of view",
            "speed fov",
            "sprint fov",
            "slowness fov",
            "underwater fov",
            "bow zoom",
            "static fov",
            "fov changer",
            "fov effects",
            "no fov change",
            "lock fov",
            "bow fov",
            "speed effect",
            "fov changes",
            "speed zoom",
            "fov modifier",
            "fov slider",
            "sprint zoom",
            "fov when running",
        ],
    ),
    meta_row(
        "view_bobbing",
        "How much the view bobs as you walk",
        &[
            "bobbing",
            "view bob",
            "bob",
            "head bob",
            "camera bob",
            "hand bob",
            "minimal bobbing",
            "motion sickness",
            "camera movement",
            "walk bob",
            "walking animation",
            "head movement",
            "view bobbing off",
            "nausea",
            "dizzy",
            "bobbing screen",
            "arm bob",
            "camera sway",
            "hand movement",
        ],
    ),
    meta_row(
        "raw_input",
        "Mouse look without Windows acceleration",
        &[
            "raw input",
            "mouse",
            "acceleration",
            "sensitivity",
            "enhance pointer precision",
            "mouse accel",
            "mouse input",
            "pointer precision",
            "dpi",
            "mouse smoothing",
            "mouse fix",
            "raw mouse",
            "mouse speed",
            "polling rate",
            "mouse sensitivity",
            "smooth mouse",
            "aim feels off",
            "mouse lag",
        ],
    ),
    meta_row(
        "aim_delay_fix",
        "Clicks keep up with fast turns",
        &[
            "aim",
            "delay",
            "click",
            "hit",
            "outline",
            "fast turn",
            "flick",
            "head yaw",
            "50 ms",
            "aim delay",
            "aim fix",
            "click delay",
            "mouse delay",
            "hit delay fix",
        ],
    ),
    meta_row(
        "borderless_fullscreen",
        "F11 as a borderless window",
        &[
            "fullscreen",
            "borderless",
            "windowed",
            "f11",
            "alt tab",
            "exclusive",
            "full screen",
            "window mode",
            "window",
            "second monitor",
            "multi monitor",
            "dual monitor",
            "windowed fullscreen",
            "display mode",
            "tab out",
            "borderless window",
            "fullscreen mode",
        ],
    ),
    meta_row(
        "background_fps",
        "Low FPS while tabbed out or minimized",
        &[
            "unfocused",
            "out of focus",
            "alt tabbed",
            "inactive",
            "afk",
            "idle",
            "cpu",
            "power",
            "battery",
            "fps limit",
            "frame limit",
            "fps cap",
            "save energy",
            "lower fps",
            "limit fps",
            "gpu usage",
            "gpu",
            "minimized",
            "minimised",
            "laptop",
            "heat",
            "hot",
            "fans",
            "fan noise",
            "unfocused fps",
            "tabbed out",
            "low power",
            "background limit",
            "max fps",
        ],
    ),
    meta_row(
        "nametags",
        "Restyle the names above players",
        &[
            "nametag",
            "name tag",
            "names",
            "own name",
            "f5",
            "nameplate",
            "username",
            "usernames",
            "player names",
            "see own name",
            "show own name",
            "own nametag",
            "name plate",
            "ign",
            "text above head",
            "name above head",
            "names above heads",
            "bigger names",
            "mob names",
        ],
    ),
    meta_row(
        "skins_3d",
        "Skin layers drawn in 3D",
        &[
            "voxel skin",
            "skin",
            "skins",
            "hat",
            "jacket",
            "sleeves",
            "outer layer",
            "3d skin",
            "3d skins",
            "skin layers",
            "3d layers",
            "3d hat",
            "second layer",
            "3d",
            "overlay skin",
            "blocky skin",
            "better skins",
            "glasses",
            "hair",
        ],
    ),
    meta_row(
        "slim_arm_fix",
        "Slim arms at the shoulder's height",
        &[
            "alex",
            "alex arms",
            "slim",
            "slim skin",
            "skin model",
            "arm height",
            "arm position",
            "held item position",
            "half pixel",
            "slim arms",
            "arms",
        ],
    ),
    meta_row(
        "cape_physics",
        "Capes that wave as you move",
        &[
            "cape",
            "capes",
            "cloak",
            "waving cape",
            "physics",
            "wavy cape",
            "wavy capes",
            "realistic cape",
            "cape animation",
            "3d cape",
            "flowing cape",
            "cape movement",
            "moving cape",
            "cape simulation",
        ],
    ),
    meta_row(
        "waypoints",
        "Mark places and see them from anywhere",
        &[
            "waypoint",
            "beacon",
            "minimap",
            "death point",
            "death waypoint",
            "location",
            "way points",
            "map",
            "navigation",
            "beam",
            "home",
            "base",
            "save location",
            "saved places",
            "marker",
            "save coords",
            "where did i die",
            "death location",
            "locations",
            "places",
            "point",
        ],
    ),
    meta_row(
        "markers",
        "Ping a spot for a few minutes",
        &[
            "ping",
            "mark",
            "spot",
            "callout",
            "marker",
            "point",
            "pings",
            "point out",
            "team ping",
            "flag",
            "drop a marker",
            "enemy spotted",
            "location ping",
            "ping system",
            "show teammates",
            "teammates",
            "here",
        ],
    ),
    meta_row(
        "replay",
        "Record games and export clips to video",
        &[
            "record",
            "recording",
            "replay mod",
            "replays",
            "clip",
            "clips",
            "video",
            "export",
            "render",
            "mp4",
            "highlight",
            "microphone",
            "mic",
            "playback",
            "viewer",
            "rewind",
            "screen recording",
            "recorder",
            "capture",
            "camera path",
            "cinematic",
            "freecam",
            "free cam",
            "free camera",
            "montage",
            "footage",
            "film",
            "movie",
            "screen capture",
            "save clip",
            "instant replay",
            "highlights",
            "video editor",
            "timelapse",
            "slow motion",
            "play back",
            "record game",
            "game recording",
        ],
    ),
];

/// The longest summary, in characters.
pub const SUMMARY_MAX: usize = 40;

/// Mods named after a vanilla feature: their switch is the feature, on by default, and on is the
/// normal game ("Part of vanilla Minecraft").
pub static VANILLA_SWITCHES: &[&str] = &[
    "fog",
    "vignette",
    "tall_grass",
    "dynamic_fov",
    "sky",
    "stuck_arrows",
    "held_item_name",
];

/// The note window 3 shows under a default-on mod's name, `None` for the others. A
/// mod the player cannot switch off (`settings::ALWAYS_ON`, drawn with no switch) says so.
#[must_use]
pub fn default_on_note(descriptor: &crate::ModDescriptor) -> Option<&'static str> {
    if crate::settings::is_always_on(descriptor.id) {
        Some("Always on in Aero.")
    } else if !descriptor.default_enabled {
        None
    } else if VANILLA_SWITCHES.contains(&descriptor.id) {
        Some("Part of vanilla Minecraft: on is the normal game.")
    } else {
        Some("On by default in Aero.")
    }
}

/// Extra search words for single settings, where people's word is not in the label or the
/// description: `(mod id, option id, keywords)`. Lower case; search ignores spaces and spelling.
pub static OPTION_KEYWORDS: &[(&str, &str, &[&str])] = &[
    (
        "aero_voice",
        crate::mods::aero_voice::ACTIVATION,
        &[
            "voice activity",
            "open mic",
            "hold to talk",
            "push to talk",
            "ptt",
            "listen only",
        ],
    ),
    (
        "aero_voice",
        crate::mods::aero_voice::KEY_TALK,
        &["push to talk", "ptt", "toggle microphone", "toggle mic"],
    ),
    (
        "aero_voice",
        crate::mods::aero_voice::INPUT_DEVICE,
        &["microphone source", "input device", "mic", "headset"],
    ),
    (
        "aero_voice",
        crate::mods::aero_voice::OUTPUT_DEVICE,
        &["output device", "speakers", "headphones", "headset"],
    ),
    (
        "aero_voice",
        crate::mods::aero_voice::THRESHOLD,
        &["sensitivity", "threshold", "input level"],
    ),
    (
        "aero_voice",
        crate::mods::aero_voice::AUTO_VOLUME,
        &["gain control", "agc", "level", "balance"],
    ),
    (
        "aero_voice",
        crate::mods::aero_voice::NOISE_SUPPRESSION,
        &["noise gate", "background noise", "keyboard sounds"],
    ),
    (
        "aero_voice",
        crate::mods::aero_voice::EVEN_OUT,
        &["balance", "normalize", "same loudness"],
    ),
    (
        "aero_voice",
        crate::mods::aero_voice::DUCKING,
        &["ducking", "quieter game", "lower game volume"],
    ),
    (
        "aero_voice",
        crate::mods::aero_voice::ECHO,
        &["reverb", "caves", "rooms"],
    ),
    (
        "aero_voice",
        crate::mods::aero_voice::MUFFLING,
        &["occlusion", "through walls", "dampen"],
    ),
    (
        "aero_voice",
        crate::mods::aero_voice::DIRECTION,
        &["3d sound", "surround", "stereo", "positional"],
    ),
    (
        "aero_voice",
        crate::mods::aero_voice::KEY_DEAFEN,
        &["deafen", "silence"],
    ),
    (
        "item_renderer",
        "sealed_edges",
        &[
            "cracks",
            "gaps",
            "seams",
            "see-through",
            "hairline",
            "held item",
        ],
    ),
    (
        "item_renderer",
        "shiny_potions",
        &["shiny pots", "potion glint", "1.7"],
    ),
    (
        "item_renderer",
        "tile_item_glint",
        &[
            "enchanted head",
            "golden head",
            "skull",
            "head",
            "chest",
            "banner",
            "glint",
        ],
    ),
    (
        "item_renderer",
        "custom_textures",
        &[
            "cit",
            "custom items",
            "item textures",
            "resource pack",
            "potion",
            "armor",
        ],
    ),
    ("anti_aliasing", "sharpness", &["sharpen", "sharp"]),
    (
        "hitboxes",
        "width",
        &["thickness", "thick", "thicker", "thin"],
    ),
    (
        "block_overlay",
        "outline_width",
        &["thickness", "thick", "thicker", "thin"],
    ),
    (
        "chat",
        "background_opacity",
        &["transparent", "transparency", "clear", "see through"],
    ),
    (
        "time_changer",
        "time",
        &[
            "noon", "midnight", "day", "night", "morning", "sunset", "sunrise",
        ],
    ),
    ("zoom", "factor", &["magnification", "zoom level", "fov"]),
    ("nametags", "scale", &["size", "bigger", "smaller"]),
    ("crosshair", "length", &["size", "bigger", "smaller"]),
    // Crosshair's style.
    (
        "crosshair",
        "style",
        &[
            "star",
            "image",
            "png",
            "picture",
            "shape",
            "custom crosshair",
        ],
    ),
    (
        "particles",
        "amount",
        &["multiplier", "more", "fewer", "count"],
    ),
    ("fire_height", "height", &["low fire", "lower"]),
    // Modern Keybinds' "Eating stops mining" moved here, with its search words.
    (
        "old_animations",
        "use_stops_mining",
        &["eat", "eating", "drink", "dig"],
    ),
    ("fullbright", "brightness", &["gamma"]),
    ("tab_list", "ping", &["latency", "ms"]),
    // No "hearts" for Tab List: its option leaves the hearts column as it is. Under a name the
    // score is always a number, often a server's health beside a heart.
    ("tab_list", "health_colors", &["hp", "health indicator"]),
    (
        "nametags",
        "health_colors",
        &["hp", "hearts", "health indicator", "below name"],
    ),
    ("spotify", "opacity", &["transparent", "transparency"]),
    (
        "scoreboard",
        "background_opacity",
        &["transparent", "transparency"],
    ),
    // Each FOV source has its own slider now.
    ("dynamic_fov", "sprinting", &["sprint fov"]),
    ("dynamic_fov", "speed_effect", &["speed fov"]),
    ("dynamic_fov", "slowness_effect", &["slowness fov"]),
    // Chat's "Symbol shadows".
    (
        "chat",
        "symbol_shadows",
        &["unicode", "emoji", "special characters", "hearts", "stars"],
    ),
    // The key was a mod of its own once, Toggle Chat.
    (
        "chat",
        "hide_key",
        &[
            "toggle chat",
            "hide chat",
            "show chat",
            "chat off",
            "disable chat",
            "clean screen",
            "streamer",
            "screenshot",
        ],
    ),
    // Chat's "Unicode font for symbols".
    (
        "chat",
        "unicode_symbols",
        &[
            "unicode",
            "font",
            "special characters",
            "missing characters",
            "arrows",
        ],
    ),
];

const fn meta_row(
    id: &'static str,
    summary: &'static str,
    keywords: &'static [&'static str],
) -> ModMeta {
    ModMeta {
        id,
        summary,
        keywords,
    }
}

/// The menu text for `id`, if it has any.
#[must_use]
pub fn meta(id: &str) -> Option<&'static ModMeta> {
    MOD_META.iter().find(|meta| meta.id == id)
}

/// The category that is `id`'s home: the one that lists it outside its "Also here" section.
#[must_use]
pub fn home_category(id: &str) -> Option<&'static MenuCategory> {
    CATEGORIES.iter().find(|category| {
        category
            .sections
            .iter()
            .any(|section| section.title != ALSO_HERE && section.mods.contains(&id))
    })
}

/// The category with this category id (`"hud"`, `"chat"`...).
#[must_use]
pub fn category(id: &str) -> Option<&'static MenuCategory> {
    CATEGORIES.iter().find(|category| category.id == id)
}

/// Every placed mod once, in window order: each category's sections top to bottom, skipping a
/// mod's second ("Also here") listing. Search uses it to order equal results.
pub fn menu_order() -> impl Iterator<Item = &'static str> {
    CATEGORIES
        .iter()
        .flat_map(|category| category.sections)
        .filter(|section| section.title != ALSO_HERE)
        .flat_map(|section| section.mods.iter().copied())
}

/// The extra search words of one setting ([`OPTION_KEYWORDS`]); empty for most settings.
#[must_use]
pub fn option_keywords(mod_id: &str, option_id: &str) -> &'static [&'static str] {
    OPTION_KEYWORDS
        .iter()
        .find(|(m, o, _)| *m == mod_id && *o == option_id)
        .map_or(&[], |(_, _, keywords)| *keywords)
}

impl MenuCategory {
    /// Whether any section of this category lists `mod_id`.
    #[must_use]
    pub fn lists(&self, mod_id: &str) -> bool {
        self.sections
            .iter()
            .any(|section| section.mods.contains(&mod_id))
    }

    /// The section that lists `mod_id`.
    #[must_use]
    pub fn section_of(&self, mod_id: &str) -> Option<&'static MenuSection> {
        self.sections
            .iter()
            .find(|section| section.mods.contains(&mod_id))
    }

    /// Whether this category lists `mod_id` as a second listing (its home is another window).
    #[must_use]
    pub fn lists_as_also_here(&self, mod_id: &str) -> bool {
        self.lists(mod_id) && home_category(mod_id).is_some_and(|home| home.id != self.id)
    }

    /// How many mods the category lists, second listings included.
    #[must_use]
    pub fn mod_count(&self) -> usize {
        self.sections.iter().map(|section| section.mods.len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{catalog, groups};
    use std::collections::HashSet;

    /// The mods the menu lists: not the parts of one, nor what is always on.
    fn listed() -> impl Iterator<Item = &'static crate::ModDescriptor> {
        catalog::all()
            .iter()
            .copied()
            .filter(|descriptor| groups::is_listed(descriptor.id))
    }

    /// Every mod the menu lists sits in a named section, so a new mod that is not placed fails here
    /// instead of landing in a catch-all "More" section.
    #[test]
    fn every_catalog_mod_is_placed_and_every_listed_id_is_real() {
        for descriptor in listed() {
            assert!(
                home_category(descriptor.id).is_some(),
                "{} is not placed in menu_layout::CATEGORIES",
                descriptor.id
            );
        }
        for category in CATEGORIES {
            for section in category.sections {
                for id in section.mods {
                    assert!(
                        catalog::find(id).is_some() && groups::is_listed(id),
                        "{} › {} lists {id}, which is not a mod of the menu",
                        category.title,
                        section.title
                    );
                }
            }
        }
        let placed: HashSet<&str> = menu_order().collect();
        assert_eq!(placed.len(), listed().count());
        assert_eq!(menu_order().count(), listed().count(), "each mod once");
    }

    /// The menu's mods `categories` does not place.
    fn unplaced(categories: &[MenuCategory]) -> Vec<&'static str> {
        listed()
            .map(|descriptor| descriptor.id)
            .filter(|id| !categories.iter().any(|category| category.lists(id)))
            .collect()
    }

    /// The completeness check catches a mod that is not placed (a negative control for the test
    /// above, kept as a test).
    #[test]
    fn a_layout_missing_a_mod_is_caught() {
        static BROKEN: &[MenuCategory] = &[MenuCategory {
            id: "hud",
            title: "HUD",
            description: "Only FPS.",
            sections: &[MenuSection {
                title: "Counters",
                mods: &["fps"],
            }],
        }];
        let missing = unplaced(BROKEN);
        assert!(missing.contains(&"cps") && missing.contains(&"replay"));
        assert!(!missing.contains(&"fps"));
        assert_eq!(missing.len(), listed().count() - 1);
        assert!(unplaced(CATEGORIES).is_empty());
    }

    #[test]
    fn categories_and_sections_are_well_formed() {
        let mut ids = HashSet::new();
        for category in CATEGORIES {
            assert!(
                ids.insert(category.id),
                "duplicate category {}",
                category.id
            );
            assert!(!category.title.is_empty() && !category.sections.is_empty());
            assert!(
                category.description.ends_with('.'),
                "{}: a description is a sentence",
                category.title
            );
            let mut in_category = HashSet::new();
            for section in category.sections {
                assert!(
                    !section.mods.is_empty(),
                    "{} › {}",
                    category.title,
                    section.title
                );
                assert_ne!(section.title, "More", "no catch-all section");
                for id in section.mods {
                    assert!(
                        in_category.insert(*id),
                        "{id} is listed twice in {}",
                        category.title
                    );
                }
            }
        }
    }

    /// A mod listed in a second window is listed there under "Also here", and only twice.
    #[test]
    fn second_listings_are_also_here() {
        for category in CATEGORIES {
            for section in category.sections {
                for id in section.mods {
                    let home = home_category(id).expect("placed");
                    if home.id == category.id {
                        assert_ne!(section.title, ALSO_HERE, "{id} is at home in {}", home.id);
                    } else {
                        assert_eq!(
                            section.title, ALSO_HERE,
                            "{id}'s second listing in {}",
                            category.title
                        );
                        assert!(category.lists_as_also_here(id));
                    }
                }
            }
        }
        let listings = |id: &str| CATEGORIES.iter().filter(|c| c.lists(id)).count();
        for descriptor in listed() {
            assert!(listings(descriptor.id) <= 2, "{}", descriptor.id);
        }
    }

    /// A descriptor's `category` names the same home as this table, so the two never disagree.
    #[test]
    fn every_descriptor_category_is_its_home() {
        for descriptor in listed() {
            let home = home_category(descriptor.id).expect("placed");
            assert_eq!(
                descriptor.category.menu_id(),
                home.id,
                "{}: `category:` says {:?}, menu_layout puts it in {}",
                descriptor.id,
                descriptor.category,
                home.title
            );
        }
        for category in crate::Category::ALL {
            assert!(
                self::category(category.menu_id()).is_some(),
                "{category:?} has no menu category"
            );
        }
        assert_eq!(crate::Category::ALL.len(), CATEGORIES.len());
    }

    /// The readouts are in HUD, the game's own HUD is in Interface, and the crosshair is also
    /// where fighters look for it.
    #[test]
    fn the_games_own_hud_is_in_interface() {
        let home = |id: &str| home_category(id).map(|c| c.id);
        for id in ["fps", "keystrokes", "armor_status"] {
            assert_eq!(home(id), Some("hud"), "{id}");
        }
        for id in ["crosshair", "scoreboard", "tab_list", "vanilla_hud"] {
            assert_eq!(home(id), Some("interface"), "{id}");
        }
        assert!(category("pvp").is_some_and(|pvp| pvp.lists_as_also_here("crosshair")));
        assert_eq!(home("volumetric_clouds"), Some("world"));
        assert_eq!(home("chat_messages"), Some("chat"));
        assert_eq!(home("boss_bar"), None, "a part is found in its mod");
        assert!(catalog::find("sounds").is_none() && home("sounds").is_none());
    }

    /// The wheel's slices are alike: none is nearly empty, none is a long list to scroll through.
    #[test]
    fn the_categories_are_of_similar_size() {
        for category in CATEGORIES {
            let mods = category.mod_count();
            assert!((4..=11).contains(&mods), "{}: {mods} mods", category.title);
        }
    }

    #[test]
    fn every_mod_has_one_summary_and_its_keywords() {
        let mut seen = HashSet::new();
        for row in MOD_META {
            assert!(
                catalog::find(row.id).is_some(),
                "MOD_META has unknown {}",
                row.id
            );
            assert!(seen.insert(row.id), "MOD_META lists {} twice", row.id);
            let chars = row.summary.chars().count();
            assert!(
                (1..=SUMMARY_MAX).contains(&chars),
                "{}: summary is {chars} characters: {:?}",
                row.id,
                row.summary
            );
            assert!(!row.summary.ends_with('.'), "{}: no full stop", row.id);
            assert!(
                row.summary.starts_with(|c: char| !c.is_lowercase()),
                "{}: sentence case",
                row.id
            );
            for spelling in ["colour", "armour", "centre", "grey", "favourite"] {
                assert!(
                    !row.summary.to_lowercase().contains(spelling),
                    "{}: US spelling",
                    row.id
                );
            }
            let mut words = HashSet::new();
            for keyword in row.keywords {
                assert!(!keyword.trim().is_empty(), "{}: empty keyword", row.id);
                assert_eq!(
                    *keyword,
                    keyword.to_lowercase(),
                    "{}: keywords are lower case",
                    row.id
                );
                assert!(words.insert(*keyword), "{}: {keyword} twice", row.id);
            }
        }
        for descriptor in catalog::all() {
            assert!(
                meta(descriptor.id).is_some(),
                "{} has no MOD_META",
                descriptor.id
            );
        }
        assert_eq!(MOD_META.len(), catalog::all().len());
    }

    #[test]
    fn default_on_mods_say_why() {
        for id in VANILLA_SWITCHES {
            let descriptor = catalog::find(id).unwrap_or_else(|| panic!("{id}"));
            assert!(
                descriptor.default_enabled,
                "{id}: a vanilla switch is on by default"
            );
        }
        let note = |id: &str| default_on_note(catalog::find(id).unwrap());
        assert_eq!(
            note("fog"),
            Some("Part of vanilla Minecraft: on is the normal game.")
        );
        assert_eq!(note("aero_title"), Some("Always on in Aero."));
        assert_eq!(
            note("borderless_fullscreen"),
            Some("On by default in Aero.")
        );
        // Off by default (vanilla's mouse path), so no note.
        assert_eq!(note("raw_input"), None);
        assert_eq!(note("fps"), None);
    }

    /// What is always on is in no category, but keeps a summary and the words people search for it
    /// by, so a search can say that it is on.
    #[test]
    fn what_is_always_on_has_words_but_no_place() {
        for id in groups::BUILT_IN {
            assert!(home_category(id).is_none(), "{id}");
            assert!(meta(id).is_some_and(|row| !row.keywords.is_empty()), "{id}");
        }
        let row = meta("discord_presence").expect("a summary");
        for word in ["rpc", "activity", "status"] {
            assert!(row.keywords.contains(&word), "{word}");
        }
    }

    #[test]
    fn option_keywords_name_real_visible_settings() {
        let mut seen = HashSet::new();
        for (mod_id, option_id, keywords) in OPTION_KEYWORDS {
            let option = catalog::find(mod_id)
                .and_then(|d| d.option(option_id))
                .unwrap_or_else(|| panic!("{mod_id}.{option_id} does not exist"));
            assert!(option.kind.is_visible(), "{mod_id}.{option_id}");
            assert!(
                seen.insert((mod_id, option_id)),
                "{mod_id}.{option_id} twice"
            );
            assert!(!keywords.is_empty());
            for keyword in *keywords {
                assert_eq!(*keyword, keyword.to_lowercase());
            }
        }
        assert_eq!(
            option_keywords("anti_aliasing", "sharpness"),
            ["sharpen", "sharp"]
        );
        assert!(option_keywords("fps", "display").is_empty());
    }
}

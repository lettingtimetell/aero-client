//! Generates the "Aero Realistic RT" resource pack: procedural block textures with LabPBR
//! normal (`_n`) and specular (`_s`) maps for the Ray Traced shader pack.
//!
//! ```text
//! texgen <pack folder> <1.8.9.jar> [--scale <divisor>] [--only a,b,c]
//! ```
//!
//! From the player's own 1.8.9 game file it computes the average colour of each block texture
//! ([`averages`]); each generated texture is pulled toward its block's average so the world keeps
//! its colours. `--scale 2` halves every texture's size, `--only` makes just the textures named.

mod averages;
mod noise;
mod recipes;
mod tex;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use rayon::prelude::*;

use noise::rgb;
use recipes::*;
use tex::{Calibrate, Mat};

/// Blocks that fill most of a map.
const BIG: usize = 1024;
/// The rest: the block atlas tops out at 16384 x 16384, which holds about a hundred 1024
/// textures next to everything else.
const SMALL: usize = 512;
/// Glass pane edges: only a thin strip of them shows.
const TINY: usize = 256;
/// How far toward vanilla's average colour a texture is pulled.
const STRENGTH: f32 = 0.85;

#[derive(Clone, Copy, PartialEq)]
enum Tint {
    /// Match the colour.
    Color,
    /// Match only the brightness (greyscale textures the game tints).
    Luma,
    /// Use the named texture's correction: an ore and the stone around it, a grass side and
    /// dirt, must match where they meet.
    Like(&'static str),
    /// Keep the recipe's own colours (it already took them from vanilla).
    Own,
}

struct Job {
    name: String,
    size: usize,
    tint: Tint,
    make: Box<dyn Fn(usize) -> Mat + Send + Sync>,
}

fn job(
    name: &str,
    size: usize,
    tint: Tint,
    make: impl Fn(usize) -> Mat + Send + Sync + 'static,
) -> Job {
    Job {
        name: name.to_string(),
        size,
        tint,
        make: Box::new(make),
    }
}

const OAK: Wood = Wood {
    dark: rgb(120, 90, 52),
    mid: rgb(160, 128, 78),
    light: rgb(190, 156, 100),
    bark_dark: rgb(58, 44, 26),
    bark_light: rgb(118, 94, 58),
    birch: false,
};
const SPRUCE: Wood = Wood {
    dark: rgb(84, 58, 32),
    mid: rgb(112, 82, 48),
    light: rgb(140, 104, 64),
    bark_dark: rgb(38, 26, 14),
    bark_light: rgb(86, 62, 38),
    birch: false,
};
const BIRCH: Wood = Wood {
    dark: rgb(170, 150, 100),
    mid: rgb(198, 180, 124),
    light: rgb(222, 206, 152),
    bark_dark: rgb(40, 38, 34),
    bark_light: rgb(224, 222, 214),
    birch: true,
};
const JUNGLE: Wood = Wood {
    dark: rgb(130, 86, 56),
    mid: rgb(160, 114, 80),
    light: rgb(186, 138, 100),
    bark_dark: rgb(66, 52, 22),
    bark_light: rgb(110, 90, 40),
    birch: false,
};
const ACACIA: Wood = Wood {
    dark: rgb(150, 74, 36),
    mid: rgb(180, 96, 52),
    light: rgb(204, 120, 72),
    bark_dark: rgb(78, 70, 60),
    bark_light: rgb(130, 122, 110),
    birch: false,
};
const DARK_OAK: Wood = Wood {
    dark: rgb(54, 34, 16),
    mid: rgb(72, 48, 24),
    light: rgb(96, 66, 36),
    bark_dark: rgb(38, 28, 16),
    bark_light: rgb(78, 60, 38),
    birch: false,
};

const COLORS: [&str; 16] = [
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "silver",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

fn jobs(avg: &HashMap<String, [f32; 3]>) -> Vec<Job> {
    use Tint::{Color, Like, Luma, Own};
    let target = |name: &str| avg.get(name).copied().unwrap_or([0.5; 3]);
    let mut j = vec![
        // Stone family.
        job("stone", BIG, Color, stone),
        job("stone_granite", BIG, Color, |n| {
            grainy(n, GRANITE, 10, 401, false)
        }),
        job("stone_granite_smooth", BIG, Color, |n| {
            grainy(n, GRANITE, 10, 401, true)
        }),
        job("stone_diorite", BIG, Color, |n| {
            grainy(n, DIORITE, 12, 403, false)
        }),
        job("stone_diorite_smooth", BIG, Color, |n| {
            grainy(n, DIORITE, 12, 403, true)
        }),
        job("stone_andesite", BIG, Color, |n| {
            grainy(n, ANDESITE, 14, 405, false)
        }),
        job("stone_andesite_smooth", BIG, Color, |n| {
            grainy(n, ANDESITE, 14, 405, true)
        }),
        job("cobblestone", BIG, Color, |n| cobble(n, false)),
        job("cobblestone_mossy", BIG, Color, |n| cobble(n, true)),
        job("stonebrick", BIG, Color, |n| stone_bricks(n, 0)),
        job("stonebrick_mossy", BIG, Color, |n| stone_bricks(n, 1)),
        job("stonebrick_cracked", BIG, Color, |n| stone_bricks(n, 2)),
        job("stonebrick_carved", BIG, Color, |n| stone_bricks(n, 3)),
        job("stone_slab_top", BIG, Color, |n| slab(n, false)),
        job("stone_slab_side", BIG, Color, |n| slab(n, true)),
        job("brick", BIG, Color, |n| bricks(n, false)),
        job("nether_brick", BIG, Color, |n| bricks(n, true)),
        // Earth.
        job("dirt", BIG, Color, |n| dirt(n, false)),
        job("coarse_dirt", BIG, Color, |n| dirt(n, true)),
        job("grass_top", BIG, Luma, grass_top),
        job("grass_side", BIG, Like("dirt"), |n| earth_side(n, 0)),
        job("grass_side_overlay", BIG, Luma, |n| earth_side(n, 1)),
        job("grass_side_snowed", BIG, Like("dirt"), |n| earth_side(n, 2)),
        job("sand", BIG, Color, |n| sand(n, false)),
        job("red_sand", BIG, Color, |n| sand(n, true)),
        job("gravel", BIG, Color, gravel),
        job("clay", BIG, Color, clay),
        job("snow", BIG, Color, snow),
        job("ice", BIG, Color, |n| ice(n, false)),
        job("ice_packed", BIG, Color, |n| ice(n, true)),
        // Sandstone and quartz.
        job("sandstone_normal", BIG, Color, |n| sandstone(n, 0, false)),
        job("sandstone_top", BIG, Color, |n| sandstone(n, 1, false)),
        job("sandstone_bottom", BIG, Color, |n| sandstone(n, 2, false)),
        job("sandstone_carved", BIG, Color, |n| sandstone(n, 3, false)),
        job("sandstone_smooth", BIG, Color, |n| sandstone(n, 4, false)),
        job("red_sandstone_normal", BIG, Color, |n| {
            sandstone(n, 0, true)
        }),
        job("red_sandstone_top", BIG, Color, |n| sandstone(n, 1, true)),
        job("red_sandstone_bottom", BIG, Color, |n| {
            sandstone(n, 2, true)
        }),
        job("red_sandstone_carved", BIG, Color, |n| {
            sandstone(n, 3, true)
        }),
        job("red_sandstone_smooth", BIG, Color, |n| {
            sandstone(n, 4, true)
        }),
        job("quartz_block_side", BIG, Color, |n| quartz(n, 0)),
        job("quartz_block_top", BIG, Color, |n| quartz(n, 0)),
        job("quartz_block_bottom", BIG, Color, |n| quartz(n, 0)),
        job("quartz_block_chiseled", BIG, Color, |n| quartz(n, 1)),
        job("quartz_block_chiseled_top", BIG, Color, |n| quartz(n, 2)),
        job("quartz_block_lines", BIG, Color, |n| quartz(n, 3)),
        job("quartz_block_lines_top", BIG, Color, |n| quartz(n, 4)),
        // Ores.
        job("coal_ore", BIG, Like("stone"), |n| {
            ore(
                n,
                Ore {
                    col: [rgb(18, 18, 20), rgb(34, 34, 36), rgb(62, 62, 64)],
                    smooth: 0.45,
                    f0: 0.04,
                    density: 0.3,
                    size: 0.42,
                    cells: 5,
                    raised: 0.25,
                    glow: 0.0,
                },
                501,
                false,
            )
        }),
        job("iron_ore", BIG, Like("stone"), |n| {
            ore(
                n,
                Ore {
                    col: [rgb(116, 76, 56), rgb(170, 122, 94), rgb(210, 166, 134)],
                    smooth: 0.5,
                    f0: 0.08,
                    density: 0.28,
                    size: 0.42,
                    cells: 5,
                    raised: 0.25,
                    glow: 0.0,
                },
                503,
                false,
            )
        }),
        job("gold_ore", BIG, Like("stone"), |n| {
            ore(
                n,
                Ore {
                    col: [rgb(196, 150, 30), rgb(250, 214, 70), rgb(255, 246, 170)],
                    smooth: 0.8,
                    f0: 1.0,
                    density: 0.26,
                    size: 0.42,
                    cells: 5,
                    raised: 0.22,
                    glow: 0.0,
                },
                505,
                false,
            )
        }),
        job("diamond_ore", BIG, Like("stone"), |n| {
            ore(
                n,
                Ore {
                    col: [rgb(40, 150, 150), rgb(100, 226, 218), rgb(214, 255, 250)],
                    smooth: 0.93,
                    f0: 0.17,
                    density: 0.24,
                    size: 0.42,
                    cells: 5,
                    raised: 0.3,
                    glow: 0.0,
                },
                507,
                false,
            )
        }),
        job("emerald_ore", BIG, Like("stone"), |n| {
            ore(
                n,
                Ore {
                    col: [rgb(10, 100, 36), rgb(30, 184, 82), rgb(140, 246, 170)],
                    smooth: 0.9,
                    f0: 0.06,
                    density: 0.18,
                    size: 0.42,
                    cells: 5,
                    raised: 0.3,
                    glow: 0.0,
                },
                509,
                false,
            )
        }),
        job("lapis_ore", BIG, Like("stone"), |n| {
            ore(
                n,
                Ore {
                    col: [rgb(18, 36, 110), rgb(30, 66, 170), rgb(70, 110, 214)],
                    smooth: 0.5,
                    f0: 0.04,
                    density: 0.3,
                    size: 0.42,
                    cells: 5,
                    raised: 0.2,
                    glow: 0.0,
                },
                511,
                false,
            )
        }),
        job("redstone_ore", BIG, Like("stone"), |n| {
            ore(
                n,
                Ore {
                    col: [rgb(110, 0, 0), rgb(196, 12, 10), rgb(255, 70, 56)],
                    smooth: 0.6,
                    f0: 0.04,
                    density: 0.3,
                    size: 0.42,
                    cells: 5,
                    raised: 0.22,
                    glow: 0.0,
                },
                513,
                false,
            )
        }),
        job("quartz_ore", BIG, Like("netherrack"), |n| {
            ore(
                n,
                Ore {
                    col: [rgb(196, 186, 176), rgb(232, 226, 218), rgb(252, 250, 246)],
                    smooth: 0.72,
                    f0: 0.045,
                    density: 0.32,
                    size: 0.4,
                    cells: 6,
                    raised: 0.28,
                    glow: 0.0,
                },
                515,
                true,
            )
        }),
        // Mineral blocks.
        job("iron_block", BIG, Color, |n| {
            metal_block(n, rgb(222, 222, 222), true, true)
        }),
        job("gold_block", BIG, Color, |n| {
            metal_block(n, rgb(250, 212, 72), false, false)
        }),
        job("diamond_block", BIG, Color, |n| {
            gem_block(
                n,
                rgb(40, 150, 150),
                rgb(98, 219, 214),
                rgb(220, 255, 252),
                0.17,
            )
        }),
        job("emerald_block", BIG, Color, |n| {
            gem_block(
                n,
                rgb(10, 110, 40),
                rgb(42, 203, 88),
                rgb(160, 250, 190),
                0.06,
            )
        }),
        job("lapis_block", BIG, Color, lapis_block),
        job("redstone_block", BIG, Color, |n| {
            crystal_block(n, rgb(110, 10, 4), rgb(222, 40, 20), 9, 0.55)
        }),
        job("coal_block", BIG, Color, |n| {
            crystal_block(n, rgb(10, 10, 10), rgb(48, 48, 50), 7, 0.4)
        }),
        job("obsidian", BIG, Color, obsidian),
        job("bedrock", BIG, Color, bedrock),
        job("netherrack", BIG, Color, netherrack),
        job("end_stone", BIG, Color, end_stone),
        job("glowstone", BIG, Color, glowstone),
        job("hardened_clay", BIG, Color, {
            let t = target("hardened_clay");
            move |n| terracotta(n, t, 399)
        }),
        // Smaller: foliage, decoration, coloured blocks.
        job("leaves_oak", SMALL, Luma, |n| leaves(n, 0, 601)),
        job("leaves_birch", SMALL, Luma, |n| leaves(n, 1, 603)),
        job("leaves_spruce", SMALL, Luma, |n| leaves(n, 2, 605)),
        job("leaves_jungle", SMALL, Luma, |n| leaves(n, 3, 607)),
        job("leaves_acacia", SMALL, Luma, |n| leaves(n, 0, 609)),
        job("leaves_big_oak", SMALL, Luma, |n| leaves(n, 0, 611)),
        // Glass keeps its own colours: clear, with a thin silvery bevel at the edges.
        job("glass", SMALL, Own, |n| glass(n, None)),
        job("glass_pane_top", TINY, Own, |n| pane_top(n, None)),
        job("bookshelf", SMALL, Color, |n| bookshelf(n, OAK)),
        job("hay_block_side", SMALL, Color, |n| hay(n, false)),
        job("hay_block_top", SMALL, Color, |n| hay(n, true)),
        job("pumpkin_side", SMALL, Color, |n| gourd(n, false, false)),
        job("pumpkin_top", SMALL, Color, |n| gourd(n, false, true)),
        job("melon_side", SMALL, Color, |n| gourd(n, true, false)),
        job("melon_top", SMALL, Color, |n| gourd(n, true, true)),
        job("cactus_side", SMALL, Color, |n| cactus(n, 0)),
        job("cactus_top", SMALL, Color, |n| cactus(n, 1)),
        job("cactus_bottom", SMALL, Color, |n| cactus(n, 2)),
        job("sponge", SMALL, Color, sponge),
        job("mycelium_side", SMALL, Like("dirt"), |n| earth_side(n, 3)),
        job("mycelium_top", SMALL, Color, |n| litter_top(n, true)),
        job("dirt_podzol_side", SMALL, Like("dirt"), |n| {
            earth_side(n, 4)
        }),
        job("dirt_podzol_top", SMALL, Color, |n| litter_top(n, false)),
        job("soul_sand", SMALL, Color, soul_sand),
    ];
    // Wood: planks, bark and log ends.
    for (kind, wood, s) in [
        ("oak", OAK, 701),
        ("spruce", SPRUCE, 711),
        ("birch", BIRCH, 721),
        ("jungle", JUNGLE, 731),
        ("acacia", ACACIA, 741),
        ("big_oak", DARK_OAK, 751),
    ] {
        j.push(job(&format!("planks_{kind}"), BIG, Color, move |n| {
            planks(n, wood, s)
        }));
        j.push(job(&format!("log_{kind}"), BIG, Color, move |n| {
            bark(n, wood, s + 1)
        }));
        j.push(job(&format!("log_{kind}_top"), BIG, Color, move |n| {
            log_top(n, wood, s + 2)
        }));
    }
    // Coloured wool and stained clay, each matched to its vanilla colour.
    for (i, c) in COLORS.iter().enumerate() {
        let wool_t = target(&format!("wool_colored_{c}"));
        let clay_t = target(&format!("hardened_clay_stained_{c}"));
        let s = 800 + i as u32 * 2;
        j.push(job(&format!("wool_colored_{c}"), SMALL, Color, move |n| {
            wool(n, wool_t, s)
        }));
        j.push(job(
            &format!("hardened_clay_stained_{c}"),
            SMALL,
            Color,
            move |n| terracotta(n, clay_t, s + 1),
        ));
        // Stained glass: tinted with the dye's own colour (vanilla's average), as made.
        let glass_t = target(&format!("glass_{c}"));
        j.push(job(&format!("glass_{c}"), SMALL, Own, move |n| {
            glass(n, Some(glass_t))
        }));
        j.push(job(&format!("glass_pane_top_{c}"), TINY, Own, move |n| {
            pane_top(n, Some(glass_t))
        }));
    }
    j
}

/// What the command line asks for.
#[derive(Debug, PartialEq)]
struct Args {
    /// The resource pack folder to make.
    out: PathBuf,
    /// The player's `1.8.9.jar`.
    game: PathBuf,
    /// Texture sizes are divided by this.
    divisor: usize,
    /// The textures to make (all of them without).
    only: Option<Vec<String>>,
}

const USAGE: &str = "usage: texgen <pack folder> <1.8.9.jar> [--scale 2|4|8|16] [--only stone,dirt]
  <pack folder>  the resource pack to make, for example \"Aero Realistic RT\"
  <1.8.9.jar>    your own game file, from the versions\\1.8.9 folder of .minecraft
  --scale        smaller textures: 2 makes half the size, 4 a quarter
  --only         make only the textures named";

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let (mut out, mut game) = (None, None);
    let mut divisor = 1;
    let mut only = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--scale" => {
                divisor = args
                    .next()
                    .and_then(|k| k.parse().ok())
                    .filter(|k| [1, 2, 4, 8, 16].contains(k))
                    .ok_or("--scale takes 1, 2, 4, 8 or 16")?;
            }
            "--only" => {
                let names = args.next().ok_or("--only takes names, like stone,dirt")?;
                only = Some(names.split(',').map(str::to_owned).collect());
            }
            _ if arg.starts_with("--") => return Err(format!("unknown option {arg}\n{USAGE}")),
            _ if out.is_none() => out = Some(PathBuf::from(arg)),
            _ if game.is_none() => game = Some(PathBuf::from(arg)),
            _ => return Err(format!("one argument too many: {arg}\n{USAGE}")),
        }
    }
    match (out, game) {
        (Some(out), Some(game)) => Ok(Args {
            out,
            game,
            divisor,
            only,
        }),
        _ => Err(USAGE.to_owned()),
    }
}

/// The pack's own README.
fn readme(divisor: usize) -> String {
    format!(
        "Aero Realistic RT
=================

Realistic block textures, {}x for the common blocks (stone, dirt, grass, sand, wood, ores,
bricks, sandstone, quartz and more) and {}x for leaves, wool, stained clay, glass and decoration.

Glass is clear: plain glass is see-through with a thin bevelled edge, and stained glass is a
light tint of its dye color.

Every texture was generated from noise for this pack; none is a game texture. Animated and complex
blocks (water, lava, furnaces, crafting tables, TNT and so on) keep the game's own look.

Ray tracing
-----------
Each texture comes with a normal map (_n.png) and a specular map (_s.png) in the LabPBR format.
Aero Client's Ray Traced Shaders read them: bumpy stone, reflections on polished blocks, metallic
iron and gold. Without Ray Traced Shaders the maps are not used and cost nothing.

How to use
----------
Options > Resource Packs: move \"Aero Realistic RT\" to the selected list. For the full effect, also
turn on Ray Traced Shaders in the mod menu (Right Shift) and restart the game.
",
        BIG / divisor,
        SMALL / divisor
    )
}

/// The pack's `pack.mcmeta`.
fn mcmeta(divisor: usize) -> String {
    format!(
        "{{\n  \"pack\": {{\n    \"pack_format\": 1,\n    \"description\": \"Realistic {}x \\u00a77| PBR for Ray Traced\"\n  }}\n}}\n",
        BIG / divisor
    )
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let Args {
        out,
        game,
        divisor,
        only,
    } = parse_args(std::env::args().skip(1))?;
    let avg = std::fs::File::open(&game)
        .map_err(|e| e.to_string())
        .and_then(|file| averages::read(std::io::BufReader::new(file)))
        .map_err(|e| format!("can't use {}: {e}", game.display()))?;
    let mut jobs = jobs(&avg);
    if let Some(job) = jobs.iter().find(|job| !avg.contains_key(&job.name)) {
        return Err(format!(
            "{} has no block texture named {}: it is not the game file of Minecraft 1.8.9",
            game.display(),
            job.name
        ));
    }
    if let Some(only) = &only {
        if let Some(name) = only
            .iter()
            .find(|name| !jobs.iter().any(|j| j.name == **name))
        {
            return Err(format!("--only: there is no texture named {name}"));
        }
    }

    let blocks = out.join("assets/minecraft/textures/blocks");
    std::fs::create_dir_all(&blocks)
        .map_err(|e| format!("can't make {}: {e}", blocks.display()))?;
    let start = Instant::now();

    // The corrections other textures borrow, measured on a half-size render of their owner.
    let direct = |job: &Job| match (avg.get(&job.name), job.tint) {
        (Some(&c), Tint::Color) => Calibrate::Color(c, STRENGTH),
        (Some(&c), Tint::Luma) => Calibrate::Luma(c, STRENGTH),
        _ => Calibrate::None,
    };
    let mut bases: Vec<&'static str> = jobs
        .iter()
        .filter_map(|j| match j.tint {
            Tint::Like(base) => Some(base),
            _ => None,
        })
        .collect();
    bases.sort();
    bases.dedup();
    let borrowed: HashMap<&'static str, [f32; 3]> = bases
        .par_iter()
        .map(|&base| {
            let owner = jobs
                .iter()
                .find(|j| j.name == base)
                .expect("a Like() names a texture in the list");
            let mat = (owner.make)((owner.size / divisor / 2).max(16));
            (base, tex::ratio(&mat, direct(owner)))
        })
        .collect();

    if let Some(only) = &only {
        jobs.retain(|j| only.contains(&j.name));
    }
    // Largest first, so the long ones don't finish last on one thread.
    jobs.sort_by_key(|j| std::cmp::Reverse(j.size));

    let done = AtomicUsize::new(0);
    // The first texture that could not be written (a full disk).
    let failed = Mutex::new(None);
    let total = jobs.len();
    jobs.par_iter().for_each(|job| {
        let t = Instant::now();
        let n = (job.size / divisor).max(16);
        let mat = (job.make)(n);
        let calibrate = match job.tint {
            Tint::Like(base) => Calibrate::Ratio(borrowed[base]),
            _ => direct(job),
        };
        if let Err(error) = tex::write(&blocks, &job.name, &mat, calibrate) {
            failed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert(format!("can't write the texture {}: {error}", job.name));
            return;
        }
        let k = done.fetch_add(1, Ordering::Relaxed) + 1;
        eprintln!(
            "[{k:3}/{total}] {:<32} {n:4}px  {:5.2} s",
            job.name,
            t.elapsed().as_secs_f32()
        );
    });

    if let Some(error) = failed.into_inner().unwrap_or_else(PoisonError::into_inner) {
        return Err(error);
    }
    for (name, text) in [
        ("pack.mcmeta", mcmeta(divisor)),
        ("README.txt", readme(divisor)),
    ] {
        std::fs::write(out.join(name), text).map_err(|e| format!("can't write {name}: {e}"))?;
    }

    // The icon: a grass block side, scaled down.
    let side = blocks.join("grass_side.png");
    if let Ok(img) = image::open(&side) {
        let icon = image::imageops::resize(
            &img.to_rgb8(),
            128,
            128,
            image::imageops::FilterType::Lanczos3,
        );
        icon.save(out.join("pack.png"))
            .map_err(|e| format!("can't write pack.png: {e}"))?;
    }
    eprintln!("{total} textures in {:.1} s", start.elapsed().as_secs_f32());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(|a| (*a).to_owned()))
    }

    #[test]
    fn the_command_line_says_what_is_wrong_with_it() {
        assert_eq!(
            parse(&["pack", "1.8.9.jar", "--scale", "4", "--only", "stone,dirt"]),
            Ok(Args {
                out: PathBuf::from("pack"),
                game: PathBuf::from("1.8.9.jar"),
                divisor: 4,
                only: Some(vec!["stone".to_owned(), "dirt".to_owned()]),
            })
        );
        assert_eq!(parse(&["pack", "1.8.9.jar"]).map(|a| a.divisor), Ok(1));
        for bad in [
            &["pack"][..],
            &["pack", "jar", "more"],
            &["pack", "jar", "--scale", "3"],
            &["pack", "jar", "--scale"],
            &["pack", "jar", "--only"],
            &["pack", "jar", "--fast"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    /// No texture is made twice, and one that borrows another's correction names one in the list.
    #[test]
    fn the_textures_are_named_once_and_borrow_from_each_other() {
        let jobs = jobs(&HashMap::new());
        let names: std::collections::HashSet<&str> = jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(names.len(), jobs.len());
        for job in &jobs {
            if let Tint::Like(base) = job.tint {
                assert!(names.contains(base), "{} borrows from {base}", job.name);
            }
            assert!(job.size.is_power_of_two());
        }
    }

    #[test]
    fn the_pack_texts_name_the_size_that_was_made() {
        assert!(mcmeta(1).contains("Realistic 1024x \\u00a77| PBR"));
        assert!(mcmeta(4).contains("Realistic 256x"));
        assert!(
            readme(2).contains("512x for the common blocks")
                && readme(2).contains("256x for leaves")
        );
    }
}

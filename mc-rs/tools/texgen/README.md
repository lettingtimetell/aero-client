# Aero Realistic RT: a texture pack for the ray traced shaders

`texgen` is a small program that makes a resource pack called "Aero Realistic RT". You run it once
on your own PC, and it writes a normal Minecraft 1.8.9 resource pack.

**What it makes:** 174 block textures (stone, dirt, grass, sand, wood, ores, bricks, sandstone,
quartz, glass, leaves, wool and more), 1024 x 1024 pixels for the common blocks and 512 x 512 for
most others. Each has a normal map and a specular map in the LabPBR format, which Aero Client's Ray
Traced Shaders read: stone gets bumps that catch the light, polished blocks reflect, and iron and
gold look like metal. Animated blocks and blocks with detailed pictures on them (water, lava,
furnaces, crafting tables, TNT) keep the game's own look.

**Where the textures come from:** they are drawn from noise and formulas, and none is a game
texture. The program only takes one average color per block from your own copy of Minecraft, so that
the world keeps its colors. That is why it asks for your game file.

## It is heavy

This pack is for a strong PC. If full size is too much for yours, make smaller textures with
`--scale`. Half size is a good choice: the game reads the maps of the full-size pack at half their
size anyway, so only the colors are finer at full size.

| Option | Common blocks | On the disk | Memory while the game loads | Video memory while you play |
|---|---|---|---|---|
| none | 1024 x 1024 | 246 MB | 8 GB | 3 GB |
| `--scale 2` | 512 x 512 | 78 MB | 2 GB | 1.9 GB |
| `--scale 4` | 256 x 256 | 23 MB | 1 GB | 1.3 GB |

The last two columns are for the whole game with Ray Traced Shaders at 1920 x 1080. Without this
texture pack it uses 0.6 GB of memory and 0.7 GB of video memory. At full size the game also takes a
few seconds longer to load.

## How to make it

You need [Rust](https://rustup.rs), a copy of this repository, and Minecraft 1.8.9 installed with
the official launcher and started once.

Open a terminal in the repository's folder.

Windows (PowerShell):

```powershell
cargo run --release --locked --manifest-path mc-rs/tools/texgen/Cargo.toml -- "Aero Realistic RT" "$env:APPDATA\.minecraft\versions\1.8.9\1.8.9.jar"
```

Linux:

```sh
cargo run --release --locked --manifest-path mc-rs/tools/texgen/Cargo.toml -- "Aero Realistic RT" ~/.minecraft/versions/1.8.9/1.8.9.jar
```

The first name is the folder to make, the second is your game file. For smaller textures add
`--scale 2` or `--scale 4` at the end. The first time it takes a minute or two, most of it to build
the program. It uses the whole processor.

Then:

1. In the game, open Options > Resource Packs and click "Open resource pack folder".
2. Move the "Aero Realistic RT" folder there.
3. Select it in the game, turn on Ray Traced Shaders in the mod menu (Right Shift), and restart the
   game.

Without Ray Traced Shaders the pack works like any other: the maps are not read and cost nothing.

## Making one texture again

`--only stone,dirt` makes just the textures named, which is quick when you change a recipe in
`src/recipes.rs`.

# Aero Client

A Minecraft 1.8.9 and 1.7.10 PvP client written in Rust: a native, multiplayer-only port of the
1.8.9 client (protocol 47) that joins unmodified 1.8.9 servers, with a built-in mod menu and a
1.7.10 mode (protocol 5, picked on the title screen) for unmodified 1.7.10 servers. In the code it
is called **mc-rs**.

> **Experimental.** Aero Client aims to behave exactly like the original Minecraft 1.8.9 client,
> and in 1.7.10 mode like the original 1.7.10 client. Parity tests check much of it, but we can't
> guarantee that it matches in every case.
> Servers decide which clients and mods they allow, and some check how clients behave: use your
> own discretion when you play on servers with it. You do so at your own risk, and we are not
> responsible for bans or any other action a server takes against your account.

> Not an official Minecraft product. Not approved by or associated with Mojang or Microsoft.
> This repository contains no Minecraft game files and no Minecraft Java source code. Building,
> testing and playing need your own Minecraft: Java Edition account and its 1.8.9 files.

## Download

Aero Client is in beta. Get it from **[aero-client.com](https://aero-client.com)** or from this
repository's [releases](https://github.com/lettingtimetell/aero-client/releases), in one of two
forms:

- `Aero-Client-Setup.exe`, the installer: installs Aero Client for your Windows account, in a
  folder you can choose, with shortcuts on the desktop and in the Start menu, and needs no
  administrator rights;
- `Aero-Client-Portable.zip`, the portable version: unpack it into any folder and double-click
  `Aero Client`.

You need Windows 10 or 11 (64-bit) and a Microsoft account that owns Minecraft: Java Edition.
Start version 1.8.9 once from the official Minecraft Launcher, so that its files are on your PC
(1.7.10 mode uses the same ones), then sign in on Aero Client's Accounts screen.

## Features

- A wgpu + winit renderer with pipelined frame submission, built with profile-guided
  optimisation (PGO), on Vulkan or DirectX 12 (Video Settings > Graphics API; Auto picks by the
  graphics card's maker, and on NVIDIA picks DirectX 12 for a start in borderless fullscreen
  without VSync, which skips the desktop compositor there; DirectX 12 keeps its compiled shaders
  in the game folder, so only its first start compiles them)
- Behaviour checked against the original client by parity tests: maths, physics, lighting, the
  wire format and rendering
- A 1.7.10 mode: a "1.7.10 | 1.8.9" switch on the title screen (and in the mod menu) picks the
  version for the next server you join (1.8.9 is the default); in 1.7.10 mode movement, hits,
  block placement, screens and packets follow the original 1.7.10 client, checked against
  recordings of it
- A mod menu on Right Shift (rebindable): a wheel of categories, with the mods and their settings
  side by side in clear glass, profiles, pins, and a search that knows what people call things. It
  lists 63 mods: FPS, keystrokes, zoom, crosshair, hitboxes, nametags, markers and more
- 60 TPS PvP Mode (mod menu, PvP; on by default): on a server that offers it, the players
  of a fight can play in a 60 TPS group, where their movement, clicks, swings and item use run 60
  times a second instead of 20 and they see each other move 60 times a second; the rest of the
  world stays at 20 ticks a second. Movement and knockback were measured against the original
  game: what has to match comes out within 1%. On other servers nothing changes, in 1.7.10 mode
  the game always runs at 20 ticks a second, F3 shows the mode, and replays record a 60 TPS fight
  at 60 ticks a second
- Five small fixes that are always on: Slim Arm Fix (slim arms hang from the shoulder like classic
  arms, and a held item sits in the middle of the hand), XP Orb Fix (XP orbs fly to the middle of
  the body instead of into the face; only what you see changes), Safe Chat Links (pointing at a
  link or command in chat or a book shows what a click does), Aim Delay Fix (in 1.8.9 mode, clicks
  and the block outline go where the crosshair points; vanilla aims them where you looked on the
  last game tick, a tick behind a fast turn) and Modern Keybinds (movement keys that you still hold
  work again as soon as a screen closes, as in Minecraft 1.13 and later)
- Quick Respawn (mod menu, Interface; on by default): Respawn works the moment you die
- HitFix (mod menu, PvP; on by default; 1.7.10 mode only): what the server sends is
  applied every frame, as 1.8.9 does, instead of once a tick as in vanilla 1.7.10, so hits,
  health and blocks show sooner. A server can switch it off for its connection. Off is vanilla
  1.7.10's timing
- Saturation (a part of Interface > Vanilla HUD; the hunger bar shows your saturation in yellow)
  and Pot Counter (HUD; the Instant Health potions you carry), off until you switch them on, and a
  key that hides or shows the chat (Chat & Replay > Chat > Hide/show key), not set until you pick
  one
- Bed Wars (HUD), off until you switch it on: Build Height shows how many blocks you can still
  stack before the map's build limit and draws the top layer you can build on darker (the limits
  of 183 maps are built in; Custom height covers other maps and servers), and Bed Wars Resources
  adds up the iron, gold, diamonds and emeralds you carry
- Item Renderer: your resource packs' custom item textures (textures chosen by an item's name,
  damage, enchantments or other data), held items drawn without the hairline cracks along their
  edges, and optionally the enchantment glint on heads, chests and banners
- Optional graphics, each zero-cost when off: TAA/FXAA anti-aliasing, screen-space ambient
  occlusion, anisotropic filtering, per-pixel motion blur, menu blur, volumetric clouds and
  built-in shader effects
- Two helpers for slow PCs, parts of Image Quality (mod menu, Graphics) and off until you switch
  them on: Entity Distance sets how far players, and how far mobs and items, are shown, and 3D
  Resolution draws the world smaller than the window (75%, 67% or 50% of its width and height) and
  stretches it, while menus, the HUD, your hand and name tags stay sharp
- Ray Traced Shaders (mod menu, Graphics > Shaders > Ray Traced; off until you switch it on):
  hardware ray tracing. Torches, lamps and lava light the world in color with real shadows; wet
  streets, puddles, metal and water mirror it; by day there is a warm sun, blue shade and light that
  falls into rooms through the windows; rain, snow and lightning follow the biome. Five presets go
  from Performance to Path traced, in replays and exported videos too. It shows the LabPBR normal
  and specular maps of your resource packs, and works without any. It needs a graphics card with ray
  tracing, Vulkan as the Graphics API and a restart after you switch it on, and costs a lot of GPU
  time: for screenshots, replays and exploring more than for PvP
- Voice Chat (mod menu, Chat & Replay; off until you switch it on): on servers that run
  the [AeroVoice plugin](https://github.com/lettingtimetell/aero-voice) you hear the players near
  you, quieter with distance and from the right direction, with the echo of the room and muffled by
  walls, and groups hear each other from anywhere. At first you only listen and your microphone
  stays off; to talk, set "Talk with" (Muted by default) to push to talk, a toggle key or voice
  activation. There is a volume for every player, your choice of microphone and output, and, if
  you like, the same echo and walls for the game's own sounds. The server decides who may hear whom.
  That you agreed to be heard is kept for your Windows user, beside your accounts and never in the
  game folder, so nobody else's game folder can agree for you
- Particle settings: every kind of particle can be switched off or scaled (Video Settings >
  Particle Settings..., or the mod menu's Particles), and a kind that is off is never created
- Replays: record a session, with your voice and the voices you hear in Voice Chat (or only yours,
  or none), play it back, and export it as an MP4 video, where each person can have an audio track
  or a sound file of their own; the replay browser shows your recordings by folder and sorts them
  by date, name, server, length, size and more; a replay shows the recorded player's CPS,
  keystrokes, FPS, reach and Toggle Sprint; a clip of a 1.8.9 game starts from a saved state of
  the world, and a full replay of a 1.8.9 game saves a state about once a minute, so a jump far
  into it starts close by. A replay file also holds the address of the server you played on: keep
  that in mind when you share one
- Seven animated title scenes (mod menu, Interface > Aero Title Screen > Menu scene), and a
  now-playing widget for the music playing on your PC
- Resource packs change while you play: the game goes on while a new pack loads, then everything
  changes at once. Packs that keep the game from starting are switched off, and it starts without
  them
- Sound on the output device you choose (Options > Music & Sounds > Device): it moves there at
  once, and while that device is unplugged the game plays on the default one and goes back when
  it returns (on Linux, where PipeWire or PulseAudio runs, the desktop's sound settings choose)
- Discord Rich Presence, always on: while the Discord app runs on your PC, your profile shows that
  you play Aero Client, whether you are in the menus, in game or watching a replay (never the
  server or your player name), for how long, and a button to aero-client.com. The client tells this
  to that app only. It has no switch in the client: your activity settings in that app decide who
  sees it, or whether anybody does
- A lower frame rate while the game window is in the background or minimized, to save CPU, and on
  Windows a priority one step above that of ordinary programs while it is in front
- Memory Limit (Video Settings; on Auto unless you pick a size or Off): if a fault ever makes
  the game's memory grow without end, the game says so, leaves the world as Disconnect does (a
  replay being recorded is kept) and tells you why, and on Windows a cap that the system
  enforces keeps it from filling up the PC. Auto goes by the PC's memory and stays well above
  the largest worlds measured
- Limits on what a server, a resource pack, a shared replay or profile, or another player's item
  can take up, so that broken or hostile data doesn't freeze or crash the game or fill its memory
- Its own Microsoft sign-in (see [Signing in](#signing-in))
- Tells servers that it is Aero Client: when it joins a server it sends the client brand `Aero`
  where vanilla sends `vanilla`
- On Hypixel only, while Build Height or Bed Wars Resources needs to know the game and map:
  answers Hypixel's Mod API greeting (`hypixel:hello`) with one `hypixel:register` message
  asking for the player's location; never on other servers, in 1.7.10 mode or in replays
- On a server that announces the `AERO|TPS` channel (one that offers 60 TPS PvP Mode): registers
  the channel and answers with the version of the mode it speaks and whether the switch is on
  (also when it is off); in a 60 TPS group it confirms each switch between 20 and 60 ticks a
  second and once a second says how many movement packets it has sent. A server that doesn't
  announce the channel gets none of it, and nothing is sent in 1.7.10 mode or in replays
- In 1.7.10 mode, on a server that sends a HitFix check (a plugin message on `HitFixcheck`):
  answers at once on `HitFixYes` with the same bytes, with HitFix on or off. A server that
  doesn't send the check gets nothing, and nothing is sent in 1.8.9 mode or in replays
- While Voice Chat is on, on a server that announces the `aero:voice` channel (one that runs the
  AeroVoice plugin): registers the channel, says which version of the voice protocol it speaks,
  whether it will try UDP and whether you have muted your microphone or everybody else, and sends
  what you do with groups. A small packet without sound every few seconds keeps the UDP connection
  open. Your voice is sent only once you have chosen how to talk and agreed, when it asks, that
  others may hear and record you, and then only while you talk: over UDP to the server (or to an
  address that the server names), encrypted with keys that came over the game's connection, or
  inside that connection where UDP is blocked. With Voice Chat off nothing of it is sent, and one
  line in your own chat says when a server offers voice chat (an option of the mod turns that
  off). A server that doesn't announce the channel gets nothing, and nothing is sent in replays
- An update check against this repository's releases for the downloaded client (installed or
  portable), each time it starts and whenever the player clicks Check now; with a signing key
  compiled in, it downloads, verifies and installs signed updates

## Status

- **Experimental** (see the notice above). With a mod off, or a setting at its vanilla default,
  the client is meant to behave exactly like vanilla 1.8.9, or in 1.7.10 mode like vanilla 1.7.10
  (some looks and sounds stay 1.8.9's). A few client features are on by default and can each be
  switched off: a lower frame rate in the background, Borderless Fullscreen, the Memory Limit
  (above; it leaves a world only when the game takes far more memory than it should), 60 TPS PvP
  Mode (it changes nothing on servers that don't offer it), Quick Respawn, HitFix (1.7.10
  mode only; off applies what the server sends once a tick, as vanilla 1.7.10), Centered Inventory
  (the inventory stays centred when potion effects are listed beside it), Item Renderer (the held
  item's sealed edges and resource packs' custom item textures), 1.7 Animations (1.7's block-hit,
  held item positions and poses; its "Using items stops mining" lets go of attack for you when you
  block, draw a bow, eat or drink while mining, and presses it again afterwards, sending what a
  player who does that by hand sends), a small "Aero Client" logo in the corner of inventory
  screens, and three chat settings (chat kept between servers, a 1,000-line history, shadows under
  chat symbols). A new player also starts with VSync off and Max Framerate at Unlimited, where
  vanilla starts with VSync on and 120 FPS, and on graphics built into the processor with a render
  distance of 8 chunks and Fast clouds, where vanilla has 12 and Fancy; a player with saved
  settings keeps their own choices, 1.7 Animations included. Eighteen differences have no switch:
  the five small fixes above (Aim Delay Fix and Modern Keybinds change how your input is read, the
  others only what you see); Discord Rich Presence (above); the client brand above; the answer
  to a server that offers 60 TPS PvP Mode (above), sent with the mode switched off too; in 1.7.10
  mode, the answer to a server's HitFix check (above), sent with HitFix off too; chat you type can
  be up to 256 characters (vanilla allows 100; a server that really runs 1.8 or 1.7.10 disconnects
  you for a longer message); the Aero title screen; the F5 camera passes through cobwebs; a held
  item stays up, and a sword's block stays drawn, while only the item's durability changes
  (vanilla lowers it and raises it again); the GUI scale follows your monitor's height, so that a
  setting looks as it does at 1080p; the Options screen has no Snooper Settings (the client sends
  no usage data); in a world, the options pages with lists (Video Settings, Resource Packs,
  Language, Controls, Accounts) show the game through them, where vanilla draws its dirt
  background; the vignette darkens and clears at the pace vanilla has at 60 FPS, whatever the
  frame rate (vanilla's pace follows the frame rate); and in 1.7.10 mode each packet leaves at
  once, as in 1.8.9, where vanilla 1.7.10 lets a small packet wait while an earlier one is
  unacknowledged (Nagle's algorithm). A new player's server list starts with one entry, Mega
  Skywars (`megaskywars.com`, a server run by the project's publisher), which can be edited or
  removed like any other, and the Aero title screen has a Discord button that opens the project's
  Discord invite in your browser.
- **Windows x86_64** is the only platform with releases. The client also builds and runs on
  x86_64 Linux, so far tried under WSLg with a software renderer and on one Linux PC;
  `mc-rs/packaging/linux/build-aero.sh` packs it (`--glibc=2.28` links it for older
  distributions), with video export through ffmpeg, Now Playing through MPRIS, desktop audio
  capture through PulseAudio or PipeWire, and self-update, none of them released yet. The macOS
  packaging scripts have never been run.
- Releases are built on a maintainer's PC with `package-aero-client.ps1` (a PGO build) and signed
  for the in-client updater; see CONTRIBUTING.md, "Packaging". CI (`.github/workflows/ci.yml`)
  runs only when started by hand; see CONTRIBUTING.md, "CI".

## Quick start (Windows)

Everything else (prerequisites, tests, the rules for pull requests, packaging, troubleshooting) is
in **[CONTRIBUTING.md](CONTRIBUTING.md)**.

```powershell
# Once: copy your own Minecraft 1.8.9 files to where builds and tests look for them
.\setup-vanilla-files.ps1

# Build the optimised client from the current code and install it (about 25 minutes)
.\install-mc-rs.ps1

# Play
.\launch-mc-rs.ps1          # or double-click launch-mc-rs.cmd
```

For development: `cd mc-rs`, then `cargo build -p mc-client` (an unoptimised build) and
`cargo test -p <crate>`.

## Signing in

You sign in inside the client, with the Microsoft account that owns Minecraft: Java Edition. On
the title screen, click the account corner at the top right ("Not signed in"), or open
Options > Accounts..., then **Add account** and **Sign in with Microsoft**. The client shows a
code; you enter it on Microsoft's own page in your browser, and the client checks that the
account owns the game. Your password never passes through the client.

The sign-in is kept for your Windows user on this PC (sealed with Windows DPAPI in the per-user
config folder, never in the game folder that players copy and share), so the next start is
already signed in. The Accounts screen adds, switches and removes accounts; removing one deletes
its saved sign-in.

Nothing in this repository reads another program's accounts or tokens: `launch-mc-rs.ps1`, and the
downloaded client when it starts itself, only find the Minecraft 1.8.9 game files. Like the
vanilla client, the client also accepts a session that a launcher passes on its command line
(`--username`, `--uuid`, `--accessToken`, the way the official launcher starts 1.8.9); the
Accounts screen lists it as "From the launcher".

The Microsoft sign-in works only in builds made with an Azure application (client) ID that
Minecraft's services accept, compiled in from `AERO_MSA_CLIENT_ID` (CONTRIBUTING.md, "Sign-in").

## Repository layout

| Path | What it is |
|---|---|
| `mc-rs/` | The Rust workspace (`Cargo.toml`, `Cargo.lock`, the crates in `mc-rs/crates/`) |
| `setup-vanilla-files.ps1` | Copies your Minecraft 1.8.9 files into the git-ignored `MCP-919-main/jars/` |
| `install-mc-rs.ps1` | PGO build of the current code, installed as `mc-rs/target/release/mc-client.exe` |
| `launch-mc-rs.ps1`, `launch-mc-rs.cmd` | Starts the installed client |
| `package-aero-client.ps1` | Builds `release/Aero Client.zip`, the portable client for other players |
| `mc-rs/packaging/` | Templates for that zip, its licence-notice generator, the payload check, the Linux archive script, and the generic Windows/Linux/macOS packaging scripts |
| `mc-rs/vendor/wgpu-hal/` | The graphics library's hardware layer, wgpu-hal 30.0.0, with four patches (`AERO-PATCH.md` there); cargo uses it in place of the crates.io copy |
| `mc-rs/tools/texgen/` | A small program that makes a texture pack with normal and specular maps for the ray traced shader pack; its README says how |
| `mc-rs/tools/title-scenes/` | The programs (Python, Blender and one shader) that made the models and the baked light of four title scenes; the comment at the top of the main ones says how they run |
| `mc-rs/optimization/` | The ms/frame benchmark tool (`quick_ab.py`), the PGO training inputs and the benchmark fixtures the tests replay |
| `parity/wire/` | Packets as the real 1.8.9 client (serverbound) and the real 1.7.10 client write them, read by the wire tests of `mc-parity`, `mc-protocol` and `mc-client` |

### Crates

| Crate | Role |
|---|---|
| `mc-client` | The game binary: config, sign-in, menus, session lifecycle, mods |
| `mc-render` | wgpu renderer: window shell, terrain mesher, entities, particles, sky, post effects |
| `mc-ui` | Font rendering, widgets, screens and container UIs |
| `mc-world` | Client world: chunk storage, block access, lighting, entity arena |
| `mc-physics` | Player physics, collision and client-side prediction, at 20 or 60 ticks a second |
| `mc-protocol` | Protocol 47 (1.8.9) and protocol 5 (1.7.10) packets, codec, encryption and compression |
| `mc-version` | The Minecraft version a connection plays: 1.8.9 (the default) or 1.7.10 |
| `mc-zlib` | Deflate that writes the same bytes as Java's `Deflater` (zlib, built from source) |
| `mc-assets` | Asset index, resource packs, block models, blockstates, texture atlas, custom item textures |
| `mc-audio` | Positional audio and music, on the system's default output device or one the player chooses |
| `mc-voice` | Voice chat for servers with the AeroVoice plugin: protocol, encrypted UDP, Opus, microphone, mixing, echo and walls |
| `mc-auth` | Microsoft-account authentication, the server-join handshake, and profile textures read the way vanilla reads them |
| `mc-data` | Static game tables: blocks, items, entities, biomes, potions |
| `mc-math` | Vectors, AABBs and bit-exact `MathHelper` arithmetic |
| `mc-nbt` | NBT read/write with Java `DataInput` semantics |
| `mc-mods` | Mod framework: catalog, options, settings store, HUD layout |
| `mc-media` | Now-playing information and media controls from the Windows media session (on Linux, from MPRIS players over D-Bus) |
| `mc-discord` | Discord Rich Presence through the local pipe of the Discord app |
| `mc-replay` | Replay files: the recording container, its writer and reader, clips and the replay library |
| `mc-video` | Video and audio encoding for replay exports (H.264/H.265 and AAC in MP4; on Linux through ffmpeg) |
| `mc-parity` | Vanilla parity harness and the session recorder: capture, replay and diff |
| `mc-update` | Update check, download, verification (SHA-256 and an Ed25519 signature) and staged install of the portable client (and of the Linux archive) |
| `mc-shell` | Windows helpers for the packaged client (dialogs, the SRV lookup through Windows' DNS client), their Linux counterparts (the SRV lookup asks the name servers in `/etc/resolv.conf`), and `aero-start`, the package's `Aero Client.exe` |
| `mc-core` | Shared conventions: tracing setup, profiling scopes |

## Reporting security problems

Please don't report a security problem in a public issue. Use **Report a vulnerability** on this
repository's **Security** tab (GitHub's private vulnerability reporting), and include:

- what an attacker controls: a server you join, a file someone shares (a replay, a resource
  pack, a settings file), a release download, or something else;
- the steps or a file that show the problem, and the commit or version you tested;
- what happens: a crash or hang, a file written or read outside where it belongs, a program
  started, a token or other secret exposed, or an update accepted that should have been refused.

A client that merely behaves unlike vanilla is an ordinary bug: open an issue for it.

## License

Copyright (C) 2026 pvps and contributors.

Ray Traced Shaders and the design of the mod menu are based on work by
[vandor-ui](https://github.com/vandor-ui).

Aero Client is free software: you can redistribute it and/or modify it under the terms of the
GNU General Public License as published by the Free Software Foundation, either version 3 of the
License, or (at your option) any later version (`GPL-3.0-or-later`). The full text of version 3
is in [LICENSE](LICENSE).

Aero Client is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without
even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU
General Public License for more details.

### Third-party content

- The Inter typeface in `mc-rs/crates/mc-ui/assets/fonts/inter/`, embedded in the client for the
  title screen: SIL Open Font License 1.1 (`OFL.txt` and `LICENSE-Inter-4.1.txt` in that folder).
- Code that follows published code whose licence asks for its notice keeps that notice next to
  it: the logarithm in `mc-rs/crates/mc-math/src/math_helper.rs`, the ambient occlusion
  shader's horizon search (`NOTICE-ambient-occlusion.txt` beside
  `mc-rs/crates/mc-render/src/post/ao.wgsl`, MIT), and the JSON reader and type adapters that
  read profile textures (`json.rs` and `adapters.rs` in `mc-rs/crates/mc-auth/src/textures/`,
  translated from Gson 2.2.4, Apache-2.0).
- wgpu-hal 30.0.0 in `mc-rs/vendor/wgpu-hal/`: MIT OR Apache-2.0 (`LICENSE.MIT` and
  `LICENSE.APACHE` in that folder). It is the crates.io release with four patches: one new file,
  `src/dx12/shader_disk_cache.rs`, and changes in `src/dx12/mod.rs`, `src/dx12/device.rs`,
  `src/dx12/shader_compilation.rs`, `src/dx12/command.rs`, `src/dx12/adapter.rs`,
  `src/vulkan/command.rs`, `src/vulkan/mod.rs`, `src/vulkan/device.rs` and
  `src/vulkan/adapter.rs`, each marked `Aero Client patch`; `AERO-PATCH.md` in that folder says
  what the patches do and why.
- The other Rust dependencies listed in `mc-rs/Cargo.lock` are downloaded by cargo, each under its
  own licence; every one is compatible with GPL-3.0-or-later. The portable zip carries their
  licence and notice texts, and the ones above, in `app\licenses\THIRD-PARTY-NOTICES.txt`; the GPL
  text itself is `app\LICENSE.txt`.

## Not in this repository

- Minecraft game files (the 1.8.9 jar, textures, sounds) and the decompiled Minecraft Java source
  (the local reference workspace the port was developed against).
- The Java reference generators that captured vanilla behaviour. The data they produced is
  committed, so building and testing need no Java.
- Build outputs, benchmark run archives, screenshots and personal settings.
- Development notes: plans, work logs, research notes and benchmark reports.

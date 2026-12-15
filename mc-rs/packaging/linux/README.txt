AERO CLIENT FOR LINUX (@VERSION@)
=============================

A Minecraft 1.8.9 and 1.7.10 PvP client. You need your own copy of Minecraft Java Edition.

This is the first Linux version of Aero Client. It is newer and less tested than the Windows
one.
@TEST@
@TEST@
@TEST@THIS IS A TEST BUILD (TEST 5)
@TEST@-----------------------------
@TEST@Test 5 is Aero Client 1.1.3 for Linux. Items 1 to 4 answer your report on test 3; test 4
@TEST@had them first, so if you already told us how test 4 did on them, you don't need to answer
@TEST@them again. Item 5 is what's new since test 4.
@TEST@
@TEST@  1. Menu text. The mod menu and Aero's other menus (the title screen's labels, the replay
@TEST@     screens, Now Playing's Aero style) no longer use the Minecraft font. They use the
@TEST@     first of Segoe UI, Selawik, Noto Sans and Open Sans that your computer has, or else
@TEST@     your desktop's own sans-serif font (the one fontconfig picks). The log names it, in a
@TEST@     line "menu font" with the font's family and files.
@TEST@     Tell us: does the mod menu's text look like your desktop's text, is it sharp, and
@TEST@     which family the "menu font" line names.
@TEST@  2. Blurry menus. Item 1 was one cause: the Minecraft font, stretched by an uneven
@TEST@     factor. The other is the size the game draws its screens at: it follows your
@TEST@     monitor's height. In full screen on a monitor 1440 pixels high, GUI Scale "Extra
@TEST@     Large" (the default) makes each pixel of the game's screens 5.33 screen pixels wide,
@TEST@     which softens their edges a little; "Large" makes it exactly 4, which is sharp.
@TEST@     Windows does the same. The log now also has a line "window scale factor" with your
@TEST@     desktop's scale for the window and the window's size.
@TEST@     Tell us: is anything still blurry, and where (the mod menu, the title screen, or the
@TEST@     game's own screens such as Options or the inventory); whether GUI Scale "Large"
@TEST@     (Options > Video Settings) makes it sharp; your desktop's display scale (in KDE:
@TEST@     System Settings > Display & Monitor > Scale, for example 100% or 125%); and the
@TEST@     "window scale factor" lines of game/logs/latest-launch.log.
@TEST@  3. Now Playing covers. A cover that the player gives as a web address (most streaming
@TEST@     apps and browsers do) now shows: Aero Client downloads the picture from that address
@TEST@     (https only, at most 4 MB, without cookies or account details) and keeps it in memory
@TEST@     while the game runs. "Online covers" in Now Playing's settings turns the downloads
@TEST@     off. Covers that the player keeps on your computer show either way.
@TEST@     Tell us: which player you used, whether its cover shows, and if it doesn't, what the
@TEST@     log's line "a cover download from ... failed" says.
@TEST@  4. The crash with exit code 255 ("the GPU device was lost"). The log doesn't say why
@TEST@     the graphics card's device was lost, so nothing is fixed for it yet. Since test 4 the
@TEST@     game records more: the crash report (in game/crash-reports) gets a part "GPU device
@TEST@     lost" with how long the game ran, the present mode, and what happened to the window
@TEST@     (resized, a scale change, focus) in the minute before.
@TEST@     Tell us, if it happens again: what this prints right after it, before you restart the
@TEST@     computer (your graphics driver's messages; put sudo in front if it says you have no
@TEST@     access):
@TEST@       journalctl -k -b 0 | grep -i -E "nvrm|xid"
@TEST@     How often it happens, and after how long. Whether it ever happens on the title
@TEST@     screen, or only in a world (after joining or switching servers, changing texture
@TEST@     packs, switching windows or fullscreen). And whether other games have ever crashed
@TEST@     like this on this computer.
@TEST@  5. New since test 4, from Aero Client 1.1.3 (its release notes, with more detail, are on
@TEST@     the releases page: see "Updates" below):
@TEST@       - Particle settings: Options > Video Settings > "Particle Settings..." (or the mod
@TEST@         menu's Particles) switches off, turns down or turns up 21 groups of particles.
@TEST@       - Aim Delay Fix (mod menu > Controls > Mouse & window, on by default): in 1.8.9
@TEST@         mode, clicks and the block outline go exactly where the crosshair points, even in
@TEST@         a fast turn, instead of where you looked at the end of the last game tick.
@TEST@       - With 1.7 Animations' "Using items stops mining" on, eating, drinking or drawing a
@TEST@         bow while mining now stops the mining every time.
@TEST@       - Raw Mouse Input starts off for new players, as in vanilla (on Wayland the switch
@TEST@         changes nothing, see "GOOD TO KNOW").
@TEST@       - 1.7.10 mode sends packets at once, as 1.8.9 mode does, and its block outline no
@TEST@         longer trails a fast turn.
@TEST@       - The sign editor shows the whole sign again.
@TEST@     Tell us: whether aiming and clicking in fast turns feel right, with Aim Delay Fix on
@TEST@     and off; whether looking around feels like it does in other games on this computer;
@TEST@     and whether Particle Settings opens and its changes show in game.
@TEST@  6. From test 3, if you didn't get to them: does looking around work with Raw Mouse Input
@TEST@     off and on, did a replay export finish and play, and does "Record desktop audio"
@TEST@     record what other programs play.
@TEST@
@TEST@This test build won't offer updates: the releases page has no Linux download yet, and the
@TEST@updater looks only for one.
@TEST@
@TEST@Thank you for testing. On Linux, test 5 has only run in a Linux virtual machine on Windows,
@TEST@with a software Vulkan driver and no real Linux desktop, so whatever you find helps, even
@TEST@"it didn't start". What to send back is at the end of this file ("WHAT TO REPORT BACK").


WHAT YOUR COMPUTER NEEDS
------------------------
  - 64-bit Linux (x86_64) with glibc @GLIBC@ or newer (`ldd --version` shows yours):
    @DISTROS@.
  - A graphics driver with Vulkan, and the Vulkan loader. For AMD and Intel graphics:
      Debian, Ubuntu, Mint:  sudo apt install mesa-vulkan-drivers libvulkan1
      Fedora:                sudo dnf install mesa-vulkan-drivers vulkan-loader
      Arch, Manjaro:         sudo pacman -S vulkan-icd-loader vulkan-radeon   (AMD)
                             sudo pacman -S vulkan-icd-loader vulkan-intel    (Intel)
    For NVIDIA graphics, NVIDIA's own driver (it brings its Vulkan driver; on Arch that is
    nvidia-utils). Without Vulkan the game tries OpenGL, which is slower.
  - An X11 or Wayland desktop session. The game loads these libraries from your system, and
    almost every desktop has them already:
      always:      libvulkan.so.1 (the Vulkan loader) and libasound.so.2 (ALSA; PipeWire and
                   PulseAudio play sound through it)
      on Wayland:  libwayland-client, libxkbcommon
      on X11:      libX11, libX11-xcb, libXcursor, libXi, libxkbcommon, libxkbcommon-x11
      replays:     libpulse.so.0 (PulseAudio's client library), only to record your computer's
                   sound into replays; PulseAudio and PipeWire desktops have it
    The one most often missing is libxkbcommon-x11 (the package "libxkbcommon-x11-0" on
    Debian, Ubuntu and Mint, "libxkbcommon-x11" on Fedora and Arch).
  - For pop-up messages and the folder picker: zenity (GNOME and most desktops) or kdialog
    (KDE). Without either, messages only go to the terminal you started it from and to
    game/logs, and Aero Client can't ask you where your game files are.
  - Only to export replays to video files: ffmpeg. Aero Client runs the ffmpeg it finds on
    your PATH (playing and recording replays don't need it):
      Debian, Ubuntu, Mint:  sudo apt install ffmpeg
      Arch, Manjaro:         sudo pacman -S ffmpeg
      Fedora:                the "ffmpeg" package from RPM Fusion (Fedora's own "ffmpeg-free"
                             has no x264 and x265)
    With NVIDIA's driver the graphics card encodes the video (NVENC); with AMD or Intel
    graphics it does when the driver offers VA-API encoding; otherwise the processor does
    (x264, x265).


ONE-TIME SETUP (about 5 minutes)
--------------------------------
Aero Client uses the Minecraft 1.8.9 game files on your own computer, and you sign in inside it
with the Microsoft account that owns Minecraft.

  1. Install the official Minecraft Launcher for Linux (from minecraft.net) and sign in to it
     with the Microsoft account that owns Minecraft Java Edition.
  2. In the launcher, click "Installations" > "New installation", choose the version
     "release 1.8.9", and click "Create". Press "Play" on it once, and close the game when it
     opens. (This downloads the game files, into ~/.minecraft, that Aero Client uses.)

  Another launcher works too if it downloads the game's own 1.8.9 files: launch 1.8.9 there
  once, and when Aero Client asks for your game files, choose that launcher's folder (the one
  that contains the "assets" folder). Launchers usually keep it in a folder of their own under
  ~/.local/share, or under ~/.var/app when they are installed as a Flatpak. Folders whose names
  start with a dot are hidden in the folder picker: press Ctrl+H to show them.


PLAY
----
  3. Extract the archive where you want Aero Client to live, for example:
       tar -xzf @NAME@.tar.gz
  4. Start it from a terminal the first time, so you see its messages:
       ./@NAME@/aero-client
     To add Aero Client to your application menu, run install-desktop-entry.sh in that folder
     once (and again if you move the folder; --remove takes the entry away).
  5. Sign in, once: on the title screen, click "Not signed in" at the top right (or open
     Options > "Accounts..."), then "Add account". Aero Client shows a code: click "Open page"
     (it opens https://www.microsoft.com/link in your browser), enter the code there and sign
     in with the Microsoft account that owns Minecraft. Aero Client remembers the account for
     your Linux user, so next time you are already signed in.


GOOD TO KNOW
------------
  - Right Shift in game opens the mod menu (FPS, keystrokes, zoom, crosshair, shaders and more),
    and so does the "Mods" button on the title screen and the pause menu. Type to search it.
  - 1.7.10 servers: on the title screen, click 1.7.10 in the "1.7.10 | 1.8.9" switch above
    Multiplayer. You don't need to install Minecraft 1.7.10: it uses the same game files.
  - Replays: turn on "Replay" in the mod menu to record your games, and watch them with the
    "Replays" button on the title screen. Recording and watching replays work, with your
    microphone and your computer's sound. Videos you export (with ffmpeg, see above) go to
    your Videos folder, in "Aero Client".
  - Your settings, screenshots, replays and logs are in the "game" folder next to aero-client.
    Texture packs go in  game/resourcepacks  (it appears after the first start).
  - Accounts: your saved sign-in is kept for your Linux user in ~/.config/mc-rs (readable only
    by you), outside the Aero Client folder, so a copy of the folder never contains it. The game
    files folder you chose is remembered in ~/.config/aero-client.
  - Discord Rich Presence (off by default; Mods > Chat & Menus) works with the Discord desktop
    app, including its Flatpak and Snap packages.
  - The "Now Playing" mod shows the song from Spotify or, with its Source set to "Any player",
    from any player your desktop's media controls show (players that support MPRIS: browsers
    and most music and video players). A cover that the player keeps on your computer is read
    from there. A cover that it gives as a web address (https) is downloaded from that address,
    without cookies or account details, and kept in memory while the game runs: "Online covers"
    in Now Playing's settings turns that off.
  - On Wayland, mouse look always reads the mouse directly, as with Raw Mouse Input on (the
    switch is off by default; on Wayland it changes nothing), and fullscreen is always
    borderless: Wayland doesn't let a game move the pointer or switch the screen's video mode.
    Under X11 both switches work as on Windows.
  - To move Aero Client, move the whole folder.
  - When you join a server, Aero Client tells it its name ("Aero", where the original game says
    "vanilla").
  - Updates: when a new version is out, the title screen says so at the bottom left. Click
    "Update", and once it has downloaded, "Restart to update". Aero Client checks that the
    download is signed by Aero Client, puts the new version in place of the old one inside this
    folder and starts it; if the new version doesn't start, it goes back to the old one by
    itself. Your "game" folder stays as it is, and so do the folder's name and your menu entry.
    It looks each time it starts (and again after 6 hours if it stays open); "Check
    automatically" (mod menu, Aero Title Screen) turns that off, and "Check now" there looks at
    any time. Keep the folder somewhere your user can write to (in your home folder), so Aero
    Client can update itself. All versions are on
      https://github.com/@REPO@/releases


IF SOMETHING GOES WRONG
-----------------------
  "Aero Client uses your own Minecraft 1.8.9 game files, but couldn't find them"
      Do setup steps 1 and 2 above. If your game files are in another folder (for example
      another launcher's), click OK and select that folder: the one that contains the "assets"
      folder.

  "You're not signed in" when you join a server
      Do step 5 above.

  "The saved sign-in ... has expired" or "Sign in again to use it"
      Open the Accounts screen, click "Sign in again" and sign in once more.

  The game closed with an error
      Send the two files in  game/logs  named latest-launch.log and latest-launch.errors.log,
      and the newest file in  game/crash-reports  if there is one, to whoever gave you Aero
      Client.

  On X11 it closes at once, and the error mentions xkbcommon
      Install libxkbcommon-x11 (see "WHAT YOUR COMPUTER NEEDS").

  Replays have no desktop audio ("Record desktop audio" is on)
      It needs PulseAudio, or PipeWire with its PulseAudio support (pipewire-pulse), and
      libpulse.so.0 ("libpulse0" on Debian, Ubuntu and Mint, "pulseaudio-libs" on Fedora,
      "libpulse" on Arch). game/logs/latest-launch.log says why after "replay desktop audio
      unavailable". It records what other programs play, never the game itself (the replay has
      the game's sound already); a program's first moment of sound can be missed.

  "error while loading shared libraries: libasound.so.2"
      Install ALSA's library: "libasound2" on Debian, Ubuntu and Mint ("libasound2t64" on
      Ubuntu 24.04 and newer), "alsa-lib" on Fedora and Arch.

  "version `GLIBC_2...' not found"
      Your distribution is older than this build supports (see the top of this file).

  "Video export needs ffmpeg"
      Install ffmpeg (see "WHAT YOUR COMPUTER NEEDS"), then export again: Aero Client finds it
      without a restart.

  An export fails or stops with an encoder error
      Set Mods > Replay > Video encoder to "Processor only" (x264/x265 instead of the graphics
      card's encoder), and export again.

  Nothing happens, or a GPU error
      Start it from a terminal (./aero-client) and read what it prints, and game/logs. Check
      that your graphics driver has Vulkan: "vulkaninfo --summary" (from the "vulkan-tools"
      package) should list your graphics card, not only "llvmpipe".


@TEST@WHAT TO REPORT BACK
@TEST@-------------------
@TEST@  1. Your distribution and its version, your desktop (GNOME, KDE, ...), whether the session
@TEST@     is X11 or Wayland ("echo $XDG_SESSION_TYPE" in a terminal), and your graphics card.
@TEST@  2. How far it got: the title screen, signing in, joining a server by its short name (one
@TEST@     you type without a port), and a few minutes of play.
@TEST@  3. Your FPS in game: F3 shows it at the top left, and the right side of the F3 screen
@TEST@     names your graphics card and driver. A photo or screenshot of the F3 screen is ideal.
@TEST@  4. Anything wrong: graphics glitches, no sound, keys or the mouse misbehaving, the window
@TEST@     or fullscreen acting oddly, a crash.
@TEST@  5. For each item of "THIS IS A TEST BUILD (TEST 5)" at the top of this file: what it
@TEST@     asks.
@TEST@  6. The files in  game/logs  (latest-launch.log and latest-launch.errors.log), and the
@TEST@     newest file in  game/crash-reports  if it crashed. The logs name the servers you
@TEST@     joined and your Minecraft name.
@TEST@
@TEST@
Not an official Minecraft product. Not approved by or associated with Mojang or Microsoft.
Contains no Minecraft game files; it uses the ones on your own computer. See app/NOTICE.txt.

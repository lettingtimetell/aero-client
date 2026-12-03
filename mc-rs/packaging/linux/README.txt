AERO CLIENT FOR LINUX (@VERSION@)
==========================

A Minecraft 1.8.9 and 1.7.10 PvP client. You need your own copy of Minecraft Java Edition.

This is the first Linux version of Aero Client. It is newer and less tested than the Windows
one, and a few things don't work on Linux yet (see "NOT ON LINUX YET" below).


WHAT YOUR COMPUTER NEEDS
------------------------
  - 64-bit Linux on x86_64 with glibc @GLIBC@ or newer (`ldd --version` shows yours).
  - A graphics driver with Vulkan: on Debian and Ubuntu the package "mesa-vulkan-drivers" (AMD
    and Intel graphics), on Fedora "mesa-vulkan-drivers", on Arch "vulkan-radeon" or
    "vulkan-intel"; for NVIDIA, NVIDIA's own driver. Without Vulkan the game falls back to
    OpenGL through Mesa, which is slower.
  - An X11 or Wayland desktop session, and sound through ALSA (PipeWire and PulseAudio
    provide it). On X11 the game also needs libxkbcommon-x11 (the package
    "libxkbcommon-x11-0" on Debian and Ubuntu); almost every desktop already has it.
  - For pop-up messages and the folder picker: zenity (GNOME and most desktops) or kdialog
    (KDE). Without either, messages go to the terminal and to game/logs.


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
  that contains the "assets" folder).


PLAY
----
  3. Extract the archive where you want Aero Client to live, for example:
       tar -xzf Aero-Client-@VERSION@-linux-x86_64.tar.gz
  4. Start it:
       ./Aero-Client-@VERSION@-linux-x86_64/aero-client
     To add Aero Client to your application menu, run install-desktop-entry.sh in that folder
     once (and again if you move the folder; --remove takes the entry away).
  5. Sign in, once: on the title screen, click "Not signed in" at the top right (or open
     Options > "Accounts..."), then "Add account" and "Sign in with Microsoft". Aero Client
     shows a code: click "Open page", enter the code on Microsoft's page and sign in with the
     Microsoft account that owns Minecraft. Aero Client remembers the account for your Linux
     user, so next time you are already signed in.


GOOD TO KNOW
------------
  - Right Shift in game opens the mod menu (FPS, keystrokes, zoom, crosshair, shaders and more),
    and so does the "Mods" button on the title screen and the pause menu. Type to search it.
  - 1.7.10 servers: on the title screen, click 1.7.10 in the "1.7.10 | 1.8.9" switch above
    Multiplayer. You don't need to install Minecraft 1.7.10: it uses the same game files.
  - Replays: turn on "Replay" in the mod menu to record your games, and watch them with the
    "Replays" button on the title screen.
  - Your settings, screenshots, replays and logs are in the "game" folder next to aero-client.
    Texture packs go in  game/resourcepacks  (it appears after the first start).
  - Accounts: your saved sign-in is kept for your Linux user in ~/.config/mc-rs (readable only
    by you), outside the Aero Client folder, so a copy of the folder never contains it. The game
    files folder you chose is remembered in ~/.config/aero-client.
  - Discord Rich Presence (off by default; Mods > Chat & Menus) works with the Discord desktop
    app, including its Flatpak and Snap packages.
  - To move Aero Client, move the whole folder.
  - When you join a server, Aero Client tells it its name ("Aero", where the original game says
    "vanilla").


NOT ON LINUX YET
----------------
  - Updates: the Linux version doesn't check for updates or update itself. New versions are on
    https://github.com/@REPO@/releases ; extract a new one next to the old one and move
    your "game" folder over.
  - Exporting replays to video files (it uses Windows' Media Foundation), and recording your
    computer's sound into replays. Recording and watching replays work.
  - The "Now Playing" mod (Spotify and other players).
  - The mod menu shows its text in the Minecraft font (Windows uses Segoe UI there).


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
      Send the two files in  game/logs  named latest-launch.log and latest-launch.errors.log
      to whoever gave you Aero Client.

  Nothing happens, or "error while loading shared libraries", or a GPU error
      Start it from a terminal (./aero-client) and read what it prints, and game/logs. Check
      that your graphics driver has Vulkan (vulkaninfo, from the "vulkan-tools" package, lists
      your GPU) and that your glibc is new enough (see the top of this file).


Not an official Minecraft product. Not approved by or associated with Mojang or Microsoft.
Contains no Minecraft game files; it uses the ones on your own computer. See app/NOTICE.txt.

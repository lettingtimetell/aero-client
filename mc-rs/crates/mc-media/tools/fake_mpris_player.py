"""A fake MPRIS media player, for testing the Linux "Now Playing" source against a real bus.

    python3 -I fake_mpris_player.py [--name spotify] [--paused] [--log FILE] [--dir DIR]
                                    [--advance-every SECONDS] [--seconds SECONDS]

Run it on a private session bus, never on a desktop's own bus where real players live, for
example inside `dbus-run-session -- sh -c '...'`. It needs dbus-python and PyGObject (both
packaged by every distribution: python3-dbus, python3-gi).

It owns `org.mpris.MediaPlayer2.<name>`, serves the MPRIS root and player interfaces with the
property types real players use (Spotify's unsigned `mpris:length`, the artist as a list), and
plays three made-up tracks:

    1. "Fake Song One" by "Test Artist", "Guest" on "Fake Album", 3:03, with a local cover: a
       300x300 PNG of colour #1E90FF written to DIR as "<name> cover.png" (the space is escaped in
       its file:// URL, as players do)
    2. "Fake Song Two" by "Test Artist", 1:35.5, with a web cover address (never to be fetched)
    3. "Fake Song Three" by "Test Artist", 4:00, without a cover

It starts on track 1 at 0:42, playing (or paused with --paused) at volume 0.5. Play, pause, next,
previous, seek and the volume work and send PropertiesChanged and Seeked as a real player does.
Every method call received is written to --log, one line each. --advance-every skips to the next
track on a timer, as if the user did it in the player.
"""

import argparse
import os
import struct
import sys
import tempfile
import time
import urllib.parse
import zlib

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

ROOT = "org.mpris.MediaPlayer2"
PLAYER = "org.mpris.MediaPlayer2.Player"
PROPERTIES = "org.freedesktop.DBus.Properties"
PATH = "/org/mpris/MediaPlayer2"


def write_png(path, width, height, rgb):
    """A plain RGB PNG of one colour (no imaging library needed)."""
    row = b"\x00" + bytes(rgb) * width
    raw = row * height

    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    with open(path, "wb") as out:
        out.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
                  + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


class FakePlayer(dbus.service.Object):
    def __init__(self, bus, args):
        super().__init__(bus, PATH)
        self.name = args.name
        self.log = open(args.log, "a", buffering=1) if args.log else None
        cover = os.path.join(args.dir, f"{args.name} cover.png")
        write_png(cover, 300, 300, (0x1E, 0x90, 0xFF))
        self.tracks = [
            {"id": "/fake/track/1", "title": "Fake Song One", "artist": ["Test Artist", "Guest"],
             "album": "Fake Album", "length": 183_000_000,
             "art": "file://" + urllib.parse.quote(cover)},
            {"id": "/fake/track/2", "title": "Fake Song Two", "artist": ["Test Artist"],
             "album": "Fake Album", "length": 95_500_000,
             "art": "https://example.invalid/fake-cover.jpg"},
            {"id": "/fake/track/3", "title": "Fake Song Three", "artist": ["Test Artist"],
             "album": "Other Album", "length": 240_000_000, "art": None},
        ]
        self.index = 0
        self.status = "Paused" if args.paused else "Playing"
        self.base_position = 42_000_000
        self.since = time.monotonic()
        self.volume = 0.5

    def note(self, *parts):
        if self.log:
            self.log.write(f"{time.time():.3f} {self.name} " + " ".join(map(str, parts)) + "\n")

    def position(self):
        position = self.base_position
        if self.status == "Playing":
            position += int((time.monotonic() - self.since) * 1_000_000)
        return min(position, self.tracks[self.index]["length"])

    def set_position(self, position):
        self.base_position = max(0, position)
        self.since = time.monotonic()

    def metadata(self):
        track = self.tracks[self.index]
        entries = {
            "mpris:trackid": dbus.ObjectPath(track["id"]),
            "mpris:length": dbus.UInt64(track["length"]),
            "xesam:title": dbus.String(track["title"]),
            "xesam:artist": dbus.Array(track["artist"], signature="s"),
            "xesam:album": dbus.String(track["album"]),
        }
        if track["art"]:
            entries["mpris:artUrl"] = dbus.String(track["art"])
        return dbus.Dictionary(entries, signature="sv")

    def properties(self, interface):
        if interface == ROOT:
            return dbus.Dictionary({
                "CanQuit": False, "CanRaise": False, "HasTrackList": False,
                "Identity": dbus.String("Fake Player"), "DesktopEntry": dbus.String("fake"),
                "SupportedUriSchemes": dbus.Array([], signature="s"),
                "SupportedMimeTypes": dbus.Array([], signature="s"),
            }, signature="sv")
        if interface == PLAYER:
            return dbus.Dictionary({
                "PlaybackStatus": dbus.String(self.status),
                "LoopStatus": dbus.String("None"),
                "Rate": dbus.Double(1.0), "MinimumRate": dbus.Double(1.0),
                "MaximumRate": dbus.Double(1.0),
                "Shuffle": dbus.Boolean(False),
                "Metadata": self.metadata(),
                "Volume": dbus.Double(self.volume),
                "Position": dbus.Int64(self.position()),
                "CanGoNext": dbus.Boolean(True), "CanGoPrevious": dbus.Boolean(True),
                "CanPlay": dbus.Boolean(True), "CanPause": dbus.Boolean(True),
                "CanSeek": dbus.Boolean(True), "CanControl": dbus.Boolean(True),
            }, signature="sv")
        raise dbus.exceptions.DBusException(
            f"no interface {interface}", name="org.freedesktop.DBus.Error.UnknownInterface")

    def changed(self, properties):
        self.PropertiesChanged(PLAYER, dbus.Dictionary(properties, signature="sv"),
                               dbus.Array([], signature="s"))

    def go(self, step):
        self.index = (self.index + step) % len(self.tracks)
        self.set_position(0)
        self.changed({"Metadata": self.metadata()})

    def set_status(self, status):
        if status != self.status:
            self.set_position(self.position())
            self.status = status
            self.changed({"PlaybackStatus": dbus.String(status)})

    @dbus.service.method(PROPERTIES, in_signature="ss", out_signature="v")
    def Get(self, interface, name):
        self.note("Get", interface, name)
        return self.properties(interface)[name]

    @dbus.service.method(PROPERTIES, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        self.note("GetAll", interface)
        return self.properties(interface)

    @dbus.service.method(PROPERTIES, in_signature="ssv")
    def Set(self, interface, name, value):
        self.note("Set", interface, name, value)
        if interface == PLAYER and name == "Volume":
            self.volume = max(0.0, float(value))
            self.changed({"Volume": dbus.Double(self.volume)})

    @dbus.service.signal(PROPERTIES, signature="sa{sv}as")
    def PropertiesChanged(self, interface, changed, invalidated):
        pass

    @dbus.service.signal(PLAYER, signature="x")
    def Seeked(self, position):
        pass

    @dbus.service.method(PLAYER)
    def Next(self):
        self.note("Next")
        self.go(1)

    @dbus.service.method(PLAYER)
    def Previous(self):
        self.note("Previous")
        self.go(-1)

    @dbus.service.method(PLAYER)
    def PlayPause(self):
        self.note("PlayPause")
        self.set_status("Paused" if self.status == "Playing" else "Playing")

    @dbus.service.method(PLAYER)
    def Play(self):
        self.note("Play")
        self.set_status("Playing")

    @dbus.service.method(PLAYER)
    def Pause(self):
        self.note("Pause")
        self.set_status("Paused")

    @dbus.service.method(PLAYER)
    def Stop(self):
        self.note("Stop")
        self.set_position(0)
        self.set_status("Stopped")

    @dbus.service.method(PLAYER, in_signature="x")
    def Seek(self, offset):
        self.note("Seek", offset)
        self.set_position(self.position() + int(offset))
        self.Seeked(dbus.Int64(self.position()))

    @dbus.service.method(PLAYER, in_signature="ox")
    def SetPosition(self, track, position):
        self.note("SetPosition", track, position)
        if track == self.tracks[self.index]["id"]:
            self.set_position(int(position))
            self.Seeked(dbus.Int64(self.position()))

    @dbus.service.method(PLAYER, in_signature="s")
    def OpenUri(self, uri):
        self.note("OpenUri", uri)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--name", default="spotify", help="the part after org.mpris.MediaPlayer2.")
    parser.add_argument("--paused", action="store_true", help="start paused")
    parser.add_argument("--log", help="append every method call received to this file")
    parser.add_argument("--dir", default=tempfile.gettempdir(), help="where the cover goes")
    parser.add_argument("--advance-every", type=float, default=0, help="next track every N s")
    parser.add_argument("--seconds", type=float, default=600, help="quit after N s")
    args = parser.parse_args()
    if not os.environ.get("DBUS_SESSION_BUS_ADDRESS"):
        sys.exit("no DBUS_SESSION_BUS_ADDRESS: start a private bus (dbus-run-session) first")
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    _name = dbus.service.BusName(f"{ROOT}.{args.name}", bus, do_not_queue=True)
    player = FakePlayer(bus, args)
    loop = GLib.MainLoop()
    if args.advance_every > 0:
        def advance():
            player.note("advance")
            player.go(1)
            return True
        GLib.timeout_add(int(args.advance_every * 1000), advance)
    GLib.timeout_add(int(args.seconds * 1000), loop.quit)
    print(f"ready {ROOT}.{args.name}", flush=True)
    loop.run()


if __name__ == "__main__":
    main()

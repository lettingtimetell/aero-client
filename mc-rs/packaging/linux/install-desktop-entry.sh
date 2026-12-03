#!/bin/sh
# Adds Aero Client to your desktop's application menu (for your user only, no root needed):
# a menu entry in ~/.local/share/applications that starts this folder's aero-client, and the
# logo in ~/.local/share/icons. Run it again after moving the folder.
#
#   ./install-desktop-entry.sh            add or update the entry
#   ./install-desktop-entry.sh --remove   take it away again (the game folder stays)
set -eu

here=$(dirname -- "$(readlink -f -- "$0")")
data="${XDG_DATA_HOME:-$HOME/.local/share}"
entry="$data/applications/aero-client.desktop"
icon="$data/icons/hicolor/scalable/apps/aero-client.svg"

refresh() {
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$data/applications" >/dev/null 2>&1 || true
  fi
}

if [ "${1:-}" = "--remove" ]; then
  rm -f "$entry" "$icon"
  refresh
  echo "Removed the Aero Client menu entry."
  exit 0
fi

# A menu entry's Exec line gives these characters meanings of their own (and `|` and `&` would
# confuse the sed below), so a folder whose path has one is not written into it.
case "$here" in
  *'"'* | *'`'* | *'$'* | *'\'* | *'|'* | *'&'* | *'
'*)
    echo "This folder's path has a character a menu entry can't hold" >&2
    echo "(one of: \" \` \$ \\ | & or a line break): $here" >&2
    echo "Move the Aero Client folder somewhere else and run this again." >&2
    exit 1
    ;;
esac
[ -x "$here/aero-client" ] || { echo "aero-client not found in $here" >&2; exit 1; }
[ -f "$here/aero-client.desktop" ] || { echo "aero-client.desktop not found in $here" >&2; exit 1; }
[ -f "$here/app/aero-client.svg" ] || { echo "app/aero-client.svg not found in $here" >&2; exit 1; }

# The Exec value: the full path in double quotes (spaces are fine), with % written as %%.
exec_value="\"$(printf '%s' "$here/aero-client" | sed 's/%/%%/g')\""

mkdir -p "$(dirname -- "$entry")" "$(dirname -- "$icon")"
cp "$here/app/aero-client.svg" "$icon"
sed -e "s|@EXEC@|$exec_value|" -e '/^# /d' "$here/aero-client.desktop" > "$entry.partial"
chmod 644 "$entry.partial"
mv "$entry.partial" "$entry"
refresh
echo "Added Aero Client to the application menu ($entry)."

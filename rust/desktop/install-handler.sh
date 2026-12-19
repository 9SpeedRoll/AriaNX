#!/bin/sh
# Register only on explicit invocation from the final Linux package directory.
set -eu
here=$(CDPATH= cd "$(dirname "$0")" && pwd)
bin="$here/artemis-desktop"
[ -x "$bin" ] || { echo 'Run the installed copy beside artemis-desktop' >&2; exit 1; }
# Avoid desktop entry escape sequences, shell metacharacters and field codes.
case "$bin" in *[!a-zA-Z0-9_./' '+-]*) echo 'Use a simple installation path' >&2; exit 1 ;; esac
apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
command -v xdg-mime >/dev/null
mkdir -p "$apps"
cat > "$apps/aria-nx-artemis.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Artemis
Exec="$bin" --url %u
Terminal=false
NoDisplay=true
MimeType=x-scheme-handler/moonlightswitch;
EOF
if command -v update-desktop-database >/dev/null; then update-desktop-database "$apps"; fi
xdg-mime default aria-nx-artemis.desktop x-scheme-handler/moonlightswitch

#!/bin/sh
# Install the Veil session entry. Needs root. Run from the repo's dist/ dir:
#   sudo ./install-session.sh [path/to/veil]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
host=${1:-$here/../target/release/veil}
[ -x "$host" ] || host=${1:-$here/../target/release/veil-host}
[ -x "$host" ] || { echo "veil binary not found: $host (build with: cargo build --release)"; exit 1; }
install -Dm755 "$host" /usr/local/bin/veil-host
install -Dm755 "$here/veil-session" /usr/local/bin/veil-session
install -Dm644 "$here/veil.desktop" /usr/share/wayland-sessions/veil.desktop
install -Dm644 "$here/veil-portals.conf" /usr/share/xdg-desktop-portal/veil-portals.conf
echo "Installed. Log out and pick \"Veil\" in velogin."
echo "File choosers need: pacman -S xdg-desktop-portal xdg-desktop-portal-gtk (see PACKAGES.md)"
echo "If it drops back to the greeter: ~/.local/state/veil/veil-host.log"

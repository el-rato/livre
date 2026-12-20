#!/bin/sh
# Install (or uninstall) Livre for the current user: no root needed.
#
#   ./install.sh              install the livre binary next to this script
#   ./install.sh --uninstall  remove it again (your library and settings stay
#                             in ~/.local/share/livre)
#
# Works from the release tarball (binary next to this script) and from a source
# checkout after `cargo build --release` (binary in target/release).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
bin_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
apps_dir="$data_home/applications"
icon_dir="$data_home/icons/hicolor/256x256/apps"

refresh() {
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$apps_dir" || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$data_home/icons/hicolor" || true
}

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$bin_dir/livre" "$apps_dir/livre.desktop" "$icon_dir/livre.png"
    refresh
    echo "Livre removed. Your library is still in $data_home/livre."
    exit 0
fi

# Find the files: release tarball layout first, then a source checkout.
if [ -f "$here/livre" ]; then
    bin="$here/livre" desktop="$here/livre.desktop" icon="$here/livre.png"
else
    root=$(cd "$here/../.." && pwd)
    bin="$root/target/release/livre" desktop="$here/livre.desktop" icon="$root/assets/livre.png"
fi
[ -f "$bin" ] || { echo "livre binary not found at $bin (run: cargo build --release)" >&2; exit 1; }

mkdir -p "$bin_dir" "$apps_dir" "$icon_dir"
install -m 755 "$bin" "$bin_dir/livre"
install -m 644 "$icon" "$icon_dir/livre.png"
# Point Exec at the installed binary, so it works even if ~/.local/bin isn't on PATH.
sed "s|^Exec=livre|Exec=$bin_dir/livre|" "$desktop" > "$apps_dir/livre.desktop"
chmod 644 "$apps_dir/livre.desktop"
refresh

echo "Livre installed to $bin_dir/livre"
case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) echo "Note: $bin_dir is not on your PATH; Livre still starts from your app launcher." ;;
esac

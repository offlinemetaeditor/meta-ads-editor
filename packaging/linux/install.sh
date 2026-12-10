#!/bin/sh
# Installs Meta Ads Offline Editor for this user, without root: the programs in
# ~/.local/bin, and the apps-menu entry with its icon. Run it from the unpacked folder.
#   ./install.sh               install (or update)
#   ./install.sh --uninstall   remove the programs and the menu entry (your data stays)
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
BIN="${XDG_BIN_HOME:-$HOME/.local/bin}"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
APPS="$DATA/applications"
ICONS="$DATA/icons/hicolor"

# The desktop's caches of menu entries and icons, refreshed after a change.
refresh_menus() {
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APPS" || true
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1 && [ -d "$ICONS" ]; then
    gtk-update-icon-cache -q -t "$ICONS" || true
  fi
}

if [ "${1:-}" = "--uninstall" ]; then
  rm -f "$BIN/mae" "$BIN/mae-gui" "$APPS/meta-ads-editor.desktop" \
    "$ICONS/256x256/apps/meta-ads-editor.png" "$ICONS/scalable/apps/meta-ads-editor.svg"
  refresh_menus
  echo "Removed. Your downloaded accounts stay in $DATA/meta-ads-editor."
  exit 0
fi

mkdir -p "$BIN" "$APPS" "$ICONS/256x256/apps" "$ICONS/scalable/apps"
install -m 755 "$HERE/mae" "$HERE/mae-gui" "$BIN/"
install -m 644 "$HERE/meta-ads-editor.png" "$ICONS/256x256/apps/meta-ads-editor.png"
install -m 644 "$HERE/meta-ads-editor.svg" "$ICONS/scalable/apps/meta-ads-editor.svg"
# The menu entry runs the installed program by its full path, so it works even when
# ~/.local/bin is not on the PATH.
sed "s|^Exec=.*|Exec=$BIN/mae-gui|" "$HERE/meta-ads-editor.desktop" > "$APPS/meta-ads-editor.desktop"
refresh_menus

echo "Installed. Open \"Meta Ads Offline Editor\" from your apps menu, or run $BIN/mae-gui."
case ":$PATH:" in
  *":$BIN:"*) ;;
  *) echo "To run mae and mae-gui by name in a terminal, add $BIN to your PATH." ;;
esac

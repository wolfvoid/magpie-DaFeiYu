#!/bin/sh
# Install or remove the native Wayland shell for the current user.
#
#   ./linux/install.sh              install into ~/.local/share/magpie-DaFeiYu
#   ./linux/install.sh --uninstall  remove the program, keep settings
#   ./linux/install.sh --autostart   also start it with the session
#
# The binary locates its payload by walking up from its own path, so the
# installed layout ($PREFIX/BlueDaFeiYu next to src/ and assets/) needs no
# environment variables. User settings stay in the shared
# $XDG_CONFIG_HOME/BlueDaFeiYu-Codex/settings.json.
set -eu

PREFIX="${XDG_DATA_HOME:-$HOME/.local/share}/magpie-DaFeiYu"
APPLICATIONS="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
AUTOSTART="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"
DESKTOP="$APPLICATIONS/magpie-DaFeiYu.desktop"
AUTOSTART_FILE="$AUTOSTART/magpie-DaFeiYu.desktop"
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BINARY="$ROOT/linux/target/release/BlueDaFeiYu"
NAME="蓝色大肥鱼"

uninstall() {
  rm -f "$DESKTOP" "$AUTOSTART_FILE"
  rm -rf "$PREFIX"
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APPLICATIONS" >/dev/null 2>&1 || true
  echo "已卸载 ${NAME}（设置保留在 ${XDG_CONFIG_HOME:-$HOME/.config}/BlueDaFeiYu-Codex）"
}

write_desktop() {
  target=$1
  mkdir -p "$(dirname "$target")"
  cat > "$target" <<EOF
[Desktop Entry]
Type=Application
Name=$NAME
Comment=Magpie 请求灯泡与额度的 Wayland 桌宠
Exec=$PREFIX/BlueDaFeiYu
Icon=$PREFIX/assets/tray-icon.png
Terminal=false
Categories=Utility;
StartupNotify=false
EOF
}

case "${1:-}" in
  --uninstall)
    uninstall
    exit 0
    ;;
  --help|-h)
    sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'
    exit 0
    ;;
  ""|--autostart) ;;
  *)
    echo "未知参数：$1（可用 --uninstall / --autostart / --help）" >&2
    exit 2
    ;;
esac

if [ ! -x "$BINARY" ]; then
  echo "找不到 $BINARY" >&2
  echo "先构建：cargo build --release --manifest-path linux/Cargo.toml" >&2
  exit 1
fi

if [ ! -d "$ROOT/assets/webm" ]; then
  echo "缺少动画素材，先运行：python3 scripts/download_assets.py" >&2
  exit 1
fi

echo "安装到 $PREFIX"
rm -rf "$PREFIX"
mkdir -p "$PREFIX"
cp "$BINARY" "$PREFIX/BlueDaFeiYu"
cp -R "$ROOT/src" "$PREFIX/src"
cp -R "$ROOT/assets" "$PREFIX/assets"
# The Electron entry points are not used by the native shell.
rm -f "$PREFIX/src/main.cjs" "$PREFIX/src/preload.cjs" "$PREFIX/src/platform.cjs" \
      "$PREFIX/src/position.cjs" "$PREFIX/src/magpie.cjs" "$PREFIX/src/magpie.mjs"

write_desktop "$DESKTOP"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APPLICATIONS" >/dev/null 2>&1 || true
echo "已创建菜单项：$DESKTOP"

if [ "${1:-}" = "--autostart" ]; then
  write_desktop "$AUTOSTART_FILE"
  echo "已设置开机自启：$AUTOSTART_FILE"
fi

echo "完成。从应用菜单启动「${NAME}」，或直接运行 $PREFIX/BlueDaFeiYu"

#!/usr/bin/env bash
set -euo pipefail

# Instalador local de NoteSpdy sin permisos de root (sin sudo).
# Uso:
#   ./scripts/install-local.sh              # Instala binario, ícono y .desktop
#   ./scripts/install-local.sh --systemd    # Además instala y habilita el servicio systemd --user

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_SRC="$REPO_ROOT/target/release/notespdy"
BIN_DST="$HOME/.local/bin/notespdy"
ICON_SRC="$REPO_ROOT/assets/logo.png"
ICON_DST="$HOME/.local/share/icons/hicolor/256x256/apps/notespdy.png"
DESKTOP_SRC="$REPO_ROOT/integrations/desktop/notespdy.desktop"
DESKTOP_DST="$HOME/.local/share/applications/notespdy.desktop"
SYSTEMD_DIR="$HOME/.config/systemd/user"
SYSTEMD_DST="$SYSTEMD_DIR/notespdy.service"

INSTALL_SYSTEMD=false
for arg in "$@"; do
    case "$arg" in
        --systemd)
            INSTALL_SYSTEMD=true
            ;;
        -h|--help)
            echo "Uso: $0 [--systemd]"
            echo "  Sin flags: instala binario (~/.local/bin/notespdy), ícono y lanzador .desktop."
            echo "  --systemd: además instala y habilita notespdy.service en systemd --user."
            exit 0
            ;;
        *)
            echo "Opción desconocida: $arg" >&2
            exit 1
            ;;
    esac
done

if [[ ! -x "$BIN_SRC" ]]; then
    echo "Compilando NoteSpdy en modo release..."
    (cd "$REPO_ROOT" && cargo build --release)
fi

echo "Instalando binario en $BIN_DST..."
install -Dm755 "$BIN_SRC" "$BIN_DST"

echo "Instalando ícono en $ICON_DST..."
mkdir -p "$(dirname "$ICON_DST")"
if command -v python3 >/dev/null 2>&1 && python3 -c "from PIL import Image" >/dev/null 2>&1; then
    python3 - "$ICON_SRC" "$ICON_DST" <<'PY'
import sys
from PIL import Image
img = Image.open(sys.argv[1]).convert("RGBA")
img.thumbnail((256, 256), Image.Resampling.LANCZOS)
img.save(sys.argv[2], format="PNG", optimize=True)
PY
else
    install -Dm644 "$ICON_SRC" "$ICON_DST"
fi

echo "Instalando lanzador en $DESKTOP_DST..."
mkdir -p "$(dirname "$DESKTOP_DST")"
sed "s|^Exec=notespdy |Exec=$BIN_DST |" "$DESKTOP_SRC" > "$DESKTOP_DST"
chmod 644 "$DESKTOP_DST"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$HOME/.local/share/applications" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" >/dev/null 2>&1 || true
fi

if [[ "$INSTALL_SYSTEMD" == "true" ]]; then
    echo "Instalando servicio de usuario en $SYSTEMD_DST..."
    mkdir -p "$SYSTEMD_DIR"
    cat > "$SYSTEMD_DST" <<EOF
[Unit]
Description=NoteSpdy — Fast native notes daemon for Hyprland/Wayland
PartOf=graphical-session.target
After=graphical-session.target

[Service]
Type=simple
ExecStart=$BIN_DST daemon
Restart=on-failure
RestartSec=2

[Install]
WantedBy=graphical-session.target
EOF
    if command -v systemctl >/dev/null 2>&1; then
        systemctl --user daemon-reload
        systemctl --user enable --now notespdy.service
        echo "Servicio notespdy.service habilitado e iniciado."
    fi
else
    echo "Tip: ejecuta '$0 --systemd' para instalar el daemon como servicio systemd --user, o añade 'exec-once = notespdy daemon' en Hyprland."
fi

echo "Instalación local completada."

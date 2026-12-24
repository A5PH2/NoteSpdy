# Integración de NoteSpdy en el OSD derecho de Caelestia (Quickshell)

Esta guía añade un botón circular minimalista (`edit_note`) justo arriba del control de volumen en el OSD derecho de **Caelestia**, reutilizando exactamente los mismos tokens visuales, colores del tema activo (`Colours.palette`), `StateLayer` y `MaterialIcon` del OSD.

- **Clic izquierdo:** `notespdy toggle --quick` (panel lateral derecho de notas rápidas) y oculta automáticamente el OSD (`root.screenState.osd = false`).
- **Clic derecho:** `notespdy toggle --modal` (Dashboard + Editor completo) y oculta automáticamente el OSD.

> Como el OSD se oculta automáticamente al abrir NoteSpdy, el margen derecho por defecto del panel `--quick` (`quick_right_margin`) es de `16` px (configurable en `~/.config/notespdy/config.toml`).

## 1. Preparar binario y autostart del daemon

Para que el botón responda al instante (incluso recién reiniciada la PC):

```bash
# Instalar el binario compilado en ~/.local/bin
cargo build --release
install -Dm755 target/release/notespdy ~/.local/bin/notespdy
```

Agrega `notespdy daemon` a tu autostart de Hyprland (`hyprland.conf` o `hyprland.lua`):

```ini
exec-once = notespdy daemon
```

> El snippet QML busca `notespdy` en `PATH` y, si Quickshell no hereda `~/.local/bin`, hace fallback automático a `$HOME/.local/bin/notespdy`.

## 2. Respaldar y parchear `modules/osd/Content.qml`

1. Localiza tu copia activa de Caelestia (normalmente `~/.config/quickshell/caelestia/modules/osd/Content.qml`; evita editar `/etc/xdg/quickshell/caelestia` directamente si usas una copia de usuario):

   ```bash
   cp ~/.config/quickshell/caelestia/modules/osd/Content.qml \
      ~/.config/quickshell/caelestia/modules/osd/Content.qml.bak.notespdy
   ```

2. Abre `~/.config/quickshell/caelestia/modules/osd/Content.qml`:
   - Añade `import Quickshell` en la cabecera junto a los demás `import`.
   - Pega el contenido de [osd-button.qml](./osd-button.qml) dentro del `ColumnLayout`, justo encima de `// Speaker volume`.

3. Recarga Caelestia:

   ```bash
   caelestia shell -r -d
   ```

## 3. Revertir cambios (Rollback)

Si deseas restaurar el OSD original en cualquier momento:

```bash
mv ~/.config/quickshell/caelestia/modules/osd/Content.qml.bak.notespdy \
   ~/.config/quickshell/caelestia/modules/osd/Content.qml
caelestia shell -r -d
```

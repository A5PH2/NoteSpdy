---
name: caelestia-hook
description: "Flujo seguro para localizar, respaldar, parchear y validar el OSD derecho de Caelestia (Quickshell/QML) al integrar el botón de NoteSpdy. Usar siempre antes de modificar cualquier archivo QML del escritorio."
---

# Integración Segura con Caelestia (Quickshell/QML)

1. **Localizar la instalación activa sin adivinar:**
   - Inspeccionar qué ruta está ejecutando Quickshell (`pgrep -af quickshell` o revisar `~/.config/quickshell/` y `/etc/xdg/quickshell/`).
   - Identificar el archivo QML del OSD derecho que contiene los deslizadores de volumen y brillo (normalmente bajo `modules/osd/`).
   - **Nunca** editar archivos de sistema bajo `/etc/xdg/` sin confirmar primero si existe un directorio personalizado del usuario (como `caelestia-custom` o `~/.config/quickshell/caelestia`).
2. **Respaldo obligatorio previo:**
   - Antes de modificar cualquier archivo `.qml`, copiarlo a `<archivo>.bak.notespdy`.
3. **Respetar el entorno de PATH:**
   - Recordar que Quickshell puede no heredar `~/.local/bin` en su `PATH`. Invocar `notespdy` de forma segura comprobando `PATH` y con fallback a `$HOME/.local/bin/notespdy` (desacoplado, sin bloquear la UI de QML).
4. **Validar recarga y rollback:**
   - Recargar Caelestia (`caelestia shell -r -d`) y revisar si hay errores de QML o bindings rotos.
   - Si aparece cualquier error que impida cargar el shell o el OSD, restaurar inmediatamente desde `.bak.notespdy` y corregir antes de reintentar.

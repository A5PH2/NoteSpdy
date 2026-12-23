# NoteSpdy — Especificación Técnica

Aplicación nativa de notas rápidas y gestor contextual para Hyprland/Wayland escrita 100% en Rust con GTK4 (`gtk4-rs`), `gtk4-layer-shell` y `sourceview5`. Diseñada para bajo consumo de RAM, estética minimalista (Notepad de Windows 11 + capacidades Markdown de Obsidian) y sincronización transparente sobre un vault local de Obsidian.

## 1. Almacenamiento y Compatibilidad con Obsidian

- **Configuración:** `~/.config/notespdy/config.toml`
  - `vault_path`: ruta absoluta al vault local de Obsidian (si no existe al primer arranque, mostrar diálogo simple para seleccionarla).
  - `quick_notes_dir`: subcarpeta relativa dentro del vault para notas rápidas nuevas (default: `"NoteSpdy"`).
  - `scope_to_quick_dir`: si es `true` (default), NoteSpdy escanea, vigila y lista únicamente archivos `.md` dentro de `vault_path/quick_notes_dir` (creando dicha subcarpeta automáticamente si no existe), funcionando como un espacio limpio de notas rápidas sin mezclar el resto del vault.
  - `autosave_debounce_ms`: `500`
  - `font_family`: familia tipográfica opcional para el editor (default: `"system"`, permitiendo configurar fuentes como `"Hack"`, `"Hack Nerd Font"`, `"JetBrains Mono"`, etc., con fallback limpio si no está instalada).
  - `font_size`: tamaño de fuente del editor en píxeles (default: `14`).
- **Sincronización bidireccional de título y nombre de archivo `.md`:**
  - Al editar el título en NoteSpdy (tras debounce, al perder foco o al presionar `Enter`), se actualiza `title` en el frontmatter YAML y se renombra atómicamente el archivo `.md` en disco al título sanitizado (resolviendo colisiones con sufijos ` (2)`, ` (3)`), actualizando el índice sin duplicados.
  - Si Obsidian renombra un archivo `.md`, al recargarlo NoteSpdy adopta el nuevo nombre del archivo como título si estaba vacío o coincidía con el nombre anterior.
- **Formato de archivos:** Markdown (`.md`) con frontmatter YAML compatible con Obsidian Properties:
  ```yaml
  ---
  title: "Ajustar reglas de Hyprland"
  tags: [hyprland, pendiente]
  created: 2026-12-22T01:30:00-07:00
  updated: 2026-12-22T01:40:00-07:00
  notespdy_pinned: true
  notespdy_quick: true
  notespdy_apps:
    - "kitty"
    - "dev.zed.Zed"
  notespdy_files:
    - path: "~/.config/hypr/hyprland.lua"
      done: false
  ---
  ```

## 2. Ventana Modal Flotante (Fase 1 — Dashboard + Editor Enfocado)

- **Ventana flotante estándar (`xdg_toplevel`):** La ventana modal (`notespdy toggle --modal`, `820×540`, `decorated = false`, `resizable = true`, `app_id = notespdy`) es una ventana `xdg_toplevel` estándar para que Hyprland permita moverla con `SUPER + clic`, redimensionarla y fijarla entre workspaces (`pin on`) sin bloquear nunca el teclado global del sistema. (`gtk4-layer-shell` con `KeyboardMode::OnDemand` se reserva para el panel lateral `--quick` de fases posteriores.)
- **Arquitectura de 2 vistas (`gtk4::Stack`, transición suave `180ms`):**
  - **Dashboard (`dashboard`):** Barra superior compacta (buscador `Ctrl+F`, filtros `Todas / Fijadas / Recientes`, botón `⚙` hacia ajustes inline, botón `+` / `Ctrl+N` y botón discreto `×` para ocultar con el mouse) + cuadrícula responsive (`gtk4::FlowBox`) de tarjetas oscuras translúcidas con título, indicador minimalista de fijada, vista previa de 3–4 líneas y fecha de modificación.
  - **Editor enfocado (`editor`):** Ocupa el 100% del modal sin barra lateral. Cabecera minimalista (`←`, título editable sincronizado con el nombre del archivo `.md`, fijar, eliminar con confirmación rápida, estado de guardado) y editor `GtkSourceView 5` limpio.
  - **Cierre y navegación por teclado garantizados:** `Ctrl+N` crea nota y salta al editor; `Ctrl+W` y `close-request` (`SUPER+Q`) guardan cambios pendientes y ocultan la ventana sin cerrar el daemon; `Esc` en Editor/Ajustes guarda y vuelve al Dashboard; `Esc` en Dashboard limpia el buscador si tiene texto o oculta el modal inmediatamente si está vacío.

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
  - `file_opener`: comando opcional para abrir archivos pendientes (default: `"auto"`, que usa `xdg-open`; acepta comandos como `"zeditor"`, `"code"`, `"kitty"`, etc., ejecutados sin shell).
  - `quick_right_margin`: margen derecho en píxeles para el panel lateral `--quick` (default: `16`, ya que el OSD de Caelestia se oculta automáticamente al abrir NoteSpdy).
  - `theme_mode`: modo de diseño (`"classic"` por defecto o `"dynamic"` adaptativo al wallpaper de Caelestia con recarga en caliente vía `ThemeWatcher` y fallback cristal oscuro translúcido).
  - `caelestia_scheme_path`: ruta opcional al `scheme.json` de Caelestia (por defecto `$XDG_STATE_HOME/caelestia/scheme.json` / `~/.local/state/caelestia/scheme.json`).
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

## 3. Remarcado Contextual por Aplicación y Archivos Pendientes (Fase 2)

- **Hyprland IPC (`src/hyprland/`):**
  - Conexión directa 100% Rust al socket Unix `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock` (fallback `/tmp/hypr/...`) en hilo en segundo plano para consultar `j/activewindow` y `j/clients`. Degradación limpia a estado vacío si Hyprland no está disponible.
  - Captura de snapshot `HyprContext` **antes** de mostrar la ventana (`window.present()`), ignorando `class == "notespdy"`, resolviendo 3 estados (case-insensitive):
    - `AppState::Active`: aplicación enfocada justo antes de abrir NoteSpdy.
    - `AppState::Open { workspaces: Vec<i32> }`: aplicación abierta en segundo plano y sus workspaces.
    - `AppState::Inactive`: aplicación cerrada actualmente.
  - Escáner de aplicaciones instaladas (`src/hyprland/desktop.rs`) con caché en memoria sobre `/usr/share/applications` y `~/.local/share/applications` (`Name`, `StartupWMClass`, `Icon`, con fallback al nombre base, omitiendo `NoDisplay=true`), exponiendo `resolve_app_meta(class)` para mostrar íconos reales y nombres legibles en tarjetas, barra superior y editor.
- **Prioridad y filtros en Dashboard:**
  - Filtros `Todas`, `App actual`, `Pendientes`, `Fijadas`, `Recientes` y filtro por aplicación específica (incluyendo apps cerradas/inactivas).
  - Ordenamiento por defecto (`Todas`): 1) fijadas, 2) vinculadas a app `Active`, 3) vinculadas a apps `Open`, 4) más recientes por `updated`.
  - Chips de estado visual con ícono real de la app (Activa / Abierta + `WS N` / Inactiva), badge discreto de archivos pendientes (`N pendientes`) y botones rápidos de ícono (Pin / Eliminar) con modal de confirmación centrado.
- **Metadatos, Archivos Pendientes y Vista Previa de Código en Editor:**
  - Franja minimalista bajo la cabecera con chips (ícono + nombre legible + `×`), selector `+ App` con buscador y botón toggle `Archivos (N)` que despliega el cajón de Archivos Pendientes (`gtk4::Revealer`, `180ms`) en la parte superior, inmediatamente debajo de la franja de metadatos.
  - Cada archivo pendiente (`notespdy_files`: `path`, `done`) permite marcar completado, abrir vista previa rápida de código de solo lectura (overlay estilo Spacedrive con `GtkSourceView 5`, números de línea, detección de lenguaje y lectura segura con límite de 256 KiB / detección binaria), abrir con `file_opener` (`auto` → `xdg-open` o editor configurado sin shell), copiar ruta al portapapeles, eliminar enlace o agregar rutas (teclado `Enter` o `gtk4::FileDialog`).

## 4. Panel Lateral de Notas Rápidas (`--quick`), Logo e Integración Caelestia (Fase 3 — Completada)

- **Comandos CLI / IPC:**
  - `notespdy toggle --quick`, `notespdy show --quick`, `notespdy hide --quick` y `notespdy new --quick` (crea una nota rápida nueva en disco al instante y abre el panel con foco en el editor).
- **Estado único compartido en el daemon:**
  - `--modal` y `--quick` comparten una sola instancia de `NoteIndex`, `VaultWatcher`, configuración y worker FIFO de I/O; cualquier edición o creación se sincroniza al instante entre ambas vistas sin duplicar watchers.
  - Exclusividad limpia: abrir `--quick` guarda y oculta `--modal` si estaba visible, y viceversa.
- **Capa segura `gtk4-layer-shell` (`src/ui/quick.rs`):**
  - Tamaño compacto (`380×460`), `Layer::Overlay`, **`KeyboardMode::OnDemand`** (prohibido `KeyboardMode::Exclusive`), anclada únicamente a `Edge::Right` (centrada verticalmente) con margen derecho `quick_right_margin` (default `16`), y fallback automático a ventana flotante estándar si el compositor no soporta `layer-shell`.
- **Interfaz multi-nota ágil:**
  - Cabecera compacta con selector para alternar notas rápidas, indicador de app activa, botón `+` (`Ctrl+N`), pin (`view-pin-symbolic`), botón Expandir al Modal (guarda, oculta `--quick` y abre `--modal` en esa nota) y botón `×`.
  - Título editable sincronizado con el nombre del `.md`, indicador sutil de guardado y editor `GtkSourceView 5` con autoguardado debounced. `Esc` y `Ctrl+W` guardan y ocultan `--quick`.
- **Identidad visual, `.desktop` e integración Caelestia:**
  - `assets/logo.png` en blanco puro (`#FFFFFF`) preservando transparencia (para la app y GitHub modo oscuro) y `assets/logo-dark.png` (original oscuro para GitHub modo claro), embebido en bienvenida y cabecera de Ajustes (`⚙`) junto a `NoteSpdy` y la versión del crate.
  - Plantilla `integrations/desktop/notespdy.desktop` para lanzadores de aplicaciones.
  - Integración reutilizable en `integrations/caelestia/` (`osd-button.qml` + `README.md`) añadiendo el botón circular nativo `edit_note` arriba del control de volumen en el OSD derecho de Caelestia (clic izquierdo: `--quick`, clic derecho: `--modal`, con fallback a `$HOME/.local/bin/notespdy`).

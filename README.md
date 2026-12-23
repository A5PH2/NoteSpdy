# NoteSpdy

Aplicación nativa de notas rápidas y gestor contextual para **Hyprland / Wayland**, escrita en **Rust** con **GTK4 (`gtk4-rs`)**, **GtkSourceView 5 (`sourceview5`)** y **`gtk4-layer-shell`**, sincronizada directamente sobre un vault local de **Obsidian**.

## Estado Actual: Fase 2 (Remarcado Contextual por Aplicación + Archivos Pendientes)

Funcionalidades implementadas hasta la Fase 2:

- **Ventana modal flotante estándar (`xdg_toplevel`, `820×540`, `app_id = notespdy`)**:
  - Sin decoraciones nativas (`decorated = false`) y redimensionable (`resizable = true`) para que Hyprland permita moverla con `SUPER + clic`, redimensionarla y fijarla entre workspaces (`pin = true`) sin bloquear nunca el teclado global del sistema.
  - Cierre garantizado sin matar el daemon: botón discreto `×`, `Esc`, `Ctrl + W` y señal `close-request` (`SUPER + Q`) guardan cambios pendientes y ocultan la ventana al instante.
- **Remarcado Contextual por Aplicación con Hyprland IPC (`src/hyprland/`)**:
  - Conexión directa 100% Rust al socket Unix de Hyprland (`j/activewindow` y `j/clients`) en segundo plano **antes** de mostrar el modal, capturando la aplicación real enfocada por el usuario (ignorando `notespdy`) y degradando limpiamente si Hyprland no está disponible.
  - Tres estados visuales en cada tarjeta del Dashboard y en el Editor:
    - **Activa**: aplicación enfocada justo antes de abrir NoteSpdy (borde y punto con acento nítido).
    - **Abierta**: aplicación abierta en segundo plano mostrando su workspace (`WS N`).
    - **Inactiva**: aplicación cerrada actualmente (tono monocromático atenuado).
  - Escáner con caché en memoria de aplicaciones instaladas (`.desktop` en `/usr/share/applications`, `~/.local/share/applications` y rutas Flatpak) extrayendo `Name`, `StartupWMClass` e `Icon=` para mostrar íconos reales y nombres legibles en tarjetas, barra superior y selector `+ App`.
- **Dashboard de tarjetas (`FlowBox`) con prioridad contextual**:
  - Indicador discreto en la barra superior con el ícono real de la app activa detectada.
  - Filtros `Todas`, `App actual`, `Pendientes`, `Fijadas`, `Recientes` y selector por aplicación específica (incluyendo apps cerradas/inactivas).
  - Ordenamiento automático en `Todas`: **1) fijadas**, **2) vinculadas a la app activa**, **3) vinculadas a apps abiertas**, **4) más recientes**.
  - Chips de íconos reales por app, badge discreto de archivos pendientes (`N pendientes`) y acciones rápidas en la esquina superior derecha de cada tarjeta (Pin para fijar/desfijar directo y Papelera con modal de confirmación centrado).
- **Editor enfocado (`GtkSourceView 5`) + Cajón de Archivos Pendientes + Vista Previa de Código**:
  - Franja compacta de metadatos bajo la cabecera con chips (ícono + nombre legible + `×`), selector `+ App` con buscador y clases personalizadas, y botón toggle `Archivos (N)` que despliega el cajón de Archivos Pendientes (`gtk4::Revealer`, `180ms`) en la parte superior, inmediatamente debajo de la franja de metadatos.
  - Cajón de Archivos Pendientes (`notespdy_files`): checkbox `done`, ruta abreviada con `~` clicable, **vista previa rápida de código de solo lectura** (overlay estilo Spacedrive con `GtkSourceView 5`, números de línea, detección automática de lenguaje, límite seguro de 256 KiB y detección de binarios), apertura configurable mediante `file_opener` (`auto` → `xdg-open` o editor como `zeditor`/`code` sin shell), copiar ruta al portapapeles, eliminar enlace y alta mediante texto (`Enter`) o `gtk4::FileDialog`.
- **Sincronización bidireccional con Obsidian**:
  - Al editar el título en NoteSpdy se actualiza `title` en el frontmatter YAML y se renombra atómicamente el archivo `.md` en disco (con sufijos ` (2)`, ` (3)` ante colisiones); si Obsidian renombra un `.md`, NoteSpdy adopta el nuevo nombre cuando corresponde.
  - Alcance limpio a `vault_path/quick_notes_dir` (`scope_to_quick_dir = true`), escritura atómica (`NamedTempFile::new_in` + `sync_all` + `persist` / `persist_noclobber`) y preservación íntegra de propiedades YAML ajenas de Obsidian.
- **Instancia única / daemon local resiliente (Unix socket IPC)**:
  - `notespdy toggle --modal` captura el contexto de Hyprland y abre u oculta el modal al instante, limpiando sockets huérfanos tras `pkill`/crash.

## Dependencias del Sistema

Asegúrate de tener instaladas las cabeceras y librerías de desarrollo de GTK4, GtkSourceView 5 y `gtk4-layer-shell`:

### Arch Linux
```bash
sudo pacman -S gtk4 gtksourceview5 gtk4-layer-shell pkgconf
```

### Fedora
```bash
sudo dnf install gtk4-devel gtksourceview5-devel gtk4-layer-shell-devel pkgconf-pkg-config
```

### Debian / Ubuntu
```bash
sudo apt install libgtk-4-dev libgtksourceview-5-dev libgtk4-layer-shell-dev pkg-config
```

Comprobación rápida con `pkg-config`:
```bash
pkg-config --modversion gtk4 gtksourceview-5 gtk4-layer-shell-0
```

## Compilación y Verificación

```bash
# Verificar compilación y lints estrictos
cargo clippy --all-targets -- -D warnings

# Ejecutar pruebas (usan siempre tempfile::tempdir(), nunca un vault real)
cargo test

# Compilar binario optimizado
cargo build --release
```

El binario compilado queda en `target/release/notespdy`.

## Uso

```bash
# Abrir u ocultar al instante el modal flotante (inicia el daemon si aún no está activo)
notespdy toggle --modal

# Iniciar el daemon residente en segundo plano con la ventana oculta (útil en autostart de Hyprland)
notespdy daemon

# Mostrar u ocultar explícitamente
notespdy show --modal
notespdy hide --modal
```

### Atajos de teclado dentro del modal

- `Ctrl + N`: crea una nota rápida nueva en `quick_notes_dir` y salta directo al editor con foco listo para escribir.
- `Ctrl + F`: muestra el Dashboard y enfoca el buscador.
- `Ctrl + W` / `SUPER + Q`: guarda cambios pendientes y oculta el modal sin cerrar el daemon.
- `Esc` en **Editor** o **Ajustes**: guarda cambios pendientes (incluido renombrado de título) y vuelve al Dashboard.
- `Esc` en **Dashboard**: si hay texto en el buscador lo limpia; si está vacío oculta el modal inmediatamente.

## Integración con Hyprland

La ventana modal (`--modal`) es una ventana `xdg_toplevel` estándar con `app_id` / `class` = `notespdy`, movible con `SUPER + clic` y redimensionable.

### `hyprland.conf` (Hyprland `>= 0.53`, probado en `0.57.2`)

```ini
exec-once = notespdy daemon
bind = SUPER, N, exec, notespdy toggle --modal

# Flotante, centrado y fijado entre workspaces (quita `pin on` si prefieres solo el workspace actual)
windowrule = float on, center on, pin on, size 820 540, match:class ^(notespdy)$
```

> **Hyprland `< 0.53` (sintaxis clásica `windowrulev2`):**
> ```ini
> windowrulev2 = float, class:^(notespdy)$
> windowrulev2 = center, class:^(notespdy)$
> windowrulev2 = pin, class:^(notespdy)$
> windowrulev2 = size 820 540, class:^(notespdy)$
> ```

### Configuración en Lua (`hyprland.lua`)

```lua
hl.window_rule({
  match = { class = "^(notespdy)$" },
  float = true,
  center = true,
  pin = true,
  size = { 820, 540 },
})
```

## Configuración (`~/.config/notespdy/config.toml`)

```toml
vault_path = "/ruta/a/tu/VaultObsidian"
quick_notes_dir = "NoteSpdy"
scope_to_quick_dir = true
autosave_debounce_ms = 500
font_family = "system"
font_size = 14
file_opener = "auto"
```

| Opción | Default | Descripción |
| --- | --- | --- |
| `vault_path` | *(ninguno)* | Ruta absoluta a tu vault local de Obsidian. Si no existe al arrancar, se muestra la vista de configuración inicial para seleccionarla. |
| `quick_notes_dir` | `"NoteSpdy"` | Subcarpeta relativa dentro del vault donde se guardan las notas rápidas. |
| `scope_to_quick_dir` | `true` | Si es `true`, NoteSpdy crea `quick_notes_dir` automáticamente y solo escanea/vigila `.md` dentro de esa carpeta. Ponlo en `false` para indexar todo el vault. |
| `autosave_debounce_ms` | `500` | Tiempo de espera (ms) antes de guardar automáticamente los cambios y sincronizar el nombre del archivo `.md`. |
| `font_family` | `"system"` | Tipografía del editor (`"system"` usa la fuente del sistema; puedes indicar `"Hack"`, `"Hack Nerd Font"`, `"JetBrains Mono"`, `"monospace"`, etc., con fallback seguro si no está instalada). |
| `font_size` | `14` | Tamaño de fuente del editor en píxeles. |
| `file_opener` | `"auto"` | Comando para abrir archivos pendientes (`"auto"` usa `xdg-open`; acepta editores configurables como `"zeditor"`, `"code"`, `"kitty"`, etc., ejecutados sin shell). También configurable desde `⚙` Ajustes. |

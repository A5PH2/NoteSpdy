# NoteSpdy

Aplicación nativa de notas rápidas y gestor contextual para **Hyprland / Wayland**, escrita en **Rust** con **GTK4 (`gtk4-rs`)**, **GtkSourceView 5 (`sourceview5`)** y **`gtk4-layer-shell`**, sincronizada directamente sobre un vault local de **Obsidian**.

## Estado Actual: Fase 1 (Dashboard Flotante + Editor Enfocado)

Funcionalidades implementadas en la Fase 1:

- **Ventana modal flotante estándar (`xdg_toplevel`, `820×540`, `app_id = notespdy`)**:
  - Ventana sin decoraciones nativas (`decorated = false`) y redimensionable (`resizable = true`) para que Hyprland permita moverla con `SUPER + clic`, redimensionarla y fijarla entre workspaces (`pin on`) sin bloquear nunca el teclado global del sistema.
  - Cierre garantizado sin matar el daemon: botón discreto `×`, `Esc`, `Ctrl + W` y señal `close-request` (`SUPER + Q`) guardan cambios pendientes y ocultan la ventana al instante.
- **Arquitectura de 2 vistas con `gtk4::Stack` (estética oscura translúcida y minimalista)**:
  - **Dashboard de tarjetas (`FlowBox`)**: barra superior compacta con buscador (`Ctrl + F`), filtros (`Todas`, `Fijadas`, `Recientes`), botón de ajustes inline (`⚙` para vault y tipografía `Sistema / Hack / Mono`), botón `+` (`Ctrl + N`) y botón `×`. Cuadrícula responsive de tarjetas con título, indicador sobrio de fijada, vista previa de hasta 4 líneas y fecha de modificación.
  - **Editor enfocado (`GtkSourceView 5`)**: ocupa el 100% del modal sin barra lateral, con botón `←`, título editable, fijar, eliminación segura con confirmación inline en 2 clics, indicador discreto de estado, tipografía dinámica configurable y autoguardado *debounced*.
- **Sincronización bidireccional de títulos con Obsidian**:
  - Al editar el título en NoteSpdy (tras debounce, al perder foco o al presionar `Enter`), se actualiza `title` en el frontmatter YAML y se renombra atómicamente el archivo `.md` en disco al título sanitizado (resolviendo colisiones con sufijos ` (2)`, ` (3)`) sin duplicar entradas en el índice ni disparar ecos en el watcher.
  - Si Obsidian renombra un archivo `.md`, NoteSpdy adopta el nuevo nombre del archivo como título cuando estaba vacío o coincidía con el nombre anterior.
- **Alcance limpio a carpeta de notas rápidas (`scope_to_quick_dir = true`)**:
  - Crea automáticamente `vault_path/quick_notes_dir` si no existe y escanea, vigila y lista únicamente los archivos `.md` dentro de esa carpeta sin mezclar el resto del vault de Obsidian.
  - Escritura atómica (`NamedTempFile::new_in` + `sync_all` + `persist` / `persist_noclobber`) y preservación íntegra de propiedades YAML ajenas a NoteSpdy (`extra`).
- **Instancia única / daemon local resiliente (Unix socket IPC)**:
  - `notespdy toggle --modal` abre u oculta el modal al instante, limpia automáticamente sockets huérfanos tras `pkill`/crash y maneja carreras de arranque con reintentos.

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

## Uso (Fase 1)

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

# Flotante y centrado (añade `pin on` si quieres mantenerlo visible al cambiar de workspace)
windowrule = float on, center on, size 820 540, match:class ^(notespdy)$
# Opcional: fijar entre workspaces
# windowrule = float on, center on, pin on, size 820 540, match:class ^(notespdy)$
```

> **Hyprland `< 0.53` (sintaxis clásica `windowrulev2`):**
> ```ini
> windowrulev2 = float, class:^(notespdy)$
> windowrulev2 = center, class:^(notespdy)$
> windowrulev2 = size 820 540, class:^(notespdy)$
> # Opcional: windowrulev2 = pin, class:^(notespdy)$
> ```

### Ejemplo breve en Lua (`hyprland.lua`)

```lua
local notespdy = {
  exec_once = "notespdy daemon",
  bind = "SUPER, N, exec, notespdy toggle --modal",
  windowrule = "float on, center on, size 820 540, match:class ^(notespdy)$",
  -- Opcional con pin entre workspaces:
  -- windowrule = "float on, center on, pin on, size 820 540, match:class ^(notespdy)$",
}
```

## Configuración (`~/.config/notespdy/config.toml`)

```toml
vault_path = "/ruta/a/tu/VaultObsidian"
quick_notes_dir = "NoteSpdy"
scope_to_quick_dir = true
autosave_debounce_ms = 500
font_family = "system"
font_size = 14
```

| Opción | Default | Descripción |
| --- | --- | --- |
| `vault_path` | *(ninguno)* | Ruta absoluta a tu vault local de Obsidian. Si no existe al arrancar, se muestra la vista de configuración inicial para seleccionarla. |
| `quick_notes_dir` | `"NoteSpdy"` | Subcarpeta relativa dentro del vault donde se guardan las notas rápidas. |
| `scope_to_quick_dir` | `true` | Si es `true`, NoteSpdy crea `quick_notes_dir` automáticamente y solo escanea/vigila `.md` dentro de esa carpeta. Ponlo en `false` para indexar todo el vault. |
| `autosave_debounce_ms` | `500` | Tiempo de espera (ms) antes de guardar automáticamente los cambios y sincronizar el nombre del archivo `.md`. |
| `font_family` | `"system"` | Tipografía del editor (`"system"` usa la fuente del sistema; puedes indicar `"Hack"`, `"Hack Nerd Font"`, `"JetBrains Mono"`, `"monospace"`, etc., con fallback seguro si no está instalada). |
| `font_size` | `14` | Tamaño de fuente del editor en píxeles. |

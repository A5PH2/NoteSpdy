<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/logo-dark.png" />
    <img src="assets/logo.png" alt="NoteSpdy" width="96" />
  </picture>
</p>

# NoteSpdy

Aplicación nativa de notas rápidas y gestor contextual para **Hyprland / Wayland**, escrita en **Rust** con **GTK4 (`gtk4-rs`)**, **GtkSourceView 5 (`sourceview5`)** y **`gtk4-layer-shell`**, sincronizada directamente sobre un vault local de **Obsidian**.

## Estado Actual: Fase 3 Completada (Modal Completo + Contexto/Archivos + Panel Rápido `--quick` + Caelestia OSD)

Funcionalidades implementadas (Fases 1–3):

- **Motor de temas dual (`classic` y `dynamic` adaptativo al wallpaper)**:
  - **Clásico (`classic`)**: estética oscura minimalista neutra.
  - **Dinámico (`dynamic`)**: lee la paleta real de Caelestia (`~/.local/state/caelestia/scheme.json` o `caelestia_scheme_path`), aplica superficies translúcidas teñidas con el wallpaper y vigila el archivo con `notify` para actualizar `--modal` y `--quick` en caliente al cambiar de fondo de pantalla (con fallback cristal oscuro si no hay Caelestia). Alternable al instante desde `⚙` Ajustes.
- **Panel lateral de Notas Rápidas (`--quick`, `380×460`, `gtk4-layer-shell`)**:
  - Anclado al borde derecho (`Edge::Right`, centrado verticalmente) con `Layer::Overlay`, **`KeyboardMode::OnDemand`** (nunca bloquea el teclado del resto del sistema) y margen derecho configurable `quick_right_margin` (default `16` px).
  - Estado único compartido en el daemon con `--modal` (un solo `NoteIndex`, `VaultWatcher` y worker de I/O) y exclusividad limpia entre ambas ventanas.
  - Cabecera compacta con selector desplegable de notas rápidas, indicador de app activa, `+` (`Ctrl + N`), Pin, botón **Expandir al Modal** (abre la nota en vista completa) y `×`, más título sincronizado `.md` y editor `GtkSourceView 5`.
  - Comando `notespdy new --quick` para crear una nota rápida en disco al instante y abrir el panel con foco listo para escribir.
- **Ventana modal flotante estándar (`--modal`, `xdg_toplevel`, `820×540`, `app_id = notespdy`)**:
  - Sin decoraciones nativas (`decorated = false`) y redimensionable (`resizable = true`) para mover con `SUPER + clic`, redimensionar y fijar entre workspaces (`pin = true`).
  - Cierre garantizado sin matar el daemon: botón discreto `×`, `Esc`, `Ctrl + W` y señal `close-request` (`SUPER + Q`).
- **Remarcado Contextual por Aplicación con Hyprland IPC (`src/hyprland/`)**:
  - Conexión directa 100% Rust al socket Unix de Hyprland (`j/activewindow` y `j/clients`) en segundo plano **antes** de mostrar `--modal` o `--quick`, resolviendo **Activa**, **Abierta (`WS N`)** e **Inactiva**.
  - Escáner con caché en memoria de aplicaciones instaladas (`.desktop` en `/usr/share/applications`, `~/.local/share/applications` y rutas Flatpak) extrayendo `Name`, `StartupWMClass` e `Icon=` para mostrar íconos reales y nombres legibles.
- **Dashboard de tarjetas (`FlowBox`) + Editor enfocado + Vista Previa de Código**:
  - Filtros `Todas`, `App actual`, `Pendientes`, `Fijadas`, `Recientes` y selector por aplicación específica, ordenados por prioridad (**fijadas → app activa → app abierta → recientes**).
  - Acciones rápidas Pin y Papelera en tarjetas y Editor con modal centrado de confirmación.
  - Cajón superior de **Archivos Pendientes** (`gtk4::Revealer`, `180ms`) con checkbox `done`, **vista previa rápida de código de solo lectura** (overlay estilo Spacedrive con `GtkSourceView 5`, números de línea, detección de lenguaje, límite 256 KiB y detección binaria), apertura configurable vía `file_opener` (`auto` → `xdg-open` o `zeditor`/`code` sin shell), copiar ruta y `gtk4::FileDialog`.
- **Sincronización bidireccional y segura con Obsidian**:
  - Renombrado atómico del archivo `.md` al editar el título (con sufijos ` (2)`, ` (3)` ante colisiones) y sincronización inversa cuando Obsidian renombra un archivo.
  - Alcance limpio a `vault_path/quick_notes_dir` (`scope_to_quick_dir = true`), escritura atómica (`NamedTempFile::new_in` + `sync_all` + `persist` / `persist_noclobber`) y preservación íntegra de propiedades YAML ajenas de Obsidian.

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

El binario compilado queda en `target/release/notespdy`. Para instalarlo localmente **sin `sudo`** (binario en `~/.local/bin/notespdy`, ícono 256×256 en `~/.local/share/icons/hicolor/256x256/apps/notespdy.png` y lanzador `.desktop`):

```bash
./scripts/install-local.sh

# Opcional: instalar y habilitar también el daemon como servicio systemd --user
./scripts/install-local.sh --systemd
```

## Integración con Caelestia (OSD derecho)

NoteSpdy incluye un snippet nativo para añadir un botón circular (`edit_note`) justo arriba del control de volumen en el OSD derecho de **Caelestia** (clic izquierdo: `--quick`, clic derecho: `--modal`). Consulta la guía paso a paso y el procedimiento de rollback en [integrations/caelestia/README.md](integrations/caelestia/README.md).

> **Autostart del daemon:** asegúrate de incluir `notespdy daemon` en tu autostart de Hyprland (`exec-once = notespdy daemon` o en `hyprland.lua`) para que el botón del OSD y los atajos de teclado respondan al instante al iniciar sesión.

## Uso

```bash
# Iniciar el daemon residente en segundo plano (recomendado en autostart de Hyprland)
notespdy daemon

# Modal completo (Dashboard + Editor enfocado)
notespdy toggle --modal
notespdy show --modal
notespdy hide --modal

# Panel lateral de notas rápidas (borde derecho)
notespdy toggle --quick
notespdy show --quick
notespdy hide --quick

# Crear una nota rápida nueva al instante y abrir el panel lateral con foco en el editor
notespdy new --quick
```

### Atajos de teclado

- **En `--modal`:**
  - `Ctrl + N`: crea una nota rápida nueva y salta directo al editor con foco listo para escribir.
  - `Ctrl + F`: muestra el Dashboard y enfoca el buscador.
  - `Ctrl + W` / `SUPER + Q`: guarda cambios pendientes y oculta el modal.
  - `Esc`: cierra overlay/popover → en Editor o Ajustes guarda y vuelve al Dashboard → en Dashboard limpia el buscador o oculta el modal.
- **En `--quick`:**
  - `Ctrl + N`: crea una nota rápida nueva y enfoca el editor.
  - `Esc` / `Ctrl + W`: guarda cambios pendientes y oculta el panel rápido.

## Integración con Hyprland

La ventana `--modal` es `xdg_toplevel` (`class = notespdy`, movible con `SUPER + clic` y redimensionable), mientras que `--quick` usa `gtk4-layer-shell` (`namespace = notespdy-quick`, `KeyboardMode::OnDemand`, anclado al borde derecho con `quick_right_margin`).

### `hyprland.conf` (Hyprland `>= 0.53`, probado en `0.57.2`)

```ini
exec-once = notespdy daemon

bind = SUPER, N, exec, notespdy toggle --modal
bind = SUPER SHIFT, N, exec, notespdy toggle --quick
bind = SUPER ALT, N, exec, notespdy new --quick

# Modal completo flotante, centrado, fijado entre workspaces y con blur/translucidez para modo dynamic
windowrule = float on, center on, pin on, size 820 540, opacity 0.98 0.94, match:class ^(notespdy)$

# Desenfoque (blur) de fondo sobre el panel lateral layer-shell --quick (recomendado para modo dynamic)
layerrule = blur on, ignore_alpha 0.2, match:namespace ^(notespdy-quick)$
```

> **Nota sobre blur en modo `dynamic`:** asegúrate de tener `decoration:blur:enabled = true` en tu configuración de Hyprland para que el fondo translúcido de `--modal` y `--quick` muestre desenfoque real sobre las ventanas y el wallpaper.

> **Hyprland `< 0.53` (sintaxis clásica):**
> ```ini
> windowrulev2 = float, class:^(notespdy)$
> windowrulev2 = center, class:^(notespdy)$
> windowrulev2 = pin, class:^(notespdy)$
> windowrulev2 = size 820 540, class:^(notespdy)$
> windowrulev2 = opacity 0.98 0.94, class:^(notespdy)$
> layerrule = blur, notespdy-quick
> layerrule = ignorealpha 0.2, notespdy-quick
> ```

### Configuración en Lua (`hyprland.lua`)

```lua
hl.window_rule({
  match = { class = "^(notespdy)$" },
  float = true,
  center = true,
  pin = true,
  size = { 820, 540 },
  opacity = { 0.98, 0.94 },
})

hl.layer_rule({
  match = { namespace = "^(notespdy-quick)$" },
  blur = true,
  ignore_alpha = 0.2,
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
quick_right_margin = 16
theme_mode = "classic"
# caelestia_scheme_path = "~/.local/state/caelestia/scheme.json"
```

| Opción | Default | Descripción |
| --- | --- | --- |
| `vault_path` | *(ninguno)* | Ruta absoluta a tu vault local de Obsidian. Si no existe al arrancar, se muestra la vista de bienvenida para seleccionarla. |
| `quick_notes_dir` | `"NoteSpdy"` | Subcarpeta relativa dentro del vault donde se guardan las notas rápidas. |
| `scope_to_quick_dir` | `true` | Si es `true`, NoteSpdy crea `quick_notes_dir` automáticamente y solo escanea/vigila `.md` dentro de esa carpeta. Ponlo en `false` para indexar todo el vault. |
| `autosave_debounce_ms` | `500` | Tiempo de espera (ms) antes de guardar automáticamente los cambios y sincronizar el nombre del archivo `.md`. |
| `font_family` | `"system"` | Tipografía del editor (`"system"` usa la fuente del sistema; puedes indicar `"Hack"`, `"Hack Nerd Font"`, `"JetBrains Mono"`, `"monospace"`, etc., con fallback seguro si no está instalada). |
| `font_size` | `14` | Tamaño de fuente del editor en píxeles. |
| `file_opener` | `"auto"` | Comando para abrir archivos pendientes (`"auto"` usa `xdg-open`; acepta editores configurables como `"zeditor"`, `"code"`, `"kitty"`, etc., ejecutados sin shell). También configurable desde `⚙` Ajustes. |
| `quick_right_margin` | `16` | Margen derecho en píxeles del panel lateral `--quick`. |
| `theme_mode` | `"classic"` | Modo de diseño: `"classic"` (oscuro neutro) o `"dynamic"` (adaptativo al wallpaper de Caelestia con recarga en caliente). Cambiable en vivo desde `⚙` Ajustes. |
| `caelestia_scheme_path` | *(auto)* | Ruta opcional al archivo `scheme.json` de Caelestia (por defecto detecta `$XDG_STATE_HOME/caelestia/scheme.json` o `~/.local/state/caelestia/scheme.json`). |

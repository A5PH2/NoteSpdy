---
trigger: glob
globs: "**/*.rs, Cargo.toml, **/*.css"
description: "Convenciones técnicas de Rust, GTK4, gtk4-layer-shell y CSS nativo para NoteSpdy."
---

# Reglas Técnicas Rust + GTK4 + Hyprland

- **Edición y dependencias:** Usar `gtk4`, `sourceview5`, `gtk4-layer-shell`, `serde`, `serde_yaml` (o `serde_yml`), `toml`, `notify`, `chrono`, `anyhow`, `thiserror`.
- **Orden de enlazado con `gtk4-layer-shell`:** Inicializar `gtk4_layer_shell::init_for_window()` antes de realizar (`realize`) la ventana de notas rápidas (`--quick`, Fase 3). Si no se ejecuta en Wayland o el compositor no soporta layer-shell, hacer fallback limpio a ventana flotante estándar.
- **PROHIBIDO `KeyboardMode::Exclusive`:** Nunca usar `gtk4_layer_shell::KeyboardMode::Exclusive` en ninguna ventana de NoteSpdy (bloquea el teclado del resto del sistema e impide atajos/movimiento del compositor). Cuando se utilice `gtk4-layer-shell`, usar siempre `KeyboardMode::OnDemand`. La ventana modal completa (`--modal`) debe ser siempre una ventana flotante estándar (`xdg_toplevel`) para permitir moverla con `SUPER + clic` y redimensionarla en Hyprland.
- **CSS de GTK4:** Usar solo propiedades soportadas por GTK4 (`border-radius`, `background-color: rgba(...)`, `padding`, `margin`, `transition`). Evitar propiedades exclusivas de navegadores web como `backdrop-filter`, `gap` inválido o `box-shadow` mal formado que generen warnings en consola de GTK.
- **Autoguardado:** Aplicar debounce (default `500 ms`) y comparar hash o contenido antes de escribir a disco para no disparar bucles infinitos con el `File Watcher`.
- **Seguridad con archivos:** Validar y normalizar rutas (`~` expandido) antes de invocar `xdg-open`.

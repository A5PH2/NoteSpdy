---
name: rust-gtk-verify
description: "Ejecuta la verificación completa de compilación, clippy, pruebas unitarias y chequeo de dependencias GTK4/Wayland en NoteSpdy. Usar siempre antes de dar por completada una fase o módulo."
---

# Verificación de NoteSpdy (Rust + GTK4)

1. Comprobar que `pkg-config` detecta las librerías del sistema:
   ```bash
   pkg-config --modversion gtk4 gtksourceview-5 gtk4-layer-shell-0
   ```

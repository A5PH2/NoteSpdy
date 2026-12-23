# NoteSpdy — Guía Global y Restricciones

## Contexto del Proyecto

Lee siempre `SPEC.md` antes de diseñar o modificar módulos. `NoteSpdy` es una app nativa de Linux/Wayland (Hyprland) en Rust puro con GTK4 (`gtk4-rs`), `gtk4-layer-shell` y `sourceview5`.

## Prohibiciones Estrictas (Qué EVITAR)

1. **Nada de stacks web ni Electron/Tauri:** No introducir HTML/JS/WebKitGTK ni dependencias pesadas de servidor HTTP. Todo el proyecto es Rust + GTK4 + CSS nativo de GTK.
2. **Nunca corromper el vault del usuario:**
   - Prohibido escribir archivos `.md` directamente con `fs::write` sin escritura atómica (`temp file + rename`).
   - Prohibido borrar o sobreescribir campos YAML desconocidos del frontmatter de Obsidian.
   - Prohibido ejecutar pruebas unitarias o de integración contra un vault real del usuario; usar siempre `tempfile::tempdir()`.
3. **Nada de bloqueos en el hilo de UI de GTK:** Nunca hacer I/O pesado, escaneo del vault ni llamadas síncronas a `hyprctl` dentro del main loop de GTK. Usar hilos en segundo plano / canales (`async_channel` o `glib::MainContext`).
4. **Cero `unwrap()` / `expect()` en código de producción:** Propagar errores con `anyhow` o `thiserror` y degradar con elegancia (por ejemplo, si Hyprland IPC falla o no está disponible, la app debe seguir funcionando sin crashear).
5. **No mezclar fases:** Implementar estrictamente la fase solicitada por el usuario sin adelantar features de fases futuras ni dejar código muerto.
6. **No inventar APIs antiguas:** Verificar las versiones reales en `Cargo.toml` y compilar con `cargo check` antes de dar una tarea por terminada.

## Estándar de Entrega

- Mantener el código modular (`src/core/`, `src/hyprland/`, `src/ui/`, `src/config.rs`, `src/ipc.rs`).
- Cada cambio debe compilar sin warnings con `cargo clippy --all-targets -- -D warnings` y pasar `cargo test`.
- Actualizar `README.md` al cerrar cada fase con comandos de compilación, dependencias y uso real.

//! Motor de temas dinámicos para NoteSpdy: lectura de paleta Caelestia (`scheme.json`),
//! generación de CSS GTK4 válido y watcher no bloqueante para recarga en vivo.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use async_channel::Sender;
use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::Value;

/// Color RGB de 24 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Parsea un color hexadecimal de 6 dígitos con o sin `#` inicial (ej. `"020305"` o `"#b1c8ec"`).
    pub fn parse_hex(raw: &str) -> Option<Self> {
        let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
        if hex.len() != 6 || !hex.is_ascii() {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some(Self { r, g, b })
    }

    /// Formatea el color como `rgba(r, g, b, alpha)` compatible con GTK4 CSS.
    pub fn rgba(self, alpha: f32) -> String {
        format!(
            "rgba({}, {}, {}, {:.2})",
            self.r,
            self.g,
            self.b,
            alpha.clamp(0.0, 1.0)
        )
    }

    /// Formatea el color como `#rrggbb`.
    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// Paleta dinámica derivada de Caelestia Material You (o fallback de cristal oscuro).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicPalette {
    pub surface: Rgb,
    pub surface_container: Rgb,
    pub surface_container_high: Rgb,
    pub primary: Rgb,
    pub on_primary: Rgb,
    pub primary_container: Rgb,
    pub on_surface: Rgb,
    pub on_surface_variant: Rgb,
    pub outline: Rgb,
    pub outline_variant: Rgb,
    pub error: Rgb,
    pub is_light: bool,
}

impl DynamicPalette {
    /// Paleta translúcida de cristal oscuro para usuarios sin Caelestia o cuando `scheme.json` no existe.
    pub const fn fallback_glass() -> Self {
        Self {
            surface: Rgb::new(14, 16, 22),
            surface_container: Rgb::new(22, 25, 34),
            surface_container_high: Rgb::new(30, 34, 46),
            primary: Rgb::new(166, 192, 232),
            on_primary: Rgb::new(20, 32, 50),
            primary_container: Rgb::new(50, 68, 96),
            on_surface: Rgb::new(230, 234, 242),
            on_surface_variant: Rgb::new(164, 170, 184),
            outline: Rgb::new(112, 118, 130),
            outline_variant: Rgb::new(66, 72, 84),
            error: Rgb::new(236, 114, 110),
            is_light: false,
        }
    }

    /// Parsea el JSON de esquema de Caelestia (aceptando `"colours"` o `"colors"` y hex con o sin `#`).
    pub fn parse_json(raw: &str) -> Result<Self> {
        let root: Value =
            serde_json::from_str(raw).context("failed to parse Caelestia scheme JSON")?;
        let colours = root
            .get("colours")
            .or_else(|| root.get("colors"))
            .and_then(Value::as_object)
            .context("Caelestia scheme JSON missing 'colours' object")?;

        let is_light = root
            .get("mode")
            .and_then(Value::as_str)
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("light"));

        let fallback = Self::fallback_glass();

        let pick = |keys: &[&str], default_val: Rgb| -> Rgb {
            for key in keys {
                if let Some(hex_str) = colours.get(*key).and_then(Value::as_str)
                    && let Some(rgb) = Rgb::parse_hex(hex_str)
                {
                    return rgb;
                }
            }
            default_val
        };

        let surface = pick(&["surface", "background"], fallback.surface);
        let surface_container = pick(
            &["surfaceContainer", "surfaceContainerLow", "surface"],
            fallback.surface_container,
        );
        let surface_container_high = pick(
            &[
                "surfaceContainerHigh",
                "surfaceContainerHighest",
                "surfaceContainer",
            ],
            fallback.surface_container_high,
        );

        Ok(Self {
            surface,
            surface_container,
            surface_container_high,
            primary: pick(&["primary"], fallback.primary),
            on_primary: pick(&["onPrimary"], fallback.on_primary),
            primary_container: pick(&["primaryContainer", "primary"], fallback.primary_container),
            on_surface: pick(&["onSurface"], fallback.on_surface),
            on_surface_variant: pick(&["onSurfaceVariant", "onSurface"], fallback.on_surface_variant),
            outline: pick(&["outline"], fallback.outline),
            outline_variant: pick(&["outlineVariant", "outline"], fallback.outline_variant),
            error: pick(&["error"], fallback.error),
            is_light,
        })
    }

    /// Carga la paleta desde `path`. Si el archivo no existe o es inválido, registra `debug`
    /// y retorna `DynamicPalette::fallback_glass()` sin pánico ni error fatal.
    pub fn load_from_path(path: &Path) -> Self {
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) => {
                tracing::debug!(
                    path = %path.display(),
                    error = %err,
                    "Caelestia scheme file unavailable; using fallback glass palette"
                );
                return Self::fallback_glass();
            }
        };

        match Self::parse_json(&raw) {
            Ok(palette) => palette,
            Err(err) => {
                tracing::debug!(
                    path = %path.display(),
                    error = %err,
                    "Invalid Caelestia scheme JSON; using fallback glass palette"
                );
                Self::fallback_glass()
            }
        }
    }
}

/// Genera CSS 100% válido para GTK4 (sin `backdrop-filter` ni propiedades no soportadas)
/// adaptando los selectores reales de NoteSpdy a `palette` con estética translúcida estilo Caelestia.
pub fn build_dynamic_css(palette: &DynamicPalette) -> String {
    let win_bg = palette.surface.rgba(if palette.is_light { 0.84 } else { 0.80 });
    let win_border = palette.outline_variant.rgba(0.55);
    let topbar_bg = palette.surface_container.rgba(0.36);
    let divider_border = palette.outline_variant.rgba(0.38);

    let card_bg = palette.surface_container.rgba(0.76);
    let card_hover_bg = palette.surface_container_high.rgba(0.88);
    let card_border = palette.outline_variant.rgba(0.42);
    let card_hover_border = palette.primary.rgba(0.52);

    let pill_bg = palette.surface_container_high.rgba(0.54);
    let pill_hover_bg = palette.surface_container_high.rgba(0.82);
    let pill_checked_bg = palette.primary.rgba(0.24);
    let pill_checked_border = palette.primary.rgba(0.62);

    let primary_btn_bg = palette.primary.rgba(0.24);
    let primary_btn_hover_bg = palette.primary.rgba(0.36);
    let primary_btn_border = palette.primary.rgba(0.58);

    let input_bg = palette.surface_container_high.rgba(0.58);
    let input_focus_bg = palette.surface_container_high.rgba(0.84);
    let input_focus_border = palette.primary.rgba(0.64);

    let popover_bg = palette.surface_container.rgba(0.95);
    let drawer_bg = palette.surface_container.rgba(0.74);
    let backdrop_bg = palette.surface.rgba(0.70);

    let text_primary = palette.on_surface.hex();
    let text_muted = palette.on_surface_variant.rgba(0.86);
    let text_subtle = palette.on_surface_variant.rgba(0.72);
    let on_primary_hex = palette.on_primary.hex();
    let primary_hex = palette.primary.hex();
    let primary_soft_bg = palette.primary_container.rgba(0.44);
    let primary_sel_bg = palette.primary.rgba(0.34);

    let err_bg = palette.error.rgba(0.26);
    let err_hover_bg = palette.error.rgba(0.38);
    let err_border = palette.error.rgba(0.58);
    let err_hex = palette.error.hex();

    let scroll_idle = palette.outline.rgba(0.34);
    let scroll_hover = palette.primary.rgba(0.56);

    format!(
        r#"/* NoteSpdy — Tema Dinámico Caelestia (GTK4 CSS válido) */

window.notespdy-window,
window.notespdy-quick-window {{
    background-color: {win_bg};
    color: {text_primary};
    border: 1px solid {win_border};
}}

.notespdy-topbar,
.notespdy-quick-topbar,
.notespdy-quick-title-row,
.notespdy-meta-bar {{
    background-color: {topbar_bg};
    border-bottom: 1px solid {divider_border};
}}

.notespdy-version-badge,
.notespdy-pending-badge {{
    background-color: {pill_bg};
    border: 1px solid {card_border};
    color: {text_muted};
}}

.notespdy-active-app-badge {{
    background-color: {primary_soft_bg};
    border: 1px solid {primary_btn_border};
    color: {text_primary};
}}

.notespdy-dot-active {{
    background-color: {primary_hex};
}}

.notespdy-search,
.notespdy-file-entry {{
    background-color: {input_bg};
    color: {text_primary};
    border: 1px solid {card_border};
}}

.notespdy-search:focus-within,
.notespdy-file-entry:focus {{
    background-color: {input_focus_bg};
    border-color: {input_focus_border};
}}

.notespdy-pill-btn,
.notespdy-menu-pill > button,
.notespdy-header-btn,
.notespdy-icon-btn {{
    background-color: {pill_bg};
    color: {text_muted};
    border: 1px solid {card_border};
}}

.notespdy-pill-btn:hover,
.notespdy-menu-pill > button:hover,
.notespdy-header-btn:hover,
.notespdy-icon-btn:hover {{
    background-color: {pill_hover_bg};
    border-color: {card_hover_border};
    color: {text_primary};
}}

.notespdy-pill-btn:checked,
.notespdy-menu-pill-active > button,
.notespdy-icon-btn:checked,
button.notespdy-pin-active {{
    background-color: {pill_checked_bg};
    border-color: {pill_checked_border};
    color: {text_primary};
}}

.notespdy-primary-btn,
.notespdy-add-btn {{
    background-color: {primary_btn_bg};
    border: 1px solid {primary_btn_border};
    color: {text_primary};
}}

.notespdy-primary-btn:hover,
.notespdy-add-btn:hover {{
    background-color: {primary_btn_hover_bg};
    border-color: {primary_hex};
    color: {on_primary_hex};
}}

popover.notespdy-popover > contents {{
    background-color: {popover_bg};
    color: {text_primary};
    border: 1px solid {win_border};
}}

button.notespdy-popover-item {{
    color: {text_primary};
}}

button.notespdy-popover-item:hover {{
    background-color: {pill_checked_bg};
    border-color: {pill_checked_border};
    color: {text_primary};
}}

.notespdy-popover-sub {{
    color: {text_subtle};
}}

.notespdy-card,
.notespdy-section-card {{
    background-color: {card_bg};
    border: 1px solid {card_border};
    color: {text_primary};
}}

.notespdy-card:hover {{
    background-color: {card_hover_bg};
    border-color: {card_hover_border};
}}

.notespdy-card-title,
.notespdy-section-title,
.notespdy-empty-title {{
    color: {text_primary};
}}

.notespdy-card-preview,
.notespdy-section-desc,
.notespdy-empty-desc {{
    color: {text_muted};
}}

.notespdy-card-date,
.notespdy-status-label {{
    color: {text_subtle};
}}

.notespdy-status-saving {{
    color: {primary_hex};
}}

.notespdy-status-error {{
    color: {err_hex};
}}

button.notespdy-card-action,
.notespdy-mini-btn {{
    color: {text_subtle};
}}

button.notespdy-card-action:hover,
.notespdy-mini-btn:hover {{
    background-color: {pill_hover_bg};
    border-color: {card_hover_border};
    color: {text_primary};
}}

.notespdy-app-chip-active {{
    background-color: {pill_checked_bg};
    border: 1px solid {primary_hex};
    color: {text_primary};
}}

.notespdy-app-chip-open {{
    background-color: {primary_soft_bg};
    border: 1px solid {card_hover_border};
    color: {text_primary};
}}

.notespdy-app-chip-inactive {{
    background-color: {pill_bg};
    border: 1px solid {card_border};
    color: {text_subtle};
}}

button.notespdy-chip-remove {{
    color: {text_subtle};
}}

button.notespdy-chip-remove:hover {{
    color: {text_primary};
}}

.notespdy-title-entry {{
    color: {text_primary};
}}

.notespdy-title-entry:hover {{
    background-color: {pill_bg};
}}

.notespdy-title-entry:focus {{
    background-color: {input_focus_bg};
    border-color: {input_focus_border};
}}

textview.notespdy-editor,
textview.notespdy-editor text,
textview.notespdy-preview-view,
textview.notespdy-preview-view text {{
    color: {text_primary};
}}

textview.notespdy-editor text selection {{
    background-color: {primary_sel_bg};
    color: {text_primary};
}}

.notespdy-files-drawer {{
    background-color: {drawer_bg};
    border-bottom: 1px solid {divider_border};
}}

.notespdy-file-row {{
    background-color: {pill_bg};
    border: 1px solid {card_border};
}}

button.notespdy-file-link-btn:hover {{
    background-color: {pill_hover_bg};
}}

.notespdy-file-path {{
    color: {text_primary};
}}

.notespdy-file-done {{
    color: {text_subtle};
}}

.notespdy-overlay-backdrop {{
    background-color: {backdrop_bg};
}}

.notespdy-preview-card,
.notespdy-confirm-card {{
    background-color: {popover_bg};
    border: 1px solid {win_border};
    color: {text_primary};
}}

.notespdy-preview-header,
.notespdy-preview-banner {{
    background-color: {topbar_bg};
    border-bottom: 1px solid {divider_border};
    color: {text_muted};
}}

.notespdy-danger-btn,
button.notespdy-trash-btn:hover {{
    background-color: {err_bg};
    border-color: {err_border};
    color: {text_primary};
}}

.notespdy-danger-btn:hover {{
    background-color: {err_hover_bg};
    border-color: {err_hex};
    color: {text_primary};
}}

scrollbar slider {{
    background-color: {scroll_idle};
}}

scrollbar slider:hover {{
    background-color: {scroll_hover};
}}
"#
    )
}

/// Observa el directorio padre de `scheme.json` de forma no bloqueante (soporta rename atómico de Caelestia).
/// Si el directorio padre no existe o falla el watcher, degrada con elegancia sin error fatal.
pub struct ThemeWatcher {
    _watcher: Option<RecommendedWatcher>,
    scheme_path: PathBuf,
}

impl ThemeWatcher {
    /// Inicia el watcher en el directorio padre de `scheme_path` enviando `()` por `tx` al detectar cambios.
    pub fn start(scheme_path: PathBuf, tx: Sender<()>) -> Self {
        let Some(parent) = scheme_path.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Self {
                _watcher: None,
                scheme_path,
            };
        };

        if !parent.is_dir() {
            tracing::debug!(
                dir = %parent.display(),
                "Caelestia scheme parent directory does not exist; theme watcher inactive"
            );
            return Self {
                _watcher: None,
                scheme_path,
            };
        }

        let target_name: Option<OsString> = scheme_path.file_name().map(OsString::from);
        let mut watcher = match notify::recommended_watcher(move |res: notify::Result<Event>| {
            handle_theme_event(res, target_name.as_deref(), &tx);
        }) {
            Ok(w) => w,
            Err(err) => {
                tracing::debug!(error = %err, "Failed to create theme watcher");
                return Self {
                    _watcher: None,
                    scheme_path,
                };
            }
        };

        if let Err(err) = watcher.watch(parent, RecursiveMode::NonRecursive) {
            tracing::debug!(
                dir = %parent.display(),
                error = %err,
                "Failed to watch Caelestia scheme directory"
            );
            return Self {
                _watcher: None,
                scheme_path,
            };
        }

        Self {
            _watcher: Some(watcher),
            scheme_path,
        }
    }

    /// Retorna la ruta al archivo `scheme.json` observado.
    pub fn scheme_path(&self) -> &Path {
        &self.scheme_path
    }

    /// Indica si el watcher está activo observando el sistema de archivos.
    pub fn is_active(&self) -> bool {
        self._watcher.is_some()
    }
}

fn handle_theme_event(
    res: notify::Result<Event>,
    target_name: Option<&std::ffi::OsStr>,
    tx: &Sender<()>,
) {
    let event = match res {
        Ok(ev) => ev,
        Err(err) => {
            tracing::debug!(error = %err, "Theme watcher reported an error");
            return;
        }
    };

    if event.need_rescan() {
        let _ = tx.try_send(());
        return;
    }

    let is_write_like = matches!(
        event.kind,
        EventKind::Create(_)
            | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_) | ModifyKind::Any)
    );
    if !is_write_like {
        return;
    }

    let matches_target = match target_name {
        Some(expected) => event
            .paths
            .iter()
            .any(|p| p.file_name() == Some(expected)),
        None => false,
    };

    if matches_target {
        let _ = tx.try_send(());
    }
}

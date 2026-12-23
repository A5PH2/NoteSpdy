//! Escáner de archivos `.desktop` para autocompletado, íconos y resolución de metadatos de aplicaciones.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::hyprland::ipc::HyprContext;

/// Aplicación instalable/seleccionable descubierta en archivos `.desktop` o ventanas de Hyprland.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopApp {
    pub name: String,
    pub wm_class: String,
    pub icon_name: Option<String>,
    pub desktop_stem: String,
}

/// Metadatos visuales resueltos para mostrar una aplicación en chips y encabezados de la UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppMeta {
    pub display_name: String,
    pub icon_name: Option<String>,
}

static INSTALLED_APPS_CACHE: OnceLock<Vec<DesktopApp>> = OnceLock::new();

/// Escanea directorios de archivos `.desktop` en orden de precedencia, omitiendo entradas ocultas
/// o que no sean `Type=Application`, deduplicando por `wm_class` (case-insensitive) y ordenando por `name`.
pub fn scan_desktop_dirs(dirs: &[PathBuf]) -> Vec<DesktopApp> {
    let mut seen_classes: HashSet<String> = HashSet::new();
    let mut apps: Vec<DesktopApp> = Vec::new();

    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };

        let mut desktop_files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("desktop"))
            })
            .collect();
        desktop_files.sort();

        for path in desktop_files {
            let Some(app) = parse_desktop_file(&path) else {
                continue;
            };
            let key = app.wm_class.to_lowercase();
            if seen_classes.insert(key) {
                apps.push(app);
            }
        }
    }

    apps.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.wm_class.to_lowercase().cmp(&b.wm_class.to_lowercase()))
    });

    apps
}

fn installed_apps_slice() -> &'static [DesktopApp] {
    INSTALLED_APPS_CACHE.get_or_init(|| {
        let mut dirs = Vec::new();
        if let Some(data_local) = dirs::data_local_dir() {
            dirs.push(data_local.join("applications"));
        } else if let Some(home) = dirs::home_dir() {
            dirs.push(home.join(".local/share/applications"));
        }
        dirs.push(PathBuf::from("/usr/share/applications"));
        dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
        if let Some(home) = dirs::home_dir() {
            dirs.push(home.join(".local/share/flatpak/exports/share/applications"));
        }
        scan_desktop_dirs(&dirs)
    })
}

/// Retorna las aplicaciones instaladas en directorios estándar (`.local`, `/usr/share`, Flatpak)
/// usando caché en memoria (`OnceLock`).
pub fn installed_apps_cached() -> Vec<DesktopApp> {
    installed_apps_slice().to_vec()
}

/// Resuelve nombre visible e ícono para una clase de ventana usando la caché en memoria de `.desktop`.
pub fn resolve_app_meta(class: &str) -> AppMeta {
    resolve_app_meta_from(class, installed_apps_slice())
}

/// Resuelve nombre visible e ícono para una clase de ventana contra una lista dada de `DesktopApp`.
pub fn resolve_app_meta_from(class: &str, apps: &[DesktopApp]) -> AppMeta {
    let trimmed = class.trim();
    if trimmed.is_empty() {
        return AppMeta {
            display_name: String::new(),
            icon_name: None,
        };
    }

    // 1. Match exacto case-insensitive contra `wm_class`.
    if let Some(app) = apps
        .iter()
        .find(|app| app.wm_class.eq_ignore_ascii_case(trimmed))
    {
        return AppMeta {
            display_name: app.name.clone(),
            icon_name: app.icon_name.clone(),
        };
    }

    // 2. Match exacto case-insensitive contra `desktop_stem`.
    if let Some(app) = apps
        .iter()
        .find(|app| app.desktop_stem.eq_ignore_ascii_case(trimmed))
    {
        return AppMeta {
            display_name: app.name.clone(),
            icon_name: app.icon_name.clone(),
        };
    }

    // 3. Match por último segmento tras `.` (ej. `dev.zed.Zed` -> `zed`) o tokens conocidos.
    let last_seg = last_dot_segment(trimmed);
    if let Some(app) = apps.iter().find(|app| {
        app.wm_class.eq_ignore_ascii_case(last_seg)
            || app.desktop_stem.eq_ignore_ascii_case(last_seg)
            || last_dot_segment(&app.wm_class).eq_ignore_ascii_case(last_seg)
            || last_dot_segment(&app.desktop_stem).eq_ignore_ascii_case(last_seg)
    }) {
        return AppMeta {
            display_name: app.name.clone(),
            icon_name: app.icon_name.clone(),
        };
    }

    if let Some(known) = known_display_name(trimmed).or_else(|| known_display_name(last_seg)) {
        let icon_name = apps
            .iter()
            .find(|app| {
                app.name.eq_ignore_ascii_case(known)
                    || app.wm_class.to_lowercase().contains(&last_seg.to_lowercase())
                    || app
                        .desktop_stem
                        .to_lowercase()
                        .contains(&last_seg.to_lowercase())
            })
            .and_then(|app| app.icon_name.clone());

        return AppMeta {
            display_name: known.to_string(),
            icon_name,
        };
    }

    // 4. Fallback limpio sin `.desktop`.
    AppMeta {
        display_name: format_fallback_display_name(last_seg),
        icon_name: None,
    }
}

/// Combina las ventanas abiertas de Hyprland (primero) con las aplicaciones instaladas `.desktop`,
/// deduplicando case-insensitive por `wm_class`.
pub fn combine_app_choices(hypr: &HyprContext, installed: &[DesktopApp]) -> Vec<DesktopApp> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for class_name in hypr.open_classes() {
        let key = class_name.to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let meta = resolve_app_meta_from(&class_name, installed);
        let desktop_stem = installed
            .iter()
            .find(|app| {
                app.wm_class.eq_ignore_ascii_case(&class_name)
                    || app.desktop_stem.eq_ignore_ascii_case(&class_name)
            })
            .map(|app| app.desktop_stem.clone())
            .unwrap_or_else(|| class_name.clone());

        out.push(DesktopApp {
            name: meta.display_name,
            wm_class: class_name,
            icon_name: meta.icon_name,
            desktop_stem,
        });
    }

    for app in installed {
        let key = app.wm_class.to_lowercase();
        if seen.insert(key) {
            out.push(app.clone());
        }
    }

    out
}

fn last_dot_segment(value: &str) -> &str {
    value
        .rsplit('.')
        .find(|part| !part.is_empty())
        .unwrap_or(value)
}

fn known_display_name(token: &str) -> Option<&'static str> {
    match token.trim().to_lowercase().as_str() {
        "zed" | "dev.zed.zed" => Some("Zed"),
        "zen" | "zen-browser" | "zen-alpha" | "app.zen_browser.zen" => Some("Zen Browser"),
        "bitwarden" => Some("Bitwarden"),
        "kitty" => Some("Kitty"),
        "code" | "code-oss" => Some("VS Code"),
        _ => None,
    }
}

fn format_fallback_display_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let is_all_lowercase = trimmed
        .chars()
        .filter(|c| c.is_alphabetic())
        .all(char::is_lowercase);

    if !is_all_lowercase {
        return trimmed.to_string();
    }

    trimmed
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut word = first.to_uppercase().to_string();
                    word.push_str(chars.as_str());
                    word
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_desktop_file(path: &Path) -> Option<DesktopApp> {
    let raw = fs::read_to_string(path).ok()?;

    let mut in_desktop_entry = false;
    let mut entry_type: Option<String> = None;
    let mut name: Option<String> = None;
    let mut wm_class: Option<String> = None;
    let mut icon_name: Option<String> = None;
    let mut no_display = false;
    let mut hidden = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_desktop_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }

        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();

        match key {
            "Type" => entry_type = Some(val.to_string()),
            "Name" => {
                if !val.is_empty() {
                    name = Some(val.to_string());
                }
            }
            "StartupWMClass" => {
                if !val.is_empty() {
                    wm_class = Some(val.to_string());
                }
            }
            "Icon" => {
                if !val.is_empty() {
                    icon_name = Some(val.to_string());
                }
            }
            "NoDisplay" => {
                no_display = val.eq_ignore_ascii_case("true");
            }
            "Hidden" => {
                hidden = val.eq_ignore_ascii_case("true");
            }
            _ => {}
        }
    }

    if no_display || hidden {
        return None;
    }
    if entry_type.as_deref() != Some("Application") {
        return None;
    }

    let name = name?;
    let desktop_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)?;
    let wm_class = wm_class.unwrap_or_else(|| desktop_stem.clone());

    if wm_class.eq_ignore_ascii_case("notespdy") {
        return None;
    }

    Some(DesktopApp {
        name,
        wm_class,
        icon_name,
        desktop_stem,
    })
}

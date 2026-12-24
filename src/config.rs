//! Configuración TOML de NoteSpdy.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

pub const DEFAULT_QUICK_NOTES_DIR: &str = "NoteSpdy";
pub const DEFAULT_AUTOSAVE_DEBOUNCE_MS: u64 = 500;
pub const DEFAULT_SCOPE_TO_QUICK_DIR: bool = true;
pub const DEFAULT_FONT_FAMILY: &str = "system";
pub const DEFAULT_FONT_SIZE: u32 = 14;
pub const DEFAULT_FILE_OPENER: &str = "auto";
pub const DEFAULT_QUICK_RIGHT_MARGIN: i32 = 16;

/// Modo visual de NoteSpdy: `classic` (oscuro minimalista) o `dynamic` (paleta Material You de Caelestia).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Classic,
    Dynamic,
}

fn default_quick_notes_dir() -> String {
    DEFAULT_QUICK_NOTES_DIR.to_string()
}

fn default_autosave_debounce_ms() -> u64 {
    DEFAULT_AUTOSAVE_DEBOUNCE_MS
}

fn default_scope_to_quick_dir() -> bool {
    DEFAULT_SCOPE_TO_QUICK_DIR
}

fn default_font_family() -> String {
    DEFAULT_FONT_FAMILY.to_string()
}

fn default_font_size() -> u32 {
    DEFAULT_FONT_SIZE
}

fn default_file_opener() -> String {
    DEFAULT_FILE_OPENER.to_string()
}

fn default_quick_right_margin() -> i32 {
    DEFAULT_QUICK_RIGHT_MARGIN
}

/// Configuración persistente de NoteSpdy almacenada en `~/.config/notespdy/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub vault_path: Option<PathBuf>,
    #[serde(default = "default_quick_notes_dir")]
    pub quick_notes_dir: String,
    #[serde(default = "default_autosave_debounce_ms")]
    pub autosave_debounce_ms: u64,
    #[serde(default = "default_scope_to_quick_dir")]
    pub scope_to_quick_dir: bool,
    #[serde(default = "default_font_family")]
    pub font_family: String,
    #[serde(default = "default_font_size")]
    pub font_size: u32,
    #[serde(default = "default_file_opener")]
    pub file_opener: String,
    #[serde(default = "default_quick_right_margin")]
    pub quick_right_margin: i32,
    #[serde(default)]
    pub theme_mode: ThemeMode,
    #[serde(default)]
    pub caelestia_scheme_path: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            vault_path: None,
            quick_notes_dir: default_quick_notes_dir(),
            autosave_debounce_ms: default_autosave_debounce_ms(),
            scope_to_quick_dir: default_scope_to_quick_dir(),
            font_family: default_font_family(),
            font_size: default_font_size(),
            file_opener: default_file_opener(),
            quick_right_margin: default_quick_right_margin(),
            theme_mode: ThemeMode::default(),
            caelestia_scheme_path: None,
        }
    }
}

impl Config {
    /// Ruta por defecto del archivo de configuración (`~/.config/notespdy/config.toml`).
    pub fn default_path() -> PathBuf {
        let base = dirs::config_dir()
            .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
            .unwrap_or_else(|| PathBuf::from(".config"));
        base.join("notespdy").join("config.toml")
    }

    /// Carga la configuración desde la ruta por defecto.
    pub fn load() -> Result<Self> {
        Self::load_from(&Self::default_path())
    }

    /// Carga la configuración desde una ruta específica. Si no existe, retorna `Config::default()`.
    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }

        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?;
        let config: Self = toml::from_str(&raw)
            .with_context(|| format!("failed to parse TOML config {}", path.display()))?;
        Ok(config)
    }

    /// Guarda la configuración en la ruta por defecto usando escritura atómica.
    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::default_path())
    }

    /// Guarda la configuración en una ruta específica usando escritura atómica.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create config directory {}", parent.display()))?;

        let serialized =
            toml::to_string_pretty(self).context("failed to serialize config to TOML")?;

        let mut tmp = NamedTempFile::new_in(parent).with_context(|| {
            format!("failed to create temporary config file in {}", parent.display())
        })?;
        tmp.write_all(serialized.as_bytes())
            .context("failed to write temporary config file")?;
        tmp.as_file()
            .sync_all()
            .context("failed to sync temporary config file")?;
        tmp.persist(path).map_err(|err| {
            anyhow::anyhow!(
                "failed to persist config file to {}: {}",
                path.display(),
                err.error
            )
        })?;

        Ok(())
    }

    /// Retorna `vault_path` con `~` expandido si está configurado.
    pub fn resolved_vault_path(&self) -> Option<PathBuf> {
        self.vault_path.as_ref().map(|p| {
            p.to_str()
                .map(expand_tilde)
                .unwrap_or_else(|| p.clone())
        })
    }

    /// Resuelve la ruta al archivo `scheme.json` de Caelestia:
    /// usa `caelestia_scheme_path` (con expansión de `~`) si está configurado y no vacío,
    /// o `$XDG_STATE_HOME/caelestia/scheme.json` (fallback `$HOME/.local/state/caelestia/scheme.json`).
    pub fn resolved_caelestia_scheme_path(&self) -> PathBuf {
        if let Some(custom) = self
            .caelestia_scheme_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return expand_tilde(custom);
        }

        if let Some(state_home) = std::env::var_os("XDG_STATE_HOME")
            && !state_home.is_empty()
        {
            return PathBuf::from(state_home)
                .join("caelestia")
                .join("scheme.json");
        }

        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local")
            .join("state")
            .join("caelestia")
            .join("scheme.json")
    }

    /// Retorna la ruta raíz activa para escanear/vigilar notas:
    /// `vault_root/quick_notes_dir` si `scope_to_quick_dir` es `true`, o `vault_root` si es `false`.
    pub fn active_notes_root(&self) -> Option<PathBuf> {
        let vault_root = self.resolved_vault_path()?;
        if self.scope_to_quick_dir {
            let quick_dir = self.quick_notes_dir.trim();
            let effective = if quick_dir.is_empty() {
                DEFAULT_QUICK_NOTES_DIR
            } else {
                quick_dir
            };
            Some(vault_root.join(effective))
        } else {
            Some(vault_root)
        }
    }

    /// Asegura que la subcarpeta activa exista (creando `vault_root/quick_notes_dir` si `scope_to_quick_dir`
    /// es `true` y `vault_root` existe) y devuelve la ruta lista para escanear/vigilar.
    pub fn ensure_active_notes_root(&self) -> Result<Option<PathBuf>> {
        let Some(vault_root) = self.resolved_vault_path() else {
            return Ok(None);
        };

        if !vault_root.exists() {
            anyhow::bail!("vault path does not exist: {}", vault_root.display());
        }
        if !vault_root.is_dir() {
            anyhow::bail!("vault path is not a directory: {}", vault_root.display());
        }

        if self.scope_to_quick_dir {
            let quick_dir = self.quick_notes_dir.trim();
            let effective = if quick_dir.is_empty() {
                DEFAULT_QUICK_NOTES_DIR
            } else {
                quick_dir
            };
            let target = vault_root.join(effective);
            fs::create_dir_all(&target).with_context(|| {
                format!("failed to create quick notes directory {}", target.display())
            })?;
            Ok(Some(target))
        } else {
            Ok(Some(vault_root))
        }
    }
}

/// Expande `~` o `~/...` al directorio home del usuario actual.
pub fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from(path));
    }
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(path)
}

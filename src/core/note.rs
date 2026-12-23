//! Modelo de notas Markdown, parseo/serialización de frontmatter YAML compatible con Obsidian
//! y hash determinista de contenido.

use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};

use crate::core::storage::sanitize_title_filename;

/// Referencia a un archivo asociado a una nota en `notespdy_files`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteFileRef {
    pub path: String,
    #[serde(default)]
    pub done: bool,
}

/// Alias semántico para archivos pendientes vinculados a una nota.
pub type PendingFile = NoteFileRef;

/// Metadatos del frontmatter YAML de una nota.
/// Cualquier propiedad YAML desconocida (p. ej. de plugins de Obsidian) se preserva en `extra`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NoteMeta {
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub created: Option<DateTime<FixedOffset>>,
    pub updated: Option<DateTime<FixedOffset>>,
    pub notespdy_pinned: bool,
    pub notespdy_quick: bool,
    pub notespdy_apps: Vec<String>,
    pub notespdy_files: Vec<NoteFileRef>,
    pub extra: Mapping,
}

impl NoteMeta {
    /// Retorna `true` si no hay metadatos ni campos extra definidos.
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.tags.is_empty()
            && self.created.is_none()
            && self.updated.is_none()
            && !self.notespdy_pinned
            && !self.notespdy_quick
            && self.notespdy_apps.is_empty()
            && self.notespdy_files.is_empty()
            && self.extra.is_empty()
    }
}

/// Representación en memoria de una nota `.md` del vault.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub path: PathBuf,
    pub rel_path: PathBuf,
    pub meta: NoteMeta,
    pub body: String,
    pub content_hash: u64,
    pub has_frontmatter: bool,
    pub has_invalid_frontmatter: bool,
}

impl Note {
    /// Título visible de la nota: `meta.title` si está definido y no vacío, o el nombre de archivo sin extensión.
    pub fn display_title(&self) -> String {
        if let Some(title) = &self.meta.title {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        self.path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Sin título")
            .to_string()
    }
}

/// Sincroniza `note.meta.title` desde el nombre del archivo `.md` cuando el título en frontmatter
/// está ausente/vacío o cuando el archivo fue renombrado externamente (p. ej. desde Obsidian)
/// desde `previous_stem`. Retorna `true` si actualizó `note.meta.title`.
pub fn sync_title_from_filename_if_renamed(note: &mut Note, previous_stem: Option<&str>) -> bool {
    let Some(new_stem) = note
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };

    let current_title = note
        .meta
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match current_title {
        None => {
            note.meta.title = Some(new_stem.to_string());
            true
        }
        Some(title) => {
            let Some(old_stem) = previous_stem.map(str::trim).filter(|s| !s.is_empty()) else {
                return false;
            };

            let matched_old = title.eq_ignore_ascii_case(old_stem)
                || sanitize_title_filename(title).eq_ignore_ascii_case(old_stem);

            if matched_old && !title.eq_ignore_ascii_case(new_stem) {
                note.meta.title = Some(new_stem.to_string());
                true
            } else {
                false
            }
        }
    }
}

/// Abrevia el prefijo del directorio home del usuario a `~` para visualización compacta en la UI.
pub fn abbreviate_home(path: &str) -> String {
    if let Some(home) = dirs::home_dir()
        && let Some(home_str) = home.to_str()
    {
        let home_trimmed = home_str.trim_end_matches('/');
        if !home_trimmed.is_empty() {
            if path == home_trimmed {
                return "~".to_string();
            }
            if let Some(rest) = path.strip_prefix(home_trimmed)
                && rest.starts_with('/')
            {
                return format!("~{rest}");
            }
        }
    }
    path.to_string()
}

/// Hash determinista FNV-1a de 64 bits para detectar cambios reales y evitar bucles con el File Watcher.
pub fn content_hash(s: &str) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;

    let mut hash = FNV_OFFSET_BASIS;
    for byte in s.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Parsea el contenido crudo de un archivo `.md` extrayendo su frontmatter YAML sin perder
/// propiedades desconocidas y sin fallar ante archivos sin frontmatter o YAML inválido.
pub fn parse_note(raw: &str, path: PathBuf, rel_path: PathBuf) -> Note {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let hash = content_hash(content);
    let mut has_invalid_frontmatter = false;

    if let Some((yaml_block, body)) = split_frontmatter(content) {
        if yaml_block.trim().is_empty() {
            return Note {
                path,
                rel_path,
                meta: NoteMeta::default(),
                body: body.to_string(),
                content_hash: hash,
                has_frontmatter: true,
                has_invalid_frontmatter: false,
            };
        }

        match serde_yaml::from_str::<Value>(yaml_block) {
            Ok(Value::Mapping(map)) => {
                let meta = extract_meta_from_mapping(map);
                return Note {
                    path,
                    rel_path,
                    meta,
                    body: body.to_string(),
                    content_hash: hash,
                    has_frontmatter: true,
                    has_invalid_frontmatter: false,
                };
            }
            Ok(Value::Null) => {
                return Note {
                    path,
                    rel_path,
                    meta: NoteMeta::default(),
                    body: body.to_string(),
                    content_hash: hash,
                    has_frontmatter: true,
                    has_invalid_frontmatter: false,
                };
            }
            Ok(_) => {
                has_invalid_frontmatter = true;
                tracing::warn!(
                    path = %path.display(),
                    "YAML frontmatter is not a mapping; preserving raw content"
                );
            }
            Err(err) => {
                has_invalid_frontmatter = true;
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "Invalid YAML frontmatter; preserving raw content"
                );
            }
        }
    }

    Note {
        path,
        rel_path,
        meta: NoteMeta::default(),
        body: content.to_string(),
        content_hash: hash,
        has_frontmatter: false,
        has_invalid_frontmatter,
    }
}

/// Serializa una `Note` a Markdown con frontmatter YAML, preservando todos los campos de `meta.extra`.
pub fn serialize_note(note: &Note) -> Result<String> {
    if !note.has_frontmatter && note.meta.is_empty() {
        return Ok(note.body.clone());
    }

    let mut mapping = Mapping::new();

    if let Some(title) = &note.meta.title {
        mapping.insert(Value::String("title".to_string()), Value::String(title.clone()));
    }
    if !note.meta.tags.is_empty() {
        let seq = note
            .meta
            .tags
            .iter()
            .cloned()
            .map(Value::String)
            .collect();
        mapping.insert(Value::String("tags".to_string()), Value::Sequence(seq));
    }
    if let Some(created) = &note.meta.created {
        mapping.insert(
            Value::String("created".to_string()),
            Value::String(created.to_rfc3339()),
        );
    }
    if let Some(updated) = &note.meta.updated {
        mapping.insert(
            Value::String("updated".to_string()),
            Value::String(updated.to_rfc3339()),
        );
    }
    if note.meta.notespdy_pinned {
        mapping.insert(
            Value::String("notespdy_pinned".to_string()),
            Value::Bool(true),
        );
    }
    if note.meta.notespdy_quick {
        mapping.insert(
            Value::String("notespdy_quick".to_string()),
            Value::Bool(true),
        );
    }
    if !note.meta.notespdy_apps.is_empty() {
        let seq = note
            .meta
            .notespdy_apps
            .iter()
            .cloned()
            .map(Value::String)
            .collect();
        mapping.insert(
            Value::String("notespdy_apps".to_string()),
            Value::Sequence(seq),
        );
    }
    if !note.meta.notespdy_files.is_empty() {
        let files_val = serde_yaml::to_value(&note.meta.notespdy_files)
            .context("failed to serialize notespdy_files")?;
        mapping.insert(Value::String("notespdy_files".to_string()), files_val);
    }

    // Preservar íntegramente todas las propiedades desconocidas de Obsidian u otros plugins.
    for (k, v) in &note.meta.extra {
        if !mapping.contains_key(k) {
            mapping.insert(k.clone(), v.clone());
        }
    }

    let mut out = String::new();
    out.push_str("---\n");
    if !mapping.is_empty() {
        let yaml =
            serde_yaml::to_string(&mapping).context("failed to serialize YAML frontmatter")?;
        let yaml_trimmed = yaml.strip_prefix("---\n").unwrap_or(&yaml);
        out.push_str(yaml_trimmed);
        if !yaml_trimmed.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("---\n");
    out.push_str(&note.body);
    Ok(out)
}

/// Divide el bloque de frontmatter `--- ... ---` del cuerpo Markdown.
fn split_frontmatter(input: &str) -> Option<(&str, &str)> {
    let first_newline = input.find('\n')?;
    let first_line = input[..first_newline].trim_end_matches('\r');
    if first_line.trim_end() != "---" {
        return None;
    }

    let after_open = &input[first_newline + 1..];
    let mut offset = 0usize;

    for segment in after_open.split_inclusive('\n') {
        let line_no_nl = segment
            .strip_suffix('\n')
            .unwrap_or(segment)
            .trim_end_matches('\r');
        if line_no_nl.trim_end() == "---" {
            let yaml_block = &after_open[..offset];
            let body = &after_open[offset + segment.len()..];
            return Some((yaml_block, body));
        }
        offset += segment.len();
    }

    None
}

fn extract_meta_from_mapping(mut map: Mapping) -> NoteMeta {
    let mut meta = NoteMeta::default();

    if let Some(val) = take_key(&mut map, "title") {
        if let Some(s) = value_as_scalar_string(&val) {
            meta.title = Some(s);
        } else {
            map.insert(Value::String("title".to_string()), val);
        }
    }

    if let Some(val) = take_key(&mut map, "tags") {
        if let Some(tags) = value_as_string_list(&val) {
            meta.tags = tags;
        } else {
            map.insert(Value::String("tags".to_string()), val);
        }
    }

    if let Some(val) = take_key(&mut map, "created") {
        if let Some(dt) = value_as_datetime(&val) {
            meta.created = Some(dt);
        } else {
            map.insert(Value::String("created".to_string()), val);
        }
    }

    if let Some(val) = take_key(&mut map, "updated") {
        if let Some(dt) = value_as_datetime(&val) {
            meta.updated = Some(dt);
        } else {
            map.insert(Value::String("updated".to_string()), val);
        }
    }

    if let Some(val) = take_key(&mut map, "notespdy_pinned") {
        if let Some(b) = val.as_bool() {
            meta.notespdy_pinned = b;
        } else {
            map.insert(Value::String("notespdy_pinned".to_string()), val);
        }
    }

    if let Some(val) = take_key(&mut map, "notespdy_quick") {
        if let Some(b) = val.as_bool() {
            meta.notespdy_quick = b;
        } else {
            map.insert(Value::String("notespdy_quick".to_string()), val);
        }
    }

    if let Some(val) = take_key(&mut map, "notespdy_apps") {
        if let Some(apps) = value_as_string_list(&val) {
            meta.notespdy_apps = apps;
        } else {
            map.insert(Value::String("notespdy_apps".to_string()), val);
        }
    }

    if let Some(val) = take_key(&mut map, "notespdy_files") {
        match serde_yaml::from_value::<Vec<NoteFileRef>>(val.clone()) {
            Ok(files) => meta.notespdy_files = files,
            Err(_) => {
                map.insert(Value::String("notespdy_files".to_string()), val);
            }
        }
    }

    meta.extra = map;
    meta
}

fn take_key(map: &mut Mapping, key: &str) -> Option<Value> {
    map.remove(Value::String(key.to_string()))
}

fn value_as_scalar_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn value_as_string_list(val: &Value) -> Option<Vec<String>> {
    match val {
        Value::Sequence(seq) => {
            let mut items = Vec::with_capacity(seq.len());
            for item in seq {
                let s = value_as_scalar_string(item)?;
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    items.push(trimmed.to_string());
                }
            }
            Some(items)
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Some(Vec::new())
            } else {
                Some(vec![trimmed.to_string()])
            }
        }
        Value::Null => Some(Vec::new()),
        _ => None,
    }
}

fn value_as_datetime(val: &Value) -> Option<DateTime<FixedOffset>> {
    let s = val.as_str()?;
    DateTime::parse_from_rfc3339(s.trim()).ok()
}

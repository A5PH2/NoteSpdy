//! Persistencia atómica en disco para notas del vault.

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use chrono::Local;
use tempfile::NamedTempFile;

use crate::core::index::is_markdown_file;
use crate::core::note::{Note, NoteMeta, abbreviate_home, content_hash, serialize_note};

/// Límite por defecto (256 KiB) al leer archivos de texto/código para vista previa en la UI.
pub const DEFAULT_PREVIEW_MAX_BYTES: usize = 256 * 1024;

/// Resultado de lectura segura de un archivo para vista previa embebida en la UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePreview {
    pub file_name: String,
    pub display_path: String,
    pub expanded_path: PathBuf,
    pub content: String,
    pub truncated: bool,
    pub is_binary: bool,
}

/// Resultado de guardar una nota y sincronizar su nombre de archivo `.md` con `meta.title`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveOutcome {
    pub saved: bool,
    pub old_path: Option<PathBuf>,
    pub new_path: PathBuf,
}

/// Escribe contenido en disco de forma atómica usando un archivo temporal en el mismo directorio
/// seguido de `sync_all()` y `persist()` (rename atómico).
pub fn atomic_write_file(path: &Path, content: &str) -> Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create parent directory {}", parent.display()))?;

    let mut tmp = NamedTempFile::new_in(parent).with_context(|| {
        format!(
            "failed to create temporary file in {} for {}",
            parent.display(),
            path.display()
        )
    })?;
    tmp.write_all(content.as_bytes())
        .with_context(|| format!("failed to write temporary file for {}", path.display()))?;
    tmp.as_file()
        .sync_all()
        .with_context(|| format!("failed to sync temporary file for {}", path.display()))?;
    tmp.persist(path).map_err(|err| {
        anyhow::anyhow!(
            "failed to atomically persist file to {}: {}",
            path.display(),
            err.error
        )
    })?;

    Ok(())
}

/// Guarda una nota en disco de forma atómica solo si su contenido serializado cambió respecto a `note.content_hash`.
///
/// - Si no hubo cambios: retorna `Ok(false)` sin tocar el disco ni `meta.updated`.
/// - Si hubo cambios: actualiza `meta.updated`, escribe atómicamente, actualiza `note.content_hash` y retorna `Ok(true)`.
pub fn save_note(note: &mut Note) -> Result<bool> {
    if note.has_invalid_frontmatter {
        let body_hash = content_hash(&note.body);
        if body_hash == note.content_hash {
            return Ok(false);
        }

        atomic_write_file(&note.path, &note.body)?;
        note.content_hash = body_hash;
        return Ok(true);
    }

    let candidate = serialize_note(note)?;
    if content_hash(&candidate) == note.content_hash {
        return Ok(false);
    }

    note.meta.updated = Some(Local::now().fixed_offset());
    note.has_frontmatter = true;

    let serialized = serialize_note(note)?;
    atomic_write_file(&note.path, &serialized)?;
    note.content_hash = content_hash(&serialized);

    Ok(true)
}

/// Guarda una nota atómicamente y sincroniza el nombre del archivo `.md` con `note.meta.title`
/// sin sobreescribir notas existentes en el mismo directorio.
pub fn save_and_sync_note(note: &mut Note, index_root: &Path) -> Result<SaveOutcome> {
    let mut saved = save_note(note)?;

    if note.has_invalid_frontmatter {
        return Ok(SaveOutcome {
            saved,
            old_path: None,
            new_path: note.path.clone(),
        });
    }

    let desired_stem = match note.meta.title.as_deref().map(str::trim) {
        Some(title) if !title.is_empty() => sanitize_title_filename(title),
        _ => {
            return Ok(SaveOutcome {
                saved,
                old_path: None,
                new_path: note.path.clone(),
            });
        }
    };

    let current_stem = note
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");

    if current_stem == desired_stem {
        return Ok(SaveOutcome {
            saved,
            old_path: None,
            new_path: note.path.clone(),
        });
    }

    let parent = match note.path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };

    if let Some(new_path) = rename_unique_markdown_file(&note.path, parent, &desired_stem)? {
        let prev_path = note.path.clone();
        note.path = new_path.clone();
        note.rel_path = new_path
            .strip_prefix(index_root)
            .unwrap_or(&new_path)
            .to_path_buf();
        saved = true;

        return Ok(SaveOutcome {
            saved,
            old_path: Some(prev_path),
            new_path,
        });
    }

    Ok(SaveOutcome {
        saved,
        old_path: None,
        new_path: note.path.clone(),
    })
}

/// Elimina una nota `.md` del disco de forma segura.
/// Rechaza archivos que no tengan extensión `.md` o que no sean archivos regulares.
/// Si el archivo ya no existe, retorna `Ok(())`.
pub fn delete_note(path: &Path) -> Result<()> {
    if !is_markdown_file(path) {
        anyhow::bail!("refusing to delete non-markdown file: {}", path.display());
    }

    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_file() {
                anyhow::bail!("refusing to delete non-regular file: {}", path.display());
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("failed to inspect note before delete: {}", path.display()));
        }
    }

    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("failed to delete note {}", path.display())),
    }
}

/// Abre un archivo pendiente vinculado usando el selector automático (`xdg-open`).
pub fn open_pending_file(raw_path: &str) -> Result<()> {
    open_pending_file_with(raw_path, crate::config::DEFAULT_FILE_OPENER)
}

/// Abre un archivo pendiente vinculado usando `file_opener` (`"auto"` -> `xdg-open`,
/// o un comando personalizado como `"zeditor"`, `"code --reuse-window"`, etc.) sin invocar shell.
pub fn open_pending_file_with(raw_path: &str, file_opener: &str) -> Result<()> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        anyhow::bail!("La ruta del archivo está vacía");
    }

    let expanded = crate::config::expand_tilde(trimmed);
    if !expanded.exists() {
        anyhow::bail!("El archivo no existe: {}", expanded.display());
    }

    let opener_trimmed = file_opener.trim();
    let (program, args) =
        if opener_trimmed.is_empty() || opener_trimmed.eq_ignore_ascii_case("auto") {
            ("xdg-open".to_string(), Vec::new())
        } else {
            let tokens = parse_command_tokens(opener_trimmed)?;
            if let Some((first, rest)) = tokens.split_first() {
                (first.clone(), rest.to_vec())
            } else {
                ("xdg-open".to_string(), Vec::new())
            }
        };

    match Command::new(&program)
        .args(&args)
        .arg(&expanded)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            anyhow::bail!("No se encontró el comando '{}' en PATH", program);
        }
        Err(err) => Err(err).with_context(|| {
            format!(
                "No se pudo ejecutar '{}' para {}",
                program,
                expanded.display()
            )
        }),
    }
}

/// Lee de forma segura una vista previa de un archivo de texto/código hasta `max_bytes`.
/// Detecta archivos binarios buscando bytes NUL en los primeros 8192 bytes y respeta límites UTF-8 al truncar.
pub fn read_file_preview(raw_path: &str, max_bytes: usize) -> Result<FilePreview> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        anyhow::bail!("La ruta del archivo está vacía");
    }

    let expanded = crate::config::expand_tilde(trimmed);
    if !expanded.exists() {
        anyhow::bail!("El archivo no existe: {}", expanded.display());
    }
    if !expanded.is_file() {
        anyhow::bail!("La ruta no es un archivo regular: {}", expanded.display());
    }

    let display_path = abbreviate_home(&expanded.to_string_lossy());
    let file_name = expanded
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| display_path.clone());

    let limit = max_bytes.saturating_add(1);
    let file = File::open(&expanded)
        .with_context(|| format!("No se pudo abrir el archivo {}", expanded.display()))?;
    let mut bytes = Vec::new();
    file.take(limit as u64)
        .read_to_end(&mut bytes)
        .with_context(|| format!("No se pudo leer el archivo {}", expanded.display()))?;

    let binary_sample = bytes.len().min(8192);
    if bytes[..binary_sample].contains(&0u8) {
        return Ok(FilePreview {
            file_name,
            display_path,
            expanded_path: expanded,
            content: String::new(),
            truncated: false,
            is_binary: true,
        });
    }

    let truncated = bytes.len() > max_bytes;
    let slice = if truncated {
        &bytes[..max_bytes]
    } else {
        &bytes[..]
    };
    let content = decode_utf8_preview(slice, truncated);

    Ok(FilePreview {
        file_name,
        display_path,
        expanded_path: expanded,
        content,
        truncated,
        is_binary: false,
    })
}

fn decode_utf8_preview(slice: &[u8], truncated: bool) -> String {
    let safe_slice = if truncated {
        trim_incomplete_utf8_tail(slice)
    } else {
        slice
    };
    String::from_utf8_lossy(safe_slice).into_owned()
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() {
        return bytes;
    }
    // Retrocede hasta 3 bytes si el final contiene un carácter UTF-8 multibyte cortado.
    let len = bytes.len();
    let max_back = len.min(4);
    for back in 1..=max_back {
        let start = len - back;
        let b = bytes[start];
        if (b & 0b1100_0000) != 0b1000_0000 {
            let expected_len = if b < 0x80 {
                1
            } else if (b & 0b1110_0000) == 0b1100_0000 {
                2
            } else if (b & 0b1111_0000) == 0b1110_0000 {
                3
            } else if (b & 0b1111_1000) == 0b1111_0000 {
                4
            } else {
                return bytes;
            };
            if back < expected_len {
                return &bytes[..start];
            }
            return bytes;
        }
    }
    bytes
}

fn parse_command_tokens(input: &str) -> Result<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;

    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }

        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            has_token = true;
            continue;
        }

        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => escaped = true,
                _ => current.push(ch),
            }
            has_token = true;
            continue;
        }

        match ch {
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            '\\' => {
                escaped = true;
                has_token = true;
            }
            c if c.is_whitespace() => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }

    if in_single || in_double {
        anyhow::bail!("Comillas sin cerrar en el comando de apertura: '{}'", input);
    }
    if escaped {
        current.push('\\');
    }
    if has_token {
        tokens.push(current);
    }

    Ok(tokens)
}

/// Crea una nueva nota `.md` única dentro de `vault_root/quick_notes_dir` con frontmatter YAML válido
/// y escritura atómica libre de condiciones de carrera TOCTOU (`persist_noclobber`).
pub fn create_note(vault_root: &Path, quick_notes_dir: &str, title: &str) -> Result<Note> {
    let trimmed_dir = quick_notes_dir.trim();
    let target_dir = if trimmed_dir.is_empty() {
        vault_root.join(crate::config::DEFAULT_QUICK_NOTES_DIR)
    } else {
        vault_root.join(trimmed_dir)
    };
    fs::create_dir_all(&target_dir)
        .with_context(|| format!("failed to create notes directory {}", target_dir.display()))?;

    let now = Local::now().fixed_offset();
    let trimmed_title = title.trim();
    let display_title = if trimmed_title.is_empty() {
        format!("Nota {}", now.format("%Y-%m-%d %H:%M"))
    } else {
        trimmed_title.to_string()
    };

    let base_stem = sanitize_title_filename(&display_title);

    let mut note = Note {
        path: PathBuf::new(),
        rel_path: PathBuf::new(),
        meta: NoteMeta {
            title: Some(display_title),
            created: Some(now),
            updated: Some(now),
            notespdy_quick: true,
            ..NoteMeta::default()
        },
        body: String::new(),
        content_hash: 0,
        has_frontmatter: true,
        has_invalid_frontmatter: false,
    };

    let serialized = serialize_note(&note)?;
    let path = persist_unique_markdown_file(&target_dir, &base_stem, &serialized)?;
    let rel_path = path
        .strip_prefix(vault_root)
        .unwrap_or(&path)
        .to_path_buf();

    note.path = path;
    note.rel_path = rel_path;
    note.content_hash = content_hash(&serialized);

    Ok(note)
}

/// Sanitiza un título para convertirlo en un nombre de archivo válido (sin extensión `.md`).
/// Reemplaza caracteres prohibidos (`/`, `\`, `:`, `*`, `?`, `"`, `<`, `>`, `|` y control),
/// colapsa espacios repetidos y limpia espacios/puntos finales. Fallback `"Nota"` si queda vacío.
pub fn sanitize_title_filename(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut prev_space = false;

    for ch in title.chars() {
        if ch.is_control() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }

        let mapped = match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c => c,
        };

        if mapped.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
    }

    let cleaned = out.trim_matches(|c: char| c.is_whitespace() || c == '.' || c == '-');
    if cleaned.is_empty() {
        "Nota".to_string()
    } else {
        cleaned.to_string()
    }
}

fn candidate_markdown_path(dir: &Path, stem: &str, idx: u32) -> PathBuf {
    if idx <= 1 {
        dir.join(format!("{stem}.md"))
    } else {
        dir.join(format!("{stem} ({idx}).md"))
    }
}

fn rename_unique_markdown_file(
    old_path: &Path,
    dir: &Path,
    stem: &str,
) -> Result<Option<PathBuf>> {
    let mut idx = 1u32;
    loop {
        let candidate = candidate_markdown_path(dir, stem, idx);
        if candidate == old_path {
            return Ok(None);
        }

        match fs::hard_link(old_path, &candidate) {
            Ok(()) => {
                if let Err(err) = fs::remove_file(old_path) {
                    let _ = fs::remove_file(&candidate);
                    return Err(err).with_context(|| {
                        format!(
                            "failed to remove old note path {} after linking to {}",
                            old_path.display(),
                            candidate.display()
                        )
                    });
                }
                return Ok(Some(candidate));
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                idx = idx.saturating_add(1);
            }
            Err(err) if err.kind() == ErrorKind::Unsupported => {
                if candidate.exists() {
                    idx = idx.saturating_add(1);
                    continue;
                }
                fs::rename(old_path, &candidate).with_context(|| {
                    format!(
                        "failed to rename note {} to {}",
                        old_path.display(),
                        candidate.display()
                    )
                })?;
                return Ok(Some(candidate));
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to rename note {} to {}",
                        old_path.display(),
                        candidate.display()
                    )
                });
            }
        }
    }
}

fn persist_unique_markdown_file(dir: &Path, stem: &str, content: &str) -> Result<PathBuf> {
    let mut tmp = NamedTempFile::new_in(dir)
        .with_context(|| format!("failed to create temporary note file in {}", dir.display()))?;
    tmp.write_all(content.as_bytes())
        .context("failed to write temporary note file")?;
    tmp.as_file()
        .sync_all()
        .context("failed to sync temporary note file")?;

    let mut idx = 1u32;
    loop {
        let candidate = candidate_markdown_path(dir, stem, idx);

        match tmp.persist_noclobber(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {
                tmp = err.file;
                idx = idx.saturating_add(1);
            }
            Err(err) => {
                return Err(anyhow::anyhow!(
                    "failed to persist new note to {}: {}",
                    candidate.display(),
                    err.error
                ));
            }
        }
    }
}

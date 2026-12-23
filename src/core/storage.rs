//! Persistencia atómica en disco para notas del vault.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Local;
use tempfile::NamedTempFile;

use crate::core::index::is_markdown_file;
use crate::core::note::{Note, NoteMeta, content_hash, serialize_note};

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

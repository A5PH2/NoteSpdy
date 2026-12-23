//! Índice en memoria del vault de Obsidian: escaneo, actualización incremental, búsqueda y filtros.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset};
use walkdir::{DirEntry, WalkDir};

use crate::config::DEFAULT_QUICK_NOTES_DIR;
use crate::core::note::{Note, parse_note};
use crate::hyprland::{AppState, HyprContext};

/// Filtro aplicable al listado de notas en la UI.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum NoteFilter {
    #[default]
    All,
    Recent,
    Pinned,
    Quick,
    CurrentApp,
    PendingFiles,
    App(String),
    Tag(String),
}

/// Resumen liviano de una nota para renderizar filas en la barra lateral o resultados de búsqueda.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteSummary {
    pub path: PathBuf,
    pub rel_path: PathBuf,
    pub title: String,
    pub tags: Vec<String>,
    pub apps: Vec<String>,
    pub pending_files_count: usize,
    pub total_files_count: usize,
    pub updated: Option<DateTime<FixedOffset>>,
    pub pinned: bool,
    pub quick: bool,
    pub snippet: String,
}

/// Índice en memoria de todas las notas Markdown de un vault.
#[derive(Debug, Clone)]
pub struct NoteIndex {
    vault_root: PathBuf,
    notes: HashMap<PathBuf, Note>,
}

impl NoteIndex {
    /// Crea un índice vacío asociado a `vault_root`.
    pub fn new(vault_root: PathBuf) -> Self {
        Self {
            vault_root,
            notes: HashMap::new(),
        }
    }

    /// Retorna la ruta raíz del vault.
    pub fn vault_root(&self) -> &Path {
        &self.vault_root
    }

    /// Escanea recursivamente el vault ignorando `.obsidian`, `.git`, `.trash` y cualquier directorio/archivo oculto.
    pub fn scan_vault(vault_root: &Path) -> Result<Self> {
        if !vault_root.exists() {
            anyhow::bail!("vault path does not exist: {}", vault_root.display());
        }
        if !vault_root.is_dir() {
            anyhow::bail!("vault path is not a directory: {}", vault_root.display());
        }

        let mut index = Self::new(vault_root.to_path_buf());
        let walker = WalkDir::new(vault_root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| !is_ignored_walk_entry(entry));

        for entry_res in walker {
            let entry = match entry_res {
                Ok(e) => e,
                Err(err) => {
                    tracing::warn!(error = %err, "Failed to traverse vault entry");
                    continue;
                }
            };

            if !entry.file_type().is_file() {
                continue;
            }

            let path = entry.path();
            if !is_markdown_file(path) {
                continue;
            }

            match fs::read_to_string(path) {
                Ok(raw) => {
                    let rel_path = path
                        .strip_prefix(vault_root)
                        .unwrap_or(path)
                        .to_path_buf();
                    let note = parse_note(&raw, path.to_path_buf(), rel_path);
                    index.notes.insert(path.to_path_buf(), note);
                }
                Err(err) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "Skipping unreadable markdown file during vault scan"
                    );
                }
            }
        }

        Ok(index)
    }

    /// Escanea notas aplicando el alcance configurado: si `scope_to_quick_dir` es `true`,
    /// crea `vault_root/quick_notes_dir` si no existe y escanea únicamente esa subcarpeta.
    pub fn scan_scoped(
        vault_root: &Path,
        quick_notes_dir: &str,
        scope_to_quick_dir: bool,
    ) -> Result<Self> {
        let target = resolve_scoped_root(vault_root, quick_notes_dir, scope_to_quick_dir)?;
        Self::scan_vault(&target)
    }

    /// Inserta o actualiza una nota en el índice a partir de su ruta en disco.
    /// Si el archivo está fuera de `vault_root`, fue eliminado o dejó de ser un `.md` válido,
    /// lo remueve del índice y retorna `Ok(None)`.
    pub fn upsert_path(&mut self, path: &Path) -> Result<Option<&Note>> {
        if !path.starts_with(&self.vault_root)
            || !is_markdown_file(path)
            || is_hidden_relative_path(&self.vault_root, path)
        {
            self.notes.remove(path);
            return Ok(None);
        }

        if !path.is_file() {
            self.notes.remove(path);
            return Ok(None);
        }

        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read markdown note {}", path.display()))?;
        let rel_path = path
            .strip_prefix(&self.vault_root)
            .unwrap_or(path)
            .to_path_buf();
        let note = parse_note(&raw, path.to_path_buf(), rel_path);
        self.notes.insert(path.to_path_buf(), note);
        Ok(self.notes.get(path))
    }

    /// Inserta o actualiza una nota ya parseada en O(1) sin re-escanear el vault.
    pub fn insert(&mut self, note: Note) {
        self.notes.insert(note.path.clone(), note);
    }

    /// Reemplaza una entrada renombrada eliminando `old_path` e insertando `updated_note` sin duplicados.
    pub fn rename_entry(&mut self, old_path: &Path, updated_note: Note) {
        self.notes.remove(old_path);
        self.notes.insert(updated_note.path.clone(), updated_note);
    }

    /// Busca una nota indexada por su `content_hash` (útil para correlacionar renombres externos).
    pub fn find_by_content_hash(&self, hash: u64) -> Option<&Note> {
        self.notes.values().find(|note| note.content_hash == hash)
    }

    /// Remueve una nota del índice por su ruta absoluta.
    pub fn remove_path(&mut self, path: &Path) -> Option<Note> {
        self.notes.remove(path)
    }

    /// Obtiene una referencia inmutable a una nota indexada.
    pub fn get(&self, path: &Path) -> Option<&Note> {
        self.notes.get(path)
    }

    /// Obtiene una referencia mutable a una nota indexada.
    pub fn get_mut(&mut self, path: &Path) -> Option<&mut Note> {
        self.notes.get_mut(path)
    }

    /// Lista resúmenes filtrados por texto de búsqueda y `NoteFilter` sin contexto de Hyprland.
    pub fn list_filtered(&self, query: &str, filter: &NoteFilter) -> Vec<NoteSummary> {
        self.list_filtered_with_context(query, filter, &HyprContext::default())
    }

    /// Lista resúmenes filtrados aplicando prioridad contextual de Hyprland:
    /// 1) Fijadas (`pinned`),
    /// 2) Vinculadas a la app activa (`AppState::Active`),
    /// 3) Vinculadas a alguna app abierta (`AppState::Open`),
    /// 4) Más recientes por `updated` descendente (y `title` ascendente en empate).
    ///
    /// En `NoteFilter::Recent`, ordena estrictamente por `updated` descendente.
    pub fn list_filtered_with_context(
        &self,
        query: &str,
        filter: &NoteFilter,
        hypr: &HyprContext,
    ) -> Vec<NoteSummary> {
        let query_norm = query.trim().to_lowercase();

        let mut summaries: Vec<NoteSummary> = self
            .notes
            .values()
            .filter(|note| matches_filter(note, filter, hypr))
            .filter(|note| matches_query(note, &query_norm))
            .map(note_to_summary)
            .collect();

        summaries.sort_by(|a, b| {
            let primary = if matches!(filter, NoteFilter::Recent) {
                compare_updated_desc(&a.updated, &b.updated)
            } else {
                let rank_a = context_priority_rank(&a.apps, hypr);
                let rank_b = context_priority_rank(&b.apps, hypr);
                b.pinned
                    .cmp(&a.pinned)
                    .then_with(|| rank_b.cmp(&rank_a))
                    .then_with(|| compare_updated_desc(&a.updated, &b.updated))
            };

            primary
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });

        summaries
    }

    /// Retorna todas las etiquetas únicas presentes en el vault ordenadas alfabéticamente.
    pub fn all_tags(&self) -> Vec<String> {
        let mut unique: BTreeMap<String, String> = BTreeMap::new();
        for note in self.notes.values() {
            for tag in &note.meta.tags {
                let key = tag.to_lowercase();
                unique.entry(key).or_insert_with(|| tag.clone());
            }
        }
        unique.into_values().collect()
    }

    /// Retorna todas las aplicaciones vinculadas únicas presentes en el índice (incluyendo apps cerradas),
    /// ordenadas alfabéticamente.
    pub fn all_linked_apps(&self) -> Vec<String> {
        let mut unique: BTreeMap<String, String> = BTreeMap::new();
        for note in self.notes.values() {
            for app in &note.meta.notespdy_apps {
                let trimmed = app.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let key = trimmed.to_lowercase();
                unique.entry(key).or_insert_with(|| trimmed.to_string());
            }
        }
        unique.into_values().collect()
    }

    /// Número de notas actualmente indexadas.
    pub fn len(&self) -> usize {
        self.notes.len()
    }

    /// Retorna `true` si el índice no contiene notas.
    pub fn is_empty(&self) -> bool {
        self.notes.is_empty()
    }
}

fn is_ignored_walk_entry(entry: &DirEntry) -> bool {
    if entry.depth() == 0 {
        return false;
    }
    entry
        .file_name()
        .to_str()
        .map(|name| name.starts_with('.'))
        .unwrap_or(false)
}

pub(crate) fn resolve_scoped_root(
    vault_root: &Path,
    quick_notes_dir: &str,
    scope_to_quick_dir: bool,
) -> Result<PathBuf> {
    if !vault_root.exists() {
        anyhow::bail!("vault path does not exist: {}", vault_root.display());
    }
    if !vault_root.is_dir() {
        anyhow::bail!("vault path is not a directory: {}", vault_root.display());
    }

    if scope_to_quick_dir {
        let trimmed = quick_notes_dir.trim();
        let effective = if trimmed.is_empty() {
            DEFAULT_QUICK_NOTES_DIR
        } else {
            trimmed
        };
        let target = vault_root.join(effective);
        fs::create_dir_all(&target).with_context(|| {
            format!("failed to create quick notes directory {}", target.display())
        })?;
        Ok(target)
    } else {
        Ok(vault_root.to_path_buf())
    }
}

pub(crate) fn is_hidden_relative_path(vault_root: &Path, path: &Path) -> bool {
    let rel = path.strip_prefix(vault_root).unwrap_or(path);
    for component in rel.components() {
        if let Component::Normal(part) = component
            && let Some(s) = part.to_str()
            && s.starts_with('.')
        {
            return true;
        }
    }
    false
}

pub(crate) fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("md"))
        .unwrap_or(false)
}

fn matches_filter(note: &Note, filter: &NoteFilter, hypr: &HyprContext) -> bool {
    match filter {
        NoteFilter::All | NoteFilter::Recent => true,
        NoteFilter::Pinned => note.meta.notespdy_pinned,
        NoteFilter::Quick => note.meta.notespdy_quick,
        NoteFilter::CurrentApp => hypr.active_class.as_deref().is_some_and(|active| {
            note.meta
                .notespdy_apps
                .iter()
                .any(|app| app.eq_ignore_ascii_case(active))
        }),
        NoteFilter::PendingFiles => note.meta.notespdy_files.iter().any(|f| !f.done),
        NoteFilter::App(target) => note
            .meta
            .notespdy_apps
            .iter()
            .any(|app| app.eq_ignore_ascii_case(target)),
        NoteFilter::Tag(target) => note
            .meta
            .tags
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case(target)),
    }
}

fn context_priority_rank(apps: &[String], hypr: &HyprContext) -> u8 {
    let mut best = 0u8;
    for app in apps {
        match hypr.state_for(app) {
            AppState::Active => return 2,
            AppState::Open { .. } => best = best.max(1),
            AppState::Inactive => {}
        }
    }
    best
}

fn matches_query(note: &Note, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }

    if note.display_title().to_lowercase().contains(query_lower) {
        return true;
    }
    if note
        .meta
        .tags
        .iter()
        .any(|t| t.to_lowercase().contains(query_lower))
    {
        return true;
    }
    if note
        .meta
        .notespdy_apps
        .iter()
        .any(|app| app.to_lowercase().contains(query_lower))
    {
        return true;
    }
    if note.body.to_lowercase().contains(query_lower) {
        return true;
    }
    note.rel_path
        .to_string_lossy()
        .to_lowercase()
        .contains(query_lower)
}

fn note_to_summary(note: &Note) -> NoteSummary {
    let pending_files_count = note.meta.notespdy_files.iter().filter(|f| !f.done).count();
    let total_files_count = note.meta.notespdy_files.len();

    NoteSummary {
        path: note.path.clone(),
        rel_path: note.rel_path.clone(),
        title: note.display_title(),
        tags: note.meta.tags.clone(),
        apps: note.meta.notespdy_apps.clone(),
        pending_files_count,
        total_files_count,
        updated: note.meta.updated,
        pinned: note.meta.notespdy_pinned,
        quick: note.meta.notespdy_quick,
        snippet: extract_snippet(&note.body, 120),
    }
}

fn extract_snippet(body: &str, max_chars: usize) -> String {
    let mut collapsed = String::new();
    for line in body.lines() {
        let trimmed = line.trim().trim_start_matches('#').trim();
        if trimmed.is_empty() {
            continue;
        }
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(trimmed);
        if collapsed.chars().count() >= max_chars {
            break;
        }
    }

    let char_count = collapsed.chars().count();
    if char_count <= max_chars {
        collapsed
    } else {
        let truncated: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{}…", truncated.trim_end())
    }
}

fn compare_updated_desc(
    a: &Option<DateTime<FixedOffset>>,
    b: &Option<DateTime<FixedOffset>>,
) -> Ordering {
    match (a, b) {
        (Some(dt_a), Some(dt_b)) => dt_b.cmp(dt_a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

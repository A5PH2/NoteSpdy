//! Vigilancia del sistema de archivos del vault mediante `notify` (inotify en Linux).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use async_channel::Sender;
use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::core::index::{is_hidden_relative_path, is_markdown_file, resolve_scoped_root};

/// Eventos emitidos por el watcher del vault hacia el núcleo/UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultEvent {
    Modified(PathBuf),
    Removed(PathBuf),
    RescanRequired,
}

/// Mantiene activo un `RecommendedWatcher` sobre el directorio del vault.
pub struct VaultWatcher {
    _watcher: RecommendedWatcher,
    vault_root: PathBuf,
}

impl VaultWatcher {
    /// Inicia el watcher recursivo sobre `vault_root` y reenvía eventos relevantes al canal `tx`.
    pub fn start(vault_root: PathBuf, tx: Sender<VaultEvent>) -> Result<Self> {
        if !vault_root.exists() {
            anyhow::bail!("cannot watch non-existent vault path: {}", vault_root.display());
        }

        let root_for_cb = vault_root.clone();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            handle_notify_result(res, &root_for_cb, &tx);
        })
        .context("failed to initialize filesystem watcher")?;

        watcher
            .watch(&vault_root, RecursiveMode::Recursive)
            .with_context(|| format!("failed to watch vault directory {}", vault_root.display()))?;

        Ok(Self {
            _watcher: watcher,
            vault_root,
        })
    }

    /// Inicia el watcher aplicando el alcance configurado: si `scope_to_quick_dir` es `true`,
    /// crea `vault_root/quick_notes_dir` si no existe y vigila únicamente esa subcarpeta.
    pub fn start_scoped(
        vault_root: &Path,
        quick_notes_dir: &str,
        scope_to_quick_dir: bool,
        tx: Sender<VaultEvent>,
    ) -> Result<Self> {
        let target = resolve_scoped_root(vault_root, quick_notes_dir, scope_to_quick_dir)?;
        Self::start(target, tx)
    }

    /// Retorna la ruta raíz vigilada.
    pub fn vault_root(&self) -> &Path {
        &self.vault_root
    }
}

fn handle_notify_result(
    res: notify::Result<Event>,
    vault_root: &Path,
    tx: &Sender<VaultEvent>,
) {
    let event = match res {
        Ok(ev) => ev,
        Err(err) => {
            tracing::warn!(error = %err, "Vault watcher reported an error; requesting rescan");
            let _ = tx.send_blocking(VaultEvent::RescanRequired);
            return;
        }
    };

    if event.need_rescan() {
        let _ = tx.send_blocking(VaultEvent::RescanRequired);
        return;
    }

    match event.kind {
        EventKind::Remove(_) => {
            for path in event.paths {
                if is_relevant_markdown_path(vault_root, &path) {
                    let _ = tx.send_blocking(VaultEvent::Removed(path));
                }
            }
        }
        EventKind::Modify(ModifyKind::Name(_)) => {
            for path in event.paths {
                if is_relevant_markdown_path(vault_root, &path) {
                    let vault_ev = if path.exists() {
                        VaultEvent::Modified(path)
                    } else {
                        VaultEvent::Removed(path)
                    };
                    let _ = tx.send_blocking(vault_ev);
                }
            }
        }
        EventKind::Create(_)
        | EventKind::Modify(ModifyKind::Data(_))
        | EventKind::Modify(ModifyKind::Any) => {
            for path in event.paths {
                if is_relevant_markdown_path(vault_root, &path) {
                    let _ = tx.send_blocking(VaultEvent::Modified(path));
                }
            }
        }
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Metadata(_)) => {}
        EventKind::Any | EventKind::Modify(ModifyKind::Other) | EventKind::Other => {
            for path in event.paths {
                if is_relevant_markdown_path(vault_root, &path) {
                    let vault_ev = if path.exists() {
                        VaultEvent::Modified(path)
                    } else {
                        VaultEvent::Removed(path)
                    };
                    let _ = tx.send_blocking(vault_ev);
                }
            }
        }
    }
}

fn is_relevant_markdown_path(vault_root: &Path, path: &Path) -> bool {
    if !path.starts_with(vault_root) {
        return false;
    }
    if is_hidden_relative_path(vault_root, path) {
        return false;
    }
    if is_temp_filename(path) {
        return false;
    }
    is_markdown_file(path)
}

fn is_temp_filename(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    name.starts_with('.')
        || name.ends_with('~')
        || name.ends_with(".tmp")
        || name.ends_with(".swp")
        || name.ends_with(".part")
        || name.ends_with(".bak")
}

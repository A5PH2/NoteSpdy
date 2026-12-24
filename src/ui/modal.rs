//! Ventana modal flotante de NoteSpdy: Dashboard contextual de tarjetas + Editor enfocado.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use sourceview5::prelude::*;

use crate::config::{Config, ThemeMode};
use crate::core::{
    DEFAULT_PREVIEW_MAX_BYTES, DynamicPalette, FilePreview, Note, NoteFilter, NoteIndex,
    NoteSummary, PendingFile, ThemeWatcher, VaultEvent, VaultWatcher, abbreviate_home,
    build_dynamic_css, create_note, delete_note, open_pending_file_with, parse_note,
    read_file_preview, sanitize_title_filename, save_and_sync_note,
    sync_title_from_filename_if_renamed,
};
use crate::hyprland::{
    AppMeta, AppState, DesktopApp, HyprContext, combine_app_choices, installed_apps_cached,
    resolve_app_meta_from,
};
use crate::ipc::IpcCommand;
use crate::ui::build_logo_image;
use crate::ui::quick::{self, QuickWidgets};

const EMBEDDED_CSS: &str = include_str!("style.css");
const STYLE_SCHEMES: [&str; 4] = ["Adwaita-dark", "solarized-dark", "oblivion", "kate-dark"];
const MODAL_WIDTH: i32 = 820;
const MODAL_HEIGHT: i32 = 540;
const MODAL_MIN_WIDTH: i32 = 520;
const MODAL_MIN_HEIGHT: i32 = 360;
const RENAME_CORRELATION_WINDOW_SECS: u64 = 5;

/// Destino que solicitó crear una nota nueva.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CreateTarget {
    Modal,
    Quick,
}

/// Acción a ejecutar al finalizar la captura asíncrona de `HyprContext`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextTarget {
    Modal,
    Quick,
    QuickNewNote,
}

/// Trabajos de I/O serializados ejecutados en orden FIFO por un único hilo worker.
enum IoJob {
    ScanVault {
        vault_root: PathBuf,
        quick_notes_dir: String,
        scope_to_quick_dir: bool,
    },
    StartWatcher {
        vault_root: PathBuf,
        quick_notes_dir: String,
        scope_to_quick_dir: bool,
        watcher_tx: Sender<VaultEvent>,
    },
    CreateNote {
        vault_root: PathBuf,
        quick_notes_dir: String,
        target: CreateTarget,
    },
    SaveNote {
        note: Box<Note>,
        index_root: PathBuf,
    },
    DeleteNote {
        path: PathBuf,
    },
    LoadExternalFile {
        active_root: PathBuf,
        path: PathBuf,
    },
    SaveConfig {
        config: Config,
    },
    LoadInstalledApps,
    OpenPendingFile {
        path: String,
        file_opener: String,
    },
    ReadFilePreview {
        path: String,
    },
    ApplyTheme {
        mode: ThemeMode,
        scheme_path: PathBuf,
    },
    ReloadDynamicTheme {
        scheme_path: PathBuf,
    },
}

/// Mensajes internos enviados desde hilos de fondo hacia el hilo principal de GTK.
enum UiMessage {
    VaultScanned {
        vault_root: PathBuf,
        result: Result<NoteIndex, String>,
    },
    NoteCreated {
        target: CreateTarget,
        result: Result<Note, String>,
    },
    NoteSaved {
        old_path: Option<PathBuf>,
        path: PathBuf,
        result: Result<(Note, bool), String>,
    },
    NoteDeleted {
        path: PathBuf,
        result: Result<(), String>,
    },
    ExternalFileLoaded {
        path: PathBuf,
        result: Result<Option<Note>, String>,
    },
    WatcherStarted {
        vault_root: PathBuf,
        result: Result<VaultWatcher, String>,
    },
    ConfigSaved {
        result: Result<(), String>,
    },
    ContextCaptured {
        hypr: HyprContext,
        target: ContextTarget,
    },
    InstalledAppsLoaded(Vec<DesktopApp>),
    PendingFileOpened {
        path: String,
        result: Result<(), String>,
    },
    FilePreviewLoaded {
        path: String,
        result: Result<FilePreview, String>,
    },
    ThemeCssUpdated(String),
}

/// Estado compartido entre el worker de I/O y la UI para filtrar ecos propios de `VaultWatcher`.
#[derive(Default)]
struct SyncTracker {
    saved_hashes: HashMap<PathBuf, u64>,
    renamed_from: HashSet<PathBuf>,
    deleted_paths: HashSet<PathBuf>,
}

/// Referencias a los widgets GTK4 del modal.
#[derive(Clone)]
pub(crate) struct UiWidgets {
    window: gtk4::ApplicationWindow,
    main_stack: gtk4::Stack,
    // Overlays internos
    preview_overlay: gtk4::Box,
    preview_title_label: gtk4::Label,
    preview_path_label: gtk4::Label,
    preview_banner_label: gtk4::Label,
    preview_open_btn: gtk4::Button,
    preview_copy_btn: gtk4::Button,
    preview_close_btn: gtk4::Button,
    preview_buffer: sourceview5::Buffer,
    confirm_delete_overlay: gtk4::Box,
    confirm_delete_note_label: gtk4::Label,
    confirm_delete_cancel_btn: gtk4::Button,
    confirm_delete_ok_btn: gtk4::Button,
    // Onboarding
    onboarding_status: gtk4::Label,
    onboarding_pick_btn: gtk4::Button,
    // Dashboard
    search_entry: gtk4::SearchEntry,
    active_app_badge: gtk4::Box,
    active_app_icon_slot: gtk4::Box,
    filter_all: gtk4::ToggleButton,
    filter_current_app: gtk4::ToggleButton,
    filter_pending_files: gtk4::ToggleButton,
    filter_pinned: gtk4::ToggleButton,
    filter_recent: gtk4::ToggleButton,
    filter_app_sentinel: gtk4::ToggleButton,
    app_filter_menu_btn: gtk4::MenuButton,
    app_filter_popover: gtk4::Popover,
    app_filter_list: gtk4::Box,
    settings_btn: gtk4::Button,
    new_note_btn: gtk4::Button,
    close_btn: gtk4::Button,
    dashboard_content_stack: gtk4::Stack,
    cards_flowbox: gtk4::FlowBox,
    // Editor
    editor_back_btn: gtk4::Button,
    title_entry: gtk4::Entry,
    status_label: gtk4::Label,
    pin_button: gtk4::ToggleButton,
    delete_button: gtk4::Button,
    editor_apps_box: gtk4::Box,
    add_app_popover: gtk4::Popover,
    add_app_search: gtk4::SearchEntry,
    add_custom_app_btn: gtk4::Button,
    add_app_list_box: gtk4::Box,
    files_toggle_btn: gtk4::ToggleButton,
    files_revealer: gtk4::Revealer,
    files_list_box: gtk4::Box,
    add_file_entry: gtk4::Entry,
    browse_file_btn: gtk4::Button,
    source_view: sourceview5::View,
    source_buffer: sourceview5::Buffer,
    // Settings inline
    settings_back_btn: gtk4::Button,
    settings_vault_label: gtk4::Label,
    change_vault_btn: gtk4::Button,
    font_system_btn: gtk4::ToggleButton,
    font_hack_btn: gtk4::ToggleButton,
    font_mono_btn: gtk4::ToggleButton,
    theme_classic_btn: gtk4::ToggleButton,
    theme_dynamic_btn: gtk4::ToggleButton,
    opener_auto_btn: gtk4::ToggleButton,
    opener_zed_btn: gtk4::ToggleButton,
    opener_custom_sentinel: gtk4::ToggleButton,
    file_opener_entry: gtk4::Entry,
    file_opener_apply_btn: gtk4::Button,
    // Providers CSS dinámicos (tema + tipografía)
    theme_css_provider: gtk4::CssProvider,
    font_css_provider: gtk4::CssProvider,
}

/// Estado mutable compartido del daemon mantenido exclusivamente en el hilo principal de GTK.
pub(crate) struct UiState {
    pub(crate) config: Config,
    pub(crate) active_vault: Option<PathBuf>,
    pub(crate) index: Option<NoteIndex>,
    pub(crate) active_note: Option<Note>,
    pub(crate) quick_note: Option<Note>,
    pub(crate) filter: NoteFilter,
    pub(crate) query: String,
    pub(crate) hypr_context: HyprContext,
    pub(crate) installed_apps: Vec<DesktopApp>,
    pub(crate) autosave_timer: Option<glib::SourceId>,
    pub(crate) quick_autosave_timer: Option<glib::SourceId>,
    pub(crate) pending_delete_target: Option<PathBuf>,
    pub(crate) preview_current_path: Option<String>,
    pub(crate) preview_current_content: String,
    sync_tracker: Arc<Mutex<SyncTracker>>,
    recent_removed: HashMap<u64, (PathBuf, Instant)>,
    watcher: Option<VaultWatcher>,
    watcher_tx: Sender<VaultEvent>,
    io_tx: Sender<IoJob>,
    ui_tx: Sender<UiMessage>,
    pub(crate) suppress_updates: bool,
    pub(crate) quick_suppress_updates: bool,
}

/// Construye e inicializa la ventana modal flotante de NoteSpdy.
pub fn build_modal_window(
    app: &gtk4::Application,
    config: Config,
    ipc_rx: Receiver<IpcCommand>,
    start_visible: bool,
) -> gtk4::ApplicationWindow {
    load_base_css();

    let (ui_tx, ui_rx) = async_channel::unbounded::<UiMessage>();
    let (watcher_tx, watcher_rx) = async_channel::unbounded::<VaultEvent>();
    let (theme_tx, theme_rx) = async_channel::unbounded::<()>();
    let (io_tx, io_rx) = async_channel::unbounded::<IoJob>();
    let sync_tracker = Arc::new(Mutex::new(SyncTracker::default()));

    spawn_io_worker(io_rx, ui_tx.clone(), theme_tx, Arc::clone(&sync_tracker));

    let widgets = create_widgets(app, &config);
    let quick_widgets = quick::create_quick_widgets(app, &config);
    apply_editor_font(
        &widgets.font_css_provider,
        &config.font_family,
        config.font_size,
    );

    let state = Rc::new(RefCell::new(UiState {
        config: config.clone(),
        active_vault: None,
        index: None,
        active_note: None,
        quick_note: None,
        filter: NoteFilter::All,
        query: String::new(),
        hypr_context: HyprContext::default(),
        installed_apps: Vec::new(),
        autosave_timer: None,
        quick_autosave_timer: None,
        pending_delete_target: None,
        preview_current_path: None,
        preview_current_content: String::new(),
        sync_tracker,
        recent_removed: HashMap::new(),
        watcher: None,
        watcher_tx,
        io_tx,
        ui_tx: ui_tx.clone(),
        suppress_updates: false,
        quick_suppress_updates: false,
    }));

    wire_events(&widgets, &quick_widgets, &state);
    quick::wire_quick_events(&quick_widgets, &widgets, &state);
    spawn_ui_message_loop(widgets.clone(), quick_widgets.clone(), Rc::clone(&state), ui_rx);
    spawn_watcher_event_loop(
        widgets.clone(),
        quick_widgets.clone(),
        Rc::clone(&state),
        watcher_rx,
    );
    spawn_theme_event_loop(Rc::clone(&state), theme_rx);
    spawn_ipc_loop(
        widgets.clone(),
        quick_widgets.clone(),
        Rc::clone(&state),
        ipc_rx,
    );

    // Cargar caché de aplicaciones instaladas (.desktop) en el worker de I/O.
    enqueue_io(&state, IoJob::LoadInstalledApps);

    // Si el usuario tiene activado el tema dinámico, aplicarlo y arrancar ThemeWatcher en el worker.
    if config.theme_mode == ThemeMode::Dynamic {
        let scheme_path = config.resolved_caelestia_scheme_path();
        enqueue_io(
            &state,
            IoJob::ApplyTheme {
                mode: ThemeMode::Dynamic,
                scheme_path,
            },
        );
    }

    if let Some(vault_path) = config.resolved_vault_path() {
        activate_vault(&widgets, &quick_widgets, &state, vault_path);
    } else {
        show_onboarding(
            &widgets,
            "Selecciona la carpeta de tu vault de Obsidian para comenzar.",
        );
    }

    quick_widgets.window.set_visible(false);

    if start_visible {
        capture_hypr_context_async(ui_tx, ContextTarget::Modal);
    } else {
        widgets.window.set_visible(false);
    }

    widgets.window
}

/// Captura `HyprContext` en un hilo de fondo ligero (fuera del worker de disco y fuera de GTK)
/// para capturar la app activa antes de presentar la ventana.
fn capture_hypr_context_async(ui_tx: Sender<UiMessage>, target: ContextTarget) {
    let tx_thread = ui_tx.clone();
    let builder = thread::Builder::new().name("notespdy-hypr-ctx".to_string());
    if let Err(err) = builder.spawn(move || {
        let hypr = HyprContext::capture();
        let _ = tx_thread.send_blocking(UiMessage::ContextCaptured { hypr, target });
    }) {
        tracing::warn!(error = %err, "Failed to spawn HyprContext capture thread");
        let _ = ui_tx.try_send(UiMessage::ContextCaptured {
            hypr: HyprContext::default(),
            target,
        });
    }
}

/// Arranca el único hilo worker de I/O que procesa operaciones de disco de forma serializada (FIFO).
fn spawn_io_worker(
    io_rx: Receiver<IoJob>,
    ui_tx: Sender<UiMessage>,
    theme_tx: Sender<()>,
    sync_tracker: Arc<Mutex<SyncTracker>>,
) {
    let builder = thread::Builder::new().name("notespdy-io".to_string());
    let spawn_res = builder.spawn(move || {
        let mut remapped_paths: HashMap<PathBuf, PathBuf> = HashMap::new();
        let mut theme_watcher: Option<ThemeWatcher> = None;
        while let Ok(job) = io_rx.recv_blocking() {
            match job {
                IoJob::ScanVault {
                    vault_root,
                    quick_notes_dir,
                    scope_to_quick_dir,
                } => {
                    remapped_paths.clear();
                    let result = NoteIndex::scan_scoped(
                        &vault_root,
                        &quick_notes_dir,
                        scope_to_quick_dir,
                    )
                    .map_err(|err| err.to_string());
                    let _ = ui_tx.send_blocking(UiMessage::VaultScanned { vault_root, result });
                }
                IoJob::StartWatcher {
                    vault_root,
                    quick_notes_dir,
                    scope_to_quick_dir,
                    watcher_tx,
                } => {
                    let result = VaultWatcher::start_scoped(
                        &vault_root,
                        &quick_notes_dir,
                        scope_to_quick_dir,
                        watcher_tx,
                    )
                    .map_err(|err| err.to_string());
                    let _ = ui_tx.send_blocking(UiMessage::WatcherStarted { vault_root, result });
                }
                IoJob::CreateNote {
                    vault_root,
                    quick_notes_dir,
                    target,
                } => {
                    let result = create_note(&vault_root, &quick_notes_dir, "")
                        .inspect(|note| {
                            record_saved_hash(&sync_tracker, &note.path, note.content_hash);
                        })
                        .map_err(|err| err.to_string());
                    let _ = ui_tx.send_blocking(UiMessage::NoteCreated { target, result });
                }
                IoJob::SaveNote {
                    mut note,
                    index_root,
                } => {
                    for _ in 0..16 {
                        match remapped_paths.get(&note.path) {
                            Some(mapped) if mapped != &note.path => {
                                note.path = mapped.clone();
                                note.rel_path = mapped
                                    .strip_prefix(&index_root)
                                    .unwrap_or(mapped)
                                    .to_path_buf();
                            }
                            _ => break,
                        }
                    }

                    let orig_path = note.path.clone();
                    let will_attempt_rename = !note.has_invalid_frontmatter
                        && note
                            .meta
                            .title
                            .as_deref()
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                            .map(|title| {
                                let desired_stem = sanitize_title_filename(title);
                                let current_stem = note
                                    .path
                                    .file_stem()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("");
                                current_stem != desired_stem
                            })
                            .unwrap_or(false);

                    if will_attempt_rename {
                        let mut tracker = lock_tracker(&sync_tracker);
                        tracker.renamed_from.insert(orig_path.clone());
                    }

                    match save_and_sync_note(&mut note, &index_root) {
                        Ok(outcome) => {
                            {
                                let mut tracker = lock_tracker(&sync_tracker);
                                tracker
                                    .saved_hashes
                                    .insert(outcome.new_path.clone(), note.content_hash);
                                if let Some(ref old_p) = outcome.old_path {
                                    tracker.saved_hashes.remove(old_p);
                                    tracker.renamed_from.insert(old_p.clone());
                                    remapped_paths
                                        .insert(old_p.clone(), outcome.new_path.clone());
                                } else if will_attempt_rename {
                                    tracker.renamed_from.remove(&orig_path);
                                }
                            }
                            let _ = ui_tx.send_blocking(UiMessage::NoteSaved {
                                old_path: outcome.old_path,
                                path: outcome.new_path,
                                result: Ok((*note, outcome.saved)),
                            });
                        }
                        Err(err) => {
                            if will_attempt_rename {
                                let mut tracker = lock_tracker(&sync_tracker);
                                tracker.renamed_from.remove(&orig_path);
                            }
                            let _ = ui_tx.send_blocking(UiMessage::NoteSaved {
                                old_path: None,
                                path: orig_path,
                                result: Err(err.to_string()),
                            });
                        }
                    }
                }
                IoJob::DeleteNote { mut path } => {
                    for _ in 0..16 {
                        match remapped_paths.get(&path) {
                            Some(mapped) if mapped != &path => {
                                path = mapped.clone();
                            }
                            _ => break,
                        }
                    }
                    remapped_paths.retain(|k, v| k != &path && v != &path);

                    {
                        let mut tracker = lock_tracker(&sync_tracker);
                        tracker.saved_hashes.remove(&path);
                        tracker.deleted_paths.insert(path.clone());
                    }
                    let result = delete_note(&path).map_err(|err| err.to_string());
                    let _ = ui_tx.send_blocking(UiMessage::NoteDeleted { path, result });
                }
                IoJob::LoadExternalFile { active_root, path } => {
                    let result = if !path.starts_with(&active_root) || !path.is_file() {
                        Ok(None)
                    } else {
                        fs::read_to_string(&path)
                            .map(|raw| {
                                let rel_path = path
                                    .strip_prefix(&active_root)
                                    .unwrap_or(&path)
                                    .to_path_buf();
                                Some(parse_note(&raw, path.clone(), rel_path))
                            })
                            .map_err(|err| err.to_string())
                    };

                    if let Ok(Some(ref note)) = result
                        && is_recent_saved_hash(&sync_tracker, &note.path, note.content_hash)
                    {
                        continue;
                    }

                    let _ = ui_tx.send_blocking(UiMessage::ExternalFileLoaded { path, result });
                }
                IoJob::SaveConfig { config } => {
                    let result = config.save().map_err(|err| err.to_string());
                    let _ = ui_tx.send_blocking(UiMessage::ConfigSaved { result });
                }
                IoJob::LoadInstalledApps => {
                    let apps = installed_apps_cached();
                    let _ = ui_tx.send_blocking(UiMessage::InstalledAppsLoaded(apps));
                }
                IoJob::OpenPendingFile { path, file_opener } => {
                    let result =
                        open_pending_file_with(&path, &file_opener).map_err(|err| err.to_string());
                    let _ = ui_tx.send_blocking(UiMessage::PendingFileOpened { path, result });
                }
                IoJob::ReadFilePreview { path } => {
                    let result = read_file_preview(&path, DEFAULT_PREVIEW_MAX_BYTES)
                        .map_err(|err| err.to_string());
                    let _ = ui_tx.send_blocking(UiMessage::FilePreviewLoaded { path, result });
                }
                IoJob::ApplyTheme { mode, scheme_path } => match mode {
                    ThemeMode::Classic => {
                        drop(theme_watcher.take());
                        tracing::debug!("Applied Classic theme and stopped ThemeWatcher");
                        let _ = ui_tx.send_blocking(UiMessage::ThemeCssUpdated(String::new()));
                    }
                    ThemeMode::Dynamic => {
                        let palette = DynamicPalette::load_from_path(&scheme_path);
                        let css = build_dynamic_css(&palette);
                        let watcher = ThemeWatcher::start(scheme_path, theme_tx.clone());
                        tracing::debug!(
                            active = watcher.is_active(),
                            path = %watcher.scheme_path().display(),
                            "Applied Dynamic theme"
                        );
                        theme_watcher = Some(watcher);
                        let _ = ui_tx.send_blocking(UiMessage::ThemeCssUpdated(css));
                    }
                },
                IoJob::ReloadDynamicTheme { scheme_path } => {
                    if theme_watcher.is_some() {
                        let palette = DynamicPalette::load_from_path(&scheme_path);
                        let css = build_dynamic_css(&palette);
                        let _ = ui_tx.send_blocking(UiMessage::ThemeCssUpdated(css));
                    }
                }
            }
        }
    });

    if let Err(err) = spawn_res {
        tracing::error!(error = %err, "Failed to spawn serialized I/O worker thread");
    }
}

fn lock_tracker(
    sync_tracker: &Arc<Mutex<SyncTracker>>,
) -> std::sync::MutexGuard<'_, SyncTracker> {
    sync_tracker
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn record_saved_hash(sync_tracker: &Arc<Mutex<SyncTracker>>, path: &Path, hash: u64) {
    let mut tracker = lock_tracker(sync_tracker);
    tracker.saved_hashes.insert(path.to_path_buf(), hash);
}

fn is_recent_saved_hash(sync_tracker: &Arc<Mutex<SyncTracker>>, path: &Path, hash: u64) -> bool {
    let tracker = lock_tracker(sync_tracker);
    tracker.saved_hashes.get(path) == Some(&hash)
}

fn clear_tracker(sync_tracker: &Arc<Mutex<SyncTracker>>) {
    let mut tracker = lock_tracker(sync_tracker);
    tracker.saved_hashes.clear();
    tracker.renamed_from.clear();
    tracker.deleted_paths.clear();
}

fn enqueue_io(state: &Rc<RefCell<UiState>>, job: IoJob) {
    let tx = state.borrow().io_tx.clone();
    if let Err(err) = tx.try_send(job) {
        tracing::error!(error = %err, "Failed to enqueue I/O job on worker channel");
    }
}

fn load_base_css() {
    let provider = gtk4::CssProvider::new();
    provider.load_from_string(EMBEDDED_CSS);
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    } else {
        tracing::warn!("Could not obtain default GDK display to attach CSS provider");
    }
}

fn create_theme_css_provider() -> gtk4::CssProvider {
    let provider = gtk4::CssProvider::new();
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
    }
    provider
}

fn create_font_css_provider() -> gtk4::CssProvider {
    let provider = gtk4::CssProvider::new();
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION + 2,
        );
    }
    provider
}

fn apply_editor_font(provider: &gtk4::CssProvider, font_family: &str, font_size: u32) {
    let size = font_size.clamp(10, 32);
    let preview_size = size.saturating_sub(1).max(10);
    let trimmed = font_family.trim();
    let (editor_family, preview_family) =
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("system") {
            ("sans-serif".to_string(), "monospace".to_string())
        } else if trimmed.eq_ignore_ascii_case("monospace") {
            ("monospace".to_string(), "monospace".to_string())
        } else {
            let escaped: String = trimmed
                .chars()
                .filter(|c| !matches!(c, '\n' | '\r' | '\0'))
                .flat_map(|c| match c {
                    '\\' => vec!['\\', '\\'],
                    '"' => vec!['\\', '"'],
                    other => vec![other],
                })
                .collect();
            let rule = format!("\"{escaped}\", \"Hack Nerd Font\", \"Hack\", monospace");
            (rule.clone(), rule)
        };

    let css = format!(
        "textview.notespdy-editor, textview.notespdy-editor text {{ font-family: {editor_family}; font-size: {size}px; }}\n\
         textview.notespdy-preview-view, textview.notespdy-preview-view text {{ font-family: {preview_family}; font-size: {preview_size}px; }}"
    );
    provider.load_from_string(&css);
}

pub(crate) fn build_app_icon(icon_name: Option<&str>, size: i32) -> gtk4::Image {
    let img = if let Some(raw) = icon_name.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.starts_with('/') {
            gtk4::Image::from_file(raw)
        } else if gdk::Display::default()
            .is_some_and(|display| gtk4::IconTheme::for_display(&display).has_icon(raw))
        {
            gtk4::Image::from_icon_name(raw)
        } else {
            gtk4::Image::from_icon_name("application-x-executable-symbolic")
        }
    } else {
        gtk4::Image::from_icon_name("application-x-executable-symbolic")
    };
    img.set_pixel_size(size);
    img
}

fn open_external_icon_name() -> &'static str {
    if gdk::Display::default()
        .is_some_and(|d| gtk4::IconTheme::for_display(&d).has_icon("external-link-symbolic"))
    {
        "external-link-symbolic"
    } else {
        "document-open-symbolic"
    }
}

fn format_opener_tooltip(file_opener: &str) -> String {
    let trimmed = file_opener.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        "Abrir con xdg-open".to_string()
    } else {
        format!("Abrir con {trimmed}")
    }
}

fn create_widgets(app: &gtk4::Application, config: &Config) -> UiWidgets {
    let window = gtk4::ApplicationWindow::builder()
        .application(app)
        .title("NoteSpdy")
        .default_width(MODAL_WIDTH)
        .default_height(MODAL_HEIGHT)
        .resizable(true)
        .hide_on_close(true)
        .decorated(false)
        .build();
    window.set_size_request(MODAL_MIN_WIDTH, MODAL_MIN_HEIGHT);
    window.add_css_class("notespdy-window");

    tracing::debug!(
        layer_shell_supported = gtk4_layer_shell::is_supported(),
        "Window initialized as standard xdg_toplevel"
    );

    let theme_css_provider = create_theme_css_provider();
    let font_css_provider = create_font_css_provider();

    // --- Vista D: Onboarding ---
    let onboarding_card = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    onboarding_card.set_halign(gtk4::Align::Center);
    onboarding_card.set_valign(gtk4::Align::Center);
    onboarding_card.set_size_request(400, -1);
    onboarding_card.add_css_class("notespdy-section-card");

    let onboarding_title = gtk4::Label::new(Some("NoteSpdy"));
    onboarding_title.add_css_class("notespdy-empty-title");

    let onboarding_status = gtk4::Label::new(Some(
        "Selecciona la carpeta de tu vault de Obsidian para comenzar.",
    ));
    onboarding_status.set_wrap(true);
    onboarding_status.set_justify(gtk4::Justification::Center);
    onboarding_status.add_css_class("notespdy-empty-desc");

    let onboarding_pick_btn = gtk4::Button::with_label("Seleccionar vault...");
    onboarding_pick_btn.set_halign(gtk4::Align::Center);
    onboarding_pick_btn.add_css_class("notespdy-primary-btn");

    if let Some(logo) = build_logo_image(64) {
        logo.set_halign(gtk4::Align::Center);
        onboarding_card.append(&logo);
    }
    onboarding_card.append(&onboarding_title);
    onboarding_card.append(&onboarding_status);
    onboarding_card.append(&onboarding_pick_btn);

    let onboarding_container = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    onboarding_container.set_hexpand(true);
    onboarding_container.set_vexpand(true);
    onboarding_container.append(&onboarding_card);

    let onboarding_handle = gtk4::WindowHandle::new();
    onboarding_handle.set_child(Some(&onboarding_container));

    // --- Vista A: Dashboard de tarjetas ---
    let dashboard_root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    dashboard_root.set_hexpand(true);
    dashboard_root.set_vexpand(true);

    let dashboard_topbar_vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    dashboard_topbar_vbox.add_css_class("notespdy-topbar");

    // Fila 1 del Dashboard: buscador + badge app activa (punto + ícono real) + ajustes + nueva nota + cerrar
    let top_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);

    let search_entry = gtk4::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Buscar notas... (Ctrl+F)"));
    search_entry.set_hexpand(true);
    search_entry.add_css_class("notespdy-search");

    let active_app_badge = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    active_app_badge.set_valign(gtk4::Align::Center);
    active_app_badge.add_css_class("notespdy-active-app-badge");
    active_app_badge.set_visible(false);

    let active_dot = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    active_dot.set_valign(gtk4::Align::Center);
    active_dot.add_css_class("notespdy-dot-active");

    let active_app_icon_slot = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    active_app_icon_slot.set_valign(gtk4::Align::Center);

    active_app_badge.append(&active_dot);
    active_app_badge.append(&active_app_icon_slot);

    let settings_btn = gtk4::Button::from_icon_name("emblem-system-symbolic");
    settings_btn.set_tooltip_text(Some("Ajustes"));
    settings_btn.add_css_class("notespdy-icon-btn");

    let new_note_btn = gtk4::Button::with_label("+");
    new_note_btn.set_tooltip_text(Some("Nueva nota (Ctrl+N)"));
    new_note_btn.add_css_class("notespdy-add-btn");

    let close_btn = gtk4::Button::from_icon_name("window-close-symbolic");
    close_btn.set_tooltip_text(Some("Ocultar (Esc / Ctrl+W)"));
    close_btn.add_css_class("notespdy-icon-btn");

    top_row.append(&search_entry);
    top_row.append(&active_app_badge);
    top_row.append(&settings_btn);
    top_row.append(&new_note_btn);
    top_row.append(&close_btn);

    // Fila 2 del Dashboard: pastillas de filtro + selector compacto por app
    let filter_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);

    let filter_all = gtk4::ToggleButton::with_label("Todas");
    filter_all.set_active(true);
    filter_all.add_css_class("notespdy-pill-btn");

    let filter_current_app = gtk4::ToggleButton::with_label("App actual");
    filter_current_app.set_group(Some(&filter_all));
    filter_current_app.add_css_class("notespdy-pill-btn");

    let filter_pending_files = gtk4::ToggleButton::with_label("Pendientes");
    filter_pending_files.set_group(Some(&filter_all));
    filter_pending_files.add_css_class("notespdy-pill-btn");

    let filter_pinned = gtk4::ToggleButton::with_label("Fijadas");
    filter_pinned.set_group(Some(&filter_all));
    filter_pinned.add_css_class("notespdy-pill-btn");

    let filter_recent = gtk4::ToggleButton::with_label("Recientes");
    filter_recent.set_group(Some(&filter_all));
    filter_recent.add_css_class("notespdy-pill-btn");

    let filter_app_sentinel = gtk4::ToggleButton::new();
    filter_app_sentinel.set_group(Some(&filter_all));

    let app_filter_list = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    let app_filter_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .propagate_natural_height(true)
        .max_content_height(220)
        .min_content_width(180)
        .child(&app_filter_list)
        .build();

    let app_filter_popover = gtk4::Popover::new();
    app_filter_popover.set_has_arrow(false);
    app_filter_popover.set_child(Some(&app_filter_scroll));
    app_filter_popover.add_css_class("notespdy-popover");

    let app_filter_menu_btn = gtk4::MenuButton::new();
    app_filter_menu_btn.set_label("App");
    app_filter_menu_btn.set_tooltip_text(Some("Filtrar por aplicación vinculada"));
    app_filter_menu_btn.set_popover(Some(&app_filter_popover));
    app_filter_menu_btn.add_css_class("notespdy-menu-pill");

    filter_row.append(&filter_all);
    filter_row.append(&filter_current_app);
    filter_row.append(&filter_pending_files);
    filter_row.append(&filter_pinned);
    filter_row.append(&filter_recent);
    filter_row.append(&app_filter_menu_btn);

    dashboard_topbar_vbox.append(&top_row);
    dashboard_topbar_vbox.append(&filter_row);

    let dashboard_header_handle = gtk4::WindowHandle::new();
    dashboard_header_handle.set_child(Some(&dashboard_topbar_vbox));

    let cards_flowbox = gtk4::FlowBox::new();
    cards_flowbox.set_homogeneous(true);
    cards_flowbox.set_min_children_per_line(2);
    cards_flowbox.set_max_children_per_line(3);
    cards_flowbox.set_column_spacing(12);
    cards_flowbox.set_row_spacing(12);
    cards_flowbox.set_selection_mode(gtk4::SelectionMode::None);
    cards_flowbox.set_valign(gtk4::Align::Start);
    cards_flowbox.add_css_class("notespdy-flowbox");

    let dashboard_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&cards_flowbox)
        .build();
    dashboard_scroll.add_css_class("notespdy-dashboard-scroll");

    let empty_dashboard = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    empty_dashboard.set_halign(gtk4::Align::Center);
    empty_dashboard.set_valign(gtk4::Align::Center);
    let empty_dash_title = gtk4::Label::new(Some("Sin notas"));
    empty_dash_title.add_css_class("notespdy-empty-title");
    let empty_dash_desc =
        gtk4::Label::new(Some("Pulsa + o Ctrl+N para crear una nota nueva."));
    empty_dash_desc.add_css_class("notespdy-empty-desc");
    empty_dashboard.append(&empty_dash_title);
    empty_dashboard.append(&empty_dash_desc);

    let dashboard_content_stack = gtk4::Stack::new();
    dashboard_content_stack.set_transition_type(gtk4::StackTransitionType::Crossfade);
    dashboard_content_stack.set_transition_duration(120);
    dashboard_content_stack.add_named(&dashboard_scroll, Some("cards"));
    dashboard_content_stack.add_named(&empty_dashboard, Some("empty"));
    dashboard_content_stack.set_visible_child_name("empty");

    dashboard_root.append(&dashboard_header_handle);
    dashboard_root.append(&dashboard_content_stack);

    // --- Vista B: Editor enfocado (100% del modal) ---
    let editor_root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    editor_root.set_hexpand(true);
    editor_root.set_vexpand(true);

    let editor_topbar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    editor_topbar.add_css_class("notespdy-topbar");

    let editor_back_btn = gtk4::Button::from_icon_name("go-previous-symbolic");
    editor_back_btn.set_tooltip_text(Some("Volver al tablero (Esc)"));
    editor_back_btn.add_css_class("notespdy-icon-btn");

    let title_entry = gtk4::Entry::new();
    title_entry.set_placeholder_text(Some("Título de la nota"));
    title_entry.set_hexpand(true);
    title_entry.add_css_class("notespdy-title-entry");

    let status_label = gtk4::Label::new(Some(""));
    status_label.set_ellipsize(pango::EllipsizeMode::End);
    status_label.set_max_width_chars(24);
    status_label.add_css_class("notespdy-status-label");

    let pin_button = gtk4::ToggleButton::new();
    pin_button.set_icon_name("view-pin-symbolic");
    pin_button.set_tooltip_text(Some("Fijar nota"));
    pin_button.add_css_class("notespdy-icon-btn");

    let delete_button = gtk4::Button::from_icon_name("user-trash-symbolic");
    delete_button.set_tooltip_text(Some("Eliminar nota"));
    delete_button.add_css_class("notespdy-icon-btn");
    delete_button.add_css_class("notespdy-trash-btn");

    editor_topbar.append(&editor_back_btn);
    editor_topbar.append(&title_entry);
    editor_topbar.append(&status_label);
    editor_topbar.append(&pin_button);
    editor_topbar.append(&delete_button);

    let editor_header_handle = gtk4::WindowHandle::new();
    editor_header_handle.set_child(Some(&editor_topbar));

    // Franja de metadatos del editor: chips de apps + botón "+ App" + toggle "Archivos (N)"
    let editor_meta_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    editor_meta_bar.add_css_class("notespdy-meta-bar");

    let editor_apps_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    editor_apps_box.set_valign(gtk4::Align::Center);

    let apps_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Never)
        .hexpand(true)
        .child(&editor_apps_box)
        .build();

    // Popover "+ App"
    let add_app_vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    add_app_vbox.set_width_request(250);

    let add_app_search = gtk4::SearchEntry::new();
    add_app_search.set_placeholder_text(Some("Buscar o escribir clase..."));
    add_app_search.add_css_class("notespdy-search");

    let add_custom_app_btn = gtk4::Button::with_label("Añadir");
    add_custom_app_btn.add_css_class("notespdy-popover-item");
    add_custom_app_btn.set_visible(false);

    let add_app_list_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    let add_app_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .propagate_natural_height(true)
        .max_content_height(200)
        .child(&add_app_list_box)
        .build();

    add_app_vbox.append(&add_app_search);
    add_app_vbox.append(&add_custom_app_btn);
    add_app_vbox.append(&add_app_scroll);

    let add_app_popover = gtk4::Popover::new();
    add_app_popover.set_has_arrow(false);
    add_app_popover.set_child(Some(&add_app_vbox));
    add_app_popover.add_css_class("notespdy-popover");

    let add_app_menu_btn = gtk4::MenuButton::new();
    add_app_menu_btn.set_label("+ App");
    add_app_menu_btn.set_tooltip_text(Some("Vincular aplicación a esta nota"));
    add_app_menu_btn.set_popover(Some(&add_app_popover));
    add_app_menu_btn.add_css_class("notespdy-menu-pill");

    let files_toggle_btn = gtk4::ToggleButton::with_label("Archivos");
    files_toggle_btn.set_tooltip_text(Some("Mostrar u ocultar archivos pendientes"));
    files_toggle_btn.add_css_class("notespdy-pill-btn");

    editor_meta_bar.append(&apps_scroll);
    editor_meta_bar.append(&add_app_menu_btn);
    editor_meta_bar.append(&files_toggle_btn);

    // Cajón animado de Archivos Pendientes en la parte SUPERIOR (justo bajo la franja de metadatos)
    let files_drawer = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    files_drawer.add_css_class("notespdy-files-drawer");

    let files_list_box = gtk4::Box::new(gtk4::Orientation::Vertical, 5);
    let files_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .propagate_natural_height(true)
        .max_content_height(150)
        .child(&files_list_box)
        .build();

    let add_file_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let add_file_entry = gtk4::Entry::new();
    add_file_entry.set_placeholder_text(Some("Pegar ruta de archivo y pulsar Enter..."));
    add_file_entry.set_hexpand(true);
    add_file_entry.add_css_class("notespdy-file-entry");

    let browse_file_btn = gtk4::Button::new();
    let browse_content = gtk4::Box::new(gtk4::Orientation::Horizontal, 5);
    let browse_icon = gtk4::Image::from_icon_name("folder-open-symbolic");
    let browse_label = gtk4::Label::new(Some("Explorar..."));
    browse_content.append(&browse_icon);
    browse_content.append(&browse_label);
    browse_file_btn.set_child(Some(&browse_content));
    browse_file_btn.set_tooltip_text(Some("Seleccionar archivo del sistema"));
    browse_file_btn.add_css_class("notespdy-header-btn");

    add_file_row.append(&add_file_entry);
    add_file_row.append(&browse_file_btn);

    files_drawer.append(&files_scroll);
    files_drawer.append(&add_file_row);

    let files_revealer = gtk4::Revealer::new();
    files_revealer.set_transition_type(gtk4::RevealerTransitionType::SlideDown);
    files_revealer.set_transition_duration(180);
    files_revealer.set_reveal_child(false);
    files_revealer.set_child(Some(&files_drawer));

    let source_buffer = create_markdown_buffer();
    let source_view = sourceview5::View::with_buffer(&source_buffer);
    source_view.set_wrap_mode(gtk4::WrapMode::WordChar);
    source_view.set_show_line_numbers(false);
    source_view.set_highlight_current_line(false);
    source_view.set_auto_indent(true);
    source_view.set_insert_spaces_instead_of_tabs(true);
    source_view.set_tab_width(4);
    source_view.set_pixels_above_lines(3);
    source_view.set_pixels_below_lines(3);
    source_view.set_pixels_inside_wrap(3);
    source_view.set_top_margin(16);
    source_view.set_bottom_margin(20);
    source_view.set_left_margin(24);
    source_view.set_right_margin(24);
    source_view.set_hexpand(true);
    source_view.set_vexpand(true);
    source_view.add_css_class("notespdy-editor");

    let editor_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&source_view)
        .build();
    editor_scroll.add_css_class("notespdy-editor-scroll");

    editor_root.append(&editor_header_handle);
    editor_root.append(&editor_meta_bar);
    editor_root.append(&files_revealer);
    editor_root.append(&editor_scroll);

    // --- Vista C: Ajustes inline ---
    let settings_root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    settings_root.set_hexpand(true);
    settings_root.set_vexpand(true);

    let settings_topbar = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    settings_topbar.add_css_class("notespdy-topbar");

    let settings_back_btn = gtk4::Button::from_icon_name("go-previous-symbolic");
    settings_back_btn.set_tooltip_text(Some("Volver al tablero (Esc)"));
    settings_back_btn.add_css_class("notespdy-icon-btn");

    let settings_title = gtk4::Label::new(Some("Ajustes"));
    settings_title.set_xalign(0.0);
    settings_title.add_css_class("notespdy-empty-title");

    settings_topbar.append(&settings_back_btn);
    settings_topbar.append(&settings_title);

    let settings_header_handle = gtk4::WindowHandle::new();
    settings_header_handle.set_child(Some(&settings_topbar));

    let settings_body = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    settings_body.set_margin_top(16);
    settings_body.set_margin_bottom(18);
    settings_body.set_margin_start(22);
    settings_body.set_margin_end(22);

    // Cabecera discreta de marca y versión en Ajustes
    let brand_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
    brand_header.set_valign(gtk4::Align::Center);
    if let Some(logo) = build_logo_image(28) {
        brand_header.append(&logo);
    }
    let brand_name = gtk4::Label::new(Some("NoteSpdy"));
    brand_name.add_css_class("notespdy-section-title");
    let brand_version = gtk4::Label::new(Some(&format!("v{}", env!("CARGO_PKG_VERSION"))));
    brand_version.add_css_class("notespdy-version-badge");
    brand_header.append(&brand_name);
    brand_header.append(&brand_version);
    settings_body.append(&brand_header);

    // Sección Vault
    let vault_card = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    vault_card.add_css_class("notespdy-section-card");

    let vault_heading = gtk4::Label::new(Some("Vault de Obsidian"));
    vault_heading.set_xalign(0.0);
    vault_heading.add_css_class("notespdy-section-title");

    let settings_vault_label = gtk4::Label::new(Some("Sin vault configurado"));
    settings_vault_label.set_xalign(0.0);
    settings_vault_label.set_ellipsize(pango::EllipsizeMode::Middle);
    settings_vault_label.add_css_class("notespdy-section-desc");

    let change_vault_btn = gtk4::Button::with_label("Cambiar vault...");
    change_vault_btn.set_halign(gtk4::Align::Start);
    change_vault_btn.add_css_class("notespdy-primary-btn");

    vault_card.append(&vault_heading);
    vault_card.append(&settings_vault_label);
    vault_card.append(&change_vault_btn);

    // Sección Tipografía
    let font_card = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    font_card.add_css_class("notespdy-section-card");

    let font_heading = gtk4::Label::new(Some("Tipografía del editor"));
    font_heading.set_xalign(0.0);
    font_heading.add_css_class("notespdy-section-title");

    let font_desc = gtk4::Label::new(Some(
        "Se aplica inmediatamente al editor Markdown y se guarda en config.toml.",
    ));
    font_desc.set_xalign(0.0);
    font_desc.add_css_class("notespdy-section-desc");

    let font_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);

    let font_system_btn = gtk4::ToggleButton::with_label("Sistema");
    font_system_btn.add_css_class("notespdy-pill-btn");

    let font_hack_btn = gtk4::ToggleButton::with_label("Hack");
    font_hack_btn.set_group(Some(&font_system_btn));
    font_hack_btn.add_css_class("notespdy-pill-btn");

    let font_mono_btn = gtk4::ToggleButton::with_label("Mono");
    font_mono_btn.set_group(Some(&font_system_btn));
    font_mono_btn.add_css_class("notespdy-pill-btn");

    let current_font = config.font_family.trim();
    if current_font.eq_ignore_ascii_case("monospace") {
        font_mono_btn.set_active(true);
    } else if current_font.eq_ignore_ascii_case("hack")
        || current_font.to_lowercase().contains("hack")
    {
        font_hack_btn.set_active(true);
    } else {
        font_system_btn.set_active(true);
    }

    font_row.append(&font_system_btn);
    font_row.append(&font_hack_btn);
    font_row.append(&font_mono_btn);

    font_card.append(&font_heading);
    font_card.append(&font_desc);
    font_card.append(&font_row);

    // Sección Diseño (Clásico vs Dinámico adaptativo al wallpaper)
    let theme_card = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    theme_card.add_css_class("notespdy-section-card");

    let theme_heading = gtk4::Label::new(Some("Diseño"));
    theme_heading.set_xalign(0.0);
    theme_heading.add_css_class("notespdy-section-title");

    let theme_desc = gtk4::Label::new(Some(
        "Elige entre el estilo oscuro minimalista clásico o la paleta dinámica adaptada a tu wallpaper.",
    ));
    theme_desc.set_xalign(0.0);
    theme_desc.set_wrap(true);
    theme_desc.add_css_class("notespdy-section-desc");

    let theme_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);

    let theme_classic_btn = gtk4::ToggleButton::with_label("Clásico");
    theme_classic_btn.add_css_class("notespdy-pill-btn");

    let theme_dynamic_btn = gtk4::ToggleButton::with_label("Dinámico (Wallpaper)");
    theme_dynamic_btn.set_group(Some(&theme_classic_btn));
    theme_dynamic_btn.add_css_class("notespdy-pill-btn");

    match config.theme_mode {
        ThemeMode::Classic => theme_classic_btn.set_active(true),
        ThemeMode::Dynamic => theme_dynamic_btn.set_active(true),
    }

    theme_row.append(&theme_classic_btn);
    theme_row.append(&theme_dynamic_btn);

    theme_card.append(&theme_heading);
    theme_card.append(&theme_desc);
    theme_card.append(&theme_row);

    // Sección Abrir archivos externos (file_opener)
    let opener_card = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    opener_card.add_css_class("notespdy-section-card");

    let opener_heading = gtk4::Label::new(Some("Abrir archivos externos"));
    opener_heading.set_xalign(0.0);
    opener_heading.add_css_class("notespdy-section-title");

    let opener_desc = gtk4::Label::new(Some(
        "Comando usado al abrir archivos pendientes (auto usa xdg-open; admite argumentos como code --reuse-window).",
    ));
    opener_desc.set_xalign(0.0);
    opener_desc.set_wrap(true);
    opener_desc.add_css_class("notespdy-section-desc");

    let opener_quick_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let opener_auto_btn = gtk4::ToggleButton::with_label("Auto (xdg-open)");
    opener_auto_btn.add_css_class("notespdy-pill-btn");

    let opener_zed_btn = gtk4::ToggleButton::with_label("zeditor");
    opener_zed_btn.set_group(Some(&opener_auto_btn));
    opener_zed_btn.add_css_class("notespdy-pill-btn");

    let opener_custom_sentinel = gtk4::ToggleButton::new();
    opener_custom_sentinel.set_group(Some(&opener_auto_btn));

    opener_quick_row.append(&opener_auto_btn);
    opener_quick_row.append(&opener_zed_btn);

    let opener_input_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let file_opener_entry = gtk4::Entry::new();
    file_opener_entry.set_placeholder_text(Some("auto, zeditor, code --reuse-window..."));
    file_opener_entry.set_text(&config.file_opener);
    file_opener_entry.set_hexpand(true);
    file_opener_entry.add_css_class("notespdy-file-entry");

    let file_opener_apply_btn = gtk4::Button::with_label("Aplicar");
    file_opener_apply_btn.add_css_class("notespdy-header-btn");

    opener_input_row.append(&file_opener_entry);
    opener_input_row.append(&file_opener_apply_btn);

    let current_opener = config.file_opener.trim();
    if current_opener.is_empty() || current_opener.eq_ignore_ascii_case("auto") {
        opener_auto_btn.set_active(true);
    } else if current_opener.eq_ignore_ascii_case("zeditor") {
        opener_zed_btn.set_active(true);
    } else {
        opener_custom_sentinel.set_active(true);
    }

    opener_card.append(&opener_heading);
    opener_card.append(&opener_desc);
    opener_card.append(&opener_quick_row);
    opener_card.append(&opener_input_row);

    settings_body.append(&vault_card);
    settings_body.append(&theme_card);
    settings_body.append(&font_card);
    settings_body.append(&opener_card);

    let settings_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&settings_body)
        .build();

    settings_root.append(&settings_header_handle);
    settings_root.append(&settings_scroll);

    // --- Stack principal animado ---
    let main_stack = gtk4::Stack::new();
    main_stack.set_transition_type(gtk4::StackTransitionType::SlideLeftRight);
    main_stack.set_transition_duration(180);
    main_stack.add_css_class("notespdy-root");
    main_stack.add_named(&onboarding_handle, Some("onboarding"));
    main_stack.add_named(&dashboard_root, Some("dashboard"));
    main_stack.add_named(&editor_root, Some("editor"));
    main_stack.add_named(&settings_root, Some("settings"));

    // --- Overlay 1: Vista Previa Rápida de Código (estilo Spacedrive) ---
    let preview_overlay = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    preview_overlay.set_hexpand(true);
    preview_overlay.set_vexpand(true);
    preview_overlay.add_css_class("notespdy-overlay-backdrop");
    preview_overlay.set_visible(false);

    let preview_card = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    preview_card.set_hexpand(true);
    preview_card.set_vexpand(true);
    preview_card.add_css_class("notespdy-preview-card");

    let preview_header = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    preview_header.add_css_class("notespdy-preview-header");

    let preview_title_box = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
    preview_title_box.set_hexpand(true);

    let preview_title_label = gtk4::Label::new(Some(""));
    preview_title_label.set_xalign(0.0);
    preview_title_label.set_ellipsize(pango::EllipsizeMode::End);
    preview_title_label.add_css_class("notespdy-section-title");

    let preview_path_label = gtk4::Label::new(Some(""));
    preview_path_label.set_xalign(0.0);
    preview_path_label.set_ellipsize(pango::EllipsizeMode::Middle);
    preview_path_label.add_css_class("notespdy-popover-sub");

    preview_title_box.append(&preview_title_label);
    preview_title_box.append(&preview_path_label);

    let preview_open_btn = gtk4::Button::with_label("Abrir");
    preview_open_btn.add_css_class("notespdy-header-btn");

    let preview_copy_btn = gtk4::Button::with_label("Copiar");
    preview_copy_btn.add_css_class("notespdy-header-btn");

    let preview_close_btn = gtk4::Button::from_icon_name("window-close-symbolic");
    preview_close_btn.set_tooltip_text(Some("Cerrar vista previa (Esc)"));
    preview_close_btn.add_css_class("notespdy-icon-btn");

    preview_header.append(&preview_title_box);
    preview_header.append(&preview_open_btn);
    preview_header.append(&preview_copy_btn);
    preview_header.append(&preview_close_btn);

    let preview_banner_label = gtk4::Label::new(Some(""));
    preview_banner_label.set_xalign(0.0);
    preview_banner_label.add_css_class("notespdy-preview-banner");
    preview_banner_label.set_visible(false);

    let preview_buffer = create_dark_source_buffer();
    let preview_view = sourceview5::View::with_buffer(&preview_buffer);
    preview_view.set_editable(false);
    preview_view.set_cursor_visible(false);
    preview_view.set_show_line_numbers(true);
    preview_view.set_highlight_current_line(false);
    preview_view.set_wrap_mode(gtk4::WrapMode::None);
    preview_view.set_top_margin(10);
    preview_view.set_bottom_margin(12);
    preview_view.set_left_margin(10);
    preview_view.set_right_margin(14);
    preview_view.set_hexpand(true);
    preview_view.set_vexpand(true);
    preview_view.add_css_class("notespdy-preview-view");

    let preview_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&preview_view)
        .build();

    preview_card.append(&preview_header);
    preview_card.append(&preview_banner_label);
    preview_card.append(&preview_scroll);
    preview_overlay.append(&preview_card);

    // --- Overlay 2: Confirmación Modal de Borrado ---
    let confirm_delete_overlay = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    confirm_delete_overlay.set_hexpand(true);
    confirm_delete_overlay.set_vexpand(true);
    confirm_delete_overlay.add_css_class("notespdy-overlay-backdrop");
    confirm_delete_overlay.set_visible(false);

    let confirm_card = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    confirm_card.set_halign(gtk4::Align::Center);
    confirm_card.set_valign(gtk4::Align::Center);
    confirm_card.set_vexpand(true);
    confirm_card.set_size_request(360, -1);
    confirm_card.add_css_class("notespdy-confirm-card");

    let confirm_title = gtk4::Label::new(Some("¿Eliminar nota?"));
    confirm_title.set_xalign(0.0);
    confirm_title.add_css_class("notespdy-empty-title");

    let confirm_delete_note_label = gtk4::Label::new(Some(""));
    confirm_delete_note_label.set_xalign(0.0);
    confirm_delete_note_label.set_ellipsize(pango::EllipsizeMode::End);
    confirm_delete_note_label.add_css_class("notespdy-section-title");

    let confirm_desc = gtk4::Label::new(Some(
        "El archivo .md se eliminará permanentemente de tu vault.",
    ));
    confirm_desc.set_xalign(0.0);
    confirm_desc.set_wrap(true);
    confirm_desc.add_css_class("notespdy-section-desc");

    let confirm_actions = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    confirm_actions.set_halign(gtk4::Align::End);
    confirm_actions.set_margin_top(6);

    let confirm_delete_cancel_btn = gtk4::Button::with_label("Cancelar");
    confirm_delete_cancel_btn.add_css_class("notespdy-header-btn");

    let confirm_delete_ok_btn = gtk4::Button::with_label("Eliminar");
    confirm_delete_ok_btn.add_css_class("notespdy-danger-btn");

    confirm_actions.append(&confirm_delete_cancel_btn);
    confirm_actions.append(&confirm_delete_ok_btn);

    confirm_card.append(&confirm_title);
    confirm_card.append(&confirm_delete_note_label);
    confirm_card.append(&confirm_desc);
    confirm_card.append(&confirm_actions);

    confirm_delete_overlay.append(&confirm_card);

    // --- Root Overlay envolviendo el Stack principal ---
    let root_overlay = gtk4::Overlay::new();
    root_overlay.set_child(Some(&main_stack));
    root_overlay.add_overlay(&preview_overlay);
    root_overlay.add_overlay(&confirm_delete_overlay);

    window.set_child(Some(&root_overlay));

    UiWidgets {
        window,
        main_stack,
        preview_overlay,
        preview_title_label,
        preview_path_label,
        preview_banner_label,
        preview_open_btn,
        preview_copy_btn,
        preview_close_btn,
        preview_buffer,
        confirm_delete_overlay,
        confirm_delete_note_label,
        confirm_delete_cancel_btn,
        confirm_delete_ok_btn,
        onboarding_status,
        onboarding_pick_btn,
        search_entry,
        active_app_badge,
        active_app_icon_slot,
        filter_all,
        filter_current_app,
        filter_pending_files,
        filter_pinned,
        filter_recent,
        filter_app_sentinel,
        app_filter_menu_btn,
        app_filter_popover,
        app_filter_list,
        settings_btn,
        new_note_btn,
        close_btn,
        dashboard_content_stack,
        cards_flowbox,
        editor_back_btn,
        title_entry,
        status_label,
        pin_button,
        delete_button,
        editor_apps_box,
        add_app_popover,
        add_app_search,
        add_custom_app_btn,
        add_app_list_box,
        files_toggle_btn,
        files_revealer,
        files_list_box,
        add_file_entry,
        browse_file_btn,
        source_view,
        source_buffer,
        settings_back_btn,
        settings_vault_label,
        change_vault_btn,
        font_system_btn,
        font_hack_btn,
        font_mono_btn,
        theme_classic_btn,
        theme_dynamic_btn,
        opener_auto_btn,
        opener_zed_btn,
        opener_custom_sentinel,
        file_opener_entry,
        file_opener_apply_btn,
        theme_css_provider,
        font_css_provider,
    }
}

fn create_dark_source_buffer() -> sourceview5::Buffer {
    let buffer = sourceview5::Buffer::new(None);
    let scheme_manager = sourceview5::StyleSchemeManager::default();
    for scheme_id in STYLE_SCHEMES {
        if let Some(scheme) = scheme_manager.scheme(scheme_id) {
            buffer.set_style_scheme(Some(&scheme));
            break;
        }
    }
    buffer
}

pub(crate) fn create_markdown_buffer() -> sourceview5::Buffer {
    let buffer = create_dark_source_buffer();
    let lang_manager = sourceview5::LanguageManager::default();
    if let Some(markdown_lang) = lang_manager.language("markdown") {
        buffer.set_language(Some(&markdown_lang));
        buffer.set_highlight_syntax(true);
    } else {
        tracing::warn!("GtkSourceView markdown language definition not found");
    }
    buffer
}

fn wire_events(widgets: &UiWidgets, quick: &QuickWidgets, state: &Rc<RefCell<UiState>>) {
    // Atajos de teclado globales (Capture phase)
    let key_controller = gtk4::EventControllerKey::new();
    key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let w = widgets.clone();
        let q = quick.clone();
        let state = Rc::clone(state);
        key_controller.connect_key_pressed(move |_, key, _, modifiers| {
            if key == gdk::Key::Escape {
                // 1. Confirmación modal de borrado
                if w.confirm_delete_overlay.is_visible() {
                    close_delete_confirmation(&w, &state);
                    return glib::Propagation::Stop;
                }
                // 2. Vista previa rápida de código
                if w.preview_overlay.is_visible() {
                    close_file_preview(&w, &state);
                    return glib::Propagation::Stop;
                }
                // 3. Popovers activos
                if w.add_app_popover.is_visible() {
                    w.add_app_popover.popdown();
                    return glib::Propagation::Stop;
                }
                if w.app_filter_popover.is_visible() {
                    w.app_filter_popover.popdown();
                    return glib::Propagation::Stop;
                }

                // 4. Navegación entre vistas y cierre de ventana
                let current_view = w.main_stack.visible_child_name();
                match current_view.as_deref() {
                    Some("editor") => {
                        return_to_dashboard(&w, &state);
                    }
                    Some("settings") => {
                        w.main_stack.set_visible_child_name("dashboard");
                    }
                    Some("dashboard") => {
                        if !w.search_entry.text().is_empty() {
                            w.search_entry.set_text("");
                        } else if w.window.is_visible() {
                            flush_pending_autosave(&state);
                            w.window.set_visible(false);
                        }
                    }
                    _ => {
                        if w.window.is_visible() {
                            flush_pending_autosave(&state);
                            w.window.set_visible(false);
                        }
                    }
                }
                return glib::Propagation::Stop;
            }

            if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
                match key {
                    gdk::Key::w | gdk::Key::W => {
                        close_delete_confirmation(&w, &state);
                        close_file_preview(&w, &state);
                        if w.window.is_visible() {
                            flush_pending_autosave(&state);
                            w.window.set_visible(false);
                        }
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::n | gdk::Key::N => {
                        close_delete_confirmation(&w, &state);
                        close_file_preview(&w, &state);
                        trigger_create_note(&w, &q, &state);
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::f | gdk::Key::F => {
                        close_delete_confirmation(&w, &state);
                        close_file_preview(&w, &state);
                        if w.main_stack.visible_child_name().as_deref() == Some("editor") {
                            flush_pending_autosave(&state);
                        }
                        if state.borrow().active_vault.is_some() {
                            w.main_stack.set_visible_child_name("dashboard");
                            w.search_entry.grab_focus();
                        }
                        return glib::Propagation::Stop;
                    }
                    _ => {}
                }
            }

            glib::Propagation::Proceed
        });
    }
    widgets.window.add_controller(key_controller);

    // Ocultar al cerrar con el gestor de ventanas (p. ej. SUPER+Q en Hyprland)
    {
        let state = Rc::clone(state);
        widgets.window.connect_close_request(move |win| {
            flush_pending_autosave(&state);
            if win.is_visible() {
                win.set_visible(false);
            }
            glib::Propagation::Stop
        });
    }

    // Botones del overlay de Vista Previa de Código
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.preview_close_btn.connect_clicked(move |_| {
            close_file_preview(&w, &state);
        });
    }
    {
        let state = Rc::clone(state);
        widgets.preview_open_btn.connect_clicked(move |_| {
            let (path_opt, file_opener) = {
                let st = state.borrow();
                (st.preview_current_path.clone(), st.config.file_opener.clone())
            };
            if let Some(path) = path_opt {
                enqueue_io(&state, IoJob::OpenPendingFile { path, file_opener });
            }
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.preview_copy_btn.connect_clicked(move |_| {
            let content = state.borrow().preview_current_content.clone();
            w.window.clipboard().set_text(&content);
            set_status(&w, "Contenido copiado", StatusKind::Normal);
        });
    }

    // Botones del overlay modal de Confirmación de Borrado
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.confirm_delete_cancel_btn.connect_clicked(move |_| {
            close_delete_confirmation(&w, &state);
        });
    }
    {
        let w = widgets.clone();
        let q = quick.clone();
        let state = Rc::clone(state);
        widgets.confirm_delete_ok_btn.connect_clicked(move |_| {
            execute_confirmed_delete(&w, &q, &state);
        });
    }

    // Búsqueda en tiempo real en Dashboard
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.search_entry.connect_search_changed(move |entry| {
            state.borrow_mut().query = entry.text().to_string();
            refresh_dashboard_cards(&w, &state);
        });
    }

    // Pastillas de filtro en Dashboard
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.filter_all.connect_toggled(move |btn| {
            if btn.is_active() {
                reset_app_filter_menu_label(&w);
                state.borrow_mut().filter = NoteFilter::All;
                refresh_dashboard_cards(&w, &state);
            }
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.filter_current_app.connect_toggled(move |btn| {
            if btn.is_active() {
                reset_app_filter_menu_label(&w);
                state.borrow_mut().filter = NoteFilter::CurrentApp;
                refresh_dashboard_cards(&w, &state);
            }
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.filter_pending_files.connect_toggled(move |btn| {
            if btn.is_active() {
                reset_app_filter_menu_label(&w);
                state.borrow_mut().filter = NoteFilter::PendingFiles;
                refresh_dashboard_cards(&w, &state);
            }
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.filter_pinned.connect_toggled(move |btn| {
            if btn.is_active() {
                reset_app_filter_menu_label(&w);
                state.borrow_mut().filter = NoteFilter::Pinned;
                refresh_dashboard_cards(&w, &state);
            }
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.filter_recent.connect_toggled(move |btn| {
            if btn.is_active() {
                reset_app_filter_menu_label(&w);
                state.borrow_mut().filter = NoteFilter::Recent;
                refresh_dashboard_cards(&w, &state);
            }
        });
    }

    // Repoblar popover de filtro por app al abrirlo
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.app_filter_popover.connect_show(move |_| {
            populate_app_filter_popover(&w, &state);
        });
    }

    // Navegación a Ajustes y retorno
    {
        let w = widgets.clone();
        widgets.settings_btn.connect_clicked(move |_| {
            w.main_stack.set_visible_child_name("settings");
        });
    }
    {
        let w = widgets.clone();
        widgets.settings_back_btn.connect_clicked(move |_| {
            w.main_stack.set_visible_child_name("dashboard");
        });
    }

    // Botón '+' crear nota nueva
    {
        let w = widgets.clone();
        let q = quick.clone();
        let state = Rc::clone(state);
        widgets.new_note_btn.connect_clicked(move |_| {
            trigger_create_note(&w, &q, &state);
        });
    }

    // Botón '×' ocultar ventana
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.close_btn.connect_clicked(move |_| {
            flush_pending_autosave(&state);
            if w.window.is_visible() {
                w.window.set_visible(false);
            }
        });
    }

    // Botón '←' en Editor
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.editor_back_btn.connect_clicked(move |_| {
            return_to_dashboard(&w, &state);
        });
    }

    // Edición del cuerpo Markdown -> autoguardado debounced
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.source_buffer.connect_changed(move |buffer| {
            if state.borrow().suppress_updates {
                return;
            }
            let (start, end) = buffer.bounds();
            let text = buffer.text(&start, &end, false).to_string();
            let updated = {
                let mut st = state.borrow_mut();
                if let Some(note) = st.active_note.as_mut() {
                    note.body = text;
                    true
                } else {
                    false
                }
            };
            if updated {
                schedule_autosave(&w, &state);
            }
        });
    }

    // Edición del título -> debounce + flush al Enter y al perder foco
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.title_entry.connect_changed(move |entry| {
            if state.borrow().suppress_updates {
                return;
            }
            let text = entry.text().to_string();
            let updated = {
                let mut st = state.borrow_mut();
                if let Some(note) = st.active_note.as_mut() {
                    let trimmed = text.trim();
                    note.meta.title = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                    note.has_frontmatter = true;
                    true
                } else {
                    false
                }
            };
            if updated {
                schedule_autosave(&w, &state);
            }
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.title_entry.connect_activate(move |_| {
            flush_pending_autosave(&state);
            w.source_view.grab_focus();
        });
    }
    {
        let focus_ctrl = gtk4::EventControllerFocus::new();
        let state = Rc::clone(state);
        focus_ctrl.connect_leave(move |_| {
            flush_pending_autosave(&state);
        });
        widgets.title_entry.add_controller(focus_ctrl);
    }

    // Botón de ícono Pin en cabecera del Editor
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.pin_button.connect_toggled(move |btn| {
            if state.borrow().suppress_updates {
                return;
            }
            let pinned = btn.is_active();
            btn.set_tooltip_text(Some(if pinned {
                "Desfijar nota"
            } else {
                "Fijar nota"
            }));
            let updated = {
                let mut st = state.borrow_mut();
                if let Some(note) = st.active_note.as_mut() {
                    note.meta.notespdy_pinned = pinned;
                    note.has_frontmatter = true;
                    true
                } else {
                    false
                }
            };
            if updated {
                schedule_autosave(&w, &state);
            }
        });
    }

    // Botón de ícono Papelera en cabecera del Editor -> abre overlay modal de confirmación
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.delete_button.connect_clicked(move |_| {
            let target = {
                let st = state.borrow();
                st.active_note
                    .as_ref()
                    .map(|n| (n.path.clone(), n.display_title()))
            };
            if let Some((path, title)) = target {
                request_delete_confirmation(&w, &state, path, &title);
            }
        });
    }

    // Popover "+ App" en el Editor
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.add_app_popover.connect_show(move |_| {
            w.add_app_search.set_text("");
            populate_add_app_popover(&w, &state, "");
            w.add_app_search.grab_focus();
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.add_app_search.connect_search_changed(move |entry| {
            let query = entry.text().to_string();
            populate_add_app_popover(&w, &state, &query);
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.add_app_search.connect_activate(move |entry| {
            let text = entry.text().to_string();
            if !text.trim().is_empty() {
                link_app_to_active_note(&w, &state, &text);
                w.add_app_popover.popdown();
            }
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.add_custom_app_btn.connect_clicked(move |_| {
            let text = w.add_app_search.text().to_string();
            if !text.trim().is_empty() {
                link_app_to_active_note(&w, &state, &text);
                w.add_app_popover.popdown();
            }
        });
    }

    // Toggle del cajón de Archivos Pendientes
    {
        let revealer = widgets.files_revealer.clone();
        widgets.files_toggle_btn.connect_toggled(move |btn| {
            revealer.set_reveal_child(btn.is_active());
        });
    }

    // Añadir archivo pendiente pegando ruta + Enter
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.add_file_entry.connect_activate(move |entry| {
            let raw = entry.text().to_string();
            if add_pending_file_to_active_note(&w, &state, &raw) {
                entry.set_text("");
            }
        });
    }

    // Explorar archivo con gtk4::FileDialog::open
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.browse_file_btn.connect_clicked(move |_| {
            open_pending_file_chooser(&w, &state);
        });
    }

    // Onboarding y cambio de vault en Ajustes
    {
        let w = widgets.clone();
        let q = quick.clone();
        let state = Rc::clone(state);
        widgets.onboarding_pick_btn.connect_clicked(move |_| {
            open_vault_chooser(&w, &q, &state);
        });
    }
    {
        let w = widgets.clone();
        let q = quick.clone();
        let state = Rc::clone(state);
        widgets.change_vault_btn.connect_clicked(move |_| {
            open_vault_chooser(&w, &q, &state);
        });
    }

    // Selectores de tipografía
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.font_system_btn.connect_toggled(move |btn| {
            if btn.is_active() {
                update_editor_font_preference(&w, &state, "system");
            }
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.font_hack_btn.connect_toggled(move |btn| {
            if btn.is_active() {
                update_editor_font_preference(&w, &state, "Hack");
            }
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.font_mono_btn.connect_toggled(move |btn| {
            if btn.is_active() {
                update_editor_font_preference(&w, &state, "monospace");
            }
        });
    }

    // Selectores de diseño (Clásico / Dinámico)
    {
        let state = Rc::clone(state);
        widgets.theme_classic_btn.connect_toggled(move |btn| {
            if btn.is_active() && !state.borrow().suppress_updates {
                update_theme_mode_preference(&state, ThemeMode::Classic);
            }
        });
    }
    {
        let state = Rc::clone(state);
        widgets.theme_dynamic_btn.connect_toggled(move |btn| {
            if btn.is_active() && !state.borrow().suppress_updates {
                update_theme_mode_preference(&state, ThemeMode::Dynamic);
            }
        });
    }

    // Configuración de file_opener en Ajustes
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.opener_auto_btn.connect_toggled(move |btn| {
            if btn.is_active() && !state.borrow().suppress_updates {
                update_file_opener_preference(&w, &state, "auto");
            }
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.opener_zed_btn.connect_toggled(move |btn| {
            if btn.is_active() && !state.borrow().suppress_updates {
                update_file_opener_preference(&w, &state, "zeditor");
            }
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.file_opener_entry.connect_activate(move |entry| {
            let val = entry.text().to_string();
            update_file_opener_preference(&w, &state, &val);
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.file_opener_apply_btn.connect_clicked(move |_| {
            let val = w.file_opener_entry.text().to_string();
            update_file_opener_preference(&w, &state, &val);
        });
    }
    {
        let focus_ctrl = gtk4::EventControllerFocus::new();
        let w = widgets.clone();
        let state = Rc::clone(state);
        focus_ctrl.connect_leave(move |_| {
            let val = w.file_opener_entry.text().to_string();
            update_file_opener_preference(&w, &state, &val);
        });
        widgets.file_opener_entry.add_controller(focus_ctrl);
    }
}

fn update_theme_mode_preference(state: &Rc<RefCell<UiState>>, mode: ThemeMode) {
    let (config_to_save, scheme_path, changed) = {
        let mut st = state.borrow_mut();
        let changed = st.config.theme_mode != mode;
        if changed {
            st.config.theme_mode = mode;
        }
        (
            st.config.clone(),
            st.config.resolved_caelestia_scheme_path(),
            changed,
        )
    };

    enqueue_io(state, IoJob::ApplyTheme { mode, scheme_path });

    if changed {
        enqueue_io(
            state,
            IoJob::SaveConfig {
                config: config_to_save,
            },
        );
    }
}

fn update_file_opener_preference(
    widgets: &UiWidgets,
    state: &Rc<RefCell<UiState>>,
    raw_opener: &str,
) {
    let normalized = {
        let t = raw_opener.trim();
        if t.is_empty() {
            "auto".to_string()
        } else {
            t.to_string()
        }
    };

    let (config_to_save, changed) = {
        let mut st = state.borrow_mut();
        let changed = st.config.file_opener != normalized;
        if changed {
            st.config.file_opener = normalized.clone();
        }
        (st.config.clone(), changed)
    };

    state.borrow_mut().suppress_updates = true;
    if widgets.file_opener_entry.text().as_str() != normalized {
        widgets.file_opener_entry.set_text(&normalized);
    }
    if normalized.eq_ignore_ascii_case("auto") {
        widgets.opener_auto_btn.set_active(true);
    } else if normalized.eq_ignore_ascii_case("zeditor") {
        widgets.opener_zed_btn.set_active(true);
    } else {
        widgets.opener_custom_sentinel.set_active(true);
    }
    state.borrow_mut().suppress_updates = false;

    if changed {
        enqueue_io(
            state,
            IoJob::SaveConfig {
                config: config_to_save,
            },
        );
        if state.borrow().active_note.is_some() {
            refresh_editor_files_drawer(widgets, state);
        }
    }
}

fn request_delete_confirmation(
    widgets: &UiWidgets,
    state: &Rc<RefCell<UiState>>,
    path: PathBuf,
    title: &str,
) {
    state.borrow_mut().pending_delete_target = Some(path);
    widgets.confirm_delete_note_label.set_text(title);
    widgets.confirm_delete_overlay.set_visible(true);
}

fn close_delete_confirmation(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    state.borrow_mut().pending_delete_target = None;
    widgets.confirm_delete_overlay.set_visible(false);
}

fn execute_confirmed_delete(
    widgets: &UiWidgets,
    quick: &QuickWidgets,
    state: &Rc<RefCell<UiState>>,
) {
    let target_path = state.borrow_mut().pending_delete_target.take();
    widgets.confirm_delete_overlay.set_visible(false);

    let Some(path) = target_path else {
        return;
    };

    let (was_active, was_quick) = {
        let mut st = state.borrow_mut();
        let is_active = st
            .active_note
            .as_ref()
            .map(|n| n.path == path)
            .unwrap_or(false);
        if is_active {
            if let Some(timer) = st.autosave_timer.take() {
                timer.remove();
            }
            st.active_note = None;
        }
        let is_quick = st
            .quick_note
            .as_ref()
            .map(|n| n.path == path)
            .unwrap_or(false);
        if is_quick {
            if let Some(timer) = st.quick_autosave_timer.take() {
                timer.remove();
            }
            st.quick_note = None;
        }
        if let Some(index) = st.index.as_mut() {
            index.remove_path(&path);
        }
        (is_active, is_quick)
    };

    enqueue_io(state, IoJob::DeleteNote { path });
    refresh_dashboard_cards(widgets, state);

    if was_active {
        widgets.main_stack.set_visible_child_name("dashboard");
    }
    if was_quick {
        quick::ensure_quick_has_note(quick, state, false);
    }
}

fn close_file_preview(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    {
        let mut st = state.borrow_mut();
        st.preview_current_path = None;
        st.preview_current_content.clear();
    }
    widgets.preview_buffer.set_text("");
    widgets.preview_overlay.set_visible(false);
}

fn open_file_preview_overlay(
    widgets: &UiWidgets,
    state: &Rc<RefCell<UiState>>,
    raw_path: String,
    preview: FilePreview,
) {
    let opener_tooltip = format_opener_tooltip(&state.borrow().config.file_opener);
    widgets.preview_open_btn.set_tooltip_text(Some(&opener_tooltip));
    widgets.preview_title_label.set_text(&preview.file_name);
    widgets.preview_path_label.set_text(&preview.display_path);

    if preview.is_binary {
        widgets
            .preview_banner_label
            .set_text("Archivo binario — vista previa de texto no disponible");
        widgets.preview_banner_label.set_visible(true);
        widgets.preview_buffer.set_language(None);
        widgets.preview_buffer.set_highlight_syntax(false);
        widgets.preview_buffer.set_text("");
    } else {
        if preview.truncated {
            widgets
                .preview_banner_label
                .set_text("Vista previa truncada a 256 KiB");
            widgets.preview_banner_label.set_visible(true);
        } else {
            widgets.preview_banner_label.set_visible(false);
        }

        let lang_manager = sourceview5::LanguageManager::default();
        if let Some(lang) = lang_manager.guess_language(Some(&preview.expanded_path), None) {
            widgets.preview_buffer.set_language(Some(&lang));
            widgets.preview_buffer.set_highlight_syntax(true);
        } else {
            widgets.preview_buffer.set_language(None);
            widgets.preview_buffer.set_highlight_syntax(false);
        }
        widgets.preview_buffer.set_text(&preview.content);
    }

    {
        let mut st = state.borrow_mut();
        st.preview_current_path = Some(raw_path);
        st.preview_current_content = preview.content;
    }

    widgets.preview_overlay.set_visible(true);
}

fn reset_app_filter_menu_label(widgets: &UiWidgets) {
    widgets.app_filter_menu_btn.set_label("App");
    widgets
        .app_filter_menu_btn
        .remove_css_class("notespdy-menu-pill-active");
}

fn populate_app_filter_popover(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    while let Some(child) = widgets.app_filter_list.first_child() {
        widgets.app_filter_list.remove(&child);
    }

    let (linked_apps, hypr, installed) = {
        let st = state.borrow();
        let apps = st
            .index
            .as_ref()
            .map(NoteIndex::all_linked_apps)
            .unwrap_or_default();
        (apps, st.hypr_context.clone(), st.installed_apps.clone())
    };

    let all_btn = gtk4::Button::with_label("Todas las apps");
    all_btn.add_css_class("notespdy-popover-item");
    if let Some(child) = all_btn.child().and_then(|c| c.downcast::<gtk4::Label>().ok()) {
        child.set_xalign(0.0);
    }
    {
        let w = widgets.clone();
        all_btn.connect_clicked(move |_| {
            w.app_filter_popover.popdown();
            w.filter_all.set_active(true);
        });
    }
    widgets.app_filter_list.append(&all_btn);

    if linked_apps.is_empty() {
        let empty = gtk4::Label::new(Some("Sin apps vinculadas"));
        empty.set_xalign(0.0);
        empty.set_margin_start(8);
        empty.set_margin_top(4);
        empty.set_margin_bottom(4);
        empty.add_css_class("notespdy-popover-sub");
        widgets.app_filter_list.append(&empty);
        return;
    }

    for app_class in linked_apps {
        let meta = resolve_app_meta_from(&app_class, &installed);
        let row_btn = gtk4::Button::new();
        row_btn.add_css_class("notespdy-popover-item");

        let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let icon = build_app_icon(meta.icon_name.as_deref(), 14);
        hbox.append(&icon);

        let name_lbl = gtk4::Label::new(Some(&meta.display_name));
        name_lbl.set_xalign(0.0);
        name_lbl.set_hexpand(true);
        name_lbl.set_ellipsize(pango::EllipsizeMode::End);
        hbox.append(&name_lbl);

        if let Some(state_text) = format_app_state_suffix(&hypr.state_for(&app_class)) {
            let st_lbl = gtk4::Label::new(Some(&state_text));
            st_lbl.add_css_class("notespdy-popover-sub");
            hbox.append(&st_lbl);
        }

        row_btn.set_child(Some(&hbox));

        let w = widgets.clone();
        let st = Rc::clone(state);
        let selected_class = app_class.clone();
        let display_name = meta.display_name;
        row_btn.connect_clicked(move |_| {
            w.app_filter_popover.popdown();
            w.filter_app_sentinel.set_active(true);
            w.app_filter_menu_btn
                .set_label(&format!("App: {display_name}"));
            w.app_filter_menu_btn
                .add_css_class("notespdy-menu-pill-active");
            st.borrow_mut().filter = NoteFilter::App(selected_class.clone());
            refresh_dashboard_cards(&w, &st);
        });

        widgets.app_filter_list.append(&row_btn);
    }
}

fn populate_add_app_popover(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>, query: &str) {
    while let Some(child) = widgets.add_app_list_box.first_child() {
        widgets.add_app_list_box.remove(&child);
    }

    let trimmed = query.trim();
    if trimmed.is_empty() {
        widgets.add_custom_app_btn.set_visible(false);
    } else {
        widgets
            .add_custom_app_btn
            .set_label(&format!("Añadir '{trimmed}'"));
        widgets.add_custom_app_btn.set_visible(true);
    }

    let (choices, hypr, already_linked, installed) = {
        let st = state.borrow();
        let choices = combine_app_choices(&st.hypr_context, &st.installed_apps);
        let linked: Vec<String> = st
            .active_note
            .as_ref()
            .map(|n| n.meta.notespdy_apps.clone())
            .unwrap_or_default();
        (
            choices,
            st.hypr_context.clone(),
            linked,
            st.installed_apps.clone(),
        )
    };

    let q_lower = trimmed.to_lowercase();
    let mut shown = 0usize;

    for app in choices {
        if already_linked
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&app.wm_class))
        {
            continue;
        }
        let meta = resolve_app_meta_from(&app.wm_class, &installed);
        let display_name = if !app.name.trim().is_empty() && !app.name.contains('.') {
            app.name.clone()
        } else {
            meta.display_name.clone()
        };
        let icon_name = app.icon_name.as_deref().or(meta.icon_name.as_deref());

        if !q_lower.is_empty()
            && !display_name.to_lowercase().contains(&q_lower)
            && !app.wm_class.to_lowercase().contains(&q_lower)
        {
            continue;
        }

        let btn = gtk4::Button::new();
        btn.add_css_class("notespdy-popover-item");

        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let icon = build_app_icon(icon_name, 16);
        icon.set_valign(gtk4::Align::Center);
        row.append(&icon);

        let name_lbl = gtk4::Label::new(Some(&display_name));
        name_lbl.set_xalign(0.0);
        name_lbl.set_hexpand(true);
        name_lbl.set_ellipsize(pango::EllipsizeMode::End);
        row.append(&name_lbl);

        let app_state = hypr.state_for(&app.wm_class);
        if let Some(state_badge) = match app_state {
            AppState::Active | AppState::Open { .. } => Some("Abierta"),
            AppState::Inactive => None,
        } {
            let badge_lbl = gtk4::Label::new(Some(state_badge));
            badge_lbl.set_valign(gtk4::Align::Center);
            badge_lbl.add_css_class("notespdy-popover-sub");
            row.append(&badge_lbl);
        }

        btn.set_child(Some(&row));

        let w = widgets.clone();
        let st = Rc::clone(state);
        let wm_class = app.wm_class.clone();
        btn.connect_clicked(move |_| {
            link_app_to_active_note(&w, &st, &wm_class);
            w.add_app_popover.popdown();
        });

        widgets.add_app_list_box.append(&btn);
        shown += 1;
        if shown >= 30 {
            break;
        }
    }

    if shown == 0 && trimmed.is_empty() {
        let empty = gtk4::Label::new(Some("Escribe una aplicación para vincular."));
        empty.set_xalign(0.0);
        empty.set_margin_start(6);
        empty.set_margin_top(4);
        empty.add_css_class("notespdy-popover-sub");
        widgets.add_app_list_box.append(&empty);
    }
}

fn link_app_to_active_note(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>, raw_class: &str) {
    let trimmed = raw_class.trim();
    if trimmed.is_empty() {
        return;
    }

    let changed = {
        let mut st = state.borrow_mut();
        if let Some(note) = st.active_note.as_mut() {
            let exists = note
                .meta
                .notespdy_apps
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(trimmed));
            if exists {
                false
            } else {
                note.meta.notespdy_apps.push(trimmed.to_string());
                note.has_frontmatter = true;
                true
            }
        } else {
            false
        }
    };

    if changed {
        refresh_editor_app_chips(widgets, state);
        schedule_autosave(widgets, state);
    }
}

fn unlink_app_from_active_note(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>, app_class: &str) {
    let changed = {
        let mut st = state.borrow_mut();
        if let Some(note) = st.active_note.as_mut() {
            let before = note.meta.notespdy_apps.len();
            note.meta
                .notespdy_apps
                .retain(|existing| !existing.eq_ignore_ascii_case(app_class));
            if note.meta.notespdy_apps.len() != before {
                note.has_frontmatter = true;
                true
            } else {
                false
            }
        } else {
            false
        }
    };

    if changed {
        refresh_editor_app_chips(widgets, state);
        schedule_autosave(widgets, state);
    }
}

fn refresh_editor_app_chips(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    while let Some(child) = widgets.editor_apps_box.first_child() {
        widgets.editor_apps_box.remove(&child);
    }

    let (apps, hypr, installed) = {
        let st = state.borrow();
        let apps = st
            .active_note
            .as_ref()
            .map(|n| n.meta.notespdy_apps.clone())
            .unwrap_or_default();
        (apps, st.hypr_context.clone(), st.installed_apps.clone())
    };

    for app in apps {
        let app_state = hypr.state_for(&app);
        let meta = resolve_app_meta_from(&app, &installed);
        let chip = build_editor_app_chip(&meta, &app_state);

        let remove_btn = gtk4::Button::with_label("×");
        remove_btn.set_tooltip_text(Some("Desvincular aplicación"));
        remove_btn.add_css_class("notespdy-chip-remove");

        let w = widgets.clone();
        let st = Rc::clone(state);
        let app_for_remove = app.clone();
        remove_btn.connect_clicked(move |_| {
            unlink_app_from_active_note(&w, &st, &app_for_remove);
        });

        chip.append(&remove_btn);
        widgets.editor_apps_box.append(&chip);
    }
}

/// Chip de app en la franja de metadatos del Editor: ícono real (14px) + `meta.display_name`.
fn build_editor_app_chip(meta: &AppMeta, app_state: &AppState) -> gtk4::Box {
    let chip = gtk4::Box::new(gtk4::Orientation::Horizontal, 5);
    chip.set_valign(gtk4::Align::Center);
    chip.add_css_class("notespdy-app-chip");

    let text = match app_state {
        AppState::Active => {
            chip.add_css_class("notespdy-app-chip-active");
            let dot = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            dot.set_valign(gtk4::Align::Center);
            dot.add_css_class("notespdy-dot-active");
            chip.append(&dot);
            meta.display_name.clone()
        }
        AppState::Open { workspaces } => {
            chip.add_css_class("notespdy-app-chip-open");
            if let Some(first_ws) = workspaces.first() {
                format!("{} · WS {first_ws}", meta.display_name)
            } else {
                meta.display_name.clone()
            }
        }
        AppState::Inactive => {
            chip.add_css_class("notespdy-app-chip-inactive");
            meta.display_name.clone()
        }
    };

    let icon = build_app_icon(meta.icon_name.as_deref(), 14);
    chip.append(&icon);

    let lbl = gtk4::Label::new(Some(&text));
    lbl.set_ellipsize(pango::EllipsizeMode::End);
    lbl.set_max_width_chars(20);
    chip.append(&lbl);

    chip
}

/// Chip compacto de app en tarjetas del Dashboard: ícono real (14px) + indicador de estado + tooltip legible.
fn build_card_app_chip(meta: &AppMeta, app_state: &AppState) -> gtk4::Box {
    let chip = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    chip.set_valign(gtk4::Align::Center);
    chip.add_css_class("notespdy-app-chip");
    chip.set_tooltip_text(Some(&meta.display_name));

    match app_state {
        AppState::Active => {
            chip.add_css_class("notespdy-app-chip-active");
            let dot = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            dot.set_valign(gtk4::Align::Center);
            dot.add_css_class("notespdy-dot-active");
            chip.append(&dot);
            chip.append(&build_app_icon(meta.icon_name.as_deref(), 14));
        }
        AppState::Open { workspaces } => {
            chip.add_css_class("notespdy-app-chip-open");
            chip.append(&build_app_icon(meta.icon_name.as_deref(), 14));
            if let Some(first_ws) = workspaces.first() {
                let ws_lbl = gtk4::Label::new(Some(&format!("WS {first_ws}")));
                chip.append(&ws_lbl);
            }
        }
        AppState::Inactive => {
            chip.add_css_class("notespdy-app-chip-inactive");
            chip.append(&build_app_icon(meta.icon_name.as_deref(), 14));
        }
    }

    chip
}

fn format_app_state_suffix(app_state: &AppState) -> Option<String> {
    match app_state {
        AppState::Active => Some("Activa".to_string()),
        AppState::Open { workspaces } => {
            if let Some(ws) = workspaces.first() {
                Some(format!("WS {ws}"))
            } else {
                Some("Abierta".to_string())
            }
        }
        AppState::Inactive => None,
    }
}

fn add_pending_file_to_active_note(
    widgets: &UiWidgets,
    state: &Rc<RefCell<UiState>>,
    raw_path: &str,
) -> bool {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let normalized = abbreviate_home(trimmed);

    let changed = {
        let mut st = state.borrow_mut();
        if let Some(note) = st.active_note.as_mut() {
            let duplicate = note
                .meta
                .notespdy_files
                .iter()
                .any(|f| abbreviate_home(&f.path) == normalized);
            if duplicate {
                false
            } else {
                note.meta.notespdy_files.push(PendingFile {
                    path: normalized,
                    done: false,
                });
                note.has_frontmatter = true;
                true
            }
        } else {
            false
        }
    };

    if changed {
        refresh_editor_files_drawer(widgets, state);
        schedule_autosave(widgets, state);
    }
    changed
}

fn open_pending_file_chooser(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    let dialog = gtk4::FileDialog::builder()
        .title("Vincular archivo pendiente")
        .modal(true)
        .build();

    let w = widgets.clone();
    let st = Rc::clone(state);
    dialog.open(
        Some(&widgets.window),
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(file) => {
                if let Some(path) = file.path()
                    && let Some(path_str) = path.to_str()
                {
                    add_pending_file_to_active_note(&w, &st, path_str);
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "Pending file selection cancelled or failed");
            }
        },
    );
}

fn refresh_editor_files_drawer(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    while let Some(child) = widgets.files_list_box.first_child() {
        widgets.files_list_box.remove(&child);
    }

    let (files, file_opener) = {
        let st = state.borrow();
        let files = st
            .active_note
            .as_ref()
            .map(|n| n.meta.notespdy_files.clone())
            .unwrap_or_default();
        (files, st.config.file_opener.clone())
    };

    let pending_count = files.iter().filter(|f| !f.done).count();
    let total_count = files.len();
    let toggle_label = if pending_count > 0 {
        format!("Archivos ({pending_count})")
    } else if total_count > 0 {
        format!("Archivos ({total_count})")
    } else {
        "Archivos".to_string()
    };
    widgets.files_toggle_btn.set_label(&toggle_label);

    if files.is_empty() {
        let empty = gtk4::Label::new(Some("Sin archivos vinculados a esta nota."));
        empty.set_xalign(0.0);
        empty.add_css_class("notespdy-popover-sub");
        widgets.files_list_box.append(&empty);
        return;
    }

    let external_icon = open_external_icon_name();
    let opener_tooltip = format_opener_tooltip(&file_opener);

    for (idx, file) in files.iter().enumerate() {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        row.add_css_class("notespdy-file-row");

        let check = gtk4::CheckButton::new();
        check.set_active(file.done);

        let display_path = abbreviate_home(&file.path);
        let path_label = gtk4::Label::new(Some(&display_path));
        path_label.set_xalign(0.0);
        path_label.set_hexpand(true);
        path_label.set_ellipsize(pango::EllipsizeMode::Middle);
        path_label.add_css_class("notespdy-file-path");
        if file.done {
            path_label.add_css_class("notespdy-file-done");
        }

        // Botón plano sobre la ruta que abre directamente la vista previa de código.
        let path_link_btn = gtk4::Button::new();
        path_link_btn.set_hexpand(true);
        path_link_btn.set_child(Some(&path_label));
        path_link_btn.set_tooltip_text(Some(&format!(
            "{} — clic para vista previa",
            file.path
        )));
        path_link_btn.add_css_class("notespdy-file-link-btn");

        let preview_btn = gtk4::Button::from_icon_name("view-reveal-symbolic");
        preview_btn.set_tooltip_text(Some("Vista previa de código"));
        preview_btn.add_css_class("notespdy-mini-btn");

        let open_btn = gtk4::Button::from_icon_name(external_icon);
        open_btn.set_tooltip_text(Some(&opener_tooltip));
        open_btn.add_css_class("notespdy-mini-btn");

        let copy_btn = gtk4::Button::from_icon_name("edit-copy-symbolic");
        copy_btn.set_tooltip_text(Some("Copiar ruta"));
        copy_btn.add_css_class("notespdy-mini-btn");

        let remove_btn = gtk4::Button::from_icon_name("window-close-symbolic");
        remove_btn.set_tooltip_text(Some("Quitar enlace"));
        remove_btn.add_css_class("notespdy-mini-btn");

        {
            let w = widgets.clone();
            let st = Rc::clone(state);
            check.connect_toggled(move |cb| {
                let done = cb.is_active();
                let updated = {
                    let mut guard = st.borrow_mut();
                    if let Some(note) = guard.active_note.as_mut()
                        && let Some(entry) = note.meta.notespdy_files.get_mut(idx)
                    {
                        entry.done = done;
                        note.has_frontmatter = true;
                        true
                    } else {
                        false
                    }
                };
                if updated {
                    refresh_editor_files_drawer(&w, &st);
                    schedule_autosave(&w, &st);
                }
            });
        }

        {
            let st = Rc::clone(state);
            let path_to_preview = file.path.clone();
            path_link_btn.connect_clicked(move |_| {
                enqueue_io(
                    &st,
                    IoJob::ReadFilePreview {
                        path: path_to_preview.clone(),
                    },
                );
            });
        }

        {
            let st = Rc::clone(state);
            let path_to_preview = file.path.clone();
            preview_btn.connect_clicked(move |_| {
                enqueue_io(
                    &st,
                    IoJob::ReadFilePreview {
                        path: path_to_preview.clone(),
                    },
                );
            });
        }

        {
            let st = Rc::clone(state);
            let path_to_open = file.path.clone();
            let opener = file_opener.clone();
            open_btn.connect_clicked(move |_| {
                enqueue_io(
                    &st,
                    IoJob::OpenPendingFile {
                        path: path_to_open.clone(),
                        file_opener: opener.clone(),
                    },
                );
            });
        }

        {
            let w = widgets.clone();
            let path_to_copy = file.path.clone();
            copy_btn.connect_clicked(move |_| {
                w.window.clipboard().set_text(&path_to_copy);
                set_status(&w, "Ruta copiada", StatusKind::Normal);
            });
        }

        {
            let w = widgets.clone();
            let st = Rc::clone(state);
            remove_btn.connect_clicked(move |_| {
                let removed = {
                    let mut guard = st.borrow_mut();
                    if let Some(note) = guard.active_note.as_mut()
                        && idx < note.meta.notespdy_files.len()
                    {
                        note.meta.notespdy_files.remove(idx);
                        note.has_frontmatter = true;
                        true
                    } else {
                        false
                    }
                };
                if removed {
                    refresh_editor_files_drawer(&w, &st);
                    schedule_autosave(&w, &st);
                }
            });
        }

        row.append(&check);
        row.append(&path_link_btn);
        row.append(&preview_btn);
        row.append(&open_btn);
        row.append(&copy_btn);
        row.append(&remove_btn);
        widgets.files_list_box.append(&row);
    }
}

fn update_active_app_indicator(
    widgets: &UiWidgets,
    hypr: &HyprContext,
    installed: &[DesktopApp],
) {
    while let Some(child) = widgets.active_app_icon_slot.first_child() {
        widgets.active_app_icon_slot.remove(&child);
    }

    if let Some(active_class) = &hypr.active_class {
        let meta = resolve_app_meta_from(active_class, installed);
        let icon = build_app_icon(meta.icon_name.as_deref(), 14);
        widgets.active_app_icon_slot.append(&icon);
        widgets
            .active_app_badge
            .set_tooltip_text(Some(&meta.display_name));
        widgets.active_app_badge.set_visible(true);
    } else {
        widgets.active_app_badge.set_visible(false);
    }
}

fn return_to_dashboard(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    flush_pending_autosave(state);
    close_delete_confirmation(widgets, state);
    close_file_preview(widgets, state);
    widgets.add_app_popover.popdown();
    refresh_dashboard_cards(widgets, state);
    widgets.main_stack.set_visible_child_name("dashboard");
}

fn update_editor_font_preference(
    widgets: &UiWidgets,
    state: &Rc<RefCell<UiState>>,
    font_family: &str,
) {
    let (config_to_save, font_size, changed) = {
        let mut st = state.borrow_mut();
        let changed = st.config.font_family != font_family;
        if changed {
            st.config.font_family = font_family.to_string();
        }
        (st.config.clone(), st.config.font_size, changed)
    };

    apply_editor_font(&widgets.font_css_provider, font_family, font_size);

    if changed {
        enqueue_io(
            state,
            IoJob::SaveConfig {
                config: config_to_save,
            },
        );
    }
}

fn hide_modal_cleanly(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    flush_pending_autosave(state);
    close_delete_confirmation(widgets, state);
    close_file_preview(widgets, state);
    widgets.add_app_popover.popdown();
    widgets.app_filter_popover.popdown();
    if widgets.window.is_visible() {
        widgets.window.set_visible(false);
    }
}

fn spawn_ui_message_loop(
    widgets: UiWidgets,
    quick: QuickWidgets,
    state: Rc<RefCell<UiState>>,
    ui_rx: Receiver<UiMessage>,
) {
    glib::MainContext::default().spawn_local(async move {
        while let Ok(msg) = ui_rx.recv().await {
            handle_ui_message(&widgets, &quick, &state, msg);
        }
    });
}

fn spawn_watcher_event_loop(
    widgets: UiWidgets,
    quick: QuickWidgets,
    state: Rc<RefCell<UiState>>,
    watcher_rx: Receiver<VaultEvent>,
) {
    glib::MainContext::default().spawn_local(async move {
        while let Ok(event) = watcher_rx.recv().await {
            handle_vault_event(&widgets, &quick, &state, event);
        }
    });
}

fn spawn_theme_event_loop(state: Rc<RefCell<UiState>>, theme_rx: Receiver<()>) {
    glib::MainContext::default().spawn_local(async move {
        while theme_rx.recv().await.is_ok() {
            let reload_path = {
                let st = state.borrow();
                if st.config.theme_mode == ThemeMode::Dynamic {
                    Some(st.config.resolved_caelestia_scheme_path())
                } else {
                    None
                }
            };
            if let Some(scheme_path) = reload_path {
                enqueue_io(&state, IoJob::ReloadDynamicTheme { scheme_path });
            }
        }
    });
}

fn spawn_ipc_loop(
    widgets: UiWidgets,
    quick: QuickWidgets,
    state: Rc<RefCell<UiState>>,
    ipc_rx: Receiver<IpcCommand>,
) {
    glib::MainContext::default().spawn_local(async move {
        while let Ok(cmd) = ipc_rx.recv().await {
            match cmd {
                IpcCommand::ToggleModal => {
                    if widgets.window.is_visible() {
                        hide_modal_cleanly(&widgets, &state);
                    } else {
                        quick::hide_quick_cleanly(&quick, &state);
                        let ui_tx = state.borrow().ui_tx.clone();
                        capture_hypr_context_async(ui_tx, ContextTarget::Modal);
                    }
                }
                IpcCommand::ShowModal => {
                    quick::hide_quick_cleanly(&quick, &state);
                    if !widgets.window.is_visible() {
                        let ui_tx = state.borrow().ui_tx.clone();
                        capture_hypr_context_async(ui_tx, ContextTarget::Modal);
                    }
                }
                IpcCommand::HideModal => {
                    hide_modal_cleanly(&widgets, &state);
                }
                IpcCommand::ToggleQuick => {
                    if quick.window.is_visible() {
                        quick::hide_quick_cleanly(&quick, &state);
                    } else {
                        hide_modal_cleanly(&widgets, &state);
                        let ui_tx = state.borrow().ui_tx.clone();
                        capture_hypr_context_async(ui_tx, ContextTarget::Quick);
                    }
                }
                IpcCommand::ShowQuick => {
                    hide_modal_cleanly(&widgets, &state);
                    if !quick.window.is_visible() {
                        let ui_tx = state.borrow().ui_tx.clone();
                        capture_hypr_context_async(ui_tx, ContextTarget::Quick);
                    }
                }
                IpcCommand::HideQuick => {
                    quick::hide_quick_cleanly(&quick, &state);
                }
                IpcCommand::NewQuick => {
                    hide_modal_cleanly(&widgets, &state);
                    let ui_tx = state.borrow().ui_tx.clone();
                    capture_hypr_context_async(ui_tx, ContextTarget::QuickNewNote);
                }
                IpcCommand::Ping => {
                    tracing::debug!("Received IPC Ping in UI loop");
                }
            }
        }
    });
}

fn handle_ui_message(
    widgets: &UiWidgets,
    quick: &QuickWidgets,
    state: &Rc<RefCell<UiState>>,
    msg: UiMessage,
) {
    match msg {
        UiMessage::ContextCaptured { hypr, target } => {
            let (installed, has_vault) = {
                let mut st = state.borrow_mut();
                st.hypr_context = hypr.clone();
                (st.installed_apps.clone(), st.active_vault.is_some())
            };
            update_active_app_indicator(widgets, &hypr, &installed);
            quick::update_quick_active_app_indicator(quick, &hypr, &installed);
            refresh_dashboard_cards(widgets, state);
            if state.borrow().active_note.is_some() {
                refresh_editor_app_chips(widgets, state);
            }

            match target {
                ContextTarget::Modal => {
                    quick::hide_quick_cleanly(quick, state);
                    widgets.window.present();
                }
                ContextTarget::Quick => {
                    hide_modal_cleanly(widgets, state);
                    if !has_vault {
                        show_onboarding(
                            widgets,
                            "Selecciona la carpeta de tu vault de Obsidian para usar Notas Rápidas.",
                        );
                        widgets.window.present();
                    } else {
                        quick::ensure_quick_has_note(quick, state, true);
                        quick.window.present();
                    }
                }
                ContextTarget::QuickNewNote => {
                    hide_modal_cleanly(widgets, state);
                    if !has_vault {
                        show_onboarding(
                            widgets,
                            "Selecciona la carpeta de tu vault de Obsidian para crear una nota rápida.",
                        );
                        widgets.window.present();
                    } else {
                        trigger_create_quick_note(quick, widgets, state);
                    }
                }
            }
        }
        UiMessage::InstalledAppsLoaded(apps) => {
            tracing::debug!(count = apps.len(), "Loaded installed desktop applications");
            let hypr = {
                let mut st = state.borrow_mut();
                st.installed_apps = apps.clone();
                st.hypr_context.clone()
            };
            update_active_app_indicator(widgets, &hypr, &apps);
            quick::update_quick_active_app_indicator(quick, &hypr, &apps);
            refresh_dashboard_cards(widgets, state);
            if state.borrow().active_note.is_some() {
                refresh_editor_app_chips(widgets, state);
            }
        }
        UiMessage::PendingFileOpened { path, result } => match result {
            Ok(()) => {
                set_status(widgets, "Archivo abierto", StatusKind::Normal);
            }
            Err(err) => {
                tracing::warn!(path = %path, error = %err, "Failed to open pending file");
                let msg = format!("No se pudo abrir: {err}");
                set_status_with_tooltip(widgets, &msg, Some(&msg), StatusKind::Error);
            }
        },
        UiMessage::FilePreviewLoaded { path, result } => match result {
            Ok(preview) => {
                open_file_preview_overlay(widgets, state, path, preview);
            }
            Err(err) => {
                tracing::warn!(path = %path, error = %err, "Failed to load file preview");
                let msg = format!("Error vista previa: {err}");
                set_status_with_tooltip(widgets, &msg, Some(&msg), StatusKind::Error);
            }
        },
        UiMessage::ThemeCssUpdated(css) => {
            widgets.theme_css_provider.load_from_string(&css);
        }
        UiMessage::VaultScanned { vault_root, result } => {
            let is_current = state
                .borrow()
                .active_vault
                .as_ref()
                .map(|v| v == &vault_root)
                .unwrap_or(false);
            if !is_current {
                return;
            }

            match result {
                Ok(new_index) => {
                    let config_snapshot = {
                        let mut st = state.borrow_mut();
                        st.index = Some(new_index);
                        st.config.clone()
                    };
                    update_settings_vault_label(widgets, &vault_root, &config_snapshot);
                    refresh_dashboard_cards(widgets, state);
                    if quick.window.is_visible() {
                        quick::ensure_quick_has_note(quick, state, false);
                    }

                    let current_view = widgets.main_stack.visible_child_name();
                    if current_view.is_none() || current_view.as_deref() == Some("onboarding") {
                        widgets.main_stack.set_visible_child_name("dashboard");
                    }
                }
                Err(err) => {
                    tracing::warn!(vault = %vault_root.display(), error = %err, "Failed to scan vault");
                    show_onboarding(
                        widgets,
                        &format!(
                            "No se pudo abrir el vault ({}): {}",
                            vault_root.display(),
                            err
                        ),
                    );
                }
            }
        }
        UiMessage::NoteCreated { target, result } => match result {
            Ok(note) => {
                {
                    let mut st = state.borrow_mut();
                    record_saved_hash(&st.sync_tracker, &note.path, note.content_hash);
                    if let Some(index) = st.index.as_mut() {
                        index.insert(note.clone());
                    }
                }
                refresh_dashboard_cards(widgets, state);
                match target {
                    CreateTarget::Modal => {
                        open_note_in_editor(widgets, state, note, true);
                        set_status(widgets, "Guardado", StatusKind::Normal);
                    }
                    CreateTarget::Quick => {
                        hide_modal_cleanly(widgets, state);
                        quick::load_note_into_quick(quick, state, note, true);
                        if !quick.window.is_visible() {
                            quick.window.present();
                        }
                        quick.source_view.grab_focus();
                        quick::set_quick_status(quick, "Guardado", StatusKind::Normal);
                    }
                }
            }
            Err(err) => {
                tracing::error!(error = %err, "Failed to create quick note");
                let msg = format!("Error: {err}");
                match target {
                    CreateTarget::Modal => {
                        set_status_with_tooltip(widgets, &msg, Some(&msg), StatusKind::Error);
                    }
                    CreateTarget::Quick => {
                        quick::set_quick_status_with_tooltip(
                            quick,
                            &msg,
                            Some(&msg),
                            StatusKind::Error,
                        );
                    }
                }
            }
        },
        UiMessage::NoteSaved {
            old_path,
            path,
            result,
        } => match result {
            Ok((saved_note, changed)) => {
                let (mark_modal_saved, mark_quick_saved, reload_modal_from_quick, reload_quick_from_modal) = {
                    let mut st = state.borrow_mut();
                    record_saved_hash(&st.sync_tracker, &saved_note.path, saved_note.content_hash);
                    if let Some(index) = st.index.as_mut() {
                        if let Some(ref old_p) = old_path {
                            index.rename_entry(old_p, saved_note.clone());
                        } else {
                            index.insert(saved_note.clone());
                        }
                    }

                    let mut reload_modal = false;
                    if let Some(active) = st.active_note.as_mut() {
                        let matches_active = active.path == path
                            || old_path.as_ref().map(|p| p == &active.path).unwrap_or(false);
                        if matches_active {
                            let body_differs = active.body != saved_note.body
                                || active.meta.title != saved_note.meta.title
                                || active.meta.notespdy_pinned != saved_note.meta.notespdy_pinned;
                            active.path = saved_note.path.clone();
                            active.rel_path = saved_note.rel_path.clone();
                            active.content_hash = saved_note.content_hash;
                            active.meta.updated = saved_note.meta.updated;
                            active.has_frontmatter = saved_note.has_frontmatter;
                            if body_differs && st.autosave_timer.is_none() {
                                reload_modal = true;
                            }
                        }
                    }

                    let mut reload_quick = false;
                    if let Some(qnote) = st.quick_note.as_mut() {
                        let matches_quick = qnote.path == path
                            || old_path.as_ref().map(|p| p == &qnote.path).unwrap_or(false);
                        if matches_quick {
                            let body_differs = qnote.body != saved_note.body
                                || qnote.meta.title != saved_note.meta.title
                                || qnote.meta.notespdy_pinned != saved_note.meta.notespdy_pinned;
                            qnote.path = saved_note.path.clone();
                            qnote.rel_path = saved_note.rel_path.clone();
                            qnote.content_hash = saved_note.content_hash;
                            qnote.meta.updated = saved_note.meta.updated;
                            qnote.has_frontmatter = saved_note.has_frontmatter;
                            if body_differs && st.quick_autosave_timer.is_none() {
                                reload_quick = true;
                            }
                        }
                    }

                    (
                        st.autosave_timer.is_none(),
                        st.quick_autosave_timer.is_none(),
                        reload_modal,
                        reload_quick,
                    )
                };

                if mark_modal_saved {
                    set_status(widgets, "Guardado", StatusKind::Normal);
                }
                if mark_quick_saved {
                    quick::set_quick_status(quick, "Guardado", StatusKind::Normal);
                }
                if reload_modal_from_quick {
                    load_note_into_editor_widgets(widgets, state, saved_note.clone(), false);
                }
                if reload_quick_from_modal {
                    quick::load_note_into_quick(quick, state, saved_note.clone(), false);
                }
                if changed || old_path.is_some() {
                    refresh_dashboard_cards(widgets, state);
                }
            }
            Err(err) => {
                tracing::error!(path = %path.display(), error = %err, "Failed to save note");
                let msg = format!("Error: {err}");
                set_status_with_tooltip(widgets, &msg, Some(&msg), StatusKind::Error);
                quick::set_quick_status_with_tooltip(quick, &msg, Some(&msg), StatusKind::Error);
            }
        },
        UiMessage::NoteDeleted { path, result } => match result {
            Ok(()) => {
                tracing::debug!(path = %path.display(), "Deleted note from disk");
            }
            Err(err) => {
                tracing::error!(path = %path.display(), error = %err, "Failed to delete note");
                let msg = format!("Error al eliminar: {err}");
                set_status_with_tooltip(widgets, &msg, Some(&msg), StatusKind::Error);
                trigger_rescan(state);
            }
        },
        UiMessage::ExternalFileLoaded { path, result } => match result {
            Ok(Some(mut note)) => {
                let action = {
                    let mut st_guard = state.borrow_mut();
                    let st = &mut *st_guard;
                    prune_recent_removed(&mut st.recent_removed);

                    if is_recent_saved_hash(&st.sync_tracker, &path, note.content_hash) {
                        ExternalUpdateAction::Ignore
                    } else if let Some(index) = st.index.as_mut() {
                        if let Some(existing) = index.get(&path) {
                            if existing.content_hash == note.content_hash {
                                ExternalUpdateAction::Ignore
                            } else {
                                index.insert(note.clone());
                                let reload_editor = st.autosave_timer.is_none()
                                    && st
                                        .active_note
                                        .as_ref()
                                        .map(|a| {
                                            a.path == path && a.content_hash != note.content_hash
                                        })
                                        .unwrap_or(false);
                                let reload_quick = st.quick_autosave_timer.is_none()
                                    && st
                                        .quick_note
                                        .as_ref()
                                        .map(|q| {
                                            q.path == path && q.content_hash != note.content_hash
                                        })
                                        .unwrap_or(false);
                                ExternalUpdateAction::Updated {
                                    reload_editor,
                                    reload_quick,
                                }
                            }
                        } else {
                            let prev_path = index
                                .find_by_content_hash(note.content_hash)
                                .map(|n| n.path.clone())
                                .filter(|p| p != &path)
                                .or_else(|| {
                                    st.recent_removed
                                        .remove(&note.content_hash)
                                        .map(|(old_p, _)| old_p)
                                        .filter(|p| p != &path)
                                });

                            if let Some(old_p) = prev_path {
                                let prev_stem = old_p.file_stem().and_then(|s| s.to_str());
                                sync_title_from_filename_if_renamed(&mut note, prev_stem);
                                index.rename_entry(&old_p, note.clone());

                                let mut reload_editor = false;
                                if let Some(active) = st.active_note.as_mut()
                                    && active.path == old_p
                                {
                                    reload_editor = st.autosave_timer.is_none();
                                    if !reload_editor {
                                        active.path = note.path.clone();
                                        active.rel_path = note.rel_path.clone();
                                    }
                                }

                                let mut reload_quick = false;
                                if let Some(qnote) = st.quick_note.as_mut()
                                    && qnote.path == old_p
                                {
                                    reload_quick = st.quick_autosave_timer.is_none();
                                    if !reload_quick {
                                        qnote.path = note.path.clone();
                                        qnote.rel_path = note.rel_path.clone();
                                    }
                                }

                                ExternalUpdateAction::Updated {
                                    reload_editor,
                                    reload_quick,
                                }
                            } else {
                                index.insert(note.clone());
                                ExternalUpdateAction::Updated {
                                    reload_editor: false,
                                    reload_quick: false,
                                }
                            }
                        }
                    } else {
                        ExternalUpdateAction::Ignore
                    }
                };

                if let ExternalUpdateAction::Updated {
                    reload_editor,
                    reload_quick,
                } = action
                {
                    refresh_dashboard_cards(widgets, state);
                    if reload_editor {
                        load_note_into_editor_widgets(widgets, state, note.clone(), false);
                        set_status(widgets, "Actualizado", StatusKind::Normal);
                    }
                    if reload_quick {
                        quick::load_note_into_quick(quick, state, note, false);
                        quick::set_quick_status(quick, "Actualizado", StatusKind::Normal);
                    }
                }
            }
            Ok(None) => {
                handle_removed_path(widgets, quick, state, &path);
            }
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "Failed to reload externally modified note");
            }
        },
        UiMessage::WatcherStarted { vault_root, result } => {
            let is_current = state
                .borrow()
                .active_vault
                .as_ref()
                .map(|v| v == &vault_root)
                .unwrap_or(false);
            if !is_current {
                return;
            }
            match result {
                Ok(watcher) => {
                    state.borrow_mut().watcher = Some(watcher);
                    tracing::debug!(vault = %vault_root.display(), "VaultWatcher active");
                }
                Err(err) => {
                    tracing::warn!(vault = %vault_root.display(), error = %err, "Failed to start VaultWatcher");
                }
            }
        }
        UiMessage::ConfigSaved { result } => {
            if let Err(err) = result {
                tracing::error!(error = %err, "Failed to persist config.toml");
                let msg = format!("Error config: {err}");
                set_status_with_tooltip(widgets, &msg, Some(&msg), StatusKind::Error);
            }
        }
    }
}

enum ExternalUpdateAction {
    Ignore,
    Updated {
        reload_editor: bool,
        reload_quick: bool,
    },
}

fn handle_vault_event(
    widgets: &UiWidgets,
    quick: &QuickWidgets,
    state: &Rc<RefCell<UiState>>,
    event: VaultEvent,
) {
    match event {
        VaultEvent::Modified(path) => {
            let active_root = state.borrow().config.active_notes_root();
            let Some(active_root) = active_root else {
                return;
            };
            if !path.starts_with(&active_root) {
                return;
            }

            enqueue_io(state, IoJob::LoadExternalFile { active_root, path });
        }
        VaultEvent::Removed(path) => {
            handle_removed_path(widgets, quick, state, &path);
        }
        VaultEvent::RescanRequired => {
            trigger_rescan(state);
        }
    }
}

fn trigger_rescan(state: &Rc<RefCell<UiState>>) {
    let scan_params = {
        let st = state.borrow();
        st.active_vault.clone().map(|vault_root| {
            (
                vault_root,
                st.config.quick_notes_dir.clone(),
                st.config.scope_to_quick_dir,
            )
        })
    };
    if let Some((vault_root, quick_notes_dir, scope_to_quick_dir)) = scan_params {
        enqueue_io(
            state,
            IoJob::ScanVault {
                vault_root,
                quick_notes_dir,
                scope_to_quick_dir,
            },
        );
    }
}

fn handle_removed_path(
    widgets: &UiWidgets,
    quick: &QuickWidgets,
    state: &Rc<RefCell<UiState>>,
    path: &Path,
) {
    let was_internal = {
        let st = state.borrow();
        let mut tracker = lock_tracker(&st.sync_tracker);
        tracker.renamed_from.remove(path) || tracker.deleted_paths.remove(path)
    };
    if was_internal {
        return;
    }

    let (was_active, was_quick) = {
        let mut st = state.borrow_mut();
        {
            let mut tracker = lock_tracker(&st.sync_tracker);
            tracker.saved_hashes.remove(path);
        }
        if let Some(removed) = st.index.as_mut().and_then(|idx| idx.remove_path(path)) {
            prune_recent_removed(&mut st.recent_removed);
            st.recent_removed
                .insert(removed.content_hash, (removed.path, Instant::now()));
        }
        let is_active = st
            .active_note
            .as_ref()
            .map(|n| n.path == path)
            .unwrap_or(false);
        if is_active {
            if let Some(timer) = st.autosave_timer.take() {
                timer.remove();
            }
            st.active_note = None;
        }
        let is_quick = st
            .quick_note
            .as_ref()
            .map(|n| n.path == path)
            .unwrap_or(false);
        if is_quick {
            if let Some(timer) = st.quick_autosave_timer.take() {
                timer.remove();
            }
            st.quick_note = None;
        }
        (is_active, is_quick)
    };

    refresh_dashboard_cards(widgets, state);

    if was_active {
        close_delete_confirmation(widgets, state);
        close_file_preview(widgets, state);
        widgets.main_stack.set_visible_child_name("dashboard");
    }
    if was_quick {
        quick::ensure_quick_has_note(quick, state, false);
    }
}

fn prune_recent_removed(map: &mut HashMap<u64, (PathBuf, Instant)>) {
    let cutoff = Duration::from_secs(RENAME_CORRELATION_WINDOW_SECS);
    map.retain(|_, (_, ts)| ts.elapsed() <= cutoff);
}

fn activate_vault(
    widgets: &UiWidgets,
    quick: &QuickWidgets,
    state: &Rc<RefCell<UiState>>,
    vault_root: PathBuf,
) {
    flush_pending_autosave(state);
    flush_quick_autosave(state);
    close_delete_confirmation(widgets, state);
    close_file_preview(widgets, state);
    quick::clear_quick_editor(quick, state);

    let (watcher_tx, quick_notes_dir, scope_to_quick_dir, config_snapshot) = {
        let mut st = state.borrow_mut();
        st.active_vault = Some(vault_root.clone());
        st.watcher = None;
        st.active_note = None;
        st.recent_removed.clear();
        clear_tracker(&st.sync_tracker);
        (
            st.watcher_tx.clone(),
            st.config.quick_notes_dir.clone(),
            st.config.scope_to_quick_dir,
            st.config.clone(),
        )
    };

    update_settings_vault_label(widgets, &vault_root, &config_snapshot);

    enqueue_io(
        state,
        IoJob::ScanVault {
            vault_root: vault_root.clone(),
            quick_notes_dir: quick_notes_dir.clone(),
            scope_to_quick_dir,
        },
    );
    enqueue_io(
        state,
        IoJob::StartWatcher {
            vault_root,
            quick_notes_dir,
            scope_to_quick_dir,
            watcher_tx,
        },
    );
}

fn trigger_create_note(
    widgets: &UiWidgets,
    quick: &QuickWidgets,
    state: &Rc<RefCell<UiState>>,
) {
    flush_pending_autosave(state);
    close_delete_confirmation(widgets, state);
    close_file_preview(widgets, state);

    let (vault_root, quick_notes_dir) = {
        let st = state.borrow();
        (st.active_vault.clone(), st.config.quick_notes_dir.clone())
    };

    let Some(vault_root) = vault_root else {
        open_vault_chooser(widgets, quick, state);
        return;
    };

    set_status(widgets, "Creando...", StatusKind::Saving);
    enqueue_io(
        state,
        IoJob::CreateNote {
            vault_root,
            quick_notes_dir,
            target: CreateTarget::Modal,
        },
    );
}

pub(crate) fn trigger_create_quick_note(
    quick: &QuickWidgets,
    modal: &UiWidgets,
    state: &Rc<RefCell<UiState>>,
) {
    flush_quick_autosave(state);

    let (vault_root, quick_notes_dir) = {
        let st = state.borrow();
        (st.active_vault.clone(), st.config.quick_notes_dir.clone())
    };

    let Some(vault_root) = vault_root else {
        quick::hide_quick_cleanly(quick, state);
        show_onboarding(
            modal,
            "Selecciona la carpeta de tu vault de Obsidian para crear una nota rápida.",
        );
        modal.window.present();
        return;
    };

    quick::set_quick_status(quick, "Creando...", StatusKind::Saving);
    enqueue_io(
        state,
        IoJob::CreateNote {
            vault_root,
            quick_notes_dir,
            target: CreateTarget::Quick,
        },
    );
}

pub(crate) fn expand_quick_to_modal(
    quick: &QuickWidgets,
    modal: &UiWidgets,
    state: &Rc<RefCell<UiState>>,
) {
    quick::hide_quick_cleanly(quick, state);

    let note_to_open = state.borrow().quick_note.clone();
    if let Some(note) = note_to_open {
        open_note_in_editor(modal, state, note, true);
    } else if state.borrow().active_vault.is_some() {
        refresh_dashboard_cards(modal, state);
        modal.main_stack.set_visible_child_name("dashboard");
    }

    modal.window.present();
}

fn open_vault_chooser(
    widgets: &UiWidgets,
    quick: &QuickWidgets,
    state: &Rc<RefCell<UiState>>,
) {
    let dialog = gtk4::FileDialog::builder()
        .title("Seleccionar vault de Obsidian")
        .modal(true)
        .build();

    if let Some(current_vault) = state.borrow().active_vault.clone() {
        let folder = gio::File::for_path(current_vault);
        dialog.set_initial_folder(Some(&folder));
    }

    let widgets_clone = widgets.clone();
    let quick_clone = quick.clone();
    let state_clone = Rc::clone(state);
    dialog.select_folder(
        Some(&widgets.window),
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(file) => {
                if let Some(path) = file.path() {
                    let config_to_save = {
                        let mut st = state_clone.borrow_mut();
                        st.config.vault_path = Some(path.clone());
                        st.config.clone()
                    };

                    enqueue_io(
                        &state_clone,
                        IoJob::SaveConfig {
                            config: config_to_save,
                        },
                    );
                    activate_vault(&widgets_clone, &quick_clone, &state_clone, path);
                    widgets_clone
                        .main_stack
                        .set_visible_child_name("dashboard");
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "Vault folder selection cancelled or failed");
            }
        },
    );
}

fn refresh_dashboard_cards(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    let (cards_data, hypr, installed) = {
        let st = state.borrow();
        let Some(index) = st.index.as_ref() else {
            return;
        };
        let list: Vec<(NoteSummary, String)> = index
            .list_filtered_with_context(&st.query, &st.filter, &st.hypr_context)
            .into_iter()
            .map(|summary| {
                let preview = index
                    .get(&summary.path)
                    .map(|n| build_card_preview(&n.body))
                    .unwrap_or_else(|| summary.snippet.clone());
                (summary, preview)
            })
            .collect();
        (list, st.hypr_context.clone(), st.installed_apps.clone())
    };

    while let Some(child) = widgets.cards_flowbox.first_child() {
        widgets.cards_flowbox.remove(&child);
    }

    if cards_data.is_empty() {
        widgets
            .dashboard_content_stack
            .set_visible_child_name("empty");
        return;
    }

    for (summary, preview) in cards_data {
        let card = build_note_card(widgets, state, &summary, &preview, &hypr, &installed);
        widgets.cards_flowbox.insert(&card, -1);
    }

    widgets
        .dashboard_content_stack
        .set_visible_child_name("cards");
}

fn build_note_card(
    widgets: &UiWidgets,
    state: &Rc<RefCell<UiState>>,
    summary: &NoteSummary,
    preview: &str,
    hypr: &HyprContext,
    installed: &[DesktopApp],
) -> gtk4::Box {
    let card = gtk4::Box::new(gtk4::Orientation::Vertical, 7);
    card.set_hexpand(true);
    card.set_vexpand(true);
    card.add_css_class("notespdy-card");

    // Fila superior: título + botones discretos de Pin y Papelera
    let header_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    let title_label = gtk4::Label::new(Some(&summary.title));
    title_label.set_xalign(0.0);
    title_label.set_hexpand(true);
    title_label.set_ellipsize(pango::EllipsizeMode::End);
    title_label.add_css_class("notespdy-card-title");
    header_row.append(&title_label);

    let pin_btn = gtk4::Button::from_icon_name("view-pin-symbolic");
    pin_btn.set_tooltip_text(Some(if summary.pinned {
        "Desfijar nota"
    } else {
        "Fijar nota"
    }));
    pin_btn.add_css_class("notespdy-card-action");
    if summary.pinned {
        pin_btn.add_css_class("notespdy-pin-active");
    }

    let trash_btn = gtk4::Button::from_icon_name("user-trash-symbolic");
    trash_btn.set_tooltip_text(Some("Eliminar nota"));
    trash_btn.add_css_class("notespdy-card-action");
    trash_btn.add_css_class("notespdy-trash-btn");

    header_row.append(&pin_btn);
    header_row.append(&trash_btn);

    // Vista previa de hasta 4 líneas
    let preview_text = if preview.is_empty() {
        "Nota vacía"
    } else {
        preview
    };
    let preview_label = gtk4::Label::new(Some(preview_text));
    preview_label.set_xalign(0.0);
    preview_label.set_yalign(0.0);
    preview_label.set_wrap(true);
    preview_label.set_wrap_mode(pango::WrapMode::WordChar);
    preview_label.set_lines(4);
    preview_label.set_ellipsize(pango::EllipsizeMode::End);
    preview_label.set_vexpand(true);
    preview_label.add_css_class("notespdy-card-preview");

    card.append(&header_row);
    card.append(&preview_label);

    // Chips compactos de aplicaciones vinculadas (íconos reales + estado + tooltip legible)
    if !summary.apps.is_empty() {
        let chips_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 5);
        for app in summary.apps.iter().take(3) {
            let app_state = hypr.state_for(app);
            let meta = resolve_app_meta_from(app, installed);
            let chip = build_card_app_chip(&meta, &app_state);
            chips_row.append(&chip);
        }
        if summary.apps.len() > 3 {
            let extra = summary.apps.len() - 3;
            let more_lbl = gtk4::Label::new(Some(&format!("+{extra}")));
            more_lbl.add_css_class("notespdy-app-chip");
            more_lbl.add_css_class("notespdy-app-chip-inactive");
            chips_row.append(&more_lbl);
        }
        card.append(&chips_row);
    }

    // Pie de tarjeta: fecha a la izquierda + badge discreto de archivos pendientes a la derecha
    let footer_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let date_text = summary
        .updated
        .map(|dt| dt.format("%d %b · %H:%M").to_string())
        .unwrap_or_else(|| "Sin fecha".to_string());
    let date_label = gtk4::Label::new(Some(&date_text));
    date_label.set_xalign(0.0);
    date_label.set_hexpand(true);
    date_label.add_css_class("notespdy-card-date");
    footer_row.append(&date_label);

    if summary.pending_files_count > 0 {
        let pending_text = if summary.pending_files_count == 1 {
            "1 pendiente".to_string()
        } else {
            format!("{} pendientes", summary.pending_files_count)
        };
        let pending_badge = gtk4::Label::new(Some(&pending_text));
        pending_badge.add_css_class("notespdy-pending-badge");
        footer_row.append(&pending_badge);
    }

    card.append(&footer_row);

    // Acción Pin directo desde tarjeta sin abrir la nota
    {
        let note_path = summary.path.clone();
        let w = widgets.clone();
        let st = Rc::clone(state);
        pin_btn.connect_clicked(move |_| {
            toggle_pin_from_dashboard(&w, &st, &note_path);
        });
    }

    // Acción Papelera directo desde tarjeta -> overlay modal de confirmación sin abrir la nota
    {
        let note_path = summary.path.clone();
        let note_title = summary.title.clone();
        let w = widgets.clone();
        let st = Rc::clone(state);
        trash_btn.connect_clicked(move |_| {
            request_delete_confirmation(&w, &st, note_path.clone(), &note_title);
        });
    }

    // Clic sobre el cuerpo de la tarjeta (fase Bubble + guard contra botones hijos)
    let click = gtk4::GestureClick::new();
    click.set_propagation_phase(gtk4::PropagationPhase::Bubble);
    {
        let card_ref = card.clone();
        let note_path = summary.path.clone();
        let w = widgets.clone();
        let st = Rc::clone(state);
        click.connect_released(move |_, _, x, y| {
            if let Some(target) = card_ref.pick(x, y, gtk4::PickFlags::DEFAULT)
                && target.ancestor(gtk4::Button::static_type()).is_some()
            {
                return;
            }
            let note_opt = st
                .borrow()
                .index
                .as_ref()
                .and_then(|idx| idx.get(&note_path))
                .cloned();
            if let Some(note) = note_opt {
                open_note_in_editor(&w, &st, note, true);
            }
        });
    }
    card.add_controller(click);

    card
}

fn toggle_pin_from_dashboard(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>, path: &Path) {
    let save_payload = {
        let mut st = state.borrow_mut();
        let index_root = st
            .index
            .as_ref()
            .map(|idx| idx.vault_root().to_path_buf())
            .or_else(|| st.config.active_notes_root())
            .or_else(|| st.active_vault.clone());

        let updated_note = st.index.as_mut().and_then(|idx| {
            let note = idx.get_mut(path)?;
            note.meta.notespdy_pinned = !note.meta.notespdy_pinned;
            note.has_frontmatter = true;
            Some(note.clone())
        });

        if let Some(ref updated) = updated_note
            && let Some(active) = st.active_note.as_mut()
            && active.path == path
        {
            active.meta.notespdy_pinned = updated.meta.notespdy_pinned;
            active.has_frontmatter = true;
        }

        updated_note.zip(index_root)
    };

    if let Some((note, index_root)) = save_payload {
        refresh_dashboard_cards(widgets, state);
        enqueue_io(
            state,
            IoJob::SaveNote {
                note: Box::new(note),
                index_root,
            },
        );
    }
}

/// Construye una vista previa limpia de hasta 4 líneas significativas del cuerpo Markdown.
fn build_card_preview(body: &str) -> String {
    let mut lines = Vec::with_capacity(4);
    for raw_line in body.lines() {
        let cleaned = raw_line.trim().trim_start_matches('#').trim();
        if cleaned.is_empty() {
            continue;
        }
        lines.push(cleaned);
        if lines.len() >= 4 {
            break;
        }
    }
    lines.join("\n")
}

fn open_note_in_editor(
    widgets: &UiWidgets,
    state: &Rc<RefCell<UiState>>,
    note: Note,
    focus_editor: bool,
) {
    flush_pending_autosave(state);
    close_delete_confirmation(widgets, state);
    close_file_preview(widgets, state);
    widgets.files_toggle_btn.set_active(false);
    widgets.files_revealer.set_reveal_child(false);
    widgets.add_file_entry.set_text("");
    load_note_into_editor_widgets(widgets, state, note, focus_editor);
    widgets.main_stack.set_visible_child_name("editor");
}

fn load_note_into_editor_widgets(
    widgets: &UiWidgets,
    state: &Rc<RefCell<UiState>>,
    note: Note,
    focus_editor: bool,
) {
    let display_title = note.display_title();
    let pinned = note.meta.notespdy_pinned;
    let body = note.body.clone();

    state.borrow_mut().suppress_updates = true;

    widgets.title_entry.set_text(&display_title);
    widgets.pin_button.set_active(pinned);
    widgets.pin_button.set_tooltip_text(Some(if pinned {
        "Desfijar nota"
    } else {
        "Fijar nota"
    }));
    widgets.source_buffer.set_text(&body);
    set_status(widgets, "Guardado", StatusKind::Normal);

    {
        let mut st = state.borrow_mut();
        st.active_note = Some(note);
        st.suppress_updates = false;
    }

    refresh_editor_app_chips(widgets, state);
    refresh_editor_files_drawer(widgets, state);

    if focus_editor {
        widgets.source_view.grab_focus();
    }
}

fn schedule_autosave(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    let debounce_ms = {
        let mut st = state.borrow_mut();
        if let Some(prev_timer) = st.autosave_timer.take() {
            prev_timer.remove();
        }
        st.config.autosave_debounce_ms
    };

    set_status(widgets, "Guardando...", StatusKind::Saving);

    let state_clone = Rc::clone(state);
    let source_id = glib::timeout_add_local_once(Duration::from_millis(debounce_ms), move || {
        state_clone.borrow_mut().autosave_timer = None;
        dispatch_save_active_note(&state_clone);
    });

    state.borrow_mut().autosave_timer = Some(source_id);
}

fn flush_pending_autosave(state: &Rc<RefCell<UiState>>) {
    let had_pending = {
        let mut st = state.borrow_mut();
        if let Some(timer) = st.autosave_timer.take() {
            timer.remove();
            true
        } else {
            false
        }
    };

    if had_pending {
        dispatch_save_active_note(state);
    }
}

fn dispatch_save_active_note(state: &Rc<RefCell<UiState>>) {
    let (note_to_save, index_root) = {
        let st = state.borrow();
        let root = st
            .index
            .as_ref()
            .map(|idx| idx.vault_root().to_path_buf())
            .or_else(|| st.config.active_notes_root())
            .or_else(|| st.active_vault.clone());
        (st.active_note.clone(), root)
    };

    let (Some(note), Some(index_root)) = (note_to_save, index_root) else {
        return;
    };

    enqueue_io(
        state,
        IoJob::SaveNote {
            note: Box::new(note),
            index_root,
        },
    );
}

pub(crate) fn flush_quick_autosave(state: &Rc<RefCell<UiState>>) {
    let had_pending = {
        let mut st = state.borrow_mut();
        if let Some(timer) = st.quick_autosave_timer.take() {
            timer.remove();
            true
        } else {
            false
        }
    };

    if had_pending {
        dispatch_save_quick_note(state);
    }
}

pub(crate) fn dispatch_save_quick_note(state: &Rc<RefCell<UiState>>) {
    let (note_to_save, index_root) = {
        let st = state.borrow();
        let root = st
            .index
            .as_ref()
            .map(|idx| idx.vault_root().to_path_buf())
            .or_else(|| st.config.active_notes_root())
            .or_else(|| st.active_vault.clone());
        (st.quick_note.clone(), root)
    };

    let (Some(note), Some(index_root)) = (note_to_save, index_root) else {
        return;
    };

    enqueue_io(
        state,
        IoJob::SaveNote {
            note: Box::new(note),
            index_root,
        },
    );
}

fn show_onboarding(widgets: &UiWidgets, message: &str) {
    widgets.onboarding_status.set_text(message);
    widgets.main_stack.set_visible_child_name("onboarding");
}

fn update_settings_vault_label(widgets: &UiWidgets, vault_root: &Path, config: &Config) {
    let active_root = config
        .active_notes_root()
        .unwrap_or_else(|| vault_root.to_path_buf());
    widgets
        .settings_vault_label
        .set_text(&active_root.display().to_string());
    widgets
        .settings_vault_label
        .set_tooltip_text(Some(&active_root.display().to_string()));
}

#[derive(Clone, Copy)]
pub(crate) enum StatusKind {
    Normal,
    Saving,
    Error,
}

fn set_status(widgets: &UiWidgets, text: &str, kind: StatusKind) {
    set_status_with_tooltip(widgets, text, None, kind);
}

fn set_status_with_tooltip(
    widgets: &UiWidgets,
    text: &str,
    tooltip: Option<&str>,
    kind: StatusKind,
) {
    widgets.status_label.set_text(text);
    widgets.status_label.set_tooltip_text(tooltip);
    widgets
        .status_label
        .remove_css_class("notespdy-status-saving");
    widgets
        .status_label
        .remove_css_class("notespdy-status-error");
    match kind {
        StatusKind::Normal => {}
        StatusKind::Saving => widgets.status_label.add_css_class("notespdy-status-saving"),
        StatusKind::Error => widgets.status_label.add_css_class("notespdy-status-error"),
    }
}

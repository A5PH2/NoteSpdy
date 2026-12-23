//! Ventana modal flotante de NoteSpdy (Fase 1): Dashboard de tarjetas + Editor enfocado.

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

use crate::config::Config;
use crate::core::{
    Note, NoteFilter, NoteIndex, NoteSummary, VaultEvent, VaultWatcher, create_note, delete_note,
    parse_note, sanitize_title_filename, save_and_sync_note, sync_title_from_filename_if_renamed,
};
use crate::ipc::IpcCommand;

const EMBEDDED_CSS: &str = include_str!("style.css");
const STYLE_SCHEMES: [&str; 4] = ["Adwaita-dark", "solarized-dark", "oblivion", "kate-dark"];
const MODAL_WIDTH: i32 = 820;
const MODAL_HEIGHT: i32 = 540;
const MODAL_MIN_WIDTH: i32 = 520;
const MODAL_MIN_HEIGHT: i32 = 360;
const DELETE_CONFIRM_TIMEOUT_SECS: u64 = 3;
const RENAME_CORRELATION_WINDOW_SECS: u64 = 5;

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
}

/// Mensajes internos enviados desde el worker de I/O hacia el hilo principal de GTK.
enum UiMessage {
    VaultScanned {
        vault_root: PathBuf,
        result: Result<NoteIndex, String>,
    },
    NoteCreated {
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
struct UiWidgets {
    window: gtk4::ApplicationWindow,
    main_stack: gtk4::Stack,
    // Onboarding
    onboarding_status: gtk4::Label,
    onboarding_pick_btn: gtk4::Button,
    // Dashboard
    search_entry: gtk4::SearchEntry,
    filter_all: gtk4::ToggleButton,
    filter_pinned: gtk4::ToggleButton,
    filter_recent: gtk4::ToggleButton,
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
    source_view: sourceview5::View,
    source_buffer: sourceview5::Buffer,
    // Settings inline
    settings_back_btn: gtk4::Button,
    settings_vault_label: gtk4::Label,
    change_vault_btn: gtk4::Button,
    font_system_btn: gtk4::ToggleButton,
    font_hack_btn: gtk4::ToggleButton,
    font_mono_btn: gtk4::ToggleButton,
    // Tipografía dinámica
    font_css_provider: gtk4::CssProvider,
}

/// Estado mutable de la interfaz mantenido exclusivamente en el hilo principal de GTK.
struct UiState {
    config: Config,
    active_vault: Option<PathBuf>,
    index: Option<NoteIndex>,
    active_note: Option<Note>,
    filter: NoteFilter,
    query: String,
    autosave_timer: Option<glib::SourceId>,
    delete_armed: bool,
    delete_reset_timer: Option<glib::SourceId>,
    sync_tracker: Arc<Mutex<SyncTracker>>,
    recent_removed: HashMap<u64, (PathBuf, Instant)>,
    watcher: Option<VaultWatcher>,
    watcher_tx: Sender<VaultEvent>,
    io_tx: Sender<IoJob>,
    suppress_updates: bool,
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
    let (io_tx, io_rx) = async_channel::unbounded::<IoJob>();
    let sync_tracker = Arc::new(Mutex::new(SyncTracker::default()));

    spawn_io_worker(io_rx, ui_tx, Arc::clone(&sync_tracker));

    let widgets = create_widgets(app, &config);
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
        filter: NoteFilter::All,
        query: String::new(),
        autosave_timer: None,
        delete_armed: false,
        delete_reset_timer: None,
        sync_tracker,
        recent_removed: HashMap::new(),
        watcher: None,
        watcher_tx,
        io_tx,
        suppress_updates: false,
    }));

    wire_events(&widgets, &state);
    spawn_ui_message_loop(widgets.clone(), Rc::clone(&state), ui_rx);
    spawn_watcher_event_loop(widgets.clone(), Rc::clone(&state), watcher_rx);
    spawn_ipc_loop(widgets.clone(), Rc::clone(&state), ipc_rx);

    if let Some(vault_path) = config.resolved_vault_path() {
        activate_vault(&widgets, &state, vault_path);
    } else {
        show_onboarding(
            &widgets,
            "Selecciona la carpeta de tu vault de Obsidian para comenzar.",
        );
    }

    if start_visible {
        widgets.window.present();
    } else {
        widgets.window.set_visible(false);
    }

    widgets.window
}

/// Arranca el único hilo worker de I/O que procesa operaciones de disco de forma serializada (FIFO).
fn spawn_io_worker(
    io_rx: Receiver<IoJob>,
    ui_tx: Sender<UiMessage>,
    sync_tracker: Arc<Mutex<SyncTracker>>,
) {
    let builder = thread::Builder::new().name("notespdy-io".to_string());
    let spawn_res = builder.spawn(move || {
        let mut remapped_paths: HashMap<PathBuf, PathBuf> = HashMap::new();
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
                } => {
                    let result = create_note(&vault_root, &quick_notes_dir, "")
                        .inspect(|note| {
                            record_saved_hash(&sync_tracker, &note.path, note.content_hash);
                        })
                        .map_err(|err| err.to_string());
                    let _ = ui_tx.send_blocking(UiMessage::NoteCreated { result });
                }
                IoJob::SaveNote {
                    mut note,
                    index_root,
                } => {
                    // Seguir la cadena de renombres locales para evitar duplicados ` (2).md`.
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

                    // Pre-registrar `renamed_from` ANTES de tocar el disco para evitar carrera con inotify.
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

fn create_font_css_provider() -> gtk4::CssProvider {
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

fn apply_editor_font(provider: &gtk4::CssProvider, font_family: &str, font_size: u32) {
    let size = font_size.clamp(10, 32);
    let trimmed = font_family.trim();
    let family_rule = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("system") {
        "sans-serif".to_string()
    } else if trimmed.eq_ignore_ascii_case("monospace") {
        "monospace".to_string()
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
        format!("\"{escaped}\", \"Hack Nerd Font\", \"Hack\", monospace")
    };

    let css = format!(
        "textview.notespdy-editor, textview.notespdy-editor text {{ font-family: {family_rule}; font-size: {size}px; }}"
    );
    provider.load_from_string(&css);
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

    let dashboard_topbar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    dashboard_topbar.add_css_class("notespdy-topbar");

    let search_entry = gtk4::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Buscar notas... (Ctrl+F)"));
    search_entry.set_hexpand(true);
    search_entry.add_css_class("notespdy-search");

    let filter_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);

    let filter_all = gtk4::ToggleButton::with_label("Todas");
    filter_all.set_active(true);
    filter_all.add_css_class("notespdy-pill-btn");

    let filter_pinned = gtk4::ToggleButton::with_label("Fijadas");
    filter_pinned.set_group(Some(&filter_all));
    filter_pinned.add_css_class("notespdy-pill-btn");

    let filter_recent = gtk4::ToggleButton::with_label("Recientes");
    filter_recent.set_group(Some(&filter_all));
    filter_recent.add_css_class("notespdy-pill-btn");

    filter_box.append(&filter_all);
    filter_box.append(&filter_pinned);
    filter_box.append(&filter_recent);

    let settings_btn = gtk4::Button::from_icon_name("emblem-system-symbolic");
    settings_btn.set_tooltip_text(Some("Ajustes"));
    settings_btn.add_css_class("notespdy-icon-btn");

    let new_note_btn = gtk4::Button::with_label("+");
    new_note_btn.set_tooltip_text(Some("Nueva nota (Ctrl+N)"));
    new_note_btn.add_css_class("notespdy-add-btn");

    let close_btn = gtk4::Button::from_icon_name("window-close-symbolic");
    close_btn.set_tooltip_text(Some("Ocultar (Esc / Ctrl+W)"));
    close_btn.add_css_class("notespdy-icon-btn");

    dashboard_topbar.append(&search_entry);
    dashboard_topbar.append(&filter_box);
    dashboard_topbar.append(&settings_btn);
    dashboard_topbar.append(&new_note_btn);
    dashboard_topbar.append(&close_btn);

    let dashboard_header_handle = gtk4::WindowHandle::new();
    dashboard_header_handle.set_child(Some(&dashboard_topbar));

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

    let pin_button = gtk4::ToggleButton::with_label("Fijar");
    pin_button.set_tooltip_text(Some("Fijar nota en la parte superior"));
    pin_button.add_css_class("notespdy-header-btn");

    let delete_button = gtk4::Button::with_label("Eliminar");
    delete_button.set_tooltip_text(Some("Eliminar nota permanentemente"));
    delete_button.add_css_class("notespdy-header-btn");

    editor_topbar.append(&editor_back_btn);
    editor_topbar.append(&title_entry);
    editor_topbar.append(&status_label);
    editor_topbar.append(&pin_button);
    editor_topbar.append(&delete_button);

    let editor_header_handle = gtk4::WindowHandle::new();
    editor_header_handle.set_child(Some(&editor_topbar));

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
    source_view.set_top_margin(18);
    source_view.set_bottom_margin(24);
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

    let settings_body = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
    settings_body.set_margin_top(20);
    settings_body.set_margin_bottom(20);
    settings_body.set_margin_start(24);
    settings_body.set_margin_end(24);

    // Sección Vault
    let vault_card = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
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
    let font_card = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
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

    settings_body.append(&vault_card);
    settings_body.append(&font_card);

    settings_root.append(&settings_header_handle);
    settings_root.append(&settings_body);

    // --- Stack principal animado ---
    let main_stack = gtk4::Stack::new();
    main_stack.set_transition_type(gtk4::StackTransitionType::SlideLeftRight);
    main_stack.set_transition_duration(180);
    main_stack.add_css_class("notespdy-root");
    main_stack.add_named(&onboarding_handle, Some("onboarding"));
    main_stack.add_named(&dashboard_root, Some("dashboard"));
    main_stack.add_named(&editor_root, Some("editor"));
    main_stack.add_named(&settings_root, Some("settings"));

    window.set_child(Some(&main_stack));

    UiWidgets {
        window,
        main_stack,
        onboarding_status,
        onboarding_pick_btn,
        search_entry,
        filter_all,
        filter_pinned,
        filter_recent,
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
        source_view,
        source_buffer,
        settings_back_btn,
        settings_vault_label,
        change_vault_btn,
        font_system_btn,
        font_hack_btn,
        font_mono_btn,
        font_css_provider,
    }
}

fn create_markdown_buffer() -> sourceview5::Buffer {
    let buffer = sourceview5::Buffer::new(None);
    let lang_manager = sourceview5::LanguageManager::default();
    if let Some(markdown_lang) = lang_manager.language("markdown") {
        buffer.set_language(Some(&markdown_lang));
        buffer.set_highlight_syntax(true);
    } else {
        tracing::warn!("GtkSourceView markdown language definition not found");
    }

    let scheme_manager = sourceview5::StyleSchemeManager::default();
    for scheme_id in STYLE_SCHEMES {
        if let Some(scheme) = scheme_manager.scheme(scheme_id) {
            buffer.set_style_scheme(Some(&scheme));
            tracing::debug!(scheme = scheme_id, "Applied GtkSourceView dark style scheme");
            break;
        }
    }

    buffer
}

fn wire_events(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    // Atajos de teclado globales (Capture phase)
    let key_controller = gtk4::EventControllerKey::new();
    key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        key_controller.connect_key_pressed(move |_, key, _, modifiers| {
            if key == gdk::Key::Escape {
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
                        if w.window.is_visible() {
                            flush_pending_autosave(&state);
                            w.window.set_visible(false);
                        }
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::n | gdk::Key::N => {
                        trigger_create_note(&w, &state);
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::f | gdk::Key::F => {
                        if w.main_stack.visible_child_name().as_deref() == Some("editor") {
                            flush_pending_autosave(&state);
                            reset_delete_confirmation(&w, &state);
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

    // Ocultar al cerrar con el gestor de ventanas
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

    // Búsqueda en tiempo real en Dashboard
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.search_entry.connect_search_changed(move |entry| {
            state.borrow_mut().query = entry.text().to_string();
            refresh_dashboard_cards(&w, &state);
        });
    }

    // Filtros: Todas / Fijadas / Recientes
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.filter_all.connect_toggled(move |btn| {
            if btn.is_active() {
                state.borrow_mut().filter = NoteFilter::All;
                refresh_dashboard_cards(&w, &state);
            }
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.filter_pinned.connect_toggled(move |btn| {
            if btn.is_active() {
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
                state.borrow_mut().filter = NoteFilter::Recent;
                refresh_dashboard_cards(&w, &state);
            }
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
        let state = Rc::clone(state);
        widgets.new_note_btn.connect_clicked(move |_| {
            trigger_create_note(&w, &state);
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

    // Botón fijar nota
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.pin_button.connect_toggled(move |btn| {
            if state.borrow().suppress_updates {
                return;
            }
            let pinned = btn.is_active();
            btn.set_label(if pinned { "Fijada" } else { "Fijar" });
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

    // Botón eliminar con confirmación inline en 2 clics
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.delete_button.connect_clicked(move |_| {
            handle_delete_button_clicked(&w, &state);
        });
    }

    // Onboarding y cambio de vault en Ajustes
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.onboarding_pick_btn.connect_clicked(move |_| {
            open_vault_chooser(&w, &state);
        });
    }
    {
        let w = widgets.clone();
        let state = Rc::clone(state);
        widgets.change_vault_btn.connect_clicked(move |_| {
            open_vault_chooser(&w, &state);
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
}

fn return_to_dashboard(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    flush_pending_autosave(state);
    reset_delete_confirmation(widgets, state);
    refresh_dashboard_cards(widgets, state);
    widgets.main_stack.set_visible_child_name("dashboard");
}

fn handle_delete_button_clicked(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    let is_armed = state.borrow().delete_armed;
    if !is_armed {
        arm_delete_confirmation(widgets, state);
        return;
    }

    reset_delete_confirmation(widgets, state);

    let target_path = {
        let mut st = state.borrow_mut();
        if let Some(timer) = st.autosave_timer.take() {
            timer.remove();
        }
        st.active_note.take().map(|n| n.path)
    };

    let Some(path) = target_path else {
        return;
    };

    if let Some(index) = state.borrow_mut().index.as_mut() {
        index.remove_path(&path);
    }

    enqueue_io(state, IoJob::DeleteNote { path });
    refresh_dashboard_cards(widgets, state);
    widgets.main_stack.set_visible_child_name("dashboard");
}

fn arm_delete_confirmation(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    {
        let mut st = state.borrow_mut();
        if let Some(prev) = st.delete_reset_timer.take() {
            prev.remove();
        }
        st.delete_armed = true;
    }

    widgets.delete_button.set_label("¿Eliminar?");
    widgets.delete_button.add_css_class("notespdy-danger-confirm");

    let w = widgets.clone();
    let state_clone = Rc::clone(state);
    let timer = glib::timeout_add_local_once(
        Duration::from_secs(DELETE_CONFIRM_TIMEOUT_SECS),
        move || {
            state_clone.borrow_mut().delete_reset_timer = None;
            state_clone.borrow_mut().delete_armed = false;
            w.delete_button.set_label("Eliminar");
            w.delete_button.remove_css_class("notespdy-danger-confirm");
        },
    );

    state.borrow_mut().delete_reset_timer = Some(timer);
}

fn reset_delete_confirmation(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    {
        let mut st = state.borrow_mut();
        if let Some(timer) = st.delete_reset_timer.take() {
            timer.remove();
        }
        st.delete_armed = false;
    }
    widgets.delete_button.set_label("Eliminar");
    widgets
        .delete_button
        .remove_css_class("notespdy-danger-confirm");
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

fn spawn_ui_message_loop(
    widgets: UiWidgets,
    state: Rc<RefCell<UiState>>,
    ui_rx: Receiver<UiMessage>,
) {
    glib::MainContext::default().spawn_local(async move {
        while let Ok(msg) = ui_rx.recv().await {
            handle_ui_message(&widgets, &state, msg);
        }
    });
}

fn spawn_watcher_event_loop(
    widgets: UiWidgets,
    state: Rc<RefCell<UiState>>,
    watcher_rx: Receiver<VaultEvent>,
) {
    glib::MainContext::default().spawn_local(async move {
        while let Ok(event) = watcher_rx.recv().await {
            handle_vault_event(&widgets, &state, event);
        }
    });
}

fn spawn_ipc_loop(
    widgets: UiWidgets,
    state: Rc<RefCell<UiState>>,
    ipc_rx: Receiver<IpcCommand>,
) {
    glib::MainContext::default().spawn_local(async move {
        while let Ok(cmd) = ipc_rx.recv().await {
            match cmd {
                IpcCommand::ToggleModal => {
                    if widgets.window.is_visible() {
                        flush_pending_autosave(&state);
                        widgets.window.set_visible(false);
                    } else {
                        widgets.window.present();
                    }
                }
                IpcCommand::ShowModal => {
                    if !widgets.window.is_visible() {
                        widgets.window.present();
                    }
                }
                IpcCommand::HideModal => {
                    if widgets.window.is_visible() {
                        flush_pending_autosave(&state);
                        widgets.window.set_visible(false);
                    }
                }
                IpcCommand::Ping => {
                    tracing::debug!("Received IPC Ping in UI loop");
                }
            }
        }
    });
}

fn handle_ui_message(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>, msg: UiMessage) {
    match msg {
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
        UiMessage::NoteCreated { result } => match result {
            Ok(note) => {
                {
                    let mut st = state.borrow_mut();
                    record_saved_hash(&st.sync_tracker, &note.path, note.content_hash);
                    if let Some(index) = st.index.as_mut() {
                        index.insert(note.clone());
                    }
                }
                refresh_dashboard_cards(widgets, state);
                open_note_in_editor(widgets, state, note, true);
                set_status(widgets, "Guardado", StatusKind::Normal);
            }
            Err(err) => {
                tracing::error!(error = %err, "Failed to create quick note");
                let msg = format!("Error: {err}");
                set_status_with_tooltip(widgets, &msg, Some(&msg), StatusKind::Error);
            }
        },
        UiMessage::NoteSaved {
            old_path,
            path,
            result,
        } => match result {
            Ok((saved_note, changed)) => {
                let should_mark_saved = {
                    let mut st = state.borrow_mut();
                    record_saved_hash(&st.sync_tracker, &saved_note.path, saved_note.content_hash);
                    if let Some(index) = st.index.as_mut() {
                        if let Some(ref old_p) = old_path {
                            index.rename_entry(old_p, saved_note.clone());
                        } else {
                            index.insert(saved_note.clone());
                        }
                    }
                    if let Some(active) = st.active_note.as_mut() {
                        let matches_active = active.path == path
                            || old_path.as_ref().map(|p| p == &active.path).unwrap_or(false);
                        if matches_active {
                            active.path = saved_note.path.clone();
                            active.rel_path = saved_note.rel_path.clone();
                            active.content_hash = saved_note.content_hash;
                            active.meta.updated = saved_note.meta.updated;
                            active.has_frontmatter = saved_note.has_frontmatter;
                        }
                    }
                    st.autosave_timer.is_none()
                };

                if should_mark_saved {
                    set_status(widgets, "Guardado", StatusKind::Normal);
                }
                if changed || old_path.is_some() {
                    refresh_dashboard_cards(widgets, state);
                }
            }
            Err(err) => {
                tracing::error!(path = %path.display(), error = %err, "Failed to save note");
                let msg = format!("Error: {err}");
                set_status_with_tooltip(widgets, &msg, Some(&msg), StatusKind::Error);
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
                // Re-escanear para reflejar estado real del disco si el borrado falló.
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
                                ExternalUpdateAction::Updated { reload_editor }
                            }
                        } else {
                            // Correlacionar posible renombre externo (p. ej. desde Obsidian).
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

                                if let Some(active) = st.active_note.as_mut()
                                    && active.path == old_p
                                {
                                    let reload_editor = st.autosave_timer.is_none();
                                    if !reload_editor {
                                        active.path = note.path.clone();
                                        active.rel_path = note.rel_path.clone();
                                    }
                                    ExternalUpdateAction::Updated { reload_editor }
                                } else {
                                    ExternalUpdateAction::Updated {
                                        reload_editor: false,
                                    }
                                }
                            } else {
                                index.insert(note.clone());
                                ExternalUpdateAction::Updated {
                                    reload_editor: false,
                                }
                            }
                        }
                    } else {
                        ExternalUpdateAction::Ignore
                    }
                };

                if let ExternalUpdateAction::Updated { reload_editor } = action {
                    refresh_dashboard_cards(widgets, state);
                    if reload_editor {
                        load_note_into_editor_widgets(widgets, state, note, false);
                        set_status(widgets, "Actualizado", StatusKind::Normal);
                    }
                }
            }
            Ok(None) => {
                handle_removed_path(widgets, state, &path);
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
    Updated { reload_editor: bool },
}

fn handle_vault_event(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>, event: VaultEvent) {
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
            handle_removed_path(widgets, state, &path);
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

fn handle_removed_path(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>, path: &Path) {
    let was_internal = {
        let st = state.borrow();
        let mut tracker = lock_tracker(&st.sync_tracker);
        tracker.renamed_from.remove(path) || tracker.deleted_paths.remove(path)
    };
    if was_internal {
        return;
    }

    let was_active = {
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
        is_active
    };

    refresh_dashboard_cards(widgets, state);

    if was_active {
        reset_delete_confirmation(widgets, state);
        widgets.main_stack.set_visible_child_name("dashboard");
    }
}

fn prune_recent_removed(map: &mut HashMap<u64, (PathBuf, Instant)>) {
    let cutoff = Duration::from_secs(RENAME_CORRELATION_WINDOW_SECS);
    map.retain(|_, (_, ts)| ts.elapsed() <= cutoff);
}

fn activate_vault(
    widgets: &UiWidgets,
    state: &Rc<RefCell<UiState>>,
    vault_root: PathBuf,
) {
    flush_pending_autosave(state);
    reset_delete_confirmation(widgets, state);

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

fn trigger_create_note(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    flush_pending_autosave(state);
    reset_delete_confirmation(widgets, state);

    let (vault_root, quick_notes_dir) = {
        let st = state.borrow();
        (st.active_vault.clone(), st.config.quick_notes_dir.clone())
    };

    let Some(vault_root) = vault_root else {
        open_vault_chooser(widgets, state);
        return;
    };

    set_status(widgets, "Creando...", StatusKind::Saving);
    enqueue_io(
        state,
        IoJob::CreateNote {
            vault_root,
            quick_notes_dir,
        },
    );
}

fn open_vault_chooser(widgets: &UiWidgets, state: &Rc<RefCell<UiState>>) {
    let dialog = gtk4::FileDialog::builder()
        .title("Seleccionar vault de Obsidian")
        .modal(true)
        .build();

    if let Some(current_vault) = state.borrow().active_vault.clone() {
        let folder = gio::File::for_path(current_vault);
        dialog.set_initial_folder(Some(&folder));
    }

    let widgets_clone = widgets.clone();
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
                    activate_vault(&widgets_clone, &state_clone, path);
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
    let cards_data: Vec<(NoteSummary, String)> = {
        let st = state.borrow();
        let Some(index) = st.index.as_ref() else {
            return;
        };
        index
            .list_filtered(&st.query, &st.filter)
            .into_iter()
            .map(|summary| {
                let preview = index
                    .get(&summary.path)
                    .map(|n| build_card_preview(&n.body))
                    .unwrap_or_else(|| summary.snippet.clone());
                (summary, preview)
            })
            .collect()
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
        let card = build_note_card(widgets, state, &summary, &preview);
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
) -> gtk4::Button {
    let card = gtk4::Button::new();
    card.add_css_class("notespdy-card");

    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    content.set_hexpand(true);
    content.set_vexpand(true);

    // Fila superior: título + badge sobrio "FIJADA"
    let header_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let title_label = gtk4::Label::new(Some(&summary.title));
    title_label.set_xalign(0.0);
    title_label.set_hexpand(true);
    title_label.set_ellipsize(pango::EllipsizeMode::End);
    title_label.add_css_class("notespdy-card-title");
    header_row.append(&title_label);

    if summary.pinned {
        let pin_tag = gtk4::Label::new(Some("FIJADA"));
        pin_tag.add_css_class("notespdy-pin-tag");
        header_row.append(&pin_tag);
    }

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

    // Fecha de última modificación
    let date_text = summary
        .updated
        .map(|dt| dt.format("%d %b · %H:%M").to_string())
        .unwrap_or_else(|| "Sin fecha".to_string());
    let date_label = gtk4::Label::new(Some(&date_text));
    date_label.set_xalign(0.0);
    date_label.add_css_class("notespdy-card-date");

    content.append(&header_row);
    content.append(&preview_label);
    content.append(&date_label);

    card.set_child(Some(&content));

    let note_path = summary.path.clone();
    let w = widgets.clone();
    let st = Rc::clone(state);
    card.connect_clicked(move |_| {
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

    card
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
    reset_delete_confirmation(widgets, state);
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
    widgets
        .pin_button
        .set_label(if pinned { "Fijada" } else { "Fijar" });
    widgets.source_buffer.set_text(&body);
    set_status(widgets, "Guardado", StatusKind::Normal);

    {
        let mut st = state.borrow_mut();
        st.active_note = Some(note);
        st.suppress_updates = false;
    }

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
enum StatusKind {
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

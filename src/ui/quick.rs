//! Panel lateral compacto de Notas Rápidas (`--quick`) sobre `gtk4-layer-shell` (`KeyboardMode::OnDemand`).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk4::gdk;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use gtk4_layer_shell::LayerShell;
use sourceview5::prelude::*;

use crate::config::Config;
use crate::core::{Note, NoteFilter};
use crate::hyprland::{DesktopApp, HyprContext, resolve_app_meta_from};
use crate::ui::modal::{
    StatusKind, UiState, UiWidgets, build_app_icon, create_markdown_buffer,
    dispatch_save_quick_note, expand_quick_to_modal, flush_quick_autosave,
    trigger_create_quick_note,
};

const QUICK_WIDTH: i32 = 380;
const QUICK_HEIGHT: i32 = 460;

/// Referencias a los widgets GTK4 del panel lateral de Notas Rápidas.
#[derive(Clone)]
pub(crate) struct QuickWidgets {
    pub(crate) window: gtk4::ApplicationWindow,
    pub(crate) note_selector_btn: gtk4::MenuButton,
    pub(crate) note_selector_popover: gtk4::Popover,
    pub(crate) note_selector_list: gtk4::Box,
    pub(crate) active_app_badge: gtk4::Box,
    pub(crate) active_app_icon_slot: gtk4::Box,
    pub(crate) new_btn: gtk4::Button,
    pub(crate) pin_btn: gtk4::ToggleButton,
    pub(crate) expand_btn: gtk4::Button,
    pub(crate) close_btn: gtk4::Button,
    pub(crate) content_stack: gtk4::Stack,
    pub(crate) empty_new_btn: gtk4::Button,
    pub(crate) title_entry: gtk4::Entry,
    pub(crate) status_label: gtk4::Label,
    pub(crate) source_view: sourceview5::View,
    pub(crate) source_buffer: sourceview5::Buffer,
}

/// Construye la ventana del panel lateral `--quick` (380×460, anclada al borde derecho con `OnDemand`).
pub(crate) fn create_quick_widgets(app: &gtk4::Application, config: &Config) -> QuickWidgets {
    let window = gtk4::ApplicationWindow::builder()
        .application(app)
        .title("NoteSpdy Quick")
        .default_width(QUICK_WIDTH)
        .default_height(QUICK_HEIGHT)
        .resizable(false)
        .hide_on_close(true)
        .decorated(false)
        .build();
    window.set_size_request(QUICK_WIDTH, QUICK_HEIGHT);
    window.add_css_class("notespdy-quick-window");

    // Configurar gtk4-layer-shell ANTES de realizar/presentar la ventana.
    // IMPORTANTE: usar siempre KeyboardMode::OnDemand (nunca Exclusive).
    if gtk4_layer_shell::is_supported() {
        window.init_layer_shell();
        window.set_layer(gtk4_layer_shell::Layer::Overlay);
        window.set_keyboard_mode(gtk4_layer_shell::KeyboardMode::OnDemand);
        window.set_namespace(Some("notespdy-quick"));
        window.set_anchor(gtk4_layer_shell::Edge::Right, true);
        window.set_anchor(gtk4_layer_shell::Edge::Top, false);
        window.set_anchor(gtk4_layer_shell::Edge::Bottom, false);
        window.set_anchor(gtk4_layer_shell::Edge::Left, false);
        window.set_margin(
            gtk4_layer_shell::Edge::Right,
            config.quick_right_margin.max(0),
        );
        tracing::debug!(
            margin_right = config.quick_right_margin.max(0),
            "Initialized Quick Panel on Wayland layer-shell Overlay (OnDemand, Edge::Right)"
        );
    } else {
        tracing::debug!("Wayland layer-shell not supported; Quick Panel falling back to standard floating window");
    }

    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    root.set_hexpand(true);
    root.set_vexpand(true);

    // --- Cabecera compacta ---
    let topbar = gtk4::Box::new(gtk4::Orientation::Horizontal, 5);
    topbar.add_css_class("notespdy-quick-topbar");

    let note_selector_list = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    let selector_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .propagate_natural_height(true)
        .max_content_height(240)
        .min_content_width(220)
        .child(&note_selector_list)
        .build();

    let note_selector_popover = gtk4::Popover::new();
    note_selector_popover.set_has_arrow(false);
    note_selector_popover.set_child(Some(&selector_scroll));
    note_selector_popover.add_css_class("notespdy-popover");

    let note_selector_btn = gtk4::MenuButton::new();
    note_selector_btn.set_label("Notas");
    note_selector_btn.set_hexpand(true);
    note_selector_btn.set_tooltip_text(Some("Cambiar de nota rápida"));
    note_selector_btn.set_popover(Some(&note_selector_popover));
    note_selector_btn.add_css_class("notespdy-menu-pill");

    let active_app_badge = gtk4::Box::new(gtk4::Orientation::Horizontal, 5);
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

    let new_btn = gtk4::Button::with_label("+");
    new_btn.set_tooltip_text(Some("Nueva nota rápida (Ctrl+N)"));
    new_btn.add_css_class("notespdy-add-btn");

    let pin_btn = gtk4::ToggleButton::new();
    pin_btn.set_icon_name("view-pin-symbolic");
    pin_btn.set_tooltip_text(Some("Fijar nota"));
    pin_btn.add_css_class("notespdy-icon-btn");

    let expand_btn = gtk4::Button::from_icon_name("view-fullscreen-symbolic");
    expand_btn.set_tooltip_text(Some("Abrir en vista completa"));
    expand_btn.add_css_class("notespdy-icon-btn");

    let close_btn = gtk4::Button::from_icon_name("window-close-symbolic");
    close_btn.set_tooltip_text(Some("Ocultar (Esc / Ctrl+W)"));
    close_btn.add_css_class("notespdy-icon-btn");

    topbar.append(&note_selector_btn);
    topbar.append(&active_app_badge);
    topbar.append(&new_btn);
    topbar.append(&pin_btn);
    topbar.append(&expand_btn);
    topbar.append(&close_btn);

    let header_handle = gtk4::WindowHandle::new();
    header_handle.set_child(Some(&topbar));

    // --- Vista Editor rápido ---
    let editor_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    editor_box.set_hexpand(true);
    editor_box.set_vexpand(true);

    let title_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    title_row.add_css_class("notespdy-quick-title-row");

    let title_entry = gtk4::Entry::new();
    title_entry.set_placeholder_text(Some("Título de la nota"));
    title_entry.set_hexpand(true);
    title_entry.add_css_class("notespdy-title-entry");

    let status_label = gtk4::Label::new(Some(""));
    status_label.set_ellipsize(pango::EllipsizeMode::End);
    status_label.set_max_width_chars(16);
    status_label.add_css_class("notespdy-status-label");

    title_row.append(&title_entry);
    title_row.append(&status_label);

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
    source_view.set_top_margin(12);
    source_view.set_bottom_margin(16);
    source_view.set_left_margin(14);
    source_view.set_right_margin(14);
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

    editor_box.append(&title_row);
    editor_box.append(&editor_scroll);

    // --- Vista Estado Vacío ---
    let empty_box = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    empty_box.set_halign(gtk4::Align::Center);
    empty_box.set_valign(gtk4::Align::Center);

    let empty_title = gtk4::Label::new(Some("Sin notas rápidas"));
    empty_title.add_css_class("notespdy-empty-title");

    let empty_desc = gtk4::Label::new(Some("Crea una nota rápida para empezar a escribir."));
    empty_desc.add_css_class("notespdy-empty-desc");

    let empty_new_btn = gtk4::Button::with_label("Nueva nota rápida");
    empty_new_btn.set_halign(gtk4::Align::Center);
    empty_new_btn.add_css_class("notespdy-primary-btn");

    empty_box.append(&empty_title);
    empty_box.append(&empty_desc);
    empty_box.append(&empty_new_btn);

    let content_stack = gtk4::Stack::new();
    content_stack.set_transition_type(gtk4::StackTransitionType::Crossfade);
    content_stack.set_transition_duration(120);
    content_stack.add_named(&editor_box, Some("editor"));
    content_stack.add_named(&empty_box, Some("empty"));
    content_stack.set_visible_child_name("empty");

    root.append(&header_handle);
    root.append(&content_stack);
    window.set_child(Some(&root));

    QuickWidgets {
        window,
        note_selector_btn,
        note_selector_popover,
        note_selector_list,
        active_app_badge,
        active_app_icon_slot,
        new_btn,
        pin_btn,
        expand_btn,
        close_btn,
        content_stack,
        empty_new_btn,
        title_entry,
        status_label,
        source_view,
        source_buffer,
    }
}

/// Conecta todos los eventos del panel lateral `--quick` sobre el estado compartido del daemon.
pub(crate) fn wire_quick_events(
    quick: &QuickWidgets,
    modal: &UiWidgets,
    state: &Rc<RefCell<UiState>>,
) {
    // Atajos de teclado (Capture phase): Esc, Ctrl+W, Ctrl+N
    let key_controller = gtk4::EventControllerKey::new();
    key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let q = quick.clone();
        let m = modal.clone();
        let st = Rc::clone(state);
        key_controller.connect_key_pressed(move |_, key, _, modifiers| {
            if key == gdk::Key::Escape {
                if q.note_selector_popover.is_visible() {
                    q.note_selector_popover.popdown();
                } else {
                    hide_quick_cleanly(&q, &st);
                }
                return glib::Propagation::Stop;
            }

            if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
                match key {
                    gdk::Key::w | gdk::Key::W => {
                        if q.note_selector_popover.is_visible() {
                            q.note_selector_popover.popdown();
                        }
                        hide_quick_cleanly(&q, &st);
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::n | gdk::Key::N => {
                        if q.note_selector_popover.is_visible() {
                            q.note_selector_popover.popdown();
                        }
                        trigger_create_quick_note(&q, &m, &st);
                        return glib::Propagation::Stop;
                    }
                    _ => {}
                }
            }

            glib::Propagation::Proceed
        });
    }
    quick.window.add_controller(key_controller);

    // Ocultar al cerrar con gestor de ventanas sin destruir la ventana
    {
        let q = quick.clone();
        let st = Rc::clone(state);
        quick.window.connect_close_request(move |_| {
            hide_quick_cleanly(&q, &st);
            glib::Propagation::Stop
        });
    }

    // Repoblar selector desplegable de notas al abrirlo
    {
        let q = quick.clone();
        let st = Rc::clone(state);
        quick.note_selector_popover.connect_show(move |_| {
            populate_quick_note_selector(&q, &st);
        });
    }

    // Botón '+' y botón de estado vacío
    {
        let q = quick.clone();
        let m = modal.clone();
        let st = Rc::clone(state);
        quick.new_btn.connect_clicked(move |_| {
            trigger_create_quick_note(&q, &m, &st);
        });
    }
    {
        let q = quick.clone();
        let m = modal.clone();
        let st = Rc::clone(state);
        quick.empty_new_btn.connect_clicked(move |_| {
            trigger_create_quick_note(&q, &m, &st);
        });
    }

    // Botón Pin en quick
    {
        let q = quick.clone();
        let st = Rc::clone(state);
        quick.pin_btn.connect_toggled(move |btn| {
            if st.borrow().quick_suppress_updates {
                return;
            }
            let pinned = btn.is_active();
            btn.set_tooltip_text(Some(if pinned {
                "Desfijar nota"
            } else {
                "Fijar nota"
            }));
            let updated = {
                let mut guard = st.borrow_mut();
                if let Some(note) = guard.quick_note.as_mut() {
                    note.meta.notespdy_pinned = pinned;
                    note.has_frontmatter = true;
                    true
                } else {
                    false
                }
            };
            if updated {
                schedule_quick_autosave(&q, &st);
            }
        });
    }

    // Botón Expandir al Modal completo
    {
        let q = quick.clone();
        let m = modal.clone();
        let st = Rc::clone(state);
        quick.expand_btn.connect_clicked(move |_| {
            expand_quick_to_modal(&q, &m, &st);
        });
    }

    // Botón '×' ocultar quick
    {
        let q = quick.clone();
        let st = Rc::clone(state);
        quick.close_btn.connect_clicked(move |_| {
            hide_quick_cleanly(&q, &st);
        });
    }

    // Edición de cuerpo en quick -> autoguardado debounced
    {
        let q = quick.clone();
        let st = Rc::clone(state);
        quick.source_buffer.connect_changed(move |buffer| {
            if st.borrow().quick_suppress_updates {
                return;
            }
            let (start, end) = buffer.bounds();
            let text = buffer.text(&start, &end, false).to_string();
            let updated = {
                let mut guard = st.borrow_mut();
                if let Some(note) = guard.quick_note.as_mut() {
                    note.body = text;
                    true
                } else {
                    false
                }
            };
            if updated {
                schedule_quick_autosave(&q, &st);
            }
        });
    }

    // Edición de título en quick -> debounce + flush al Enter y al perder foco
    {
        let q = quick.clone();
        let st = Rc::clone(state);
        quick.title_entry.connect_changed(move |entry| {
            if st.borrow().quick_suppress_updates {
                return;
            }
            let text = entry.text().to_string();
            let updated = {
                let mut guard = st.borrow_mut();
                if let Some(note) = guard.quick_note.as_mut() {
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
                schedule_quick_autosave(&q, &st);
            }
        });
    }
    {
        let q = quick.clone();
        let st = Rc::clone(state);
        quick.title_entry.connect_activate(move |_| {
            flush_quick_autosave(&st);
            q.source_view.grab_focus();
        });
    }
    {
        let focus_ctrl = gtk4::EventControllerFocus::new();
        let st = Rc::clone(state);
        focus_ctrl.connect_leave(move |_| {
            flush_quick_autosave(&st);
        });
        quick.title_entry.add_controller(focus_ctrl);
    }
}

pub(crate) fn hide_quick_cleanly(quick: &QuickWidgets, state: &Rc<RefCell<UiState>>) {
    flush_quick_autosave(state);
    quick.note_selector_popover.popdown();
    if quick.window.is_visible() {
        quick.window.set_visible(false);
    }
}

pub(crate) fn populate_quick_note_selector(quick: &QuickWidgets, state: &Rc<RefCell<UiState>>) {
    while let Some(child) = quick.note_selector_list.first_child() {
        quick.note_selector_list.remove(&child);
    }

    let summaries = {
        let st = state.borrow();
        st.index
            .as_ref()
            .map(|idx| idx.list_filtered_with_context("", &NoteFilter::All, &st.hypr_context))
            .unwrap_or_default()
    };

    if summaries.is_empty() {
        let empty = gtk4::Label::new(Some("Sin notas en el vault"));
        empty.set_xalign(0.0);
        empty.set_margin_start(8);
        empty.set_margin_top(4);
        empty.set_margin_bottom(4);
        empty.add_css_class("notespdy-popover-sub");
        quick.note_selector_list.append(&empty);
        return;
    }

    for summary in summaries {
        let btn = gtk4::Button::new();
        btn.add_css_class("notespdy-popover-item");

        let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let title_lbl = gtk4::Label::new(Some(&summary.title));
        title_lbl.set_xalign(0.0);
        title_lbl.set_hexpand(true);
        title_lbl.set_ellipsize(pango::EllipsizeMode::End);
        hbox.append(&title_lbl);

        if summary.pinned {
            let pin_lbl = gtk4::Label::new(Some("FIJADA"));
            pin_lbl.add_css_class("notespdy-pin-tag");
            hbox.append(&pin_lbl);
        }

        btn.set_child(Some(&hbox));

        let q = quick.clone();
        let st = Rc::clone(state);
        let note_path = summary.path.clone();
        btn.connect_clicked(move |_| {
            q.note_selector_popover.popdown();
            flush_quick_autosave(&st);
            let note_opt = st
                .borrow()
                .index
                .as_ref()
                .and_then(|idx| idx.get(&note_path))
                .cloned();
            if let Some(note) = note_opt {
                load_note_into_quick(&q, &st, note, true);
            }
        });

        quick.note_selector_list.append(&btn);
    }
}

pub(crate) fn load_note_into_quick(
    quick: &QuickWidgets,
    state: &Rc<RefCell<UiState>>,
    note: Note,
    focus_editor: bool,
) {
    let display_title = note.display_title();
    let pinned = note.meta.notespdy_pinned;
    let body = note.body.clone();

    state.borrow_mut().quick_suppress_updates = true;

    quick.note_selector_btn.set_label(&truncate_selector_label(&display_title));
    quick.title_entry.set_text(&display_title);
    quick.pin_btn.set_sensitive(true);
    quick.pin_btn.set_active(pinned);
    quick.pin_btn.set_tooltip_text(Some(if pinned {
        "Desfijar nota"
    } else {
        "Fijar nota"
    }));
    quick.source_buffer.set_text(&body);
    quick.content_stack.set_visible_child_name("editor");
    set_quick_status(quick, "Guardado", StatusKind::Normal);

    {
        let mut st = state.borrow_mut();
        st.quick_note = Some(note);
        st.quick_suppress_updates = false;
    }

    if focus_editor {
        quick.source_view.grab_focus();
    }
}

pub(crate) fn clear_quick_editor(quick: &QuickWidgets, state: &Rc<RefCell<UiState>>) {
    state.borrow_mut().quick_suppress_updates = true;
    quick.note_selector_btn.set_label("Notas");
    quick.title_entry.set_text("");
    quick.pin_btn.set_active(false);
    quick.pin_btn.set_sensitive(false);
    quick.source_buffer.set_text("");
    quick.content_stack.set_visible_child_name("empty");
    set_quick_status(quick, "", StatusKind::Normal);
    {
        let mut st = state.borrow_mut();
        st.quick_note = None;
        st.quick_suppress_updates = false;
    }
}

pub(crate) fn ensure_quick_has_note(
    quick: &QuickWidgets,
    state: &Rc<RefCell<UiState>>,
    focus_editor: bool,
) {
    let already_loaded = {
        let st = state.borrow();
        if let Some(ref current) = st.quick_note {
            st.index
                .as_ref()
                .and_then(|idx| idx.get(&current.path))
                .is_some()
        } else {
            false
        }
    };

    if already_loaded {
        if focus_editor {
            quick.source_view.grab_focus();
        }
        return;
    }

    let first_note = {
        let st = state.borrow();
        st.index.as_ref().and_then(|idx| {
            let list = idx.list_filtered_with_context("", &NoteFilter::All, &st.hypr_context);
            list.first().and_then(|s| idx.get(&s.path)).cloned()
        })
    };

    if let Some(note) = first_note {
        load_note_into_quick(quick, state, note, focus_editor);
    } else {
        clear_quick_editor(quick, state);
    }
}

pub(crate) fn update_quick_active_app_indicator(
    quick: &QuickWidgets,
    hypr: &HyprContext,
    installed: &[DesktopApp],
) {
    while let Some(child) = quick.active_app_icon_slot.first_child() {
        quick.active_app_icon_slot.remove(&child);
    }

    if let Some(active_class) = &hypr.active_class {
        let meta = resolve_app_meta_from(active_class, installed);
        let icon = build_app_icon(meta.icon_name.as_deref(), 14);
        quick.active_app_icon_slot.append(&icon);
        quick
            .active_app_badge
            .set_tooltip_text(Some(&meta.display_name));
        quick.active_app_badge.set_visible(true);
    } else {
        quick.active_app_badge.set_visible(false);
    }
}

pub(crate) fn schedule_quick_autosave(quick: &QuickWidgets, state: &Rc<RefCell<UiState>>) {
    let debounce_ms = {
        let mut st = state.borrow_mut();
        if let Some(prev_timer) = st.quick_autosave_timer.take() {
            prev_timer.remove();
        }
        st.config.autosave_debounce_ms
    };

    set_quick_status(quick, "Guardando...", StatusKind::Saving);

    let state_clone = Rc::clone(state);
    let source_id = glib::timeout_add_local_once(Duration::from_millis(debounce_ms), move || {
        state_clone.borrow_mut().quick_autosave_timer = None;
        dispatch_save_quick_note(&state_clone);
    });

    state.borrow_mut().quick_autosave_timer = Some(source_id);
}

pub(crate) fn set_quick_status(quick: &QuickWidgets, text: &str, kind: StatusKind) {
    set_quick_status_with_tooltip(quick, text, None, kind);
}

pub(crate) fn set_quick_status_with_tooltip(
    quick: &QuickWidgets,
    text: &str,
    tooltip: Option<&str>,
    kind: StatusKind,
) {
    quick.status_label.set_text(text);
    quick.status_label.set_tooltip_text(tooltip);
    quick
        .status_label
        .remove_css_class("notespdy-status-saving");
    quick
        .status_label
        .remove_css_class("notespdy-status-error");
    match kind {
        StatusKind::Normal => {}
        StatusKind::Saving => quick.status_label.add_css_class("notespdy-status-saving"),
        StatusKind::Error => quick.status_label.add_css_class("notespdy-status-error"),
    }
}

fn truncate_selector_label(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return "Notas".to_string();
    }
    let count = trimmed.chars().count();
    if count <= 18 {
        trimmed.to_string()
    } else {
        let truncated: String = trimmed.chars().take(17).collect();
        format!("{truncated}…")
    }
}

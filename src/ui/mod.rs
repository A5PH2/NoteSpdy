//! Interfaz nativa GTK4 + GtkSourceView 5 de NoteSpdy.

pub mod modal;
pub mod quick;

use std::cell::RefCell;
use std::ffi::{c_int, c_uint, c_void};

use anyhow::Result;
use async_channel::Receiver;
use gtk4::gdk;
use gtk4::gio;
use gtk4::prelude::*;

use crate::config::Config;
use crate::ipc::IpcCommand;

const SIGINT: c_int = 2;
const SIGTERM: c_int = 15;
const G_PRIORITY_DEFAULT: c_int = 0;
const G_SOURCE_REMOVE: c_int = 0;

const LOGO_PNG: &[u8] = include_bytes!("../../assets/logo.png");

thread_local! {
    static LOGO_TEXTURE: RefCell<Option<Option<gdk::Texture>>> = const { RefCell::new(None) };
}

/// Decodifica y cachea en el hilo principal de GTK el logo embebido `assets/logo.png`.
pub(crate) fn logo_texture() -> Option<gdk::Texture> {
    LOGO_TEXTURE.with(|slot| {
        if let Some(cached) = slot.borrow().as_ref() {
            return cached.clone();
        }
        let bytes = gtk4::glib::Bytes::from_static(LOGO_PNG);
        let decoded = gdk::Texture::from_bytes(&bytes).ok();
        if decoded.is_none() {
            tracing::warn!("Failed to decode embedded assets/logo.png");
        }
        *slot.borrow_mut() = Some(decoded.clone());
        decoded
    })
}

/// Crea un `gtk4::Image` con el logo embebido al tamaño indicado, o `None` si falla la decodificación.
pub(crate) fn build_logo_image(size: i32) -> Option<gtk4::Image> {
    let texture = logo_texture()?;
    let img = gtk4::Image::from_paintable(Some(&texture));
    img.set_pixel_size(size);
    Some(img)
}

unsafe extern "C" {
    fn g_unix_signal_add_full(
        priority: c_int,
        signum: c_int,
        handler: unsafe extern "C" fn(*mut c_void) -> c_int,
        user_data: *mut c_void,
        notify: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> c_uint;
}

unsafe extern "C" fn on_unix_quit_signal(user_data: *mut c_void) -> c_int {
    if user_data.is_null() {
        return G_SOURCE_REMOVE;
    }
    // SAFETY: `user_data` fue creado con `Box::into_raw(Box::new(app))` en `register_unix_quit_signal`
    // y permanece válido hasta que GLib invoque `destroy_boxed_app`.
    let app = unsafe { &*(user_data as *const gtk4::Application) };
    tracing::info!("Received termination signal, quitting NoteSpdy daemon");
    app.quit();
    G_SOURCE_REMOVE
}

unsafe extern "C" fn destroy_boxed_app(user_data: *mut c_void) {
    if !user_data.is_null() {
        // SAFETY: `user_data` proviene de `Box::into_raw(Box::new(app))` y GLib invoca
        // el destructor una única vez al liberar el `GSource`.
        unsafe {
            drop(Box::from_raw(user_data as *mut gtk4::Application));
        }
    }
}

/// Registra un manejador nativo de GLib para señales Unix (`SIGINT`, `SIGTERM`) en el main loop de GTK.
fn register_unix_quit_signal(app: &gtk4::Application, signum: c_int) {
    let boxed = Box::into_raw(Box::new(app.clone())) as *mut c_void;
    // SAFETY: `g_unix_signal_add_full` es parte de libglib-2.0 (linkeada vía gtk4); toma posesión
    // de `boxed` y garantiza invocar `destroy_boxed_app` al finalizar la fuente.
    let source_id = unsafe {
        g_unix_signal_add_full(
            G_PRIORITY_DEFAULT,
            signum,
            on_unix_quit_signal,
            boxed,
            Some(destroy_boxed_app),
        )
    };
    if source_id == 0 {
        tracing::warn!(signum, "Failed to register GLib unix signal handler");
        // SAFETY: Si GLib no registró el source, liberamos el Box inmediatamente.
        unsafe {
            destroy_boxed_app(boxed);
        }
    }
}

/// Arranca la aplicación GTK4 en modo daemon residente y mantiene viva la sesión al ocultar las ventanas.
pub fn run_daemon_ui(
    config: Config,
    ipc_rx: Receiver<IpcCommand>,
    start_visible: bool,
) -> Result<()> {
    // Establecer prgname = "notespdy" sin application_id para que Wayland/Hyprland use
    // app_id/class = "notespdy" limpiamente sin warnings CRITICAL de GLib.
    gtk4::glib::set_prgname(Some("notespdy"));

    let app = gtk4::Application::builder()
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();

    let init_payload = RefCell::new(Some((config, ipc_rx)));
    let hold_guard: RefCell<Option<gio::ApplicationHoldGuard>> = RefCell::new(None);
    let main_window: RefCell<Option<gtk4::ApplicationWindow>> = RefCell::new(None);

    app.connect_activate(move |app| {
        if let Some(window) = main_window.borrow().as_ref() {
            window.present();
            return;
        }

        if let Some((cfg, rx)) = init_payload.borrow_mut().take() {
            let guard = app.hold();
            *hold_guard.borrow_mut() = Some(guard);

            register_unix_quit_signal(app, SIGINT);
            register_unix_quit_signal(app, SIGTERM);

            let window = modal::build_modal_window(app, cfg, rx, start_visible);
            *main_window.borrow_mut() = Some(window);
        }
    });

    // Pasamos argumentos vacíos para que GApplication no intente parsear flags propios de clap.
    let exit_code = app.run_with_args::<&str>(&[]);
    if exit_code != gtk4::glib::ExitCode::SUCCESS {
        tracing::warn!(code = ?exit_code, "GTK application exited with non-zero status");
    }

    Ok(())
}

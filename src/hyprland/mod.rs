//! Integración IPC con Hyprland y escáner de aplicaciones instaladas (.desktop).

pub mod desktop;
pub mod ipc;

pub use desktop::{
    AppMeta, DesktopApp, combine_app_choices, installed_apps_cached, resolve_app_meta,
    resolve_app_meta_from, scan_desktop_dirs,
};
pub use ipc::{AppState, HyprContext};

//! Cliente IPC de solo lectura para Hyprland (`j/activewindow` y `j/clients`).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

const HYPR_IPC_TIMEOUT: Duration = Duration::from_millis(300);

/// Estado contextual de una aplicación en la sesión actual de Hyprland.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppState {
    Active,
    Open { workspaces: Vec<i32> },
    Inactive,
}

/// Instantánea del contexto de ventanas abiertas y ventana enfocada en Hyprland.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HyprContext {
    pub active_class: Option<String>,
    pub open_apps: BTreeMap<String, Vec<i32>>,
    pub open_display_names: BTreeMap<String, String>,
}

impl HyprContext {
    /// Consulta el socket1 de Hyprland (`j/activewindow` y `j/clients`) con timeout corto.
    /// Si Hyprland no está disponible o falla cualquier paso, degrada con elegancia a `HyprContext::default()`.
    pub fn capture() -> Self {
        let Some(socket_path) = resolve_hypr_socket_path() else {
            return Self::default();
        };

        let active_json = query_hypr_socket(&socket_path, "j/activewindow").unwrap_or_default();
        let clients_json = query_hypr_socket(&socket_path, "j/clients").unwrap_or_default();

        Self::from_json_payloads(&active_json, &clients_json)
    }

    /// Parsea los payloads JSON de `j/activewindow` y `j/clients` de forma pura y determinista.
    pub fn from_json_payloads(active_window_json: &str, clients_json: &str) -> Self {
        let mut ctx = Self::default();

        if let Ok(active_val) = serde_json::from_str::<Value>(active_window_json)
            && let Some(class_name) = extract_window_class(&active_val)
        {
            let key = class_name.to_lowercase();
            ctx.open_display_names
                .entry(key)
                .or_insert_with(|| class_name.clone());
            ctx.active_class = Some(class_name);
        }

        if let Ok(Value::Array(clients)) = serde_json::from_str::<Value>(clients_json) {
            for client in clients {
                let Some(class_name) = extract_window_class(&client) else {
                    continue;
                };
                let key = class_name.to_lowercase();
                ctx.open_display_names
                    .entry(key.clone())
                    .or_insert_with(|| class_name);

                let entry = ctx.open_apps.entry(key).or_default();
                if let Some(ws_id) = client
                    .get("workspace")
                    .and_then(|w| w.get("id"))
                    .and_then(Value::as_i64)
                    .and_then(|id| i32::try_from(id).ok())
                    && !entry.contains(&ws_id)
                {
                    entry.push(ws_id);
                }
            }
        }

        for workspaces in ctx.open_apps.values_mut() {
            workspaces.sort_unstable();
            workspaces.dedup();
        }

        ctx
    }

    /// Determina el estado de `app_class` (comparación case-insensitive).
    pub fn state_for(&self, app_class: &str) -> AppState {
        let trimmed = app_class.trim();
        if trimmed.is_empty() {
            return AppState::Inactive;
        }

        if self
            .active_class
            .as_deref()
            .is_some_and(|active| active.eq_ignore_ascii_case(trimmed))
        {
            return AppState::Active;
        }

        let key = trimmed.to_lowercase();
        if let Some(workspaces) = self.open_apps.get(&key) {
            return AppState::Open {
                workspaces: workspaces.clone(),
            };
        }

        AppState::Inactive
    }

    /// Lista deduplicada de clases abiertas (la ventana activa primero, luego orden alfabético).
    pub fn open_classes(&self) -> Vec<String> {
        let mut out = Vec::new();
        let active_key = self.active_class.as_ref().map(|c| c.to_lowercase());

        if let Some(active) = &self.active_class {
            out.push(active.clone());
        }

        for key in self.open_apps.keys() {
            if active_key.as_deref() == Some(key.as_str()) {
                continue;
            }
            let display = self
                .open_display_names
                .get(key)
                .cloned()
                .unwrap_or_else(|| key.clone());
            out.push(display);
        }

        out
    }
}

fn extract_window_class(val: &Value) -> Option<String> {
    let raw = val
        .get("class")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            val.get("initialClass")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })?;

    if raw.eq_ignore_ascii_case("notespdy") {
        return None;
    }

    Some(raw.to_string())
}

fn resolve_hypr_socket_path() -> Option<PathBuf> {
    let sig = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    if sig.is_empty() {
        return None;
    }

    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR")
        && !runtime_dir.is_empty()
    {
        let candidate = PathBuf::from(runtime_dir)
            .join("hypr")
            .join(&sig)
            .join(".socket.sock");
        if candidate.exists() {
            return Some(candidate);
        }
    }

    let fallback = PathBuf::from("/tmp/hypr").join(sig).join(".socket.sock");
    if fallback.exists() {
        return Some(fallback);
    }

    None
}

fn query_hypr_socket(socket_path: &Path, command: &str) -> Option<String> {
    let mut stream = UnixStream::connect(socket_path).ok()?;
    let _ = stream.set_read_timeout(Some(HYPR_IPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HYPR_IPC_TIMEOUT));

    stream.write_all(command.as_bytes()).ok()?;
    stream.flush().ok()?;

    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    Some(response)
}

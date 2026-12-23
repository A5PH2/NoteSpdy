//! IPC local (Unix socket) para instancia única y comandos CLI.

use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result};
use async_channel::Sender;

const SOCKET_FILENAME: &str = "notespdy.sock";
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(300);

/// Comandos soportados por el protocolo IPC local de NoteSpdy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcCommand {
    ToggleModal,
    ShowModal,
    HideModal,
    ToggleQuick,
    ShowQuick,
    HideQuick,
    NewQuick,
    Ping,
}

impl IpcCommand {
    fn as_wire_line(self) -> &'static str {
        match self {
            Self::ToggleModal => "toggle\n",
            Self::ShowModal => "show\n",
            Self::HideModal => "hide\n",
            Self::ToggleQuick => "toggle-quick\n",
            Self::ShowQuick => "show-quick\n",
            Self::HideQuick => "hide-quick\n",
            Self::NewQuick => "new-quick\n",
            Self::Ping => "ping\n",
        }
    }

    fn parse(line: &str) -> Option<Self> {
        match line.trim() {
            "toggle" | "toggle-modal" => Some(Self::ToggleModal),
            "show" | "show-modal" => Some(Self::ShowModal),
            "hide" | "hide-modal" => Some(Self::HideModal),
            "toggle-quick" => Some(Self::ToggleQuick),
            "show-quick" => Some(Self::ShowQuick),
            "hide-quick" => Some(Self::HideQuick),
            "new-quick" => Some(Self::NewQuick),
            "ping" => Some(Self::Ping),
            _ => None,
        }
    }
}

/// Retorna la ruta por defecto del socket Unix (`$XDG_RUNTIME_DIR/notespdy.sock` o fallback en temp dir).
pub fn socket_path() -> PathBuf {
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR")
        && !runtime_dir.is_empty()
    {
        return PathBuf::from(runtime_dir).join(SOCKET_FILENAME);
    }
    std::env::temp_dir().join(SOCKET_FILENAME)
}

/// Intenta enviar un comando IPC a la instancia activa usando la ruta de socket por defecto.
/// Retorna `Ok(true)` si una instancia activa recibió el comando, o `Ok(false)` si no hay servidor escuchando.
pub fn try_send_command(cmd: &IpcCommand) -> Result<bool> {
    try_send_command_to(&socket_path(), cmd)
}

/// Intenta enviar un comando IPC con reintentos (útil para evitar carreras de arranque del daemon).
pub fn try_send_command_with_retry(
    cmd: &IpcCommand,
    attempts: usize,
    delay: Duration,
) -> Result<bool> {
    try_send_command_to_with_retry(&socket_path(), cmd, attempts, delay)
}

/// Intenta enviar un comando IPC a un socket específico con reintentos.
pub fn try_send_command_to_with_retry(
    path: &Path,
    cmd: &IpcCommand,
    attempts: usize,
    delay: Duration,
) -> Result<bool> {
    let total = attempts.max(1);
    for attempt in 0..total {
        if try_send_command_to(path, cmd)? {
            return Ok(true);
        }
        if attempt + 1 < total {
            thread::sleep(delay);
        }
    }
    Ok(false)
}

/// Intenta enviar un comando IPC a un socket Unix específico.
/// Retorna `Ok(true)` si el servidor respondió `"ok"`, o `Ok(false)` si el socket no existe,
/// está inactivo (`ConnectionRefused`) o no responde al handshake (EOF/timeout).
pub fn try_send_command_to(path: &Path, cmd: &IpcCommand) -> Result<bool> {
    try_send_command_to_with_timeout(path, cmd, IO_TIMEOUT)
}

fn try_send_command_to_with_timeout(
    path: &Path,
    cmd: &IpcCommand,
    timeout: Duration,
) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }

    let mut stream = match UnixStream::connect(path) {
        Ok(s) => s,
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(false);
        }
        Err(err) => {
            return Err(err)
                .with_context(|| format!("failed to connect to IPC socket {}", path.display()));
        }
    };

    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    if let Err(err) = stream
        .write_all(cmd.as_wire_line().as_bytes())
        .and_then(|()| stream.flush())
    {
        if matches!(
            err.kind(),
            ErrorKind::BrokenPipe
                | ErrorKind::ConnectionReset
                | ErrorKind::TimedOut
                | ErrorKind::WouldBlock
        ) {
            return Ok(false);
        }
        return Err(err).context("failed to write IPC command");
    }

    let mut reader = BufReader::new(stream);
    let mut ack = String::new();
    match reader.read_line(&mut ack) {
        Ok(0) => Ok(false),
        Ok(_) => Ok(ack.trim() == "ok"),
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::TimedOut
                    | ErrorKind::WouldBlock
                    | ErrorKind::ConnectionReset
                    | ErrorKind::BrokenPipe
            ) =>
        {
            Ok(false)
        }
        Err(err) => Err(err).context("failed to read IPC acknowledgment"),
    }
}

/// Servidor IPC local que escucha comandos en un hilo en segundo plano y limpia el socket al destruirse.
pub struct IpcServer {
    path: PathBuf,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl IpcServer {
    /// Enlaza un socket Unix en `path`, limpiando sockets obsoletos previos, y reenvía comandos a `tx`.
    pub fn bind(path: PathBuf, tx: Sender<IpcCommand>) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create IPC socket directory {}", parent.display())
            })?;
        }

        if path.exists() {
            let alive = try_send_command_to_with_timeout(
                &path,
                &IpcCommand::Ping,
                HANDSHAKE_TIMEOUT,
            )
            .unwrap_or(false);
            if alive {
                anyhow::bail!(
                    "another NoteSpdy instance is already listening on {}",
                    path.display()
                );
            }

            if let Err(err) = fs::remove_file(&path)
                && err.kind() != ErrorKind::NotFound
            {
                return Err(err).with_context(|| {
                    format!("failed to remove stale IPC socket {}", path.display())
                });
            }
        }

        let listener = UnixListener::bind(&path)
            .with_context(|| format!("failed to bind IPC socket {}", path.display()))?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_flag = Arc::clone(&shutdown);
        let socket_for_log = path.clone();

        let thread = thread::Builder::new()
            .name("notespdy-ipc".to_string())
            .spawn(move || {
                run_server_loop(listener, &socket_for_log, &shutdown_flag, &tx);
            })
            .context("failed to spawn IPC listener thread")?;

        Ok(Self {
            path,
            shutdown,
            thread: Some(thread),
        })
    }

    /// Retorna la ruta del socket Unix enlazado.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // Despierta el `accept()` bloqueante del hilo servidor.
        let _ = UnixStream::connect(&self.path);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        if let Err(err) = fs::remove_file(&self.path)
            && err.kind() != ErrorKind::NotFound
        {
            tracing::warn!(
                path = %self.path.display(),
                error = %err,
                "Failed to remove IPC socket on drop"
            );
        }
    }
}

fn run_server_loop(
    listener: UnixListener,
    socket_path: &Path,
    shutdown: &AtomicBool,
    tx: &Sender<IpcCommand>,
) {
    for incoming in listener.incoming() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }

        match incoming {
            Ok(stream) => {
                if !handle_client(stream, tx) {
                    break;
                }
            }
            Err(err) => {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                tracing::warn!(
                    path = %socket_path.display(),
                    error = %err,
                    "Error accepting IPC connection"
                );
            }
        }
    }
}

fn handle_client(stream: UnixStream, tx: &Sender<IpcCommand>) -> bool {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => return true,
        Ok(_) => {}
        Err(err) => {
            tracing::warn!(error = %err, "Failed to read IPC command line");
            return true;
        }
    }

    let Some(cmd) = IpcCommand::parse(&line) else {
        tracing::warn!(raw = %line.trim(), "Ignoring unknown IPC command");
        let _ = reader.get_mut().write_all(b"err\n");
        let _ = reader.get_mut().flush();
        return true;
    };

    if tx.send_blocking(cmd).is_err() {
        return false;
    }

    let _ = reader.get_mut().write_all(b"ok\n");
    let _ = reader.get_mut().flush();
    true
}

use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use notespdy::config::Config;
use notespdy::ipc::{
    IpcCommand, IpcServer, socket_path, try_send_command, try_send_command_with_retry,
};
use notespdy::ui;

const STARTUP_RACE_ATTEMPTS: usize = 6;
const STARTUP_RACE_DELAY: Duration = Duration::from_millis(80);

#[derive(Debug, Parser)]
#[command(
    name = "notespdy",
    version,
    about = "Notas rápidas nativas para Hyprland/Wayland sincronizadas con tu vault de Obsidian"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Abre u oculta al instante el modal flotante de NoteSpdy (inicia el daemon si no existe)
    Toggle(TargetArgs),
    /// Muestra el modal flotante de NoteSpdy (inicia el daemon si no existe)
    Show(TargetArgs),
    /// Oculta el modal flotante de NoteSpdy si el daemon está activo
    Hide(TargetArgs),
    /// Inicia NoteSpdy residente en segundo plano con la ventana oculta
    Daemon,
}

#[derive(Debug, Args)]
struct TargetArgs {
    /// Abre u oculta la ventana modal flotante (Fase 1)
    #[arg(long, default_value_t = true)]
    modal: bool,
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("notespdy=info,warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn start_daemon(start_visible: bool, fallback_cmd: Option<IpcCommand>) -> Result<()> {
    let config = Config::load().context("failed to load NoteSpdy configuration")?;
    let (ipc_tx, ipc_rx) = async_channel::unbounded();
    let sock = socket_path();

    let _ipc_server = match IpcServer::bind(sock.clone(), ipc_tx) {
        Ok(server) => server,
        Err(bind_err) => {
            if let Some(cmd) = fallback_cmd
                && try_send_command_with_retry(&cmd, STARTUP_RACE_ATTEMPTS, STARTUP_RACE_DELAY)?
            {
                tracing::debug!(
                    ?cmd,
                    "Another NoteSpdy daemon finished starting concurrently; command forwarded"
                );
                return Ok(());
            }
            return Err(bind_err).context("failed to start local IPC server");
        }
    };

    tracing::info!(
        socket = %sock.display(),
        start_visible,
        "NoteSpdy daemon started"
    );
    ui::run_daemon_ui(config, ipc_rx, start_visible)
}

fn main() -> Result<()> {
    init_tracing();
    let cli = Cli::parse();

    match cli.command {
        Some(Commands::Daemon) => {
            if try_send_command(&IpcCommand::Ping)? {
                tracing::info!("NoteSpdy daemon is already running");
                return Ok(());
            }
            start_daemon(false, Some(IpcCommand::Ping))
        }
        Some(Commands::Hide(args)) => {
            let _ = args.modal;
            if !try_send_command(&IpcCommand::HideModal)? {
                tracing::debug!("No running NoteSpdy daemon to hide");
            }
            Ok(())
        }
        Some(Commands::Show(args)) => {
            let _ = args.modal;
            if try_send_command(&IpcCommand::ShowModal)? {
                return Ok(());
            }
            start_daemon(true, Some(IpcCommand::ShowModal))
        }
        Some(Commands::Toggle(args)) => {
            let _ = args.modal;
            if try_send_command(&IpcCommand::ToggleModal)? {
                return Ok(());
            }
            start_daemon(true, Some(IpcCommand::ToggleModal))
        }
        None => {
            if try_send_command(&IpcCommand::ToggleModal)? {
                return Ok(());
            }
            start_daemon(true, Some(IpcCommand::ToggleModal))
        }
    }
}

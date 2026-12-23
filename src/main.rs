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
    /// Abre u oculta al instante la ventana de NoteSpdy (inicia el daemon si no existe)
    Toggle(TargetArgs),
    /// Muestra la ventana de NoteSpdy (inicia el daemon si no existe)
    Show(TargetArgs),
    /// Oculta la ventana de NoteSpdy si el daemon está activo
    Hide(TargetArgs),
    /// Crea una nota rápida nueva en disco al instante y abre el panel rápido con foco en el editor
    New(NewArgs),
    /// Inicia NoteSpdy residente en segundo plano con las ventanas ocultas
    Daemon,
}

#[derive(Debug, Args)]
struct TargetArgs {
    /// Apunta a la ventana modal completa (Dashboard + Editor)
    #[arg(long, conflicts_with = "quick")]
    modal: bool,
    /// Apunta al panel lateral de notas rápidas (borde derecho)
    #[arg(long, conflicts_with = "modal")]
    quick: bool,
}

#[derive(Debug, Args)]
struct NewArgs {
    /// Crea una nota rápida nueva y abre el panel lateral --quick
    #[arg(long, default_value_t = true)]
    quick: bool,
}

impl TargetArgs {
    fn is_quick(&self) -> bool {
        self.quick
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("notespdy=info,warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn start_daemon(
    start_modal_visible: bool,
    initial_cmd: Option<IpcCommand>,
    fallback_cmd: Option<IpcCommand>,
) -> Result<()> {
    let config = Config::load().context("failed to load NoteSpdy configuration")?;
    let (ipc_tx, ipc_rx) = async_channel::unbounded();
    let sock = socket_path();

    let _ipc_server = match IpcServer::bind(sock.clone(), ipc_tx.clone()) {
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

    if let Some(cmd) = initial_cmd {
        let _ = ipc_tx.try_send(cmd);
    }

    tracing::info!(
        socket = %sock.display(),
        start_modal_visible,
        ?initial_cmd,
        "NoteSpdy daemon started"
    );
    ui::run_daemon_ui(config, ipc_rx, start_modal_visible)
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
            start_daemon(false, None, Some(IpcCommand::Ping))
        }
        Some(Commands::Hide(args)) => {
            let cmd = if args.is_quick() {
                IpcCommand::HideQuick
            } else {
                IpcCommand::HideModal
            };
            if !try_send_command(&cmd)? {
                tracing::debug!(?cmd, "No running NoteSpdy daemon to hide");
            }
            Ok(())
        }
        Some(Commands::Show(args)) => {
            if args.is_quick() {
                if try_send_command(&IpcCommand::ShowQuick)? {
                    return Ok(());
                }
                start_daemon(
                    false,
                    Some(IpcCommand::ShowQuick),
                    Some(IpcCommand::ShowQuick),
                )
            } else {
                if try_send_command(&IpcCommand::ShowModal)? {
                    return Ok(());
                }
                start_daemon(true, None, Some(IpcCommand::ShowModal))
            }
        }
        Some(Commands::Toggle(args)) => {
            if args.is_quick() {
                if try_send_command(&IpcCommand::ToggleQuick)? {
                    return Ok(());
                }
                start_daemon(
                    false,
                    Some(IpcCommand::ShowQuick),
                    Some(IpcCommand::ToggleQuick),
                )
            } else {
                if try_send_command(&IpcCommand::ToggleModal)? {
                    return Ok(());
                }
                start_daemon(true, None, Some(IpcCommand::ToggleModal))
            }
        }
        Some(Commands::New(args)) => {
            let _ = args.quick;
            if try_send_command(&IpcCommand::NewQuick)? {
                return Ok(());
            }
            start_daemon(
                false,
                Some(IpcCommand::NewQuick),
                Some(IpcCommand::NewQuick),
            )
        }
        None => {
            if try_send_command(&IpcCommand::ToggleModal)? {
                return Ok(());
            }
            start_daemon(true, None, Some(IpcCommand::ToggleModal))
        }
    }
}

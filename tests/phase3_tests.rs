use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

use notespdy::config::{Config, DEFAULT_QUICK_RIGHT_MARGIN};
use notespdy::ipc::{IpcCommand, IpcServer, try_send_command_to};
use tempfile::tempdir;

#[test]
fn config_quick_right_margin_defaults_retrocompat_and_roundtrip() {
    let dir = tempdir().expect("tempdir");

    // Default en memoria
    let default_cfg = Config::default();
    assert_eq!(default_cfg.quick_right_margin, DEFAULT_QUICK_RIGHT_MARGIN);
    assert_eq!(default_cfg.quick_right_margin, 64);

    // Retrocompatibilidad: TOML previo sin `quick_right_margin`
    let legacy_path = dir.path().join("legacy.toml");
    fs::write(
        &legacy_path,
        "quick_notes_dir = \"NoteSpdy\"\nfile_opener = \"auto\"\n",
    )
    .expect("write legacy");
    let loaded_legacy = Config::load_from(&legacy_path).expect("load legacy");
    assert_eq!(loaded_legacy.quick_right_margin, 64);

    // Round-trip con valor personalizado
    let custom_path = dir.path().join("custom.toml");
    let custom = Config {
        quick_right_margin: 96,
        ..Config::default()
    };
    custom.save_to(&custom_path).expect("save custom");
    let reloaded = Config::load_from(&custom_path).expect("reload custom");
    assert_eq!(reloaded.quick_right_margin, 96);
}

#[test]
fn ipc_protocol_handles_phase3_quick_commands_and_modal_aliases() {
    let dir = tempdir().expect("tempdir");
    let sock_path = dir.path().join("phase3-ipc.sock");

    let (tx, rx) = async_channel::unbounded();
    let server = IpcServer::bind(sock_path.clone(), tx).expect("bind ipc server");

    let commands = [
        IpcCommand::ToggleQuick,
        IpcCommand::ShowQuick,
        IpcCommand::HideQuick,
        IpcCommand::NewQuick,
    ];

    for cmd in commands {
        assert!(
            try_send_command_to(server.path(), &cmd).expect("send quick cmd"),
            "expected server ack for {cmd:?}"
        );
        assert_eq!(rx.recv_blocking().expect("recv quick cmd"), cmd);
    }

    // Verificar aliases explícitos del protocolo wire (`toggle-modal`, `show-modal`, `hide-modal`)
    let wire_aliases = [
        ("toggle-modal\n", IpcCommand::ToggleModal),
        ("show-modal\n", IpcCommand::ShowModal),
        ("hide-modal\n", IpcCommand::HideModal),
    ];

    for (raw_line, expected) in wire_aliases {
        let mut stream = UnixStream::connect(server.path()).expect("connect alias");
        stream
            .write_all(raw_line.as_bytes())
            .expect("write alias line");
        stream.flush().expect("flush alias line");
        let mut reader = BufReader::new(stream);
        let mut ack = String::new();
        reader.read_line(&mut ack).expect("read ack");
        assert_eq!(ack.trim(), "ok");
        assert_eq!(rx.recv_blocking().expect("recv alias"), expected);
    }
}

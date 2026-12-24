use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use notespdy::config::{Config, DEFAULT_QUICK_RIGHT_MARGIN, ThemeMode};
use notespdy::core::{
    DynamicPalette, Rgb, ThemeWatcher, atomic_write_file, build_dynamic_css,
};
use notespdy::ipc::{IpcCommand, IpcServer, try_send_command_to};
use tempfile::tempdir;

#[test]
fn config_quick_right_margin_and_theme_defaults_retrocompat_and_roundtrip() {
    let dir = tempdir().expect("tempdir");

    // Defaults en memoria
    let default_cfg = Config::default();
    assert_eq!(default_cfg.quick_right_margin, DEFAULT_QUICK_RIGHT_MARGIN);
    assert_eq!(default_cfg.quick_right_margin, 16);
    assert_eq!(default_cfg.theme_mode, ThemeMode::Classic);
    assert_eq!(default_cfg.caelestia_scheme_path, None);

    // Retrocompatibilidad: TOML previo sin `quick_right_margin`, `theme_mode` ni `caelestia_scheme_path`
    let legacy_path = dir.path().join("legacy.toml");
    fs::write(
        &legacy_path,
        "quick_notes_dir = \"NoteSpdy\"\nfile_opener = \"auto\"\n",
    )
    .expect("write legacy");
    let loaded_legacy = Config::load_from(&legacy_path).expect("load legacy");
    assert_eq!(loaded_legacy.quick_right_margin, 16);
    assert_eq!(loaded_legacy.theme_mode, ThemeMode::Classic);
    assert_eq!(loaded_legacy.caelestia_scheme_path, None);

    // Round-trip con valores personalizados (`theme_mode = "dynamic"` y ruta custom)
    let custom_path = dir.path().join("custom.toml");
    let custom = Config {
        quick_right_margin: 96,
        theme_mode: ThemeMode::Dynamic,
        caelestia_scheme_path: Some("~/custom/scheme.json".to_string()),
        ..Config::default()
    };
    custom.save_to(&custom_path).expect("save custom");
    let raw_toml = fs::read_to_string(&custom_path).expect("read toml");
    assert!(raw_toml.contains("theme_mode = \"dynamic\""));

    let reloaded = Config::load_from(&custom_path).expect("reload custom");
    assert_eq!(reloaded.quick_right_margin, 96);
    assert_eq!(reloaded.theme_mode, ThemeMode::Dynamic);
    assert_eq!(
        reloaded.caelestia_scheme_path.as_deref(),
        Some("~/custom/scheme.json")
    );
    if let Some(home) = dirs::home_dir() {
        assert_eq!(
            reloaded.resolved_caelestia_scheme_path(),
            home.join("custom/scheme.json")
        );
    }
}

#[test]
fn caelestia_palette_parses_hex_with_and_without_hash_and_generates_valid_gtk4_css() {
    let real_caelestia_json = r#"{
        "name": "dynamic",
        "flavour": "hard",
        "mode": "dark",
        "colours": {
            "background": "020305",
            "surface": "020305",
            "surfaceContainer": "05070a",
            "surfaceContainerHigh": "07090d",
            "surfaceContainerHighest": "090b0f",
            "onSurface": "e2e5ef",
            "onSurfaceVariant": "a7abb4",
            "outline": "71767e",
            "outlineVariant": "444850",
            "primary": "b1c8ec",
            "onPrimary": "2a415f",
            "primaryContainer": "3d5472",
            "onPrimaryContainer": "d4e4ff",
            "error": "fa746f",
            "errorContainer": "871f21"
        }
    }"#;

    let palette = DynamicPalette::parse_json(real_caelestia_json).expect("parse caelestia json");
    assert_eq!(palette.surface, Rgb::new(0x02, 0x03, 0x05));
    assert_eq!(palette.surface_container, Rgb::new(0x05, 0x07, 0x0a));
    assert_eq!(palette.surface_container_high, Rgb::new(0x07, 0x09, 0x0d));
    assert_eq!(palette.primary, Rgb::new(0xb1, 0xc8, 0xec));
    assert_eq!(palette.on_primary, Rgb::new(0x2a, 0x41, 0x5f));
    assert_eq!(palette.on_surface, Rgb::new(0xe2, 0xe5, 0xef));
    assert_eq!(palette.error, Rgb::new(0xfa, 0x74, 0x6f));
    assert!(!palette.is_light);

    // También acepta `"colors"` y hex con `#` inicial + `mode: "light"`
    let alt_json = r##"{
        "mode": "light",
        "colors": {
            "surface": "#f5f7fb",
            "primary": "#3366cc",
            "onSurface": "#141820"
        }
    }"##;
    let alt_palette = DynamicPalette::parse_json(alt_json).expect("parse alt json");
    assert_eq!(alt_palette.surface, Rgb::new(0xf5, 0xf7, 0xfb));
    assert_eq!(alt_palette.primary, Rgb::new(0x33, 0x66, 0xcc));
    assert!(alt_palette.is_light);

    // CSS generado 100% válido para GTK4
    let css = build_dynamic_css(&palette);
    assert!(css.contains("window.notespdy-window"));
    assert!(css.contains("window.notespdy-quick-window"));
    assert!(css.contains(".notespdy-card"));
    assert!(css.contains(".notespdy-pill-btn:checked"));
    assert!(css.contains(".notespdy-app-chip-active"));
    assert!(css.contains(".notespdy-files-drawer"));
    assert!(css.contains("rgba(2, 3, 5, 0.80)"));
    assert!(css.contains("rgba(177, 200, 236,"));
    assert!(!css.contains("backdrop-filter"));
    assert!(!css.contains("box-shadow"));
}

#[test]
fn caelestia_palette_falls_back_gracefully_and_watcher_detects_atomic_update() {
    let dir = tempdir().expect("tempdir");
    let missing_scheme = dir.path().join("nonexistent-dir").join("scheme.json");

    // Archivo inexistente -> fallback_glass sin pánico
    let fallback = DynamicPalette::load_from_path(&missing_scheme);
    assert_eq!(fallback, DynamicPalette::fallback_glass());

    // Watcher sobre directorio inexistente degrada con elegancia sin error
    let (tx_inactive, _rx_inactive) = async_channel::unbounded();
    let inactive_watcher = ThemeWatcher::start(missing_scheme, tx_inactive);
    assert!(!inactive_watcher.is_active());

    // Watcher activo detecta escritura atómica (rename) en scheme.json
    let scheme_path = dir.path().join("scheme.json");
    let (tx, rx) = async_channel::unbounded();
    let watcher = ThemeWatcher::start(scheme_path.clone(), tx);
    assert!(watcher.is_active());
    assert_eq!(watcher.scheme_path(), scheme_path.as_path());

    atomic_write_file(
        &scheme_path,
        r#"{"mode":"dark","colours":{"surface":"101218","primary":"88aaff"}}"#,
    )
    .expect("write scheme");

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut notified = false;
    while Instant::now() < deadline {
        if rx.try_recv().is_ok() {
            notified = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(notified, "expected ThemeWatcher notification on scheme.json update");

    let loaded = DynamicPalette::load_from_path(&scheme_path);
    assert_eq!(loaded.surface, Rgb::new(0x10, 0x12, 0x18));
    assert_eq!(loaded.primary, Rgb::new(0x88, 0xaa, 0xff));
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

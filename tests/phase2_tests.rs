use std::fs;
use std::path::PathBuf;

use chrono::DateTime;
use notespdy::config::{Config, DEFAULT_FILE_OPENER};
use notespdy::core::{
    DEFAULT_PREVIEW_MAX_BYTES, NoteFilter, NoteIndex, PendingFile, abbreviate_home,
    open_pending_file, open_pending_file_with, parse_note, read_file_preview, serialize_note,
};
use notespdy::hyprland::{
    AppMeta, AppState, DesktopApp, HyprContext, combine_app_choices, resolve_app_meta_from,
    scan_desktop_dirs,
};
use serde_yaml::Value;
use tempfile::tempdir;

#[test]
fn hypr_context_parses_json_ignores_notespdy_and_resolves_states() {
    let active_json = r#"{
        "class": "dev.zed.Zed",
        "initialClass": "dev.zed.Zed",
        "workspace": { "id": 2 }
    }"#;

    let clients_json = r#"[
        { "class": "dev.zed.Zed", "workspace": { "id": 2 } },
        { "class": "kitty", "workspace": { "id": 3 } },
        { "class": "kitty", "workspace": { "id": 1 } },
        { "class": "kitty", "workspace": { "id": 3 } },
        { "class": "", "initialClass": "firefox", "workspace": { "id": 4 } },
        { "class": "NoteSpdy", "workspace": { "id": 2 } },
        { "class": "notespdy", "workspace": { "id": 1 } }
    ]"#;

    let ctx = HyprContext::from_json_payloads(active_json, clients_json);
    assert_eq!(ctx.active_class.as_deref(), Some("dev.zed.Zed"));

    // Comparación case-insensitive
    assert_eq!(ctx.state_for("DEV.ZED.ZED"), AppState::Active);
    assert_eq!(
        ctx.state_for("KITTY"),
        AppState::Open {
            workspaces: vec![1, 3]
        }
    );
    assert_eq!(
        ctx.state_for("Firefox"),
        AppState::Open {
            workspaces: vec![4]
        }
    );
    assert_eq!(ctx.state_for("gimp"), AppState::Inactive);
    // NoteSpdy siempre ignorado
    assert_eq!(ctx.state_for("notespdy"), AppState::Inactive);
    assert!(!ctx.open_apps.contains_key("notespdy"));

    // open_classes: activa primero, luego alfabético
    assert_eq!(
        ctx.open_classes(),
        vec!["dev.zed.Zed", "firefox", "kitty"]
    );

    // Si la ventana activa reportada es NoteSpdy, se ignora
    let active_notespdy = r#"{ "class": "NoteSpdy", "workspace": { "id": 1 } }"#;
    let ctx2 = HyprContext::from_json_payloads(active_notespdy, clients_json);
    assert_eq!(ctx2.active_class, None);
    assert_eq!(
        ctx2.state_for("dev.zed.Zed"),
        AppState::Open {
            workspaces: vec![2]
        }
    );
}

#[test]
fn desktop_scanner_parses_entries_respects_precedence_and_combines_with_hypr() {
    let dir = tempdir().expect("tempdir");
    let local_apps = dir.path().join("local_apps");
    let sys_apps = dir.path().join("sys_apps");
    fs::create_dir_all(&local_apps).expect("mkdir local");
    fs::create_dir_all(&sys_apps).expect("mkdir sys");

    // Local override para kitty (debe ganar sobre sys)
    fs::write(
        local_apps.join("kitty.desktop"),
        "[Desktop Entry]\nType=Application\nName=Kitty Custom\nIcon=kitty\nStartupWMClass=kitty\n",
    )
    .expect("write local kitty");

    // Sistema: kitty duplicado, zed sin StartupWMClass (usa stem), hidden y NoDisplay
    fs::write(
        sys_apps.join("kitty.desktop"),
        "[Desktop Entry]\nType=Application\nName=Kitty System\nIcon=kitty-sys\nStartupWMClass=kitty\n",
    )
    .expect("write sys kitty");
    fs::write(
        sys_apps.join("dev.zed.Zed.desktop"),
        "[Desktop Entry]\nType=Application\nName=Zed Editor\nIcon=dev.zed.Zed\n",
    )
    .expect("write zed");
    fs::write(
        sys_apps.join("hidden.desktop"),
        "[Desktop Entry]\nType=Application\nName=Hidden App\nNoDisplay=true\n",
    )
    .expect("write hidden");
    fs::write(
        sys_apps.join("link.desktop"),
        "[Desktop Entry]\nType=Link\nName=Just A Link\n",
    )
    .expect("write link");

    let scanned = scan_desktop_dirs(&[local_apps, sys_apps]);
    assert_eq!(
        scanned,
        vec![
            DesktopApp {
                name: "Kitty Custom".to_string(),
                wm_class: "kitty".to_string(),
                icon_name: Some("kitty".to_string()),
                desktop_stem: "kitty".to_string(),
            },
            DesktopApp {
                name: "Zed Editor".to_string(),
                wm_class: "dev.zed.Zed".to_string(),
                icon_name: Some("dev.zed.Zed".to_string()),
                desktop_stem: "dev.zed.Zed".to_string(),
            },
        ]
    );

    // Combinar con ventanas abiertas de Hyprland (abiertas primero, deduplicado case-insensitive)
    let hypr = HyprContext::from_json_payloads(
        r#"{ "class": "dev.zed.Zed" }"#,
        r#"[{ "class": "dev.zed.Zed", "workspace": { "id": 1 } }, { "class": "alacritty", "workspace": { "id": 2 } }]"#,
    );
    let combined = combine_app_choices(&hypr, &scanned);
    assert_eq!(combined.len(), 3);
    assert_eq!(combined[0].wm_class, "dev.zed.Zed");
    assert_eq!(combined[0].name, "Zed Editor");
    assert_eq!(combined[0].icon_name.as_deref(), Some("dev.zed.Zed"));
    assert_eq!(combined[1].wm_class, "alacritty");
    assert_eq!(combined[1].name, "Alacritty");
    assert_eq!(combined[2].wm_class, "kitty");
}

#[test]
fn resolve_app_meta_from_matches_desktop_icons_known_tokens_and_clean_fallback() {
    let apps = vec![
        DesktopApp {
            name: "Zed".to_string(),
            wm_class: "dev.zed.Zed".to_string(),
            icon_name: Some("zed".to_string()),
            desktop_stem: "dev.zed.Zed".to_string(),
        },
        DesktopApp {
            name: "Bitwarden".to_string(),
            wm_class: "Bitwarden".to_string(),
            icon_name: Some("bitwarden".to_string()),
            desktop_stem: "bitwarden".to_string(),
        },
    ];

    assert_eq!(
        resolve_app_meta_from("dev.zed.Zed", &apps),
        AppMeta {
            display_name: "Zed".to_string(),
            icon_name: Some("zed".to_string()),
        }
    );
    assert_eq!(
        resolve_app_meta_from("bitwarden", &apps),
        AppMeta {
            display_name: "Bitwarden".to_string(),
            icon_name: Some("bitwarden".to_string()),
        }
    );
    assert_eq!(
        resolve_app_meta_from("zen", &apps),
        AppMeta {
            display_name: "Zen Browser".to_string(),
            icon_name: None,
        }
    );
    assert_eq!(
        resolve_app_meta_from("org.example.my-tool", &apps),
        AppMeta {
            display_name: "My Tool".to_string(),
            icon_name: None,
        }
    );
}

#[test]
fn index_context_priority_sorting_filters_and_linked_apps() {
    let dir = tempdir().expect("tempdir");
    let vault = dir.path();
    let quick = vault.join("NoteSpdy");
    fs::create_dir_all(&quick).expect("mkdir quick");

    let t1 = DateTime::parse_from_rfc3339("2026-12-20T10:00:00+00:00").expect("t1");
    let t2 = DateTime::parse_from_rfc3339("2026-12-21T10:00:00+00:00").expect("t2");
    let t3 = DateTime::parse_from_rfc3339("2026-12-22T10:00:00+00:00").expect("t3");
    let t4 = DateTime::parse_from_rfc3339("2026-12-23T10:00:00+00:00").expect("t4");

    // 1) Fijada (más antigua, sin app activa)
    fs::write(
        quick.join("pinned.md"),
        format!(
            "---\ntitle: \"Fijada\"\nupdated: {}\nnotespdy_pinned: true\nnotespdy_apps: [gimp]\n---\nBody\n",
            t1.to_rfc3339()
        ),
    )
    .expect("write pinned");

    // 2) App activa (Zed), con 1 archivo pendiente y 1 completado
    fs::write(
        quick.join("active-app.md"),
        format!(
            "---\ntitle: \"Nota Zed\"\nupdated: {}\nnotespdy_apps: [dev.zed.Zed]\nnotespdy_files:\n  - path: \"~/a.rs\"\n    done: false\n  - path: \"~/b.rs\"\n    done: true\n---\nBody\n",
            t2.to_rfc3339()
        ),
    )
    .expect("write active");

    // 3) App abierta en otro workspace (kitty)
    fs::write(
        quick.join("open-app.md"),
        format!(
            "---\ntitle: \"Nota Kitty\"\nupdated: {}\nnotespdy_apps: [kitty]\n---\nBody\n",
            t3.to_rfc3339()
        ),
    )
    .expect("write open");

    // 4) Más reciente pero sin app abierta
    fs::write(
        quick.join("recent.md"),
        format!(
            "---\ntitle: \"Reciente Libre\"\nupdated: {}\nnotespdy_files:\n  - path: \"~/done.txt\"\n    done: true\n---\nBody\n",
            t4.to_rfc3339()
        ),
    )
    .expect("write recent");

    let index = NoteIndex::scan_scoped(vault, "NoteSpdy", true).expect("scan scoped");
    let hypr = HyprContext::from_json_payloads(
        r#"{ "class": "dev.zed.Zed" }"#,
        r#"[{ "class": "dev.zed.Zed", "workspace": { "id": 1 } }, { "class": "kitty", "workspace": { "id": 2 } }]"#,
    );

    // Orden contextual en All: Fijada > App Activa (Zed) > App Abierta (Kitty) > Reciente Libre
    let all = index.list_filtered_with_context("", &NoteFilter::All, &hypr);
    let titles: Vec<&str> = all.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(
        titles,
        vec!["Fijada", "Nota Zed", "Nota Kitty", "Reciente Libre"]
    );
    assert_eq!(all[1].pending_files_count, 1);
    assert_eq!(all[1].total_files_count, 2);
    assert_eq!(all[1].apps, vec!["dev.zed.Zed"]);

    // NoteFilter::Recent ordena estrictamente por updated descendente
    let recent = index.list_filtered_with_context("", &NoteFilter::Recent, &hypr);
    assert_eq!(recent[0].title, "Reciente Libre");

    // NoteFilter::CurrentApp
    let current_app = index.list_filtered_with_context("", &NoteFilter::CurrentApp, &hypr);
    assert_eq!(current_app.len(), 1);
    assert_eq!(current_app[0].title, "Nota Zed");

    // NoteFilter::PendingFiles (solo notas con al menos 1 done == false)
    let pending = index.list_filtered_with_context("", &NoteFilter::PendingFiles, &hypr);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].title, "Nota Zed");

    // NoteFilter::App incluyendo app cerrada/inactiva (gimp)
    let gimp_notes = index.list_filtered_with_context("", &NoteFilter::App("GIMP".into()), &hypr);
    assert_eq!(gimp_notes.len(), 1);
    assert_eq!(gimp_notes[0].title, "Fijada");

    // all_linked_apps incluye apps cerradas, deduplicadas y ordenadas
    assert_eq!(
        index.all_linked_apps(),
        vec!["dev.zed.Zed", "gimp", "kitty"]
    );
}

#[test]
fn yaml_roundtrip_apps_files_preserves_obsidian_extra_and_open_pending_file_errors() {
    let raw = r#"---
title: "Contexto Hyprland"
notespdy_apps:
  - kitty
  - dev.zed.Zed
notespdy_files:
  - path: "~/.config/hypr/hyprland.conf"
    done: false
  - path: "~/Proyectos/NoteSpdy/Cargo.toml"
    done: true
obsidian_custom_flag: true
obsidian_nested:
  section: desktop
  weight: 42
---
Cuerpo intacto.
"#;

    let mut note = parse_note(
        raw,
        PathBuf::from("/vault/NoteSpdy/ctx.md"),
        PathBuf::from("ctx.md"),
    );
    note.meta.notespdy_apps.push("firefox".to_string());
    note.meta.notespdy_files.push(PendingFile {
        path: "~/notas/extra.md".to_string(),
        done: false,
    });

    let serialized = serialize_note(&note).expect("serialize");
    let reparsed = parse_note(
        &serialized,
        PathBuf::from("/vault/NoteSpdy/ctx.md"),
        PathBuf::from("ctx.md"),
    );

    assert_eq!(
        reparsed.meta.notespdy_apps,
        vec!["kitty", "dev.zed.Zed", "firefox"]
    );
    assert_eq!(reparsed.meta.notespdy_files.len(), 3);
    assert!(!reparsed.meta.notespdy_files[0].done);
    assert!(reparsed.meta.notespdy_files[1].done);
    assert_eq!(
        reparsed.meta.extra.get(Value::String("obsidian_custom_flag".into())),
        Some(&Value::Bool(true))
    );
    let nested = reparsed
        .meta
        .extra
        .get(Value::String("obsidian_nested".into()))
        .and_then(Value::as_mapping)
        .expect("obsidian_nested preserved");
    assert_eq!(
        nested.get(Value::String("weight".into())),
        Some(&Value::Number(42.into()))
    );

    // abbreviate_home
    if let Some(home) = dirs::home_dir() {
        let full = home.join("Proyectos/NoteSpdy").to_string_lossy().to_string();
        assert_eq!(abbreviate_home(&full), "~/Proyectos/NoteSpdy");
    }
    assert_eq!(abbreviate_home("/etc/hosts"), "/etc/hosts");

    // open_pending_file devuelve error claro si la ruta no existe
    let dir = tempdir().expect("tempdir");
    let missing = dir.path().join("no-existe.txt");
    let err = open_pending_file(&missing.to_string_lossy()).expect_err("expected missing file error");
    assert!(
        err.to_string().contains("El archivo no existe"),
        "unexpected error: {err}"
    );
}

#[test]
fn config_file_opener_retrocompat_and_open_pending_file_with_errors() {
    let dir = tempdir().expect("tempdir");

    // Default y retrocompatibilidad con TOML antiguo sin `file_opener`
    let legacy_cfg_path = dir.path().join("legacy.toml");
    fs::write(&legacy_cfg_path, "quick_notes_dir = \"NoteSpdy\"\n").expect("write legacy");
    let loaded = Config::load_from(&legacy_cfg_path).expect("load legacy");
    assert_eq!(loaded.file_opener, DEFAULT_FILE_OPENER);

    // Round-trip con `file_opener = "zeditor"`
    let cfg_path = dir.path().join("config.toml");
    let custom = Config {
        file_opener: "zeditor".to_string(),
        ..Config::default()
    };
    custom.save_to(&cfg_path).expect("save custom");
    let reloaded = Config::load_from(&cfg_path).expect("reload custom");
    assert_eq!(reloaded.file_opener, "zeditor");

    // open_pending_file_with ante comando inexistente en PATH
    let sample_file = dir.path().join("sample.rs");
    fs::write(&sample_file, "fn main() {}\n").expect("write sample");
    let err = open_pending_file_with(
        &sample_file.to_string_lossy(),
        "notespdy-comando-inexistente-99999 --flag \"hola\"",
    )
    .expect_err("expected command not found error");
    assert!(
        err.to_string()
            .contains("No se encontró el comando 'notespdy-comando-inexistente-99999' en PATH"),
        "unexpected error: {err}"
    );

    // open_pending_file_with ante archivo inexistente
    let missing = dir.path().join("faltante.rs");
    let missing_err =
        open_pending_file_with(&missing.to_string_lossy(), "zeditor").expect_err("missing file");
    assert!(missing_err.to_string().contains("El archivo no existe"));
}

#[test]
fn read_file_preview_handles_text_truncation_binary_and_missing_files() {
    let dir = tempdir().expect("tempdir");

    // 1. Archivo de texto normal
    let text_path = dir.path().join("hello.rs");
    fs::write(&text_path, "fn main() {\n    println!(\"hola café\");\n}\n").expect("write text");
    let preview =
        read_file_preview(&text_path.to_string_lossy(), DEFAULT_PREVIEW_MAX_BYTES).expect("preview");
    assert_eq!(preview.file_name, "hello.rs");
    assert!(!preview.truncated);
    assert!(!preview.is_binary);
    assert!(preview.content.contains("hola café"));

    // 2. Archivo truncado (incluyendo carácter multibyte justo en el borde)
    let long_path = dir.path().join("long.txt");
    fs::write(&long_path, "hola café mundo").expect("write long");
    // "hola caf" = 8 bytes; 'é' = 2 bytes (bytes 8..10). Truncar en 9 bytes no debe generar U+FFFD.
    let truncated = read_file_preview(&long_path.to_string_lossy(), 9).expect("truncated preview");
    assert!(truncated.truncated);
    assert!(!truncated.is_binary);
    assert_eq!(truncated.content, "hola caf");
    assert!(!truncated.content.contains('\u{FFFD}'));

    // 3. Archivo binario con byte NUL
    let bin_path = dir.path().join("image.bin");
    fs::write(&bin_path, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").expect("write bin");
    let bin_preview =
        read_file_preview(&bin_path.to_string_lossy(), DEFAULT_PREVIEW_MAX_BYTES).expect("bin");
    assert!(bin_preview.is_binary);
    assert!(!bin_preview.truncated);
    assert!(bin_preview.content.is_empty());

    // 4. Archivo inexistente
    let missing = dir.path().join("no-existe.rs");
    let err = read_file_preview(&missing.to_string_lossy(), DEFAULT_PREVIEW_MAX_BYTES)
        .expect_err("missing preview");
    assert!(err.to_string().contains("El archivo no existe"));
}

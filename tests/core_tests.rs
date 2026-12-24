use std::fs;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::DateTime;
use notespdy::config::{
    Config, DEFAULT_AUTOSAVE_DEBOUNCE_MS, DEFAULT_FILE_OPENER, DEFAULT_FONT_FAMILY,
    DEFAULT_FONT_SIZE, DEFAULT_QUICK_NOTES_DIR, DEFAULT_QUICK_RIGHT_MARGIN,
    DEFAULT_SCOPE_TO_QUICK_DIR, expand_tilde,
};
use notespdy::core::{
    NoteFileRef, NoteFilter, NoteIndex, VaultEvent, VaultWatcher, atomic_write_file, content_hash,
    create_note, delete_note, parse_note, sanitize_title_filename, save_and_sync_note, save_note,
    serialize_note, sync_title_from_filename_if_renamed,
};
use notespdy::ipc::{
    IpcCommand, IpcServer, try_send_command_to, try_send_command_to_with_retry,
};
use serde_yaml::Value;
use tempfile::tempdir;

#[test]
fn config_toml_roundtrip_and_defaults() {
    let dir = tempdir().expect("tempdir");
    let cfg_path = dir.path().join("nested").join("config.toml");

    // Archivo inexistente -> defaults
    let default_cfg = Config::load_from(&cfg_path).expect("load default");
    assert_eq!(default_cfg.vault_path, None);
    assert_eq!(default_cfg.quick_notes_dir, DEFAULT_QUICK_NOTES_DIR);
    assert_eq!(default_cfg.autosave_debounce_ms, DEFAULT_AUTOSAVE_DEBOUNCE_MS);
    assert_eq!(default_cfg.scope_to_quick_dir, DEFAULT_SCOPE_TO_QUICK_DIR);
    assert_eq!(default_cfg.font_family, DEFAULT_FONT_FAMILY);
    assert_eq!(default_cfg.font_size, DEFAULT_FONT_SIZE);
    assert_eq!(default_cfg.active_notes_root(), None);
    assert_eq!(
        default_cfg.ensure_active_notes_root().expect("ensure none"),
        None
    );

    // Retrocompatibilidad: config.toml previo sin los campos nuevos
    let legacy_path = dir.path().join("legacy.toml");
    let vault_dir = dir.path().join("MyVault");
    fs::create_dir_all(&vault_dir).expect("mkdir vault");
    fs::write(
        &legacy_path,
        format!(
            "vault_path = {:?}\nquick_notes_dir = \"QuickInbox\"\nautosave_debounce_ms = 600\n",
            vault_dir.to_string_lossy()
        ),
    )
    .expect("write legacy config");
    let legacy_loaded = Config::load_from(&legacy_path).expect("load legacy");
    assert!(legacy_loaded.scope_to_quick_dir);
    assert_eq!(legacy_loaded.font_family, DEFAULT_FONT_FAMILY);
    assert_eq!(legacy_loaded.font_size, DEFAULT_FONT_SIZE);
    assert_eq!(
        legacy_loaded.active_notes_root(),
        Some(vault_dir.join("QuickInbox"))
    );

    // ensure_active_notes_root crea la subcarpeta si no existía
    let ensured = legacy_loaded
        .ensure_active_notes_root()
        .expect("ensure scoped root");
    assert_eq!(ensured, Some(vault_dir.join("QuickInbox")));
    assert!(vault_dir.join("QuickInbox").is_dir());

    // Round-trip completo con valores personalizados
    let cfg = Config {
        vault_path: Some(vault_dir.clone()),
        quick_notes_dir: "QuickInbox".to_string(),
        autosave_debounce_ms: 750,
        scope_to_quick_dir: false,
        font_family: "JetBrains Mono".to_string(),
        font_size: 16,
        file_opener: DEFAULT_FILE_OPENER.to_string(),
        quick_right_margin: DEFAULT_QUICK_RIGHT_MARGIN,
        ..Config::default()
    };
    assert_eq!(cfg.active_notes_root(), Some(vault_dir.clone()));
    cfg.save_to(&cfg_path).expect("save config");
    let loaded = Config::load_from(&cfg_path).expect("reload config");
    assert_eq!(loaded, cfg);

    // quick_notes_dir vacío con scope_to_quick_dir = true -> fallback a "NoteSpdy"
    let empty_quick_cfg = Config {
        vault_path: Some(vault_dir.clone()),
        quick_notes_dir: "   ".to_string(),
        scope_to_quick_dir: true,
        ..Config::default()
    };
    assert_eq!(
        empty_quick_cfg.active_notes_root(),
        Some(vault_dir.join(DEFAULT_QUICK_NOTES_DIR))
    );

    // expand_tilde
    let expanded = expand_tilde("~/Vault/Notes");
    if let Some(home) = dirs::home_dir() {
        assert_eq!(expanded, home.join("Vault/Notes"));
    }
    assert_eq!(expand_tilde("/abs/path"), PathBuf::from("/abs/path"));
}

#[test]
fn frontmatter_preserves_unknown_obsidian_properties() {
    let raw = r#"---
title: "Ajustar reglas de Hyprland"
tags:
  - hyprland
  - pendiente
created: 2026-12-22T01:30:00-07:00
updated: 2026-12-22T01:40:00-07:00
notespdy_pinned: true
notespdy_quick: true
notespdy_apps:
  - kitty
  - dev.zed.Zed
notespdy_files:
  - path: "~/.config/hypr/hyprland.lua"
    done: false
cssclasses:
  - wide-page
  - dashboard
aliases:
  - "Hyprland Tweaks"
publish: false
custom_rating: 5
dataview_meta:
  project: NoteSpdy
  priority: high
  nested_list:
    - one
    - two
---
# Cuerpo de la nota

Contenido principal con lista:
- [ ] Revisar layer-shell
"#;

    let path = PathBuf::from("/tmp/vault/hyprland.md");
    let rel = PathBuf::from("hyprland.md");
    let mut note = parse_note(raw, path.clone(), rel.clone());

    assert!(note.has_frontmatter);
    assert_eq!(note.meta.title.as_deref(), Some("Ajustar reglas de Hyprland"));
    assert_eq!(note.meta.tags, vec!["hyprland", "pendiente"]);
    assert!(note.meta.notespdy_pinned);
    assert!(note.meta.notespdy_quick);
    assert_eq!(note.meta.notespdy_apps, vec!["kitty", "dev.zed.Zed"]);
    assert_eq!(
        note.meta.notespdy_files,
        vec![NoteFileRef {
            path: "~/.config/hypr/hyprland.lua".to_string(),
            done: false
        }]
    );

    // Modificamos un campo conocido y el cuerpo
    note.meta.tags.push("linux".to_string());
    note.body.push_str("\nLínea añadida.\n");

    let serialized = serialize_note(&note).expect("serialize");
    let reparsed = parse_note(&serialized, path, rel);

    assert_eq!(reparsed.meta.title, note.meta.title);
    assert_eq!(reparsed.meta.tags, vec!["hyprland", "pendiente", "linux"]);
    assert_eq!(reparsed.meta.notespdy_files, note.meta.notespdy_files);
    assert_eq!(reparsed.body, note.body);

    // Validar que TODOS los campos desconocidos siguen intactos
    assert_eq!(
        reparsed.meta.extra.get(Value::String("publish".into())),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        reparsed.meta.extra.get(Value::String("custom_rating".into())),
        Some(&Value::Number(5.into()))
    );
    assert!(reparsed
        .meta
        .extra
        .get(Value::String("cssclasses".into()))
        .and_then(Value::as_sequence)
        .is_some_and(|s| s.len() == 2));
    assert!(reparsed
        .meta
        .extra
        .get(Value::String("aliases".into()))
        .and_then(Value::as_sequence)
        .is_some_and(|s| s.len() == 1));
    let nested = reparsed
        .meta
        .extra
        .get(Value::String("dataview_meta".into()))
        .and_then(Value::as_mapping)
        .expect("nested object preserved");
    assert_eq!(
        nested.get(Value::String("project".into())),
        Some(&Value::String("NoteSpdy".into()))
    );
    assert_eq!(
        nested
            .get(Value::String("nested_list".into()))
            .and_then(Value::as_sequence)
            .map(Vec::len),
        Some(2)
    );
}

#[test]
fn notes_without_frontmatter_and_invalid_yaml_do_not_panic() {
    let plain_raw = "# Nota simple\n\nSin frontmatter.\n";
    let plain = parse_note(
        plain_raw,
        PathBuf::from("/vault/plain.md"),
        PathBuf::from("plain.md"),
    );
    assert!(!plain.has_frontmatter);
    assert_eq!(plain.body, plain_raw);
    assert_eq!(plain.display_title(), "plain");
    assert_eq!(serialize_note(&plain).expect("serialize plain"), plain_raw);

    let broken_yaml = "---\ntitle: [unclosed\n  bad: : yaml\n---\nCuerpo intacto\n";
    let broken = parse_note(
        broken_yaml,
        PathBuf::from("/vault/broken.md"),
        PathBuf::from("broken.md"),
    );
    assert!(!broken.has_frontmatter);
    assert!(broken.has_invalid_frontmatter);
    assert_eq!(broken.body, broken_yaml);
}

#[test]
fn saving_note_with_invalid_frontmatter_does_not_duplicate_delimiters() {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("broken.md");
    let broken_raw = "\u{feff}---\ntitle: [unclosed\n  bad: : yaml\n---\nCuerpo original\n";
    fs::write(&path, broken_raw).expect("write broken");

    let mut note = parse_note(broken_raw, path.clone(), PathBuf::from("broken.md"));
    assert!(note.has_invalid_frontmatter);
    assert!(!note.has_frontmatter);

    // Sin cambios (incluso viniendo con BOM UTF-8): no debe reescribir
    assert!(!save_note(&mut note).expect("save unchanged broken"));

    // Editar y guardar: NO debe inyectar un segundo bloque `---`
    note.body.push_str("Línea agregada.\n");
    assert!(save_note(&mut note).expect("save modified broken"));
    assert!(!note.has_frontmatter);
    assert!(note.has_invalid_frontmatter);

    let on_disk = fs::read_to_string(&path).expect("read saved broken");
    assert_eq!(on_disk.matches("---\n").count(), 2);
    assert!(on_disk.starts_with("---\ntitle: [unclosed\n"));
    assert!(on_disk.ends_with("Línea agregada.\n"));

    // Segundo guardado sin cambios retorna Ok(false)
    assert!(!save_note(&mut note).expect("save unchanged again"));
}

#[test]
fn atomic_write_create_note_and_save_note_change_detection() {
    let dir = tempdir().expect("tempdir");
    let vault = dir.path();

    // Crear nota nueva
    let mut note = create_note(vault, "NoteSpdy", "Idea rápida").expect("create note");
    assert!(note.path.exists());
    assert!(note.path.starts_with(vault.join("NoteSpdy")));
    assert!(note.meta.notespdy_quick);
    assert_eq!(note.meta.title.as_deref(), Some("Idea rápida"));

    // Segunda nota con el mismo título crea archivo único
    let note2 = create_note(vault, "NoteSpdy", "Idea rápida").expect("create second note");
    assert_ne!(note.path, note2.path);
    assert!(note2.path.exists());

    // Guardar sin cambios -> Ok(false) y no altera content_hash
    let hash_before = note.content_hash;
    let changed = save_note(&mut note).expect("save unchanged");
    assert!(!changed);
    assert_eq!(note.content_hash, hash_before);

    // Modificar cuerpo -> Ok(true), actualiza hash y contenido en disco
    note.body = "Contenido editado atómicamente.\n".to_string();
    let changed = save_note(&mut note).expect("save modified");
    assert!(changed);
    assert_ne!(note.content_hash, hash_before);

    let on_disk = fs::read_to_string(&note.path).expect("read saved note");
    assert_eq!(content_hash(&on_disk), note.content_hash);
    assert!(on_disk.contains("Contenido editado atómicamente."));

    // Guardar de nuevo sin cambios -> Ok(false)
    let changed_again = save_note(&mut note).expect("save unchanged after edit");
    assert!(!changed_again);

    // atomic_write_file crea directorios padre si faltan
    let custom_file = vault.join("sub").join("dir").join("test.md");
    atomic_write_file(&custom_file, "hola").expect("atomic write");
    assert_eq!(fs::read_to_string(&custom_file).expect("read"), "hola");
}

#[test]
fn scan_vault_ignores_hidden_dirs_and_supports_search_and_filters() {
    let dir = tempdir().expect("tempdir");
    let vault = dir.path();

    // Directorios ignorados
    fs::create_dir_all(vault.join(".obsidian/plugins")).expect("mkdir .obsidian");
    fs::write(vault.join(".obsidian/workspace.md"), "# ignored").expect("write obsidian");
    fs::create_dir_all(vault.join(".git")).expect("mkdir .git");
    fs::write(vault.join(".git/COMMIT.md"), "# ignored").expect("write git");
    fs::create_dir_all(vault.join(".trash")).expect("mkdir .trash");
    fs::write(vault.join(".trash/deleted.md"), "# ignored").expect("write trash");

    // Notas válidas
    let older = DateTime::parse_from_rfc3339("2026-12-20T10:00:00+00:00").expect("dt");
    let newer = DateTime::parse_from_rfc3339("2026-12-22T12:00:00+00:00").expect("dt");

    let n1 = format!(
        "---\ntitle: \"Nota Antigua Fijada\"\ntags: [rust, pinned]\nupdated: {}\nnotespdy_pinned: true\n---\nDetalles de GTK4.\n",
        older.to_rfc3339()
    );
    let n2 = format!(
        "---\ntitle: \"Nota Reciente Rápida\"\ntags: [hyprland, rust]\nupdated: {}\nnotespdy_quick: true\n---\nAtajos de Wayland.\n",
        newer.to_rfc3339()
    );
    let n3 = "---\ntitle: \"Nota Normal\"\ntags: [personal]\n---\nLista de compras.\n";

    fs::create_dir_all(vault.join("Proyectos")).expect("mkdir Proyectos");
    fs::write(vault.join("fijada.md"), n1).expect("write n1");
    fs::write(vault.join("Proyectos/rapida.md"), n2).expect("write n2");
    fs::write(vault.join("normal.md"), n3).expect("write n3");
    fs::write(vault.join("readme.txt"), "not markdown").expect("write txt");

    let mut index = NoteIndex::scan_vault(vault).expect("scan vault");
    assert_eq!(index.len(), 3);
    assert!(!index.is_empty());

    // Orden: fijadas primero, luego por updated descendente
    let all = index.list_filtered("", &NoteFilter::All);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].title, "Nota Antigua Fijada");
    assert_eq!(all[1].title, "Nota Reciente Rápida");
    assert_eq!(all[2].title, "Nota Normal");

    // Filtros
    let pinned = index.list_filtered("", &NoteFilter::Pinned);
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].title, "Nota Antigua Fijada");

    let quick = index.list_filtered("", &NoteFilter::Quick);
    assert_eq!(quick.len(), 1);
    assert_eq!(quick[0].title, "Nota Reciente Rápida");

    let tag_rust = index.list_filtered("", &NoteFilter::Tag("rust".into()));
    assert_eq!(tag_rust.len(), 2);

    // Búsqueda por cuerpo
    let search_wayland = index.list_filtered("wayland", &NoteFilter::All);
    assert_eq!(search_wayland.len(), 1);
    assert_eq!(search_wayland[0].title, "Nota Reciente Rápida");

    // all_tags ordenadas
    let tags = index.all_tags();
    assert_eq!(tags, vec!["hyprland", "personal", "pinned", "rust"]);

    // upsert_path y remove_path
    let added_path = vault.join("nueva.md");
    fs::write(&added_path, "# Nueva\nTexto nuevo").expect("write nueva");
    assert!(index.upsert_path(&added_path).expect("upsert").is_some());
    assert_eq!(index.len(), 4);
    assert!(index.get(&added_path).is_some());
    assert!(index.get_mut(&added_path).is_some());

    assert!(index.remove_path(&added_path).is_some());
    assert_eq!(index.len(), 3);

    // insert O(1) de una nota ya parseada
    let direct_note = create_note(vault, "NoteSpdy", "Directa").expect("create direct");
    let direct_path = direct_note.path.clone();
    index.insert(direct_note);
    assert_eq!(index.len(), 4);
    assert!(index.get(&direct_path).is_some());
}

#[test]
fn vault_watcher_detects_create_modify_and_remove() {
    let dir = tempdir().expect("tempdir");
    let vault = dir.path().to_path_buf();
    fs::create_dir_all(vault.join(".obsidian")).expect("mkdir .obsidian");

    let (tx, rx) = async_channel::unbounded();
    let _watcher = VaultWatcher::start(vault.clone(), tx).expect("start watcher");

    // Archivo ignorado dentro de .obsidian no debe disparar eventos
    fs::write(vault.join(".obsidian/ignored.md"), "hidden").expect("write hidden");

    // Crear nota .md
    let note_path = vault.join("watched.md");
    atomic_write_file(&note_path, "# Primera versión\n").expect("create watched");

    let got_create = wait_for_event(&rx, Duration::from_secs(3), |ev| {
        matches!(ev, VaultEvent::Modified(p) if p == &note_path)
    });
    assert!(got_create, "expected Modified event on create");

    // Modificar nota .md
    atomic_write_file(&note_path, "# Segunda versión\n").expect("modify watched");
    let got_modify = wait_for_event(&rx, Duration::from_secs(3), |ev| {
        matches!(ev, VaultEvent::Modified(p) if p == &note_path)
    });
    assert!(got_modify, "expected Modified event on modify");

    // Borrar nota .md
    fs::remove_file(&note_path).expect("remove watched");
    let got_remove = wait_for_event(&rx, Duration::from_secs(3), |ev| {
        matches!(ev, VaultEvent::Removed(p) if p == &note_path)
    });
    assert!(got_remove, "expected Removed event on delete");
}

#[test]
fn ipc_server_receives_commands_cleans_stale_socket_and_drops_cleanly() {
    let dir = tempdir().expect("tempdir");
    let sock_path = dir.path().join("notespdy-test.sock");

    // Sin servidor -> Ok(false)
    assert!(!try_send_command_to(&sock_path, &IpcCommand::Ping).expect("send without server"));

    // Crear socket obsoleto (bind + drop sin borrar archivo)
    {
        let _stale = UnixListener::bind(&sock_path).expect("create stale socket");
    }
    assert!(sock_path.exists());
    assert!(!try_send_command_to(&sock_path, &IpcCommand::Ping).expect("send to stale socket"));

    // Levantar servidor: debe limpiar socket obsoleto y aceptar comandos
    let (tx, rx) = async_channel::unbounded();
    {
        let server = IpcServer::bind(sock_path.clone(), tx).expect("bind ipc server");
        assert_eq!(server.path(), sock_path.as_path());

        let sent_toggle =
            try_send_command_to(&sock_path, &IpcCommand::ToggleModal).expect("send toggle");
        assert!(sent_toggle);
        let sent_show = try_send_command_to(&sock_path, &IpcCommand::ShowModal).expect("send show");
        assert!(sent_show);
        let sent_hide = try_send_command_to(&sock_path, &IpcCommand::HideModal).expect("send hide");
        assert!(sent_hide);
        let sent_ping = try_send_command_to(&sock_path, &IpcCommand::Ping).expect("send ping");
        assert!(sent_ping);

        assert_eq!(rx.recv_blocking().expect("recv 1"), IpcCommand::ToggleModal);
        assert_eq!(rx.recv_blocking().expect("recv 2"), IpcCommand::ShowModal);
        assert_eq!(rx.recv_blocking().expect("recv 3"), IpcCommand::HideModal);
        assert_eq!(rx.recv_blocking().expect("recv 4"), IpcCommand::Ping);
    }

    // Al hacer Drop, el socket debe quedar eliminado
    assert!(!sock_path.exists());
}

#[test]
fn scoped_index_and_watcher_isolate_quick_notes_dir() {
    let dir = tempdir().expect("tempdir");
    let vault = dir.path();

    // Notas fuera de quick_notes_dir (raíz y otra subcarpeta)
    let outside_root = vault.join("root-note.md");
    fs::write(&outside_root, "---\ntitle: \"Fuera Raíz\"\n---\nNo debe listarse.\n")
        .expect("write root note");
    fs::create_dir_all(vault.join("Proyectos")).expect("mkdir Proyectos");
    let outside_sub = vault.join("Proyectos/otro.md");
    fs::write(&outside_sub, "---\ntitle: \"Fuera Sub\"\n---\nTampoco debe listarse.\n")
        .expect("write sub note");

    // quick_notes_dir no existe todavía -> scan_scoped debe crearlo automáticamente
    let quick_dir = vault.join("NoteSpdy");
    assert!(!quick_dir.exists());

    let mut index = NoteIndex::scan_scoped(vault, "NoteSpdy", true).expect("scan scoped");
    assert!(quick_dir.is_dir());
    assert_eq!(index.vault_root(), quick_dir.as_path());
    assert_eq!(index.len(), 0);

    // upsert_path debe ignorar archivos fuera de quick_notes_dir
    assert!(index.upsert_path(&outside_root).expect("upsert outside").is_none());
    assert!(index.upsert_path(&outside_sub).expect("upsert outside sub").is_none());
    assert_eq!(index.len(), 0);

    // Crear nota dentro de quick_notes_dir y re-escanear
    let created = create_note(vault, "NoteSpdy", "Nota Rápida").expect("create quick note");
    assert!(created.path.starts_with(&quick_dir));

    let rescanned = NoteIndex::scan_scoped(vault, "NoteSpdy", true).expect("rescan scoped");
    assert_eq!(rescanned.len(), 1);
    let list = rescanned.list_filtered("", &NoteFilter::All);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].title, "Nota Rápida");

    // Watcher acotado: crea subcarpeta si no existe y vigila solo quick_notes_dir
    let (tx, rx) = async_channel::unbounded();
    let _watcher = VaultWatcher::start_scoped(vault, "NoteSpdy", true, tx).expect("start scoped watcher");

    // Modificar archivo fuera de quick_notes_dir no debe producir eventos
    atomic_write_file(&outside_root, "# Cambio externo\n").expect("modify outside");
    atomic_write_file(&outside_sub, "# Cambio externo sub\n").expect("modify outside sub");
    let got_outside = wait_for_event(&rx, Duration::from_millis(250), |ev| match ev {
        VaultEvent::Modified(p) | VaultEvent::Removed(p) => p == &outside_root || p == &outside_sub,
        VaultEvent::RescanRequired => false,
    });
    assert!(!got_outside, "scoped watcher must ignore files outside quick_notes_dir");

    // Crear/modificar/borrar dentro de quick_notes_dir sí debe producir eventos
    let inside_note = quick_dir.join("inside-watch.md");
    atomic_write_file(&inside_note, "# Dentro\n").expect("create inside");
    let got_inside = wait_for_event(&rx, Duration::from_secs(3), |ev| {
        matches!(ev, VaultEvent::Modified(p) if p == &inside_note)
    });
    assert!(got_inside, "scoped watcher must detect changes inside quick_notes_dir");
}

#[test]
fn save_and_sync_note_renames_atomically_handles_collisions_and_updates_index() {
    let dir = tempdir().expect("tempdir");
    let vault = dir.path();
    let quick_dir = vault.join("NoteSpdy");

    // Sanitización de caracteres prohibidos y espacios
    assert_eq!(
        sanitize_title_filename("  Plan: Q1 / 2026 * ?   Final... "),
        "Plan- Q1 - 2026 - - Final"
    );
    assert_eq!(sanitize_title_filename("///...   "), "Nota");

    let mut index = NoteIndex::scan_scoped(vault, "NoteSpdy", true).expect("scan scoped");
    let mut note = create_note(vault, "NoteSpdy", "Borrador Inicial").expect("create note");
    index.insert(note.clone());

    let orig_path = note.path.clone();
    assert!(orig_path.exists());

    // Renombrar título con caracteres prohibidos
    note.meta.title = Some("Plan: Q1 / 2026?".to_string());
    note.body = "Contenido actualizado.\n".to_string();
    let outcome = save_and_sync_note(&mut note, &quick_dir).expect("save and sync");
    assert!(outcome.saved);
    assert_eq!(outcome.old_path.as_deref(), Some(orig_path.as_path()));
    assert!(!orig_path.exists());
    assert!(outcome.new_path.exists());
    assert_eq!(
        outcome.new_path.file_name().and_then(|s| s.to_str()),
        Some("Plan- Q1 - 2026.md")
    );

    index.rename_entry(&orig_path, note.clone());
    assert_eq!(index.len(), 1);
    assert!(index.get(&orig_path).is_none());
    assert!(index.get(&outcome.new_path).is_some());

    // Colisión de nombres -> genera " (2).md" y " (3).md" sin sobreescribir
    let mut note2 = create_note(vault, "NoteSpdy", "Otra Nota").expect("create note2");
    note2.meta.title = Some("Plan: Q1 / 2026?".to_string());
    let outcome2 = save_and_sync_note(&mut note2, &quick_dir).expect("save and sync 2");
    assert_eq!(
        outcome2.new_path.file_name().and_then(|s| s.to_str()),
        Some("Plan- Q1 - 2026 (2).md")
    );
    assert!(outcome.new_path.exists());
    assert!(outcome2.new_path.exists());

    let mut note3 = create_note(vault, "NoteSpdy", "Tercera Nota").expect("create note3");
    note3.meta.title = Some("Plan: Q1 / 2026?".to_string());
    let outcome3 = save_and_sync_note(&mut note3, &quick_dir).expect("save and sync 3");
    assert_eq!(
        outcome3.new_path.file_name().and_then(|s| s.to_str()),
        Some("Plan- Q1 - 2026 (3).md")
    );
    assert!(outcome3.new_path.exists());

    // NoteFilter::Recent ordena estrictamente por updated descendente sin agrupar fijadas arriba
    let older = DateTime::parse_from_rfc3339("2026-12-20T10:00:00+00:00").expect("dt");
    let newer = DateTime::parse_from_rfc3339("2026-12-22T12:00:00+00:00").expect("dt");
    note.meta.notespdy_pinned = true;
    note.meta.updated = Some(older);
    note2.meta.notespdy_pinned = false;
    note2.meta.updated = Some(newer);
    index.insert(note);
    index.insert(note2);

    let recent = index.list_filtered("", &NoteFilter::Recent);
    assert_eq!(recent[0].path, outcome2.new_path);
}

#[test]
fn reverse_title_sync_from_obsidian_rename_and_safe_delete_note() {
    let dir = tempdir().expect("tempdir");
    let vault = dir.path();
    let quick_dir = vault.join("NoteSpdy");
    fs::create_dir_all(&quick_dir).expect("mkdir quick");

    // 1. Nota renombrada desde Obsidian (archivo renombrado de "Viejo Titulo.md" a "Nuevo Desde Obsidian.md")
    let old_path = quick_dir.join("Viejo Titulo.md");
    let raw = "---\ntitle: \"Viejo Titulo\"\n---\nTexto de la nota.\n";
    fs::write(&old_path, raw).expect("write old");

    let index = NoteIndex::scan_scoped(vault, "NoteSpdy", true).expect("scan");
    let old_hash = content_hash(raw);
    let found = index.find_by_content_hash(old_hash).expect("find by hash");
    let prev_stem = found
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_string);

    let renamed_path = quick_dir.join("Nuevo Desde Obsidian.md");
    fs::rename(&old_path, &renamed_path).expect("obsidian rename");

    let mut reloaded = parse_note(
        &fs::read_to_string(&renamed_path).expect("read renamed"),
        renamed_path.clone(),
        PathBuf::from("Nuevo Desde Obsidian.md"),
    );
    assert!(sync_title_from_filename_if_renamed(
        &mut reloaded,
        prev_stem.as_deref()
    ));
    assert_eq!(reloaded.meta.title.as_deref(), Some("Nuevo Desde Obsidian"));

    // 2. Nota sin título en frontmatter adopta el stem del archivo
    let no_title_path = quick_dir.join("Sin Frontmatter Title.md");
    let mut no_title = parse_note(
        "Cuerpo libre\n",
        no_title_path.clone(),
        PathBuf::from("Sin Frontmatter Title.md"),
    );
    assert!(sync_title_from_filename_if_renamed(&mut no_title, None));
    assert_eq!(no_title.meta.title.as_deref(), Some("Sin Frontmatter Title"));

    // 3. Eliminación segura con delete_note
    delete_note(&renamed_path).expect("delete markdown note");
    assert!(!renamed_path.exists());
    // Idempotente si ya no existe
    delete_note(&renamed_path).expect("delete already removed note");

    // Rechaza archivos no-.md
    let txt_path = quick_dir.join("importante.txt");
    fs::write(&txt_path, "no borrar").expect("write txt");
    assert!(delete_note(&txt_path).is_err());
    assert!(txt_path.exists());
}

#[test]
fn ipc_bind_cleans_orphan_and_unresponsive_sockets_and_retries() {
    let dir = tempdir().expect("tempdir");
    let sock_path = dir.path().join("orphan.sock");

    // Caso 1: socket con listener activo que NO responde al handshake (simula proceso colgado)
    let hung_listener = UnixListener::bind(&sock_path).expect("bind hung listener");
    assert!(!try_send_command_to_with_retry(&sock_path, &IpcCommand::Ping, 2, Duration::from_millis(20))
        .expect("send to hung socket"));

    // IpcServer::bind debe detectar que no responde al handshake Ping, limpiar el socket y enlazar
    let (tx, rx) = async_channel::unbounded();
    let server = IpcServer::bind(sock_path.clone(), tx).expect("bind after cleaning hung socket");
    drop(hung_listener);

    assert!(
        try_send_command_to_with_retry(
            server.path(),
            &IpcCommand::ToggleModal,
            3,
            Duration::from_millis(20)
        )
        .expect("send toggle with retry")
    );
    assert_eq!(rx.recv_blocking().expect("recv toggle"), IpcCommand::ToggleModal);
}

fn wait_for_event<F>(rx: &async_channel::Receiver<VaultEvent>, timeout: Duration, pred: F) -> bool
where
    F: Fn(&VaultEvent) -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match rx.try_recv() {
            Ok(ev) => {
                if pred(&ev) {
                    return true;
                }
            }
            Err(async_channel::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(async_channel::TryRecvError::Closed) => return false,
        }
    }
    false
}

//! Núcleo de notas Markdown, frontmatter Obsidian, índice en memoria y file watcher.

pub mod index;
pub mod note;
pub mod storage;
pub mod watcher;

pub use index::{NoteFilter, NoteIndex, NoteSummary};
pub use note::{
    Note, NoteFileRef, NoteMeta, content_hash, parse_note, serialize_note,
    sync_title_from_filename_if_renamed,
};
pub use storage::{
    SaveOutcome, atomic_write_file, create_note, delete_note, sanitize_title_filename,
    save_and_sync_note, save_note,
};
pub use watcher::{VaultEvent, VaultWatcher};

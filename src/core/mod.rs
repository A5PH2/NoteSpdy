//! Núcleo de notas Markdown, frontmatter Obsidian, índice en memoria y file watcher.

pub mod index;
pub mod note;
pub mod storage;
pub mod theme;
pub mod watcher;

pub use index::{NoteFilter, NoteIndex, NoteSummary};
pub use note::{
    Note, NoteFileRef, NoteMeta, PendingFile, abbreviate_home, content_hash, parse_note,
    serialize_note, sync_title_from_filename_if_renamed,
};
pub use storage::{
    DEFAULT_PREVIEW_MAX_BYTES, FilePreview, SaveOutcome, atomic_write_file, create_note,
    delete_note, open_pending_file, open_pending_file_with, read_file_preview,
    sanitize_title_filename, save_and_sync_note, save_note,
};
pub use theme::{DynamicPalette, Rgb, ThemeWatcher, build_dynamic_css};
pub use watcher::{VaultEvent, VaultWatcher};

pub mod encoding;
pub mod formatter;
pub mod large_file;
pub mod outline;
pub mod safe_io;
pub mod watcher;

pub use encoding::{
    DecodedTextMeta, LineEnding, decode_bytes, detect_language_from_path, detect_line_ending,
    encode_text, is_likely_binary, normalize_line_endings,
};
pub use formatter::format_with_external_tool;
pub use large_file::{LargeFileLine, LargeFileMatch, LargeFileReader, TailUpdate};
pub use outline::{DocumentSymbol, SymbolKind, extract_symbols};
pub use safe_io::{FileFingerprint, LoadedDocument, SaveOutcome, load_document, save_document_safe};
pub use watcher::{CoalescedFsBatch, CoalescedWatcher, DeferredInvalidation};

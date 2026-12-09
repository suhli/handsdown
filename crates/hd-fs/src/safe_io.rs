use crate::encoding::{DecodedTextMeta, decode_bytes, encode_text};
use anyhow::{Context, Result};
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileFingerprint {
    pub len: u64,
    pub modified_nanos: u128,
    pub content_hash: u64,
}

impl FileFingerprint {
    pub fn from_path(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)
            .with_context(|| format!("failed to read {} for fingerprint", path.display()))?;
        let meta = fs::metadata(path)?;
        let modified_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Ok(Self {
            len: bytes.len() as u64,
            modified_nanos,
            content_hash: fnv1a64(&bytes),
        })
    }

    pub fn from_bytes(bytes: &[u8], modified_nanos: u128) -> Self {
        Self {
            len: bytes.len() as u64,
            modified_nanos,
            content_hash: fnv1a64(bytes),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoadedDocument {
    pub text: String,
    pub meta: DecodedTextMeta,
    pub fingerprint: FileFingerprint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved { new_fingerprint: FileFingerprint },
    ExternalConflict { disk_fingerprint: FileFingerprint },
}

pub fn load_document(path: &Path) -> Result<LoadedDocument> {
    let bytes =
        fs::read(path).with_context(|| format!("failed to load file {}", path.display()))?;
    let fs_meta = fs::metadata(path)?;
    let modified_nanos = fs_meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let fingerprint = FileFingerprint::from_bytes(&bytes, modified_nanos);
    let (text, meta) = decode_bytes(&bytes);
    Ok(LoadedDocument {
        text,
        meta,
        fingerprint,
    })
}

/// Safely saves a document atomically (temp file + rename) while preventing silent overwrites
/// when an external tool/agent modified the file on disk since `expected_fingerprint`.
pub fn save_document_safe(
    path: &Path,
    text: &str,
    meta: DecodedTextMeta,
    expected_fingerprint: Option<FileFingerprint>,
    overwrite_external: bool,
) -> Result<SaveOutcome> {
    if !overwrite_external && path.exists() {
        if let Some(expected) = expected_fingerprint {
            let current = FileFingerprint::from_path(path)?;
            if current.content_hash != expected.content_hash {
                return Ok(SaveOutcome::ExternalConflict {
                    disk_fingerprint: current,
                });
            }
        }
    }

    let bytes = encode_text(text, meta);
    atomic_write(path, &bytes)?;
    let new_fingerprint = FileFingerprint::from_path(path)?;
    Ok(SaveOutcome::Saved { new_fingerprint })
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp_path = parent.join(format!(".{file_name}.handsdown.tmp"));
    fs::write(&tmp_path, bytes)
        .with_context(|| format!("failed to write temp file {}", tmp_path.display()))?;

    // On Windows fs::rename replaces existing files via MoveFileExW in std, fallback if locked
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "failed to atomically replace {} with {}",
                path.display(),
                tmp_path.display()
            )
        });
    }
    Ok(())
}

pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prevents_silent_overwrite_on_external_modification() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("code.rs");
        fs::write(&file, "fn main() { println!(\"v1\"); }\n").unwrap();

        let doc = load_document(&file).unwrap();

        // Simulate external Agent modifying file on disk
        fs::write(&file, "fn main() { println!(\"agent_v2\"); }\n").unwrap();

        // Attempting non-forced save MUST report conflict and NOT overwrite disk
        let outcome = save_document_safe(
            &file,
            "fn main() { println!(\"user_local\"); }\n",
            doc.meta,
            Some(doc.fingerprint),
            false,
        )
        .unwrap();
        assert!(matches!(outcome, SaveOutcome::ExternalConflict { .. }));
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "fn main() { println!(\"agent_v2\"); }\n"
        );

        // Explicit user-confirmed overwrite succeeds
        let forced = save_document_safe(
            &file,
            "fn main() { println!(\"user_local\"); }\n",
            doc.meta,
            Some(doc.fingerprint),
            true,
        )
        .unwrap();
        assert!(matches!(forced, SaveOutcome::Saved { .. }));
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "fn main() { println!(\"user_local\"); }\n"
        );
    }
}

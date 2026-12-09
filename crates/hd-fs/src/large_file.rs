use anyhow::{Context, Result};
use hd_core::CancelToken;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// One indexed line offset every `LINE_INDEX_STRIDE` lines.
/// Even for a 10GB file with ~150M lines, storing 1 u64 every 1024 lines uses only ~1.1MB!
pub const LINE_INDEX_STRIDE: usize = 1024;
const MAX_INDEX_CHECKPOINTS: usize = 512_000;
const CHUNK_SIZE: usize = 1024 * 1024; // 1 MiB chunked IO

#[derive(Debug, Clone)]
pub struct LargeFileLine {
    pub line_number: usize, // 1-based
    pub byte_offset: u64,
    pub total_line_bytes: usize,
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct LargeFileMatch {
    pub byte_offset: u64,
    pub approx_line: Option<usize>,
    pub preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailUpdate {
    Unchanged,
    Appended {
        from_offset: u64,
        new_size: u64,
        preview: String,
    },
    TruncatedOrRotated {
        new_size: u64,
    },
}

/// Dedicated Large File reader capable of browsing >10GB files with bounded memory.
/// Never loads the entire file into memory. Uses chunked IO + lazy sparse line index.
pub struct LargeFileReader {
    path: PathBuf,
    file_size: u64,
    /// Checkpoint `i` holds the byte offset of 0-based line `i * LINE_INDEX_STRIDE`.
    sparse_offsets: Vec<u64>,
    indexed_up_to_offset: u64,
    indexed_lines_count: usize,
    fully_indexed: bool,
    tail_offset: u64,
}

impl LargeFileReader {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let meta = fs::metadata(&path)
            .with_context(|| format!("failed to stat large file {}", path.display()))?;
        let file_size = meta.len();
        Ok(Self {
            path,
            file_size,
            sparse_offsets: vec![0],
            indexed_up_to_offset: 0,
            indexed_lines_count: 0,
            fully_indexed: file_size == 0,
            tail_offset: file_size,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    pub fn known_line_count(&self) -> usize {
        self.indexed_lines_count
    }

    pub fn is_fully_indexed(&self) -> bool {
        self.fully_indexed
    }

    pub fn index_memory_bytes(&self) -> usize {
        self.sparse_offsets.capacity() * std::mem::size_of::<u64>()
    }

    /// Lazily advances the sparse line index until `target_line` (0-based) is covered or EOF is reached.
    pub fn ensure_indexed_to_line(&mut self, target_line: usize) -> Result<()> {
        if self.fully_indexed || target_line < self.indexed_lines_count {
            return Ok(());
        }

        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.indexed_up_to_offset))?;
        let mut buf = vec![0u8; CHUNK_SIZE];
        let mut offset = self.indexed_up_to_offset;
        let mut lines = self.indexed_lines_count;

        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                self.fully_indexed = true;
                self.file_size = offset;
                break;
            }
            for (idx, &b) in buf[..n].iter().enumerate() {
                if b == b'\n' {
                    lines += 1;
                    let next_line_offset = offset + idx as u64 + 1;
                    if lines % LINE_INDEX_STRIDE == 0
                        && self.sparse_offsets.len() < MAX_INDEX_CHECKPOINTS
                    {
                        self.sparse_offsets.push(next_line_offset);
                    }
                }
            }
            offset += n as u64;
            if lines > target_line {
                break;
            }
        }

        self.indexed_up_to_offset = offset;
        self.indexed_lines_count = lines;
        Ok(())
    }

    /// Reads a viewport window of lines starting at 0-based `start_line`, safely clamping ultra-long
    /// single lines (e.g., minified JSON/SQL/Log lines) to `max_line_bytes`.
    pub fn read_lines_window(
        &mut self,
        start_line: usize,
        max_lines: usize,
        max_line_bytes: usize,
    ) -> Result<Vec<LargeFileLine>> {
        self.ensure_indexed_to_line(start_line.saturating_add(max_lines))?;

        let checkpoint_idx =
            (start_line / LINE_INDEX_STRIDE).min(self.sparse_offsets.len().saturating_sub(1));
        let mut current_line = checkpoint_idx * LINE_INDEX_STRIDE;
        let mut current_offset = self.sparse_offsets[checkpoint_idx];

        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(current_offset))?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);

        // Fast-forward from checkpoint to start_line
        while current_line < start_line {
            let skipped = skip_until_newline(&mut reader)?;
            if skipped == 0 {
                return Ok(Vec::new());
            }
            current_offset += skipped as u64;
            current_line += 1;
        }

        let mut result = Vec::with_capacity(max_lines);
        for _ in 0..max_lines {
            let (slice, total_bytes, eof) = read_clamped_line(&mut reader, max_line_bytes)?;
            if eof && total_bytes == 0 {
                break;
            }
            let truncated = total_bytes > slice.len();
            let text = String::from_utf8_lossy(&slice)
                .trim_end_matches(['\r', '\n'])
                .to_string();
            result.push(LargeFileLine {
                line_number: current_line + 1,
                byte_offset: current_offset,
                total_line_bytes: total_bytes,
                text,
                truncated,
            });
            current_offset += total_bytes as u64;
            current_line += 1;
            if eof {
                break;
            }
        }
        Ok(result)
    }

    /// Reads a raw UTF-8 lossy window starting at an arbitrary byte offset (for Offset Jump).
    pub fn read_at_offset(&self, byte_offset: u64, max_bytes: usize) -> Result<String> {
        let mut file = File::open(&self.path)?;
        let clamped = byte_offset.min(self.file_size);
        file.seek(SeekFrom::Start(clamped))?;
        let mut buf = vec![0u8; max_bytes.min(256 * 1024)];
        let n = file.read(&mut buf)?;
        buf.truncate(n);
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    /// Streams chunked substring search without loading the whole file into memory.
    pub fn search_chunked(
        &self,
        needle: &str,
        case_sensitive: bool,
        max_matches: usize,
        cancel: &CancelToken,
    ) -> Result<Vec<LargeFileMatch>> {
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let needle_bytes: Vec<u8> = if case_sensitive {
            needle.as_bytes().to_vec()
        } else {
            needle.to_ascii_lowercase().into_bytes()
        };
        let overlap = needle_bytes.len().saturating_sub(1);

        let mut file = File::open(&self.path)?;
        let mut buf = vec![0u8; CHUNK_SIZE + overlap];
        let mut carry = 0usize;
        let mut file_offset: u64 = 0;
        let mut matches = Vec::new();

        loop {
            if cancel.is_cancelled() || matches.len() >= max_matches {
                break;
            }
            let n = file.read(&mut buf[carry..carry + CHUNK_SIZE])?;
            if n == 0 {
                break;
            }
            let total = carry + n;
            let hay = &buf[..total];

            let mut pos = 0;
            while pos + needle_bytes.len() <= total {
                if cancel.is_cancelled() || matches.len() >= max_matches {
                    break;
                }
                let matched = if case_sensitive {
                    &hay[pos..pos + needle_bytes.len()] == needle_bytes.as_slice()
                } else {
                    hay[pos..pos + needle_bytes.len()]
                        .iter()
                        .zip(&needle_bytes)
                        .all(|(a, b)| a.to_ascii_lowercase() == *b)
                };
                if matched {
                    let abs_offset = file_offset + pos as u64 - carry as u64;
                    let start = pos.saturating_sub(32);
                    let end = (pos + needle_bytes.len() + 64).min(total);
                    let preview = String::from_utf8_lossy(&hay[start..end])
                        .replace(['\r', '\n'], " ");
                    matches.push(LargeFileMatch {
                        byte_offset: abs_offset,
                        approx_line: self.estimate_line_for_offset(abs_offset),
                        preview,
                    });
                    pos += needle_bytes.len();
                } else {
                    pos += 1;
                }
            }

            if overlap > 0 && total >= overlap {
                buf.copy_within(total - overlap..total, 0);
                carry = overlap;
            } else {
                carry = 0;
            }
            file_offset += n as u64;
        }

        Ok(matches)
    }

    /// Polls the file for Tail Follow: handles append growth, truncation, and log rotation.
    pub fn poll_tail_follow(&mut self, max_preview_bytes: usize) -> Result<TailUpdate> {
        let meta = fs::metadata(&self.path)?;
        let current_size = meta.len();
        if current_size == self.tail_offset {
            return Ok(TailUpdate::Unchanged);
        }
        if current_size < self.tail_offset {
            // File was truncated or rotated — reset sparse index cleanly!
            self.file_size = current_size;
            self.tail_offset = current_size;
            self.sparse_offsets = vec![0];
            self.indexed_up_to_offset = 0;
            self.indexed_lines_count = 0;
            self.fully_indexed = current_size == 0;
            return Ok(TailUpdate::TruncatedOrRotated {
                new_size: current_size,
            });
        }

        let from = self.tail_offset;
        let delta = (current_size - from) as usize;
        let to_read = delta.min(max_preview_bytes.max(1024));
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(current_size - to_read as u64))?;
        let mut buf = vec![0u8; to_read];
        let n = file.read(&mut buf)?;
        buf.truncate(n);

        self.file_size = current_size;
        self.tail_offset = current_size;
        self.fully_indexed = false;

        Ok(TailUpdate::Appended {
            from_offset: from,
            new_size: current_size,
            preview: String::from_utf8_lossy(&buf).into_owned(),
        })
    }

    fn estimate_line_for_offset(&self, offset: u64) -> Option<usize> {
        let idx = self.sparse_offsets.partition_point(|&o| o <= offset);
        if idx == 0 {
            Some(1)
        } else {
            Some((idx - 1) * LINE_INDEX_STRIDE + 1)
        }
    }
}

fn skip_until_newline<R: Read>(reader: &mut BufReader<R>) -> Result<usize> {
    let mut skipped = 0usize;
    let mut byte = [0u8; 1];
    loop {
        let n = reader.read(&mut byte)?;
        if n == 0 {
            return Ok(skipped);
        }
        skipped += 1;
        if byte[0] == b'\n' {
            return Ok(skipped);
        }
    }
}

fn read_clamped_line<R: Read>(
    reader: &mut BufReader<R>,
    max_line_bytes: usize,
) -> Result<(Vec<u8>, usize, bool)> {
    let mut kept = Vec::with_capacity(max_line_bytes.min(4096));
    let mut total = 0usize;
    let mut byte = [0u8; 1];
    loop {
        let n = reader.read(&mut byte)?;
        if n == 0 {
            return Ok((kept, total, true));
        }
        total += 1;
        if kept.len() < max_line_bytes {
            kept.push(byte[0]);
        }
        if byte[0] == b'\n' {
            return Ok((kept, total, false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn sparse_index_reads_window_handles_giant_lines_and_tail_rotation() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("huge.log");
        {
            let mut f = File::create(&log_path).unwrap();
            for i in 0..2500 {
                writeln!(f, "line-{i}: payload value {}", i * 10).unwrap();
            }
            // Add a huge single line (100KB)
            let giant = "x".repeat(100_000);
            writeln!(f, "{giant}").unwrap();
        }

        let mut reader = LargeFileReader::open(&log_path).unwrap();
        let win = reader.read_lines_window(2498, 4, 256).unwrap();
        assert_eq!(win.len(), 3);
        assert_eq!(win[0].line_number, 2499);
        assert!(win[0].text.starts_with("line-2498:"));
        assert_eq!(win[2].line_number, 2501);
        assert!(win[2].truncated);
        assert!(win[2].total_line_bytes >= 100_000);

        let hits = reader
            .search_chunked("line-2499", true, 10, &CancelToken::new())
            .unwrap();
        assert_eq!(hits.len(), 1);

        // Append for tail follow
        {
            let mut f = fs::OpenOptions::new().append(true).open(&log_path).unwrap();
            writeln!(f, "TAIL_EVENT_42").unwrap();
        }
        let upd = reader.poll_tail_follow(4096).unwrap();
        assert!(matches!(upd, TailUpdate::Appended { preview, .. } if preview.contains("TAIL_EVENT_42")));

        // Truncate / rotate
        fs::write(&log_path, "rotated\n").unwrap();
        let rot = reader.poll_tail_follow(4096).unwrap();
        assert!(matches!(rot, TailUpdate::TruncatedOrRotated { new_size: 8 }));
    }
}

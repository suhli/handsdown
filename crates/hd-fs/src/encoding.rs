use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
    Cr,
}

impl LineEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::CrLf => "\r\n",
            LineEnding::Cr => "\r",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CRLF",
            LineEnding::Cr => "CR",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodedTextMeta {
    pub encoding_name: &'static str,
    pub had_bom: bool,
    pub line_ending: LineEnding,
    pub is_binary: bool,
}

pub fn is_likely_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(8192)];
    if sample.starts_with(&[0xFF, 0xFE]) || sample.starts_with(&[0xFE, 0xFF]) {
        // UTF-16 BOM
        return false;
    }
    sample.contains(&0)
}

pub fn detect_line_ending(text: &str) -> LineEnding {
    let mut crlf = 0usize;
    let mut lf = 0usize;
    let mut cr = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (crlf + lf + cr) < 256 {
        match bytes[i] {
            b'\r' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    crlf += 1;
                    i += 2;
                    continue;
                }
                cr += 1;
            }
            b'\n' => lf += 1,
            _ => {}
        }
        i += 1;
    }
    if crlf >= lf && crlf > 0 {
        LineEnding::CrLf
    } else if lf > 0 {
        LineEnding::Lf
    } else if cr > 0 {
        LineEnding::Cr
    } else if cfg!(target_os = "windows") {
        LineEnding::CrLf
    } else {
        LineEnding::Lf
    }
}

pub fn decode_bytes(bytes: &[u8]) -> (String, DecodedTextMeta) {
    if is_likely_binary(bytes) {
        return (
            String::new(),
            DecodedTextMeta {
                encoding_name: "binary",
                had_bom: false,
                line_ending: LineEnding::Lf,
                is_binary: true,
            },
        );
    }

    if let Some((enc, bom_len)) = Encoding::for_bom(bytes) {
        let (cow, _, _) = enc.decode(&bytes[bom_len..]);
        let text = cow.into_owned();
        let line_ending = detect_line_ending(&text);
        return (
            text,
            DecodedTextMeta {
                encoding_name: enc.name(),
                had_bom: true,
                line_ending,
                is_binary: false,
            },
        );
    }

    if let Ok(utf8) = std::str::from_utf8(bytes) {
        let line_ending = detect_line_ending(utf8);
        return (
            utf8.to_string(),
            DecodedTextMeta {
                encoding_name: UTF_8.name(),
                had_bom: false,
                line_ending,
                is_binary: false,
            },
        );
    }

    // Fallback to GB18030 if valid, otherwise UTF-8 lossy
    let (gb_cow, _, gb_had_errors) = encoding_rs::GB18030.decode(bytes);
    if !gb_had_errors {
        let text = gb_cow.into_owned();
        let line_ending = detect_line_ending(&text);
        return (
            text,
            DecodedTextMeta {
                encoding_name: encoding_rs::GB18030.name(),
                had_bom: false,
                line_ending,
                is_binary: false,
            },
        );
    }

    let text = String::from_utf8_lossy(bytes).into_owned();
    let line_ending = detect_line_ending(&text);
    (
        text,
        DecodedTextMeta {
            encoding_name: UTF_8.name(),
            had_bom: false,
            line_ending,
            is_binary: false,
        },
    )
}

pub fn encode_text(text: &str, meta: DecodedTextMeta) -> Vec<u8> {
    let normalized = normalize_line_endings(text, meta.line_ending);
    let mut out = Vec::new();
    match meta.encoding_name {
        "UTF-16LE" => {
            if meta.had_bom {
                out.extend_from_slice(&[0xFF, 0xFE]);
            }
            for u in normalized.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
            let _ = UTF_16LE;
        }
        "UTF-16BE" => {
            if meta.had_bom {
                out.extend_from_slice(&[0xFE, 0xFF]);
            }
            for u in normalized.encode_utf16() {
                out.extend_from_slice(&u.to_be_bytes());
            }
            let _ = UTF_16BE;
        }
        name => {
            if meta.had_bom && name == "UTF-8" {
                out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            }
            if let Some(enc) = Encoding::for_label(name.as_bytes()) {
                let (encoded, _, _) = enc.encode(&normalized);
                out.extend_from_slice(&encoded);
            } else {
                out.extend_from_slice(normalized.as_bytes());
            }
        }
    }
    out
}

pub fn normalize_line_endings(text: &str, target: LineEnding) -> String {
    let lf = text.replace("\r\n", "\n").replace('\r', "\n");
    match target {
        LineEnding::Lf => lf,
        LineEnding::CrLf => lf.replace('\n', "\r\n"),
        LineEnding::Cr => lf.replace('\n', "\r"),
    }
}

pub fn detect_language_from_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("rs") => "rust",
        Some("ts") => "typescript",
        Some("tsx") => "tsx",
        Some("js" | "mjs" | "cjs") => "javascript",
        Some("jsx") => "javascript",
        Some("py" | "pyi") => "python",
        Some("go") => "go",
        Some("c" | "h") => "c",
        Some("cc" | "cpp" | "cxx" | "hpp" | "hxx") => "cpp",
        Some("cs") => "csharp",
        Some("java") => "java",
        Some("kt" | "kts") => "kotlin",
        Some("swift") => "swift",
        Some("rb") => "ruby",
        Some("php") => "php",
        Some("json" | "jsonc") => "json",
        Some("toml") => "toml",
        Some("yaml" | "yml") => "yaml",
        Some("md" | "markdown") => "markdown",
        Some("html" | "htm") => "html",
        Some("css") => "css",
        Some("sql") => "sql",
        Some("sh" | "bash" | "zsh") => "bash",
        Some("diff" | "patch") => "diff",
        Some("zig") => "zig",
        Some("lua") => "lua",
        Some("proto") => "proto",
        _ => {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if name == "makefile" {
                "make"
            } else if name == "cmakelists.txt" {
                "cmake"
            } else {
                "plaintext"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_utf8_bom_and_crlf_and_roundtrips() {
        let raw = b"\xEF\xBB\xBFhello\r\nworld\r\n";
        let (text, meta) = decode_bytes(raw);
        assert!(meta.had_bom);
        assert_eq!(meta.encoding_name, "UTF-8");
        assert_eq!(meta.line_ending, LineEnding::CrLf);
        assert_eq!(text, "hello\r\nworld\r\n");

        let re = encode_text("hello\nworld\n", meta);
        assert_eq!(re, raw);
    }

    #[test]
    fn detects_binary_files() {
        let (_, meta) = decode_bytes(&[0x7f, b'E', b'L', b'F', 0, 1, 2]);
        assert!(meta.is_binary);
    }
}

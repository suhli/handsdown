use anyhow::Result;
use chrono::{DateTime, Utc};
use hd_core::TerminalProfile;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k", content = "v")]
pub enum TermColor {
    DefaultFg,
    DefaultBg,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CellStyle {
    pub fg: Option<TermColor>,
    pub bg: Option<TermColor>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub strikeout: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyledSpan {
    pub text: String,
    #[serde(default)]
    pub style: CellStyle,
}

/// A logical terminal line preserved independently of terminal column width so
/// restored snapshots reflow cleanly whenever the pane is resized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogicalLine {
    pub spans: Vec<StyledSpan>,
}

impl LogicalLine {
    pub fn plain_text(&self) -> String {
        let mut s = String::new();
        for span in &self.spans {
            s.push_str(&span.text);
        }
        s
    }

    pub fn is_empty(&self) -> bool {
        self.spans.iter().all(|s| s.text.is_empty())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalSnapshot {
    pub id: String,
    pub tab_title: String,
    pub profile: TerminalProfile,
    pub last_cwd: Option<String>,
    pub saved_at: DateTime<Utc>,
    pub logical_lines: Vec<LogicalLine>,
    /// Populated only from Shell Integration (OSC 133), never raw stdin.
    #[serde(default)]
    pub command_history: Vec<String>,
}

/// Converts logical lines into ANSI SGR escape sequences separated by `\r\n` so that
/// replaying them into a fresh `alacritty_terminal::Term` preserves colors/styles AND
/// allows full native reflow on any future resize!
pub fn logical_lines_to_ansi_replay(lines: &[LogicalLine]) -> Vec<u8> {
    let mut out = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let mut last_style = CellStyle::default();
        for span in &line.spans {
            if span.style != last_style {
                emit_sgr(&mut out, span.style);
                last_style = span.style;
            }
            out.extend_from_slice(span.text.as_bytes());
        }
        if last_style != CellStyle::default() {
            out.extend_from_slice(b"\x1b[0m");
        }
        if idx + 1 < lines.len() {
            out.extend_from_slice(b"\r\n");
        }
    }
    out
}

fn emit_sgr(out: &mut Vec<u8>, style: CellStyle) {
    out.extend_from_slice(b"\x1b[0");
    if style.bold {
        out.extend_from_slice(b";1");
    }
    if style.dim {
        out.extend_from_slice(b";2");
    }
    if style.italic {
        out.extend_from_slice(b";3");
    }
    if style.underline {
        out.extend_from_slice(b";4");
    }
    if style.inverse {
        out.extend_from_slice(b";7");
    }
    if style.strikeout {
        out.extend_from_slice(b";9");
    }
    if let Some(fg) = style.fg {
        match fg {
            TermColor::DefaultFg | TermColor::DefaultBg => {}
            TermColor::Indexed(n) => {
                out.extend_from_slice(format!(";38;5;{n}").as_bytes());
            }
            TermColor::Rgb(r, g, b) => {
                out.extend_from_slice(format!(";38;2;{r};{g};{b}").as_bytes());
            }
        }
    }
    if let Some(bg) = style.bg {
        match bg {
            TermColor::DefaultFg | TermColor::DefaultBg => {}
            TermColor::Indexed(n) => {
                out.extend_from_slice(format!(";48;5;{n}").as_bytes());
            }
            TermColor::Rgb(r, g, b) => {
                out.extend_from_slice(format!(";48;2;{r};{g};{b}").as_bytes());
            }
        }
    }
    out.push(b'm');
}

/// Reflows logical lines into visual rows of `cols` width (handling double-width CJK characters).
pub fn reflow_logical_lines(lines: &[LogicalLine], cols: usize) -> Vec<String> {
    let cols = cols.max(1);
    let mut rows = Vec::new();
    for line in lines {
        let plain = line.plain_text();
        if plain.is_empty() {
            rows.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut width = 0usize;
        for ch in plain.chars() {
            let cw = char_display_width(ch);
            if width + cw > cols && width > 0 {
                rows.push(std::mem::take(&mut current));
                width = 0;
            }
            current.push(ch);
            width += cw;
        }
        rows.push(current);
    }
    rows
}

fn char_display_width(c: char) -> usize {
    // Fast CJK / fullwidth check
    let u = c as u32;
    if (0x1100..=0x115F).contains(&u)
        || (0x2E80..=0xA4CF).contains(&u)
        || (0xAC00..=0xD7A3).contains(&u)
        || (0xF900..=0xFAFF).contains(&u)
        || (0xFE10..=0xFE6F).contains(&u)
        || (0xFF00..=0xFF60).contains(&u)
        || (0xFFE0..=0xFFE6).contains(&u)
        || (0x20000..=0x2FFFD).contains(&u)
    {
        2
    } else {
        1
    }
}

pub fn snapshot_dir() -> PathBuf {
    hd_core::AppConfig::data_dir().join("terminal-snapshots")
}

pub fn snapshot_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

pub fn save_snapshot(dir: &Path, snapshot: &TerminalSnapshot, max_disk_mb: u64) -> Result<()> {
    fs::create_dir_all(dir)?;
    let target = snapshot_path(dir, &snapshot.id);
    let tmp = dir.join(format!(".{}.json.tmp", snapshot.id));
    let data = serde_json::to_vec(snapshot)?;
    fs::write(&tmp, data)?;
    fs::rename(&tmp, &target)?;
    enforce_disk_budget(dir, max_disk_mb.saturating_mul(1024 * 1024))?;
    Ok(())
}

pub fn load_snapshot(dir: &Path, id: &str) -> Result<Option<TerminalSnapshot>> {
    let target = snapshot_path(dir, id);
    if !target.exists() {
        return Ok(None);
    }
    let bytes = fs::read(&target)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

pub fn delete_snapshot(dir: &Path, id: &str) -> Result<()> {
    let target = snapshot_path(dir, id);
    if target.exists() {
        fs::remove_file(target)?;
    }
    Ok(())
}

pub fn clear_all_snapshots(dir: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.path().extension().and_then(|e| e.to_str()) == Some("json") {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(())
}

fn enforce_disk_budget(dir: &Path, max_bytes: u64) -> Result<()> {
    if max_bytes == 0 || !dir.exists() {
        return Ok(());
    }
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            let len = meta.len();
            let modified = meta
                .modified()
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            total = total.saturating_add(len);
            files.push((path, len, modified));
        }
    }
    if total <= max_bytes {
        return Ok(());
    }
    // Evict oldest snapshots first
    files.sort_by_key(|(_, _, m)| *m);
    for (path, len, _) in files {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hd_core::ShellKind;
    use std::collections::HashMap;

    #[test]
    fn snapshot_saves_restores_and_reflows_cjk_and_ansi() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = TerminalSnapshot {
            id: "tab-1".into(),
            tab_title: "PowerShell".into(),
            profile: TerminalProfile {
                id: "powershell".into(),
                name: "Windows PowerShell".into(),
                kind: ShellKind::PowerShell,
                program: "powershell.exe".into(),
                args: vec![],
                env: HashMap::new(),
                initial_cwd: None,
            },
            last_cwd: Some(r"D:\Projects\handsdown".into()),
            saved_at: Utc::now(),
            logical_lines: vec![
                LogicalLine {
                    spans: vec![
                        StyledSpan {
                            text: "error: ".into(),
                            style: CellStyle {
                                fg: Some(TermColor::Rgb(255, 80, 80)),
                                bold: true,
                                ..Default::default()
                            },
                        },
                        StyledSpan {
                            text: "abcdefghijklmnop".into(),
                            style: CellStyle::default(),
                        },
                    ],
                },
                LogicalLine {
                    spans: vec![StyledSpan {
                        text: "中文宽度测试".into(),
                        style: CellStyle::default(),
                    }],
                },
            ],
            command_history: vec!["cargo test".into()],
        };

        save_snapshot(tmp.path(), &snap, 10).unwrap();
        let loaded = load_snapshot(tmp.path(), "tab-1").unwrap().unwrap();
        assert_eq!(loaded.last_cwd.as_deref(), Some(r"D:\Projects\handsdown"));

        let narrow = reflow_logical_lines(&loaded.logical_lines, 10);
        // "error: abcdefghijklmnop" (23 chars) -> 3 rows at width 10; "中文宽度测试" (12 cells) -> 2 rows
        assert_eq!(narrow.len(), 5);

        let wide = reflow_logical_lines(&loaded.logical_lines, 80);
        assert_eq!(wide.len(), 2);

        let ansi = String::from_utf8(logical_lines_to_ansi_replay(&loaded.logical_lines)).unwrap();
        assert!(ansi.contains("\x1b[0;1;38;2;255;80;80merror: "));
    }
}

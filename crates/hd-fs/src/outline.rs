use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SymbolKind {
    Function,
    Struct,
    Enum,
    Trait,
    Impl,
    Class,
    Interface,
    Module,
    Constant,
    Heading,
    Section,
}

impl SymbolKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Function => "fn",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Impl => "impl",
            Self::Class => "class",
            Self::Interface => "iface",
            Self::Module => "mod",
            Self::Constant => "const",
            Self::Heading => "#",
            Self::Section => "[]",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub line: usize, // 1-based
    pub depth: usize,
}

/// Extracts document symbols strictly on-demand for a single open buffer (zero global symbol index).
pub fn extract_symbols(language: &str, text: &str) -> Vec<DocumentSymbol> {
    let mut out = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let indent = raw_line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("/*") {
            continue;
        }

        match language {
            "rust" => {
                if let Some((kind, name)) = parse_rust_symbol(trimmed) {
                    out.push(DocumentSymbol {
                        name,
                        kind,
                        line: line_no,
                        depth: indent / 4,
                    });
                }
            }
            "typescript" | "tsx" | "javascript" => {
                if let Some((kind, name)) = parse_ts_js_symbol(trimmed) {
                    out.push(DocumentSymbol {
                        name,
                        kind,
                        line: line_no,
                        depth: indent / 2,
                    });
                }
            }
            "python" => {
                if let Some((kind, name)) = parse_python_symbol(trimmed) {
                    out.push(DocumentSymbol {
                        name,
                        kind,
                        line: line_no,
                        depth: indent / 4,
                    });
                }
            }
            "go" => {
                if let Some((kind, name)) = parse_go_symbol(trimmed) {
                    out.push(DocumentSymbol {
                        name,
                        kind,
                        line: line_no,
                        depth: 0,
                    });
                }
            }
            "markdown" => {
                if trimmed.starts_with('#') {
                    let level = trimmed.chars().take_while(|&c| c == '#').count();
                    let title = trimmed[level..].trim();
                    if !title.is_empty() && level <= 6 {
                        out.push(DocumentSymbol {
                            name: title.to_string(),
                            kind: SymbolKind::Heading,
                            line: line_no,
                            depth: level.saturating_sub(1),
                        });
                    }
                }
            }
            "toml" => {
                if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() > 2 {
                    out.push(DocumentSymbol {
                        name: trimmed.trim_matches(['[', ']']).to_string(),
                        kind: SymbolKind::Section,
                        line: line_no,
                        depth: 0,
                    });
                }
            }
            _ => {
                // Generic fallback for C/C++/Java/C#/Zig/etc.
                if let Some((kind, name)) = parse_generic_symbol(trimmed) {
                    out.push(DocumentSymbol {
                        name,
                        kind,
                        line: line_no,
                        depth: indent / 4,
                    });
                }
            }
        }
    }
    out
}

fn strip_rust_vis(s: &str) -> &str {
    let s = s.strip_prefix("pub(crate) ")
        .or_else(|| s.strip_prefix("pub(super) "))
        .or_else(|| s.strip_prefix("pub "))
        .unwrap_or(s);
    let s = s.strip_prefix("async ").unwrap_or(s);
    let s = s.strip_prefix("unsafe ").unwrap_or(s);
    s.strip_prefix("const ").unwrap_or(s)
}

fn take_ident(s: &str) -> Option<String> {
    let ident: String = s
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':')
        .collect();
    if ident.is_empty() { None } else { Some(ident) }
}

fn parse_rust_symbol(trimmed: &str) -> Option<(SymbolKind, String)> {
    let body = strip_rust_vis(trimmed);
    if let Some(rest) = body.strip_prefix("fn ") {
        return Some((SymbolKind::Function, take_ident(rest)?));
    }
    if let Some(rest) = body.strip_prefix("struct ") {
        return Some((SymbolKind::Struct, take_ident(rest)?));
    }
    if let Some(rest) = body.strip_prefix("enum ") {
        return Some((SymbolKind::Enum, take_ident(rest)?));
    }
    if let Some(rest) = body.strip_prefix("trait ") {
        return Some((SymbolKind::Trait, take_ident(rest)?));
    }
    if let Some(rest) = body.strip_prefix("mod ") {
        return Some((SymbolKind::Module, take_ident(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix("impl") {
        if rest.starts_with(' ') || rest.starts_with('<') {
            let sig = trimmed
                .split('{')
                .next()
                .unwrap_or(trimmed)
                .trim()
                .to_string();
            return Some((SymbolKind::Impl, sig));
        }
    }
    None
}

fn parse_ts_js_symbol(trimmed: &str) -> Option<(SymbolKind, String)> {
    let body = trimmed
        .strip_prefix("export default ")
        .or_else(|| trimmed.strip_prefix("export "))
        .unwrap_or(trimmed);
    let body = body.strip_prefix("async ").unwrap_or(body);
    if let Some(rest) = body.strip_prefix("function ") {
        return Some((SymbolKind::Function, take_ident(rest)?));
    }
    if let Some(rest) = body.strip_prefix("class ") {
        return Some((SymbolKind::Class, take_ident(rest)?));
    }
    if let Some(rest) = body.strip_prefix("interface ") {
        return Some((SymbolKind::Interface, take_ident(rest)?));
    }
    if let Some(rest) = body.strip_prefix("enum ") {
        return Some((SymbolKind::Enum, take_ident(rest)?));
    }
    if let Some(rest) = body.strip_prefix("type ") {
        return Some((SymbolKind::Struct, take_ident(rest)?));
    }
    None
}

fn parse_python_symbol(trimmed: &str) -> Option<(SymbolKind, String)> {
    let body = trimmed.strip_prefix("async ").unwrap_or(trimmed);
    if let Some(rest) = body.strip_prefix("def ") {
        return Some((SymbolKind::Function, take_ident(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix("class ") {
        return Some((SymbolKind::Class, take_ident(rest)?));
    }
    None
}

fn parse_go_symbol(trimmed: &str) -> Option<(SymbolKind, String)> {
    if let Some(rest) = trimmed.strip_prefix("func ") {
        let rest = if rest.starts_with('(') {
            rest.split_once(')').map(|(_, r)| r.trim()).unwrap_or(rest)
        } else {
            rest
        };
        return Some((SymbolKind::Function, take_ident(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix("type ") {
        let name = take_ident(rest)?;
        let kind = if rest.contains("interface") {
            SymbolKind::Interface
        } else {
            SymbolKind::Struct
        };
        return Some((kind, name));
    }
    None
}

fn parse_generic_symbol(trimmed: &str) -> Option<(SymbolKind, String)> {
    if let Some(rest) = trimmed.strip_prefix("class ") {
        return Some((SymbolKind::Class, take_ident(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix("struct ") {
        return Some((SymbolKind::Struct, take_ident(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix("enum ") {
        return Some((SymbolKind::Enum, take_ident(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix("interface ") {
        return Some((SymbolKind::Interface, take_ident(rest)?));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_rust_and_markdown_symbols_on_demand() {
        let rust_src = r#"
pub struct Workbench {
    id: u64,
}

impl Workbench {
    pub async fn start(&mut self) {}
}

pub enum Mode { A, B }
"#;
        let syms = extract_symbols("rust", rust_src);
        assert_eq!(syms.len(), 4);
        assert_eq!(syms[0].name, "Workbench");
        assert_eq!(syms[0].kind, SymbolKind::Struct);
        assert_eq!(syms[2].name, "start");
        assert_eq!(syms[2].kind, SymbolKind::Function);
        assert_eq!(syms[3].name, "Mode");

        let md = "# Title\n## Section 1\ntext\n### Sub\n";
        let md_syms = extract_symbols("markdown", md);
        assert_eq!(md_syms.len(), 3);
        assert_eq!(md_syms[1].line, 2);
    }
}

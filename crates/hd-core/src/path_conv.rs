use crate::config::ShellKind;
use crate::workspace::WorkspaceEnv;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PathConversionError {
    #[error(
        "Cannot convert path from WSL distribution '{source_distro}' to target distribution '{target_distro}'"
    )]
    CrossDistribution {
        source_distro: String,
        target_distro: String,
    },
    #[error("Unsupported path format for target environment: {0}")]
    UnsupportedPath(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWslUnc {
    pub distro: String,
    pub linux_path: String,
}

/// Parses `\\wsl.localhost\<distro>\...` or `\\wsl$\<distro>\...` paths.
pub fn parse_wsl_unc(raw: &str) -> Option<ParsedWslUnc> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix(r"\\wsl.localhost\")
        .or_else(|| trimmed.strip_prefix(r"\\wsl$\"))
        .or_else(|| trimmed.strip_prefix("//wsl.localhost/"))
        .or_else(|| trimmed.strip_prefix("//wsl$/"))?;

    let mut parts = rest.splitn(2, ['\\', '/']);
    let distro = parts.next()?.trim();
    if distro.is_empty() {
        return None;
    }
    let tail = parts.next().unwrap_or("");
    let normalized_tail = tail.replace('\\', "/");
    let linux_path = if normalized_tail.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", normalized_tail.trim_start_matches('/'))
    };
    Some(ParsedWslUnc {
        distro: distro.to_string(),
        linux_path,
    })
}

/// Deterministically converts a Windows drive path like `D:\Projects\demo` into a WSL mount path
/// using the given automount root (typically `/mnt` or `/`).
pub fn windows_drive_to_wsl(raw: &str, automount_root: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = &raw[2..];
        let rest_unix = rest.replace('\\', "/");
        let rest_clean = rest_unix.trim_start_matches('/');
        let root = automount_root.trim_end_matches('/');
        let prefix = if root.is_empty() {
            format!("/{drive}")
        } else {
            format!("{root}/{drive}")
        };
        if rest_clean.is_empty() {
            Some(prefix)
        } else {
            Some(format!("{prefix}/{rest_clean}"))
        }
    } else {
        None
    }
}

/// Converts a WSL path like `/mnt/d/Projects/demo` back to `D:\Projects\demo` when under automount_root.
pub fn wsl_to_windows_path(
    linux_path: &str,
    distro: &str,
    automount_root: &str,
) -> String {
    let root = automount_root.trim_end_matches('/');
    let prefix = if root.is_empty() {
        "/".to_string()
    } else {
        format!("{root}/")
    };
    if let Some(after) = linux_path.strip_prefix(&prefix) {
        let mut chars = after.chars();
        if let Some(drive) = chars.next() {
            if drive.is_ascii_alphabetic() {
                let rest = chars.as_str();
                if rest.is_empty() || rest.starts_with('/') {
                    let tail = rest.trim_start_matches('/').replace('/', "\\");
                    return if tail.is_empty() {
                        format!("{}:\\", drive.to_ascii_uppercase())
                    } else {
                        format!("{}:\\{}", drive.to_ascii_uppercase(), tail)
                    };
                }
            }
        }
    }
    let clean = linux_path.trim_start_matches('/').replace('/', "\\");
    if clean.is_empty() {
        format!(r"\\wsl.localhost\{distro}")
    } else {
        format!(r"\\wsl.localhost\{distro}\{clean}")
    }
}

/// Quotes a path argument safely for the target shell.
pub fn quote_for_shell(path: &str, shell: &ShellKind) -> String {
    match shell {
        ShellKind::PowerShell | ShellKind::Pwsh => {
            if !needs_powershell_quoting(path) {
                return path.to_string();
            }
            format!("'{}'", path.replace('\'', "''"))
        }
        ShellKind::Cmd => {
            if !needs_cmd_quoting(path) {
                return path.to_string();
            }
            format!("\"{}\"", path.replace('"', "\"\""))
        }
        ShellKind::Wsl { .. }
        | ShellKind::Bash
        | ShellKind::Zsh
        | ShellKind::Fish
        | ShellKind::Custom => {
            if !needs_posix_quoting(path) {
                return path.to_string();
            }
            format!("'{}'", path.replace('\'', "'\\''"))
        }
    }
}

fn needs_posix_quoting(s: &str) -> bool {
    s.is_empty()
        || s.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '\'' | '"'
                        | '\\'
                        | '$'
                        | '`'
                        | '!'
                        | '&'
                        | '|'
                        | ';'
                        | '('
                        | ')'
                        | '<'
                        | '>'
                        | '*'
                        | '?'
                        | '['
                        | ']'
                        | '#'
                        | '~'
                        | '{'
                        | '}'
                )
        })
}

fn needs_powershell_quoting(s: &str) -> bool {
    s.is_empty()
        || s.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '\'' | '"'
                        | '`'
                        | '$'
                        | '&'
                        | '|'
                        | ';'
                        | '('
                        | ')'
                        | '{'
                        | '}'
                        | '['
                        | ']'
                        | '#'
                        | '@'
                        | ','
                )
        })
}

fn needs_cmd_quoting(s: &str) -> bool {
    s.is_empty()
        || s.chars().any(|c| {
            c.is_whitespace()
                || matches!(c, '&' | '|' | '<' | '>' | '^' | '(' | ')' | '%' | '!' | '"')
        })
}

/// Converts a dropped host path for insertion into a terminal running `target_shell`.
/// When targeting WSL, an optional `wslpath_fn` (invoking `wsl.exe -d <distro> -- wslpath -a -u`)
/// is attempted first so non-default `/etc/wsl.conf` automount settings are respected.
pub fn convert_dropped_path_with<F>(
    raw_path: &str,
    target_shell: &ShellKind,
    automount_root: &str,
    wslpath_fn: Option<F>,
) -> Result<String, PathConversionError>
where
    F: FnOnce(&str, &str) -> Option<String>,
{
    let converted = match target_shell {
        ShellKind::Wsl { distro } => {
            if let Some(unc) = parse_wsl_unc(raw_path) {
                if !unc.distro.eq_ignore_ascii_case(distro) {
                    return Err(PathConversionError::CrossDistribution {
                        source_distro: unc.distro,
                        target_distro: distro.clone(),
                    });
                }
                unc.linux_path
            } else if raw_path.starts_with('/') {
                raw_path.to_string()
            } else if let Some(resolved) = wslpath_fn.and_then(|f| f(distro, raw_path)) {
                resolved
            } else if let Some(mounted) = windows_drive_to_wsl(raw_path, automount_root) {
                mounted
            } else {
                return Err(PathConversionError::UnsupportedPath(raw_path.to_string()));
            }
        }
        ShellKind::PowerShell | ShellKind::Pwsh | ShellKind::Cmd => raw_path.to_string(),
        ShellKind::Bash | ShellKind::Zsh | ShellKind::Fish | ShellKind::Custom => {
            if cfg!(target_os = "windows") {
                if let Some(unc) = parse_wsl_unc(raw_path) {
                    unc.linux_path
                } else if let Some(mounted) = windows_drive_to_wsl(raw_path, automount_root) {
                    mounted
                } else {
                    raw_path.replace('\\', "/")
                }
            } else {
                raw_path.to_string()
            }
        }
    };

    Ok(quote_for_shell(&converted, target_shell))
}

/// Converts multiple dropped paths into a single space-separated string ready to paste into PTY
/// (without trailing newline — never auto-executes!).
pub fn format_dropped_paths<F>(
    paths: &[&Path],
    target_shell: &ShellKind,
    automount_root: &str,
    mut wslpath_fn: F,
) -> Result<String, PathConversionError>
where
    F: FnMut(&str, &str) -> Option<String>,
{
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        let raw = p.to_string_lossy();
        let piece = convert_dropped_path_with(
            &raw,
            target_shell,
            automount_root,
            Some(|d: &str, r: &str| wslpath_fn(d, r)),
        )?;
        out.push(piece);
    }
    Ok(out.join(" "))
}

pub fn default_shell_kind_for_env(env: &WorkspaceEnv) -> ShellKind {
    match env {
        WorkspaceEnv::Local => {
            if cfg!(target_os = "windows") {
                ShellKind::PowerShell
            } else {
                ShellKind::Bash
            }
        }
        WorkspaceEnv::Wsl { distro, .. } => ShellKind::Wsl {
            distro: distro.clone(),
        },
        WorkspaceEnv::Ssh { .. } => ShellKind::Bash,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_windows_drive_to_wsl_default_and_custom_automount() {
        assert_eq!(
            windows_drive_to_wsl(r"D:\Projects\demo", "/mnt").as_deref(),
            Some("/mnt/d/Projects/demo")
        );
        assert_eq!(
            windows_drive_to_wsl(r"C:\Users\dev\my app", "/").as_deref(),
            Some("/c/Users/dev/my app")
        );
        assert_eq!(
            windows_drive_to_wsl(r"D:\", "/mnt").as_deref(),
            Some("/mnt/d")
        );
    }

    #[test]
    fn converts_wsl_unc_same_distro_and_rejects_cross_distro() {
        let ubuntu = ShellKind::Wsl {
            distro: "Ubuntu-22.04".into(),
        };
        let ok = convert_dropped_path_with(
            r"\\wsl.localhost\Ubuntu-22.04\home\dev\my repo",
            &ubuntu,
            "/mnt",
            None::<fn(&str, &str) -> Option<String>>,
        )
        .unwrap();
        assert_eq!(ok, "'/home/dev/my repo'");

        let err = convert_dropped_path_with(
            r"\\wsl$\Debian\etc\hosts",
            &ubuntu,
            "/mnt",
            None::<fn(&str, &str) -> Option<String>>,
        )
        .unwrap_err();
        assert_eq!(
            err,
            PathConversionError::CrossDistribution {
                source_distro: "Debian".into(),
                target_distro: "Ubuntu-22.04".into(),
            }
        );
    }

    #[test]
    fn respects_wslpath_resolver_for_non_default_automount() {
        let ubuntu = ShellKind::Wsl {
            distro: "Ubuntu-22.04".into(),
        };
        let ok = convert_dropped_path_with(
            r"D:\Work\space dir\it's.rs",
            &ubuntu,
            "/mnt",
            Some(|_distro: &str, _raw: &str| Some("/d/Work/space dir/it's.rs".to_string())),
        )
        .unwrap();
        assert_eq!(ok, "'/d/Work/space dir/it'\\''s.rs'");
    }

    #[test]
    fn quotes_multiple_paths_for_powershell_and_cmd() {
        let p1 = Path::new(r"D:\Projects\demo");
        let p2 = Path::new(r"D:\My Docs\it's here.txt");
        let ps = format_dropped_paths(&[p1, p2], &ShellKind::PowerShell, "/mnt", |_, _| None)
            .unwrap();
        assert_eq!(ps, r"D:\Projects\demo 'D:\My Docs\it''s here.txt'");

        let cmd = format_dropped_paths(&[p1, p2], &ShellKind::Cmd, "/mnt", |_, _| None).unwrap();
        assert_eq!(cmd, r#"D:\Projects\demo "D:\My Docs\it's here.txt""#);
    }

    #[test]
    fn wsl_to_windows_roundtrip() {
        assert_eq!(
            wsl_to_windows_path("/mnt/d/Projects/demo", "Ubuntu-22.04", "/mnt"),
            r"D:\Projects\demo"
        );
        assert_eq!(
            wsl_to_windows_path("/home/dev/app", "Ubuntu-22.04", "/mnt"),
            r"\\wsl.localhost\Ubuntu-22.04\home\dev\app"
        );
    }
}

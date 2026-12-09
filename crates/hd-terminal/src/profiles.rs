use hd_core::{ShellKind, TerminalProfile, WslBackend};
use std::collections::HashMap;
#[cfg(not(target_os = "windows"))]
use std::path::Path;

/// Discovers local shells synchronously (fast PATH checks only, does not invoke WSL).
pub fn discover_local_profiles() -> Vec<TerminalProfile> {
    let mut profiles = Vec::new();

    #[cfg(target_os = "windows")]
    {
        if which_exists("pwsh.exe") {
            profiles.push(TerminalProfile {
                id: "pwsh".into(),
                name: "PowerShell 7".into(),
                kind: ShellKind::Pwsh,
                program: "pwsh.exe".into(),
                args: vec!["-NoLogo".into()],
                env: HashMap::new(),
                initial_cwd: None,
            });
        }
        profiles.push(TerminalProfile {
            id: "powershell".into(),
            name: "Windows PowerShell".into(),
            kind: ShellKind::PowerShell,
            program: "powershell.exe".into(),
            args: vec!["-NoLogo".into()],
            env: HashMap::new(),
            initial_cwd: None,
        });
        profiles.push(TerminalProfile {
            id: "cmd".into(),
            name: "Command Prompt".into(),
            kind: ShellKind::Cmd,
            program: "cmd.exe".into(),
            args: vec![],
            env: HashMap::new(),
            initial_cwd: None,
        });
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(shell) = std::env::var("SHELL") {
            let kind = if shell.ends_with("zsh") {
                ShellKind::Zsh
            } else if shell.ends_with("fish") {
                ShellKind::Fish
            } else {
                ShellKind::Bash
            };
            let name = Path::new(&shell)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Shell")
                .to_string();
            profiles.push(TerminalProfile {
                id: "default-shell".into(),
                name,
                kind,
                program: shell,
                args: vec!["-l".into()],
                env: HashMap::new(),
                initial_cwd: None,
            });
        }
        for (id, name, path, kind) in [
            ("bash", "Bash", "/bin/bash", ShellKind::Bash),
            ("zsh", "Zsh", "/bin/zsh", ShellKind::Zsh),
            ("fish", "Fish", "/usr/bin/fish", ShellKind::Fish),
        ] {
            if Path::new(path).exists() && !profiles.iter().any(|p| p.program == path) {
                profiles.push(TerminalProfile {
                    id: id.into(),
                    name: name.into(),
                    kind,
                    program: path.into(),
                    args: vec![],
                    env: HashMap::new(),
                    initial_cwd: None,
                });
            }
        }
    }

    profiles
}

/// Discovers WSL distribution profiles asynchronously (call off the main UI thread).
pub fn discover_wsl_profiles() -> Vec<TerminalProfile> {
    WslBackend::discover_distros()
        .into_iter()
        .map(|distro| TerminalProfile {
            id: format!("wsl-{}", distro.to_ascii_lowercase()),
            name: format!("WSL: {distro}"),
            kind: ShellKind::Wsl {
                distro: distro.clone(),
            },
            program: "wsl.exe".into(),
            args: vec!["-d".into(), distro],
            env: HashMap::new(),
            initial_cwd: None,
        })
        .collect()
}

pub fn merge_profiles(
    discovered: Vec<TerminalProfile>,
    custom: &[TerminalProfile],
) -> Vec<TerminalProfile> {
    let mut out = discovered;
    for c in custom {
        if let Some(existing) = out.iter_mut().find(|p| p.id == c.id) {
            *existing = c.clone();
        } else {
            out.push(c.clone());
        }
    }
    out
}

#[cfg(target_os = "windows")]
fn which_exists(binary: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        if dir.join(binary).exists() {
            return true;
        }
    }
    false
}

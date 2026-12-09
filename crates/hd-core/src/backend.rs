use crate::path_conv::{
    convert_dropped_path_with, parse_wsl_unc, windows_drive_to_wsl, wsl_to_windows_path,
};
use crate::workspace::WorkspaceEnv;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirEntryInfo {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }

    pub fn stdout_string(&self) -> String {
        String::from_utf8_lossy(&self.stdout).to_string()
    }

    pub fn stderr_string(&self) -> String {
        String::from_utf8_lossy(&self.stderr).to_string()
    }
}

/// Unified Workspace Backend abstraction supporting Local and WSL execution environments,
/// with extension room for future SSH backends.
pub trait WorkspaceBackend: Send + Sync {
    fn env(&self) -> &WorkspaceEnv;

    /// On-demand shallow directory listing (depth = 1). Never scans recursively.
    fn read_dir(&self, path: &Path) -> Result<Vec<DirEntryInfo>>;

    fn read_file(&self, path: &Path) -> Result<Vec<u8>>;

    fn write_file(&self, path: &Path, data: &[u8]) -> Result<()>;

    fn run_command(
        &self,
        program: &str,
        args: &[&str],
        cwd: Option<&Path>,
        stdin: Option<&[u8]>,
    ) -> Result<CommandOutput>;

    fn convert_host_path_for_terminal(&self, host_path: &Path) -> Result<String>;
}

#[derive(Debug, Clone)]
pub struct LocalBackend {
    env: WorkspaceEnv,
}

impl Default for LocalBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalBackend {
    pub fn new() -> Self {
        Self {
            env: WorkspaceEnv::Local,
        }
    }
}

impl WorkspaceBackend for LocalBackend {
    fn env(&self) -> &WorkspaceEnv {
        &self.env
    }

    fn read_dir(&self, path: &Path) -> Result<Vec<DirEntryInfo>> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(path)
            .with_context(|| format!("failed to read directory {}", path.display()))?
        {
            let entry = entry?;
            let meta = entry.metadata();
            let file_type = entry.file_type()?;
            let is_dir = file_type.is_dir()
                || (file_type.is_symlink() && meta.as_ref().map(|m| m.is_dir()).unwrap_or(false));
            entries.push(DirEntryInfo {
                name: entry.file_name().to_string_lossy().to_string(),
                path: entry.path(),
                is_dir,
                is_symlink: file_type.is_symlink(),
                size_bytes: meta.map(|m| m.len()).unwrap_or(0),
            });
        }
        sort_dir_entries(&mut entries);
        Ok(entries)
    }

    fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
        fs::read(path).with_context(|| format!("failed to read file {}", path.display()))
    }

    fn write_file(&self, path: &Path, data: &[u8]) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, data).with_context(|| format!("failed to write file {}", path.display()))
    }

    fn run_command(
        &self,
        program: &str,
        args: &[&str],
        cwd: Option<&Path>,
        stdin_bytes: Option<&[u8]>,
    ) -> Result<CommandOutput> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        run_spawned_command(cmd, stdin_bytes)
    }

    fn convert_host_path_for_terminal(&self, host_path: &Path) -> Result<String> {
        let shell = crate::path_conv::default_shell_kind_for_env(&self.env);
        Ok(convert_dropped_path_with(
            &host_path.to_string_lossy(),
            &shell,
            "/mnt",
            None::<fn(&str, &str) -> Option<String>>,
        )?)
    }
}

/// WSL Backend executing commands directly inside the target WSL distribution via `wsl.exe`.
/// Does not require Node.js, network ports, or a heavyweight remote server.
#[derive(Debug, Clone)]
pub struct WslBackend {
    distro: String,
    automount_root: String,
    env: WorkspaceEnv,
}

impl WslBackend {
    pub fn new(distro: impl Into<String>, automount_root: impl Into<String>) -> Self {
        let distro = distro.into();
        let automount_root = automount_root.into();
        let env = WorkspaceEnv::Wsl {
            distro: distro.clone(),
            automount_root: automount_root.clone(),
        };
        Self {
            distro,
            automount_root,
            env,
        }
    }

    pub fn distro(&self) -> &str {
        &self.distro
    }

    pub fn automount_root(&self) -> &str {
        &self.automount_root
    }

    /// Resolves a Windows host path into a Linux path inside this WSL distribution via `wslpath -a -u`.
    pub fn wslpath_to_linux(&self, host_path: &str) -> Option<String> {
        if let Some(unc) = parse_wsl_unc(host_path) {
            if unc.distro.eq_ignore_ascii_case(&self.distro) {
                return Some(unc.linux_path);
            }
            return None;
        }
        let out = self
            .run_command("wslpath", &["-a", "-u", host_path], None, None)
            .ok()?;
        if out.success() {
            let trimmed = out.stdout_string().trim().to_string();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
        windows_drive_to_wsl(host_path, &self.automount_root)
    }

    /// Translates a path (Linux, WSL UNC, or Windows drive) into a Linux path inside this distro.
    pub fn to_linux_path(&self, path: &Path) -> Result<String> {
        let raw = path.to_string_lossy();
        if raw.starts_with('/') {
            return Ok(raw.to_string());
        }
        if let Some(unc) = parse_wsl_unc(&raw) {
            if !unc.distro.eq_ignore_ascii_case(&self.distro) {
                bail!(
                    "path belongs to WSL distro '{}' instead of '{}'",
                    unc.distro,
                    self.distro
                );
            }
            return Ok(unc.linux_path);
        }
        if let Some(linux) = self.wslpath_to_linux(&raw) {
            return Ok(linux);
        }
        bail!("cannot convert '{}' for WSL distro '{}'", raw, self.distro)
    }

    /// Converts a Linux path inside this distro to a host-accessible Windows path (`\\wsl.localhost\...` or drive path).
    pub fn to_host_path(&self, linux_path: &str) -> PathBuf {
        PathBuf::from(wsl_to_windows_path(
            linux_path,
            &self.distro,
            &self.automount_root,
        ))
    }

    /// Lists available WSL distributions on Windows without blocking startup if called asynchronously.
    pub fn discover_distros() -> Vec<String> {
        #[cfg(not(target_os = "windows"))]
        {
            Vec::new()
        }
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let Ok(output) = Command::new("wsl.exe")
                .args(["--list", "--quiet"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            else {
                return Vec::new();
            };
            if !output.status.success() {
                return Vec::new();
            }
            decode_wsl_list_output(&output.stdout)
        }
    }
}

/// Decodes `wsl.exe --list --quiet` output, which Windows emits as UTF-16LE (with null bytes)
/// or UTF-8 depending on `WSL_UTF8`.
pub fn decode_wsl_list_output(bytes: &[u8]) -> Vec<String> {
    let text = if bytes.len() >= 2 && bytes.iter().skip(1).step_by(2).any(|&b| b == 0) {
        let u16s: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(bytes).to_string()
    };

    text.lines()
        .map(|l| l.trim().trim_start_matches('\u{feff}'))
        .filter(|l| {
            !l.is_empty()
                && !l.eq_ignore_ascii_case("docker-desktop")
                && !l.eq_ignore_ascii_case("docker-desktop-data")
        })
        .map(|s| s.to_string())
        .collect()
}

impl WorkspaceBackend for WslBackend {
    fn env(&self) -> &WorkspaceEnv {
        &self.env
    }

    fn read_dir(&self, path: &Path) -> Result<Vec<DirEntryInfo>> {
        let linux_dir = self.to_linux_path(path)?;
        // Fast on-demand listing via GNU find -maxdepth 1 (standard in WSL Linux distros)
        let out = self.run_command(
            "find",
            &[
                &linux_dir,
                "-mindepth",
                "1",
                "-maxdepth",
                "1",
                "-printf",
                "%y\\t%s\\t%f\\n",
            ],
            None,
            None,
        )?;
        if !out.success() {
            bail!(
                "WSL read_dir failed for {}: {}",
                linux_dir,
                out.stderr_string()
            );
        }
        let mut entries = Vec::new();
        for line in out.stdout_string().lines() {
            let mut parts = line.splitn(3, '\t');
            let Some(kind) = parts.next() else { continue };
            let Some(size_s) = parts.next() else { continue };
            let Some(name) = parts.next() else { continue };
            let child_linux = if linux_dir == "/" {
                format!("/{name}")
            } else {
                format!("{}/{name}", linux_dir.trim_end_matches('/'))
            };
            entries.push(DirEntryInfo {
                name: name.to_string(),
                path: PathBuf::from(child_linux),
                is_dir: kind == "d",
                is_symlink: kind == "l",
                size_bytes: size_s.parse().unwrap_or(0),
            });
        }
        sort_dir_entries(&mut entries);
        Ok(entries)
    }

    fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
        let linux = self.to_linux_path(path)?;
        let out = self.run_command("cat", &[&linux], None, None)?;
        if !out.success() {
            bail!("WSL read_file failed: {}", out.stderr_string());
        }
        Ok(out.stdout)
    }

    fn write_file(&self, path: &Path, data: &[u8]) -> Result<()> {
        let linux = self.to_linux_path(path)?;
        let out = self.run_command("tee", &[&linux], None, Some(data))?;
        if !out.success() {
            bail!("WSL write_file failed: {}", out.stderr_string());
        }
        Ok(())
    }

    fn run_command(
        &self,
        program: &str,
        args: &[&str],
        cwd: Option<&Path>,
        stdin_bytes: Option<&[u8]>,
    ) -> Result<CommandOutput> {
        let mut cmd = Command::new("wsl.exe");
        cmd.args(["-d", &self.distro]);
        if let Some(dir) = cwd {
            let linux_cwd = self.to_linux_path(dir)?;
            cmd.args(["--cd", &linux_cwd]);
        }
        cmd.arg("--").arg(program).args(args);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        run_spawned_command(cmd, stdin_bytes)
    }

    fn convert_host_path_for_terminal(&self, host_path: &Path) -> Result<String> {
        let shell = crate::config::ShellKind::Wsl {
            distro: self.distro.clone(),
        };
        Ok(convert_dropped_path_with(
            &host_path.to_string_lossy(),
            &shell,
            &self.automount_root,
            Some(|_d: &str, raw: &str| self.wslpath_to_linux(raw)),
        )?)
    }
}

pub fn create_backend(env: &WorkspaceEnv) -> Result<Box<dyn WorkspaceBackend>> {
    match env {
        WorkspaceEnv::Local => Ok(Box::new(LocalBackend::new())),
        WorkspaceEnv::Wsl {
            distro,
            automount_root,
        } => Ok(Box::new(WslBackend::new(
            distro.clone(),
            automount_root.clone(),
        ))),
        WorkspaceEnv::Ssh { host, .. } => {
            bail!("SSH backend for '{host}' is reserved for a future release")
        }
    }
}

fn run_spawned_command(mut cmd: Command, stdin_bytes: Option<&[u8]>) -> Result<CommandOutput> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().context("failed to spawn process")?;
    if let Some(bytes) = stdin_bytes {
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(bytes)?;
        }
    }
    let output = child.wait_with_output()?;
    Ok(CommandOutput {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

pub fn sort_dir_entries(entries: &mut [DirEntryInfo]) {
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_utf16le_wsl_list() {
        let s = "Ubuntu-22.04\r\ndocker-desktop\r\ndocker-desktop-data\r\nDebian\r\n";
        let mut bytes = Vec::new();
        for u in s.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        let distros = decode_wsl_list_output(&bytes);
        assert_eq!(distros, vec!["Ubuntu-22.04", "Debian"]);
    }

    #[test]
    fn local_backend_read_write_and_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let backend = LocalBackend::new();
        let file = tmp.path().join("hello.txt");
        backend.write_file(&file, b"handsdown").unwrap();
        assert_eq!(backend.read_file(&file).unwrap(), b"handsdown");
        let entries = backend.read_dir(tmp.path()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "hello.txt");
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn wsl_backend_live_probe_when_available() {
        let distros = WslBackend::discover_distros();
        if distros.is_empty() {
            // Skip cleanly inside sandboxes or hosts without WSL enabled
            return;
        }
        let backend = WslBackend::new(&distros[0], "/mnt");
        let out = backend.run_command("uname", &["-s"], None, None).unwrap();
        assert!(out.success(), "WSL uname failed: {}", out.stderr_string());
        assert!(out.stdout_string().trim().eq_ignore_ascii_case("Linux"));

        let converted = backend.wslpath_to_linux(r"C:\Windows");
        assert!(
            converted.as_deref().is_some_and(|p| p.ends_with("/c/Windows")),
            "unexpected wslpath conversion: {:?}",
            converted
        );
    }
}

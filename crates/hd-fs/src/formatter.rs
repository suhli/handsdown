use anyhow::{Result, bail};
use hd_core::{FormatterRule, WorkspaceBackend};
use std::path::Path;

/// Formats document text using an external formatter (rustfmt, prettier, ruff, gofmt, etc.)
/// through the active WorkspaceBackend (Local or WSL). Never mutates the file on disk directly
/// so failure cannot corrupt the source file and the editor keeps full undo history.
pub fn format_with_external_tool(
    backend: &dyn WorkspaceBackend,
    rule: &FormatterRule,
    file_path: &Path,
    source_text: &str,
) -> Result<String> {
    if !rule.enabled {
        bail!("formatter for '{}' is disabled", rule.language);
    }
    let file_str = file_path.to_string_lossy();
    let expanded_args: Vec<String> = rule
        .args
        .iter()
        .map(|arg| arg.replace("{file}", &file_str))
        .collect();
    let arg_refs: Vec<&str> = expanded_args.iter().map(|s| s.as_str()).collect();
    let cwd = file_path.parent();

    let output = backend.run_command(
        &rule.program,
        &arg_refs,
        cwd,
        if rule.stdin {
            Some(source_text.as_bytes())
        } else {
            None
        },
    )?;

    if !output.success() {
        bail!(
            "formatter '{}' exited with {}: {}",
            rule.program,
            output.exit_code,
            output.stderr_string().trim()
        );
    }

    Ok(output.stdout_string())
}

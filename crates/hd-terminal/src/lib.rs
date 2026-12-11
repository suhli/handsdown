pub mod profiles;
pub mod session;
pub mod snapshot;

pub use profiles::{discover_local_profiles, discover_wsl_profiles, merge_profiles};
pub use session::{
    ClearBufferAction, DetectedLinkTarget, DetectedTerminalLink, GridSize, RenderCell,
    TermModifiers, TermMouseAction, TermMouseButton, TermSelectionKind, TerminalFrame,
    TerminalModes, TerminalSearchHit, TerminalSession, detect_link_in_row, encode_terminal_key,
    is_idle_cmd_prompt,
};
pub use snapshot::{
    CellStyle, LogicalLine, StyledSpan, TermColor, TerminalSnapshot, clear_all_snapshots,
    delete_snapshot, load_snapshot, logical_lines_to_ansi_replay, reflow_logical_lines,
    save_snapshot, snapshot_dir,
};

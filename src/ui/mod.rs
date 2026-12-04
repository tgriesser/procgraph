pub mod picker;
pub mod plain;
pub mod tui;
pub mod web;

use crate::engine::TaskState;

/// Colors used to tell tasks apart in interleaved output.
pub const TASK_PALETTE: [u8; 6] = [36, 35, 33, 32, 34, 91];

pub fn state_glyph(state: TaskState) -> &'static str {
    match state {
        TaskState::Idle => "·",
        TaskState::Waiting => "○",
        TaskState::Blocked => "⊘",
        TaskState::Skipped => "–",
        TaskState::Running => "◐",
        TaskState::Ready => "●",
        TaskState::Succeeded => "✓",
        TaskState::Failed => "✗",
        TaskState::Restarting => "↻",
        TaskState::Stopping => "◌",
        TaskState::Stopped => "■",
    }
}

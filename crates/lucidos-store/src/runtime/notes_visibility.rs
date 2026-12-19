//! Whether a coding-agent session's progress notes reach the user.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotesVisibility {
    Shown,
    Hidden,
}

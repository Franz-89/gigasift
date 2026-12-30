//! Formats supplied by the platform.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
}

pub trait Host: Send + 'static {
    /// Path parts, root first, for display with invisible characters made visible.
    fn display_path(&self, parts: &[Vec<u8>]) -> String;

    /// The local date and time at `unix_seconds`, if it can be represented.
    fn local_date(&self, unix_seconds: i64) -> Option<LocalDateTime>;
}

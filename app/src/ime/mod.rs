#[cfg(target_os = "macos")]
pub mod macos;

/// High-level OS input source trigger delivered on the main run loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImeTrigger {
    /// Selected input source changed (differential sync on `source_id`).
    SourceChanged,
    /// Enabled keyboard input sources list changed in macOS System Settings.
    EnabledSourcesChanged,
    /// Unconditional resync trigger (app switch, wake, screen unlock, manual, config reload).
    ForceResync(&'static str),
}

#[cfg(target_os = "macos")]
pub mod macos;

/// High-level OS IME trigger delivered on the main run loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImeTrigger {
    /// Selected input source changed (differential sync).
    SourceChanged,
    /// Unconditional resync trigger (app switch, wake, screen unlock, manual, config reload).
    ForceResync(&'static str),
}

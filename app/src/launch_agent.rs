#[cfg(target_os = "macos")]
pub mod macos {
    use std::fs;
    use std::path::{Path, PathBuf};

    pub const LABEL: &str = "com.matoi.chordis-bridge";

    pub fn plist_path() -> Option<PathBuf> {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{LABEL}.plist"))
        })
    }

    pub fn log_path() -> Option<PathBuf> {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Logs")
                .join("chordis-bridge.log")
        })
    }

    pub fn is_installed() -> bool {
        plist_path().is_some_and(|p| p.exists())
    }

    /// Resolve the executable path to embed in the LaunchAgent plist.
    /// Prefers `~/.local/bin/chordis-bridge` if installed there, otherwise falls
    /// back to `std::env::current_exe()`.
    pub fn preferred_binary_path() -> Result<PathBuf, String> {
        if let Some(home) = std::env::var_os("HOME") {
            let installed = PathBuf::from(home)
                .join(".local")
                .join("bin")
                .join("chordis-bridge");
            if installed.is_file() {
                return Ok(installed);
            }
        }
        std::env::current_exe().map_err(|err| format!("failed to locate executable: {err}"))
    }

    pub fn render_plist(bin_path: &Path, log_path: &Path) -> String {
        let bin = escape_xml(&bin_path.to_string_lossy());
        let log = escape_xml(&log_path.to_string_lossy());
        let panic_log = escape_xml(&format!("{}.stderr", log_path.to_string_lossy()));
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{bin}</string>
        <string>--log-file</string>
        <string>{log}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>StandardErrorPath</key>
    <string>{panic_log}</string>
</dict>
</plist>
"#
        )
    }

    /// Write `~/Library/LaunchAgents/com.matoi.chordis-bridge.plist` without
    /// spawning a duplicate instance of the already-running menu bar app.
    /// Startup chord-layer mode follows `~/.config/chordis-bridge/config.toml`.
    pub fn install() -> Result<PathBuf, String> {
        let plist = plist_path().ok_or_else(|| "HOME is not set".to_string())?;
        let log = log_path().ok_or_else(|| "HOME is not set".to_string())?;
        let bin = preferred_binary_path()?;

        if let Some(parent) = plist.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
        }
        if let Some(parent) = log.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
        }

        let content = render_plist(&bin, &log);
        fs::write(&plist, content)
            .map_err(|err| format!("failed to write {}: {err}", plist.display()))?;
        Ok(plist)
    }

    /// Remove `~/Library/LaunchAgents/com.matoi.chordis-bridge.plist` so
    /// chordis-bridge will not auto-start on the next login.
    pub fn uninstall() -> Result<(), String> {
        let Some(plist) = plist_path() else {
            return Ok(());
        };
        if plist.exists() {
            fs::remove_file(&plist)
                .map_err(|err| format!("failed to remove {}: {err}", plist.display()))?;
        }
        Ok(())
    }

    fn escape_xml(raw: &str) -> String {
        raw.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn renders_valid_plist_with_escaped_paths() {
            let xml = render_plist(
                Path::new("/Users/me/.local/bin/chordis-bridge"),
                Path::new("/Users/me/Library/Logs/chordis-bridge.log"),
            );
            assert!(xml.contains("<string>com.matoi.chordis-bridge</string>"));
            assert!(xml.contains("<string>/Users/me/.local/bin/chordis-bridge</string>"));
            assert!(xml.contains("<key>SuccessfulExit</key>"));
            assert!(xml.contains("<false/>"));
        }
    }
}

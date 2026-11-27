#[cfg(target_os = "macos")]
pub mod macos {
    use std::fs;
    use std::path::{Path, PathBuf};

    pub const LABEL: &str = "com.matoi.chordis-bridge";
    const HOMEBREW_LABELS: &[&str] = &[
        "sh.brew.chordis-bridge",
        "homebrew.mxcl.chordis-bridge",
    ];

    pub fn launch_agents_dir() -> Option<PathBuf> {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("LaunchAgents")
        })
    }

    pub fn plist_path() -> Option<PathBuf> {
        launch_agents_dir().map(|dir| dir.join(format!("{LABEL}.plist")))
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

    /// Returns true if a Homebrew `brew services` LaunchAgent plist is installed
    /// for `chordis-bridge` (`sh.brew.chordis-bridge` or legacy `homebrew.mxcl.chordis-bridge`).
    pub fn is_managed_by_homebrew() -> bool {
        launch_agents_dir().is_some_and(|dir| {
            HOMEBREW_LABELS
                .iter()
                .any(|label| dir.join(format!("{label}.plist")).exists())
        })
    }

    /// Resolve the executable path to embed in the LaunchAgent plist.
    ///
    /// - If running from a Homebrew Cellar path (`<prefix>/Cellar/chordis-bridge/<ver>/bin/chordis-bridge`),
    ///   prefer `<prefix>/opt/chordis-bridge/bin/chordis-bridge` when present so `brew upgrade` keeps working.
    /// - If running from a cargo build directory (`target/debug` or `target/release`) and
    ///   `~/.local/bin/chordis-bridge` exists, prefer `~/.local/bin/chordis-bridge`.
    /// - Otherwise use `std::env::current_exe()`.
    pub fn preferred_binary_path() -> Result<PathBuf, String> {
        let current = std::env::current_exe()
            .map_err(|err| format!("failed to locate executable: {err}"))?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Ok(resolve_binary_path(&current, home.as_deref(), |p| p.is_file()))
    }

    fn resolve_binary_path<F>(current_exe: &Path, home: Option<&Path>, is_file: F) -> PathBuf
    where
        F: Fn(&Path) -> bool,
    {
        if let Some(opt_bin) = homebrew_opt_bin_for(current_exe) {
            if is_file(&opt_bin) {
                return opt_bin;
            }
        }

        if is_cargo_target_binary(current_exe) {
            if let Some(home) = home {
                let installed = home.join(".local").join("bin").join("chordis-bridge");
                if is_file(&installed) {
                    return installed;
                }
            }
        }

        current_exe.to_path_buf()
    }

    /// Given `<prefix>/Cellar/<formula>/<version>/bin/<name>`, return
    /// `<prefix>/opt/<formula>/bin/<name>`.
    fn homebrew_opt_bin_for(exe: &Path) -> Option<PathBuf> {
        let bin_name = exe.file_name()?;
        let bin_dir = exe.parent()?;
        if bin_dir.file_name()? != "bin" {
            return None;
        }
        let version_dir = bin_dir.parent()?;
        let formula_dir = version_dir.parent()?;
        let formula_name = formula_dir.file_name()?;
        let cellar_dir = formula_dir.parent()?;
        if cellar_dir.file_name()? != "Cellar" {
            return None;
        }
        let prefix = cellar_dir.parent()?;
        Some(prefix.join("opt").join(formula_name).join("bin").join(bin_name))
    }

    fn is_cargo_target_binary(exe: &Path) -> bool {
        let Some(profile_dir) = exe.parent() else {
            return false;
        };
        let Some(profile_name) = profile_dir.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        if profile_name != "debug" && profile_name != "release" {
            return false;
        }
        profile_dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            == Some("target")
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

        #[test]
        fn resolves_homebrew_cellar_path_to_opt_bin() {
            let cellar = Path::new("/opt/homebrew/Cellar/chordis-bridge/0.1.0/bin/chordis-bridge");
            let opt = Path::new("/opt/homebrew/opt/chordis-bridge/bin/chordis-bridge");
            let home = Path::new("/Users/me");
            let local = Path::new("/Users/me/.local/bin/chordis-bridge");

            let resolved = resolve_binary_path(cellar, Some(home), |p| p == opt || p == local);
            assert_eq!(resolved, opt);
        }

        #[test]
        fn resolves_cargo_target_binary_to_local_bin_when_installed() {
            let target_bin = Path::new("/Users/me/src/chordis-bridge/target/release/chordis-bridge");
            let home = Path::new("/Users/me");
            let local = Path::new("/Users/me/.local/bin/chordis-bridge");

            let resolved = resolve_binary_path(target_bin, Some(home), |p| p == local);
            assert_eq!(resolved, local);
        }

        #[test]
        fn keeps_installed_binary_path_over_local_bin() {
            let custom = Path::new("/usr/local/bin/chordis-bridge");
            let home = Path::new("/Users/me");
            let local = Path::new("/Users/me/.local/bin/chordis-bridge");

            let resolved = resolve_binary_path(custom, Some(home), |p| p == local);
            assert_eq!(resolved, custom);
        }
    }
}

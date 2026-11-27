use std::path::PathBuf;

mod ime;
mod launch_agent;
mod runtime;
mod transport;
mod ui;

#[derive(Debug, Clone)]
pub struct CliOptions {
    pub headless: bool,
    pub debug: bool,
    /// Optional startup override for `disable_chord_layer` (`Some(true)` = disabled,
    /// `Some(false)` = enabled, `None` = follow `config.toml`).
    pub disable_chord_layer: Option<bool>,
    pub config_path: Option<PathBuf>,
}

fn parse_args() -> Result<CliOptions, String> {
    let mut headless = false;
    let mut debug = false;
    let mut disable_chord_layer = None;
    let mut config_path = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--headless" => headless = true,
            "--debug" | "-v" => debug = true,
            "--disable-chord-layer" => disable_chord_layer = Some(true),
            "--enable-chord-layer" => disable_chord_layer = Some(false),
            "--config" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--config requires a file path".to_string())?;
                config_path = Some(PathBuf::from(value));
            }
            "--help" | "-h" => {
                println!(
                    "chordis-bridge {} — Host OS IME sync for zmk-chord-input-system (Chordis)\n\
                     \n\
                     USAGE:\n\
                     \tchordis-bridge [OPTIONS]\n\
                     \n\
                     OPTIONS:\n\
                     \t--headless              Run without menu bar UI (terminal daemon mode)\n\
                     \t--debug, -v             Print verbose protocol and IME events to stderr\n\
                     \t--enable-chord-layer    Start with Chord Input layer enabled (overrides config.toml)\n\
                     \t--disable-chord-layer   Start with Chord Input layer disabled / default layout (overrides config.toml)\n\
                     \t--config <PATH>         Path to config.toml (default: ~/.config/chordis-bridge/config.toml)\n\
                     \t--help, -h              Show this help message",
                    env!("CARGO_PKG_VERSION")
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    Ok(CliOptions {
        headless,
        debug,
        disable_chord_layer,
        config_path,
    })
}

fn main() {
    let opts = match parse_args() {
        Ok(opts) => opts,
        Err(err) => {
            eprintln!("chordis-bridge: {err}");
            std::process::exit(2);
        }
    };

    #[cfg(target_os = "macos")]
    {
        if let Err(err) = ui::macos::run(opts) {
            eprintln!("chordis-bridge: {err}");
            std::process::exit(1);
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = opts;
        eprintln!(
            "chordis-bridge: platform backend for '{}' is not implemented yet (macOS is currently supported)",
            std::env::consts::OS
        );
        std::process::exit(1);
    }
}

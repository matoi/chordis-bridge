use std::path::PathBuf;

mod ime;
mod instance_lock;
mod launch_agent;
mod log;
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
    pub log_file: Option<PathBuf>,
    pub log_max_bytes: u64,
}

fn parse_args() -> Result<CliOptions, String> {
    let mut headless = false;
    let mut debug = false;
    let mut disable_chord_layer = None;
    let mut config_path = None;
    let mut log_file = None;
    let mut log_max_bytes = log::DEFAULT_MAX_LOG_BYTES;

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
            "--log-file" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--log-file requires a file path".to_string())?;
                log_file = Some(PathBuf::from(value));
            }
            "--log-max-bytes" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--log-max-bytes requires a byte count".to_string())?;
                log_max_bytes = value
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --log-max-bytes value: {value}"))?;
            }
            "--version" | "-V" => {
                println!("chordis-bridge {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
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
                     \t--debug, -v             Print verbose protocol and IME events\n\
                     \t--enable-chord-layer    Start with Chord Input layer enabled (overrides config.toml)\n\
                     \t--disable-chord-layer   Start with Chord Input layer disabled / default layout (overrides config.toml)\n\
                     \t--config <PATH>         Path to config.toml (default: ~/.config/chordis-bridge/config.toml)\n\
                     \t--log-file <PATH>       Write timestamped logs to PATH with automatic rotation\n\
                     \t--log-max-bytes <N>     Rotate log file after N bytes (default: 1048576 = 1 MiB, keeps .1)\n\
                     \t--version, -V           Show version information\n\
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
        log_file,
        log_max_bytes,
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

    if let Err(err) = log::init(opts.debug || opts.headless, opts.log_file.clone(), opts.log_max_bytes) {
        eprintln!("chordis-bridge: {err}");
        std::process::exit(1);
    }

    let _instance_lock = match instance_lock::InstanceLock::acquire_default() {
        Ok(lock) => lock,
        Err(err) => {
            log::info(&err);
            std::process::exit(1);
        }
    };

    #[cfg(target_os = "macos")]
    {
        if let Err(err) = ui::macos::run(opts) {
            log::info(&err);
            std::process::exit(1);
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = opts;
        log::info(&format!(
            "platform backend for '{}' is not implemented yet (macOS is currently supported)",
            std::env::consts::OS
        ));
        std::process::exit(1);
    }
}

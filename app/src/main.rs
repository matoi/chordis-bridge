use std::io::IsTerminal;
use std::path::PathBuf;

use chordis_bridge_core::parse_trace_categories;
use chordis_bridge_protocol::TRACE_CAT_ALL;

mod ime;
mod instance_lock;
mod launch_agent;
mod log;
mod runtime;
mod trace_ipc;
mod transport;
mod ui;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Run,
    ListInputSources,
    GenerateConfig,
    WriteConfig { force: bool },
    TraceTiming,
}

#[derive(Debug, Clone)]
pub struct CliOptions {
    pub action: CliAction,
    pub headless: bool,
    pub debug: bool,
    /// Optional startup override for `disable_chord_layer` (`Some(true)` = disabled,
    /// `Some(false)` = enabled, `None` = follow `config.toml`).
    pub disable_chord_layer: Option<bool>,
    pub config_path: Option<PathBuf>,
    pub log_file: Option<PathBuf>,
    pub log_max_bytes: u64,
    pub trace: trace_ipc::TraceCliConfig,
}

fn parse_args() -> Result<CliOptions, String> {
    let mut action = CliAction::Run;
    let mut force = false;
    let mut headless = false;
    let mut debug = false;
    let mut disable_chord_layer = None;
    let mut config_path = None;
    let mut log_file = None;
    let mut log_max_bytes = log::DEFAULT_MAX_LOG_BYTES;
    let mut trace = trace_ipc::TraceCliConfig {
        categories: TRACE_CAT_ALL,
        anonymize: false,
        device_filter: None,
        quiet: false,
        jsonl_path: None,
    };

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--headless" => headless = true,
            "--debug" | "-v" => debug = true,
            "--disable-chord-layer" => disable_chord_layer = Some(true),
            "--enable-chord-layer" => disable_chord_layer = Some(false),
            "--list-input-sources" => action = CliAction::ListInputSources,
            "--generate-config" => action = CliAction::GenerateConfig,
            "--write-config" => action = CliAction::WriteConfig { force: false },
            "--force" => force = true,
            "--trace-timing" => action = CliAction::TraceTiming,
            "--trace-only" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--trace-only requires categories (combo,thumb,ht)".to_string())?;
                trace.categories = parse_trace_categories(&value)?;
            }
            "--trace-device" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--trace-device requires a device name or id".to_string())?;
                trace.device_filter = Some(value);
            }
            "--trace-anon" => trace.anonymize = true,
            "--trace-quiet" => trace.quiet = true,
            "--trace-jsonl" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--trace-jsonl requires a file path".to_string())?;
                trace.jsonl_path = Some(PathBuf::from(value));
            }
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
                    "chordis-bridge {} — Host OS input source sync for zmk-chord-input-system (Chordis)\n\
                     \n\
                     USAGE:\n\
                     \tchordis-bridge [OPTIONS]\n\
                     \n\
                     OPTIONS:\n\
                     \t--headless              Run without menu bar UI (terminal daemon mode)\n\
                     \t--debug, -v             Print verbose protocol and input source events\n\
                     \t--enable-chord-layer    Start with Chord Input layer enabled (overrides config.toml)\n\
                     \t--disable-chord-layer   Start with Chord Input layer disabled / default layout (overrides config.toml)\n\
                     \t--config <PATH>         Path to config.toml (default: ~/.config/chordis-bridge/config.toml)\n\
                     \t--list-input-sources    Print enabled macOS input sources and auto-assigned IDs, then exit\n\
                     \t--generate-config       Print a config.toml generated from enabled macOS input sources, then exit\n\
                     \t--write-config          Write generated config.toml to --config path (use --force to overwrite)\n\
                     \t--force                 Allow --write-config to overwrite an existing config.toml\n\
                     \t--trace-timing          Stream & summarize live keystroke timing telemetry (no reflash needed)\n\
                     \t--trace-only <CATS>     Filter timing trace categories: combo, thumb, ht (comma-separated)\n\
                     \t--trace-device <NAME>   Filter timing trace to a matching keyboard name, transport, or id\n\
                     \t--trace-anon            Mask key positions and kana IDs on the keyboard during trace\n\
                     \t--trace-quiet           Suppress per-event lines and print only the final summary\n\
                     \t--trace-jsonl <PATH>    Write raw timing trace events to PATH as JSON Lines\n\
                     \t--log-file <PATH>       Write timestamped logs to PATH with automatic rotation\n\
                     \t--log-max-bytes <N>     Rotate log file after N bytes (default: 1048576 = 1 MiB, keeps .1)\n\
                     \t--version, -V           Show version information\n\
                     \t--help, -h              Show this help message",
                    env!("CARGO_PKG_VERSION")
                );
                std::process::exit(0);
            }
            arg if arg.starts_with("-psn_") => {
                // macOS LaunchServices may pass a Process Serial Number when
                // launching a .app bundle; ignore it cleanly.
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    if let CliAction::WriteConfig { .. } = action {
        action = CliAction::WriteConfig { force };
    }

    Ok(CliOptions {
        action,
        headless,
        debug,
        disable_chord_layer,
        config_path,
        log_file,
        log_max_bytes,
        trace,
    })
}

#[cfg(target_os = "macos")]
fn run_one_shot_action(opts: &CliOptions) -> Result<(), String> {
    use chordis_bridge_core::{generate_slots_from_os, Config, InputSourceConfig};

    let os_ctx = ime::macos::collect_os_input_source_context();
    let slots = generate_slots_from_os(&os_ctx);
    let names = os_ctx.localized_names();

    match opts.action {
        CliAction::ListInputSources => {
            if slots.is_empty() {
                println!("No enabled selectable keyboard input sources found.");
                return Ok(());
            }
            for slot in &slots {
                let badge = slot.badge.as_deref().unwrap_or("?");
                let name = names
                    .get(&slot.source_id)
                    .map(String::as_str)
                    .unwrap_or("(unnamed)");
                println!("#{} [{}] {} ({})", slot.id, badge, slot.source_id, name);
            }
            Ok(())
        }
        CliAction::GenerateConfig => {
            let cfg = Config {
                disable_chord_layer: opts.disable_chord_layer.unwrap_or(false),
                profile: None,
                input_sources: InputSourceConfig { slots },
            };
            print!("{}", cfg.render_toml(&names));
            Ok(())
        }
        CliAction::WriteConfig { force } => {
            let path = opts
                .config_path
                .clone()
                .or_else(Config::default_path)
                .ok_or_else(|| "cannot determine config file path".to_string())?;
            if path.exists() && !force {
                return Err(format!(
                    "{} already exists (pass --force to overwrite)",
                    path.display()
                ));
            }
            let cfg = Config {
                disable_chord_layer: opts.disable_chord_layer.unwrap_or(false),
                profile: None,
                input_sources: InputSourceConfig { slots },
            };
            cfg.write_rendered(&path, &names)?;
            println!(
                "wrote {} input source slot(s) to {}",
                cfg.input_sources.slots.len(),
                path.display()
            );
            Ok(())
        }
        CliAction::Run | CliAction::TraceTiming => Ok(()),
    }
}

fn main() {
    let opts = match parse_args() {
        Ok(opts) => opts,
        Err(err) => {
            eprintln!("chordis-bridge: {err}");
            std::process::exit(2);
        }
    };

    if opts.action == CliAction::TraceTiming {
        if let Err(err) = trace_ipc::run_trace_cli(&opts.trace) {
            eprintln!("chordis-bridge: {err}");
            std::process::exit(1);
        }
        return;
    }

    if opts.action != CliAction::Run {
        #[cfg(target_os = "macos")]
        {
            if let Err(err) = run_one_shot_action(&opts) {
                eprintln!("chordis-bridge: {err}");
                std::process::exit(1);
            }
            return;
        }
        #[cfg(not(target_os = "macos"))]
        {
            eprintln!(
                "chordis-bridge: platform backend for '{}' is not implemented yet",
                std::env::consts::OS
            );
            std::process::exit(1);
        }
    }

    let log_file = opts.log_file.clone().or_else(|| {
        #[cfg(target_os = "macos")]
        {
            if !opts.headless
                && !std::io::stdin().is_terminal()
                && launch_agent::macos::is_running_in_app_bundle()
            {
                return launch_agent::macos::log_path();
            }
        }
        None
    });

    if let Err(err) = log::init(opts.debug || opts.headless, log_file, opts.log_max_bytes) {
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

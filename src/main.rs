use blectl::{backend::ScanError, gatt::hex};
use clap::{Arg, ArgGroup, Command, builder::NonEmptyStringValueParser, error::ErrorKind};
use std::process::ExitCode;

#[cfg(not(feature = "test-backend"))]
const LIMITATION: &str = "Connected operations require macOS. Interactive sessions require a terminal.\n\
     macOS discovery can merge repeated UUIDs. Verify the target before writing.";
#[cfg(feature = "test-backend")]
const LIMITATION: &str = "Test build uses fixtures. No Bluetooth hardware is accessed.";

fn seconds(value: &str) -> Result<u64, &'static str> {
    if !value.is_empty()
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(number @ 1..=3600) = value.parse()
    {
        return Ok(number);
    }
    Err("expected decimal whole seconds in 1..=3600")
}

fn uuid(value: &str) -> Result<String, &'static str> {
    if matches!(value.len(), 4 | 8) && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(format!("{value:0>8}-0000-1000-8000-00805f9b34fb").to_ascii_lowercase());
    }
    if value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
    {
        return Ok(value.to_ascii_lowercase());
    }
    Err("expected 4 or 8 hex digits, or a full hyphenated UUID; no 0x prefix")
}

fn duration(name: &'static str, default: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .value_name("SECONDS")
        .default_value(default)
        .value_parser(seconds)
        .help(help)
}

fn cli() -> Command {
    let mut cli = Command::new("blectl")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Discover, inspect and interact with Bluetooth Low Energy devices")
        .arg(
            Arg::new("debug")
                .long("debug")
                .global(true)
                .action(clap::ArgAction::SetTrue)
                .help("Save a local diagnostic report without device IDs, names or values"),
        )
        .after_help(LIMITATION)
        .subcommand_required(true)
        .disable_help_subcommand(true);
    for (name, about) in [
        ("scan", "Discover nearby BLE devices"),
        (
            "connect",
            "Choose a device and keep a BLE shell open for reads and writes",
        ),
        (
            "inspect",
            "Connect once, list GATT services and characteristics, then disconnect",
        ),
        ("read", "Read a characteristic as lowercase hexadecimal"),
        (
            "write",
            "Write hexadecimal bytes with an explicit response mode",
        ),
        (
            "notify",
            "Stream notifications or indications as hex until expiry or Ctrl-C",
        ),
    ] {
        let mut command = Command::new(name).about(about).after_help(LIMITATION);
        #[cfg(feature = "test-backend")]
        {
            command = command.arg(
                Arg::new("test-scenario")
                    .long("test-scenario")
                    .value_name("NAME")
                    .value_parser(|name: &str| {
                        blectl::fake::Scenario::parse(name)
                            .map(|scenario| (scenario, name.to_owned()))
                    })
                    .hide(true),
            );
        }
        if name == "scan" {
            command = command.arg(duration(
                "timeout",
                "5",
                "Setup limit, then collection window (each 1..=3600 seconds)",
            ));
        } else if name == "connect" {
            command = command
                .arg(duration(
                    "timeout",
                    "10",
                    "Seconds for connection and discovery together, then per operation",
                ))
                .arg(duration(
                    "scan-timeout",
                    "5",
                    "Collection window for each scan in seconds",
                ))
                .after_help(format!(
                    "Use ↑/↓ or type a device number, then press Enter to connect.\n\
                     At a prompt like [Desk sensor #2]> type ? for help.\n\
                     Use the numbered characteristics for hex or UTF-8 messages.\n\
                     If the link drops, blectl retries the same device once. No commands are replayed.\n\n{}\n{LIMITATION}",
                    blectl::prompt::HELP
                ));
        } else {
            command = command
                .arg(
                    Arg::new("id")
                        .long("id")
                        .value_name("ID")
                        .value_parser(NonEmptyStringValueParser::new())
                        .help("Exact opaque platform ID"),
                )
                .arg(
                    Arg::new("name")
                        .long("name")
                        .value_name("NAME")
                        .value_parser(NonEmptyStringValueParser::new())
                        .help("Exact case-sensitive unique device name"),
                )
                .group(ArgGroup::new("target").args(["id", "name"]).required(true))
                .arg(duration(
                    "timeout",
                    "10",
                    "Active-work deadline in seconds, excluding notification receipt (1..=3600)",
                ))
                .arg(duration(
                    "scan-timeout",
                    "5",
                    "Resolution window; must not exceed --timeout",
                ));
        }
        if matches!(name, "read" | "write" | "notify") {
            for argument in ["characteristic", "service"] {
                command = command.arg(
                    Arg::new(argument)
                        .long(argument)
                        .value_name("UUID")
                        .required(argument == "characteristic")
                        .value_parser(uuid)
                        .help("4/8 hex digits or full hyphenated UUID; --service disambiguates"),
                );
            }
        }
        if name == "write" {
            command = command
                .arg(
                    Arg::new("value")
                        .long("value")
                        .value_name("HEX")
                        .required(true)
                        .value_parser(hex)
                        .help("Nonempty even-length hex; no separators or 0x prefix"),
                )
                .arg(
                    Arg::new("mode")
                        .long("mode")
                        .value_name("MODE")
                        .required(true)
                        .value_parser(blectl::gatt::WriteMode::parse)
                        .help("Required mode, with-response or without-response. Writes are never retried."),
                );
        }
        if name == "notify" {
            command = command.arg(duration(
                "duration",
                "30",
                "Receipt window after subscribing (1..=3600 seconds)",
            ));
        }
        cli = cli.subcommand(command);
    }
    cli
}

fn start_report(command: &str) -> std::io::Result<String> {
    // File-size limits normally kill the process mid-operation. Handling
    // SIGXFSZ makes writes return an I/O error instead. Tokio keeps the
    // handler for the process lifetime, so install it only in this CLI
    // when explicitly logging, never in the Bluetooth library.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use tokio::signal::unix::{SignalKind, signal};
        // Tokio has no named constructor for SIGXFSZ. Linux MIPS uses 31.
        let sigxfsz = if std::env::consts::ARCH.starts_with("mips") {
            31
        } else {
            25
        };
        let runtime = blectl::runtime::build()?;
        let _enter = runtime.enter();
        let _handler = signal(SignalKind::from_raw(sigxfsz))?;
    }
    blectl::diagnostics::start(command)
}

fn main() -> ExitCode {
    let mut command = cli();
    let matches = command.get_matches_mut();
    let (name, args) = matches.subcommand().expect("required subcommand");
    if !matches!(name, "scan" | "connect")
        && args.get_one::<u64>("scan-timeout") > args.get_one::<u64>("timeout")
    {
        command
            .error(
                ErrorKind::ValueValidation,
                "--scan-timeout must not exceed --timeout",
            )
            .exit();
    }
    #[cfg(feature = "test-backend")]
    let (scenario, fixture) = args
        .get_one::<(blectl::fake::Scenario, String)>("test-scenario")
        .unwrap_or_else(|| {
            command
                .error(
                    ErrorKind::MissingRequiredArgument,
                    "--test-scenario is required in this test build",
                )
                .exit()
        });
    use blectl::devices::Selector;
    use std::io::{self, IsTerminal, Write};
    if name == "connect" && (!io::stdin().is_terminal() || !io::stderr().is_terminal()) {
        command
            .error(
                ErrorKind::InvalidValue,
                "connect requires a terminal on stdin and stderr",
            )
            .exit();
    }
    if matches.get_flag("debug") {
        match start_report(name) {
            Ok(file) => {
                let _ = writeln!(
                    io::stderr(),
                    "Debug report: {file}. Review and share only this file."
                );
            }
            Err(error) => {
                let _ = writeln!(
                    io::stderr(),
                    "Cannot create a debug report in this directory: {}",
                    error.kind()
                );
                return ExitCode::FAILURE;
            }
        }
    }
    let budget = std::time::Duration::from_secs(*args.get_one::<u64>("timeout").unwrap());
    if name == "scan" {
        #[cfg(feature = "test-backend")]
        let result = scenario.run(budget);
        #[cfg(not(feature = "test-backend"))]
        let result = blectl::native::run(budget);
        return finish(name, result, |observations| {
            print_result(&blectl::devices::format_scan(&observations))
        });
    }
    let window = std::time::Duration::from_secs(*args.get_one::<u64>("scan-timeout").unwrap());
    if name == "connect" {
        #[cfg(feature = "test-backend")]
        let result = scenario.session(budget, window, fixture);
        #[cfg(not(feature = "test-backend"))]
        let result = blectl::native::session(budget, window);
        return finish(name, result, |()| ExitCode::SUCCESS);
    }
    let selector = match args.get_one::<String>("id") {
        Some(id) => Selector::Id(id),
        None => Selector::Name(args.get_one::<String>("name").unwrap()),
    };
    use blectl::backend::GattAction;
    let action = if name == "inspect" {
        GattAction::Inspect
    } else {
        let service = args.get_one::<String>("service").map(String::as_str);
        let characteristic = args.get_one::<String>("characteristic").unwrap();
        match name {
            "read" => GattAction::Read {
                service,
                characteristic,
            },
            "notify" => GattAction::Notify {
                service,
                characteristic,
                duration: std::time::Duration::from_secs(*args.get_one::<u64>("duration").unwrap()),
            },
            "write" => GattAction::Write {
                service,
                characteristic,
                mode: *args.get_one::<blectl::gatt::WriteMode>("mode").unwrap(),
                value: args.get_one::<Vec<u8>>("value").unwrap(),
            },
            _ => unreachable!(),
        }
    };
    #[cfg(feature = "test-backend")]
    let result = scenario.run_gatt(selector, budget, window, action);
    #[cfg(not(feature = "test-backend"))]
    let result = blectl::native::run_gatt(selector, budget, window, action);
    if let GattAction::Write {
        mode,
        characteristic,
        ..
    } = action
        && let Ok(outcome) = &result
        && outcome.exit_code() != 0
        && matches!(
            outcome.result,
            Ok(_) | Err(ScanError::Cancelled("disconnect"))
        )
    {
        eprintln!(
            "write {mode} to {characteristic} {} before cleanup",
            mode.status()
        );
    }
    finish(name, result, |output| print_result(&output))
}

fn print_result(output: &str) -> ExitCode {
    use std::io::{self, Write};
    let mut out = io::stdout().lock();
    if let Err(error) = out.write_all(output.as_bytes()).and_then(|()| out.flush()) {
        eprintln!("error: stdout: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn finish<T>(
    command: &str,
    result: std::io::Result<blectl::backend::Outcome<T>>,
    success: impl FnOnce(T) -> ExitCode,
) -> ExitCode {
    let status = match result {
        Ok(outcome) => {
            let code = outcome.exit_code();
            if let Err(error) = &outcome.result {
                eprintln!("error: {error}");
                if command == "connect"
                    && matches!(error, ScanError::Timeout(_) | ScanError::WriteTimedOut(_))
                {
                    eprintln!(
                        "For a longer wait, use `blectl connect --timeout SECONDS` (up to 3600)."
                    );
                }
            }
            if let Some(error) = &outcome.cleanup_error {
                eprintln!("error: {command} cleanup: {error}");
            }
            match outcome.result {
                Ok(value) if code == 0 => u8::from(success(value) != ExitCode::SUCCESS),
                _ => code,
            }
        }
        Err(error) => {
            eprintln!("error: runtime: {error}");
            1
        }
    };
    blectl::diagnostics::finish(status);
    ExitCode::from(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_failure_does_not_continue_to_device_operations() {
        assert_eq!(
            finish::<()>(
                "scan",
                Err(std::io::Error::other("signal registration failed")),
                |_| panic!("operation continued")
            ),
            ExitCode::FAILURE
        );
    }

    #[test]
    fn uuid_forms_normalize_and_reject_malformed_values() {
        let canonical = "0000180f-0000-1000-8000-00805f9b34fb";
        for value in ["180F", "0000180f", "0000180F-0000-1000-8000-00805F9B34FB"] {
            assert_eq!(uuid(value).unwrap(), canonical);
        }
        assert_eq!(
            uuid("12345678-90AB-CDEF-0123-456789ABCDEF").unwrap(),
            "12345678-90ab-cdef-0123-456789abcdef"
        );
        for value in [
            "",
            "180",
            "180fg",
            "0x180f",
            " 180f",
            "１２３４",
            "0000180f00001000800000805f9b34fb",
            "0000180f_0000-1000-8000-00805f9b34fb",
        ] {
            assert!(uuid(value).is_err(), "accepted {value:?}");
        }
    }

    #[test]
    fn hex_decodes_exact_bytes_and_rejects_invalid_input() {
        assert_eq!(hex("00aAFF10").unwrap(), [0, 170, 255, 16]);
        for value in ["", "0", "000", "0x01", "0g", "01 02", "01:02", "ff\n", "éé"] {
            assert!(hex(value).is_err(), "accepted {value:?}");
        }
    }

    #[test]
    fn duration_boundaries_are_strict() {
        for (text, expected) in [("1", 1), ("0005", 5), ("3600", 3600)] {
            assert_eq!(seconds(text).unwrap(), expected);
        }
        for value in [
            "",
            "0",
            "3601",
            "-1",
            "+1",
            "1.5",
            "1s",
            " 1",
            "１",
            "18446744073709551616",
        ] {
            assert!(seconds(value).is_err(), "accepted {value:?}");
        }
    }
}

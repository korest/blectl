use std::{
    io::{BufRead, BufReader, Read},
    process::{Child, Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn read(mut stream: impl Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
    bytes
}

fn run(args: &[&str]) -> Output {
    run_with_env(args, &[])
}

fn run_with_env(args: &[&str], env: &[(&str, &str)]) -> Output {
    run_process(args, env, None)
}

struct ReapedChild(Child);

impl Drop for ReapedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn run_process(args: &[&str], env: &[(&str, &str)], ready: Option<&str>) -> Output {
    let child = Command::new(env!("CARGO_BIN_EXE_blectl"))
        .args(args)
        .envs(env.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    thread::scope(|scope| {
        // This guard unwinds before the scope joins readers, even on startup failure.
        let mut child = ReapedChild(child);
        let stdout = child.0.stdout.take().unwrap();
        let stderr = child.0.stderr.take().unwrap();
        let stdout = scope.spawn(|| read(stdout));
        let deadline = Instant::now() + Duration::from_secs(10);
        let (sender, receiver) = mpsc::channel();
        let stderr = scope.spawn(move || {
            let mut stream = BufReader::new(stderr);
            let mut bytes = Vec::new();
            if ready.is_some() {
                let first = stream.read_until(b'\n', &mut bytes).map(|_| bytes.clone());
                let _ = sender.send(first);
            }
            bytes.extend(read(stream));
            bytes
        });
        if let Some(marker) = ready {
            let line = receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("CLI readiness exceeded watchdog")
                .expect("reading CLI readiness failed");
            assert_eq!(
                line,
                format!("{marker}\n").as_bytes(),
                "unexpected readiness output"
            );
            assert!(
                Command::new("/bin/kill")
                    .args(["-INT", &child.0.id().to_string()])
                    .status()
                    .expect("sending SIGINT failed")
                    .success()
            );
        }
        let status = loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                panic!("CLI exceeded watchdog: {args:?}");
            }
            thread::yield_now();
        };
        Output {
            status,
            stdout: stdout.join().unwrap(),
            stderr: stderr.join().unwrap(),
        }
    })
}

fn assert_error(args: &[&str], code: i32, message: &str) {
    let mut complete_args = args.to_vec();
    if cfg!(feature = "test-backend")
        && args
            .first()
            .is_some_and(|arg| matches!(*arg, "scan" | "inspect" | "read" | "write" | "notify"))
    {
        complete_args.extend(["--test-scenario", "populated"]);
    }
    let output = run(&complete_args);
    assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
    assert!(output.stdout.is_empty(), "{args:?}: unexpected stdout");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(message),
        "{args:?}: {output:?}"
    );
}

#[test]
fn help_and_version_are_successful_without_test_controls() {
    for args in [&["--help"][..], &["-h"], &["--version"], &["-V"]] {
        let output = run(args);
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("blectl"));
        if args[0] == "--version" || args[0] == "-V" {
            assert!(text.contains(env!("CARGO_PKG_VERSION")));
        } else {
            assert!(text.contains("notify") && !text.contains("not implemented"));
            assert!(!text.contains("test-scenario"));
            assert!(text.contains("BLE shell") && text.contains("then disconnect"));
        }
    }
    for command in ["scan", "connect", "inspect", "read", "write", "notify"] {
        let output = run(&[command, "--help"]);
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let help = String::from_utf8(output.stdout).unwrap();
        #[cfg(not(feature = "test-backend"))]
        if matches!(command, "connect" | "write") {
            assert!(help.contains("merge repeated UUIDs"));
        }
        assert!(help.contains("--timeout") && help.contains("[default:"));
        assert!(!help.contains("not implemented") && !help.contains("test-scenario"));
        match command {
            "connect" => {
                for word in [
                    "BLE shell",
                    "status",
                    "ls",
                    "exit",
                    "read-hex",
                    "listen-hex",
                    "read-text",
                    "write-text",
                    "same device once",
                    "No commands are replayed",
                ] {
                    assert!(help.contains(word), "missing {word} from connect help");
                }
            }
            "inspect" => assert!(help.contains("Connect once") && help.contains("then disconnect")),
            "notify" => {
                for field in [
                    "--characteristic",
                    "--service",
                    "--duration",
                    "[default: 30]",
                ] {
                    assert!(help.contains(field), "missing {field} from notify help");
                }
            }
            _ => {}
        }
    }
}

#[cfg(feature = "test-backend")]
fn hardware_args(command: &str) -> Vec<&str> {
    let mut args = vec![command];
    if !matches!(command, "scan" | "connect") {
        args.extend(["--id", "z-device"]);
    }
    if matches!(command, "read" | "write" | "notify") {
        args.extend(["--characteristic", "2A19", "--service", "0000180f"]);
    }
    if command == "write" {
        args.extend(["--value", "01ff", "--mode", "with-response"]);
    }
    args
}

#[test]
#[cfg(feature = "test-backend")]
fn target_commands_respect_implementation_capability_and_deadline_limits() {
    assert_error(
        &[
            "inspect",
            "--name",
            "Updated",
            "--timeout",
            "1",
            "--scan-timeout",
            "1",
        ],
        5,
        "timed out",
    );
    assert_error(
        &[
            "write",
            "--id",
            "z-device",
            "--characteristic",
            "00002a19-0000-1000-8000-00805f9b34fb",
            "--value",
            "AA00",
            "--mode",
            "without-response",
        ],
        4,
        "without-response",
    );
}

#[test]
fn invalid_arguments_exit_two_before_any_command_execution() {
    let cases: &[&[&str]] = &[
        &[],
        &["unknown"],
        &["--unknown"],
        &["inspect"],
        &["inspect", "--id", ""],
        &["inspect", "--name", ""],
        &["inspect", "--id", "one", "--name", "two"],
        &["read", "--id", "device"],
        &["read", "--id", "device", "--characteristic", "xyz"],
        &["notify", "--id", "device"],
        &["notify", "--id", "device", "--characteristic", "xyz"],
        &[
            "write",
            "--id",
            "device",
            "--characteristic",
            "2a19",
            "--value",
            "01",
        ],
        &[
            "write",
            "--id",
            "device",
            "--characteristic",
            "2a19",
            "--mode",
            "with-response",
        ],
        &[
            "write",
            "--id",
            "device",
            "--characteristic",
            "2a19",
            "--value",
            "01",
            "--mode",
            "auto",
        ],
        &[
            "write",
            "--id",
            "device",
            "--characteristic",
            "2a19",
            "--value",
            "0x01",
            "--mode",
            "with-response",
        ],
        &["scan", "--name", "device"],
        &["inspect", "--id", "device", "--timeout", "4"],
        &["inspect", "--id", "device", "--scan-timeout", "11"],
    ];
    for args in cases {
        assert_error(args, 2, "error:");
    }
    for value in ["0", "3601", "-1", "1.5", "oops"] {
        assert_error(&["scan", "--timeout", value], 2, "error:");
    }
    assert_error(
        &[
            "notify",
            "--id",
            "device",
            "--characteristic",
            "2a19",
            "--duration",
            "0",
        ],
        2,
        "error:",
    );
}

#[test]
#[cfg(not(feature = "test-backend"))]
fn production_rejects_fixture_controls_even_with_an_environment_selector() {
    for env in [vec![], vec![("BLECTL_TEST_SCENARIO", "empty")]] {
        let connect = run_with_env(&["connect", "--test-scenario", "session"], &env);
        assert_eq!(connect.status.code(), Some(2));
        assert!(
            String::from_utf8_lossy(&connect.stderr)
                .contains("unexpected argument '--test-scenario'")
        );
        let output = run_with_env(&["scan", "--test-scenario", "empty"], &env);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("unexpected argument '--test-scenario'")
        );
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn fake_commands_require_an_explicit_known_scenario() {
    for command in ["scan", "connect", "inspect", "read", "write", "notify"] {
        let mut args = hardware_args(command);
        let missing = run(&args);
        assert_eq!(missing.status.code(), Some(2));
        assert!(missing.stdout.is_empty());
        assert!(String::from_utf8_lossy(&missing.stderr).contains("--test-scenario is required"));
        args.extend(["--test-scenario", "unknown"]);
        let unknown = run(&args);
        assert_eq!(unknown.status.code(), Some(2));
        assert!(unknown.stdout.is_empty());
        assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown test scenario"));
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn fake_scan_exercises_success_failure_deadlines_and_cleanup() {
    let cases = [
        ("empty", 0, "", ""),
        (
            "start-error",
            4,
            "error: start scan: fixture adapter unavailable",
            "",
        ),
        ("scan-error", 4, "error: scan: fixture scan failed", ""),
        ("start-timeout", 5, "error: start scan: timed out", ""),
        ("cancel", 130, "error: scan cancelled", ""),
        (
            "cleanup-error",
            4,
            "",
            "error: scan cleanup: stop scan: fixture cleanup failed",
        ),
        (
            "cleanup-timeout",
            4,
            "",
            "error: scan cleanup: stop scan: timed out",
        ),
        (
            "timeout-cleanup-error",
            5,
            "error: start scan: timed out",
            "error: scan cleanup: stop scan: fixture cleanup failed",
        ),
        (
            "cancel-cleanup-error",
            130,
            "error: scan cancelled",
            "error: scan cleanup: stop scan: fixture cleanup failed",
        ),
        (
            "cancel-during-cleanup",
            130,
            "error: scan cancelled",
            "error: scan cleanup: stop scan: timed out",
        ),
    ];
    for (scenario, code, primary, cleanup) in cases {
        // A real one-hour wait would be killed by the subprocess watchdog.
        let output = run(&["scan", "--timeout", "3600", "--test-scenario", scenario]);
        assert_eq!(output.status.code(), Some(code), "{scenario}: {output:?}");
        assert!(output.stdout.is_empty(), "{scenario}: unexpected stdout");
        let stderr = String::from_utf8(output.stderr).unwrap();
        let expected: Vec<_> = [primary, cleanup]
            .into_iter()
            .filter(|line| !line.is_empty())
            .collect();
        assert_eq!(stderr.lines().collect::<Vec<_>>(), expected, "{scenario}");
    }
}

#[cfg(feature = "test-backend")]
fn bench(args: &[&str], code: i32) -> String {
    let mut command = args.to_vec();
    command.extend(["--test-scenario", "bench"]);
    let output = run(&command);
    assert_eq!(output.status.code(), Some(code), "{command:?}: {output:?}");
    if code == 0 {
        assert!(output.stderr.is_empty(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    } else {
        assert!(output.stdout.is_empty(), "{output:?}");
        String::from_utf8(output.stderr).unwrap()
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn bench_lamps_require_an_id_and_report_distinct_battery_levels() {
    let scan = bench(&["scan"], 0);
    let rows = table_rows(&scan);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1][..3], ["lamp-a", "\"Desk Lamp\"", "-65"]);
    assert_eq!(rows[2][..3], ["lamp-b", "\"Desk Lamp\"", "-48"]);
    let message = bench(&["inspect", "--name", "Desk Lamp"], 3);
    for hint in ["ambiguous", "--id", "lamp-a", "lamp-b"] {
        assert!(message.contains(hint), "{message}");
    }
    for (id, read, updates) in [
        ("lamp-a", "57\n", "57\n56\n55\n"),
        ("lamp-b", "2a\n", "2a\n29\n28\n"),
    ] {
        let mut args = [
            "read",
            "--id",
            id,
            "--service",
            "180f",
            "--characteristic",
            "2a19",
        ];
        assert_eq!(bench(&args, 0), read);
        args[0] = "notify";
        assert_eq!(bench(&args, 0), updates);
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn bench_lamp_accepts_only_supported_commands_and_modes() {
    let command = "1e040002-5ec9-43db-90ae-42d72bf9df73";
    let inventory = bench(&["inspect", "--id", "lamp-a"], 0);
    assert!(inventory.contains("Service 1e040000-5ec9-43db-90ae-42d72bf9df73"));
    assert!(inventory.contains("1e040001-5ec9-43db-90ae-42d72bf9df73 [read, notify]"));
    assert!(inventory.contains(&format!("{command} [write-with-response]")));
    let write = |mode, data, code| {
        bench(
            &[
                "write",
                "--id",
                "lamp-a",
                "--characteristic",
                command,
                "--mode",
                mode,
                "--value",
                data,
            ],
            code,
        )
    };
    assert!(write("with-response", "6f6e", 0).is_empty());
    assert!(write("without-response", "6f6e", 4).contains("without-response"));
    let message = write("with-response", "00", 4);
    assert!(
        message.contains("6f6e") && message.contains("6f6666"),
        "{message}"
    );
}

#[test]
#[cfg(feature = "test-backend")]
fn populated_scan_reports_each_device_once_with_safe_latest_fields() {
    let output = run(&["scan", "--test-scenario", "populated", "--timeout", "3600"]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    let table = table_rows(&text);
    assert_eq!(table[0], ["ID", "NAME", "RSSI (dBm)", "COMPANY"]);
    let rows = &table[1..];
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().all(|row| row.len() == 4));
    assert_eq!(
        rows.iter().map(|row| row[0]).collect::<Vec<_>>(),
        [
            "a-device",
            "b-device",
            r"id\\line\n\t",
            "unnamed",
            "z-device"
        ]
    );
    assert_eq!(rows[0][1..], ["\"Twin\"", "-55", "<unavailable>"]);
    assert_eq!(rows[1][1..], ["\"Twin\"", "-60", "<unavailable>"]);
    assert_eq!(
        rows[2][1..],
        [r#""sensor\\path\n\t\u{1b}[31m""#, "-42", "<unavailable>"]
    );
    assert_eq!(
        rows[3][1..],
        ["<unnamed>", "<unavailable>", "<unavailable>"]
    );
    assert_eq!(rows[4][1..], ["\"Updated\"", "-30", "<unavailable>"]);
    assert!(!text.contains(['\r', '\u{1b}']));
}

#[test]
#[cfg(feature = "test-backend")]
fn target_commands_select_exact_raw_ids_and_latest_unique_names() {
    for (flag, value, code, message) in [
        ("--id", "z-device", 0, r#"Device "z-device""#),
        ("--name", "Updated", 0, r#"Device "z-device""#),
        ("--id", "unnamed", 0, r#"Device "unnamed""#),
        ("--id", "Z-device", 3, "no device matched ID"),
        ("--name", "updated", 3, "no device matched name"),
        ("--name", "Original", 3, "no device matched name"),
        ("--name", "<unnamed>", 3, "no device matched name"),
        (
            "--name",
            "Twin",
            3,
            r#"use --id with one of: "a-device", "b-device""#,
        ),
        ("--id", "id\\line\n\t", 0, r#"Device "id\\line\n\t""#),
        ("--id", r"id\\line\n\t", 3, "no device matched ID"),
    ] {
        let output = run(&["inspect", flag, value, "--test-scenario", "populated"]);
        assert_eq!(
            output.status.code(),
            Some(code),
            "{flag} {value:?}: {output:?}"
        );
        if code == 0 {
            assert!(output.stderr.is_empty());
            let text = String::from_utf8(output.stdout).unwrap();
            assert_eq!(text.lines().next(), Some(message));
        } else {
            assert!(output.stdout.is_empty());
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(error.contains(message), "{error}");
            assert_eq!(error.lines().count(), 1);
        }
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn resolution_waits_for_late_matches_and_respects_work_deadlines() {
    let cases = [
        (
            "late-name-duplicate",
            "Late",
            "10",
            "5",
            3,
            r#"use --id with one of: "a\nlate", "z-late""#,
            "",
        ),
        (
            "setup-delay",
            "Updated",
            "6",
            "5",
            5,
            "device resolution: timed out",
            "",
        ),
        (
            "setup-delay",
            "Updated",
            "7",
            "5",
            5,
            r#"stop scan: device "z-device": timed out"#,
            "",
        ),
        (
            "populated",
            "Updated",
            "5",
            "5",
            5,
            r#"stop scan: device "z-device": timed out"#,
            "",
        ),
        (
            "cleanup-error",
            "missing",
            "10",
            "5",
            3,
            "no device matched name",
            "fixture cleanup failed",
        ),
        (
            "populated-cleanup-error",
            "Twin",
            "10",
            "5",
            3,
            "is ambiguous",
            "fixture cleanup failed",
        ),
        (
            "populated-cleanup-error",
            "Updated",
            "10",
            "5",
            4,
            r#"stop scan: device "z-device": fixture cleanup failed"#,
            "",
        ),
        (
            "cancel-during-cleanup",
            "missing",
            "10",
            "5",
            3,
            "no device matched name",
            "stop scan: timed out",
        ),
        (
            "start-error",
            "Updated",
            "10",
            "5",
            4,
            "start scan: fixture adapter unavailable",
            "",
        ),
        (
            "start-timeout",
            "Updated",
            "10",
            "5",
            5,
            "start scan: timed out",
            "",
        ),
        (
            "cancel-cleanup-error",
            "Updated",
            "10",
            "5",
            130,
            "scan cancelled",
            "fixture cleanup failed",
        ),
    ];
    for (scenario, name, budget, window, code, primary, cleanup) in cases {
        let output = run(&[
            "inspect",
            "--name",
            name,
            "--timeout",
            budget,
            "--scan-timeout",
            window,
            "--test-scenario",
            scenario,
        ]);
        assert_eq!(output.status.code(), Some(code), "{scenario}: {output:?}");
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        let lines: Vec<_> = error.lines().collect();
        assert!(lines[0].contains(primary), "{error}");
        assert_eq!(lines.len(), if cleanup.is_empty() { 1 } else { 2 });
        if !cleanup.is_empty() {
            assert!(lines[1].contains(cleanup), "{error}");
        }
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn fake_adapter_failures_have_actionable_errors_without_devices() {
    for (scenario, message) in [
        (
            "no-adapter",
            "No Bluetooth adapter is available; enable Bluetooth",
        ),
        ("multiple-adapters", "exactly one adapter is supported"),
        ("powered-off", "turn it on and retry"),
        ("permission-denied", "grant Bluetooth access"),
    ] {
        let output = run(&["scan", "--test-scenario", scenario]);
        assert_eq!(output.status.code(), Some(4), "{scenario}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains(message));
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn signal_registration_error_prevents_scan_start_and_is_not_cancellation() {
    let output = run(&["scan", "--test-scenario", "signal-registration-failure"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "error: runtime: fixture signal registration failed\n"
    );
}

#[test]
#[cfg(all(feature = "test-backend", unix))]
fn real_sigint_to_fake_cli_runs_cleanup_and_exits_130() {
    let output = run_process(
        &[
            "scan",
            "--test-scenario",
            "wait-for-signal",
            "--timeout",
            "3600",
        ],
        &[],
        Some(blectl::fake::SIGNAL_READY),
    );
    assert_eq!(output.status.code(), Some(130));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            blectl::fake::SIGNAL_READY,
            blectl::fake::SIGNAL_CLEANUP,
            "error: scan cancelled"
        ]
    );
}

#[cfg(feature = "test-backend")]
fn notify(fixture: &str, characteristic: &str, service: Option<&str>) -> Output {
    let mut args = vec!["notify", "--id", "z-device"];
    args.extend(["--characteristic", characteristic]);
    if let Some(service) = service {
        args.extend(["--service", service]);
    }
    args.extend(["--test-scenario", fixture]);
    run(&args)
}

#[test]
#[cfg(feature = "test-backend")]
fn notify_filters_by_both_uuids_and_keeps_early_and_empty_values() {
    for (fixture, uuid, service) in [
        ("notify", "2a19", "180f"),
        ("notify", "2a35", "1810"), // indicate only
        ("cross-service", "2a19", "1810"),
    ] {
        let output = notify(fixture, uuid, Some(service));
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"000aff\n\nfe01\n");
        let suffix = "-0000-1000-8000-00805f9b34fb";
        let target = format!("0000{service}{suffix} 0000{uuid}{suffix}");
        let log = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            log,
            format!(
                "fixture: notifications\nfixture: subscribe {target}\nfixture: unsubscribe {target}\nfixture: disconnect\n"
            )
        );
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn notify_rejects_ambiguous_or_incapable_rows_before_subscription() {
    for (fixture, code, reason) in [
        ("cross-service", 3, "--service"),
        ("notify-unsupported", 4, "support"),
    ] {
        let output = notify(fixture, "2a19", None);
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(output.stdout.is_empty());
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(log.contains(reason) && log.contains("z-device"), "{log}");
        assert!(!log.contains("fixture: notifications") && !log.contains("fixture: subscribe"));
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn notify_preserves_partial_output_and_disconnects_even_after_stalled_unsubscribe() {
    const VALUES: &str = "000aff\n\nfe01\n";
    for (fixture, code, bytes, reason) in [
        ("subscribe-error", 4, "", "fixture subscribe failed"),
        ("subscribe-timeout", 5, "", "timed out"),
        ("notify-error", 4, "000aff\n", "fixture notification failed"),
        ("notify-end", 4, "", "stream ended"),
        ("unsubscribe-error", 4, "", "fixture unsubscribe failed"),
        ("unsubscribe-timeout", 4, "", "timed out"),
        ("disconnect-error", 4, VALUES, "disconnect failed"),
    ] {
        let output = notify(fixture, "2a19", None);
        assert_eq!(output.status.code(), Some(code), "{fixture}: {output:?}");
        assert_eq!(output.stdout, bytes.as_bytes(), "{fixture}");
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(log.contains(reason) && log.contains("z-device"), "{log}");
        let calls: Vec<_> = log
            .lines()
            .filter_map(|line| line.strip_prefix("fixture: ")?.split_whitespace().next())
            .collect();
        assert_eq!(
            calls,
            ["notifications", "subscribe", "unsubscribe", "disconnect"]
        );
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn notify_quiet_duration_expires_successfully_and_invalid_duration_never_scans() {
    let mut args = hardware_args("notify");
    args.extend(["--test-scenario", "notify-quiet", "--duration", "3600"]);
    let output = run(&args);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("fixture: unsubscribe ") && log.ends_with("fixture: disconnect\n"));
    *args.last_mut().unwrap() = "3601";
    let output = run(&args);
    assert_eq!(output.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("fixture:"));
}

#[test]
#[cfg(all(feature = "test-backend", unix))]
fn notify_real_sigint_unsubscribes_and_disconnects() {
    let mut args = hardware_args("notify");
    args.extend(["--scan-timeout", "1", "--test-scenario", "notify-signal"]);
    let output = run_process(&args, &[], Some("fixture: subscribed"));
    assert_eq!(output.status.code(), Some(130), "{output:?}");
    assert!(output.stdout.is_empty());
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("cancelled"), "{log}");
    let (_, after) = log
        .split_once("fixture: unsubscribe ")
        .expect("no unsubscribe");
    assert!(after.contains("fixture: disconnect"), "{log}");
}

#[test]
#[cfg(feature = "test-backend")]
fn manufacturer_hints_help_unnamed_devices_without_changing_selection() {
    let output = run(&[
        "scan",
        "--test-scenario",
        "manufacturer-hints",
        "--timeout",
        "3600",
    ]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    let table = table_rows(&text);
    assert_eq!(table[0], ["ID", "NAME", "RSSI (dBm)", "COMPANY"]);
    let rows = &table[1..];
    assert_eq!(
        rows,
        [
            vec![
                "a-unnamed",
                "<unnamed>",
                "-42",
                "Microsoft (0x0006); Apple, Inc. (0x004c)"
            ],
            vec!["b-unknown", "<unnamed>", "<unavailable>", "0xabcd"],
            vec![
                "c-named",
                "\"Sensor\"",
                "-60",
                "Samsung Electronics Co. Ltd. (0x0075)"
            ],
            vec!["d-missing", "<unnamed>", "<unavailable>", "<unavailable>"],
        ]
    );
    for (flag, value, code, message) in [
        ("--name", "Apple, Inc.", 3, "no device matched name"),
        (
            "--name",
            "Apple, Inc. (0x004c)",
            3,
            "no device matched name",
        ),
        ("--id", "a-unnamed", 0, r#"Device "a-unnamed""#),
        ("--name", "Sensor", 0, r#"Device "c-named""#),
    ] {
        let result = run(&[
            "inspect",
            flag,
            value,
            "--test-scenario",
            "manufacturer-hints",
        ]);
        assert_eq!(result.status.code(), Some(code), "{value}: {result:?}");
        if code == 0 {
            assert!(result.stderr.is_empty());
            assert_eq!(
                String::from_utf8_lossy(&result.stdout).lines().next(),
                Some(message)
            );
        } else {
            assert!(result.stdout.is_empty());
            assert!(String::from_utf8_lossy(&result.stderr).contains(message));
        }
    }
}

#[cfg(feature = "test-backend")]
fn table_rows(output: &str) -> Vec<Vec<&str>> {
    output
        .lines()
        .filter_map(|line| {
            line.strip_prefix('│')
                .and_then(|line| line.strip_suffix('│'))
                .map(|line| line.split('┆').map(str::trim).collect())
        })
        .collect()
}

#[cfg(feature = "test-backend")]
fn inspect(scenario: &str) -> Output {
    run(&["inspect", "--id", "z-device", "--test-scenario", scenario])
}

#[test]
#[cfg(feature = "test-backend")]
fn inspect_groups_characteristics_and_accepts_empty_discovery() {
    let output = inspect("populated");
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    let groups: Vec<_> = text.split("  Service ").collect();
    assert_eq!(groups.len(), 4);
    let battery = groups[1].lines().next().unwrap();
    assert!(battery.contains("0000180f-0000-1000-8000-00805f9b34fb"));
    assert!(battery.contains("Battery Service"));
    let level = groups[1].lines().nth(1).unwrap();
    assert!(level.contains("00002a19-0000-1000-8000-00805f9b34fb"));
    assert!(level.contains("Battery Level") && level.contains("[read, notify]"));
    assert!(groups[2].contains("00001810-0000-1000-8000-00805f9b34fb"));
    assert!(groups[2].contains("00002a35-0000-1000-8000-00805f9b34fb"));
    assert!(groups[2].contains("[write-with-response, write-without-response, indicate]"));
    assert!(groups[3].contains("00001811-0000-1000-8000-00805f9b34fb"));
    assert_eq!(groups[3].lines().count(), 1);

    let empty = inspect("empty-services");
    assert!(empty.status.success() && empty.stderr.is_empty());
    assert_eq!(empty.stdout, b"Device \"z-device\"\n");
}

#[test]
#[cfg(feature = "test-backend")]
fn inspect_disconnects_after_partial_setup_and_preserves_failure_context() {
    for (fixture, code, operation, reason) in [
        ("connect-error", 4, "connect", "refused"),
        ("connect-timeout", 5, "connect", "timed out"),
        ("discovery-error", 4, "discover services", "denied"),
        ("discovery-timeout", 5, "discover services", "timed out"),
        ("discovery-collision", 3, "discover services", "ambiguous"),
        ("cancel-discovery", 130, "discover services", "cancelled"),
        ("disconnect-error", 4, "disconnect", "disconnect failed"),
    ] {
        let output = inspect(fixture);
        assert_eq!(output.status.code(), Some(code), "{fixture}: {output:?}");
        assert!(output.stdout.is_empty());
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(errors.lines().count(), 2, "{errors}");
        assert_eq!(errors.lines().next(), Some("fixture: disconnect"));
        let diagnostic = errors.lines().nth(1).unwrap();
        assert!(
            diagnostic.contains(operation) && diagnostic.contains(reason),
            "{errors}"
        );
        if code != 130 {
            assert!(diagnostic.contains("z-device"), "{errors}");
        }
    }
}

#[cfg(feature = "test-backend")]
fn read_characteristic(scenario: &str, uuid: &str, service: Option<&str>) -> Output {
    let mut args = vec!["read", "--id", "z-device", "--characteristic", uuid];
    args.extend(["--test-scenario", scenario]);
    if let Some(id) = service {
        args.extend(["--service", id]);
    }
    run(&args)
}

#[test]
#[cfg(feature = "test-backend")]
fn read_uses_canonical_identity_and_outputs_only_exact_hex() {
    let full = "00002A19-0000-1000-8000-00805F9B34FB";
    for (fixture, uuid, service, expected) in [
        ("populated", "2A19", None, "000aff\n"),
        ("populated", "00002a19", Some("180F"), "000aff\n"),
        ("populated", full, Some("0000180f"), "000aff\n"),
        ("read-empty", "2a19", None, "\n"),
        ("cross-service", "2a19", Some("180f"), "000aff\n"),
        ("cross-service", "2a19", Some("1810"), "fe01\n"),
    ] {
        let output = read_characteristic(fixture, uuid, service);
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{output:?}"
        );
        assert_eq!(output.stdout, expected.as_bytes());
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn rejected_targets_never_issue_a_read() {
    for (fixture, uuid, service, code, reason) in [
        ("populated", "ffff", None, 3, "not found"),
        ("populated", "2a19", Some("ffff"), 3, "not found"),
        ("populated", "2a19", Some("1810"), 3, "not found"),
        ("populated", "2a35", None, 4, "does not support read"),
        ("cross-service", "2a19", None, 3, "--service"),
        ("duplicate-service", "2a19", Some("180f"), 3, "ambiguous"),
        (
            "duplicate-characteristic",
            "2a19",
            Some("180f"),
            3,
            "ambiguous",
        ),
    ] {
        let output = read_characteristic(fixture, uuid, service);
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(
            error.contains(reason) && !error.contains("fixture: read"),
            "{error}"
        );
        if fixture == "cross-service" {
            assert!(error.contains("0000180f-0000-1000-8000-00805f9b34fb"));
            assert!(error.contains("00001810-0000-1000-8000-00805f9b34fb"));
        }
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn read_failures_disconnect_and_report_the_primary_error() {
    for (fixture, code, message) in [
        ("read-error", 4, "fixture read failed"),
        ("read-att-error", 4, "Unknown ATT error."),
        ("read-timeout", 5, "timed out"),
        ("cancel-read", 130, "read cancelled"),
        ("disconnect-error", 4, "disconnect failed"),
    ] {
        let output = read_characteristic(fixture, "2a19", None);
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(
            error.contains("fixture: read attempts: 1\n") && error.contains("fixture: disconnect"),
            "{error}"
        );
        let diagnostic = error
            .lines()
            .find(|line| line.starts_with("error: "))
            .unwrap_or_else(|| panic!("no read failure diagnostic: {error}"));
        assert!(diagnostic.contains(message), "{error}");
        if fixture == "read-att-error" {
            assert_eq!(error.matches("fixture: disconnect").count(), 1, "{error}");
            assert!(
                diagnostic.contains("CBATTErrorDomain") && diagnostic.contains("0x80"),
                "{error}"
            );
        }
        if matches!(fixture, "read-error" | "read-att-error" | "read-timeout") {
            assert!(
                diagnostic.contains("z-device")
                    && diagnostic.contains("0000180f")
                    && diagnostic.contains("00002a19"),
                "{error}"
            );
        }
    }
}

#[cfg(feature = "test-backend")]
fn write_characteristic(fixture: &str, mode: &str, value: &str) -> Output {
    let mut args = vec!["write", "--id", "z-device", "--characteristic", "2A35"];
    args.extend(["--service", "1810", "--mode", mode, "--value", value]);
    args.extend(["--test-scenario", fixture]);
    run(&args)
}

#[test]
#[cfg(feature = "test-backend")]
fn write_dispatches_one_unmodified_value_in_the_requested_mode() {
    for mode in ["with-response", "without-response"] {
        let output = write_characteristic("write-trace", mode, "000AfF80");
        assert!(
            output.status.success() && output.stdout.is_empty(),
            "{output:?}"
        );
        let trace = format!(
            "fixture: write 00001810-0000-1000-8000-00805f9b34fb 00002a35-0000-1000-8000-00805f9b34fb {mode} [0, 10, 255, 128]"
        );
        let log = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            log.lines().collect::<Vec<_>>(),
            [trace.as_str(), "fixture: disconnect"]
        );
        let silent = write_characteristic("populated", mode, "00");
        assert!(silent.status.success() && silent.stdout.is_empty() && silent.stderr.is_empty());
        let cleanup = write_characteristic("disconnect-error", mode, "00");
        assert_eq!(cleanup.status.code(), Some(4));
        assert!(cleanup.stdout.is_empty());
        let status = if mode == "with-response" {
            "completed"
        } else {
            "dispatched"
        };
        let error = String::from_utf8(cleanup.stderr).unwrap();
        assert!(error.contains(mode) && error.contains(status) && error.contains("disconnect"));
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn invalid_or_unsupported_writes_are_never_dispatched() {
    let mut missing = vec!["write", "--id", "z-device", "--characteristic", "2a35"];
    missing.extend(["--service", "180f", "--mode", "with-response"]);
    missing.extend(["--value", "01", "--test-scenario", "write-trace"]);
    let output = run(&missing);
    assert_eq!(output.status.code(), Some(3));
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(output.stdout.is_empty() && !log.contains("fixture: write"));
    for (fixture, mode, hex, code) in [
        ("with-response-only", "without-response", "01", 4),
        ("without-response-only", "with-response", "01", 4),
        ("write-trace", "with-response", "abc", 2),
        ("write-trace", "default", "01", 2),
    ] {
        let output = write_characteristic(fixture, mode, hex);
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(output.stdout.is_empty());
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(!log.contains("fixture: write"), "{log}");
        if code == 4 {
            assert!(
                log.contains(mode) && log.contains("fixture: disconnect"),
                "{log}"
            );
        } else {
            assert!(!log.contains("fixture:"), "{log}");
        }
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn write_failure_does_not_retry_or_skip_disconnect() {
    for (fixture, code, reason) in [
        ("write-error", 4, "value too long"),
        ("write-timeout", 5, "timed out"),
        ("cancel-write", 130, "cancelled"),
    ] {
        let output = write_characteristic(fixture, "without-response", "01");
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(output.stdout.is_empty());
        let log = String::from_utf8(output.stderr).unwrap();
        assert_eq!(log.matches("fixture: write ").count(), 1, "{log}");
        assert_eq!(log.lines().nth(1), Some("fixture: disconnect"));
        let error = log.lines().last().unwrap();
        assert!(error.contains(reason), "{error}");
        for field in [
            "z-device",
            "00001810",
            "00002a35",
            "without-response",
            "may already have taken effect",
        ] {
            assert!(error.contains(field), "{error}");
        }
    }
}

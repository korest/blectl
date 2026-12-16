//! S17: reports must stay safe to share even when terminal output is private.
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("private-ble-{}-{n}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn run(&self, args: &str, code: i32) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_blectl"))
            .current_dir(&self.0)
            .args(args.split_ascii_whitespace())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("timeout: {args}");
            }
            std::thread::yield_now();
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{args}: {output:?}");
        output
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn help_version_and_invalid_commands_never_create_reports() {
    let dir = Directory::new();
    let help = dir.run("--debug --help", 0);
    assert!(String::from_utf8_lossy(&help.stdout).contains("--debug"));
    dir.run("read --debug --help", 0);
    dir.run("--debug --version", 0);
    dir.run("--debug read --bogus", 2);
    dir.run("scan --timeout 0 --debug", 2);
    dir.run("inspect --name x --scan-timeout 6 --timeout 5 --debug", 2);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
}

#[test]
#[cfg(feature = "test-backend")]
fn report_creation_failure_prevents_dispatch() {
    let dir = Directory::new();
    for n in 0..100 {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        fs::write(dir.0.join(format!("blectl-debug{suffix}.log")), "keep").unwrap();
    }
    let result = dir.run(
        "--debug write --id z-device --characteristic 2a35 --mode with-response --value ff --test-scenario write-trace",
        1,
    );
    let err = String::from_utf8(result.stderr).unwrap();
    assert!(err.contains("Cannot create a debug report") && !err.contains("fixture:"));
    assert!(result.stdout.is_empty());
}

#[test]
#[cfg(feature = "test-backend")]
fn report_distinguishes_stream_and_cleanup_failures() {
    for (fixture, phase) in [
        ("notify-error", "notify"),
        ("unsubscribe-error", "unsubscribe"),
    ] {
        let dir = Directory::new();
        dir.run(
            &format!(
                "notify --id z-device --characteristic 2a19 --test-scenario {fixture} --debug"
            ),
            4,
        );
        let report = fs::read_to_string(dir.0.join("blectl-debug.log")).unwrap();
        assert!(report.contains(&format!("{phase} failed")), "{report}");
        assert!(!report.contains("fixture"));
    }
}

#[test]
#[cfg(feature = "test-backend")]
fn reports_keep_outcomes_but_exclude_inputs_device_data_and_free_form_errors() {
    for (cmd, fixture, code) in [
        ("scan", "manufacturer-hints", 0),
        ("inspect --name private-selector", "populated", 3),
        (
            "read --id z-device --characteristic 2a19",
            "read-att-error",
            4,
        ),
        ("read --id z-device --characteristic 2a19", "read-error", 4),
        (
            "write --id z-device --characteristic 2a35 --mode with-response --value c0ffee12",
            "write-trace",
            0,
        ),
        ("notify --id z-device --characteristic 2a19", "notify", 0),
    ] {
        let args = format!("{cmd} --test-scenario {fixture}");
        let dir = Directory::new();
        let baseline = dir.run(&args, code);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
        let logged = dir.run(&format!("--debug {args}"), code);
        assert_eq!(baseline.stdout, logged.stdout);
        let trace = |out: &Output| {
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .filter(|line| line.starts_with("fixture:"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(trace(&baseline), trace(&logged));
        let filename = "blectl-debug.log";
        assert!(String::from_utf8_lossy(&logged.stderr).contains(filename));
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
        let report = fs::read_to_string(dir.0.join(filename)).unwrap();
        for expected in [
            "blectl",
            std::env::consts::OS,
            args.split_whitespace().next().unwrap(),
        ] {
            assert!(report.contains(expected), "{report}");
        }
        assert!(report.contains(&format!("exit={code}")), "{report}");
        if fixture == "read-att-error" {
            assert!(report.contains("att=0x80"), "{report}");
        }
        let lower = report.to_ascii_lowercase();
        let forbidden = "private-ble- private-selector z-device updated a-unnamed apple 0x004c \
            0xabcd sensor 2a19 2a35 00805f9b34fb c0ffee12 000aff fe01 --test-scenario \
            fixture: read-att-error write-trace --id --name --value";
        for private in forbidden.split_whitespace().chain([
            "192, 255, 238, 18",
            "fixture read failed",
            "unknown att error",
        ]) {
            assert!(!lower.contains(private), "leaked {private}: {report}");
        }
    }
}

#[test]
#[cfg(all(feature = "test-backend", unix))]
fn report_creation_is_private_and_skips_existing_files_and_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = Directory::new();
    let prior = dir.0.join("blectl-debug.log");
    fs::write(&prior, "existing data").unwrap();
    let link = dir.0.join("blectl-debug-1.log");
    let target = dir.0.join("sensitive");
    symlink(&target, &link).unwrap();
    let result = dir.run("scan --debug --test-scenario empty", 0);
    assert_eq!(fs::read_to_string(prior).unwrap(), "existing data");
    assert_eq!(fs::read_link(link).unwrap(), target);
    assert!(!target.exists());
    let name = "blectl-debug-2.log";
    assert!(String::from_utf8_lossy(&result.stderr).contains(name));
    let file = fs::symlink_metadata(dir.0.join(name)).unwrap();
    assert!(file.is_file() && file.len() > 0);
    assert_eq!(file.permissions().mode() & 0o777, 0o600);
}

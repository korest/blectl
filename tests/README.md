# Testing blectl

From a Git checkout, run the suite with Rust, rustfmt, Clippy, Python 3 and
the [platform dependencies](../README.md#install-from-source) installed.
The project has been tested with Rust 1.90.

```sh
bash scripts/verify.sh
```

The script checks formatting and whitespace, runs Clippy with warnings
denied, and builds and tests both the default and `test-backend` configurations.
Automated tests run without Bluetooth hardware.

## GitHub Actions

The [CI workflow](../.github/workflows/ci.yml) runs on pull requests and
pushes to `main`. You can also start it from **Actions → CI → Run workflow**.
Each macOS and Ubuntu job runs `bash scripts/verify.sh` with Rust 1.90.0,
then builds the production binary with `cargo build --release --locked`.

## Platform coverage

End-to-end tests run the CLI against simulated devices. They check output,
exit codes and keyboard input in a terminal.

- **macOS** tests cover the CLI's handling of Bluetooth events, including
  device-specific disconnects and service changes. The
  [recorded session](../README.md#demo-on-macos) shows discovery and reads
  on one iPad. Check writes, notifications and reconnection separately on
  hardware before relying on them with a particular device.
- **Linux** passed builds, Clippy, CLI and terminal tests in Docker on
  Debian Bookworm ARM64. That run covered live notifications and predates
  the lamp demo, history and reconnect features. It used no Bluetooth adapter.

See the [backend notes](../docs/backend-feasibility.md) for the limits of
simulated testing.

## Run a single scenario

For a guided example, try the [two desk lamps](../examples/lamps.md).
For a specific test case, build the simulator in its own directory.

```sh
cargo build --locked --features test-backend --target-dir target/test-backend
cli=./target/test-backend/debug/blectl
"$cli" inspect --id z-device --test-scenario populated
"$cli" read --id z-device --characteristic 2a19 --test-scenario populated
```

The read prints `000aff`. The test build requires `--test-scenario` for
device commands and can only reach simulated devices. The default build
rejects that option.

To test recovery, run the following command in the same terminal and
choose a device. The connection drops once and the shell reconnects to
the same ID. Enter `status` to check the ID, then `exit` to disconnect.

```sh
"$cli" connect --test-scenario session-lost
```

The [scenario definitions](../src/fake.rs) list all supported cases.
For expected results, see the [CLI tests](cli.rs), [terminal tests](connect_pty.py)
and [recovery tests](reconnect_pty.py).

# blectl

[![Build and test status on main](https://github.com/korest/blectl/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/korest/blectl/actions/workflows/ci.yml?query=branch%3Amain)

**blectl is a command-line tool for Bluetooth Low Energy (BLE) devices.**
Connect once to check a battery, watch sensor readings and send commands
without looking up Bluetooth UUIDs. Choose a row by number or turn it into
a [reusable command](docs/commands.md#turn-a-row-into-a-command) for a script.

## Demo on macOS

![blectl selects an iPad, discovers its Bluetooth services, reads the battery level, manufacturer and model, then disconnects.](docs/connect.gif)

We connected to a BLE device and read its battery level.

To [try it on your Mac](docs/commands.md#check-the-battery-and-identify-the-device),
run `blectl connect`, choose a device with **↑/↓** and press **Enter**.
If **Battery Level** is on row 5, type `read 5`. Use `ls` to find other
values you can read on the same connection. Type `exit` to disconnect.

On **Linux**, `blectl scan` finds nearby devices through BlueZ.
Connected commands currently require **macOS**.

## Install from source

Install [Rust and Cargo](https://rustup.rs/). On macOS, run
`xcode-select --install` if you need the Xcode Command Line Tools.
On Linux, install the [build dependencies](#linux-builds) first.

```sh
git clone git@github.com:korest/blectl.git
cd blectl
cargo install --locked --path .
```

Run `blectl scan` to list nearby devices or `blectl connect` on macOS to
open the device picker. Allow Bluetooth access for your terminal if prompted.

To build without installing, run `cargo build --release --locked` and use
`./target/release/blectl`.

### Linux builds

On Debian or Ubuntu, run `sudo apt install pkg-config libdbus-1-dev` before
building. Scanning requires BlueZ and a Bluetooth adapter.

## Try it without hardware

From the source folder, run `./examples/bench connect` on macOS or Linux.
Choose the first [simulated lamp](examples/lamps.md) and type `read 1` to
see its battery level. This simulator never accesses Bluetooth.

[Device examples](examples/README.md) · [Command guide](docs/commands.md) · [Report a problem](docs/commands.md#report-a-problem) · [Tests](tests/README.md)

blectl uses the [MIT license](LICENSE). Its Bluetooth dependency,
[btleplug](https://crates.io/crates/btleplug/0.13.6), has its own
[license terms](https://github.com/deviceplug/btleplug/blob/7bfb03d0cfb1c21282ddef55fd2cec6655164be9/LICENSE.md).

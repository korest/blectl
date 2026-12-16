# Using blectl with a Bluetooth LE device

[Install blectl from source](../README.md#install-from-source). If you built
without installing, use `./target/release/blectl` from the project folder
wherever the examples or `copy` commands use `blectl`.

On macOS, start with [an interactive connection](#check-the-battery-and-identify-the-device)
or [run a single operation](#one-shot-commands-on-macos) from a script.
On Linux, use [`blectl scan`](#scan-and-select-a-device) with BlueZ.
All connected commands currently require macOS.
Use `blectl --help` for the command list and `blectl <command> --help` for options.

## Check the battery and identify the device

Open the device picker in a terminal on your Mac.

```sh
blectl connect
```

After the scan, use **↑/↓** to highlight your device and press **Enter**.
blectl connects and lists the device's services. A service groups related
values and controls, called *characteristics*. Each characteristic gets a
row number and a list of supported operations.

In the [recorded session](../README.md#demo-on-macos), the iPad was device
**#3** in the scan. Once connected, we used the following rows from its
characteristic list.

| What we checked | Row label | Command | Result |
| --- | --- | --- | --- |
| Charge remaining | Battery Level | `read 5` | `100%` |
| Manufacturer | Manufacturer Name String | `read 4` | `"Apple Inc."` |
| Model | Model Number String | `read 3` | Model identifier, partially blurred in the demo |

On your device, type `ls` to find a row marked `read`. Enter `read` followed
by **that row number**. The number in the prompt identifies the device.
The number after `read` selects a characteristic. Both can change between
sessions, and devices may expose different values.

You can keep reading other rows without reconnecting. Type `status` to
confirm the device ID, `?` for help or `exit` to disconnect.

## Scan and select a device

To find out whether a device is advertising, run a scan on macOS or Linux.

```sh
blectl scan --timeout 5
```

In a terminal, `scan` shows a spinner, elapsed seconds and a Ctrl-C hint.
The line clears before the results appear. On `TERM=dumb` you get one
plain progress line. Redirecting either stdout or stderr hides progress.

The default five-second scan shows an ID, name, signal strength (RSSI in
dBm) and company hint for each device. Linux's BlueZ may include cached
devices. If you see several devices with the same name, compare their IDs.
On macOS, use `status` in a connected session to check which one you chose.

For `inspect`, `read`, `write` and `notify`, use either the exact ID with
`--id` or an exact, case-sensitive name with `--name`. A shared name or an
unnamed device requires `--id`. Use a recent scan because platform IDs,
including [CoreBluetooth UUIDs](https://developer.apple.com/documentation/corebluetooth/cbpeer/identifier),
can change.

The `COMPANY` hint comes from the advertised data format. To check the
device's own manufacturer, look for **Manufacturer Name String** after
connecting. The two can differ. blectl looks up [company IDs](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Assigned_Numbers/out/en/Assigned_Numbers.pdf)
locally, shows unknown IDs in hex and uses `<unavailable>` for missing data.

If macOS denies access, enable Bluetooth for your terminal app in
**System Settings → Privacy & Security → Bluetooth**. On Linux, check
that BlueZ can reach the adapter and you have access to the system D-Bus.

## Interactive sessions

### Listen while you work

To watch a device charge, find **Battery Level** in `ls`. If it supports
`notify` or `indicate`, use `listen` with its row number. If it only supports
`read`, repeat the read when you want another measurement.

For a device with the same rows as the demo, try these commands one at a
time at the device prompt. Wait for a change before stopping the listener.

```text
listen 5
read 4
unlisten
read 5
```

While row 5 is active, you can read the manufacturer on row 4 or write to
a supported row. An update such as `[5] 99%` identifies the row that sent it.
The device decides when to send updates. The same approach works for a
temperature sensor that offers notifications.

`status` shows the active subscription. You can listen to one row at a
time. On macOS, reads and notifications share a callback, so use `unlisten`
before reading the same row. After `Stopped listening.`, `read 5` asks the
device for a fresh value. A late notification can still look like a read
reply. Listening has no time limit. Ctrl-C exits the session.

### Turn a row into a command

To repeat a battery check from a script, enter `copy read 5` while connected,
substituting your Battery Level row. blectl prints the full command with
the current device ID and both UUIDs. It makes no Bluetooth request and
leaves the clipboard unchanged.

For example, the command for Battery Level has this form. The actual
output contains your device ID in place of `DEVICE_ID`.

```text
blectl read --id DEVICE_ID --service 180f --characteristic 2a19
```

Enter `exit`, then run the printed command in your regular terminal.
A one-shot read prints raw hex. At 100% charge you get `64`, the
hexadecimal representation of 100. See [device examples](../examples/README.md)
for ways to use the output in a script.

| Device prompt | Standalone result |
| --- | --- |
| `copy read N`, `copy read-hex N`, `copy read-text N` | `read` with raw hex output |
| `copy notify N`, `copy listen N`, `copy listen-hex N` | `notify` with raw hex output and a default 30-second window |
| `copy write N MODE HEX` | `write` with the specified mode and bytes |
| `copy write-text N MODE TEXT` | `write` with the mode and exact UTF-8 bytes encoded as hex |

The generated line goes to stderr alongside the prompt. Before sharing a
command, redact the device ID and any sensitive payload. Hexadecimal values
can be decoded back to the original bytes.

### Read and write a row

Replace `N` with a row from `ls`. Check the device's protocol before
writing. Confirm the target and payload against the device documentation.
The [macOS backend](backend-feasibility.md#choosing-a-characteristic) can
merge repeated UUIDs, so a single row does not establish that the target
is unique. If you cannot distinguish the intended instance, avoid writing.

| Command | Result |
| --- | --- |
| `read N` | Display a recognized value or the raw bytes. |
| `read-hex N` | Always display raw hex. |
| `read-text N` | Display quoted UTF-8 or fall back to hex. |
| `write N MODE HEX` | Send hexadecimal bytes. |
| `write-text N MODE TEXT` | Send literal UTF-8, including quotes and extra spaces, without a trailing newline. |

For a row marked `write-with-response`, use `with-response` as `MODE`.
For `write-without-response`, use `without-response`. Each valid write
is submitted once when you press Enter. If the device has a separate
status row, listen to it before sending a command so you can observe the
result. A write timeout can leave the device state uncertain. Check the
state before deciding whether to send another command.

On macOS the Bluetooth library can return only a message for a rejected
read. Without a specific error code, blectl may end the session. Run
`blectl connect` again and check `ls` before choosing a row. One-shot reads
exit with code 4 on rejection.

### Recognize a value

`inspect` and `ls` label common services and characteristics alongside their
full UUIDs. In a terminal, `read N` and `listen N` show percentages for
battery level and humidity, °C for temperature, Pa for pressure, and
quoted text for device names and common Device Information strings.

The offline lookup uses [Bluetooth SIG Assigned Numbers](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Assigned_Numbers/out/en/index-en.html)
and the [GATT Specification Supplement](https://www.bluetooth.com/specifications/gss/).
Decoding checks both UUIDs and the bytes. A label can be available even if
the value format is unsupported. Unrecognized, reserved and malformed values
stay in hex. Use `read-hex N` or `listen-hex N` to force hex, or `read-text N`
for explicit UTF-8. Redirected automatic values and one-shot `read` and
`notify` keep their hex format. Values go to stdout. Menus, progress and
status use stderr.

### Choose a device and recall commands

The picker sorts devices by ID. Press ↓ to highlight the first row or ↑
to highlight the last. Arrows wrap at the ends. Press Enter on a highlighted
row or type its number and press Enter. Use `r` to rescan or `q` to quit,
followed by Enter. A rescan clears the selection. Narrow terminals may
shorten fields. Use `blectl scan` to see full IDs and names.

Wait for the device prompt and enter commands one at a time. The shell
discards pending input when changing connections. Type `list` or `ls` for
the rows and `help` or `?` for commands. Use `exit`, `quit` or `q` to disconnect.

Press ↑ for older commands and ↓ for newer ones. Press ↓ past the newest
entry to restore a draft. Edit with Backspace, clear with Ctrl-U or press
Enter to run the command. History works during live updates. It keeps up to
100 nonblank submissions in memory, including mistakes and write payloads,
and skips consecutive duplicates.

The picker uses `stty` to read individual keys. A plain numbered prompt
takes over on `TERM=dumb`, without `stty` or with fewer than two lines or
20 columns. Plain input has no history. The shell rejects unhandled Escape
sequences. Use a hex write for a literal Escape byte.

### If connecting takes too long

The spinner shows which step is waiting. On `TERM=dumb`, progress uses
plain lines. Press Ctrl-C to interrupt. If a device needs longer to connect
and discover its services, start a new session with a longer timeout.

```sh
blectl connect --timeout 20
```

Connection and discovery share one `--timeout` (10 seconds by default).
An initial timeout ends the session. Scan setup, stopping the scan and each
subsequent operation have separate deadlines of the same length.
`--scan-timeout` sets the scan window. Time spent typing is unlimited.

### If the connection drops

After a confirmed disconnect, `blectl connect` tries the same device ID
once and rediscovers its services. A device with the same name cannot
take its place.
The reconnect and discovery share a single `--timeout` budget (10 seconds by
default). If the rows and their capabilities match, you keep your command
history. Otherwise blectl clears history and shows the new list.

If the attempt fails, the link drops again before your next command, or
the device reports a service change, choose an action and press Enter.

```text
[r] Reconnect  [s] Scan again  [q] Quit >
```

Use `r` to retry once, `s` to scan again or Ctrl-C to cancel. After a
successful reconnect, your next valid command enables automatic recovery
for the next disconnect.

Start `listen` again if needed. No commands are replayed.
An interrupted write may have reached the device, so check its state before
sending another write. One-shot commands never reconnect automatically.

If the Bluetooth adapter becomes unavailable, check power and permissions.
If the Bluetooth event stream ends, start a new session. Both conditions
end the current session without an automatic retry.

## One-shot commands on macOS

### Inspect a device before reading it

Run `blectl scan`, then replace `DEVICE_ID` with the ID you want.
`inspect`, `read`, `notify` and `write` each connect, discover services,
perform one operation and disconnect.

```sh
device_id='DEVICE_ID'
blectl inspect --id "$device_id"
```

If the listing includes **Battery Service** (`180f`) and a readable
**Battery Level** (`2a19`), check the charge from your terminal.

```sh
blectl read --id "$device_id" --service 180f --characteristic 2a19
```

A read prints one lowercase hex line, including leading zeroes. An empty
value prints a blank line. If you know the device's unique name, you can
replace `--id "$device_id"` with `--name "Exact device name"`.

Use 4 or 8 hex digits or a full hyphenated UUID without a `0x` prefix.
If the same characteristic UUID appears under different services, use
`--service` to choose one. Repeated service instances or repeated
characteristics within a service cannot be selected by UUID alone.

### Live notifications

To capture a minute of battery updates, check that the row supports
`notify` or `indicate`. Use the ID from the inspection step above.

```sh
blectl notify --id "$device_id" --service 180f --characteristic 2a19 --duration 60
```

Each update is flushed to stdout as one lowercase hex line. Empty values
produce blank lines. The receipt window defaults to 30 seconds and begins
once subscription succeeds. A quiet window can finish successfully. Ctrl-C
interrupts the stream. A reported disconnect or stream error ends the
command with exit 4. Earlier lines remain valid. The library can drop
updates without reporting a gap. Cleanup attempts unsubscribe first and
reserves time to disconnect.

### Send a documented command

Before sending a write, [check that the target is unique](backend-feasibility.md#choosing-a-characteristic)
and confirm the payload with the device documentation.

Enter `copy write N MODE HEX` in the device shell to generate the command
without sending it. You can also supply the device ID, service,
characteristic, payload and mode yourself.

```text
blectl write --id DEVICE_ID --service SERVICE_UUID --characteristic CHARACTERISTIC_UUID --value HEX --mode MODE
```

Use a nonempty, even number of hex digits without spaces. `with-response`
waits for backend completion. `without-response` confirms dispatch only.
A failed or timed-out write may already have taken effect. blectl never
retries a write or changes its mode.

### Adjust the deadline

The default 10-second deadline includes the five-second scan window.
Leave time for connection, service discovery and the requested operation.
For a device that advertises infrequently, try an eight-second scan
within a 20-second deadline.

```sh
blectl inspect --id "$device_id" --timeout 20 --scan-timeout 8
```

Cleanup can take up to two additional seconds. An empty inventory prints
only the device ID. If a device changes its services during discovery,
run inspection again.

## Report a problem

Add `--debug` to the command that reproduces the problem. For example,
to diagnose a read failure on macOS, start an interactive session.

```sh
blectl connect --debug
```

Select the device, repeat the read once and enter `exit`. Open the file
named in the startup message. It's in the current directory, usually
`blectl-debug.log`. Existing files are preserved by choosing a numbered name.

**Review and share only the report file.** The terminal may show nearby
device names, IDs and data. The report contains the blectl version,
platform, CPU architecture, backend type, operation names, elapsed times,
outcomes, numeric ATT errors when available and exit code. It excludes device names,
IDs, UUIDs, values, payloads, typed commands and raw error messages.

The file is local and limited to 1,024 events. Nothing is sent automatically.
When reporting a problem, describe what you expected and what happened.
Avoid repeating a write just to collect a report.

## Exit codes

| Code | Meaning |
| ---: | --- |
| 0 | Success |
| 1 | Internal error |
| 2 | Invalid arguments |
| 3 | Missing or ambiguous target, including duplicate GATT identities |
| 4 | Bluetooth operation or cleanup failed |
| 5 | Timeout |
| 130 | Interrupted with Ctrl-C |

For exit code `5`, see [connection timeouts](#if-connecting-takes-too-long)
or [one-shot deadlines](#adjust-the-deadline).

## Try it without hardware

With the [source build prerequisites](../README.md#install-from-source),
run `./examples/bench connect` from the repository root. The separate
[simulator](../examples/lamps.md) works on macOS and Linux. Commands
printed by `copy` in this session stay on the simulator.

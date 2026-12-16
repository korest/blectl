# Try blectl with two simulated desk lamps

Two lamps on your workbench both advertise as `Desk Lamp`. Find the one
that needs charging, then turn a lamp on and watch it report its new state.

Run these examples from the repository root with Rust and Cargo installed.
Linux also needs [D-Bus development files](../README.md#linux-builds).
`./examples/bench` builds and runs the test version of blectl. It can only
reach the simulated lamps. The first run may take a moment to compile.
Each invocation starts fresh.

**Want to go straight to the shell?** Run `./examples/bench` without
arguments and follow [example 4](#4-did-my-command-actually-change-the-light).

## 1. Which lamp am I talking to?

```sh
./examples/bench scan
```

| ID | Name | Signal |
| --- | --- | ---: |
| `lamp-a` | Desk Lamp | −65 dBm |
| `lamp-b` | Desk Lamp | −48 dBm |

Try selecting by name. This command deliberately fails with exit code 3.

```sh
./examples/bench inspect --name "Desk Lamp"
```

```text
error: device name "Desk Lamp" is ambiguous; use --id with one of: "lamp-a", "lamp-b"
```

Both lamps match. Signal strength alone can't tell you which one you want.
Use the ID from the scan to inspect one lamp and disconnect.

```sh
./examples/bench inspect --id lamp-a
```

Both lamps have the same controls. The row numbers below appear when you
open the interactive shell in example 4.

| Row | Characteristic | What you can do |
| ---: | --- | --- |
| 1 | Battery Level (`2a19`) | Read the charge or watch for changes |
| 2 | Lamp state (`1e040001…`) | Read `on` or `off`, or listen for a change |
| 3 | Lamp command (`1e040002…`) | Write `on` or `off` with a response |

## 2. Which lamp needs charging?

Read Battery Level from the Battery Service (`180f`).

```sh
./examples/bench read --id lamp-a --service 180f --characteristic 2a19
```

The result is `57`. One-shot reads print bytes in hex. The [Bluetooth Battery
Service](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/BAS_v1.1/out/en/index-en.html)
defines this value as a percentage, so `0x57` means **87%**. For a quick
check of both lamps, let the shell convert each reading.

```sh
for id in lamp-a lamp-b
do
    hex=$(./examples/bench read --id "$id" --characteristic 2a19) || break
    printf '%s  %d%%\n' "$id" "0x$hex"
done
```

```text
lamp-a  87%
lamp-b  42%
```

If you charge anything below 50%, plug in **lamp-b**.

## 3. What changed while I was watching?

Collect battery updates for a bounded window. This example uses simulated
time, so the command finishes almost instantly.

```sh
./examples/bench notify --id lamp-b --characteristic 2a19 --duration 10
```

```text
2a
29
28
```

Those are three updates, from 42% to 40%. On a real device, `--duration`
sets how long you listen. The device controls how often it sends values.
A quiet window can finish successfully with no lines.

## 4. Did my command actually change the light?

Open one connection so that the write and the observation share the same
lamp state.

```sh
./examples/bench connect
```

Press **↓** once, then **Enter** to select `lamp-a`. You can also type `1`
and press Enter. Wait for the device prompt, then enter each command
individually. The transcript omits the initial inventory.

```text
[Desk Lamp #1]> read 1
87%
[Desk Lamp #1]> read-hex 1
57
[Desk Lamp #1]> copy read 1
./examples/bench read --id lamp-a --service 180f --characteristic 2a19
[Desk Lamp #1]> read-text 2
"off"
[Desk Lamp #1]> listen 2
Listening on row 2. Type unlisten to stop.
[Desk Lamp #1]> write-text 3 with-response on
completed
[2] 6f6e
[Desk Lamp #1]> write-text 3 with-response on
completed
[Desk Lamp #1]> write 3 with-response 6f6666
completed
[2] 6f6666
[Desk Lamp #1]> unlisten
Stopped listening.
[Desk Lamp #1]> read-text 2
"off"
[Desk Lamp #1]> exit
Disconnected
```

`completed` confirms the write operation. The separate `[2]` line comes
from the lamp's state characteristic. `6f6e` spells `on` and `6f6666`
spells `off`. Both `on` writes complete, but only the first produces an
update. You can keep reading row 1 while listening to row 2. After
`unlisten`, `read-text 2` asks the lamp for its current state on the
same connection.

For a one-shot firmware check, you can ask the shell to build the entire
write command for you. In a connected session, `copy write-text 3 with-response on`
prints the command below on one line. It leaves the lamp unchanged.
Run the command from your usual shell to send the bytes. Success is silent
and exits 0. The command disconnects immediately, so the next simulated
session starts with the lamp off.

```sh
./examples/bench write --id lamp-a \
  --service 1e040000-5ec9-43db-90ae-42d72bf9df73 \
  --characteristic 1e040002-5ec9-43db-90ae-42d72bf9df73 \
  --mode with-response --value 6f6e
```

## Trying your own device

Follow the [device examples](README.md) to identify a nearby sensor and
check its battery. The two lamp controls use a custom example protocol.
Check your device's documentation before writing to it.

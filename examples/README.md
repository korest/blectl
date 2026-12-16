# Working with BLE devices

Use `blectl scan` on macOS or Linux with BlueZ. Connecting requires macOS.
These examples assume you [installed blectl from source](../README.md#install-from-source).

## Tell two sensors with the same name apart

```sh
blectl scan
```

Look for separate IDs under the same name. If you aren't sure which ID
belongs to your sensor, switch off the other sensor if possible and scan
again. Signal strength alone can be misleading.

On macOS, replace `ID_FROM_SCAN` with the full ID of your sensor. Inspect
its services and check which characteristics support `read` or `notify`.

```sh
device_id='ID_FROM_SCAN'
blectl inspect --id "$device_id"
```

## Check the battery from a script

If **Battery Service** (`180f`) includes a readable **Battery Level**
(`2a19`), run this in the same terminal. The script checks for
a single byte in the range 0–100 before printing the percentage.

```sh
battery_percent() {
    hex=$(blectl read --id "$1" --service 180f --characteristic 2a19) || return
    case "$hex" in
        [0-5][0-9a-f]|6[0-4]) printf '%d%%\n' "0x$hex" ;;
        *) printf 'Unexpected battery value "%s"\n' "$hex" >&2; return 1 ;;
    esac
}
battery_percent "$device_id"
```

For example, a one-shot read of `64` in hex means **100%**. To find the
command for another sensor, use `copy read N` at the device prompt, where
`N` is that sensor's Battery Level row.

## Check a firmware revision after an update

On a device that exposes **Device Information**, you can compare the
reported revision before and after an update.

```sh
blectl connect
```

1. Select the device and find **Firmware Revision String** (`2a26`) in
   the list. If the row supports `read`, enter `read-text N` with its row
   number. Record the result and enter `exit`.
2. Apply the update with the manufacturer's tool.
3. Run `blectl connect` again and find the revision row by name. Its number
   may have changed. Read it again and compare it with the expected version.

See the [command reference](../docs/commands.md) for other ways to inspect
and monitor devices.

## Try it without hardware

The [two-lamp walkthrough](lamps.md) lets you try selection, battery
checks, live updates and writes with simulated devices on macOS or Linux.

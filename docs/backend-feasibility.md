# Bluetooth backend

The [CLI adapter](../src/native.rs) uses [btleplug 0.13.6](https://crates.io/crates/btleplug/0.13.6)
from crates.io. It scans on macOS and Linux. Connected commands use
CoreBluetooth on macOS.

## Choosing a characteristic

A UUID identifies a type of service or characteristic. For example, a
device with two batteries can expose two instances of Battery Service.
Both can contain a Battery Level characteristic with the same UUID.

blectl checks the rows returned by the library. If a characteristic
appears under two different services, specify `--service` or choose the
corresponding row in the shell. Missing or ambiguous matches exit with
code 3 in one-shot commands. Reported discovery failures exit with code 4.

The [macOS discovery code](https://github.com/deviceplug/btleplug/blob/7bfb03d0cfb1c21282ddef55fd2cec6655164be9/src/corebluetooth/central_delegate.rs)
can merge repeated service UUIDs or repeated characteristic UUIDs within
one service. Some discovery errors can also leave an incomplete list.
Neither a row number nor `--service` can recover a hidden instance.
**Before writing, confirm the target independently** using the device's
protocol documentation. Avoid writing if the instance is ambiguous.

## Writes and notifications

blectl checks the requested mode against the reported capabilities and
rejects unsupported modes before calling the library. A write without a
response confirms dispatch only. A timeout can occur after the device
receives a write, so blectl never retries it.

The library can also report success after an unsuccessful disconnect.
Treat a disconnect message as completion of the local request. Another
application or the operating system may keep a connection open.

blectl opens the notification stream before subscribing and filters
updates by both service and characteristic UUID. The library can silently
drop scan events or notifications if its queues overflow. A successful
scan or subscription cannot guarantee that every event arrived.

## Reading after `unlisten`

CoreBluetooth uses a [shared callback](https://developer.apple.com/documentation/corebluetooth/cbperipheraldelegate/peripheral%28_%3Adidupdatevaluefor%3Aerror%3A%29-1xyna)
for read replies and notifications. The shell blocks reads of the active
row until `unlisten` succeeds. The next read sends a new request. A late
notification can still be mistaken for its reply.

The [macOS peripheral API](https://github.com/deviceplug/btleplug/blob/7bfb03d0cfb1c21282ddef55fd2cec6655164be9/src/corebluetooth/peripheral.rs)
can return a message without a numeric ATT error code. blectl cannot
reliably classify the rejection from the message alone.

## Interactive recovery

A confirmed disconnect of the selected device triggers
[one automatic reconnect attempt](commands.md#if-the-connection-drops).
blectl obtains a fresh adapter, checks its power state, retrieves the
original device by ID and rediscovers its services before accepting
commands. Commands and subscriptions are never replayed.

A service change prompts for manual recovery. An unavailable adapter or
a closed event stream ends the session with a specific error.
One-shot commands never reconnect.

The [test suite](../tests/README.md) covers how blectl handles reported
events. Physical testing is still needed to check how a given device and
the operating system deliver those events.

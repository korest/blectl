"""S14.L link-loss and service-change checks using the fixture CLI only."""
import os
import pty
import select
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from connect_pty import BIN, PICK, PROMPT, READ, WRITE, Terminal, trace


CHOICE = rb"\[r\] Reconnect\s+\[s\] Scan again\s+\[q\] Quit > "


def second_twin(cli):
    assert cli.until(PICK).count("Twin") == 2
    assert cli.command("2").endswith("[Twin #2]> ")


def restored(cli):
    result = cli.until(b"Reconnected") + cli.until(PROMPT)
    assert "Reconnecting" in result and result.endswith("[Twin #2]> "), result
    return result


def connections(log):
    return [entry for entry in trace(log) if entry.startswith("connect ")]


def idle_loss():
    for term in ["xterm", "dumb"]:
        with Terminal("session-lost", term=term, echo=True) as cli:
            second_twin(cli)
            result = restored(cli)
            assert "Connection lost" in result and "Inventory changed" not in result
            assert "Battery Level" not in result and "copy read N" not in result
            # The pending terminal read at link loss must not swallow 's' or the whole line.
            assert "b-device" in cli.command("status")
            log = cli.finish(0, b"exit\n")
            assert connections(log) == ["connect b-device"] * 2, log
            assert trace(log).count("discover") == trace(log).count("disconnect") == 2, log

    for scenario, reason, event in [
        ("session-invalidated", "service inventory unavailable", "invalidated"),
        ("session-adapter-unavailable", "Bluetooth adapter unavailable", "adapter_unavailable"),
        ("session-stream-ended", "Bluetooth event stream ended", "event_stream_ended"),
    ]:
        with tempfile.TemporaryDirectory() as directory:
            with Terminal(scenario, "--debug", cwd=directory) as cli:
                second_twin(cli)
                log = cli.finish(4)
            assert reason in log and "Reconnecting" not in log and "[r] Reconnect" not in log, log
            assert connections(log) == ["connect b-device"] and trace(log).count("disconnect") == 1, log
            report = (Path(directory) / "blectl-debug.log").read_text()
            assert f"recovery {event}\n" in report and report.endswith("exit=4\n"), report
            assert "link_lost" not in report and "b-device" not in report and "Twin" not in report

    with Terminal("session-flapping") as cli:
        second_twin(cli)
        restored(cli)
        cli.until(CHOICE)
        assert connections(cli.err.decode()) == ["connect b-device"] * 2
        cli.send(b"r\n")
        restored(cli)
        assert connections(cli.finish(0, b"exit\n")) == ["connect b-device"] * 3


def plain_input_loss():
    # An empty canonical read can stay blocked on Linux even when switching
    # terminal modes would wake a reader with an unfinished line.
    for draft in [b"", b"write 2 with-response aa"]:
        with Terminal("session-loss-on-signal", term="dumb", echo=True) as cli:
            second_twin(cli)
            if draft:
                cli.send(draft)
                cli.until(draft)  # Kernel echo confirms the draft reached the terminal.
            cli.proc.send_signal(signal.SIGUSR1)
            restored(cli)
            assert "b-device" in cli.command("status")
            log = cli.finish(0, b"exit\n")
            assert connections(log) == ["connect b-device"] * 2, log
            assert not any(entry.startswith("write ") for entry in trace(log)), log


def history():
    for fixture, changed in [("session-read-lost", False), ("session-inventory", True)]:
        with Terminal(fixture) as cli:
            second_twin(cli)
            cli.send(b"read 1\n")
            result = restored(cli)
            cli.values(b"6f6b\n")
            assert ("Inventory changed" in result) == changed, result
            assert trace(cli.err.decode()).count(READ) == 1
            if changed:
                # A capability change alone invalidates old row-based history.
                assert "[read]" in result and "[read, notify]" not in result, result
                assert "b-device" in cli.command("\x1b[Astatus")
            else:
                cli.send(b"\x1b[A")
                cli.until(rb"\[Twin #2\]> read 1")
                cli.command("", value=b"6f6b\n")
            log = cli.finish(0, b"exit\n")
            assert trace(log).count(READ) == (1 if changed else 2), log


def pending_operations():
    # A failed request can report the loss in the same poll that returns
    # its error. It must not be replayed or end the newly restored shell.
    with Terminal("session-read-interrupted") as cli:
        second_twin(cli)
        cli.send(b"read 1\n")
        assert "Connection lost" in restored(cli)
        assert trace(cli.err.decode()).count(READ) == 1
        assert "b-device" in cli.command("status")
        cli.command("read 1", value=b"6f6b\n")
        log = cli.finish(0, b"exit\n")
        assert connections(log) == ["connect b-device"] * 2, log
        assert trace(log).count(READ) == 2, log

    with Terminal("session-write-lost") as cli:
        second_twin(cli)
        # Link loss during the first request. The second is still buffered input.
        cli.send(b"write 2 with-response aa\nwrite 2 with-response bb\n")
        result = restored(cli)
        assert "may already have taken effect" in result and "completed" not in result, result
        assert "b-device" in cli.command("status")
        log = cli.finish(0, b"exit\n")
        writes = [entry for entry in trace(log) if entry.startswith("write ")]
        assert writes == [WRITE + " with-response [170]"], log

    with Terminal("session-listen-lost") as cli:
        second_twin(cli)
        cli.send(b"listen 1\n")
        restored(cli)
        assert "Not listening" in cli.command("unlisten")
        cli.command("read 1", value=b"6f6b\n")
        log = cli.finish(0, b"exit\n")
        assert sum(entry.startswith("subscribe ") for entry in trace(log)) == 1, log


def recovery_choices():
    with Terminal("session-services") as cli:
        second_twin(cli)
        result = cli.until(CHOICE)
        assert "Services changed" in result and "Connection lost" not in result, result
        assert connections(cli.err.decode()) == ["connect b-device"]
        cli.send(b"r\n")
        restored(cli)
        assert connections(cli.finish(0, b"exit\n")) == ["connect b-device"] * 2

    for term in ["dumb", "xterm"]:
        with Terminal("session-retry", term=term, echo=True) as cli:
            second_twin(cli)
            cli.until(CHOICE)
            # A queued picker number must never choose from an unseen scan.
            cli.send(b"s\n2\n")
            cli.until(PICK)
            assert cli.command("1").endswith("[Twin #1]> ")
            assert "a-device" in cli.command("status")
            log = cli.finish(0, b"exit\n")
            assert connections(log) == ["connect b-device"] * 2 + ["connect a-device"], log

    for answer in [b"r\n", b"q\n", b"\x04"]:
        with Terminal("session-retry") as cli:
            second_twin(cli)
            result = cli.until(CHOICE)
            assert "connection refused" in result and "Reconnected" not in result, result
            attempts = ["connect b-device"] * 2
            assert connections(cli.err.decode()) == attempts
            if answer == b"r\n":
                cli.send(b"r\nwrite 2 with-response cc\n")
                restored(cli)
                assert "b-device" in cli.command("status")
                log = cli.finish(0, b"exit\n")
                attempts.append("connect b-device")
            else:
                log = cli.finish(0, answer)
            assert connections(log) == attempts, log
            assert trace(log).count("disconnect") == len(attempts), log
            assert not any(entry.startswith("write ") for entry in trace(log)), log


def failed_discovery():
    for fixture, reason in [("session-reconnect-collision", "duplicate"),
                            ("session-reconnect-timeout", "timed out")]:
        with Terminal(fixture, "--timeout", "1") as cli:
            second_twin(cli)
            result = cli.until(CHOICE)
            assert reason in result.lower() and "Reconnected" not in result, result
            log = cli.finish(0, b"q\n")
            assert trace(log).count("discover") == trace(log).count("disconnect") == 2, log
            assert len(PROMPT.findall(cli.err)) == 1, log


def interrupted():
    for fixture, marker in [("session-reconnect-wait", b"fixture: connect b-device"),
                            ("session-retry", CHOICE)]:
        with Terminal(fixture, "--timeout", "20") as cli:
            second_twin(cli)
            cli.until(marker)
            cli.proc.send_signal(signal.SIGINT)
            log = cli.finish(130)
            assert connections(log) == ["connect b-device"] * 2, log
            assert trace(log).count("disconnect") == 2, log
            assert "Reconnected" not in log


def closed_input():
    # macOS can still report a tty after its master closes. Keep stderr
    # open to check for clean EOF rather than a hang or a failed redraw.
    master, slave = pty.openpty()
    reader, writer = pty.openpty()
    try:
        proc = subprocess.Popen(
            [BIN, "connect", "--test-scenario", "session-lost", "--scan-timeout", "1"],
            stdin=slave, stderr=writer, stdout=subprocess.DEVNULL,
            env={**os.environ, "TERM": "xterm"},
        )
        try:
            deadline = time.monotonic() + 5
            log = b""
            selected = False
            while not (b"Reconnected." in log and log.endswith(b"[Twin #2]> ")):
                assert select.select([reader], [], [], max(0, deadline - time.monotonic()))[0], log
                log += os.read(reader, 8192)
                if not selected and PICK in log:
                    os.write(master, b"2\n")
                    selected = True
            os.close(master)
            master = None
            assert proc.wait(timeout=2) == 0
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=2)
    finally:
        for fd in [master, slave, reader, writer]:
            if fd is not None:
                os.close(fd)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run this script without Python optimization")
    idle_loss()
    plain_input_loss()
    history()
    pending_operations()
    recovery_choices()
    failed_discovery()
    interrupted()
    if sys.platform == "darwin":
        closed_input()
    print("reconnect PTY checks passed")

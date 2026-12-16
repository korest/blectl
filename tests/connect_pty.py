"""S03 and S14 terminal checks. Only the fixture-enabled executable is used."""
import errno
import fcntl
import os
import pty
import re
import resource
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
from pathlib import Path

BIN = Path(__file__).resolve().parents[1] / "target/test-backend/debug/blectl"
PICK = b"Choose device"
PROMPT = re.compile(rb"(?<!\w)\[[^\[\]\r\n]+ #\d+\]> ")
UUID_SUFFIX = "-0000-1000-8000-00805f9b34fb"
READ = f"read 0000180f{UUID_SUFFIX} 00002a19{UUID_SUFFIX}"
WRITE = f"write 00001810{UUID_SUFFIX} 00002a35{UUID_SUFFIX}"


class Terminal:
    def __init__(self, scenario="session", *options, tty_in=True, tty_err=True, term="xterm", echo=False,
                 size=(24, 120), tty_out=False, cwd=None, subcommand="connect"):
        self.master, slave = pty.openpty()
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", *size, 0, 0))
            attrs = termios.tcgetattr(slave)
            attrs[3] = attrs[3] | termios.ECHO if echo else attrs[3] & ~termios.ECHO
            termios.tcsetattr(slave, termios.TCSANOW, attrs)
            self.original = self.settings()
            args = [BIN, subcommand, "--test-scenario", scenario]
            if subcommand == "connect":
                args.extend(["--scan-timeout", "1"])
            self.proc = subprocess.Popen(
                [*args, *options],
                stdin=slave if tty_in else subprocess.DEVNULL, stdout=slave if tty_out else subprocess.PIPE,
                stderr=slave if tty_err else subprocess.PIPE,
                env={**os.environ, "TERM": term},
                cwd=cwd,
            )
        except BaseException:
            os.close(self.master)
            raise
        finally:
            os.close(slave)
        self.end = time.monotonic() + 8
        self.err, self.out = bytearray(), bytearray()
        self.expected = b""
        self.cursor = 0
        self.streams = {self.master if tty_err else self.proc.stderr.fileno(): self.err}
        if self.proc.stdout:
            self.streams[self.proc.stdout.fileno()] = self.out
        elif not tty_err:
            self.streams[self.master] = self.out

    def __enter__(self):
        return self

    def settings(self):
        attrs = termios.tcgetattr(self.master)
        # BSD can set this transient bit when returning to canonical input.
        attrs[3] &= ~getattr(termios, "PENDIN", 0)
        return attrs

    def __exit__(self, *exc):
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait(timeout=2)
        if self.proc.stdout:
            self.proc.stdout.close()
        if self.proc.stderr:
            self.proc.stderr.close()
        os.close(self.master)

    def pump(self):
        assert self.streams, ("unexpected EOF", self.err, self.out)
        ready, _, _ = select.select(list(self.streams), [], [], max(0, self.end - time.monotonic()))
        assert ready and time.monotonic() < self.end, ("watchdog", self.err, self.out)
        for fd in ready:
            try:
                data = os.read(fd, 8192)
            except OSError as error:
                if error.errno != errno.EIO or fd != self.master:
                    raise
                data = b""  # Some PTYs signal hangup with EIO instead of EOF.
            if data:
                self.streams[fd].extend(data)
            else:
                del self.streams[fd]

    def until(self, marker):
        start, pattern = self.cursor, re.compile(marker)
        while not (match := pattern.search(self.err, start)):
            self.pump()
        self.cursor = match.end()
        return self.err[start:self.cursor].decode()

    def send(self, data):
        written = os.write(self.master, data)
        assert written == len(data)

    def command(self, line, marker=PROMPT, value=b""):
        self.send((line + "\n").encode())
        reply = self.until(marker)
        self.values(value)
        # The connected editor echoes commands even when kernel echo is off.
        echo = line + "\r\n"
        return reply[len(echo):] if reply.startswith(echo) else reply

    def values(self, value):
        self.expected += value
        while len(self.out) < len(self.expected):
            self.pump()
        assert self.out == self.expected, self.out

    def connect(self):
        self.until(PICK)
        return self.command("5")

    def highlight(self, row, distance):
        # Wait until the full row has been styled, reset and the input cursor restored.
        update = self.until(rb"\x1b\[7m[^\r\n]*?\x1b\[0m[^\n]*?\x1b8\x1b\[K")
        assert "\n" not in update and "❯ #" not in update, update
        before, styled = update.split("\x1b[7m")
        moves = re.findall(r"\x1b\[(\d+)A", before)
        assert moves and int(moves[-1]) == distance, update
        assert re.match(fr"❯\s*{row}\b", styled), update
        return update

    def finish(self, code, data=b""):
        if data:
            self.send(data)
        while self.streams:
            self.pump()
        actual = self.proc.wait(timeout=max(0, self.end - time.monotonic()))
        assert actual == code, (self.proc.args, actual, self.err, self.out)
        assert self.out == self.expected, self.out
        assert self.settings() == self.original, self.proc.args
        return self.err.decode()


def trace(log):
    return re.findall(r"fixture: ([^\r\n]*)", log)


def closed_output():
    for command in ["scan", "inspect", "read", "notify"]:
        args = [BIN, command, "--test-scenario", "notify"]
        if command != "scan":
            args.extend(["--id", "z-device"])
        if command in ["read", "notify"]:
            args.extend(["--characteristic", "2a19"])
        reader, writer = os.pipe()
        os.close(reader)
        with os.fdopen(writer, "wb") as pipe:
            result = subprocess.run(args, stdout=pipe, stderr=subprocess.PIPE, timeout=5)
        assert result.returncode == (4 if command == "notify" else 1), result
        assert b"stdout" in result.stderr and b"panic" not in result.stderr
        if command == "notify":
            assert b"fixture: unsubscribe " in result.stderr and b"fixture: disconnect" in result.stderr


def debug_reports():
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        with Terminal("read-att-error", "--debug", cwd=root) as cli:
            cli.connect()
            secret = "DoNotShare-837"
            cli.command("invalid " + secret)
            cli.command("copy write-text 2 with-response " + secret)
            cli.command("write-text 2 with-response " + secret)
            cli.command("listen 2", value=b"[2] 000aff\n[2] \n[2] fe01\n")
            assert "0x80" in cli.command("read 1")
            cli.command("unlisten")
            cli.command("read-text 2", value=b'"ok"\n')
            terminal = cli.finish(0, b"exit\n")
            assert secret in terminal and secret.encode().hex() in terminal
        report = (root / "blectl-debug.log").read_text()
        assert "command=connect" in report and report.endswith("exit=0\n")
        assert "read rejected att=0x80" in report and report.count("read ok") == 1
        # Only allow known event names and statuses, even for malformed terminal input.
        for line in report.splitlines()[1:-1]:
            assert re.fullmatch(
                r"\+\d+ms (scan|stop_scan|connect|discovery|write|read|subscribe|unsubscribe|disconnect)"
                r" (start|ok|rejected att=0x80)", line
            ), line
        for private in (secret, secret.encode().hex(), "z-device", "Updated", "2a19", "2a35",
                        "000aff", "fe01", "Unknown ATT error", "write-text", "read-att-error"):
            assert private not in report, report
        with Terminal("session-lost", "--debug", cwd=root) as cli:
            cli.connect()
            assert "Reconnected." in cli.until(PROMPT)
            cli.finish(0, b"exit\n")
        recovery = (root / "blectl-debug-1.log").read_text()
        assert "recovery link_lost" in recovery and "recovery reconnected" in recovery
        assert "Updated" not in recovery and "z-device" not in recovery
        with Terminal("session", "--debug", cwd=root) as cli:
            cli.connect()
            cli.proc.send_signal(signal.SIGINT)
            cli.finish(130)
        assert (root / "blectl-debug-2.log").read_text().endswith("exit=130\n")
        # A user can still run a command when the debug notice has nowhere to go.
        reader, writer = os.pipe()
        os.close(reader)
        with os.fdopen(writer, "wb") as pipe:
            result = subprocess.run([BIN, "--debug", "scan", "--test-scenario", "empty"],
                                    cwd=root, stderr=pipe, stdout=subprocess.PIPE, timeout=5)
        assert result.returncode == 0 and not result.stdout, result


def bounded_debug_output():
    with tempfile.TemporaryDirectory() as directory:
        with Terminal("read-att-error", "--debug", cwd=directory) as cli:
            cli.connect()
            for _ in range(514):
                cli.command("read 1")
            assert "3 services" in cli.command("status")
            cli.finish(0, b"exit\n")
        lines = (Path(directory) / "blectl-debug.log").read_text().splitlines()
        assert len(lines) == 1024 + 3 and lines[-2:] == ["event_limit_reached", "exit=0"]

        if sys.platform not in ("darwin", "linux"):
            return
        # A small limit after the header should stop the logger, not the CLI.
        def small_file():
            resource.setrlimit(resource.RLIMIT_FSIZE, (105, 105))

        result = subprocess.run(
            [BIN, "--debug", "write", "--test-scenario", "write-trace", "--id", "z-device",
             "--characteristic", "2a35", "--mode", "with-response", "--value", "ff"],
            cwd=directory, capture_output=True, preexec_fn=small_file, timeout=5,
        )
        assert result.returncode == 0 and not result.stdout, result
        assert result.stderr.count(b"debug report incomplete") == 1
        assert result.stderr.count(b"fixture: write ") == 1


def conversation():
    with Terminal() as cli:
        menu = cli.until(PICK)
        assert trace(menu) == ["start", "stop"] and "\x1b" not in menu
        assert menu.index("Scanning") < menu.index("a-device")
        assert menu.count("Twin") == 2 and "<unnamed>" in menu and menu.count("z-device") == 1
        assert menu.index("a-device") < menu.index("b-device") < menu.index("z-device")
        for line in ["", "x", "0", "6", "-1"]:
            cli.command(line, PICK)
        rescan = cli.command("r", PICK)
        assert "Scanning" in rescan and "z-device" in rescan
        inventory = cli.command("5")
        connect = inventory.index("Connecting to #5")
        assert connect < inventory.index("Discovering services") < inventory.index("Connected to")
        assert all(line.startswith("fixture:") for line in (menu + inventory).splitlines() if "fixture:" in line)
        assert inventory.endswith("[Updated #5]> ")
        status = cli.command("status")
        assert all(item in status for item in ["z-device", "Updated", "3 services", "2 characteristics"]), status
        listing = cli.command("list")
        assert cli.command("ls") == listing
        for item in ["z-device", "Updated", "0000180f", "00002a19", "00002a35"]:
            assert item in inventory and item in listing, (inventory, listing)
        help_text = cli.command("help")
        assert cli.command("?") == help_text
        assert all(word in help_text for word in ["read-text", "write-text", "with-response", "without-response"])
        for line in ["unknown", "read 0", "read 99", "read 2", "write 1 with-response 01",
                     "write 2 01", "write 2 auto 01", "write 2 with-response f", "write-text 2 with-response "]:
            cli.command(line)
        cli.send(b"write-text 2 with-response bad\xff\n")
        assert "UTF-8" in cli.until(PROMPT)
        cli.command("read 1", value=b"6f6b\n")
        assert "completed" in cli.command("write 2 with-response 000Aff")
        assert cli.command("") == "[Updated #5]> "
        payload = '  "café"  '
        assert "dispatched" in cli.command("write-text 2 without-response " + payload)
        cli.command("read-text 1", value=b'"ok"\n')
        log = cli.finish(0, b"quit\n")
        assert trace(log) == ["start", "stop"] * 2 + [
            "connect z-device", "discover", READ, WRITE + " with-response [0, 10, 255]",
            WRITE + f" without-response {list(payload.encode())}", READ, "disconnect",
        ], log


def input_and_exit():
    help_output = subprocess.run([BIN, "connect", "--test-scenario", "session", "--help"],
                                 stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=5)
    assert b"--scan-timeout" in help_output.stdout and not help_output.stderr
    assert "↑/↓" in help_output.stdout.decode() and b"Enter" in help_output.stdout
    for stdin, stderr in [(False, True), (True, False)]:
        with Terminal(tty_in=stdin, tty_err=stderr) as cli:
            assert not trace(cli.finish(2))
    for flag in ["--id", "--name"]:
        with Terminal("session", flag, "a-device") as cli:
            assert not trace(cli.finish(2))
    with Terminal() as cli:
        cli.until(PICK)
        twin = cli.command("2")
        assert "b-device" in twin and twin.endswith("[Twin #2]> ")
        assert "connect b-device" in trace(cli.finish(0, b"exit\n"))
    with Terminal() as cli:
        cli.until(PICK)
        assert cli.command("4").endswith("[unnamed #4]> ")
        assert trace(cli.finish(0, b"q\n"))[-1] == "disconnect"
    with Terminal() as cli:
        cli.until(PICK)
        device = cli.command("3")
        connected = device.split("Connected to", 1)[1]
        assert "[sensor" in connected and connected.endswith(" #3]> ") and "\x1b" not in connected
        status = cli.command("status")
        assert r"sensor\\path\n\t\u{1b}[31m" in status and "\x1b" not in status
        cli.finish(0, b"exit\n")
    with Terminal("session-rescan") as cli:
        assert "a-device" in cli.until(PICK)
        second = cli.command("r", PICK)
        assert "z-device" in second and "a-device" not in second
        cli.command("5", PICK)
        selected = cli.command("1")
        assert "z-device" in selected and selected.endswith("[Updated #1]> ")
        assert trace(cli.finish(0, b"quit\n")).count("connect z-device") == 1
    with Terminal("empty") as cli:
        assert "No devices" in cli.until(PICK)
        cli.command("1", PICK)
        assert "No devices" in cli.command("r", PICK)
        cli.finish(0, b"q\n")
    with Terminal() as cli:
        cli.until(PICK)
        assert trace(cli.finish(0, b"\x04")) == ["start", "stop"]
    for interrupt in [False, True]:
        with Terminal() as cli:
            cli.connect()
            if interrupt:
                cli.proc.send_signal(signal.SIGINT)
            # EOF discards a partially typed command.
            log = cli.finish(130 if interrupt else 0, b"" if interrupt else b"write 2 with-response 01\x04\x04")
            assert trace(log) == ["start", "stop", "connect z-device", "discover", "disconnect"], log


def picker_input_boundary():
    # A paste can contain complete commands and an unterminated draft.
    # Neither belongs to the device selected by the first line.
    for term in ["xterm", "dumb"]:
        with Terminal(term=term, echo=True) as cli:
            cli.until(PICK)
            cli.send(b"5\nwrite 2 with-response 01\nwrite 2 with-response ")
            cli.until(PROMPT)
            assert "3 services" in cli.command("status")
            log = cli.finish(0, b"exit\n")
            assert trace(log) == ["start", "stop", "connect z-device", "discover", "disconnect"], log


def arrow_picker():
    down, up = b"\x1b[B", b"\x1b[A"
    with Terminal(echo=True) as cli:
        cli.until(PICK)
        cli.until("↑/↓".encode())
        flags = cli.settings()[3]
        assert not flags & (termios.ECHO | termios.ICANON) and flags & termios.ISIG
        cli.send(b"\x1b")
        cli.send(b"[B")
        first = cli.highlight(1, 6)
        assert first.count("a-device") == 1 and '"Twin"' in first and "-55" in first
        previous = 1
        for key, row in [(b"\x1bOA", 5), (down, 1), (b"\x1bOB", 2)]:
            cli.send(key)
            change = cli.highlight(row, 7 - row)
            assert re.search(fr"│\s*{previous}\b", change), change
            previous = row
        assert "b-device" in change and '"Twin"' in change
        assert trace(cli.err[:cli.cursor].decode()) == ["start", "stop"]
        assert cli.command("").endswith("[Twin #2]> ")
        assert not cli.settings()[3] & (termios.ECHO | termios.ICANON)
        log = cli.finish(0, b"quit\n")
        assert "❯ #" not in log
        assert trace(log) == [
            "start", "stop", "connect b-device", "discover", "disconnect"]

    with Terminal(size=(24, 40)) as cli:
        cli.until(PICK)
        cli.send(down)
        row = cli.highlight(1, 6).split("\x1b[7m")[1].split("\x1b[0m")[0]
        assert len(row) <= 40 and ("a-device" in row or "Twin" in row), row
        assert cli.command("").endswith("[Twin #1]> ")
        cli.finish(0, b"quit\n")
    for size in [(1, 80), (2, 10)]:
        # Never offer a table with only row numbers or paint above the screen.
        with Terminal(size=size) as cli:
            menu = cli.until(rb"Choose device[^\n]*> ")
            assert "a-device" in menu and "↑/↓" not in menu, menu
            assert cli.settings() == cli.original
            assert cli.command("2").endswith("[Twin #2]> ")
            cli.finish(0, b"quit\n")
    with Terminal(size=(6, 120)) as cli:
        # One visible slot. Wrap and scroll through it without changing global row IDs.
        menu = cli.until(PICK)
        assert "a-device" in menu and "z-device" not in menu
        for key, row, device in [(up, 5, "z-device"), (down, 1, "a-device"), (down, 2, "b-device")]:
            cli.send(key)
            assert device in cli.highlight(row, 2)
        assert cli.command("").endswith("[Twin #2]> ")
        assert "connect b-device" in trace(cli.finish(0, b"quit\n"))
    with Terminal(size=(8, 120)) as cli:
        # Moving past a three-row window should shift its contents by one device.
        menu = cli.until(PICK)
        assert "sensor" in menu and "<unnamed>" not in menu
        for row in [1, 2, 3]:
            cli.send(down)
            cli.highlight(row, 5 - row)
        cli.send(down)
        shifted = cli.highlight(4, 2)
        assert re.findall(r"[│❯]\s*(\d+)\s*┆", shifted) == ["2", "3", "4"], shifted
        for row in [3, 2]:
            cli.send(up)
            cli.highlight(row, 6 - row)
        cli.send(up)
        shifted = cli.highlight(1, 4)
        assert re.findall(r"[│❯]\s*(\d+)\s*┆", shifted) == ["1", "2", "3"], shifted
        assert cli.command("").endswith("[Twin #1]> ")
        assert "connect a-device" in trace(cli.finish(0, b"quit\n"))

    with Terminal() as cli:
        cli.until(PICK)
        cli.send(up)
        cli.highlight(5, 2)
        assert "│ 5 " in cli.command("\x1b[", PICK)
        cli.send(down)
        cli.highlight(1, 6)
        assert "│ 1 " in cli.command("\x1b[C2", PICK)
        cli.command("6", PICK)
        cli.send(up)
        cli.highlight(5, 2)
        typed = cli.command("1\x7f2")
        assert "│ 5 " in typed and typed.endswith("[Twin #2]> "), typed
        cli.finish(0, b"exit\n")
    with Terminal("session-rescan") as cli:
        cli.until(PICK)
        cli.send(down)
        cli.highlight(1, 6)
        cli.command("r", PICK)
        cli.command("", PICK)
        cli.send(up)
        assert "z-device" in cli.highlight(1, 2)
        assert cli.command("").endswith("[Updated #1]> ")
        assert trace(cli.finish(0, b"q\n")).count("connect z-device") == 1
    with Terminal("empty") as cli:
        cli.until(PICK)
        assert "\x1b[7m" not in cli.command("\x1b[A\x1b[B", PICK)
        cli.finish(0, b"q\n")
    for action in ["interrupt", "eof", "quit"]:
        with Terminal(echo=True) as cli:
            cli.until(PICK)
            cli.send(down * 3)
            for row in range(1, 4):
                update = cli.highlight(row, 7 - row)
            assert r"sensor\\path\n\t\u{1b}[31m" in update and "\x1b[31m" not in update
            if action == "interrupt":
                cli.proc.send_signal(signal.SIGINT)
                log = cli.finish(130)
                assert "\nerror: selection cancelled" in log, log
            else:
                log = cli.finish(0, b"q\n" if action == "quit" else b"\x04")
            assert "\x1b[31m" not in log and trace(log) == ["start", "stop"]


def scan_progress():
    def scan(scenario, seconds=2, **options):
        return Terminal(scenario, "--timeout", str(seconds), subcommand="scan",
                        tty_in=False, tty_out=True, **options)

    # Compare with the normal piped table, accounting for PTY line endings.
    plain = subprocess.run([BIN, "scan", "--test-scenario", "populated"],
                           capture_output=True, check=True, timeout=5)
    assert plain.stdout and not plain.stderr
    table = plain.stdout.decode()
    with scan("populated") as cli:
        log = cli.finish(0).replace("\r\n", "\n")
        assert log.endswith(table), log
        progress = log[:-len(table)]
        frames = re.findall(r"\r(.) Scanning… (\d+)s · Ctrl-C to cancel", progress)
        assert len({icon for icon, _ in frames}) > 1, frames
        assert {"0", "1"} <= {elapsed for _, elapsed in frames}, frames
        assert re.search(r"\r +\r$", progress), log

    with scan("populated", term="dumb") as cli:
        assert cli.finish(0).replace("\r\n", "\n") == "Scanning…\n" + table
    with scan("empty") as cli:
        log = cli.finish(0)
        assert "Scanning" in log and re.search(r"\r +\r$", log) and "\n" not in log, log

    # Distinct terminals expose which stream carries the spinner. Keep both
    # slaves open so a readable master means output rather than EOF.
    out, out_tty = pty.openpty()
    err, err_tty = pty.openpty()
    try:
        subprocess.run([BIN, "scan", "--test-scenario", "empty", "--timeout", "1"],
                       stdin=subprocess.DEVNULL, stdout=out_tty, stderr=err_tty,
                       env={**os.environ, "TERM": "xterm"}, check=True, timeout=5)
        ready, _, _ = select.select([out, err], [], [], 1)
        assert ready == [err] and b"Scanning" in os.read(err, 1024)
    finally:
        for fd in (out, out_tty, err, err_tty):
            os.close(fd)

    for scenario, code in [("scan-error", 4), ("start-timeout", 5), ("cleanup-error", 4)]:
        with scan(scenario) as cli:
            log = cli.finish(code)
            assert "Scanning" in log and re.search(r"\r +\rerror:", log), log

    with scan("wait-for-signal", seconds=60) as cli:
        cli.until(b"fixture: scan ready")
        cli.until(rb"\r[^\r\n]+ Scanning")
        cli.proc.send_signal(signal.SIGINT)
        log = cli.finish(130)
        assert log.count("fixture: scan stopped") == 1, log
        assert re.search(r"\r +\rerror: scan cancelled", log), log

    with Terminal("populated", subcommand="scan", tty_in=False) as cli:
        cli.values(plain.stdout)
        assert cli.finish(0) == ""
    with scan("populated", tty_err=False) as cli:
        cli.values(plain.stdout.replace(b"\n", b"\r\n"))
        assert cli.finish(0) == ""


def progress():
    with Terminal("populated", term="dumb") as cli:
        assert "↑/↓" not in cli.until(rb"Choose device[^\n]+> ")
        assert cli.settings() == cli.original
        cli.command("5")
        log = cli.finish(0, b"quit\n").replace("\r\n", "\n")
        assert "\r" not in log and "\x1b" not in log
        for stage in ["Scanning", "Connecting to #5", "Discovering services"]:
            assert log.count(stage) == 1, log

    # Wait for actual frames before interrupting the real-clock connection.
    with Terminal("connect-timeout") as cli:
        cli.until(PICK)
        cli.send(b"5\n")
        frame = rb"\r[^\r\n]+ Connecting to #5[^\r\n]*10s"
        frames = cli.until(frame) + cli.until(frame)
        assert len(set(re.findall(r"\r(.) Connecting to #5", frames))) == 2, frames
        cli.proc.send_signal(signal.SIGINT)
        log = cli.finish(130)
        assert "Discovering services" not in log and "connect cancelled" in log, log
        assert re.search(r"\r +\rfixture: disconnect", log) and trace(log) == ["disconnect"], log

    for fixture, operation in [("connect-timeout", "connect"), ("discovery-timeout", "discover services")]:
        with Terminal(fixture, "--timeout", "2") as cli:
            cli.until(PICK)
            log = cli.finish(5, b"5\n")
            stage = "Connecting to #5" if operation == "connect" else "Discovering services"
            assert re.search(stage + r"[^\r\n]*1s / 2s", log), log
            # A wrapped frame would leave an extra line behind on every tick.
            for line in log.splitlines():
                if "Scanning" in line or stage in line:
                    assert len(line) < 40, line
            assert ("Discovering services" in log) == (operation != "connect")
            assert re.search(r"\r +\rfixture: disconnect", log) and trace(log) == ["disconnect"], log
            assert f'error: {operation}: device "z-device": timed out' in log and "--timeout" in log
            assert not PROMPT.search(cli.err)


def values_and_failures():
    for fixture, command, data in [("populated", "read-text 1", b"000aff\n"),
                                   ("read-empty", "read 1", b"\n"), ("cross-service", "read 3", b"fe01\n")]:
        with Terminal(fixture) as cli:
            cli.connect()
            reply = cli.command(command, value=data)
            assert fixture != "populated" or "UTF-8" in reply
            cli.finish(0, b"quit\n")
    with Terminal("empty-services") as cli:
        assert "No readable or writable" in cli.connect()
        cli.finish(0, b"quit\n")
    with Terminal("session-lost") as cli:
        cli.connect()
        resumed = cli.until(PROMPT)
        assert "Connection lost" in resumed and "Reconnected." in resumed, resumed
        assert resumed.endswith("[Updated #5]> "), resumed
        assert "z-device" in cli.command("status")
        log = cli.finish(0, b"exit\n")
        assert trace(log) == ["start", "stop"] + ["connect z-device", "discover", "disconnect"] * 2, log
    for fixture, code in [("session-gone", 4), ("discovery-collision", 3),
                          ("duplicate-service", 3), ("duplicate-characteristic", 3)]:
        with Terminal(fixture) as cli:
            cli.until(PICK)
            log = cli.finish(code, b"5\n")
            assert "z-device" in log.split("Choose device")[-1] and not PROMPT.search(cli.err), log
            assert "duplicate" in log if fixture.startswith("duplicate") else trace(log)[-1] == "disconnect", log
    for fixture, command, code in [("disconnect-error", "quit", 4), ("read-error", "read 1", 4),
                                    ("write-error", "write 2 with-response 01", 4),
                                    ("write-timeout", "write 2 with-response 01", 5),
                                    ("cancel-write", "write 2 with-response 01", 130)]:
        with Terminal(fixture, "--timeout", "20" if code == 130 else "1") as cli:
            cli.connect()
            cli.send((command + "\n").encode())
            if code == 130:
                cli.until(b"fixture: write ")
                cli.proc.send_signal(signal.SIGINT)
            log = cli.finish(code)
            assert trace(log)[-1] == "disconnect", log
            if command.startswith("write"):
                assert log.count("fixture: write ") == 1 and "may already have taken effect" in log, log


def rejected_att_reads():
    pressure = WRITE.partition(" ")[2]
    with Terminal("read-att-error") as cli:
        cli.connect()
        for verb in ["read", "read-hex", "read-text"]:
            if verb == "read-hex":
                cli.command("listen 2", value=b"[2] 000aff\n[2] \n[2] fe01\n")
            reply = cli.command(f"{verb} 1")
            assert reply.endswith("[Updated #5]> "), reply
            for detail in ["row 1", "CBATTErrorDomain", "0x80", "Unknown ATT error."]:
                assert detail in reply, reply
            assert trace(reply) == [READ], reply
        status = cli.command("status")
        assert "z-device" in status and "Listening on row 2" in status, status
        assert "Stopped listening" in cli.command("unlisten")
        cli.command("read-text 2", value=b'"ok"\n')
        log = cli.finish(0, b"exit\n")
        assert trace(log) == [
            "start", "stop", "connect z-device", "discover", READ,
            "notifications", f"subscribe {pressure}", READ, READ,
            f"unsubscribe {pressure}", f"read {pressure}", "disconnect",
        ], log


def bench_lamp():
    with Terminal("bench") as cli:
        cli.until(PICK)
        assert cli.command("1").endswith("[Desk Lamp #1]> ")
        cli.command("read 1", value=b"57\n")
        cli.command("read-text 2", value=b'"off"\n')
        assert "Listening on row 2" in cli.command("listen 2")
        assert "completed" in cli.command("write-text 3 with-response on", value=b"[2] 6f6e\n")
        assert "completed" in cli.command("write-text 3 with-response on")
        assert "completed" in cli.command("write 3 with-response 6f6666", value=b"[2] 6f6666\n")
        assert "Stopped listening" in cli.command("unlisten")
        # Change the state without a listener. The fresh read must not replay "off".
        cli.command("write-text 3 with-response on")
        cli.command("read-text 2", value=b'"on"\n')
        assert not trace(cli.finish(0, b"exit\n"))
    # A new connection starts off even when the previous one ended on.
    for _ in range(2):
        with Terminal("bench") as cli:
            cli.until(PICK)
            assert cli.command("2").endswith("[Desk Lamp #2]> ")
            cli.command("read-text 2", value=b'"off"\n')
            cli.command("write 3 with-response 6f6e")
            cli.command("read-text 2", value=b'"on"\n')
            assert not trace(cli.finish(0, b"exit\n"))


def standard_values():
    for verb, values in [("listen", ["87%", "86%", "85%"]), ("listen-hex", ["57", "56", "55"])]:
        with Terminal("bench", tty_out=True) as cli:
            cli.until(PICK)
            menu = cli.command("1")
            assert "Battery Service" in menu and "Battery Level" in menu
            assert f"00002a19{UUID_SUFFIX}" in menu and "[read, notify]" in menu
            assert "87%\r\n" in cli.command("read 1")
            assert "57\r\n" in cli.command("read-hex 1")
            assert "6f6666\r\n" in cli.command("read 2")  # Proprietary UTF-8 stays hex.
            assert '"off"\r\n' in cli.command("read-text 2")
            cli.send(f"{verb} 1\n".encode())
            for value in values:
                cli.until(rb"\[1\] " + value.encode() + rb"\r?\n")
            cli.send(b"unlisten\n")
            cli.until(rb"Stopped listening")
            cli.until(PROMPT)
            assert "85%\r\n" in cli.command("read 1")
            assert "55\r\n" in cli.command("read-hex 1")
            cli.finish(0, b"exit\n")

    # Redirected stdout preserves bytes even for well-formed standard values.
    with Terminal("bench") as cli:
        cli.until(PICK)
        cli.command("2")
        cli.command("read 1", value=b"2a\n")
        cli.command("listen 1", value=b"[1] 2a\n[1] 29\n[1] 28\n")
        cli.finish(0, b"exit\n")
    with Terminal("session", tty_out=True) as cli:
        cli.connect()
        assert "6f6b\r\n" in cli.command("read 1")  # Invalid Battery Level length.
        assert trace(cli.finish(0, b"exit\n")).count(READ) == 1


def live_notifications():
    level, pressure = READ.partition(" ")[2], WRITE.partition(" ")[2]
    early = b"[1] 000aff\n[1] \n[1] fe01\n"
    # With a shared terminal, a real-time value must redraw the partial input.
    with Terminal("session-live", tty_out=True, echo=True) as cli:
        cli.connect()
        cli.send(b"listen 1\n")
        cli.until(rb"\[1\] 1%\r?\n")
        cli.send(b"sta")
        cli.until(rb"\[1\] [0-9]+%\r?\n\[Updated #5\]> sta")
        cli.send(b"tus\n")
        cli.until(rb"3 services")
        cli.send('write-text 2 with-response caféx\x7f\n'.encode())
        cli.until(rb"\[1\] 636166c3a9\r?\n")
        cli.send(b"unlisten\n")
        cli.until(rb"Stopped listening")
        cli.until(PROMPT)
        assert not cli.settings()[3] & (termios.ECHO | termios.ICANON)
        log = cli.finish(0, b"exit\n")
        assert len([line for line in trace(log) if line.startswith("write ")]) == 1
    for sig in [signal.SIGINT, signal.SIGTERM, signal.SIGHUP]:
        with Terminal("session", tty_out=True, echo=True) as cli:
            cli.connect()
            cli.send(b"listen 1\n")
            cli.until(rb"\[1\] fe01\r?\n")
            cli.send(b"stat")
            cli.until(rb"\[Updated #5\]> stat")
            cli.proc.send_signal(sig)
            log = cli.finish(130)
            assert "stat\r\nfixture: unsubscribe " in log, log
            assert trace(log)[-2:] == [f"unsubscribe {level}", "disconnect"]
    with Terminal() as cli:
        cli.connect()
        help_text = cli.command("help")
        assert "listen N" in help_text and "unlisten" in help_text
        assert "Not listening" in cli.command("unlisten")
        for command in ["listen", "listen 0", "listen 99", "listen 1 2", "unlisten 1"]:
            cli.command(command)
        # Hold a partial write in the terminal until the early values have arrived.
        cli.send(b"listen 1\nwrite 2 with-response 0")
        assert "Listening on row 1" in cli.until(PROMPT)
        cli.values(early)
        assert "completed" in cli.command("1", value=b"[1] 01\n")
        status = cli.command("status").lower()
        assert "listening" in status and "row 1" in status, status
        assert "Already listening" in cli.command("listen 2")
        for verb in ["read", "read-hex", "read-text"]:
            blocked = cli.command(f"{verb} 1")
            assert "Cannot read row 1" in blocked and "unlisten" in blocked, blocked
        assert "Stopped listening" in cli.command("unlisten")
        assert "Listening on row" not in cli.command("status")
        cli.command("read-text 1", value=b'"ok"\n')
        assert "Not listening" in cli.command("unlisten")
        assert "completed" in cli.command("write 2 with-response ff")
        assert "Listening on row 2" in cli.command("listen 2", value=early.replace(b"[1]", b"[2]"))
        cli.command("read 1", value=b"6f6b\n")
        log = cli.finish(0, b"quit\n")
        assert trace(log) == [
            "start", "stop", "connect z-device", "discover",
            "notifications", f"subscribe {level}", WRITE + " with-response [1]",
            f"unsubscribe {level}", READ, WRITE + " with-response [255]",
            "notifications", f"subscribe {pressure}", READ, f"unsubscribe {pressure}", "disconnect",
        ], log

    with Terminal() as cli:
        cli.connect()
        # Queue a read right behind unlisten. The last update was fe01, the read is 6f6b.
        for listen, read in [("listen", "read"), ("listen-hex", "read-hex")]:
            cli.command(f"{listen} 1", value=early)
            assert "unlisten" in cli.command(f"{read} 1")
            cli.send(f"unlisten\n{read} 1\n".encode())
            assert "Stopped listening" in cli.until(PROMPT)
            assert trace(cli.until(PROMPT)) == [READ]
            cli.values(b"6f6b\n")
        assert trace(cli.finish(0, b"exit\n")) == [
            "start", "stop", "connect z-device", "discover",
            *(["notifications", f"subscribe {level}", f"unsubscribe {level}", READ] * 2),
            "disconnect",
        ]

    with Terminal("cross-service") as cli:
        cli.connect()
        cli.command("listen 1", value=early)
        cli.command("read 3", value=b"fe01\n")  # Same characteristic UUID, different service.
        assert "Cannot read row 1" in cli.command("read 1")
        cli.command("unlisten")
        cli.command("listen 3", value=early.replace(b"[1]", b"[3]"))
        cli.command("read 1", value=b"000aff\n")
        assert "Cannot read row 3" in cli.command("read 3")
        sibling = level.replace("0000180f", "00001810")
        assert trace(cli.finish(0, b"exit\n"))[-2:] == [f"unsubscribe {sibling}", "disconnect"]
    with Terminal("notify-unsupported") as cli:
        cli.connect()
        assert "support" in cli.command("listen 1")
        cli.command("read 1", value=b"000aff\n")
        assert trace(cli.finish(0, b"quit\n")) == ["disconnect"]

    with Terminal("notify-quiet") as cli:
        cli.connect()
        cli.command("listen 2")  # This row indicates but has no read capability.
        cli.command("unlisten")
        assert "does not support read" in cli.command("read 2")
        cli.finish(0, b"exit\n")

    for interrupt in [True, False]:
        with Terminal("notify-quiet") as cli:
            cli.connect()
            assert "Listening on row 1" in cli.command("listen 1")
            if interrupt:
                cli.proc.send_signal(signal.SIGINT)
            log = cli.finish(130 if interrupt else 0, b"" if interrupt else b"\x04")
            assert trace(log)[-2:] == [f"unsubscribe {level}", "disconnect"], log

    for fixture, command, code, message in [
        ("subscribe-error", None, 4, "fixture subscribe failed"),
        ("subscribe-timeout", None, 5, "timed out"),
        ("notify-error", None, 4, "fixture notification failed"),
        ("notify-end", None, 4, "stream ended"),
        ("unsubscribe-error", "unlisten", 4, "fixture unsubscribe failed"),
        ("unsubscribe-timeout", "unlisten", 5, "timed out"),
        ("unsubscribe-timeout", "quit", 4, "timed out"),
    ]:
        with Terminal(fixture, "--timeout", "1") as cli:
            cli.connect()
            if command:
                cli.command("listen 1")
            if fixture == "notify-error":
                cli.expected += b"[1] 000aff\n"
            queued = "read 1\n" if command == "unlisten" else ""
            log = cli.finish(code, ((command or "listen 1") + "\n" + queued).encode())
            assert message in log, log
            assert "Stopped listening" not in log, log
            assert trace(log) == ["notifications", f"subscribe {level}", f"unsubscribe {level}", "disconnect"], log


def copied_commands():
    import shlex

    def replay(cli, line, fixture, expected, stdout=b""):
        reply = cli.command("copy " + line)
        command, prompt = reply.splitlines()
        assert PROMPT.fullmatch(prompt.encode()), reply
        words = shlex.split(command)
        if fixture == "bench":
            assert words == ["./examples/bench", *expected], command
            words.extend(["--test-scenario", "bench"])
        else:
            assert words == ["./target/test-backend/debug/blectl", expected[0],
                             "--test-scenario", fixture, *expected[1:]], command
        # Only invoke the known fake executable, never an emitted path or a shell.
        result = subprocess.run([BIN, *words[1:]], stdin=subprocess.DEVNULL, capture_output=True,
                                timeout=5, check=True)
        assert result.stdout == stdout, result
        return result.stderr.decode()

    def target(device, service, characteristic):
        return ["--id", device, "--service", service, "--characteristic", characteristic]

    with Terminal("bench") as cli:
        cli.until(PICK)
        cli.command("1")
        battery = target("lamp-a", "180f", "2a19")
        replay(cli, "read 1", "bench", ["read", *battery], b"57\n")
        for line in ["notify 1", "listen 1", "listen-hex 1"]:
            replay(cli, line, "bench", ["notify", *battery], b"57\n56\n55\n")
        suffix = "-5ec9-43db-90ae-42d72bf9df73"
        state = target("lamp-a", "1e040000" + suffix, "1e040001" + suffix)
        replay(cli, "read-text 2", "bench", ["read", *state], b"6f6666\n")
        switch = target("lamp-a", "1e040000" + suffix, "1e040002" + suffix)
        replay(cli, "write 3 with-response 6F6E", "bench",
               ["write", *switch, "--mode", "with-response", "--value", "6f6e"])
        cli.command("read-text 2", value=b'"off"\n')
        for line in ["read 3", "notify 3", "write 1 with-response 00", "write 3 without-response 00"]:
            assert "does not support" in cli.command("copy " + line)
        assert "Unknown characteristic row" in cli.command("copy read 99")
        cli.finish(0, b"exit\n")

    with Terminal("cross-service") as cli:
        cli.connect()
        for row, service, value in [(1, "180f", b"000aff\n"), (3, "1810", b"fe01\n")]:
            replay(cli, f"read-hex {row}", "cross-service",
                   ["read", *target("z-device", service, "2a19")], value)
        cli.finish(0, b"exit\n")

    with Terminal() as cli:
        cli.connect()
        assert "copy" in cli.command("help")
        for line in ["copy", "copy exit", "copy write 2 auto aa", "copy read 1 2", "copy copy read 1"]:
            reply = cli.command(line)
            assert "--id" not in reply and "--test-scenario" not in reply, reply
        cli.command("listen 1", value=b"[1] 000aff\n[1] \n[1] fe01\n")
        payload = '  "café" $HOME \'end\'  '
        calls = replay(cli, "write-text 2 without-response " + payload, "session",
                       ["write", *target("z-device", "1810", "2a35"),
                        "--mode", "without-response", "--value", payload.encode().hex()])
        assert f"{WRITE} without-response {list(payload.encode())}" in trace(calls)
        assert "Listening on row 1" in cli.command("status")
        pair = READ.partition(" ")[2]
        assert trace(cli.finish(0, b"exit\n")) == [
            "start", "stop", "connect z-device", "discover",
            "notifications", "subscribe " + pair, "unsubscribe " + pair, "disconnect"]

    with Terminal() as cli:
        cli.until(PICK)
        cli.command("3")  # The device ID contains a newline and a tab.
        message = cli.command("copy read 1")
        assert "--id" not in message and "\x1b" not in message, message
        assert READ not in trace(cli.finish(0, b"exit\n"))


def command_history():
    up, down = b"\x1b[A", b"\x1b[B"
    ss3_up, ss3_down = b"\x1bOA", b"\x1bOB"

    with Terminal(term="dumb") as cli:
        cli.connect()
        assert "Escape" in cli.command("write-text 2 with-response ab\x1b[Ac")
        cli.command("read 1", value=b"6f6b\n")
        assert trace(cli.finish(0, b"exit\n")) == [
            "start", "stop", "connect z-device", "discover", READ, "disconnect"]

    def recall(cli, keys, expected):
        cli.send(keys)
        cli.until(re.escape(b"\r\x1b[2K[Updated #5]> " + expected.encode()))

    with Terminal(echo=True) as cli:
        cli.connect()
        assert "↑/↓" in cli.command("help")
        cli.command("read 1", value=b"6f6b\n")
        cli.command("status")
        cli.command("status")
        cli.command("   ")
        cli.send(b"\x1b")
        recall(cli, b"[A", "status")
        recall(cli, ss3_up, "read 1")
        recall(cli, up, "help")
        cli.send(up + b"\n")  # The oldest entry stays selected.
        assert "write-text" in cli.until(PROMPT)
        recall(cli, up, "help")
        recall(cli, up, "status")
        recall(cli, up, "read 1")
        cli.send(b"\n")
        cli.until(PROMPT)
        cli.values(b"6f6b\n")

        recall(cli, b"sta" + up, "read 1")
        recall(cli, ss3_down, "sta")
        assert "3 services" in cli.command("tus")
        assert "without a row number" in cli.command("unlisten 5")
        recall(cli, up, "unlisten 5")
        assert "Not listening" in cli.command("\x7f\x7f")

        original = "write-text 2 with-response  café"
        assert "completed" in cli.command(original)
        recall(cli, up, original)
        assert "completed" in cli.command("\x7fe")
        recall(cli, up, "write-text 2 with-response  cafe")
        recall(cli, up, original)  # Editing history did not overwrite the old bytes.
        log = cli.finish(0, b"\x15exit\n")
        assert "^[[A" not in log and "^[[B" not in log and "�" not in log
        assert trace(log) == [
            "start", "stop", "connect z-device", "discover", READ, READ,
            WRITE + f" with-response {list(' café'.encode())}",
            WRITE + f" with-response {list(' cafe'.encode())}", "disconnect",
        ], log

    with Terminal() as cli:
        cli.connect()
        cli.send(up + down + up + b"\n")
        reply = cli.until(PROMPT)
        assert "Enter a command" not in reply and "exit" not in reply, reply
        assert trace(cli.finish(0, b"quit\n")) == [
            "start", "stop", "connect z-device", "discover", "disconnect"]

    with Terminal("session-live", tty_out=True, echo=True) as cli:
        cli.connect()
        cli.command("status")
        cli.send(b"listen 1\n")
        cli.until(rb"\[1\] 1%\r?\n")
        recall(cli, b"sta" + up, "listen 1")
        recall(cli, up, "status")
        # A notification redraws the selected line without recording or submitting it.
        cli.until(rb"\[1\] [0-9]+%\r?\n\[Updated #5\]> status")
        recall(cli, down, "listen 1")
        recall(cli, down, "sta")
        cli.send(b"tus\n")
        cli.until(b"3 services")
        cli.send(b"unlisten\n")
        cli.until(b"Stopped listening")
        cli.until(PROMPT)
        recall(cli, up, "unlisten")
        recall(cli, up, "status")
        recall(cli, up, "listen 1")
        log = cli.finish(0, b"\x04")
        assert trace(log).count("subscribe " + READ.partition(" ")[2]) == 1, log
        assert trace(log)[-1] == "disconnect"


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run this script without Python optimization")
    closed_output()
    debug_reports()
    bounded_debug_output()
    conversation()
    input_and_exit()
    picker_input_boundary()
    arrow_picker()
    command_history()
    scan_progress()
    progress()
    values_and_failures()
    rejected_att_reads()
    bench_lamp()
    standard_values()
    copied_commands()
    live_notifications()
    print("connect PTY checks passed")

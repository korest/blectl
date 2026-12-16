pub(crate) mod copy;

use crate::{
    assigned,
    backend::Advertisement,
    gatt::{self, Service, WriteMode},
};
use std::fmt::Write;

pub const HELP: &str = "\
status                     Show the device and inventory counts
list, ls                   Show characteristic rows for this connection
read N                     Read a standard value or fall back to hex
read-hex N                 Read raw hexadecimal bytes
read-text N                Read quoted UTF-8 text
write N MODE HEX           Example  write 2 with-response 00ff
write-text N MODE TEXT     Example  write-text 2 without-response hi
listen N                   Stream updates as [N] VALUE
listen-hex N               Always stream raw hex as [N] HEX
unlisten                   Stop the active subscription
copy read N                Print a one-shot read command
copy notify N              Print a one-shot notification command
copy write N MODE HEX      Print a write command without sending it
copy write-text …          Convert the same text write to one-shot hex
help, ?                    Show these commands
quit, exit, q              Disconnect and exit
↑/↓                        Recall commands in this session. Enter submits.
N is a characteristic row. MODE is with-response or without-response.
Automatic reads and updates keep hex when stdout is redirected.
For write-text, everything after one space following MODE is sent literally.
Listen to one row at a time. You can still write while listening.
Use unlisten before reading the active row. Other readable rows stay available.
Copy prints a command for your shell. It never runs it or changes the clipboard.
";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    #[default]
    Auto,
    Hex,
    Text,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Copy(String),
    Status,
    List,
    Help,
    Quit,
    Listen {
        row: usize,
        format: Format,
    },
    Unlisten,
    Read {
        row: usize,
        format: Format,
    },
    Write {
        row: usize,
        mode: WriteMode,
        value: Vec<u8>,
    },
}

pub(crate) fn identity(device: &Advertisement) -> String {
    let name = device
        .name
        .as_deref()
        .map_or_else(|| "<unnamed>".to_owned(), |n| format!("{n:?}"));
    format!("Connected to {name} ({:?})", device.id)
}

pub(crate) fn device_prompt(number: usize, device: &Advertisement) -> String {
    let name = device
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&device.id);
    // Keep the delimiter unambiguous even if a device advertises a prompt.
    let mut chars = name.escape_debug().map(|c| match c {
        '[' => '(',
        ']' => ')',
        _ => c,
    });
    let mut label: String = chars.by_ref().take(24).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    format!("[{label} #{number}]> ")
}

/// The terminal reader has already removed the line ending.
pub fn parse(line: &str) -> Result<Command, &'static str> {
    // Plain terminals can deliver a navigation key as literal payload bytes.
    if line.contains('\x1b') {
        return Err("Escape sequence in command. Retype it or use hex for a literal Escape byte.");
    }
    if let Some(action) = line.strip_prefix("copy ") {
        return Ok(Command::Copy(action.to_owned()));
    }
    let (verb, args) = match line {
        "copy" => return Err("Use copy with read, notify or write"),
        "status" => return Ok(Command::Status),
        "list" | "ls" => return Ok(Command::List),
        "help" | "?" => return Ok(Command::Help),
        "quit" | "exit" | "q" => return Ok(Command::Quit),
        "unlisten" => return Ok(Command::Unlisten),
        _ => line.split_once(' ').unwrap_or((line, "")),
    };
    if verb == "unlisten" {
        return Err("Type unlisten without a row number to stop the active subscription.");
    }
    if !matches!(
        verb,
        "read" | "read-hex" | "read-text" | "write" | "write-text" | "listen" | "listen-hex"
    ) {
        return Err("Enter a command or type help");
    }
    // Limit splitting so every byte after the mode separator belongs to the payload.
    let mut args = args.splitn(3, ' ');
    let row = args
        .next()
        .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .ok_or("Enter a positive characteristic row number")?;
    if !matches!(verb, "write" | "write-text") {
        if args.next().is_some() {
            return Err("Expected only a row number after the command");
        }
        let format = match verb {
            "read-text" => Format::Text,
            "read-hex" | "listen-hex" => Format::Hex,
            _ => Format::Auto,
        };
        return Ok(if matches!(verb, "listen" | "listen-hex") {
            Command::Listen { row, format }
        } else {
            Command::Read { row, format }
        });
    }
    let mode = WriteMode::parse(args.next().unwrap_or_default())?;
    let payload = args
        .next()
        .filter(|s| !s.is_empty())
        .ok_or("Missing write payload")?;
    let value = if verb == "write-text" {
        payload.as_bytes().to_vec()
    } else {
        gatt::hex(payload)?
    };
    Ok(Command::Write { row, mode, value })
}

pub fn inventory(services: &[Service]) -> String {
    let mut output = String::new();
    let mut row = 0;
    let mut readable = false;
    let mut writable = false;
    for service in services {
        let label = assigned::service_name(&service.uuid).unwrap_or("Service");
        writeln!(output, "{label} {}", service.uuid).unwrap();
        for c in &service.characteristics {
            row += 1;
            readable |= c.read;
            writable |= c.write || c.write_without_response;
            write!(output, "{row}  ").unwrap();
            if let Some(name) = assigned::characteristic_name(&c.uuid) {
                write!(output, "{name}  ").unwrap();
            }
            writeln!(output, "{}  [{}]", c.uuid, c.capabilities()).unwrap();
        }
    }
    match (readable, writable) {
        (false, false) => output.push_str("No readable or writable characteristics.\n"),
        (false, true) => output.push_str("No readable characteristics.\n"),
        (true, false) => output.push_str("No writable characteristics.\n"),
        (true, true) => {}
    }
    output
}

/// The flag requests an invalid UTF-8 warning on stderr, separate from the value.
pub fn value(
    bytes: &[u8],
    format: Format,
    service: &str,
    characteristic: &str,
    terminal: bool,
) -> (String, bool) {
    let decoded = match format {
        Format::Text => std::str::from_utf8(bytes).ok().map(|s| format!("{s:?}")),
        Format::Auto if terminal => assigned::decode(service, characteristic, bytes),
        _ => None,
    };
    match decoded {
        Some(value) => (format!("{value}\n"), false),
        None => (gatt::format_value(bytes), format == Format::Text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_keeps_the_picker_number_and_a_short_safe_device_label() {
        let mut device = Advertisement {
            id: "sensor-2".into(),
            name: Some("Desk sensor".into()),
            rssi: None,
            manufacturer_ids: vec![],
        };
        assert_eq!(device_prompt(2, &device), "[Desk sensor #2]> ");
        device.name = Some("x]>\n\x1b[31m".into());
        assert_eq!(device_prompt(2, &device), r"[x)>\n\u{1b}(31m #2]> ");
        let long = "é".repeat(30);
        device.name = Some(long.clone());
        assert_eq!(
            device_prompt(2, &device),
            format!("[{}… #2]> ", "é".repeat(24))
        );
        assert_eq!(
            identity(&device),
            format!("Connected to {long:?} (\"sensor-2\")")
        );
        for name in [None, Some("   ".into())] {
            device.name = name;
            assert_eq!(device_prompt(2, &device), "[sensor-2 #2]> ");
        }
    }

    #[test]
    fn commands_keep_one_based_rows_and_validate_the_whole_line() {
        assert_eq!(parse("status"), Ok(Command::Status));
        assert_eq!(parse("ls"), Ok(Command::List));
        assert_eq!(parse("?"), Ok(Command::Help));
        assert_eq!(parse("exit"), Ok(Command::Quit));
        assert_eq!(parse("q"), Ok(Command::Quit));
        assert_eq!(parse("list"), Ok(Command::List));
        assert_eq!(parse("help"), Ok(Command::Help));
        assert_eq!(parse("quit"), Ok(Command::Quit));
        for (verb, format) in [
            ("read", Format::Auto),
            ("read-hex", Format::Hex),
            ("read-text", Format::Text),
        ] {
            assert_eq!(
                parse(&format!("{verb} 12")),
                Ok(Command::Read { row: 12, format })
            );
        }
        for invalid in [
            "",
            " ",
            "quit now",
            "ls 2",
            "status extra",
            "exit now",
            "read",
            "read 0",
            "read +2",
            "read -1",
            "read 1 2",
            "read-text 18446744073709551616",
            "write 1 ff",
            "write 2 auto 00",
            "write 2 with-response a",
            "write 1 without-response ff 00",
            "write-text 1 with-response ",
            "write-text 0 with-response hi",
        ] {
            assert!(parse(invalid).is_err(), "accepted {invalid:?}");
        }
    }

    #[test]
    fn listen_requires_exactly_one_row_and_unlisten_takes_no_arguments() {
        assert_eq!(
            parse("listen 12"),
            Ok(Command::Listen {
                row: 12,
                format: Format::Auto
            })
        );
        assert_eq!(
            parse("listen-hex 1"),
            Ok(Command::Listen {
                row: 1,
                format: Format::Hex
            })
        );
        assert_eq!(parse("unlisten"), Ok(Command::Unlisten));
        for line in [
            "listen",
            "listen 0",
            "listen +1",
            "listen -1",
            "listen 1 ",
            "listen 1 2",
            "listen-hex 1 2",
            "read-hex 0",
            "listen 18446744073709551616",
            "unlisten 1",
            "unlisten ",
        ] {
            assert!(parse(line).is_err(), "accepted {line:?}");
        }
    }

    #[test]
    fn writes_keep_exact_bytes_including_literal_spaces_quotes_and_utf8() {
        assert_eq!(
            parse("write 2 with-response 00aF"),
            Ok(Command::Write {
                row: 2,
                mode: WriteMode::WithResponse,
                value: vec![0, 175]
            })
        );
        for payload in [" ", "  \"café\"  ", "hello\\n"] {
            assert_eq!(
                parse(&format!("write-text 3 without-response {payload}")),
                Ok(Command::Write {
                    row: 3,
                    mode: WriteMode::WithoutResponse,
                    value: payload.as_bytes().to_vec()
                })
            );
        }
    }

    #[test]
    fn values_quote_and_escape_text_or_warn_and_fall_back_to_hex() {
        let render = |bytes: &[u8], format| value(bytes, format, "custom", "unknown", true);
        assert_eq!(render(&[], Format::Auto), ("\n".into(), false));
        assert_eq!(render(&[], Format::Text), ("\"\"\n".into(), false));
        assert_eq!(
            render("é\n\"\x1b".as_bytes(), Format::Text),
            ("\"é\\n\\\"\\u{1b}\"\n".into(), false)
        );
        for format in [Format::Auto, Format::Hex, Format::Text] {
            assert_eq!(
                render(&[0, 255], format),
                ("00ff\n".into(), format == Format::Text)
            );
        }
    }

    #[test]
    fn inventory_numbers_shared_uuids_across_services_and_explains_empty_results() {
        assert!(inventory(&[]).contains("No readable or writable"));
        let services = ["a", "b"].map(|id| Service {
            uuid: id.into(),
            characteristics: vec![gatt::Characteristic {
                uuid: "shared".into(),
                read: id == "a",
                write_without_response: id == "b",
                ..Default::default()
            }],
        });
        let output = inventory(&services);
        let (a, b) = output.split_once("Service b").unwrap();
        assert!(a.contains("Service a") && a.contains("1  shared  [read]"));
        assert!(b.contains("2  shared  [write-without-response]"));
        assert!(inventory(&services[..1]).contains("No writable"));
        assert!(inventory(&services[1..]).contains("No readable"));
    }
}

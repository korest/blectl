use super::{Command, parse};
use crate::{
    assigned,
    gatt::{self, Characteristic, Service},
};
use std::fmt::Write;

fn id_argument(id: &str) -> Result<String, &'static str> {
    // Reject control characters, line breaks and bidirectional formatting.
    let unsafe_char = |c: char| {
        c.is_control()
            || matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{206f}')
    };
    if id.is_empty() || id.chars().any(unsafe_char) {
        return Err("Cannot safely display this device ID in a shell command");
    }
    let separator = if id.starts_with('-') { '=' } else { ' ' };
    if id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))
    {
        Ok(format!("--id{separator}{id}"))
    } else {
        // POSIX shell single quotes preserve every byte except a quote itself.
        Ok(format!("--id{separator}'{}'", id.replace('\'', "'\\''")))
    }
}

fn uuid(value: &str) -> Result<&str, &'static str> {
    if !value.split('-').map(str::len).eq([8, 4, 4, 4, 12])
        || !value.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit())
    {
        return Err("Cannot generate a command for a malformed UUID");
    }
    Ok(assigned::short(value).unwrap_or(value))
}

/// Render only. The caller supplies the session's fixture identity in test builds.
pub(crate) fn generate(
    line: &str,
    id: &str,
    rows: &[(&Service, &Characteristic)],
    fixture: Option<&str>,
) -> Result<String, &'static str> {
    let command = match line.strip_prefix("notify ") {
        Some(row) => parse(&format!("listen {row}"))?,
        None => parse(line)?,
    };
    let (verb, row) = match command {
        Command::Read { row, .. } => ("read", row),
        Command::Listen { row, .. } => ("notify", row),
        Command::Write { row, .. } => ("write", row),
        _ => return Err("Use copy with read, notify or write"),
    };
    let &(service, c) = rows
        .get(row - 1)
        .ok_or("Unknown characteristic row. Type list to see available rows.")?;
    let mut output = match fixture {
        None => format!("blectl {verb}"),
        #[cfg(any(test, feature = "test-backend"))]
        Some("bench") => format!("./examples/bench {verb}"),
        #[cfg(any(test, feature = "test-backend"))]
        Some(name)
            if name.starts_with(|c: char| c.is_ascii_alphanumeric())
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') =>
        {
            format!("./target/test-backend/debug/blectl {verb} --test-scenario {name}")
        }
        Some(_) => return Err("Invalid command source"),
    };
    let id = id_argument(id)?;
    let service = uuid(&service.uuid)?;
    let characteristic = uuid(&c.uuid)?;
    write!(
        output,
        " {id} --service {service} --characteristic {characteristic}"
    )
    .unwrap();
    match command {
        Command::Read { .. } if !c.read => return Err("Row does not support read"),
        Command::Listen { .. } if !c.notify && !c.indicate => {
            return Err("Row does not support notify or indicate");
        }
        Command::Write { mode, value, .. } => {
            if !mode.supported(c) {
                return Err("Row does not support the requested write mode");
            }
            let hex = gatt::format_value(&value);
            write!(output, " --mode {mode} --value {}", hex.trim_end()).unwrap();
        }
        _ => {}
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_opaque_ids_and_rejects_terminal_controls() {
        assert_eq!(id_argument("a-b:01").unwrap(), "--id a-b:01");
        assert_eq!(id_argument("--help").unwrap(), "--id=--help");
        assert_eq!(
            id_argument("-x'y $(echo 1);*").unwrap(),
            r"--id='-x'\''y $(echo 1);*'"
        );
        let invalid = [
            "",
            "a\nb",
            "c\t",
            "\x1b[31m",
            "a\u{202e}b",
            "\u{2066}",
            "\u{2028}",
        ];
        for id in invalid {
            assert!(id_argument(id).is_err());
        }
    }

    #[test]
    fn copy_qualifies_rows_and_uses_only_validated_commands() {
        let service = Service {
            uuid: "0000180f-0000-1000-8000-00805f9b34fb".into(),
            characteristics: vec![],
        };
        let mut c = Characteristic {
            uuid: "00002a19-0000-1000-8000-00805f9b34fb".into(),
            read: true,
            indicate: true,
            ..Default::default()
        };
        let rows = [(&service, &c)];
        for line in ["read 1", "read-text 1", "read-hex 1"] {
            assert_eq!(
                generate(line, "lamp-a", &rows, None).unwrap(),
                "blectl read --id lamp-a --service 180f --characteristic 2a19"
            );
        }
        for line in ["notify 1", "listen 1", "listen-hex 1"] {
            assert_eq!(
                generate(line, "lamp-a", &rows, Some("bench")).unwrap(),
                "./examples/bench notify --id lamp-a --service 180f --characteristic 2a19"
            );
        }
        for line in [
            "read 0",
            "notify 2",
            "list",
            "quit",
            "copy read 1",
            "write 1 with-response 01",
        ] {
            assert!(generate(line, "d", &rows, None).is_err());
        }
        assert!(generate("read 1", "d", &rows, Some("x;echo")).is_err());
        c.uuid = "00002a19-0000-1000-8000-00805f9b34fa".into();
        c.write_without_response = true;
        let output = generate(
            "write-text 1 without-response  é ",
            "d",
            &[(&service, &c)],
            Some("session-live"),
        )
        .unwrap();
        assert_eq!(
            output,
            "./target/test-backend/debug/blectl write --test-scenario session-live --id d --service 180f --characteristic 00002a19-0000-1000-8000-00805f9b34fa --mode without-response --value 20c3a920"
        );
        c.uuid = "bad; echo x".into();
        assert!(generate("read 1", "d", &[(&service, &c)], None).is_err());
    }
}

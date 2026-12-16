use crate::assigned;
use std::fmt::Write;

/// Keep every discovered instance, even when two UUIDs are identical.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub uuid: String,
    pub characteristics: Vec<Characteristic>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Characteristic {
    pub uuid: String,
    pub read: bool,
    pub write: bool,
    pub write_without_response: bool,
    pub notify: bool,
    pub indicate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteMode {
    WithResponse,
    WithoutResponse,
}

impl WriteMode {
    pub fn parse(value: &str) -> Result<Self, &'static str> {
        match value {
            "with-response" => Ok(Self::WithResponse),
            "without-response" => Ok(Self::WithoutResponse),
            _ => Err("expected with-response or without-response"),
        }
    }

    pub fn supported(self, c: &Characteristic) -> bool {
        match self {
            Self::WithResponse => c.write,
            Self::WithoutResponse => c.write_without_response,
        }
    }

    pub fn status(self) -> &'static str {
        match self {
            Self::WithResponse => "completed",
            Self::WithoutResponse => "dispatched",
        }
    }
}

impl std::fmt::Display for WriteMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::WithResponse => "with-response",
            Self::WithoutResponse => "without-response",
        })
    }
}

impl Characteristic {
    pub(crate) fn capabilities(&self) -> String {
        [
            (self.read, "read"),
            (self.write, "write-with-response"),
            (self.write_without_response, "write-without-response"),
            (self.notify, "notify"),
            (self.indicate, "indicate"),
        ]
        .into_iter()
        .filter_map(|(enabled, label)| enabled.then_some(label))
        .collect::<Vec<_>>()
        .join(", ")
    }
}

pub fn hex(value: &str) -> Result<Vec<u8>, &'static str> {
    if value.is_empty()
        || !value.len().is_multiple_of(2)
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("expected nonempty even-length hex; no spaces, separators or 0x prefix");
    }
    Ok((0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).expect("validated ASCII hex"))
        .collect())
}

pub fn format_value(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2 + 1);
    for byte in bytes {
        write!(output, "{byte:02x}").unwrap();
    }
    output.push('\n');
    output
}

pub fn format_inspect(id: &str, services: &[Service]) -> String {
    let mut output = format!("Device {id:?}\n");
    for service in services {
        write!(output, "  Service {}", service.uuid).unwrap();
        if let Some(name) = assigned::service_name(&service.uuid) {
            write!(output, "  {name}").unwrap();
        }
        output.push('\n');
        for c in &service.characteristics {
            write!(
                output,
                "    Characteristic {} [{}]",
                c.uuid,
                c.capabilities()
            )
            .unwrap();
            if let Some(name) = assigned::characteristic_name(&c.uuid) {
                write!(output, "  {name}").unwrap();
            }
            output.push('\n');
        }
    }
    output
}

/// Both the inventory and selectors use canonical lowercase UUIDs.
pub fn select<'a>(
    services: &'a [Service],
    service: Option<&str>,
    characteristic: &str,
) -> Result<(&'a Service, &'a Characteristic), String> {
    let mut candidates = services.iter().filter(|s| match service {
        Some(uuid) => s.uuid == uuid,
        None => s.characteristics.iter().any(|c| c.uuid == characteristic),
    });
    let Some(selected) = candidates.next() else {
        return Err(match service {
            Some(uuid) => format!("service {uuid} not found"),
            None => format!("characteristic {characteristic} not found"),
        });
    };
    if service.is_none() {
        let mut ids = vec![selected.uuid.as_str()];
        ids.extend(candidates.map(|s| s.uuid.as_str()));
        ids.sort_unstable();
        ids.dedup();
        if ids.len() > 1 {
            return Err(format!(
                "characteristic {characteristic} is ambiguous, use --service with one of {}",
                ids.join(", ")
            ));
        }
    }
    // Even an unqualified match must identify its parent service uniquely.
    if services.iter().filter(|s| s.uuid == selected.uuid).count() > 1 {
        return Err(format!(
            "service {} is ambiguous (multiple instances)",
            selected.uuid
        ));
    }
    let mut matches = selected
        .characteristics
        .iter()
        .filter(|c| c.uuid == characteristic);
    let Some(found) = matches.next() else {
        return Err(format!(
            "characteristic {characteristic} not found in service {}",
            selected.uuid
        ));
    };
    if matches.next().is_some() {
        return Err(format!(
            "characteristic {characteristic} is ambiguous (multiple instances in service {})",
            selected.uuid
        ));
    }
    Ok((selected, found))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "0000180f-0000-1000-8000-00805f9b34fb";
    const B: &str = "00001810-0000-1000-8000-00805f9b34fb";
    const LEVEL: &str = "00002a19-0000-1000-8000-00805f9b34fb";
    const OTHER: &str = "00002a20-0000-1000-8000-00805f9b34fb";

    fn service(uuid: &str, chars: &[&str]) -> Service {
        Service {
            uuid: uuid.into(),
            characteristics: chars
                .iter()
                .map(|uuid| Characteristic {
                    uuid: (*uuid).into(),
                    read: true,
                    ..Default::default()
                })
                .collect(),
        }
    }

    #[test]
    fn values_are_one_lowercase_hex_line_including_empty_values() {
        assert_eq!(format_value(&[]), "\n");
        assert_eq!(format_value(&[0, 1, 10, 0xa0, 0xff]), "00010aa0ff\n");
    }

    #[test]
    fn inspection_keeps_empty_groups_and_escapes_the_device_id() {
        let id = "id\n\t\u{1b}\\";
        let empty = format_inspect(id, &[]);
        assert_eq!(empty.lines().count(), 1);
        assert!(empty.contains(r"id\n\t\u{1b}\\"));
        assert!(!empty.contains(['\t', '\u{1b}']));
        let output = format_inspect(id, &[service(A, &[]), service(B, &[LEVEL])]);
        let lines: Vec<_> = output.lines().collect();
        assert!(lines[1].contains(A));
        assert!(lines[2].contains(B));
        assert!(lines[3].contains(LEVEL) && lines[3].contains("[read]"));
    }

    #[test]
    fn inspection_distinguishes_write_modes_and_notification_capabilities() {
        let mut s = service(A, &[LEVEL, OTHER]);
        s.characteristics[0].write = true;
        s.characteristics[0].indicate = true;
        s.characteristics[1].write_without_response = true;
        s.characteristics[1].notify = true;
        let output = format_inspect("device", &[s]);
        assert!(output.contains(&format!("{LEVEL} [read, write-with-response, indicate]")));
        assert!(output.contains(&format!("{OTHER} [read, write-without-response, notify]")));
    }

    #[test]
    fn missing_and_unique_matches_use_the_requested_scope() {
        let services = [service(A, &[]), service(B, &[LEVEL])];
        let (parent, selected) = select(&services, None, LEVEL).unwrap();
        assert_eq!((parent.uuid.as_str(), selected.uuid.as_str()), (B, LEVEL));
        assert!(select(&[], Some(A), LEVEL).unwrap_err().contains(A));
        assert!(select(&services, None, OTHER).unwrap_err().contains(OTHER));
        let error = select(&services, Some(A), LEVEL).unwrap_err();
        assert!(error.contains(A) && error.contains(LEVEL));
    }

    #[test]
    fn cross_service_duplicates_require_qualification() {
        let services = [service(B, &[LEVEL]), service(A, &[LEVEL])];
        let error = select(&services, None, LEVEL).unwrap_err();
        assert!(error.contains("--service") && error.contains(A) && error.contains(B));
        for s in &services {
            let (parent, selected) = select(&services, Some(&s.uuid), LEVEL).unwrap();
            assert_eq!(parent, s);
            assert_eq!(selected, &s.characteristics[0]);
        }
    }

    #[test]
    fn repeated_instances_stay_ambiguous_with_or_without_qualification() {
        let repeated_service = [service(A, &[LEVEL]), service(A, &[])];
        let repeated_char = [service(A, &[LEVEL, LEVEL])];
        for filter in [None, Some(A)] {
            let error = select(&repeated_service, filter, LEVEL).unwrap_err();
            assert!(error.contains(A) && error.contains("multiple instances"));
            let error = select(&repeated_char, filter, LEVEL).unwrap_err();
            assert!(error.contains(A) && error.contains(LEVEL) && !error.contains("--service"));
        }
    }
}

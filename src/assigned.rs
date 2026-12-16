//! Local subset of Bluetooth SIG Assigned Numbers and the GATT Specification
//! Supplement. A recognized name alone does not imply a supported encoding.

/// Only shorten canonical UUIDs that expand back to the exact same UUID.
pub(crate) fn short(uuid: &str) -> Option<&str> {
    let id = uuid
        .strip_prefix("0000")?
        .strip_suffix("-0000-1000-8000-00805f9b34fb")?;
    (id.len() == 4 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then_some(id)
}

pub(crate) fn service_name(uuid: &str) -> Option<&'static str> {
    Some(match short(uuid)? {
        "1800" => "Generic Access",
        "1801" => "Generic Attribute",
        "1802" => "Immediate Alert",
        "1803" => "Link Loss",
        "1804" => "Tx Power",
        "1805" => "Current Time Service",
        "1808" => "Glucose",
        "1809" => "Health Thermometer",
        "180a" => "Device Information",
        "180d" => "Heart Rate",
        "180f" => "Battery Service",
        "1810" => "Blood Pressure",
        "1811" => "Alert Notification Service",
        "1812" => "Human Interface Device",
        "1814" => "Running Speed and Cadence",
        "1816" => "Cycling Speed and Cadence",
        "1818" => "Cycling Power",
        "181a" => "Environmental Sensing",
        "181d" => "Weight Scale",
        "1826" => "Fitness Machine",
        _ => return None,
    })
}

pub(crate) fn characteristic_name(uuid: &str) -> Option<&'static str> {
    Some(match short(uuid)? {
        "2a00" => "Device Name",
        "2a01" => "Appearance",
        "2a04" => "Peripheral Preferred Connection Parameters",
        "2a05" => "Service Changed",
        "2a06" => "Alert Level",
        "2a07" => "Tx Power Level",
        "2a19" => "Battery Level",
        "2a1c" => "Temperature Measurement",
        "2a1d" => "Temperature Type",
        "2a1e" => "Intermediate Temperature",
        "2a21" => "Measurement Interval",
        "2a23" => "System ID",
        "2a24" => "Model Number String",
        "2a25" => "Serial Number String",
        "2a26" => "Firmware Revision String",
        "2a27" => "Hardware Revision String",
        "2a28" => "Software Revision String",
        "2a29" => "Manufacturer Name String",
        "2a35" => "Blood Pressure Measurement",
        "2a37" => "Heart Rate Measurement",
        "2a38" => "Body Sensor Location",
        "2a39" => "Heart Rate Control Point",
        "2a4a" => "HID Information",
        "2a4b" => "Report Map",
        "2a4d" => "Report",
        "2a50" => "PnP ID",
        "2a5b" => "CSC Measurement",
        "2a63" => "Cycling Power Measurement",
        "2a6d" => "Pressure",
        "2a6e" => "Temperature",
        "2a6f" => "Humidity",
        _ => return None,
    })
}

/// Return None for reserved values and unsupported formats so callers can
/// present the original bytes. Validate the service as well as the field.
pub(crate) fn decode(service: &str, characteristic: &str, bytes: &[u8]) -> Option<String> {
    let pair = (short(service)?, short(characteristic)?);
    match (pair, bytes) {
        (("180f", "2a19"), [level @ 0..=100]) => Some(format!("{level}%")),
        (("181a", "2a6e"), [lo, hi]) => {
            let raw = i16::from_le_bytes([*lo, *hi]);
            (raw >= -27315).then(|| format!("{} °C", f64::from(raw) / 100.0))
        }
        (("181a", "2a6f"), [lo, hi]) => {
            let raw = u16::from_le_bytes([*lo, *hi]);
            (raw <= 10000).then(|| format!("{}%", f64::from(raw) / 100.0))
        }
        (("181a", "2a6d"), [a, b, c, d]) => {
            let raw = u32::from_le_bytes([*a, *b, *c, *d]);
            Some(format!("{} Pa", f64::from(raw) / 10.0))
        }
        (
            ("1800", "2a00") | ("180a", "2a24" | "2a25" | "2a26" | "2a27" | "2a28" | "2a29"),
            [_, ..],
        ) => std::str::from_utf8(bytes)
            .ok()
            .map(|text| format!("{text:?}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uuid(id: &str) -> String {
        format!("0000{id}-0000-1000-8000-00805f9b34fb")
    }

    #[test]
    fn recognizes_only_complete_assigned_uuids() {
        assert_eq!(service_name(&uuid("180f")), Some("Battery Service"));
        assert_eq!(characteristic_name(&uuid("2a19")), Some("Battery Level"));
        assert_eq!(
            characteristic_name(&uuid("2a29")),
            Some("Manufacturer Name String")
        );
        assert_eq!(characteristic_name(&uuid("fff1")), None);
        for lookalike in [
            "2a19",
            &uuid("2ag9"),
            &uuid("12a19"),
            "00002a19-0000-1000-8000-00805f9b34fa",
        ] {
            assert_eq!(short(lookalike), None);
            assert_eq!(decode(&uuid("180f"), lookalike, &[87]), None);
        }
        assert_eq!(decode(&uuid("1810"), &uuid("2a19"), &[87]), None);
        assert_eq!(
            decode(&uuid("180f"), &uuid("2a19"), &[87]).as_deref(),
            Some("87%")
        );
        for bytes in [&[][..], &[101], &[255], &[1, 2]] {
            assert_eq!(decode(&uuid("180f"), &uuid("2a19"), bytes), None);
        }
    }

    #[test]
    fn environmental_values_respect_units_width_and_limits() {
        let value = |id, bytes: &[u8]| decode(&uuid("181a"), &uuid(id), bytes);
        assert_eq!(value("2a6e", &[0x24, 9]).as_deref(), Some("23.4 °C"));
        assert_eq!(
            value("2a6e", &(-27315_i16).to_le_bytes()).as_deref(),
            Some("-273.15 °C")
        );
        assert_eq!(value("2a6e", &(-27316_i16).to_le_bytes()), None);
        assert_eq!(value("2a6e", &[0, 128]), None);
        assert_eq!(value("2a6f", &[16, 39]).as_deref(), Some("100%"));
        assert_eq!(value("2a6f", &[17, 39]), None);
        assert_eq!(value("2a6f", &[255, 255]), None);
        assert_eq!(
            value("2a6d", &[0x0a, 0x76, 0x0f, 0]).as_deref(),
            Some("101325.8 Pa")
        );
        for id in ["2a6d", "2a6e", "2a6f"] {
            assert_eq!(value(id, &[1]), None);
            assert_eq!(value(id, &[0; 5]), None);
        }
    }

    #[test]
    fn utf8_text_is_escaped_and_restricted_to_known_fields() {
        let info = uuid("180a");
        let manufacturer = uuid("2a29");
        assert_eq!(
            decode(&info, &manufacturer, "Café\n\x1b".as_bytes()).as_deref(),
            Some("\"Café\\n\\u{1b}\"")
        );
        for bytes in [&[][..], &[0xff]] {
            assert_eq!(decode(&info, &manufacturer, bytes), None);
        }
        assert_eq!(decode(&info, &uuid("2a23"), b"ok"), None);
        assert_eq!(
            decode(&uuid("1800"), &uuid("2a00"), b"ok").as_deref(),
            Some("\"ok\"")
        );
    }
}

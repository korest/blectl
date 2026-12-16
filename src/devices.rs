use crate::backend::Advertisement;
use comfy_table::{
    CellAlignment, ColumnConstraint, ContentArrangement, Row, Table, presets::UTF8_FULL_CONDENSED,
};
use std::{collections::BTreeMap, fmt};

#[derive(Clone, Copy)]
pub enum Selector<'a> {
    Id(&'a str),
    Name(&'a str),
}

#[derive(Debug, PartialEq, Eq)]
pub enum SelectionError {
    Missing { kind: &'static str, value: String },
    Ambiguous { name: String, ids: Vec<String> },
}

impl fmt::Display for SelectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { kind, value } => write!(f, "no device matched {kind} {value:?}"),
            Self::Ambiguous { name, ids } => write!(
                f,
                "device name {name:?} is ambiguous; use --id with one of: {}",
                ids.iter()
                    .map(|id| format!("{id:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

impl std::error::Error for SelectionError {}

pub fn select(
    observations: &[Advertisement],
    selector: Selector<'_>,
) -> Result<Advertisement, SelectionError> {
    let (kind, value) = match selector {
        Selector::Id(value) => ("ID", value),
        Selector::Name(value) => ("name", value),
    };
    let mut matches: Vec<_> = aggregate(observations)
        .into_iter()
        .filter(|device| match selector {
            Selector::Id(id) => device.id == id,
            Selector::Name(name) => device.name.as_deref() == Some(name),
        })
        .collect();
    match matches.len() {
        0 => Err(SelectionError::Missing {
            kind,
            value: value.into(),
        }),
        1 => Ok(matches.remove(0)),
        _ => Err(SelectionError::Ambiguous {
            name: value.into(),
            ids: matches.into_iter().map(|device| device.id).collect(),
        }),
    }
}

/// Merge present metadata by the original opaque ID, retaining distinct devices.
pub fn aggregate(observations: &[Advertisement]) -> Vec<Advertisement> {
    let mut devices: BTreeMap<String, Advertisement> = BTreeMap::new();
    for observation in observations {
        let device = devices
            .entry(observation.id.clone())
            .and_modify(|device| {
                if observation.name.is_some() {
                    device.name.clone_from(&observation.name);
                }
                if observation.rssi.is_some() {
                    device.rssi = observation.rssi;
                }
                device
                    .manufacturer_ids
                    .extend_from_slice(&observation.manufacturer_ids);
            })
            .or_insert_with(|| observation.clone());
        device.manufacturer_ids.sort_unstable();
        device.manufacturer_ids.dedup();
    }
    devices.into_values().collect()
}

/// Escape only for display; identifiers and names remain unchanged in the data.
pub fn format_scan(observations: &[Advertisement]) -> String {
    device_table(&aggregate(observations), false, None)
}

/// Number the exact snapshot used for selection, without reordering it.
pub fn format_picker(devices: &[Advertisement]) -> String {
    device_table(devices, true, None)
}

/// Keep each interactive row on one terminal line so cursor movements match
/// device indices. The top border consists entirely of single-cell characters.
pub(crate) fn live_picker(devices: &[Advertisement], columns: usize) -> String {
    let full = format_picker(devices);
    if devices.is_empty()
        || full
            .lines()
            .next()
            .is_none_or(|top| top.chars().count() <= columns)
    {
        return full;
    }
    device_table(devices, true, Some(columns))
}

fn device_table(devices: &[Advertisement], numbered: bool, columns: Option<usize>) -> String {
    if devices.is_empty() {
        return if numbered {
            "No devices found.\n".into()
        } else {
            String::new()
        };
    }
    let compact = columns.is_some();
    let missing = if compact { "—" } else { "<unavailable>" };
    let signal = if compact { "RSSI" } else { "RSSI (dBm)" };
    let mut header = vec!["ID", "NAME", signal, "COMPANY"];
    if numbered {
        header.insert(0, "#");
    }
    let mut header = Row::from(header);
    header.max_height(1);
    let mut table = Table::new();
    table
        .load_style(UTF8_FULL_CONDENSED.with_rounded_corners())
        .set_content_arrangement(ContentArrangement::Disabled)
        .set_header(header);
    for (index, device) in devices.iter().enumerate() {
        let name = device
            .name
            .as_deref()
            .map(|name| format!("{name:?}"))
            .unwrap_or_else(|| "<unnamed>".into());
        let rssi = device
            .rssi
            .map(|rssi| rssi.to_string())
            .unwrap_or_else(|| missing.into());
        let company = if device.manufacturer_ids.is_empty() {
            missing.into()
        } else {
            format_companies(&device.manufacturer_ids)
        };
        let mut row = vec![device.id.escape_debug().to_string(), name, rssi, company];
        if numbered {
            row.insert(0, (index + 1).to_string());
        }
        table.add_row(row);
    }
    if let Some(width) = columns {
        table
            .set_width(width.try_into().unwrap_or(u16::MAX))
            .set_content_arrangement(ContentArrangement::Dynamic);
        for row in table.row_iter_mut() {
            row.max_height(1);
        }
        // Budget for extra digits in the row number before dropping less
        // important columns from the right (company, RSSI, name, then ID).
        let visible = match width.saturating_sub(devices.len().ilog10() as usize) {
            ..=9 => 1,
            10..=17 => 2,
            18..=28 => 3,
            29..=43 => 4,
            _ => 5,
        };
        for column in table.column_iter_mut() {
            if column.index >= visible {
                column.set_constraint(ColumnConstraint::Hidden);
            } else if column.index == 0 {
                column.set_constraint(ColumnConstraint::ContentWidth);
            }
        }
    }
    table
        .column_mut(if numbered { 3 } else { 2 })
        .expect("RSSI column")
        .set_cell_alignment(CellAlignment::Right);
    format!("{table}\n")
}

fn format_companies(ids: &[u16]) -> String {
    ids.iter()
        .map(|id| {
            // Bluetooth SIG Assigned Numbers, 2026-12-02, section 7.1; partial lookup.
            let name = match id {
                0x0002 => Some("Intel Corp."),
                0x0006 => Some("Microsoft"),
                0x000d => Some("Texas Instruments Inc."),
                0x004c => Some("Apple, Inc."),
                0x0059 => Some("Nordic Semiconductor ASA"),
                0x0075 => Some("Samsung Electronics Co. Ltd."),
                0x0087 => Some("Garmin International, Inc."),
                0x009e => Some("Bose Corporation"),
                0x00e0 => Some("Google"),
                0x018e => Some("Google LLC"),
                _ => None,
            };
            match name {
                Some(name) => format!("{name} (0x{id:04x})"),
                None => format!("0x{id:04x}"),
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table_rows(output: &str) -> Vec<Vec<&str>> {
        output
            .lines()
            .filter_map(|line| {
                line.strip_prefix('│')
                    .and_then(|line| line.strip_suffix('│'))
                    .map(|line| line.split('┆').map(str::trim).collect())
            })
            .collect()
    }

    fn observation(id: &str, name: Option<&str>, rssi: Option<i16>) -> Advertisement {
        Advertisement {
            id: id.into(),
            name: name.map(str::to_owned),
            rssi,
            manufacturer_ids: Vec::new(),
        }
    }

    #[test]
    fn selection_uses_exact_raw_identity_and_latest_unique_name() {
        let observations = [
            observation("id\n", Some("Old"), None),
            observation("id\\n", None, None),
            observation("id\n", Some("New"), None),
            observation("id\n", None, Some(-20)),
        ];
        for (selector, id) in [
            (Selector::Id("id\n"), "id\n"),
            (Selector::Id("id\\n"), "id\\n"),
            (Selector::Name("New"), "id\n"),
        ] {
            assert_eq!(select(&observations, selector).unwrap().id, id);
        }
        for selector in [
            Selector::Id("ID\n"),
            Selector::Name("new"),
            Selector::Name("Old"),
            Selector::Name("<unnamed>"),
        ] {
            assert!(matches!(
                select(&observations, selector),
                Err(SelectionError::Missing { .. })
            ));
        }
        let duplicated = [
            observation("z\n", Some("Twin"), None),
            observation("a\\n", Some("Twin"), None),
        ];
        let error = select(&duplicated, Selector::Name("Twin")).unwrap_err();
        assert_eq!(
            error,
            SelectionError::Ambiguous {
                name: "Twin".into(),
                ids: vec!["a\\n".into(), "z\n".into()]
            }
        );
        assert_eq!(
            error.to_string(),
            r#"device name "Twin" is ambiguous; use --id with one of: "a\\n", "z\n""#
        );
    }

    #[test]
    fn aggregation_preserves_ids_and_latest_present_metadata() {
        let observations = [
            observation("z", Some("Old"), Some(-70)),
            observation("a", Some("Shared"), None),
            observation("z", Some("Shared"), None),
            observation("a", None, Some(-60)),
            observation("z", None, Some(-40)),
            observation("A", None, None),
        ];
        assert_eq!(
            aggregate(&observations),
            [
                observation("A", None, None),
                observation("a", Some("Shared"), Some(-60)),
                observation("z", Some("Shared"), Some(-40)),
            ]
        );
    }

    #[test]
    fn company_ids_form_a_sorted_union_without_becoming_a_name() {
        let observations = [
            Advertisement {
                manufacturer_ids: vec![0x004c, 0x0006, 0x004c],
                ..observation("device", None, None)
            },
            Advertisement {
                manufacturer_ids: vec![0xabcd, 0x018e],
                ..observation("device", None, None)
            },
            observation("device", None, None),
        ];
        let device = select(&observations, Selector::Id("device")).unwrap();
        assert_eq!(device.manufacturer_ids, [0x0006, 0x004c, 0x018e, 0xabcd]);
        assert_eq!(device.name, None);
        assert_eq!(
            format_companies(&device.manufacturer_ids),
            "Microsoft (0x0006); Apple, Inc. (0x004c); Google LLC (0x018e); 0xabcd"
        );
        assert_eq!(
            format_companies(&[0x00e0, 0x018e]),
            "Google (0x00e0); Google LLC (0x018e)"
        );
        for hint in ["Apple, Inc.", "Apple, Inc. (0x004c)", "0xabcd"] {
            assert!(matches!(
                select(&observations, Selector::Name(hint)),
                Err(SelectionError::Missing { .. })
            ));
        }
    }

    #[test]
    fn empty_scans_are_silent_and_missing_values_have_distinct_markers() {
        assert_eq!(format_scan(&[]), "");
        let output = format_scan(&[
            observation("missing", None, None),
            observation("named", Some("<unnamed>"), Some(-12)),
        ]);
        let table = table_rows(&output);
        let rows = &table[1..];
        assert_eq!(
            rows[0],
            ["missing", "<unnamed>", "<unavailable>", "<unavailable>"]
        );
        assert_eq!(rows[1], ["named", "\"<unnamed>\"", "-12", "<unavailable>"]);
    }

    #[test]
    fn picker_rows_match_snapshot_indices_and_keep_scan_metadata() {
        assert!(format_picker(&[]).contains("No devices"));
        let observations = [
            observation("z", Some("Twin"), Some(-75)),
            observation("a\n", Some("Twin"), None),
            Advertisement {
                manufacturer_ids: vec![0xabcd],
                ..observation("b", None, Some(-5))
            },
            observation("z", None, Some(-60)),
        ];
        let devices = aggregate(&observations);
        let output = format_picker(&devices);
        let rows = table_rows(&output);
        let scan = format_scan(&observations);
        assert_eq!(rows.len(), devices.len() + 1);
        for (index, row) in table_rows(&scan).iter().enumerate() {
            assert_eq!(&rows[index][1..], row);
            if index > 0 {
                assert_eq!(rows[index][0], index.to_string());
            }
        }
        assert_eq!(rows[1][1], r"a\n");
        assert_eq!(rows[2][2], "<unnamed>");
        assert_eq!(rows[3][3], "-60");
    }

    #[test]
    fn live_picker_keeps_device_indices_and_fits_narrow_screens() {
        let devices = [
            observation("a-device", Some("Twin"), Some(-55)),
            observation("b-device", Some("Twin"), None),
            observation("id\x1b[31m", Some(&"温度計".repeat(25)), Some(-100)),
        ];
        let plain = format_picker(&devices);
        assert_eq!(live_picker(&devices, 220), plain);
        assert!(plain.contains(&"温度計".repeat(25)));
        let compact = live_picker(&devices, 39);
        assert!(
            compact.contains("a-device") && compact.contains("b-device"),
            "{compact}"
        );
        assert_eq!(compact.matches("Twin").count(), 2, "{compact}");
        assert!(compact.contains('…'));
        for columns in 8..=120 {
            let output = live_picker(&devices, columns);
            assert!(!output.contains(['\x1b', '\r', '\t']));
            assert_eq!(output.lines().count(), devices.len() + 4, "{output}");
            for line in output.lines() {
                let width: usize = line
                    .chars()
                    .map(|c| if "温度計".contains(c) { 2 } else { 1 })
                    .sum();
                assert!(width <= columns, "{columns} {width} {output}");
            }
            for (i, row) in table_rows(&output).iter().skip(1).enumerate() {
                assert_eq!(row[0], (i + 1).to_string());
            }
        }
        let many = vec![observation("abc", Some("感知器"), Some(-51)); 100];
        for columns in [8, 10, 11, 17, 18, 19, 28, 29, 39, 79] {
            let output = live_picker(&many, columns);
            assert_eq!(output.lines().count(), many.len() + 4, "{columns}");
            assert_eq!(table_rows(&output).last().unwrap()[0], "100");
            assert!(
                output.lines().next().unwrap().chars().count() <= columns,
                "{columns}"
            );
        }
    }

    #[test]
    fn output_escapes_controls_and_backslashes_without_changing_raw_values() {
        let original = observation(
            "id\\raw\n\t\r\u{1b}",
            Some("Café \"x\"\\\n\t\r\u{1b}"),
            None,
        );
        let output = format_scan(std::slice::from_ref(&original));
        assert_eq!(output.lines().count(), 5);
        let rows = table_rows(&output);
        assert_eq!(rows.len(), 2);
        let fields = &rows[1];
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], r"id\\raw\n\t\r\u{1b}");
        assert_eq!(fields[1], r#""Café \"x\"\\\n\t\r\u{1b}""#);
        assert!(!output.contains(['\r', '\u{1b}']));
        assert_eq!(aggregate(std::slice::from_ref(&original)), [original]);
    }

    #[test]
    fn tables_preserve_long_values_and_align_numeric_rssi_without_wrapping() {
        let id = "12345678-90ab-cdef-0123-456789abcdef";
        let name = "Café sensor with a descriptive name that must remain completely visible";
        let output = format_scan(&[
            Advertisement {
                manufacturer_ids: vec![0x0006, 0x004c],
                ..observation(id, Some(name), Some(-7))
            },
            observation("short", Some("Sensor"), Some(-100)),
            observation("unknown", None, None),
        ]);
        let rows = table_rows(&output);
        assert_eq!(rows[0], ["ID", "NAME", "RSSI (dBm)", "COMPANY"]);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[1][0], id);
        assert_eq!(rows[1][1], format!("{name:?}"));
        assert_eq!(rows[1][3], "Microsoft (0x0006); Apple, Inc. (0x004c)");
        assert_eq!(output.lines().count(), 7);
        let widths: Vec<_> = output.lines().map(|line| line.chars().count()).collect();
        assert!(widths.windows(2).all(|pair| pair[0] == pair[1]));
        let rssi_ends: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with('│'))
            .skip(1)
            .map(|line| line.split('┆').nth(2).unwrap().trim_end().len())
            .collect();
        assert!(rssi_ends.windows(2).all(|pair| pair[0] == pair[1]));
        assert!(!output.contains(['\t', '\r', '\u{1b}']));
    }
}

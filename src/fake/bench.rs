//! Two lamps with a standard battery service and a fictional control service.
use super::{Advertisement, Characteristic, Service, VecDeque};
use crate::gatt::WriteMode;

const LAMPS: [(&str, i16, u8); 2] = [("lamp-a", -65, 87), ("lamp-b", -48, 42)];
const BATTERY: &str = "0000180f-0000-1000-8000-00805f9b34fb";
const LEVEL: &str = "00002a19-0000-1000-8000-00805f9b34fb";
const CONTROL: &str = "1e040000-5ec9-43db-90ae-42d72bf9df73";
const STATE: &str = "1e040001-5ec9-43db-90ae-42d72bf9df73";
const COMMAND: &str = "1e040002-5ec9-43db-90ae-42d72bf9df73";

pub(super) fn observations() -> VecDeque<Advertisement> {
    LAMPS
        .map(|(id, rssi, _)| Advertisement {
            id: id.into(),
            name: Some("Desk Lamp".into()),
            rssi: Some(rssi),
            manufacturer_ids: vec![],
        })
        .into()
}

pub(super) fn services() -> Vec<Service> {
    let readable = |uuid: &str| Characteristic {
        uuid: uuid.into(),
        read: true,
        notify: true,
        ..Default::default()
    };
    vec![
        Service {
            uuid: BATTERY.into(),
            characteristics: vec![readable(LEVEL)],
        },
        Service {
            uuid: CONTROL.into(),
            characteristics: vec![
                readable(STATE),
                Characteristic {
                    uuid: COMMAND.into(),
                    write: true,
                    ..Default::default()
                },
            ],
        },
    ]
}

pub(super) fn is_state(service: &str, characteristic: &str) -> bool {
    (service, characteristic) == (CONTROL, STATE)
}

pub(super) struct Lamp {
    battery: u8,
    state: &'static [u8],
}

impl Lamp {
    pub(super) fn connect(id: &str) -> Result<Self, String> {
        let (_, _, battery) = LAMPS
            .into_iter()
            .find(|(key, _, _)| *key == id)
            .ok_or("Unknown lamp")?;
        Ok(Self {
            battery,
            state: b"off",
        })
    }

    pub(super) fn read(&self, service: &str, characteristic: &str) -> Result<Vec<u8>, String> {
        match (service, characteristic) {
            (BATTERY, LEVEL) => Ok(vec![self.battery]),
            (CONTROL, STATE) => Ok(self.state.to_vec()),
            _ => Err("Unknown lamp read target".into()),
        }
    }

    pub(super) fn samples(
        &mut self,
        service: &str,
        characteristic: &str,
    ) -> Result<Vec<u8>, String> {
        match (service, characteristic) {
            (BATTERY, LEVEL) => {
                let now = self.battery;
                self.battery = now.saturating_sub(2);
                Ok(vec![now, now.saturating_sub(1), self.battery])
            }
            (CONTROL, STATE) => Ok(vec![]),
            _ => Err("Unknown lamp subscription".into()),
        }
    }

    pub(super) fn write(
        &mut self,
        service: &str,
        characteristic: &str,
        mode: WriteMode,
        value: &[u8],
    ) -> Result<bool, String> {
        if (service, characteristic, mode) != (CONTROL, COMMAND, WriteMode::WithResponse) {
            return Err("Expected a lamp command with response".into());
        }
        let previous = self.state;
        self.state = match value {
            b"on" => b"on",
            b"off" => b"off",
            _ => return Err("Lamp command must be on (6f6e) or off (6f6666)".into()),
        };
        Ok(previous != self.state)
    }
}

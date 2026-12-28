//! Sony DualSense / DualSense Edge / DualShock 4, over USB or Bluetooth.
//!
//! Battery comes from the controller's regular input report, which it streams constantly;
//! we only read, never write to the controller. Byte offsets (including the report id):
//!
//! | Controller | Connection | Report id | Status byte |
//! |---|---|---|---|
//! | DualSense  | USB       | 0x01 (64 bytes) | 53 |
//! | DualSense  | Bluetooth | 0x31 (78 bytes) | 54 |
//! | DualShock 4| USB       | 0x01 (64 bytes) | 30 |
//! | DualShock 4| Bluetooth | 0x11 (78 bytes) | 32 |
//!
//! Over Bluetooth, controllers only send the full reports once a game or Steam has enabled
//! them; until then the battery isn't available and the controller isn't shown. Those basic
//! reports are also id 0x01, and Windows pads every report with zeros to the collection's
//! longest one, so their length doesn't give them away: only the connection does.

use crate::device::{Kind, Observation, State};
use crate::diag;
use hidapi::{BusType, HidApi, HidDevice};
use std::collections::HashSet;
use std::time::{Duration, Instant};

const SONY: u16 = 0x054C;
const DUALSHOCK4: &[u16] = &[0x05C4, 0x09CC, 0x0BA0];
const DUALSENSE: u16 = 0x0CE6;
const DUALSENSE_EDGE: u16 = 0x0DF2;
const READ_WINDOW: Duration = Duration::from_millis(300);

pub fn scan(api: &HidApi) -> Vec<Observation> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for d in api.device_list() {
        let pid = d.product_id();
        let dualsense = pid == DUALSENSE || pid == DUALSENSE_EDGE;
        if d.vendor_id() != SONY || !(dualsense || DUALSHOCK4.contains(&pid)) {
            continue;
        }
        // The gamepad collection (Generic Desktop / Game Pad) carries the input reports.
        if d.usage_page() != 0x01 || d.usage() != 0x05 || !seen.insert(d.path().to_owned()) {
            continue;
        }
        // Not the serial: it identifies the controller.
        let key = format!("ps:{pid:04x}:{}", seen.len());
        let dev = match api.open_path(d.path()) {
            Ok(dev) => dev,
            Err(e) => {
                diag::event(&key, format!("open failed: {e}"));
                continue;
            }
        };
        let (percent, charging) = match read_status(&dev, dualsense, matches!(d.bus_type(), BusType::Bluetooth)) {
            Ok((percent, charging, report)) => {
                diag::event(&key, format!("battery via input report 0x{report:02X}"));
                (percent, charging)
            }
            Err(why) => {
                diag::event(&key, why);
                continue;
            }
        };

        let name = match pid {
            DUALSENSE_EDGE => "DualSense Edge",
            DUALSENSE => "DualSense",
            _ => "DualShock 4",
        };
        let serial = d.serial_number().unwrap_or_default();
        let key = if serial.is_empty() { d.path().to_string_lossy().into_owned() } else { serial.to_string() };
        out.push(Observation {
            id: format!("ps:{pid:04x}:{key}"),
            name: Some(name.to_string()),
            kind: Some(Kind::Gamepad),
            state: State::Battery { percent, charging },
        });
    }
    out
}

/// (percent, charging, report id), or why there's no reading (for diagnostics).
fn read_status(dev: &HidDevice, dualsense: bool, bluetooth: bool) -> Result<(u8, bool, u8), String> {
    let deadline = Instant::now() + READ_WINDOW;
    let mut buf = [0u8; 128];
    let mut last = None;
    while Instant::now() < deadline {
        let n = dev.read_timeout(&mut buf, 50).map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            continue;
        }
        last = Some((buf[0], n));
        let Some(status) = status_byte(&buf[..n], dualsense, bluetooth) else { continue };
        let (percent, charging) = if dualsense { dualsense_status(status) } else { dualshock4_status(status) };
        return Ok((percent, charging, buf[0]));
    }
    Err(match last {
        Some((id, n)) => format!("only basic input reports (last: 0x{id:02X}, {n} bytes); over Bluetooth a game or Steam must enable the full one"),
        None => "no input reports".into(),
    })
}

/// The status byte of a full input report; None for "basic" reports, which carry no battery.
fn status_byte(r: &[u8], dualsense: bool, bluetooth: bool) -> Option<u8> {
    let (id, len, offset) = match (dualsense, bluetooth) {
        (true, false) => (0x01, 64, 53),
        (true, true) => (0x31, 78, 54),
        (false, false) => (0x01, 64, 30),
        (false, true) => (0x11, 78, 32),
    };
    (r.len() >= len && r[0] == id).then(|| r[offset])
}

/// Low nibble: level 0..10. High nibble: 0 discharging, 1 charging, 2 full.
fn dualsense_status(s: u8) -> (u8, bool) {
    let percent = ((s & 0x0F) * 10 + 5).min(100);
    match s >> 4 {
        0x1 => (percent, true),
        0x2 => (100, false),
        _ => (percent, false),
    }
}

/// Low nibble: level (0..10 on battery, 0..11 on cable). Bit 4: cable connected.
fn dualshock4_status(s: u8) -> (u8, bool) {
    let level = s & 0x0F;
    if s & 0x10 != 0 {
        if level < 10 {
            (level * 10 + 5, true)
        } else {
            (100, false) // full
        }
    } else {
        ((level * 10 + 5).min(100), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(id: u8, len: usize, offset: usize, status: u8) -> Vec<u8> {
        let mut r = vec![0u8; len];
        r[0] = id;
        r[offset] = status;
        r
    }

    #[test]
    fn full_reports() {
        assert_eq!(status_byte(&report(0x01, 64, 30, 0x12), false, false), Some(0x12));
        assert_eq!(status_byte(&report(0x11, 128, 32, 0x07), false, true), Some(0x07));
        assert_eq!(status_byte(&report(0x01, 64, 53, 0x08), true, false), Some(0x08));
        assert_eq!(status_byte(&report(0x31, 78, 54, 0x08), true, true), Some(0x08));
    }

    #[test]
    fn padded_basic_bluetooth_reports_have_no_battery() {
        // Windows zero-pads them past 64 bytes; the zero read as 5% (issue #19).
        assert_eq!(status_byte(&report(0x01, 128, 1, 0x80), false, true), None);
        assert_eq!(status_byte(&report(0x01, 78, 1, 0x80), true, true), None);
        assert_eq!(status_byte(&[0x01, 0x80], false, false), None); // too short
        assert_eq!(status_byte(&[], false, false), None);
    }

    #[test]
    fn dualsense() {
        assert_eq!(dualsense_status(0x08), (85, false)); // discharging, level 8
        assert_eq!(dualsense_status(0x13), (35, true)); // charging, level 3
        assert_eq!(dualsense_status(0x2A), (100, false)); // full
        assert_eq!(dualsense_status(0x0A), (100, false)); // level 10 caps at 100
    }

    #[test]
    fn dualshock4() {
        assert_eq!(dualshock4_status(0x05), (55, false)); // on battery
        assert_eq!(dualshock4_status(0x14), (45, true)); // cable, charging
        assert_eq!(dualshock4_status(0x1B), (100, false)); // cable, full
    }
}

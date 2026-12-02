//! HyperX Cloud Flight S (0951:16EA), battery over its dongle's vendor HID collection.
//!
//! The dongle exposes the control protocol on interface 5, usage page 0xFF13, usage 0x0001,
//! as a 62-byte report with id 0x06 (the Classic DSP "second command set", as documented by
//! the Nogenuity project). Replies arrive on the input endpoint as `.. .. BB <sub> ..`:
//!
//! - `BB 01`: byte 4 = 1 when the headset is connected to the dongle.
//! - `BB 02`: byte 7 = battery percentage.
//! - `BB 03`: byte 4 = charging state (1 = charging; 2 and 3 are likely full / error).
//!
//! The headset is queried at most every 60 s; the last reading is repeated in between.

use crate::device::{Kind, Observation, State};
use crate::diag;
use hidapi::{HidApi, HidDevice};
use std::ffi::CString;
use std::time::{Duration, Instant};

const VID: u16 = 0x0951;
const PID: u16 = 0x16EA;
const INTERFACE: i32 = 5;
const USAGE_PAGE: u16 = 0xFF13;
const USAGE: u16 = 0x0001;
const REPORT_ID: u8 = 0x06;
const SUB_CONNECTED: u8 = 0x01;
const SUB_BATTERY: u8 = 0x02;
const SUB_CHARGING: u8 = 0x03;
const WAIT: Duration = Duration::from_millis(1000);
const POLL: Duration = Duration::from_secs(60);
const KEY: &str = "hyperx:16ea";
const NAME: &str = "HyperX Cloud Flight S";

struct Dongle {
    path: CString,
    dev: HidDevice,
    last: Option<(Instant, State)>,
}

#[derive(Default)]
pub struct HyperX {
    dongle: Option<Dongle>,
}

impl HyperX {
    /// `force` queries the headset now instead of repeating a reading younger than 60 s.
    pub fn scan(&mut self, api: &HidApi, force: bool) -> Vec<Observation> {
        let Some(path) = api
            .device_list()
            .find(|d| {
                d.vendor_id() == VID
                    && d.product_id() == PID
                    && d.interface_number() == INTERFACE
                    && d.usage_page() == USAGE_PAGE
                    && d.usage() == USAGE
            })
            .map(|d| d.path().to_owned())
        else {
            self.dongle = None;
            return Vec::new();
        };
        if self.dongle.as_ref().is_none_or(|d| d.path != path) {
            match api.open_path(&path) {
                Ok(dev) => self.dongle = Some(Dongle { path, dev, last: None }),
                Err(e) => {
                    diag::event(KEY, format!("open failed: {e}"));
                    self.dongle = None;
                    return Vec::new();
                }
            }
        }
        let dongle = self.dongle.as_mut().unwrap();

        let state = match dongle.last {
            Some((at, state)) if !force && at.elapsed() < POLL => state,
            _ => match query(&dongle.dev) {
                Ok(reading) => {
                    let state = match reading {
                        Reading::Off => {
                            diag::event(KEY, "headset off (dongle reports it disconnected)");
                            State::Off
                        }
                        Reading::Percent(percent, charging) => {
                            diag::event(KEY, "battery reply");
                            State::Battery { percent, charging }
                        }
                        Reading::NoReply => {
                            diag::event(KEY, "no battery reply");
                            State::Unreachable
                        }
                    };
                    dongle.last = Some((Instant::now(), state));
                    state
                }
                Err(e) => {
                    // Unplugged or the handle went bad: reopen on the next scan.
                    diag::event(KEY, format!("i/o failed: {e}"));
                    self.dongle = None;
                    return Vec::new();
                }
            },
        };
        vec![Observation { id: KEY.into(), name: Some(NAME.into()), kind: Some(Kind::Headset), state }]
    }
}

enum Reading {
    Off,
    Percent(u8, bool),
    NoReply,
}

fn query(dev: &HidDevice) -> hidapi::HidResult<Reading> {
    match ask(dev, SUB_CONNECTED)? {
        Some(reply) if reply[4] != 1 => return Ok(Reading::Off),
        _ => {} // no answer to this one is fine: older firmware may not have it
    }
    let Some(battery) = ask(dev, SUB_BATTERY)? else {
        return Ok(Reading::NoReply);
    };
    let percent = battery[7];
    if percent > 100 {
        return Ok(Reading::NoReply);
    }
    let charging = ask(dev, SUB_CHARGING)?.is_some_and(|r| r[4] == 1);
    Ok(Reading::Percent(percent, charging))
}

/// Sends request `sub` and waits up to `WAIT` for its `BB <sub>` reply.
fn ask(dev: &HidDevice, sub: u8) -> hidapi::HidResult<Option<[u8; 62]>> {
    dev.write(&request(sub))?;
    let deadline = Instant::now() + WAIT;
    let mut buf = [0u8; 62];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        let n = dev.read_timeout(&mut buf, left.as_millis().max(1) as i32)?;
        if n >= 8 && is_reply(&buf, sub) {
            return Ok(Some(buf));
        }
    }
}

fn is_reply(buf: &[u8], sub: u8) -> bool {
    buf[0] != 0x0A && buf[2] == 0xBB && buf[3] == sub
}

/// Builds the 62-byte second-command-set request.
fn request(sub: u8) -> [u8; 62] {
    let mut report = [0u8; 62];
    report[0] = REPORT_ID;
    report[2] = 0x02;
    report[4] = 0x9A;
    report[7..10].copy_from_slice(&[0x68, 0x4A, 0x8E]);
    report[10] = 0x0A;
    report[14] = 0xBB;
    report[15] = sub;
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_layout() {
        let report = request(SUB_BATTERY);
        assert_eq!(
            &report[..17],
            &[0x06, 0x00, 0x02, 0x00, 0x9A, 0x00, 0x00, 0x68, 0x4A, 0x8E, 0x0A, 0x00, 0x00, 0x00, 0xBB, 0x02, 0x00]
        );
        assert!(report[17..].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn matches_only_its_own_reply() {
        let mut buf = [0u8; 62];
        buf[2] = 0xBB;
        buf[3] = SUB_BATTERY;
        assert!(is_reply(&buf, SUB_BATTERY));
        assert!(!is_reply(&buf, SUB_CHARGING));
        buf[0] = 0x0A; // an echo of the request, not a reply
        assert!(!is_reply(&buf, SUB_BATTERY));
    }
}

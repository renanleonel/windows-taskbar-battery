//! Pwnage wireless mice (Trinity CF and, likely, the StormBreaker family), over their
//! 2.4 GHz dongle or a cable (USB vendor id 3662).
//!
//! Protocol from the `stormbreaker_1` WebAssembly module of Pwnage's own web hub (bundled by
//! https://github.com/9u3/pwnage-hub), confirmed on a Trinity CF over the dongle (3662:2006,
//! "Wireless Gaming Mouse V3") and the cable (3662:2005, "USB Gaming Mouse V3"). The channel
//! is the 64-byte feature report without a report id, on the vendor collection with usage
//! page 0xFFFF and usage 0x0000. Set it to the battery query, then get it:
//!
//! ```text
//! 00 00 02 02 00 83 00 00 …     (64 bytes: length 2, command 0x83, no payload)
//! A1 00 02 02 00 83 CHG PCT …   (reply: A1 = answered, 1 in CHG while charging)
//! ```
//!
//! Captured on the Trinity CF: `A1 00 02 02 00 83 00 58` on the dongle while Pwnage's web
//! hub showed 88%, `A1 00 02 02 00 83 01 49` on the cable (73%, charging), and
//! `A0 00 02 02 00 83 00 00` with the mouse switched off (no answer).
//!
//! The dongle keeps its last answer until the next query replaces it, so the query is always
//! sent first, and only a reply that starts with A1 and echoes the command counts. A0 means
//! the mouse didn't answer; the firmware query got A3. A wrong reading would be worse than none.
//!
//! The mouse also pushes input report 04 on its 0xFFA0 collection (`04 03 56` alongside an
//! 86% query reply), which looks like a battery push. It isn't used here.

use crate::device::{Kind, Observation, State};
use crate::diag;
use crate::probe;
use hidapi::{HidApi, HidDevice};
use std::collections::HashMap;
use std::ffi::CString;
use std::time::Duration;

const VID: u16 = 0x3662;
const USAGE_PAGE: u16 = 0xFFFF;
const USAGE: u16 = 0x0000;
const LEN: usize = 64;
const CMD_BATTERY: u8 = 0x83;
const DONE: u8 = 0xA1;
const POLLS: usize = 6;
const WAIT: Duration = Duration::from_millis(50);
const NAME: &str = "Pwnage mouse";

struct Mouse {
    dev: HidDevice,
    pid: u16,
    seen: bool,
}

#[derive(Default)]
pub struct Pwnage {
    open: HashMap<CString, Mouse>,
    /// Collections already checked and found without the 64-byte feature report.
    skip: Vec<CString>,
}

impl Pwnage {
    pub fn scan(&mut self, api: &HidApi) -> Vec<Observation> {
        let present: Vec<_> = api
            .device_list()
            .filter(|d| d.vendor_id() == VID && d.usage_page() == USAGE_PAGE && d.usage() == USAGE)
            .map(|d| (d.path().to_owned(), d.product_id()))
            .collect();
        self.open.retain(|path, _| present.iter().any(|(p, _)| p == path));
        self.skip.retain(|path| present.iter().any(|(p, _)| p == path));

        for (path, pid) in &present {
            if self.open.contains_key(path) || self.skip.contains(path) {
                continue;
            }
            let Ok(dev) = api.open_path(path) else { continue };
            if probe::descriptor(&dev).and_then(|d| probe::feature_len(&d, 0)) != Some(LEN) {
                self.skip.push(path.clone());
                continue;
            }
            self.open.insert(path.clone(), Mouse { dev, pid: *pid, seen: false });
        }

        // The dongle and the cable are the same mouse: one entry, a reading wins.
        let mut state: Option<State> = None;
        let mut broken = Vec::new();
        for (path, m) in self.open.iter_mut() {
            let key = format!("pwnage:{:04x}", m.pid);
            let s = match query(&m.dev) {
                Ok(Some((percent, charging))) => {
                    m.seen = true;
                    diag::event(&key, "battery reply");
                    State::Battery { percent, charging }
                }
                Ok(None) => {
                    diag::event(&key, "no battery reply (mouse off or asleep)");
                    if !m.seen {
                        continue;
                    }
                    State::Unreachable
                }
                Err(e) => {
                    diag::event(&key, format!("i/o failed: {e}"));
                    broken.push(path.clone());
                    continue;
                }
            };
            if !matches!(state, Some(State::Battery { .. })) {
                state = Some(s);
            }
        }
        for path in broken {
            self.open.remove(&path);
        }
        state
            .map(|state| Observation { id: "pwnage:mouse".into(), name: Some(NAME.into()), kind: Some(Kind::Mouse), state })
            .into_iter()
            .collect()
    }
}

/// The feature report to send, report id 0 first.
fn command() -> [u8; LEN + 1] {
    let mut r = [0u8; LEN + 1];
    r[1..7].copy_from_slice(&[0x00, 0x00, 0x02, 0x02, 0x00, CMD_BATTERY]);
    r
}

fn query(dev: &HidDevice) -> hidapi::HidResult<Option<(u8, bool)>> {
    dev.send_feature_report(&command())?;
    for _ in 0..POLLS {
        std::thread::sleep(WAIT);
        let mut buf = [0u8; LEN + 1];
        let n = dev.get_feature_report(&mut buf)?;
        // hidapi returns the report id (0) first.
        if let Some(r) = parse(buf.get(1..n).unwrap_or(&[])) {
            return Ok(Some(r));
        }
    }
    Ok(None)
}

fn parse(r: &[u8]) -> Option<(u8, bool)> {
    match r {
        [DONE, _, _, len, _, CMD_BATTERY, charging, percent, ..] if *len >= 2 && *percent <= 100 => {
            Some((*percent, *charging == 1))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_command() {
        let c = command();
        assert_eq!(c.len(), 65);
        assert_eq!(c[..7], [0x00, 0x00, 0x00, 0x02, 0x02, 0x00, 0x83]);
        assert!(c[7..].iter().all(|b| *b == 0));
    }

    #[test]
    fn finds_the_feature_report() {
        // Interface 2 of the dongle (3662:2006), from a probe.
        let desc = [
            0x06, 0xFF, 0xFF, 0x09, 0x00, 0xA1, 0x01, 0x09, 0x00, 0x15, 0x00, 0x25, 0x01, 0x75, 0x08, 0x95, 0x40, 0xB1,
            0x02, 0xC0,
        ];
        assert_eq!(probe::feature_len(&desc, 0), Some(LEN));
    }

    #[test]
    fn parses_replies() {
        // Captured from a Trinity CF on its dongle (3662:2006) while the web hub showed 88%,
        // then on the cable (3662:2005).
        let on_battery = [0xA1, 0x00, 0x02, 0x02, 0x00, 0x83, 0x00, 0x58, 0, 0, 0, 0];
        assert_eq!(parse(&on_battery), Some((88, false)));
        let charging = [0xA1, 0x00, 0x02, 0x02, 0x00, 0x83, 0x01, 0x49, 0, 0, 0, 0];
        assert_eq!(parse(&charging), Some((73, true)));
        let later = [0xA1, 0x00, 0x02, 0x02, 0x00, 0x83, 0x00, 0x56, 0, 0, 0, 0];
        assert_eq!(parse(&later), Some((86, false)));
    }

    #[test]
    fn rejects_other_replies() {
        // The firmware query's answer on the dongle: status A3, stale bytes.
        assert_eq!(parse(&[0xA3, 0x00, 0xD0, 0x2C, 0x00, 0x20, 0x00, 0x00, 0xBB, 0x00]), None);
        // The battery query's answer with the mouse switched off: A0, no data.
        assert_eq!(parse(&[0xA0, 0x00, 0x02, 0x02, 0x00, 0x83, 0x00, 0x00]), None);
        // Same header, an error status.
        assert_eq!(parse(&[0xA3, 0x00, 0x02, 0x02, 0x00, 0x83, 0x00, 0x00]), None);
        // Out of range, no data, too short.
        assert_eq!(parse(&[0xA1, 0x00, 0x02, 0x02, 0x00, 0x83, 0x00, 0xFF]), None);
        assert_eq!(parse(&[0xA1, 0x00, 0x02, 0x00, 0x00, 0x83, 0x00, 0x48]), None);
        assert_eq!(parse(&[0xA1, 0x00, 0x02, 0x02, 0x00, 0x83]), None);
        assert_eq!(parse(&[0u8; 64]), None);
    }
}

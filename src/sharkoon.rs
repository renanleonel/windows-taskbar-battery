//! Sharkoon SKILLER SGM50W wireless mouse, over its 2.4 GHz receiver (USB 260D:1125).
//!
//! The receiver uses the Compx protocol split over two collections of interface 1: the query
//! is feature report 0x08 on usage page 0xFF02, the reply is input report 0x09 on 0xFF01.
//! Protocol notes checked on this mouse: https://github.com/niklas-urbantke/urblightning
//! (docs/protokolle/sharkoon-sgm50w.html); the collections match the probe in issue #22.
//!
//! ```text
//! 08 04 00 00 00 00 00 00 00 00 00 00 00 00 00 00 49     (last byte: 0x55 minus the sum of the rest)
//! 09 04 ST 00 00 02 PCT CHG ..                           (ST = 0 on success, 1 in CHG while charging)
//! ```
//!
//! The battery query is the only command ever sent, as a constant. Others on the same report
//! write the mouse's flash, reset it, or reboot it into its bootloader.
//!
//! The mouse sleeps after a few seconds without movement and then doesn't answer.
//!
//! Only this product id is read: other Compx receivers share the layout, but some report the
//! level as 0-10 in the same byte.

use crate::device::{Kind, Observation, State};
use crate::diag;
use crate::probe;
use hidapi::{HidApi, HidDevice};
use std::ffi::CString;
use std::time::{Duration, Instant};

const VID: u16 = 0x260D;
const PID: u16 = 0x1125;
const COMMAND_PAGE: u16 = 0xFF02;
const REPLY_PAGE: u16 = 0xFF01;
const COMMAND_ID: u8 = 0x08;
const REPLY_ID: u8 = 0x09;
const CMD_BATTERY: u8 = 0x04;
const LEN: usize = 17;
const QUERY: [u8; LEN] = [COMMAND_ID, CMD_BATTERY, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x49];
const WAIT: Duration = Duration::from_millis(250);
const KEY: &str = "sharkoon:1125";
const NAME: &str = "Sharkoon SKILLER SGM50W";

struct Mouse {
    paths: (CString, CString),
    command: HidDevice,
    reply: HidDevice,
}

#[derive(Default)]
pub struct Sharkoon {
    open: Option<Mouse>,
    seen: bool,
}

impl Sharkoon {
    pub fn scan(&mut self, api: &HidApi) -> Option<Observation> {
        let find = |page| {
            api.device_list()
                .find(|d| d.vendor_id() == VID && d.product_id() == PID && d.usage_page() == page)
                .map(|d| d.path().to_owned())
        };
        let (Some(command), Some(reply)) = (find(COMMAND_PAGE), find(REPLY_PAGE)) else {
            self.open = None;
            return None;
        };
        let paths = (command, reply);
        if self.open.as_ref().is_none_or(|m| m.paths != paths) {
            self.open = open(api, paths);
        }
        let m = self.open.as_ref()?;
        let state = match query(m) {
            Ok(Some((percent, charging))) => {
                self.seen = true;
                diag::event(KEY, "battery reply");
                State::Battery { percent, charging }
            }
            Ok(None) => {
                diag::event(KEY, "no battery reply (mouse off or asleep)");
                if !self.seen {
                    return None;
                }
                State::Unreachable
            }
            Err(e) => {
                diag::event(KEY, format!("i/o failed: {e}"));
                self.open = None; // reopen on the next scan
                return None;
            }
        };
        Some(Observation { id: KEY.into(), name: Some(NAME.into()), kind: Some(Kind::Mouse), state })
    }
}

fn open(api: &HidApi, paths: (CString, CString)) -> Option<Mouse> {
    let open = |path: &CString| api.open_path(path).map_err(|e| diag::event(KEY, format!("open failed: {e}"))).ok();
    let (command, reply) = (open(&paths.0)?, open(&paths.1)?);
    // Never send the query to a collection that doesn't declare it.
    if probe::descriptor(&command).and_then(|d| probe::feature_len(&d, COMMAND_ID)) != Some(LEN) {
        diag::event(KEY, "no 17-byte feature report 0x08");
        return None;
    }
    Some(Mouse { paths, command, reply })
}

fn query(m: &Mouse) -> hidapi::HidResult<Option<(u8, bool)>> {
    let mut buf = [0u8; 64];
    // Stale reports; bounded, so a chatty device can't hold up the scan.
    for _ in 0..64 {
        if m.reply.read_timeout(&mut buf, 0)? == 0 {
            break;
        }
    }
    m.command.send_feature_report(&QUERY)?;
    let deadline = Instant::now() + WAIT;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let n = m.reply.read_timeout(&mut buf, left.as_millis() as i32)?;
        if n == 0 {
            break;
        }
        if let Some(r) = parse(&buf[..n]) {
            return Ok(Some(r));
        }
    }
    Ok(None)
}

/// (percent, charging). 0% counts as no reading: a mouse that answers isn't empty.
fn parse(r: &[u8]) -> Option<(u8, bool)> {
    match r {
        [REPLY_ID, CMD_BATTERY, 0, _, _, len, percent @ 1..=100, charging, ..] if *len >= 2 => {
            Some((*percent, *charging == 1))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_checksum() {
        assert_eq!(QUERY.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0x55);
    }

    #[test]
    fn finds_the_command_report() {
        // Usage page FF02 of 260D:1125, from the probe in issue #22.
        let desc = [
            0x06, 0x02, 0xFF, 0x09, 0x02, 0xA1, 0x01, 0x85, 0x08, 0x09, 0x02, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08,
            0x95, 0x10, 0xB1, 0x02, 0xC0,
        ];
        assert_eq!(probe::feature_len(&desc, COMMAND_ID), Some(LEN));
    }

    #[test]
    fn parses_reply() {
        // Same frame from another Compx receiver (25A7:FA7C, anany1702/lamzu-ctl#1): 90%.
        let r = [0x09, 0x04, 0, 0, 0, 0x02, 0x5A, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x5A];
        assert_eq!(parse(&r), Some((90, false)));
        let mut charging = r;
        charging[7] = 1;
        assert_eq!(parse(&charging), Some((90, true)));
    }

    #[test]
    fn rejects_other_reports() {
        assert_eq!(parse(&[0x09, 0x0A, 0, 0, 0, 0x0A, 0x50, 0x01, 0x01]), None); // light button
        assert_eq!(parse(&[0x09, 0x04, 1, 0, 0, 0x02, 0x5A, 0]), None); // error status
        assert_eq!(parse(&[0x09, 0x04, 0, 0, 0, 0x00, 0x5A, 0]), None); // no data
        assert_eq!(parse(&[0x09, 0x04, 0, 0, 0, 0x02, 0x00, 0]), None);
        assert_eq!(parse(&[0x09, 0x04, 0, 0, 0, 0x02, 0xFF, 0]), None);
        assert_eq!(parse(&[0x09, 0x04]), None);
        assert_eq!(parse(&[]), None);
    }
}

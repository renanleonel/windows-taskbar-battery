//! Xbox and other XInput-compatible controllers, through Windows.Gaming.Input.
//! The battery report gives real capacity (mWh), so the percentage is exact.
//!
//! The controller list fills in shortly after the API is first used, so a controller
//! shows up from the second scan on.

use crate::device::{Kind, Observation, State};
use crate::diag;
use windows::Gaming::Input::{Gamepad, RawGameController};
use windows::System::Power::BatteryStatus;

pub fn scan() -> Vec<Observation> {
    scan_gamepads().unwrap_or_else(|e| {
        diag::event("xinput", format!("error: {e}"));
        Vec::new()
    })
}

fn scan_gamepads() -> windows::core::Result<Vec<Observation>> {
    let pads = Gamepad::Gamepads()?;
    let mut out = Vec::new();
    for i in 0..pads.Size()? {
        let key = format!("xinput:{i}");
        let pad = pads.GetAt(i)?;
        let report = pad.TryGetBatteryReport()?;
        let status = report.Status()?;
        if status == BatteryStatus::NotPresent {
            diag::event(&key, "no battery (wired)");
            continue;
        }
        // Null (unknown) capacities come back as errors: skip those controllers.
        let (Ok(remaining), Ok(full)) = (report.RemainingCapacityInMilliwattHours(), report.FullChargeCapacityInMilliwattHours()) else {
            diag::event(&key, "battery capacity unknown");
            continue;
        };
        let (remaining, full) = (remaining.Value()?, full.Value()?);
        if full <= 0 {
            diag::event(&key, format!("full capacity reported as {full} mWh"));
            continue;
        }
        let percent = (100.0 * remaining as f32 / full as f32).round().clamp(0.0, 100.0) as u8;

        let raw = RawGameController::FromGameController(&pad)?;
        let name = raw.DisplayName().map(|n| n.to_string()).unwrap_or_default();
        diag::event(&key, format!("\"{name}\": battery via Windows.Gaming.Input"));
        let id = raw.NonRoamableId().map(|n| clean_id(&n.to_string())).unwrap_or_else(|_| i.to_string());
        out.push(Observation {
            id: format!("xinput:{id}"),
            name: Some(if name.is_empty() { "Xbox controller".to_string() } else { name }),
            kind: Some(Kind::Gamepad),
            state: State::Battery { percent, charging: status == BatteryStatus::Charging },
        });
    }
    Ok(out)
}

/// The id's length can count its terminating NUL. The registry cuts strings at a NUL, so with
/// one in the id a hidden controller would never match its saved entry.
fn clean_id(id: &str) -> String {
    id.chars().filter(|c| !c.is_control()).collect()
}

#[cfg(test)]
mod tests {
    use super::clean_id;

    #[test]
    fn id_has_no_control_characters() {
        assert_eq!(clean_id("{wgi/nrid/]Xd\\W-Zg<?3}\0"), "{wgi/nrid/]Xd\\W-Zg<?3}");
        assert_eq!(clean_id("{wgi/nrid/abc}"), "{wgi/nrid/abc}");
    }
}

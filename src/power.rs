//! Is the machine orchidd runs on drawing wall power? A laptop left unplugged
//! runs for hours and then stops, taking the thermostat with it; reporting
//! the switch to battery gives time to plug it back in.

use std::process::Command;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Power {
    /// True on battery, false on AC; None where it can't be read.
    pub on_battery: Option<bool>,
    pub battery_pct: Option<u8>,
}

/// Parse `pmset -g batt`:
///
/// ```text
/// Now drawing from 'Battery Power'
///  -InternalBattery-0 (id=39125091)<TAB>82%; discharging; 4:10 remaining present: true
/// ```
pub fn parse_pmset(out: &str) -> Power {
    let on_battery = if out.contains("'Battery Power'") {
        Some(true)
    } else if out.contains("'AC Power'") {
        Some(false)
    } else {
        None
    };
    let battery_pct = out
        .lines()
        .find(|l| l.contains("InternalBattery"))
        .and_then(|l| l.split('\t').nth(1))
        .and_then(|rest| rest.split('%').next())
        .and_then(|n| n.trim().parse().ok());
    Power {
        on_battery,
        battery_pct,
    }
}

/// Read the power source now. All None off macOS or if pmset fails.
pub fn read() -> Power {
    match Command::new("/usr/bin/pmset").args(["-g", "batt"]).output() {
        Ok(o) if o.status.success() => parse_pmset(&String::from_utf8_lossy(&o.stdout)),
        _ => Power::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_battery() {
        let p = parse_pmset(
            "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=39125091)\t82%; discharging; 4:10 remaining present: true\n",
        );
        assert_eq!(
            p,
            Power {
                on_battery: Some(true),
                battery_pct: Some(82)
            }
        );
    }

    #[test]
    fn on_ac() {
        let p = parse_pmset(
            "Now drawing from 'AC Power'\n -InternalBattery-0 (id=39125091)\t60%; charging; 1:14 remaining present: true\n",
        );
        assert_eq!(
            p,
            Power {
                on_battery: Some(false),
                battery_pct: Some(60)
            }
        );
    }

    #[test]
    fn desktop_without_a_battery() {
        let p = parse_pmset("Now drawing from 'AC Power'\n");
        assert_eq!(
            p,
            Power {
                on_battery: Some(false),
                battery_pct: None
            }
        );
    }

    #[test]
    fn unreadable() {
        assert_eq!(parse_pmset(""), Power::default());
    }
}

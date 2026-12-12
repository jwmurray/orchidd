//! The orchid-room humidifier: a second Shelly plug, switched by schedule or
//! by the room's humidity.
//!
//! The humidifier (AC Infinity CLOUDFORGE T5) resumes misting by itself when
//! its power comes back, so switching the plug is switching the humidifier.
//! Its own humidity probe is readable only through AC Infinity's cloud, so the
//! humidity mode follows the room's BLU H&T sensor, which orchidd already has.
//!
//! Modes:
//! - `schedule`: on for each period (a start time and a number of minutes).
//! - `humidity`: a day target and a night target (day and night are the
//!   thermostat's). On below `target - band_rh`, off at the target; in between
//!   it stays as it is. Off when there is no fresh humidity reading.
//! - `on` / `off`: always.
//!
//! orchidd switches the plug only when the wanted state changes, on a settings
//! change, at startup, and after the plug restarts (a power cut leaves it off).
//! In between it leaves the plug alone, so a press of the plug's own button
//! holds until the next change.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{NaiveTime, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::thermostat::{parse_hhmm, ShellyPlug};

pub const DEFAULT_PLUG_URL: &str = "http://192.168.0.137";
const LOOP_INTERVAL: Duration = Duration::from_secs(60);
/// Above this the humidifier is misting; below it the plug is on but the
/// humidifier is idle (about 2.4 W) or not plugged in.
pub const RUNNING_MIN_W: f64 = 10.0;
pub const MAX_PERIODS: usize = 24;
/// A humidity reading older than this does not drive the humidifier.
const HUMIDITY_STALE_SECS: i64 = 20 * 60;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Period {
    /// "HH:MM", local time.
    pub start: String,
    /// How long it stays on, 1–720. A period may run past midnight.
    pub minutes: u32,
}

fn default_target() -> f64 {
    60.0
}
fn default_band() -> f64 {
    4.0
}
fn default_tank_hours() -> f64 {
    // AC Infinity: up to 40 h continuous on a full 9 L tank.
    40.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// "schedule", "humidity", "on" or "off".
    pub mode: String,
    pub plug_url: String,
    #[serde(default)]
    pub periods: Vec<Period>,
    /// Humidity mode: the %RH to reach during the thermostat's day.
    #[serde(default = "default_target")]
    pub target_rh_day: f64,
    /// Humidity mode: the %RH to reach during the thermostat's night.
    #[serde(default = "default_target")]
    pub target_rh_night: f64,
    /// Humidity mode: how far below the target before it turns back on.
    #[serde(default = "default_band")]
    pub band_rh: f64,
    /// Hours of misting a full tank lasts; drives the water estimate.
    #[serde(default = "default_tank_hours")]
    pub tank_hours: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mode: "off".into(),
            plug_url: DEFAULT_PLUG_URL.into(),
            periods: Vec::new(),
            target_rh_day: default_target(),
            target_rh_night: default_target(),
            band_rh: default_band(),
            tank_hours: default_tank_hours(),
        }
    }
}

/// Minutes since midnight.
fn mins(t: NaiveTime) -> u32 {
    t.hour() * 60 + t.minute()
}

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        if !matches!(self.mode.as_str(), "schedule" | "humidity" | "on" | "off") {
            return Err(format!(
                "mode {:?}: expected schedule, humidity, on or off",
                self.mode
            ));
        }
        if !self.plug_url.starts_with("http://") && !self.plug_url.starts_with("https://") {
            return Err(format!("plug_url {:?}: expected http://…", self.plug_url));
        }
        if self.periods.len() > MAX_PERIODS {
            return Err(format!("at most {MAX_PERIODS} periods"));
        }
        for (i, p) in self.periods.iter().enumerate() {
            let n = i + 1;
            parse_hhmm(&p.start).map_err(|e| format!("period {n} start: {e}"))?;
            if !(1..=720).contains(&p.minutes) {
                return Err(format!("period {n}: minutes must be 1 to 720"));
            }
        }
        for (name, v) in [
            ("target_rh_day", self.target_rh_day),
            ("target_rh_night", self.target_rh_night),
        ] {
            if !(20.0..=95.0).contains(&v) {
                return Err(format!("{name} must be between 20 and 95 %"));
            }
        }
        if !(1.0..=20.0).contains(&self.band_rh) {
            return Err("band_rh must be between 1 and 20 %".into());
        }
        if !(2.0..=200.0).contains(&self.tank_hours) {
            return Err("tank_hours must be between 2 and 200".into());
        }
        Ok(())
    }

    /// Is local time `t` inside a scheduled period?
    pub fn scheduled_on(&self, t: NaiveTime) -> bool {
        let now = mins(t);
        self.periods.iter().any(|p| {
            let Ok(s) = parse_hhmm(&p.start) else {
                return false;
            };
            // Minutes since this period last started, wrapping at midnight.
            (now + 1440 - mins(s)) % 1440 < p.minutes
        })
    }

    /// The humidity target for the thermostat's day or night.
    pub fn target(&self, is_day: bool) -> f64 {
        if is_day {
            self.target_rh_day
        } else {
            self.target_rh_night
        }
    }

    /// Should the plug be on? `rh` is a fresh room humidity, `on_now` the
    /// plug's present state (humidity mode holds it inside the band).
    pub fn want_on(&self, t: NaiveTime, is_day: bool, rh: Option<f64>, on_now: bool) -> bool {
        let target = self.target(is_day);
        match self.mode.as_str() {
            "on" => true,
            "schedule" => self.scheduled_on(t),
            "humidity" => match rh {
                None => false,
                Some(rh) if rh >= target => false,
                Some(rh) if rh < target - self.band_rh => true,
                Some(_) => on_now,
            },
            _ => false,
        }
    }

    /// Schedule mode: the next local "HH:MM" the plug switches, if ever.
    pub fn next_change(&self, t: NaiveTime) -> Option<String> {
        if self.mode != "schedule" {
            return None;
        }
        let now = self.scheduled_on(t);
        let start = mins(t);
        (1..=1440u32).find_map(|step| {
            let m = (start + step) % 1440;
            let at = NaiveTime::from_hms_opt(m / 60, m % 60, 0)?;
            (self.scheduled_on(at) != now).then(|| at.format("%H:%M").to_string())
        })
    }
}

/// Merge a JSON patch (any subset of the fields) into `current`, validated.
pub fn apply_patch(current: &Settings, patch: &Value) -> Result<Settings, String> {
    let Value::Object(fields) = patch else {
        return Err("expected a JSON object".into());
    };
    let mut v = serde_json::to_value(current).map_err(|e| e.to_string())?;
    for (k, val) in fields {
        if !matches!(
            k.as_str(),
            "mode"
                | "plug_url"
                | "periods"
                | "target_rh_day"
                | "target_rh_night"
                | "band_rh"
                | "tank_hours"
        ) {
            return Err(format!("unknown humidifier setting {k:?}"));
        }
        v[k] = val.clone();
    }
    let mut next: Settings = serde_json::from_value(v).map_err(|e| e.to_string())?;
    next.validate()?;
    next.periods.sort_by(|a, b| a.start.cmp(&b.start));
    Ok(next)
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS humidifier_settings (
        id   INTEGER PRIMARY KEY CHECK (id = 1),
        json TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS humidifier_samples (
        ts     INTEGER NOT NULL,
        output INTEGER NOT NULL,
        apower REAL
    );
    CREATE INDEX IF NOT EXISTS idx_humidifier_samples_ts ON humidifier_samples(ts);
    CREATE TABLE IF NOT EXISTS humidifier_refills (ts INTEGER NOT NULL);";

pub fn load(conn: &Connection) -> Settings {
    conn.query_row(
        "SELECT json FROM humidifier_settings WHERE id = 1",
        [],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|j| serde_json::from_str(&j).ok())
    .unwrap_or_default()
}

pub fn save(conn: &Connection, s: &Settings) -> Result<(), String> {
    let j = serde_json::to_string(s).map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO humidifier_settings (id, json) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET json = excluded.json",
        params![j],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Samples further apart than this are a gap (orchidd was down): an interval
/// open across it is closed one minute after the last sample.
const SAMPLE_GAP_SECS: i64 = 5 * 60;

/// Periods in [from, to] when the plug was on (`running` false) or the
/// humidifier was misting (`running` true), from the per-minute samples.
pub fn intervals(conn: &Connection, from: i64, to: i64, running: bool) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    let Ok(mut stmt) = conn.prepare(
        "SELECT ts, output, apower FROM humidifier_samples
         WHERE ts >= ?1 AND ts <= ?2 ORDER BY ts",
    ) else {
        return out;
    };
    let Ok(rows) = stmt.query_map([from, to], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, bool>(1)?,
            r.get::<_, Option<f64>>(2)?,
        ))
    }) else {
        return out;
    };
    let mut open: Option<i64> = None;
    let mut last: Option<i64> = None;
    for (ts, output, apower) in rows.filter_map(Result::ok) {
        if let (Some(start), Some(prev)) = (open, last) {
            if ts - prev > SAMPLE_GAP_SECS {
                out.push((start, prev + 60));
                open = None;
            }
        }
        let on = output && (!running || apower.is_some_and(|w| w >= RUNNING_MIN_W));
        match (on, open) {
            (true, None) => open = Some(ts),
            (false, Some(start)) => {
                out.push((start, ts));
                open = None;
            }
            _ => {}
        }
        last = Some(ts);
    }
    if let (Some(start), Some(prev)) = (open, last) {
        out.push((start, (prev + 60).min(to)));
    }
    out
}

// ---------------------------------------------------------------------------
// Water tank estimate
// ---------------------------------------------------------------------------

/// The tank has no level sensor, so the water left is estimated from the
/// misting time since the last refill against `tank_hours`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Tank {
    pub last_refill_ts: i64,
    /// Hours misted since the refill.
    pub misted_h: f64,
    /// Estimated water left, 0–100.
    pub pct: f64,
    /// Misting hours left.
    pub hours_left: f64,
    /// Days left at the expected daily use; None when there is no use to go on.
    pub days_left: Option<f64>,
    /// Expected misting hours per day: the schedule's, or the last 3 days'.
    pub daily_h: Option<f64>,
}

pub fn record_refill(conn: &Connection, ts: i64) -> Result<(), String> {
    conn.execute("INSERT INTO humidifier_refills (ts) VALUES (?1)", [ts])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn last_refill(conn: &Connection) -> Option<i64> {
    conn.query_row("SELECT MAX(ts) FROM humidifier_refills", [], |r| r.get(0))
        .ok()
        .flatten()
}

fn misted_secs(conn: &Connection, from: i64, to: i64) -> i64 {
    intervals(conn, from, to, true)
        .iter()
        .map(|(a, b)| b - a)
        .sum()
}

/// Expected misting seconds per day. On a schedule, the schedule's minutes
/// (assumes it mists whenever it is on); otherwise the average of the last
/// three days, or of what history there is if less.
fn daily_secs(conn: &Connection, s: &Settings, now: i64) -> Option<f64> {
    match s.mode.as_str() {
        "schedule" => {
            let m: u32 = s.periods.iter().map(|p| p.minutes).sum();
            (m > 0).then(|| f64::from(m) * 60.0)
        }
        "off" => None,
        _ => {
            let from = now - 3 * 86_400;
            let first: Option<i64> = conn
                .query_row(
                    "SELECT MIN(ts) FROM humidifier_samples WHERE ts >= ?1",
                    [from],
                    |r| r.get(0),
                )
                .ok()
                .flatten();
            let span = (now - first?).max(3600) as f64;
            let used = misted_secs(conn, from, now) as f64;
            (used > 0.0).then(|| used / span * 86_400.0)
        }
    }
}

/// The estimate, or None before the first refill is recorded.
pub fn tank(conn: &Connection, s: &Settings, now: i64) -> Option<Tank> {
    let refill = last_refill(conn)?;
    let misted = misted_secs(conn, refill, now) as f64;
    let cap = s.tank_hours * 3600.0;
    let left = (cap - misted).max(0.0);
    let daily = daily_secs(conn, s, now);
    let r1 = |v: f64| (v * 10.0).round() / 10.0;
    Some(Tank {
        last_refill_ts: refill,
        misted_h: r1(misted / 3600.0),
        pct: (left / cap * 100.0).round(),
        hours_left: r1(left / 3600.0),
        days_left: daily.map(|d| r1(left / d)),
        daily_h: daily.map(|d| r1(d / 3600.0)),
    })
}

// ---------------------------------------------------------------------------
// Plug access
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading {
    pub output: bool,
    pub apower: Option<f64>,
    /// Seconds since the plug booted; a drop means it lost power.
    pub uptime: Option<i64>,
}

pub trait Switch: Send + Sync + 'static {
    fn read(&self, base: &str) -> impl Future<Output = Result<Reading, String>> + Send;
    fn set(&self, base: &str, on: bool) -> impl Future<Output = Result<(), String>> + Send;
}

impl Switch for ShellyPlug {
    async fn read(&self, base: &str) -> Result<Reading, String> {
        let v = self.rpc(base, "/rpc/Switch.GetStatus?id=0").await?;
        let output = v
            .get("output")
            .and_then(Value::as_bool)
            .ok_or("plug status has no 'output'")?;
        let uptime = self
            .rpc(base, "/rpc/Sys.GetStatus")
            .await
            .ok()
            .and_then(|s| s.get("uptime").and_then(Value::as_i64));
        Ok(Reading {
            output,
            apower: v.get("apower").and_then(Value::as_f64),
            uptime,
        })
    }

    async fn set(&self, base: &str, on: bool) -> Result<(), String> {
        self.rpc(base, &format!("/rpc/Switch.Set?id=0&on={on}"))
            .await
            .map(|_| ())
    }
}

// ---------------------------------------------------------------------------
// Controller
// ---------------------------------------------------------------------------

/// What the controller last saw and did; served by /api/humidifier.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Status {
    pub on: Option<bool>,
    pub apower_w: Option<f64>,
    /// Plug on and the humidifier drawing more than [`RUNNING_MIN_W`]. Unknown
    /// right after a switch, until the next reading.
    pub running: Option<bool>,
    pub want_on: Option<bool>,
    /// Schedule mode: the next local "HH:MM" the plug switches.
    pub next_change: Option<String>,
    /// The room humidity the humidity mode is following.
    pub humidity: Option<f64>,
    /// Humidity mode: the target in force now (day or night).
    pub target_rh: Option<f64>,
    /// "day" or "night", the thermostat's.
    pub period: Option<String>,
    pub plug_error: Option<String>,
    pub last_run_ts: Option<i64>,
}

pub struct Controller<S: Switch> {
    plug: S,
    db: Arc<Mutex<Connection>>,
    status: Arc<Mutex<Status>>,
    /// The wanted state last enforced; `None` forces the next step to enforce.
    last_want: Option<bool>,
    last_uptime: Option<i64>,
}

impl<S: Switch> Controller<S> {
    pub fn new(plug: S, db: Arc<Mutex<Connection>>, status: Arc<Mutex<Status>>) -> Self {
        Controller {
            plug,
            db,
            status,
            last_want: None,
            last_uptime: None,
        }
    }

    /// Enforce on the next step (settings changed).
    pub fn force(&mut self) {
        self.last_want = None;
    }

    pub async fn step(&mut self, now: i64) {
        let (settings, tz, rh, thermo) = {
            let db = self.db.lock().unwrap();
            let thermo = crate::thermostat::load_settings(&db).ok();
            let tz: Tz = thermo
                .as_ref()
                .and_then(|s| s.timezone.parse().ok())
                .unwrap_or(chrono_tz::America::Denver);
            let rh = crate::thermostat::latest_reading(&db)
                .filter(|(ts, _, _)| now - ts <= HUMIDITY_STALE_SECS)
                .map(|(_, _, h)| h);
            (load(&db), tz, rh, thermo)
        };
        let local = Utc
            .timestamp_opt(now, 0)
            .single()
            .unwrap_or_default()
            .with_timezone(&tz)
            .time();
        // Day unless the thermostat says night (or cannot say).
        let is_day = thermo
            .and_then(|t| t.period_at(local).ok())
            .is_none_or(|p| p == crate::thermostat::Period::Day);
        let mut st = Status {
            next_change: settings.next_change(local),
            humidity: rh,
            target_rh: (settings.mode == "humidity").then(|| settings.target(is_day)),
            period: Some(if is_day { "day" } else { "night" }.into()),
            last_run_ts: Some(now),
            ..Default::default()
        };
        match self.plug.read(&settings.plug_url).await {
            Err(e) => st.plug_error = Some(e),
            Ok(r) => {
                if matches!((self.last_uptime, r.uptime), (Some(a), Some(b)) if b < a) {
                    self.last_want = None; // the plug restarted
                }
                self.last_uptime = r.uptime.or(self.last_uptime);
                let want = settings.want_on(local, is_day, rh, r.output);
                st.want_on = Some(want);
                let mut output = r.output;
                let mut apower = r.apower;
                if self.last_want != Some(want) && r.output != want {
                    match self.plug.set(&settings.plug_url, want).await {
                        Ok(()) => {
                            output = want;
                            apower = None;
                        }
                        Err(e) => st.plug_error = Some(e),
                    }
                }
                if st.plug_error.is_none() {
                    self.last_want = Some(want);
                }
                st.on = Some(output);
                st.apower_w = apower;
                st.running = apower.map(|w| output && w >= RUNNING_MIN_W);
                let _ = self.db.lock().unwrap().execute(
                    "INSERT INTO humidifier_samples (ts, output, apower) VALUES (?1, ?2, ?3)",
                    params![now, r.output, r.apower],
                );
            }
        }
        *self.status.lock().unwrap() = st;
    }
}

/// Run forever: every minute, or at once (enforcing) when `wake` fires.
pub async fn run<S: Switch>(mut c: Controller<S>, wake: Arc<tokio::sync::Notify>) {
    let mut tick = tokio::time::interval(LOOP_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = wake.notified() => c.force(),
        }
        c.step(crate::now_unix()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn t(h: u32, m: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(h, m, 0).unwrap()
    }

    fn sched(periods: &[(&str, u32)]) -> Settings {
        Settings {
            mode: "schedule".into(),
            periods: periods
                .iter()
                .map(|(s, m)| Period {
                    start: s.to_string(),
                    minutes: *m,
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn on_for_each_start_and_duration_end_exclusive() {
        // 2 pm for 30 minutes and 10 am for 10 minutes.
        let s = sched(&[("14:00", 30), ("10:00", 10)]);
        assert!(!s.scheduled_on(t(9, 59)));
        assert!(s.scheduled_on(t(10, 0)));
        assert!(s.scheduled_on(t(10, 9)));
        assert!(!s.scheduled_on(t(10, 10)));
        assert!(s.scheduled_on(t(14, 29)));
        assert!(!s.scheduled_on(t(14, 30)));
    }

    #[test]
    fn a_period_may_run_past_midnight() {
        let s = sched(&[("23:30", 60)]);
        assert!(s.scheduled_on(t(23, 45)));
        assert!(s.scheduled_on(t(0, 29)));
        assert!(!s.scheduled_on(t(0, 30)));
    }

    #[test]
    fn humidity_mode_turns_on_below_the_band_and_off_at_target() {
        let s = Settings {
            mode: "humidity".into(),
            target_rh_day: 60.0,
            target_rh_night: 50.0,
            band_rh: 4.0,
            ..Default::default()
        };
        assert!(s.want_on(t(9, 0), true, Some(55.9), false));
        assert!(
            !s.want_on(t(9, 0), true, Some(57.0), false),
            "band: stays off"
        );
        assert!(s.want_on(t(9, 0), true, Some(57.0), true), "band: stays on");
        assert!(!s.want_on(t(9, 0), true, Some(60.0), true));
        assert!(
            !s.want_on(t(9, 0), true, None, true),
            "no fresh reading: off"
        );
        // Night has its own target.
        assert!(
            !s.want_on(t(23, 0), false, Some(55.0), true),
            "over night target"
        );
        assert!(s.want_on(t(23, 0), false, Some(45.9), false));
    }

    #[test]
    fn modes_on_and_off_ignore_everything_else() {
        let mut s = sched(&[("08:00", 60)]);
        s.mode = "on".into();
        assert!(s.want_on(t(3, 0), true, None, false));
        assert_eq!(s.next_change(t(3, 0)), None);
        s.mode = "off".into();
        assert!(!s.want_on(t(8, 30), true, Some(10.0), true));
    }

    #[test]
    fn next_change_is_the_next_edge() {
        let s = sched(&[("08:00", 150)]);
        assert_eq!(s.next_change(t(7, 0)).as_deref(), Some("08:00"));
        assert_eq!(s.next_change(t(9, 0)).as_deref(), Some("10:30"));
        assert_eq!(s.next_change(t(11, 0)).as_deref(), Some("08:00"));
        assert_eq!(sched(&[]).next_change(t(11, 0)), None);
    }

    #[test]
    fn patch_validates_and_sorts_periods() {
        let cur = Settings::default();
        let ok = apply_patch(
            &cur,
            &json!({"mode":"schedule","periods":[
                {"start":"14:00","minutes":30},{"start":"10:00","minutes":10}]}),
        )
        .unwrap();
        assert_eq!(ok.periods[0].start, "10:00");
        assert_eq!(ok.plug_url, DEFAULT_PLUG_URL);
        let max: Vec<Value> = (0..MAX_PERIODS)
            .map(|i| json!({"start": format!("{i:02}:00"), "minutes": 10}))
            .collect();
        assert!(apply_patch(&cur, &json!({"periods": max})).is_ok());
        assert!(apply_patch(&cur, &json!({"mode":"sometimes"})).is_err());
        assert!(apply_patch(&cur, &json!({"periods":[{"start":"25:00","minutes":10}]})).is_err());
        assert!(apply_patch(&cur, &json!({"periods":[{"start":"08:00","minutes":0}]})).is_err());
        assert!(apply_patch(&cur, &json!({"target_rh_day": 99})).is_err());
        assert!(apply_patch(&cur, &json!({"target_rh_night": 10})).is_err());
        assert!(apply_patch(&cur, &json!({"target_rh_night": 45})).is_ok());
        assert!(apply_patch(&cur, &json!({"colour":"blue"})).is_err());
    }

    #[test]
    fn settings_round_trip_through_the_db() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        assert_eq!(load(&conn), Settings::default());
        let s = sched(&[("08:00", 30)]);
        save(&conn, &s).unwrap();
        assert_eq!(load(&conn), s);
    }

    #[test]
    fn intervals_from_samples_split_on_and_misting_and_close_at_gaps() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        let add = |ts: i64, on: bool, w: f64| {
            conn.execute(
                "INSERT INTO humidifier_samples (ts, output, apower) VALUES (?1, ?2, ?3)",
                params![ts, on, w],
            )
            .unwrap();
        };
        add(0, false, 0.0);
        add(60, true, 2.4); // on, idle
        add(120, true, 290.0); // misting
        add(180, true, 290.0);
        add(240, false, 0.0);
        add(300, true, 290.0);
        add(2000, true, 290.0); // after a gap: orchidd was down
        assert_eq!(
            intervals(&conn, 0, 3000, false),
            vec![(60, 240), (300, 360), (2000, 2060)]
        );
        assert_eq!(
            intervals(&conn, 0, 3000, true),
            vec![(120, 240), (300, 360), (2000, 2060)]
        );
    }

    #[test]
    fn tank_estimate_counts_misting_since_the_refill() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        let mut s = sched(&[("14:00", 30)]);
        assert_eq!(tank(&conn, &s, 10_000), None, "no refill recorded yet");
        record_refill(&conn, 0).unwrap();
        // Two hours misting, minute samples.
        for m in 0..=120 {
            conn.execute(
                "INSERT INTO humidifier_samples (ts, output, apower) VALUES (?1, 1, 300.0)",
                [m * 60],
            )
            .unwrap();
        }
        let t = tank(&conn, &s, 7300).unwrap();
        assert_eq!(t.misted_h, 2.0);
        assert_eq!(t.pct, 95.0, "2 of 40 h used");
        assert_eq!(t.hours_left, 38.0);
        assert_eq!(t.daily_h, Some(0.5), "30 min a day on the schedule");
        assert_eq!(t.days_left, Some(76.0));
        s.mode = "off".into();
        assert_eq!(tank(&conn, &s, 7300).unwrap().days_left, None);
        s.mode = "on".into();
        let t = tank(&conn, &s, 7300).unwrap();
        assert!(t.days_left.unwrap() < 2.0, "misting all the time: {t:?}");
        // A refill starts the count again.
        record_refill(&conn, 7300).unwrap();
        assert_eq!(tank(&conn, &s, 7300).unwrap().pct, 100.0);
    }

    // -- controller ----------------------------------------------------------

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<FakeState>>);
    #[derive(Default)]
    struct FakeState {
        output: bool,
        uptime: i64,
        sets: Vec<bool>,
    }

    impl Switch for Fake {
        async fn read(&self, _: &str) -> Result<Reading, String> {
            let s = self.0.lock().unwrap();
            Ok(Reading {
                output: s.output,
                apower: Some(if s.output { 290.0 } else { 0.0 }),
                uptime: Some(s.uptime),
            })
        }
        async fn set(&self, _: &str, on: bool) -> Result<(), String> {
            let mut s = self.0.lock().unwrap();
            s.output = on;
            s.sets.push(on);
            Ok(())
        }
    }

    /// 2026-12-12 at hh:mm Denver, as unix seconds.
    fn denver(h: u32, m: u32) -> i64 {
        chrono_tz::America::Denver
            .with_ymd_and_hms(2026, 12, 12, h, m, 0)
            .unwrap()
            .timestamp()
    }

    fn rig(s: Settings) -> (Fake, Controller<Fake>, Arc<Mutex<Status>>) {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(crate::blu::BLU_SCHEMA).unwrap();
        crate::thermostat::init_schema(&conn).unwrap();
        save(&conn, &s).unwrap();
        let fake = Fake::default();
        fake.0.lock().unwrap().uptime = 100;
        let status = Arc::new(Mutex::new(Status::default()));
        let c = Controller::new(fake.clone(), Arc::new(Mutex::new(conn)), status.clone());
        (fake, c, status)
    }

    fn sets(f: &Fake) -> Vec<bool> {
        f.0.lock().unwrap().sets.clone()
    }

    #[tokio::test]
    async fn switches_at_the_edges_and_reports() {
        let (fake, mut c, status) = rig(sched(&[("08:00", 120)]));
        c.step(denver(7, 0)).await;
        assert!(sets(&fake).is_empty(), "already off");
        c.step(denver(8, 0)).await;
        assert_eq!(sets(&fake), vec![true]);
        let st = status.lock().unwrap().clone();
        assert_eq!(st.on, Some(true));
        assert_eq!(st.running, None, "unknown until the next reading");
        assert_eq!(st.next_change.as_deref(), Some("10:00"));
        c.step(denver(8, 1)).await;
        assert_eq!(status.lock().unwrap().running, Some(true));
        c.step(denver(10, 0)).await;
        assert_eq!(sets(&fake), vec![true, false]);
    }

    #[tokio::test]
    async fn a_button_press_holds_until_the_next_edge() {
        let (fake, mut c, _) = rig(sched(&[("08:00", 120)]));
        c.step(denver(8, 0)).await;
        fake.0.lock().unwrap().output = false; // someone pressed the button
        c.step(denver(8, 1)).await;
        c.step(denver(9, 0)).await;
        assert_eq!(sets(&fake), vec![true]);
        c.step(denver(10, 0)).await;
        assert_eq!(sets(&fake), vec![true], "already off at 10:00");
    }

    #[tokio::test]
    async fn a_plug_restart_mid_period_turns_it_back_on() {
        let (fake, mut c, _) = rig(sched(&[("08:00", 120)]));
        c.step(denver(8, 0)).await;
        {
            let mut s = fake.0.lock().unwrap();
            s.output = false; // power cut: the plug comes back off
            s.uptime = 5;
        }
        c.step(denver(8, 30)).await;
        assert_eq!(sets(&fake), vec![true, true]);
    }

    #[tokio::test]
    async fn a_settings_change_is_enforced_at_once() {
        let (fake, mut c, _) = rig(sched(&[("08:00", 120)]));
        c.step(denver(12, 0)).await;
        save(&c.db.lock().unwrap(), &sched(&[("11:00", 120)])).unwrap();
        c.force();
        c.step(denver(12, 1)).await;
        assert_eq!(sets(&fake), vec![true]);
    }

    #[tokio::test]
    async fn humidity_mode_follows_the_blu_sensor() {
        let s = Settings {
            mode: "humidity".into(),
            ..Default::default()
        };
        let (fake, mut c, status) = rig(s);
        let reading = |c: &Controller<Fake>, ts: i64, rh: f64| {
            c.db.lock()
                .unwrap()
                .execute(
                    "INSERT INTO blu_readings (ts, temp_c, humidity) VALUES (?1, 20.0, ?2)",
                    params![ts, rh],
                )
                .unwrap();
        };
        reading(&c, denver(9, 0), 50.0);
        c.step(denver(9, 1)).await;
        assert_eq!(sets(&fake), vec![true]);
        assert_eq!(status.lock().unwrap().humidity, Some(50.0));
        reading(&c, denver(9, 30), 58.5);
        c.step(denver(9, 31)).await;
        assert_eq!(sets(&fake), vec![true], "inside the band: stays on");
        reading(&c, denver(10, 0), 60.2);
        c.step(denver(10, 1)).await;
        assert_eq!(sets(&fake), vec![true, false]);
        reading(&c, denver(10, 30), 50.0);
        c.step(denver(10, 31)).await;
        assert_eq!(sets(&fake), vec![true, false, true]);
        c.step(denver(10, 30) + HUMIDITY_STALE_SECS + 60).await;
        assert_eq!(sets(&fake), vec![true, false, true, false], "stale: off");
    }
}

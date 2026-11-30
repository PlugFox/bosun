//! An Android device's readings over adb (#11 B): the one command per sample and its parser.
//!
//! A device declared with `[resource.<name>.adb]` is sampled by its serial while an item holds
//! it, or after its release while it is hot ([`crate::devices`]). Each sample is one
//! `adb -s <serial> shell <SCRIPT>`: one `adb` start and one remote shell, whose script prints every metric in
//! sections after an `@@<name>` line. One call, not one per metric, because each `adb` start
//! costs host CPU and each remote shell keeps the device awake a little longer, and that cost
//! is part of #11's acceptance (under 0.5 % of a core; an unheld cool phone is never woken).
//!
//! [`read`] turns the answer into a [`Reading`]: the device's [`Metrics`], each `None` when the
//! device does not give it (never 0), or [`Reading::Lost`] with what adb said when the device
//! did not answer to the end (unplugged, offline, unauthorized, timed out). [`Adb`] is the
//! blocking call behind a trait, as [`crate::executor::GhForge`] is: [`SystemAdb`] runs the
//! real `adb`, which no test does; the tests read synthetic answers of `fixtures/adb/`.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};

use crate::executor::{ForgeError, output_within};

/// The remote shell's script, one argument of `adb shell`: every metric of a sample, each
/// section after its `@@<name>` line. Zones print their type and value, never their path.
pub(crate) const SCRIPT: &str = "echo @@thermalservice; dumpsys thermalservice 2>&1 | head -n 40; \
echo @@zones; for z in /sys/class/thermal/thermal_zone*; do echo \"$(cat $z/type 2>/dev/null) \
$(cat $z/temp 2>/dev/null)\"; done; echo @@cpufreq; cat \
/sys/devices/system/cpu/cpu*/cpufreq/scaling_cur_freq 2>/dev/null; echo @@meminfo; grep -E \
'^(MemTotal|MemAvailable):' /proc/meminfo; echo @@battery; dumpsys battery";

/// The most zones a reading keeps.
const ZONE_CAP: usize = 64;

/// The longest zone type kept, in characters.
const ZONE_TYPE_CAP: usize = 64;

/// The longest [`Reading::Lost`] detail, in characters.
const DETAIL_CAP: usize = 200;

/// The coldest and the hottest plausible zone, °C: a value outside is a disabled sensor.
const ZONE_RANGE_C: std::ops::RangeInclusive<f64> = -40.0..=150.0;

/// The arguments of `adb` for one sample of the device `serial`.
pub(crate) fn args(serial: &str) -> Vec<String> {
    vec![
        "-s".to_owned(),
        serial.to_owned(),
        "shell".to_owned(),
        SCRIPT.to_owned(),
    ]
}

/// What one `adb` call answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Answer {
    /// Its exit status; `None` when it timed out or could not start (`stderr` says which).
    pub(crate) status: Option<i32>,
    /// Its standard output.
    pub(crate) stdout: String,
    /// Its standard error.
    pub(crate) stderr: String,
    /// The call's wall time, in milliseconds: the sampling's own cost.
    pub(crate) took_ms: u64,
}

/// One `adb shell` call to a device. Blocking, like [`crate::executor::GhForge`]: the sampler
/// calls it in `spawn_blocking`.
pub(crate) trait Adb: Send + Sync + fmt::Debug {
    /// Runs [`SCRIPT`] on the device `serial`, at most `timeout`.
    fn shell(&self, serial: &str, timeout: Duration) -> Answer;
}

/// The real `adb`, from `PATH`. No test runs it.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SystemAdb;

impl Adb for SystemAdb {
    fn shell(&self, serial: &str, timeout: Duration) -> Answer {
        let started = Instant::now();
        let mut command = crate::child::command("adb");
        command.args(args(serial));
        let result = output_within(&mut command, timeout, "adb");
        let took_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match result {
            Ok(output) => Answer {
                status: output.status.code(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                took_ms,
            },
            Err(ForgeError::Refused(error)) => Answer {
                status: None,
                stdout: String::new(),
                stderr: format!(
                    "cannot start: {}",
                    error.strip_prefix("cannot run adb: ").unwrap_or(&error)
                ),
                took_ms,
            },
            Err(ForgeError::Unreachable(error)) => Answer {
                status: None,
                stdout: String::new(),
                stderr: if started.elapsed() >= timeout {
                    format!("timeout after {}s", timeout.as_secs())
                } else {
                    error
                },
                took_ms,
            },
        }
    }
}

/// A test double: the answers queued per serial, given in order, and the calls recorded. A
/// serial with nothing queued answers as a device that is not attached.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct FakeAdb {
    answers: std::sync::Mutex<BTreeMap<String, std::collections::VecDeque<Answer>>>,
    calls: std::sync::Mutex<Vec<(String, Duration)>>,
}

#[cfg(test)]
impl FakeAdb {
    /// Queues `answer` for the next call to `serial`.
    pub(crate) fn queue(&self, serial: &str, answer: Answer) {
        self.answers
            .lock()
            .unwrap()
            .entry(serial.to_owned())
            .or_default()
            .push_back(answer);
    }

    /// The calls so far: the serial and the timeout of each.
    pub(crate) fn calls(&self) -> Vec<(String, Duration)> {
        self.calls.lock().unwrap().clone()
    }
}

#[cfg(test)]
impl Adb for FakeAdb {
    fn shell(&self, serial: &str, timeout: Duration) -> Answer {
        self.calls
            .lock()
            .unwrap()
            .push((serial.to_owned(), timeout));
        let queued = self
            .answers
            .lock()
            .unwrap()
            .get_mut(serial)
            .and_then(std::collections::VecDeque::pop_front);
        queued.unwrap_or_else(|| Answer {
            status: Some(1),
            stdout: String::new(),
            stderr: format!("error: device '{serial}' not found"),
            took_ms: 0,
        })
    }
}

/// A device's readings, each `None` when the device does not give it: unavailable, never 0.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Metrics {
    /// The thermal service's status, 0 (none) to 6 (shutdown): `Thermal Status:` of `dumpsys
    /// thermalservice`. `None` on an older Android without the service.
    pub(crate) thermal_status: Option<u8>,
    /// The thermal zones by type, °C: `type` and `temp` of each zone of the kernel's thermal
    /// class, millidegrees (or whole degrees on some kernels) read as degrees. A disabled
    /// sensor (no value, or one outside -40 to 150 °C) is left out.
    pub(crate) zones: BTreeMap<String, f64>,
    /// The hottest of [`Metrics::zones`], °C.
    pub(crate) zone_max_c: Option<f64>,
    /// The highest current CPU frequency over the cores, kHz: `scaling_cur_freq` of cpufreq.
    pub(crate) cpu_khz_max: Option<u64>,
    /// `MemTotal` of `/proc/meminfo`, kB.
    pub(crate) mem_total_kb: Option<u64>,
    /// `MemAvailable` of `/proc/meminfo`, kB; `None` on an older kernel.
    pub(crate) mem_available_kb: Option<u64>,
    /// The battery's temperature, °C: `temperature:` of `dumpsys battery`, tenths of a degree.
    pub(crate) battery_c: Option<f64>,
    /// The battery's level, 0 to 100 percent: `level:` of `dumpsys battery`.
    pub(crate) battery_level: Option<u8>,
}

/// One sample's reading.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Reading {
    /// The device answered to the end.
    Device(Metrics),
    /// It did not: what adb said (at most 200 characters).
    Lost(String),
}

/// Reads `answer`. It is a [`Reading::Device`] only when its output has the `@@battery` line,
/// the last section, whatever the exit status: the device answered to the end. Otherwise it is
/// [`Reading::Lost`] with adb's last `error:` line of stderr (else its last non-empty line),
/// or the exit status when stderr is empty.
pub(crate) fn read(answer: &Answer) -> Reading {
    let sections = sections(&answer.stdout);
    // Mutant (`mutant_adb_lost_as_reading`): an answer without its battery section is a
    // reading of what it has.
    if !sections.contains_key("battery") && !bosun_mutant::mutant!("mutant_adb_lost_as_reading") {
        return Reading::Lost(lost_detail(answer));
    }
    let section = |name: &str| sections.get(name).map_or(&[][..], Vec::as_slice);
    let zones = zones(section("zones"));
    let zone_max_c = zones.values().copied().reduce(f64::max);
    let meminfo = section("meminfo");
    let battery = section("battery");
    Reading::Device(Metrics {
        thermal_status: section("thermalservice")
            .iter()
            .find_map(|line| line.strip_prefix("Thermal Status:"))
            .and_then(|n| n.trim().parse::<u8>().ok())
            .filter(|n| *n <= 6),
        zones,
        zone_max_c,
        cpu_khz_max: section("cpufreq")
            .iter()
            .filter_map(|line| line.parse::<u64>().ok())
            .max(),
        mem_total_kb: kilobytes(meminfo, "MemTotal:"),
        mem_available_kb: kilobytes(meminfo, "MemAvailable:"),
        battery_c: value(battery, "temperature:")
            .and_then(|t| t.parse::<f64>().ok())
            .filter(|t| t.is_finite())
            .map(battery_degrees),
        battery_level: value(battery, "level:")
            .and_then(|n| n.parse::<u8>().ok())
            .filter(|n| *n <= 100),
    })
}

/// The output's sections by name: the trimmed lines after each `@@<name>` line up to the next.
fn sections(stdout: &str) -> BTreeMap<&str, Vec<&str>> {
    let mut sections: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut current = None;
    for line in stdout.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix("@@") {
            sections.entry(name).or_default();
            current = Some(name);
        } else if let Some(name) = current {
            sections.entry(name).or_default().push(line);
        }
    }
    sections
}

/// What a lost answer says: stderr's last line that is adb's own error (`error: ...`), else
/// its last non-empty line (adb's hints, such as an unauthorized device's, follow the error),
/// else its exit status.
fn lost_detail(answer: &Answer) -> String {
    let lines = || answer.stderr.lines().map(str::trim);
    // Mutant (`mutant_adb_detail_last_line`): the last non-empty line, a hint, names it.
    let error = lines()
        .rfind(|line| line.starts_with("error:"))
        .filter(|_| !bosun_mutant::mutant!("mutant_adb_detail_last_line"));
    let detail = error
        .or_else(|| lines().rfind(|line| !line.is_empty()))
        .map_or_else(
            || match answer.status {
                Some(code) => format!("exit {code}: the answer has no battery section"),
                None => "no answer: the answer has no battery section".to_owned(),
            },
            str::to_owned,
        );
    detail.chars().take(DETAIL_CAP).collect()
}

/// The zones of the `zones` section, `<type> <value>` a line, in °C.
fn zones(lines: &[&str]) -> BTreeMap<String, f64> {
    let mut zones: BTreeMap<String, f64> = BTreeMap::new();
    for line in lines {
        let Some((kind, raw)) = line.rsplit_once(' ') else {
            continue;
        };
        let Ok(raw) = raw.trim().parse::<f64>() else {
            continue;
        };
        let celsius = zone_degrees(raw);
        if !ZONE_RANGE_C.contains(&celsius) {
            continue;
        }
        let kind: String = kind.trim().chars().take(ZONE_TYPE_CAP).collect();
        if let Some(kept) = zones.get_mut(&kind) {
            *kept = kept.max(celsius);
        } else if zones.len() < ZONE_CAP {
            zones.insert(kind, celsius);
        }
    }
    zones
}

/// A zone's value in °C: millidegrees when its magnitude is at least 1000, else whole degrees
/// (some kernels).
fn zone_degrees(raw: f64) -> f64 {
    // Mutant (`mutant_adb_zone_millidegrees`): the value is never divided by 1000.
    if raw.abs() >= 1000.0 && !bosun_mutant::mutant!("mutant_adb_zone_millidegrees") {
        raw / 1000.0
    } else {
        raw
    }
}

/// The battery's `temperature:` in °C: it is tenths of a degree.
fn battery_degrees(tenths: f64) -> f64 {
    // Mutant (`mutant_adb_battery_tenths_unread`): it is read as whole degrees.
    if bosun_mutant::mutant!("mutant_adb_battery_tenths_unread") {
        tenths
    } else {
        tenths / 10.0
    }
}

/// The text after `key` of the first line that starts with it, trimmed.
fn value<'l>(lines: &[&'l str], key: &str) -> Option<&'l str> {
    lines
        .iter()
        .find_map(|line| line.strip_prefix(key))
        .map(str::trim)
}

/// `<key> <n> kB` of the `meminfo` section: `n`.
fn kilobytes(lines: &[&str], key: &str) -> Option<u64> {
    let text = value(lines, key)?;
    text.strip_suffix("kB").unwrap_or(text).trim().parse().ok()
}

#[cfg(test)]
mod tests;

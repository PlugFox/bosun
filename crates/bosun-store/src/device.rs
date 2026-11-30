//! The samples of Android devices (#11 B, stage 5), since migration 0032: one row per sample of
//! a device an item of this identity held, taken over adb. [`crate::Write::DeviceSample`]
//! stores one, [`crate::Write::PruneDeviceSamples`] deletes those older than the retention
//! (`[retention] device_samples`), and [`Reader::device_samples`] reads a resource's samples
//! from a time on, in time order, for the time axis the sessions are drawn on (#9).

use std::collections::BTreeMap;

use sqlx::sqlite::SqliteConnection;

use crate::error::{Error, from_db, to_db};
use crate::read::Reader;

/// Whether the device answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    /// It answered to the end: the metrics are what it gave.
    Device,
    /// It did not (unplugged, offline, unauthorized, timed out): no metrics, and
    /// [`DeviceSample::detail`] says what adb said.
    Lost,
}

impl DeviceState {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Device => "device",
            Self::Lost => "lost",
        }
    }

    fn parse(s: &str) -> Result<Self, Error> {
        match s {
            "device" => Ok(Self::Device),
            "lost" => Ok(Self::Lost),
            other => Err(Error::Corrupt(format!("device sample state {other:?}"))),
        }
    }
}

/// One sample of a device: the write and the row read. A metric the device did not give is
/// `None` (unavailable), never 0; a lost sample has none.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceSample {
    /// The `[resource.<name>]` the device is declared as.
    pub resource: String,
    /// Its adb serial, as configured.
    pub serial: String,
    /// The item that held it when the sample was taken.
    pub item_key: String,
    /// When the sample was taken.
    pub ts_ms: i64,
    /// The adb call's wall time: the sampling's own cost (#11 B).
    pub took_ms: u64,
    /// Whether the device answered.
    pub state: DeviceState,
    /// What a lost sample's adb said; `None` for an answer.
    pub detail: Option<String>,
    /// The thermal service's status, 0 (none) to 6 (shutdown).
    pub thermal_status: Option<u8>,
    /// The hottest thermal zone, °C.
    pub zone_max_c: Option<f64>,
    /// The thermal zones, by type, °C; empty when the device gave none.
    pub zones: BTreeMap<String, f64>,
    /// The highest current CPU frequency, kHz.
    pub cpu_khz_max: Option<u64>,
    /// `MemTotal`, kB.
    pub mem_total_kb: Option<u64>,
    /// `MemAvailable`, kB.
    pub mem_available_kb: Option<u64>,
    /// The battery's temperature, °C.
    pub battery_c: Option<f64>,
    /// The battery's level, 0 to 100 percent.
    pub battery_level: Option<u8>,
}

/// Stores `sample`; its zones as a JSON object, `NULL` when there are none.
pub(crate) async fn store(conn: &mut SqliteConnection, sample: &DeviceSample) -> Result<(), Error> {
    let took_ms = to_db(sample.took_ms, "device sample took_ms")?;
    let state = sample.state.as_str();
    let zones = if sample.zones.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&sample.zones).map_err(|e| Error::Refused(e.to_string()))?)
    };
    let thermal_status = sample.thermal_status.map(i64::from);
    let cpu_khz_max = sample
        .cpu_khz_max
        .map(|v| to_db(v, "device sample cpu_khz_max"))
        .transpose()?;
    let mem_total_kb = sample
        .mem_total_kb
        .map(|v| to_db(v, "device sample mem_total_kb"))
        .transpose()?;
    let mem_available_kb = sample
        .mem_available_kb
        .map(|v| to_db(v, "device sample mem_available_kb"))
        .transpose()?;
    let battery_level = sample.battery_level.map(i64::from);
    sqlx::query!(
        "INSERT INTO device_sample (resource, serial, item_key, ts_ms, took_ms, state, detail,
             thermal_status, zone_max_c, zones, cpu_khz_max, mem_total_kb, mem_available_kb,
             battery_c, battery_level)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        sample.resource,
        sample.serial,
        sample.item_key,
        sample.ts_ms,
        took_ms,
        state,
        sample.detail,
        thermal_status,
        sample.zone_max_c,
        zones,
        cpu_khz_max,
        mem_total_kb,
        mem_available_kb,
        sample.battery_c,
        battery_level,
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Deletes the samples taken before `before_ms`: the retention's prune.
pub(crate) async fn prune(conn: &mut SqliteConnection, before_ms: i64) -> Result<(), Error> {
    // Mutant (`mutant_store_device_samples_kept`): the prune deletes nothing.
    if bosun_mutant::mutant!("mutant_store_device_samples_kept") {
        return Ok(());
    }
    sqlx::query!("DELETE FROM device_sample WHERE ts_ms < ?", before_ms)
        .execute(conn)
        .await?;
    Ok(())
}

/// A stored small whole number (a status, a level) back as a `u8`.
fn small(value: Option<i64>, what: &'static str) -> Result<Option<u8>, Error> {
    value
        .map(|v| u8::try_from(v).map_err(|_| Error::Corrupt(format!("{what} is {v}"))))
        .transpose()
}

/// A stored count back as a `u64`.
fn count(value: Option<i64>, what: &'static str) -> Result<Option<u64>, Error> {
    value.map(|v| from_db(v, what)).transpose()
}

impl Reader {
    /// The samples of `resource` taken at or after `from_ms`, by time, then in the order they
    /// were stored.
    ///
    /// # Errors
    ///
    /// A database error, or a stored value that does not read back.
    pub async fn device_samples(
        &self,
        resource: &str,
        from_ms: i64,
    ) -> Result<Vec<DeviceSample>, Error> {
        let rows = sqlx::query!(
            "SELECT resource, serial, item_key, ts_ms, took_ms, state, detail, thermal_status,
                    zone_max_c, zones, cpu_khz_max, mem_total_kb, mem_available_kb, battery_c,
                    battery_level
             FROM device_sample
             WHERE resource = ? AND ts_ms >= ?
             ORDER BY ts_ms, id",
            resource,
            from_ms,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let zones = match row.zones {
                    Some(text) => serde_json::from_str(&text)
                        .map_err(|e| Error::Corrupt(format!("device sample zones: {e}")))?,
                    None => BTreeMap::new(),
                };
                Ok(DeviceSample {
                    resource: row.resource,
                    serial: row.serial,
                    item_key: row.item_key,
                    ts_ms: row.ts_ms,
                    took_ms: from_db(row.took_ms, "device sample took_ms")?,
                    state: DeviceState::parse(&row.state)?,
                    detail: row.detail,
                    thermal_status: small(row.thermal_status, "device sample thermal_status")?,
                    zone_max_c: row.zone_max_c,
                    zones,
                    cpu_khz_max: count(row.cpu_khz_max, "device sample cpu_khz_max")?,
                    mem_total_kb: count(row.mem_total_kb, "device sample mem_total_kb")?,
                    mem_available_kb: count(
                        row.mem_available_kb,
                        "device sample mem_available_kb",
                    )?,
                    battery_c: row.battery_c,
                    battery_level: small(row.battery_level, "device sample battery_level")?,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;

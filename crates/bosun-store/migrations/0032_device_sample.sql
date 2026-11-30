-- The samples of Android devices (#11 B, stage 5): one row per sample of a device an item of
-- this identity held, taken over adb by the device's serial. Samples of a device nobody holds
-- are not taken, so sampling never keeps an idle phone awake. One database per identity (#2):
-- a machine-scope device held by two identities in turn has its samples in both databases,
-- each for the spans its own item held it.
--
-- A sample is `device` (the device answered to the end) or `lost` (it did not: unplugged,
-- offline, unauthorized or timed out), with what adb said in `detail`. A metric the device
-- does not give is `NULL` (unavailable), never 0; a lost sample has no metrics. The retention
-- is `[retention] device_samples` (default 7 days): the daemon deletes the older rows. Raw
-- samples are large; rollups come when a measured query needs them (#3).
CREATE TABLE device_sample (
    id INTEGER PRIMARY KEY,
    resource TEXT NOT NULL,          -- the `[resource.<name>]` the device is declared as
    serial TEXT NOT NULL,            -- its adb serial, as configured
    item_key TEXT NOT NULL,          -- the item that held it when the sample was taken
    ts_ms INTEGER NOT NULL,          -- when the sample was taken
    took_ms INTEGER NOT NULL,        -- the adb call's wall time: the sampling's own cost
    state TEXT NOT NULL CHECK (state IN ('device', 'lost')),
    detail TEXT,                     -- what a lost sample's adb said; `NULL` for `device`
    thermal_status INTEGER,          -- the thermal service's status, 0 (none) to 6 (shutdown)
    zone_max_c REAL,                 -- the hottest thermal zone, °C
    zones TEXT,                      -- a JSON object of zone type to °C
    cpu_khz_max INTEGER,             -- the highest current CPU frequency, kHz
    mem_total_kb INTEGER,            -- `MemTotal` of `/proc/meminfo`, kB
    mem_available_kb INTEGER,        -- `MemAvailable`, kB
    battery_c REAL,                  -- the battery's temperature, °C
    battery_level INTEGER            -- the battery's level, 0 to 100 percent
) STRICT;

-- The retention's prune and the time-axis reads go by time.
CREATE INDEX device_sample_ts ON device_sample (ts_ms);

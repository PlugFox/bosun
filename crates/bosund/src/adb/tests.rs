use std::path::Path;

use super::*;

/// The answer `fixtures/adb/<name>` as stdout, with `status` and no stderr.
fn fixture(name: &str, status: Option<i32>) -> Answer {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/adb")
        .join(name);
    Answer {
        status,
        stdout: std::fs::read_to_string(&path).unwrap(),
        stderr: String::new(),
        took_ms: 120,
    }
}

fn metrics(reading: Reading) -> Metrics {
    match reading {
        Reading::Device(metrics) => metrics,
        Reading::Lost(detail) => panic!("lost: {detail}"),
    }
}

/// #11 B: every section of a full answer is read, zones in millidegrees
/// (`mutant_adb_zone_millidegrees`: never divided) and the battery in tenths of a degree
/// (`mutant_adb_battery_tenths_unread`: whole degrees); a disabled zone and one without a
/// value are left out.
#[test]
fn a_full_answer_reads_every_metric() {
    let read = metrics(read(&fixture("sample.txt", Some(0))));
    assert_eq!(
        read,
        Metrics {
            thermal_status: Some(1),
            zones: BTreeMap::from([
                ("battery".to_owned(), 36.1),
                ("cpu-0".to_owned(), 41.0),
                ("cpu-1".to_owned(), 43.5),
                ("skin".to_owned(), 38.2),
            ]),
            zone_max_c: Some(43.5),
            cpu_khz_max: Some(1_804_800),
            mem_total_kb: Some(7_682_344),
            mem_available_kb: Some(3_021_444),
            battery_c: Some(36.1),
            battery_level: Some(82),
        }
    );
}

/// #11 B: what an older device does not give is unavailable, not 0; zones in whole degrees are
/// read as such.
#[test]
fn an_older_device_reads_what_it_has_and_leaves_the_rest_unavailable() {
    let read = metrics(read(&fixture("sample-old.txt", Some(0))));
    assert_eq!(
        read,
        Metrics {
            thermal_status: None,
            zones: BTreeMap::from([("battery".to_owned(), 36.0), ("cpu".to_owned(), 44.0)]),
            zone_max_c: Some(44.0),
            cpu_khz_max: Some(1_689_600),
            mem_total_kb: Some(2_843_664),
            mem_available_kb: None,
            battery_c: Some(40.2),
            battery_level: Some(15),
        }
    );
}

/// #11 B: an answer without its battery section is lost, with stderr's last line or the exit
/// status (`mutant_adb_lost_as_reading`: a reading of what it has); a full answer is a reading
/// whatever the exit status.
#[test]
fn a_device_that_does_not_answer_is_lost_with_what_adb_said() {
    let not_found = Answer {
        status: Some(1),
        stdout: String::new(),
        stderr: "error: device 'FIXTURE0001' not found\n".to_owned(),
        took_ms: 30,
    };
    assert_eq!(
        read(&not_found),
        Reading::Lost("error: device 'FIXTURE0001' not found".to_owned())
    );
    let timeout = Answer {
        status: None,
        stdout: String::new(),
        stderr: "timeout after 10s".to_owned(),
        took_ms: 10_000,
    };
    assert_eq!(
        read(&timeout),
        Reading::Lost("timeout after 10s".to_owned())
    );
    assert_eq!(
        read(&fixture("sample-cut.txt", Some(0))),
        Reading::Lost("exit 0: the answer has no battery section".to_owned())
    );
    let long = Answer {
        stderr: "x".repeat(300),
        ..not_found
    };
    assert_eq!(read(&long), Reading::Lost("x".repeat(200)));
    assert!(matches!(
        read(&fixture("sample.txt", Some(1))),
        Reading::Device(_)
    ));
}

/// #11 B: adb follows an unauthorized device's error with hints; the error names the loss,
/// with LF or CRLF line ends. `mutant_adb_detail_last_line` names it by the last hint.
#[test]
fn an_unauthorized_device_is_named_by_adbs_error_line_not_its_hint() {
    let lines = [
        "error: device unauthorized.",
        "This adb server's $ADB_VENDOR_KEYS is not set",
        "Try 'adb kill-server' if that seems wrong.",
        "Otherwise check for a confirmation dialog on your device.",
    ];
    for end in ["\n", "\r\n"] {
        let unauthorized = Answer {
            status: Some(1),
            stdout: String::new(),
            stderr: format!("{}{end}", lines.join(end)),
            took_ms: 20,
        };
        assert_eq!(
            read(&unauthorized),
            Reading::Lost("error: device unauthorized.".to_owned()),
            "line end {end:?}"
        );
    }
}

/// #11 B: one `adb -s <serial> shell <script>`, the script one argument with each section once.
#[test]
fn the_shell_command_names_the_serial_and_one_script() {
    assert_eq!(args("FIXTURE0001"), ["-s", "FIXTURE0001", "shell", SCRIPT]);
    assert_eq!(
        SCRIPT,
        "echo @@thermalservice; dumpsys thermalservice 2>&1 | head -n 40; echo @@zones; for z in \
         /sys/class/thermal/thermal_zone*; do echo \"$(cat $z/type 2>/dev/null) $(cat $z/temp \
         2>/dev/null)\"; done; echo @@cpufreq; cat \
         /sys/devices/system/cpu/cpu*/cpufreq/scaling_cur_freq 2>/dev/null; echo @@meminfo; grep \
         -E '^(MemTotal|MemAvailable):' /proc/meminfo; echo @@battery; dumpsys battery"
    );
    for section in ["thermalservice", "zones", "cpufreq", "meminfo", "battery"] {
        assert_eq!(
            SCRIPT.matches(&format!("@@{section}")).count(),
            1,
            "{section}"
        );
    }
}

/// The double gives the answers queued for a serial in order, then a device not found, and
/// records each call.
#[test]
fn the_fake_answers_in_order_and_records_its_calls() {
    let adb = FakeAdb::default();
    adb.queue("FIXTURE0001", fixture("sample.txt", Some(0)));
    let timeout = Duration::from_secs(10);
    assert!(matches!(
        read(&adb.shell("FIXTURE0001", timeout)),
        Reading::Device(_)
    ));
    assert_eq!(
        read(&adb.shell("FIXTURE0001", timeout)),
        Reading::Lost("error: device 'FIXTURE0001' not found".to_owned())
    );
    assert_eq!(
        adb.calls(),
        [
            ("FIXTURE0001".to_owned(), timeout),
            ("FIXTURE0001".to_owned(), timeout)
        ]
    );
}

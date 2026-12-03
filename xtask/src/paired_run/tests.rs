use super::*;

const BASELINE_1: &str = include_str!("../../fixtures/paired-run/baseline-1.json");
const BASELINE_2: &str = include_str!("../../fixtures/paired-run/baseline-2.json");
const TRIAL: &str = include_str!("../../fixtures/paired-run/trial.json");

fn arm(text: &str) -> Arm {
    serde_json::from_str(text).unwrap()
}

#[test]
fn paired_run_baseline_rejects_mismatched_arms() {
    let changes: [fn(&mut Covariates); 6] = [
        |c| c.base = "other-base".into(),
        |c| c.provider = "other-provider".into(),
        |c| c.model = "other-model".into(),
        |c| c.effort = "high".into(),
        |c| c.reference_model = "other-reference".into(),
        |c| c.controls.clear(),
    ];
    for change in changes {
        let mut other = arm(BASELINE_2);
        change(&mut other.fixed);
        assert_eq!(
            compare(Comparison::Repeat, arm(BASELINE_1), other).unwrap_err(),
            "arms differ in fixed covariates"
        );
    }
    let changes: [fn(&mut Vec<Card>); 3] = [
        |cards| cards[0].id = "other-card".into(),
        |cards| cards[0].shape = "other-shape".into(),
        |cards| cards.truncate(1),
    ];
    for change in changes {
        let mut other = arm(TRIAL);
        change(&mut other.cards);
        assert_eq!(
            compare(Comparison::Trial, arm(BASELINE_1), other).unwrap_err(),
            "arms differ in card IDs or shapes"
        );
    }
}

fn near(actual: &Value, expected: f64) {
    let actual = actual.as_f64().unwrap();
    assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
}

#[test]
fn paired_run_compares_trials_on_cards_measured_in_both_arms() {
    let result = compare(Comparison::Trial, arm(BASELINE_1), arm(TRIAL)).unwrap();
    for (label, attempts) in [("baseline", 3), ("comparison", 2)] {
        let counts = &result[label];
        assert_eq!(counts["cards"], 2);
        assert_eq!(counts["reported_attempts"], attempts);
        assert_eq!(counts["reflected_attempts"], attempts);
        assert_eq!(counts["timed_attempts"], attempts);
        assert_eq!(counts["first_verdict_passes"], 1);
    }
    let metrics = &result["metrics"];
    for (name, baseline, comparison, delta, pairs) in [
        ("first_verdict_pass_percent", 50.0, 50.0, 0.0, 2),
        ("wall_ms_per_card", 2000.0, 1400.0, -600.0, 2),
        ("model_ms_per_card", 1050.0, 460.0, -140.0, 1),
        ("tool_wait_ms_per_card", 550.0, 140.0, -60.0, 1),
        ("eqv_per_card", 300.0, 80.0, -20.0, 1),
        ("cache_read_prompt_percent", 72.0, 72.5, 0.5, 2),
        ("cache_read_eqv_percent", 295.0 / 6.0, 50.0, 5.0, 1),
    ] {
        let metric = &metrics[name];
        near(&metric["baseline"]["value"], baseline);
        assert_eq!(metric["baseline"]["samples"], 2);
        assert_eq!(metric["baseline"]["missing"], json!([]));
        near(&metric["comparison"]["value"], comparison);
        assert_eq!(metric["comparison"]["samples"], pairs);
        assert_eq!(metric["pairs"], pairs);
        let missing = if pairs == 2 {
            json!([])
        } else {
            json!(["edit"])
        };
        assert_eq!(metric["comparison"]["missing"], missing);
        assert_eq!(metric["missing_pairs"], missing);
        near(&metric["delta"], delta);
    }
}

#[test]
fn paired_run_compares_independent_repeats_of_the_same_setting() {
    let result = compare(Comparison::Repeat, arm(BASELINE_1), arm(BASELINE_2)).unwrap();
    for (name, delta) in [
        ("first_verdict_pass_percent", 0.0),
        ("wall_ms_per_card", 100.0),
        ("model_ms_per_card", 55.0),
        ("tool_wait_ms_per_card", 10.0),
        ("eqv_per_card", 10.0),
        ("cache_read_prompt_percent", 3.0),
        ("cache_read_eqv_percent", 5.0 / 6.0),
    ] {
        let metric = &result["metrics"][name];
        assert_eq!(metric["pairs"], 2);
        near(&metric["delta"], delta);
    }
    assert!(compare(Comparison::Repeat, arm(BASELINE_1), arm(TRIAL)).is_err());
    assert!(compare(Comparison::Trial, arm(BASELINE_1), arm(BASELINE_2)).is_err());
    assert!(compare(Comparison::Repeat, arm(BASELINE_1), arm(BASELINE_1)).is_err());
    let mut trial = arm(TRIAL);
    trial.variable = "other-variable".into();
    assert!(compare(Comparison::Trial, arm(BASELINE_1), trial).is_err());
}

#[test]
fn paired_run_reports_absent_samples_without_substituting_zero() {
    let mut trial = arm(TRIAL);
    trial.cards[0].reflect = None;
    trial.cards[0].attempts[0].state = Some(State::VerdictRunning);
    trial.cards[0].attempts[0].sums = None;
    trial.cards[1].reflect.as_mut().unwrap().timed_attempts = 0;
    let result = compare(Comparison::Trial, arm(BASELINE_1), trial).unwrap();
    for name in ["wall_ms_per_card", "eqv_per_card", "cache_read_eqv_percent"] {
        let metric = &result["metrics"][name];
        assert_eq!(metric["pairs"], 0);
        assert_eq!(metric["missing_pairs"], json!(["edit", "lookup"]));
        assert_eq!(metric["comparison"]["samples"], 0);
        assert_eq!(metric["comparison"]["value"], Value::Null);
        assert_eq!(metric["delta"], Value::Null);
    }
    let first = &result["metrics"]["first_verdict_pass_percent"];
    assert_eq!(first["comparison"]["samples"], 1);
    assert_eq!(first["comparison"]["missing"], json!(["lookup"]));
    near(&first["comparison"]["value"], 0.0);
    near(&first["delta"], 0.0);
}

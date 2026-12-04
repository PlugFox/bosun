use serde_json::json;

use super::*;
use crate::paired_run::{Comparison, compare, preset_trial};

const OUTPUT_MANIFEST: &str =
    include_str!("../../../fixtures/paired-summary/synthetic-output-manifest.json");
const OUTPUT_SUMMARIES: &str =
    include_str!("../../../fixtures/paired-summary/synthetic-output-summaries.json");
const PRESET_MANIFEST: &str =
    include_str!("../../../fixtures/paired-summary/synthetic-preset-manifest.json");
const PRESET_SUMMARIES: &str =
    include_str!("../../../fixtures/paired-summary/synthetic-preset-summaries.json");

fn json_fixture(source: &str) -> Value {
    serde_json::from_str(source).unwrap()
}

fn export(manifest: &Value, summaries: &Value, selection: &str) -> Result<Value, String> {
    export_text(&manifest.to_string(), &summaries.to_string(), selection)
}

fn export_text(manifest: &str, summaries: &str, selection: &str) -> Result<Value, String> {
    let scratch = tempfile::tempdir().unwrap();
    let manifest_path = scratch.path().join("manifest.json");
    let summaries_path = scratch.path().join("summaries.json");
    std::fs::write(&manifest_path, manifest).unwrap();
    std::fs::write(&summaries_path, summaries).unwrap();
    run(
        manifest_path.to_str().unwrap(),
        summaries_path.to_str().unwrap(),
        selection,
    )
}

fn exported_comparison(mode: Comparison, left: &Value, right: &Value) -> Value {
    compare(
        mode,
        serde_json::from_value(left.clone()).unwrap(),
        serde_json::from_value(right.clone()).unwrap(),
    )
    .unwrap()
}

fn exported_study(manifest: &Value, summaries: &Value) -> Value {
    let output = export(manifest, summaries, "preset-study").unwrap();
    preset_trial::compare(serde_json::from_value(output).unwrap()).unwrap()
}

#[test]
fn paired_summary_export_feeds_repeat_and_bounded_output_trial_with_the_same_denominators() {
    let mut manifest = json_fixture(OUTPUT_MANIFEST);
    let mut summaries = json_fixture(OUTPUT_SUMMARIES);
    let first = export(&manifest, &summaries, "baseline-1").unwrap();
    let second = export(&manifest, &summaries, "baseline-2").unwrap();
    let candidate = export(&manifest, &summaries, "candidate").unwrap();
    assert_eq!(candidate["variable"], "tool-output");
    assert_eq!(first["setting"], manifest["factor"]["baseline"]);
    assert_eq!(candidate["setting"], manifest["factor"]["candidate"]);
    assert_eq!(candidate["fixed"], first["fixed"]);
    for arm in [&first, &second, &candidate] {
        assert_eq!(arm["data_origin"], "synthetic");
        let cards = arm["cards"].as_array().unwrap();
        assert_eq!(
            cards
                .iter()
                .map(|c| c["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["syn-confirm", "syn-settings", "syn-unfinished"]
        );
        assert_eq!(cards[1]["attempts"][0]["number"], 1);
        assert_eq!(cards[1]["attempts"][1]["number"], 2);
    }
    manifest["cards"].as_array_mut().unwrap().reverse();
    let samples = summaries["samples"].as_array_mut().unwrap();
    samples.reverse();
    for sample in samples {
        sample["attempts"].as_array_mut().unwrap().reverse();
    }
    assert_eq!(export(&manifest, &summaries, "baseline-1").unwrap(), first);
    assert_eq!(export(&manifest, &summaries, "baseline-2").unwrap(), second);
    assert_eq!(
        export(&manifest, &summaries, "candidate").unwrap(),
        candidate
    );

    let repeat = exported_comparison(Comparison::Repeat, &first, &second);
    let trial_a = exported_comparison(Comparison::Trial, &first, &candidate);
    let trial_b = exported_comparison(Comparison::Trial, &second, &candidate);
    for result in [&repeat, &trial_a, &trial_b] {
        assert_eq!(result["data_origin"], "synthetic");
        assert_eq!(result["baseline"]["reported_attempts"], 4);
        assert_eq!(result["comparison"]["reported_attempts"], 4);
        assert_eq!(result["metrics"]["first_verdict_pass_percent"]["pairs"], 2);
        assert_eq!(
            result["metrics"]["first_verdict_pass_percent"]["missing_pairs"],
            json!(["syn-unfinished"])
        );
        for metric in [
            "wall_ms_per_card",
            "model_ms_per_card",
            "tool_wait_ms_per_card",
            "eqv_per_card",
            "cache_read_prompt_percent",
            "cache_read_eqv_percent",
        ] {
            assert_eq!(result["metrics"][metric]["pairs"], 3, "{metric}");
            assert_eq!(
                result["metrics"][metric]["missing_pairs"],
                json!([]),
                "{metric}"
            );
        }
    }
    let paired_cost = trial_a["metrics"]["eqv_per_card"]["paired_comparison"]
        .as_f64()
        .unwrap();
    assert!((paired_cost - 175.0 / 3.0).abs() < 1e-9, "{paired_cost}");
}

#[test]
fn paired_summary_export_keeps_failed_and_unfinished_spend() {
    let manifest = json_fixture(PRESET_MANIFEST);
    let mut summaries = json_fixture(PRESET_SUMMARIES);
    let full = exported_study(&manifest, &summaries);
    assert_eq!(full["data_origin"], "synthetic");
    assert_eq!(full["baselines"][0]["total_eqv"], 320.0);
    assert_eq!(full["baselines"][1]["total_eqv"], 340.0);
    assert_eq!(full["candidate"]["total_eqv"], 175.0);
    assert_eq!(full["candidate"]["eqv_per_verified_completion"], 87.5);
    assert_eq!(full["candidate"]["attempts"], 4);
    assert_eq!(full["candidate"]["first_verdicts"], 2);
    assert_eq!(full["candidate"]["verified_completions"], 2);
    assert_eq!(full["repeat_noise_floor_eqv_per_verified_completion"], 10.0);
    assert_eq!(full["complete_pairs"], 3);
    assert_eq!(full["recommendation"]["preset"], "syn-candidate");

    for sample in summaries["samples"].as_array_mut().unwrap() {
        if sample["run"] == manifest["candidate_run"] {
            sample["verified"] = json!(false);
        }
    }
    let unfinished = exported_study(&manifest, &summaries);
    assert_eq!(unfinished["candidate"]["verified_completions"], 0);
    assert_eq!(unfinished["candidate"]["priced_eqv"], 175.0);
    assert_eq!(unfinished["candidate"]["total_eqv"], 175.0);
    assert_eq!(
        unfinished["candidate"]["eqv_per_verified_completion"],
        Value::Null
    );
    assert_eq!(unfinished["total_eqv_all_arms"], 835.0);
    assert_eq!(unfinished["recommendation"], Value::Null);
}

#[test]
fn paired_summary_export_preserves_unknown_coverage_and_observed_spend() {
    let mut manifest = json_fixture(PRESET_MANIFEST);
    let mut summaries = json_fixture(PRESET_SUMMARIES);
    let sample = &mut summaries["samples"][4];
    assert_eq!(sample["card"], "syn-settings");
    assert_eq!(sample["run"], manifest["candidate_run"]);
    sample["attempt_history"] = json!("unknown");
    sample["first_verdict"] = Value::Null;
    sample["verified"] = Value::Null;
    sample["usage_complete"] = Value::Null;
    let capture = export(&manifest, &summaries, "candidate").unwrap();
    assert_eq!(capture["cards"][1]["attempt_history"], "unknown");
    assert_eq!(capture["cards"][1]["first_verdict"], Value::Null);
    assert_eq!(capture["cards"][1]["attempts"][0]["sums"]["eqv"], 40.0);
    let summary = exported_study(&manifest, &summaries);
    assert_eq!(summary["missing_pairs"], json!(["syn-settings"]));
    assert_eq!(summary["complete_pairs"], 2);
    assert_eq!(summary["candidate"]["priced_eqv"], 175.0);
    assert_eq!(summary["candidate"]["total_eqv"], Value::Null);
    assert_eq!(summary["total_eqv_all_arms"], Value::Null);
    assert_eq!(summary["decision"]["full_coverage"], false);
    assert_eq!(summary["decision"]["minimum_met"], false);
    assert_eq!(summary["recommendation"], Value::Null);
    manifest["factor"]["minimum_pairs"] = json!(2);
    let summary = exported_study(&manifest, &summaries);
    assert_eq!(summary["decision"]["minimum_met"], true);
    assert_eq!(summary["recommendation"], Value::Null);

    let history = &mut summaries["samples"][4];
    history["attempt_history"] = json!("incomplete");
    history["attempts"]
        .as_array_mut()
        .unwrap()
        .retain(|attempt| attempt["number"] == 2);
    let partial = exported_study(&manifest, &summaries);
    assert_eq!(partial["candidate"]["priced_eqv"], 135.0);
    assert_eq!(partial["candidate"]["total_eqv"], Value::Null);
    assert_eq!(partial["recommendation"], Value::Null);

    let mut summaries = json_fixture(OUTPUT_SUMMARIES);
    summaries["samples"][4]["usage_complete"] = Value::Null;
    let baseline = export_text(OUTPUT_MANIFEST, OUTPUT_SUMMARIES, "baseline-1").unwrap();
    let candidate = export(&json_fixture(OUTPUT_MANIFEST), &summaries, "candidate").unwrap();
    let trial = exported_comparison(Comparison::Trial, &baseline, &candidate);
    assert_eq!(
        trial["metrics"]["eqv_per_card"]["missing_pairs"],
        json!(["syn-settings"])
    );
    assert_eq!(trial["metrics"]["wall_ms_per_card"]["pairs"], 3);
}

#[test]
fn paired_summary_export_distinguishes_confirmed_zero_spend_from_missing_usage() {
    let manifest = json_fixture(OUTPUT_MANIFEST);
    let mut summaries = json_fixture(OUTPUT_SUMMARIES);
    let sample = &mut summaries["samples"][8];
    assert_eq!(sample["card"], "syn-unfinished");
    sample["reflect"] = Value::Null;
    sample["attempts"] = json!([]);
    let baseline = export_text(OUTPUT_MANIFEST, OUTPUT_SUMMARIES, "baseline-1").unwrap();
    let candidate = export(&manifest, &summaries, "candidate").unwrap();
    let trial = exported_comparison(Comparison::Trial, &baseline, &candidate);
    assert_eq!(trial["metrics"]["eqv_per_card"]["pairs"], 3);
    assert_eq!(trial["metrics"]["eqv_per_card"]["paired_comparison"], 50.0);

    summaries["samples"][8]["usage_complete"] = Value::Null;
    let candidate = export(&manifest, &summaries, "candidate").unwrap();
    let trial = exported_comparison(Comparison::Trial, &baseline, &candidate);
    assert_eq!(trial["metrics"]["eqv_per_card"]["pairs"], 2);
    assert_eq!(
        trial["metrics"]["eqv_per_card"]["missing_pairs"],
        json!(["syn-unfinished"])
    );
}

#[test]
fn paired_summary_export_rejects_raw_metadata_without_echoing_it() {
    let manifest = json_fixture(OUTPUT_MANIFEST);
    let summaries = json_fixture(OUTPUT_SUMMARIES);
    let raw = "synthetic-raw-metadata".repeat(2048);
    let mut bad = summaries.clone();
    bad["metadata"] = json!({"transcript": raw});
    let Err(error) = export(&manifest, &bad, "candidate") else {
        panic!("export accepted an arbitrary metadata field");
    };
    assert!(error.starts_with("invalid report summaries at line "));
    assert!(error.len() < 100);
    assert!(!error.contains("transcript"));

    for field in ["transcript", "prompt", "tool_result", "path", "credentials"] {
        let mut bad = summaries.clone();
        bad["samples"][0]["attempts"][0]["sums"][field] = json!(raw);
        let error = export(&manifest, &bad, "candidate").unwrap_err();
        assert!(error.starts_with("invalid report summaries at line "));
        assert!(!error.contains(field));
        assert!(error.len() < 100);
    }
    let mut bad = manifest.clone();
    bad["fixed"]["controls"]["path"] = json!(raw);
    assert!(
        export(&bad, &summaries, "candidate")
            .unwrap_err()
            .starts_with("invalid trial manifest at line ")
    );
    for label in [&raw, "syn-fake/path", "syn-fake text", "syn-"] {
        let mut bad = summaries.clone();
        bad["samples"][0]["run"] = json!(label);
        assert!(
            export(&manifest, &bad, "candidate")
                .unwrap_err()
                .starts_with("invalid report summaries at line ")
        );
    }
    let duplicate_key =
        OUTPUT_SUMMARIES.replacen("\"samples\":", "\"samples\": [], \"samples\":", 1);
    assert!(
        export_text(OUTPUT_MANIFEST, &duplicate_key, "candidate")
            .unwrap_err()
            .starts_with("invalid report summaries at line ")
    );
}

#[test]
fn paired_summary_export_rejects_missing_duplicate_and_drifted_samples() {
    let manifest = json_fixture(OUTPUT_MANIFEST);
    let summaries = json_fixture(OUTPUT_SUMMARIES);
    let mut missing = summaries.clone();
    missing["samples"].as_array_mut().unwrap().pop();
    assert_eq!(
        export(&manifest, &missing, "baseline-1").unwrap_err(),
        "run syn-output-candidate: missing sample for syn-unfinished"
    );

    let mut duplicate = summaries.clone();
    duplicate["samples"]
        .as_array_mut()
        .unwrap()
        .push(summaries["samples"][0].clone());
    assert_eq!(
        export(&manifest, &duplicate, "baseline-1").unwrap_err(),
        "sample 10: duplicate run and card"
    );
    for (field, replacement, diagnostic) in [
        ("run", json!("syn-other-run"), "unplanned run"),
        ("card", json!("syn-other-card"), "unplanned card"),
        (
            "fixture",
            manifest["fixed"]["base"].clone(),
            "fixture fingerprint mismatch",
        ),
        (
            "verdict",
            manifest["fixed"]["base"].clone(),
            "verdict fingerprint mismatch",
        ),
        (
            "factor",
            manifest["factor"]["candidate"].clone(),
            "factor fingerprint mismatch",
        ),
    ] {
        let mut drifted = summaries.clone();
        drifted["samples"][0][field] = replacement;
        assert_eq!(
            export(&manifest, &drifted, "candidate").unwrap_err(),
            format!("sample 1: {diagnostic}")
        );
    }

    let mut bad_attempt = summaries.clone();
    for number in [1, 3] {
        bad_attempt["samples"][0]["attempts"][0]["number"] = json!(number);
        assert_eq!(
            export(&manifest, &bad_attempt, "candidate").unwrap_err(),
            "sample 1: syn-settings: report attempts must be ordered from 1"
        );
    }
    let mut drifted_retry = summaries.clone();
    drifted_retry["samples"][0]["attempts"][0]["factor"] = manifest["factor"]["candidate"].clone();
    assert_eq!(
        export(&manifest, &drifted_retry, "candidate").unwrap_err(),
        "sample 1: attempt 2: attempt factor fingerprint mismatch"
    );
}

#[test]
fn paired_summary_export_rejects_mixed_or_mismatched_execution_profiles() {
    let manifest = json_fixture(PRESET_MANIFEST);
    let summaries = json_fixture(PRESET_SUMMARIES);
    let mut bad = summaries.clone();
    let attempt = &mut bad["samples"][4]["attempts"][0];
    assert_eq!(attempt["number"], 2);
    attempt["profiles"]
        .as_array_mut()
        .unwrap()
        .push(manifest["fixed"]["profile"].clone());
    assert_eq!(
        export(&manifest, &bad, "preset-study").unwrap_err(),
        "sample 5: attempt 2: mixed execution profiles"
    );

    bad["samples"][4]["attempts"][0]["profiles"] = json!([manifest["fixed"]["profile"]]);
    assert_eq!(
        export(&manifest, &bad, "preset-study").unwrap_err(),
        "sample 5: attempt 2: execution profile fingerprint mismatch"
    );

    bad["samples"][4]["attempts"][0]["profiles"] = json!([]);
    assert_eq!(
        export(&manifest, &bad, "preset-study").unwrap_err(),
        "sample 5: attempt 2: usage without a recorded execution profile"
    );
}

#[test]
fn paired_summary_export_limits_preset_trials_to_the_declared_axis() {
    let mut manifest = json_fixture(PRESET_MANIFEST);
    let summaries = json_fixture(PRESET_SUMMARIES);
    let mut origin_changed = manifest.clone();
    origin_changed["data_origin"] = json!("measured");
    let baseline = export(&manifest, &summaries, "baseline-1").unwrap();
    let other_origin = export(&origin_changed, &summaries, "baseline-2").unwrap();
    assert_eq!(
        compare(
            Comparison::Repeat,
            serde_json::from_value(baseline).unwrap(),
            serde_json::from_value(other_origin).unwrap()
        )
        .unwrap_err(),
        "arms differ in data origin"
    );

    manifest["factor"]["axis"] = json!("effort");
    manifest["factor"]["candidate_setting"] = json!("syn-low");
    let study = export(&manifest, &summaries, "preset-study").unwrap();
    let baseline = &study["baselines"][0];
    let candidate = &study["candidate"];
    assert_eq!(candidate["fixed"]["model"], baseline["fixed"]["model"]);
    assert_eq!(candidate["fixed"]["effort"], "syn-low");
    assert_eq!(candidate["variable"], "effort");
    assert_eq!(exported_study(&manifest, &summaries)["variable"], "effort");

    manifest["factor"]["candidate_setting"] = manifest["fixed"]["effort"].clone();
    assert_eq!(
        export(&manifest, &summaries, "preset-study").unwrap_err(),
        "preset export needs distinct presets, settings and profiles"
    );
    assert_eq!(
        export_text(OUTPUT_MANIFEST, OUTPUT_SUMMARIES, "preset-study").unwrap_err(),
        "preset-study needs a model or effort trial manifest"
    );
}

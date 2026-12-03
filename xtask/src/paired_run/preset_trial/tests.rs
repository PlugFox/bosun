use super::*;
use crate::paired_run::State;

const FIXTURE: &str = include_str!("../../../fixtures/paired-run/preset-trial.json");

fn study() -> Study {
    serde_json::from_str(FIXTURE).unwrap()
}

fn matrix_study(provider: &str, class: TaskClass, variable: &str) -> Study {
    let mut study = study();
    for arm in study.baselines.iter_mut().chain([&mut study.candidate]) {
        arm.fixed.provider = provider.into();
        arm.fixed.model = format!("{provider}-fixture-a");
        arm.variable = variable.into();
        arm.setting = if variable == "model" {
            arm.fixed.model.clone()
        } else {
            arm.fixed.effort.clone()
        };
        for card in &mut arm.cards {
            card.task_class = Some(class);
            if class == TaskClass::Complex {
                let (id, shape) = match card.id.as_str() {
                    "lookup" => ("compatibility", "parser-and-migration-v1"),
                    "settings" => ("recovery", "resume-and-retry-accounting-v1"),
                    "typo" => ("validation", "cross-module-validation-v1"),
                    _ => panic!("unknown synthetic card"),
                };
                card.id = id.into();
                card.shape = shape.into();
            }
        }
    }
    if variable == "model" {
        study.candidate.fixed.model = format!("{provider}-fixture-b");
        study.candidate.setting = study.candidate.fixed.model.clone();
    } else {
        study.candidate.fixed.effort = "low".into();
        study.candidate.setting = study.candidate.fixed.effort.clone();
    }
    study
}

#[test]
fn preset_trial_compares_one_factor_in_each_provider_and_task_class() {
    for (provider, other_provider) in [("claude", "codex"), ("codex", "claude")] {
        for (class, other_class) in [
            (TaskClass::Routine, TaskClass::Complex),
            (TaskClass::Complex, TaskClass::Routine),
        ] {
            for variable in ["model", "effort"] {
                let matched = || matrix_study(provider, class, variable);
                let report = compare(matched()).unwrap();
                assert_eq!(report["recommendation"]["provider"], provider);
                assert_eq!(report["recommendation"]["task_class"], json!(class));
                assert_eq!(report["variable"], variable);
                assert_eq!(report["complete_pairs"], 3);

                let mut mixed = matched();
                mixed.candidate.fixed.provider = other_provider.into();
                assert_eq!(
                    compare(mixed).unwrap_err(),
                    "preset trial arms must share a provider and task class"
                );

                let mut mixed = matched();
                for card in &mut mixed.candidate.cards {
                    card.task_class = Some(other_class);
                }
                assert_eq!(
                    compare(mixed).unwrap_err(),
                    "preset trial arms must share a provider and task class"
                );

                let mut mixed = matched();
                mixed.candidate.cards[0].task_class = Some(other_class);
                assert_eq!(
                    compare(mixed).unwrap_err(),
                    "each preset trial arm needs cards of one declared task class"
                );

                let mut two_factors = matched();
                if variable == "model" {
                    two_factors.candidate.fixed.effort = "low".into();
                } else {
                    two_factors.candidate.fixed.model = format!("{provider}-fixture-b");
                }
                assert_eq!(
                    compare(two_factors).unwrap_err(),
                    "preset trial must change exactly the declared factor and repeat must change neither"
                );
            }
        }
    }
}

#[test]
fn preset_trial_pins_controls_shapes_and_repeat_settings() {
    for control in PINNED_CONTROLS {
        let mut changed = study();
        changed
            .candidate
            .fixed
            .controls
            .insert((*control).into(), "different".into());
        assert_eq!(
            compare(changed).unwrap_err(),
            "preset trial arms differ in fixed covariates"
        );
    }
    let mut changed = study();
    changed.candidate.cards[0].shape = "changed-verdict".into();
    assert_eq!(
        compare(changed).unwrap_err(),
        "preset trial arms differ in card IDs or shapes"
    );

    let mut changed = study();
    changed.baselines[1].fixed.effort = "low".into();
    assert_eq!(
        compare(changed).unwrap_err(),
        "preset trial must change exactly the declared factor and repeat must change neither"
    );

    let mut changed = study();
    changed
        .candidate
        .fixed
        .model
        .clone_from(&changed.baselines[0].fixed.model);
    changed
        .candidate
        .setting
        .clone_from(&changed.candidate.fixed.model);
    assert_eq!(
        compare(changed).unwrap_err(),
        "preset trial must change exactly the declared factor and repeat must change neither"
    );
}

#[test]
fn preset_trial_recommends_only_with_reliability_coverage_and_savings() {
    let report = compare(study()).unwrap();
    assert_eq!(report["candidate"]["first_verdict_passes"], 1);
    assert_eq!(report["candidate"]["verified_completions"], 2);
    assert_eq!(report["candidate"]["attempts"], 5);
    assert_eq!(report["candidate"]["total_eqv"], json!(180.0));
    assert_eq!(
        report["candidate"]["eqv_per_verified_completion"],
        json!(90.0)
    );
    assert_eq!(report["baselines"][0]["total_eqv"], json!(400.0));
    assert_eq!(report["baselines"][1]["total_eqv"], json!(420.0));
    assert_eq!(report["total_eqv_all_arms"], json!(1000.0));
    assert_eq!(
        report["repeat_noise_floor_eqv_per_verified_completion"],
        json!(10.0)
    );
    assert_eq!(
        report["savings_eqv_per_verified_completion_against_baselines"],
        json!([110.0, 120.0])
    );
    assert_eq!(
        report["recommendation"],
        json!({
            "provider": "claude", "task_class": "routine", "preset": "routine-candidate",
            "model": "fixture-model-b", "effort": "medium",
        })
    );

    let mut unreliable = study();
    unreliable.candidate.cards[0].first_verdict = Some(FirstVerdict::Fail);
    unreliable.candidate.cards[0].attempts[0].state = Some(State::Flaky);
    let report = compare(unreliable).unwrap();
    assert_eq!(report["candidate"]["first_verdict_passes"], 0);
    assert_eq!(report["candidate"]["verified_completions"], 2);
    assert_eq!(report["decision"]["above_noise"], true);
    assert_eq!(report["decision"]["no_regression"], false);
    assert!(report["recommendation"].is_null());

    let mut incomplete = study();
    incomplete.candidate.cards[2].verified = Some(false);
    incomplete.candidate.cards[2].attempts[1].state = Some(State::Fail);
    let report = compare(incomplete).unwrap();
    assert_eq!(report["candidate"]["verified_completions"], 1);
    assert_eq!(report["candidate"]["total_eqv"], json!(180.0));
    assert_eq!(report["decision"]["above_noise"], true);
    assert!(report["recommendation"].is_null());

    let mut small = study();
    small.minimum_pairs = 4;
    let report = compare(small).unwrap();
    assert_eq!(report["complete_pairs"], 3);
    assert_eq!(report["decision"]["minimum_met"], false);
    assert!(report["recommendation"].is_null());

    let mut missing = study();
    missing.minimum_pairs = 2;
    missing.candidate.cards[1].usage_complete = Some(false);
    missing.candidate.cards[1].first_verdict = None;
    missing.candidate.cards[1].verified = None;
    let report = compare(missing).unwrap();
    assert_eq!(report["complete_pairs"], 2);
    assert_eq!(report["decision"]["minimum_met"], true);
    assert_eq!(report["decision"]["full_coverage"], false);
    assert_eq!(report["missing_pairs"], json!(["settings"]));
    assert_eq!(
        report["candidate"]["missing"],
        json!({
            "first_verdict": ["settings"], "completion": ["settings"], "eqv": ["settings"],
        })
    );
    assert_eq!(report["candidate"]["priced_eqv"], json!(180.0));
    assert!(report["candidate"]["total_eqv"].is_null());
    assert!(report["total_eqv_all_arms"].is_null());
    assert!(report["candidate"]["eqv_per_verified_completion"].is_null());
    assert!(report["recommendation"].is_null());

    let mut noisy = study();
    noisy.candidate.cards[0].attempts[0]
        .sums
        .as_mut()
        .unwrap()
        .eqv = 260.0;
    let report = compare(noisy).unwrap();
    assert_eq!(
        report["savings_eqv_per_verified_completion_against_baselines"],
        json!([10.0, 20.0])
    );
    assert_eq!(report["decision"]["above_noise"], false);
    assert!(report["recommendation"].is_null());

    let mut unstable = study();
    unstable.baselines[1].cards[2].first_verdict = Some(FirstVerdict::Fail);
    let report = compare(unstable).unwrap();
    assert_eq!(report["decision"]["stable_baseline"], false);
    assert!(report["recommendation"].is_null());
}

#[test]
fn preset_trial_reports_spend_when_no_card_completes() {
    let mut failed = study();
    for card in &mut failed.candidate.cards {
        card.verified = Some(false);
    }
    let report = compare(failed).unwrap();
    assert_eq!(report["candidate"]["verified_completions"], 0);
    assert_eq!(report["candidate"]["total_eqv"], json!(180.0));
    assert!(report["candidate"]["eqv_per_verified_completion"].is_null());
    assert!(report["recommendation"].is_null());
}

#[test]
fn preset_trial_distinguishes_confirmed_zero_spend_from_unpriced_usage() {
    let mut trial = study();
    let card = &mut trial.candidate.cards[1];
    card.first_verdict = Some(FirstVerdict::NotRun);
    card.attempts.clear();
    let mut report = compare(trial).unwrap();
    assert_eq!(report["complete_pairs"], 3);
    assert_eq!(report["candidate"]["first_verdicts"], 2);
    assert_eq!(report["candidate"]["total_eqv"], json!(150.0));
    assert_eq!(report["decision"]["no_regression"], false);

    let mut trial = study();
    let sums = trial.candidate.cards[0].attempts[0].sums.as_mut().unwrap();
    sums.unpriced_messages = 1;
    report = compare(trial).unwrap();
    assert_eq!(report["candidate"]["priced_eqv"], json!(180.0));
    assert_eq!(report["candidate"]["missing"]["eqv"], json!(["lookup"]));
    assert!(report["candidate"]["total_eqv"].is_null());
    assert!(report["recommendation"].is_null());
}

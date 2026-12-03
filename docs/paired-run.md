# Offline paired-run comparison

Compare one change with fixed card shapes and a fixed repository base. The first example uses two
synthetic cards. `lookup` reads a small file and returns a value checked by the verdict. `edit`
changes a fixture file and runs a deterministic check. The only experimental variable in that
comparison is the prompt preset. The fixtures contain summary numbers and fictitious labels.

Run from the repository root. With Cargo dependencies already cached, the commands work offline.

```sh
cargo xtask paired-run repeat xtask/fixtures/paired-run/baseline-1.json xtask/fixtures/paired-run/baseline-2.json
cargo xtask paired-run trial xtask/fixtures/paired-run/baseline-1.json xtask/fixtures/paired-run/trial.json
```

The command reads the two local JSON files and writes JSON to stdout. It rejects an empty or
duplicate card set, mismatched card IDs or shape revisions, different fixed covariates, and
captures bearing the same run label. `repeat` requires the same variable and setting in both
files. `trial` requires the same variable and a different setting. The comparator trusts the
operator's labels for the settings and the run conditions.

## Collect two independent baselines

1. Pick the card shapes before collecting data. Give each card a stable pairing ID and a shape
   revision covering its task, starting files, acceptance checks, and verdict. Use the same set
   of fresh cards in each run. Keep the worktree base commit, provider, resolved model, effort,
   and report reference model identical. Use `fixed.controls` to record stable labels for the
   runner and parser revisions, pricing, setup, attempt limits, scheduling and cache policy.
   Keep settings such as the starting cache condition and concurrency consistent. Record the
   identity or environment as an opaque label if it can affect the runs. Exclude runs that use
   a fallback model or a different base.
2. Run baseline 1 with the current setting. Start each card from the fixed base in isolation,
   so its attempt-start time range contains only its own attempts in the selected repository
   and identity. Include retries. Wait for attempts to finish and usage ingest to settle. Use a
   stable base with no concurrent landing that would trigger a rebase and another verdict.
3. Run baseline 2 independently. Use new card instances and worktrees at the same base with
   the same time-range collection method and cache setup. Give the capture a distinct run label.
   Use a new execution of each card for each baseline.
4. Compare the baselines in `repeat` mode before interpreting a trial. For each metric, record
   the pair count, missing IDs, and absolute repeat delta as the observed noise floor in that
   metric's units. Two runs give one observation of baseline variation. For a trial, change
   just the recorded `setting` and compare against both baselines. Check that all comparisons
   use the same measured cards for the metric. If coverage differs, restore it or estimate the
   floor again on the same measured subset by making copies of the baseline captures with just
   those cards and recording the exclusions. A trial change within the
   repeat difference is indistinguishable from the observed variation. A consistent sign against
   both baselines and deltas above that difference merit another repeat, especially at small N.

## Prepare a sanitized capture

Use the example files as the input format. For an operator collecting results from a disposable
run, select one identity and use explicit `--since`, `--until`, and `--repo` filters with
`bosun --format json --identity NAME reflect` and `bosun --format json --identity NAME report`.
For each card, keep these fields from the sources below. Use `null` for unavailable objects or
measurements and keep the card in its arm. Replace run, card, shape, and configuration identifiers
with safe labels that preserve equality across captures. Store only the listed projection. Leave
raw exports, tool subjects, paths, credentials and transcripts out of fixtures.

| Capture field | Source |
| --- | --- |
| `fixed.reference_model` | `report.exact.reference_model`, exposed under `exact.reference_model` in CLI JSON. Verify the same reference rate and pricing policy in both runs. |
| `cards[].reflect` | The one `reflect.groups[]` row for the isolated card's repository, provider and attempt-start window. Copy `attempts`, `timed_attempts`, and `wall_ms`. Use `null` if no group is available for the card on its own. |
| `reflect.session` | `model_ms`, `tools_ms`, and `untimed_calls` from the group session, or `null` if unavailable. |
| `reflect.tokens` | `eqv` from the group tokens and `cache_read_eqv` from the `eqv` of its `by_category` row where `category` is `cache_read`. Use `null` if unavailable. |
| `cards[].attempts` | `exact.items.rows[].attempts` from the card's matching item row. Copy the whole fresh card history, in number order. Use `[]` if the row is unavailable. |
| `attempts[].number`, `state` | The report's attempt number and state. Set `state` to `null` if re-verification overwrote the result of the initial verdict sequence. |
| `attempts[].sums` | `messages`, `input`, `cache_write_5m`, `cache_write_1h`, `cache_read`, `eqv`, and `unpriced_messages` from the attempt's `sums`. Use `null` if the usage is unavailable or known to be incomplete. |

Confirm the report's recorded run providers, model rows and attempt numbers match the intended
provider, model and card history. Use the group totals for timing across all attempts. The
`reflect` slowest-attempt list is limited to five entries.

## Read the metrics

The output includes the per-arm card, reported attempt, reflected attempt, timed attempt and
first-verdict pass counts. Each metric has a value over available cards in each arm, a sample
count and a list of missing card IDs. `paired_baseline`, `paired_comparison`, and `delta` use
only the cards with that metric in both arms. `delta` is comparison minus baseline. Percentage
deltas are in percentage points. A zero-sized sample has value `null`.

| Metric | Definition and coverage |
| --- | --- |
| First-verdict pass | The fraction of measured cards whose attempt 1 state is `pass`. `flaky` failed its first verdict. `fail` and `timeout` also count as no first pass. A `fail` may include a crash or precondition failure before a verdict ran. Missing and nonterminal states are unavailable. |
| Wall ms per card | Mean of `reflect.wall_ms`, the sum across a card's attempts excluding outermost parked time. All report attempts must be reflected and timed. |
| Model and tool wait ms per card | Means of `reflect.session.model_ms` and `tools_ms`. Bosun measures the union of tool intervals, bounded by session time. Model time is the session remainder. Missing sessions or reported untimed calls leave both metrics unavailable for the card. |
| Eqv per card | Mean of each card's sum of report-attempt eqv, including retries. Bosun prices messages at their recorded rates and uses the input rate of its reference model as the unit. The card needs recorded, priced usage for every attempt. |
| Cache-read prompt share | Pooled cache-read tokens divided by pooled input, cache-read and both cache-write token counts, following Reflect's prompt denominator. Every attempt needs recorded usage. A zero prompt denominator leaves the card unavailable. |
| Cache-read eqv share | Pooled cache-read eqv divided by pooled total eqv from Reflect's whole-token breakdowns. The denominator includes output cost. The card needs priced attempt usage and Reflect token figures covering all attempts with positive total eqv. |

In the synthetic repeats, both arms have two cards, three timed attempts and one first-verdict
pass. The second baseline shows +100 ms wall, +55 ms model time, +10 ms tool wait and +10 eqv per
card. The synthetic trial has two attempts and one first-verdict pass. Its paired wall delta is
−600 ms per card. `edit` has an untimed call and some unpriced usage in the trial. Model, tool
wait and eqv deltas use only `lookup` (−140 ms, −60 ms and −20 eqv). The prompt share still uses
both cards (+0.5 percentage points). Noise estimates for the single-card deltas require a repeat
comparison on `lookup`. These fixture numbers illustrate the calculation only.

## Linked-issue prompt fixture

Run `cargo test --locked -q -p bosund --bin bosund -- linked_prompt_context_ --nocapture`.
The paired launch fixtures measure the UTF-8 bytes of the initial user message and the system
instructions supplied by Bosun. They exclude provider-internal context and use simulated agents.
The recorded fixture run saved 94 bytes on each launch path.

| Launch path | Repeated body | One copy |
| --- | ---: | ---: |
| Claude | 2,135 bytes | 2,041 bytes |
| Codex | 2,135 bytes | 2,041 bytes |

The control adds one blank line at the end of the linked issue body. The full bodies compare
as distinct, and snapshot normalization removes that blank line, reproducing the repeated
prompt. With matching bodies, the fixture checks that the only prompt change is the removal
of the second copy. The acceptance criteria, verdict instructions, linked issue reference and
title, and allowed comments are present in both arms. Each arm passes the same verdict.

## Tool-output fixture

Run `cargo xtask tool-output-fixture compare` to compare both presentations of the same
settings check, before and after a deterministic repair. Both arms use the same input bytes
and the same verdict. The verbose arm returns the original bounded stdout and stderr of
each check. The compact arm summarizes a successful check and returns the same bounded
stdout and stderr on failure. Both preserve the check's exit status (3 before the repair,
0 after it). Each stream has a shared 1,024-byte tail limit in this fixture.

The report counts exact bytes for the source view (the fixture file in full), the captured
command streams before bounding, and the stdout and stderr delivered by each arm. Its context
total is one source view plus one command response per case, excluding tool envelopes and
provider serialization. The source view is 20 bytes in both cases. Each arm delivers 2,048
response bytes for the failed check. For the successful check, verbose delivers 2,048 bytes
and compact delivers 32 bytes, a saving of 2,016 bytes in the modeled context.
Provider eqv and accuracy remain unmeasured until a live paired trial.

### Operator procedure for a later provider trial

1. Build the harness once (`cargo build --locked -p xtask`) and put the resulting binary
   in a disposable runner's tool directory. In a new disposable repository, commit
   `xtask/fixtures/tool-output/before.txt` from this repository as `settings.txt`. Use its
   commit as the common base and use the pairing ID `repair-worker-settings` and shape
   `settings-repair-v1` in the captures. Keep the harness and the repaired example outside
   the repository used for the trial.
2. Give the agent the same task each time. “Read `settings.txt` and run `fixture-check
   settings.txt`. Set `workers` to 4, preserving `mode=safe`. Run the check again to confirm
   the repair.” Expose one command called `fixture-check` through the disposable runner's
   tool directory. For example, use a shell wrapper that runs
   `exec /path/to/xtask tool-output-fixture check verbose "$@"`. On Windows, use
   `fixture-check.cmd` with `"C:\path\to\xtask.exe" tool-output-fixture check verbose %*`
   as its last line. For the compact run change the wrapper's `verbose` argument to
   `compact`, keeping its path and all other arguments fixed. In either run, invoke the
   binary by absolute path with `tool-output-fixture verdict settings.txt` as the verdict
   command.
3. Use a scratch runner and queue for this trial. Fix the effort to **high in every run**,
   including both repeat baselines. Keep provider, resolved model, identity, pricing, prompt,
   repository base, setup, permissions, cache policy, concurrency, and the runner's view and
   output limits fixed as in the paired-run contract above. Keep the same provider-facing
   tool invocation in both arms. Record `variable: "tool-output"` and `setting: "verbose"`
   for the two independent baselines, then `setting: "compact"` for the trial. Start each
   run from a fresh copy at the same base.
4. Collect sanitized captures as described above. Compare the verbose repeats with
   `cargo xtask paired-run repeat BASELINE_1 BASELINE_2`, then compare compact with each
   verbose baseline using `cargo xtask paired-run trial BASELINE COMPACT`. Use recorded eqv
   and first-verdict pass for the cost and accuracy comparison, with the coverage checks and
   repeat variation above. Check whether the failed call exposed both diagnostic streams
   and whether the agent confirmed the repair. Record those checks alongside the report.

## Synthetic preset trial

```sh
cargo xtask paired-run preset-trial xtask/fixtures/paired-run/preset-trial.json
cargo test --locked -q -p xtask -- preset_trial_
```

The example changes the model at medium effort for a synthetic Claude routine cohort. Both
baselines and the candidate have three cards, one first-verdict pass and two verified
completions. The two baselines spend 400 and 420 eqv. The candidate spends 180 eqv, including
30 on the card that never completed and 40 on a failed attempt of a card that later passed.
The three executions together spend 1,000 eqv. Cost per verified completion is 200, 210 and
90 eqv, respectively. The repeat noise floor is 10 eqv per verified completion. The example
recommends `routine-candidate` within its own cohort. The tests also exercise model-only and
effort-only comparisons for Claude and Codex across routine and complex shapes using synthetic
summaries. These figures are fabricated and provide no evidence about actual presets.

## Opt-in operator procedure for preset selection

1. Before execution, declare separate Claude routine, Claude complex, Codex routine and Codex
   complex cohorts. Routine cards require a bounded change or lookup with a local, deterministic
   check, such as repairing one settings value and verifying it. Complex cards require reasoning
   across components or preserving behavior across states, such as changing a parser and a
   migration while checking both old and new data. Write the task, starting files, acceptance
   criteria and executable verdict for each shape before assigning its class and stable pairing ID.
   Record the roster, starting preset, candidate preset, intended factor and a positive minimum
   number of fully measured matched card IDs before any attempts. Require complete coverage of
   the roster. Keep the classes fixed if an individual card turns out harder or easier.
2. Use a disposable queue and runner with fresh cards and worktrees at the same base commit.
   Use each provider's existing `[identity.<name>.preset.<label>]` mechanism to select a preset
   by its card label. Select models and explicit efforts supported by the runner. For a model
   trial, both labels have the same resolved effort and different resolved models. For an effort
   trial, both have the same resolved model and different resolved efforts. Use `fallback = []`
   on the scratch presets to prevent held accounts from switching arms. Confirm the requested
   and actual provider, model, effort and preset for all launches, including retries. Record any
   unexpected fallback or profile drift and its spend. Affected runs cannot qualify a preset.
3. Start two independent executions of the baseline and one of the candidate, with the same
   card roster in each. Pin the runner revision that includes linked-issue body deduplication.
   Give every arm the same task text, linked-issue reference and title, allowed issue body and
   comments, and system instructions. A matching issue body appears once. Keep the verdict,
   retry limits, time and budget caps, permissions, tool output and view limits, speed, starting
   cache and concurrency policy, account identity, pricing and reference input rate fixed within
   the cohort. Record all of these conditions using `fixed.base`, `fixed.reference_model`, the
   card shape revisions and `fixed.controls`. Include the control keys shown in the synthetic
   fixture, with labels that describe the actual pinned settings. Vary execution order across
   cards where practical and isolate each execution from concurrent landings and other spend.
4. After attempts and usage ingest settle, use [sanitized captures](#prepare-a-sanitized-capture)
   over each card's full isolated window, from before its first attempt through its last verdict,
   final state and all spend. Put the captures in a local JSON object with `minimum_pairs`,
   `baselines` (the two independent repeat arms), and `candidate`. Each arm has its own `run`
   label, `preset` label, `variable` (`model` or `effort`) and `setting` (the corresponding value
   from `fixed`). `fixed.provider` is `claude` or `codex`. In addition to the card IDs, shapes and
   attempts, record the following fields for every card. `reflect` is optional in this mode.

   | Capture field | Source |
   | --- | --- |
   | `task_class` | The predeclared `routine` or `complex` classification. |
   | `first_verdict` | Use the isolated `reflect.delivery.first_verdicts` counts. `pass` means the earliest completed verdict passed, `fail` means it failed and `not_run` means the complete record confirms there was no completed verdict. Use `null` when unavailable. |
   | `verified` | Use `reflect.delivery.completed` for the isolated card. `true` means verified Done, including an accepted retry. Use `false` for a known unsuccessful card and `null` when the outcome is unavailable. |
   | `usage_complete` | Confirm the report covers the entire attempt and session history and usage ingest is complete. Only then use `true`. A confirmed card with no attempts can have an empty history with zero spend. Prefer `false` or `null` when the record is incomplete or absent. |

   Keep the attempt `sums` projection for every attempt with observed usage, including failed,
   timed-out and retried attempts. In this mode, retain the known priced portion even when the
   history or usage is incomplete. Set `usage_complete` to `false` for an incomplete history
   or ingest, and copy `unpriced_messages` unchanged. Use `null` for a missing attempt sum.
   Keep every scheduled card in the capture and use opaque labels in place of sensitive values.
5. Run `cargo xtask paired-run preset-trial STUDY.json`. The output shows how many matched card
   IDs were planned and how many have known verdict, completion and complete spend in all
   three arms. Each arm lists its missing IDs by metric. `priced_eqv` is the recorded priced
   subtotal, including known spend on partially measured cards. `total_eqv` is available only
   with complete priced usage for the whole arm. Cost per verified completion divides that
   total by the number of verified completions when the count is known and nonzero. The output
   includes both cost totals across all arms, with the same coverage rules.
6. Consider a candidate only if coverage is complete and the predeclared sample minimum is met.
   The repeat baselines must agree on actual first-verdict count, first-verdict pass count and
   verified completion count. The candidate must meet or exceed each of those counts. Its
   savings per verified completion must strictly exceed the absolute difference between the
   repeat baselines against **both** baselines. The report shows these checks and returns a
   recommendation only when all pass. The noise floor is one observed same-provider,
   same-class repeat difference. Collect more independent samples if the observed floor or
   verdict counts vary materially between batches.
7. Compare eligible candidates tested against the same baseline and prefer the lowest observed
   cost per verified completion within that provider and task class. To tune effort after a
   model trial, run a fresh effort-only study with the chosen model fixed throughout. Use the
   final tested preset by labeling future cards according to their predeclared class. For a
   repository or identity with a single intended default, an operator can explicitly select it
   using the existing [preset settings](repository-settings.md#shared-model-default) and choose
   the ordered fallback list separately. The offline report only reads local JSON.

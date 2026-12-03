# Offline paired-run comparison

Compare one change with fixed card shapes and a fixed repository base. The examples use two
synthetic cards. `lookup` reads a small file and returns a value checked by the verdict. `edit`
changes a fixture file and runs a deterministic check. The only experimental variable is the
prompt preset. The examples contain summary numbers and fictitious labels.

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

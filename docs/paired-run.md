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

## Export paired inputs from local summaries

`paired-run export MANIFEST SUMMARIES SELECTION` reads two local JSON files and prints one JSON
input to stdout. It validates all three runs before emitting any input. This is an opt-in batch
conversion with no provider, runner, queue or settings connection. Use the synthetic manifests and
summaries below as templates. Run Cargo with `--offline` once its dependencies are cached.

### Declare the trial before execution

- Give the two independent repeats and the candidate distinct `baseline_runs` and `candidate_run`
  labels. Predeclare every paired card's `id`, `task_class`, `fixture` fingerprint and `verdict`
  fingerprint. Include task and starting files in the fixture revision and use the same acceptance
  checks and executable verdict throughout the trial. These two fingerprints form the pairing
  shape in the exported card.
- Use invented aliases for labels such as run, card, model, effort, preset and reference model.
  Start them with `syn-`, then use lowercase ASCII letters, digits or hyphens, starting with a
  letter or digit. The whole label can be at most 48 characters. Set `data_origin` to `synthetic`
  for fabricated numbers or `measured` for observed numbers. Exported inputs and their analyses
  carry that value. Both variants use the same alias rules.
- Use `sha256:` followed by 64 lowercase hex digits for fingerprints. Define a stable encoding of
  the approved settings and revision identifiers before collection. Pin the base, provider,
  resolved model and effort, reference model and all the declared controls. Include attempt limits,
  scheduling and setup in the runner control, and pin the reference rate in the prices control.
  The execution profile fingerprint binds the resolved provider, model, effort, preset and fixed
  conditions. The changed factor has its own baseline and candidate fingerprints.
- For `factor.kind` of `tool_output`, keep the execution profile fixed. Pin a single change in
  response presentation through the two factor fingerprints. For `factor.kind` of `preset`, pick
  `axis` of `model` or `effort`, with one task class and provider per manifest. Declare a positive
  `minimum_pairs`, the baseline and candidate presets, candidate setting and candidate execution
  profile. Pin tool output and the other preset dimension. Baseline model and effort come from
  `fixed`. The exporter projects only the declared model or effort change into the candidate.

### Collect one normalized summary per run and card

Use one isolated attempt-start window per card and allow usage ingest to settle. Use the local
Reflect and exact Report numbers from [sanitized captures](#prepare-a-sanitized-capture) and the
[preset procedure](#opt-in-operator-procedure-for-preset-selection). Prepare a `samples` array
with one entry for each predeclared run and card, including cards that never reached a verdict.
The exporter rejects a missing, duplicate or unplanned sample. It sorts cards by alias and
attempts by attempt number, keeping manifest order for the two baselines.

| Field | Measure or confirm locally |
| --- | --- |
| `run`, `card`, `fixture`, `verdict`, `factor` | Match the aliases to the executed card and independently record the observed fixture, verdict and assigned factor fingerprints. |
| `attempts[].number`, `state`, `profiles`, `factor` | Use one entry per numbered attempt, including failures, retries and unfinished attempts. Record the applied factor fingerprint and the observed execution profile fingerprints for all launches in that attempt, including resumes and fallbacks. Use `profiles: []` for a confirmed attempt without a launch. Check the resolved profile against the recorded launches even for cards outside Reflect's completed cohort. A mixed or mismatched profile makes the export fail. |
| `attempts[].sums` | Copy the exact Report attempt's message count, input and cache counts, billed `eqv` at the fixed reference rate, and unpriced-message count. Keep the known priced portion on failures, timeouts and non-completions. Use `null` when the sum is unavailable. Retain all known spend when a history or ingest is incomplete. |
| `attempt_history`, `usage_complete` | Use `complete`, `incomplete` or `unknown` for the attempt roster, independently of usage coverage. Complete histories need consecutive attempt numbers starting at 1. Preserve the recorded numbers and any gaps in partial histories. Set `usage_complete` to `true` only when ingest and reporting cover the whole card. Use `false` for known incomplete coverage and `null` for unknown coverage. A confirmed empty, complete history with complete usage has zero spend. |
| `reflect` | Copy the isolated group counts and durations for all attempts, and the session timing and cache-read eqv breakdown where available. Use `null` for unavailable observations. |
| `first_verdict`, `verified` | Record the earliest completed verdict as `pass` or `fail`. Use `not_run` when you have confirmed no verdict completed, and `null` when unavailable. Record final verified completion as `true`, known non-completion as `false`, or `null` when unavailable. |

Keep the source reports local. The normalized format accepts these typed fields and declared
aliases and fingerprints. Keep transcripts, prompts, tool results, raw paths and credentials
out of both inputs. Base fingerprints on approved non-secret configuration and revision records.
Use observed fingerprints for summaries and attempts so a mismatch remains visible. Input
diagnostics show a location or sample and attempt number without quoting raw input or file paths.

### Synthetic runs

The bounded-output manifest represents two **verbose** repeats and one **compact** candidate,
modeled on the [tool-output fixture](#tool-output-fixture). The two presentations share a
verdict, tool limits and an execution profile. The summary numbers are fabricated. The setting
fingerprints distinguish the two presentations. Run from the repository root in a shell that
writes UTF-8 redirected stdout. The example uses Git Bash syntax. For PowerShell redirection,
use PowerShell 7.

```sh
fixtures=xtask/fixtures/paired-summary
scratch=$(mktemp -d)
manifest="$fixtures/synthetic-output-manifest.json"
summaries="$fixtures/synthetic-output-summaries.json"
for arm in baseline-1 baseline-2 candidate; do
  cargo --offline xtask paired-run export "$manifest" "$summaries" "$arm" >"$scratch/$arm.json" || exit
done
cargo --offline xtask paired-run repeat "$scratch/baseline-1.json" "$scratch/baseline-2.json"
cargo --offline xtask paired-run trial "$scratch/baseline-1.json" "$scratch/candidate.json"
cargo --offline xtask paired-run trial "$scratch/baseline-2.json" "$scratch/candidate.json"
```

Each comparison uses all three cards for billed eqv and timing, and the same two cards for the
first-verdict pass rate. `syn-unfinished` incurred spend and never reached a verdict. Its cost
counts in each arm's spend, and the card stays in the per-card denominator. Unknown or incomplete
usage makes a whole-card cost unavailable to `repeat` and `trial` even if an attempt has a known
subtotal.

The preset example projects the same fabricated numbers into a separate model-only trial.
It spends 320 and 340 eqv in the baselines and 175 in the candidate, including 40 on a failed
attempt and 25 on an unfinished card. There are two verified completions in each arm. The
candidate saves 72.5 and 82.5 eqv per verified completion against the two baselines, with a repeat
floor of 10. The synthetic analysis qualifies `syn-candidate` under the predeclared minimum of
three fully measured pairs. Missing coverage withholds that recommendation and preserves the
known priced subtotal. An arm with zero verified completions still reports its spend and has
no cost-per-completion value.

```sh
cargo --offline xtask paired-run export "$fixtures/synthetic-preset-manifest.json" \
  "$fixtures/synthetic-preset-summaries.json" preset-study >"$scratch/preset-study.json"
cargo --offline xtask paired-run preset-trial "$scratch/preset-study.json"
```

For a later bounded-output measurement, collect actual report numbers from two fresh verbose
runs and the compact run. Also record the delivered response byte counts and whether both
failure diagnostic streams were preserved, using the test procedure below. Use report eqv for
billed usage and the byte counts for response size. Interpretation of the
cost, timing and first-verdict deltas requires the real matched coverage and repeat differences.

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

## Initial launch footprint fixture

Run the runner fixture from the repository root with Cargo's dependencies already cached.

```sh
cargo test --offline --locked -q -p bosun-runner -- launch_context_footprint_ --nocapture
```

The fixture emits a JSON object with `repeated` and `deduplicated` arms for each provider.
It follows the linked-issue fixture above from the snapshot onward and builds both commands
using the existing Claude and Codex runner fixtures. The commands are inspected before spawn,
with synthetic context and session files in a temporary directory. Each provider keeps the
same model and effort settings, permissions, tool selectors, and MCP configuration in both arms.

| Field | Count and UTF-8 bytes |
| --- | --- |
| `card` | One user message without the linked issue section, including the verdict and attempt instructions. |
| `rules` | One Bosun system instruction text, read from Claude's prompt file or decoded from Codex's developer instructions. |
| `linked_issue` | The rendered linked issue entry and its allowed comment. Bytes include the section and comment formatting. |
| `tool_metadata` | Built-in tool names, MCP server names, named Bosun MCP tools, and explicit allow and deny selectors wherever the launch supplies them. Bytes sum individual entries without CLI delimiters and transport escaping. A named MCP tool uses its server-qualified name. |

In both providers the linked issue entries total 250 bytes with the repeated body and 186 bytes
after deduplication. The drop is 64 UTF-8 bytes, including the two newlines before the body.
All other fields match within each provider. The report contains counts and field names only.
Read the tool metadata fields individually because their entries can overlap.

`null` marks unavailable data, including Codex's built-in tool list and allow and deny selector
lists, provider-hidden prefixes, and server-side cache accounting. Tool descriptions and schemas
from provider discovery and provider serialization are outside the fixture's view.

Use this check before a live paired run to confirm the changed field and the fixed launch
settings. For a live comparison, hold the controls fixed within each provider, collect two
independent repeated-body baselines, and compare the deduplicated candidate with each baseline
using the paired-run procedure above. Use recorded provider usage for billed tokens, cache
usage, and eqv, and use recorded verdicts for accuracy.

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

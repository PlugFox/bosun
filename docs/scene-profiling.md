# Windows scene timings (#279)

The sample uses the seven-item local-file scene and the limit-and-resume scene. Earlier
measurements reported 95 s and 15 s in isolation, respectively. The seven-item scene took
226 s in the full suite and hit its 225 s deadline waiting for `flag7`. The full suite
uses a scene group capped at four workers. A fixture temp root inside a checkout also
caused Git to find the enclosing repository in a heat test.

## Reproduce the sample

Run this in PowerShell from the repository root. Set `$sceneParent` to an existing writable
directory on the drive to measure, outside every checkout. Use a fresh PowerShell session
for these environment variables. Leave test deadlines at their defaults.

```powershell
$sceneParent = 'D:\test-scratch'
$sceneTemp = Join-Path $sceneParent ('scene-profile-279-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $sceneTemp -ErrorAction Stop | Out-Null
git -C $sceneTemp rev-parse --is-inside-work-tree
if ($LASTEXITCODE -eq 0) { throw 'Choose a temp root outside every checkout' }

$env:TMP = $sceneTemp
$env:TEMP = $sceneTemp
$env:GIT_CONFIG_GLOBAL = '/dev/null'
$env:GIT_CONFIG_NOSYSTEM = '1'
$env:BOSUN_TEST_SCENE_PROFILE = '1'
Remove-Item Env:BOSUN_TEST_SLOWDOWN -ErrorAction SilentlyContinue

$sceneTests = 'test(=executor::tests::seven_items_end_done_or_needs_you_and_board_edits_take_effect) | test(=executor::tests::a_limit_parks_and_resumes_without_counting)'
foreach ($workers in 1, 2, 1, 2) {
    Write-Output "workers=$workers"
    $sceneOutput = cargo nextest run -p bosund --profile default --color never --success-output final --failure-output final --test-threads $workers -E $sceneTests 2>&1
    $sceneExit = $LASTEXITCODE
    $sceneOutput | ForEach-Object { $_.ToString() } |
        Select-String -Pattern 'scene profile:|^\s*(PASS|FAIL|Summary)\b' |
        ForEach-Object { $_.Line }
    if ($sceneExit -ne 0) {
        $sceneOutput | Select-Object -Last 30
        throw 'Scene run failed'
    }
}
```

The Git probe should report that it cannot find a repository. Nextest prints the two exact
test names and their elapsed times, then the captured profile line for each test. Keep output
capture enabled so that two workers can overlap. The nextest summary's wall time includes
its helper setup and test execution. Cargo's initial build of the test binaries precedes
that interval.

`elapsed_ms` covers the profiled scene from fixture construction through its assertions,
before teardown. `fixture_init_ms` covers the temp directory, store, listener, base Git
repository and initial configuration. `child_spawn_ms` sums calls to the harness's
contained spawner, including agent and verdict launches. `verdict_wait_ms` sums the time
awaiting the base and attempt verdict children after spawn. It includes time waiting while
the runner pumps output, up to exit or cancellation of that wait. Each phase prints its
sample count in parentheses. Direct Git launches, subprocesses started by the agent,
and the rest of the scene's execution contribute to elapsed time outside these sums.

## Measurements

Recorded on 2026-12-03 from `fb7d8b5` with the probe, on a 24-logical-CPU Windows host
(build 26300, Git 2.50.0.windows.1, nextest 0.9.152). Both environment variables pointed
to the same disposable directory on D: outside Git. Four preliminary invocations of
the same two tests lost some phase lines to output truncation. The table uses all four
subsequent invocations, in order, with two repetitions per worker count. All eight
recorded test executions passed.

| Run | Workers | Scene | Nextest test (s) | Scene elapsed (ms) | Fixture init (ms) | Child spawn (ms) | Verdict wait (ms) |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | Limit and resume | 4.134 | 4096.8 | 256.0 | 237.5 | 67.0 |
| 1 | 1 | Seven items | 21.745 | 21725.4 | 262.6 | 1372.4 | 700.8 |
| 2 | 2 | Limit and resume | 4.876 | 4826.2 | 346.1 | 299.6 | 76.3 |
| 2 | 2 | Seven items | 20.414 | 20391.2 | 371.0 | 1292.9 | 685.3 |
| 3 | 1 | Limit and resume | 4.227 | 4135.1 | 306.3 | 227.2 | 86.1 |
| 3 | 1 | Seven items | 24.287 | 24263.2 | 377.6 | 2521.7 | 692.2 |
| 4 | 2 | Limit and resume | 4.323 | 4279.1 | 285.5 | 230.7 | 66.0 |
| 4 | 2 | Seven items | 19.411 | 19369.0 | 265.1 | 1200.2 | 602.5 |

Nextest wall times were 26.244, 20.783, 28.900 and 19.828 s in run order. The sample
counts were stable. Each test performed one fixture initialization. The limit-and-resume
scene had five contained spawns and two verdict waits. The seven-item scene had 23
contained spawns and 14 verdict waits.

Fixture initialization took 1.2–1.8% of elapsed time in the seven-item scene and 6.2–7.4%
in the limit-and-resume scene. The three phases together accounted for 10.7–15.0% of
scene elapsed time. The longer scene's largest spawn total, 2.52 s, occurred with one
worker. Its verdict waits stayed within 0.60–0.70 s. The sample yielded no specific
fixture or launch change to compare, so this card adds timing only.

The limit-and-resume test was slower in both two-worker runs (4.32–4.88 s compared with
4.13–4.23 s). Its overlap with the longer scene lasted under five seconds. The earlier
four-worker full-suite timeouts therefore remain an open contention result. The evidence
favors keeping the fixture temp root outside every checkout, using one worker to
reproduce a timed-out scene, and comparing the existing executor step timings if the
full-suite slowdown recurs in a batch run.

## Probe test

Run `cargo xtask mutants mutant_follow_scene_profile_counts_wrong_phase` from the
repository root. `scene_fixture_reports_phase_timing` passed with 18 ms of spawn time
and 55 ms of verdict wait. It failed under the mutant with 73 ms attributed to spawn
and 0 ms to verdict wait.

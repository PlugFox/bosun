# Smoke-test a packaged board against an isolated Windows daemon.
[CmdletBinding(DefaultParameterSetName = 'Packaged')]
param(
    [Parameter(ParameterSetName = 'Packaged')][string]$FakeAgentPath,
    [Parameter(ParameterSetName = 'Packaged')][string]$BrowserPath,
    [Parameter(ParameterSetName = 'Packaged')][string]$EvidenceDirectory,
    [Parameter(ParameterSetName = 'Packaged')][ValidateRange(0, 180)][int]$ViewportSeconds = 0,
    [Parameter(ParameterSetName = 'Packaged')][string]$PackageManifest,
    [Parameter(ParameterSetName = 'Packaged')][switch]$CheckTests,
    [Parameter(Mandatory, ParameterSetName = 'Fixtures')][switch]$SelfTest,
    [Parameter(ParameterSetName = 'Fixtures', DontShow)]
    [ValidateSet('TestSelection', 'Restart')][string]$FixtureCase,
    [Parameter(ParameterSetName = 'Fixtures', DontShow)]
    [ValidateSet('AcceptEmptyShell', 'SkipBoardComparison', 'SkipMcpCard', 'SkipBotReply', 'SkipExactBatchAssertion',
        'AcceptZeroTests', 'OmitPauseAfterRestart')][string]$FixtureMutant
)

Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'

function Assert-Smoke($Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

function Assert-PackagedAssets([scriptblock]$GetAsset, [string]$Dist) {
    $shell = & $GetAsset '/'
    Assert-Smoke ($shell.Status -eq 200 -and $shell.Type -ceq 'text/html') 'Board root did not serve HTML.'
    $references = [regex]::Matches($shell.Body, '<(?:script|link)\b[^>]*?\s(?:src|href)\s*=\s*["'']([^"'']+)["'']')
    $paths = @($references | ForEach-Object { $_.Groups[1].Value } |
        Where-Object { $_ -cmatch '\.(?:m?js|css)(?:[?#]|$)' } | Sort-Object -Unique)
    # Mutant (mutant_board_smoke_accepts_empty_shell): treat the fallback HTML as a built shell.
    if ($FixtureMutant -eq 'AcceptEmptyShell' -and $paths.Count -eq 0) { return }
    Assert-Smoke (($paths -cmatch '\.m?js$') -and ($paths -cmatch '\.css$')) `
        'Board HTML is a stub or incomplete bundle. Build the Vite assets and rebuild bosund with --features web.'
    if ($Dist) { Assert-DistAsset $shell (Join-Path $Dist 'index.html') }
    foreach ($path in $paths) {
        Assert-Smoke ($path -cmatch '^/assets/[A-Za-z0-9_-]+-[A-Za-z0-9_-]+\.(?:m?js|css)$') `
            'Board HTML references a file outside the packaged Vite assets.'
        $asset = & $GetAsset $path
        $mime = if ($path.EndsWith('.css')) { 'text/css' } else { 'text/javascript' }
        Assert-Smoke ($asset.Status -eq 200 -and $asset.Type -ceq $mime -and
            -not [string]::IsNullOrWhiteSpace($asset.Body)) "Packaged asset $path is missing, empty or has the wrong content type."
        if ($Dist) { Assert-DistAsset $asset (Join-Path $Dist $path.TrimStart('/')) }
    }
}

function Assert-DistAsset($Asset, [string]$File) {
    $hash = (Get-FileHash -LiteralPath $File -Algorithm SHA256).Hash
    Assert-Smoke ($Asset.Hash -ceq $hash) "Served bytes differ from the tested dist for $([IO.Path]::GetFileName($File))."
    Write-Host "Packaged $([IO.Path]::GetFileName($File)) SHA256 $hash"
}

function Assert-BoardState([object[]]$Expected, [object[]]$Actual, [string]$Source, [switch]$Detail) {
    # Mutant (mutant_board_smoke_skips_board_comparison): skip comparing the browser to the other view.
    if ($FixtureMutant -eq 'SkipBoardComparison') { return }
    Assert-Smoke ($Expected.Count -eq $Actual.Count) "$Source card count differs from the browser."
    $fields = @('card', 'title', 'column')
    if ($Detail) { $fields += 'body' }
    for ($i = 0; $i -lt $Expected.Count; $i++) {
        $expectedRepo = $Expected[$i].PSObject.Properties['repo']
        $actualRepo = $Actual[$i].PSObject.Properties['repo']
        Assert-Smoke ((-not $expectedRepo -and -not $actualRepo) -or
            ($expectedRepo -and $actualRepo -and $expectedRepo.Value -ceq $actualRepo.Value)) `
            "$Source card $($Expected[$i].card) differs from the browser in repo."
        foreach ($field in $fields) {
            Assert-Smoke ($Expected[$i].$field -ceq $Actual[$i].$field) `
                "$Source card $($Expected[$i].card) differs from the browser in $field."
        }
    }
}

function Assert-McpCard($Expected, [scriptblock]$ShowCard) {
    # Mutant (mutant_run_board_smoke_skips_mcp_card): omit the MCP detail read and comparison.
    if ($FixtureMutant -eq 'SkipMcpCard') { return }
    $actual = & $ShowCard $Expected.card
    Assert-BoardState @($Expected) @($actual) 'MCP show' -Detail
}

function Assert-TelegramReply($Reply, [long]$Chat, [string]$ExpectedText) {
    # Mutant (mutant_follow_smoke_skips_bot_reply_assertion): trust the fixture without checking the actual Bot API reply.
    if ($FixtureMutant -eq 'SkipBotReply') { return }
    Assert-Smoke ($null -ne $Reply -and $Reply.chat_id -eq $Chat -and $Reply.text -is [string] -and
        $Reply.text.Length -le 3500 -and $Reply.text -cmatch $ExpectedText -and
        -not $Reply.PSObject.Properties['parse_mode'] -and $Reply.link_preview_options.is_disabled -eq $true) `
        "Telegram reply did not match the expected bounded plain text for chat $Chat."
}

function Assert-ExactBatchResult($Batch, [string]$Commit, [string]$State) {
    # Mutant (mutant_next_packaged_smoke_skips_exact_batch_assertion): accept a missing or mismatched exact result.
    if ($FixtureMutant -ceq 'SkipExactBatchAssertion') { return }
    Assert-Smoke ($null -ne $Batch -and $Batch.current_commit -ceq $Commit -and
        $null -ne $Batch.check -and $Batch.check.commit -ceq $Commit -and $Batch.check.state.type -ceq $State) `
        "Full check did not match exact commit $Commit in state $State."
}

function ConvertTo-SmokeShellPath([string]$Path) {
    "'" + $Path.Replace('\', '/').Replace("'", "'\''") + "'"
}

function Assert-FixtureFails([scriptblock]$Check, [string]$Message) {
    try { & $Check } catch {
        if ($_.Exception.Message -like "*$Message*") { return }
        throw
    }
    throw "Fixture should have failed with '$Message'."
}

function Assert-NamedTest([string]$Name, [string[]]$Output, [int]$ExitCode) {
    Assert-Smoke ($ExitCode -eq 0) "Selected test $Name failed (exit $ExitCode)."
    # Mutant (mutant_next_gate_accepts_zero_tests): trust Cargo's exit code for an empty selection.
    if ($FixtureMutant -ceq 'AcceptZeroTests') { return }
    $summary = @($Output -cmatch '^test result: ok\. 1 passed; 0 failed; 0 ignored;')
    Assert-Smoke ($summary.Count -eq 1 -and "test $Name ... ok" -cin $Output) `
        "Selected test $Name did not execute exactly once."
    [pscustomobject]@{ test = $Name; passed = 1; result = $summary[0] }
}

function Assert-PausedFirstTick($Progress, [object[]]$Ready, [string]$Tip, [string]$Base, [bool]$RecipeStarted) {
    # Mutant (mutant_next_gate_omits_pause_after_restart): proceed without proving the first tick held Ready work.
    if ($FixtureMutant -ceq 'OmitPauseAfterRestart') { return }
    Assert-Smoke ($Progress.repo -ceq 'demo' -and $Progress.queue_control.paused -eq $true -and
        $Progress.queue_control.identity_paused -eq $false -and $Progress.ready_wait.reason -ceq 'manual_pause' -and
        $null -eq $Progress.ready_wait.candidate -and ($Ready.card -join ',') -ceq '328,329' -and
        @($Ready | Where-Object { $_.column -cne 'Ready' -or ($_.PSObject.Properties['state'] -and $_.state) }).Count -eq 0 -and
        $Tip -ceq $Base -and -not $RecipeStarted) 'The first tick after restart did not preserve the paused Ready queue.'
}

function Test-NextReleaseFixture {
    if ($FixtureCase -ceq 'TestSelection') {
        $name = 'fixture::named_test'
        $green = 'running 1 test', "test $name ... ok", 'test result: ok. 1 passed; 0 failed; 0 ignored; 2 filtered out'
        $null = Assert-NamedTest $name $green 0
        Assert-FixtureFails { Assert-NamedTest $name @('running 0 tests',
            'test result: ok. 0 passed; 0 failed; 0 ignored; 3 filtered out') 0 } 'did not execute exactly once'
        Assert-FixtureFails { Assert-NamedTest 'fixture::missing' $green 0 } 'did not execute exactly once'
    } else {
        $progress = @{ repo = 'demo'; queue_control = @{ paused = $true; identity_paused = $false }
            ready_wait = @{ reason = 'manual_pause'; candidate = $null } }
        $ready = @([pscustomobject]@{ card = 328; column = 'Ready' }, [pscustomobject]@{ card = 329; column = 'Ready' })
        Assert-PausedFirstTick $progress $ready 'base' 'base' $false
        $progress.queue_control.paused = $false
        Assert-FixtureFails { Assert-PausedFirstTick $progress $ready 'base' 'base' $false } 'first tick after restart'
        $progress.queue_control.paused = $true
        $ready[0].column = 'In progress'
        Assert-FixtureFails { Assert-PausedFirstTick $progress $ready 'base' 'base' $false } 'first tick after restart'
    }
}

function Invoke-SelectedTests([string]$Evidence) {
    $checks = @(
        @{ crate = 'xtask'; target = '--bin', 'xtask'; name = 'board_smoke::next_release_smoke_rejects_missing_named_tests' },
        @{ crate = 'xtask'; target = '--bin', 'xtask'; name = 'board_smoke::next_release_smoke_requires_a_paused_first_tick' },
        @{ crate = 'xtask'; target = '--bin', 'xtask'; name = 'board_smoke::smoke_fixtures_reject_the_stub_and_mismatched_cards' },
        @{ crate = 'xtask'; target = '--bin', 'xtask'; name = 'windows_upgrade_readiness::windows_upgrade_readiness_requires_the_exact_package_shim' },
        @{ crate = 'bosun-mcp'; target = '--bin', 'bosun-mcp'; name = 'board::tests::batch_status::board_batch_status_keeps_a_historical_pass_separate_from_the_tip' },
        @{ crate = 'bosun-mcp'; target = '--bin', 'bosun-mcp'; name = 'board::tests::summary::board_card_summary_projects_an_exact_card_from_a_large_import' },
        @{ crate = 'bosund'; target = '--bin', 'bosund', '--features', 'web,synthetic-smoke'; name = 'executor::tests::durable_pause::web_repo_pause_resume_finishes_active_work_and_survives_restart' },
        @{ crate = 'bosund'; target = '--bin', 'bosund', '--features', 'web,synthetic-smoke'; name = 'web::tests::progress::progress_uses_the_background_tip_observation_and_exact_batch_history' },
        @{ crate = 'bosund'; target = '--bin', 'bosund', '--features', 'web,synthetic-smoke'; name = 'web::tests::reflect::web_execution_profiles_match_cli_delivery_across_ranges_and_repositories' },
        @{ crate = 'bosund'; target = '--bin', 'bosund', '--features', 'web,synthetic-smoke'; name = 'web::tests::write::history_restore_preserves_done_card_across_paged_views' },
        @{ crate = 'bosund'; target = '--bin', 'bosund', '--features', 'web,synthetic-smoke'; name = 'web::tests::notifications::notification_routing_preview_matches_admission_for_each_repo_and_event' },
        @{ crate = 'bosund'; target = '--bin', 'bosund', '--features', 'web,synthetic-smoke'; name = 'telegram_bot::tests::delivery_report_tests::telegram_delivery_report_matches_reflect_and_sends_inline_webp' }
    )
    $previousGlobal = $env:GIT_CONFIG_GLOBAL
    $previousSystem = $env:GIT_CONFIG_NOSYSTEM
    Push-Location (Split-Path -Parent $PSScriptRoot)
    try {
        $env:GIT_CONFIG_GLOBAL = 'NUL'
        $env:GIT_CONFIG_NOSYSTEM = '1'
        $results = @(foreach ($check in $checks) {
            $argsForCargo = @('test', '--locked', '-p', $check.crate) + $check.target + @('--', $check.name, '--exact')
            $output = @(& cargo @argsForCargo)
            $exitCode = $LASTEXITCODE
            $output | ForEach-Object { Write-Host $_ }
            Assert-NamedTest $check.name $output $exitCode
        })
        [IO.File]::WriteAllText((Join-Path $Evidence 'selected-tests.json'), (ConvertTo-Json -InputObject $results -Depth 3))
    } finally {
        Pop-Location
        $env:GIT_CONFIG_GLOBAL = $previousGlobal
        $env:GIT_CONFIG_NOSYSTEM = $previousSystem
    }
}

function Test-Fixtures {
    $shell = [pscustomobject]@{ Status = 200; Type = 'text/html'; Body = @'
<!doctype html><div id="app"></div><script type="module" src="/assets/index-draft123.js"></script>
<link rel="stylesheet" href="/assets/index-board456.css">
'@ }
    $responses = @{
        '/' = $shell
        '/assets/index-draft123.js' = [pscustomobject]@{ Status = 200; Type = 'text/javascript'; Body = 'export {}' }
        '/assets/index-board456.css' = [pscustomobject]@{ Status = 200; Type = 'text/css'; Body = 'body {}' }
    }
    $fetch = { param($Path) $responses[$Path] }
    Assert-PackagedAssets $fetch
    $stub = [pscustomobject]@{ Status = 200; Type = 'text/html'; Body = '<!doctype html><title>Bosun</title><main id="app"></main>' }
    Assert-FixtureFails { Assert-PackagedAssets { $stub } } 'Board HTML is a stub'
    $responses['/assets/index-board456.css'].Status = 404
    Assert-FixtureFails { Assert-PackagedAssets $fetch } 'Packaged asset /assets/index-board456.css is missing'

    $browser = [pscustomobject]@{ card = 7; repo = 'demo'; title = 'Edited draft'; column = 'Backlog'; body = 'Edited body.' }
    $mcp = $browser.PSObject.Copy()
    Assert-BoardState @($browser) @($mcp) 'MCP' -Detail
    $mcp.column = 'Ready'
    Assert-FixtureFails { Assert-BoardState @($browser) @($mcp) 'MCP' } 'MCP card 7 differs from the browser in column'
    $mcp.column = 'Backlog'
    $mcp.card = 8
    Assert-FixtureFails { Assert-BoardState @($browser) @($mcp) 'MCP' } 'MCP card 7 differs from the browser in card'
    $mcp.card = 7
    $mcp.body = 'Old body.'
    Assert-FixtureFails { Assert-McpCard $browser { $mcp } } 'MCP show card 7 differs from the browser in body'
    $mcp.body = $browser.body
    Assert-McpCard $browser { param($Card) Assert-Smoke ($Card -eq 7) 'MCP requested the wrong ID.'; $mcp }

    $bot = [pscustomobject]@{ chat_id = 101; text = 'Attention: 0 cards'; link_preview_options = @{ is_disabled = $true } }
    $expectedText = '\AAttention: 0 cards\z'
    Assert-TelegramReply $bot 101 $expectedText
    Assert-FixtureFails { Assert-TelegramReply $null 101 $expectedText } 'Telegram reply did not match'
    Assert-FixtureFails { Assert-TelegramReply $bot 102 $expectedText } 'Telegram reply did not match'
    $bot.text = 'Unexpected private card title'
    Assert-FixtureFails { Assert-TelegramReply $bot 101 $expectedText } 'Telegram reply did not match'

    $commit = ('a' * 39) + 'b'
    $exact = @{ commit = $commit; state = @{ type = 'passed' } }
    $batch = @{ current_commit = $commit; check = $exact }
    Assert-ExactBatchResult $batch $commit 'passed'
    # Keep the abbreviation identical so a prefix comparison cannot pass this fixture.
    $exact.commit = ('a' * 39) + 'c'
    Assert-FixtureFails { Assert-ExactBatchResult $batch $commit 'passed' } 'Full check did not match exact commit'
    $batch.check = $null
    Assert-FixtureFails { Assert-ExactBatchResult $batch $commit 'passed' } 'Full check did not match exact commit'
    Write-Host 'Board smoke fixtures passed.'
}

function Start-SmokeProcess([string]$File, [string[]]$Arguments, $Fixture, [string]$Directory = $Fixture.Root, [switch]$Browser) {
    $start = [Diagnostics.ProcessStartInfo]::new($File)
    $start.WorkingDirectory = $Directory
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    if ($start.PSObject.Properties['ArgumentList']) {
        foreach ($argument in $Arguments) { $start.ArgumentList.Add($argument) }
    } else {
        # Windows PowerShell uses the Windows command line quoting rules.
        $start.Arguments = ($Arguments | ForEach-Object { '"' + ($_ -replace '(\\*)("|$)', '$1$1$2' -replace '"', '\"') + '"' }) -join ' '
    }
    # Keep the child processes independent of the caller's accounts and tool configuration.
    if ($Browser) {
        # Chromium needs the Windows environment to launch its sandboxes. Its profile and
        # cache are bound to the disposable --user-data-dir in the driver.
        $start.EnvironmentVariables['TEMP'] = $Fixture.Root
        $start.EnvironmentVariables['TMP'] = $Fixture.Root
        return [Diagnostics.Process]::Start($start)
    }
    $start.EnvironmentVariables.Clear()
    foreach ($name in @('SystemRoot', 'SystemDrive', 'WINDIR', 'ComSpec', 'PATHEXT', 'USERNAME')) {
        $value = [Environment]::GetEnvironmentVariable($name)
        if ($value) { $start.EnvironmentVariables[$name] = $value }
    }
    $start.EnvironmentVariables['PATH'] = "$($Fixture.Bin);$(Split-Path -Parent $Fixture.Git);$([Environment]::SystemDirectory)"
    foreach ($name in @('HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'TEMP', 'TMP')) {
        $start.EnvironmentVariables[$name] = $Fixture.Root
    }
    $start.EnvironmentVariables['GIT_CONFIG_NOSYSTEM'] = '1'
    $start.EnvironmentVariables['GIT_CONFIG_GLOBAL'] = 'NUL'
    $start.EnvironmentVariables['GIT_TERMINAL_PROMPT'] = '0'
    $start.EnvironmentVariables['GIT_ALLOW_PROTOCOL'] = 'file'
    $start.EnvironmentVariables['BOSUN_ENDPOINT'] = $Fixture.Endpoint
    $start.EnvironmentVariables['BOSUN_OPERATOR_FILE'] = $Fixture.Operator
    # Windows PowerShell's redirected writer inherits the console code page. A UTF-8 BOM
    # before the first JSON-RPC request makes the MCP initialize request invalid.
    $previousInputEncoding = [Console]::InputEncoding
    try {
        [Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
        [Diagnostics.Process]::Start($start)
    } finally {
        [Console]::InputEncoding = $previousInputEncoding
    }
}

function Stop-SmokeProcess([Diagnostics.Process]$Process) {
    if ($null -eq $Process) { return }
    try {
        if (-not $Process.HasExited) {
            try { $Process.Kill() } catch { if (-not $Process.HasExited) { throw } }
            Assert-Smoke ($Process.WaitForExit(5000)) 'A smoke process failed to stop.'
        }
    } finally {
        $Process.Dispose()
    }
}

function Invoke-SmokeCommand($File, $Arguments, $Fixture, $Directory = $Fixture.Root, [int]$Timeout = 10000, [switch]$Browser) {
    $process = Start-SmokeProcess $File $Arguments $Fixture $Directory -Browser:$Browser
    try {
        $process.StandardInput.Close()
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        $name = [IO.Path]::GetFileName($File)
        Assert-Smoke ($process.WaitForExit($Timeout) -and $stdout.Wait(1000) -and $stderr.Wait(1000)) "$name timed out."
        Assert-Smoke ($process.ExitCode -eq 0) "$name failed with exit code $($process.ExitCode). $($stderr.Result)"
        $stdout.Result
    } finally {
        Stop-SmokeProcess $process
    }
}

function Wait-BoardOrigin([Diagnostics.Process]$Daemon) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($clock.ElapsedMilliseconds -lt 30000) {
        $line = $Daemon.StandardError.ReadLineAsync()
        if (-not $line.Wait([Math]::Max(0, 30000 - [int]$clock.ElapsedMilliseconds))) { break }
        if ($null -eq $line.Result) { break }
        if ($line.Result -cmatch '^bosund: board HTTP at (http://127\.0\.0\.1:[1-9][0-9]{0,4}) \(web token file ') {
            return $Matches[1]
        }
    }
    throw 'The disposable daemon did not announce a loopback listener within 30 seconds. Check that bosund was built with --features web,synthetic-smoke and can start locally.'
}

function ConvertFrom-SmokeJson([string]$Text, [string]$Source) {
    try { ,(ConvertFrom-Json -InputObject $Text) } catch { throw "$Source returned invalid JSON." }
}

function Assert-RpcEnvelope($Reply, [int]$Id, [string]$Operation) {
    Assert-Smoke ($null -ne $Reply -and $Reply.jsonrpc -ceq '2.0' -and $Reply.id -eq $Id) `
        "$Operation returned an invalid JSON-RPC envelope."
}

function Get-RpcResult($Reply, [string]$Operation) {
    Assert-Smoke ($null -ne $Reply.PSObject.Properties['result'] -and $null -ne $Reply.result) `
        "$Operation failed."
    ,$Reply.result
}

function Invoke-BoardHttp($Web, [string]$Path, [string]$Json, [string]$Origin = $Web.Origin, [switch]$NoCookie) {
    $method = if ($Json) { [Net.Http.HttpMethod]::Post } else { [Net.Http.HttpMethod]::Get }
    $request = [Net.Http.HttpRequestMessage]::new($method, "$($Web.Origin)$Path")
    try {
        if ($Json) {
            $request.Headers.Authorization = [Net.Http.Headers.AuthenticationHeaderValue]::new('Bearer', $Web.Token)
            $request.Headers.Add('Origin', $Origin)
            if ($Path -eq '/rpc' -and $Web.Cookie -and -not $NoCookie) { $request.Headers.Add('Cookie', $Web.Cookie) }
            $request.Content = [Net.Http.StringContent]::new($Json, [Text.Encoding]::UTF8, 'application/json')
        }
        $response = $Web.Client.SendAsync($request).GetAwaiter().GetResult()
        try {
            $mime = $response.Content.Headers.ContentType
            $bytes = $response.Content.ReadAsByteArrayAsync().GetAwaiter().GetResult()
            $sha = [Security.Cryptography.SHA256]::Create()
            try { $hash = [BitConverter]::ToString($sha.ComputeHash($bytes)).Replace('-', '') } finally { $sha.Dispose() }
            [pscustomobject]@{
                Status = [int]$response.StatusCode
                Type = $(if ($mime) { $mime.MediaType })
                Body = [Text.Encoding]::UTF8.GetString($bytes)
                Hash = $hash
                SetCookie = $(if ($response.Headers.Contains('Set-Cookie')) { $response.Headers.GetValues('Set-Cookie') -join "`n" })
            }
        } finally { $response.Dispose() }
    } catch {
        throw "Board HTTP request to $Path failed."
    } finally { $request.Dispose() }
}

function Invoke-BoardRpc($Web, [string]$Method, [hashtable]$Params) {
    $id = ++$Web.NextId
    $request = @{ jsonrpc = '2.0'; id = $id; method = $Method; params = $Params }
    $response = Invoke-BoardHttp $Web '/rpc' ($request | ConvertTo-Json -Depth 8 -Compress)
    Assert-Smoke ($response.Status -eq 200 -and $response.Type -ceq 'application/json') `
        "Board HTTP $Method returned status $($response.Status) or an unexpected content type."
    $reply = ConvertFrom-SmokeJson $response.Body "Board HTTP $Method"
    Assert-RpcEnvelope $reply $id "Board HTTP $Method"
    $reply
}

function Read-BoardRpc($Web, [string]$Method, [hashtable]$Params) {
    Get-RpcResult (Invoke-BoardRpc $Web $Method $Params) $Method
}

function Send-McpLine($Mcp, [hashtable]$Message) {
    $Mcp.Process.StandardInput.WriteLine(($Message | ConvertTo-Json -Depth 8 -Compress))
    $Mcp.Process.StandardInput.Flush()
}

function Invoke-McpRpc($Mcp, [string]$Method, [hashtable]$Params) {
    $id = ++$Mcp.NextId
    Send-McpLine $Mcp @{ jsonrpc = '2.0'; id = $id; method = $Method; params = $Params }
    $line = $Mcp.Process.StandardOutput.ReadLineAsync()
    Assert-Smoke ($line.Wait(10000) -and $null -ne $line.Result) "MCP $Method did not return a reply."
    $reply = ConvertFrom-SmokeJson $line.Result "MCP $Method"
    Assert-RpcEnvelope $reply $id "MCP $Method"
    $reply
}

function Open-Mcp($Fixture, [string]$Identity, [switch]$Drafts) {
    $arguments = @('board', '--identity', $Identity, '--endpoint', $Fixture.Endpoint)
    if ($Drafts) { $arguments += '--allow-backlog-create' }
    $process = Start-SmokeProcess $Fixture.Mcp $arguments $Fixture
    try {
        $null = $process.StandardError.BaseStream.CopyToAsync([IO.Stream]::Null)
        $mcp = @{ Process = $process; NextId = 0; Identity = $Identity }
        $init = Invoke-McpRpc $mcp 'initialize' @{
            protocolVersion = '2025-06-18'; capabilities = @{}; clientInfo = @{ name = 'board-smoke'; version = '1' }
        }
        $server = Get-RpcResult $init 'MCP initialize'
        Assert-Smoke ($server.protocolVersion -ceq '2025-06-18' -and $null -ne $server.capabilities.tools) `
            'MCP initialize did not negotiate board tool support.'
        Send-McpLine $mcp @{ jsonrpc = '2.0'; method = 'notifications/initialized' }
        $mcp
    } catch {
        Stop-SmokeProcess $process
        throw
    }
}

function Invoke-McpTool($Mcp, [string]$Name, [hashtable]$Arguments) {
    Invoke-McpRpc $Mcp 'tools/call' @{ name = $Name; arguments = $Arguments }
}

function Get-McpBoardResult($Mcp, [string]$Name, [hashtable]$Arguments) {
    $reply = Invoke-McpTool $Mcp $Name $Arguments
    $result = Get-RpcResult $reply "MCP $Name"
    Assert-Smoke ($result.isError -eq $false) "MCP $Name returned a tool error."
    $data = $result.structuredContent
    Assert-Smoke ($data.identity -ceq $Mcp.Identity) "MCP $Name returned the wrong identity."
    $data
}

function Get-BrowserCards($Web) {
    Get-RpcResult (Invoke-BoardRpc $Web 'card.list' @{ identity = 'primary' }) 'Browser list'
}

function Get-BrowserCard($Web, $Card) {
    Get-RpcResult (Invoke-BoardRpc $Web 'card.show' @{ identity = 'primary'; card = $Card }) 'Browser show'
}

function Read-SmokeCli($Fixture, [string[]]$Arguments) {
    $options = @('--config', $Fixture.Config, '--endpoint', $Fixture.Endpoint, '--identity', 'primary', '--format', 'json')
    ConvertFrom-SmokeJson (Invoke-SmokeCommand $Fixture.Bosun ($options + $Arguments) $Fixture) 'Named-pipe CLI'
}

function Assert-BoardViews($Fixture, $Web, $Mcp, $BrowserCard, [int]$Count) {
    $browserList = Get-BrowserCards $Web
    $cliList = Read-SmokeCli $Fixture @('card', 'list')
    $mcpList = (Get-McpBoardResult $Mcp 'board_list_cards' @{}).cards
    Assert-Smoke ($browserList.Count -eq $Count) 'Browser list returned an unexpected number of cards.'
    Assert-BoardState $browserList $cliList 'CLI list'
    Assert-BoardState $browserList $mcpList 'MCP list'

    $cliCard = Read-SmokeCli $Fixture @('card', 'show', [string]$BrowserCard.card)
    Assert-BoardState @($BrowserCard) @($cliCard) 'CLI show' -Detail
    Assert-McpCard $BrowserCard { param($Card) (Get-McpBoardResult $Mcp 'board_show_card' @{ card = $Card }).card }
}

function Get-BoardPage($Web, [string]$Column, [string]$Cursor) {
    $query = @{ identity = 'primary'; repo = 'demo'; column = $Column; limit = 50 }
    if ($Cursor) { $query.cursor = $Cursor }
    Read-BoardRpc $Web 'card.page' $query
}

function Test-RejectedPlacement($Web, $Placement, $Card) {
    $request = @{ jsonrpc = '2.0'; id = 1; method = 'card.place'; params = $Placement } | ConvertTo-Json -Depth 8 -Compress
    # Exclude opaque cursors from the comparison and keep rows, ranks and card history.
    $snapshot = {
        $backlog = Get-BoardPage $Web 'Backlog'
        $ready = Get-BoardPage $Web 'Ready'
        @($backlog.total, $backlog.rows, $ready.total, $ready.rows, (Get-BrowserCard $Web $Card.card)) |
            ConvertTo-Json -Depth 16 -Compress
    }
    $before = & $snapshot
    $wrongOrigin = Invoke-BoardHttp $Web '/rpc' $request 'https://fixture.invalid'
    Assert-Smoke ($wrongOrigin.Status -eq 403) 'Placement with a foreign origin was not refused with HTTP 403.'
    Assert-Smoke ((& $snapshot) -ceq $before) 'Placement with a foreign origin changed fixture state.'
    $noCookie = Invoke-BoardHttp $Web '/rpc' $request -NoCookie
    Assert-Smoke ($noCookie.Status -eq 401) 'Placement without the browser cookie was not refused with HTTP 401.'
    Assert-Smoke ((& $snapshot) -ceq $before) 'Placement without the browser cookie changed fixture state.'
    Write-Host 'Placement admission: foreign origin 403, missing cookie 401, card history and both columns unchanged.'
}

function Test-BoardPlacement($Web, $Source, $Anchor) {
    $backlog = Get-BoardPage $Web 'Backlog'
    Assert-Smoke ($backlog.total -eq 52 -and $backlog.rows.Count -eq 50) 'Backlog did not start with a bounded page of 50/52.'
    $last = Get-BoardPage $Web 'Backlog' $backlog.next_cursor
    $ids = @($backlog.rows.card) + @($last.rows.card)
    Assert-Smoke ($last.rows.Count -eq 2 -and $last.total -eq 52 -and
        $null -eq $last.PSObject.Properties['next_cursor'] -and
        @($ids | Sort-Object -Unique).Count -eq 52) 'Backlog continuation omitted or repeated cards.'

    $placement = @{
        identity = 'primary'; card = $Source.card; source = 'Backlog'
        source_guard = $Source.placement_guard
        target = @{ type = 'before'; anchor = $Anchor.card; guard = $Anchor.placement_guard }
    }
    $preview = Read-BoardRpc $Web 'card.ready_preview' $placement
    Assert-Smoke ($preview.card -eq $Source.card -and $preview.repo -eq 'demo') 'Ready preview returned the wrong card or repository.'
    $placement.column = 'Ready'
    $placement.ready_preview_guard = $preview.guard
    Test-RejectedPlacement $Web $placement $Source
    $placed = Read-BoardRpc $Web 'card.place' $placement
    Assert-Smoke ($placed.card -eq $Source.card) 'Placement returned the wrong card.'
    $ready = Get-BoardPage $Web 'Ready'
    Assert-Smoke (($ready.rows.card -join ',') -ceq "$($Source.card),$($Anchor.card)" -and
        $ready.rows[0].rank -lt $ready.rows[1].rank) 'Atomic placement did not put the source ahead of the Ready anchor.'
    $stale = Invoke-BoardRpc $Web 'card.place' $placement
    Assert-Smoke ($stale.error.code -eq -32007) 'Repeating the stale placement did not return a conflict.'
    $stalePage = Invoke-BoardRpc $Web 'card.page' @{
        identity = 'primary'; repo = 'demo'; column = 'Backlog'; limit = 50; cursor = $backlog.next_cursor
    }
    Assert-Smoke ($stalePage.error.code -eq -32008) 'Placement did not invalidate the old Backlog cursor.'
    $remaining = Get-BoardPage $Web 'Backlog'
    $tail = Get-BoardPage $Web 'Backlog' $remaining.next_cursor
    Assert-Smoke ($remaining.total -eq 51 -and $tail.rows.Count -eq 1 -and
        $Source.card -notin (@($remaining.rows.card) + @($tail.rows.card))) 'Fresh Backlog pages retained the placed card.'
    Assert-BoardState $ready.rows (Get-BoardPage $Web 'Ready').rows 'Ready after stale placement'
    Write-Host 'Backlog pagination 50+2, then 50+1 after guarded placement; stale placement and cursor refused.'
}

function Test-DoneHistory($Web) {
    $ids = [Collections.Generic.List[long]]::new()
    $sizes = @()
    $cursor = ''
    do {
        $page = Get-BoardPage $Web 'Done' $cursor
        Assert-Smoke ($page.total -eq 276 -and $page.rows.Count -le 50) 'Done did not report 276 cards with a bounded page.'
        $sizes += $page.rows.Count
        foreach ($row in $page.rows) { $ids.Add($row.card) }
        $cursor = $page.PSObject.Properties['next_cursor']
        if ($cursor) { $cursor = $cursor.Value }
    } while ($cursor -and $sizes.Count -lt 6)
    $expected = @(275..1) + @(276)
    Assert-Smoke (-not $cursor -and ($sizes -join ',') -ceq '50,50,50,50,50,26' -and
        ($ids -join ',') -ceq ($expected -join ',')) 'Done continuation lost ordering, skipped cards or repeated tied rows.'
    $old = Get-BrowserCard $Web 1
    Assert-Smoke ($old.column -ceq 'Done' -and $old.body -ceq 'Synthetic delivery 1.') 'An old Done card was unavailable by ID.'
    Write-Host 'Done history: 276 rows across 50+50+50+50+50+26; oldest timed card C-1 resolves by ID.'
    $old
}

function Assert-McpDonePages($Web, $Mcp, $OldCard) {
    $query = @{ repo = 'demo'; column = 'Done'; limit = 50 }
    $firstHttp = Get-BoardPage $Web 'Done'
    $firstMcp = Get-McpBoardResult $Mcp 'board_page_cards' $query
    Assert-Smoke ($firstMcp.total -eq $firstHttp.total -and $firstMcp.next_cursor -ceq $firstHttp.next_cursor) `
        'The first MCP Done page disagrees with the HTTP count or continuation.'
    Assert-BoardState $firstHttp.rows $firstMcp.rows 'MCP first Done page'

    $secondHttp = Get-BoardPage $Web 'Done' $firstMcp.next_cursor
    $secondMcp = Get-McpBoardResult $Mcp 'board_page_cards' ($query + @{ cursor = $firstHttp.next_cursor })
    Assert-Smoke ($secondMcp.total -eq $secondHttp.total -and $secondMcp.next_cursor -ceq $secondHttp.next_cursor) `
        'The second MCP Done page disagrees with the HTTP count or continuation.'
    Assert-BoardState $secondHttp.rows $secondMcp.rows 'MCP second Done page'
    Assert-Smoke ($secondMcp.rows[0].card -eq 225 -and $secondMcp.rows[0].card -notin $firstMcp.rows.card) `
        'The second MCP Done page did not continue beyond the recent 50 cards.'

    $match = Get-McpBoardResult $Mcp 'board_page_cards' ($query + @{ search = "C-$($OldCard.card)" })
    Assert-Smoke ($match.total -eq 1 -and $match.rows[0].card -eq $OldCard.card) `
        'MCP paging could not resolve the oldest timed Done card by exact ID.'
}

function Test-RepositorySettings($Fixture, $Web) {
    $scope = @{ identity = 'primary'; repo = 'demo' }
    $before = Read-BoardRpc $Web 'repo.settings.get' $scope
    $hash = (Get-FileHash -LiteralPath $Fixture.Config).Hash
    $edit = $scope + @{ revision = $before.revision; edits = @{ priority = @{ type = 'set'; value = 17 } } }
    $preview = Read-BoardRpc $Web 'repo.settings.preview' $edit
    $stillCurrent = Read-BoardRpc $Web 'repo.settings.get' $scope
    Assert-Smoke ($preview.configured.priority -eq 17 -and $preview.effective.priority.value -eq 17 -and
        $stillCurrent.revision -ceq $before.revision -and $stillCurrent.effective.priority.value -eq 0 -and
        (Get-FileHash -LiteralPath $Fixture.Config).Hash -ceq $hash) 'Settings preview changed the fixture or returned the wrong priority.'
    $applied = Read-BoardRpc $Web 'repo.settings.apply' $edit
    $after = Read-BoardRpc $Web 'repo.settings.get' $scope
    Assert-Smoke ($applied.reload.type -ceq 'effective' -and -not $applied.restart_pending -and
        $after.revision -cne $before.revision -and $after.revision -ceq $applied.revision -and
        $after.effective.priority.value -eq 17) 'Explicit settings save did not load priority 17.'
    $stale = Invoke-BoardRpc $Web 'repo.settings.apply' $edit
    Assert-Smoke ($stale.error.code -eq -32009) 'Settings accepted a stale revision.'
    Write-Host 'Repository priority: preview 0 -> 17 without writing, explicit save effective, stale revision refused.'
}

function Test-CleanupRefusal($Fixture, $Web) {
    $null = Invoke-SmokeCommand $Fixture.Node @((Join-Path $PSScriptRoot 'board-smoke-seed.mjs'), 'cleanup', $Fixture.Root,
        [string]$Fixture.Now, $Fixture.Base) $Fixture
    $scope = @{ identity = 'primary'; repo = 'demo' }
    $inventory = Read-BoardRpc $Web 'cleanup.inventory' $scope
    $path = Join-Path $Fixture.Root 'worktrees/demo-1'
    $candidate = @($inventory.entries | Where-Object { $_.path -eq $path })
    $reasons = ($inventory.entries | ForEach-Object { "$([IO.Path]::GetFileName($_.path))/$($_.reason)" }) -join ', '
    Assert-Smoke ($inventory.apply_supported -and $candidate.Count -eq 1 -and $candidate[0].repo -ceq 'demo' -and
        $candidate[0].reason -ceq 'empty_quarantine') `
        "Cleanup did not return the scoped empty quarantine candidate (matching paths: $($candidate.Count), inventory: $reasons)."
    $id = $candidate[0].PSObject.Properties['candidate_id']
    if ($id) {
        $id = $id.Value
    } else {
        # Exercise the confirmation gate even on a filesystem that withholds an opaque preview ID.
        Write-Host 'Cleanup inventory did not issue a pinned preview ID; using a synthetic ID for the confirmation refusal.'
        $id = '0123456789abcdef0123456789abcdef.0123456789abcdef0123456789abcdef'
    }
    $refusal = Read-BoardRpc $Web 'cleanup.apply' ($scope + @{ candidate_id = $id; confirm = $false })
    Assert-Smoke ($refusal.type -ceq 'refused' -and $refusal.reason.type -ceq 'confirmation_required' -and
        (Test-Path -LiteralPath $path -PathType Container) -and
        (Test-Path -LiteralPath "$path.quarantined" -PathType Leaf)) 'Unconfirmed cleanup failed to preserve the quarantine and marker.'
    Write-Host 'Cleanup: the demo quarantine was visible and an unconfirmed removal preserved it and its marker.'
}

function Test-RunReport($Fixture, $Web) {
    $now = [DateTimeOffset]::FromUnixTimeMilliseconds($Fixture.Now)
    $from = $now.AddDays(-7)
    $report = Read-BoardRpc $Web 'reflect.get' @{
        identity = 'primary'; repo = 'demo'; from_ms = $from.ToUnixTimeMilliseconds(); to_ms = $Fixture.Now
    }
    $api = Read-SmokeCli $Fixture @('reflect', '--repo', 'demo', '--since', $from.ToString('o'), '--until', $now.ToString('o'))
    Assert-Smoke ($report.groups.Count -eq 1 -and $api.groups.Count -eq 1) 'The synthetic report did not return a single attempt group.'
    $groups = @($report.groups[0], $api.groups[0])
    foreach ($group in $groups) {
        Assert-Smoke ($group.items -eq 274 -and $group.attempts -eq 275 -and $group.timed_attempts -eq 275 -and
            $group.wall_ms -eq 412500) 'Run analysis attempt counts or wall time differ from the seeded runs.'
    }
    $bins = @($report.delivery_buckets | ForEach-Object { $_.delivery })
    $completed = ($bins | Measure-Object -Property completed -Sum).Sum
    $retried = ($bins | Measure-Object -Property retried -Sum).Sum
    $nonzero = @($bins | Where-Object { $_.completed -gt 0 } | ForEach-Object { $_.completed })
    Assert-Smoke ($report.delivery.completed -eq $api.groups[0].items -and $completed -eq $report.delivery.completed -and
        $report.delivery.retried -eq 1 -and $retried -eq $report.delivery.retried -and
        ($nonzero -join ',') -ceq '137,137' -and $bins[1].completed -eq 137) 'Delivery chart totals lost older successful Done cards or included manual/imported cards.'
    Write-Host 'Run analysis: 274 successful completions (137+137), 1 retried, 275 timed attempts, 412500 ms wall time; matches the named-pipe API.'
}

function Read-TelegramFixture($Bot, $Errors) {
    $line = $Bot.StandardOutput.ReadLineAsync()
    $ready = $line.Wait(30000)
    if (-not $ready -or $null -eq $line.Result) {
        $detail = if ($Errors.IsCompleted) { $Errors.Result.Trim() } else { 'deadline expired' }
        throw "The fake Bot API did not report its next stage. $detail"
    }
    ConvertFrom-SmokeJson $line.Result 'Fake Bot API'
}

function Test-Telegram($Web, $Bot, $Errors) {
    $before = Get-BrowserCards $Web
    $cardText = '\AC-277 \u2014 Backlog \u00b7 awaiting scheduling\z'
    $Bot.StandardInput.WriteLine('exercise')
    $preview = Read-TelegramFixture $Bot $Errors
    Assert-Smoke ($preview.stage -ceq 'preview' -and $preview.cardReplies.Count -eq 2) 'The two admitted Telegram chats did not both receive a card report.'
    Assert-TelegramReply $preview.cardReplies[0] 101 $cardText
    Assert-TelegramReply $preview.cardReplies[1] 102 $cardText
    Assert-TelegramReply $preview.edit 101 '\AAttention: 0 cards\z'
    Assert-BoardState $before (Get-BrowserCards $Web) 'Telegram preview and read commands'

    $Bot.StandardInput.WriteLine('confirm')
    $complete = Read-TelegramFixture $Bot $Errors
    Assert-Smoke ($complete.stage -ceq 'complete' -and $complete.draftReplies.Count -eq 3) 'The fake Bot API did not finish draft confirmation.'
    $rejected = '\ANo current draft matches that confirmation\.\z'
    Assert-TelegramReply $complete.draftReplies[0] 102 $rejected
    Assert-TelegramReply $complete.draftReplies[1] 101 '\ABacklog draft created\.\z'
    Assert-TelegramReply $complete.draftReplies[2] 101 $rejected
    Assert-TelegramReply $complete.failedReply 102 $cardText

    $after = Get-BrowserCards $Web
    $new = @($after | Where-Object { $_.card -notin $before.card })
    $foreign = Read-BoardRpc $Web 'card.list' @{ identity = 'foreign' }
    Assert-Smoke ($after.Count -eq ($before.Count + 1) -and $new.Count -eq 1 -and $new[0].card -eq 330 -and
        $new[0].column -ceq 'Backlog' -and -not $new[0].PSObject.Properties['repo'] -and $foreign.Count -eq 0) `
        'Telegram did not create exactly one unassigned Backlog card in the primary identity.'
    Assert-BoardState $before @($after | Where-Object { $_.card -in $before.card }) 'Telegram confirmation'
    $draft = Get-BrowserCard $Web $new[0].card
    Assert-Smoke ($draft.title -ceq 'Draft from the synthetic bot.' -and $draft.body -ceq $draft.title) `
        'The confirmed Telegram card differs from its preview.'

    $health = Read-BoardRpc $Web 'notify.telegram.health' @{ identity = 'primary' }
    $otherHealth = Read-BoardRpc $Web 'notify.telegram.health' @{ identity = 'foreign' }
    Assert-Smoke ($health.state -ceq 'healthy' -and $health.reply_successes -eq 9 -and $health.reply_failures -eq 1 -and
        $health.rate_limits -eq 1 -and $health.last_error -ceq 'rate_limited' -and
        $health.last_poll_ok_ms -ge $health.last_reply_ok_ms -and $health.last_reply_ok_ms -gt 0 -and
        $otherHealth.state -ceq 'disabled' -and $otherHealth.reply_successes -eq 0) `
        "Unexpected web Telegram health (state $($health.state), replies $($health.reply_successes)/$($health.reply_failures), rate limits $($health.rate_limits))."
    Write-Host 'Fake Telegram: two admitted chats, denied sender, callback ACK and ownership, weekly WebP, single-use Backlog draft, 9 successful replies, 1 failed send and 1 poll rate limit.'
}

function Stop-TelegramFixture($Bot, $Errors) {
    $Bot.StandardInput.WriteLine('finish')
    $Bot.StandardInput.Close()
    Assert-Smoke ($Bot.WaitForExit(5000) -and $Errors.Wait(1000)) 'Fake Bot API timed out while finishing.'
    Assert-Smoke ($Bot.ExitCode -eq 0) "Fake Bot API failed while finishing. $($Errors.Result)"
    Stop-SmokeProcess $Bot
}

function Open-BoardWeb($Fixture, $Client, [string]$Origin) {
    $Web = @{ Origin = $Origin; Client = $Client; Token = $null; Cookie = $null; NextId = 0 }
    $Web.Token = [IO.File]::ReadAllText("$($Fixture.Operator).web-token").Trim()
    Assert-Smoke ($Web.Token -ceq $Fixture.WebToken) 'The published web token differs from the configured one.'
    $cliToken = (Invoke-SmokeCommand $Fixture.Bosun @('--endpoint', $Fixture.Endpoint, 'web-token') $Fixture).Trim()
    Assert-Smoke ($cliToken -ceq $Web.Token) 'The local CLI returned a different web token.'
    $session = Invoke-BoardHttp $Web '/session' '{}'
    # Windows PowerShell's CookieContainer rejects a cookie for /rpc set at /session.
    # Carry the cookie explicitly over HTTP. Chromium checks the real browser exchange.
    $port = ([uri]$Web.Origin).Port
    Assert-Smoke ($session.Status -eq 204 -and $session.SetCookie -cmatch
        "^(bosun-board-session-$port=bosun-session-[0-9a-f]+); Path=/rpc; Max-Age=1800; HttpOnly; SameSite=Strict$") `
        "The browser did not receive an RPC session cookie (HTTP $($session.Status))."
    $Web.Cookie = $Matches[1]
    $Web
}

function Test-PackagedBoard($Fixture, $Web) {
    $create = Invoke-BoardRpc $Web 'card.new' @{ identity = 'primary'; repo = 'demo'; title = 'Draft'; body = 'A draft.' }
    $created = Get-RpcResult $create 'Browser create'
    $card = $created.card
    Assert-Smoke ($card -gt 0) 'Browser create did not return a card ID.'
    Assert-Smoke ((Get-BrowserCard $Web $card).column -ceq 'Backlog') 'Browser create did not place a new card in Backlog.'
    $title = 'Edited browser draft'
    $body = 'The revised draft still needs a verdict.'
    $edit = Invoke-BoardRpc $Web 'card.edit' @{ identity = 'primary'; card = $card; title = $title; body = $body }
    Assert-Smoke ((Get-RpcResult $edit 'Browser edit').card -eq $card) 'Browser edit returned the wrong card.'
    $move = Invoke-BoardRpc $Web 'card.move' @{ identity = 'primary'; card = $card; column = 'Ready' }
    Assert-Smoke ($null -ne $move.PSObject.Properties['error'] -and $move.error.code -eq -32002 -and
        $null -ne $move.error.PSObject.Properties['data'] -and
        @($move.error.data | Where-Object { $_.severity -ceq 'error' -and $_.message.Contains('no ```bosun') }).Count -gt 0) `
        'The invalid Ready move did not return the missing-verdict lint error.'
    $browserCard = Get-BrowserCard $Web $card
    Assert-Smoke ($browserCard.card -eq $card -and $browserCard.repo -ceq 'demo' -and
        $browserCard.column -ceq 'Backlog' -and $browserCard.title -ceq $title -and $browserCard.body -ceq $body) `
        'Browser show did not return the edited card in Backlog after the refused move.'

    $verifyGate = ConvertTo-SmokeShellPath $Fixture.VerifyGate
    $shortCheck = ConvertTo-Json -Compress "test -f second.txt && while [ ! -f $verifyGate ]; do sleep 0.1; done"
    $draftBody = @('A distinct draft from MCP.', '', '```bosun', "verdict = $shortCheck",
        "verdict-timeout = '40s'", '```') -join "`n"
    $draft = @{ repo = 'demo'; title = 'MCP draft'; body = $draftBody }
    $readOnly = Open-Mcp $Fixture 'primary'
    try {
        $tools = Get-RpcResult (Invoke-McpRpc $readOnly 'tools/list' @{}) 'MCP tools/list'
        Assert-Smoke ('board_create_backlog_card' -cnotin $tools.tools.name) 'Read-only MCP advertised a write tool.'
        $refused = Invoke-McpTool $readOnly 'board_create_backlog_card' $draft
        Assert-Smoke ($null -ne $refused.PSObject.Properties['error'] -and $refused.error.code -eq -32602) `
            'Read-only MCP did not refuse Backlog creation.'
        Assert-BoardViews $Fixture $Web $readOnly $browserCard 328
    } finally { Stop-SmokeProcess $readOnly.Process }

    $writable = Open-Mcp $Fixture 'primary' -Drafts
    try {
        $tools = Get-RpcResult (Invoke-McpRpc $writable 'tools/list' @{}) 'MCP tools/list'
        Assert-Smoke ('board_create_backlog_card' -cin $tools.tools.name) 'Draft-enabled MCP omitted its create tool.'
        $created = Get-McpBoardResult $writable 'board_create_backlog_card' $draft
        Assert-Smoke ($created.card -gt 0 -and $created.card -ne $card) 'MCP did not create a distinct card.'
        $draftCard = Get-BrowserCard $Web $created.card
        Assert-Smoke ($draftCard.card -eq $created.card -and $draftCard.repo -ceq $draft.repo -and
            $draftCard.column -ceq 'Backlog' -and $draftCard.title -ceq $draft.title -and $draftCard.body -ceq $draft.body) `
            'The MCP-created draft did not appear in the browser in Backlog.'
        Assert-BoardViews $Fixture $Web $writable $draftCard 329
        $promotion = Invoke-BoardRpc $Web 'card.move' @{ identity = 'primary'; card = $created.card; column = 'Ready' }
        Assert-Smoke ((Get-RpcResult $promotion 'Promote MCP draft').card -eq $created.card) 'Web promotion targeted the wrong MCP draft.'
        $readyDraft = Get-BrowserCard $Web $created.card
        Assert-Smoke ($readyDraft.column -ceq 'Ready') 'The MCP draft did not enter Ready through the web panel.'
        Assert-BoardViews $Fixture $Web $writable $readyDraft 329
    } finally { Stop-SmokeProcess $writable.Process }

    $firstBody = @('The first synthetic landing.', '', '```bosun', "verdict = 'test -f first.txt'",
        "verdict-timeout = '40s'", '```') -join "`n"
    $null = Read-BoardRpc $Web 'card.edit' @{ identity = 'primary'; card = $card; body = $firstBody }
    Test-BoardPlacement $Web (Get-BrowserCard $Web $card) $readyDraft
    $old = Test-DoneHistory $Web
    Test-RepositorySettings $Fixture $Web
    Test-CleanupRefusal $Fixture $Web
    Test-RunReport $Fixture $Web

    $readOnly = Open-Mcp $Fixture 'primary'
    try {
        Assert-BoardViews $Fixture $Web $readOnly $old 329
        Assert-McpDonePages $Web $readOnly $old
        Assert-McpCard (Get-BrowserCard $Web $card) { param($Card) (Get-McpBoardResult $readOnly 'board_show_card' @{ card = $Card }).card }
    } finally { Stop-SmokeProcess $readOnly.Process }
    Write-Host 'MCP read-only agrees with HTTP, including two Done pages, the placed Ready card and old Done detail.'

    $foreign = Open-Mcp $Fixture 'foreign'
    try {
        $listed = Get-McpBoardResult $foreign 'board_list_cards' @{}
        Assert-Smoke ($listed.cards -is [array] -and $listed.cards.Count -eq 0) 'Foreign MCP identity could list primary cards.'
        $missing = Get-RpcResult (Invoke-McpTool $foreign 'board_show_card' @{ card = $card }) 'Foreign MCP show'
        Assert-Smoke ($missing.isError -eq $true -and $missing.content[0].text -ceq 'There is no card with that id in this identity.') `
            'Foreign MCP identity did not report the primary card as missing.'
    } finally { Stop-SmokeProcess $foreign.Process }
}

function Wait-SmokeObservation([string]$Label, [scriptblock]$Observe) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $result = & $Observe
        if ($result) { return $result }
        Start-Sleep -Milliseconds 150
    } while ($clock.Elapsed.TotalSeconds -lt 30)
    throw "Timed out waiting for $Label."
}

function Get-VerificationProgress($Web, [string]$Repo, [string]$Identity = 'primary') {
    Read-BoardRpc $Web 'status.overview' @{ identity = $Identity; progress_repo = $Repo }
}

function Add-FirstTickWitness($Web) {
    $blocker = Read-BoardRpc $Web 'card.new' @{ identity = 'primary'; repo = 'sibling'; title = 'First tick blocker'; body = 'Leave in Backlog.' }
    $body = @('Witness for the restarted scheduler.', '', '```bosun', "verdict = 'true'",
        "blocked-by = [$($blocker.card)]", '```') -join "`n"
    $witness = Read-BoardRpc $Web 'card.new' @{ identity = 'primary'; repo = 'sibling'; title = 'First tick witness'; body = $body }
    $null = Read-BoardRpc $Web 'card.move' @{ identity = 'primary'; card = $witness.card; column = 'Ready' }
    $witness.card
}

function Assert-McpBatch($Mcp, $WebBatch, [string]$Commit, [switch]$Exact, [switch]$Unchecked) {
    $arguments = @{ repo = 'demo' }
    if ($Exact) { $arguments.commit = $Commit }
    $tool = Get-RpcResult (Invoke-McpTool $Mcp 'board_batch_status' $arguments) 'MCP batch status'
    Assert-Smoke ($tool.isError -eq $false) 'MCP refused the synthetic batch status read.'
    $batch = $tool.structuredContent
    Assert-Smoke ($batch.repo -ceq 'demo' -and $batch.commit -ceq $Commit -and
        $batch.last_successful_commit -ceq $WebBatch.last_successful_commit) 'MCP batch scope, commit or last pass differed from Progress.'
    if ($Unchecked) {
        Assert-Smoke ($batch.state.type -ceq 'unchecked' -and -not $batch.PSObject.Properties['check']) `
            'MCP confused the unchecked local tip with the historical pass.'
    } else {
        $expected = if ($Exact -and $Commit -cne $WebBatch.current_commit) { $WebBatch.last_attempt } else { $WebBatch.check }
        Assert-Smoke ($batch.state.type -ceq 'checked' -and $batch.check.state.type -ceq 'passed' -and
            $batch.check.queued_ms -eq $expected.queued_ms -and $batch.check.started_ms -eq $expected.started_ms -and
            $batch.check.ended_ms -eq $expected.ended_ms) 'MCP did not report the same exact pass and timing as Progress.'
    }
    $batch
}

function Test-RestartedQueue($Fixture, $Web, [long]$Witness) {
    # This dependency observation lives in memory and can only come from the new
    # scheduler. Wait for it rather than sleeping for a guessed first tick.
    $null = Wait-SmokeObservation 'the restarted scheduler to observe the sibling dependency' {
        $sibling = (Get-VerificationProgress $Web 'sibling').progress
        $sibling.ready_wait.reason -ceq 'dependencies' -and $Witness -in $sibling.ready_wait.dependencies
    }
    $progress = (Get-VerificationProgress $Web 'demo').progress
    $ready = @((Get-BrowserCard $Web 328), (Get-BrowserCard $Web 329))
    $tip = (Invoke-SmokeCommand $Fixture.Git @('rev-parse', 'HEAD') $Fixture $Fixture.Repo).Trim()
    Assert-PausedFirstTick $progress $ready $tip $Fixture.Base (Test-Path -LiteralPath $Fixture.BatchRecord)

    $batch = $progress.batch_verification
    Assert-Smoke ($batch.enabled -eq $true -and $batch.current_commit -ceq $Fixture.Base -and $null -eq $batch.check -and
        $batch.last_attempt.commit -ceq $Fixture.Historical -and $batch.last_attempt.state.type -ceq 'passed' -and
        $batch.last_successful_commit -ceq $Fixture.Historical) 'Progress confused the unchecked local tip with the historical pass.'
    $mcp = Open-Mcp $Fixture 'primary'
    try {
        $current = Assert-McpBatch $mcp $batch $Fixture.Base -Unchecked
        $historical = Assert-McpBatch $mcp $batch $Fixture.Historical -Exact
        $compact = (Get-McpBoardResult $mcp 'board_card_summary' @{ card = 'C-328'; repo = 'demo' }).card
        Assert-BoardState @($ready[0]) @($compact) 'Compact MCP card'
        Assert-Smoke ($compact.ready_wait.reason -ceq $progress.ready_wait.reason -and $compact.dependencies.Count -eq 0 -and
            -not $compact.dependencies_truncated -and -not $compact.PSObject.Properties['body'] -and
            -not $compact.PSObject.Properties['history'] -and -not $compact.PSObject.Properties['last_verdict']) `
            'The compact MCP card did not report the same paused Ready wait without detail fields.'
        @{ wait = $progress.ready_wait; ready = @($ready.card); batch = $batch; mcp = $current; historical = $historical; compact = $compact }
    } finally { Stop-SmokeProcess $mcp.Process }
}

function Assert-RestoredHistory($Web, $Before, $PageBefore, $ReportBefore) {
    $restored = Get-BrowserCard $Web 1
    $page = Read-BoardRpc $Web 'card.page' @{ identity = 'primary'; repo = 'demo'; column = 'Done'; label = 'run:smoke' }
    Assert-Smoke ($restored.column -ceq 'Done' -and -not $restored.PSObject.Properties['archived_ms'] -and
        $page.total -eq 1 -and $page.rows[0].card -eq 1 -and $page.rows[0].completed_ms -eq $PageBefore.rows[0].completed_ms -and
        $restored.run.last_verdict.result -ceq 'pass' -and
        $restored.run.last_verdict.attempt -eq $Before.run.last_verdict.attempt) 'Archive and restore changed the completed Done record.'
    $actions = @($restored.history | Where-Object { $_.kind -cin @('archived', 'restored') })
    Assert-Smoke (($actions.kind -join ',') -ceq 'archived,restored') 'History did not retain both archive and restore actions.'
    $reportAfter = Read-BoardRpc $Web 'reflect.get' $ReportBefore.params
    foreach ($key in @('delivery', 'delivery_buckets', 'delivery_groups')) {
        Assert-Smoke ((ConvertTo-Json -Compress -Depth 9 -InputObject $reportAfter.$key) -ceq
            (ConvertTo-Json -Compress -Depth 9 -InputObject $ReportBefore.result.$key)) 'Archive and restore changed completion or profile history.'
    }
}

function Test-VerificationActivity($Fixture, $Web) {
    $null = Wait-SmokeObservation 'the second short Verify after the first landing' {
        (Get-BrowserCard $Web 328).column -ceq 'Done' -and (Get-BrowserCard $Web 329).column -ceq 'Verify'
    }
    $first = (Invoke-SmokeCommand $Fixture.Git @('rev-parse', 'HEAD') $Fixture $Fixture.Repo).Trim()
    $beforeDrain = (Get-VerificationProgress $Web 'demo').progress
    Assert-Smoke ($first -cne $Fixture.Base -and $beforeDrain.repo -ceq 'demo' -and
        $beforeDrain.recent_verifications[0].item -ceq 'demo#328' -and
        $beforeDrain.recent_verifications[0].result -ceq 'pass' -and
        $beforeDrain.batch_verification.last_attempt.commit -ceq $Fixture.Historical -and
        $null -eq $beforeDrain.batch_verification.check -and
        -not (Test-Path -LiteralPath $Fixture.BatchRecord)) 'Progress did not show the first short pass and no full check before drain.'
    [IO.File]::WriteAllText($Fixture.VerifyGate, '')

    $null = Wait-SmokeObservation 'the second short verification to land' {
        (Get-BrowserCard $Web 329).column -ceq 'Done'
    }
    $tip = (Invoke-SmokeCommand $Fixture.Git @('rev-parse', 'HEAD') $Fixture $Fixture.Repo).Trim()
    $parents = (Invoke-SmokeCommand $Fixture.Git @('rev-parse', 'HEAD^', 'HEAD^^') $Fixture $Fixture.Repo).Trim() -split '\r?\n'
    Assert-Smoke ($tip -cmatch '^(?:[0-9a-f]{40}|[0-9a-f]{64})$' -and $tip -cne $first -and
        ($parents -join ',') -ceq "$first,$($Fixture.Base)") 'The fixture did not land exactly two commits.'
    # Refresh the daemon's background tip observation through the CLI reingest command,
    # without waiting for the periodic scan or making Progress do Git work.
    $null = Read-SmokeCli $Fixture @('reingest')
    $running = Wait-SmokeObservation 'the full check to start after both short verifications' {
        $batch = (Get-VerificationProgress $Web 'demo').progress.batch_verification
        if ($null -ne $batch.check) {
            Assert-Smoke ($batch.check.state.type -cin @('queued', 'in_progress')) `
                "The exact full check finished before the gate opened ($($batch.check.state.type))."
            if ($batch.check.state.type -ceq 'in_progress' -and (Test-Path -LiteralPath $Fixture.BatchRecord)) { $batch }
        }
    }
    Assert-ExactBatchResult $running $tip 'in_progress'
    [IO.File]::WriteAllText($Fixture.BatchGate, '')

    $progress = Wait-SmokeObservation 'the full check to finish' {
        $observed = (Get-VerificationProgress $Web 'demo').progress
        $attempt = $observed.batch_verification.last_attempt
        if ($null -ne $attempt -and $attempt.state.type -cin @('passed', 'failed', 'interrupted')) { $observed }
    }
    $batch = $progress.batch_verification
    Assert-ExactBatchResult $batch $tip 'passed'
    $recorded = [IO.File]::ReadAllLines($Fixture.BatchRecord)
    Assert-Smoke ($recorded.Count -eq 1 -and $recorded[0] -ceq $tip) `
        'The full recipe did not run exactly once at the latest landed commit.'
    Assert-Smoke ($progress.repo -ceq 'demo' -and $batch.enabled -eq $true -and
        $batch.last_attempt.commit -ceq $tip -and $batch.last_attempt.state.type -ceq 'passed' -and
        $batch.last_successful_commit -ceq $tip -and $batch.check.queued_ms -gt 0 -and
        $batch.check.started_ms -ge $batch.check.queued_ms -and $batch.check.ended_ms -ge $batch.check.started_ms) `
        'Progress did not show the latest full pass with recorded timing.'
    $recent = @($progress.recent_verifications | Where-Object { $_.item -cin @('demo#328', 'demo#329') })
    $recentKeys = ($recent | ForEach-Object { "$($_.item)/$($_.attempt)/$($_.run)/$($_.result)" }) -join ', '
    Assert-Smoke ($recentKeys -ceq 'demo#329/1/1/pass, demo#328/1/1/pass') `
        "Progress did not retain the two completed short verifications in order. Observed: $recentKeys."
    foreach ($run in $recent) {
        Assert-Smoke ($run.ended_ms -gt 0 -and $null -ne $run.duration_ms -and $run.duration_ms -ge 0) `
            "Recent verification for $($run.item) did not report a completed first pass with timing."
    }

    $sibling = (Get-VerificationProgress $Web 'sibling').progress
    $otherIdentity = Get-VerificationProgress $Web 'demo' 'foreign'
    Assert-Smoke ($sibling.repo -ceq 'sibling' -and $sibling.recent_verifications.Count -eq 0 -and
        $sibling.batch_verification.current_commit -ceq $Fixture.SiblingTip -and
        $sibling.batch_verification.enabled -eq $false -and $null -eq $sibling.batch_verification.check -and
        $null -eq $sibling.batch_verification.last_attempt -and $null -eq $sibling.batch_verification.last_successful_commit -and
        $null -eq $otherIdentity.PSObject.Properties['progress']) 'Progress leaked verification across repository or identity scope.'
    $scopedMcp = Open-Mcp $Fixture 'primary'
    try {
        $page = Get-McpBoardResult $scopedMcp 'board_page_cards' @{ repo = 'sibling'; column = 'Done' }
        Assert-Smoke ($page.total -eq 0 -and $page.rows.Count -eq 0) 'MCP returned Done cards from outside the selected sibling.'
    } finally { Stop-SmokeProcess $scopedMcp.Process }

    Write-Host "Packaged Progress observed two short passes, one running then passed full check at $tip, and empty sibling and foreign scopes."
    @{ tip = $tip; siblingTip = $Fixture.SiblingTip; recent = $progress.recent_verifications; attempt = $batch.last_attempt }
}

function New-FixtureRepo($Fixture, [string]$Name) {
    $repo = (New-Item -ItemType Directory -Path (Join-Path $Fixture.Root $Name)).FullName
    $null = Invoke-SmokeCommand $Fixture.Git @('init', '--quiet', '--template=', '--initial-branch=main') $Fixture $repo
    $null = Invoke-SmokeCommand $Fixture.Git @('config', 'user.name', 'Board Fixture') $Fixture $repo
    $null = Invoke-SmokeCommand $Fixture.Git @('config', 'user.email', 'fixture@example.invalid') $Fixture $repo
    $null = Invoke-SmokeCommand $Fixture.Git @('commit', '--quiet', '--allow-empty', '-m', "Board smoke $Name") $Fixture $repo
    $repo
}

function Initialize-Fixture($Fixture) {
    $null = New-Item -ItemType Directory -Path $Fixture.Bin
    $repo = New-FixtureRepo $Fixture 'demo'
    $Fixture.Repo = $repo
    $Fixture.Historical = (Invoke-SmokeCommand $Fixture.Git @('rev-parse', 'HEAD') $Fixture $repo).Trim()
    $null = Invoke-SmokeCommand $Fixture.Git @('commit', '--quiet', '--allow-empty', '-m', 'Unchecked fixture tip') $Fixture $repo
    $Fixture.Sibling = New-FixtureRepo $Fixture 'sibling'
    $null = Invoke-SmokeCommand $Fixture.Git @('remote', 'add', 'origin',
        'https://board-smoke.invalid/board-fixture/demo.git') $Fixture $repo
    $null = Invoke-SmokeCommand $Fixture.Git @('config', 'protocol.https.allow', 'never') $Fixture $repo

    $gitConfig = Join-Path $Fixture.Root 'git-fixture'
    [IO.File]::WriteAllLines($gitConfig, [string[]]@('[user]', 'name = Board Fixture', 'email = fixture@example.invalid',
        '[protocol "https"]', 'allow = never'))
    $gh = (New-Item -ItemType Directory -Path (Join-Path $Fixture.Root 'gh-fixture')).FullName
    $scripts = (New-Item -ItemType Directory -Path (Join-Path $Fixture.Root 'agent-scripts')).FullName
    $replay = Join-Path (Split-Path -Parent $PSScriptRoot) 'fixtures/claude-stream/normal-end.jsonl'
    [IO.File]::WriteAllLines((Join-Path $scripts 'demo_328.script'), [string[]]@('commit first.txt first', "replay $replay"))
    [IO.File]::WriteAllLines((Join-Path $scripts 'demo_329.script'), [string[]]@('commit second.txt second', "replay $replay"))
    [IO.File]::WriteAllLines((Join-Path $Fixture.Bin 'claude.cmd'),
        [string[]]@('@echo off', ('"{0}" --fake-script-dir "{1}" %*' -f $Fixture.FakeAgent, $scripts), 'exit /b %ERRORLEVEL%'))

    $configLines = @('[daemon]', 'web_port = 0', "web_token = '$($Fixture.WebToken)'", 'auto_pause = false')
    foreach ($identity in @('primary', 'foreign')) {
        $claude = (New-Item -ItemType Directory -Path (Join-Path $Fixture.Root "claude-$identity")).FullName
        $database = Join-Path $Fixture.Root "$identity.db"
        $configLines += "[identity.$identity]"
        $configLines += 'claude_config_dir = ' + (ConvertTo-Json -InputObject $claude -Compress)
        $configLines += 'database = ' + (ConvertTo-Json -InputObject $database -Compress)
        if ($identity -eq 'primary') {
            $configLines += @("default_preset = 'fast'", "github_host = 'board-smoke.invalid'",
                "github_login = 'board-fixture'", "remote_allowlist = ['board-fixture']")
            $configLines += 'git_config = ' + (ConvertTo-Json -InputObject $gitConfig -Compress)
            $configLines += 'gh_config_dir = ' + (ConvertTo-Json -InputObject $gh -Compress)
        }
    }
    $configLines += @('[identity.primary.preset.fast]', "provider = 'claude'", "model = 'sonnet'")
    $configLines += @('[identity.primary.preset.deep]', "provider = 'claude'", "model = 'opus'")
    $configLines += '[repo.demo]'
    $configLines += 'path = ' + (ConvertTo-Json -InputObject $repo -Compress)
    $configLines += @("identity = 'primary'", "queue = { kind = 'board' }")
    $worktrees = (New-Item -ItemType Directory -Path (Join-Path $Fixture.Root 'worktrees')).FullName
    $worktreeRoot = ConvertTo-Json -InputObject $worktrees -Compress
    $configLines += "worktree = { root = $worktreeRoot }"
    $record = ConvertTo-SmokeShellPath $Fixture.BatchRecord
    $gate = ConvertTo-SmokeShellPath $Fixture.BatchGate
    $recipe = ConvertTo-Json -Compress ("git rev-parse HEAD >> $record && test -f first.txt && test -f second.txt" +
        " && while [ ! -f $gate ]; do sleep 0.1; done")
    $configLines += "post_batch = { command = $recipe, timeout = '40s' }"
    $configLines += '[repo.sibling]'
    $configLines += 'path = ' + (ConvertTo-Json -InputObject $Fixture.Sibling -Compress)
    $configLines += @("identity = 'primary'", "queue = { kind = 'board' }")
    [IO.File]::WriteAllLines($Fixture.Config, $configLines)
    $null = Invoke-SmokeCommand $Fixture.Git @('clone', '--quiet', '--bare', '--no-hardlinks', '--', $repo, (Join-Path $worktrees '.clone')) $Fixture
    $Fixture.Base = (Invoke-SmokeCommand $Fixture.Git @('rev-parse', 'HEAD') $Fixture $repo).Trim()
    $Fixture.SiblingTip = (Invoke-SmokeCommand $Fixture.Git @('rev-parse', 'HEAD') $Fixture $Fixture.Sibling).Trim()
}

function Protect-SmokeDirectory([string]$Root) {
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetAccessRuleProtection($true, $false)
    $rule = [Security.AccessControl.FileSystemAccessRule]::new($sid, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow')
    $acl.SetAccessRule($rule)
    Set-Acl -LiteralPath $Root -AclObject $acl
}

function Resolve-SmokeBinary([string]$Path) {
    $file = Get-Item -LiteralPath $Path
    Assert-Smoke ($file -is [IO.FileInfo]) 'Each binary path must name a built executable.'
    $file.FullName
}

function Start-FixtureDaemon($Fixture, [int]$BotPort) {
    Assert-Smoke ($BotPort -ge 1 -and $BotPort -le 65535) 'Fake Bot API did not bind a valid loopback port.'
    $process = Start-SmokeProcess $Fixture.Bosund @('--config', $Fixture.Config, '--endpoint', $Fixture.Endpoint,
        '--operator-file', $Fixture.Operator, '--log-file', $Fixture.Log, '--synthetic-bot-port', [string]$BotPort) $Fixture $Fixture.Repo
    try {
        $null = $process.StandardOutput.BaseStream.CopyToAsync([IO.Stream]::Null)
        $origin = Wait-BoardOrigin $process
        $null = $process.StandardError.BaseStream.CopyToAsync([IO.Stream]::Null)
        @{ Process = $process; Origin = $origin }
    } catch {
        Stop-SmokeProcess $process
        throw
    }
}

function Invoke-BrowserPhase($Fixture, $Web, [string]$Phase, $Expected = $null) {
    $arguments = @((Join-Path $PSScriptRoot 'board-smoke-browser.mjs'), $Fixture.Browser, $Web.Origin,
        "$($Fixture.Operator).web-token", $Fixture.Evidence, $Phase)
    if ($null -ne $Expected) {
        $file = Join-Path $Fixture.Root "$Phase.json"
        [IO.File]::WriteAllText($file, (ConvertTo-Json -InputObject $Expected -Depth 9 -Compress))
        $arguments += $file
    }
    Write-Host (Invoke-SmokeCommand $Fixture.Node $arguments $Fixture -Timeout 90000 -Browser).Trim()
}

function Save-FixtureDiagnostic($Fixture, [string]$Phase, [string]$Failure) {
    try {
        $tail = 'The daemon did not create its synthetic log.'
        if (Test-Path -LiteralPath $Fixture.Log -PathType Leaf) {
            $log = [IO.File]::Open($Fixture.Log, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
            try {
                $bytes = [byte[]]::new([Math]::Min($log.Length, 8192))
                $null = $log.Seek(-$bytes.Length, [IO.SeekOrigin]::End)
                $count = $log.Read($bytes, 0, $bytes.Length)
                $tail = [Text.Encoding]::UTF8.GetString($bytes, 0, $count)
            } finally { $log.Dispose() }
        }
        $message = "Phase: $Phase`n$($Failure.Substring(0, [Math]::Min($Failure.Length, 1024)))`n$tail"
        $message = $message.Replace($Fixture.WebToken, '<web-token>').Replace($Fixture.Root, '<fixture>')
        [IO.File]::WriteAllText((Join-Path $Fixture.Evidence 'synthetic-daemon-failure.log'), $message)
    } catch {
        Write-Warning "Could not save the bounded fixture diagnostic. $($_.Exception.Message)"
    }
}

function Invoke-PackagedSmoke {
    Assert-Smoke ($env:OS -eq 'Windows_NT') 'The packaged smoke uses a Windows named pipe.'
    Assert-Smoke ($PackageManifest -and $FakeAgentPath -and $BrowserPath -and $EvidenceDirectory) `
        'Pass -PackageManifest, -FakeAgentPath, -BrowserPath and -EvidenceDirectory.'
    $node = (Get-Command node.exe -CommandType Application | Select-Object -First 1).Source
    $manifest = (Get-Item -LiteralPath $PackageManifest).FullName
    & $node (Join-Path $PSScriptRoot 'windows-upgrade-readiness.mjs') --package-only --manifest $manifest
    Assert-Smoke ($LASTEXITCODE -eq 0) 'Package verification failed.'
    $package = Split-Path -Parent $manifest
    $dist = Join-Path $package 'web'
    $evidence = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($EvidenceDirectory)
    $null = [IO.Directory]::CreateDirectory($evidence)
    [IO.File]::Copy($manifest, (Join-Path $evidence 'expected-package-manifest.json'), $true)
    if ($CheckTests) { Invoke-SelectedTests $evidence }
    $id = [guid]::NewGuid().ToString('N')
    $parent = (Get-Item -LiteralPath ([IO.Path]::GetTempPath())).FullName
    $root = Join-Path $parent "bosun-board-smoke-$id"
    $fixture = @{
        Root = $root; Config = (Join-Path $root 'bosun.toml'); Endpoint = "bosun-board-smoke-$id"
        Operator = (Join-Path $root 'operator.token'); Bosund = (Resolve-SmokeBinary (Join-Path $package 'bosund.exe'))
        WebToken = [guid]::NewGuid().ToString('N')
        Bosun = (Resolve-SmokeBinary (Join-Path $package 'bosun.exe')); Mcp = (Resolve-SmokeBinary (Join-Path $package 'bosun-mcp.exe'))
        Log = (Join-Path $root 'daemon.log'); Evidence = $evidence; Browser = (Resolve-SmokeBinary $BrowserPath)
        FakeAgent = (Resolve-SmokeBinary $FakeAgentPath); Bin = (Join-Path $root 'bin')
        VerifyGate = (Join-Path $root 'finish-short-verify'); BatchGate = (Join-Path $root 'finish-full-check')
        BatchRecord = (Join-Path $root 'checked-commits')
        Node = $node
        Git = (Get-Command git.exe -CommandType Application | Select-Object -First 1).Source
        Now = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    }
    $null = New-Item -ItemType Directory -Path $root
    $daemon = $null
    $bot = $null
    $client = $null
    $phase = 'initialize disposable data'
    try {
        Protect-SmokeDirectory $root
        Initialize-Fixture $fixture
        $bot = Start-SmokeProcess $fixture.Node @((Join-Path $PSScriptRoot 'board-smoke-telegram.mjs')) $fixture
        $botErrors = $bot.StandardError.ReadToEndAsync()
        $botPort = (Read-TelegramFixture $bot $botErrors).port
        $daemon = (Start-FixtureDaemon $fixture $botPort).Process
        Stop-SmokeProcess $daemon
        $daemon = $null
        $null = Invoke-SmokeCommand $fixture.Node @((Join-Path $PSScriptRoot 'board-smoke-seed.mjs'), 'history', $root,
            [string]$fixture.Now, $fixture.Historical) $fixture
        [IO.File]::AppendAllLines($fixture.Config, [string[]]@('[daemon.telegram_bot]', "identity = 'primary'", "channel = 'fixture-bot'",
            "allowed_user_ids = '101, 102'", 'draft_enabled = true'))

        $phase = 'first board and browser phases'
        $server = Start-FixtureDaemon $fixture $botPort
        $daemon = $server.Process
        Add-Type -AssemblyName System.Net.Http
        $handler = [Net.Http.HttpClientHandler]::new()
        $handler.UseProxy = $false
        $handler.UseCookies = $false
        $handler.AllowAutoRedirect = $false
        $client = [Net.Http.HttpClient]::new($handler)
        $client.Timeout = [TimeSpan]::FromSeconds(5)
        $web = Open-BoardWeb $fixture $client $server.Origin
        Assert-PackagedAssets { param($Path) Invoke-BoardHttp $web $Path } $dist
        Invoke-BrowserPhase $fixture $web 'pause'
        Assert-Smoke ((Get-VerificationProgress $web 'demo').progress.queue_control.paused -eq $true -and
            (Get-VerificationProgress $web 'sibling').progress.queue_control.paused -eq $false) 'The dashboard pause escaped its repository scope.'
        Test-PackagedBoard $fixture $web
        Test-Telegram $web $bot $botErrors
        $before = Get-BrowserCard $web 1
        $historyPage = Read-BoardRpc $web 'card.page' @{ identity = 'primary'; repo = 'demo'; column = 'Done'; label = 'run:smoke' }
        Assert-Smoke ($historyPage.total -eq 1 -and $historyPage.rows[0].card -eq 1 -and
            $historyPage.rows[0].completed_ms -gt 0) 'The exact label did not select the completed history witness.'
        $reportParams = @{ identity = 'primary'; repo = 'demo'; from_ms = $fixture.Now - 604800000; to_ms = $fixture.Now }
        $historyReport = @{ params = $reportParams; result = (Read-BoardRpc $web 'reflect.get' $reportParams) }
        $unchecked = @{ base = $fixture.Base; historical = $fixture.Historical }
        Invoke-BrowserPhase $fixture $web 'board' $unchecked
        Assert-RestoredHistory $web $before $historyPage $historyReport
        $edited = Get-BrowserCard $web 278
        $created = Get-BrowserCard $web 331
        $settings = Read-BoardRpc $web 'repo.settings.get' @{ identity = 'primary'; repo = 'demo' }
        $quarantine = Join-Path $root 'worktrees/demo-1'
        Assert-Smoke ($edited.body -ceq 'Edited in Chromium.' -and $edited.column -ceq 'Backlog' -and
            $created.title -ceq 'Chromium-created draft' -and $created.body -ceq 'Created in Chromium.' -and
            $created.column -ceq 'Backlog' -and $created.repo -ceq 'demo' -and
            $settings.effective.priority.value -eq 19 -and (Test-Path -LiteralPath $quarantine -PathType Container) -and
            (Test-Path -LiteralPath "$quarantine.quarantined" -PathType Leaf)) `
            'The browser draft, edit, explicit settings save or cleanup cancellation did not persist as expected.'
        $readOnly = Open-Mcp $fixture 'primary'
        try {
            Assert-BoardViews $fixture $web $readOnly $created 331
            $page = Get-McpBoardResult $readOnly 'board_page_cards' @{ repo = 'demo'; column = 'Done'; label = 'run:smoke' }
            Assert-Smoke ($page.total -eq 1 -and $page.rows[0].card -eq 1 -and
                $page.rows[0].completed_ms -eq $historyPage.rows[0].completed_ms) 'MCP label filtering disagreed with the restored Done history.'
        } finally { Stop-SmokeProcess $readOnly.Process }

        $phase = 'paused first tick after restart'
        $witness = Add-FirstTickWitness $web
        Stop-TelegramFixture $bot $botErrors
        $bot = $null
        Stop-SmokeProcess $daemon
        $daemon = $null
        $bot = Start-SmokeProcess $fixture.Node @((Join-Path $PSScriptRoot 'board-smoke-telegram.mjs'), 'verification') $fixture
        $botErrors = $bot.StandardError.ReadToEndAsync()
        $server = Start-FixtureDaemon $fixture (Read-TelegramFixture $bot $botErrors).port
        $daemon = $server.Process
        $web = Open-BoardWeb $fixture $client $server.Origin
        $observed = Test-RestartedQueue $fixture $web $witness
        $bot.StandardInput.WriteLine('unchecked')
        $reply = Read-TelegramFixture $bot $botErrors
        Assert-Smoke ($reply.stage -ceq 'unchecked') 'Fake Telegram did not report its unchecked stage.'
        Assert-TelegramReply $reply.batch 102 "\ABatch check for demo \($($fixture.Base.Substring(0, 8))\) - unchecked\z"
        $observed.telegram = $reply.batch.text
        Invoke-BrowserPhase $fixture $web 'restart' $unchecked
        Assert-Smoke ((Get-VerificationProgress $web 'demo').progress.queue_control.paused -eq $false -and
            (Get-VerificationProgress $web 'sibling').progress.queue_control.paused -eq $true) 'Dashboard resume cleared the wrong repository pause.'

        $phase = 'exact tip after resume'
        $verification = Test-VerificationActivity $fixture $web
        $batch = (Get-VerificationProgress $web 'demo').progress.batch_verification
        $mcp = Open-Mcp $fixture 'primary'
        try {
            $verification.mcp = Assert-McpBatch $mcp $batch $verification.tip
            $null = Assert-McpBatch $mcp $batch $verification.tip -Exact
        } finally { Stop-SmokeProcess $mcp.Process }
        $bot.StandardInput.WriteLine('passed')
        $reply = Read-TelegramFixture $bot $botErrors
        Assert-Smoke ($reply.stage -ceq 'passed') 'Fake Telegram did not report its passed stage.'
        Assert-TelegramReply $reply.batch 102 "\ABatch check for demo \($($verification.tip.Substring(0, 8))\) - passed\nQueued [0-9]+s ago\nStarted [0-9]+s ago\nFinished [0-9]+s ago\z"
        $verification.telegram = $reply.batch.text
        $history = Read-BoardRpc $web 'notify.history' @{ identity = 'primary'; repo = 'demo' }
        $siblingHistory = Read-BoardRpc $web 'notify.history' @{ identity = 'primary'; repo = 'sibling' }
        Assert-Smoke ($history.entries.Count -eq 1 -and $history.entries[0].event -ceq 'repo_batch_result' -and
            $history.entries[0].outcome -ceq 'pending' -and $history.entries[0].reference.type -ceq 'commit' -and
            $history.entries[0].reference.sha -ceq $verification.tip -and $siblingHistory.entries.Count -eq 0) `
            'Routing did not retain exactly one pending notification for the verified commit in demo.'
        Invoke-BrowserPhase $fixture $web 'passed' $verification
        [IO.File]::Copy((Join-Path $root 'telegram-delivery.webp'), (Join-Path $evidence 'telegram-delivery.webp'), $true)
        [IO.File]::WriteAllText((Join-Path $evidence 'verification-results.json'), (ConvertTo-Json -Depth 9 -InputObject @{
            restarted = $observed; passed = $verification; notification = $history.entries[0]
        }))
        if ($ViewportSeconds -gt 0) {
            Write-Host "Viewport check available for $ViewportSeconds seconds at $($web.Origin)/ (identity primary)."
            Write-Host "Open $($fixture.Operator).web-token locally to enter the web token."
            Start-Sleep -Seconds $ViewportSeconds
        }
        Stop-TelegramFixture $bot $botErrors
        $bot = $null
    } catch {
        Save-FixtureDiagnostic $fixture $phase $_.Exception.Message
        throw
    } finally {
        try {
            if ($client) { $client.Dispose() }
            Stop-SmokeProcess $daemon
        } finally {
            Stop-SmokeProcess $bot
            $owned = Get-Item -LiteralPath $root -Force
            Assert-Smoke ($owned.FullName -eq $root -and
                -not ($owned.Attributes -band [IO.FileAttributes]::ReparsePoint)) 'Refusing to remove a directory outside the smoke fixture.'
            # Chromium may release its last profile handles just after the browser exits.
            for ($attempt = 0; $attempt -lt 5; $attempt++) {
                try {
                    Remove-Item -LiteralPath $owned.FullName -Recurse -Force
                    break
                } catch [IO.IOException] {
                    if ($attempt -eq 4) { throw }
                    Start-Sleep -Milliseconds 250
                }
            }
        }
    }
    Write-Host 'Packaged board smoke passed.'
}

try {
    if ($SelfTest -and $FixtureCase) { Test-NextReleaseFixture }
    elseif ($SelfTest) { Test-Fixtures }
    else { Invoke-PackagedSmoke }
} catch {
    [Console]::Error.WriteLine("Board smoke failed. $($_.Exception.Message)")
    exit 1
}

# Smoke-test a packaged board against an isolated Windows daemon.
[CmdletBinding(DefaultParameterSetName = 'Packaged')]
param(
    [Parameter(ParameterSetName = 'Packaged')][string]$BosundPath,
    [Parameter(ParameterSetName = 'Packaged')][string]$BosunPath,
    [Parameter(ParameterSetName = 'Packaged')][string]$McpPath,
    [Parameter(ParameterSetName = 'Packaged')][ValidateRange(0, 180)][int]$ViewportSeconds = 0,
    [Parameter(Mandatory, ParameterSetName = 'Fixtures')][switch]$SelfTest,
    [Parameter(ParameterSetName = 'Fixtures', DontShow)]
    [ValidateSet('AcceptEmptyShell', 'SkipBoardComparison')][string]$FixtureMutant
)

Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'

function Assert-Smoke($Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

function Assert-PackagedAssets([scriptblock]$GetAsset) {
    $shell = & $GetAsset '/'
    Assert-Smoke ($shell.Status -eq 200 -and $shell.Type -ceq 'text/html') 'Board root did not serve HTML.'
    $references = [regex]::Matches($shell.Body, '<(?:script|link)\b[^>]*?\s(?:src|href)\s*=\s*["'']([^"'']+)["'']')
    $paths = @($references | ForEach-Object { $_.Groups[1].Value } |
        Where-Object { $_ -cmatch '\.(?:m?js|css)(?:[?#]|$)' } | Sort-Object -Unique)
    # Mutant (mutant_board_smoke_accepts_empty_shell): treat the fallback HTML as a built shell.
    if ($FixtureMutant -eq 'AcceptEmptyShell' -and $paths.Count -eq 0) { return }
    Assert-Smoke (($paths -cmatch '\.m?js$') -and ($paths -cmatch '\.css$')) `
        'Board HTML is a stub or incomplete bundle. Build the Vite assets and rebuild bosund with --features web.'
    foreach ($path in $paths) {
        Assert-Smoke ($path -cmatch '^/assets/[A-Za-z0-9_-]+-[A-Za-z0-9_-]+\.(?:m?js|css)$') `
            'Board HTML references a file outside the packaged Vite assets.'
        $asset = & $GetAsset $path
        $mime = if ($path.EndsWith('.css')) { 'text/css' } else { 'text/javascript' }
        Assert-Smoke ($asset.Status -eq 200 -and $asset.Type -ceq $mime -and
            -not [string]::IsNullOrWhiteSpace($asset.Body)) "Packaged asset $path is missing, empty or has the wrong content type."
    }
}

function Assert-BoardState([object[]]$Expected, [object[]]$Actual, [string]$Source, [switch]$Detail) {
    # Mutant (mutant_board_smoke_skips_board_comparison): skip comparing the browser to the other view.
    if ($FixtureMutant -eq 'SkipBoardComparison') { return }
    Assert-Smoke ($Expected.Count -eq $Actual.Count) "$Source card count differs from the browser."
    $fields = @('card', 'repo', 'title', 'column')
    if ($Detail) { $fields += 'body' }
    for ($i = 0; $i -lt $Expected.Count; $i++) {
        foreach ($field in $fields) {
            Assert-Smoke ($Expected[$i].$field -ceq $Actual[$i].$field) `
                "$Source card $($Expected[$i].card) differs from the browser in $field."
        }
    }
}

function Assert-FixtureFails([scriptblock]$Check, [string]$Message) {
    try { & $Check } catch {
        if ($_.Exception.Message -like "*$Message*") { return }
        throw
    }
    throw "Fixture should have failed with '$Message'."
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
    Assert-FixtureFails { Assert-BoardState @($browser) @($mcp) 'MCP' -Detail } 'MCP card 7 differs from the browser in body'
    Write-Host 'Board smoke fixtures passed.'
}

function Start-SmokeProcess([string]$File, [string[]]$Arguments, $Fixture, [string]$Directory = $Fixture.Root) {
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
    $start.EnvironmentVariables.Clear()
    foreach ($name in @('SystemRoot', 'SystemDrive', 'WINDIR', 'ComSpec', 'PATHEXT', 'USERNAME')) {
        $value = [Environment]::GetEnvironmentVariable($name)
        if ($value) { $start.EnvironmentVariables[$name] = $value }
    }
    $start.EnvironmentVariables['PATH'] = "$(Split-Path -Parent $Fixture.Git);$([Environment]::SystemDirectory)"
    foreach ($name in @('HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'TEMP', 'TMP')) {
        $start.EnvironmentVariables[$name] = $Fixture.Root
    }
    $start.EnvironmentVariables['GIT_CONFIG_NOSYSTEM'] = '1'
    $start.EnvironmentVariables['GIT_CONFIG_GLOBAL'] = 'NUL'
    $start.EnvironmentVariables['GIT_TERMINAL_PROMPT'] = '0'
    $start.EnvironmentVariables['BOSUN_OPERATOR_FILE'] = $Fixture.Operator
    [Diagnostics.Process]::Start($start)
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

function Invoke-SmokeCommand($File, $Arguments, $Fixture, $Directory = $Fixture.Root) {
    $process = Start-SmokeProcess $File $Arguments $Fixture $Directory
    try {
        $process.StandardInput.Close()
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $null = $process.StandardError.BaseStream.CopyToAsync([IO.Stream]::Null)
        $name = [IO.Path]::GetFileName($File)
        Assert-Smoke ($process.WaitForExit(10000) -and $stdout.Wait(1000)) "$name timed out."
        Assert-Smoke ($process.ExitCode -eq 0) "$name failed with exit code $($process.ExitCode)."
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
    throw 'The disposable daemon did not announce a loopback listener within 30 seconds. Check that bosund was built with --features web and can start locally.'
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

function Invoke-BoardHttp($Web, [string]$Path, [string]$Json) {
    $method = if ($Json) { [Net.Http.HttpMethod]::Post } else { [Net.Http.HttpMethod]::Get }
    $request = [Net.Http.HttpRequestMessage]::new($method, "$($Web.Origin)$Path")
    try {
        if ($Json) {
            $request.Headers.Authorization = [Net.Http.Headers.AuthenticationHeaderValue]::new('Bearer', $Web.Token)
            $request.Headers.Add('Origin', $Web.Origin)
            $request.Content = [Net.Http.StringContent]::new($Json, [Text.Encoding]::UTF8, 'application/json')
        }
        $response = $Web.Client.SendAsync($request).GetAwaiter().GetResult()
        try {
            $mime = $response.Content.Headers.ContentType
            [pscustomobject]@{
                Status = [int]$response.StatusCode
                Type = $(if ($mime) { $mime.MediaType })
                Body = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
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

function Read-CliBoard($Fixture, [string[]]$Arguments) {
    $options = @('--config', $Fixture.Config, '--endpoint', $Fixture.Endpoint, '--identity', 'primary', '--format', 'json', 'card')
    ConvertFrom-SmokeJson (Invoke-SmokeCommand $Fixture.Bosun ($options + $Arguments) $Fixture) 'Named-pipe CLI'
}

function Assert-BoardViews($Fixture, $Web, $Mcp, $BrowserCard, [int]$Count) {
    $browserList = Get-BrowserCards $Web
    $cliList = Read-CliBoard $Fixture @('list')
    $mcpList = (Get-McpBoardResult $Mcp 'board_list_cards' @{}).cards
    Assert-Smoke ($browserList.Count -eq $Count) 'Browser list returned an unexpected number of cards.'
    Assert-BoardState $browserList $cliList 'CLI list'
    Assert-BoardState $browserList $mcpList 'MCP list'

    $cliCard = Read-CliBoard $Fixture @('show', [string]$BrowserCard.card)
    $mcpCard = (Get-McpBoardResult $Mcp 'board_show_card' @{ card = $BrowserCard.card }).card
    Assert-BoardState @($BrowserCard) @($cliCard) 'CLI show' -Detail
    Assert-BoardState @($BrowserCard) @($mcpCard) 'MCP show' -Detail
}

function Test-PackagedBoard($Fixture, $Web, $Cookies) {
    Assert-PackagedAssets { param($Path) Invoke-BoardHttp $Web $Path }
    $Web.Token = [IO.File]::ReadAllText("$($Fixture.Operator).web-token").Trim()
    Assert-Smoke ($Web.Token -ceq $Fixture.WebToken) 'The published web token differs from the configured one.'
    $cliToken = (Invoke-SmokeCommand $Fixture.Bosun @('web-token') $Fixture).Trim()
    Assert-Smoke ($cliToken -ceq $Web.Token) 'The local CLI returned a different web token.'
    $session = Invoke-BoardHttp $Web '/session' '{}'
    Assert-Smoke ($session.Status -eq 204 -and $Cookies.GetCookies([uri]"$($Web.Origin)/rpc").Count -eq 1) `
        'The browser did not receive an RPC session cookie.'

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

    $draftBody = @'
A distinct draft from MCP.

```bosun
verdict = 'true'
```
'@
    $draft = @{ repo = 'demo'; title = 'MCP draft'; body = $draftBody }
    $readOnly = Open-Mcp $Fixture 'primary'
    try {
        $tools = Get-RpcResult (Invoke-McpRpc $readOnly 'tools/list' @{}) 'MCP tools/list'
        Assert-Smoke ('board_create_backlog_card' -cnotin $tools.tools.name) 'Read-only MCP advertised a write tool.'
        $refused = Invoke-McpTool $readOnly 'board_create_backlog_card' $draft
        Assert-Smoke ($null -ne $refused.PSObject.Properties['error'] -and $refused.error.code -eq -32602) `
            'Read-only MCP did not refuse Backlog creation.'
        Assert-BoardViews $Fixture $Web $readOnly $browserCard 1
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
        Assert-BoardViews $Fixture $Web $writable $draftCard 2
        $null = Invoke-SmokeCommand $Fixture.Bosun @('--config', $Fixture.Config, '--endpoint', $Fixture.Endpoint,
            '--identity', 'primary', 'pause', '--repo', 'demo') $Fixture
        $promotion = Invoke-BoardRpc $Web 'card.move' @{ identity = 'primary'; card = $created.card; column = 'Ready' }
        Assert-Smoke ((Get-RpcResult $promotion 'Promote MCP draft').card -eq $created.card) 'Web promotion targeted the wrong MCP draft.'
        $readyDraft = Get-BrowserCard $Web $created.card
        Assert-Smoke ($readyDraft.column -ceq 'Ready') 'The MCP draft did not enter Ready through the web panel.'
        Assert-BoardViews $Fixture $Web $writable $readyDraft 2
    } finally { Stop-SmokeProcess $writable.Process }

    $foreign = Open-Mcp $Fixture 'foreign'
    try {
        $listed = Get-McpBoardResult $foreign 'board_list_cards' @{}
        Assert-Smoke ($listed.cards -is [array] -and $listed.cards.Count -eq 0) 'Foreign MCP identity could list primary cards.'
        $missing = Get-RpcResult (Invoke-McpTool $foreign 'board_show_card' @{ card = $card }) 'Foreign MCP show'
        Assert-Smoke ($missing.isError -eq $true -and $missing.content[0].text -ceq 'There is no card with that id in this identity.') `
            'Foreign MCP identity did not report the primary card as missing.'
    } finally { Stop-SmokeProcess $foreign.Process }
}

function Initialize-Fixture($Fixture) {
    $repo = (New-Item -ItemType Directory -Path (Join-Path $Fixture.Root 'repo')).FullName
    $null = Invoke-SmokeCommand $Fixture.Git @('init', '--quiet', '--template=') $Fixture $repo
    $null = Invoke-SmokeCommand $Fixture.Git @('-c', 'user.name=Board Fixture', '-c', 'user.email=fixture@example.invalid',
        'commit', '--quiet', '--allow-empty', '-m', 'Board smoke fixture') $Fixture $repo

    $configLines = @('[daemon]', 'web_port = 0', "web_token = '$($Fixture.WebToken)'", 'auto_pause = false')
    foreach ($identity in @('primary', 'foreign')) {
        $claude = (New-Item -ItemType Directory -Path (Join-Path $Fixture.Root "claude-$identity")).FullName
        $database = Join-Path $Fixture.Root "$identity.db"
        $configLines += "[identity.$identity]"
        $configLines += 'claude_config_dir = ' + (ConvertTo-Json -InputObject $claude -Compress)
        $configLines += 'database = ' + (ConvertTo-Json -InputObject $database -Compress)
    }
    $configLines += '[repo.demo]'
    $configLines += 'path = ' + (ConvertTo-Json -InputObject $repo -Compress)
    $configLines += @("identity = 'primary'", "queue = { kind = 'board' }", "model = 'opus'")
    [IO.File]::WriteAllLines($Fixture.Config, $configLines)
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

function Invoke-PackagedSmoke {
    Assert-Smoke ($env:OS -eq 'Windows_NT') 'The packaged smoke uses a Windows named pipe.'
    Assert-Smoke ($BosundPath -and $BosunPath -and $McpPath) 'Pass -BosundPath, -BosunPath and -McpPath for the packaged smoke.'
    $id = [guid]::NewGuid().ToString('N')
    $parent = (Get-Item -LiteralPath ([IO.Path]::GetTempPath())).FullName
    $root = Join-Path $parent "bosun-board-smoke-$id"
    $fixture = @{
        Root = $root; Config = (Join-Path $root 'bosun.toml'); Endpoint = "bosun-board-smoke-$id"
        Operator = (Join-Path $root 'operator.token'); Bosund = (Resolve-SmokeBinary $BosundPath)
        WebToken = [guid]::NewGuid().ToString('N')
        Bosun = (Resolve-SmokeBinary $BosunPath); Mcp = (Resolve-SmokeBinary $McpPath)
        Git = (Get-Command git.exe -CommandType Application | Select-Object -First 1).Source
    }
    $null = New-Item -ItemType Directory -Path $root
    $daemon = $null
    $client = $null
    try {
        Protect-SmokeDirectory $root
        Initialize-Fixture $fixture
        $daemon = Start-SmokeProcess $fixture.Bosund @('--config', $fixture.Config, '--endpoint', $fixture.Endpoint,
            '--operator-file', $fixture.Operator, '--log-file', (Join-Path $root 'daemon.log')) $fixture
        $null = $daemon.StandardOutput.BaseStream.CopyToAsync([IO.Stream]::Null)
        $origin = Wait-BoardOrigin $daemon
        $null = $daemon.StandardError.BaseStream.CopyToAsync([IO.Stream]::Null)

        Add-Type -AssemblyName System.Net.Http
        $handler = [Net.Http.HttpClientHandler]::new()
        $handler.UseProxy = $false
        $handler.AllowAutoRedirect = $false
        $client = [Net.Http.HttpClient]::new($handler)
        $client.Timeout = [TimeSpan]::FromSeconds(5)
        $web = @{ Origin = $origin; Client = $client; Token = $null; NextId = 0 }
        Test-PackagedBoard $fixture $web $handler.CookieContainer
        if ($ViewportSeconds -gt 0) {
            Write-Host "Viewport check available for $ViewportSeconds seconds at $origin/ (identity primary)."
            Write-Host "Open $($fixture.Operator).web-token locally to enter the web token."
            Start-Sleep -Seconds $ViewportSeconds
        }
    } finally {
        try {
            if ($client) { $client.Dispose() }
            Stop-SmokeProcess $daemon
        } finally {
            $owned = Get-Item -LiteralPath $root -Force
            Assert-Smoke ($owned.FullName -eq $root -and
                -not ($owned.Attributes -band [IO.FileAttributes]::ReparsePoint)) 'Refusing to remove a directory outside the smoke fixture.'
            Remove-Item -LiteralPath $owned.FullName -Recurse -Force
        }
    }
    Write-Host 'Packaged board smoke passed.'
}

try {
    if ($SelfTest) { Test-Fixtures } else { Invoke-PackagedSmoke }
} catch {
    [Console]::Error.WriteLine("Board smoke failed. $($_.Exception.Message)")
    exit 1
}

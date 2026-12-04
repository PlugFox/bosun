# Read the root task's definition and state, the daemon processes, and TCP listeners.
param(
    [string]$TaskName = $env:BOSUN_PREFLIGHT_TASK_NAME,
    [int]$WebPort = $env:BOSUN_PREFLIGHT_WEB_PORT,
    [string]$ImageName = $env:BOSUN_PREFLIGHT_IMAGE_NAME
)

Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)

try {
    $scheduler = New-Object -ComObject 'Schedule.Service'
    $scheduler.Connect()
    $task = $null
    foreach ($entry in $scheduler.GetFolder('\').GetTasks(1)) {
        if ($entry.Name -ne $TaskName) { continue }
        $actions = $entry.Definition.Actions
        $wrapped = $false
        $arguments = ''
        if ($actions.Count -eq 1 -and $actions.Item(1).Type -eq 0) {
            $action = $actions.Item(1)
            $wrapper = Join-Path $env:SystemRoot 'System32/conhost.exe'
            $command = [Environment]::ExpandEnvironmentVariables($action.Path)
            $wrapped = $command.Replace('/', '\') -ieq $wrapper
            $arguments = $action.Arguments
        }
        $task = @{ state = [int]$entry.State; wrapped = $wrapped; arguments = $arguments }
        break
    }
    $processes = @(Get-CimInstance -ClassName Win32_Process -Property ProcessId,Name,ExecutablePath,CreationDate |
        Where-Object Name -eq $ImageName |
        ForEach-Object {
            @{ pid = [int]$_.ProcessId; path = $_.ExecutablePath; started = [string]$_.CreationDate.Ticks }
        })
    $listeners = @()
    if ($WebPort) {
        $listeners = @(Get-NetTCPConnection | Where-Object { $_.State -eq 'Listen' -and $_.LocalPort -eq $WebPort } |
            ForEach-Object { [int]$_.OwningProcess } | Sort-Object -Unique)
    }
    @{ task = $task; processes = $processes; listeners = $listeners } | ConvertTo-Json -Depth 4 -Compress
} catch {
    [Console]::Error.WriteLine('Windows task, process, or listener inspection failed.')
    exit 1
}

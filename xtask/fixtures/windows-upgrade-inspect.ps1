# Exercise the PowerShell projection with no access to live task or process state.
Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'

function New-Object([string]$ComObject) {
    if ($ComObject -ne 'Schedule.Service') { throw 'Unexpected COM object.' }
    $actions = [pscustomobject]@{ Count = 1; FixtureAction = @{
        Type = 0
        Path = '%SystemRoot%\System32\conhost.exe'
        Arguments = '--headless "C:\Synthetic Program\bosund.exe" --endpoint synthetic-pipe'
    } }
    $actions | Add-Member ScriptMethod Item {
        param($Index)
        if ($Index -ne 1) { throw 'Unexpected task action.' }
        $this.FixtureAction
    }
    $folder = [pscustomobject]@{ FixtureTask = @{
        Name = 'synthetic-task'; State = 3; Definition = @{ Actions = $actions }
    } }
    $folder | Add-Member ScriptMethod GetTasks { $this.FixtureTask }
    $scheduler = [pscustomobject]@{ FixtureFolder = $folder }
    $scheduler | Add-Member ScriptMethod Connect {}
    $scheduler | Add-Member ScriptMethod GetFolder {
        param($Path)
        if ($Path -ne '\') { throw 'Unexpected scheduler folder.' }
        $this.FixtureFolder
    }
    $scheduler
}

function Get-CimInstance([string]$ClassName, [string[]]$Property) {
    if ($ClassName -ne 'Win32_Process' -or $Property.Count -ne 4) { throw 'Unexpected process query.' }
    @{ ProcessId = 123; Name = 'bosund.exe'; ExecutablePath = 'C:\Synthetic Program\bosund.exe'; CreationDate = [datetime]::new(1) }
    @{ ProcessId = 456; Name = 'other.exe'; ExecutablePath = 'C:\Synthetic Program\other.exe'; CreationDate = [datetime]::new(1) }
}

function Get-NetTCPConnection {
    @{ State = 'Listen'; LocalPort = 38055; OwningProcess = 123 }
    @{ State = 'Listen'; LocalPort = 38055; OwningProcess = 123 }
    @{ State = 'Established'; LocalPort = 38055; OwningProcess = 456 }
    @{ State = 'Listen'; LocalPort = 38056; OwningProcess = 789 }
}

& (Join-Path $PSScriptRoot '../../scripts/windows-upgrade-inspect.ps1') -TaskName synthetic-task -WebPort 38055 -ImageName bosund.exe

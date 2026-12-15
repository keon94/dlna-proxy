# Register dlna-proxy as a delayed Windows sign-in task.
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$ExecutablePath,

    [string]$ConfigPath,

    [string]$TaskName = 'DLNA Proxy',

    [switch]$Force
)

$ErrorActionPreference = 'Stop'

if ([string]::IsNullOrWhiteSpace($ExecutablePath)) {
    $ExecutablePath = Join-Path $PSScriptRoot 'target\x86_64-pc-windows-gnu\release\dlna-proxy.exe'
}
if ([string]::IsNullOrWhiteSpace($ConfigPath)) {
    $ConfigPath = Join-Path $PSScriptRoot 'config.toml'
}

$executable = (Resolve-Path -LiteralPath $ExecutablePath -ErrorAction Stop).ProviderPath
$config = (Resolve-Path -LiteralPath $ConfigPath -ErrorAction Stop).ProviderPath
if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
    throw "Executable is not a file: $executable"
}
if (-not (Test-Path -LiteralPath $config -PathType Leaf)) {
    throw "Config is not a file: $config"
}
if ([IO.Path]::GetExtension($executable) -ne '.exe') {
    throw "Executable must be an .exe file: $executable"
}
if ([string]::IsNullOrWhiteSpace($TaskName)) {
    throw 'TaskName cannot be empty'
}
if ((Get-ScheduledTask -TaskName $TaskName -TaskPath '\' -ErrorAction SilentlyContinue) -and -not $Force) {
    throw "Scheduled task already exists: $TaskName"
}

$user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$action = New-ScheduledTaskAction -Execute $executable -Argument "-c `"$config`"" -WorkingDirectory (Split-Path -Parent $executable)
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
$trigger.Delay = 'PT1M'
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType S4U -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet `
    -ExecutionTimeLimit ([TimeSpan]::Zero) `
    -MultipleInstances IgnoreNew `
    -AllowStartIfOnBatteries `
    -DontStopIfGoingOnBatteries `
    -RestartCount 3 `
    -RestartInterval (New-TimeSpan -Minutes 1)

$task = New-ScheduledTask -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Description 'DLNA proxy (starts one minute after sign-in)'
if ($PSCmdlet.ShouldProcess($TaskName, 'Register delayed sign-in task')) {
    $registerOptions = @{
        TaskName = $TaskName
        TaskPath = '\'
        InputObject = $task
        ErrorAction = 'Stop'
    }
    if ($Force) {
        $registerOptions.Force = $true
    }
    Register-ScheduledTask @registerOptions | Out-Null
    Write-Output "Registered delayed sign-in task '$TaskName' for $user."
}

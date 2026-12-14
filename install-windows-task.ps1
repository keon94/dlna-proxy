# Register dlna-proxy as a manually started Windows scheduled task.
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [Parameter(Mandatory = $true)]
    [string]$ExecutablePath,

    [Parameter(Mandatory = $true)]
    [string]$ConfigPath,

    [string]$TaskName = 'DLNA Proxy'
)

$ErrorActionPreference = 'Stop'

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
if (Get-ScheduledTask -TaskName $TaskName -TaskPath '\' -ErrorAction SilentlyContinue) {
    throw "Scheduled task already exists: $TaskName"
}

$user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$action = New-ScheduledTaskAction -Execute $executable -Argument "-c `"$config`"" -WorkingDirectory (Split-Path -Parent $executable)
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType S4U -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet `
    -ExecutionTimeLimit ([TimeSpan]::Zero) `
    -MultipleInstances IgnoreNew `
    -AllowStartIfOnBatteries `
    -DontStopIfGoingOnBatteries `
    -RestartCount 3 `
    -RestartInterval (New-TimeSpan -Minutes 1)

# No trigger: Task Scheduler will run this only when started manually.
$task = New-ScheduledTask -Action $action -Principal $principal -Settings $settings -Description 'DLNA proxy (manual start)'
if ($PSCmdlet.ShouldProcess($TaskName, 'Register manual scheduled task')) {
    Register-ScheduledTask -TaskName $TaskName -TaskPath '\' -InputObject $task -ErrorAction Stop | Out-Null
    Write-Output "Registered manual scheduled task '$TaskName' for $user."
}

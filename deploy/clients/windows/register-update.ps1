# Run as the account that owns this installation, only after approval.
[CmdletBinding(SupportsShouldProcess)]
param(
    [Parameter(Mandatory)][string]$Python,
    [Parameter(Mandatory)][string]$Config
)
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Python).FullName
$settings = (Get-Item -LiteralPath $Config).FullName
$scriptPath = (Get-Item -LiteralPath "$PSScriptRoot\..\..\updater\update.py").FullName
$arguments = '-IB "{0}" "{1}"' -f $scriptPath, $settings
$action = New-ScheduledTaskAction -Execute $exe -Argument $arguments
$trigger = New-ScheduledTaskTrigger -Once -At ((Get-Date).AddMinutes(5)) -RepetitionInterval (New-TimeSpan -Minutes 15)
$options = New-ScheduledTaskSettingsSet -StartWhenAvailable -MultipleInstances IgnoreNew
if ($PSCmdlet.ShouldProcess($settings, 'Register per-user Checklist channel update')) {
    Register-ScheduledTask -TaskName 'Checklist channel update' -Action $action -Trigger $trigger -Settings $options
}

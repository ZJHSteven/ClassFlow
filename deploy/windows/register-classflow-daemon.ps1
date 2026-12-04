<#
.SYNOPSIS
ClassFlow 只注册一个用户级 Windows 守护任务。
.DESCRIPTION
Windows 计划任务只负责登录启动与异常退出恢复，不调度课程、登录或下载。
十分钟/小时轮询由 Daemon 的 Tokio 定时器负责，不申请管理员权限。
不带参数仅预览；-InstallDisabled 注册为禁用状态，禁止自动切换生产。
#>
[CmdletBinding()]
param(
    [switch]$InstallDisabled,
    [string]$Root = 'D:\AppData\ClassFlow\production',
    [string]$AppRoot = 'D:\App\ClassFlow'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$name = 'ClassFlow-Daemon'
$binary = Join-Path $AppRoot 'backend.exe'
$user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
if (-not $InstallDisabled) {
    Write-Output "$name：用户登录启动 --daemon；异常退出后一分钟尝试重启。"
    Write-Output '十分钟扫描、按需课程 Worker 和登录检查都由 Daemon 自行处理。'
    return
}
if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
    throw "正式 Rust 二进制不存在：$binary"
}
if (Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue) {
    throw "$name 已存在，拒绝覆盖生产计划任务"
}
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
$action = New-ScheduledTaskAction -Execute $binary -Argument '--daemon' -WorkingDirectory $Root
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
$settings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -StartWhenAvailable -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 100 -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -Disable
Register-ScheduledTask -TaskName $name -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Description '唯一ClassFlow守护任务：内部巡检及按需Worker' | Out-Null
if ((Get-ScheduledTask -TaskName $name).State -ne 'Disabled') {
    Disable-ScheduledTask -TaskName $name | Out-Null
}
Write-Output "REGISTERED_DISABLED $name"

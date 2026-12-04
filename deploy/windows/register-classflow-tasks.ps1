<#
.SYNOPSIS
为当前 Windows 用户登记 ClassFlow 三项非提权计划任务。
.DESCRIPTION
仅在 -InstallDisabled 显式指定时注册，创建后全部 Disabled，不启动生产。
使用当前登录账户的 Interactive 令牌，不安装管理员服务，也不绕过审批。
API 登录自启且错误后一分钟恢复最多三次；Worker 每10分钟扫描/处理一次；
Auth 每小时检测 SmartClass 真实会话状态。所有任务设置 IgnoreNew 防重复。
N100 停机、最终 SQLite 和 Local Artifact 验收后，才写入生产批准哨兵并启用。
#>
[CmdletBinding()]
param(
    [switch]$InstallDisabled,
    [string]$Root = 'D:\AppData\ClassFlow\production',
    [string]$AppRoot = 'D:\App\ClassFlow'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$pwsh = (Get-Command pwsh -ErrorAction Stop).Source
$launcher = Join-Path $AppRoot 'start-classflow.ps1'
$binary = Join-Path $AppRoot 'backend.exe'
$user = [Security.Principal.WindowsIdentity]::GetCurrent().Name

if (-not $InstallDisabled) {
    Write-Output '预览：ClassFlow-API（登录即启动）、ClassFlow-Worker（10分钟）、ClassFlow-Auth（60分钟）。'
    Write-Output '实际注册必须提供 -InstallDisabled；任务只登记为 Disabled，绝不启动生产。'
    return
}
foreach ($path in @($launcher, $binary)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "缺少已验收的正式程序或启动器：$path"
    }
}

$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited

function New-DailyRepeatingTrigger {
    param([int]$EveryMinutes)
    # 每天午夜重新开始重复周期，避免一次性31天任务到期后无声停止。
    $trigger = New-ScheduledTaskTrigger -Daily -At '00:00'
    $trigger.Repetition = New-CimInstance -ClientOnly -Namespace 'root/Microsoft/Windows/TaskScheduler' -ClassName MSFT_TaskRepetitionPattern -Property @{
        Interval = ('PT{0}M' -f $EveryMinutes)
        Duration = 'P1D'
        StopAtDurationEnd = $false
    }
    return $trigger
}

$specs = @(
    @{
        Name = 'ClassFlow-API'
        Mode = 'api'
        Trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
        MaxRun = [TimeSpan]::Zero
    },
    @{
        Name = 'ClassFlow-Worker'
        Mode = 'worker'
        Trigger = New-DailyRepeatingTrigger -EveryMinutes 10
        MaxRun = (New-TimeSpan -Hours 4)
    },
    @{
        Name = 'ClassFlow-Auth'
        Mode = 'auth'
        Trigger = New-DailyRepeatingTrigger -EveryMinutes 60
        MaxRun = (New-TimeSpan -Minutes 3)
    }
)

foreach ($spec in $specs) {
    $args = '-NoLogo -NoProfile -NonInteractive -File "{0}" -Root "{1}" -Executable "{2}" -Mode {3}' -f $launcher, $Root, $binary, $spec.Mode
    $action = New-ScheduledTaskAction -Execute $pwsh -Argument $args -WorkingDirectory $Root
    $settingsArgs = @{
        MultipleInstances = 'IgnoreNew'
        StartWhenAvailable = $true
        ExecutionTimeLimit = $spec.MaxRun
        Disable = $true
    }
    if ($spec.Mode -eq 'api') {
        $settingsArgs.RestartCount = 3
        $settingsArgs.RestartInterval = (New-TimeSpan -Minutes 1)
        $settingsArgs.AllowStartIfOnBatteries = $true
        $settingsArgs.DontStopIfGoingOnBatteries = $true
    }
    $settings = New-ScheduledTaskSettingsSet @settingsArgs
    if (Get-ScheduledTask -TaskName $spec.Name -ErrorAction SilentlyContinue) {
        throw "已有计划任务 $($spec.Name)，拒绝覆盖或误关生产。"
    }
    Register-ScheduledTask -TaskName $spec.Name -Action $action -Trigger $spec.Trigger -Principal $principal -Settings $settings -Description ('ClassFlow 用户级 '+$spec.Mode+'；只在单主切换验收后启用') | Out-Null
    $created = Get-ScheduledTask -TaskName $spec.Name -ErrorAction Stop
    if ($created.State -ne 'Disabled') {
        Disable-ScheduledTask -TaskName $spec.Name | Out-Null
    }
    Write-Output ('REGISTERED_DISABLED ' + $spec.Name)
}

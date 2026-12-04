<#
.SYNOPSIS
Windows 用户级计划任务入口，按模式启动常驻 API、一次性 Worker 或登录检测。
.DESCRIPTION
此脚本读取受 ACL 保护的 backend.env 与 windows-overrides.env；只解析 KEY=VALUE，
绝不执行配置中的脚本，也不输出凭据。由 Windows 计划任务调度而非安装管理员服务。
生产数据和程序隔离：D:\AppData\ClassFlow\production 与 D:\App\ClassFlow。
未经过最终单主切换验收前，生产目录缺少 cutover-approved.flag 时禁止启动。
.PARAMETER Root
ClassFlow 的 Windows 生产或预演数据根目录。
.PARAMETER Mode
api / worker / auth / combined；常驻只运行 api，工作流程走 worker。
.PARAMETER Executable
可执行文件路径，默认使用 D:\App\ClassFlow\backend.exe；单测可传开发编译产物。
.PARAMETER Preflight
禁用已知后台自动扫描、Notes、通知等任务，绑定独立端口 18787。
即使开启此开关，也只能用没有 pending/running 任务的独立数据库预演。
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Root,
    [ValidateSet('api','worker','auth','combined')]
    [string]$Mode = 'api',
    [string]$Executable = 'D:\App\ClassFlow\backend.exe',
    [switch]$Preflight
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Root = [IO.Path]::GetFullPath($Root)

# 防止在 N100 仍是主节点期间被用户登录计划任务意外唤醒，产生双重写入者。
# 正式切换时由验收流程在停 N100、最终数据校验后才写入批准标记。
$productionRoot = [IO.Path]::GetFullPath('D:\AppData\ClassFlow\production')
if ($Root.TrimEnd('\') -ieq $productionRoot.TrimEnd('\') -and -not $Preflight) {
    if (-not (Test-Path -LiteralPath (Join-Path $Root 'cutover-approved.flag'))) {
        throw '生产切换尚未批准：N100仍可能运行，拒绝启动Windows正式ClassFlow'
    }
}

# 不使用 Invoke-Expression：环境文件可能保存访问令牌，必须严格当普通数据解析。
function Import-ClassFlowEnvFile {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "缺少环境文件：$Path"
    }
    foreach ($line in [IO.File]::ReadAllLines($Path, [Text.Encoding]::UTF8)) {
        $clean = $line.TrimStart([char]0xFEFF).Trim()
        if (-not $clean -or $clean.StartsWith('#')) { continue }
        if ($clean -notmatch '^([A-Za-z_][A-Za-z0-9_]*)=(.*)$') {
            throw "环境文件格式无效（不输出原始内容）：$Path"
        }
        $key = $Matches[1]
        $value = $Matches[2].Trim()
        if ($value.Length -ge 2 -and (
            ($value.StartsWith('"') -and $value.EndsWith('"')) -or
            ($value.StartsWith("'") -and $value.EndsWith("'"))
        )) {
            $value = $value.Substring(1, $value.Length - 2)
        }
        [Environment]::SetEnvironmentVariable($key, $value, 'Process')
    }
}

# 先加载源 Linux 的业务凭据，再用 Windows 专有路径/本地端点覆盖。
Import-ClassFlowEnvFile (Join-Path $Root 'config\backend.env')
Import-ClassFlowEnvFile (Join-Path $Root 'config\windows-overrides.env')

if ($Preflight) {
    # 只能在已验证为静态、无待恢复任务的库上使用，防止双采集和重复发布。
    $env:CLASSFLOW_BIND_ADDR = '127.0.0.1:18787'
    foreach ($key in @(
        'CLASSFLOW_SMARTCLASS_COLLECTOR_ENABLED',
        'CLASSFLOW_NOTES_ENABLED',
        'CLASSFLOW_NOTIFICATIONS_ENABLED',
        'CLASSFLOW_SUMMARY_EMAIL_ENABLED',
        'CLASSFLOW_SUMMARY_BACKFILL_ENABLED',
        'CLASSFLOW_SCHEDULE_MONITOR_ENABLED',
        'CLASSFLOW_NETWORK_HEALTH_ENABLED'
    )) {
        [Environment]::SetEnvironmentVariable($key, 'false', 'Process')
    }
}

# 进程直接运行（而不是 Start-Process 后立即退出），让 Windows 任务计划
# 检测真正的 Rust 退出码、按错误重启，并保证 Worker 结束释放内存。
$binary = [IO.Path]::GetFullPath($Executable)
if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
    throw "后端可执行文件不存在：$binary"
}
Set-Location -LiteralPath $Root
$modeArg = switch ($Mode) {
    'api' { '--api' }
    'worker' { '--worker-once' }
    'auth' { '--auth-check' }
    'combined' { '--combined' }
}
& $binary $modeArg
exit $LASTEXITCODE

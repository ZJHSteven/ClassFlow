<#
.SYNOPSIS
在 Windows 上加载专用环境配置并启动 ClassFlow 后端（支持 -Preflight）。
.DESCRIPTION
服务程序由 NSSM 托管。此脚本读取受 ACL 保护的 backend.env，再按顺序应用
windows-overrides.env；仅解析 KEY=VALUE，不执行配置中的脚本，也不输出凭据。
运行目录必须包含 bin/backend.exe、config/backend.env、config/windows-overrides.env。
注意：正式启动前必须先停止 N100 的生产实例并迁入最终 SQLite，避免双写。
.PARAMETER Root
ClassFlow 的 Windows 生产或预演数据根目录。
.PARAMETER Preflight
禁用已知后台自动扫描、Notes、通知等任务，绑定独立端口 18787。
即使开启此开关，也只能用没有 pending/running 任务的独立数据库预演。
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Root,
    [switch]$Preflight
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Root = [IO.Path]::GetFullPath($Root)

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

# NSSM 管理 PowerShell 父进程，直接等待 Rust 后端退出并返回退出码供自动恢复。
$binary = Join-Path $Root 'bin\backend.exe'
if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
    throw "后端可执行文件不存在：$binary"
}
Set-Location -LiteralPath $Root
& $binary
exit $LASTEXITCODE

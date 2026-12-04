<#
.SYNOPSIS
ClassFlow“等待现有课程安全结束后”的一次性用户态Release切换。

.DESCRIPTION
为什么不能立即替换：
  当前已经有15条旧N100 HTTP502/524任务正在Windows并发下载/ASR，
  Windows可能锁定运行中的backend.exe；强行Stop或覆盖会中断Gateway
  检查点与已完成的课稿，造成新的损坏。

该脚本不是新的Windows计划任务，不常驻系统服务。运行一次后会：
  1. 只读检查SQLite，直到没有 pending/running 课程任务；
     Notes允许继续生成，但必须有持久Archive conversation ID可恢复；
  2. 检查本机只有ClassFlow-Daemon一个backend.exe，没有任何其它Backend
     子进程（含下载、Notes或通知housekeeping）；
  3. 对照新Release SHA256及--help；
  4. 在本机做生产SQLite在线backup+旧exe备份；
  5. 停止唯一的计划任务、替换可执行文件、启动、验证HTTP健康及唯一任务；
  6. 成功或回滚后立即退出，不会增加第二个永久守护任务。

参数：
  -CheckOnly 只读检查，无文件/服务变更。
  -AutoWhenIdle 用户已批准的受保护一次性部署；最多扫描MaxChecks轮。

重要：不要把“部署器已启动”冒充“新代码已经切换成功”；以实际日志
  IDLE_UPGRADE_SUCCESS 为最终确认。若失败记录回滚动作并退出。
#>
[CmdletBinding()]
param(
    [switch]$CheckOnly,
    [switch]$AutoWhenIdle,
    [ValidateRange(1,1440)]
    [int]$MaxChecks=720,
    [ValidateRange(5,300)]
    [int]$IntervalSeconds=45
)

Set-StrictMode -Version Latest
$ErrorActionPreference='Stop'
$app='D:\App\ClassFlow\backend.exe'
$next='D:\App\ClassFlow\backend-next.exe'
$prod='D:\AppData\ClassFlow\production'
$sqlite=Join-Path $prod 'data\classflow.db'
$task='ClassFlow-Daemon'
$rollbackRoot='D:\AppData\ClassFlow\migration-staging\rollback'
$oldExe=Join-Path $rollbackRoot 'backend-before-recorderhub-20261205.exe'
$backupDb=Join-Path $rollbackRoot 'classflow-before-recordhub-runtime-switch-20261205.db'
$python='D:\App\uv\python\bin\python.exe'

function Get-ProductionIdle {
    # 注意：这里的连接是SQLite只读URI，不会修改当前正在执行的任务状态。
    $sql="import sqlite3,sys;c=sqlite3.connect('file:'+sys.argv[1]+'?mode=ro',uri=True);print(c.execute('SELECT count(*) FROM tasks WHERE status IN (?,?)',('pending','running')).fetchone()[0]);print(c.execute('SELECT count(*) FROM lecture_notes WHERE status IN (?,?,?)',('pending','generating','publishing')).fetchone()[0]);print(c.execute('SELECT count(*) FROM lecture_notes WHERE status=? AND (conversation_id IS NULL OR trim(conversation_id)=?)',('generating','')).fetchone()[0])"
    $counts=@(& $python -c $sql $sqlite)
    if($LASTEXITCODE -ne 0 -or $counts.Count -ne 3){throw 'SQLite read-only idle query failed'}
    $workers=@(Get-CimInstance Win32_Process -Filter "Name='backend.exe'" | Where-Object{
        # 旧Daemon是唯一获准保留的生产进程；如果Notes/邮件housekeeping正在
        # 运行，不能在它将外部结果提交至SQLite的一半途中重启服务。
        $_.CommandLine -notmatch '--daemon'
    })
    return [pscustomobject]@{
        ActiveTasks=[int]$counts[0]
        ActiveNotes=[int]$counts[1]
        UndurableGeneratingNotes=[int]$counts[2]
        OtherBackendProcesses=$workers.Count
        Eligible=([int]$counts[0] -eq 0 -and [int]$counts[2] -eq 0 -and $workers.Count -eq 0)
    }
}

if(-not (Test-Path $sqlite) -or -not (Test-Path $app)){throw '生产数据库或后端不存在'}
if(-not (Test-Path $next)){throw '尚未放置通过回归验收的下一版backend-next.exe'}
if(-not (Test-Path $python)){throw 'Python解释器不存在'}
if($CheckOnly){
    $state=Get-ProductionIdle
    Write-Output ('IDLE_UPGRADE_PREFLIGHT='+($state|ConvertTo-Json -Compress))
    return
}
if(-not $AutoWhenIdle){throw '实际切换需要显式指定 -AutoWhenIdle，默认禁止变更'}

$lock=Join-Path $prod 'tmp\classflow-release-upgrade.lock'
$handle=$null
try{
    # 操作系统句柄独占锁：重复调用此脚本不会创建两个相互竞争的升级器。
    $handle=[IO.File]::Open($lock,[IO.FileMode]::OpenOrCreate,[IO.FileAccess]::ReadWrite,[IO.FileShare]::None)
    $ready=$false
    for($i=1;$i -le $MaxChecks;$i++){
        $state=Get-ProductionIdle
        if($state.Eligible){
            $ready=$true
            Write-Output ('IDLE_UPGRADE_SAFE_WINDOW_CONFIRMED='+($state|ConvertTo-Json -Compress))
            break
        }
        if($i -eq 1 -or $i % 10 -eq 0){
            Write-Output ("IDLE_UPGRADE_WAIT "+$i+" tasks="+$state.ActiveTasks+
                          " notes="+$state.ActiveNotes+" nonDurableNotes="+
                          $state.UndurableGeneratingNotes+" activeBackendChildren="+$state.OtherBackendProcesses)
        }
        Start-Sleep -Seconds $IntervalSeconds
    }
    if(-not $ready){throw 'Idle window not reached within configured bounded checks'}
    if((Test-Path $oldExe) -or (Test-Path $backupDb)){throw 'Rollback filename collision; refusing overwrite'}
    $help=(& $next --help) -join ' '
    $helpExitCode=$LASTEXITCODE
    $hasAudioHelp=$help.Contains('CLASSFLOW_RECORDERHUB_AUDIO_SCRIPT')
    $hasCanonicalHelp=$help.Contains('CLASSFLOW_CANONICAL_MARKDOWN_SCRIPT')
    Write-Output ('IDLE_UPGRADE_HELP_PREFLIGHT exit='+$helpExitCode+
                  ' audio='+$hasAudioHelp+' canonical='+$hasCanonicalHelp)
    if($helpExitCode -ne 0 -or -not $hasAudioHelp -or -not $hasCanonicalHelp){
        throw 'Candidate Release CLI-help missing required RecorderHub/Canonical migration capabilities'
    }
    $oldHash=(Get-FileHash $app -Algorithm SHA256).Hash
    $newHash=(Get-FileHash $next -Algorithm SHA256).Hash
    Copy-Item $app $oldExe
    $sql="import sqlite3,sys;a=sqlite3.connect('file:'+sys.argv[1]+'?mode=ro',uri=True);b=sqlite3.connect(sys.argv[2]);a.backup(b);assert b.execute('PRAGMA integrity_check').fetchone()[0]=='ok';print('SQLITE_BACKUP_VERIFIED')"
    & $python -c $sql $sqlite $backupDb
    if($LASTEXITCODE -ne 0){throw 'SQLITE backup failed, original daemon left running'}
    $finished=$false
    try {
        Disable-ScheduledTask -TaskName $task | Out-Null
        Stop-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue
        for($i=0;$i -lt 20;$i++){
            Start-Sleep -Milliseconds 500
            $existing=@(Get-CimInstance Win32_Process -Filter "Name='backend.exe'")
            if($existing.Count -eq 0){break}
        }
        if($existing.Count -gt 0){throw 'Old ClassFlow backend still running; refusing replace'}
        Copy-Item $next $app -Force
        if((Get-FileHash $app -Algorithm SHA256).Hash -ne $newHash){throw 'New backend SHA256 mismatch'}
        Enable-ScheduledTask -TaskName $task|Out-Null
        Start-ScheduledTask -TaskName $task
        $health=$null
        for($i=0;$i -lt 18;$i++){
            Start-Sleep -Seconds 1
            try {
                $health=Invoke-RestMethod 'http://127.0.0.1:18788/api/v1/health' -TimeoutSec 2
                if($health.status -eq 'ok'){break}
            } catch {}
        }
        if($null -eq $health -or $health.status -ne 'ok'){throw 'New daemon health failed'}
        if((Get-ScheduledTask -TaskName $task).State -ne 'Running'){throw 'ClassFlow-Daemon task not Running'}
        $finished=$true
        Write-Output ('IDLE_UPGRADE_SUCCESS sha256='+$newHash+' api='+$health.status)
    } finally {
        if(-not $finished){
            Write-Output 'IDLE_UPGRADE_FAILED_ROLLBACK_BEGIN'
            Disable-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue|Out-Null
            Stop-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue
            Start-Sleep -Seconds 2
            Copy-Item $oldExe $app -Force
            if((Get-FileHash $app -Algorithm SHA256).Hash -ne $oldHash){throw 'ROLLBACK_BINARY_CHECKSUM_MISMATCH'}
            Enable-ScheduledTask -TaskName $task | Out-Null
            Start-ScheduledTask -TaskName $task
            Write-Output 'IDLE_UPGRADE_ROLLBACK_RESTARTED'
        }
    }
} finally {
    if($null -ne $handle){$handle.Dispose()}
}

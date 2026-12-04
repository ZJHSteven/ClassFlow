/*!
ClassFlow 轻量常驻调度器：Windows Task Scheduler 只负责托管一个 Daemon。

本模块只保留 Tokio 定时器、少量课程键字符串及子进程句柄：
1. Daemon 内部每十分钟执行轻量扫描，不为空扫描启动子进程；
2. 每门课一个独立 OS Worker 进程，课程内的多片段按顺序处理；
3. 最多同时处理 CLASSFLOW_TASK_WORKER_COUNT 门不同课程；
4. 登录检查直接在 Daemon 内执行；只有数据库有笔记/通知待办才启动短寿命 Worker；
5. 所有子进程结束时释放全部占用内存，常驻主程序不会常年保留重型对象。

所有子进程从与 Daemon 相同的生产目录启动、从同一个 SQLite 恢复工作。
即使系统崩溃，课程级 OS 文件锁可以阻止两个进程对同一门课同时写入。
*/

use std::{
    collections::{HashMap, HashSet},
    process::ExitStatus,
    time::{Duration, Instant},
};

use tokio::{process::Command, task::JoinSet, time::MissedTickBehavior};
use tracing::{info, warn};

use crate::{app::AppState, repository::Repository, smartclass::scan_smartclass_once};

/// 进程结束事件统一发给轻量协调器：不在协程中保留完整音频/JSON/ASR 对象。
enum ChildFinished {
    Scan(Result<(), String>),
    Auth(bool),
    Housekeeping(Result<ExitStatus, std::io::Error>),
    Course(String, Result<ExitStatus, std::io::Error>),
}

/// 直接运行当前已部署的同一 Rust 可执行文件。
/// 不在参数中传任何密钥，子进程通过工作目录受 ACL 保护的配置文件取凭据。
async fn run_child(args: Vec<String>) -> Result<ExitStatus, std::io::Error> {
    let exe = std::env::current_exe()?;
    Command::new(exe).args(args).status().await
}

async fn start_available_courses(
    repo: &Repository,
    running: &mut HashSet<String>,
    cooldown: &mut HashMap<String, Instant>,
    children: &mut JoinSet<ChildFinished>,
    max_concurrent: usize,
) {
    if running.len() >= max_concurrent {
        return;
    }
    let keys = match repo.list_runnable_course_keys().await {
        Ok(keys) => keys,
        Err(error) => {
            warn!("Daemon 查询待处理课程失败: {error}");
            return;
        }
    };
    cooldown.retain(|_, retry_at| *retry_at > Instant::now());
    for key in keys {
        if running.len() >= max_concurrent {
            break;
        }
        if cooldown.contains_key(&key) {
            continue;
        }
        if !running.insert(key.clone()) {
            continue;
        }
        let child_key = key.clone();
        children.spawn(async move {
            ChildFinished::Course(
                child_key.clone(),
                // CLI 参数只传 ASCII hex，避免 Windows 命令行编码导致课程键失真。
                run_child(vec![
                    "--course-worker".into(),
                    hex::encode(child_key.as_bytes()),
                ])
                .await,
            )
        });
        info!("启动独立课程 Worker: course_key={key}");
    }
}

pub fn spawn_supervisor(state: AppState) {
    tokio::spawn(async move {
        let repo = state.repo.clone();
        let config = state.config.clone();
        // 常驻内存优先：只有真正有多门不同课程待处理时才扩容独立 Worker。
        // 单门课一律只有一个进程；上限适中，避免瞬间复制很多网络/ASR对象。
        let max_concurrent = config.task_worker_count.clamp(1, 3);
        // 任务计划程序只拉起 Daemon；所有下述时间间隔完全属于本进程内部。
        let poll_secs = config.smartclass_poll_interval_secs.max(60);
        let mut poll = tokio::time::interval(Duration::from_secs(poll_secs));
        poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut auth = tokio::time::interval(Duration::from_secs(3600));
        auth.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut children = JoinSet::<ChildFinished>::new();
        let mut running_courses = HashSet::<String>::new();
        let mut cooldown = HashMap::<String, Instant>::new();
        let mut scanning = false;
        let mut housekeeping = false;
        let mut auth_running = false;

        info!(
            "ClassFlow 内部调度器已启动：课程扫描{poll_secs}秒，认证检查60分钟，课程并行上限={max_concurrent}"
        );
        loop {
            tokio::select! {
                _ = poll.tick() => {
                    if config.smartclass_collector_enabled && !scanning {
                        scanning = true;
                        let state = state.clone();
                        children.spawn(async move {
                            // 只分配当前一次扫描所需网络请求，结束后释放。
                            // 不启动 OS Worker，也不持有 FFmpeg/ASR/笔记上下文。
                            let result = scan_smartclass_once(state.clone()).await;
                            if state.config.schedule_monitor_enabled {
                                if let Err(error) = crate::class_monitor::audit_classes(&state).await {
                                    warn!("课表覆盖率巡检失败: {error}");
                                }
                            }
                            ChildFinished::Scan(result.map_err(|error| error.to_string()))
                        });
                    }
                    if !housekeeping {
                        match repo.has_housekeeping_work().await {
                            Ok(true) => {
                                housekeeping = true;
                                children.spawn(async {
                                    ChildFinished::Housekeeping(
                                        run_child(vec!["--housekeeping-once".into()]).await,
                                    )
                                });
                            }
                            Ok(false) => {} // 没有笔记/通知工作，不启动重型进程。
                            Err(error) => warn!("检测待办笔记/通知失败: {error}"),
                        }
                    }
                    start_available_courses(
                        &repo, &mut running_courses, &mut cooldown, &mut children, max_concurrent,
                    ).await;
                }
                _ = auth.tick() => {
                    if !auth_running && config.smartclass_collector_enabled {
                        auth_running = true;
                        let session = state.smartclass_session.clone();
                        children.spawn(async move {
                            let authenticated = if let Some(manager) = session {
                                manager.auth_status().await.authenticated
                            } else { false };
                            ChildFinished::Auth(authenticated)
                        });
                    }
                }
                result = children.join_next(), if !children.is_empty() => {
                    match result {
                        Some(Ok(ChildFinished::Scan(result))) => {
                            scanning = false;
                            if let Err(error) = result {
                                warn!("Daemon 内部 SmartClass 扫描失败: {error}");
                            }
                            // 扫描刚刚写入 pending 时立即调度，不必等待下一次十分钟 tick。
                            start_available_courses(
                                &repo, &mut running_courses, &mut cooldown, &mut children, max_concurrent,
                            ).await;
                        }
                        Some(Ok(ChildFinished::Housekeeping(exit))) => {
                            housekeeping = false;
                            log_child_exit("Notes/通知周期", &exit);
                        }
                        Some(Ok(ChildFinished::Auth(authenticated))) => {
                            auth_running = false;
                            if !authenticated {
                                warn!("SmartClass 登录态检查未通过，后续扫描将持续重试并记录告警");
                            }
                        }
                        Some(Ok(ChildFinished::Course(key, exit))) => {
                            running_courses.remove(&key);
                            log_child_exit(&format!("课程 {key}"), &exit);
                            // 如果子进程没有拿到课程锁或配置失败，不能立即在
                            // join_next() 分支中无限地重新启动同一课程。
                            // 正常完成也给两秒冷却，防止误配置产生繁忙循环。
                            let delay = if matches!(&exit, Ok(status) if status.success()) {
                                Duration::from_secs(2)
                            } else {
                                Duration::from_secs(90)
                            };
                            cooldown.insert(key.clone(), Instant::now() + delay);
                            // 课程处理结束立即补足其它待处理课程，避免因并发上限排队10分钟。
                            start_available_courses(
                                &repo, &mut running_courses, &mut cooldown, &mut children, max_concurrent,
                            ).await;
                        }
                        Some(Err(error)) => {
                            // 正常 subprocess I/O 错误不会触发 Tokio join panic；
                            // 如果发生协程异常，保留 Daemon 并在下一轮重新检查数据库。
                            warn!("Daemon 监督任务异常: {error}");
                        }
                        None => {}
                    }
                }
            }
        }
    });
}

fn log_child_exit(label: &str, status: &Result<ExitStatus, std::io::Error>) {
    match status {
        Ok(exit) if exit.success() => info!("{label} 子进程完成，内存已释放"),
        Ok(exit) => warn!("{label} 子进程异常退出: {exit}；由 SQLite 检查点在下轮恢复"),
        Err(error) => warn!("{label} 子进程启动失败: {error}；Daemon 保持运行并下轮重试"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn empty_course_queue_never_spawns_heavy_worker() {
        let repo = Repository::connect("sqlite::memory:")
            .await
            .expect("SQLite");
        let mut running = HashSet::new();
        let mut cooldown = HashMap::new();
        let mut children = JoinSet::new();
        start_available_courses(&repo, &mut running, &mut cooldown, &mut children, 3).await;
        assert!(running.is_empty());
        assert!(children.is_empty(), "空闲巡检不应该启动任何 OS Worker");
        assert!(!repo.has_housekeeping_work().await.expect("查询"));
    }
}

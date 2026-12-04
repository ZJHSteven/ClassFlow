/*!
ClassFlow 轻量常驻调度器：Windows Task Scheduler 只负责托管一个 Daemon。

本模块只保留 Tokio 定时器、少量课程键字符串及子进程句柄：
1. Daemon 内部每十分钟执行轻量扫描，不为空扫描启动子进程；
2. 每门课一个独立 OS Worker 进程，进程内三段45分钟录播可并行，
   仅合并稿及成功状态写入串行；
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
    RecorderHub(Result<ExitStatus, std::io::Error>),
    RecorderHubAudio(Result<ExitStatus, std::io::Error>),
    CanonicalMarkdown(Result<ExitStatus, std::io::Error>),
    Course(String, Result<ExitStatus, std::io::Error>),
}

/// 直接运行当前已部署的同一 Rust 可执行文件。
/// 不在参数中传任何密钥，子进程通过工作目录受 ACL 保护的配置文件取凭据。
async fn run_child(args: Vec<String>) -> Result<ExitStatus, std::io::Error> {
    let exe = std::env::current_exe()?;
    Command::new(exe).args(args).status().await
}

/// RecorderHub 的一次历史课堂导入是很短的外部事务，平时并不常驻 Python。
/// 只在本地 SQLite 检查出尚未归档的完整课堂时启动，每次限量处理2堂。
/// 正式脚本路径从受保护的配置读取，工作目录仍是生产目录。
async fn run_recorderhub_backfill(
    python_bin: String,
    script: String,
    database_path: String,
) -> Result<ExitStatus, std::io::Error> {
    Command::new(python_bin)
        .args([
            script.as_str(),
            "--db",
            database_path.as_str(),
            "--limit",
            "2",
            "--apply",
            "--include-partial",
        ])
        .status()
        .await
}

/// 历史音轨强制对齐通过既有Gateway异步队列；每轮至多处理一个视频，
/// 当前忙于普通课堂时脚本立即让路退出，绝不额外常驻一个GPU模型。
async fn run_recorderhub_audio_backfill(
    python_bin: String,
    script: String,
    working_directory: String,
) -> Result<ExitStatus, std::io::Error> {
    Command::new(python_bin)
        .args([
            script.as_str(),
            "--root",
            working_directory.as_str(),
            "--apply",
        ])
        .status()
        .await
}

/// Canonical Markdown独立子进程，完成已有ASR/Notes/summary内容落盘，
/// 未生成Notes的课程绝不凭空创建；内容冲突时原子写脚本会拒绝覆盖。
async fn run_canonical_export(
    python_bin: String,
    script: String,
    working_directory: String,
) -> Result<ExitStatus, std::io::Error> {
    Command::new(python_bin)
        .args([
            script.as_str(),
            "--root",
            working_directory.as_str(),
            "--apply",
        ])
        .status()
        .await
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
        // 配置表示「同时处理的课程数」，不是空闲时预先启动的线程数量。
        // 用户在 Windows 直连 Smart Class 后允许最高十节课并行处理。
        // Daemon 仅查询 SQLite 的 course_key，有几门真正的 pending 课程
        // 才启动几个短寿命 Worker，空闲时仍然是零个重型 Worker。
        // 同课内部最多3片段并行；共享提交Mutex保证合并稿绝无多写竞态。
        let max_concurrent = configured_max_courses(config.task_worker_count);
        // 任务计划程序只拉起 Daemon；所有下述时间间隔完全属于本进程内部。
        let poll_secs = config.smartclass_poll_interval_secs.max(60);
        let mut poll = tokio::time::interval(Duration::from_secs(poll_secs));
        poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut auth = tokio::time::interval(Duration::from_secs(3600));
        auth.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut archive_poll = tokio::time::interval(Duration::from_secs(1800));
        archive_poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // 每10分钟检查一次，而不是每次都执行GPU工作。
        // 没有新音轨时只做SQLite EXISTS；正常课堂CapsWriter队列繁忙则
        // Python子进程立即退出；一个历史对齐任务没结束不叠加第二份。
        let mut audio_archive_poll = tokio::time::interval(Duration::from_secs(600));
        audio_archive_poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut canonical_poll = tokio::time::interval(Duration::from_secs(1800));
        canonical_poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let python_bin =
            std::env::var("CLASSFLOW_PYTHON_BIN").unwrap_or_else(|_| "python".to_string());
        let recorderhub_script = std::env::var("CLASSFLOW_RECORDERHUB_BACKFILL_SCRIPT")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let recorderhub_audio_script = std::env::var("CLASSFLOW_RECORDERHUB_AUDIO_SCRIPT")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let canonical_script = std::env::var("CLASSFLOW_CANONICAL_MARKDOWN_SCRIPT")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let archive_working_directory = std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .to_string_lossy()
            .to_string();
        let sqlite_path = config
            .db_url
            .strip_prefix("sqlite://")
            .unwrap_or(&config.db_url)
            .split('?')
            .next()
            .unwrap_or("./data/classflow.db")
            .to_string();
        let mut children = JoinSet::<ChildFinished>::new();
        let mut running_courses = HashSet::<String>::new();
        let mut cooldown = HashMap::<String, Instant>::new();
        let mut scanning = false;
        let mut housekeeping = false;
        let mut auth_running = false;
        let mut recorderhub_running = false;
        let mut recorderhub_audio_running = false;
        let mut canonical_running = false;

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
                _ = archive_poll.tick() => {
                    if !recorderhub_running {
                        if let Some(script) = recorderhub_script.clone() {
                            match repo.has_unarchived_recorderhub_lecture().await {
                                Ok(true) => {
                                    recorderhub_running = true;
                                    let db = sqlite_path.clone();
                                    let python = python_bin.clone();
                                    children.spawn(async move {
                                        ChildFinished::RecorderHub(
                                            run_recorderhub_backfill(python, script, db).await,
                                        )
                                    });
                                }
                                Ok(false) => {} // 无未归档课程，不创建任何子进程。
                                Err(error) => warn!("RecorderHub 待归档检查失败: {error}"),
                            }
                        }
                    }
                }
                _ = audio_archive_poll.tick() => {
                    if !recorderhub_audio_running {
                        if let Some(script) = recorderhub_audio_script.clone() {
                            match repo.has_recorderhub_audio_backfill_work().await {
                                Ok(true) => {
                                    recorderhub_audio_running = true;
                                    let cwd = archive_working_directory.clone();
                                    let python = python_bin.clone();
                                    children.spawn(async move {
                                        ChildFinished::RecorderHubAudio(
                                            run_recorderhub_audio_backfill(python, script, cwd).await,
                                        )
                                    });
                                }
                                Ok(false) => {} // 全部已有时间轴或者原始音频永久不可获取。
                                Err(error) => warn!("历史音轨补齐队列检查失败: {error}"),
                            }
                        }
                    }
                }
                _ = canonical_poll.tick() => {
                    if !canonical_running {
                        if let Some(script) = canonical_script.clone() {
                            match repo.has_unmaterialized_canonical_markdown().await {
                                Ok(true) => {
                                    canonical_running = true;
                                    let cwd = archive_working_directory.clone();
                                    let python = python_bin.clone();
                                    children.spawn(async move {
                                        ChildFinished::CanonicalMarkdown(
                                            run_canonical_export(python, script, cwd).await,
                                        )
                                    });
                                }
                                Ok(false) => {}
                                Err(error) => warn!("Canonical Markdown待办检查失败: {error}"),
                            }
                        }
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
                        Some(Ok(ChildFinished::RecorderHub(exit))) => {
                            recorderhub_running = false;
                            log_child_exit("RecorderHub 历史原文导入", &exit);
                        }
                        Some(Ok(ChildFinished::RecorderHubAudio(exit))) => {
                            recorderhub_audio_running = false;
                            log_child_exit("RecordHub 历史音轨强制对齐", &exit);
                        }
                        Some(Ok(ChildFinished::CanonicalMarkdown(exit))) => {
                            canonical_running = false;
                            log_child_exit("Canonical三份Markdown落盘", &exit);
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

/// 只约束实际可并行的课程数：避免误将下载的 8 路 Range 连接当成 8 个 Worker。
/// 单个 Worker 还可以在自己的 aria2 下载进程内部使用多个 Range 连接。
fn configured_max_courses(value: usize) -> usize {
    value.clamp(1, 10)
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

    #[test]
    fn course_concurrency_supports_ten_without_preallocating_workers() {
        assert_eq!(configured_max_courses(0), 1);
        assert_eq!(configured_max_courses(3), 3);
        assert_eq!(configured_max_courses(10), 10);
        assert_eq!(configured_max_courses(99), 10);
    }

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

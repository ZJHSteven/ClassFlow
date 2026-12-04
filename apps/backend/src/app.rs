/*!
应用装配层。

该模块把前面各层真正组装到一起：

1. 创建仓储、对象存储、流水线实现与 worker。
2. 恢复重启前未完成任务。
3. 启动 axum 服务，并挂载优雅关闭。
*/

use std::sync::Arc;

use axum::Router;
use tokio::signal;
use tokio::sync::Mutex;
use tokio::sync::broadcast;
use tower_http::{
    cors::{Any, CorsLayer},
    trace::TraceLayer,
};
use tracing::{info, warn};

use crate::{
    artifacts::{ArtifactStore, build_artifact_store},
    asr::{AsrProvider, DashScopeAsrProvider, LocalQwenAsrProvider, RemoteCapsWriterAsrProvider},
    class_monitor::spawn_class_monitor,
    config::AppConfig,
    error::AppResult,
    network::NetworkHealthGate,
    notes::spawn_notes_worker,
    notifications::spawn_notification_worker,
    pipeline::{PipelineIo, RealPipelineIo},
    repository::Repository,
    routes::build_router,
    schedule::CourseSchedule,
    smartclass::{scan_smartclass_once, spawn_smartclass_collector},
    smartclass_session::SmartClassSessionManager,
    summary_email::spawn_summary_email_worker,
    worker::{TaskQueue, cleanup_stale_temp_dirs, persist_only_queue, spawn_workers},
};

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub repo: Repository,
    pub artifact_store: Arc<dyn ArtifactStore>,
    pub pipeline: Arc<dyn PipelineIo>,
    pub asr_provider: Arc<dyn AsrProvider>,
    pub network_health: Arc<NetworkHealthGate>,
    pub course_schedule: Arc<CourseSchedule>,
    /// SmartClass 会话管理器；browser_bridge 模式下为空。
    pub smartclass_session: Option<Arc<SmartClassSessionManager>>,
    pub queue: TaskQueue,
    pub task_list_events: broadcast::Sender<()>,
    /// 每个课堂进程内所有片段共用这一个 Mutex。
    /// 下载和 ASR 可在几个 Tokio worker 中并行，但同一课堂的 manifest/合并稿
    /// 必须按顺序重建，否则先写完的片段可能覆盖后写完片段的完整课稿。
    pub course_artifact_lock: Arc<Mutex<()>>,
}

impl AppState {
    /**
     * 向任务台订阅端广播“任务列表可能已经变化”。
     *
     * 这里故意只发送一个空信号，而不直接把完整任务数组塞进广播：
     *
     * 1. 广播频道主要承担“唤醒 SSE 推送协程”的职责，不负责长期缓存大对象。
     * 2. 真实任务列表仍以数据库为准，SSE 端每次收到信号后再按当前筛选条件重新查询。
     * 3. 即使短时间内连续触发多次更新，接收端也只需要知道“有变化了”，不需要逐条回放。
     */
    pub fn notify_task_list_changed(&self) {
        let _ = self.task_list_events.send(());
    }

    /**
     * 为每个 SSE 客户端创建独立的广播接收端。
     *
     * 这样每个浏览器页签都能按自己的连接生命周期消费更新，不会互相干扰。
     */
    pub fn subscribe_task_list_events(&self) -> broadcast::Receiver<()> {
        self.task_list_events.subscribe()
    }
}

pub async fn run_server(config: AppConfig) -> AppResult<()> {
    run_server_role(config, false).await
}

/// 常驻控制层仅响应 HTTP 请求与读写任务状态；后台工作由单独 worker-once 执行。
pub async fn run_api_only(config: AppConfig) -> AppResult<()> {
    run_server_role(config, true).await
}

/// 新生产模式：Windows 只托管这一项 Daemon。
///
/// Daemon 自己每10分钟唤醒一次内部协调器。协调器再按需启动扫描器、笔记处理器、
/// 每门课程各自独立的进程；真正耗内存的任务进程结束即释放整个地址空间。
/// 常驻 API 只保留数据库连接池与状态对象，不持有任务执行线程。
pub async fn run_daemon(config: AppConfig) -> AppResult<()> {
    init_tracing();
    tokio::fs::create_dir_all(&config.temp_root).await?;
    let _guard = acquire_named_lock(&config.temp_root, "classflow-daemon.lock")?;
    let state = build_state_with_mode(config, false).await?;
    crate::supervisor::spawn_supervisor(state.clone());
    let router = build_app(state.clone());
    let listener = tokio::net::TcpListener::bind(state.config.bind_addr).await?;
    info!(
        "ClassFlow Daemon 常驻：HTTP API + 内部调度器，监听 {}",
        state.config.bind_addr
    );
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| {
            crate::error::AppError::Internal(format!("Daemon HTTP 服务异常退出: {error}"))
        })?;
    Ok(())
}

/// 调度器触发的短寿命扫描子进程。单独启动的意义是及时释放网络会话内存。
pub async fn run_scan_once(config: AppConfig) -> AppResult<()> {
    init_tracing();
    tokio::fs::create_dir_all(&config.temp_root).await?;
    let _lock = acquire_named_lock(&config.temp_root, "classflow-scan.lock")?;
    if config.smartclass_collector_enabled {
        let state = build_state_with_mode(config, false).await?;
        scan_smartclass_once(state).await?;
    }
    Ok(())
}

/// Notes/邮箱/Push/课表巡检使用临时进程，和数据下载彼此独立。
/// 使用全局锁，避免上一次大模型笔记耗时20分钟时，下一轮又发起相同请求。
pub async fn run_housekeeping_once(config: AppConfig) -> AppResult<()> {
    init_tracing();
    tokio::fs::create_dir_all(&config.temp_root).await?;
    let _lock = acquire_named_lock(&config.temp_root, "classflow-housekeeping.lock")?;
    let state = build_state_with_mode(config, false).await?;
    if state.config.notes_enabled {
        crate::notes::run_notes_cycle(state.clone()).await?;
    }
    if state.config.schedule_monitor_enabled {
        crate::class_monitor::audit_classes(&state).await?;
    }
    if state.config.summary_email_enabled {
        crate::summary_email::run_summary_email_cycle(&state).await?;
    }
    if state.config.notifications_enabled {
        crate::notifications::run_notification_cycle(&state).await?;
    }
    Ok(())
}

/// 每一门课程的全部片段由自己的 OS 进程串行处理；不同课程之间可并行。
/// 课程级文件锁先于运行状态恢复，保证其他 Worker 不会因全局恢复误改在途任务。
pub async fn run_course_worker(mut config: AppConfig, course_key: &str) -> AppResult<()> {
    init_tracing();
    tokio::fs::create_dir_all(&config.temp_root).await?;
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(course_key.as_bytes());
    let filename = format!("classflow-course-{}.lock", hex::encode(&hash[..12]));
    let _lock = acquire_named_lock(&config.temp_root, &filename)?;
    // 每门课一个独立进程；同一课最多三个片段同时下载/ASR，且不额外复制OS进程。
    // manifest/合并稿由共享 Mutex 序列化，最终 Notes 仍按完整课堂生成一次。
    config.task_worker_count = 3;
    let state = build_state_with_mode(config, true).await?;
    let recovered = state.repo.normalize_interrupted_course(course_key).await?;
    if recovered > 0 {
        warn!("恢复课程中断的片段任务: course_key={course_key}, count={recovered}");
    }
    for task_id in state.repo.list_pending_ids_for_course(course_key).await? {
        state.queue.enqueue(task_id)?;
    }
    state
        .queue
        .wait_for_idle(std::time::Duration::from_secs(4 * 60 * 60))
        .await?;
    info!("课程独立 Worker 完成并释放内存: course_key={course_key}");
    Ok(())
}

async fn run_server_role(config: AppConfig, api_only: bool) -> AppResult<()> {
    init_tracing();
    let state = build_state_with_mode(config, !api_only).await?;
    let router = build_app(state.clone());

    if !api_only {
        state
            .repo
            .prune_task_events(
                state.config.task_event_retention_days,
                state.config.task_event_retention_rows_per_task,
            )
            .await?;

        let temp_jobs_root = state.config.temp_root.join("jobs");
        // 启动清理必须发生在 recoverable task 重新入队之前，否则 cleaner 可能与刚启动的
        // worker 同时操作同一 work_dir。清理器会查询 SQLite，只删除真正无引用/可重建的
        // 陈旧缓存，并保留仍被任务引用的 M4A checkpoint。
        let removed =
            cleanup_stale_temp_dirs(&temp_jobs_root, state.config.cleanup_hours, &state.repo)
                .await?;
        if removed > 0 {
            info!("启动时已清理过期临时目录数量: {}", removed);
        }

        // 上一次进程被停止时，SQLite 里可能仍有 status=running 和最后一帧下载速度。
        // 先把这些“瞬时运行态”归一化成 queued，再统一重新入队，避免 UI 显示僵尸速度。
        let normalized_running = state.repo.normalize_interrupted_running_tasks().await?;
        if normalized_running > 0 {
            info!("启动恢复时已归一化中断任务数量: {}", normalized_running);
        }

        let recoverable_task_ids = state.repo.list_recoverable_task_ids().await?;
        for task_id in recoverable_task_ids {
            if let Err(error) = state.queue.enqueue(task_id.clone()) {
                warn!("恢复任务重新入队失败: task_id={}, error={}", task_id, error);
            }
        }

        spawn_smartclass_collector(state.clone());
        spawn_class_monitor(state.clone());
        spawn_notes_worker(state.clone());
        spawn_summary_email_worker(state.clone());
        spawn_notification_worker(state.clone());
    } else {
        info!("ClassFlow API 常驻控制层：后台扫描、下载/ASR、Notes、邮件及 Push 均由独立进程承担");
    }

    let listener = tokio::net::TcpListener::bind(state.config.bind_addr).await?;
    info!("ClassFlow backend 正在监听 {}", state.config.bind_addr);
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| crate::error::AppError::Internal(format!("HTTP 服务异常退出: {error}")))?;

    Ok(())
}

/// Windows 计划任务每次执行一个完整业务周期，完成后进程退出释放重型依赖内存。
/// API 进程可以继续接收新任务，只会写入 SQLite；下一轮从数据库找待处理任务。
pub async fn run_worker_once(config: AppConfig) -> AppResult<()> {
    init_tracing();
    // OS 文件锁在进程异常退出后自动释放；只依赖 Windows 任务计划的 IgnoreNew
    // 仍不足以阻止有人从终端手动启动第二个 Worker。
    // 锁与共享临时目录同址，API/Worker 使用同一套 production 环境配置。
    tokio::fs::create_dir_all(&config.temp_root).await?;
    let _worker_lock = acquire_worker_lock(&config.temp_root)?;
    let state = build_state_with_mode(config, true).await?;
    cleanup_stale_temp_dirs(
        &state.config.temp_root.join("jobs"),
        state.config.cleanup_hours,
        &state.repo,
    )
    .await?;
    state.repo.normalize_interrupted_running_tasks().await?;
    for task_id in state.repo.list_recoverable_task_ids().await? {
        state.queue.enqueue(task_id)?;
    }
    if state.config.smartclass_collector_enabled {
        if let Err(error) = scan_smartclass_once(state.clone()).await {
            warn!("单轮 SmartClass 扫描失败；仍继续处理数据库任务: {error}");
        }
    }
    // 任务可能耗时几十分钟，不因下一次计划任务触发就强制杀死本轮下载。
    // Windows IgnoreNew + OS 文件锁双重保证不会同时运行两个工作进程。
    state
        .queue
        .wait_for_idle(std::time::Duration::from_secs(4 * 60 * 60))
        .await?;
    if state.config.notes_enabled {
        crate::notes::run_notes_cycle(state.clone()).await?;
    }
    if state.config.schedule_monitor_enabled {
        crate::class_monitor::audit_classes(&state).await?;
    }
    if state.config.summary_email_enabled {
        crate::summary_email::run_summary_email_cycle(&state).await?;
    }
    if state.config.notifications_enabled {
        crate::notifications::run_notification_cycle(&state).await?;
    }
    info!("独立 Worker 本轮工作完成，正常退出");
    Ok(())
}

/// Windows 和 Linux 都使用内核提供的文件锁，自动随句柄释放。
/// 不使用 create_new 的“锁文件是否存在”作为判据，否则意外断电会永久卡住任务。
fn acquire_worker_lock(temp_root: &std::path::Path) -> AppResult<std::fs::File> {
    acquire_named_lock(temp_root, "classflow-worker.lock")
}

/// 内核锁持有者异常退出时，由 OS 自动释放句柄；
/// 不使用易受进程崩溃影响的“仅靠锁文件存在判定”。
fn acquire_named_lock(temp_root: &std::path::Path, name: &str) -> AppResult<std::fs::File> {
    use std::fs::OpenOptions;
    let lock_file = temp_root.join(name);
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .open(&lock_file)?;
    file.try_lock().map_err(|error| {
        crate::error::AppError::Config(format!(
            "本机已经有 ClassFlow Worker 在运行，拒绝双实例：{} ({error})",
            lock_file.display()
        ))
    })?;
    Ok(file)
}

#[cfg(test)]
mod standalone_worker_tests {
    use super::acquire_worker_lock;

    #[test]
    fn os_lock_rejects_second_worker_and_recovers_after_first_exits() {
        let directory = tempfile::tempdir().expect("临时目录");
        let first = acquire_worker_lock(directory.path()).expect("首次锁定");
        assert!(
            acquire_worker_lock(directory.path()).is_err(),
            "同一份数据根目录不得允许两个 Worker 并发处理任务"
        );
        drop(first);
        let _again = acquire_worker_lock(directory.path()).expect("释放句柄后可重新获取锁");
    }
}

pub fn build_app(state: AppState) -> Router {
    build_router(state).layer(TraceLayer::new_for_http()).layer(
        CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any),
    )
}

pub async fn build_state(config: AppConfig) -> AppResult<AppState> {
    build_state_with_mode(config, true).await
}

async fn build_state_with_mode(config: AppConfig, enable_workers: bool) -> AppResult<AppState> {
    tokio::fs::create_dir_all(config.temp_root.join("jobs")).await?;
    tokio::fs::create_dir_all(&config.local_artifact_root).await?;
    tokio::fs::create_dir_all("./data").await?;

    let repo = Repository::connect(&config.db_url)
        .await?
        .with_canonical_root(config.local_artifact_root.clone());
    let course_schedule =
        Arc::new(CourseSchedule::load_optional(&config.course_schedule_path).await?);
    if course_schedule.courses.is_empty() {
        warn!(
            "未加载课程表先验，Notes 将退回录像片段启发式: {}",
            config.course_schedule_path.display()
        );
    } else {
        info!(
            "已加载课程表先验: {} 门课程，来源 {}",
            course_schedule.courses.len(),
            config.course_schedule_path.display()
        );
    }
    let network_health = Arc::new(NetworkHealthGate::from_config(&config));
    let artifact_store = build_artifact_store(&config).await?;
    let artifact_store =
        crate::artifacts::NetworkAwareArtifactStore::wrap(artifact_store, network_health.clone());
    let pipeline: Arc<dyn PipelineIo> =
        Arc::new(RealPipelineIo::new(config.clone(), network_health.clone()));
    let config_arc = Arc::new(config.clone());
    let smartclass_session = match config
        .smartclass_transport
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "direct_http" => Some(Arc::new(
            SmartClassSessionManager::new(config_arc.clone()).await?,
        )),
        "browser_bridge" => None,
        other => {
            return Err(crate::error::AppError::Config(format!(
                "不支持的 CLASSFLOW_SMARTCLASS_TRANSPORT: {other}"
            )));
        }
    };
    let asr_provider: Arc<dyn AsrProvider> =
        match config.asr_provider.trim().to_lowercase().as_str() {
            "dashscope" => Arc::new(DashScopeAsrProvider::new(pipeline.clone())),
            "local_qwen" => Arc::new(LocalQwenAsrProvider::new(config_arc.clone())),
            "remote_capswriter" => Arc::new(RemoteCapsWriterAsrProvider::new(config_arc.clone())),
            other => {
                return Err(crate::error::AppError::Config(format!(
                    "不支持的 CLASSFLOW_ASR_PROVIDER: {other}"
                )));
            }
        };
    let (task_list_events, _) = broadcast::channel::<()>(256);

    let placeholder_queue = spawn_workers_placeholder();
    let mut state = AppState {
        config: config_arc,
        repo,
        artifact_store,
        pipeline,
        asr_provider,
        network_health,
        course_schedule,
        smartclass_session,
        queue: placeholder_queue,
        task_list_events,
        course_artifact_lock: Arc::new(Mutex::new(())),
    };

    let queue = if enable_workers {
        spawn_workers(state.clone(), config.task_worker_count)
    } else {
        persist_only_queue()
    };
    state.queue = queue;
    Ok(state)
}

fn spawn_workers_placeholder() -> TaskQueue {
    persist_only_queue()
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "backend=info,tower_http=info".into());
    if std::env::var("CLASSFLOW_FILE_LOGGING_ENABLED").as_deref() == Ok("true") {
        // 计划任务直接运行 Rust，不再有 PowerShell 常驻父进程接管 stdout。
        // 使用按日期存储的小体积本地日志文件，保存异常退出前的最后错误。
        // 每次写日志时短暂打开文件，常驻内存不增加后台日志队列或专用线程。
        let log_dir = std::path::PathBuf::from("./logs");
        let _ = std::fs::create_dir_all(&log_dir);
        if let Ok(entries) = std::fs::read_dir(&log_dir) {
            let ttl = std::time::Duration::from_secs(14 * 24 * 3600);
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.file_name().is_some_and(|name| {
                    let value = name.to_string_lossy();
                    value.starts_with("classflow-") && value.ends_with(".log")
                }) {
                    continue;
                }
                if entry
                    .metadata()
                    .ok()
                    .and_then(|meta| meta.modified().ok())
                    .and_then(|when| when.elapsed().ok())
                    .is_some_and(|age| age > ttl)
                {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        let make_writer = move || -> Box<dyn std::io::Write + Send> {
            let name = format!("classflow-{}.log", chrono::Local::now().format("%Y-%m-%d"));
            let path = log_dir.join(name);
            // 单日超过 4MiB 时暂停追加，防止无人值守的错误循环填满用户的 D 盘。
            if std::fs::metadata(&path).is_ok_and(|meta| meta.len() >= 4 * 1024 * 1024) {
                return Box::new(std::io::sink());
            }
            match std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                Ok(file) => Box::new(file),
                Err(_) => Box::new(std::io::stderr()),
            }
        };
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(make_writer)
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = signal::ctrl_c().await {
            warn!("监听 Ctrl+C 失败: {}", error);
        }
    };

    #[cfg(unix)]
    let terminate = async {
        let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("应该可以监听 SIGTERM");
        signal.recv().await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

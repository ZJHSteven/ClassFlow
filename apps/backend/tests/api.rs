/*!
这些集成测试直接启动完整的 axum 路由、SQLite 仓储、worker 与 mock 流水线。

测试目标不是只验证某个函数，而是验证“接口 -> 入库 -> 后台执行 -> 课程产物”的整条链路：

1. 鉴权是否生效。
2. intake 是否会真正触发后台任务。
3. 课程聚合与产物读取是否能拿到最终结果。
4. 失败任务是否能通过重试接口重新执行成功。
*/

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use backend::{
    AppConfig, AppError, AppState,
    app::build_app,
    artifacts::{ArtifactStore, LocalArtifactStore},
    config::ArtifactStoreMode,
    error::AppResult,
    models::{NormalizedTranscript, TaskListQuery, TaskStage, TaskStatus},
    network::NetworkHealthGate,
    pipeline::{PipelineIo, ProgressSink},
    repository::Repository,
    worker::{detached_queue, spawn_workers},
};
use chrono::{Duration as ChronoDuration, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::tempdir;
use tower::ServiceExt;

#[derive(Default)]
struct MockPipelineCounters {
    download_calls: AtomicUsize,
    extract_calls: AtomicUsize,
    upload_calls: AtomicUsize,
    submit_calls: AtomicUsize,
    transcribe_calls: AtomicUsize,
    polled_task_ids: Mutex<Vec<String>>,
    stale_task_ids: Mutex<Vec<String>>,
}

#[derive(Clone)]
struct MockPipeline {
    counters: Arc<MockPipelineCounters>,
    fail_first_transcription: bool,
}

#[async_trait]
impl PipelineIo for MockPipeline {
    async fn download_video(
        &self,
        _url: &str,
        target_path: &std::path::Path,
        _progress_sink: Option<Arc<dyn ProgressSink>>,
    ) -> AppResult<()> {
        self.counters.download_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(parent) = target_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(target_path, b"fake-mp4").await?;
        Ok(())
    }

    async fn extract_audio(
        &self,
        _source_video_path: &std::path::Path,
        target_audio_path: &std::path::Path,
    ) -> AppResult<()> {
        self.counters.extract_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(parent) = target_audio_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(target_audio_path, b"fake-audio").await?;
        Ok(())
    }

    async fn upload_audio_for_transcription(
        &self,
        _audio_path: &std::path::Path,
        _progress_sink: Option<Arc<dyn ProgressSink>>,
    ) -> AppResult<String> {
        self.counters.upload_calls.fetch_add(1, Ordering::SeqCst);
        Ok("oss://mock/audio.wav".to_string())
    }

    async fn submit_transcription_task(&self, _file_url: &str) -> AppResult<String> {
        let current = self.counters.submit_calls.fetch_add(1, Ordering::SeqCst);
        Ok(format!("dashscope-mock-task-{}", current + 1))
    }

    async fn poll_transcription_task(&self, _task_id: &str) -> AppResult<NormalizedTranscript> {
        self.counters
            .polled_task_ids
            .lock()
            .expect("测试记录锁不应中毒")
            .push(_task_id.to_string());
        if self
            .counters
            .stale_task_ids
            .lock()
            .expect("测试记录锁不应中毒")
            .iter()
            .any(|task_id| task_id == _task_id)
        {
            return Err(AppError::External(format!(
                "查询百炼转写任务失败，HTTP=404，task_id={_task_id}"
            )));
        }

        let current = self
            .counters
            .transcribe_calls
            .fetch_add(1, Ordering::SeqCst);
        if self.fail_first_transcription && current == 0 {
            return Err(AppError::External("模拟转写失败".to_string()));
        }

        Ok(NormalizedTranscript {
            text_display: "这是测试转写".to_string(),
            text_accu: "这是测试转写".to_string(),
            tokens: vec!["这".into(), "是".into(), "测".into(), "试".into()],
            timestamps: vec![0.0, 0.2, 0.4, 0.6],
            duration_seconds: 1.0,
            raw_task_output: json!({"mock": true}),
        })
    }

    async fn cleanup_dir(&self, dir_path: &std::path::Path) -> AppResult<()> {
        if dir_path.exists() {
            tokio::fs::remove_dir_all(dir_path).await?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct MockArtifactStoreCounters {
    put_calls: AtomicUsize,
}

struct MockArtifactStore {
    inner: LocalArtifactStore,
    counters: Arc<MockArtifactStoreCounters>,
    fail_first_put: bool,
}

#[async_trait]
impl ArtifactStore for MockArtifactStore {
    async fn put_bytes(&self, path: &str, content_type: &str, bytes: Vec<u8>) -> AppResult<()> {
        let current = self.counters.put_calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_first_put && current == 0 {
            return Err(AppError::External("模拟产物写入失败".to_string()));
        }
        self.inner.put_bytes(path, content_type, bytes).await
    }

    async fn get_bytes(&self, path: &str) -> AppResult<backend::models::StoredObject> {
        self.inner.get_bytes(path).await
    }

    async fn delete(&self, path: &str) -> AppResult<()> {
        self.inner.delete(path).await
    }
}

async fn build_test_state(
    fail_first_transcription: bool,
    fail_first_artifact_put: bool,
) -> (AppState, tempfile::TempDir, Arc<MockPipelineCounters>) {
    let temp = tempdir().expect("临时目录应创建成功");
    let db_path = temp.path().join("classflow.db");
    let artifact_root = temp.path().join("artifacts");
    let temp_root = temp.path().join("tmp");

    let config = AppConfig {
        bind_addr: "127.0.0.1:0".parse().expect("测试地址应合法"),
        db_url: format!("sqlite://{}?mode=rwc", db_path.display()),
        bearer_token: "test-token".to_string(),
        default_semester: "2025-2026-2".to_string(),
        temp_root,
        local_artifact_root: artifact_root.clone(),
        task_worker_count: 1,
        download_concurrency: 1,
        upload_concurrency: 1,
        transcribe_concurrency: 1,
        r2_concurrency: 1,
        cleanup_hours: 24,
        artifact_store_mode: ArtifactStoreMode::Local,
        aria2_bin: "aria2c".to_string(),
        download_retry_attempts: 3,
        download_retry_wait_secs: 1.0,
        download_connect_timeout_secs: 5.0,
        download_timeout_secs: 30.0,
        download_split: 2,
        download_connections_per_server: 2,
        download_lowest_speed_limit_bytes: 1024,
        asr_provider: "dashscope".to_string(),
        dashscope_api_key: String::new(),
        dashscope_model: "fun-asr-mtl".to_string(),
        dashscope_submit_url:
            "https://dashscope.aliyuncs.com/api/v1/services/audio/asr/transcription".to_string(),
        dashscope_task_url_template: "https://dashscope.aliyuncs.com/api/v1/tasks/{task_id}"
            .to_string(),
        dashscope_upload_policy_url: "https://dashscope.aliyuncs.com/api/v1/uploads".to_string(),
        dashscope_request_timeout_secs: 30.0,
        dashscope_request_retry_attempts: 2,
        dashscope_request_retry_wait_secs: 0.1,
        upload_retry_attempts: 2,
        upload_retry_wait_secs: 0.1,
        upload_timeout_secs: 30.0,
        dashscope_poll_interval_secs: 1.0,
        dashscope_poll_timeout_secs: 60.0,
        local_asr_python: "python3".to_string(),
        local_asr_script: "./tools/local_asr/local_qwen_asr_once.py".to_string(),
        local_asr_workdir: "/tmp/capswriter".to_string(),
        local_asr_model_dir: "/tmp/capswriter/models/qwen".to_string(),
        local_asr_aligner_dir: "/tmp/capswriter/models/aligner".to_string(),
        local_asr_concurrency: 1,
        local_asr_threads: 0,
        local_asr_threads_batch: 0,
        local_asr_idle_shutdown_secs: 1800,
        local_asr_start_timeout_secs: 120.0,
        local_asr_task_timeout_secs: 0.0,
        remote_capswriter_base_url: "http://127.0.0.1:6020".to_string(),
        remote_capswriter_token: String::new(),
        remote_capswriter_access_client_id: String::new(),
        remote_capswriter_access_client_secret: String::new(),
        remote_capswriter_request_timeout_secs: 30.0,
        remote_capswriter_upload_timeout_secs: 900.0,
        remote_capswriter_poll_interval_secs: 0.1,
        remote_capswriter_poll_timeout_secs: 60.0,
        remote_capswriter_retry_wait_secs: 0.1,
        remote_capswriter_retry_max_wait_secs: 1.0,
        remote_capswriter_max_task_attempts: 4,
        r2_bucket: String::new(),
        r2_endpoint: String::new(),
        r2_access_key_id: String::new(),
        r2_secret_access_key: String::new(),
        r2_region: "auto".to_string(),
        artifact_proxy_base_url: String::new(),
        artifact_proxy_token: String::new(),
        artifact_proxy_access_client_id: String::new(),
        artifact_proxy_access_client_secret: String::new(),
        artifact_proxy_connect_timeout_secs: 10.0,
        artifact_proxy_timeout_secs: 30.0,
        artifact_proxy_retry_attempts: 2,
        artifact_proxy_retry_wait_secs: 0.1,
        network_health_enabled: false,
        network_health_probe_urls: Vec::new(),
        network_health_probe_timeout_secs: 1.0,
        network_health_check_interval_secs: 0.1,
        network_recovery_max_wait_secs: 7200,
        network_health_stable_successes: 1,
        task_event_retention_days: 30,
        task_event_retention_rows_per_task: 200,
        smartclass_collector_enabled: false,
        smartclass_transport: "browser_bridge".to_string(),
        smartclass_base_url: "https://tmu.smartclass.cn".to_string(),
        smartclass_session_file: temp.path().join("smartclass-session.json"),
        smartclass_csrf_aes_key: "80bdbdbaf7494add99198960d715d41b".to_string(),
        smartclass_csrf_aes_iv: "bdbaf7494add9919".to_string(),
        smartclass_bridge_base_url: "http://127.0.0.1:8790".to_string(),
        smartclass_poll_interval_secs: 600,
        smartclass_initial_backfill_days: 21,
        smartclass_incremental_lookback_days: 2,
        smartclass_page_size: 12,
        smartclass_request_timeout_secs: 30.0,
        notes_enabled: false,
        notes_auto_since_date: "9999-12-31".to_string(),
        notes_poll_interval_secs: 15.0,
        course_schedule_path: temp.path().join("class-schedule.json"),
        schedule_monitor_enabled: false,
        schedule_monitor_since_date: "9999-12-31".to_string(),
        notes_schedule_grace_minutes: 15,
        notes_project_name: "课堂录音→笔记".to_string(),
        archive_bridge_base_url: "http://127.0.0.1:47832".to_string(),
        archive_bridge_token: String::new(),
        archive_bridge_access_client_id: String::new(),
        archive_bridge_access_client_secret: String::new(),
        archive_bridge_request_timeout_secs: 30.0,
        notes_github_repo: "ZJHSteven/med-notes-2026-fall-y3".to_string(),
        notes_github_token: String::new(),
        notifications_enabled: false,
        notification_webhook_url: String::new(),
        notification_webhook_token: String::new(),
        notification_poll_interval_secs: 15.0,
        notification_max_attempts: 8,
        summary_email_enabled: false,
        summary_email_webhook_url: String::new(),
        summary_email_poll_interval_secs: 30.0,
        summary_email_max_attempts: 8,
        summary_backfill_enabled: false,
        summary_backfill_since_date: "9999-12-31".to_string(),
        summary_backfill_only_lecture_key: String::new(),
    };

    let repo = Repository::connect(&config.db_url)
        .await
        .expect("测试数据库应连接成功");
    let pipeline_counters = Arc::new(MockPipelineCounters::default());
    let artifact_store: Arc<dyn ArtifactStore> = Arc::new(MockArtifactStore {
        inner: LocalArtifactStore::new(artifact_root),
        counters: Arc::new(MockArtifactStoreCounters::default()),
        fail_first_put: fail_first_artifact_put,
    });
    let pipeline: Arc<dyn PipelineIo> = Arc::new(MockPipeline {
        counters: pipeline_counters.clone(),
        fail_first_transcription,
    });

    let mut state = AppState {
        config: Arc::new(config.clone()),
        repo,
        artifact_store,
        pipeline: pipeline.clone(),
        asr_provider: Arc::new(backend::asr::DashScopeAsrProvider::new(pipeline.clone())),
        network_health: Arc::new(NetworkHealthGate::disabled_for_tests()),
        course_schedule: Arc::new(backend::schedule::CourseSchedule::default()),
        smartclass_session: None,
        queue: detached_queue(),
        task_list_events: tokio::sync::broadcast::channel::<()>(64).0,
        course_artifact_lock: Arc::new(tokio::sync::Mutex::new(())),
    };
    state.queue = spawn_workers(state.clone(), 1);
    (state, temp, pipeline_counters)
}

#[tokio::test]
async fn should_stream_task_snapshots_over_sse() {
    let (state, _temp, _counters) = build_test_state(false, false).await;
    let app = build_app(state.clone());

    let intake_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/intake/batches")
                .method("POST")
                .header("content-type", "application/json")
                .header("authorization", "Bearer test-token")
                .body(Body::from(intake_request_json().to_string()))
                .expect("请求应构造成功"),
        )
        .await
        .expect("intake 请求应成功");
    assert_eq!(intake_response.status(), StatusCode::ACCEPTED);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/tasks/stream")
                .header("authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("SSE 请求应构造成功"),
        )
        .await
        .expect("SSE 请求应成功");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );

    let mut body = response.into_body();
    let frame = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .expect("应在超时前收到首帧")
        .expect("SSE body 不应提前结束")
        .expect("SSE 首帧读取应成功");
    let bytes = frame.into_data().expect("首帧应为数据帧");
    let text = String::from_utf8(bytes.to_vec()).expect("SSE 首帧应为 UTF-8");

    assert!(text.contains("event: tasks_snapshot"));
    assert!(text.contains("病理学"));
}

fn intake_request_json() -> Value {
    json!({
        "source": "userscript",
        "items": [{
            "new_id": "123",
            "page_url": "https://example.test/page",
            "mp4_url": "https://example.test/video.mp4",
            "course_name": "病理学",
            "teacher_name": "王老师",
            "date": "2026-03-20",
            "start_time": "08:00",
            "end_time": "08:45",
            "raw_title": "病理学 王老师 2026-03-20 08:00-08:45"
        }]
    })
}

async fn wait_for_condition(
    timeout: Duration,
    mut check: impl FnMut() -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>,
) {
    let started = tokio::time::Instant::now();
    loop {
        if check().await {
            return;
        }

        assert!(
            started.elapsed() < timeout,
            "等待条件超时，超过 {:?}",
            timeout
        );

        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn health_should_not_require_auth() {
    let (state, _temp, _counters) = build_test_state(false, false).await;
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("健康检查请求应成功");

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn protected_route_should_require_auth() {
    let (state, _temp, _counters) = build_test_state(false, false).await;
    let app = build_app(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/tasks")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("请求应返回响应");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn intake_should_create_task_and_artifacts() {
    let (state, _temp, _counters) = build_test_state(false, false).await;
    let repo = state.repo.clone();

    let intake_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/intake/batches")
                .header("Authorization", "Bearer test-token")
                .header("Content-Type", "application/json")
                .body(Body::from(intake_request_json().to_string()))
                .expect("请求应构造成功"),
        )
        .await
        .expect("intake 请求应返回响应");

    assert_eq!(intake_response.status(), StatusCode::ACCEPTED);
    let payload: Value = serde_json::from_slice(
        &intake_response
            .into_body()
            .collect()
            .await
            .expect("响应体应可读取")
            .to_bytes(),
    )
    .expect("响应体应是合法 JSON");

    let task_id = payload["task_ids"][0]
        .as_str()
        .expect("应返回 task_id")
        .to_string();

    wait_for_condition(Duration::from_secs(3), || {
        let repo = repo.clone();
        let task_id = task_id.clone();
        Box::pin(async move {
            repo.get_task(&task_id)
                .await
                .map(|task| task.status == TaskStatus::Succeeded)
                .unwrap_or(false)
        })
    })
    .await;

    // 整堂课堂成功后，旧版会清理临时音频；现在必须先把真正M4A保护到
    // RecorderHub持久待办目录，再允许删除jobs/<task_id>。
    // 仅仅在SQLite中写“归档成功”而文件不存在，不构成合格的归档检查点。
    let pool = sqlx::SqlitePool::connect(&state.config.db_url)
        .await
        .expect("测试SQLite可读取");
    let row: (String, String, String) = sqlx::query_as(
        "SELECT audio_path, audio_sha256, status
         FROM recorderhub_audio_queue WHERE task_id=?",
    )
    .bind(&task_id)
    .fetch_one(&pool)
    .await
    .expect("音频持久待办已经提交");
    let preserved = std::path::PathBuf::from(&row.0);
    assert!(preserved.exists(), "录音必须在清理临时目录后仍可读取");
    assert_eq!(row.1.len(), 64, "必须保留完整SHA-256校验");
    assert_eq!(row.2, "pending", "不能在RecordHub未验收时虚报已归档");
    assert!(
        !state.config.temp_root.join("jobs").join(&task_id).exists(),
        "成功后只能清理临时jobs，不可误删待归档音轨"
    );

    let tasks = repo
        .list_tasks(&TaskListQuery {
            status: None,
            date: None,
            course_name: None,
        })
        .await
        .expect("查询任务应成功");
    let course_key = tasks[0].course_key.clone();
    let merged_markdown_path = tasks[0]
        .merged_markdown_path
        .clone()
        .expect("任务成功后应记录课程总稿路径");

    wait_for_condition(Duration::from_secs(3), || {
        let artifact_store = state.artifact_store.clone();
        let merged_markdown_path = merged_markdown_path.clone();
        Box::pin(async move {
            artifact_store
                .get_bytes(&merged_markdown_path)
                .await
                .is_ok()
        })
    })
    .await;

    let course_detail_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/courses/{course_key}"))
                .header("Authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("课程详情请求应成功");
    assert_eq!(course_detail_response.status(), StatusCode::OK);
    let course_detail: Value = serde_json::from_slice(
        &course_detail_response
            .into_body()
            .collect()
            .await
            .expect("课程详情响应体应可读取")
            .to_bytes(),
    )
    .expect("课程详情应是合法 JSON");
    assert_eq!(course_detail["lectures"].as_array().map(Vec::len), Some(1));
    assert_eq!(course_detail["lectures"][0]["segment_count"], 1);
    assert_eq!(course_detail["lectures"][0]["transcript_ready"], true);
    let lecture_key = course_detail["lectures"][0]["lecture_key"]
        .as_str()
        .expect("课程详情应返回 lecture_key")
        .to_string();

    let lecture_asr_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/courses/{course_key}/lectures/{lecture_key}/artifacts/asr.md"
                ))
                .header("Authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("完整课堂 ASR 请求应成功");
    assert_eq!(lecture_asr_response.status(), StatusCode::OK);
    let lecture_asr = String::from_utf8(
        lecture_asr_response
            .into_body()
            .collect()
            .await
            .expect("完整课堂 ASR 响应体应可读取")
            .to_bytes()
            .to_vec(),
    )
    .expect("完整课堂 ASR 应是 UTF-8");
    assert!(lecture_asr.contains("# 完整课堂 ASR"));
    assert!(lecture_asr.contains("这是测试转写"));

    let artifact_response = build_app(state)
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/courses/{course_key}/artifacts/course.md"))
                .header("Authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("课程产物请求应成功");

    assert_eq!(artifact_response.status(), StatusCode::OK);
    let markdown_text = String::from_utf8(
        artifact_response
            .into_body()
            .collect()
            .await
            .expect("Markdown 响应体应可读取")
            .to_bytes()
            .to_vec(),
    )
    .expect("Markdown 应是合法 UTF-8");
    assert!(markdown_text.contains("课程总稿"));
    assert!(markdown_text.contains("这是测试转写"));
}

#[tokio::test]
async fn retry_should_requeue_failed_task() {
    let (state, temp, counters) = build_test_state(true, false).await;
    let repo = state.repo.clone();

    let intake_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/intake/batches")
                .header("Authorization", "Bearer test-token")
                .header("Content-Type", "application/json")
                .body(Body::from(intake_request_json().to_string()))
                .expect("请求应构造成功"),
        )
        .await
        .expect("intake 应返回响应");
    assert_eq!(intake_response.status(), StatusCode::ACCEPTED);

    let payload: Value = serde_json::from_slice(
        &intake_response
            .into_body()
            .collect()
            .await
            .expect("响应体应可读取")
            .to_bytes(),
    )
    .expect("响应体应是合法 JSON");
    let task_id = payload["task_ids"][0]
        .as_str()
        .expect("应返回 task_id")
        .to_string();

    wait_for_condition(Duration::from_secs(3), || {
        let repo = repo.clone();
        let task_id = task_id.clone();
        Box::pin(async move {
            repo.get_task(&task_id)
                .await
                .map(|task| task.status == TaskStatus::Failed)
                .unwrap_or(false)
        })
    })
    .await;

    let failed_task = repo.get_task(&task_id).await.expect("失败任务应能查询成功");
    assert_eq!(
        failed_task.uploaded_source_url.as_deref(),
        Some("oss://mock/audio.wav"),
        "上传成功后应立刻持久化上传检查点"
    );
    assert!(
        failed_task.uploaded_source_url_saved_at.is_some(),
        "上传检查点必须同时记录保存时间，后续才能判断临时 OSS 是否过期"
    );
    assert!(
        failed_task.transcript_json.is_none(),
        "转写失败前不应提前写入转写检查点"
    );
    assert_eq!(
        failed_task.dashscope_task_id.as_deref(),
        Some("dashscope-mock-task-1"),
        "提交百炼成功后即使后续轮询失败，也应保留 task_id 检查点"
    );

    let failed_work_dir = temp.path().join("tmp").join("jobs").join(&task_id);
    assert!(
        failed_work_dir.join("audio.m4a").is_file(),
        "转写失败后应保留压缩音频检查点，供后续重试直接复用"
    );
    assert!(
        !failed_work_dir.join("source.mp4").exists(),
        "M4A 检查点生成成功后应尽早删除体积更大的源视频"
    );

    let retry_response = build_app(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/tasks/{task_id}/retry"))
                .header("Authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("重试请求应返回响应");
    assert_eq!(retry_response.status(), StatusCode::ACCEPTED);

    wait_for_condition(Duration::from_secs(3), || {
        let repo = repo.clone();
        let task_id = task_id.clone();
        Box::pin(async move {
            repo.get_task(&task_id)
                .await
                .map(|task| task.status == TaskStatus::Succeeded)
                .unwrap_or(false)
        })
    })
    .await;

    assert_eq!(
        counters.download_calls.load(Ordering::SeqCst),
        1,
        "转写失败后再次重试不应重新下载视频"
    );
    assert_eq!(
        counters.extract_calls.load(Ordering::SeqCst),
        1,
        "转写失败后再次重试不应重新抽取音频"
    );
    assert_eq!(
        counters.upload_calls.load(Ordering::SeqCst),
        1,
        "转写失败后再次重试不应重新上传音频"
    );
    assert_eq!(
        counters.submit_calls.load(Ordering::SeqCst),
        1,
        "转写阶段重试时应复用已保存的百炼 task_id，不应重复提交"
    );
    assert_eq!(
        counters.transcribe_calls.load(Ordering::SeqCst),
        2,
        "转写失败后再次重试只应再次触发转写阶段"
    );
    assert_eq!(
        *counters.polled_task_ids.lock().expect("测试记录锁不应中毒"),
        vec![
            "dashscope-mock-task-1".to_string(),
            "dashscope-mock-task-1".to_string(),
        ],
        "重试时应继续轮询第一次提交得到的百炼 task_id"
    );
}

#[tokio::test]
async fn retry_should_resubmit_when_saved_dashscope_task_id_is_stale() {
    let (state, _temp, counters) = build_test_state(true, false).await;
    let repo = state.repo.clone();

    let intake_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/intake/batches")
                .header("Authorization", "Bearer test-token")
                .header("Content-Type", "application/json")
                .body(Body::from(intake_request_json().to_string()))
                .expect("请求应构造成功"),
        )
        .await
        .expect("intake 应返回响应");
    assert_eq!(intake_response.status(), StatusCode::ACCEPTED);

    let payload: Value = serde_json::from_slice(
        &intake_response
            .into_body()
            .collect()
            .await
            .expect("响应体应可读取")
            .to_bytes(),
    )
    .expect("响应体应是合法 JSON");
    let task_id = payload["task_ids"][0]
        .as_str()
        .expect("应返回 task_id")
        .to_string();

    wait_for_condition(Duration::from_secs(3), || {
        let repo = repo.clone();
        let task_id = task_id.clone();
        Box::pin(async move {
            repo.get_task(&task_id)
                .await
                .map(|task| task.status == TaskStatus::Failed)
                .unwrap_or(false)
        })
    })
    .await;

    counters
        .stale_task_ids
        .lock()
        .expect("测试记录锁不应中毒")
        .push("dashscope-mock-task-1".to_string());

    let retry_response = build_app(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/tasks/{task_id}/retry"))
                .header("Authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("重试请求应返回响应");
    assert_eq!(retry_response.status(), StatusCode::ACCEPTED);

    wait_for_condition(Duration::from_secs(3), || {
        let repo = repo.clone();
        let task_id = task_id.clone();
        Box::pin(async move {
            repo.get_task(&task_id)
                .await
                .map(|task| task.status == TaskStatus::Succeeded)
                .unwrap_or(false)
        })
    })
    .await;

    let retried_task = repo
        .get_task(&task_id)
        .await
        .expect("重试成功后任务应能查询成功");
    assert_eq!(
        retried_task.dashscope_task_id.as_deref(),
        Some("dashscope-mock-task-2"),
        "旧 task_id 失效后应保存重新提交得到的新 task_id"
    );
    assert_eq!(
        counters.submit_calls.load(Ordering::SeqCst),
        2,
        "旧 task_id 明确失效后，应重新提交一次百炼转写任务"
    );
    assert_eq!(
        *counters.polled_task_ids.lock().expect("测试记录锁不应中毒"),
        vec![
            "dashscope-mock-task-1".to_string(),
            "dashscope-mock-task-1".to_string(),
            "dashscope-mock-task-2".to_string(),
        ],
        "应先尝试旧 task_id，收到失效错误后再轮询新 task_id"
    );
}

#[tokio::test]
async fn retry_should_reupload_expired_temporary_oss_checkpoint() {
    let (state, _temp, counters) = build_test_state(true, false).await;
    let repo = state.repo.clone();

    let intake_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/intake/batches")
                .header("Authorization", "Bearer test-token")
                .header("Content-Type", "application/json")
                .body(Body::from(intake_request_json().to_string()))
                .expect("请求应构造成功"),
        )
        .await
        .expect("intake 应返回响应");
    assert_eq!(intake_response.status(), StatusCode::ACCEPTED);

    let payload: Value = serde_json::from_slice(
        &intake_response
            .into_body()
            .collect()
            .await
            .expect("响应体应可读取")
            .to_bytes(),
    )
    .expect("响应体应是合法 JSON");
    let task_id = payload["task_ids"][0]
        .as_str()
        .expect("应返回 task_id")
        .to_string();

    wait_for_condition(Duration::from_secs(3), || {
        let repo = repo.clone();
        let task_id = task_id.clone();
        Box::pin(async move {
            repo.get_task(&task_id)
                .await
                .map(|task| task.status == TaskStatus::Failed)
                .unwrap_or(false)
        })
    })
    .await;

    let stale_saved_at = (Utc::now() - ChronoDuration::hours(49)).to_rfc3339();
    sqlx::query(
        "UPDATE tasks SET uploaded_source_url = ?, uploaded_source_url_saved_at = ? WHERE id = ?",
    )
    .bind("oss://mock/audio.wav")
    .bind(stale_saved_at)
    .bind(&task_id)
    .execute(repo.pool())
    .await
    .expect("测试应能模拟过期上传检查点");

    let retry_response = build_app(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/tasks/{task_id}/retry"))
                .header("Authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("重试请求应返回响应");
    assert_eq!(retry_response.status(), StatusCode::ACCEPTED);

    wait_for_condition(Duration::from_secs(3), || {
        let repo = repo.clone();
        let task_id = task_id.clone();
        Box::pin(async move {
            repo.get_task(&task_id)
                .await
                .map(|task| task.status == TaskStatus::Succeeded)
                .unwrap_or(false)
        })
    })
    .await;

    let retried_task = repo
        .get_task(&task_id)
        .await
        .expect("重试后任务应能查询成功");
    assert_eq!(retried_task.status, TaskStatus::Succeeded);
    assert_eq!(
        counters.upload_calls.load(Ordering::SeqCst),
        2,
        "临时 oss:// 上传检查点超过安全窗口后，重试必须重新上传音频"
    );
    assert_eq!(
        counters.transcribe_calls.load(Ordering::SeqCst),
        2,
        "重新上传后仍应继续执行转写阶段"
    );

    let detail = repo
        .get_task_detail(&task_id)
        .await
        .expect("任务详情应能查询成功");
    assert!(
        detail.events.iter().any(|event| {
            event.stage == TaskStage::UploadingAudio.as_str()
                && event.message.contains("重新上传音频")
        }),
        "事件日志应解释为什么这次没有继续复用旧 oss:// 检查点"
    );
}

#[tokio::test]
async fn should_download_task_level_artifacts() {
    let (state, _temp, _counters) = build_test_state(false, false).await;
    let repo = state.repo.clone();

    let intake_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/intake/batches")
                .header("Authorization", "Bearer test-token")
                .header("Content-Type", "application/json")
                .body(Body::from(intake_request_json().to_string()))
                .expect("请求应构造成功"),
        )
        .await
        .expect("intake 请求应返回响应");

    let payload: Value = serde_json::from_slice(
        &intake_response
            .into_body()
            .collect()
            .await
            .expect("响应体应可读取")
            .to_bytes(),
    )
    .expect("响应体应是合法 JSON");
    let task_id = payload["task_ids"][0]
        .as_str()
        .expect("应返回 task_id")
        .to_string();

    wait_for_condition(Duration::from_secs(3), || {
        let repo = repo.clone();
        let task_id = task_id.clone();
        Box::pin(async move {
            repo.get_task(&task_id)
                .await
                .map(|task| task.status == TaskStatus::Succeeded)
                .unwrap_or(false)
        })
    })
    .await;

    let segment_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/tasks/{task_id}/artifacts/segment.md"))
                .header("Authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("片段请求应成功");
    assert_eq!(segment_response.status(), StatusCode::OK);

    let events_response = build_app(state)
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/tasks/{task_id}/artifacts/events.json"))
                .header("Authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("事件请求应成功");
    assert_eq!(events_response.status(), StatusCode::OK);
}

#[tokio::test]
async fn should_delete_failed_task_and_work_dir() {
    let (state, _temp, _counters) = build_test_state(true, false).await;
    let repo = state.repo.clone();

    let intake_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/intake/batches")
                .header("Authorization", "Bearer test-token")
                .header("Content-Type", "application/json")
                .body(Body::from(intake_request_json().to_string()))
                .expect("请求应构造成功"),
        )
        .await
        .expect("intake 应返回响应");
    assert_eq!(intake_response.status(), StatusCode::ACCEPTED);

    let payload: Value = serde_json::from_slice(
        &intake_response
            .into_body()
            .collect()
            .await
            .expect("响应体应可读取")
            .to_bytes(),
    )
    .expect("响应体应是合法 JSON");
    let task_id = payload["task_ids"][0]
        .as_str()
        .expect("应返回 task_id")
        .to_string();

    wait_for_condition(Duration::from_secs(3), || {
        let repo = repo.clone();
        let task_id = task_id.clone();
        Box::pin(async move {
            repo.get_task(&task_id)
                .await
                .map(|task| task.status == TaskStatus::Failed)
                .unwrap_or(false)
        })
    })
    .await;

    let work_dir = state.config.temp_root.join("jobs").join(&task_id);
    assert!(work_dir.exists(), "失败任务的工作目录应保留下来");

    let delete_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/tasks/{task_id}"))
                .header("Authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("删除请求应返回响应");
    assert_eq!(delete_response.status(), StatusCode::OK);

    assert!(!work_dir.exists(), "删除失败任务后应清掉本地工作目录");
    let tasks = repo
        .list_tasks(&TaskListQuery {
            status: None,
            date: None,
            course_name: None,
        })
        .await
        .expect("查询任务应成功");
    assert!(tasks.is_empty(), "失败任务被删除后，任务列表应为空");
}

#[tokio::test]
async fn retry_should_resume_from_transcript_checkpoint_after_artifact_failure() {
    let (state, _temp, counters) = build_test_state(false, true).await;
    let repo = state.repo.clone();

    let intake_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/intake/batches")
                .header("Authorization", "Bearer test-token")
                .header("Content-Type", "application/json")
                .body(Body::from(intake_request_json().to_string()))
                .expect("请求应构造成功"),
        )
        .await
        .expect("intake 应返回响应");
    assert_eq!(intake_response.status(), StatusCode::ACCEPTED);

    let payload: Value = serde_json::from_slice(
        &intake_response
            .into_body()
            .collect()
            .await
            .expect("响应体应可读取")
            .to_bytes(),
    )
    .expect("响应体应是合法 JSON");
    let task_id = payload["task_ids"][0]
        .as_str()
        .expect("应返回 task_id")
        .to_string();

    wait_for_condition(Duration::from_secs(3), || {
        let repo = repo.clone();
        let task_id = task_id.clone();
        Box::pin(async move {
            repo.get_task(&task_id)
                .await
                .map(|task| task.status == TaskStatus::Failed)
                .unwrap_or(false)
        })
    })
    .await;

    let failed_task = repo.get_task(&task_id).await.expect("失败任务应能查询成功");
    assert!(
        failed_task.transcript_json.is_some(),
        "写产物失败前应已保存转写检查点"
    );
    sqlx::query("UPDATE tasks SET uploaded_source_url_saved_at = NULL WHERE id = ?")
        .bind(&task_id)
        .execute(repo.pool())
        .await
        .expect("测试应能模拟旧版本缺少上传检查点保存时间的历史任务");

    let retry_response = build_app(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/tasks/{task_id}/retry"))
                .header("Authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("重试请求应返回响应");
    assert_eq!(retry_response.status(), StatusCode::ACCEPTED);

    wait_for_condition(Duration::from_secs(3), || {
        let repo = repo.clone();
        let task_id = task_id.clone();
        Box::pin(async move {
            repo.get_task(&task_id)
                .await
                .map(|task| task.status == TaskStatus::Succeeded)
                .unwrap_or(false)
        })
    })
    .await;

    assert_eq!(
        counters.download_calls.load(Ordering::SeqCst),
        1,
        "产物写入失败后再次重试不应重新下载视频"
    );
    assert_eq!(
        counters.extract_calls.load(Ordering::SeqCst),
        1,
        "产物写入失败后再次重试不应重新抽取音频"
    );
    assert_eq!(
        counters.upload_calls.load(Ordering::SeqCst),
        1,
        "产物写入失败后如果已有可恢复转写检查点，即使旧上传时间缺失也不应重新上传音频"
    );
    assert_eq!(
        counters.transcribe_calls.load(Ordering::SeqCst),
        1,
        "产物写入失败后再次重试不应重新调用转写"
    );
}

#[tokio::test]
async fn task_detail_should_not_inline_transcript_payload_but_task_json_should_keep_it() {
    let (state, _temp, _counters) = build_test_state(false, false).await;

    let intake_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/intake/batches")
                .header("Authorization", "Bearer test-token")
                .header("Content-Type", "application/json")
                .body(Body::from(intake_request_json().to_string()))
                .expect("请求应构造成功"),
        )
        .await
        .expect("intake 应返回响应");
    assert_eq!(intake_response.status(), StatusCode::ACCEPTED);

    let payload: Value = serde_json::from_slice(
        &intake_response
            .into_body()
            .collect()
            .await
            .expect("响应体应可读取")
            .to_bytes(),
    )
    .expect("响应体应是合法 JSON");
    let task_id = payload["task_ids"][0]
        .as_str()
        .expect("应返回 task_id")
        .to_string();

    wait_for_condition(Duration::from_secs(3), || {
        let state = state.clone();
        let task_id = task_id.clone();
        Box::pin(async move {
            state
                .repo
                .get_task(&task_id)
                .await
                .map(|task| task.status == TaskStatus::Succeeded)
                .unwrap_or(false)
        })
    })
    .await;

    let detail_response = build_app(state.clone())
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/tasks/{task_id}"))
                .header("Authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("详情请求应返回响应");
    assert_eq!(detail_response.status(), StatusCode::OK);

    let detail_json: Value = serde_json::from_slice(
        &detail_response
            .into_body()
            .collect()
            .await
            .expect("详情响应应可读取")
            .to_bytes(),
    )
    .expect("详情响应应是合法 JSON");

    assert!(
        detail_json["task"].get("transcript_json").is_none(),
        "前端详情接口不应再内联 transcript_json"
    );
    assert!(
        detail_json["task"].get("transcript_text").is_none(),
        "前端详情接口不应再内联 transcript_text"
    );

    let task_json_response = build_app(state)
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/tasks/{task_id}/artifacts/task.json"))
                .header("Authorization", "Bearer test-token")
                .body(Body::empty())
                .expect("请求应构造成功"),
        )
        .await
        .expect("task.json 请求应返回响应");
    assert_eq!(task_json_response.status(), StatusCode::OK);

    let task_json: Value = serde_json::from_slice(
        &task_json_response
            .into_body()
            .collect()
            .await
            .expect("task.json 响应应可读取")
            .to_bytes(),
    )
    .expect("task.json 响应应是合法 JSON");

    assert!(
        task_json.get("transcript_json").is_some(),
        "任务快照下载仍应保留完整 transcript_json"
    );
    assert!(
        task_json.get("transcript_text").is_some(),
        "任务快照下载仍应保留完整 transcript_text"
    );
}

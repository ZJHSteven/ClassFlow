/*!
SQLite 持久层。

这里不使用 `sqlx::query!` 宏，而是统一使用运行时 SQL，原因有两个：

1. 当前项目刚起步，避免为了离线编译和 schema 预生成再引入额外复杂度。
2. 测试里会频繁创建临时数据库，运行时 SQL 更灵活。
*/

use std::{str::FromStr, time::Duration};

use chrono::{DateTime, Utc};
use sqlx::{
    Column, Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use tracing::warn;
use uuid::Uuid;

use crate::{
    course::{
        LectureGroup, build_course_key, build_segment_key, group_tasks_into_lectures,
        sort_tasks_for_course, summarize_lecture,
    },
    error::{AppError, AppResult},
    models::{
        CourseDetailResponse, CourseListQuery, CourseSummaryResponse, IntakeBatchRequest,
        IntakeBatchResponse, IntakeItem, LectureNotesRecord, LectureNotesStatus, StageEventRecord,
        TaskDetailResponse, TaskDetailTaskResponse, TaskEventRecord, TaskListQuery, TaskRecord,
        TaskStage, TaskStatus,
    },
};

pub struct TaskSuccessUpdate<'a> {
    pub uploaded_source_url: &'a str,
    pub transcript_text: &'a str,
    pub transcript_json: &'a serde_json::Value,
    pub segment_markdown_path: &'a str,
    pub segment_json_path: &'a str,
    pub course_manifest_path: &'a str,
    pub merged_markdown_path: &'a str,
}

pub struct TaskTransferUpdate {
    pub progress_percent: Option<f64>,
    pub transferred_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub rate_bytes_per_sec: Option<u64>,
    pub eta_seconds: Option<u64>,
}

pub struct NewStageEvent<'a> {
    pub event_key: &'a str,
    pub source_kind: &'a str,
    pub source_id: &'a str,
    pub stage: &'a str,
    pub outcome: &'a str,
    pub title: &'a str,
    pub message: &'a str,
    pub payload: &'a serde_json::Value,
}

/// 一堂计划课程的四层真实状态（录播任务、Notes、摘要、邮件服务接受）。
///
/// 特别注意：emails_sent 只证明摘要邮件的发送接口确认成功，
/// Gmail 收件箱/垃圾邮件的实际分类必须由 Gmail 侧进一步确认。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClassDeliverySnapshot {
    pub task_count: i64,
    pub task_failed: i64,
    pub task_unfinished: i64,
    pub notes_count: i64,
    pub notes_failed: i64,
    pub notes_unfinished: i64,
    pub emails_sent: i64,
    pub last_error: Option<String>,
}

#[derive(Clone)]
pub struct Repository {
    pool: SqlitePool,
    /// Windows本地Canonical Markdown唯一正文所在目录；可选，以免SQLite内存
    /// 单元测试强制依赖真实磁盘。加载时核对canonical_markdown_files的SHA256，
    /// 避免把损坏的MD悄悄当成成功Notes或Summary发送邮件。
    canonical_root: Option<std::path::PathBuf>,
}

const TASK_SELECT_COLUMNS: &str = r#"
id, batch_id, segment_key, source, status, stage, semester, course_key,
course_name, teacher_name, date, start_time, end_time, page_url, mp4_url,
new_id, raw_title, attempt_count, last_error, uploaded_source_url,
segment_markdown_path, segment_json_path, course_manifest_path, merged_markdown_path,
transcript_text, transcript_json, started_at, completed_at, created_at, updated_at,
progress_percent, transferred_bytes, total_bytes, rate_bytes_per_sec, eta_seconds,
uploaded_source_url_saved_at, dashscope_task_id, dashscope_task_id_saved_at,
remote_capswriter_job_id, remote_capswriter_job_id_saved_at
"#;

// 列表/SSE/课程概览只需要任务元数据，不应该为了 100~200 KiB 的摘要响应把每条
// ASR 的完整 transcript_text / transcript_json 从 SQLite 搬进内存再立即丢弃。
//
// 这里仍然返回 TaskRecord，目的是复用既有过滤、排序、课程聚合逻辑；两个大字段用
// NULL 占位，使 map_task_row() 的语义保持稳定。真正需要正文的 get_task()、
// list_tasks_by_course_key() 等路径继续使用 TASK_SELECT_COLUMNS。
const TASK_OVERVIEW_SELECT_COLUMNS: &str = r#"
id, batch_id, segment_key, source, status, stage, semester, course_key,
course_name, teacher_name, date, start_time, end_time, page_url, mp4_url,
new_id, raw_title, attempt_count, last_error, uploaded_source_url,
segment_markdown_path, segment_json_path, course_manifest_path, merged_markdown_path,
NULL AS transcript_text, NULL AS transcript_json,
started_at, completed_at, created_at, updated_at,
progress_percent, transferred_bytes, total_bytes, rate_bytes_per_sec, eta_seconds,
uploaded_source_url_saved_at, dashscope_task_id, dashscope_task_id_saved_at,
remote_capswriter_job_id, remote_capswriter_job_id_saved_at
"#;

impl Repository {
    pub async fn connect(db_url: &str) -> AppResult<Self> {
        // ClassFlow 会同时有下载进度、ASR 进度、SSE/页面读取和 Collector 写入。
        // SQLite 仍然非常适合这种单机任务队列，但默认 DELETE journal 下多个连接争写时，
        // 很容易在两个 worker 同时结束下载/切阶段时把短暂锁竞争暴露为 SQLITE_BUSY。
        //
        // WAL 让读操作不再挡住 writer；NORMAL 是 WAL 下常用的性能/可靠性平衡；
        // busy_timeout 则让“另一个 writer 只差几十毫秒就提交”的场景等待，而不是直接
        // 杀掉当前任务。真正持续 15 秒以上的锁仍会报错，因此不会掩盖逻辑死锁。
        let connect_options = SqliteConnectOptions::from_str(db_url)?
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(15));
        let pool = SqlitePoolOptions::new()
            .max_connections(10)
            .connect_with(connect_options)
            .await?;

        let repo = Self {
            pool,
            canonical_root: None,
        };
        repo.init_schema().await?;
        Ok(repo)
    }

    /// 在Windows正式服务加载SQLite后，配置与Local ArtifactStore相同的根目录。
    /// 只有一份Notes/摘要Markdown文件；SQLite长正文可以在确认发布与邮件
    /// 状态后清空，但get_lecture_notes()仍保持API及Notes恢复兼容性。
    pub fn with_canonical_root(mut self, path: std::path::PathBuf) -> Self {
        self.canonical_root = Some(path);
        self
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    async fn init_schema(&self) -> AppResult<()> {
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS batches (
                id TEXT PRIMARY KEY,
                source TEXT NOT NULL,
                semester TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                batch_id TEXT NOT NULL,
                segment_key TEXT NOT NULL UNIQUE,
                source TEXT NOT NULL,
                status TEXT NOT NULL,
                stage TEXT NOT NULL,
                semester TEXT NOT NULL,
                course_key TEXT NOT NULL,
                course_name TEXT NOT NULL,
                teacher_name TEXT NOT NULL,
                date TEXT NOT NULL,
                start_time TEXT NOT NULL,
                end_time TEXT NOT NULL,
                page_url TEXT NOT NULL,
                mp4_url TEXT NOT NULL,
                new_id TEXT NOT NULL,
                raw_title TEXT NOT NULL,
                attempt_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                uploaded_source_url TEXT,
                segment_markdown_path TEXT,
                segment_json_path TEXT,
                course_manifest_path TEXT,
                merged_markdown_path TEXT,
                transcript_text TEXT,
                transcript_json TEXT,
                started_at TEXT,
                completed_at TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_tasks_course_key ON tasks(course_key);
            CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);
            CREATE INDEX IF NOT EXISTS idx_tasks_date ON tasks(date);

            CREATE TABLE IF NOT EXISTS task_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id TEXT NOT NULL,
                stage TEXT NOT NULL,
                level TEXT NOT NULL,
                message TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_task_events_task_id ON task_events(task_id);

            CREATE TABLE IF NOT EXISTS stage_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                event_key TEXT NOT NULL UNIQUE,
                source_kind TEXT NOT NULL,
                source_id TEXT NOT NULL,
                stage TEXT NOT NULL,
                outcome TEXT NOT NULL,
                title TEXT NOT NULL,
                message TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                delivery_status TEXT NOT NULL DEFAULT 'pending',
                attempt_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                next_attempt_at TEXT,
                sent_at TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_stage_events_delivery
                ON stage_events(delivery_status, next_attempt_at, created_at);

            -- Web Push 订阅是可能轮换的设备状态，不是固定 VAPID 密钥。
            -- 只维护当前这一部手机，不占用 Cloudflare D1/R2 数据库资源。
            CREATE TABLE IF NOT EXISTS push_subscriptions (
                slot INTEGER PRIMARY KEY CHECK(slot=1),
                endpoint TEXT NOT NULL,
                p256dh TEXT NOT NULL,
                auth TEXT NOT NULL,
                expiration_time INTEGER,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS lecture_notes (
                lecture_key TEXT PRIMARY KEY,
                course_key TEXT NOT NULL,
                semester TEXT NOT NULL,
                course_name TEXT NOT NULL,
                teacher_name TEXT NOT NULL,
                date TEXT NOT NULL,
                start_time TEXT NOT NULL,
                end_time TEXT NOT NULL,
                sequence_no INTEGER NOT NULL,
                status TEXT NOT NULL,
                transcript_sha256 TEXT NOT NULL,
                conversation_id TEXT,
                notes_title TEXT,
                notes_markdown TEXT,
                notes_sha256 TEXT,
                notes_final_ordinal INTEGER,
                title_requested_at TEXT,
                title_final_ordinal INTEGER,
                summary_prompt_version INTEGER,
                summary_requested_at TEXT,
                summary_markdown TEXT,
                summary_final_ordinal INTEGER,
                summary_email_sent_at TEXT,
                summary_email_attempt_count INTEGER NOT NULL DEFAULT 0,
                summary_email_last_error TEXT,
                summary_email_next_attempt_at TEXT,
                summary_email_message_id TEXT,
                github_audio_path TEXT,
                github_notes_path TEXT,
                github_commit_sha TEXT,
                last_error TEXT,
                recovery_kind TEXT,
                submit_attempt_count INTEGER NOT NULL DEFAULT 0,
                notes_transport_error_count INTEGER NOT NULL DEFAULT 0,
                notes_transport_retry_after TEXT,
                submitted_at TEXT,
                completed_at TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_lecture_notes_status
                ON lecture_notes(status, updated_at);
            CREATE INDEX IF NOT EXISTS idx_lecture_notes_course
                ON lecture_notes(semester, course_name, teacher_name, date, start_time);

            -- RecorderHub 归档回执：不在 ClassFlow 复制音频或第二份 ASR 原文。
            -- 每一次课堂只记录外部 recording_id 与文本哈希，使 CLI 中断后能继续，
            -- 并能判定“历史文本已收录、时间轴仍待补齐”，而非虚报全部归档完成。
            CREATE TABLE IF NOT EXISTS recorderhub_archives (
                course_key TEXT PRIMARY KEY,
                recorderhub_id INTEGER,
                transcript_sha256 TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                audio_status TEXT NOT NULL DEFAULT 'awaiting_source',
                error TEXT,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_recorderhub_archives_status
                ON recorderhub_archives(status, audio_status);

            -- 每段音轨只保存一个稳定的文件路径和哈希；不在SQLite存音频字节。
            -- 归档程序确认RecorderHub已持久接管之前，禁止删除这个待归档文件。
            CREATE TABLE IF NOT EXISTS recorderhub_audio_queue (
                task_id TEXT PRIMARY KEY,
                course_key TEXT NOT NULL,
                audio_path TEXT NOT NULL,
                audio_sha256 TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                recorderhub_recording_id INTEGER,
                last_error TEXT,
                attempt_count INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_recorderhub_audio_queue_status
                ON recorderhub_audio_queue(status, updated_at);

            -- 正文在文件系统中只保存各一份，SQLite仅保留路径和SHA256。
            -- 去掉正文副本前必须先通过API、邮件与GitHub发布的兼容性验收。
            CREATE TABLE IF NOT EXISTS canonical_markdown_files (
                course_key TEXT NOT NULL,
                kind TEXT NOT NULL CHECK(kind IN ('asr','notes','summary')),
                artifact_path TEXT NOT NULL,
                sha256 TEXT NOT NULL,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                PRIMARY KEY(course_key,kind)
            );
            "#,
        )
        .execute(&self.pool)
        .await?;

        self.ensure_optional_task_column("progress_percent", "REAL")
            .await?;
        self.ensure_optional_task_column("transferred_bytes", "INTEGER")
            .await?;
        self.ensure_optional_task_column("total_bytes", "INTEGER")
            .await?;
        self.ensure_optional_task_column("rate_bytes_per_sec", "INTEGER")
            .await?;
        self.ensure_optional_task_column("eta_seconds", "INTEGER")
            .await?;
        self.ensure_optional_task_column("uploaded_source_url_saved_at", "TEXT")
            .await?;
        self.ensure_optional_task_column("dashscope_task_id", "TEXT")
            .await?;
        self.ensure_optional_task_column("dashscope_task_id_saved_at", "TEXT")
            .await?;
        self.ensure_optional_task_column("remote_capswriter_job_id", "TEXT")
            .await?;
        self.ensure_optional_task_column("remote_capswriter_job_id_saved_at", "TEXT")
            .await?;
        self.ensure_optional_lecture_notes_column("notes_final_ordinal", "INTEGER")
            .await?;
        self.ensure_optional_lecture_notes_column("title_requested_at", "TEXT")
            .await?;
        self.ensure_optional_lecture_notes_column("title_final_ordinal", "INTEGER")
            .await?;
        self.ensure_optional_lecture_notes_column("summary_prompt_version", "INTEGER")
            .await?;
        self.ensure_optional_lecture_notes_column("summary_requested_at", "TEXT")
            .await?;
        self.ensure_optional_lecture_notes_column("summary_markdown", "TEXT")
            .await?;
        self.ensure_optional_lecture_notes_column("summary_final_ordinal", "INTEGER")
            .await?;
        self.ensure_optional_lecture_notes_column("summary_email_sent_at", "TEXT")
            .await?;
        self.ensure_optional_lecture_notes_column(
            "summary_email_attempt_count",
            "INTEGER NOT NULL DEFAULT 0",
        )
        .await?;
        self.ensure_optional_lecture_notes_column("summary_email_last_error", "TEXT")
            .await?;
        self.ensure_optional_lecture_notes_column("summary_email_next_attempt_at", "TEXT")
            .await?;
        self.ensure_optional_lecture_notes_column("summary_email_message_id", "TEXT")
            .await?;
        self.ensure_optional_lecture_notes_column("recovery_kind", "TEXT")
            .await?;
        self.ensure_optional_lecture_notes_column(
            "notes_transport_error_count",
            "INTEGER NOT NULL DEFAULT 0",
        )
        .await?;
        self.ensure_optional_lecture_notes_column("notes_transport_retry_after", "TEXT")
            .await?;
        // 兼容 Phase 3 早期留下的两类已知失败，让升级后前端和 worker 能立刻用新语义接管。
        sqlx::query(
            r#"
            UPDATE lecture_notes
            SET status='pending', recovery_kind='submission_unknown'
            WHERE status='failed'
              AND recovery_kind IS NULL
              AND last_error LIKE '%提交结果不确定%'
            "#,
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            r#"
            UPDATE lecture_notes
            SET recovery_kind='safe_resubmit'
            WHERE status='failed'
              AND recovery_kind IS NULL
              AND last_error LIKE '%DOM drift detected before navigation%'
            "#,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn ensure_optional_task_column(
        &self,
        column_name: &str,
        column_definition: &str,
    ) -> AppResult<()> {
        let rows = sqlx::query("PRAGMA table_info(tasks)")
            .fetch_all(&self.pool)
            .await?;
        let exists = rows
            .iter()
            .any(|row| row.get::<String, _>("name") == column_name);
        if exists {
            return Ok(());
        }

        sqlx::query(&format!(
            "ALTER TABLE tasks ADD COLUMN {column_name} {column_definition}"
        ))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn ensure_optional_lecture_notes_column(
        &self,
        column_name: &str,
        column_definition: &str,
    ) -> AppResult<()> {
        let rows = sqlx::query("PRAGMA table_info(lecture_notes)")
            .fetch_all(&self.pool)
            .await?;
        let exists = rows
            .iter()
            .any(|row| row.get::<String, _>("name") == column_name);
        if exists {
            return Ok(());
        }

        sqlx::query(&format!(
            "ALTER TABLE lecture_notes ADD COLUMN {column_name} {column_definition}"
        ))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn create_batch_with_tasks(
        &self,
        request: &IntakeBatchRequest,
        default_semester: &str,
    ) -> AppResult<IntakeBatchResponse> {
        if !matches!(request.source.trim(), "userscript" | "smartclass") {
            return Err(AppError::BadRequest(
                "source 当前仅支持 userscript / smartclass".to_string(),
            ));
        }
        if request.items.is_empty() {
            return Err(AppError::BadRequest(
                "items 不能为空，至少要传一个片段".to_string(),
            ));
        }

        let now = Utc::now();
        let batch_id = Uuid::new_v4().to_string();
        let semester = request
            .semester
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| default_semester.to_string());

        let mut transaction = self.pool.begin().await?;
        sqlx::query("INSERT INTO batches(id, source, semester, created_at) VALUES(?, ?, ?, ?)")
            .bind(&batch_id)
            .bind(&request.source)
            .bind(&semester)
            .bind(now.to_rfc3339())
            .execute(&mut *transaction)
            .await?;

        let mut task_ids = Vec::new();
        let mut course_keys = Vec::new();

        for item in &request.items {
            validate_intake_item(item)?;
            let course_key =
                build_course_key(&semester, &item.date, &item.course_name, &item.teacher_name);
            let segment_key = build_segment_key(
                &course_key,
                &item.new_id,
                &item.start_time,
                &item.end_time,
                &item.mp4_url,
            );

            // `segment_key` 是当前代码生成的规范身份；`new_id` 是上游录像本身的
            // 稳定身份。两者同时检查，可以兼容升级前已经用旧时间字符串算法
            // 写入数据库的任务，防止同一个 NewID 在代码升级后再次被创建。
            let already_exists = sqlx::query_scalar::<_, i64>(
                "SELECT 1 FROM tasks WHERE segment_key = ? OR new_id = ? LIMIT 1",
            )
            .bind(&segment_key)
            .bind(&item.new_id)
            .fetch_optional(&mut *transaction)
            .await?
            .is_some();

            if already_exists {
                continue;
            }

            let task_id = Uuid::new_v4().to_string();
            let inserted = sqlx::query(
                r#"
                INSERT OR IGNORE INTO tasks (
                    id, batch_id, segment_key, source, status, stage, semester, course_key,
                    course_name, teacher_name, date, start_time, end_time, page_url, mp4_url,
                    new_id, raw_title, created_at, updated_at
                )
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&task_id)
            .bind(&batch_id)
            .bind(&segment_key)
            .bind(&request.source)
            .bind(TaskStatus::Pending.as_str())
            .bind(TaskStage::Queued.as_str())
            .bind(&semester)
            .bind(&course_key)
            .bind(&item.course_name)
            .bind(&item.teacher_name)
            .bind(&item.date)
            .bind(&item.start_time)
            .bind(&item.end_time)
            .bind(&item.page_url)
            .bind(&item.mp4_url)
            .bind(&item.new_id)
            .bind(&item.raw_title)
            .bind(now.to_rfc3339())
            .bind(now.to_rfc3339())
            .execute(&mut *transaction)
            .await?
            .rows_affected();

            if inserted > 0 {
                task_ids.push(task_id);
                if !course_keys.contains(&course_key) {
                    course_keys.push(course_key);
                }
            }
        }

        transaction.commit().await?;

        // 只有事务真正提交后才写通知 outbox，避免数据库回滚却留下“发现新录播”的假事件。
        // 通知写入是 best-effort：即使 outbox 暂时异常，也不能让 intake 主链失败。
        for task_id in &task_ids {
            self.emit_task_stage_event(
                task_id,
                TaskStage::Queued.as_str(),
                "discovered",
                "发现新录播，已进入 ClassFlow 队列",
            )
            .await;
        }

        Ok(IntakeBatchResponse {
            batch_id,
            accepted_count: task_ids.len(),
            task_ids,
            course_keys,
        })
    }

    /// 从候选录播中筛出数据库里真正还不存在的片段。
    ///
    /// Collector 会周期性回看最近几天，同一节课被重复看到是正常现象。
    /// 这里复用正式入库完全相同的 `course_key + segment_key` 计算规则，
    /// 避免每 10 分钟都创建一个没有任务的空 batch。
    pub async fn filter_missing_intake_items(
        &self,
        items: &[IntakeItem],
        semester: &str,
    ) -> AppResult<Vec<IntakeItem>> {
        let mut missing = Vec::new();

        for item in items {
            validate_intake_item(item)?;
            let course_key =
                build_course_key(semester, &item.date, &item.course_name, &item.teacher_name);
            let segment_key = build_segment_key(
                &course_key,
                &item.new_id,
                &item.start_time,
                &item.end_time,
                &item.mp4_url,
            );
            let exists = sqlx::query_scalar::<_, i64>(
                "SELECT 1 FROM tasks WHERE segment_key = ? OR new_id = ? LIMIT 1",
            )
            .bind(segment_key)
            .bind(&item.new_id)
            .fetch_optional(&self.pool)
            .await?
            .is_some();

            if !exists {
                missing.push(item.clone());
            }
        }

        Ok(missing)
    }

    pub async fn list_recoverable_task_ids(&self) -> AppResult<Vec<String>> {
        let rows = sqlx::query(
            "SELECT id FROM tasks WHERE status IN ('pending', 'running') ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| row.get::<String, _>("id"))
            .collect())
    }

    /// 守护进程只查询任务所属的「课程键」，不读取巨大的 transcript_json，
    /// 因而即使 SQLite 中存有数百节旧转录，常驻内存也不会膨胀。
    ///
    /// running 也属于候选：原课程 Worker 意外退出可能留下 running。
    /// 真正恢复该状态必须由拿到对应课程 OS 文件锁的子进程执行，不能由
    /// Daemon 在其他课程仍运行时全局重置。
    pub async fn list_runnable_course_keys(&self) -> AppResult<Vec<String>> {
        let rows = sqlx::query(
            "SELECT course_key FROM tasks WHERE status IN ('pending','running')
             GROUP BY course_key ORDER BY MIN(created_at) ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| row.get::<String, _>("course_key"))
            .collect())
    }

    /// 主进程只执行一次轻量 EXISTS，判断本轮是否真的有笔记/邮件/Push 待办，
    /// 没有事件时绝不每十分钟拉起一个空转的重型 Housekeeping Worker。
    pub async fn has_housekeeping_work(&self) -> AppResult<bool> {
        let value: i64 = sqlx::query_scalar(
            "SELECT (
               EXISTS(SELECT 1 FROM lecture_notes
                      WHERE status IN ('pending','generating','publishing'))
               OR EXISTS(SELECT 1 FROM stage_events
                         WHERE delivery_status='pending'
                           AND (next_attempt_at IS NULL OR next_attempt_at <= ?))
               OR EXISTS(SELECT 1 FROM lecture_notes
                         WHERE status='succeeded' AND summary_markdown IS NOT NULL
                           AND summary_email_sent_at IS NULL
                           AND summary_email_attempt_count < 4)
               OR EXISTS(SELECT 1 FROM tasks t
                         WHERE t.status='succeeded' AND t.date >= date('now','-2 days')
                           AND NOT EXISTS(SELECT 1 FROM lecture_notes n
                                          WHERE n.course_key=t.course_key AND n.date=t.date))
             )",
        )
        .bind(Utc::now().to_rfc3339())
        .fetch_one(&self.pool)
        .await?;
        Ok(value != 0)
    }

    /// 只做轻量 EXISTS，不读取任何 ASR 长文本到常驻 Daemon 内存。
    /// 一堂课的全部片段均成功且含原文，RecorderHub 尚未确认接收时才安排
    /// 一次短寿命历史导入进程；不需要另建 Task Scheduler 定时任务。
    pub async fn has_unarchived_recorderhub_lecture(&self) -> AppResult<bool> {
        let exists: i64 = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM tasks t
                WHERE t.status='succeeded'
                  AND t.transcript_text IS NOT NULL
                  AND length(trim(t.transcript_text))>0
                  AND NOT EXISTS (
                    SELECT 1 FROM tasks other
                    WHERE other.course_key=t.course_key
                      AND (other.status!='succeeded'
                        OR other.transcript_text IS NULL
                        OR length(trim(other.transcript_text))=0)
                  )
                  AND NOT EXISTS (
                    SELECT 1 FROM recorderhub_archives archive
                    WHERE archive.course_key=t.course_key AND archive.status='imported'
                  )
                LIMIT 1
             )",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(exists != 0)
    }

    /// 只有M4A已经硬链接/安全复制到持久待办目录时才能登记此状态。
    /// 重跑同一task的相同音轨幂等；新内容哈希时重新排入归档，不假装旧音频已成功。
    pub async fn enqueue_recorderhub_audio(
        &self,
        task_id: &str,
        course_key: &str,
        audio_path: &str,
        sha256: &str,
    ) -> AppResult<()> {
        sqlx::query(
            "INSERT INTO recorderhub_audio_queue
             (task_id, course_key, audio_path, audio_sha256, status, updated_at)
             VALUES (?, ?, ?, ?, 'pending', ?)
             ON CONFLICT(task_id) DO UPDATE SET
               course_key=excluded.course_key,
               audio_path=excluded.audio_path,
               status=CASE WHEN recorderhub_audio_queue.audio_sha256=excluded.audio_sha256
                                AND recorderhub_audio_queue.status='imported'
                           THEN 'imported' ELSE 'pending' END,
               audio_sha256=excluded.audio_sha256,
               last_error=NULL,
               updated_at=excluded.updated_at",
        )
        .bind(task_id)
        .bind(course_key)
        .bind(audio_path)
        .bind(sha256)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 与普通课程转录队列相互独立的历史时间轴补齐队列。
    /// Daemon只查询是否有事可做，真实下载、FFmpeg和Forced Alignment
    /// 全部由按需启动的独立进程处理，且CapsWriter忙时主动让路。
    pub async fn has_recorderhub_audio_backfill_work(&self) -> AppResult<bool> {
        let retry_before = (Utc::now() - chrono::Duration::hours(6)).to_rfc3339();
        let count: i64 = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM tasks t
                JOIN recorderhub_archives a
                  ON a.course_key=t.course_key AND a.status='imported'
                LEFT JOIN recorderhub_audio_queue q ON q.task_id=t.id
                WHERE t.status='succeeded'
                  AND length(trim(coalesce(t.transcript_text,'')))>0
                  AND (q.task_id IS NULL OR q.status='pending'
                    OR (q.status='retry_waiting' AND q.attempt_count<3
                        AND q.updated_at<=?))
                LIMIT 1
             )",
        )
        .bind(retry_before)
        .fetch_one(&self.pool)
        .await?;
        Ok(count != 0)
    }

    /// 常驻Daemon只问有没有缺失的正式Markdown，不读取笔记长正文。
    /// 数据文件构建由短寿命Python进程负责，结束即释放内存，磁盘上的
    /// Canonical路径与SHA256仍记录在同一个ClassFlow SQLite中。
    pub async fn has_unmaterialized_canonical_markdown(&self) -> AppResult<bool> {
        let missing: i64 = sqlx::query_scalar(
            "SELECT EXISTS(
               SELECT 1 FROM tasks t
               WHERE t.status='succeeded'
                 AND NOT EXISTS (
                   SELECT 1 FROM tasks other
                   WHERE other.course_key=t.course_key AND other.status!='succeeded')
                 AND (
                   NOT EXISTS (
                     SELECT 1 FROM canonical_markdown_files i
                     WHERE i.course_key=t.course_key AND i.kind='asr'
                   )
                   OR EXISTS(
                     SELECT 1 FROM lecture_notes n
                     WHERE n.course_key=t.course_key AND n.status='succeeded'
                       AND n.notes_markdown IS NOT NULL
                       AND n.summary_markdown IS NOT NULL
                       AND (
                         NOT EXISTS(SELECT 1 FROM canonical_markdown_files i
                           WHERE i.course_key=t.course_key AND i.kind='notes')
                         OR NOT EXISTS(SELECT 1 FROM canonical_markdown_files i
                           WHERE i.course_key=t.course_key AND i.kind='summary')
                       )
                   )
                 )
               LIMIT 1
            )",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(missing != 0)
    }

    /// 当前唯一 iPhone 的订阅，由受 Bearer 保护的 Cloudflare Worker 路由操作。
    /// 需要支持 endpoint 与密钥的不定期轮换，但不引入 D1、R2 或第三方持久化。
    pub async fn get_push_subscription(&self) -> AppResult<Option<serde_json::Value>> {
        use sha2::{Digest, Sha256};
        let row = sqlx::query(
            "SELECT endpoint, p256dh, auth, expiration_time FROM push_subscriptions WHERE slot=1",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| {
            let endpoint = row.get::<String, _>("endpoint");
            let digest = Sha256::digest(endpoint.as_bytes());
            serde_json::json!({
                "id": format!("push-{}", hex::encode(digest)),
                "endpoint": endpoint,
                "keys": {
                    "p256dh": row.get::<String, _>("p256dh"),
                    "auth": row.get::<String, _>("auth")
                },
                "expirationTime": row.get::<Option<i64>, _>("expiration_time"),
                "userAgent": null,
                "createdAt": "",
                "updatedAt": ""
            })
        }))
    }

    pub async fn upsert_push_subscription(
        &self,
        endpoint: &str,
        p256dh: &str,
        auth: &str,
        expiration_time: Option<i64>,
    ) -> AppResult<serde_json::Value> {
        use sha2::{Digest, Sha256};
        let endpoint_url = reqwest::Url::parse(endpoint)
            .map_err(|_| AppError::BadRequest("无效的 Web Push endpoint URL".into()))?;
        if endpoint_url.scheme() != "https"
            || !endpoint_url.username().is_empty()
            || endpoint_url.password().is_some()
            || endpoint_url.host_str().is_none()
            || p256dh.trim().is_empty()
            || auth.trim().is_empty()
            || endpoint.len() > 4096
            || p256dh.len() > 512
            || auth.len() > 512
        {
            return Err(AppError::BadRequest("无效的 Web Push 订阅数据".into()));
        }
        sqlx::query(
            "INSERT INTO push_subscriptions(slot, endpoint, p256dh, auth, expiration_time, updated_at)
             VALUES(1, ?, ?, ?, ?, ?)
             ON CONFLICT(slot) DO UPDATE SET endpoint=excluded.endpoint,
             p256dh=excluded.p256dh, auth=excluded.auth,
             expiration_time=excluded.expiration_time, updated_at=excluded.updated_at",
        )
        .bind(endpoint)
        .bind(p256dh)
        .bind(auth)
        .bind(expiration_time)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        let digest = Sha256::digest(endpoint.as_bytes());
        Ok(serde_json::json!({
            "id": format!("push-{}", hex::encode(digest)),
            "subscriptionCount": 1
        }))
    }

    pub async fn delete_push_subscription(&self, endpoint: &str) -> AppResult<bool> {
        let result = sqlx::query("DELETE FROM push_subscriptions WHERE slot=1 AND endpoint=?")
            .bind(endpoint)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// 仅恢复已经通过文件锁确认“本课程没有其他 Worker”的运行中任务。
    pub async fn normalize_interrupted_course(&self, course_key: &str) -> AppResult<u64> {
        let result = sqlx::query(
            "UPDATE tasks SET status='pending', stage='queued',
                updated_at=?, progress_percent=NULL, transferred_bytes=NULL,
                total_bytes=NULL, rate_bytes_per_sec=NULL, eta_seconds=NULL
             WHERE course_key=? AND status='running'",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(course_key)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    pub async fn list_pending_ids_for_course(&self, course_key: &str) -> AppResult<Vec<String>> {
        let rows = sqlx::query(
            "SELECT id FROM tasks WHERE course_key=? AND status='pending'
             ORDER BY created_at ASC",
        )
        .bind(course_key)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| row.get::<String, _>("id"))
            .collect())
    }

    /// 后端启动前把“上一次进程突然停止时残留的 running”归一化为 queued。
    ///
    /// systemd stop、主机重启或进程崩溃都不会有机会把数据库里的 running 清掉；如果直接
    /// 重新入队，前端会在 worker 真正拿到任务前一直显示昨晚最后一次下载速度，甚至出现
    /// “4 个 running、实际只有 2 个 worker”的假象。恢复前统一清掉瞬时传输指标即可；
    /// M4A / source.mp4 / remote job id 等真正 durable checkpoint 完全不动，worker 仍会按
    /// 文件与 checkpoint 自动跳过已经完成的昂贵阶段。
    pub async fn normalize_interrupted_running_tasks(&self) -> AppResult<u64> {
        let now = Utc::now().to_rfc3339();
        let result = sqlx::query(
            "UPDATE tasks SET status = ?, stage = ?, updated_at = ?, progress_percent = NULL, transferred_bytes = NULL, total_bytes = NULL, rate_bytes_per_sec = NULL, eta_seconds = NULL WHERE status = ?",
        )
        .bind(TaskStatus::Pending.as_str())
        .bind(TaskStage::Queued.as_str())
        .bind(&now)
        .bind(TaskStatus::Running.as_str())
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    pub async fn get_task(&self, task_id: &str) -> AppResult<TaskRecord> {
        let row = sqlx::query(&format!(
            "SELECT {TASK_SELECT_COLUMNS} FROM tasks WHERE id = ?"
        ))
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await?;

        match row {
            Some(row) => map_task_row(&row),
            None => Err(AppError::NotFound(format!("任务不存在: {task_id}"))),
        }
    }

    async fn list_tasks_with_columns(
        &self,
        query: &TaskListQuery,
        select_columns: &str,
    ) -> AppResult<Vec<TaskRecord>> {
        let mut sql = format!("SELECT {select_columns} FROM tasks WHERE 1=1");
        let mut binds = Vec::new();

        if let Some(status) = &query.status {
            sql.push_str(" AND status = ?");
            binds.push(status.clone());
        }
        if let Some(date) = &query.date {
            sql.push_str(" AND date = ?");
            binds.push(date.clone());
        }
        if let Some(course_name) = &query.course_name {
            sql.push_str(" AND course_name = ?");
            binds.push(course_name.clone());
        }
        sql.push_str(" ORDER BY date DESC, start_time DESC, created_at DESC");

        let mut built = sqlx::query(&sql);
        for bind in binds {
            built = built.bind(bind);
        }

        let rows = built.fetch_all(&self.pool).await?;
        rows.into_iter().map(|row| map_task_row(&row)).collect()
    }

    /// 完整任务记录查询。
    ///
    /// 该方法保留 transcript 正文与原始 JSON，供确实需要完整任务状态的内部流程使用。
    pub async fn list_tasks(&self, query: &TaskListQuery) -> AppResult<Vec<TaskRecord>> {
        self.list_tasks_with_columns(query, TASK_SELECT_COLUMNS)
            .await
    }

    /// 任务台 SSE / HTTP 列表和课程列表共用的轻量任务概览。
    ///
    /// 返回结构仍是 TaskRecord，但 transcript_* 恒为 None；调用方不得把它当正文来源。
    pub async fn list_task_overviews(&self, query: &TaskListQuery) -> AppResult<Vec<TaskRecord>> {
        self.list_tasks_with_columns(query, TASK_OVERVIEW_SELECT_COLUMNS)
            .await
    }

    pub async fn get_task_detail(&self, task_id: &str) -> AppResult<TaskDetailResponse> {
        let task = self.get_task(task_id).await?;
        let rows = sqlx::query(
            "SELECT * FROM task_events WHERE task_id = ? ORDER BY created_at ASC, id ASC",
        )
        .bind(task_id)
        .fetch_all(&self.pool)
        .await?;

        let events = rows
            .into_iter()
            .map(|row| -> AppResult<TaskEventRecord> {
                Ok(TaskEventRecord {
                    id: row.get("id"),
                    task_id: row.get("task_id"),
                    stage: row.get("stage"),
                    level: row.get("level"),
                    message: row.get("message"),
                    created_at: parse_datetime(row.get("created_at"))?,
                })
            })
            .collect::<AppResult<Vec<_>>>()?;

        Ok(TaskDetailResponse {
            task: TaskDetailTaskResponse::from(&task),
            events,
        })
    }

    pub async fn mark_task_running(&self, task_id: &str, stage: TaskStage) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE tasks SET status = ?, stage = ?, attempt_count = attempt_count + 1, started_at = ?, updated_at = ?, last_error = NULL, progress_percent = NULL, transferred_bytes = NULL, total_bytes = NULL, rate_bytes_per_sec = NULL, eta_seconds = NULL WHERE id = ?",
        )
        .bind(TaskStatus::Running.as_str())
        .bind(stage.as_str())
        .bind(&now)
        .bind(&now)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        self.add_task_event(task_id, stage.as_str(), "info", "任务开始执行")
            .await?;
        self.emit_task_stage_event(task_id, stage.as_str(), "started", "任务开始执行")
            .await;
        Ok(())
    }

    pub async fn update_task_stage(
        &self,
        task_id: &str,
        stage: TaskStage,
        message: &str,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE tasks SET stage = ?, updated_at = ?, progress_percent = NULL, transferred_bytes = NULL, total_bytes = NULL, rate_bytes_per_sec = NULL, eta_seconds = NULL WHERE id = ?",
        )
            .bind(stage.as_str())
            .bind(&now)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        self.add_task_event(task_id, stage.as_str(), "info", message)
            .await?;
        // worker 的阶段启动日志统一以“开始...”开头。利用这条已有语义写 started 事件，
        // 不需要在每个 provider 分支里重复埋点；UNIQUE event_key 会自动去重重启重放。
        if message.trim_start().starts_with("开始") {
            self.emit_task_stage_event(task_id, stage.as_str(), "started", message)
                .await;
        }
        Ok(())
    }

    /**
     * 写入下载 / 上传阶段的实时进度快照。
     *
     * 这里不会额外写事件日志，因为这些字段更新频率较高。
     * 如果每次更新都插入事件，会很快把事件表刷爆，前端读取也会变得很重。
     */
    pub async fn update_task_transfer_progress(
        &self,
        task_id: &str,
        stage: TaskStage,
        update: TaskTransferUpdate,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE tasks SET stage = ?, updated_at = ?, progress_percent = ?, transferred_bytes = ?, total_bytes = ?, rate_bytes_per_sec = ?, eta_seconds = ? WHERE id = ?",
        )
        .bind(stage.as_str())
        .bind(&now)
        .bind(update.progress_percent)
        .bind(update.transferred_bytes.map(|value| value as i64))
        .bind(update.total_bytes.map(|value| value as i64))
        .bind(update.rate_bytes_per_sec.map(|value| value as i64))
        .bind(update.eta_seconds.map(|value| value as i64))
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn mark_task_failed(
        &self,
        task_id: &str,
        stage: TaskStage,
        error: &str,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE tasks SET status = ?, stage = ?, last_error = ?, completed_at = ?, updated_at = ? WHERE id = ?",
        )
        .bind(TaskStatus::Failed.as_str())
        .bind(stage.as_str())
        .bind(error)
        .bind(&now)
        .bind(&now)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        self.add_task_event(task_id, stage.as_str(), "error", error)
            .await?;
        self.emit_task_stage_event(task_id, stage.as_str(), "failed", error)
            .await;
        Ok(())
    }

    /// 把可安全恢复的外部依赖失败变成“等待重试”，而不是永久失败。
    ///
    /// status 使用 pending，因此后端重启后 `list_recoverable_task_ids()` 会自动重新入队；
    /// stage 单独使用 retry_waiting，前端可以明确告诉用户“任务没丢，只是在等远端恢复”。
    pub async fn mark_task_retry_waiting(&self, task_id: &str, reason: &str) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE tasks SET status = ?, stage = ?, last_error = ?, completed_at = NULL, updated_at = ?, progress_percent = NULL, transferred_bytes = NULL, total_bytes = NULL, rate_bytes_per_sec = NULL, eta_seconds = NULL WHERE id = ?",
        )
        .bind(TaskStatus::Pending.as_str())
        .bind(TaskStage::RetryWaiting.as_str())
        .bind(reason)
        .bind(&now)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        self.add_task_event(task_id, TaskStage::RetryWaiting.as_str(), "warning", reason)
            .await
    }

    /**
     * 保存“上传阶段已经完成”的断点信息。
     *
     * 一旦 `uploaded_source_url` 已经拿到，短时间内的重试可以直接复用它，
     * 这样“上传成功、转写失败”的任务不用立刻重新上传同一个音频文件。
     *
     * 注意：百炼官方临时 `oss://` URL 只有 48 小时有效期。
     * 所以这里必须同时保存检查点写入时间，worker 后续才能判断它是否已经过期。
     */
    pub async fn save_uploaded_source_url(
        &self,
        task_id: &str,
        uploaded_source_url: &str,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE tasks SET uploaded_source_url = ?, uploaded_source_url_saved_at = ?, updated_at = ? WHERE id = ?",
        )
            .bind(uploaded_source_url)
            .bind(&now)
            .bind(&now)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        self.add_task_event(
            task_id,
            TaskStage::UploadingAudio.as_str(),
            "info",
            "音频上传成功，已保存上传检查点",
        )
        .await
    }

    /**
     * 保存“百炼异步转写任务已经提交”的断点信息。
     *
     * 这一步必须紧跟百炼返回 `task_id` 之后执行。这样即使本机随后因为
     * Wi-Fi 漫游断线、进程重启或轮询失败，后续也可以先继续查询同一个
     * 百炼任务，而不是立刻重新提交一次音频转写。
     */
    pub async fn save_dashscope_task_checkpoint(
        &self,
        task_id: &str,
        dashscope_task_id: &str,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE tasks SET dashscope_task_id = ?, dashscope_task_id_saved_at = ?, updated_at = ? WHERE id = ?",
        )
        .bind(dashscope_task_id)
        .bind(&now)
        .bind(&now)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        self.add_task_event(
            task_id,
            TaskStage::Transcribing.as_str(),
            "info",
            &format!("百炼任务已提交，已保存 task_id 检查点: {dashscope_task_id}"),
        )
        .await
    }

    /**
     * 清理已经失效的百炼 `task_id` 检查点。
     *
     * 百炼云端任务不会永久保存；当本地检查点超过安全窗口，或百炼明确返回
     * 404 / 不存在 / 过期时，必须清掉旧值，让后续流程可以重新提交转写。
     */
    pub async fn clear_dashscope_task_checkpoint(
        &self,
        task_id: &str,
        reason: &str,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE tasks SET dashscope_task_id = NULL, dashscope_task_id_saved_at = NULL, updated_at = ? WHERE id = ?",
        )
        .bind(&now)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        self.add_task_event(task_id, TaskStage::Transcribing.as_str(), "info", reason)
            .await
    }

    /// 保存 Windows CapsWriterGateway 已接受的异步 job id。
    pub async fn save_remote_capswriter_job_checkpoint(
        &self,
        task_id: &str,
        job_id: &str,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE tasks SET remote_capswriter_job_id = ?, remote_capswriter_job_id_saved_at = ?, updated_at = ? WHERE id = ?",
        )
        .bind(job_id)
        .bind(&now)
        .bind(&now)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        self.add_task_event(
            task_id,
            TaskStage::RemoteAsrQueued.as_str(),
            "info",
            &format!("远端 ASR job 已提交并保存检查点: {job_id}"),
        )
        .await
    }

    /// Gateway 重启后内存 job 可能不存在，或 job 已进入可重试 failed。
    /// 这里只清远端 job id，不碰本地 M4A checkpoint。
    pub async fn clear_remote_capswriter_job_checkpoint(
        &self,
        task_id: &str,
        reason: &str,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE tasks SET remote_capswriter_job_id = NULL, remote_capswriter_job_id_saved_at = NULL, updated_at = ? WHERE id = ?",
        )
        .bind(&now)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        self.add_task_event(
            task_id,
            TaskStage::WaitingRemoteAsr.as_str(),
            "warning",
            reason,
        )
        .await
    }

    /**
     * 保存“转写阶段已经完成”的断点信息。
     *
     * 这一步刻意放在“写产物之前”，因为对象存储、课程总稿合并都属于后处理步骤，
     * 成本远低于重新上传和重新调用百炼。只要把转写结果先写进数据库，后续失败就能精准续跑。
     */
    pub async fn save_transcript_checkpoint(
        &self,
        task_id: &str,
        transcript_text: &str,
        transcript_json: &serde_json::Value,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE tasks SET transcript_text = ?, transcript_json = ?, updated_at = ? WHERE id = ?",
        )
        .bind(transcript_text)
        .bind(transcript_json.to_string())
        .bind(&now)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        self.add_task_event(
            task_id,
            TaskStage::Transcribing.as_str(),
            "info",
            "转写完成，已保存转写检查点",
        )
        .await
    }

    /// 仅保存已完成的分段转录与路径，不提前将整条任务宣布成功。
    /// 课程 manifest/merged 的写入和临时文件清理仍可能失败；此时 SQLite
    /// 保留 running/merging_course，重启后会从转录检查点安全继续。
    pub async fn stage_task_artifacts(
        &self,
        task_id: &str,
        update: TaskSuccessUpdate<'_>,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            UPDATE tasks SET status=?, stage=?, transcript_text=?, transcript_json=?,
                segment_markdown_path=?, segment_json_path=?, course_manifest_path=?,
                merged_markdown_path=?, updated_at=?
            WHERE id=?
            "#,
        )
        .bind(TaskStatus::Running.as_str())
        .bind(TaskStage::MergingCourse.as_str())
        .bind(update.transcript_text)
        .bind(update.transcript_json.to_string())
        .bind(update.segment_markdown_path)
        .bind(update.segment_json_path)
        .bind(update.course_manifest_path)
        .bind(update.merged_markdown_path)
        .bind(&now)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 只能在所有课程产物已经写完且清理完成之后调用。
    pub async fn mark_task_succeeded(
        &self,
        task_id: &str,
        update: TaskSuccessUpdate<'_>,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            UPDATE tasks
            SET status = ?, stage = ?, uploaded_source_url = ?,
                uploaded_source_url_saved_at = COALESCE(uploaded_source_url_saved_at, ?),
                transcript_text = ?, transcript_json = ?,
                segment_markdown_path = ?, segment_json_path = ?, course_manifest_path = ?,
                merged_markdown_path = ?, progress_percent = NULL, transferred_bytes = NULL,
                total_bytes = NULL, rate_bytes_per_sec = NULL, eta_seconds = NULL,
                completed_at = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(TaskStatus::Succeeded.as_str())
        .bind(TaskStage::Done.as_str())
        .bind(update.uploaded_source_url)
        .bind(&now)
        .bind(update.transcript_text)
        .bind(update.transcript_json.to_string())
        .bind(update.segment_markdown_path)
        .bind(update.segment_json_path)
        .bind(update.course_manifest_path)
        .bind(update.merged_markdown_path)
        .bind(&now)
        .bind(&now)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        self.add_task_event(task_id, TaskStage::Done.as_str(), "info", "任务执行成功")
            .await?;
        self.emit_task_stage_event(
            task_id,
            TaskStage::Done.as_str(),
            "succeeded",
            "课程录播片段已完成 ASR 与产物写入",
        )
        .await;
        Ok(())
    }

    pub async fn add_task_event(
        &self,
        task_id: &str,
        stage: &str,
        level: &str,
        message: &str,
    ) -> AppResult<()> {
        sqlx::query(
            "INSERT INTO task_events(task_id, stage, level, message, created_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(task_id)
        .bind(stage)
        .bind(level)
        .bind(message)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 把流水线关键状态变化写入 durable notification outbox。
    ///
    /// event_key 具有 UNIQUE 约束：同一状态转换即使因为进程重启被重复执行，也只会产生
    /// 一条通知。业务 worker 只负责落盘；真正的 HTTP 推送由 notifications worker 异步完成。
    pub async fn enqueue_stage_event(&self, event: NewStageEvent<'_>) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        // stage_events 同时承担“完整审计流水”和“可外发通知队列”两种职责。
        //
        // 过去所有 started/succeeded/discovered 都以 pending 入库，导致生产库在通知开关关闭
        // 的两周内累计数千条待发送历史事件。一旦重新启用 webhook，就会把这些早已失去时效
        // 的中间状态全部补发到手机。
        //
        // 现在只让真正需要打扰用户的高信号事件进入 pending：
        // 1. 任意 terminal failed；
        // 2. 整堂 Notes 最终 succeeded。
        // 其它事件仍完整保留，但初始即标记 suppressed，只用于后台审计/UI 排障。
        let delivery_status =
            if should_notify_stage_event(event.source_kind, event.stage, event.outcome) {
                "pending"
            } else {
                "suppressed"
            };
        sqlx::query(
            r#"
            INSERT OR IGNORE INTO stage_events(
                event_key, source_kind, source_id, stage, outcome, title, message,
                payload_json, delivery_status, created_at, updated_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(event.event_key)
        .bind(event.source_kind)
        .bind(event.source_id)
        .bind(event.stage)
        .bind(event.outcome)
        .bind(event.title)
        .bind(event.message)
        .bind(event.payload.to_string())
        .bind(delivery_status)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_deliverable_stage_events(
        &self,
        limit: usize,
    ) -> AppResult<Vec<StageEventRecord>> {
        let rows = sqlx::query(
            r#"
            SELECT *
            FROM stage_events
            WHERE delivery_status='pending'
              AND (next_attempt_at IS NULL OR next_attempt_at <= ?)
            ORDER BY created_at ASC, id ASC
            LIMIT ?
            "#,
        )
        .bind(Utc::now().to_rfc3339())
        .bind(limit.max(1) as i64)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_stage_event_row).collect()
    }

    pub async fn list_stage_events(&self, limit: usize) -> AppResult<Vec<StageEventRecord>> {
        let rows =
            sqlx::query("SELECT * FROM stage_events ORDER BY created_at DESC, id DESC LIMIT ?")
                .bind(limit.max(1) as i64)
                .fetch_all(&self.pool)
                .await?;
        rows.iter().map(map_stage_event_row).collect()
    }

    pub async fn mark_stage_event_sent(&self, id: i64) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE stage_events SET delivery_status='sent', sent_at=?, last_error=NULL, next_attempt_at=NULL, updated_at=? WHERE id=?",
        )
        .bind(&now)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 把旧的 pending 通知历史整体静默掉，但不删除审计记录。
    ///
    /// 这个方法只用于通知策略上线/迁移这种运维边界。日常新事件是否需要通知由
    /// should_notify_stage_event 在入库时决定。使用 suppressed 而不是 DELETE，可以保留
    /// 完整历史，又能确保旧事件永远不会再次进入 webhook 队列。
    pub async fn suppress_pending_stage_events_before(&self, cutoff: &str) -> AppResult<u64> {
        let result = sqlx::query(
            "UPDATE stage_events SET delivery_status='suppressed', last_error='historical notification suppressed', next_attempt_at=NULL, updated_at=? WHERE delivery_status='pending' AND created_at < ?",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(cutoff)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// 记录一次通知投递失败。前几次维持 pending 并指数退避；超过上限后转 failed。
    pub async fn mark_stage_event_delivery_failed(
        &self,
        id: i64,
        error: &str,
        max_attempts: u32,
    ) -> AppResult<()> {
        let row = sqlx::query("SELECT attempt_count FROM stage_events WHERE id=?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("通知事件不存在: {id}")))?;
        let next_attempt = row.get::<i64, _>("attempt_count") + 1;
        let terminal = next_attempt >= max_attempts.max(1) as i64;
        let delay_secs = notification_retry_delay_secs(next_attempt as u32);
        let now = Utc::now();
        let next_at =
            (!terminal).then(|| (now + chrono::Duration::seconds(delay_secs as i64)).to_rfc3339());

        sqlx::query(
            "UPDATE stage_events SET delivery_status=?, attempt_count=?, last_error=?, next_attempt_at=?, updated_at=? WHERE id=?",
        )
        .bind(if terminal { "failed" } else { "pending" })
        .bind(next_attempt)
        .bind(error)
        .bind(next_at)
        .bind(now.to_rfc3339())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// task 阶段事件是 best-effort 写 outbox；通知子系统异常绝不能让主任务回滚。
    ///
    /// 对同一 attempt + stage + outcome 使用稳定 event_key，因此 worker 重启、检查点恢复或
    /// 同一“开始阶段”日志重复执行，都不会制造重复通知。
    pub async fn emit_task_stage_event(
        &self,
        task_id: &str,
        stage: &str,
        outcome: &str,
        message: &str,
    ) {
        let task = match self.get_task(task_id).await {
            Ok(task) => task,
            Err(error) => {
                warn!(
                    "读取 task 以生成通知事件失败: task_id={}, error={}",
                    task_id, error
                );
                return;
            }
        };
        let event_key = format!(
            "task:{}:attempt:{}:{}:{}",
            task.id, task.attempt_count, stage, outcome
        );
        let title = format!(
            "{} · {} {}-{}",
            task.course_name, task.date, task.start_time, task.end_time
        );
        let payload = serde_json::json!({
            "task_id": task.id,
            "course_key": task.course_key,
            "course_name": task.course_name,
            "teacher_name": task.teacher_name,
            "date": task.date,
            "start_time": task.start_time,
            "end_time": task.end_time,
        });

        if let Err(error) = self
            .enqueue_stage_event(NewStageEvent {
                event_key: &event_key,
                source_kind: "task",
                source_id: &task.id,
                stage,
                outcome,
                title: &title,
                message,
                payload: &payload,
            })
            .await
        {
            warn!("写入 task 通知 outbox 失败，不影响主链: {}", error);
        }
    }

    pub async fn retry_task(&self, task_id: &str) -> AppResult<()> {
        let task = self.get_task(task_id).await?;
        if task.status != TaskStatus::Failed {
            return Err(AppError::BadRequest("只有失败任务才能重试".to_string()));
        }

        sqlx::query(
            "UPDATE tasks SET status = ?, stage = ?, last_error = NULL, attempt_count = 0,
                completed_at = NULL, updated_at = ?, progress_percent = NULL,
                transferred_bytes = NULL, total_bytes = NULL, rate_bytes_per_sec = NULL,
                eta_seconds = NULL WHERE id = ?",
        )
        .bind(TaskStatus::Pending.as_str())
        .bind(TaskStage::Queued.as_str())
        .bind(Utc::now().to_rfc3339())
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        self.add_task_event(
            task_id,
            TaskStage::Queued.as_str(),
            "info",
            "任务已重新入队",
        )
        .await
    }

    /**
     * 彻底删除某个任务及其事件日志。
     *
     * 当前主要用于“失败任务我不再重试，直接清掉”的场景。
     */
    pub async fn delete_task_and_events(&self, task_id: &str) -> AppResult<()> {
        let mut transaction = self.pool.begin().await?;
        sqlx::query("DELETE FROM task_events WHERE task_id = ?")
            .bind(task_id)
            .execute(&mut *transaction)
            .await?;
        sqlx::query("DELETE FROM tasks WHERE id = ?")
            .bind(task_id)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(())
    }

    /**
     * 裁剪 SQLite 中的任务事件日志。
     *
     * 分两步：
     *
     * 1. 先删掉超过保留天数的旧日志。
     * 2. 再按“每个任务最多保留 N 条”裁掉最早事件。
     *
     * 这样能同时控制“绝对时间跨度”和“单任务异常刷屏”两类膨胀来源。
     */
    pub async fn prune_task_events(
        &self,
        retention_days: u64,
        max_rows_per_task: u64,
    ) -> AppResult<()> {
        let cutoff = Utc::now() - chrono::Duration::days(retention_days as i64);
        sqlx::query("DELETE FROM task_events WHERE created_at < ?")
            .bind(cutoff.to_rfc3339())
            .execute(&self.pool)
            .await?;

        sqlx::query(
            r#"
            DELETE FROM task_events
            WHERE id IN (
                SELECT id FROM (
                    SELECT
                        id,
                        ROW_NUMBER() OVER (
                            PARTITION BY task_id
                            ORDER BY created_at DESC, id DESC
                        ) AS row_num
                    FROM task_events
                )
                WHERE row_num > ?
            )
            "#,
        )
        .bind(max_rows_per_task as i64)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn list_tasks_by_course_key(&self, course_key: &str) -> AppResult<Vec<TaskRecord>> {
        let rows = sqlx::query(&format!(
            "SELECT {TASK_SELECT_COLUMNS} FROM tasks WHERE course_key = ? ORDER BY start_time ASC, new_id ASC, created_at ASC"
        ))
            .bind(course_key)
            .fetch_all(&self.pool)
            .await?;
        let mut tasks = rows
            .into_iter()
            .map(|row| map_task_row(&row))
            .collect::<AppResult<Vec<_>>>()?;
        sort_tasks_for_course(&mut tasks);
        Ok(tasks)
    }

    pub async fn list_courses(
        &self,
        query: &CourseListQuery,
    ) -> AppResult<Vec<CourseSummaryResponse>> {
        let tasks = self
            .list_task_overviews(&TaskListQuery {
                status: None,
                date: query.date.clone(),
                course_name: query.course_name.clone(),
            })
            .await?;

        let mut grouped = std::collections::BTreeMap::<String, Vec<TaskRecord>>::new();
        for task in tasks {
            if let Some(semester) = &query.semester
                && &task.semester != semester
            {
                continue;
            }
            grouped
                .entry(task.course_key.clone())
                .or_default()
                .push(task);
        }

        let mut summaries = grouped
            .into_values()
            .map(|mut course_tasks| {
                sort_tasks_for_course(&mut course_tasks);
                summarize_course(&course_tasks)
            })
            .collect::<AppResult<Vec<_>>>()?;

        summaries.sort_by(|left, right| {
            right
                .date
                .cmp(&left.date)
                .then_with(|| right.updated_at.cmp(&left.updated_at))
                .then_with(|| left.course_name.cmp(&right.course_name))
                .then_with(|| left.teacher_name.cmp(&right.teacher_name))
        });

        Ok(summaries)
    }

    pub async fn get_course_detail(&self, course_key: &str) -> AppResult<CourseDetailResponse> {
        let tasks = self.list_tasks_by_course_key(course_key).await?;
        if tasks.is_empty() {
            return Err(AppError::NotFound(format!("课程不存在: {course_key}")));
        }

        let summary = summarize_course(&tasks)?;
        let lectures = group_tasks_into_lectures(&tasks);
        let mut lecture_summaries = lectures.iter().map(summarize_lecture).collect::<Vec<_>>();
        for summary in &mut lecture_summaries {
            if let Some(notes) = self.get_lecture_notes(&summary.lecture_key).await? {
                summary.notes_status = notes.status.as_str().to_string();
                summary.notes_title = notes.notes_title.clone();
                summary.notes_ready = notes.status == LectureNotesStatus::Succeeded;
                // 邮件状态单独显示，让用户不再把 ASR/Notes succeeded 误认作 Gmail succeeded。
                summary.email_status = if notes.summary_email_sent_at.is_some() {
                    "sent"
                } else if notes.summary_email_last_error.is_some() {
                    "retrying"
                } else if notes.status == LectureNotesStatus::Succeeded {
                    "pending"
                } else {
                    "awaiting_notes"
                }
                .to_string();
                summary.email_error = notes.summary_email_last_error.clone();
                summary.notes_last_error = notes.last_error.clone();
                summary.notes_recovery_kind = notes.recovery_kind.clone();
                summary.notes_conversation_id = notes.conversation_id.clone();
                summary.notes_submitted_at = notes.submitted_at.clone();
                summary.notes_github_path = notes.github_notes_path.clone();
            }
        }

        Ok(CourseDetailResponse {
            course_key: summary.course_key,
            semester: summary.semester,
            course_name: summary.course_name,
            teacher_name: summary.teacher_name,
            date: summary.date,
            received_segment_count: summary.received_segment_count,
            successful_segment_count: summary.successful_segment_count,
            has_failed_segment: summary.has_failed_segment,
            merged_markdown_path: summary.merged_markdown_path,
            manifest_path: summary.manifest_path,
            lectures: lecture_summaries,
            segments: tasks.iter().map(Into::into).collect(),
        })
    }

    pub async fn get_lecture_group(
        &self,
        course_key: &str,
        lecture_key: &str,
    ) -> AppResult<LectureGroup> {
        let tasks = self.list_tasks_by_course_key(course_key).await?;
        if tasks.is_empty() {
            return Err(AppError::NotFound(format!("课程不存在: {course_key}")));
        }
        group_tasks_into_lectures(&tasks)
            .into_iter()
            .find(|lecture| lecture.lecture_key == lecture_key)
            .ok_or_else(|| AppError::NotFound(format!("完整课堂不存在: {lecture_key}")))
    }

    pub async fn list_course_keys_since(&self, since_date: &str) -> AppResult<Vec<String>> {
        Ok(sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT course_key FROM tasks WHERE date >= ? ORDER BY date ASC, start_time ASC",
        )
        .bind(since_date)
        .fetch_all(&self.pool)
        .await?)
    }

    /// 按课表同一课次聚合 SQLite 中的实际流水线状态。
    ///
    /// 无论 SmartClass 是否发现录播，本方法都返回快照；没有任务时各计数为零。
    /// 避免只查询已有 tasks 而无法发现整堂课根本未入队的问题。
    pub async fn class_delivery_snapshot(
        &self,
        semester: &str,
        course_name: &str,
        date: &str,
    ) -> AppResult<ClassDeliverySnapshot> {
        let task = sqlx::query(
            r#"
            SELECT
                COUNT(*) AS total,
                COALESCE(SUM(CASE WHEN status='failed' THEN 1 ELSE 0 END), 0) AS failed,
                COALESCE(SUM(CASE WHEN status<>'succeeded' THEN 1 ELSE 0 END), 0) AS unfinished
            FROM tasks WHERE semester=? AND course_name=? AND date=?
            "#,
        )
        .bind(semester)
        .bind(course_name)
        .bind(date)
        .fetch_one(&self.pool)
        .await?;
        let notes = sqlx::query(
            r#"
            SELECT
                COUNT(*) AS total,
                COALESCE(SUM(CASE WHEN status='failed' THEN 1 ELSE 0 END), 0) AS failed,
                COALESCE(SUM(CASE WHEN status<>'succeeded' THEN 1 ELSE 0 END), 0) AS unfinished,
                COALESCE(SUM(CASE WHEN status='succeeded' AND summary_email_sent_at IS NOT NULL
                                   THEN 1 ELSE 0 END), 0) AS emails_sent,
                MAX(COALESCE(summary_email_last_error, last_error)) AS last_error
            FROM lecture_notes WHERE semester=? AND course_name=? AND date=?
            "#,
        )
        .bind(semester)
        .bind(course_name)
        .bind(date)
        .fetch_one(&self.pool)
        .await?;
        Ok(ClassDeliverySnapshot {
            task_count: task.get("total"),
            task_failed: task.get("failed"),
            task_unfinished: task.get("unfinished"),
            notes_count: notes.get("total"),
            notes_failed: notes.get("failed"),
            notes_unfinished: notes.get("unfinished"),
            emails_sent: notes.get("emails_sent"),
            last_error: notes.get("last_error"),
        })
    }

    pub async fn get_lecture_notes(
        &self,
        lecture_key: &str,
    ) -> AppResult<Option<LectureNotesRecord>> {
        let row = sqlx::query("SELECT * FROM lecture_notes WHERE lecture_key = ? LIMIT 1")
            .bind(lecture_key)
            .fetch_optional(&self.pool)
            .await?;
        let mut job = match row.as_ref().map(map_lecture_notes_row).transpose()? {
            Some(job) => job,
            None => return Ok(None),
        };
        // 历史兼容：生成中/待发的Notes正文仍暂存在SQLite；
        // 一旦确认成功且已完整导出，就从3份MD唯一正文恢复API对象。
        if matches!(
            job.status,
            LectureNotesStatus::Succeeded | LectureNotesStatus::Publishing
        ) {
            if job.notes_markdown.is_none() {
                job.notes_markdown = self
                    .load_canonical_lecture_text(&job.course_key, "notes")
                    .await?;
            }
            if job.summary_markdown.is_none() {
                job.summary_markdown = self
                    .load_canonical_lecture_text(&job.course_key, "summary")
                    .await?;
            }
        }
        Ok(Some(job))
    }

    /// 仅受已登记SHA256的索引信任，不盲目信任数据库中的任意相对路径。
    /// 允许旧版SQL为空，只有配置了Windows Local存储时才从文件恢复正文。
    async fn load_canonical_lecture_text(
        &self,
        course_key: &str,
        kind: &str,
    ) -> AppResult<Option<String>> {
        let Some(root) = self.canonical_root.as_ref() else {
            return Ok(None);
        };
        let row = sqlx::query(
            "SELECT artifact_path, sha256 FROM canonical_markdown_files
             WHERE course_key=? AND kind=?",
        )
        .bind(course_key)
        .bind(kind)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let relative = row.get::<String, _>("artifact_path");
        let expected_sha = row.get::<String, _>("sha256");
        // 用components()确保“..”、磁盘绝对路径或Windows盘符不能逃逸ArtifactsRoot。
        let relative_path = std::path::Path::new(&relative);
        if !relative_path
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
        {
            return Err(AppError::Config(
                "Canonical路径不能包含绝对路径、..或盘符".into(),
            ));
        }
        let full = root.join(relative_path);
        let bytes = tokio::fs::read(&full).await?;
        use sha2::{Digest, Sha256};
        if hex::encode(Sha256::digest(&bytes)) != expected_sha {
            return Err(AppError::Io(format!(
                "Canonical Markdown SHA256不匹配: {}",
                full.display()
            )));
        }
        let text = String::from_utf8(bytes)
            .map_err(|error| AppError::Io(format!("Canonical Markdown不是有效UTF-8: {error}")))?;
        Ok(Some(text))
    }

    pub async fn list_lecture_note_titles_for_course(
        &self,
        course_name: &str,
        exclude_lecture_key: &str,
    ) -> AppResult<Vec<String>> {
        Ok(sqlx::query_scalar::<_, String>(
            r#"
            SELECT notes_title
            FROM lecture_notes
            WHERE course_name = ?
              AND lecture_key <> ?
              AND notes_title IS NOT NULL
              AND trim(notes_title) <> ''
              AND status IN ('publishing', 'succeeded')
            ORDER BY sequence_no ASC
            "#,
        )
        .bind(course_name)
        .bind(exclude_lecture_key)
        .fetch_all(&self.pool)
        .await?)
    }

    /// 确保某个 course 聚合拥有 Notes 状态机记录，并维护课程内连续编号。
    ///
    /// ClassFlow 的 Notes 文件名沿用 N-主题.md。这个 N 必须是“同一课程按日期/时间”
    /// 的连续序号，而不是按老师分别计数，也不能依赖 job 恰好何时被发现。历史 backfill
    /// 可能晚于新课进入数据库，因此每次 ensure 后都重新计算该课程的顺序。
    ///
    /// 如果重排导致一个已经发布成功的 Notes 序号变化，就把它重新置为 publishing。
    /// 发布阶段会先写入新路径，再依据数据库里保存的旧 github_notes_path 删除旧文件，
    /// 从而让 GitHub 目录最终保持唯一、连续、无残留的编号。
    pub async fn ensure_lecture_notes_job(
        &self,
        lecture: &LectureGroup,
        transcript_sha256: &str,
    ) -> AppResult<LectureNotesRecord> {
        if self
            .get_lecture_notes(&lecture.lecture_key)
            .await?
            .is_none()
        {
            let now = Utc::now().to_rfc3339();
            sqlx::query(
                r#"
                INSERT OR IGNORE INTO lecture_notes(
                    lecture_key, course_key, semester, course_name, teacher_name, date,
                    start_time, end_time, sequence_no, status, transcript_sha256,
                    created_at, updated_at
                ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, 0, 'pending', ?, ?, ?)
                "#,
            )
            .bind(&lecture.lecture_key)
            .bind(&lecture.course_key)
            .bind(&lecture.semester)
            .bind(&lecture.course_name)
            .bind(&lecture.teacher_name)
            .bind(&lecture.date)
            .bind(&lecture.start_time)
            .bind(&lecture.end_time)
            .bind(transcript_sha256)
            .bind(&now)
            .bind(&now)
            .execute(&self.pool)
            .await?;
        }

        self.resequence_lecture_notes_for_course(&lecture.semester, &lecture.course_name)
            .await?;

        self.get_lecture_notes(&lecture.lecture_key)
            .await?
            .ok_or_else(|| AppError::Internal("创建 lecture Notes 任务后无法读回".to_string()))
    }

    /// 重新计算同一课程全部 Notes 的课程内顺序。
    ///
    /// 这里故意不用一条复杂 SQL window UPDATE，而是先按正式排序读出记录再逐条更新：
    /// 1. 代码语义更直观，便于审计历史 backfill；
    /// 2. 可以只把“序号真的发生变化”的 succeeded 记录切回 publishing；
    /// 3. 不改未变化记录的 updated_at，避免扰乱 Notes worker 的调度顺序。
    async fn resequence_lecture_notes_for_course(
        &self,
        semester: &str,
        course_name: &str,
    ) -> AppResult<()> {
        let rows = sqlx::query(
            r#"
            SELECT lecture_key, sequence_no, status
            FROM lecture_notes
            WHERE semester = ? AND course_name = ?
            ORDER BY date ASC, start_time ASC, lecture_key ASC
            "#,
        )
        .bind(semester)
        .bind(course_name)
        .fetch_all(&self.pool)
        .await?;

        for (index, row) in rows.iter().enumerate() {
            let lecture_key: String = row.get("lecture_key");
            let old_sequence: i64 = row.get("sequence_no");
            let status: String = row.get("status");
            let new_sequence = index as i64 + 1;

            if old_sequence == new_sequence {
                continue;
            }

            let next_status = if status == "succeeded" {
                // 已发布文件名包含旧序号；必须重新进入 publishing 才能迁移 GitHub 路径。
                "publishing"
            } else {
                status.as_str()
            };

            sqlx::query(
                "UPDATE lecture_notes SET sequence_no=?, status=?, updated_at=? WHERE lecture_key=?",
            )
            .bind(new_sequence)
            .bind(next_status)
            .bind(Utc::now().to_rfc3339())
            .bind(&lecture_key)
            .execute(&self.pool)
            .await?;
        }

        Ok(())
    }

    pub async fn list_active_lecture_notes(
        &self,
        limit: i64,
    ) -> AppResult<Vec<LectureNotesRecord>> {
        let rows = sqlx::query(
            r#"
            SELECT * FROM lecture_notes
            WHERE status IN ('pending', 'generating', 'publishing')
            ORDER BY
              CASE status WHEN 'generating' THEN 0 WHEN 'publishing' THEN 1 ELSE 2 END,
              updated_at ASC
            LIMIT ?
            "#,
        )
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await?;
        let mut jobs = Vec::with_capacity(rows.len());
        for row in &rows {
            let mut job = map_lecture_notes_row(row)?;
            if job.status == LectureNotesStatus::Publishing {
                // 历史Notes已成功发布、SQLite大正文已压缩，但后续新课堂插入
                // 导致课内序号变化时，旧Notes需要重新发布，必须从唯一MD恢复。
                if job.notes_markdown.is_none() {
                    job.notes_markdown = self
                        .load_canonical_lecture_text(&job.course_key, "notes")
                        .await?;
                }
                if job.summary_markdown.is_none() {
                    job.summary_markdown = self
                        .load_canonical_lecture_text(&job.course_key, "summary")
                        .await?;
                }
            }
            jobs.push(job);
        }
        Ok(jobs)
    }

    /// 取下一条需要补第三轮摘要的历史成功 Notes。
    ///
    /// 历史回填与正常 Notes 状态机完全分离：这里只挑已经 succeeded、已有原始
    /// conversation/Notes/标题，但 summary 仍为空的记录。已提交过 summary prompt 的
    /// 记录优先继续，从而保证同一时刻只推进一条。
    pub async fn get_historical_summary_backfill_candidate(
        &self,
        since_date: &str,
        only_lecture_key: &str,
        required_summary_version: i64,
    ) -> AppResult<Option<LectureNotesRecord>> {
        let only_lecture_key = only_lecture_key.trim();
        let row = sqlx::query(
            r#"
            SELECT *
            FROM lecture_notes
            WHERE status='succeeded'
              AND date >= ?
              AND conversation_id IS NOT NULL
              AND trim(conversation_id) <> ''
              AND (
                (notes_markdown IS NOT NULL AND trim(notes_markdown) <> '')
                OR EXISTS (
                  SELECT 1 FROM canonical_markdown_files n
                  WHERE n.course_key=lecture_notes.course_key AND n.kind='notes'
                )
              )
              AND notes_title IS NOT NULL
              AND trim(notes_title) <> ''
              AND (
                COALESCE(summary_prompt_version, 0) < ?
                OR (
                  (summary_markdown IS NULL OR trim(summary_markdown) = '')
                  AND NOT EXISTS (
                    SELECT 1 FROM canonical_markdown_files s
                    WHERE s.course_key=lecture_notes.course_key AND s.kind='summary'
                  )
                )
              )
              AND NOT (
                COALESCE(recovery_kind, '') = 'summary_backfill_manual_review'
                AND (
                  summary_prompt_version IS NULL
                  OR summary_prompt_version >= ?
                )
              )
              AND (? = '' OR lecture_key = ?)
            ORDER BY
              CASE
                WHEN COALESCE(summary_prompt_version, 0) = ?
                  AND summary_requested_at IS NOT NULL
                  AND (summary_markdown IS NULL OR trim(summary_markdown) = '')
                  AND NOT EXISTS (
                    SELECT 1 FROM canonical_markdown_files s
                    WHERE s.course_key=lecture_notes.course_key AND s.kind='summary'
                  )
                THEN 0
                ELSE 1
              END,
              date ASC,
              start_time ASC,
              created_at ASC
            LIMIT 1
            "#,
        )
        .bind(since_date)
        .bind(required_summary_version)
        .bind(required_summary_version)
        .bind(only_lecture_key)
        .bind(only_lecture_key)
        .bind(required_summary_version)
        .fetch_optional(&self.pool)
        .await?;
        if let Some(row) = row {
            let key: String = row.get("lecture_key");
            self.get_lecture_notes(&key).await
        } else {
            Ok(None)
        }
    }

    pub async fn mark_lecture_notes_pending_error(
        &self,
        lecture_key: &str,
        error: &str,
    ) -> AppResult<()> {
        sqlx::query("UPDATE lecture_notes SET status='pending', last_error=?, recovery_kind=NULL, updated_at=? WHERE lecture_key=?")
            .bind(error)
            .bind(Utc::now().to_rfc3339())
            .bind(lecture_key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn mark_lecture_notes_generating(
        &self,
        lecture_key: &str,
        conversation_id: &str,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE lecture_notes SET status='generating', conversation_id=?, submit_attempt_count=submit_attempt_count+1, submitted_at=COALESCE(submitted_at, ?), last_error=NULL, recovery_kind=NULL, updated_at=? WHERE lecture_key=?",
        )
        .bind(conversation_id)
        .bind(&now)
        .bind(&now)
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        self.emit_notes_stage_event(
            lecture_key,
            "started",
            "课堂 Notes 已提交，正在等待 ChatGPT Project 结果",
        )
        .await;
        Ok(())
    }

    pub async fn mark_lecture_notes_failed(&self, lecture_key: &str, error: &str) -> AppResult<()> {
        self.mark_lecture_notes_failed_with_kind(lecture_key, error, "manual_review")
            .await
    }

    pub async fn mark_lecture_notes_failed_with_kind(
        &self,
        lecture_key: &str,
        error: &str,
        recovery_kind: &str,
    ) -> AppResult<()> {
        sqlx::query("UPDATE lecture_notes SET status='failed', last_error=?, recovery_kind=?, updated_at=? WHERE lecture_key=?")
            .bind(error)
            .bind(recovery_kind)
            .bind(Utc::now().to_rfc3339())
            .bind(lecture_key)
            .execute(&self.pool)
            .await?;
        self.emit_notes_stage_event(lecture_key, "failed", error)
            .await;
        Ok(())
    }

    pub async fn mark_lecture_notes_submission_unknown(
        &self,
        lecture_key: &str,
        error: &str,
    ) -> AppResult<()> {
        sqlx::query(
            "UPDATE lecture_notes SET status='pending', last_error=?, recovery_kind='submission_unknown', updated_at=? WHERE lecture_key=?",
        )
        .bind(error)
        .bind(Utc::now().to_rfc3339())
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn update_lecture_notes_error(
        &self,
        lecture_key: &str,
        error: &str,
    ) -> AppResult<()> {
        sqlx::query("UPDATE lecture_notes SET last_error=?, updated_at=? WHERE lecture_key=?")
            .bind(error)
            .bind(Utc::now().to_rfc3339())
            .bind(lecture_key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 持久化 Notes 外部服务查询失败次数；只对真正发起的查询计数，不把定时轮询当新 Actor 提交。
    /// 各次间隔采用指数退避，最多 4 次后需人工查看，不自动清空 conversation/job。
    pub async fn notes_transport_retry_due(&self, lecture_key: &str) -> AppResult<bool> {
        let due: Option<String> = sqlx::query_scalar(
            "SELECT notes_transport_retry_after FROM lecture_notes WHERE lecture_key=?",
        )
        .bind(lecture_key)
        .fetch_one(&self.pool)
        .await?;
        Ok(due.is_none_or(|value| value <= Utc::now().to_rfc3339()))
    }

    pub async fn clear_notes_transport_failures(&self, lecture_key: &str) -> AppResult<()> {
        sqlx::query(
            "UPDATE lecture_notes SET notes_transport_error_count=0, notes_transport_retry_after=NULL WHERE lecture_key=? AND notes_transport_error_count>0",
        )
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn record_notes_transport_failure(
        &self,
        lecture_key: &str,
        reason: &str,
        max_attempts: u32,
    ) -> AppResult<bool> {
        let count: i64 = sqlx::query_scalar(
            "UPDATE lecture_notes SET notes_transport_error_count=notes_transport_error_count+1, last_error=?, updated_at=? WHERE lecture_key=? RETURNING notes_transport_error_count",
        )
        .bind(reason)
        .bind(Utc::now().to_rfc3339())
        .bind(lecture_key)
        .fetch_one(&self.pool)
        .await?;
        if count >= i64::from(max_attempts.max(1)) {
            self.mark_lecture_notes_failed_with_kind(
                lecture_key,
                &format!(
                    "Archive 接口连续 {} 次查询失败，已停止自动轮询并等待人工核查。原Conversation/Job保留。最后错误：{}",
                    count, reason
                ),
                "manual_review",
            )
            .await?;
            return Ok(true);
        }
        let backoff_secs = 60_i64.saturating_mul(1_i64 << count.saturating_sub(1).min(6));
        let retry_after = (Utc::now() + chrono::Duration::seconds(backoff_secs)).to_rfc3339();
        sqlx::query("UPDATE lecture_notes SET notes_transport_retry_after=? WHERE lecture_key=?")
            .bind(retry_after)
            .bind(lecture_key)
            .execute(&self.pool)
            .await?;
        Ok(false)
    }

    pub async fn mark_lecture_notes_notes_ready(
        &self,
        lecture_key: &str,
        markdown: &str,
        notes_sha256: &str,
        final_ordinal: i64,
    ) -> AppResult<()> {
        sqlx::query("UPDATE lecture_notes SET status='generating', notes_title=NULL, notes_markdown=?, notes_sha256=?, notes_final_ordinal=?, title_requested_at=NULL, title_final_ordinal=NULL, summary_prompt_version=NULL, summary_requested_at=NULL, summary_markdown=NULL, summary_final_ordinal=NULL, summary_email_sent_at=NULL, summary_email_attempt_count=0, summary_email_last_error=NULL, summary_email_next_attempt_at=NULL, summary_email_message_id=NULL, last_error=NULL, recovery_kind=NULL, updated_at=? WHERE lecture_key=?")
            .bind(markdown)
            .bind(notes_sha256)
            .bind(final_ordinal)
            .bind(Utc::now().to_rfc3339())
            .bind(lecture_key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn mark_lecture_notes_title_requested(&self, lecture_key: &str) -> AppResult<()> {
        sqlx::query("UPDATE lecture_notes SET title_requested_at=?, last_error=NULL, recovery_kind=NULL, updated_at=? WHERE lecture_key=?")
            .bind(Utc::now().to_rfc3339())
            .bind(Utc::now().to_rfc3339())
            .bind(lecture_key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 标题已经通过 ClassFlow 的长度/去重校验，但还不能发布。
    ///
    /// 第三轮摘要必须继续使用同一个 ChatGPT conversation，因此这里仅把标题和
    /// canonical assistant ordinal 落盘，状态仍保持 generating。下一轮 worker 会据此
    /// 构造稳定 summary idempotency key，并且只接受这个 ordinal 之后的摘要 final。
    pub async fn mark_lecture_notes_title_ready(
        &self,
        lecture_key: &str,
        title: &str,
        title_final_ordinal: i64,
    ) -> AppResult<()> {
        sqlx::query("UPDATE lecture_notes SET status='generating', notes_title=?, title_final_ordinal=?, summary_prompt_version=NULL, summary_requested_at=NULL, summary_markdown=NULL, summary_final_ordinal=NULL, last_error=NULL, recovery_kind=NULL, updated_at=? WHERE lecture_key=?")
            .bind(title)
            .bind(title_final_ordinal)
            .bind(Utc::now().to_rfc3339())
            .bind(lecture_key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 为旧 succeeded 记录补回标题 final ordinal，但不改变其成功状态或 GitHub 信息。
    pub async fn mark_historical_summary_title_checkpoint(
        &self,
        lecture_key: &str,
        title_final_ordinal: i64,
    ) -> AppResult<()> {
        sqlx::query(
            "UPDATE lecture_notes SET title_final_ordinal=?, last_error=NULL, recovery_kind=NULL, updated_at=? WHERE lecture_key=? AND status='succeeded'",
        )
        .bind(title_final_ordinal)
        .bind(Utc::now().to_rfc3339())
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 标记某个明确版本的摘要已经进入 Archive。
    ///
    /// version 是摘要协议的一部分：以后模板升级时，旧版本记录可以被安全地重新纳入回填，
    /// 而不需要依靠时间戳或人工猜测。
    pub async fn mark_lecture_notes_summary_requested(
        &self,
        lecture_key: &str,
        summary_prompt_version: i64,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query("UPDATE lecture_notes SET summary_prompt_version=?, summary_requested_at=?, last_error=NULL, recovery_kind=NULL, updated_at=? WHERE lecture_key=?")
            .bind(summary_prompt_version)
            .bind(&now)
            .bind(&now)
            .bind(lecture_key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 在真正提交新版本摘要前，清理旧版本摘要和邮件 checkpoint。
    ///
    /// 这里刻意不触碰 Notes、标题、conversation、GitHub path/commit，也不改变 status。
    /// 因此历史 v1 → v2 只会产生一个新的 summary turn 和一封修正版邮件。
    pub async fn prepare_summary_prompt_version(
        &self,
        lecture_key: &str,
        summary_prompt_version: i64,
    ) -> AppResult<()> {
        sqlx::query(
            "UPDATE lecture_notes SET summary_prompt_version=?, summary_requested_at=NULL, summary_markdown=NULL, summary_final_ordinal=NULL, summary_email_sent_at=NULL, summary_email_attempt_count=0, summary_email_last_error=NULL, summary_email_next_attempt_at=NULL, summary_email_message_id=NULL, last_error=NULL, recovery_kind=NULL, updated_at=? WHERE lecture_key=?",
        )
        .bind(summary_prompt_version)
        .bind(Utc::now().to_rfc3339())
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 第三轮摘要已经拿到合格 canonical final 后，才允许进入 GitHub publishing。
    pub async fn mark_lecture_notes_summary_ready(
        &self,
        lecture_key: &str,
        summary_markdown: &str,
        summary_final_ordinal: i64,
    ) -> AppResult<()> {
        sqlx::query("UPDATE lecture_notes SET status='publishing', summary_markdown=?, summary_final_ordinal=?, last_error=NULL, recovery_kind=NULL, updated_at=? WHERE lecture_key=?")
            .bind(summary_markdown)
            .bind(summary_final_ordinal)
            .bind(Utc::now().to_rfc3339())
            .bind(lecture_key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 历史摘要回填完成：只补 summary checkpoint，保持原 succeeded 与既有 GitHub 发布不变。
    pub async fn mark_historical_summary_ready(
        &self,
        lecture_key: &str,
        summary_markdown: &str,
        summary_final_ordinal: i64,
    ) -> AppResult<()> {
        sqlx::query(
            "UPDATE lecture_notes SET summary_markdown=?, summary_final_ordinal=?, last_error=NULL, recovery_kind=NULL, updated_at=? WHERE lecture_key=? AND status='succeeded'",
        )
        .bind(summary_markdown)
        .bind(summary_final_ordinal)
        .bind(Utc::now().to_rfc3339())
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 历史摘要遇到永久错误时，只冻结 backfill，不把原成功 Notes 改成 failed。
    pub async fn mark_historical_summary_backfill_failed(
        &self,
        lecture_key: &str,
        summary_prompt_version: i64,
        error: &str,
    ) -> AppResult<()> {
        sqlx::query(
            "UPDATE lecture_notes SET summary_prompt_version=?, last_error=?, recovery_kind='summary_backfill_manual_review', updated_at=? WHERE lecture_key=? AND status='succeeded'",
        )
        .bind(summary_prompt_version)
        .bind(error)
        .bind(Utc::now().to_rfc3339())
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 读取已经完整发布、且摘要邮件尚未成功投递的课堂。
    ///
    /// 邮件是 Notes 主链之外的副作用，所以只扫描 status=succeeded 的记录。即使邮件服务
    /// 连续故障，GitHub 发布与课程库状态也不会回滚。达到最大尝试次数的记录通过
    /// attempt_count 条件自然退出队列，保留 last_error 供人工排查。
    pub async fn list_deliverable_summary_emails(
        &self,
        limit: usize,
        max_attempts: u32,
        required_summary_version: i64,
    ) -> AppResult<Vec<LectureNotesRecord>> {
        let rows = sqlx::query(
            r#"
            SELECT *
            FROM lecture_notes
            WHERE status='succeeded'
              AND summary_prompt_version = ?
              AND summary_markdown IS NOT NULL
              AND trim(summary_markdown) <> ''
              AND summary_email_sent_at IS NULL
              AND summary_email_attempt_count < ?
              AND (summary_email_next_attempt_at IS NULL OR summary_email_next_attempt_at <= ?)
            ORDER BY completed_at ASC, updated_at ASC
            LIMIT ?
            "#,
        )
        .bind(required_summary_version)
        .bind(max_attempts.max(1) as i64)
        .bind(Utc::now().to_rfc3339())
        .bind(limit.max(1) as i64)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(map_lecture_notes_row).collect()
    }

    pub async fn mark_summary_email_sent(
        &self,
        lecture_key: &str,
        message_id: Option<&str>,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE lecture_notes SET summary_email_sent_at=?, summary_email_message_id=?, summary_email_last_error=NULL, summary_email_next_attempt_at=NULL, updated_at=? WHERE lecture_key=?",
        )
        .bind(&now)
        .bind(message_id)
        .bind(&now)
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        // 只有邮件服务确认接受之后，才允许发出“邮件已发送”的最终通知；
        // Notes 的 succeeded 是上游阶段成功，不等于 Gmail 已收到。
        if let Ok(Some(notes)) = self.get_lecture_notes(lecture_key).await {
            let event_key = format!("email:{}:accepted", notes.lecture_key);
            let title = format!(
                "{} · {} {}-{}",
                notes.course_name, notes.date, notes.start_time, notes.end_time
            );
            let payload = serde_json::json!({
                "lecture_key": notes.lecture_key,
                "course_name": notes.course_name,
                "date": notes.date,
                "message_id": notes.summary_email_message_id,
            });
            if let Err(error) = self.enqueue_stage_event(NewStageEvent {
                event_key: &event_key,
                source_kind: "delivery",
                source_id: lecture_key,
                stage: "email",
                outcome: "sent",
                title: &title,
                message: "课堂 Notes 已发布；摘要邮件已被邮件服务接受（收件箱/垃圾邮件分类仍由 Gmail 决定）",
                payload: &payload,
            }).await {
                warn!("邮件已发送但最终通知写入失败: lecture_key={}, error={}", lecture_key, error);
            }
        }
        Ok(())
    }

    pub async fn mark_summary_email_delivery_failed(
        &self,
        lecture_key: &str,
        error: &str,
        max_attempts: u32,
    ) -> AppResult<()> {
        let row = sqlx::query(
            "SELECT summary_email_attempt_count FROM lecture_notes WHERE lecture_key=?",
        )
        .bind(lecture_key)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("Notes 任务不存在: {lecture_key}")))?;
        let next_attempt = row.get::<i64, _>("summary_email_attempt_count") + 1;
        let terminal = next_attempt >= max_attempts.max(1) as i64;
        let delay_secs = notification_retry_delay_secs(next_attempt as u32);
        let now = Utc::now();
        let next_at =
            (!terminal).then(|| (now + chrono::Duration::seconds(delay_secs as i64)).to_rfc3339());
        sqlx::query(
            "UPDATE lecture_notes SET summary_email_attempt_count=?, summary_email_last_error=?, summary_email_next_attempt_at=?, updated_at=? WHERE lecture_key=?",
        )
        .bind(next_attempt)
        .bind(error)
        .bind(next_at)
        .bind(now.to_rfc3339())
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn mark_lecture_notes_succeeded(
        &self,
        lecture_key: &str,
        github_audio_path: &str,
        github_notes_path: &str,
        github_commit_sha: Option<&str>,
    ) -> AppResult<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query("UPDATE lecture_notes SET status='succeeded', github_audio_path=?, github_notes_path=?, github_commit_sha=?, last_error=NULL, recovery_kind=NULL, completed_at=?, updated_at=? WHERE lecture_key=?")
            .bind(github_audio_path)
            .bind(github_notes_path)
            .bind(github_commit_sha)
            .bind(&now)
            .bind(&now)
            .bind(lecture_key)
            .execute(&self.pool)
            .await?;
        self.emit_notes_stage_event(lecture_key, "succeeded", "课堂 Notes 已生成并发布到 GitHub")
            .await;
        Ok(())
    }

    async fn emit_notes_stage_event(&self, lecture_key: &str, outcome: &str, message: &str) {
        let notes = match self.get_lecture_notes(lecture_key).await {
            Ok(Some(notes)) => notes,
            Ok(None) => return,
            Err(error) => {
                warn!(
                    "读取 Notes 以生成通知事件失败: lecture_key={}, error={}",
                    lecture_key, error
                );
                return;
            }
        };

        let event_key = match outcome {
            "succeeded" => format!("notes:{}:succeeded", notes.lecture_key),
            "failed" => format!(
                "notes:{}:failed:{}:{}",
                notes.lecture_key,
                notes.submit_attempt_count,
                notes.recovery_kind.as_deref().unwrap_or("unknown")
            ),
            _ => format!(
                "notes:{}:{}:{}",
                notes.lecture_key, outcome, notes.submit_attempt_count
            ),
        };
        let title = format!(
            "{} · {} {}-{}",
            notes.course_name, notes.date, notes.start_time, notes.end_time
        );
        let payload = serde_json::json!({
            "lecture_key": notes.lecture_key,
            "course_key": notes.course_key,
            "course_name": notes.course_name,
            "teacher_name": notes.teacher_name,
            "date": notes.date,
            "start_time": notes.start_time,
            "end_time": notes.end_time,
            "notes_title": notes.notes_title,
            "github_notes_path": notes.github_notes_path,
            "conversation_id": notes.conversation_id,
            "recovery_kind": notes.recovery_kind,
        });

        if let Err(error) = self
            .enqueue_stage_event(NewStageEvent {
                event_key: &event_key,
                source_kind: "notes",
                source_id: &notes.lecture_key,
                stage: "notes",
                outcome,
                title: &title,
                message,
                payload: &payload,
            })
            .await
        {
            warn!("写入 Notes 通知 outbox 失败，不影响主链: {}", error);
        }
    }

    pub async fn retry_lecture_notes(&self, lecture_key: &str) -> AppResult<()> {
        let existing = self
            .get_lecture_notes(lecture_key)
            .await?
            .ok_or_else(|| AppError::NotFound("Notes 任务不存在".to_string()))?;
        if existing.status != LectureNotesStatus::Failed {
            return Err(AppError::BadRequest(
                "只有失败的 Notes 任务才能重试".to_string(),
            ));
        }
        // Archive 旧 Job 已永久失败时，同幂等键无法重新创建 Actor 会话。
        // 先阻止用户误点普通重试；必须由人工核实并采用新的安全输入方案。
        if existing.conversation_id.is_none()
            && existing.recovery_kind.as_deref() == Some("manual_review")
            && existing.last_error.as_deref().is_some_and(|reason| {
                reason.contains("HTTP 413")
                    || reason.contains("input_too_large")
                    || reason.contains("Archive submission 终止")
            })
        {
            return Err(AppError::BadRequest(
                "Archive 已有永久失败的旧提交，沿用幂等键无法创建新会话。必须先核查原Job，再以附件或其他受控输入方式恢复；禁止盲目重发。".to_string(),
            ));
        }
        sqlx::query(
            if existing.notes_markdown.as_deref().is_some_and(|value| !value.trim().is_empty())
                && existing.conversation_id.as_deref().is_some_and(|value| !value.trim().is_empty())
            {
                "UPDATE lecture_notes SET status='generating', notes_title=NULL, title_requested_at=NULL, title_final_ordinal=NULL, summary_prompt_version=NULL, summary_requested_at=NULL, summary_markdown=NULL, summary_final_ordinal=NULL, summary_email_sent_at=NULL, summary_email_attempt_count=0, summary_email_last_error=NULL, summary_email_next_attempt_at=NULL, summary_email_message_id=NULL, last_error=NULL, recovery_kind=NULL, completed_at=NULL, updated_at=? WHERE lecture_key=?"
            } else {
                "UPDATE lecture_notes SET status='pending', conversation_id=NULL, notes_title=NULL, notes_markdown=NULL, notes_sha256=NULL, notes_final_ordinal=NULL, title_requested_at=NULL, title_final_ordinal=NULL, summary_prompt_version=NULL, summary_requested_at=NULL, summary_markdown=NULL, summary_final_ordinal=NULL, summary_email_sent_at=NULL, summary_email_attempt_count=0, summary_email_last_error=NULL, summary_email_next_attempt_at=NULL, summary_email_message_id=NULL, github_audio_path=NULL, github_notes_path=NULL, github_commit_sha=NULL, last_error=NULL, recovery_kind=NULL, submitted_at=NULL, completed_at=NULL, updated_at=? WHERE lecture_key=?"
            },
        )
        .bind(Utc::now().to_rfc3339())
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn prepare_lecture_notes_safe_resubmit(&self, lecture_key: &str) -> AppResult<()> {
        let existing = self
            .get_lecture_notes(lecture_key)
            .await?
            .ok_or_else(|| AppError::NotFound("Notes 任务不存在".to_string()))?;
        if existing.recovery_kind.as_deref() != Some("safe_resubmit") {
            return Err(AppError::BadRequest(
                "当前失败没有被证明为“明确未提交”，禁止直接重建 conversation".to_string(),
            ));
        }
        sqlx::query(
            "UPDATE lecture_notes SET status='pending', conversation_id=NULL, notes_title=NULL, notes_markdown=NULL, notes_sha256=NULL, notes_final_ordinal=NULL, title_requested_at=NULL, title_final_ordinal=NULL, summary_prompt_version=NULL, summary_requested_at=NULL, summary_markdown=NULL, summary_final_ordinal=NULL, summary_email_sent_at=NULL, summary_email_attempt_count=0, summary_email_last_error=NULL, summary_email_next_attempt_at=NULL, summary_email_message_id=NULL, github_audio_path=NULL, github_notes_path=NULL, github_commit_sha=NULL, last_error=NULL, recovery_kind=NULL, submitted_at=NULL, completed_at=NULL, updated_at=? WHERE lecture_key=?",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn force_lecture_notes_resubmit_after_review(
        &self,
        lecture_key: &str,
    ) -> AppResult<()> {
        let existing = self
            .get_lecture_notes(lecture_key)
            .await?
            .ok_or_else(|| AppError::NotFound("Notes 任务不存在".to_string()))?;
        if existing.recovery_kind.as_deref() != Some("submission_unknown") {
            return Err(AppError::BadRequest(
                "只有“提交结果未知”的任务允许人工确认后强制重建 conversation".to_string(),
            ));
        }
        sqlx::query(
            "UPDATE lecture_notes SET status='pending', conversation_id=NULL, last_error=NULL, recovery_kind=NULL, submitted_at=NULL, completed_at=NULL, updated_at=? WHERE lecture_key=?",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn resume_lecture_notes_existing_conversation(
        &self,
        lecture_key: &str,
    ) -> AppResult<()> {
        let existing = self
            .get_lecture_notes(lecture_key)
            .await?
            .ok_or_else(|| AppError::NotFound("Notes 任务不存在".to_string()))?;
        if existing
            .conversation_id
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
        {
            return Err(AppError::BadRequest(
                "当前任务没有已知 conversation_id，不能从已有会话继续".to_string(),
            ));
        }
        sqlx::query(
            "UPDATE lecture_notes SET status='generating', last_error=NULL, recovery_kind=NULL, completed_at=NULL, updated_at=? WHERE lecture_key=?",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(lecture_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

/// ClassFlow 手机通知只保留高信号结果，避免“每个内部 stage 都 push 一次”造成通知轰炸。
pub(crate) fn should_notify_stage_event(source_kind: &str, stage: &str, outcome: &str) -> bool {
    if outcome == "failed" {
        return true;
    }
    if source_kind == "schedule" && stage == "coverage" && outcome == "warning" {
        return true;
    }
    if source_kind == "delivery" && stage == "email" && outcome == "sent" {
        return true;
    }
    // Notes succeeded 是中间阶段，最终成功只能在后续 email/sent 才通知。
    // 不再让用户把“笔记已发布”误当“Gmail 邮件已送达”。
    let _ = (source_kind, stage);
    false
}

fn validate_intake_item(item: &crate::models::IntakeItem) -> AppResult<()> {
    for (label, value) in [
        ("new_id", &item.new_id),
        ("page_url", &item.page_url),
        ("mp4_url", &item.mp4_url),
        ("course_name", &item.course_name),
        ("teacher_name", &item.teacher_name),
        ("date", &item.date),
        ("start_time", &item.start_time),
        ("end_time", &item.end_time),
        ("raw_title", &item.raw_title),
    ] {
        if value.trim().is_empty() {
            return Err(AppError::BadRequest(format!("{label} 不能为空")));
        }
    }
    Ok(())
}

fn map_stage_event_row(row: &sqlx::sqlite::SqliteRow) -> AppResult<StageEventRecord> {
    let payload_raw: String = row.get("payload_json");
    Ok(StageEventRecord {
        id: row.get("id"),
        event_key: row.get("event_key"),
        source_kind: row.get("source_kind"),
        source_id: row.get("source_id"),
        stage: row.get("stage"),
        outcome: row.get("outcome"),
        title: row.get("title"),
        message: row.get("message"),
        payload: serde_json::from_str(&payload_raw).unwrap_or(serde_json::Value::Null),
        delivery_status: row.get("delivery_status"),
        attempt_count: row.get("attempt_count"),
        last_error: row.get("last_error"),
        next_attempt_at: parse_optional_datetime(row.get::<Option<String>, _>("next_attempt_at"))?,
        sent_at: parse_optional_datetime(row.get::<Option<String>, _>("sent_at"))?,
        created_at: parse_datetime(row.get::<String, _>("created_at"))?,
        updated_at: parse_datetime(row.get::<String, _>("updated_at"))?,
    })
}

/// 通知重试采用 30s, 60s, 120s...，最高 1 小时。
pub(crate) fn notification_retry_delay_secs(attempt_count: u32) -> u64 {
    let exponent = attempt_count.saturating_sub(1).min(7);
    (30_u64.saturating_mul(1_u64 << exponent)).min(3600)
}

fn parse_status(value: &str) -> AppResult<TaskStatus> {
    match value {
        "pending" => Ok(TaskStatus::Pending),
        "running" => Ok(TaskStatus::Running),
        "succeeded" => Ok(TaskStatus::Succeeded),
        "failed" => Ok(TaskStatus::Failed),
        other => Err(AppError::Internal(format!("未知任务状态: {other}"))),
    }
}

fn parse_stage(value: &str) -> AppResult<TaskStage> {
    match value {
        "queued" => Ok(TaskStage::Queued),
        "downloading" => Ok(TaskStage::Downloading),
        "extracting_audio" => Ok(TaskStage::ExtractingAudio),
        "waiting_remote_asr" => Ok(TaskStage::WaitingRemoteAsr),
        "uploading_audio" => Ok(TaskStage::UploadingAudio),
        "remote_asr_queued" => Ok(TaskStage::RemoteAsrQueued),
        "transcribing" => Ok(TaskStage::Transcribing),
        "retry_waiting" => Ok(TaskStage::RetryWaiting),
        "storing_artifacts" => Ok(TaskStage::StoringArtifacts),
        "merging_course" => Ok(TaskStage::MergingCourse),
        "cleanup" => Ok(TaskStage::Cleanup),
        "done" => Ok(TaskStage::Done),
        other => Err(AppError::Internal(format!("未知任务阶段: {other}"))),
    }
}

fn parse_datetime(value: String) -> AppResult<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&value)
        .map(|date| date.with_timezone(&Utc))
        .map_err(|error| AppError::Internal(format!("日期时间解析失败: {error}, value={value}")))
}

fn parse_optional_datetime(value: Option<String>) -> AppResult<Option<DateTime<Utc>>> {
    value.map(parse_datetime).transpose()
}

fn row_has_column(row: &sqlx::sqlite::SqliteRow, column_name: &str) -> bool {
    row.columns()
        .iter()
        .any(|column| column.name() == column_name)
}

fn try_get_optional_string(
    row: &sqlx::sqlite::SqliteRow,
    column_name: &str,
) -> AppResult<Option<String>> {
    if !row_has_column(row, column_name) {
        return Ok(None);
    }
    row.try_get::<Option<String>, _>(column_name)
        .map_err(AppError::from)
}

fn try_get_optional_i64(
    row: &sqlx::sqlite::SqliteRow,
    column_name: &str,
) -> AppResult<Option<i64>> {
    if !row_has_column(row, column_name) {
        return Ok(None);
    }
    row.try_get::<Option<i64>, _>(column_name)
        .map_err(AppError::from)
}

fn try_get_optional_f64(
    row: &sqlx::sqlite::SqliteRow,
    column_name: &str,
) -> AppResult<Option<f64>> {
    if !row_has_column(row, column_name) {
        return Ok(None);
    }
    row.try_get::<Option<f64>, _>(column_name)
        .map_err(AppError::from)
}

fn map_task_row(row: &sqlx::sqlite::SqliteRow) -> AppResult<TaskRecord> {
    Ok(TaskRecord {
        id: row.get("id"),
        batch_id: row.get("batch_id"),
        segment_key: row.get("segment_key"),
        source: row.get("source"),
        status: parse_status(row.get::<String, _>("status").as_str())?,
        stage: parse_stage(row.get::<String, _>("stage").as_str())?,
        semester: row.get("semester"),
        course_key: row.get("course_key"),
        course_name: row.get("course_name"),
        teacher_name: row.get("teacher_name"),
        date: row.get("date"),
        start_time: row.get("start_time"),
        end_time: row.get("end_time"),
        page_url: row.get("page_url"),
        mp4_url: row.get("mp4_url"),
        new_id: row.get("new_id"),
        raw_title: row.get("raw_title"),
        attempt_count: row.get("attempt_count"),
        last_error: row.get("last_error"),
        uploaded_source_url: row.get("uploaded_source_url"),
        uploaded_source_url_saved_at: parse_optional_datetime(try_get_optional_string(
            row,
            "uploaded_source_url_saved_at",
        )?)?,
        dashscope_task_id: try_get_optional_string(row, "dashscope_task_id")?,
        dashscope_task_id_saved_at: parse_optional_datetime(try_get_optional_string(
            row,
            "dashscope_task_id_saved_at",
        )?)?,
        remote_capswriter_job_id: try_get_optional_string(row, "remote_capswriter_job_id")?,
        remote_capswriter_job_id_saved_at: parse_optional_datetime(try_get_optional_string(
            row,
            "remote_capswriter_job_id_saved_at",
        )?)?,
        segment_markdown_path: row.get("segment_markdown_path"),
        segment_json_path: row.get("segment_json_path"),
        course_manifest_path: row.get("course_manifest_path"),
        merged_markdown_path: row.get("merged_markdown_path"),
        transcript_text: row.get("transcript_text"),
        transcript_json: row
            .get::<Option<String>, _>("transcript_json")
            .and_then(|value| serde_json::from_str(&value).ok()),
        progress_percent: try_get_optional_f64(row, "progress_percent")?,
        transferred_bytes: try_get_optional_i64(row, "transferred_bytes")?,
        total_bytes: try_get_optional_i64(row, "total_bytes")?,
        rate_bytes_per_sec: try_get_optional_i64(row, "rate_bytes_per_sec")?,
        eta_seconds: try_get_optional_i64(row, "eta_seconds")?,
        started_at: parse_optional_datetime(row.get("started_at"))?,
        completed_at: parse_optional_datetime(row.get("completed_at"))?,
        created_at: parse_datetime(row.get("created_at"))?,
        updated_at: parse_datetime(row.get("updated_at"))?,
    })
}

fn map_lecture_notes_row(row: &sqlx::sqlite::SqliteRow) -> AppResult<LectureNotesRecord> {
    Ok(LectureNotesRecord {
        lecture_key: row.get("lecture_key"),
        course_key: row.get("course_key"),
        semester: row.get("semester"),
        course_name: row.get("course_name"),
        teacher_name: row.get("teacher_name"),
        date: row.get("date"),
        start_time: row.get("start_time"),
        end_time: row.get("end_time"),
        sequence_no: row.get("sequence_no"),
        status: row
            .get::<String, _>("status")
            .parse::<LectureNotesStatus>()
            .map_err(AppError::Internal)?,
        transcript_sha256: row.get("transcript_sha256"),
        conversation_id: row.get("conversation_id"),
        notes_title: row.get("notes_title"),
        notes_markdown: row.get("notes_markdown"),
        notes_sha256: row.get("notes_sha256"),
        notes_final_ordinal: row.get("notes_final_ordinal"),
        title_requested_at: row.get("title_requested_at"),
        title_final_ordinal: row.get("title_final_ordinal"),
        summary_prompt_version: row.get("summary_prompt_version"),
        summary_requested_at: row.get("summary_requested_at"),
        summary_markdown: row.get("summary_markdown"),
        summary_final_ordinal: row.get("summary_final_ordinal"),
        summary_email_sent_at: row.get("summary_email_sent_at"),
        summary_email_attempt_count: row.get("summary_email_attempt_count"),
        summary_email_last_error: row.get("summary_email_last_error"),
        summary_email_next_attempt_at: row.get("summary_email_next_attempt_at"),
        summary_email_message_id: row.get("summary_email_message_id"),
        github_audio_path: row.get("github_audio_path"),
        github_notes_path: row.get("github_notes_path"),
        github_commit_sha: row.get("github_commit_sha"),
        last_error: row.get("last_error"),
        recovery_kind: row.get("recovery_kind"),
        submit_attempt_count: row.get("submit_attempt_count"),
        submitted_at: row.get("submitted_at"),
        completed_at: row.get("completed_at"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

fn summarize_course(tasks: &[TaskRecord]) -> AppResult<CourseSummaryResponse> {
    let first = tasks
        .first()
        .ok_or_else(|| AppError::Internal("课程聚合时没有任务".to_string()))?;

    let successful_segment_count = tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Succeeded)
        .count();
    let has_failed_segment = tasks.iter().any(|task| task.status == TaskStatus::Failed);
    let updated_at = tasks
        .iter()
        .map(|task| task.updated_at)
        .max()
        .unwrap_or(first.updated_at);

    Ok(CourseSummaryResponse {
        course_key: first.course_key.clone(),
        semester: first.semester.clone(),
        course_name: first.course_name.clone(),
        teacher_name: first.teacher_name.clone(),
        date: first.date.clone(),
        received_segment_count: tasks.len(),
        successful_segment_count,
        has_failed_segment,
        merged_markdown_path: tasks
            .iter()
            .find_map(|task| task.merged_markdown_path.clone()),
        manifest_path: tasks
            .iter()
            .find_map(|task| task.course_manifest_path.clone()),
        updated_at,
    })
}

#[cfg(test)]
mod tests {
    use crate::models::{IntakeBatchRequest, IntakeItem};

    use super::*;

    async fn repo() -> Repository {
        Repository::connect("sqlite::memory:")
            .await
            .expect("内存数据库应该创建成功")
    }

    #[tokio::test]
    async fn canonical_notes_survive_sqlite_body_compaction_and_verify_sha256() {
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().expect("独立文件沙盒");
        let root = dir.path().join("artifacts");
        tokio::fs::create_dir_all(root.join("semester/course/day/merged"))
            .await
            .expect("建立Markdown目录");
        let repo = repo().await.with_canonical_root(root.clone());
        let notes = "# 测试课堂笔记\n手写和ASR汇总";
        let summary = "# 课后摘要\n考试重点";
        let p1 = "semester/course/day/merged/notes.md";
        let p2 = "semester/course/day/merged/summary.md";
        tokio::fs::write(root.join(p1), notes)
            .await
            .expect("Notes入库");
        tokio::fs::write(root.join(p2), summary)
            .await
            .expect("摘要入库");
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO lecture_notes
             (lecture_key,course_key,semester,course_name,teacher_name,date,
              start_time,end_time,sequence_no,status,transcript_sha256,
              created_at,updated_at,notes_markdown,summary_markdown)
             VALUES('lecture1','course1','semester','课程','教师','2026-12-04',
                    '08:00','10:45',1,'succeeded','asr-sha',?,?,NULL,NULL)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&repo.pool)
        .await
        .expect("创建只有索引无正文的成功Notes");
        for (kind, path, body) in [("notes", p1, notes), ("summary", p2, summary)] {
            sqlx::query(
                "INSERT INTO canonical_markdown_files(course_key,kind,artifact_path,sha256)
                 VALUES('course1',?,?,?)",
            )
            .bind(kind)
            .bind(path)
            .bind(hex::encode(Sha256::digest(body.as_bytes())))
            .execute(&repo.pool)
            .await
            .expect("登记真实文件哈希");
        }
        let restored = repo
            .get_lecture_notes("lecture1")
            .await
            .expect("API仍可恢复Notes")
            .expect("笔记存在");
        assert_eq!(restored.notes_markdown.as_deref(), Some(notes));
        assert_eq!(restored.summary_markdown.as_deref(), Some(summary));

        tokio::fs::write(root.join(p2), "损坏的摘要")
            .await
            .expect("模拟文件损坏");
        assert!(
            repo.get_lecture_notes("lecture1").await.is_err(),
            "文件哈希不匹配必须报错，绝不能静默发送损坏的课后摘要"
        );
    }

    #[tokio::test]
    async fn push_subscription_rotates_in_single_sqlite_slot() {
        let repo = repo().await;
        let first = repo
            .upsert_push_subscription("https://web.push.apple.com/a", "p256dh-a", "auth-a", None)
            .await
            .expect("注册第一个 iPhone 订阅");
        assert_eq!(first["subscriptionCount"], 1);
        let second = repo
            .upsert_push_subscription("https://web.push.apple.com/b", "p256dh-b", "auth-b", None)
            .await
            .expect("iOS 更换订阅后自动覆盖，而不是新建 D1 记录");
        assert_eq!(second["subscriptionCount"], 1);
        let current = repo
            .get_push_subscription()
            .await
            .expect("读取")
            .expect("存在");
        assert_eq!(current["endpoint"], "https://web.push.apple.com/b");
        assert_eq!(current["keys"]["p256dh"], "p256dh-b");
        assert!(
            !repo
                .delete_push_subscription("https://web.push.apple.com/a")
                .await
                .unwrap()
        );
        assert!(
            repo.delete_push_subscription("https://web.push.apple.com/b")
                .await
                .unwrap()
        );
        assert!(repo.get_push_subscription().await.unwrap().is_none());
        assert!(
            repo.upsert_push_subscription("http://not-secure", "key", "auth", None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn notes_remote_errors_stop_after_four_and_keep_original_conversation() {
        let repo = repo().await;
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO lecture_notes (lecture_key,course_key,semester,course_name,teacher_name,date,start_time,end_time,sequence_no,status,transcript_sha256,conversation_id,notes_markdown,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?,?,'generating',?,?,?,?,?)",
        )
        .bind("unit-notes-retry")
        .bind("unit-course")
        .bind("2026-2027-1")
        .bind("呼吸系统")
        .bind("老师")
        .bind("2026-10-28")
        .bind("13:30")
        .bind("16:15")
        .bind(1_i64)
        .bind("transcript-sha")
        .bind("existing-chatgpt-conversation")
        .bind("既有 Notes 正文不能丢失")
        .bind(&now)
        .bind(&now)
        .execute(repo.pool())
        .await
        .expect("应能创建现有生成任务");
        for attempt in 1..=3 {
            assert!(
                !repo
                    .record_notes_transport_failure("unit-notes-retry", "模拟Archive 502", 4,)
                    .await
                    .unwrap()
            );
            assert!(
                !repo
                    .notes_transport_retry_due("unit-notes-retry")
                    .await
                    .unwrap()
            );
            let count: i64 = sqlx::query_scalar(
                "SELECT notes_transport_error_count FROM lecture_notes WHERE lecture_key='unit-notes-retry'",
            ).fetch_one(repo.pool()).await.unwrap();
            assert_eq!(count, attempt);
        }
        assert!(
            repo.record_notes_transport_failure("unit-notes-retry", "模拟Archive 502", 4,)
                .await
                .unwrap()
        );
        let saved = repo
            .get_lecture_notes("unit-notes-retry")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.status, LectureNotesStatus::Failed);
        assert_eq!(saved.recovery_kind.as_deref(), Some("manual_review"));
        assert_eq!(
            saved.conversation_id.as_deref(),
            Some("existing-chatgpt-conversation")
        );
        assert_eq!(
            saved.notes_markdown.as_deref(),
            Some("既有 Notes 正文不能丢失")
        );
        // 同一个已失败的Archive幂等key不能因用户误按重试而无限返回413。
        sqlx::query(
            "UPDATE lecture_notes SET conversation_id=NULL, status='failed', last_error='Archive submission 终止: HTTP 413', recovery_kind='manual_review' WHERE lecture_key='unit-notes-retry'"
        )
        .execute(repo.pool())
        .await.unwrap();
        let rejected = repo.retry_lecture_notes("unit-notes-retry").await;
        assert!(matches!(rejected, Err(AppError::BadRequest(_))));
        let record = repo
            .get_lecture_notes("unit-notes-retry")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.status, LectureNotesStatus::Failed);
        assert_eq!(
            record.last_error.as_deref(),
            Some("Archive submission 终止: HTTP 413")
        );
    }

    fn demo_request() -> IntakeBatchRequest {
        IntakeBatchRequest {
            semester: None,
            source: "userscript".into(),
            items: vec![IntakeItem {
                new_id: "123".into(),
                page_url: "https://example.test/page".into(),
                mp4_url: "https://example.test/video.mp4".into(),
                course_name: "病理学".into(),
                teacher_name: "王老师".into(),
                date: "2026-03-20".into(),
                start_time: "08:00".into(),
                end_time: "08:45".into(),
                raw_title: "病理学 王老师".into(),
            }],
        }
    }

    #[tokio::test]
    async fn should_create_batch_and_task() {
        let repo = repo().await;
        let response = repo
            .create_batch_with_tasks(&demo_request(), "2025-2026-2")
            .await
            .expect("写入任务应该成功");

        assert_eq!(response.accepted_count, 1);
        let tasks = repo
            .list_tasks(&TaskListQuery {
                status: None,
                date: None,
                course_name: None,
            })
            .await
            .expect("查询任务应该成功");
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].status, TaskStatus::Pending);
    }

    #[tokio::test]
    async fn task_overview_should_skip_transcript_blobs_but_full_query_keeps_them() {
        let repo = repo().await;
        let response = repo
            .create_batch_with_tasks(&demo_request(), "2025-2026-2")
            .await
            .expect("写入任务应该成功");
        let task_id = &response.task_ids[0];
        let transcript_json = serde_json::json!({
            "text": "large transcript payload",
            "tokens": ["a", "b", "c"]
        });

        sqlx::query("UPDATE tasks SET transcript_text = ?, transcript_json = ? WHERE id = ?")
            .bind("完整课堂转写正文")
            .bind(transcript_json.to_string())
            .bind(task_id)
            .execute(&repo.pool)
            .await
            .expect("应能写入 transcript 测试数据");

        let query = TaskListQuery {
            status: None,
            date: None,
            course_name: None,
        };
        let overview = repo
            .list_task_overviews(&query)
            .await
            .expect("轻量任务概览查询应该成功");
        assert_eq!(overview.len(), 1);
        assert_eq!(overview[0].id, *task_id);
        assert!(overview[0].transcript_text.is_none());
        assert!(overview[0].transcript_json.is_none());

        let full = repo.list_tasks(&query).await.expect("完整任务查询应该成功");
        assert_eq!(full[0].transcript_text.as_deref(), Some("完整课堂转写正文"));
        assert_eq!(full[0].transcript_json.as_ref(), Some(&transcript_json));
    }

    #[tokio::test]
    async fn should_deduplicate_duplicate_segment() {
        let repo = repo().await;
        let request = demo_request();

        let first = repo
            .create_batch_with_tasks(&request, "2025-2026-2")
            .await
            .expect("第一次写入成功");
        let second = repo
            .create_batch_with_tasks(&request, "2025-2026-2")
            .await
            .expect("第二次写入也应该返回成功响应");

        assert_eq!(first.accepted_count, 1);
        assert_eq!(second.accepted_count, 0);
    }

    #[tokio::test]
    async fn should_deduplicate_legacy_segment_key_by_new_id() {
        let repo = repo().await;
        let request = demo_request();

        let first = repo
            .create_batch_with_tasks(&request, "2025-2026-2")
            .await
            .expect("首次写入应成功");
        assert_eq!(first.accepted_count, 1);

        // 模拟升级前已经落库的旧记录：其 segment_key 来自旧的时间字符串算法，
        // 因而故意与当前规范化算法生成的 key 不同。
        sqlx::query("UPDATE tasks SET segment_key = ? WHERE id = ?")
            .bind("legacy-pre-time-normalization-key")
            .bind(&first.task_ids[0])
            .execute(&repo.pool)
            .await
            .expect("应能构造旧版 segment_key 场景");

        let mut legacy_equivalent = request.items[0].clone();
        legacy_equivalent.start_time = "08:00:00".into();
        legacy_equivalent.end_time = "08:45:00".into();

        let missing = repo
            .filter_missing_intake_items(&[legacy_equivalent.clone()], "2025-2026-2")
            .await
            .expect("Collector 去重检查应成功");
        assert!(missing.is_empty());

        let replay = IntakeBatchRequest {
            semester: None,
            source: "smartclass".into(),
            items: vec![legacy_equivalent],
        };
        let second = repo
            .create_batch_with_tasks(&replay, "2025-2026-2")
            .await
            .expect("旧记录兼容去重应正常返回");
        assert_eq!(second.accepted_count, 0);
    }

    #[tokio::test]
    async fn should_resequence_course_notes_when_historical_job_arrives_late() {
        let repo = repo().await;
        let now = Utc::now().to_rfc3339();

        // 先模拟三堂 10 月课程已经按“发现顺序”生成并发布，
        // 其中老师变化曾导致序号重复；随后 9 月历史课才进入 backfill。
        for (lecture_key, teacher, date, sequence_no, status) in [
            ("late-1008", "王老师", "2026-10-08", 1_i64, "succeeded"),
            ("late-1009", "张老师", "2026-10-09", 2_i64, "succeeded"),
            ("late-1010", "张老师", "2026-10-10", 1_i64, "succeeded"),
            ("history-0930", "王老师", "2026-09-30", 2_i64, "pending"),
        ] {
            sqlx::query(
                r#"
                INSERT INTO lecture_notes(
                    lecture_key, course_key, semester, course_name, teacher_name, date,
                    start_time, end_time, sequence_no, status, transcript_sha256,
                    created_at, updated_at
                ) VALUES(?, ?, ?, ?, ?, ?, '13:30', '16:15', ?, ?, 'hash', ?, ?)
                "#,
            )
            .bind(lecture_key)
            .bind(format!("course-{lecture_key}"))
            .bind("2026-2027-1")
            .bind("泌尿生殖系统")
            .bind(teacher)
            .bind(date)
            .bind(sequence_no)
            .bind(status)
            .bind(&now)
            .bind(&now)
            .execute(&repo.pool)
            .await
            .expect("应能写入模拟 Notes 记录");
        }

        repo.resequence_lecture_notes_for_course("2026-2027-1", "泌尿生殖系统")
            .await
            .expect("历史课补入后应能按课程重新编号");

        let rows =
            sqlx::query("SELECT date, sequence_no, status FROM lecture_notes ORDER BY date ASC")
                .fetch_all(&repo.pool)
                .await
                .expect("应能读取重排结果");

        let actual = rows
            .iter()
            .map(|row| {
                (
                    row.get::<String, _>("date"),
                    row.get::<i64, _>("sequence_no"),
                    row.get::<String, _>("status"),
                )
            })
            .collect::<Vec<_>>();

        assert_eq!(
            actual,
            vec![
                ("2026-09-30".into(), 1, "pending".into()),
                ("2026-10-08".into(), 2, "publishing".into()),
                ("2026-10-09".into(), 3, "publishing".into()),
                ("2026-10-10".into(), 4, "publishing".into()),
            ]
        );
    }

    #[tokio::test]
    async fn historical_summary_backfill_should_preserve_succeeded_publish_state() {
        let repo = repo().await;
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO lecture_notes(
                lecture_key, course_key, semester, course_name, teacher_name, date,
                start_time, end_time, sequence_no, status, transcript_sha256,
                conversation_id, notes_title, notes_markdown, notes_final_ordinal,
                summary_prompt_version, summary_requested_at, summary_markdown,
                summary_final_ordinal, summary_email_sent_at, summary_email_message_id,
                github_audio_path, github_notes_path, github_commit_sha,
                completed_at, created_at, updated_at
            ) VALUES(
                'history-summary', 'course-history-summary', '2026-2027-1', '医学人口学', '韩钰',
                '2026-10-14', '18:00', '19:40', 4, 'succeeded', 'hash',
                'cid-history', '生育水平与影响因素', '# notes', 28,
                1, '2026-10-14T00:00:00Z', '## 本堂讲了什么
旧版摘要',
                34, '2026-10-14T00:01:00Z', '<old-mail@example.com>',
                'audio.md', 'notes.md', 'commit-before',
                ?, ?, ?
            )
            "#,
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&repo.pool)
        .await
        .expect("应能写入历史 succeeded Notes");

        // 即便 v1 已经有摘要且发过邮件，只要 required version 升到 2，就必须重新入选。
        let candidate = repo
            .get_historical_summary_backfill_candidate("2026-09-01", "history-summary", 2)
            .await
            .expect("应能查询历史摘要候选")
            .expect("旧版本摘要应重新成为候选");
        assert_eq!(candidate.lecture_key, "history-summary");
        assert_eq!(candidate.summary_prompt_version, Some(1));

        repo.prepare_summary_prompt_version("history-summary", 2)
            .await
            .expect("版本升级应能清空旧摘要和旧邮件 checkpoint");
        let prepared = repo
            .get_lecture_notes("history-summary")
            .await
            .expect("应能读取准备后的 Notes")
            .expect("历史 Notes 应存在");
        assert_eq!(prepared.status, LectureNotesStatus::Succeeded);
        assert_eq!(prepared.summary_prompt_version, Some(2));
        assert!(prepared.summary_requested_at.is_none());
        assert!(prepared.summary_markdown.is_none());
        assert!(prepared.summary_email_sent_at.is_none());
        assert!(prepared.summary_email_message_id.is_none());
        assert_eq!(prepared.github_commit_sha.as_deref(), Some("commit-before"));

        repo.mark_historical_summary_title_checkpoint("history-summary", 31)
            .await
            .expect("应能补标题 ordinal");
        repo.mark_lecture_notes_summary_requested("history-summary", 2)
            .await
            .expect("应能记录 v2 摘要已请求");
        repo.mark_historical_summary_ready(
            "history-summary",
            "## 通知与待办\n小测\n\n## 本堂讲了什么\n摘要",
            38,
        )
        .await
        .expect("应能补 v2 摘要且保持 succeeded");

        let saved = repo
            .get_lecture_notes("history-summary")
            .await
            .expect("应能读取历史 Notes")
            .expect("历史 Notes 应存在");
        assert_eq!(saved.status, LectureNotesStatus::Succeeded);
        assert_eq!(saved.title_final_ordinal, Some(31));
        assert_eq!(saved.summary_prompt_version, Some(2));
        assert_eq!(saved.summary_final_ordinal, Some(38));
        assert_eq!(
            saved.summary_markdown.as_deref(),
            Some("## 通知与待办\n小测\n\n## 本堂讲了什么\n摘要")
        );
        assert_eq!(saved.github_commit_sha.as_deref(), Some("commit-before"));
        assert_eq!(saved.github_notes_path.as_deref(), Some("notes.md"));

        let no_longer_candidate = repo
            .get_historical_summary_backfill_candidate("2026-09-01", "history-summary", 2)
            .await
            .expect("补完 v2 摘要后候选查询仍应成功");
        assert!(no_longer_candidate.is_none());
    }

    #[tokio::test]
    async fn historical_summary_manual_review_should_not_block_later_candidates() {
        let repo = repo().await;
        let now = Utc::now().to_rfc3339();
        for (lecture_key, date, course_name) in [
            ("blocked-summary", "2026-09-15", "医学统计学"),
            ("next-summary", "2026-09-15", "流行病学"),
        ] {
            sqlx::query(
                r#"
                INSERT INTO lecture_notes(
                    lecture_key, course_key, semester, course_name, teacher_name, date,
                    start_time, end_time, sequence_no, status, transcript_sha256,
                    conversation_id, notes_title, notes_markdown, notes_final_ordinal,
                    created_at, updated_at
                ) VALUES(?, ?, '2026-2027-1', ?, '老师', ?, '13:30', '15:10', 1,
                    'succeeded', 'hash', ?, '标题', '# notes', 20, ?, ?)
                "#,
            )
            .bind(lecture_key)
            .bind(format!("course-{lecture_key}"))
            .bind(course_name)
            .bind(date)
            .bind(format!("cid-{lecture_key}"))
            .bind(&now)
            .bind(&now)
            .execute(&repo.pool)
            .await
            .expect("应能写入历史摘要候选");
        }

        repo.mark_historical_summary_backfill_failed("blocked-summary", 2, "模拟当前版本永久失败")
            .await
            .expect("应能标记当前版本人工复核");

        let blocked = repo
            .get_lecture_notes("blocked-summary")
            .await
            .expect("应能读取 blocked 记录")
            .expect("blocked 记录应存在");
        assert_eq!(blocked.summary_prompt_version, Some(2));
        assert_eq!(
            blocked.recovery_kind.as_deref(),
            Some("summary_backfill_manual_review")
        );

        let candidate = repo
            .get_historical_summary_backfill_candidate("2026-09-01", "", 2)
            .await
            .expect("候选查询应成功")
            .expect("后续候选不应被人工复核记录阻塞");
        assert_eq!(candidate.lecture_key, "next-summary");
    }

    #[tokio::test]
    async fn should_retry_failed_task() {
        let repo = repo().await;
        let response = repo
            .create_batch_with_tasks(&demo_request(), "2025-2026-2")
            .await
            .expect("写入成功");
        let task_id = &response.task_ids[0];

        // 旧校园网多次502/524造成 attempt_count 达到上限后，迁回Windows人工重试
        // 必须开启一个新的尝试周期，否则本地CapsWriter请求会被旧计数立即拦截。
        repo.mark_task_running(task_id, TaskStage::UploadingAudio)
            .await
            .expect("应能模拟旧线路已尝试一次");
        repo.mark_task_failed(task_id, TaskStage::Transcribing, "模拟失败")
            .await
            .expect("应能标记失败");
        repo.retry_task(task_id).await.expect("应能重试");

        let task = repo.get_task(task_id).await.expect("任务应存在");
        assert_eq!(task.status, TaskStatus::Pending);
        assert_eq!(task.stage, TaskStage::Queued);
        assert!(task.last_error.is_none());
        assert_eq!(task.attempt_count, 0, "人工重试必须清零旧历史尝试次数");
    }

    #[tokio::test]
    async fn should_normalize_interrupted_running_task_before_startup_recovery() {
        let repo = repo().await;
        let response = repo
            .create_batch_with_tasks(&demo_request(), "2025-2026-2")
            .await
            .expect("写入成功");
        let task_id = &response.task_ids[0];

        repo.mark_task_running(task_id, TaskStage::Downloading)
            .await
            .expect("应能模拟运行中的下载任务");
        repo.update_task_transfer_progress(
            task_id,
            TaskStage::Downloading,
            TaskTransferUpdate {
                progress_percent: Some(42.0),
                transferred_bytes: Some(42_000),
                total_bytes: Some(100_000),
                rate_bytes_per_sec: Some(256_000),
                eta_seconds: Some(1),
            },
        )
        .await
        .expect("应能写入模拟下载进度");

        let normalized = repo
            .normalize_interrupted_running_tasks()
            .await
            .expect("启动恢复归一化应成功");
        assert_eq!(normalized, 1);

        let task = repo.get_task(task_id).await.expect("任务应存在");
        assert_eq!(task.status, TaskStatus::Pending);
        assert_eq!(task.stage, TaskStage::Queued);
        assert!(task.progress_percent.is_none());
        assert!(task.transferred_bytes.is_none());
        assert!(task.total_bytes.is_none());
        assert!(task.rate_bytes_per_sec.is_none());
        assert!(task.eta_seconds.is_none());
    }

    #[tokio::test]
    async fn sqlite_connections_should_wait_for_short_writer_contention() {
        let repo = repo().await;
        let busy_timeout_ms: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
            .fetch_one(repo.pool())
            .await
            .expect("应能读取 SQLite busy_timeout");
        assert_eq!(busy_timeout_ms, 15_000);
    }

    #[tokio::test]
    async fn should_persist_remote_job_and_keep_retry_waiting_recoverable() {
        let repo = repo().await;
        let response = repo
            .create_batch_with_tasks(&demo_request(), "2025-2026-2")
            .await
            .expect("写入成功");
        let task_id = &response.task_ids[0];

        repo.save_remote_capswriter_job_checkpoint(task_id, "tr_resume_me")
            .await
            .expect("应保存远端 job checkpoint");
        repo.mark_task_retry_waiting(task_id, "Windows 暂时离线")
            .await
            .expect("应进入等待重试");

        let task = repo.get_task(task_id).await.expect("任务应存在");
        assert_eq!(task.status, TaskStatus::Pending);
        assert_eq!(task.stage, TaskStage::RetryWaiting);
        assert_eq!(
            task.remote_capswriter_job_id.as_deref(),
            Some("tr_resume_me")
        );
        assert!(task.remote_capswriter_job_id_saved_at.is_some());
        assert_eq!(task.last_error.as_deref(), Some("Windows 暂时离线"));

        let recoverable = repo
            .list_recoverable_task_ids()
            .await
            .expect("应查询可恢复任务");
        assert!(recoverable.iter().any(|id| id == task_id));

        repo.clear_remote_capswriter_job_checkpoint(task_id, "Gateway 已重启")
            .await
            .expect("应清理失效 job");
        let cleared = repo.get_task(task_id).await.expect("任务应存在");
        assert!(cleared.remote_capswriter_job_id.is_none());
        assert!(cleared.remote_capswriter_job_id_saved_at.is_none());
    }

    #[tokio::test]
    async fn schedule_coverage_should_detect_courses_with_zero_or_unfinished_tasks() {
        let repo = repo().await;
        // 一门在课表中存在、但录像从未被扫描到的课程，数据库聚合不能报查询失败，
        // 更不能把没有 Task 的课程从监控列表中直接过滤掉。
        let absent = repo
            .class_delivery_snapshot("2025-2026-2", "不存在录播的课", "2026-03-22")
            .await
            .expect("空课程应能正常返回零计数");
        assert_eq!(absent, ClassDeliverySnapshot::default());

        let response = repo
            .create_batch_with_tasks(&demo_request(), "2025-2026-2")
            .await
            .expect("测试录播入队应成功");
        let task = repo
            .get_task(&response.task_ids[0])
            .await
            .expect("能读到入队片段");
        let snapshot = repo
            .class_delivery_snapshot(&task.semester, &task.course_name, &task.date)
            .await
            .expect("已有录播的课程应能正确聚合");
        assert_eq!(snapshot.task_count, 1);
        assert_eq!(snapshot.task_unfinished, 1);
        assert_eq!(snapshot.notes_count, 0);
        assert_eq!(snapshot.emails_sent, 0);
    }

    #[tokio::test]
    async fn stage_event_outbox_should_deduplicate_and_stop_after_max_attempts() {
        let repo = repo().await;
        let payload = serde_json::json!({"course_name": "病理学"});

        for _ in 0..2 {
            repo.enqueue_stage_event(NewStageEvent {
                event_key: "demo:event:1",
                source_kind: "task",
                source_id: "task-1",
                stage: "done",
                outcome: "succeeded",
                title: "病理学 · 2026-03-20",
                message: "测试事件",
                payload: &payload,
            })
            .await
            .expect("重复事件应幂等写入");
        }

        let events = repo.list_stage_events(10).await.expect("应能读取 outbox");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].delivery_status, "suppressed");
        let id = events[0].id;

        // 下面专门验证重试退避，所以把这个测试事件切为 pending。
        sqlx::query("UPDATE stage_events SET delivery_status='pending' WHERE id=?")
            .bind(id)
            .execute(&repo.pool)
            .await
            .expect("测试事件应能切回 pending");

        repo.mark_stage_event_delivery_failed(id, "第一次失败", 3)
            .await
            .expect("第一次失败应进入退避");
        let event = repo
            .list_stage_events(10)
            .await
            .expect("应能读取事件")
            .remove(0);
        assert_eq!(event.attempt_count, 1);
        assert_eq!(event.delivery_status, "pending");
        assert!(event.next_attempt_at.is_some());

        repo.mark_stage_event_delivery_failed(id, "第二次失败", 3)
            .await
            .expect("第二次失败应继续退避");
        repo.mark_stage_event_delivery_failed(id, "第三次失败", 3)
            .await
            .expect("达到最大次数后应终止");
        let event = repo
            .list_stage_events(10)
            .await
            .expect("应能读取事件")
            .remove(0);
        assert_eq!(event.attempt_count, 3);
        assert_eq!(event.delivery_status, "failed");
        assert!(event.next_attempt_at.is_none());
    }

    #[tokio::test]
    async fn task_terminal_failure_should_emit_stage_event_without_blocking_task_state() {
        let repo = repo().await;
        let response = repo
            .create_batch_with_tasks(&demo_request(), "2025-2026-2")
            .await
            .expect("写入任务应该成功");
        let task_id = &response.task_ids[0];

        repo.mark_task_failed(task_id, TaskStage::Downloading, "资源不存在")
            .await
            .expect("任务失败与通知 outbox 都应可落盘");

        let events = repo.list_stage_events(10).await.expect("应能读取通知事件");
        assert_eq!(events.len(), 2);
        assert!(events.iter().any(|event| {
            event.source_kind == "task"
                && event.source_id == *task_id
                && event.outcome == "discovered"
                && event.stage == "queued"
                && event.delivery_status == "suppressed"
        }));
        assert!(events.iter().any(|event| {
            event.source_kind == "task"
                && event.source_id == *task_id
                && event.outcome == "failed"
                && event.stage == "downloading"
                && event.delivery_status == "pending"
        }));
    }

    #[test]
    fn stage_event_notification_policy_should_only_keep_high_signal_events() {
        assert!(!should_notify_stage_event("task", "queued", "discovered"));
        assert!(!should_notify_stage_event(
            "task",
            "transcribing",
            "succeeded"
        ));
        assert!(!should_notify_stage_event("notes", "notes", "started"));

        assert!(should_notify_stage_event("task", "downloading", "failed"));
        assert!(should_notify_stage_event("notes", "notes", "failed"));
        assert!(!should_notify_stage_event("notes", "notes", "succeeded"));
        assert!(should_notify_stage_event("schedule", "coverage", "warning"));
        assert!(should_notify_stage_event("delivery", "email", "sent"));
        assert!(!should_notify_stage_event("task", "download", "warning"));
    }

    #[tokio::test]
    async fn should_prune_task_events_by_count() {
        let repo = repo().await;
        let response = repo
            .create_batch_with_tasks(&demo_request(), "2025-2026-2")
            .await
            .expect("写入成功");
        let task_id = &response.task_ids[0];

        for index in 0..5 {
            repo.add_task_event(
                task_id,
                TaskStage::Queued.as_str(),
                "info",
                &format!("event-{index}"),
            )
            .await
            .expect("写事件应成功");
        }

        repo.prune_task_events(30, 2).await.expect("裁剪事件应成功");

        let detail = repo.get_task_detail(task_id).await.expect("查询详情应成功");
        assert!(detail.events.len() <= 2);
        assert_eq!(
            detail.events.last().map(|event| event.message.as_str()),
            Some("event-4")
        );
    }

    #[tokio::test]
    async fn should_sort_tasks_and_courses_by_latest_date_first() {
        let repo = repo().await;

        let mut older_course_request = demo_request();
        older_course_request.items[0].date = "2026-03-17".into();
        older_course_request.items[0].course_name = "生理学".into();
        older_course_request.items[0].new_id = "older".into();
        older_course_request.items[0].raw_title = "生理学 王老师".into();

        let mut latest_course_request = demo_request();
        latest_course_request.items[0].date = "2026-03-23".into();
        latest_course_request.items[0].start_time = "10:00".into();
        latest_course_request.items[0].end_time = "10:45".into();
        latest_course_request.items[0].new_id = "latest".into();
        latest_course_request.items[0].raw_title = "病理学 王老师 最新".into();

        repo.create_batch_with_tasks(&older_course_request, "2025-2026-2")
            .await
            .expect("旧日期课程写入应成功");
        repo.create_batch_with_tasks(&latest_course_request, "2025-2026-2")
            .await
            .expect("新日期课程写入应成功");

        let tasks = repo
            .list_tasks(&TaskListQuery {
                status: None,
                date: None,
                course_name: None,
            })
            .await
            .expect("任务查询应成功");
        assert_eq!(tasks[0].date, "2026-03-23");
        assert_eq!(tasks[1].date, "2026-03-17");

        let courses = repo
            .list_courses(&CourseListQuery {
                semester: None,
                date: None,
                course_name: None,
            })
            .await
            .expect("课程查询应成功");
        assert_eq!(courses[0].date, "2026-03-23");
        assert_eq!(courses[1].date, "2026-03-17");
    }
}

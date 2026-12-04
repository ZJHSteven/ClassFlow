/*!
HTTP 路由定义。

这里保持“薄控制器”原则：

1. 路由只做参数校验、调用仓储/队列、组织响应。
2. 真正的业务编排放到 worker 和纯函数中。
3. 这样接口测试可以更聚焦在状态码、鉴权、序列化上。
*/

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    middleware,
    response::{
        IntoResponse,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{delete, get, post},
};
use chrono::Utc;
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;
use std::{convert::Infallible, time::Duration};

use crate::{
    app::AppState,
    course::{build_course_paths, build_lecture_asr_markdown},
    error::{AppError, AppResult},
    models::{CourseListQuery, IntakeBatchRequest, TaskListQuery, TaskStatus},
    notes::{enqueue_lecture_notes, reconcile_lecture_notes_now},
    smartclass_session::SmartClassLoginRequest,
    worker::sync_course_artifacts,
};

pub fn build_router(state: AppState) -> Router {
    let protected_routes = Router::new()
        .route("/tasks", get(list_tasks))
        .route("/tasks/stream", get(stream_tasks))
        .route("/tasks/{task_id}", get(get_task_detail))
        .route("/tasks/{task_id}", delete(delete_failed_task))
        .route(
            "/tasks/{task_id}/artifacts/{artifact_name}",
            get(get_task_artifact),
        )
        .route("/tasks/{task_id}/retry", post(retry_task))
        .route("/courses", get(list_courses))
        .route("/courses/{course_key}", get(get_course_detail))
        .route(
            "/courses/{course_key}/artifacts/{artifact_name}",
            get(get_course_artifact),
        )
        .route(
            "/courses/{course_key}/lectures/{lecture_key}/artifacts/{artifact_name}",
            get(get_lecture_artifact),
        )
        .route(
            "/courses/{course_key}/lectures/{lecture_key}/notes/retry",
            post(retry_lecture_notes),
        )
        .route(
            "/courses/{course_key}/lectures/{lecture_key}/notes/recover",
            post(recover_lecture_notes),
        )
        .route("/intake/batches", post(create_batch))
        .route("/smartclass/auth", get(get_smartclass_auth))
        .route("/smartclass/captcha", get(get_smartclass_captcha))
        .route("/smartclass/login", post(login_smartclass))
        .route(
            "/push/subscriptions",
            get(get_push_subscriptions)
                .post(upsert_push_subscription)
                .delete(delete_push_subscription),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    Router::new()
        .route("/api/v1/health", get(health))
        .nest("/api/v1", protected_routes)
        .with_state(state)
}

#[derive(Deserialize)]
struct PushKeys {
    p256dh: String,
    auth: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PushSubscription {
    endpoint: String,
    expiration_time: Option<i64>,
    keys: PushKeys,
}

#[derive(Deserialize)]
struct PushUpsertPayload {
    subscription: PushSubscription,
}

#[derive(Deserialize)]
struct PushDeletePayload {
    endpoint: String,
}

async fn get_push_subscriptions(State(state): State<AppState>) -> AppResult<impl IntoResponse> {
    let subscription = state.repo.get_push_subscription().await?;
    Ok(Json(
        json!({"subscriptions": subscription.into_iter().collect::<Vec<_>>() }),
    ))
}

async fn upsert_push_subscription(
    State(state): State<AppState>,
    Json(input): Json<PushUpsertPayload>,
) -> AppResult<impl IntoResponse> {
    let value = state
        .repo
        .upsert_push_subscription(
            &input.subscription.endpoint,
            &input.subscription.keys.p256dh,
            &input.subscription.keys.auth,
            input.subscription.expiration_time,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"ok": true, "result": value})),
    ))
}

async fn delete_push_subscription(
    State(state): State<AppState>,
    Json(input): Json<PushDeletePayload>,
) -> AppResult<impl IntoResponse> {
    let deleted = state.repo.delete_push_subscription(&input.endpoint).await?;
    Ok(Json(json!({
        "ok": true,
        "deleted": deleted,
        "subscriptionCount": if deleted { 0 } else { state.repo.get_push_subscription().await?.is_some() as i32 },
    })))
}

/// 返回 N1 当前 SmartClass Session 是否存在、是否仍可用。
///
/// 该接口与 captcha/login 一样位于现有 Bearer + Cloudflare Access 保护之后，浏览器端不接触
/// Cookie 本体；只得到“已登录 / 需要重新登录”的状态。
async fn get_smartclass_auth(State(state): State<AppState>) -> AppResult<impl IntoResponse> {
    let manager = state.smartclass_session.as_ref().ok_or_else(|| {
        AppError::BadRequest(
            "当前 CLASSFLOW_SMARTCLASS_TRANSPORT 不是 direct_http，无法使用会话管理 API"
                .to_string(),
        )
    })?;
    Ok(Json(manager.auth_status().await))
}

/// 获取一次图形验证码；验证码图片直接以内联 data URL 返回，不把验证码落盘。
async fn get_smartclass_captcha(State(state): State<AppState>) -> AppResult<impl IntoResponse> {
    let manager = state.smartclass_session.as_ref().ok_or_else(|| {
        AppError::BadRequest(
            "当前 CLASSFLOW_SMARTCLASS_TRANSPORT 不是 direct_http，无法使用会话管理 API"
                .to_string(),
        )
    })?;
    Ok(Json(manager.fetch_captcha().await?))
}

/// 人工重新登录入口。
///
/// 用户名、密码和验证码仅存在于本次请求内存；Session Manager 会按网页同款 AES 参数提交，
/// 最终只把 Cookie jar 持久化到 N1 的 0600 状态文件。
async fn login_smartclass(
    State(state): State<AppState>,
    Json(request): Json<SmartClassLoginRequest>,
) -> AppResult<impl IntoResponse> {
    let manager = state.smartclass_session.as_ref().ok_or_else(|| {
        AppError::BadRequest(
            "当前 CLASSFLOW_SMARTCLASS_TRANSPORT 不是 direct_http，无法使用会话管理 API"
                .to_string(),
        )
    })?;
    Ok(Json(manager.login(request).await?))
}

async fn health() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "service": "classflow-backend"
        })),
    )
}

async fn create_batch(
    State(state): State<AppState>,
    Json(request): Json<IntakeBatchRequest>,
) -> AppResult<impl IntoResponse> {
    let response = state
        .repo
        .create_batch_with_tasks(&request, &state.config.default_semester)
        .await?;

    for task_id in &response.task_ids {
        state.queue.enqueue(task_id.clone())?;
    }
    state.notify_task_list_changed();

    Ok((StatusCode::ACCEPTED, Json(response)))
}

async fn list_tasks(
    State(state): State<AppState>,
    Query(query): Query<TaskListQuery>,
) -> AppResult<impl IntoResponse> {
    let tasks = state.repo.list_task_overviews(&query).await?;
    Ok(Json(
        tasks
            .iter()
            .map(crate::models::TaskSummaryResponse::from)
            .collect::<Vec<_>>(),
    ))
}

/**
 * 以 SSE 方式持续推送“任务摘要快照”。
 *
 * 为什么这里推的是“整份筛选后列表”，而不是“单条增量补丁”：
 *
 * 1. 当前任务量不大，整份快照足够轻，前端实现也更直观。
 * 2. SSE 订阅者可能带筛选条件，后端直接按筛选条件重查数据库最稳，不需要在浏览器端重复实现过滤逻辑。
 * 3. 广播频道只负责通知“列表变了”，真正的权威数据仍然来自 SQLite，避免内存态和数据库态漂移。
 */
async fn stream_tasks(
    State(state): State<AppState>,
    Query(query): Query<TaskListQuery>,
) -> AppResult<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>> {
    let receiver = state.subscribe_task_list_events();
    let stream = stream::unfold(
        (true, state, query, receiver),
        |(should_send_initial, state, query, mut receiver)| async move {
            if !should_send_initial {
                // 这里的语义其实只是“等下一次广播信号”。
                // 旧实现写成了 `loop + break`，逻辑上能工作，但 Clippy 会正确指出：
                // 这个循环无论如何都只会执行一次，因此直接改成单次 `match` 更清晰。
                match receiver.recv().await {
                    Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }

            let event = build_task_snapshot_event(&state, &query).await;
            Some((Ok(event), (false, state, query, receiver)))
        },
    );

    Ok(Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    ))
}

async fn get_task_detail(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(state.repo.get_task_detail(&task_id).await?))
}

async fn retry_task(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> AppResult<impl IntoResponse> {
    state.repo.retry_task(&task_id).await?;
    state.queue.enqueue(task_id.clone())?;
    state.notify_task_list_changed();
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"task_id": task_id, "status": "requeued"})),
    ))
}

async fn get_task_artifact(
    State(state): State<AppState>,
    Path((task_id, artifact_name)): Path<(String, String)>,
) -> AppResult<impl IntoResponse> {
    let detail = state.repo.get_task_detail(&task_id).await?;
    match artifact_name.as_str() {
        "segment.md" => {
            let path = detail
                .task
                .segment_markdown_path
                .clone()
                .ok_or_else(|| AppError::NotFound("任务还没有单节 Markdown".to_string()))?;
            let stored = state.artifact_store.get_bytes(&path).await?;
            Ok((
                [(axum::http::header::CONTENT_TYPE, stored.content_type)],
                stored.bytes,
            )
                .into_response())
        }
        "segment.json" => {
            let path = detail
                .task
                .segment_json_path
                .clone()
                .ok_or_else(|| AppError::NotFound("任务还没有单节 JSON".to_string()))?;
            let stored = state.artifact_store.get_bytes(&path).await?;
            Ok((
                [(axum::http::header::CONTENT_TYPE, stored.content_type)],
                stored.bytes,
            )
                .into_response())
        }
        "events.json" => {
            let bytes = serde_json::to_vec_pretty(&detail.events)
                .map_err(|error| AppError::Internal(format!("序列化任务事件失败: {error}")))?;
            Ok((
                [(
                    axum::http::header::CONTENT_TYPE,
                    "application/json; charset=utf-8".to_string(),
                )],
                bytes,
            )
                .into_response())
        }
        "task.json" => {
            let task = state.repo.get_task(&task_id).await?;
            let bytes = serde_json::to_vec_pretty(&task)
                .map_err(|error| AppError::Internal(format!("序列化任务详情失败: {error}")))?;
            Ok((
                [(
                    axum::http::header::CONTENT_TYPE,
                    "application/json; charset=utf-8".to_string(),
                )],
                bytes,
            )
                .into_response())
        }
        _ => Err(AppError::BadRequest(
            "artifact_name 目前仅支持 segment.md / segment.json / events.json / task.json"
                .to_string(),
        )),
    }
}

async fn delete_failed_task(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> AppResult<impl IntoResponse> {
    let task = state.repo.get_task(&task_id).await?;
    if task.status != TaskStatus::Failed {
        return Err(AppError::BadRequest(
            "只有失败任务才能执行彻底删除".to_string(),
        ));
    }

    let work_dir = state.config.temp_root.join("jobs").join(&task_id);
    state.pipeline.cleanup_dir(&work_dir).await?;

    for path in [
        task.segment_markdown_path.clone(),
        task.segment_json_path.clone(),
        task.course_manifest_path.clone(),
        task.merged_markdown_path.clone(),
    ]
    .into_iter()
    .flatten()
    {
        state.artifact_store.delete(&path).await?;
    }

    state.repo.delete_task_and_events(&task_id).await?;
    sync_course_artifacts(state.clone(), &task).await?;
    state.notify_task_list_changed();

    Ok((
        StatusCode::OK,
        Json(json!({"task_id": task_id, "status": "deleted"})),
    ))
}

async fn build_task_snapshot_event(state: &AppState, query: &TaskListQuery) -> Event {
    match state.repo.list_task_overviews(query).await {
        Ok(tasks) => {
            let payload = json!({
                "tasks": tasks
                    .iter()
                    .map(crate::models::TaskSummaryResponse::from)
                    .collect::<Vec<_>>(),
                "generated_at": Utc::now().to_rfc3339(),
            });

            Event::default()
                .event("tasks_snapshot")
                .data(payload.to_string())
        }
        Err(error) => Event::default().event("tasks_error").data(
            json!({
                "error": error.to_string(),
                "generated_at": Utc::now().to_rfc3339(),
            })
            .to_string(),
        ),
    }
}

async fn list_courses(
    State(state): State<AppState>,
    Query(query): Query<CourseListQuery>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(state.repo.list_courses(&query).await?))
}

async fn get_course_detail(
    State(state): State<AppState>,
    Path(course_key): Path<String>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(state.repo.get_course_detail(&course_key).await?))
}

async fn get_course_artifact(
    State(state): State<AppState>,
    Path((course_key, artifact_name)): Path<(String, String)>,
) -> AppResult<impl IntoResponse> {
    let detail = state.repo.get_course_detail(&course_key).await?;
    let path = match artifact_name.as_str() {
        "manifest.json" => detail
            .manifest_path
            .clone()
            .ok_or_else(|| AppError::NotFound("课程还没有 manifest".to_string()))?,
        "course.md" => detail
            .merged_markdown_path
            .clone()
            .ok_or_else(|| AppError::NotFound("课程还没有总稿".to_string()))?,
        _ => {
            return Err(AppError::BadRequest(
                "artifact_name 目前仅支持 manifest.json 或 course.md".to_string(),
            ));
        }
    };

    let stored = state.artifact_store.get_bytes(&path).await?;
    Ok((
        [(axum::http::header::CONTENT_TYPE, stored.content_type)],
        stored.bytes,
    ))
}

async fn get_lecture_artifact(
    State(state): State<AppState>,
    Path((course_key, lecture_key, artifact_name)): Path<(String, String, String)>,
) -> AppResult<impl IntoResponse> {
    let lecture = state
        .repo
        .get_lecture_group(&course_key, &lecture_key)
        .await?;

    match artifact_name.as_str() {
        "asr.md" => {
            // 正常仍按旧API返回可阅读的完整课堂ASR格式；当SQLite已经完成
            // 去重、不再保存逐段transcript_text时，则直接读取唯一实体
            // merged/course.md。无论哪种，API都不会额外持久化一份ASR。
            if lecture
                .tasks
                .iter()
                .all(|task| task.status == TaskStatus::Succeeded)
                && lecture
                    .tasks
                    .iter()
                    .any(|task| task.transcript_text.is_none())
                && let Some(first) = lecture.tasks.first()
            {
                let (_, merged) = build_course_paths(first);
                if let Ok(stored) = state.artifact_store.get_bytes(&merged).await {
                    return Ok((
                        [(
                            axum::http::header::CONTENT_TYPE,
                            "text/markdown; charset=utf-8".to_string(),
                        )],
                        stored.bytes,
                    ));
                }
            }
            let markdown = build_lecture_asr_markdown(&lecture)
                .ok_or_else(|| AppError::NotFound("完整课堂 ASR 尚未齐备，不能导出".to_string()))?;
            Ok((
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/markdown; charset=utf-8".to_string(),
                )],
                markdown.into_bytes(),
            ))
        }
        "notes.md" => {
            let notes = state
                .repo
                .get_lecture_notes(&lecture_key)
                .await?
                .ok_or_else(|| AppError::NotFound("该课堂还没有 Notes 任务".to_string()))?;
            let markdown = notes
                .notes_markdown
                .filter(|value| !value.trim().is_empty())
                .map(String::into_bytes);
            let markdown = if let Some(markdown) = markdown {
                markdown
            } else if let Some(first) = lecture.tasks.first() {
                let (_, merged) = build_course_paths(first);
                let path = std::path::Path::new(&merged)
                    .with_file_name("notes.md")
                    .to_string_lossy()
                    .replace('\\', "/");
                state.artifact_store.get_bytes(&path).await?.bytes
            } else {
                return Err(AppError::NotFound("Notes 尚未生成完成".to_string()));
            };
            Ok((
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/markdown; charset=utf-8".to_string(),
                )],
                markdown,
            ))
        }
        "summary.md" => {
            let notes = state
                .repo
                .get_lecture_notes(&lecture_key)
                .await?
                .ok_or_else(|| AppError::NotFound("该课堂还没有摘要任务".into()))?;
            let markdown =
                if let Some(text) = notes.summary_markdown.filter(|x| !x.trim().is_empty()) {
                    text.into_bytes()
                } else if let Some(first) = lecture.tasks.first() {
                    let (_, merged) = build_course_paths(first);
                    let path = std::path::Path::new(&merged)
                        .with_file_name("summary.md")
                        .to_string_lossy()
                        .replace('\\', "/");
                    state.artifact_store.get_bytes(&path).await?.bytes
                } else {
                    return Err(AppError::NotFound("该课堂摘要尚未生成".into()));
                };
            Ok((
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/markdown; charset=utf-8".to_string(),
                )],
                markdown,
            ))
        }
        _ => Err(AppError::BadRequest(
            "lecture artifact_name 目前支持 asr.md / notes.md / summary.md".to_string(),
        )),
    }
}

async fn retry_lecture_notes(
    State(state): State<AppState>,
    Path((course_key, lecture_key)): Path<(String, String)>,
) -> AppResult<impl IntoResponse> {
    let job = enqueue_lecture_notes(&state, &course_key, &lecture_key).await?;
    if job.status == crate::models::LectureNotesStatus::Failed
        || job.recovery_kind.as_deref() == Some("submission_unknown")
    {
        return Err(AppError::BadRequest(
            "该 Notes 任务需要使用精细恢复动作，不能使用旧版通用重试".to_string(),
        ));
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "lecture_key": job.lecture_key,
            "status": job.status.as_str(),
            "conversation_id": job.conversation_id,
        })),
    ))
}

#[derive(Debug, Deserialize)]
struct RecoverLectureNotesRequest {
    action: String,
}

async fn recover_lecture_notes(
    State(state): State<AppState>,
    Path((course_key, lecture_key)): Path<(String, String)>,
    Json(request): Json<RecoverLectureNotesRequest>,
) -> AppResult<impl IntoResponse> {
    state
        .repo
        .get_lecture_group(&course_key, &lecture_key)
        .await?;

    let job = match request.action.as_str() {
        "reconcile" => reconcile_lecture_notes_now(&state, &lecture_key).await?,
        "safe_resubmit" => {
            state
                .repo
                .prepare_lecture_notes_safe_resubmit(&lecture_key)
                .await?;
            state
                .repo
                .get_lecture_notes(&lecture_key)
                .await?
                .ok_or_else(|| AppError::Internal("安全重新提交后无法读回任务".to_string()))?
        }
        "force_resubmit" => {
            state
                .repo
                .force_lecture_notes_resubmit_after_review(&lecture_key)
                .await?;
            state
                .repo
                .get_lecture_notes(&lecture_key)
                .await?
                .ok_or_else(|| AppError::Internal("强制重新提交后无法读回任务".to_string()))?
        }
        "resume_existing" => {
            state
                .repo
                .resume_lecture_notes_existing_conversation(&lecture_key)
                .await?;
            state
                .repo
                .get_lecture_notes(&lecture_key)
                .await?
                .ok_or_else(|| AppError::Internal("继续已有会话后无法读回任务".to_string()))?
        }
        other => {
            return Err(AppError::BadRequest(format!(
                "未知 Notes 恢复动作: {other}"
            )));
        }
    };

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "lecture_key": job.lecture_key,
            "status": job.status.as_str(),
            "conversation_id": job.conversation_id,
            "recovery_kind": job.recovery_kind,
            "last_error": job.last_error,
        })),
    ))
}

async fn auth_middleware(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Result<impl IntoResponse, AppError> {
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .ok_or(AppError::Unauthorized)?;

    if token != state.config.bearer_token {
        return Err(AppError::Unauthorized);
    }

    Ok(next.run(request).await)
}

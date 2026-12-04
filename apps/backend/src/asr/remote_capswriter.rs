/*!
CapsWriter Headless HTTP API provider（兼容旧名 remote_capswriter）。

历史上此模块用于 N1 → Windows 的跨机音频提交。
现在 ClassFlow 与 CapsWriter Gateway 都运行在 Windows，默认走 127.0.0.1 回环：
ClassFlow 从临时 M4A 读取字节交给 Gateway，获得异步 Job ID 再轮询结果。
虽然底层仍是 HTTP 请求体，用户看到的业务阶段应叫「ASR 转录」，
不能再把跨校园网上传描述成一项独立的慢任务。
Gateway 使用 `source=file`，实际模型容量与 GPU 队列由 CapsWriter 控制。
*/

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use futures_util::TryStreamExt;
use http_body::Frame;
use http_body_util::StreamBody;
use reqwest::{Body, Client, RequestBuilder, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use tokio::{fs, sync::Semaphore, time::sleep};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{
    config::AppConfig,
    error::{AppError, AppResult},
    models::NormalizedTranscript,
};

use super::{
    provider::AsrProvider,
    types::{AsrInput, AsrProgressEvent},
};

/// 判断CapsWriter是否在本机回环地址；此检查仅控制旧跨机提交限流。
/// 解析真正的URL host，不能把127.0.0.1.example.org误当本机。
fn is_loopback_gateway(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| {
            // URL标准写法的IPv6字面量带一对方括号，例如 [::1]；
            // 只在Url::parse成功后剥掉这对括号，再交给IpAddr::parse。
            let address = host
                .strip_prefix('[')
                .and_then(|inner| inner.strip_suffix(']'))
                .unwrap_or(host);
            host.eq_ignore_ascii_case("localhost")
                || address
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
}

#[cfg(test)]
mod loopback_tests {
    use super::is_loopback_gateway;

    #[test]
    fn loopback_submission_has_no_obsolete_cross_machine_limit() {
        assert!(is_loopback_gateway("http://127.0.0.1:6017"));
        assert!(is_loopback_gateway("http://localhost:6017/v1"));
        assert!(is_loopback_gateway("http://[::1]:6017"));
        assert!(!is_loopback_gateway("https://capswriter.zjhstudio.com"));
        assert!(!is_loopback_gateway("http://127.0.0.1.attacker.example"));
        assert!(!is_loopback_gateway("invalid-address"));
    }
}

#[derive(Debug, Deserialize)]
struct SubmitResponse {
    id: String,
}

#[derive(Debug, Deserialize)]
struct JobResourceResponse {
    status: String,
    #[serde(default)]
    error: Option<Value>,
    #[serde(default)]
    result: Option<CapsWriterResult>,
}

#[derive(Debug, Deserialize)]
struct CapsWriterResult {
    #[serde(default)]
    text: String,
    #[serde(default)]
    text_accu: String,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    tokens: Vec<String>,
    #[serde(default)]
    timestamps: Vec<f64>,
}

pub struct RemoteCapsWriterAsrProvider {
    config: Arc<AppConfig>,
    client: Client,
    /// 仅限制历史上N1跨校园网提交音频的情形，不限制本机回环或后续job轮询。
    ///
    /// Gateway 本身只有一个 ASR worker，但可以同时保存多个 queued job；因此最合理的
    /// 旧跨机并发边界由 `upload_concurrency` 控制；本机回环跳过该锁。
    /// 提交后拿到job id就释放跨机permit，后续任务排到Gateway队列里。
    /// 课程整段转写结束。
    upload_semaphore: Arc<Semaphore>,
}

impl RemoteCapsWriterAsrProvider {
    pub fn new(config: Arc<AppConfig>) -> Self {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            upload_semaphore: Arc::new(Semaphore::new(config.upload_concurrency.max(1))),
            config,
            client,
        }
    }

    fn base_url(&self) -> &str {
        self.config.remote_capswriter_base_url.trim_end_matches('/')
    }

    fn with_auth(&self, mut request: RequestBuilder) -> RequestBuilder {
        if !self.config.remote_capswriter_token.is_empty() {
            request = request.bearer_auth(&self.config.remote_capswriter_token);
        }
        if !self.config.remote_capswriter_access_client_id.is_empty() {
            request = request.header(
                "CF-Access-Client-Id",
                &self.config.remote_capswriter_access_client_id,
            );
        }
        if !self
            .config
            .remote_capswriter_access_client_secret
            .is_empty()
        {
            request = request.header(
                "CF-Access-Client-Secret",
                &self.config.remote_capswriter_access_client_secret,
            );
        }
        request
    }

    fn request_timeout(&self, request: RequestBuilder, seconds: f64) -> RequestBuilder {
        if seconds > 0.0 {
            request.timeout(Duration::from_secs_f64(seconds))
        } else {
            request
        }
    }

    async fn submit_audio(&self, input: &AsrInput, idempotency_key: &str) -> AppResult<String> {
        // 同机音频通过127.0.0.1传递，无N100上行限制；工作并发由Daemon课程
        // 上限和CapsWriter队列控制，不能再套旧的跨机上传限流。
        // 旧的非回环跨机部署仍按原来的上传信号量保护网络链路。
        let _upload_permit = if is_loopback_gateway(self.base_url()) {
            None
        } else {
            Some(self.upload_semaphore.acquire().await.map_err(|error| {
                AppError::Internal(format!("CapsWriter 音频提交并发锁已关闭: {error}"))
            })?)
        };
        let metadata = fs::metadata(&input.audio_path).await.map_err(|error| {
            AppError::Io(format!(
                "读取远端 CapsWriter 输入文件元数据失败: path={}, error={error}",
                input.audio_path.display()
            ))
        })?;
        if metadata.len() == 0 {
            return Err(AppError::BadRequest(format!(
                "远端 CapsWriter 输入音频为空: {}",
                input.audio_path.display()
            )));
        }

        let filename = input
            .audio_path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("audio.m4a")
            .to_string();
        input.report(AsrProgressEvent::Uploading);
        // 一个 `transcribe_audio()` 调用只生成一个幂等键；网络层如果出现“文件其实已被
        // Gateway 接收，但 202 响应丢了”的歧义，我们可以安全重发同一文件，而不会
        // 在 Windows 上创建第二个 GPU job。真正的 ClassFlow 任务人工重试会进入新的
        // provider 调用并生成新 key，因此不会永远命中旧的 failed job。
        let mut last_transport_error = None;
        let response = loop {
            let file = fs::File::open(&input.audio_path).await.map_err(|error| {
                AppError::Io(format!(
                    "打开远端 CapsWriter 输入文件失败: path={}, error={error}",
                    input.audio_path.display()
                ))
            })?;
            // reqwest 会边读 ReaderStream 边发送请求体。这里在“文件被 HTTP client 消费”时
            // 统计进度，并每 ~250ms 向 worker 报一次快照。它反映的是 N1 发出请求体的进度，
            // 不是 Cloudflare/Gateway 已经返回 202 的进度；因此到 100% 后仍可能短暂停留在
            // `uploading_audio`，这正好能让前端看出“文件已发完，正在等远端确认”。
            let total_bytes = metadata.len();
            let progress_input = input.clone();
            let started_at = Instant::now();
            let mut transferred_bytes = 0_u64;
            let mut last_report_at = Instant::now();
            let stream = ReaderStream::new(file).map_ok(move |chunk| {
                transferred_bytes = transferred_bytes.saturating_add(chunk.len() as u64);
                let now = Instant::now();
                if transferred_bytes >= total_bytes
                    || now.duration_since(last_report_at) >= Duration::from_millis(250)
                {
                    let elapsed_secs = started_at.elapsed().as_secs_f64().max(0.001);
                    let rate_bytes_per_sec =
                        (transferred_bytes as f64 / elapsed_secs).round() as u64;
                    let eta_seconds = if rate_bytes_per_sec > 0 && transferred_bytes < total_bytes {
                        Some(
                            total_bytes
                                .saturating_sub(transferred_bytes)
                                .div_ceil(rate_bytes_per_sec),
                        )
                    } else {
                        Some(0)
                    };
                    progress_input.report(AsrProgressEvent::UploadProgress {
                        transferred_bytes,
                        total_bytes,
                        rate_bytes_per_sec,
                        eta_seconds,
                    });
                    last_report_at = now;
                }
                Frame::data(chunk)
            });
            let body = Body::wrap(StreamBody::new(stream));
            let request = self
                .client
                .post(format!("{}/v1/transcriptions", self.base_url()))
                .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                .header(reqwest::header::CONTENT_LENGTH, metadata.len())
                .header("X-Filename", &filename)
                .header("Idempotency-Key", idempotency_key)
                .body(body);
            match self
                .request_timeout(
                    self.with_auth(request),
                    self.config.remote_capswriter_upload_timeout_secs,
                )
                .send()
                .await
            {
                Ok(response) => break response,
                Err(error) if last_transport_error.is_none() => {
                    last_transport_error = Some(error.to_string());
                    sleep(Duration::from_millis(500)).await;
                }
                Err(error) => {
                    return Err(AppError::RetryableExternal(format!(
                        "提交音频到 CapsWriter ASR 接口失败: first_error={}, retry_error={error}",
                        last_transport_error.unwrap_or_else(|| "unknown".to_string())
                    )));
                }
            }
        };

        let status = response.status();
        let body = response.text().await.map_err(|error| {
            AppError::RetryableExternal(format!("读取远端 CapsWriter 提交响应失败: {error}"))
        })?;
        if !status.is_success() {
            let message = format!("远端 CapsWriter 提交失败: http={status}, body={body}");
            return if is_retryable_http_status(status) {
                Err(AppError::RetryableExternal(message))
            } else {
                Err(AppError::External(message))
            };
        }
        let submitted = serde_json::from_str::<SubmitResponse>(&body).map_err(|error| {
            AppError::External(format!(
                "解析远端 CapsWriter 提交响应失败: error={error}, body={body}"
            ))
        })?;
        if submitted.id.trim().is_empty() {
            return Err(AppError::External(
                "远端 CapsWriter 提交成功但缺少 job id".to_string(),
            ));
        }
        input.report(AsrProgressEvent::Submitted {
            job_id: submitted.id.clone(),
        });
        Ok(submitted.id)
    }

    async fn get_json(&self, url: String) -> AppResult<Value> {
        let request = self.client.get(url);
        let response = self
            .request_timeout(
                self.with_auth(request),
                self.config.remote_capswriter_request_timeout_secs,
            )
            .send()
            .await
            .map_err(|error| {
                AppError::RetryableExternal(format!("请求远端 CapsWriter 失败: {error}"))
            })?;
        let status = response.status();
        let body = response.text().await.map_err(|error| {
            AppError::RetryableExternal(format!("读取远端 CapsWriter 响应失败: {error}"))
        })?;
        if status == StatusCode::NOT_FOUND {
            return Err(AppError::NotFound(format!(
                "远端 CapsWriter job 不存在: body={body}"
            )));
        }
        if !status.is_success() {
            let message = format!("远端 CapsWriter 请求失败: http={status}, body={body}");
            return if is_retryable_http_status(status) {
                Err(AppError::RetryableExternal(message))
            } else {
                Err(AppError::External(message))
            };
        }
        serde_json::from_str::<Value>(&body).map_err(|error| {
            AppError::External(format!(
                "解析远端 CapsWriter JSON 失败: error={error}, body={body}"
            ))
        })
    }

    async fn wait_for_result(
        &self,
        input: &AsrInput,
        job_id: &str,
    ) -> AppResult<NormalizedTranscript> {
        let started_at = Instant::now();
        let mut last_reported_status = String::new();
        loop {
            if self.config.remote_capswriter_poll_timeout_secs > 0.0
                && started_at.elapsed()
                    >= Duration::from_secs_f64(self.config.remote_capswriter_poll_timeout_secs)
            {
                return Err(AppError::RetryableExternal(format!(
                    "等待远端 CapsWriter 转写超时: job_id={job_id}, timeout_secs={}",
                    self.config.remote_capswriter_poll_timeout_secs
                )));
            }

            let status_value = self
                .get_json(format!("{}/v1/transcriptions/{job_id}", self.base_url()))
                .await?;
            let job = serde_json::from_value::<JobResourceResponse>(status_value.clone()).map_err(
                |error| {
                    AppError::External(format!(
                        "解析远端 CapsWriter job 状态失败: job_id={job_id}, error={error}"
                    ))
                },
            )?;
            match job.status.as_str() {
                "queued" => {
                    if last_reported_status != "queued" {
                        input.report(AsrProgressEvent::Queued {
                            job_id: job_id.to_string(),
                        });
                        last_reported_status = "queued".to_string();
                    }
                    sleep(Duration::from_secs_f64(
                        self.config.remote_capswriter_poll_interval_secs.max(0.05),
                    ))
                    .await;
                }
                "running" => {
                    if last_reported_status != "running" {
                        input.report(AsrProgressEvent::Running {
                            job_id: job_id.to_string(),
                        });
                        last_reported_status = "running".to_string();
                    }
                    sleep(Duration::from_secs_f64(
                        self.config.remote_capswriter_poll_interval_secs.max(0.05),
                    ))
                    .await;
                }
                "failed" => {
                    let message = format!(
                        "远端 CapsWriter 转写失败: job_id={job_id}, error={}",
                        display_remote_error(job.error.as_ref())
                    );
                    if remote_error_retryable(job.error.as_ref()) {
                        input.report(AsrProgressEvent::JobInvalidated {
                            job_id: job_id.to_string(),
                            reason: message.clone(),
                        });
                        return Err(AppError::RetryableExternal(message));
                    }
                    return Err(AppError::External(message));
                }
                "completed" => {
                    // 新版通用 Gateway 的 canonical job 资源在 completed 时直接携带 result，
                    // 因此 ClassFlow 正常路径只需要轮询一个 URL，不再强制多打一枪 /result。
                    if let Some(result) = job.result {
                        return normalize_result(job_id, result, status_value);
                    }

                    // 兼容 2026-09-20 旧三段式协议：若服务端 completed 但状态资源没有
                    // 内嵌 result，再回退到 `/result`。这样服务端/客户端可以独立滚动升级。
                    break;
                }
                other => {
                    return Err(AppError::External(format!(
                        "远端 CapsWriter 返回未知 job 状态: job_id={job_id}, status={other}"
                    )));
                }
            }
        }

        let raw = self
            .get_json(format!(
                "{}/v1/transcriptions/{job_id}/result",
                self.base_url()
            ))
            .await?;
        let envelope =
            serde_json::from_value::<JobResourceResponse>(raw.clone()).map_err(|error| {
                AppError::External(format!(
                    "解析远端 CapsWriter 最终结果失败: job_id={job_id}, error={error}"
                ))
            })?;
        if envelope.status != "completed" {
            return Err(AppError::External(format!(
                "远端 CapsWriter 最终结果状态异常: job_id={job_id}, status={}, error={}",
                envelope.status,
                display_remote_error(envelope.error.as_ref())
            )));
        }
        let result = envelope.result.ok_or_else(|| {
            AppError::External(format!(
                "远端 CapsWriter completed 但缺少 result: job_id={job_id}"
            ))
        })?;
        normalize_result(job_id, result, raw)
    }
}

fn display_remote_error(error: Option<&Value>) -> String {
    let Some(error) = error else {
        return "unknown".to_string();
    };
    if let Some(message) = error.as_str() {
        return message.to_string();
    }
    if let Some(message) = error.get("message").and_then(Value::as_str) {
        return message.to_string();
    }
    error.to_string()
}

fn remote_error_retryable(error: Option<&Value>) -> bool {
    error
        .and_then(|value| value.get("retryable"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn is_retryable_http_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::REQUEST_TIMEOUT
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    ) || status.is_server_error()
}

fn normalize_result(
    job_id: &str,
    result: CapsWriterResult,
    raw_task_output: Value,
) -> AppResult<NormalizedTranscript> {
    let text_display = if result.text.trim().is_empty() {
        result.text_accu.clone()
    } else {
        result.text.clone()
    };
    let text_accu = if result.text_accu.trim().is_empty() {
        text_display.clone()
    } else {
        result.text_accu.clone()
    };
    if text_accu.trim().is_empty() {
        return Err(AppError::External(format!(
            "远端 CapsWriter 返回空文本: job_id={job_id}"
        )));
    }

    Ok(NormalizedTranscript {
        text_display,
        text_accu,
        tokens: result.tokens,
        timestamps: result.timestamps,
        duration_seconds: result.duration,
        raw_task_output,
    })
}

#[async_trait]
impl AsrProvider for RemoteCapsWriterAsrProvider {
    async fn transcribe_audio(&self, input: AsrInput) -> AppResult<NormalizedTranscript> {
        if let Some(saved_job_id) = input.resume_job_id.clone() {
            match self.wait_for_result(&input, &saved_job_id).await {
                Ok(result) => return Ok(result),
                Err(AppError::NotFound(_)) => {
                    input.report(AsrProgressEvent::JobInvalidated {
                        job_id: saved_job_id.clone(),
                        reason: "远端 Gateway 已无该 job，保留 M4A 并重新提交".to_string(),
                    });
                }
                Err(error) => return Err(error),
            }
        }

        let idempotency_key = format!("classflow:{}:{}", input.task_id, Uuid::new_v4());
        let job_id = self.submit_audio(&input, &idempotency_key).await?;
        self.wait_for_result(&input, &job_id).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use axum::{
        Json, Router,
        body::Bytes,
        extract::{Path, State},
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    use serde_json::{Value, json};
    use tempfile::tempdir;

    use crate::{
        asr::{provider::AsrProvider, types::AsrProgressEvent},
        config::AppConfig,
    };

    use super::{AsrInput, RemoteCapsWriterAsrProvider};

    #[derive(Clone, Default)]
    struct MockApiState {
        upload_body: Arc<Mutex<Vec<u8>>>,
        authorization: Arc<Mutex<Option<String>>>,
        access_id: Arc<Mutex<Option<String>>>,
        access_secret: Arc<Mutex<Option<String>>>,
        idempotency_key: Arc<Mutex<Option<String>>>,
        polls: Arc<AtomicUsize>,
        result_gets: Arc<AtomicUsize>,
    }

    async fn submit(
        State(state): State<MockApiState>,
        headers: HeaderMap,
        body: Bytes,
    ) -> (StatusCode, Json<Value>) {
        *state.upload_body.lock().expect("upload body lock") = body.to_vec();
        *state.authorization.lock().expect("authorization lock") = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned);
        *state.access_id.lock().expect("access id lock") = headers
            .get("cf-access-client-id")
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned);
        *state.access_secret.lock().expect("access secret lock") = headers
            .get("cf-access-client-secret")
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned);
        *state.idempotency_key.lock().expect("idempotency key lock") = headers
            .get("idempotency-key")
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned);
        (
            StatusCode::ACCEPTED,
            Json(json!({"id": "job-1", "status": "queued"})),
        )
    }

    async fn status(Path(job_id): Path<String>, State(state): State<MockApiState>) -> Json<Value> {
        assert_eq!(job_id, "job-1");
        let poll_index = state.polls.fetch_add(1, Ordering::SeqCst);
        if poll_index == 0 {
            Json(json!({"id": job_id, "status": "queued", "error": null}))
        } else if poll_index == 1 {
            Json(json!({"id": job_id, "status": "running", "error": null}))
        } else {
            Json(json!({
                "id": job_id,
                "status": "completed",
                "error": null,
                "result": {
                    "text": "远端识别成功",
                    "text_accu": "远端识别成功",
                    "duration": 12.5,
                    "tokens": ["远端", "识别", "成功"],
                    "timestamps": [0.0, 0.4, 0.9]
                }
            }))
        }
    }

    async fn result(Path(job_id): Path<String>, State(state): State<MockApiState>) -> Json<Value> {
        assert_eq!(job_id, "job-1");
        state.result_gets.fetch_add(1, Ordering::SeqCst);
        Json(json!({
            "id": job_id,
            "status": "completed",
            "error": null,
            "result": {
                "text": "远端识别成功",
                "text_accu": "远端识别成功",
                "duration": 12.5,
                "tokens": ["远端", "识别", "成功"],
                "timestamps": [0.0, 0.4, 0.9],
                "time_start": 1.0,
                "time_submit": 2.0,
                "time_complete": 3.0
            }
        }))
    }

    #[tokio::test]
    async fn should_upload_poll_and_normalize_remote_capswriter_result() {
        let state = MockApiState::default();
        let app = Router::new()
            .route("/v1/transcriptions", post(submit))
            .route("/v1/transcriptions/{job_id}", get(status))
            .route("/v1/transcriptions/{job_id}/result", get(result))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock API should bind");
        let addr = listener.local_addr().expect("mock API should have address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("mock API should serve");
        });

        let temp = tempdir().expect("tempdir should exist");
        let audio_path = temp.path().join("audio.m4a");
        tokio::fs::write(&audio_path, b"fake-m4a-body")
            .await
            .expect("test audio should be written");

        let mut config = AppConfig::from_env().expect("default config should parse");
        config.remote_capswriter_base_url = format!("http://{addr}");
        config.remote_capswriter_token = "caps-token".to_string();
        config.remote_capswriter_access_client_id = "access-id".to_string();
        config.remote_capswriter_access_client_secret = "access-secret".to_string();
        config.remote_capswriter_poll_interval_secs = 0.01;
        config.remote_capswriter_poll_timeout_secs = 5.0;
        config.remote_capswriter_request_timeout_secs = 5.0;
        config.remote_capswriter_upload_timeout_secs = 5.0;

        let provider = RemoteCapsWriterAsrProvider::new(Arc::new(config));
        let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel();
        let transcript = provider
            .transcribe_audio(AsrInput {
                audio_path,
                task_id: "classflow-task".to_string(),
                language: Some("zh".to_string()),
                context: None,
                resume_job_id: None,
                progress: Some(progress_tx),
            })
            .await
            .expect("remote transcription should succeed");

        assert_eq!(transcript.text_accu, "远端识别成功");
        assert_eq!(transcript.duration_seconds, 12.5);
        assert_eq!(transcript.tokens, vec!["远端", "识别", "成功"]);
        assert_eq!(transcript.timestamps, vec![0.0, 0.4, 0.9]);
        assert_eq!(
            *state.upload_body.lock().expect("upload body lock"),
            b"fake-m4a-body"
        );
        assert_eq!(
            state
                .authorization
                .lock()
                .expect("authorization lock")
                .as_deref(),
            Some("Bearer caps-token")
        );
        assert_eq!(
            state.access_id.lock().expect("access id lock").as_deref(),
            Some("access-id")
        );
        assert_eq!(
            state
                .access_secret
                .lock()
                .expect("access secret lock")
                .as_deref(),
            Some("access-secret")
        );
        assert!(
            state
                .idempotency_key
                .lock()
                .expect("idempotency key lock")
                .as_deref()
                .is_some_and(|value| value.starts_with("classflow:classflow-task:"))
        );
        assert!(state.polls.load(Ordering::SeqCst) >= 3);
        assert_eq!(state.result_gets.load(Ordering::SeqCst), 0);

        let events = std::iter::from_fn(|| progress_rx.try_recv().ok()).collect::<Vec<_>>();
        assert!(matches!(events.first(), Some(AsrProgressEvent::Uploading)));
        assert!(events.iter().any(|event| matches!(
            event,
            AsrProgressEvent::UploadProgress {
                transferred_bytes,
                total_bytes,
                ..
            } if *transferred_bytes == b"fake-m4a-body".len() as u64
                && *total_bytes == b"fake-m4a-body".len() as u64
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AsrProgressEvent::Submitted { job_id } if job_id == "job-1"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AsrProgressEvent::Queued { job_id } if job_id == "job-1"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AsrProgressEvent::Running { job_id } if job_id == "job-1"
        )));

        server.abort();
    }

    #[tokio::test]
    async fn should_resume_saved_remote_job_without_reuploading_audio() {
        let state = MockApiState::default();
        let app = Router::new()
            .route("/v1/transcriptions", post(submit))
            .route("/v1/transcriptions/{job_id}", get(status))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock API should bind");
        let addr = listener.local_addr().expect("mock API should have address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("mock API should serve");
        });

        let temp = tempdir().expect("tempdir should exist");
        let audio_path = temp.path().join("audio.m4a");
        tokio::fs::write(&audio_path, b"must-not-be-uploaded")
            .await
            .expect("test audio should be written");

        let mut config = AppConfig::from_env().expect("default config should parse");
        config.remote_capswriter_base_url = format!("http://{addr}");
        config.remote_capswriter_poll_interval_secs = 0.01;
        config.remote_capswriter_poll_timeout_secs = 5.0;
        config.remote_capswriter_request_timeout_secs = 5.0;

        let provider = RemoteCapsWriterAsrProvider::new(Arc::new(config));
        let transcript = provider
            .transcribe_audio(AsrInput {
                audio_path,
                task_id: "resume-task".to_string(),
                language: Some("zh".to_string()),
                context: None,
                resume_job_id: Some("job-1".to_string()),
                progress: None,
            })
            .await
            .expect("saved job should resume");

        assert_eq!(transcript.text_accu, "远端识别成功");
        assert!(
            state
                .upload_body
                .lock()
                .expect("upload body lock")
                .is_empty()
        );
        assert!(
            state
                .idempotency_key
                .lock()
                .expect("idempotency key lock")
                .is_none()
        );

        server.abort();
    }
}

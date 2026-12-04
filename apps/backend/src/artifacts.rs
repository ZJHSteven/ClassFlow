/*!
该模块负责“产物存取”。

当前实现提供三种后端：

1. `LocalArtifactStore`：开发与测试使用，直接把文件写到本地目录。
2. `R2ArtifactStore`：部署时使用 Cloudflare R2（通过 S3 兼容 API）。
3. `WorkerArtifactStore`：后端不直连对象存储，而是通过 Cloudflare Worker 私有接口写入 Worker 绑定的 R2。

这样分层之后：

1. 课程 Markdown / JSON 的业务逻辑不需要知道文件最终去了哪里。
2. 测试可以稳定落在本地临时目录，不依赖真实云存储。
*/

use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use aws_credential_types::Credentials;
use aws_sdk_s3::{Client as S3Client, primitives::ByteStream};
use reqwest::{Client as HttpClient, Url, redirect::Policy};
use tokio::{fs, io::AsyncWriteExt, sync::Semaphore};
use tracing::warn;

use crate::{
    config::{AppConfig, ArtifactStoreMode},
    error::{AppError, AppResult},
    models::StoredObject,
    network::NetworkHealthGate,
};

#[async_trait]
pub trait ArtifactStore: Send + Sync {
    async fn put_bytes(&self, path: &str, content_type: &str, bytes: Vec<u8>) -> AppResult<()>;
    async fn get_bytes(&self, path: &str) -> AppResult<StoredObject>;
    async fn delete(&self, path: &str) -> AppResult<()>;
}

pub async fn build_artifact_store(config: &AppConfig) -> AppResult<Arc<dyn ArtifactStore>> {
    match config.artifact_store_mode {
        ArtifactStoreMode::Local => Ok(Arc::new(LocalArtifactStore {
            root: config.local_artifact_root.clone(),
        })),
        ArtifactStoreMode::R2 => Ok(Arc::new(R2ArtifactStore::new(config).await?)),
        ArtifactStoreMode::Worker => Ok(Arc::new(WorkerArtifactStore::new(config)?)),
    }
}

pub struct NetworkAwareArtifactStore {
    inner: Arc<dyn ArtifactStore>,
    network_health: Arc<NetworkHealthGate>,
}

impl NetworkAwareArtifactStore {
    pub fn wrap(
        inner: Arc<dyn ArtifactStore>,
        network_health: Arc<NetworkHealthGate>,
    ) -> Arc<dyn ArtifactStore> {
        Arc::new(Self {
            inner,
            network_health,
        })
    }
}

#[async_trait]
impl ArtifactStore for NetworkAwareArtifactStore {
    async fn put_bytes(&self, path: &str, content_type: &str, bytes: Vec<u8>) -> AppResult<()> {
        loop {
            self.network_health.wait_until_ready("写入产物").await?;
            let result = self
                .inner
                .put_bytes(path, content_type, bytes.clone())
                .await;
            match result {
                Ok(()) => return Ok(()),
                Err(error) => {
                    if self
                        .network_health
                        .pause_if_network_error("写入产物", &error)
                        .await?
                    {
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }

    async fn get_bytes(&self, path: &str) -> AppResult<StoredObject> {
        loop {
            self.network_health.wait_until_ready("读取产物").await?;
            let result = self.inner.get_bytes(path).await;
            match result {
                Ok(object) => return Ok(object),
                Err(error) => {
                    if self
                        .network_health
                        .pause_if_network_error("读取产物", &error)
                        .await?
                    {
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }

    async fn delete(&self, path: &str) -> AppResult<()> {
        loop {
            self.network_health.wait_until_ready("删除产物").await?;
            let result = self.inner.delete(path).await;
            match result {
                Ok(()) => return Ok(()),
                Err(error) => {
                    if self
                        .network_health
                        .pause_if_network_error("删除产物", &error)
                        .await?
                    {
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }
}

pub struct LocalArtifactStore {
    root: PathBuf,
}

impl LocalArtifactStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// 限制本地 Artifact key 为相对路径。Windows 生产环境不能允许任意的
    /// ..、盘符、反斜杠或绝对路径从文件下载接口逃逸到配置/凭据目录。
    fn checked_path(&self, key: &str) -> AppResult<PathBuf> {
        if key.is_empty() || key.contains('\\') || key.contains(':') || key.contains('\0') {
            return Err(AppError::BadRequest("非法的本地产物路径".into()));
        }
        let path = Path::new(key);
        if !path
            .components()
            .all(|segment| matches!(segment, Component::Normal(_)))
        {
            return Err(AppError::BadRequest(
                "产物路径必须是无父目录跳转的相对路径".into(),
            ));
        }
        Ok(self.root.join(path))
    }

    /// 检查真实路径，进一步阻止本机留下的符号链接指向 Artifact 根目录以外。
    async fn ensure_path_inside_root(&self, target: &Path) -> AppResult<()> {
        let root = fs::canonicalize(&self.root).await?;
        let actual = fs::canonicalize(target).await?;
        if !actual.starts_with(root) {
            return Err(AppError::BadRequest("产物路径越出专用数据目录".into()));
        }
        Ok(())
    }
}

#[async_trait]
impl ArtifactStore for LocalArtifactStore {
    async fn put_bytes(&self, path: &str, _content_type: &str, bytes: Vec<u8>) -> AppResult<()> {
        let full_path = self.checked_path(path)?;
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent).await?;
            self.ensure_path_inside_root(parent).await?;
        }
        // 同一目录临时文件 + 原子替换：断电/进程中断不能留下半截的 course.md。
        // UUID 避免多个课程 Worker 写相同目录时踩到共同临时文件名。
        let scratch = full_path.with_file_name(format!(".classflow-{}.tmp", uuid::Uuid::new_v4()));
        let result: AppResult<()> = async {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&scratch)
                .await?;
            file.write_all(&bytes).await?;
            file.sync_all().await?;
            drop(file);
            fs::rename(&scratch, &full_path).await?;
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = fs::remove_file(&scratch).await;
        }
        result?;
        Ok(())
    }

    async fn get_bytes(&self, path: &str) -> AppResult<StoredObject> {
        let full_path = self.checked_path(path)?;
        if full_path.exists() {
            self.ensure_path_inside_root(&full_path).await?;
        }
        let bytes = fs::read(&full_path).await.map_err(|error| {
            AppError::NotFound(format!("未找到产物 {}: {}", full_path.display(), error))
        })?;

        let content_type = if path.ends_with(".md") {
            "text/markdown; charset=utf-8"
        } else if path.ends_with(".json") {
            "application/json; charset=utf-8"
        } else {
            "application/octet-stream"
        };

        Ok(StoredObject {
            content_type: content_type.to_string(),
            bytes,
        })
    }

    async fn delete(&self, path: &str) -> AppResult<()> {
        let full_path = self.checked_path(path)?;
        if full_path.exists() {
            self.ensure_path_inside_root(&full_path).await?;
        }
        match fs::remove_file(&full_path).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(AppError::Io(format!(
                "删除本地产物失败: path={}, error={error}",
                full_path.display()
            ))),
        }
    }
}

pub struct R2ArtifactStore {
    client: S3Client,
    bucket: String,
    semaphore: Arc<Semaphore>,
}

impl R2ArtifactStore {
    pub async fn new(config: &AppConfig) -> AppResult<Self> {
        if config.r2_bucket.is_empty()
            || config.r2_endpoint.is_empty()
            || config.r2_access_key_id.is_empty()
            || config.r2_secret_access_key.is_empty()
        {
            return Err(AppError::Config(
                "启用 R2 模式时，必须配置 CLASSFLOW_R2_BUCKET / ENDPOINT / ACCESS_KEY_ID / SECRET_ACCESS_KEY"
                    .to_string(),
            ));
        }

        let credentials = Credentials::new(
            config.r2_access_key_id.clone(),
            config.r2_secret_access_key.clone(),
            None,
            None,
            "classflow",
        );

        let shared_config = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .region(aws_config::Region::new(config.r2_region.clone()))
            .credentials_provider(credentials)
            .load()
            .await;

        let client = S3Client::from_conf(
            aws_sdk_s3::config::Builder::from(&shared_config)
                .endpoint_url(config.r2_endpoint.clone())
                .build(),
        );

        Ok(Self {
            client,
            bucket: config.r2_bucket.clone(),
            semaphore: Arc::new(Semaphore::new(config.r2_concurrency.max(1))),
        })
    }
}

#[async_trait]
impl ArtifactStore for R2ArtifactStore {
    async fn put_bytes(&self, path: &str, content_type: &str, bytes: Vec<u8>) -> AppResult<()> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|error| AppError::Internal(format!("R2 信号量获取失败: {error}")))?;

        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(path)
            .content_type(content_type)
            .body(ByteStream::from(bytes))
            .send()
            .await
            .map_err(|error| AppError::External(format!("R2 上传失败: {error}")))?;

        Ok(())
    }

    async fn get_bytes(&self, path: &str) -> AppResult<StoredObject> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|error| AppError::Internal(format!("R2 信号量获取失败: {error}")))?;

        let output = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(path)
            .send()
            .await
            .map_err(|error| AppError::NotFound(format!("R2 产物不存在或读取失败: {error}")))?;

        let content_type = output
            .content_type()
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = output
            .body
            .collect()
            .await
            .map_err(|error| AppError::External(format!("R2 响应读取失败: {error}")))?
            .into_bytes()
            .to_vec();

        Ok(StoredObject {
            content_type,
            bytes,
        })
    }

    async fn delete(&self, path: &str) -> AppResult<()> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|error| AppError::Internal(format!("R2 信号量获取失败: {error}")))?;

        self.client
            .delete_object()
            .bucket(&self.bucket)
            .key(path)
            .send()
            .await
            .map_err(|error| AppError::External(format!("R2 删除失败: {error}")))?;

        Ok(())
    }
}

pub struct WorkerArtifactStore {
    client: HttpClient,
    base_url: Url,
    token: String,
    access_client_id: Option<String>,
    access_client_secret: Option<String>,
    retry_attempts: u32,
    retry_wait: Duration,
}

impl WorkerArtifactStore {
    pub fn new(config: &AppConfig) -> AppResult<Self> {
        if config.artifact_proxy_base_url.trim().is_empty()
            || config.artifact_proxy_token.trim().is_empty()
        {
            return Err(AppError::Config(
                "启用 Worker 产物模式时，必须配置 CLASSFLOW_ARTIFACT_PROXY_BASE_URL / CLASSFLOW_ARTIFACT_PROXY_TOKEN"
                    .to_string(),
            ));
        }

        let base_url = Url::parse(&config.artifact_proxy_base_url).map_err(|error| {
            AppError::Config(format!(
                "CLASSFLOW_ARTIFACT_PROXY_BASE_URL 非法: {} ({error})",
                config.artifact_proxy_base_url
            ))
        })?;

        let access_client_id = non_empty_string(&config.artifact_proxy_access_client_id);
        let access_client_secret = non_empty_string(&config.artifact_proxy_access_client_secret);
        if access_client_id.is_some() != access_client_secret.is_some() {
            return Err(AppError::Config(
                "Worker 产物代理的 Cloudflare Access Service Token 配置不完整，CLASSFLOW_ARTIFACT_PROXY_ACCESS_CLIENT_ID 与 CLASSFLOW_ARTIFACT_PROXY_ACCESS_CLIENT_SECRET 必须同时存在"
                    .to_string(),
            ));
        }

        Ok(Self {
            client: HttpClient::builder()
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs_f64(
                    config.artifact_proxy_connect_timeout_secs.max(1.0),
                ))
                .timeout(Duration::from_secs_f64(
                    config.artifact_proxy_timeout_secs.max(1.0),
                ))
                .build()
                .unwrap_or_else(|_| HttpClient::new()),
            base_url,
            token: config.artifact_proxy_token.clone(),
            access_client_id,
            access_client_secret,
            retry_attempts: config.artifact_proxy_retry_attempts.max(1),
            retry_wait: Duration::from_secs_f64(config.artifact_proxy_retry_wait_secs.max(0.0)),
        })
    }

    fn build_object_url(&self, path: &str) -> AppResult<Url> {
        let mut url = self.base_url.clone();
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|()| AppError::Internal("Worker 产物 URL 不能作为路径前缀".to_string()))?;
            segments.pop_if_empty();
            segments.push("__classflow");
            segments.push("artifacts");
            for segment in path.split('/') {
                if segment.is_empty() {
                    continue;
                }
                segments.push(segment);
            }
        }
        Ok(url)
    }

    /**
     * 给“后端 -> Worker 私有产物接口”的请求统一追加鉴权头。
     *
     * 这里有两层鉴权：
     * 1. `Authorization: Bearer ...` 是 ClassFlow 自己的私有产物接口 token。
     * 2. `CF-Access-Client-*` 是 Cloudflare Access 保护 `workers.dev` 或自定义域名时需要的服务令牌。
     */
    fn apply_auth_headers(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let request = request.bearer_auth(&self.token);
        match (&self.access_client_id, &self.access_client_secret) {
            (Some(client_id), Some(client_secret)) => request
                .header("CF-Access-Client-Id", client_id)
                .header("CF-Access-Client-Secret", client_secret),
            _ => request,
        }
    }

    async fn send_with_retry<Builder>(
        &self,
        operation: &str,
        path: &str,
        mut build_request: Builder,
    ) -> AppResult<reqwest::Response>
    where
        Builder: FnMut(Url) -> reqwest::RequestBuilder,
    {
        let url = self.build_object_url(path)?;

        for attempt in 1..=self.retry_attempts {
            match build_request(url.clone()).send().await {
                Ok(response) => {
                    if !should_retry_status(response.status()) || attempt == self.retry_attempts {
                        return Ok(response);
                    }

                    let status = response.status();
                    let body = response.text().await.unwrap_or_default();
                    warn!(
                        operation,
                        path,
                        attempt,
                        total_attempts = self.retry_attempts,
                        status = %status,
                        body,
                        "Worker 产物请求收到可重试响应，准备重试"
                    );
                }
                Err(error) => {
                    let detail = format_reqwest_error(operation, url.as_str(), &error);
                    if !should_retry_reqwest_error(&error) || attempt == self.retry_attempts {
                        return Err(AppError::External(detail));
                    }

                    warn!(
                        operation,
                        path,
                        attempt,
                        total_attempts = self.retry_attempts,
                        error = detail,
                        "Worker 产物请求失败，准备重试"
                    );
                }
            }

            if !self.retry_wait.is_zero() {
                tokio::time::sleep(self.retry_wait).await;
            }
        }

        Err(AppError::Internal(format!(
            "Worker 产物 {operation} 进入了不可能到达的重试分支"
        )))
    }
}

#[async_trait]
impl ArtifactStore for WorkerArtifactStore {
    async fn put_bytes(&self, path: &str, content_type: &str, bytes: Vec<u8>) -> AppResult<()> {
        let request_url = self.build_object_url(path)?;
        let response = self
            .send_with_retry("写入", path, |url| {
                self.apply_auth_headers(self.client.put(url))
                    .header("Content-Type", content_type)
                    .body(bytes.clone())
            })
            .await?;

        let status = response.status().as_u16();
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let body = response.text().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(worker_response_error(
                "写入",
                path,
                request_url.as_str(),
                status,
                location.as_deref(),
                &body,
            ));
        }

        Ok(())
    }

    async fn get_bytes(&self, path: &str) -> AppResult<StoredObject> {
        let request_url = self.build_object_url(path)?;
        let response = self
            .send_with_retry("读取", path, |url| {
                self.apply_auth_headers(self.client.get(url))
            })
            .await?;

        let status = response.status().as_u16();
        if status == 404 {
            return Err(AppError::NotFound(format!("Worker 产物不存在: {path}")));
        }

        if !(200..300).contains(&status) {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            let body = response.text().await.unwrap_or_default();
            return Err(worker_response_error(
                "读取",
                path,
                request_url.as_str(),
                status,
                location.as_deref(),
                &body,
            ));
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = response.bytes().await?.to_vec();

        Ok(StoredObject {
            content_type,
            bytes,
        })
    }

    async fn delete(&self, path: &str) -> AppResult<()> {
        let request_url = self.build_object_url(path)?;
        let response = self
            .send_with_retry("删除", path, |url| {
                self.apply_auth_headers(self.client.delete(url))
            })
            .await?;

        let status = response.status().as_u16();
        if matches!(status, 200 | 202 | 204 | 404) {
            return Ok(());
        }

        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let body = response.text().await.unwrap_or_default();
        Err(worker_response_error(
            "删除",
            path,
            request_url.as_str(),
            status,
            location.as_deref(),
            &body,
        ))
    }
}

fn non_empty_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn worker_response_error(
    operation: &str,
    path: &str,
    url: &str,
    status: u16,
    location: Option<&str>,
    body: &str,
) -> AppError {
    let location_detail = location
        .filter(|value| !value.trim().is_empty())
        .map(|value| format!("，Location={value}"))
        .unwrap_or_default();
    AppError::External(format!(
        "Worker 产物{operation}失败，path={path}，url={url}，HTTP={status}{location_detail}，响应={body}"
    ))
}

fn should_retry_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 425 | 429) || status.is_server_error()
}

fn should_retry_reqwest_error(error: &reqwest::Error) -> bool {
    !error.is_builder() && !error.is_redirect()
}

fn format_reqwest_error(operation: &str, url: &str, error: &reqwest::Error) -> String {
    let reason = if error.is_timeout() {
        "请求超时"
    } else if error.is_connect() {
        "连接失败"
    } else if error.is_request() {
        "请求发送失败"
    } else if error.is_body() {
        "请求体读取失败"
    } else if error.is_decode() {
        "响应解码失败"
    } else {
        "未知请求错误"
    };

    format!("Worker 产物{operation}失败: url={url}, reason={reason}, error={error}")
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use axum::{
        Router,
        body::Bytes,
        extract::{Path, State},
        http::{HeaderMap, StatusCode, header::LOCATION},
        routing::put,
    };
    use tokio::net::TcpListener;

    use super::*;
    use crate::config::ArtifactStoreMode;

    #[tokio::test]
    async fn local_artifacts_should_reject_path_escape_and_preserve_previous_complete_file() {
        let temp = tempfile::tempdir().expect("临时目录");
        let store = LocalArtifactStore::new(temp.path().join("artifacts"));
        for invalid in [
            "../credentials.env",
            "/absolute/secret.json",
            "course/../../credentials.env",
            "C:/Windows/secrets.json",
            "course\\../../secrets.json",
            "",
        ] {
            assert!(
                store
                    .put_bytes(invalid, "text/plain", b"leak".to_vec())
                    .await
                    .is_err(),
                "非法路径应被拒绝: {invalid}"
            );
            assert!(store.get_bytes(invalid).await.is_err());
            assert!(store.delete(invalid).await.is_err());
        }
        let key = "2026-2027-1/实验诊断学/course.md";
        store
            .put_bytes(key, "text/markdown", b"first".to_vec())
            .await
            .expect("首次写入");
        store
            .put_bytes(key, "text/markdown", b"second".to_vec())
            .await
            .expect("必须允许原子替换");
        let object = store.get_bytes(key).await.expect("读取更新后的完整内容");
        assert_eq!(object.bytes, b"second");
        let parent = temp.path().join("artifacts/2026-2027-1/实验诊断学");
        let leftovers = std::fs::read_dir(parent).expect("目录").count();
        assert_eq!(leftovers, 1, "不应残留任何暂存文件");
    }

    fn test_config(base_url: &str) -> AppConfig {
        AppConfig {
            bind_addr: "127.0.0.1:0".parse().expect("测试地址应合法"),
            db_url: "sqlite://./tmp/test.db?mode=rwc".to_string(),
            bearer_token: "test-token".to_string(),
            default_semester: "2025-2026-2".to_string(),
            temp_root: PathBuf::from("./tmp"),
            local_artifact_root: PathBuf::from("./data/artifacts"),
            task_worker_count: 1,
            download_concurrency: 1,
            upload_concurrency: 1,
            transcribe_concurrency: 1,
            r2_concurrency: 1,
            cleanup_hours: 24,
            artifact_store_mode: ArtifactStoreMode::Worker,
            aria2_bin: "aria2c".to_string(),
            download_retry_attempts: 1,
            download_retry_wait_secs: 0.0,
            download_connect_timeout_secs: 5.0,
            download_timeout_secs: 30.0,
            download_split: 2,
            download_connections_per_server: 2,
            download_lowest_speed_limit_bytes: 0,
            asr_provider: "dashscope".to_string(),
            dashscope_api_key: String::new(),
            dashscope_model: "fun-asr-mtl".to_string(),
            dashscope_submit_url: String::new(),
            dashscope_task_url_template: String::new(),
            dashscope_upload_policy_url: String::new(),
            dashscope_request_timeout_secs: 30.0,
            dashscope_request_retry_attempts: 1,
            dashscope_request_retry_wait_secs: 0.0,
            upload_retry_attempts: 1,
            upload_retry_wait_secs: 0.0,
            upload_timeout_secs: 30.0,
            dashscope_poll_interval_secs: 1.0,
            dashscope_poll_timeout_secs: 30.0,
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
            artifact_proxy_base_url: base_url.to_string(),
            artifact_proxy_token: "proxy-token".to_string(),
            artifact_proxy_access_client_id: String::new(),
            artifact_proxy_access_client_secret: String::new(),
            artifact_proxy_connect_timeout_secs: 5.0,
            artifact_proxy_timeout_secs: 5.0,
            artifact_proxy_retry_attempts: 2,
            artifact_proxy_retry_wait_secs: 0.0,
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
            smartclass_session_file: PathBuf::from("./tmp/test-smartclass-session.json"),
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
            course_schedule_path: PathBuf::from("./config/class-schedule-lifeops.json"),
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
        }
    }

    #[test]
    fn worker_artifact_url_should_normalize_leading_and_duplicate_slashes() {
        let store = WorkerArtifactStore::new(&test_config("https://example.com/base/"))
            .expect("Worker store 应构造成功");

        let url = store
            .build_object_url("/semester//course///segment.json")
            .expect("产物 URL 应构造成功");

        assert_eq!(
            url.as_str(),
            "https://example.com/base/__classflow/artifacts/semester/course/segment.json"
        );
    }

    #[tokio::test]
    async fn worker_artifact_put_should_retry_transient_http_failure() {
        #[derive(Clone)]
        struct MockState {
            put_calls: Arc<AtomicUsize>,
        }

        async fn handle_put(
            State(state): State<MockState>,
            Path(path): Path<String>,
            headers: HeaderMap,
            body: Bytes,
        ) -> (StatusCode, &'static str) {
            assert_eq!(path, "semester/course/segment.md");
            assert_eq!(
                headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok()),
                Some("Bearer proxy-token")
            );
            assert_eq!(
                headers
                    .get("content-type")
                    .and_then(|value| value.to_str().ok()),
                Some("text/markdown; charset=utf-8")
            );
            assert_eq!(body.as_ref(), b"hello worker");

            let call_index = state.put_calls.fetch_add(1, Ordering::SeqCst);
            if call_index == 0 {
                (StatusCode::BAD_GATEWAY, "transient failure")
            } else {
                (StatusCode::CREATED, "ok")
            }
        }

        let state = MockState {
            put_calls: Arc::new(AtomicUsize::new(0)),
        };
        let app = Router::new()
            .route("/__classflow/artifacts/{*path}", put(handle_put))
            .with_state(state.clone());

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("测试监听器应启动成功");
        let addr = listener.local_addr().expect("监听地址应能读取成功");
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("测试 HTTP 服务应运行成功");
        });

        let mut config = test_config(&format!("http://{addr}/"));
        config.artifact_proxy_timeout_secs = Duration::from_secs(5).as_secs_f64();
        let store = WorkerArtifactStore::new(&config).expect("Worker store 应构造成功");

        store
            .put_bytes(
                "semester/course/segment.md",
                "text/markdown; charset=utf-8",
                b"hello worker".to_vec(),
            )
            .await
            .expect("第二次重试后应成功写入");

        assert_eq!(
            state.put_calls.load(Ordering::SeqCst),
            2,
            "首次 502 后应自动重试一次"
        );

        server.abort();
    }

    #[tokio::test]
    async fn worker_artifact_put_should_send_access_headers_and_stop_at_redirect() {
        async fn handle_put(
            headers: HeaderMap,
        ) -> (StatusCode, [(axum::http::HeaderName, &'static str); 1]) {
            assert_eq!(
                headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok()),
                Some("Bearer proxy-token")
            );
            assert_eq!(
                headers
                    .get("cf-access-client-id")
                    .and_then(|value| value.to_str().ok()),
                Some("client-id")
            );
            assert_eq!(
                headers
                    .get("cf-access-client-secret")
                    .and_then(|value| value.to_str().ok()),
                Some("client-secret")
            );

            (StatusCode::FOUND, [(LOCATION, "/cdn-cgi/access/login")])
        }

        let app = Router::new().route("/__classflow/artifacts/{*path}", put(handle_put));

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("测试监听器应启动成功");
        let addr = listener.local_addr().expect("监听地址应能读取成功");
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("测试 HTTP 服务应运行成功");
        });

        let mut config = test_config(&format!("http://{addr}/"));
        config.artifact_proxy_access_client_id = "client-id".to_string();
        config.artifact_proxy_access_client_secret = "client-secret".to_string();
        let store = WorkerArtifactStore::new(&config).expect("Worker store 应构造成功");

        let error = store
            .put_bytes(
                "semester/course/segment.md",
                "text/markdown; charset=utf-8",
                b"hello worker".to_vec(),
            )
            .await
            .expect_err("302 重定向应被保留下来并作为可诊断错误返回")
            .to_string();

        assert!(error.contains("HTTP=302"));
        assert!(error.contains("Location=/cdn-cgi/access/login"));
        assert!(error.contains("path=semester/course/segment.md"));
        assert!(error.contains("/__classflow/artifacts/semester/course/segment.md"));

        server.abort();
    }
}

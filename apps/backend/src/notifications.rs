/*!
持久化流水线通知 outbox。

业务 worker 只负责把关键事件写入 SQLite；本模块只负责异步投递。这样 webhook、
邮件或其他推送渠道临时故障时，下载、ASR、Notes 主链不会被反向拖失败。
*/

use std::time::Duration;

use reqwest::Client;
use serde_json::{Value, json};
use tokio::time::sleep;
use tracing::{info, warn};

use crate::{
    app::AppState,
    error::{AppError, AppResult},
    models::StageEventRecord,
};

pub fn spawn_notification_worker(state: AppState) {
    if !state.config.notifications_enabled {
        info!("ClassFlow 通知 worker 未启用");
        return;
    }
    if state.config.notification_webhook_url.trim().is_empty() {
        warn!("通知 worker 已启用但 CLASSFLOW_NOTIFICATION_WEBHOOK_URL 为空，暂不启动投递");
        return;
    }

    tokio::spawn(async move {
        let interval =
            Duration::from_secs_f64(state.config.notification_poll_interval_secs.max(5.0));
        loop {
            if let Err(error) = run_notification_cycle(&state).await {
                warn!("通知 worker 单轮执行失败: {}", error);
            }
            sleep(interval).await;
        }
    });
}

pub async fn run_notification_cycle(state: &AppState) -> AppResult<()> {
    let events = state.repo.list_deliverable_stage_events(20).await?;
    if events.is_empty() {
        return Ok(());
    }

    let client = Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(AppError::from)?;

    for event in events {
        match deliver_event(&client, state, &event).await {
            Ok(()) => {
                state.repo.mark_stage_event_sent(event.id).await?;
                info!(
                    "流水线通知已投递: event_key={}, title={}",
                    event.event_key, event.title
                );
            }
            Err(error) => {
                state
                    .repo
                    .mark_stage_event_delivery_failed(
                        event.id,
                        &error.to_string(),
                        state.config.notification_max_attempts,
                    )
                    .await?;
                warn!(
                    "流水线通知投递失败，将按 outbox 策略重试: event_key={}, error={}",
                    event.event_key, error
                );
            }
        }
    }
    Ok(())
}

async fn deliver_event(
    client: &Client,
    state: &AppState,
    event: &StageEventRecord,
) -> AppResult<()> {
    let access_client_id = state.config.artifact_proxy_access_client_id.trim();
    let access_client_secret = state.config.artifact_proxy_access_client_secret.trim();
    if access_client_id.is_empty() != access_client_secret.is_empty() {
        return Err(AppError::Config(
            "通知 webhook 的 Cloudflare Access Service Token 配置不完整".to_string(),
        ));
    }

    let mut request = client
        .post(state.config.notification_webhook_url.trim())
        .json(&json!({
            "event_key": event.event_key,
            "source_kind": event.source_kind,
            "source_id": event.source_id,
            "stage": event.stage,
            "outcome": event.outcome,
            "title": event.title,
            "message": event.message,
            "payload": event.payload,
            "created_at": event.created_at,
        }));

    // 默认复用 ClassFlow backend 自己的 Bearer Token，避免 N1 再维护第二枚等价凭据。
    // 如果历史部署显式设置了 CLASSFLOW_NOTIFICATION_WEBHOOK_TOKEN，则继续尊重该值。
    let webhook_token = if state.config.notification_webhook_token.trim().is_empty() {
        state.config.bearer_token.trim()
    } else {
        state.config.notification_webhook_token.trim()
    };
    if !webhook_token.is_empty() {
        request = request.bearer_auth(webhook_token);
    }
    if !access_client_id.is_empty() {
        request = request
            .header("CF-Access-Client-Id", access_client_id)
            .header("CF-Access-Client-Secret", access_client_secret);
    }

    let response = request.send().await?;
    if response.status().is_success() {
        // HTTP 200 只代表 Worker 接收了请求。
        // 如果手机订阅已失效/不存在，过去 sent=0 也会在 outbox 中被错误标记 sent。
        let ack: Value = response.json().await?;
        return confirm_web_push_ack(&ack);
    }

    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    Err(AppError::Internal(format!(
        "通知 webhook 返回 HTTP {}: {}",
        status,
        body.chars().take(180).collect::<String>()
    )))
}

/// 只有至少一个推送端点接受了消息才确认通知发出；
/// 即使成功也不宣称 iPhone 已显示系统横幅（APNs/设备仍有最终决定权）。
fn confirm_web_push_ack(ack: &Value) -> AppResult<()> {
    if ack.get("accepted").and_then(Value::as_bool) != Some(true)
        || ack.get("suppressed").and_then(Value::as_bool) != Some(false)
    {
        return Err(AppError::External("通知网关没有接受实际推送".into()));
    }
    let sent = ack.get("sent").and_then(Value::as_u64).unwrap_or(0);
    if sent == 0 {
        let subscribers = ack
            .get("subscriptions")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        return Err(AppError::External(format!(
            "通知网关返回 200，但没有向任何设备成功推送（订阅设备数={subscribers}）"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::confirm_web_push_ack;
    use crate::repository::notification_retry_delay_secs;
    use serde_json::json;

    #[test]
    fn retry_backoff_should_grow_and_cap_at_one_hour() {
        assert_eq!(notification_retry_delay_secs(1), 30);
        assert_eq!(notification_retry_delay_secs(2), 60);
        assert_eq!(notification_retry_delay_secs(3), 120);
        assert_eq!(notification_retry_delay_secs(20), 3600);
    }

    #[test]
    fn webhook_http_200_should_not_be_mistaken_for_device_delivery() {
        assert!(
            confirm_web_push_ack(&json!({
                "accepted": true, "suppressed": false, "subscriptions": 1, "sent": 1
            }))
            .is_ok()
        );
        assert!(
            confirm_web_push_ack(&json!({
                "accepted": true, "suppressed": false, "subscriptions": 0, "sent": 0
            }))
            .is_err()
        );
        assert!(
            confirm_web_push_ack(&json!({
                "accepted": true, "suppressed": true, "subscriptions": 1, "sent": 0
            }))
            .is_err()
        );
        assert!(confirm_web_push_ack(&json!({"accepted": true})).is_err());
    }
}

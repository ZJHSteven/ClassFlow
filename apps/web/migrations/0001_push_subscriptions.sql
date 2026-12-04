-- ClassFlow Web Push subscriptions; 每条 endpoint 独立写入，避免失效清理覆盖新登记。
-- 索引仅用于排查历史记录，正常发送时当前仍扫描少量活跃订阅。
CREATE TABLE IF NOT EXISTS push_subscriptions (
    id TEXT PRIMARY KEY,
    endpoint TEXT NOT NULL UNIQUE,
    p256dh TEXT NOT NULL,
    auth TEXT NOT NULL,
    expiration_time INTEGER,
    user_agent TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_push_subscriptions_updated
    ON push_subscriptions(updated_at);

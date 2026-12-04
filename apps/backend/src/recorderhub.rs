/*!
RecorderHub 音轨交接：在 ClassFlow 清理临时任务目录**之前**保护真实 M4A。

ClassFlow以前为了N1的8GB磁盘预算，转录成功就删除整个临时目录。
现在要求把真实课堂录音交给 RecorderHub，必须先解决跨系统事务问题：

1. 在本地磁盘建立 M4A 的硬链接，不复制几十 MB 媒体数据；
2. 如果硬链接不可用，先复制至 *.partial，再原子改名，避免半成品被导入；
3. 计算 SHA-256，确认存活的归档入口与原文件字节相同；
4. **归档队列入库成功后**，才允许原有 Worker 清理 jobs/<task_id>；
5. 后续由 RecorderHub Worker 独立校验接管成功并删除这个待办硬链接。

这一步只负责可靠保存，不直接启动耗GPU的 Forced Aligner：
常规ASR和历史时间轴补齐仍共用现有 CapsWriter 队列，不拖慢常驻 Daemon。
*/

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tracing::warn;

use crate::{
    app::AppState,
    error::{AppError, AppResult},
};

/// 把当前任务M4A纳入可重试归档队列。不会复制一整段PCM或WAV进数据库。
pub async fn preserve_audio_before_cleanup(
    state: &AppState,
    task_id: &str,
    course_key: &str,
    original: &Path,
) -> AppResult<PathBuf> {
    if !tokio::fs::try_exists(original).await? {
        return Err(AppError::Io(format!(
            "RecorderHub 归档前缺少原始音轨，不允许丢弃检查点: {}",
            original.display()
        )));
    }
    let parent = state
        .config
        .local_artifact_root
        .parent()
        .unwrap_or(&state.config.local_artifact_root);
    let spool_dir = parent.join("recorderhub-pending");
    tokio::fs::create_dir_all(&spool_dir).await?;
    let destination = spool_dir.join(format!("{task_id}.m4a"));
    let expected_hash = sha256_file(original).await?;

    if !tokio::fs::try_exists(&destination).await? {
        if let Err(link_error) = tokio::fs::hard_link(original, &destination).await {
            // NTFS同卷硬链接通常可用；不同卷或者受安全策略限制时安全回退。
            // 使用临时文件并在完整拷贝后原子改名，不让下游看到半个M4A。
            warn!("RecorderHub 无法硬链接，使用原子复制: {link_error}");
            let partial = spool_dir.join(format!("{task_id}.partial-{}", std::process::id()));
            tokio::fs::copy(original, &partial).await?;
            let candidate_hash = sha256_file(&partial).await?;
            if candidate_hash != expected_hash {
                let _ = tokio::fs::remove_file(&partial).await;
                return Err(AppError::Io(
                    "RecorderHub 音频复制哈希不一致，拒绝清理源音轨".into(),
                ));
            }
            tokio::fs::rename(&partial, &destination).await?;
        }
    }

    if sha256_file(&destination).await? != expected_hash {
        return Err(AppError::Io(format!(
            "RecorderHub 待归档M4A已存在但SHA256不同，拒绝覆盖: {}",
            destination.display()
        )));
    }
    state
        .repo
        .enqueue_recorderhub_audio(
            task_id,
            course_key,
            &destination.to_string_lossy(),
            &expected_hash,
        )
        .await?;
    Ok(destination)
}

/// 64KiB分片求SHA256，避免将大音频一次性读入Rust Worker内存。
async fn sha256_file(path: &Path) -> AppResult<String> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 65_536];
    loop {
        let size = file.read(&mut buffer).await?;
        if size == 0 {
            break;
        }
        digest.update(&buffer[..size]);
    }
    Ok(hex::encode(digest.finalize()))
}

/*!
该文件只保留“程序入口”这一件事：

1. 初始化日志。
2. 从环境变量读取配置。
3. 构建数据库、对象存储、任务执行器与 HTTP 路由。
4. 启动后台任务 worker，并托管 axum 服务。

之所以把真正的业务逻辑放到 `lib.rs` 里，是为了后续测试时可以直接复用同一套构建函数，
避免把逻辑写死在 `main` 导致集成测试很难启动完整应用。
*/

use backend::{AppConfig, run_api_only, run_server, run_worker_once};

/// 该工具主要供定时计划任务和 Agent 调用，所以帮助文本必须与实现同步。
/// 独立 Worker 与常驻 API 使用同一个 SQLite，但不能与旧 N100 生产双主。
const HELP: &str = r#"ClassFlow backend

用法：
  backend.exe [--combined|--api|--worker-once|--auth-check]
  backend.exe --help

模式：
  --combined       原 N100 兼容模式：API/下载/ASR/Notes/邮件全常驻（默认）
  --api            只运行 HTTP API；任务只写入 SQLite，后台任务由独立 Worker 消费
  --worker-once    一次性扫描 Smart Class、处理积压任务与笔记/通知，然后主动退出
                   建议每10分钟用 Windows 计划任务启动并启用 IgnoreNew 单实例
  --auth-check     用真实 GetMyVideoList 业务 API 检查 Cookie，打印结果后退出
                   注意：有效登录探针不保证服务器续期 Cookie
  --help, -h      显示帮助

数据与部署：
  环境变量 CLASSFLOW_DB_URL、CLASSFLOW_SMARTCLASS_SESSION_FILE、
  CLASSFLOW_ARTIFACT_STORE_MODE、CLASSFLOW_LOCAL_ARTIFACT_ROOT 等见配置。
  正式生产程序安装在 D:\App\ClassFlow；源码在 D:\Workspace\ClassFlow。
"#;

#[tokio::main]
async fn main() -> Result<(), backend::AppError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = match args.as_slice() {
        [] => "combined",
        [s] if s == "--combined" => "combined",
        [s] if s == "--api" => "api",
        [s] if s == "--worker-once" => "worker",
        [s] if s == "--auth-check" => "auth",
        [s] if s == "--help" || s == "-h" => {
            print!("{HELP}");
            return Ok(());
        }
        _ => {
            return Err(backend::AppError::Config(
                "参数不支持，使用 backend.exe --help 查看正确调用方式".into(),
            ));
        }
    };
    let config = AppConfig::from_env()?;
    match mode {
        "api" => run_api_only(config).await,
        "worker" => run_worker_once(config).await,
        "auth" => {
            let manager = backend::smartclass_session::SmartClassSessionManager::new(
                std::sync::Arc::new(config),
            )
            .await?;
            let status = manager.auth_status().await;
            println!(
                "smartclass_authenticated={} session_present={}",
                status.authenticated, status.session_present
            );
            if status.authenticated {
                Ok(())
            } else {
                Err(backend::AppError::Unauthorized)
            }
        }
        _ => run_server(config).await,
    }
}

/*!
该文件只保留“程序入口”这一件事：

1. 初始化日志。
2. 从环境变量读取配置。
3. 构建数据库、对象存储、任务执行器与 HTTP 路由。
4. 启动后台任务 worker，并托管 axum 服务。

之所以把真正的业务逻辑放到 `lib.rs` 里，是为了后续测试时可以直接复用同一套构建函数，
避免把逻辑写死在 `main` 导致集成测试很难启动完整应用。
*/

use std::collections::BTreeMap;

use backend::{
    AppConfig, AppError, run_api_only, run_course_worker, run_daemon, run_housekeeping_once,
    run_scan_once, run_server, run_worker_once,
};

/// 该工具主要供定时计划任务和 Agent 调用，所以帮助文本必须与实现同步。
/// 独立 Worker 与常驻 API 使用同一个 SQLite，但不能与旧 N100 生产双主。
const HELP: &str = r#"ClassFlow backend

用法：
  backend.exe [--daemon|--api|--combined]
  backend.exe --course-worker <course_key_utf8_hex>
  backend.exe [--scan-once|--housekeeping-once|--auth-check]
  backend.exe --help

模式：
  --daemon         正式推荐模式：轻量HTTP API+内部10分钟调度（默认）
                   Windows任务计划程序只托管这一项进程；发生故障时重新拉起
                   CLASSFLOW_TASK_WORKER_COUNT 设置同时执行课程数，最多10门
                   空闲时不预创建 Worker；每节课的 aria2 Range 下载可独立并发
                   Windows本地CapsWriter回环提交不使用历史跨机音频上传限流
                   实际GPU转录吞吐由CapsWriter Gateway自身的工作队列决定
                   单次课堂可在一个OS进程内并发转录最多3个45分钟片段，
                   课程合并稿的写入与片段完成标记以Mutex原子边界串行提交
                   如设置CLASSFLOW_RECORDERHUB_BACKFILL_SCRIPT：
                     Daemon每30分钟按需导入最多2堂未归档课堂的原文
                   如设置CLASSFLOW_RECORDERHUB_AUDIO_SCRIPT：
                     Daemon每10分钟检查一次，每次最多启动1条历史音轨补齐进程，
                     普通CapsWriter ASR工作繁忙时让路，不擅自伪造时间轴
                   如设置CLASSFLOW_CANONICAL_MARKDOWN_SCRIPT：
                     Daemon按需把完整课堂ASR及已生成Notes、摘要校验落盘，
                     SQLite仅登记各MD文件路径及SHA256；不伪造未生成的Notes
                   CLASSFLOW_PYTHON_BIN 指定这些临时脚本的Python解释器绝对路径，
                   不依赖Windows Task Scheduler运行环境的PATH。
  --course-worker  指定课程独立子进程，参数是UTF-8课程键的十六进制编码
                   避免Windows进程参数中的中文课程名经PowerShell/代理时损坏
                   每门课程处理后退出；并行课程数量由Daemon内部控制
  --scan-once      独立短寿命扫描进程；由Daemon内部调度，不注册计划任务
  --housekeeping-once  独立处理Notes、课表、摘要邮件和Push并退出
  --combined       历史兼容模式，所有后台轮询在单一进程内，正式部署不使用
  --api            仅调试HTTP API；任务写入SQLite但不自动处理
  --worker-once    历史一次性批处理入口；正式部署使用课程独立Worker
  --auth-check     用真实 GetMyVideoList 业务 API 检查 Cookie，打印结果后退出
                   注意：有效登录探针不保证服务器续期 Cookie
  --help, -h      显示帮助

数据与部署：
  内部历史阶段 uploading_audio 为兼容旧SQLite断点保留，用户界面显示为ASR转录，
  无需再将本机回环HTTP音频交付称为跨校园网的“上传任务”。
  先读取当前工作目录 config/backend.env 与 config/windows-overrides.env，
  再应用进程环境变量的显式覆盖值。无须常驻 PowerShell 包装进程。
  环境变量 CLASSFLOW_DB_URL、CLASSFLOW_SMARTCLASS_SESSION_FILE、
  CLASSFLOW_ARTIFACT_STORE_MODE、CLASSFLOW_LOCAL_ARTIFACT_ROOT 等见配置。
  正式生产程序安装在 D:\App\ClassFlow；源码在 D:\Workspace\ClassFlow。
  D:\AppData\ClassFlow\production 目录需要 cutover-approved.flag 才允许启动，
  防止 N100 仍为主服务器时被计划任务意外启动造成双写。
"#;

/// 仅识别 KEY=VALUE，不执行任何 Shell 或 PowerShell 插值。
/// 同一 key 后加载的 Windows 覆盖前加载的原始业务配置。
fn parse_config_env(contents: &str, values: &mut BTreeMap<String, String>) -> Result<(), AppError> {
    for line in contents.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| AppError::Config("本地环境配置包含格式错误的一行".into()))?;
        if !key.starts_with("CLASSFLOW_")
            || !key
                .bytes()
                .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == b'_')
        {
            return Err(AppError::Config(
                "本地环境配置只允许 CLASSFLOW_* 变量".into(),
            ));
        }
        let value = value.trim();
        let value = if value.len() >= 2
            && ((value.starts_with('"') && value.ends_with('"'))
                || (value.starts_with('\'') && value.ends_with('\'')))
        {
            &value[1..value.len() - 1]
        } else {
            value
        };
        values.insert(key.to_string(), value.to_string());
    }
    Ok(())
}

/// 计划任务直接运行 backend.exe，无额外 PowerShell 常驻内存成本。
///
/// 安全边界：此函数必须在 tokio Runtime 创建前执行，此时尚无后台线程。
/// Windows Rust 2024 将 set_var 标为 unsafe 是为避免多线程修改环境变量的数据竞争。
fn bootstrap_private_config() -> Result<(), AppError> {
    let working_dir = std::env::current_dir()?;
    #[cfg(windows)]
    {
        // canonicalize 消除 Windows 长路径 \\?\ 前缀和普通路径写法的差异；
        // 无论由任务计划还是终端调用，都不得从 APP 程序目录直接启动一个
        // 意外使用默认 SQLite 路径的第二套生产后端。
        let actual = std::fs::canonicalize(&working_dir)?;
        let production = std::fs::canonicalize(r"D:\AppData\ClassFlow\production")?;
        let is_production_dir = actual
            .to_string_lossy()
            .eq_ignore_ascii_case(&production.to_string_lossy());
        let exe = std::fs::canonicalize(std::env::current_exe()?)?;
        let expected_exe = std::fs::canonicalize(r"D:\App\ClassFlow\backend.exe").ok();
        let is_production_exe = expected_exe.as_ref().is_some_and(|expected| {
            exe.to_string_lossy()
                .eq_ignore_ascii_case(&expected.to_string_lossy())
        });
        if is_production_exe && !is_production_dir {
            return Err(AppError::Config(
                "正式 ClassFlow 可执行文件必须从指定的生产数据目录启动，拒绝隐式创建第二份 SQLite"
                    .into(),
            ));
        }
        if is_production_dir && !working_dir.join("cutover-approved.flag").exists() {
            return Err(AppError::Config(
                "尚未完成 N100→Windows 单主切换验收，拒绝启动生产实例".into(),
            ));
        }
    }
    let mut values = BTreeMap::new();
    for name in ["backend.env", "windows-overrides.env"] {
        let path = working_dir.join("config").join(name);
        match std::fs::read_to_string(&path) {
            Ok(contents) => parse_config_env(&contents, &mut values)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(AppError::Io(format!(
                    "读取本地配置失败 {}: {error}",
                    path.display()
                )));
            }
        }
    }
    for (key, value) in values {
        if std::env::var_os(&key).is_none() {
            // SAFETY: 只在同步 main 中、Tokio/其他应用线程启动之前操作进程环境，
            // 不执行外部命令、不打印凭据、不向机器级环境变量泄露认证信息。
            unsafe {
                std::env::set_var(key, value);
            }
        }
    }
    Ok(())
}

fn main() -> Result<(), AppError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = match args.as_slice() {
        [] => "daemon",
        [s] if s == "--daemon" => "daemon",
        [s, _] if s == "--course-worker" => "course",
        [s] if s == "--scan-once" => "scan",
        [s] if s == "--housekeeping-once" => "housekeeping",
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
    bootstrap_private_config()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| AppError::Internal(format!("Tokio Runtime 初始化失败: {error}")))?;
    let course_key = if mode == "course" {
        Some(decode_course_key_arg(&args[1])?)
    } else {
        None
    };
    runtime.block_on(async_main(mode, course_key.as_deref()))
}

fn decode_course_key_arg(encoded: &str) -> Result<String, AppError> {
    if encoded.len() > 4096 || encoded.is_empty() {
        return Err(AppError::BadRequest("课程键长度不合法".into()));
    }
    let bytes = hex::decode(encoded)
        .map_err(|_| AppError::BadRequest("课程键必须是UTF-8的十六进制编码".into()))?;
    String::from_utf8(bytes).map_err(|_| AppError::BadRequest("课程键包含无效UTF-8".into()))
}

async fn async_main(mode: &str, course_key: Option<&str>) -> Result<(), AppError> {
    let config = AppConfig::from_env()?;
    match mode {
        "daemon" => run_daemon(config).await,
        "course" => run_course_worker(config, course_key.unwrap_or_default()).await,
        "scan" => run_scan_once(config).await,
        "housekeeping" => run_housekeeping_once(config).await,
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

#[cfg(test)]
mod bootstrap_tests {
    use super::*;

    #[test]
    fn windows_course_argument_round_trips_chinese_without_shell_encoding() {
        let key = "2026-2027-1|2026-12-04|神经系统|杨凤蕊";
        let encoded = hex::encode(key.as_bytes());
        assert!(encoded.is_ascii());
        assert_eq!(decode_course_key_arg(&encoded).unwrap(), key);
        assert!(decode_course_key_arg("课程名").is_err());
    }

    #[test]
    fn windows_config_overrides_linux_without_interpreting_shell_text() {
        let mut variables = BTreeMap::new();
        parse_config_env(
            "CLASSFLOW_TASK_WORKER_COUNT=2\nCLASSFLOW_TEMP_ROOT=/linux/tmp\n",
            &mut variables,
        )
        .expect("源配置");
        parse_config_env(
            "CLASSFLOW_TASK_WORKER_COUNT=4\nCLASSFLOW_TEMP_ROOT=\"D:/AppData/Path With Space\"\nCLASSFLOW_TEST_VALUE=$(whoami)\n",
            &mut variables,
        ).expect("Windows 配置");
        assert_eq!(
            variables
                .get("CLASSFLOW_TASK_WORKER_COUNT")
                .map(String::as_str),
            Some("4")
        );
        assert_eq!(
            variables.get("CLASSFLOW_TEMP_ROOT").map(String::as_str),
            Some("D:/AppData/Path With Space")
        );
        assert_eq!(
            variables.get("CLASSFLOW_TEST_VALUE").map(String::as_str),
            Some("$(whoami)")
        );
        assert!(parse_config_env("PATH=malicious", &mut variables).is_err());
    }
}

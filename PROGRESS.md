# 2026-12-05 03:06｜异常中断恢复后的正式上线验收

- 通过 `devspace-audit recover`（同一聊天的完整15页审计），确认中断前最后一个动作为修复Windows安全切换器的CLI帮助校验，之前的三次尝试均未改变正式backend.exe。恢复时生产唯一Daemon仍为旧二进制，正常运行；历史15条跨机502/524上传失败都已成功重试。
- 验证新版 `activate-release-when-idle.ps1` PowerShell语法、`-CheckOnly`、Python八项测试后，Git提交 `5202eed`；修复脚本改为核对本地Release CLI --help包含相关环境变量，避免旧 `-notmatch` 判断误报。于03:02在完全空闲窗口、预先SQLite备份条件下完成唯一Daemon切换：`IDLE_UPGRADE_SUCCESS`、HTTP健康ok；正式 `D:\App\ClassFlow\backend.exe` SHA256为 `DB51957161117573F7DA8A3E66450D3E64FF1038F19C7A507D84B895EFE53AD5`，Windows计划任务仍只有一个ClassFlow-Daemon，PID71828，工作集约17.7MiB。
- 生产365个任务成功，原HTTP502/524迁移故障全部消除；80个Notes全为succeeded。余10个failed均为历史永久404的8段和旧阿里云无有效片段的2段，明确不误判为迁移失败。
- RecorderHub完整文本已收录152堂、部分原文3堂；使用已有本机CapsWriter forced timestamps并经RecorderHub真实落盘核验后，已成功恢复至少2段音轨时间轴。第一条recording_id784、keep_audio=1、音频可读、781条带实际时间戳的utterances。其余约340片段仍是低优先级慢回填，不可声称全部完成；剩余原M4A保留在 `production/data/recorderhub-pending` 中，独立跨进程锁阻止重复对齐。
- Canonical Markdown索引152份完整课堂ASR、79份notes.md和79份summary.md（另一堂有历史缺片段，不能虚构完整ASR）。在Rust新版正式上线后，生产数据库先全量SQLite一致性备份 `classflow-before-production-compact-20261205-0304.db`，再逐条SHA校验79Notes+79摘要+365段ASR JSON后清空重复SQLite正文108,006,013字节。生产受保护API的asr/notes/summary全部HTTP200且与Markdown字节一致；`VACUUM`让数据库从130,031,616字节降为20,860,928字节，实际回收109,170,688字节，quick_check=ok。1条不完整课堂Notes保留原SQLite正文。
- Cloudflare Worker `classflow-web`新增“下载课后摘要”功能，前端45 tests/build/lint与wrangler --dry-run通过，正式已部署版本 `a2a0aee0-7c23-4f58-b14a-74b03202b91f`。用户自定义域名被Cloudflare Access保护，未登录的公网HTTP返回登录页，不能据此得出资源未部署。
- R2原旧桶988对象**仍保留为最后回滚保障**，目前不应提前清桶：历史音频还有大批片段待恢复，部分课程缺原素材；本地旧segment/manifest也仍保留等待完全确认新的三份MD和RecordHub/离线阅读消费能力。

## 实际尚需完成

1. 由目前已经上线的ClassFlow Daemon继续运行低优先级历史音频对齐，持续核查RecorderHub导入的utterances和真实音频SHA，并对永久404明确标注无音频，不造时间轴。
2. 验证GitHub课堂离线回退、Cloudflare Access授权后的线上前端、旧R2所有备份条目的本地对应；待真正全量验收后方可移除旧segment/manifest重复产物及清空R2桶。
3. 同课内三片段并发代码已经部署并通过自动化测试；由于当前没有新的三段同堂待跑，仍需等待自然出现的三段课堂，才能观察真实满载效果，不能把单元测试冒充十门真实压力测试。

---

# 2026-12-05 01:09｜ClassFlow自动归档、片段并发与存储去重进度

- 生产仍是唯一的Windows ClassFlow-Daemon，N100已停止；15条N100 HTTP502/524传输失败通过官方API全部重新入队，8个课堂Worker并行，Gateway GPU仍串行执行；8条确实无视频的旧任务及2条旧阿里云无有效片段任务不重试。
- RecorderHub已通过官方CLI真实收录146堂课的历史ASR正文：143堂全部分段成功、3堂旧残缺内容标记为不完整；另1条SmokeTest明确标记测试，不计正式课堂。记录保留日期、课程、老师、用途、备注、标签，未取得音频者明确无逐字时间轴；课表暂无可信教室字段，不虚构具体地点。
- 旧版15条补跑正执行期间，临时工具capture-running-audio.py已运行：为audio.m4a在NTFS同卷建立硬链接，旧Worker清理任务缓存后仍有音轨供RecorderHub对齐。新Rust版直接在M4A清理前做硬链接/原子回退复制、SHA256验证并登记recorderhub_audio_queue，失败阻止丢弃原音轨。
- 新版一个course_key仍只有一个OS进程，但进程内最多3段45分钟录像并行下载/ASR；课程合并稿及成功状态由共享Mutex串行提交。Daemon同时最多10个课程，HTTP Range每视频8路独立。
- 后台recorderhub-audio-backfill.py每轮只补一个片段，优先消费已保护M4A，否则只对真实可用的SmartClass MP4取音轨；通过本机CapsWriter的forced时间轴产生真实SRT，使用RecorderHub import-srt及真实音频和时间轴检验结果。GPU忙则让路，旧视频404/410则保留无时间轴文本；Daemon每10分钟低开销检查一次。代码已写且做隔离测试，当前生产旧Worker仍在完成15条补跑，尚未热替换。
- 现已把144堂完整ASR定位到唯一merged/course.md，导出71份notes.md和71份summary.md，保存路径及SHA索引。另一堂尚未完结课程暂不导出Notes。前端新增摘要下载，后端从Canonical磁盘文件恢复SQLite已清空的Notes/summary正文并验证哈希，适配未来重发邮件和GitHub重新发布。
- SQLite去重先在隔离副本演练：在修复数据冲突后，71份Notes/摘要和360条已成功任务分段JSON逐项对应验证，可从SQLite清理约106.6MB重复字段，隔离库完整性OK；正式库仍保留正文，待新Release完整API验收后才删除。
- 发现2026-05-29同一课程旧分段只用起止时间命名导致2条原始ASR JSON文件被重叠覆盖。已备份SQLite，再从尚完整的SQLite原始内容恢复两个UUID文件、Markdown、manifest和路径索引。修复后360条成功任务JSON和各自文件全部一致。新Rust文件路径永久带任务UUID消除同名覆盖。
- 旧Cloudflare R2备份仍保留988对象，无运行时依赖；只有历史音频状态、三份Markdown、GitHub离线及Windows在线均独立校验后才能删除，绝不提前清桶。

## 部署边界

旧的生产课程仍在ASR队列，本轮新增后台归档和存储压缩代码暂时是经过回归的待部署版本。必须等数据库没有pending/running、Notes没有生成中且不再有CourseWorker，才备份和原子替换唯一Daemon，验证健康失败自动回滚。未验证新Release实际运行前不得声称全套功能已上线。

---

# 2026-12-04 22:50+｜本机CapsWriter、课堂合并、Forced Align、RecordHub核验

- **最新部署验收**：本机ASR回环免旧上传限流+UI术语更改已部署。Rust 100库单测、2 CLI单测、11 API集成测试通过；Release 正式程序 `D:\App\ClassFlow\backend.exe` SHA256=`73399D614404EE4D4EA6309DA9CE770951F27B73EC64281533B7725C5DEB3944`，唯一 `ClassFlow-Daemon` 计划任务 Running、HTTP健康ok、工作集18.38MiB/私有6.59MiB。前端45测试+build+lint通过，Cloudflare Worker版本 `33c180f7-2fd8-4499-9f66-87ea16fb4d77` 已部署，公网JS与本地构建SHA256一致，检查“ASR 转录/ASR 排队”存在、“上传进度”不存在。GitHub main 已推到 `1b6c801`，CI排队执行。更改后尚未用10条真实课程进行满载压力测试。
- Windows唯一生产 ClassFlow-Daemon 目前支持最多10个 `course_key` 并行，空闲不拉起课程Worker；每个 `course_key` 对应当日同学期/同科/同老师的一次课程聚合，三节45分钟录像当三个segment处理，但Notes/摘要只生成一次。组内segment仍串行ASR。如同一天同科同师有两次独立课堂，当前按日聚合存在误合并风险，之后可用课表session-id处理。
- 原 `CLASSFLOW_UPLOAD_CONCURRENCY=4` 是每个OS课程Worker进程内部 provider 的信号量，并非十门课程共享的全局四并发阀。每进程当前只有一个segment worker；本轮改为127.0.0.1/localhost/[::1]本机CapsWriter直接跳过旧跨校园网提交限流，只有非回环旧接口仍限流。CapsWriter Gateway自身HTTP队列只有一个真实转录Worker，提交10条不代表同时跑10份GPU推理。
- 旧 `uploading_audio` SQLite/API状态名保留兼容失败重试；用户前端统一显示 ASR转录/排队，隐藏旧上传进度条；Windows主流程日志不再误称把M4A上传百炼OSS/远端ASR。CLI --help同步解释回环无限流与业务术语。前端45测试、build、lint均通过。Rust新增回环识别测试修复IPv6 URL方括号问题，100库单测+2 CLI+11 API集成测试通过。
- 生产数据库最新成功ASR样本经只读审计：`tokens=[]`、`timestamps=[]`、`duration_seconds=null`；Gateway虽支持 `?timestamps=forced`，但ClassFlow `POST /v1/transcriptions` 当前未开启，**不能称已跑Forced Alignment**。RecordHub项目CLI已经支持 `import-aligned`、`recording update --place/--purpose/--note`；ClassFlow目前无实际导入调用、无入库成功状态/outbox，不能称音频/带时间轴ASR已归档。
- 临时文件处理依旧正确：完成M4A提取后删MP4；等ASR成功、segment JSON/Markdown与merged/course.md落盘并标记成功时，清理work_dir删除M4A。失败时保留有用的M4A检查点；生产 `tmp/jobs` 实测0个文件。目前重复持久内容仍存在：segment.md、segment.json、manifest.json、merged/course.md及SQLite `transcript_text/transcript_json`、notes/summary，用户要求的“每课堂只存三份Markdown+RecordHub原声”的设计尚未实施。
- RecorderHub安全对接下一阶段必须在原音频删除之前产生可重试归档任务，以准确的课程时间、课表地点、用途、备注、标签入库，必要时单独用Forced Aligner补时间轴；成功回执和校验后再移除多份分段及SQLite冗余文本。旧完成课程的M4A已清掉，只能在源MP4仍可下载时补音轨；404不存在的源不能伪造。

---

# 2026-12-04 22:20 后｜ClassFlow 当前状态（以下历史记录仅供追溯）

## 最新结论

- **生产已从校园 N100 迁移至 Windows**：N100 ClassFlow 停止写入，Cloudflare Tunnel 与正式 PWA 使用 Windows；唯一的 Windows 用户级计划任务为 ClassFlow-Daemon。它自身每600秒扫描 SmartClass、每3600秒检查登录，没有重型常驻Worker。
- **任务已350条成功**：12月4日神经系统与11月30日实验诊断学两条校内上传HTTP502/524失败均已在 Windows 本地 CapsWriter 完成恢复，生产 SQLite 为350 succeeded、15条待人工确认重跑的迁移上传失败、8条旧资源不可用、2条旧ASR无有效片段。后面17条迁移失败只重试2条，剩余15条不应误称已成功。
- **并发优化（本轮）**：Daemon 源码之前把课程同时执行数硬夹到3，而配置设4；现允许最多10门实际待处理课程并行、仍保持空闲零Worker，生产将通过配置 CLASSFLOW_TASK_WORKER_COUNT=10 生效。每门录播仍最多8路Range连接，不无谓放大成每节16/32路。
- **下载真实测速**：Windows对 tmuvod.smartclass.cn:8010、IP 202.113.57.157 的Range直连（16MiB/连接，HTTP206）测得1连接1.38MiB/s，4连接4.02MiB/s，8连接5.69MiB/s，10连接6.02MiB/s。8→10增速仅约6%，课程并发改善排队，但不能突破总网路带宽。
- **内存**：Windows Daemon隔离空闲工作集13.12MiB、私有4.79MiB；生产温机工作集约20-24MiB、私有约13MiB。过去两条实际转录的Worker各约13-14MiB常驻部分；下载/抽音频产生额外短期aria2/FFmpeg进程，ASR模型不加载到ClassFlow主进程。没有必要为了几MiB而引入易故障的激进优化。
- **前端文案**：首页/SmartClass会话卡从油猴脚本、N1、浏览器桥改成Windows Daemon自动发现、按需Worker，已增加UI回归测试。
- **存储、Push**：986个旧产物已迁入Windows Local，GitHub提供离线Notes；iPhone WebPush唯一订阅在Windows SQLite，本地状态和密钥可自动更新，Cloudflare Worker只负责签名投递，不绑定R2/D1。历史R2桶仍保留作为去重和RecordHub归档前的安全回滚保障。

## 后续事项

- 生产10门并发版Release回归、部署和核验；检查目前空闲内存与前端实际公网文案；继续只针对可恢复的15条N100上传失败课程进行人工确认重试（此前批量调用遭安全检查阻止，不绕过修改数据库）。
- 后续将课程业务产物收敛为每课ASR/Notes/摘要Markdown各一份，真实音频/时间轴入RecordHub并校验后再去掉SQLite重复原文/分段JSON，最终安全删除历史R2对象。

---

# 2026-12-04 晚｜Windows 轻量 ClassFlow 重构与迁移状态（历史快照，已被上文覆盖）

## 已验证

- Rust 分离三种运行入口：--api（只响应HTTP，不留下载/Notes等重工作循环）、--worker-once（完成周期队列后退出）、--auth-check（真实SmartClass课程API检查Cookie），保留旧--combined。Windows隔离测试 Rust API 工作集18.08MiB、私有4.06MiB；Worker空队列退出；更新会话后认证成功。文件锁防双Worker、可恢复持久队列、队列在途计数已有测试。
- 成功状态一致性修正：转录数据先暂存为 running/merging_course，写完课程manifest和合并稿并清理缓存后才最终设置succeeded并发事件。历史完整Rust业务测试最近96 unit+11 API均通过；后续新增Rust直接文件配置与本地日志仍需Release复测。
- 已从N1经过验证的R2中转目录迁移986个历史课程产物到 D:\AppData\ClassFlow\production\data\artifacts，共160474184字节。Windows逐个SHA256与N1源986/986一致、无遗漏。N100当前SQLite引用986个唯一路径。Windows独立API以本地Artifact读取旧库course.md，返回HTTP200、62642字节，SHA一致。LocalArtifactStore加入路径逃逸拒绝、符号链接边界和原子写。
- Web Push文案改为课程+日期+阶段+结果+短错误；D1 classflow-push已建订阅表并导入旧R2 1个订阅（1/1唯一）。Cloudflare Worker版本1fc788f5-267d-4a9a-b75b-ffe568c4f6f6上线，课程Artifact在线预览改走后端API；前端41项测试、build、lint通过。N100后台仍经Worker写R2，R2原件988对象未删除。
- 开发仓库仍 D:\Workspace\ClassFlow，已建 D:\App\ClassFlow 作为正式应用目录（暂置Debug测试程序），生产数据独立 D:\AppData\ClassFlow\production。Rust启动入口可在Tokio线程创建前读取受ACL保护的backend.env和windows-overrides.env，不需要常驻PowerShell；缺cutover-approved.flag时拒绝Windows生产目录启动。当前正式数据库缺失、哨兵缺失，生产不可意外运行。
- 当前Windows账户已登记三个普通用户级Task Scheduler任务：ClassFlow-API（登录自启、异常重启3次）、ClassFlow-Worker（每10分钟）、ClassFlow-Auth（每小时）；全部Disabled、IgnoreNew，未启用；此前NSSM管理员服务审批DENY不绕过。Windows正式API端口18788避开PocketTTY的8787。Win-Laptop Cloudflare Tunnel已新增classflow-backend.zjhstudio.com到127.0.0.1:18788的Ingress，但DNS依旧指向校园CampusBox，不影响线上。
- GitHub Actions CI已加入Rust/TS tests/build/CLI-help校验并推送，Web CI已通过，Rust CI在执行。Rust Release首次单任务离线构建中；本地用户进程优先级设为BelowNormal避免挤占使用。

## 尚待完成

- N100 classflow-backend-standby仍是唯一生产，SQLite375 task（348成功、17提交音频失败、8历史录播404、2旧ASR失败），当前没有切换DNS或启用Windows Worker。必须先完成最终Release验收，停N100并SQLite一致备份+最新Session拷贝到Windows后才能启用新任务/DNS。
- R2不可现在清桶；N100旧后端仍在写Worker Artifact，Push订阅已搬D1但新路由授权端到端Push尚须验证。切Windows Local稳定后移除R2私有写路由/绑定，核验delta再退役。
- RecordHub/RecorderHub已有import-aligned真实强制对齐能力，但尚未接ClassFlow安全可重试outbox；旧ASR JSON中的token/timestamp样例为空，不能假造时间轴，不能在RecordHub归档前删除SQLite原文。源码大模块拆分和数据瘦身仍需继续。

# 2026-12-04：校外访问与 Windows 预迁移

- 【16:12 最终状态】Windows 正式端口改为 `127.0.0.1:18788`，避免占用现有 `pockettty-api.zjhstudio.com` 映射的 Windows 8787。已预置 `D:\AppData\ClassFlow\production` 的私有凭据、Session、课表和 Windows overrides，但**故意没有放正式数据库或 backend.exe，也没有启动生产实例**。
- 经 `adminreq` 按正规审批流程申请 NSSM 的 `ClassFlowBackend` 手动服务安装，被明确 DENY（未验证签名可执行文件及尚未通过审查的服务脚本），服务未创建；禁止绕过。Windows Release 单任务离线编译因此取消，未完成 release binary；再次实查没有 cargo/backend 进程，Mihomo 实时 `TMU=DIRECT`，校园 N100 服务仍 active，Cloudflare 正式 DNS 未动。

- 北京公网 ECS 对真实 Smart Class 2025-11 至 2026-12 普通录像不经校园网可 HEAD 200 / Range 206；2025-03 至 10 的抽样录像连封面也在校园网与公网同时 404，无法反推实际开放外网的日期。2025-11-12 至 28 抽样 13 天校内外一致 200。
- Windows Mihomo 通过 DevSpace Secrets Controller API 将运行态 TMU 从 tmu 切为 DIRECT，持久化选择同步更新；Windows 8MiB 测试约 5.07 秒。
- N100 现有 SmartClass Session 经 SSH 加密复制到 Windows 用户私有目录，隔离 Windows Rust backend 的真实 GetMyVideoList 探针 authenticated=true。旧 12/02 SQLite (365 tasks) 校验完整，tasks/courses API 可读；N100 12/04 生产已达375 tasks，旧库只能作为预演，不得用于最终生产。
- Windows 现有 win-laptop Cloudflare Tunnel healthy，127.0.0.1:6017 ASR 与 47832 Archive Bridge 都在监听；N100 仍是唯一生产后端，尚未修改 Cloudflare 正式路由。
- 用户反馈风扇响时 Windows 没有正在运行的 ClassFlow 后端/转录进程；观察到 DSH-Test Vitest、ProxyWeaver Wrangler 多个 Node 进程占用大量 CPU，之前运行过的 Rust 构建可能造成短时负载。

# 2026-11-19｜11月18日两堂课堂 Notes 断点恢复
- 医学人口学：11月18日18:00–19:40两段ASR已成功，原整堂Notes Job已completed且正文已经写入N1（29082字符）。原标题任务因API cooldown在尚未发出正式标题回复时失败；经精确核对原Actor的4次记录和canonical，利用新幂等Key只补一次标题，完成《人口老龄化与健康挑战》并在N1备份数据库后安全回填。ClassFlow自动完成v2摘要（1226字符）、GitHub Notes发布与邮件投递，11:31:33记录最终状态succeeded。
- 神经系统：11月18日13:30–16:15三段ASR全部已完成；旧Notes原Job accepted但final只保存7394字符、status=in_progress且endTurn=0，完整性不足。用户授权从Notes重做，保留原会话与Actor记录，不重做ASR；从原队列保留的完整课堂ASR（30656字符）重新提交新幂等键 notes:recovery:1，得到独立新Conversation。新Job已completed，canonical Assistant final 63221字符且finished_successfully/endTurn=1、finishType=stop。
- 后端增加精确受控恢复标记 recovery_kind=notes_recovery_v1 时才从新Job读取Notes；默认仍旧查原幂等Key。标记只施加于经人工核验的单堂生产数据库记录，旧会话/Job及备份保留，确保不会重复触发模型调用或误收截断结果。增加Job键回归测试。
- 通知时序解释：医学人口学11:30:52巡检检查到尚未完成→11:31:01发送notes_stalled；11:31:15 Github Notes发布→11:31:33邮件被服务接受→11:31:47成功通知投递。逾期告警是任务即将成功前的真实瞬间状态，旧消息不可撤回，不是成功后再次失败；将来可优化快速恢复期间的告警抑制。

# 2026-11-18 SmartClass 登录误判修复：生产验收完成
- 15:04 已在 N1 实际上线独立热修复 ARM64 backend，SHA256=705b39864b13a190c8e624e4ad7659885718817d84530bb2e614a7770a5762f5；旧binary/session只保存在N1私有目录 deploy-backups/smartclass-login-20261118-145924。
- 线上登录状态返回 authenticated=true、session_present=true、transport=direct_http；/api/v1/health 返回 ok；服务 systemd active。
- 15:04:05 启动自动补录扫描 2026-10-29..11-18，45 条、1 个新任务、invalid跳过0、cloud_vod跳过0，说明 nullable Teachers 不再中断采集。
- 所有本地验证通过：91后端单测、11API集成测试、fmt、Clippy -D warnings、aarch64-unknown-linux-gnu release。
- 发布细节：SSH脚本由PowerShell管道输送时末行混入CR，导致已成功部署和验收后的补充sha256sum误报文件名不存在并进入rollback handler；旧版cp覆盖正在运行的ELF遭Text file busy拒绝，实际运行的新版未被覆盖。随后使用独立SSH调用验证线上文件SHA、active PID、health、auth和Collector日志全部正确；这个报错是部署脚本换行问题，不是业务回退。今后SSH Bash脚本注意终端CRLF和rollback需要原子mv而不是cp覆盖运行文件。
- 主分支已有8条与本次无关的未推送改动，本次生产仅部署从origin/main单独cherry-pick的hotfix，避免隐式混入Notes/GitHub传输更新。

# 2026-11-18 SmartClass 人工登录误判修复
- 生产确认：N1 14:09 自动扫描正常6条；14:19/29/39 连续出现 GetMyVideoList 反序列化 null 错误；14:40 告警。
- 已登录的电脑 Chrome 同接口返回 HTTP200、Success=true、7条记录；其中最新记录 Teachers=null。N1 后端存有 Session（0600），14:41 Cookie 文件更新，但登录卡被解析异常错误标成 authenticated=false。
- 代码：Teachers null→空字符串，下游 fallback 为“未知教师”；将 auth_status 与结构化视频字段解析解耦，避免新字段问题导致误报会话失效。
- 测试添加：mock API null 教师成功反序列化；人为破坏教师元数据仅使 Collector 报错但 auth_status 仍保留已认证。
- 建立基于 origin/main 的 hotfix/smartclass-null-teachers-20261118，避免未推送Notes网络改动随生产部署。
- 待完成：构建和回归测试、交叉编译、N1备份部署、真实 API 与下一次10分钟扫描验收。

- [2026-11-05] curl后备传输增加严格安全边界：仅connect阶段错误可回退PUT/DELETE；超时只允许GET回退，避免已发送的GitHub写请求在结果未知时被重复执行。增加curl状态解析和配置转义回归测试。
- [2026-11-05] GitHub Contents的reqwest错误限定在GET TLS握手EOF，N1系统curl和独立Rust探针GET/无效分支PUT均正常。发布模块已增加只在reqwest连接/超时错误时启用系统curl后备传输，Token通过stdin配置传递、payload临时0600文件，HTTP4xx不重发，失败时保留原状态。
- [2026-11-05] GitHub 失败已定位真实源：reqwest GET的Connect错误里有UnexpectedEof tls handshake eof，不是HTTP4xx/429；Curl与独立Rust探针均可成功握手，而Notes Worker每轮对每堂新建GithubPublisher/reqwest Client造成大量握手。改成LazyLock进程级共享GitHub客户端连接池（Token仍逐次注入、无全局默认auth），池空闲120s/TCP keepalive60s。
- [2026-11-05] 只读Rustls探针复现同一中文GitHub URL GET 404（正常），带Token向不存在分支发512与120000字节JSON PUT均成功收到HTTP404，不污染仓库。ClassFlow实际PUT仍持续报统一error sending request，因此新增GitHub GET/PUT区分、reqwest timeout/connect及底层Debug诊断，供生产锁定。
- [2026-11-05] N1 Rust reqwest对完全相同的中文GitHub Contents URL带Token GET已可返回404（正常不存在），证实TLS和Unicode路径传输正常。下一步用不存在的分支做不可写PUT探针，测试512/120000字节payload以区分上传和读取故障。
- [2026-11-05] GitHub rustls只读探针初验N1默认/HTTP1均可访问API根目录（200），下一步检查发布实际的中文Unicode完整Contents路径与授权GET；先加入可选URL参数及环境中的Token鉴权，不输出密钥。
- [2026-11-05] 5堂Summary已恢复到Archive真实完成并在ClassFlow转入publishing，GitHub发布Rust reqwest持续报error sending request，而N1 curl带Token GET GitHub HTTP/1.1和HTTP/2均200，确认不是基础网络或Token断连。新增只读github_netprobe交叉验证reqwest/rustls协商并揭示底层错误。
- [2026-11-05] 医学人口学11/04的摘要原会话已验证：原始ClassFlow 513字完全相同prompt，assistant final 1417字完成，却被新的 <WritingBlock ...> UI容器包裹，旧Rust归一化只认:::writing导致章节检验失败。已新增完整WritingBlock剥离兼容与防误裁剪测试；须先部署后再把Archive历史failed映射至canonical completed，防重复发送。
- [2026-11-05] 用户确认课次性质：9/29泌尿生殖确无录播(保留缺失)，10/14泌尿、10/19实验诊断及思想概论、10/22实验诊断、11/4呼吸均为实验课(禁用SmartClass录像预期)。周一固定理论课仅排除10/19这一天，后续周一不受影响。LifeOps仅存课程级候选地点，转换脚本原有practicalBlocks包含课次地点，但eventBlocks压缩丢失地点。
- [2026-11-05] 已在PLANS单独设计413安全文件上传协议与原失败Job幂等迁移；明确尚未实现，禁止对历史10/28自动重试。
- [2026-11-05] 为下载/ASR/产物意外抛错新增Worker兜底：若仍为running/pending则落failed并告警；已终止与retry_waiting不重复处理，避免网络闸门超时后静默挂起。
- [2026-11-05] 加入永久断网80毫秒人工超时模拟，验证会返回人工处理错误且不会永久等待。
- [2026-11-05] 网络健康闸门增加单次最大恢复等待2小时（可配置），超过即返回RetryableExternal而不永久挂起，交上层记录故障/告警。
- [2026-11-05] 为413终止Job普通重试守卫新增测试，验证返回BadRequest且数据库原失败记录保持。
- [2026-11-05] 加入413/inpu_too_large和终止Archive旧Job的人工重试守卫：阻止用相同幂等键无效重试，并要求先安全转换输入/核验旧Job。
- [2026-11-05] 新增ASR默认4次阈值测试：首次+3次自动重试，第4次失败即人工，max=0也会安全收敛为1。
- [2026-11-05] 降低通知与摘要邮件默认尝试次数上限为4（含初次）；生产env若显式为8必须单独覆盖，防止配置默认不生效。
- [2026-11-05] 添加Archive接口连续4次故障测试，核查数据库计数、退避、停止与CID/已生成Notes原文不丢失。
- [2026-11-05] Notes worker分课次处理外部请求错误，不再一堂502让后续课都跳过；单课外部查询1/2/4分钟退避，第四次转人工manual_review并保留CID/Job，成功即清空连续故障计数。
- [2026-11-05] 追加Notes外部服务故障持久化次数、指数退避时间和第四次终止人工核对，保留原CID/Job；待接入Notes worker并测试。
- [2026-11-05] 修正remote ASR尝试次数i64/u32类型比较问题。
- [2026-11-05] 修复远程CapsWriter ASR无界重试：新增max_task_attempts默认4（含初次），超限mark_task_failed并发高优先级告警；保留audio/job checkpoint供人工恢复。
- [2026-11-05] 修正PowerShell日期自动转换，已按精确课次ID明确标记10/22实验诊断学及11/11呼吸系统综合实验的smartclass_expected=false。
- [2026-11-05] 已禁用基础医学探究实验/机能实验学整门录播预期，以及10/22实验诊断学与11/11呼吸系统实验时段，全部课表保留。
- [2026-11-05] 新增非阻断性录播缺片段告警：实际task数少于按课表时长估算的段数就产生recording_partial事件，附估算节数；不自动重试或重做Notes。
- [2026-11-05] 课表disabled单测：整门实验与个别实验课次不进入SmartClass巡检，但仍能读取计划结束时间，普通理论课按时长推断分段。
- [2026-11-05] 课表模型已新增课程级smartclass_disabled/课次级smartclass_expected和基于授课时长的录播段数估算；只影响巡检，不影响ASR和Notes。待补测试和部署。
- 增加SQLite真实仓库集成测试：无任务课程返回零统计、入队未完成任务正确统计，证明课表无录像不会被漏检。
- 后端通知webhook现验证Worker实际sent>=1而非仅HTTP 200，0订阅或suppressed记录为投递失败并由outbox重试/告警，附单测。
- 按本次用户要求，Notes succeeded留审计而不再直接发iOS成功Push；只有邮件服务确认sent才发整堂课最终成功推送，故障照常提醒。
- SmartClass Collector新增认证失效立即告警或连续3次扫描失败报警；每天按故障类型去重，解决录播发现阶段无Task时的静默失败。
- 课程详情API新增email_status/email_error，前端课程详情明确区分Notes完成与邮件待发/重试/已确认发送，避免局部成功伪装最终成功。
- 修复API集成测试的AppConfig新字段缺失，避免cargo clippy --all-targets编译失败。
- 新增监控配置后，已同步两个AppConfig测试构造器并执行rustfmt；等待后端全量测试。
- Cloudflare Worker通知筛选已加入“课表逾期warning”与“邮件服务确认sent”，Notes通知标明只是阶段成功；已有Web Push单元测试。
- 新增可开关的 schedule monitor：下课超过3小时后按课表核对录播、ASR、Notes、邮件接口确认，按稳定event_key对异常分类去重；默认关闭、生产以起始日期启用，避免历史通知风暴。
- SQLite 课程快照现在可查空任务、失败片段、Notes及邮件确认数量；邮件确认时写唯一最终成功事件，供通知outbox消费。
# 2026-11-04 iOS 主屏幕顶部介绍卡片视觉回归修复
- 根因：10/27 standalone 样式将 shell 顶部留白设为 0，同时让 hero 左右溢出、去掉上圆角，并把安全区填充在卡片内部，造成截图里的深绿色贴顶大帽子。
- 修复：移除 hero 的 standalone 特殊拉伸，让状态栏安全区由 shell 承担；iOS 主屏幕不再强制旧式 black-translucent 状态栏；网页和 PWA manifest 统一浅色主题。
- 验证：ESLint、36/36 Vitest、TypeScript/Vite build、Wrangler dry-run 通过；393px 手机视口与 1280px 桌面均无横向溢出，hero 保持 24px 圆角，任务台/课程库切换有效。
- 线上：Cloudflare Worker 已发布版本 bca70542-737c-4cf9-9e18-826cae475283；通过已登录浏览器验证 https://classflow.zjhstudio.com/ 页面含浅色 theme-color、无旧状态栏 meta，卡片圆角生效。

# 2026-11-04 课表驱动通知审计修复（进行中）
- 生产核对59堂：39封邮件有后端发送确认；15堂无录播任务；5堂未完成Notes与邮件。10/29、10/30邮件落入Gmail SPAM并已移回INBOX。
- 正在建立按学期/课名/日期聚合的课表事实，为缺课检查提供基础，不将课表未录到的视频直接定义为任务失败。

# 2026-10-27 iOS Web Push / PWA / Gateway 守护收口

- ClassFlow 阶段通知架构已经从“预留 HTTP webhook、生产关闭”推进到实际 iOS Web Push：backend 仍以 SQLite stage_events 为 durable outbox，Cloudflare Worker 新增 `/__classflow/stage-event` 私有 webhook，再由 Worker 使用标准 Web Push 投递给 ClassFlow Home Screen Web App。
- 手机通知策略已从“全阶段全部通知”收紧为高信号事件：任意 terminal `failed` 与整堂 `notes/succeeded` 才进入 pending；discovered/started/单段 succeeded 等仍完整写入 stage_events，但直接标记 `suppressed`，只用于审计，不再刷手机。
- backend webhook 现在默认复用 `CLASSFLOW_BEARER_TOKEN`，并复用现有 Cloudflare Access Service Token 头；不要求 N1 额外维护第二枚等价 notification token。
- Worker 使用现有 ARTIFACTS R2 的 `_system/web-push/subscriptions.v1.json` 保存少量浏览器订阅；VAPID private/public 已通过本地一次性脚本直接写入 Cloudflare Worker secret，不落盘、不进 Git。
- 前端已补齐真正的 PWA 壳：`manifest.webmanifest`、root Service Worker、standalone metadata、apple-touch-icon，以及 ClassFlow 专属“课堂双页 + 流动曲线 + 落点”深青色图标。iOS Safari 普通标签页只做“添加到主屏幕”引导；standalone 且未订阅时才弹“开启通知”，系统权限请求严格发生在按钮点击里；成功订阅后不再常驻铃铛按钮。
- iOS 平台边界已明确：页面只能可靠判断“当前是否以 standalone 运行”，不能读取系统里是否另有一个同站点主屏幕副本，因此 Safari 端无法完美实现“装过之后永远不提示、删除后自动恢复提示”。当前采用 session 级 dismiss；主屏幕 App 本身可可靠识别并进入通知流程。
- 前端门禁通过：ESLint PASS、36/36 Vitest PASS、Vite/TypeScript production build PASS。新增 3 项 Web Push 测试覆盖 Notes 成功、task 失败回跳和 Worker 第二道低信号过滤。
- Cloudflare Worker dry-run 最初暴露 `web-push` 对 Node built-ins 的依赖；已显式添加 `nodejs_compat`，随后 dry-run PASS。生产 Worker 已部署，Version ID=`36ebfb40-8d14-47fd-af25-851393d78419`。
- 生产依赖审计顺带发现 markdown-it 14.3.2 有当前 DoS 公告，已升级到 14.3.3；生产依赖该项已消除，完整前端测试继续通过。
- backend 门禁通过：cargo fmt --check PASS、75/75 unit PASS、11/11 API integration PASS、Clippy all-targets/all-features -D warnings PASS。
- CapsWriterGateway 第二次掉线已拿到直接证据：2026-10-24 22:21:50 Scheduled Task action 返回十进制 3221225786（0xC000013A），属于控制台/会话终止类退出；同分钟前有 Winlogon Terminal Services 会话通知，DevSpace 审计与 PowerShell history 未发现针对 Gateway 的 Stop-ScheduledTask / Stop-Process / taskkill。现有任务使用 InteractiveToken，LogonTrigger 与旧实例退出存在竞态，RestartOnFailure 未覆盖该场景。
- CapsWriterGateway 已新增独立 `CapsWriterGatewayWatchdog`，每 2 分钟以 6017 真正可连接为事实源；真实 smoke 已强杀无活跃连接的 6017 进程，端口确实消失后 watchdog 自动重新启动 Gateway，6017 恢复监听且 watchdog LastTaskResult=0。第一起 10/20 事故则属于 10/16 重启后当时尚无可靠 Gateway 自启任务，和本次会话终止不是同一根因。

## 当前剩余

- N1 通知链已于 2026-10-27 14:28 完成生产切换：
  - 切换前停服务并备份 SQLite / backend.env / 旧 binary 到 `/home/zjhsteven/ClassFlow/deploy-backups/notify-20261027-142825`；
  - 6906 条历史 `pending` 全部一次性改为 `suppressed`，用户明确要求不补发；重启时新产生的低信号内部事件同样按新策略自动 suppressed，当前没有历史通知洪水风险；
  - 新 ARM64 backend SHA256=`78435a76c285c99f52f0248e8a09571b79293c9e022bfc9c556825b446832a98`，N1 health=ok，service active+enabled；
  - 生产 env 已启用 `CLASSFLOW_NOTIFICATIONS_ENABLED=true`，webhook=`https://classflow.zjhstudio.com/__classflow/stage-event`，SmartClass 扫描仍保持 600 秒。
- N1 -> Cloudflare Worker 私有 stage-event webhook 真实 smoke 已通过：Bearer + Access 双鉴权返回 `accepted=true`；当前 `subscriptions=0`，因为 iPhone 尚未完成主屏幕 Web App 的一次性 PushSubscription 注册。
- 服务端完整 outbox E2E 也已通过：向生产 stage_events 写入唯一测试事件 `ops:e2e:20261027` 后，不做人工 HTTP 调用，等待 notification worker 自己消费；记录最终自动变为 `delivery_status=sent`、`attempt_count=0`、`last_error=NULL`，证明 SQLite outbox -> backend worker -> Access/Bearer -> Worker dispatcher 全链正常。
- 生产 PWA 静态资源 smoke 通过：`/manifest.webmanifest`=200 application/manifest+json、`/sw.js`=200、`/apple-touch-icon.png`=200 image/png、`/api/push/config`=200 且 VAPID configured=true。
- 2026-10-27 14:36 进一步收掉最后一个人工验收步骤：iOS standalone App 首次点击“开启通知”后，浏览器成功登记 PushSubscription 会立即自动调用 `/api/push/test` 发一条测试通知；测试失败不会撤销已建立订阅，只写 console warning，后续真实 outbox 仍可正常重试。这样用户不需要再回到控制台找测试按钮，也不需要另开一轮人工触发。前端 lint + 36/36 tests + production build 再次 PASS，Worker 已重新部署，Version ID=`0bcb225e-2777-4291-a273-ebf18b0b4d47`。
- 2026-10-27 15:00 根据 iOS“添加到主屏幕”真实截图修正两处 PWA 元数据问题：用户看到旧的 `Vite + React +` 名称和早期手工几何图标。代码侧已把 HTML title / apple-mobile-web-app-title / application-name / OpenGraph site/title 全部统一为 `ClassFlow`，入口和 manifest/icon URL 使用 `?v=3` cache bust，Worker 对 HTML/manifest/SW 保持 max-age=0 + must-revalidate；旧 `vite.svg` 与手工 `app-icon.svg` 已删除。图标改用之前 image generation 生成、用户认可的“深青底 + 展开书页 + 绿色 Flow + 黄色落点”正式图，并派生 180/192/512 PNG。前端 lint + 36/36 tests + production build PASS，Worker Version=`f64f82ee-6b90-4c37-9224-fc9f9a76d69a`。从 N1 走真实 Access 入口复核：线上 HTML title/application-name/apple title 均为 ClassFlow，manifest name/short_name 均为 ClassFlow，icon URL 已带 v3；三个线上 PNG SHA256 与本地完全一致。
- 2026-10-27 15:10 用户确认 iPhone 已实际收到 ClassFlow Web Push，说明首个 PushSubscription + APNs/Web Push 真机链路完成。随后修复两个 iOS standalone 细节：通知引导弹窗仍引用已删除 `/app-icon.svg`，已改为 `/app-icon-192.png?v=3`，Service Worker 通知 icon/badge 同步使用 v3；主屏幕 App 顶部浅色空白来自移动端固定 18px shell top padding + 缺少 `viewport-fit=cover`，现在启动时为 standalone 根节点加 `is-standalone`，首屏 hero 背景延伸到状态栏区域，内容通过 `safe-area-inset-top` 避让刘海，并为 viewport 增加 `viewport-fit=cover`。Safari 普通标签页布局保持原样。修复后 lint + 36/36 tests + production build PASS，最终 Worker Version=`2df68ab3-d042-482e-b093-6c6c1cfb1f34`；N1 实际入口确认生产 HTML 已含 viewport-fit=cover，正式 PNG 图标返回正常。
- npm production audit 当前 0 vulnerabilities。
- 当前 SmartClass 仍按用户决定保留 600 秒扫描；课表事件驱动/独立 heartbeat 暂不实施，转后续 To-do。
- 10/19 与 9/8 源录像缺失不再阻塞主线，转为独立源数据恢复 To-do。

# 2026-10-16 CJK-friendly Markdown 解析修复
- ClassFlow 邮件 renderer 已从原生 `markdown-it 14.3.2` 接入 `markdown-it-cjk-friendly 3.0.0`，不修改模型生成的 Markdown 源文、不插入中文可见空格；插件仅替换 inline delimiter 扫描规则，因此直接修复 CJK emphasis/strong，并同步修复 markdown-it 删除线在相同 CJK 边界下的识别。
- 兼容性实测：使用 ClassFlow 当前依赖版本对 CommonMark 0.31.2 全部 652 个标准案例双跑，原版 markdown-it 与 CJK-friendly 输出差异为 0；今天真实故障“**利尿药（diuretics）**和**子宫平滑肌兴奋药（uterine stimulants）**”由错误的“裸 ** + 仅和加粗”恢复为两个正确 strong。中文句号/逗号/引号、日文、韩文均正常；英文 strong/emphasis、嵌套 emphasis、链接、代码保持一致。
- ClassFlow web/Worker 回归已扩至 33/33 tests，全量 lint、production build、Wrangler dry-run 全绿。生产 Worker 已部署 Version=`f650b9f1-44c0-4eda-bff3-c2f95f403392`。
- 已从 N1 携正式 Cloudflare Access Service Token + backend bearer 调用生产邮件端点，HTTP 200、Message-ID=`<7WMqsG4GC2VmppE4gPXm39k4eAHz9EsymjJs@zjhstudio.com>`；Gmail raw MIME 解码后确认 CJK strong、句号闭合、CJK strikethrough、英文嵌套 emphasis 四项全部为预期 HTML。
- 下一步审计 Family AI 与 Workspace 其他 Markdown renderer；只对真实渲染入口接入对应 CJK-friendly 实现，并逐项目保留原有测试/构建门禁。

- 2026-10-15 13:46 摘要回填卡死修复已部署生产：N1 backend SHA256=`0cc6fa51773c81184869484c7bd4df5c2e2d2172db868eb181d5f4c42da6ce51`，service active+enabled、health=ok。部署后队列立即跨过旧 manual_review，9/15 流行病学《绪论与研究方法》已完成 1090 字 v2 摘要并成功发信；9/15 医学统计学《统计流程与数据分类》按新算法恢复出 title_final_ordinal=32，已进入 v2 summary submission queue。最新数据库快照：7/26 v2 摘要完成、7/26 v2 邮件成功、1 条 in-flight、0 manual_review。
- 2026-10-15 Gmail 对账确认线程折叠同时存在：当前 ClassFlow 摘要邮件实际有 11 封（不含 smoke test），Gmail 仅显示为 7 个 thread。综合素养课程5 的科研素养/健康行为/安宁疗护各自 v1+v2 两封被折叠进同一 thread；医学人口学 v1+v2 两封也在同一 thread；实验诊断学、思政、流行病学各为单封独立 thread。因此“看见的条目数”确实少于实际邮件数，但此前生产本身也确实只跑到 6/26，并非纯 UI 问题。
- 2026-10-15 13:35 历史摘要 v2 回填停在 6/26 的根因已定位并修复：9/15 医学统计学在恢复旧标题 final 时进入 summary_backfill_manual_review，但当时 summary_prompt_version 尚为空；旧候选 SQL 只排除 version=2 的 manual_review，导致该条每轮重新成为最早候选并阻塞后续 20 条。现在 NULL/当前版本 manual_review 都会跳过，永久失败同时写入当前摘要版本；未来协议升级时仍允许明确属于旧版本的 manual_review 重试。
- 2026-10-15 同时修正历史标题边界恢复：旧 conversation 可能残留多次 title prompt，数据库已发布标题可能来自较早一次，而最新标题重试内容不同。现在只取“最新 title prompt 后、下一个 user turn 前”的 assistant final ordinal 作为安全边界，不改写已发布 notes_title。医学统计学真实 conversation 正是该场景。新增回归测试后 backend 74/74 unit、11/11 API、fmt、Clippy 全绿。
- 2026-10-15 摘要 v2 已生产上线并通过真实 Gmail 验收：10/14 医学人口学在原 CID 中追加 v2 turn，生成 957 字摘要，顺序严格为“通知与待办 → 特殊签到与课堂互动 → 本堂讲了什么”；summary_prompt_version=2/final ordinal=31，原 GitHub commit/path 不变。修正版邮件 Message-ID=`<SNPKMPhPvBCxHz4t8l6mswqtn4ccbe6tgNje@zjhstudio.com>`；Gmail raw MIME 的 text/html 已确认包含 h2/strong/ul 语义标签，##/** 仅保留于 text/plain alternative。
- 2026-10-15 摘要 v2 生产版本：Cloudflare Worker Version=`4e490f2e-e8d3-4043-981a-2814c373fd91`；N1 ARM64 backend SHA256=`54620f59ea79768f1ab006359153f761c2cbd58dc8d3470922e29d9fdcb7b738`，service active+enabled、health=ok、SQLite summary_prompt_version 列迁移成功。
- 2026-10-15 已重新开启本学期全量 v2 历史回填：旧 v1 摘要/已发邮件会因版本落后自然重新入选，不重做 Notes/标题/GitHub。最新生产快照已推进到 v2 3/26 摘要完成、3/26 修正版邮件成功、1 条 in-flight、0 manual_review；严格保持历史单条串行。
- 2026-10-15 摘要 v2 本地门禁已通过：backend 72/72 unit + 11/11 API + fmt + Clippy 全绿；web/Worker 32/32 tests + lint + production build + Wrangler dry-run 全绿。Worker bundle 已实际包含 markdown-it，dry-run 仍正确识别 SUMMARY_EMAIL/R2/Assets bindings。
- 2026-10-15 摘要 v2 单元测试新增两条：固定验证通知→特殊签到→知识正文的章节顺序，并验证 canonical 恢复会忽略旧 v1 prompt、只认领带 v2 marker 的新 prompt。
- 2026-10-15 Worker 邮件回归测试已增强：断言 Markdown h2/strong/list 真正渲染为 HTML、邮件 HTML 不再含 ##/** 源码，并验证 html:false 会把原始 <script> 转义而非执行。
- 2026-10-15 Worker 邮件正文已改为真正 Markdown→HTML：使用 markdown-it，html:false，保留标题/粗体/列表等语义渲染并禁用 image；不再把 ##、** 当普通文本塞进 <br>。纯文本 alternative 仍保留原 Markdown。
- 2026-10-15 Repository 回归测试已升级为真实 v1→v2 场景：旧记录即使已有 v1 summary 且邮件已发送，只要 required version=2 仍会重新入选；prepare 后旧 summary/email checkpoint 被清空，但 succeeded、CID、GitHub commit/path 保持不变。
- 2026-10-15 摘要邮件队列已加版本门：backend 只会把 `summary_prompt_version=2` 的 succeeded 摘要交给 Worker，升级窗口内即使数据库里还保留 v1 文本，也不会继续发送旧格式邮件。
- 2026-10-15 摘要协议已升级为 v2：Archive prompt marker 与 idempotency key 都显式带 v2；提取 summary final 时必须位于当前版本 summary prompt 之后，避免重跑误认旧 v1 摘要。v2 prompt 固定章节顺序为“通知与待办 → 特殊签到与课堂互动 → 本堂讲了什么”，知识正文始终最后。
- 2026-10-15 摘要 v2 开始版本化：SQLite/模型新增 `summary_prompt_version`，历史候选可按 required version 重新纳入；新增 `prepare_summary_prompt_version`，升级时只清空旧 summary/email checkpoint，保留 Notes/标题/CID/GitHub。邮件候选也将只投递当前摘要版本，避免旧版摘要在升级窗口继续发送。
- 2026-10-15 全量历史摘要回填继续稳定推进：最新生产快照为 26 条 succeeded 中 3 条摘要完成、3 封邮件成功、1 条摘要 in-flight、0 条 summary_backfill_manual_review；当前正在处理 9/10 综合素养课程5《安宁疗护与临终选择》。监控终端已停止，生产 worker 本身继续按单条串行运行。
- 2026-10-15 历史摘要生产 canary 通过：10/14 医学人口学在原 CID `6acf6db0-59b8-83e8-8a59-02155c5cc4ca` 中恢复 title_final_ordinal=25，并追加 920 字摘要 final ordinal=28；数据库 status 始终为 succeeded，GitHub commit 仍为 `c1803a34c72ffcbb8b3f9f45fc39c709c0826ffd`、路径未变化。摘要邮件成功，Message-ID=`<66JGNn8IIPiCdUWy2m57G7f8fjgRNmeg6ak4@zjhstudio.com>`，attempt_count=0。
- 2026-10-15 历史摘要 backend 已部署 N1，SHA256=`520ef5775e24b3bae82f14fb0d61511a6ac49af0581d0fae4d6aa547f6b8baa3`，service active+enabled、local health=ok。生产已解除 canary ONLY key：`CLASSFLOW_SUMMARY_BACKFILL_ENABLED=true`、`SINCE_DATE=2026-09-01`、`ONLY_LECTURE_KEY=`，按正常 Notes 优先、历史单条串行运行。
- 2026-10-15 全量历史回填已验证跨记录推进：9/7 综合素养课程5《科研素养与科研诚信》恢复标题 checkpoint 后成功补出 1047 字摘要；当时统计 26 succeeded 中已有 2 条摘要完成，证明不是 canary 特例，后续剩余记录会沿同一 durable queue 逐条推进。
- 2026-10-15 历史摘要 backfill 本地门禁通过：backend unit 70/70、API integration 11/11、cargo fmt --check PASS、Clippy --all-targets -D warnings PASS。下一步进入 ARM64 构建与 N1 单条 canary 部署。
- 2026-10-15 历史摘要 backfill 实现已通过 focused tests：notes 15/15、repository 14/14；rustfmt 仅报告格式差异，现已统一格式化。
- 2026-10-15 Repository 回归测试覆盖历史摘要关键不变量：补 title ordinal、标记 summary requested、写 summary final 后，记录仍必须是 succeeded，原 github_commit_sha/github_notes_path 保持不变，并从 backfill 候选中消失。
- 2026-10-15 旧记录 title_final_ordinal 恢复规则已实现并加单元测试：只接受“最新标题 prompt 之后”的 assistant final，且 normalize 后必须与数据库中已经发布的 notes_title 完全一致，避免把其他 assistant 输出误认成标题边界。
- 2026-10-15 历史摘要的永久错误语义已隔离：summary submission 返回错误 conversation、终止或压缩重做终止时，Live 新课仍可进入 failed；HistoricalBackfill 只标记 summary_backfill_manual_review，绝不破坏原 succeeded Notes。
- 2026-10-15 summary stage 的成功 checkpoint 已完成分流：Live 摘要继续进入 publishing；HistoricalBackfill 只写 summary_markdown/ordinal 并保持 succeeded，因此旧课程不会产生第二次 GitHub 发布。
- 2026-10-15 第三轮 summary stage 已开始区分 Live 与 HistoricalBackfill 两种完成语义；正常新课仍按原链路进入 publishing，历史回填将使用独立的“保持 succeeded”完成路径。
- 2026-10-15 历史摘要 backfill 已接入 Notes cycle：只有正常 pending/generating/publishing 队列为空时才会推进历史记录；旧记录会先从原 Archive canonical messages 恢复 title_final_ordinal，再复用原 conversation 进入第三轮摘要。当前实现仍保持单候选串行，不会与新课堂争抢 Archive。
- 2026-10-15 历史摘要 backfill 的 SQLite 接口已补齐：候选查询只选择 succeeded+原 conversation/Notes/标题齐全+summary 为空的记录，并优先继续已请求摘要的同一条；可单条 lecture_key 锁定。新增“恢复 title_final_ordinal”“历史 summary ready 保持 succeeded”“永久错误只冻结 backfill 不回退原成功 Notes”三类更新接口。
- 2026-10-15 历史摘要 backfill 配置骨架已加入：新增 `CLASSFLOW_SUMMARY_BACKFILL_ENABLED`、`CLASSFLOW_SUMMARY_BACKFILL_SINCE_DATE` 与 `CLASSFLOW_SUMMARY_BACKFILL_ONLY_LECTURE_KEY`。默认完全关闭，生产可先锁定单条 lecture_key 做 canary，再清空 ONLY 进入低速全量回填。
- 2026-10-15 ClassFlow 第三轮课堂摘要 + 邮件推送已生产上线：现有 ChatGPT Project 流程由“完整 Notes → 同 conversation 标题”延长为“完整 Notes → 标题 → 同 conversation 摘要”；摘要目标约 500～1000 汉字、硬上限 2000 字符，超限会在同一 conversation 继续请求压缩，考试/小测/作业/课程安排及临时点名、课堂提问、额外签到/缺勤排查等通知类信息要求优先保真。SQLite 新增 title/summary ordinal、summary checkpoint 与独立邮件投递 retry 字段；邮件失败不会回滚 Notes/GitHub 成功状态。
- 2026-10-15 ClassFlow 邮件发送链已生产完成：`classflow-web` Worker 增加受 `BACKEND_TOKEN` 保护的 `/__classflow/email-summary`，Cloudflare Email Service `SUMMARY_EMAIL` binding 固定允许 `classflow@zjhstudio.com` 发件，收件 Gmail 使用 Worker secret。生产 Worker Version=`95cfec26-ce2c-40e4-bb21-fdc8d1c12f2d`；N1 经 `classflow.zjhstudio.com` + Access Service Token 发真实 smoke 成功，HTTP 200，Message-ID=`<bguJ6qJb587NqUFfB3EGiqOeNMd6bKwJOLeu@zjhstudio.com>`。
- 2026-10-15 新 backend 已用全局工具链 `D:\\App\\Zig\\zig.exe` 0.15.2 + `D:\\App\\Rust\\.cargo\\bin\\cargo-zigbuild.exe` 交叉构建；项目内临时 Zig/zip 已删除。ARM64 backend SHA256=`1613d18f95e809caf3c06fa6ef19e2b89823ccff6486a5a1ffa67ce02f3dd964` 已原子部署 N1，`classflow-backend.service` active+enabled，本机 health=ok，携 Access Service Token 的公网 health=HTTP 200；生产 env 已启用 `CLASSFLOW_SUMMARY_EMAIL_ENABLED=true` 并指向正式 Worker 私有端点。部署后 SQLite 新列已自动迁移，原 26 succeeded / 1 failed Notes 保持不变。
- 2026-10-15 最终门禁：backend 68/68 unit + 11/11 API integration + Clippy `-D warnings` + fmt 全绿；web/Worker 32/32 tests + lint + production build + Wrangler dry-run 全绿。没有为验收向生产 SQLite 强行插入 synthetic lecture；第三轮摘要的真实课堂闭环将在下一堂自然生成 Notes 时被动观察，邮件服务本身已由 N1 真实 smoke 证明可达。
- 2026-10-13 ClassFlow 首屏性能修复已生产完成：ARM64 backend SHA256=`f0efcbb2aff059a643f743183cec68f1fb6e126bc98146371cf09a3a2a1e4c50` 已原子部署 N1，classflow-backend active、health=ok；部署前无 pending/running 任务。N1 复测 `/tasks` 热态约 0.16～0.20s（首次冷请求 1.74s），`/courses` 约 0.16～0.19s，SmartClass auth 约 0.12～0.24s；SSE tasks_snapshot 首事件完整 data line 约 0.17～0.28s。已登录生产浏览器 smoke 中公网 EventSource 从 request 到 200 约 0.78s，任务列表直接出现且无“SSE 首帧超时→HTTP fallback”红框。
- 2026-10-13 Cloudflare Access 会话也已收敛：ClassFlow/PocketTTY 共用的 reusable GitHub policy `8d1c62d7-443b-4ba5-83e4-df207b16793b` 从 24h 调整为 336h（14 天），与 LifeOps 对齐；ClassFlow 的 Service Auth 机器策略未改。Cloudflare API 回读确认 classflow/PocketTTY GitHub policy 均为 336h。
- 2026-10-13 首屏轻量投影后端门禁全绿：新增 transcript 边界回归 PASS；backend 68/68 unit + 11/11 API integration PASS；Clippy --all-targets -D warnings PASS；fmt --check PASS。下一步部署 N1 并重复 tasks/courses/SSE 首帧生产基准。
- 2026-10-13 首屏轻量投影改动已按 rustfmt 规范化；首轮 fmt --check 仅发现两处自动换行格式差异，未进入编译/逻辑测试阶段。
- 2026-10-13 ClassFlow 首屏性能根因已定位并进入修复：N1 本机 `/api/v1/tasks` 实测约 2.5～4.9s、`/api/v1/courses` 约 2.7～5.4s；251 条任务的列表查询每次无意义读取约 35.53 MiB transcript_json + 2.57 MiB transcript_text，而最终 tasks 摘要仅约 157 KiB。已把任务 HTTP/SSE 与课程概览切到轻量投影，详情/课程正文路径继续读取完整 transcript，并补“概览不加载 transcript、完整查询仍保留”回归测试，待全量门禁与 N1 生产复测。
- 2026-10-11 ClassFlow 分享站正式域名迁移与根路由修复已完成上线：生产 URL=`https://classflow-share.zjhstudio.com/`，Worker Version=`d17a9c82-8b7a-438f-b78c-0a61e201e962`；Cloudflare API 确认 Custom Domain enabled=true、workers.dev enabled=false、previews_enabled=false。根路径现稳定 302 到 `/share`，旧 workers.dev 返回 404。公开 GitHub tree/Markdown 已加 3 次短退避重试与 Cache API 成功响应缓存；web lint、30/30 tests、production build、Wrangler dry-run 全绿；20 轮线上 smoke 中 root/share/tree/private-api 全部符合 302/200/200/404，0 失败，抽样 Notes Markdown=200。
- 2026-10-11 开始修复 ClassFlow 分享站根路由并迁正式域名：目标 `classflow-share.zjhstudio.com`；配置将显式 `run_worker_first=true`、`workers_dev=false`、`preview_urls=false`，部署后做根路径/分享页/公开 Notes API/私有 API smoke。
- 2026-10-11 首轮正式域名连续 smoke 发现 `/public/notes/tree` 仍有间歇性 GitHub 上游 502（5 次中出现 2 次），已追加公共 GitHub GET 的 429/5xx/网络异常三次短退避重试，并用 `caches.default` 缓存成功的 tree/Markdown 响应；缓存不可用或写失败时自动退化，不影响主读取链。
- 2026-10-11 永久缺段残片 Notes 已生产上线：ARM64 backend SHA256=`fbe3ec220eac06eed9fa3f6b0aabfc500945c6feb48d6f3954c9c0384ebf2fa1`，N1 `classflow-backend.service` active，`/api/v1/health`=ok。9/8 综合素养课程5/谢娟已从“无 Notes job”进入 sequence=2 的 Notes 流程；9/10 安宁疗护随历史插入从序号2安全迁到序号3并重新发布，正文未重生成。9/8 当前 pending 的唯一原因是 Archive 账户级 429 cooldown（submission=retry_waiting），不再是永久缺段判定或 DOM drift 阻塞。- 2026-10-11 残片课堂后端完整回归通过：cargo fmt --check PASS，backend 67/67 unit + 11/11 API PASS，Clippy -D warnings PASS。
- 2026-10-11 残片课堂改动已按 rustfmt 规范化，仅格式变化，无行为变化。
- 2026-10-11 残片课堂 ASR 标题改为 `# 课堂 ASR（残片）`，完整课堂继续保持 `# 完整课堂 ASR`，避免模型从标题误判材料完整性。
- 2026-10-11 残片课堂边界测试已补：1 成功 + 1 永久缺源可生成并带缺失警告；ASR/可恢复失败继续阻塞；全部分段永久缺源且没有任何 ASR 时仍不创建空 Notes。
- 2026-10-11 build_lecture_asr_markdown 已显式写入成功转写数、永久缺失数和数据完整性说明；残片课堂会告诉 ChatGPT 只能基于现有 ASR 整理、不得补写缺失时段，完整课堂则标记全部分段已转写。
- 2026-10-11 修正残片转写改动中的终端乱码误写：成功分段标题已恢复为正常 `【第N节 HH:MM-HH:MM】`，并更新 transcript_ready 注释为“永久缺源可残片、可恢复失败仍阻塞”的真实语义。
- 2026-10-11 LectureGroup 的最终可处理边界已调整：至少一个成功非空 ASR，其他分段必须成功或 downloading 阶段明确资源不存在/HTTP 404/410；永久缺失分段会在 combined transcript 中写入不可臆造占位。
- 2026-10-11 决策修正：明确“资源不存在/404/410”属于永久源缺失，不再无限等待不存在的录像；若同堂已有成功 ASR 分段，应生成残片 Notes 并显式标注缺段。下载中断、ASR 失败等可恢复故障仍继续阻塞 Notes，避免把可修复的数据损失固化进笔记。
- 2026-10-11 Archive 职责回收版 backend 已部署 N1：ARM64 binary SHA256=9cea82304ff49b56205510da4f70fea3d0200666820a7b260c2bd35dabdaf60c，classflow-backend.service active，/api/v1/health=ok。首次复杂部署命令因 PowerShell 提前展开远端 $() 导致新文件未 chmod、systemd 203/EXEC，自动 rollback 到旧版成功；随后按上传→hash→chmod→原子替换→restart 分步重新部署成功。
- 2026-10-11 生产 backfill 从部署前 4 succeeded / 1 generating / 16 pending 推进到 7 succeeded / 12 generating / 2 pending；旧版在 Archive 重启窗口留下的 9/14 思政 manual_review 已通过正式 resume_existing API 恢复，并成功发布为《新时代思想创立与体系》。部署后未产生新的 manual_review/submission_unknown/safe_resubmit/本地全局429冷却。
- 2026-10-11 ClassFlow Archive 职责回收完整门禁通过：backend lib 64/64 PASS，API integration 11/11 PASS，Clippy --all-targets -D warnings PASS；本地 429 cooldown 已删除，Notes/title 新提交使用 Archive 幂等 submission，历史 recovery_kind 仅保留旧数据兼容。
- 2026-10-11 新增 Archive submission 解析回归：固定 retry_waiting+nextAttemptAt、accepted+conversationId、failed+lastError、旧 Bridge result.conversationId 四种契约，避免后续接口演进重新把 429/排队语义泄漏回 ClassFlow。
- 2026-10-11 cooldown 清理首轮编译发现 build_state() 还残留一行已删除字段的初始化；已补删该行，继续全量扫描/回归。
- 2026-10-11 ClassFlow 本地 429 cooldown 已彻底移除：删除 notes_submit_cooldown_until、CLASSFLOW_NOTES_429_COOLDOWN_SECS、相关解析/测试与测试夹具字段。429/恢复时间现在只有 Archive 一个真相源；历史 submission_unknown/safe_resubmit 数据结构仅为旧任务兼容保留。
- 2026-10-11 title-only 与标题重做均迁入 Archive 幂等 submission：初次 key 固定到 lecture+notes_final_ordinal，重做 key 再绑定被拒标题 final 的 ordinal。Archive 一旦持久化 queued，ClassFlow 即 checkpoint title_requested_at；之后只查 submission/canonical，retry_waiting/429 不再由 ClassFlow 自己计时。
- 2026-10-11 Archive submission helper 已拆为只读 get_archive_submission 与 get-or-enqueue 两层；标题进入队列后可持续只读检查 failed/retry_waiting，而不必重建或重复 POST 动态 title prompt。
- 2026-10-11 Notes 新建 conversation 已切换到 Archive 幂等 submission：key=classflow:lecture:<lecture_key>:notes；queued/processing/retry_waiting 保持 pending，accepted 才 checkpoint conversationId 进入 generating，failed 才转人工失败。网络超时/5xx/429 只保留 pending 等 Archive/下一轮恢复，不再制造新的 submission_unknown，也不再判断 DOM drift 字符串。
- 2026-10-11 Phase 3 新增统一 Archive submission helper：先 GET /v1/submissions?key=...，只有 404 才 POST /v1/turns；解析 queued/processing/retry_waiting/accepted/failed，并兼容旧 Bridge 的同步 result.conversationId。网络不确定时下一轮只查同一幂等键，不再需要靠重发正文猜测是否已提交。
- 2026-10-11 Phase 3 worker 已取消 ClassFlow 侧“整堂严格串行”门禁：pending job 可以在同一轮交给 Archive，真正的 ChatGPT POST 串行、间隔与 429 cooldown 由 Archive submission queue 统一控制。
# 2026-10-11 标题 429 纳入全局 cooldown

- 真实 9/14 思政 title-only 重试收到 Archive 429，响应明确给出 active API cooldown 的绝对截止时间；旧逻辑只对主 Notes 429 启动 600 秒本地 cooldown，标题 429 会掉进 manual_review，且可能早于 Archive 实际截止时间再次撞限流。
- 现在主 Notes / title-only 共用同一全局 cooldown；优先解析 Archive 响应中的 "until <RFC3339>"，与本地配置冷却取较晚者。
- title-only 提交前会先检查全局 cooldown；429 时保持 generating，仅记录“标题请求遇到 Archive 429，已进入全局冷却”，到期后自动继续，不再转 manual_review。
- 新增 Archive 绝对 cooldown 解析回归测试；Notes targeted tests 12/12 + Clippy -D warnings 全绿。
# 2026-10-11 历史 Notes backfill 改为严格串行

- Notes worker 现在只要检测到任意 generating/publishing 任务，就不会再提交新的 pending conversation；一堂课必须完成主 Notes、标题和 GitHub 发布后，下一堂才允许进入 ChatGPT。
- 该保护与既有 429 cooldown 叠加：避免历史回灌每个 poll 周期都继续开新会话，降低 ChatGPT/Archive 限流与并发状态复杂度。
- 2026-09-07 综合素养课程5 已完成真实恢复验证：canonical title prompt 被安全认领，没有重复 title turn；最终发布为 综合素养课程5/Notes/1-科研素养与科研诚信.md。
# 2026-10-11 Notes 标题阶段支持 canonical 反查恢复

- 历史 backfill 暴露出 title-only turn 与主 Notes 一样存在 transport unknown：请求可能已被 ChatGPT 接受，但 ClassFlow 没收到 Bridge 响应。旧逻辑会转 manual_review，之后若直接 resume 会再次提交标题，存在重复 turn 风险。
- 已新增“提交标题前先查 canonical messages”保护：当 title_requested_at 为空时，先在 notes_final_ordinal 之后搜索本系统固定前缀的 user title prompt；若已存在则认领并写 title_requested_at，绝不重发；canonical 暂不可达时宁可等待，也不提交。
- 真实 2026-09-07 综合素养课程5 已验证该场景：主 Notes final ordinal=28；title prompt ordinal=29；assistant final ordinal=31，标题为“科研素养与科研诚信”。此前客户端只记录到“标题请求结果未知”，现在可无重复 turn 地恢复。
- 新增回归测试 should_recognize_existing_title_prompt_after_transport_unknown；backend 64/64 unit + 11/11 API integration + Clippy -D warnings 全绿。
# 2026-10-11 ClassFlow 全阶段通知 outbox 完成

- 新增持久化 stage_events outbox：业务主链只负责把事件写入 SQLite，独立 notification worker 异步 POST webhook；通知渠道故障不会反向拖垮下载、ASR 或 Notes。
- 通知事件使用稳定 event_key + UNIQUE 去重，支持 pending/sent/failed、attempt_count、last_error、next_attempt_at、sent_at；失败按 30s/60s/120s... 指数退避，最高 1 小时，达到最大尝试次数后停止。
- 已覆盖关键流水线事件：新录播 discovered/queued、下载 started/succeeded、后续“开始...”阶段 started、ASR succeeded、task 最终 succeeded/failed、Notes started/succeeded/failed。失败事件保留真实 stage，便于直接判断卡在下载、抽音频、上传、转写或 Notes。
- Notes 与 task 写通知均为 best-effort；outbox 自身写入异常只记日志，不改变主任务状态。
- 配置新增 CLASSFLOW_NOTIFICATIONS_ENABLED / CLASSFLOW_NOTIFICATION_WEBHOOK_URL / TOKEN / POLL_INTERVAL_SECS / MAX_ATTEMPTS。当前尚未发现已配置的通知 webhook secret，因此代码可部署但生产投递保持关闭，待绑定实际接收渠道。
- backend 全量回归：63/63 unit + 11/11 API integration + Clippy -D warnings 全绿。
# 2026-10-10 429 冷却与公开分享站生产验收

- 新 backend 已部署，SHA-256 205431b5b04ad096314e7079ad7c1bcf2d25be02fb8ce60ab65f8f2670ba4701；CLASSFLOW_NOTES_ENABLED 已恢复 true，历史 backfill 继续保留 18 条 pending。
- 生产 429 验收通过：首次 Archive 429 后 SQLite 中只有 1 条 pending 被写入“已触发全局提交冷却”，其余 17 条没有轮流重试；日志记录全局冷却 600 秒至 18:28:51。
- 管理 Worker 的 Cloudflare Access 无法通过应用代码绕过，因此朋友分享页改为独立 public Worker，避免降低管理端 Access 安全边界。
- 新公开 Worker：classflow-notes-share.zhangjiahe0830.workers.dev，Version 8b9b3483-c493-4f5a-82ee-3b33a957f37a；仅绑定 ASSETS，不含 BACKEND_TOKEN/R2 私有写入/SmartClass/Archive。
- 线上 smoke：/share 无 Access 登录；公开 tree 返回真实 6 个 Markdown；泌尿生殖系统 Notes 为 2/3/4；Markdown 正文 200；/api/v1/tasks 返回 404。
- 分享 Worker 测试新增根路径重定向、管理 API/私有产物拒绝、SPA 回退；web 当前 29/29 tests，lint/build 通过。
# 2026-10-10 历史 Notes 补跑 429 全局冷却

- 历史 backfill 放开后暴露真实调度缺陷：18 个 pending 在 Archive 返回 429 时会因为当前 job 的 updated_at 后移而轮换到下一堂，短时间内把整批课程逐一撞限流。
- 已临时将生产 CLASSFLOW_NOTES_ENABLED=false，保留 18 个 pending，不删除、不重建 conversation。
- AppState 新增全局 Notes submission cooldown；Archive 任一新建请求收到 429 后，整条“新建 conversation”通道默认冷却 600 秒。冷却期间 generating / publishing 继续推进，不冻结已有 CID 的收尾。
- 新增 CLASSFLOW_NOTES_429_COOLDOWN_SECS，默认 600；低于 60 秒会被保护性提升到 60 秒。
- 冷却判断补了未来/过期/空值边界测试；本轮 backend 60/60 unit、11/11 API integration、Clippy -D warnings 全通过。
- 下一步为部署后重新开启 Notes，并用真实 SQLite updated_at 验证 429 后只触碰 1 条 pending，而不是轮询整批。
# 2026-10-10 朋友分享页进入实现

- 分享前端采用同一 Worker 的 /share，但与管理 API 完全隔离：浏览器只调用 /public/notes/tree 与 /public/notes/file。
- Worker 只读取公开仓库 ZJHSteven/med-notes-2026-fall-y3 的 Git tree 与 raw Markdown，并过滤为 课程/Audio/*.md 与 课程/Notes/*.md；不向朋友暴露 BACKEND_TOKEN、SmartClass 登录、任务重试或 Archive 控制面。
- 分享页支持按课程切换、Notes/ASR 双分类、Markdown 预览与下载；移动端自动改为单列阅读。
- 已新增 SharePage 独立回归测试，验证公开索引 -> Notes Markdown 读取且页面不出现管理入口。
# 2026-10-10 Notes 课程内序号修复

- GitHub 实仓核对发现真实命名缺陷：Notes 序号此前按“课程 + 老师”取 MAX(sequence_no)+1，导致同一课程换老师后重新从 1 开始；泌尿生殖系统已出现 1 / 2 / 1。
- 已改为同一学期、同一课程按 date + start_time 全量重排，完全脱离老师维度和发现顺序。
- 历史 backfill 若插入更早课程，后续已 succeeded 且序号变化的 Notes 会自动切回 publishing；发布器会写新编号路径并删除数据库记录的旧 GitHub 路径。
- 新增真实场景回归：10/8、10/9、10/10 已发布后再补 9/30，最终必须得到 1/2/3/4，三个旧 succeeded 自动变 publishing。专项测试通过，Clippy -D warnings 通过。
- 为避免修复期间错误编号继续发布，生产 classflow-backend 已临时停止；待新 binary 部署后再恢复并继续 9 月历史补跑。
# 2026-10-10 Phase 3 架构收敛：Notes 复用既有 course 聚合

- 已确认用户质疑成立：ClassFlow 早期即以 `course_key = semester|date|course|teacher` 作为课程聚合真相源，并持续生成 `manifest.json + merged/course.md`；Phase 3 后来新增的“30 分钟课间 + 最多 4 段”lecture 聚类属于重复业务边界。
- 生产数据库实证：2026-09-01 以来旧 course 聚合共 22 组，新 lecture 算法也得到 22 组，单组最多 3 个 segment，没有任何真实课程因新规则获得额外拆分价值。
- 代码已收敛：保留 `LectureGroup/lecture_key` 仅作为现有 Notes 状态机与 API 的兼容包装/稳定 ID；`group_tasks_into_lectures()` 现在只按既有 `course_key` 分组，不再使用 30 分钟间隔或 4 段上限重新定义课堂。
- `LECTURE_MAX_GAP_MINUTES=30` 仅保留为“无课表时，最后录像结束后多久允许启动 Notes”的 fallback grace，不再参与分组。
- 回归已通过 backend 58/58 unit、11/11 API integration、cargo fmt、Clippy -D warnings。
- 当前历史补跑事实：tasks 中 234 条 succeeded、10 条 failed；本学期 9/7 至 10/10 已成功 ASR 的 course 聚合约 22 堂，而 lecture_notes 目前只有 3 条且全部 succeeded，因此约 19 堂历史课程尚未进入 Notes 状态机，后续将从 2026-09-01 起逐步 backfill。
# 2026-10-10 Phase 3 正式结项

- Phase 3 生产主链已从“单堂 smoke”升级为连续三堂真实课全部 `succeeded`：
  - `2026-10-08 13:30-16:15` -> conversation `6ac9426f-6124-83e9-9cc8-84f010189e53` -> `子宫卵巢与乳腺肿瘤`；
  - `2026-10-09 13:30-16:15` -> conversation `6ac9e328-f8fc-83ea-8f1e-bdbbec69b752` -> `急性肾损伤机制与表现`；
  - `2026-10-10 08:00-08:45` -> conversation `6ac9eb3d-d298-83ea-b976-10e989bdde24` -> `慢性肾衰机制与表现`。
- 10/9 的 Bridge 响应曾在客户端侧丢失，但实际 Project conversation 已存在；现在数据库支持 `submission_unknown`，会用 Lecture Key 通过 Archive 本地索引反查并验证用户消息，找到唯一 CID 后自动认领继续，禁止盲目双发。
- 10/10 的旧失败是 `DOM drift detected before navigation`，Archive 明确证明请求尚未导航，因此归类为 `safe_resubmit`；DOM baseline 修复后安全重新提交成功，没有制造重复 conversation。
- Notes 首次输入不再维护第二套“轻量正文”，直接复用课程库可下载的完整 lecture Markdown，保留学期/课程/老师/日期/时间/录像片段数/Lecture Key，便于审计和模糊提交恢复。
- lecture 封堂现在优先使用 LifeOps/学习通课表先验：快照包含 13 门课程、56 个时间块；有匹配课表时按计划结束时间 + 15min grace 进入 Notes，无匹配课表才退回原来的录像间隔启发式。10/9 三段明确聚成 `13:30-16:15` 一堂，10/10 明确只是一节 `08:00-08:45`。
- 标题规则已收紧：优先 4-9 个汉字、尽量不超过 12 个字，确实无法概括时最多 24 字；同一课程历史标题会随 title-only prompt 一并提供，重复标题或过长标题会在同一 CID 自动要求重命名，不允许“病理一/病理二/上/下/续”式弱区分。
- 前端已改为课程级“课程 ASR / Notes”双视图。45min SmartClass segment 只作为后台聚合信息，不再逐段暴露“查看/下载 ASR”；课程级保留课程 ASR、课程清单、Notes 下载，异常时按 `submission_unknown / safe_resubmit / manual_review` 显示不同恢复动作。
- 本轮最终回归：backend 58/58 unit + 11/11 API、`cargo fmt --check`、Clippy `-D warnings` 全绿；web 23/23 Vitest + production build 全绿。
- ARM64 production binary SHA256=`f67ddaa60317fcf52e10d9a7b0012a932c95a988806ea317194f9f3c4acf7fe9`，与 N1 当前运行文件完全一致；N1 15:36 启动日志明确加载 13 门课程课表先验。最新前端 Worker Version ID=`52bd1590-b3bb-4a96-8db2-165a8742be46`。
- 结论：Phase 3（lecture -> ASR -> ChatGPT Project Notes -> title -> GitHub -> 课程库展示/恢复）正式结项。后续工作转入 Phase 2.5 课表驱动采集、全阶段通知和 Phase 5 摘要/分享，不再作为 Phase 3 阻塞项。Pi/Codex 模型与提示词实验独立在本机 Benchmark 中进行，不属于当前 ClassFlow 主线。

# 2026-10-10 Phase 3 首堂生产 E2E 已闭环

- 单堂 smoke：`2026-10-08 泌尿生殖系统 / 王栋`，lecture key=`778240ecd041a40a7ef28f4c50a8b858a1e353e4d8579b85ce40fed820f9dfe9`，Notes conversation=`6ac9426f-6124-83e9-9cc8-84f010189e53`。
- 完整 lecture ASR -> Archive Bridge -> Project `课堂录音→笔记` -> Notes final -> 同 CID 标题 continue turn -> GitHub Contents API 全链成功；最终 SQLite 状态=`succeeded`。
- 最终主题名：`宫颈子宫与卵巢肿瘤、滋养层疾病及乳腺癌`。标题 turn 已由 Archive canonical SQLite 确认为 `finished_successfully / end_turn=1`，没有创建第二个 conversation。
- GitHub 最终发布 commit=`0a7e3372930d339146765dd91fb07ddb4db0f66f`；规范路径：
  - `泌尿生殖系统/Audio/10.8-泌尿生殖系统-王栋.md`
  - `泌尿生殖系统/Notes/1-宫颈子宫与卵巢肿瘤、滋养层疾病及乳腺癌.md`
- GitHub tree 已核验旧临时路径 `2026-10-08-1330-1615-ASR.md` 与 `1-病理学｜泌尿生殖系统疾病理论课第三部分.md` 均已清理，不会保留重复文件。
- N1 曾出现一次 `error decoding response body`，最终定位不是 Bridge JSON 格式错误，而是 Windows Archive daemon 意外退出导致 Cloudflare 到本机 origin 返回 502。daemon 恢复后 N1 公网 `/health`=HTTP 200，worker 自动从已有 CID/canonical messages 继续完成标题解析与发布，无需重新生成 Notes。
- 生产自动 Notes 起点仍为 `2026-10-10`；历史课程不会因为本次 E2E 自动批量回灌，失败历史 job 仍维持人工 retry 策略。

# 2026-10-10 移动端任务/课程详情改为独立页面

- 根因：此前 `@media (max-width: 1100px)` 仅把 `.panel__grid` 从双列改成单列，导致手机端详情被简单堆在完整列表下方；列表越长，用户点击后越难抵达详情。
- 新增共享 `useResponsiveDetailNavigation()`：窄屏点击任务/课程时通过 `history.pushState()` 打开详情页，iOS 左滑返回 / 浏览器返回统一由 `popstate` 回到列表；进入详情前保存 `scrollY`，返回恢复原列表位置。
- TaskPanel / CoursePanel 桌面端行为保持不变；<=1100px 时同一时刻只显示 master 或 detail。详情顶部新增“返回任务队列 / 返回课程库”按钮，与系统返回共用 history 路径。
- 手机详情改为自然页面滚动：取消窄屏详情 72vh 固定高度、事件区/完整课堂列表内部限高，避免在一个小卡片里再套多个滚动容器。
- `scrollIntoView` 使用可选调用，兼容测试环境和极简 WebView 未实现该 DOM API 的情况；真实浏览器仍会在进入详情后把 panel 对齐到视口顶部。
- 新增移动端回归测试：任务台与课程库分别覆盖 `list-page -> 点击 row -> detail-page -> popstate -> list-page`，并断言点击详情时只创建一条 `history.pushState()`。
- 测试环境说明：jsdom 不会因为 stub `matchMedia()` 自动执行真实 CSS media query，因此移动端返回按钮在 role 查询中按 hidden 元素读取；测试关注 React/history 状态机，最终 CSS 可见性另由生产构建与浏览器实测确认。
- Testing Library 对 CSS `display:none` 元素不会稳定计算 accessible name，即使 `{hidden:true}` 也会受 jsdom CSS 能力影响；返回按钮断言改为直接检查 `.mobileDetailBack` DOM 文本，history 与页面 class 仍按真实状态机验证。
- 移动端测试把 `requestAnimationFrame` stub 成同步执行，确保 scroll restore 在 `afterEach` 撤销全局 stub 前完成，消除 jsdom 自带 `window.scrollTo` 未实现警告。
- full-suite 偶发出现课程列表已加载但详情 effect 尚未完成的时序抖动；单测独立运行 580ms 正常。仅把“课程总稿与清单按钮”测试等待窗从默认 1s 放宽到 3s，不改变生产请求/渲染逻辑。
- 生产发布完成：`classflow-web` Worker Version ID=`46964252-08cf-4317-a17a-1fbaf8cac54b`，入口仍为 `https://classflow-web.zhangjiahe0830.workers.dev`。发布前 `lint + 22/22 tests + production build` 全绿。

- 2026-10-10 Phase 3 生产架构最终收敛：N1 ClassFlow backend 作为唯一状态机；完整 lecture ASR 通过 Archive Bridge 发往既有 ChatGPT Project `课堂录音→笔记`，拿到 CID 后 checkpoint，后续只读 Bridge canonical lifecycle/messages。Windows/Bridge 明确离线时 pending 自动恢复；incident/abnormal/模糊提交结果均不自动重发，等待人工 retry。成功后 N1 通过 GitHub API 直接发布到新仓库 `ZJHSteven/med-notes-2026-fall-y3`，Windows 桌面仅保留普通 clone `大三上笔记`，不再承担生成 daemon 或自动 push。
- 2026-10-10 03:37~03:43 首个 production E2E 已成功：`2026-10-08 泌尿生殖系统` 三段 lecture 只创建 1 个 Project conversation `6ac9426f-6124-83e9-9cc8-84f010189e53`，Archive 于 03:43:06 落 canonical final，N1 于 03:43:34 标记 succeeded 并通过 GitHub Contents API 发布 `Audio/2026-10-08-1330-1615-ASR.md` 与 `Notes/1-病理学｜泌尿生殖系统疾病理论课第三部分.md`。全程 `passive429=0 / cooldown=null`。
- 首个 Notes 抽检发现 ChatGPT final 使用 `:::writing{variant="document" ...}` UI wrapper，GitHub 因而混入 block 容器和前置说明。已新增发布前规范化：识别完整 writing block 后只保留内部 Markdown，并把 metadata `title` 作为标题兜底；普通 Markdown 保持原样。现有 E2E 将复用同一 CID 重新处理并覆盖文件，不创建第二个 ChatGPT turn。
- 用户复核“大二下笔记”后纠正正式命名：历史 Audio 一贯是 `4.13-循环系统-邵珩.md`、`6.10-消化系统-张丹芳.md` 这类 `月.日-课程-老师.md`；历史 Notes 是 `1-开课介绍.md`、`5-动脉粥样硬化、冠状动脉粥样硬化与冠心病.md` 这类 `N-主题.md`。此前首个 E2E 的 `2026-10-08-1330-1615-ASR.md` 与 `1-病理学｜泌尿生殖系统疾病理论课第三部分.md` 仅为错误 MVP 命名，不作为正式规则。
- 正式方案改为“正文与标题分两阶段”：Archive Notes final 清洗后先 checkpoint `notes_markdown / notes_sha256 / notes_final_ordinal`，再在原 Project conversation 上 `continue` 一次 title-only prompt，等待 ordinal 更大的第二个 assistant final 后才进入 publishing。数据库新增 `notes_final_ordinal / title_requested_at` 两个可迁移列；标题失败的人工 retry 若已有 Notes + CID，只回到标题阶段，不重发完整课堂。
- GitHub 发布路径同步改为历史口径，并增加旧路径清理：新 Audio=`<课程>/Audio/月.日-课程-老师.md`，新 Notes=`<课程>/Notes/N-主题.md`；若 job 中已有旧错误路径，先写新文件，再通过 Contents API 删除旧路径，避免仓库留下双份。
- 标题清洗单测额外覆盖了 `“主题”。` 这类常见模型输出；引号与句末标点现在作为同一组边界字符一次剥离，避免文件名残留尾部中文引号。
- 生产重处理时发现 Notes worker 在 `notes_final_ordinal=29` 后迟迟没有提交 title-only turn；Archive 无 lease/live/actor-submit，说明请求压根未发。定位到新增 nullable checkpoint 映射使用了 `try_get(...).ok()`，可能把 SQL NULL 以非 Optional 类型解码后产生错误语义。现已统一改为 SQLx 原生 `row.get::<Option<T>>()`，确保 `title_requested_at=NULL` 必然映射为 `None`，从而正确进入标题提交分支。
- 已确认当前课程库 web 仅实现 `LectureArtifactName='asr.md'`，`Notes 尚未生成` 只是静态占位；Notes API/status/Markdown 预览/下载/手动 retry 仍需本轮接入。
- 2026-10-09 14:xx Phase 3 产品边界再次收敛：Notes 生成单位不是 SmartClass 单个 45min segment，而是同日/同课程/同老师、课间不超过 30min 的连续 segment 簇；最多 4 段，实时场景在最后一段结束 +30min 后关闭。整簇 ASR 一次性发送到既有 ChatGPT Project `课堂录音→笔记`，一簇一个全新 conversation，不做发送前摘要或逐块笔记化。
- Phase 3 MVP 决定优先机械复刻历史云端工作流，而非等待本地 prompt benchmark：Windows Notes Worker 将使用 `chatgpt-archive actor send --mode new --project "课堂录音→笔记" --wait-final`，manifest 持久化 lecture_key / task+hash / CID / final message+hash / title / Notes artifact，保证异常恢复不重复发课。课程库后续按 lecture 提供 `下载 ASR` + `下载 Notes` 双入口；Notes 命名为课程内 `N-具体主题.md`，优先复用 ChatGPT conversation title，过泛时再由便宜 title-only model 生成文件名。
- Phase 3 的 lecture 生成单元已开始落代码：`course.rs` 新增 `group_tasks_into_lectures` / `LectureGroup`，固定规则为同日同课同老师、相邻课间 <=30min、最多 4 个 SmartClass segment；只有全部源 task `succeeded` 且 transcript 非空才允许 `combined_transcript()`，输入仅加入 `【第N节 HH:MM-HH:MM】` 轻边界，不做摘要/重排。`lecture_key` 以第一源 segment 为稳定根，后续正常追加第 2/3/4 节不会改变已有 identity。真实 13:30/14:25/15:30 型三段聚类、长间隔拆分、5 段异常保护、课程身份变化、不完整 ASR 阻塞、key 稳定性均已覆盖；针对性 11/11，backend 全量 46/46 unit + 11/11 API + fmt + Clippy 全绿。实现提交 `7a5dbb4`，rustfmt 提交 `eae0f7b`。
- lecture 已进入课程库 API：`CourseDetailResponse` 新增 `lectures[]`，每项返回稳定 `lecture_key`、起止时间、segment/succeeded 数、`transcript_ready` 和源 task IDs；新增 `GET /api/v1/courses/{course_key}/lectures/{lecture_key}/artifacts/asr.md`，只有完整 ASR 齐备时才导出带课程元数据和轻量 `【第N节】` 边界的 Markdown，未齐备返回明确 NotFound 而不是半截稿。API 集成测试已真实 intake -> worker success -> course detail lecture -> lecture ASR 下载；当前全量 47/47 unit + 11/11 API + fmt + Clippy 全绿。实现提交 `286823c`，rustfmt 提交 `4c807ea`。
- 2026-10-09 13:33 SmartClass 人工重新登录后生产 `/api/v1/smartclass/auth` 已恢复 `authenticated=true`，Collector 随即成功完成一次 21 天扫描：`total_count=28`，28 条标准录播全部已存在，无新增、无重复。进一步协议观测显示，访问 `CourseList.aspx` 会重新下发 `OnlineUser` Cookie，`expires` 精确为请求时间约 +10 分钟，证明至少该 Cookie 采用 10 分钟滑动过期；现有 600 秒 Collector 恰好踩在边界，不应作为长期“保活+查课”耦合方案。已在 `PLANS.md` 规划 Phase 2.5：用 7~8 分钟轻量 heartbeat 独立保活，`GetMyVideoList` 改为按课表/下课事件触发，启动/重新登录/Unauthorized 后保留 backfill 兜底；服务端绝对 Session TTL 继续长期观测。
- 2026-10-09 已通过 `chatgpt-archive` 找回旧《设计科学实验》《课堂笔记测试规划》《恢复实验进展》会话，并确认 `D:\Workspace\LectureNoteBench-pilot` 当前分支 `pilot/codex-v1`、工作树 clean。旧实验已做到 P4-A2 顺序锚点：血液课 case 中 28 处来源引用从 S001 单调推进到 S012，自动校验通过；去锚点成品 vs 历史 P0 经 Sol medium A/B 交换位置盲评两次均稳定胜出（confidence 0.94 / 0.91）。当前实验计划已切到 Pilot 2 跨课堂形态泛化，因此 ClassFlow Phase 3 将复用该成果：一边先搭 transcript/Audio/manifest/Git 幂等骨架，一边完成叙事型、行政+正课混合型、高术语中英混杂医学型三类 P0 vs A2 gate；通过后再固化 `anchor_transcript -> LLM -> validate -> strip anchors -> Notes` 为正式 Stage 1。
# 项目状态快照

## 当前结论（必须最新）
- 已完成：`2026-09-22` 排查并修复 N100 重启后的 SmartClass 历史重复回灌。根因是旧任务时间使用 `HH:MM`、Collector 回传 `HH:MM:SS`，而旧 `segment_key` 直接哈希原始时间字符串，导致同一 NewID 被视为新片段。
- 已完成：生产 SQLite 已备份到 `/home/zjhsteven/classflow-backups/classflow-before-dup-clean-20260922-0101.db`，备份 `PRAGMA quick_check=ok`；另保留 `/home/zjhsteven/classflow-backups/duplicate-task-cleanup-20260922.json` 作为 15 条重复任务的清理审计清单。
- 已完成：15 条确认重复任务已从 N100 SQLite 删除，其中包含 `pending=1 / running=4 / failed=2 / succeeded=8`；对应运行中本地临时目录已清理，已完成重复任务产生的 R2 单节 Markdown/JSON 也已删除。
- 已完成：删除重复行后，已调用 ClassFlow 自身 `sync_course_artifacts()` 重建 5 个受影响课程的 manifest 与 merged/course.md，避免课程总稿继续包含重复片段。Cloudflare 部署侧仅绑定 `classflow-artifacts` R2，没有 D1 数据库绑定；任务元数据仍以 N100 SQLite 为准。
- 已完成：生产 `CLASSFLOW_SMARTCLASS_COLLECTOR_ENABLED=false` 并已重启生效，日志明确显示 `SmartClass Collector 未启用`；Bridge 登录态过期问题暂不处理，避免恢复前再次 backfill。
- 已恢复：清理后数据库中只剩 2026-09-21 的 5 条真实新任务。4 个 worker 已正常取走前 4 条并进入转写阶段，最后 1 条正常排队；`实验诊断学 08:00` 已实际进入本地 Qwen sidecar，确认生产流水线恢复工作。
- 已完成：代码层加入三层防护：`normalize_segment_time()` 将零秒 `HH:MM:SS` 规范为 `HH:MM`；`build_segment_key()` 使用规范化时间；Repository 在 `segment_key` 之外用上游稳定 `NewID` 兼容旧数据库记录，避免旧哈希再次被补录。
- 已完成：SmartClass `video_to_intake_item()` 入库前统一课时时间格式；新增 `HH:MM` / `HH:MM:SS` 等价、非零秒保留、旧 `segment_key + 同 NewID` 兼容去重回归测试。
- 已完成：本轮代码验证全部通过：`cargo fmt --check`、`cargo check`、`cargo test`、`cargo clippy --all-targets --all-features -- -D warnings`；后端单元测试 27 项、API 集成测试 11 项全部通过。
- 已部署：`2026-09-22 15:38 CST` 已将去重修复同步到 GitHub 与 N100，N100 release 构建成功并重启 `classflow-backend.service`；4 个 worker 正常启动，`/api/v1/health` 返回 `ok`，生产 Git HEAD 为 `2d7edc1`。部署前后队列均为空，未打断任何任务；`CLASSFLOW_SMARTCLASS_COLLECTOR_ENABLED=false` 继续保持，日志明确显示 `SmartClass Collector 未启用`。
- 已完成：`2026-09-14` 已将 CampusBox 上领先 `origin/main` 的 13 个本地 ASR/provider 提交回收至 Windows 主工作区；CampusBox/Linux 全量后端测试通过。同步时发现测试模块硬编码 Unix `ExitStatusExt`，现已改为按 `unix/windows` 条件导入，恢复 Windows 开发机的跨平台测试能力。
- 现状：`2026-05-31` 本地 ASR 第一阶段代码接入和真实课程端到端冒烟都已完成；线上后端环境已经切到 `CLASSFLOW_ASR_PROVIDER=local_qwen`，并确认真实任务不再走 DashScope 上传与提交链路。
- 已完成：Linux 侧本地 Qwen3 ASR 独立冒烟已经跑通。当前机器已从 `llama.cpp` `b7798` 源码编出 Linux 版 `libggml*.so / libllama.so`，并接到 `CapsWriter` 的 `qwen_asr_gguf/inference/bin/`；Python 虚拟环境位于 `/home/zjhsteven/CapsWriter-Offline/.venv`。
- 已完成：真实中文音频样本 `CapsWriter-Offline/CapsWriter-Offline/2026/05/assets/(20260529-195742)嗯，帮我干一个小事情啊！.mp3` 已在本机 CPU 模式下得到非空转写结果：`嗯，帮我干一个小事情啊。`，单次总耗时约 `32.6` 秒。
- 已完成：已定位 `CapsWriter` 当前源码里的一个关键坑：`QwenASREngine.transcribe()` 默认参数会把 `duration=0.0` 传给 `load_audio()`，而当前 `load_audio_*()` 实现会把 `0.0` 解释为“读取 0 帧”，导致表面看起来“模型跑了但结果为空”。后续 sidecar 必须规避这个调用方式。
- 已完成：仓库内已新增 `tools/local_asr/local_qwen_asr_once.py`，并已实测对真实中文音频输出标准 JSON，包含 `ok/provider/text/tokens/timestamps/performance/raw` 字段。
- 已完成：后端已新增 `apps/backend/src/asr/` 模块、`DashScopeAsrProvider` 与 `LocalQwenAsrProvider`，并把 `CLASSFLOW_ASR_PROVIDER` 接入 `AppState`。
- 已完成：`worker.rs` 当前已支持按 provider 分流：
  - `dashscope` 模式继续走原有上传 OSS + 提交百炼 + 轮询的老逻辑。
  - `local_qwen` 模式跳过云端上传，直接对抽出的 `audio.wav` 调用本地 Python sidecar，然后继续原有 Markdown/JSON/课程总稿产物流程。
- 已完成：后端本轮验证已通过 `cargo check --manifest-path apps/backend/Cargo.toml`、`cargo test --manifest-path apps/backend/Cargo.toml`、`cargo clippy --manifest-path apps/backend/Cargo.toml --all-targets --all-features -- -D warnings`。
- 已完成：已确认 `ClassFlow` 当前转写流程仍然把 DashScope 上传、提交任务、轮询结果直接写在主流程里，本轮必须先抽出 ASR provider 接口，再接入本地 provider。
- 已完成：已确认服务器上的 `CapsWriter-Offline` 目录虽然包含可复用的 Python 源码和模型文件，但本质上是 Windows 打包产物，里面的原生依赖主要是 `.dll / .pyd`；这份目录不能直接当 Linux 运行时使用。
- 已完成：已确认 `CapsWriter` 的 Qwen3 引擎存在文件级入口 `QwenASREngine.transcribe(audio_file=...)`，因此“先走文件转写，不做 WebSocket fallback”这条技术路线成立。
- 已完成：已安装并登录 `gh`，确认本机可访问 GitHub；账号 `ZJHSteven` 名下已有 `CapsWriter-Offline` fork。
- 已完成：已在 `/home/zjhsteven/CapsWriter-Offline/CapsWriter-Offline-src` clone 干净源码工作树，并接好 `origin + upstream` 双远端，后续可以标准方式拉取上游更新并承载 Linux 适配改动。
- 已完成：真实后端环境 `/etc/classflow/backend.env` 已显式写入：
  - `CLASSFLOW_ASR_PROVIDER=local_qwen`
  - `CLASSFLOW_LOCAL_ASR_PYTHON=/home/zjhsteven/CapsWriter-Offline/.venv/bin/python`
  - `CLASSFLOW_LOCAL_ASR_SCRIPT=/home/zjhsteven/ClassFlow/tools/local_asr/local_qwen_asr_once.py`
  - `CLASSFLOW_LOCAL_ASR_WORKDIR=/home/zjhsteven/CapsWriter-Offline/CapsWriter-Offline`
  - `CLASSFLOW_LOCAL_ASR_MODEL_DIR=/home/zjhsteven/CapsWriter-Offline/CapsWriter-Offline/models/Qwen3-ASR/Qwen3-ASR-1.7B`
  - `CLASSFLOW_LOCAL_ASR_ALIGNER_DIR=/home/zjhsteven/CapsWriter-Offline/CapsWriter-Offline/models/Qwen3-ForcedAligner/Qwen3-ForcedAligner-0.6B`
- 已完成：系统级 `classflow-backend.service` 已在 `2026-05-30 21:14:44 CST` 重启到新配置，健康检查 `http://127.0.0.1:8787/api/v1/health` 返回 `{"service":"classflow-backend","status":"ok"}`。
- 已完成：真实课程任务 `9b7c24df-fc5d-43c6-9a9b-62b99b8674af` 已成功完成，关键事件时间如下：
  - 任务开始：`2026-05-30 21:16:26 CST`
  - 开始本地转写：`2026-05-30 21:17:51 CST`
  - 本地转写完成：`2026-05-30 23:28:36 CST`
  - 整任务成功：`2026-05-30 23:29:09 CST`
- 已完成：这条真实任务与历史 DashScope 任务 `90a154be-9ee1-48fc-9e4b-449d629d18ee` 使用同一个 `mp4_url`，因此可以直接做同源对比；它不是新的音频样本。
- 已完成：这条真实课程的音频时长为 `45` 分钟（`2700s`）。本地任务总耗时约 `7963.78s`（`2h 12m 44s`），其中脚本内部记录的纯转写耗时约 `7835.59s`，端到端总 `RTF≈2.95`，纯推理 `RTF≈2.90`。
- 已完成：同源历史 DashScope 任务总耗时约 `350.32s`（`5m 50s`），对应端到端 `RTF≈0.13`。因此在这台 `Intel N100 / 4C / 7.5GiB RAM` 机器上，当前本地 CPU 方案大约比这条历史云端链路慢 `22.7x`。
- 已完成：本地推理过程中观测到 `local_qwen_asr_once.py` 的 CPU 占用约在 `282% ~ 369%`，相当于持续占用 `2.8 ~ 3.7` 个核心；内存占用约在 `58.5% ~ 64.9%`，按整机 `7.5GiB` 估算约 `4.4 ~ 4.9GiB` 常驻内存。任务完成后系统剩余可用内存约 `5.4GiB`，未出现 OOM。
- 已完成：同源文本对比显示，本地结果与 DashScope 历史结果的字符级相似度约为 `0.9461`。当前没有人工标注真值，不能严肃给出 `WER/CER`；但从可读性上看，本地文本整体连贯、主体内容一致，主要差异集中在：
  - 标点与语气词轻微不同；
  - 个别词句存在替换或省略；
  - DashScope 版本整体更长一些（约 `11694` 字），本地版本约 `10963` 字。
- 已完成：已确认当前实现不是“常驻 sidecar + 空闲回收”，而是“每个任务启动一次 Python 单次脚本，任务结束即退出”。虽然 `CLASSFLOW_LOCAL_ASR_CONCURRENCY=1` 会让本地转写串行排队，但 `CLASSFLOW_LOCAL_ASR_IDLE_SHUTDOWN_SECS=1800` 目前只是配置项，代码里没有真实生命周期逻辑，因此不会实现“空闲 30 分钟再关”的效果。
- 已完成：本地 ASR 已从“单次脚本模式”升级成“常驻 sidecar 模式”。当前后端行为变为：
  - 第一个本地任务到来时懒启动 sidecar；
  - sidecar 启动时一次性加载模型；
  - 后续任务通过本地 HTTP 复用同一个 sidecar；
  - 超过空闲阈值后自动关闭 sidecar。
- 已完成：短音频队列冒烟已验证通过。使用 3 条 10 秒样本任务（`b6370aa0... / 1ba13cb4... / ba192024...`）确认：
  - 后端没有为每个任务反复拉起新 Python 进程；
  - 3 条任务在同一个 sidecar `pid=409795` 中顺序完成；
  - sidecar 日志明确显示 `transcribe start -> transcribe done -> next transcribe start` 的串行顺序；
  - 空闲 `15s` 后 sidecar 收到 `shutdown requested`，随后健康检查端口消失，说明空闲回收已生效。
- 已完成：短音频 sidecar 复用冒烟的实测数据：
  - sidecar 首次模型加载耗时约 `7.46s`
  - 10 秒样本手工第 1 次请求总耗时约 `31.36s`
  - 10 秒样本第 2 / 3 次请求约 `36.64s / 36.61s`
  - 说明模型加载阶段已被复用，后续请求不再重复付启动代价；真正耗时主体仍是 CPU 推理本身。
- 正在做：补充本地 ASR 线程调优入口。当前已经确认：
  - `CapsWriter` 的 `LlamaContext` 默认会把 `n_threads` 设为 `cpu_count / 2`；
  - 在这台 `Intel N100 / 4 核` 机器上，默认就是 `2` 线程；
  - `ClassFlow` 现已新增 `CLASSFLOW_LOCAL_ASR_THREADS / CLASSFLOW_LOCAL_ASR_THREADS_BATCH`，准备做 `2 核 vs 4 核` 实测对比。
- 已完成：`CLASSFLOW_LOCAL_ASR_THREADS / CLASSFLOW_LOCAL_ASR_THREADS_BATCH` 已完成本机对比测试，当前结论是“把线程改到 4 并没有带来显著收益”。
  - 测试样本：从真实课程 `audio.wav` 开头裁出的 `20s` 片段 `/tmp/classflow_local_asr_bench_20s_start.wav`
  - `threads=0`（沿用 CapsWriter 默认）：
    - 总耗时 `44.96s`
    - `/usr/bin/time` 总 CPU `341%`
    - 采样平均 CPU `264.8%`，峰值 CPU `342%`
    - 峰值 RSS `4496760 KB`（约 `4.29 GiB`）
    - 结果文本：`嗯。`
  - `threads=4, threads_batch=4`：
    - 总耗时 `44.35s`
    - `/usr/bin/time` 总 CPU `351%`
    - 采样平均 CPU `280.8%`，峰值 CPU `353%`
    - 峰值 RSS `4500648 KB`（约 `4.29 GiB`）
    - 结果文本：`嗯。`
  - 结论：
    - 同一片段下总耗时只缩短了约 `0.61s`，提升约 `1.4%`，可以视为基本无显著收益。
    - 内存几乎不变，CPU 只略高一点，说明当前瓶颈不只是 `llama.cpp` 解码线程数。
    - 更重的耗时仍集中在 `prefill + encode + align`，单纯把解码线程从默认策略拉满不能根治当前 N100 上的慢速问题。
- 已记录：一次 `60s` 中段样本 `/tmp/classflow_local_asr_bench_60s.wav` 在本地测试中返回空文本，不适合作为识别质量对比样本；但它的资源占用仍给了一个侧面参考：
  - 默认线程下约 `102.10s` 才结束，
  - `/usr/bin/time` CPU 约 `373%`，
  - 峰值 RSS 约 `4586748 KB`（约 `4.37 GiB`）。
- 已确认：当前这台机器并没有真正启用本地 GPU 推理路径。
  - `onnxruntime.get_available_providers()` 结果是 `['AzureExecutionProvider', 'CPUExecutionProvider']`；
  - 当前 `libllama.so` 也没有可见的 CUDA / Vulkan 等 GPU 后端；
  - 因此当前本地 ASR 的性能瓶颈主要仍在 CPU 推理，不存在“误开弱 GPU offload 反而拖慢”的现象。
- 已完成：已按当前业务目标关闭本地 ASR 的 `Force Aligner`。
  - 关闭位置：`tools/local_asr/local_qwen_asr_common.py`
  - 当前本地 ASR 默认只产出纯文本，不再计算词级时间戳。
  - 输出兼容策略：
    - `timestamps` 固定为空数组；
    - `tokens` 在无对齐模式下回退为“整段文本一个 token”；
    - `duration_seconds=0`；
    - `align_time=0.0`。
  - 关闭后的真实冒烟样本：
    - 输入：`/tmp/classflow_local_asr_smoke_10s.wav`
    - 输出文本：`嗯，帮我干一个小事情啊。`
    - `load_seconds≈4.72s`
    - `transcribe_seconds≈29.51s`
    - `encode_time≈4.88s`
    - `prefill_time≈23.59s`
    - `decode_time≈0.98s`
    - `align_time=0.0`
  - 说明：这一轮已经确认“关掉时间对齐后，后端标准化、JSON 输出、Rust 测试”都没有被打坏。
- 已完成：后端接入 sidecar 时顺手修复了一个误杀问题：
  - 旧实现给本地 sidecar HTTP client 写死了 `30s` 总超时；
  - 在 N100 CPU 上，连 10 秒样本都可能超过 30 秒；
  - 现已改为：只有显式配置 `CLASSFLOW_LOCAL_ASR_TASK_TIMEOUT_SECS > 0` 才按该值做总超时，否则不硬杀。
- 已完成：后端完整验证已再次通过：
  - `cargo test --manifest-path apps/backend/Cargo.toml`
  - `cargo clippy --manifest-path apps/backend/Cargo.toml --all-targets --all-features -- -D warnings`
  - 其中顺手修复了原有 `SSE` 测试中的 SQLite 行映射脆弱点：显式列清单替代 `SELECT *`，避免新增列后 `SqliteRow` 索引越界。
- 已完成：已查明当前 CPU 没完全打满的一个上游直接原因：`CapsWriter` 的 `qwen_asr_gguf/inference/llama.py` 默认把 `n_threads` 设成 `cpu_count // 2`，在 `Intel N100 / 4 核` 上会默认只给解码器 `2` 个线程；这与我们之前观察到的 CPU 利用率偏低相吻合。
- 已完成：已查到上游导出代码里有一条对“真批内并行”的直接限制说明：`audio encoder do not support batch inference to keep precision`。这意味着“把 3 条音频真正打成一个 batch 同时前向”不是当前现成能力，深改难度明显高于先做线程数调优和常驻复用。
- 下一步：如果继续优化吞吐，优先应做：
  - 给本地 sidecar 增加可配置 `n_threads / n_threads_batch`
  - 在 `N100` 上重测 `RTF`
  - 再决定是否值得继续深改上游做真正批内并行
- 现状：`2026-05-19` 已修正线上后端“最后写入产物”使用的 Worker 私有产物入口；真实 `/etc/classflow/backend.env` 中的 `CLASSFLOW_ARTIFACT_PROXY_BASE_URL` 已从旧 `workers.dev` 开发域名改为正式部署域名 `https://classflow.zjhstudio.com/`。
- 已完成：已回滚本轮误把历史文档中所有旧 Worker 域名机械替换为正式域名的错误修改；历史排查记录继续保留当时真实使用过的 `classflow-web.zhangjiahe0830.workers.dev`。
- 正在做：重启系统级 `classflow-backend.service`，让后端进程重新读取新的产物代理域名，并做健康检查与私有产物写入探针。
- 现状：`2026-04-22` 已完成网络健康闸门与百炼 `task_id` 检查点实现；后端格式化、编译、测试与 Clippy 均已通过。
- 已完成：新增网络健康闸门模块，支持在外部请求遇到网络类错误后切换为不健康状态，通过配置的探针连续成功后再恢复执行；真实流水线和产物存储已接入该闸门。
- 已完成：任务表新增 `dashscope_task_id` 与保存时间字段；百炼录音文件 REST 异步转写提交成功后会立即保存 `task_id`，后续转写阶段重试会优先复用安全窗口内的旧 `task_id`。
- 已完成：已实现 `task_id` 失效兜底：旧 `task_id` 超出安全窗口或百炼返回 404 / 不存在 / 过期类错误时，会清理检查点并用有效的上传检查点重新提交转写。
- 已完成：新增回归覆盖网络健康探针从失败恢复、转写阶段失败后复用同一个百炼 `task_id`、旧 `task_id` 返回 404 后清理并重新提交，以及产物失败后仍从转写检查点续跑。
- 已完成：验证已通过 `cargo fmt --check --manifest-path apps/backend/Cargo.toml`、`cargo check --manifest-path apps/backend/Cargo.toml`、`cargo test --manifest-path apps/backend/Cargo.toml`、`cargo clippy --manifest-path apps/backend/Cargo.toml --all-targets --all-features -- -D warnings`。
- 下一步：上线前需要重启真实 `classflow-backend.service` 才会生效；上线后重点观察 AP 漫游窗口内任务是否从“失败重试”变为“暂停等待恢复”。
- 现状：`2026-04-22` 已完成 `speedtest-tracker`、校园网认证脚本、AP 漫游与 ClassFlow 写产物失败的对齐排查；本轮没有修改业务代码。
- 已完成：`speedtest-tracker` 已确认由 `/home/zjhsteven/speedtest-tracker/docker-compose.yml` 启动，容器创建于 `2026-03-06 19:10:19 +0800`，配置 `restart: unless-stopped` 与 `SPEEDTEST_SCHEDULE="*/30 * * * *"`；数据和日志保留在 `/home/zjhsteven/speedtest-tracker/config`。
- 已完成：已执行 `docker stop speedtest-tracker`，当前容器状态为 `Exited (0)`；数据未删除，后续如要恢复可从原 compose 目录重新启动。
- 已完成：`campus-login.timer` 实际周期是 `OnUnitActiveSec=10min`，不是 5 分钟；北京时间 `2026-04-21 21:22 / 21:32 / 21:42 / 21:52` 几次执行都检测到百度可访问并退出，没有触发校园网门户登录 POST。
- 已完成：北京时间 `2026-04-21 21:29:18~21:29:24`，`wlp3s0` 从 AP `06:05:88:4b:c8:99` 尝试漫游到 `06:05:88:4b:bb:55` 和 `06:05:88:4b:cc:41`，两次认证超时后回到 `06:05:88:4b:c8:99`；同一秒 `mihomo` 报 TUN 默认接口变化，`cloudflared` 报 `timeout: no recent network activity`，随后 ClassFlow Worker 产物写入与 OSS 上传都出现请求失败/超时。
- 已完成：`21:39`、`21:41`、`21:46`、`21:54` 附近仍有 AP 切换或 deauth/reassoc；DHCP 每次很快拿回同一个 `100.65.37.205`，没有看到 IP 变化、等待门户认证、或认证脚本重登造成恢复延迟的证据。
- 下一步：治理优先级应先从无线链路稳定性入手，例如固定 BSSID/减少漫游、改用有线或更稳定 AP、保留 speedtest 暂停状态；之后再考虑系统级 QoS 或应用内 Worker 写入并发保护。
- 现状：`2026-04-22` 已完成写入产物失败的上传带宽与 `mihomo` 链路对照排查；本轮没有修改业务代码，只更新排查文档。
- 已完成：北京时间 2026-04-21 21:20 到 21:50 的时间线显示，失败窗口确实存在 `CLASSFLOW_UPLOAD_CONCURRENCY=2` 的 OSS 上传、最多 4 个任务 worker 的 Worker 产物写入、aria2 直连下载、Worker 代理请求并发重叠。
- 已完成：失败的 Worker 产物 JSON 体积约 `80KB~137KB`，Markdown 约 `9KB~15KB`；OSS 上传的是 `16kHz mono pcm_s16le` WAV，45 分钟理论约 `86MB`。因此 Worker 产物本身不大，不像是 30 秒内传不完，更可能是弱上行/链路切换时连接或响应被拖死。
- 已完成：`mihomo` 日志确认 OSS 上传走 `DIRECT`，Worker 写入走 `Kuromis[香港 01]`；失败最早窗口 `21:29:18~21:29:24` 同时出现 `wlp3s0` AP 漫游/重连、认证超时、TUN 默认接口变化、`cloudflared` QUIC `timeout: no recent network activity`。
- 已完成：`21:39`、`21:41`、`21:46`、`21:54` 附近继续出现 Wi-Fi AP 切换/掉 carrier，说明当晚网络底层确实不稳。`speedtest-tracker` 21:30 有外部连接，但数据库显示测速失败在 `ConfigurationError`，不是持续打满带宽的主证据。
- 下一步：若要治理，优先级建议为：先处理 Wi-Fi 漫游/不稳定和半小时 speedtest 干扰，再考虑系统级上行 QoS / `tc` 整形，最后补应用内 Worker 产物写入并发与更长退避重试。
- 现状：`2026-04-22` 已完成今天 `storing_artifacts` / “写入产物”偶发失败的只读排查；本轮没有修改业务代码，只更新排查文档。
- 已完成：已确认 2026-04-21 北京时间 21:31 到 21:45 之间共有 4 个任务在写 Worker 私有产物接口时失败，错误集中为 `请求超时` / `请求发送失败`，失败对象都是单节 `segments/*.json` 或相关单节产物；这些任务在 2026-04-22 00:27 到 00:31 左右重试后全部成功。
- 已完成：同一窗口内后端还多次记录 DashScope 临时 OSS 上传 `error sending request` 重试，说明当时外网出口 / 代理链路发生抖动，并非单个产物路径、Cloudflare Access 鉴权、R2 对象不存在或 404 类问题。
- 已完成：当前以真实后端进程环境、普通用户身份探针验证 `workers.dev` 与 `classflow.zjhstudio.com` 私有产物 `PUT` 各 10 次均返回 `204`；当前链路已恢复。额外发现 root 身份访问 `workers.dev` 会连接超时，说明本机代理/TUN 对不同用户或规则可能存在差异，后端进程应以 `zjhsteven` 身份的结果为准。
- 已完成：验证已通过 `cargo check --manifest-path apps/backend/Cargo.toml`、`cargo test --manifest-path apps/backend/Cargo.toml`（后端 25 项）、`cargo clippy --manifest-path apps/backend/Cargo.toml --all-targets --all-features -- -D warnings`、`npm test`（前端 19 项）、`npm run lint`、`npm run build`。
- 下一步：如果要把这类偶发失败进一步降到更低，可以另起修复计划，把产物写入从“单对象 3 次重试耗尽即整任务失败”调整为更耐抖的策略，例如更长退避、按对象继续补偿、改用自定义前端域名作为产物代理入口，或把 `workers.dev` 精确路由规则稳定到已验证的出口。
- 现状：`2026-04-13` 正在排查两个线上失败问题：一是“医学人文英语”历史任务重试时因为数据库仍有 `uploaded_source_url=oss://...` 而跳过上传，但临时 OSS 文件可能已经过期，导致后续转写报 `audio.wav not exist`；二是最近三节“毛泽东思想”任务在 `storing_artifacts` 阶段写 Worker/R2 产物失败，日志短码为 `HGP404`。
- 已完成：已确认“医学人文综合英语”任务 `498d9a22-0968-4929-89ed-b8336c8d1999` 的旧 `oss://` 上传路径来自 `2026-04-04`，到 `2026-04-13` 重试时百炼返回 `BadRequest.ResourceNotExist`；后端已新增 `uploaded_source_url_saved_at`，对百炼临时 `oss://` 使用 47 小时安全复用窗口，过期或历史缺时间戳时会重新上传音频。
- 已完成：已确认三条“毛泽东思想”失败任务 `bbcd053e-e4a5-4de9-880b-09a8f2c74a77`、`c81a5111-e0b3-4a22-9a5a-8b39404f1fb0`、`fa6c16b3-7125-4fae-8ac8-78f119cd7d99` 都已有转写检查点，失败点是后端写 Worker 私有产物；真实探针证明请求被 Cloudflare Access 先拦成 `302`，旧 `reqwest` 自动跟随重定向后变成空体 `404`。
- 已完成：后端 `WorkerArtifactStore` 已支持为“后端 -> Worker 私有产物接口”追加 `CF-Access-Client-Id` / `CF-Access-Client-Secret` 同类 Service Token 头，并禁用自动跟随重定向；错误信息现在会带 `path/url/HTTP/Location/响应体`。
- 已完成：本地后端验证已通过 `cargo fmt --check --manifest-path apps/backend/Cargo.toml`、`cargo check --manifest-path apps/backend/Cargo.toml`、`cargo test --manifest-path apps/backend/Cargo.toml`、`cargo clippy --manifest-path apps/backend/Cargo.toml --all-targets --all-features -- -D warnings`；新增回归测试覆盖临时 OSS 过期重试、未过期检查点复用、Worker Access 重定向诊断。
- 已完成：真实系统级后端环境文件 `/etc/classflow/backend.env` 已补齐“后端访问 Worker 私有产物接口”所需的 Access Service Token 变量；release 后端已重新构建并重启，健康检查返回 `200 OK`，私有产物接口 `PUT + DELETE` 探针均返回 `204`。
- 已完成：三条“毛泽东思想”真实失败任务已经重试成功并转为 `succeeded`：`bbcd053e-e4a5-4de9-880b-09a8f2c74a77`、`c81a5111-e0b3-4a22-9a5a-8b39404f1fb0`、`fa6c16b3-7125-4fae-8ac8-78f119cd7d99`。
- 已完成：医学人文综合英语任务 `498d9a22-0968-4929-89ed-b8336c8d1999` 已按新策略重新上传音频并提交百炼，证明旧临时 OSS 跳过上传的问题已修复；当前它仍失败在百炼内容类结果 `SUCCESS_WITH_NO_VALID_FRAGMENT`，不再是 `BadRequest.ResourceNotExist`。
- 下一步：若要继续处理医学人文综合英语，需要抽查该任务重新生成的 `audio.wav` 是否有有效人声、音量/声道是否异常，或改用更合适的转写参数/人工标记为无有效语音。
- 现状：`2026-04-13` 正在修复任务台请求风暴；已定位根因为前端 `TaskPanel` 的 `tasks -> loadTaskDetail -> loadTasks -> useEffect` 依赖链导致列表更新后反复触发阻塞式 `/api/v1/tasks` 加载，而不是后端 SSE 主动轮询。
- 已完成：已把任务台改为“任务列表首屏优先等待 SSE 首帧，SSE 不可用/首帧超时才退回 HTTP 列表兜底”；同时用 `tasksRef` 打断 `tasks -> loadTaskDetail -> loadTasks` 的回调依赖循环，手动按钮改为“重连任务流”。
- 已完成：前端验证已通过 `npm run lint`、`npm test`（19 项）、`npm run build`；新增回归测试确认 SSE 首帧成功时不会额外请求普通 `/api/v1/tasks`，且 SSE 不可用时只退回一次 HTTP 列表兜底。
- 已完成：前端 Worker 已重新部署到 `https://classflow-web.zhangjiahe0830.workers.dev`，当前版本号为 `1659f30b-44ae-4842-90d5-f5c3010ff388`；`wrangler deployments list` 已确认 100% 流量指向该版本，匿名线上探针返回 `302` 到 Cloudflare Access 登录页，符合当前访问策略。
- 现状：`2026-04-09` 已完成 Worker 的 Access 回源能力接入，并已重新部署到 `https://classflow-web.zhangjiahe0830.workers.dev`；当前版本号为 `fe03c7e2-42ff-4a06-9e6d-93996c9db66c`。
- 已完成：前端本轮验证已通过 `npm test`（17 项测试）、`npm run lint`、`npm run build`；新增测试覆盖了“Worker 回源时同时追加 `CF-Access-Client-Id` / `CF-Access-Client-Secret`”以及“只配置一半 Access 凭证时报显式错误”。
- 已完成：已把 `CF_ACCESS_CLIENT_ID` / `CF_ACCESS_CLIENT_SECRET` 写入 Worker secret；Worker 现在可以在回源后端时同时携带应用 Bearer Token 与 Cloudflare Access Service Token。
- 已完成：现网探针已确认 `https://classflow-web.zhangjiahe0830.workers.dev/api/v1/health` 与 `/api/v1/tasks` 现在都会 `302` 到 Cloudflare Access 登录页，说明 `workers.dev` 入口已经被 Access 收口。
- 已确认：带当前这组 Service Token 访问 `https://classflow.zjhstudio.com/`、`https://classflow.zjhstudio.com/api/v1/tasks` 以及 `https://classflow-web.zhangjiahe0830.workers.dev/...` 仍会 `302` 到登录页，且响应元数据里的 `service_token_status=false`。这说明 Token 已创建，但尚未被挂到对应 Access 应用的 `Service Auth` 策略里，或策略未命中对应域名。
- 现状：`2026-04-09` 已把 Worker 代理补成“可选携带 Cloudflare Access Service Token 回源后端”的形态；当后端 Tunnel 域名接入 Access 后，Worker 可以在继续附带 `BACKEND_TOKEN` 的同时，再附带 `CF-Access-Client-Id` / `CF-Access-Client-Secret`。
- 已完成：已确认“谁需要 Service Token”的边界：浏览器前端不需要，仍走人类登录 Access；Worker 需要，因为它要回源受 Access 保护的后端；`smartclass` 脚本若走 Worker / 前端域名，也不建议持有 Service Token，应复用浏览器登录态。
- 已完成：Worker 已新增“Access 头要么成对配置、要么都不配置”的显式校验，避免只填一半时出现难排查的 `401 / 302`。
- 现状：`2026-04-09` 已再次用现网探针确认当前真正裸奔的主入口不是 `classflow-backend.zjhstudio.com`，而是 `classflow-web.zhangjiahe0830.workers.dev`。该域名匿名访问 `GET /api/v1/tasks` 会直接返回完整任务列表，因为 Worker 会自动补上后端 Bearer Token。
- 已完成：已确认当前至少存在 3 个明确公网入口：`classflow.zjhstudio.com`（前端自定义域名）、`classflow-web.zhangjiahe0830.workers.dev`（Worker 默认域名）、`classflow-backend.zjhstudio.com`（cloudflared Tunnel 后端域名）。
- 已完成：现网探针已确认 `https://classflow.zjhstudio.com/` 与 `https://classflow.zjhstudio.com/api/v1/tasks` 当前都会 `302` 到 Cloudflare Access 登录页，说明自定义前端域名已经被 Access 保护。
- 已完成：现网探针已确认 `https://classflow-backend.zjhstudio.com/api/v1/health` 当前可匿名访问，而 `https://classflow-backend.zjhstudio.com/api/v1/tasks` 未带 Bearer Token 时会返回 `401`；这说明后端业务 API 目前主要依赖应用层 `CLASSFLOW_BEARER_TOKEN`，最外层并未接入 Access。
- 已完成：已确认 [apps/web/wrangler.toml](/home/zjhsteven/ClassFlow/apps/web/wrangler.toml) 目前尚未显式写入 `workers_dev = false`；后续若只在面板里关闭默认域名而不回写配置，下次 `wrangler deploy` 存在把 `workers.dev` 重新打开的风险。
- 正在做：按“先给 `workers.dev` 和自定义前端域名统一接入 Access，再让 Worker 通过 Access Service Token 回源受保护后端，最后显式关闭 `workers.dev`”的顺序整理最终收口方案。
- 现状：`2026-04-09` 这批“卡在 `storing_artifacts`、报 `error sending request for url (https://classflow-web...workers.dev/__classflow/artifacts/...)`”的故障已在线上完成归因与止血：`DIRECT` 不可用，`Exflux` 对照实验可恢复，说明 Worker 回源链路选择会直接决定最后一步产物写入是否成功。
- 已完成：线上 `/etc/classflow/backend.env` 已从 `CLASSFLOW_DASHSCOPE_MODEL=fun-asr` 修正为 `CLASSFLOW_DASHSCOPE_MODEL=fun-asr-mtl`，并已在系统级 `classflow-backend.service` 重启后确认真实进程环境变量生效，避免继续按旧模型计费。
- 已完成：以代表任务 `3a0da4ba-12c3-4b3e-8df3-21b5e179848f` 为样本验证后，原先 `9` 条 `storing_artifacts` 失败任务均已在线重试成功并转为 `succeeded`。
- 已完成：仓库后端已补强 `WorkerArtifactStore` 的连接超时、总超时、有限重试、错误上下文与 URL 规范化，并新增 `WorkerArtifactStore` 单元测试；本轮 `cargo test -p backend` 共 `14` 个单元测试与 `8` 个集成测试全部通过。
- 现状：按用户当前偏好，线上 `mihomo` 对 `classflow-web.zhangjiahe0830.workers.dev` 的精确规则已改回 `Kuromis` 主组，不再继续挂在 `Exflux` 兼容组。
- 已完成：已把前端请求形态拆清楚。任务台默认是“`/api/v1/tasks` 列表 HTTP + `/api/v1/tasks/stream` SSE 并发启动，随后再请求 `/api/v1/tasks/{id}` 详情”；课程库是“`/api/v1/courses` 列表 HTTP，随后串行请求 `/api/v1/courses/{key}` 与 `/api/v1/courses/{key}/artifacts/course.md`”。
- 已完成：已量化 Worker 链路与本机后端的时延差。当前本机直连后端 `GET /api/v1/tasks` 约 `49ms`，经 Worker 后约 `557ms`；本机直连后端 `GET /api/v1/tasks/stream` 首字节约 `0.4ms`，经 Worker 后约 `384ms`。这说明前端基础 RTT 的主要成本不在 Rust 后端，而在 `浏览器/本机 -> Worker -> Tunnel -> 后端` 这段链路。
- 已完成：已定位任务详情膨胀问题并修复。原先重详情接口样本为 `238466 B / 2.18s`，其中前端根本不用的 `transcript_json` 就占 `206697 B`；新版本详情响应已瘦到 `5795 B / 0.52s`，而下载用的 `task.json` 仍保留完整原始快照。
- 已完成：前端任务台已新增“首次列表短重试、首个列表成功后再建立 SSE、按 `updated_at` 命中的详情缓存”三项缓解改动；前端验证已再次通过 `npm run lint`、`npm test`（15 项）、`npm run build`，Worker 已重新发布到 `https://classflow-web.zhangjiahe0830.workers.dev`，版本号 `cbcd60b1-dbbc-4613-b5ea-b1a82d40d291`。
- 正在做：保留 `3` 条 `uploading_audio` 失败任务和 `1` 条百炼 `ASR_RESPONSE_HAVE_NO_WORDS` 失败任务作为活样本，下一步继续排查 DashScope 上传阶段的慢网 / 失败，以及前端首屏 `502`、`SSE` 首连不稳是否还需要进一步兜底。
- 现状：后端常驻方式已从 `systemd --user` 迁移为真正的系统级 `systemd` 服务；当前单元文件位于 `/etc/systemd/system/classflow-backend.service`，环境变量位于 `/etc/classflow/backend.env`，进程已归属 `/system.slice/classflow-backend.service`，不再依赖 SSH / VS Code Remote 会话存活。
- 已完成：旧的用户级单元 `~/.config/systemd/user/classflow-backend.service` 已 `disable --now`，新的系统级 `classflow-backend.service` 已 `enable --now`；本机 `http://127.0.0.1:8787/api/v1/health` 与公网 `https://classflow-backend.zjhstudio.com/api/v1/health` 已再次验证通过。
- 已完成：已确认当前这台校园机的真实运行目录与状态目录：仓库 `/home/zjhsteven/ClassFlow`，后端二进制 `/home/zjhsteven/ClassFlow/target/release/backend`，数据库 `/home/zjhsteven/.local/state/classflow/data/classflow.db`，临时目录 `/home/zjhsteven/.local/state/classflow/tmp`，本地产物目录 `/home/zjhsteven/.local/state/classflow/artifacts`。
- 已完成：已补充部署文档，写清当前机器真实路径、系统级 systemd 托管方式、Cloudflare Access / Service Token 的 Dashboard 配置步骤，以及后续收口 `workers.dev` 前必须先完成的准备项。
- 正在做：等待你按文档去 Zero Trust Dashboard 创建 Access 应用和 Service Token；等你把 token 建好后，我再把 Worker 代理补成“可带 Access 头访问受保护后端”的最终形态。
- 现状：前端“下载课程总稿”文件名已调整为 `月.日-课程名-老师.md`，例如 `3.10-心理危机干预与预防-赵朋.md`；这次只改浏览器下载显示名，不改后端原始日期、课程归组键或 R2 产物路径。
- 已完成：新增前端命名工具 `apps/web/src/courseDownloadFilename.ts`，并补上 4 条单元测试，覆盖标准日期、斜杠日期、非法文件名字符清洗、日期/老师缺失兜底。
- 已完成：前端本轮验证已通过 `npm test`（共 `15` 项测试）、`npm run lint`、`npm run build`。
- 已完成：Cloudflare Worker 已重新发布到 `https://classflow-web.zhangjiahe0830.workers.dev`，当前版本号为 `81191b71-ac36-4b71-ba66-5b2591d49fc4`；抽样验收已通过首页 `HTTP 200` 与 `/api/v1/health` 健康检查。
- 正在做：等待你在真实课程上再点一次“下载课程总稿”，确认新的下载名观感是否完全符合你之前的习惯；如果你也想把课程清单 `manifest` 改成同口径，我可以继续顺手统一。
- 现状：后端默认录音文件转写模型已从 `fun-asr` 调整为 `fun-asr-mtl`；模型配置入口已明确收口到 `/etc/classflow/backend.env` 中的 `CLASSFLOW_DASHSCOPE_MODEL`，上传凭证申请与异步转写提交会共同使用这一值。
- 已完成：已核对阿里云 2026-03-27 官方文档与真实 API 冒烟；当前 `fun-asr` 与 `fun-asr-mtl` 都可正常调用，且在“中国内地”价格页里同属 Fun-ASR 录音文件识别模型表。
- 已完成：已把默认模型改为 `fun-asr-mtl`，并同步更新 `apps/backend/src/config.rs`、`apps/backend/env.example`、`docs/deployment.md`、测试夹具默认值，以及本轮计划/进度文档。
- 已完成：本轮后端验证已通过：`cargo fmt --check --manifest-path apps/backend/Cargo.toml`、`cargo check --manifest-path apps/backend/Cargo.toml`、`cargo clippy --manifest-path apps/backend/Cargo.toml --all-targets --all-features -- -D warnings`、`cargo test --manifest-path apps/backend/Cargo.toml`。
- 正在做：等待你把服务器上的 `/etc/classflow/backend.env` 同步成新的模型值后，再决定是否需要我继续代你执行重启/部署步骤。
- 现状：主仓库代码、自动化测试、真实 DashScope 冒烟、后端常驻服务、Cloudflare Worker 外网代理均已打通；本轮已进一步收紧前端布局密度、为任务台/课程库补上固定面板高度与内部滚动、把任务/课程列表改成“日期越新越靠前”，并把课程总稿链路优化为“公开 Worker 直读 R2 + 前端预览内容复用到下载”。
- 已完成：方案已定稿；已确认本机具备 Rust、Node.js 与 ffmpeg；确认 `CapsWriter-Offline` 的百炼实现位于 `feat/bailian-cloud-migration` 分支；已清理 `cargo new` 误生成的子仓库元数据。
- 已完成：Rust 后端第一轮 `cargo check` 与单元测试已通过，核心骨架可编译。
- 已完成：Rust 后端接口级测试已通过，验证了鉴权、任务执行、课程聚合、失败重试。
- 已完成：已在用户目录安装 Node.js `v24.14.0`，并让 `node/npm/npx/corepack` 默认指向新版环境。
- 已完成：前端测试夹具已改成按 URL 分发假数据，消除了轮询与详情请求导致的顺序式 mock 串线问题。
- 已完成：前端旧编译残留 `worker/*.js` 已清理，`npm test` 已通过。
- 已完成：前端 `npm run lint`、`npm test`、`npm run build` 已全部通过，Worker 代理与 React 页面已形成可交付基础版本。
- 已完成：`smartclass-downloader` 已完成 `Gopeed / ClassFlow` 双模式投递改造；新增后端地址、Bearer Token、默认学期配置，并通过 `node --check` 与 `node --test`。
- 已完成：已补齐 `docs/api-contract.md`、`docs/deployment.md`、`apps/backend/env.example`、`apps/web/.dev.vars.example`、systemd 模板、cloudflared ingress 示例与临时目录清理脚本。
- 已完成：最终自动化验收已通过：
  - 后端：`cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo test`
  - 前端：`npm run lint`、`npm test`、`npm run build`
  - 脚本：`node --check smartclass-downloader.user.js`、`node --test smartclass-downloader.test.cjs`
- 已完成：后端以 `systemd --user` 方式常驻运行，监听 `127.0.0.1:8787`，健康检查与鉴权检查已通过。
- 已完成：使用本机生成的测试 MP4 跑通了真实流水线：`下载 -> ffmpeg 抽音频 -> DashScope 上传/轮询 -> 文本落盘 -> 课程总稿合并 -> 临时目录清理`。
- 已完成：Cloudflare Worker 已重新发布到 `https://classflow-web.zhangjiahe0830.workers.dev`，并已改为转发到 `https://classflow-backend.zjhstudio.com`。
- 已完成：前端“任务台 / 课程库”已取消 `5s / 8s` 定时轮询，改为“首次加载 + 手动刷新 + 窗口回到前台时同步一次”，从而避免界面闪烁与 Worker 持续计费。
- 已完成：已把后端运行环境与 Worker secret 的共享 Bearer Token 统一旋转到新值，并验证“后端直连无 token 为 401、带新 token 为 200；Worker 无需前端手带 token 即可访问受保护接口”。
- 已完成：`smartclass-downloader` 已调整为“指向 Worker 域名时可留空 Bearer Token”，并通过 `node --check` 与 `node --test`。
- 已完成：前端已补齐课程总稿/manifest 下载按钮，修复“总稿未生成时仍保留旧预览”的误导展示，并为任务/课程列表增加 hover、选中、按下反馈；新版 Worker 已重新发布。
- 已确认：`https://classflow.zjhstudio.com` 当前会被 Cloudflare Access 重定向到登录页；如果要公开访问，需要你在 Cloudflare Zero Trust 里调整 Access 策略。
- 已完成：后端已切入 `aria2c` 下载链路，并补齐下载重试/超时/低速退出、上传与转写并发拆分、DashScope 请求重试、上传阶段重试、上传检查点与转写检查点持久化、阶段级断点续跑；对应 `cargo test -p backend` 与 `cargo clippy -p backend --all-targets --all-features -- -D warnings` 已通过。
- 已完成：已把 Worker 的 R2 绑定骨架与后端 `worker` 产物模式代码接上；当前代码已支持“后端通过 Worker 私有接口写/读/删产物”，为后续 R2 生命周期、任务删除和前端下载入口打下基础。
- 已完成：后端已补上“任务级产物下载接口、失败任务彻底删除接口、课程产物重建函数，以及 SQLite 事件日志按天数/每任务条数裁剪”的代码与测试。
- 已完成：前端已重做任务台 / 课程库交互，补上了任务级下载、课程级下载、失败任务删除入口、固定高度的课程总稿预览区，以及基于 `motion` 的 hover / tap / 面板切换动画；对应 lint / test / build 已通过。
- 已完成：本地代码已补齐“更显著的切页 / 按钮 / 行项交互反馈、长错误文本自动换行、受控下载按钮及浏览器侧下载进度/速率显示、任务详情里的下载/上传阶段进度条”；前端 `npm run lint`、`npm test`、`npm run build` 已再次通过。
- 已完成：后端任务模型与 SQLite 已补齐 `progress_percent / transferred_bytes / total_bytes / rate_bytes_per_sec / eta_seconds` 五个实时传输字段；音频上传阶段会回写上传进度；此前下载阶段虽然已经接入了解析逻辑，但真实排查后确认仍存在“只在进程退出后统一写库”的时序问题。
- 已完成：`aria2c` 的低速退出从“默认启用 32 KiB/s 阈值”改为“默认关闭，只有显式配置 `CLASSFLOW_DOWNLOAD_LOWEST_SPEED_LIMIT_BYTES > 0` 才启用”，避免校园网低速场景被误杀。
- 已完成：前端已彻底移除 `useReducedMotion` / `MotionConfig reducedMotion` 相关分支，并把任务台改成“任务执行中自动短周期刷新”。
- 已完成：后端已定位并修复 `aria2c` 下载进度采集的核心根因：原实现先 `wait()` 再读 stdout/stderr，导致运行中不会持续写库；现已改为“进程运行中并发读取输出并即时上报进度”，并补上“退出前已能收到进度快照”的回归测试。
- 已完成：本轮验证与部署已完成：`cargo fmt --check`、`cargo check --manifest-path apps/backend/Cargo.toml`、`cargo test --manifest-path apps/backend/Cargo.toml`、前端 `npm run lint`、`npm test`、`npm run build` 全部通过；后端 `systemd --user` 服务已重启到新 `release`，Worker 已发布到 `https://classflow-web.zhangjiahe0830.workers.dev`。
- 已完成：真实任务 `a2d54821-60ad-4810-a44d-a74a7747a54a` 已验证通过两段进度链路：下载阶段一度显示 `99% / 471040 B/s / ETA 2s`，随后切到上传阶段显示 `18.90% / 1377435 B/s / ETA 50s`，证明前端现在能够拿到任务运行中的下载/上传进度与速率。
- 已完成：后端已新增任务摘要 SSE 路由，前端 TaskPanel 已改为 `EventSource` 订阅，Worker 沿用流式透传；右侧详情日志改为“选中加载 + 手动刷新/回到前台同步”兜底，不再跟随高频轮询。
- 已完成：在本轮模型修正验证期间，顺手修复了 `stream_tasks` 里的历史 Clippy 阻塞项：把只执行一次的 `loop + break` 等待逻辑改为单次 `recv()` 匹配，保证当前工具链下 `cargo clippy -D warnings` 可继续通过。
- 已完成：本轮验证已通过：后端 `cargo fmt`、`cargo check --manifest-path apps/backend/Cargo.toml`、`cargo test --manifest-path apps/backend/Cargo.toml`；前端 `npm run lint`、`npm test`、`npm run build` 全部通过。
- 已完成：已重新构建 `release` 后端并重启 `systemd --user` 服务；前端 Worker 已重新发布到 `https://classflow-web.zhangjiahe0830.workers.dev`，本机 `curl` 验证已能收到 `event: tasks_snapshot` 的 SSE 首帧。
- 已完成：前端已把左侧任务/课程列表、右侧任务详情日志、长错误提示、课程总稿预览全部改为“面板内滚动”，并整体压缩了字号、间距、卡片内边距，减少常见笔记本视口里来回滚整页的次数。
- 已完成：后端任务/课程列表排序已调整为 `date DESC` 优先；现在越接近当前日期的课程越靠前，不再被“更早录入但日期更旧”的课程顶到上面。
- 已完成：Worker 已新增“公开课程/单节产物请求直读 R2”分支，不再走“公开 Worker -> 后端 -> 私有 Worker -> R2”的自回环链路；课程总稿前端若已预览过正文，再点下载会直接复用内存中的 Markdown，不再重复请求。
- 已完成：本轮新增回归验证已通过：
  - 后端：`cargo test --manifest-path apps/backend/Cargo.toml`
  - 前端：`npm run lint`、`npm test`、`npm run build`
- 已完成：本轮最新代码已完成部署：后端 `cargo build --release` 后已通过 `systemctl --user restart classflow-backend` 重启；Cloudflare Worker 已重新发布到 `https://classflow-web.zhangjiahe0830.workers.dev`，版本号为 `bd2b5a15-3157-4406-9a38-9b83fdc572eb`。
- 已完成：部署后抽样验收已通过：`http://127.0.0.1:8787/api/v1/health`、`https://classflow-web.zhangjiahe0830.workers.dev/api/v1/health`、公网 `SSE` 首帧、以及课程总稿公网下载接口均返回正常结果。
- 下一步：根据你真实使用的屏幕尺寸与操作节奏，再决定是否继续补“面板高度可配置”、“任务详情按需 SSE”或“课程总稿/manifest 的浏览器端缓存持久化”。

## 关键决策与理由（防止“吃书”）
- 决策AE：本地 ASR 第一轮只做“Python 单次脚本模式”，先不把常驻 sidecar、空闲回收、前端 provider 状态展示一并塞进同一轮改造。（原因：当前最大的真实风险不是 HTTP/进程管理，而是 Linux 上是否能把 CapsWriter 的 Qwen3 推理链路先稳定跑通。）
- 决策AF：你上传到服务器上的 `CapsWriter-Offline` 目录只复用“源码 + 模型文件 + 目录结构”，不能直接复用其中的 Windows 原生运行时。（原因：当前目录中绝大部分底层依赖是 `.dll / .pyd`，Linux 缺失对应的 `.so`，直接运行没有现实可行性。）
- 决策AG：本轮本地 ASR 主线是引擎级 `transcribe(audio_file)` 文件转写，不走 WebSocket 协议层。（原因：已经在源码里确认存在文件级入口，直接复用可显著减少协议、流式分片和客户端兼容问题。）
- 决策AH：ClassFlow 自己的 Python sidecar 不能直接依赖 `QwenASREngine.transcribe()` 的默认参数调用，而要显式规避 `duration=0.0` 这个上游坑。（原因：当前 Linux 冒烟已实证，默认调用会把音频读成 0 帧，导致模型虽然加载成功却返回空文本。）
- 决策AI：为了压低本轮回归风险，`dashscope` 模式暂时保留现有 `worker.rs` 里的云端检查点逻辑；provider 抽象先优先服务于 `local_qwen` 的接入，而不是本轮一次性重写全部云端恢复语义。（原因：当前目标是“稳定把本地 ASR 接进去”，不是把整条云端恢复链路同时推倒重做。）
- 决策AJ：`CapsWriter` 的“源码仓库”和当前已补好 Linux 运行时的“运行目录”分开管理：前者固定在 `/home/zjhsteven/CapsWriter-Offline/CapsWriter-Offline-src` 作为 git 工作树，后者继续保留 `/home/zjhsteven/CapsWriter-Offline/CapsWriter-Offline` 供现阶段 ClassFlow 直接调用。（原因：这样后续同步上游、做 Linux 适配、保留当前已跑通的模型与依赖，不会互相污染。）
- 决策AK：在确认真实课程冒烟结果之前，不把当前方案宣传为“本地常驻服务”。（原因：现代码只是单次脚本模式，虽然并发已被信号量限制为 `1`，但并没有常驻模型复用与空闲回收。）
- 决策AL：现阶段的“本地串行队列”以 Rust 侧 `Semaphore(1)` + sidecar 内部 `Lock` 双保险实现，而不是让 sidecar 自己做复杂排队。（原因：Rust 已经掌握任务调度上下文，sidecar 只负责模型复用和推理即可，职责更清晰，故障面也更小。）
- 决策AC：任务台普通状态刷新要以 SSE 为主，`GET /api/v1/tasks` 只作为 SSE 不可用或首帧超时的兜底，而不是和 SSE 长期并行。（原因：SSE 已经能推送任务摘要列表和传输进度；继续无变化地刷新普通列表会浪费 Cloudflare Worker 请求额度。）
- 决策AD：任务详情、重试、删除和文件下载暂不塞进 SSE。（原因：SSE 是服务端到浏览器的单向通道，用户命令和二进制/文本文件下载仍更适合 HTTP；本轮先收敛最浪费的任务列表请求。）
- 决策Z：`classflow-web.zhangjiahe0830.workers.dev` 这条 Worker 回源链路必须单独观察和单独切规则，不能再简单跟随“大一统代理组”的默认命中结果。（原因：`2026-04-09` 已经实证 `DIRECT` 不通、`Exflux` 可恢复，而历史 `Kuromis` 还曾直接出现 `i/o timeout`；这说明该域名对线路选择非常敏感。）
- 决策AA：任务详情接口不再把 `transcript_json` / `transcript_text` 这类前端当前不用的大字段内联回浏览器，但 `task.json` 下载快照仍继续保留完整原始任务记录。（原因：真实样本已证明这两个字段会把一次详情请求膨胀到 200KB 级别，直接拖慢点击详情；而下载快照仍需要保真。）
- 决策AB：任务台首屏应先把列表稳稳拿下来，再补建 SSE，而不是首帧就让“列表 HTTP + SSE”同时抢链路；列表首次失败也不应立刻把页面打成最终错误态，而要先做有限次短重试。（原因：现网首屏 502 与 SSE 首连偶发失败都集中出现在首次打开页面的几秒内，这个时段最值得优先减压与加兜底。）
- 决策AC：本地 ASR 的线程调优先通过 `ClassFlow` sidecar 运行时参数覆盖完成，不立即改写服务器上的 `CapsWriter` 运行目录源码。（原因：当前最重要的是快速验证 `2 核 vs 4 核` 的真实收益；运行时注入更易回滚，也不会把运行目录变成长期分叉版本。）
- 决策AD：在线上默认配置里先不把 `CLASSFLOW_LOCAL_ASR_THREADS` 强行改成 `4`。（原因：在 N100 上的实测提升只有约 `1.4%`，不足以证明值得为了这点收益去压更多 CPU 给同机其他业务。）
- 决策AE：当前 `ClassFlow` 本地 ASR 默认关闭 `Force Aligner`，优先服务“拿到稳定文本继续后处理”的主目标。（原因：现阶段不需要词级时间戳，而对齐阶段本身就占掉一段可观耗时，先关掉是最直接的吞吐优化。）
- 决策W：这台校园机的后端常驻方式正式改为系统级 `systemd`，不再继续依赖 `systemd --user + linger` 作为最终方案。（原因：项目目标是“开机即在线、与 SSH / VS Code 会话彻底解耦”，系统级服务更符合守护进程的长期形态。）
- 决策X：当前系统级服务先继续以 `zjhsteven` 身份运行，并沿用既有的 `/home/zjhsteven/ClassFlow` 与 `/home/zjhsteven/.local/state/classflow/*` 路径，不额外迁移到 `/opt/classflow` 或单独 `classflow` 用户。（原因：本轮重点是先消除用户会话耦合风险；沿用现有数据目录可以把迁移风险压到最低。）
- 决策Y：Cloudflare Access 的收口顺序采用“先给前端入口和自动化准备好 Service Token，再考虑把后端 Tunnel 域名也纳入 Access”的渐进式方案。（原因：当前 Worker 还只会带应用自己的 Bearer Token，如果后端域名先被 Access 挡住，前端代理会立刻失效。）
- 决策U：本轮把代码默认值切到 `fun-asr-mtl`，但保留 `CLASSFLOW_DASHSCOPE_MODEL` 作为唯一显式覆盖入口，不把模型名再分散到更多配置项里。（原因：当前后端上传凭证与转写提交本来就应该共用同一个模型名；继续拆分只会增加“上传和调用不一致”的出错面。）
- 决策T：DashScope 临时 `oss://` 上传和后续模型调用必须使用完全一致的模型名，因此若默认模型从 `fun-asr` 调整为 `fun-asr-mtl`，上传凭证请求与转写提交必须一起改，不能只改其中一处。（原因：阿里云官方“临时 URL 上传”文档明确要求“模型一致”，否则会在上传后调用阶段失败。）
- 决策V：课程总稿下载名只在前端浏览器落盘时改成 `月.日-课程名-老师.md`，不去修改后端 `date` 原值、课程归组键与产物路径。（原因：用户要改的是“下载目录里的可读性”，而排序、筛选、去重、存储仍然依赖完整日期与稳定键。）
- 决策A：采用单仓结构承载后端与前端。（原因：当前仓库为空，最利于统一测试、部署与文档。）
- 决策B：前端通过 Cloudflare Worker 代理后端。（原因：避免在浏览器中暴露后端 Bearer Token。）
- 决策C：使用 SQLite 保存任务与课程聚合状态。（原因：部署最轻、恢复简单、适合校园机常驻服务。）
- 决策D：后端公网入口已切换到 `classflow-backend.zjhstudio.com`；Worker secret 已不再依赖 Quick Tunnel。（原因：正式 Tunnel 域名现已可访问，固定域名比临时隧道更稳定。）
- 决策E：前端默认关闭定时轮询，只保留显式刷新和焦点回到页面时的同步。（原因：减少视觉闪烁、避免 Worker 按请求计费被无意义消耗。）
- 决策F：userscript 优先访问 Worker，而不是直连后端 Tunnel。（原因：这样脚本端可不暴露后端 Bearer Token，配置更简单，也更不容易填错。）
- 决策G：在 `classflow.zjhstudio.com` 仍受 Cloudflare Access 保护期间，公共脚本与自动请求默认仍以 `workers.dev` 或明确可访问域名为准；自定义域名主要作为你登录后的浏览器入口使用。（原因：未登录访问该域名当前仍会 302 到 Access 登录页。）
- 决策H：新一轮存储改造采用“Worker 绑定 R2 + 后端调用 Worker 私有产物接口”方案，不继续使用后端直连 R2 作为最终形态。（原因：用户明确要求隐藏 R2 对外访问面，并统一从 Worker 下载。）
- 决策I：本地长期产物不保留；成功任务在产物入库后立即清掉本地工作目录，失败任务仅保留 7 天。（原因：控制本地空间占用，同时保留必要的失败排查窗口。）
- 决策J：视频下载链路已从 `reqwest + response.bytes()` 切换为 `aria2c` 命令行下载，并保留 `.aria2` sidecar 检查后再判定下载检查点有效。（原因：只有这样才能真正获得断点续传、低速判定和更可靠的中断恢复。）
- 决策K：阶段级续跑以“数据库检查点 + 本地中间文件”双重判断实现：`uploaded_source_url`、`transcript_json` 负责跳过昂贵外部步骤，`source.mp4` / `audio.wav` 负责跳过本地重复计算。（原因：单靠数据库或单靠文件都不够稳，组合判断更适合真实弱网场景。）
- 决策L：前端最终交付彻底移除 `useReducedMotion()` 条件分支，统一保留明确的 hover / tap / 切页动画。（原因：这是操作台而不是内容站，用户更需要稳定一致的操作确认感，而不是因系统偏好被整体削弱。）
- 决策M：下载按钮统一改为前端受控 `fetch + stream`，不再使用裸 `<a download>`。（原因：只有这样才能显示“正在下载、百分比、当前速率、失败提示”，避免用户觉得按钮点了没反应。）
- 决策N：`CLASSFLOW_DOWNLOAD_LOWEST_SPEED_LIMIT_BYTES` 默认值改为 `0`，表示不因低速主动失败；如需低速保护，必须显式配置正数阈值。（原因：校园网/教学网存在长时间低速但可完成的真实场景，默认强杀误伤过大。）
- 决策O：下载阶段实时进度必须在子进程执行期间并发采集，不能等 `aria2c` 退出后再统一解析输出。（原因：否则数据库里的进度字段会在任务运行时长期为空，前端轮询只能看到 `0`。）
- 决策P：任务台实时状态同步改为 `SSE` 优先，任务详情日志与详情补充字段保留“选中加载 + 手动刷新”兜底，不再继续保留高频轮询。（原因：Cloudflare Worker 按请求计费，当前场景只需要服务端单向推送进度，SSE 比轮询更省请求，也比 WebSocket 更轻。）
- 决策Q：公开课程产物与单节正文类产物优先由公开 Worker 直接查后端元数据后命中绑定 R2，不再继续走“后端再回打私有 Worker 取文件”的自回环链路。（原因：这样可以明显减少 Worker 自身的重复命中，也让链路更直观。）
- 决策R：课程总稿一旦已为了预览读到前端内存，再点“下载课程总稿”时直接复用该内容生成浏览器下载，不重复拉同一份 Markdown。（原因：用户明确关心 Worker 请求计费，这里属于纯重复读取，应该优先消掉。）
- 决策S：任务台与课程库都改为“固定面板高度 + 内部滚动”布局，而不是任由列表、报错、日志把整页无限拉长。（原因：用户要求在常见笔记本视口中尽量一屏看到主要操作按钮，减少无意义滚整页。）

## 常见坑 / 复现方法
- 坑21：服务器上的 `CapsWriter-Offline` 当前是 Windows 打包目录，不是 Linux 成品环境；如果直接把它的 `internal/*.pyd`、`core/server/engines/llama/bin/*.dll` 当成 Linux 依赖来跑，导入阶段就会失败。正确做法是复用源码与模型，Linux 侧自己准备 `venv + pip + libllama.so/libggml.so` 等运行时。
- 坑22：`CapsWriter` 当前 `QwenASREngine.transcribe()` 的默认参数会把 `duration=0.0` 传到 `load_audio()`；而当前实现里 `duration=0.0` 会被换算成 `frames=0`，最终读出空音频，表现为“模型加载正常、耗时极短、结果文本为空”。复现时直接调用默认 `transcribe(audio_file, language='Chinese')` 即可看到；规避方式是显式传 `duration=None`，或绕开这个包装层，自己先 `load_audio()` 再调用 `asr()`。
- 坑23：当前 `CapsWriter` CPU 路线的 `llama.cpp` 线程默认值不是“用满所有核”，而是 `n_threads = cpu_count / 2`。在 4 核 N100 上这会自然落到 2 线程，所以如果看到 CPU 只有两三核在跑，不一定是队列卡死，更可能只是默认线程策略偏保守。
- 坑24：单看 `n_threads` 很容易误判瓶颈位置。当前这条 Qwen3-ASR CPU 路线里，`encode_time / prefill_time / align_time` 也都很重，所以就算把 `llama.cpp` 线程数调到 `4`，整段转写总耗时也可能几乎不变。
- 坑23：服务器上当前真正给 ClassFlow 调用的 `CapsWriter` 目录不是 git 仓库，而是你上传的解压运行目录 `/home/zjhsteven/CapsWriter-Offline/CapsWriter-Offline`；如果后续要做 fork 同步或提交 Linux 适配，应该在单独的源码工作树 `/home/zjhsteven/CapsWriter-Offline/CapsWriter-Offline-src` 上操作，不要把运行目录误当成 git 仓库。
- 坑24：`CLASSFLOW_LOCAL_ASR_IDLE_SHUTDOWN_SECS` 现在只是配置项，不代表已经实现“空闲 30 分钟关闭模型”。当前 `LocalQwenAsrProvider` 仍然是每个任务 `Command::new(...).output()` 启一次脚本、跑完即退出；如果只看 env 名字，很容易误以为已经有常驻 sidecar。
- 坑25：如果本地 sidecar 的 HTTP client 写死较短总超时（例如 30 秒），在 `N100 + CPU` 上哪怕 10 秒短音频也可能被误杀成“error sending request for url (http://127.0.0.1:PORT/transcribe)”。当前已经改成：只在显式配置 `CLASSFLOW_LOCAL_ASR_TASK_TIMEOUT_SECS > 0` 时才做总超时。
- 坑26：`CapsWriter` 当前 `qwen_asr_gguf/inference/llama.py` 默认把 `n_threads` 设成 `cpu_count // 2`。在 4 核 CPU 上这会天然限制解码线程数为 2，导致“CPU 好像没出全力”的现象。排查性能瓶颈时不能只看外层进程占用，要一起看上游线程默认值。
- 坑20：`TaskPanel` 里如果让 `loadTaskDetail` 依赖 `tasks`，再让 `loadTasks` 依赖 `loadTaskDetail`，最后首屏加载 `useEffect` 又依赖 `loadTasks`，就会在每次 `setTasks()` 后重新创建回调并再次执行阻塞加载；浏览器表现为 `/api/v1/tasks` 请求风暴和“正在加载任务列表...”反复闪烁。
- 坑18：`classflow-web.zhangjiahe0830.workers.dev` 在这台机子上并不是“随便给个规则都行”；`DIRECT` 已被实测证伪，而某些代理组曾能恢复、某些组又会超时，所以排查 Worker 写产物失败时，必须把命中策略组一起记下来。
- 坑19：`/api/v1/tasks/{id}` 旧实现会把 `transcript_json` 和 `transcript_text` 整包返回给前端，即使前端类型根本没用它们；在真实样本里，这会把一次详情点击膨胀到 `238466` 字节，导致“点一下详情要等很久”的错觉被放大。
- 坑16：如果后端只是跑在 `systemd --user`，但当前用户又没有开启 `linger`，那么一旦 SSH / VS Code Remote 会话全断，`user@UID.service` 会被回收，后端也会一起消失；外部表现通常就是 `cloudflared` 回源 `127.0.0.1:8787` 时得到 `connect refused`，前端出现 `502`。
- 坑17：就算自定义域名已经接入 Cloudflare Access，只要 `workers.dev` 入口还没一起收口，它依然可能成为匿名可访问的公开入口；正式关闭前必须先把 Access Service Token 的自动化访问链路补齐。
- 坑1：`CapsWriter-Offline` 默认分支看不到云转写实现；需要切到 `feat/bailian-cloud-migration` 分支参考 `dashscope_rest_client.py` 与 `file_upload_resolver.py`。
- 坑2：旧的 `tsc -p tsconfig.worker.json` 曾把 `worker/*.js` 直接输出到源码目录，Vitest 会把这些残留文件当成重复测试执行；现已改成 `noEmit`，但拉起测试前仍要避免目录里残留旧产物。
- 坑3：Tampermonkey 若只写 `@connect 127.0.0.1`，切到 Cloudflare Tunnel 域名后会直接跨域失败；双模式版本必须放宽到可访问后端实际域名。
- 坑4：这台校园机发起 Quick Tunnel 时默认 `quic` 会超时，外部表现为 `530`；需要显式切到 `http2`。
- 坑5：`classflow.zjhstudio.com` 当前受 Cloudflare Access 保护，未登录会直接 `302` 到 Access 登录页；这不是前端挂了，而是访问策略生效。
- 坑6：如果 userscript 指向的是 Worker 域名，却仍强制要求手填后端 token，实际上会把本来可以隐藏的密钥再次暴露给脚本侧；推荐脚本走 Worker 时允许 token 留空。
- 坑7：课程列表里可能存在“已收片段但尚无总稿”的课程；这时后端返回 `merged_markdown_path = null` 是正常状态，前端若继续盲拉 `course.md` 就会出现 404 误导。
- 坑8：如果浏览器或系统开启了“减少动态效果”，`motion` 的位移动画会被自动减弱；现在代码会保留轻量 hover / press / 淡入反馈，但不再依赖“大位移”来表达交互。
- 坑9：旧部署如果仍保留 `CLASSFLOW_DOWNLOAD_LOWEST_SPEED_LIMIT_BYTES=32768`，即使新代码默认改成 `0`，线上也依然会按旧阈值触发“速度过低退出”；上线前必须同步检查真实 `backend.env`。
- 坑10：即使 `aria2c` stdout 里已经有进度文本，如果后端实现是“先等待进程退出，再统一读取管道”，前端运行中仍然会一直显示 `0`；必须边跑边读边写库。
- 坑11：仓库文档里曾写过“前端默认关闭自动轮询”，但当前 `TaskPanel` 实现实际仍保留“运行中每 1.2 秒刷新一次任务列表与详情”的逻辑；做 SSE 改造时必须以代码现状而不是旧文档为准。
- 坑12：SSE 改造虽然消掉了高频轮询，但右侧详情里的事件日志与产物路径不会再跟着每秒自动补齐；如果需要最新日志，当前设计要求用户手动刷新或切回前台同步一次。
- 坑13：课程库从“选中课程后再加载详情”改成固定高度面板后，如果测试代码不主动 `cleanup()`，多个 `render()` 结果会残留在同一份 DOM 里，导致“下载按钮找不到”这类假失败；前端测试现已补上清理步骤。
- 坑14：如果你只把转写提交里的模型改成 `fun-asr-mtl`，却忘了同步修改 `CLASSFLOW_DASHSCOPE_MODEL` 对应的上传凭证模型，那么 `oss://` 临时文件链路会出现“上传成功、转写失败”的假象；DashScope 要求这两处模型名完全一致。
- 坑15：如果为了迎合下载名而直接把后端 `date` 字段改成 `3.10` 这类短格式，会顺带破坏课程排序、筛选、归组稳定性；正确做法是只在前端下载文件名这一层裁掉年份。

## 2026-09-19 SmartClass 登录态保活实验
- 已确认：SmartClass 当前登录态可以由现有 Chrome 直接复用；实验不导出、不复制 Cookie 值。
- 已确认：普通 `GET /UserSpace/CourseList.aspx` 会刷新 `OnlineUser` 的短期过期时间，而单独调用 `GetCurrentUser` 不会刷新该在线状态 Cookie。
- 已确认：`GetCurrentUser` 在当前登录态下可以作为认证有效性的轻量判定接口。
- 正在做：新增过夜探针脚本，默认每 10 分钟一次、持续 12 小时，并记录认证状态与 Cookie 过期时间元数据。
- 注意：这一晚属于“保活组”实验；即使整晚不掉，也只能证明该策略在实际使用中能维持至少一晚，不能单凭这一组证明“不发心跳时一定会掉”。
- 烟雾测试修正：首次运行在 `SetThreadExecutionState` 前即因 PowerShell 把 `0x80000000` 按有符号 `Int32` 处理而溢出；现已改为显式 `UInt32` 标志位。该次失败发生在正式探测循环之前，没有产生有效会话实验数据。
- 烟雾测试修正：第二次运行发现 Windows 下 `browser-harness-js.cmd` 不适合把多行 JavaScript 直接作为命令行参数传入，参数会被 `cmd.exe` 二次解析而返回空输出；现统一改为通过 stdin 把脚本交给 `browser-harness-js`，避免命令行转义污染。
- 正式实验已于 `2026-09-19 23:43:53 +08:00` 启动：PID `18160`，间隔 `10` 分钟，计划持续 `12` 小时；日志为 `tmp/smartclass-session-overnight-20260919.jsonl`。第一轮正式探针 `authenticated=true`、课程列表心跳 `HTTP 200`，关键 Cookie 日志仅包含名称/属性/过期时间元数据，没有 Cookie value。

## 2026-09-20 N1 远端 CapsWriter / 媒体生命周期重构
- 已确认：重新 `git fetch origin --prune` 后，本地 `main` 相对 `origin/main` 为 `ahead 4 / behind 0`；`campusbox-snapshot-20260914` 相对 main 没有任何独有提交，所以本地 main 已包含此前从 N100 抢救回来的代码。
- 已从 ChatGPT Archive SQLite 找回 2026-09-14 的迁移结论：对 8 个真实 SmartClass 片段 `ffprobe` 后，音轨全部为 `AAC / 8000Hz / mono / ~47.6kbps`，45 分钟压缩音轨约 `15~16MiB`。最终 checkpoint 方案明确为“原 AAC remux 到 M4A”，不是 WAV/FLAC。
- 已确认当前代码尚未实现该方案：worker 仍使用 `source.mp4 + audio.wav`，FFmpeg 固定转 `16kHz/mono/pcm_s16le`；只有整任务成功时才 `cleanup_dir(work_dir)`，失败会长期同时残留 MP4 与 WAV。
- 已确认当前 `AsrProvider` 抽象已经可复用，但 `local_qwen` 是同机 sidecar：会在 ClassFlow 主机启动 Python/CapsWriter 并向 `127.0.0.1` 发送本地音频路径，不适用于 N1 -> Windows 跨机 ASR。
- 已确认 Windows 侧并非从零开始：`D:\Workspace\CapsWriterGateway` 的 `capswriter-asr` CLI 已实现且 7 项测试通过；更进一步的 `zjh/mic-preempt-headless-api` CapsWriter worktree 已实现 Bearer 鉴权的异步 HTTP 文件上传 API，内部继续复用 FileTranscriber/WS，并保持 `source=file`。
- 已确认当前 Windows 6016 生产 CapsWriter 已具备 `mic > file` 抢占能力；开发 worktree 还包含 headless API 与真实抢占测试，因此 ClassFlow 远端任务应固定保持 `source=file`、文本任务默认不请求 timestamps。
- 2026-10-07 协议收口：Windows Rust CapsWriterGateway 已升级为通用 `/v1/transcriptions` job 资源 API；ClassFlow provider 同步改为优先从 `GET /v1/transcriptions/{id}` 的 completed 资源直接读取 result，旧 `/result` 仅作为滚动升级兼容回退。
- 2026-10-07 新增“一次提交尝试内”的 `Idempotency-Key`：同一次 HTTP 上传若响应丢失可安全重发，不重复创建 GPU job；人工/任务级重新尝试会生成新 key，因此不会被旧 failed job 永久锁死。
- 2026-10-07 已完成本轮 Rust 格式化，正在继续跑 `remote_capswriter` 定向测试与全量 Clippy。
- 2026-10-07 `cargo fmt --check`、`cargo test ... remote_capswriter`、`cargo clippy --all-targets --all-features -- -D warnings` 已全部通过；定向测试确认新版 provider 会携带单次提交幂等键、直接从 completed job 资源读取 result，并且不会再访问兼容 `/result` 路径。
- 2026-10-08 真实跨机数据面已验收：N1 上 103176-byte M4A 经 `https://asr.zjhstudio.com` + Cloudflare Access 上传到 Windows 通用 Gateway，job `tr_ed106ae56d624b3b9b78b99b6984e79c` 从 queued 进入 completed，返回 16.4693125s 的完整中文文本/tokens/timestamps；证明 N1 -> Cloudflare -> 6017 -> 6016 -> N1 闭环成立。
- 2026-10-08 生产鉴权配置收口为 Cloudflare Access 单一公网边界：`CLASSFLOW_REMOTE_CAPSWRITER_TOKEN` 可留空；远端 ASR Access 凭据现支持在未设置专用变量时自动复用 `CF_ACCESS_CLIENT_ID/CF_ACCESS_CLIENT_SECRET`，减少 N1 上同一 Service Token 的重复配置。
- 2026-10-08 本轮最终回归已通过：`cargo fmt --check` 成功；backend 单元测试 27/27、API 集成测试 11/11 全绿；`cargo clippy --all-targets --all-features -- -D warnings` 通过。通用远端 ASR 改造未破坏既有 DashScope、本地 ASR、SSE、artifact 与任务重试链路。
- 2026-10-08 Phase 1 继续收口“笔记本可离线”语义：新增 `remote_capswriter_job_id` SQLite checkpoint。远端上传成功后立即持久化 job id；N1/网络随后断开时恢复后优先继续轮询同一 job，不会重复跑 GPU。Gateway 重启导致旧 job 404、或远端明确返回 retryable failed 时，只清 job id，保留 `audio.m4a` 后重新提交。
- 2026-10-08 新增 `waiting_remote_asr / remote_asr_queued / retry_waiting` 三个任务阶段，并同步到前端中文状态“等待远端 ASR / 远端已提交 / 等待自动重试”。远端连接失败、503/502/504/429、轮询超时等可恢复故障不再永久标记 failed，而是回到 `pending + retry_waiting`，按 30s 起步、最高 300s 指数退避自动重新入队；后端重启时 pending 任务也会自动恢复。
- 2026-10-08 修复一个此前被 placeholder queue 掩盖的内部边界：worker clone 现在持有真实 TaskQueue sender，因此 worker 自己触发的延迟重试能够真正重新入队，而不是发送到构造期占位队列。
- 2026-10-08 已增加真实自动恢复集成测试：预置 `audio.m4a`，mock Windows 第一次提交返回 503、第二次恢复正常。任务实际经历 `audio.m4a -> retry_waiting -> 自动重入队 -> 复用 M4A -> remote_asr_queued -> completed -> transcript checkpoint -> cleanup`，无需人工点击重试。另有测试确认保存 remote job id 后恢复只轮询旧 job、不重新上传文件。
- 2026-10-08 eMMC 清理策略已从“目录过期就整目录删除”改成 SQLite 引用感知：无任务引用的孤儿目录与 succeeded 残骸直接回收；pending/running/failed 且已有 `audio.m4a` 时保留 M4A、删除多余 MP4/sidecar/临时文件；pending/running 尚未形成 M4A 时保留下载断点。这样 8GB eMMC 不会因视频+音频双份长期占用，同时失败任务的可重放 checkpoint 不会被后台清理误删。
- 2026-10-08 上述续跑/清理改造完成后 backend 单元测试增至 31/31、API 集成测试 11/11，`cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings` 全绿；前端安装 lockfile 依赖后 Vitest 19/19、生产 build、ESLint 全部通过。`npm ci` 同时报告现有依赖树 26 个审计项（1 low / 4 moderate / 19 high / 2 critical），暂不使用 `npm audit fix --force` 做破坏性升级，单列为后续依赖治理事项。
- 2026-10-08 为避免在 N1 env 复制第二份 Cloudflare Access secret，`remote_capswriter` Access 配置现按“ASR 专用变量 -> `CF_ACCESS_*` -> 现有 `CLASSFLOW_ARTIFACT_PROXY_ACCESS_CLIENT_*`”顺序回退；N100 生产 env 已具备 Artifact Proxy Access 凭据，因此迁移到 N1 后可直接复用。同轮 31/31 单测、11/11 API 测试与 Clippy 再次全绿。
- 2026-10-08 N1 staging 已开始：ARM64 backend 使用便携 Zig + cargo-zigbuild 从当前代码重建；N1 已安装 ffmpeg/ffprobe、aria2、sqlite3，当前根分区约 6.4GiB、已用 2.7GiB、可用 3.6GiB。当前源码快照与 ARM64 ELF 已铺到 `/home/zjhsteven/ClassFlow`，`ldd` 依赖均可解析。
- 2026-10-08 生产 SQLite 已通过在线 `.backup` 生成一致性快照并迁入 N1：源/目标 `PRAGMA quick_check=ok`，任务计数均为 207 succeeded / 10 failed / 0 pending/running，数据库约 39.9MB。N100 仍保持 active，尚未切流。
- 2026-10-08 Phase 1 正式切流完成：隔离 staging 在 N1 上用预置 `audio.m4a` 真正跑通 worker -> `remote_capswriter` -> Cloudflare Access -> Windows 6017 Gateway -> CapsWriter 6016 -> transcript -> 本地产物 -> cleanup，任务 `smoke-remote-20261008` 最终 succeeded，远端 job `tr_01d4403e8c9a4ed8a9f8b1cf80b2b32f`；事件链完整包含 `waiting_remote_asr / uploading_audio / remote_asr_queued / transcribing / storing_artifacts / merging_course / done`。
- 2026-10-08 旧 N100 backend 已通过 AGENTS 约定的 SudoLeaseCLI 正规收口：`sudolease status -- campus-box-frp` 为 active，随后 `sudo -n systemctl disable classflow-backend.service` 成功；旧服务 inactive+disabled。N100 temp 仅 8KB，未发现 `.m4a/.mp4/.wav` checkpoint，因此历史 10 个 failed task 没有额外媒体缓存需要迁移。
- 2026-10-08 最终切流 DB 在 N100 停服后重新 `.backup`，`quick_check=ok`、active task=0，SHA256=`842530aafd2bc8a1ce151bc18f76d211009a2c2c06105a89ed07e0d3c9d5e7d1`、39927808 bytes；N1 安装后 SHA256 完全一致、`quick_check=ok`、任务计数仍为 207 succeeded / 10 failed。N1 `classflow-backend.service` 当前 active+enabled、2 workers、Collector=false，常驻内存约 2.6 MiB。
- 2026-10-08 Cloudflare 后端入口已正式从旧 CampusBox 切至 N1-Campus：N1 Tunnel version 5 新增 `classflow-backend.zjhstudio.com -> http://localhost:8787`；DNS CNAME `d6d27a...` 从旧 CampusBox UUID 改为 N1 UUID `36179430-bf1e-4811-b49e-4fa3e9508a78.cfargotunnel.com`。旧 CampusBox ingress 暂保留作快速 DNS 回滚目标。
- 2026-10-08 公网验收完成：无认证访问 `classflow-backend.zjhstudio.com/api/v1/health` 仍被 Access 302 拦截；带现有 Service Token 返回 `{"service":"classflow-backend","status":"ok"}`。`classflow-web.zhangjiahe0830.workers.dev/api/v1/health` 同样在带 Service Token 时返回后端 health，证明 Worker -> backend hostname -> N1 Tunnel -> N1 backend 链路正常。
- 2026-10-08 迁移前生产现场再次核验：N100 SQLite 约 39.9MB，共 207 succeeded / 10 failed / 0 pending/running；临时目录仅约 8KB、无残留 M4A/MP4，因此当前是安全切流窗口。N1 根分区 6.4GiB、已用 2.1GiB、可用 4.3GiB；1.8GiB RAM 当前约 1.4GiB available，ClassFlow 仍 disabled/inactive，尚未正式承载生产。
- 已确认 ARM64 构建链可用：迁移仓库私有目录中的便携 Zig + `cargo-zigbuild` 已成功生成约 22.7MB 的 ARM64 backend；该二进制来自重构前代码，只用于证明交叉编译链可行，最终部署必须在本轮改造完成后重建。
- 设计已冻结：新增 `remote_capswriter` provider；N1 保存 `audio.m4a` checkpoint 并把文件流式上传 Windows Headless API；Windows 负责临时解码 PCM 与 GPU ASR；remux 成功并验证音轨后立即删除 MP4；ASR/后续阶段失败保留 M4A，整任务成功才清理。
- 网络并行边界已重新确认：Cloudflare 同 tunnel token 会把 N100/N1 变成同一 Tunnel UUID 的 replicas，不能确定请求落哪台；FRP auth token 可复用，但当前两台复制了相同 proxy name + remotePort 且未配置 load-balancer，原样并行会冲突。并行验证应改成四个明确节点：`n100-frp / n100-cf / n1-frp / n1-cf`。

## 2026-09-20 SmartClass 自动采集器落地
- 2026-10-08 已把此前只存在于 `smartclass_session.rs` 的纯 HTTP Session Manager 真正接入应用：`AppState` 在 `direct_http` 模式初始化管理器，Collector 按 `CLASSFLOW_SMARTCLASS_TRANSPORT` 在 `direct_http / browser_bridge` 间切换，旧 8790 bridge 仅保留救援路径；新增受现有 ClassFlow 鉴权保护的 `/api/v1/smartclass/auth`、`/captcha`、`/login` 三个会话 API。
- 2026-10-08 同步修正网页协议细节：官方 `ajaxSetup` 对 `platform_token` 与 `skip_token_verify` 是二选一，GetMyVideoList 现在只携带 platform token，不再叠加 skip；bootstrap 的 GettimeDif/GetInteractiveAuth/验证码仍允许 skip。测试配置夹具也已补齐纯 HTTP 新字段，`env.example` 增加生产配置说明。
- 2026-10-08 新增纯 HTTP 协议级 mock 回归：预置 Session Cookie 后真实经过 `CourseList heartbeat -> config/domainConfig AES 解密 -> GettimeDif(skip) -> GetInteractiveAuth(skip) -> GetMyVideoList(platform_token)`，并断言最后课程请求**没有** `skip_token_verify`；同时验证 reqwest Cookie Jar 确实携带 `PowerCreatorCMSAuthenticationID`。
- 2026-10-08 首次真实“无 Session -> 获取验证码”冒烟发现 `/Home/GettimeDif` 在线上直接返回裸 JSON 整数，而不是统一 envelope；已修正 `parse_api_value()` 允许 JSON 标量直通，并增加整数 / 字符串标量回归，避免验证码与 platform token bootstrap 被误判为 502。
- 2026-10-08 新增 AES/CBC 与 reqwest Cookie Jar 后已让 Cargo 完整解析并更新根 `Cargo.lock`；同时收录 `cargo fmt` 对 SmartClass 配置默认值的纯格式化结果，确保依赖锁与源码提交一致、后续 ARM64 构建可复现。
- 2026-10-08 修复 Collector 登录恢复窗口：首次 21 天 backfill 现在只有在扫描成功后才转入 2 天增量；启动时无 Session、运行中 Session 过期都会保留/恢复“欠一次完整 backfill”状态。这样重新登录后不会因为此前失败的首次轮询而漏掉较早课程；普通网络错误则保持原来的 backfill 状态。
- 2026-10-08 前端新增轻量 SmartClass 会话卡：正常时只显示 N1 自动采集健康状态；Session 缺失/过期时才展开用户名、密码、验证码和登录入口。密码/验证码仅存在 React 内存与单次 HTTPS 请求，不写 Web Storage；登录成功立即清空敏感字段。Worker `/api/*` 已是通用透传，无需为新接口增加专门代理规则。
- 2026-10-08 新增前端恢复流程测试，覆盖 `auth_required -> 获取验证码 -> 输入凭据 -> POST login -> auth 恢复`，并断言登录 payload 使用当前验证码 id、恢复后密码输入框消失。
- 2026-10-08 Phase 2 接线后的全量本地回归已通过：backend 38/38 单元测试、11/11 API 集成测试、`cargo fmt --check` 与 Clippy `-D warnings` 全绿；web 20/20 Vitest、TypeScript/Vite 生产 build、ESLint `--max-warnings 0` 全绿。下一步进入最新 ARM64 构建、N1 部署和真实公网会话恢复验收。
- 2026-10-09 Phase 2 生产手测已通过关键主链：用户在新版前端完成一次人工验证码/登录后，N1 Session 文件于 02:07 CST 写入，权限为 `0600`；启用 Collector 并重启 backend 后 Session 仍可恢复，服务保持 active/`NRestarts=0`。首次扫描 `2026-09-19..2026-10-09` 成功发现 28 条录播并新增 23 个任务，`cloud_vod=0`、`invalid=0`；数据库检查未发现重复 `new_id` 或 `segment_key`。新增任务均落在 2026-09-22..2026-10-08，最前两个任务已进入真实 `downloading`，下载字节数与速率持续增长，证明 `登录 -> direct_http GetMyVideoList -> 去重 -> 建任务 -> 入队 -> Phase 1 下载` 已在生产打通。生产 `CLASSFLOW_SMARTCLASS_COLLECTOR_ENABLED=true`，后续按 600 秒周期运行。
- 2026-10-09 02:12 CST 按用户睡眠需求人工暂停整条生产流水线：确认当时两个活动任务都仍处于 `downloading`，`remote_capswriter_job_id` 均为空，尚未向 Windows CapsWriter 发出 ASR；随后停止并禁用 `classflow-backend.service`，backend/aria2/ffmpeg 子进程均已退出，避免 N1 意外重启后夜间自动恢复并触发电脑风扇。两条下载保留 `.aria2` checkpoint，实际已写入块约 56MiB/54MiB；仓库的 `list_recoverable_task_ids()` 会在后续重新启用服务时恢复所有 `pending/running` 任务。临时测速显示同一 SmartClass 源单连接约 13MiB/s、6 分片约 12MiB/s，因此此前任务面板约 250KiB/s 不是源站固定上限，较可能是当时短时链路低谷；正式任务参数未修改，待白天恢复后再观察是否复现。
- 2026-10-09 02:22 CST 已进一步定位下载慢的真实原因：前述 12~13MiB/s 测速由 root 发起，绕过了 Mihomo 用户态策略；正式 `classflow-backend.service` 以 `zjhsteven`/uid=1000 运行，aria2 流量会被 Mihomo 规则 `DomainSuffix(tmuvod.smartclass.cn) -> TMU[tmu]` 捕获。使用同一 uid=1000 复测同一视频，单连接平均约 431KiB/s，6 分片平均约 442KiB/s，和生产面板的几百 KiB/s 高度一致；而 root 直连同源完整 287MiB 视频可稳定约 13MiB/s，两个 root 并发 6 分片任务合计仍约 12.3MiB/s。结论：SmartClass 源站和多连接能力正常，瓶颈是 `TMU[tmu]` 路径的总吞吐，增加连接数基本无益。后续应让 `tmuvod.smartclass.cn:8010` 的下载流量绕过该代理路径/走适合的直连或高速校内路由，再恢复生产任务。
- 2026-10-09 03:00 CST 网络侧修复已完成：根因不是给 SmartClass 单独加 DIRECT，而是 N1/N100 的公共 Mihomo 配置长期没有持续消费 ProxyWeaver Linux profile，导致校园机 `TMU` 组仍停留在旧 `tmu + DIRECT` 且运行态选择了远端 `tmu`。现 ProxyWeaver 已新增 Linux 同步 service/timer，N1/N100 周期拉取同一云端节点/组/规则，机器本地只保留 TUN/DNS/controller/listener/sub-rule 私有层；两台校园机运行态固定 `TMU=DIRECT`。N1 以正式 uid=1000 复测同一 SmartClass 视频约 13MiB/s，N100 约 35MiB/s，日志均明确命中 `TMU[DIRECT]`。ClassFlow backend 仍按睡眠要求保持 inactive+disabled，任务断点未恢复；明天用户明确说“继续”后再启用 ClassFlow，届时应直接享受新的高速直连路径。
- 2026-10-09 12:42~12:55 正式恢复 Phase 2→Phase 1 联调后暴露三项可观测性/恢复问题：其一，昨晚被 stop 的两个 `running/downloading` 任务在 SQLite 中保留了旧 248/257KiB/s，重启后前端误显示为仍在低速运行；其二，两条新任务已按 DIRECT 合计约 12MiB/s 下载并生成约 16MiB M4A，但同时经 `☁️ 云服务[...]` 上传到 `asr.zjhstudio.com` 均得到 Cloudflare 524；root 直连同一 16MiB M4A 用 75.6s 成功拿到 202/job，Windows Gateway 已进入 running，证明文件/Gateway 基本正常而正式代理路径+双并发把请求推过超时边界；其三，SmartClass Collector 启动即报未授权，但前端会话卡只在 mount 时检查一次，仍显示“自动采集可用”。已开始修复：启动时归一化中断 running 为 queued 并清旧速率、remote CapsWriter 上传复用 `upload_concurrency` semaphore（生产=1）、新增上传 bytes/total/rate/ETA 进度事件写回现有任务字段、SmartClass auth 卡片每 30 秒及重新聚焦时自动刷新。N1 当前 `☁️ 云服务` selector 已按设备运行态切到 DIRECT；ProxyWeaver 周期同步 timer 已按用户要求在 N1/N100 完全移除，仅保留按需 oneshot。
- 上述恢复/上传修复已补针对性回归：remote CapsWriter mock 现在必须观察到完整 `UploadProgress`（transferred=total），repository 新增“running + 旧速率 -> normalize -> pending/queued + 全部瞬时进度清空”测试，防止后续再次出现前端僵尸速度。
- 13:00 新版第一次真实恢复时进一步抓到 `c9a1016e` 在高速下载结束附近因 `SQLITE_BUSY: database is locked` 退出，导致 aria2 已结束但任务仍停在中途进度。Repository 连接已按 SQLx 官方 `SqliteConnectOptions` 改为 WAL + `synchronous=NORMAL` + 15 秒 `busy_timeout`；短暂 writer 竞争会排队，持续异常锁仍会报错。新增测试校验每个连接实际 `PRAGMA busy_timeout=15000`。
- 2026-10-09 13:00~13:12 Phase 2 -> Phase 1 首轮真实生产联调取得完整成功样本：N1 已把 `☁️ 云服务` selector 运行态切到 `DIRECT`，remote CapsWriter 上传按生产 `upload_concurrency=1` 串行提交；`be209a23`、`e9ac3a6f`、`c9a1016e` 三段 2026-10-08 泌尿生殖录播均已依次完成 `SmartClass 任务 -> 高速下载 -> M4A -> 上传 -> Windows CapsWriter -> transcript -> N1 产物` 并进入 `succeeded/done`。上传实时进度已现场写出，例如 16,057,206 / 16,057,206 bytes、100%、速率与 ETA；TaskPanel 原有 `uploading_audio` 进度卡可直接展示。一次 backend 重启期间 `e9ac3a6f` 保持同一 `tr_3f664...` job 继续轮询，验证 remote job durable checkpoint 不会重传。最终生产 ARM64 binary SHA256 为 `c832d6b8fd49044d6eb1bcb318c96a886e8a876f6b6111745ed343ec0cd6ea4c`；上线后 `SQLITE_BUSY/database is locked` 计数保持 0。回归为 backend 40/40 unit + 11/11 API + fmt + Clippy 全绿，web 20/20 Vitest + build + ESLint 全绿；前端 Worker 已发布为 `a8c375b6-b823-4791-9f66-5245b6f3e745`。
- SmartClass 自动采集开关生产值已确认 `CLASSFLOW_SMARTCLASS_COLLECTOR_ENABLED=true`，但当前 Session 真实过期，backend 每次启动首轮均明确 `SmartClass Collector 本轮失败: 未授权`。新版前端 Session Card 已改为 mount + 每 30 秒 + focus/visibility 自动刷新 auth，避免页面长期显示旧的“自动采集可用”。下一步需要用户在页面人工登录一次；登录成功后立即触发/重启 Collector 做一轮真实自动扫描验收。
- 2026-10-09 13:18 用户指出前端不应为 SmartClass auth 新增 30 秒 HTTP polling：前端部署在 Worker 后面，周期 GET 会无意义增加 Worker 请求量。该 interval 已撤销；保留页面首次加载、窗口 focus/visibility 回到前台、手动“刷新状态”和登录完成后的单次 GET，这些都是低频用户驱动刷新，不构成轮询。SmartClass 暂不额外接入 SSE。进一步定位“Collector 明确未授权但卡片仍显示可用”的真实原因是后端 auth 探针语义：旧 `auth_status()` 只访问 `CourseList.aspx` heartbeat，而失效 Session 仍可能得到 200 页面壳；Collector 调 `GetMyVideoList` 才能识别业务 302。现改为 auth_status 使用最小真实 `GetMyVideoList` 探针（当天、page 1、page_size=1），保证 UI 与 Collector 对授权状态使用同一判定路径。
- SmartClass auth 修复已正式部署：N1 生产 backend SHA256 `f37f87a46a6c5ff311bbbce0f277d25bbea0cb3b44f091e441edf98fcea5e4fa`，本机真实 `/api/v1/smartclass/auth` 已返回 `authenticated=false / Session 已过期，需要重新登录`；新前端 Worker Version ID `01c3443c-3bb9-4818-840e-7fd37903ed65`，线上已移除 30 秒 interval，仅保留首次加载、focus/visibility、手动刷新、登录完成后的单次 auth GET。前端回归 20/20 Vitest + build + ESLint 全绿；SmartClass session targeted Rust tests 6/6 通过。
- 远端重试还暴露一个非阻塞调度问题：`491f4d6f` 的 Windows job `tr_8198...` 已在 Gateway completed，但一次 Cloudflare GET 轮询遇到 502 后进入 120 秒 retry_waiting；重试到点后当前 unbounded FIFO queue 会把 retry 追加到普通 backlog 队尾，因此不会立即收取已完成结果。checkpoint 完整、不会重传或重复 GPU job，但后续应为 retry/resume 任务增加高优先级队列或前插语义，避免恢复任务被大批普通 queued 任务饿死。
- 历史审计进一步确认这不是 N100/ClassFlow 长期以来的旧问题：N100 保留的 2026-09-14~2026-10-08 Mihomo 日志中，`tmuvod.smartclass.cn:8010` 共检出 239 条连接，全部命中 `TMU[DIRECT]`，命中 `TMU[tmu]` 为 0。N100 与 N1 的旧配置都把 SmartClass 规则指向 `TMU` 且组成员顺序为 `tmu, DIRECT`，但两机都启用了 `profile.store-selected`；N100 历史运行态一直保存为 Direct，而新迁移的 N1 运行态落到了首项 `tmu`。因此本次阿里云绕路属于 N1 迁移后的 selector 状态漂移，不支持“旧 N100 ClassFlow 一直经阿里云下载视频”的判断。
- 2026-10-08 Phase 2 重新逆向完成关键突破：从当前线上 `CourseList.aspx` 直接读取 `getcsrf.toString()`、`services.CreateGetMyVideosRequest()` 并通过 CDP Network 抓真实请求。确认长期 Browser Bridge 并非必要，最终架构改为 N1 纯 HTTP Session Manager。
- 当前 `getcsrf()` 已完整还原：`/config.json` 的 `domainConfig` 为 AES-256-CBC/PKCS#7 hex 密文；运行时 key=`80bdbdbaf7494add99198960d715d41b`、IV=`bdbaf7494add9919`。网页解密得到当前 `csrkKey=s0k6e5a1t3i46kglaz9`；使用 Node 原生 `crypto.createDecipheriv('aes-256-cbc', ...)` 完全独立解密得到同一值，证明不需要 DOM/Chromium。
- `csrkToken` 算法也已完整确认：取 `Date.now()+TimeDif` 的 13 位时间戳，每位数字 `d` 取 `csrkKey[d]` 拼接；`TimeDif` 由 `/Home/GettimeDif` 校准。线上 bundle 明确显示 `platform_token` 通过 `/Home/GetInteractiveAuth` 获取，并以 5 分钟 `key-expire` 刷新；无 token 时 ajax 全局头使用 `skip_token_verify` 完成 bootstrap。
- CDP Network 已抓到真实 GetMyVideoList：GET 请求、query 含 `csrkToken/Sort/StartDate/EndDate/PageSize/PageNumber/...`，header 含 `platform_token`、`X-Requested-With`、`Content-Language`、Referer。当前旧 Chrome Session 已过期，原始响应为 HTTP 200 + `{status:302, localtion:'/login.aspx?...'}`，因此新版 Session Manager 会显式建模 `auth_required`。
- 登录页也已拆出轻量恢复路径：账号登录 POST `/Home/Login`；验证码 GET `/home/VerifyImage2` 返回验证码 id + base64 PNG；`enHelp.En()` 与配置解密使用同一 AES-256-CBC key/IV，输出 hex 密文。由此首次/过期重新登录可以在 N1 纯 HTTP 完成，人工只负责验证码/凭据输入，不需要常驻 Chromium。
- 已确认 SmartClass 个人录播接口真实分页协议：`GetMyVideoList` 使用 `PageSize=12`、`PageNumber=1..N`，响应为 `Data[] + TotalCount`；前端自己也是用 `ceil(TotalCount/PageSize)` 驱动分页。
- 已确认当前三个已观察状态的角色边界：`OnlineUser` 每次正常课程列表访问约续到 +3 分钟，但过夜实验中每轮之间都会过期而认证仍正常，所以它不是主登录凭据；`platform_token` 约每 30 分钟滚动并延长到约 +60 分钟，也不是“60 分钟后必掉登录”的硬上限；真正主登录仍与 `PowerCreatorCMSAuthenticationID`/服务端 Session 生命周期相关。
- 新证据：2026-09-20 晚，过夜 10 分钟保活实验停止数小时后，原 Chrome SmartClass 会话已经变为未登录。这说明登录态并非无限期存活，后续仍值得用独立 Session 做 idle/absolute timeout 实验。
- 并行实验结论：同一 Session 下同时跑 10/20/30/40 分钟探针会互相续命，不能当独立实验；真正并行必须使用独立登录得到的不同服务端 Session/profile。单独实验更高效的策略是指数退避 `10 -> 20 -> 40 -> 80 -> 160` 分钟，再在首个失败区间二分。
- Rust 后端已新增 SmartClass Collector：第一次回扫 21 天，之后每 10 分钟回看最近 2 天，并完整处理所有分页。
- Collector 不新增第二套课程数据库，直接复用现有 `tasks.segment_key UNIQUE`、`filter_missing_intake_items()` 与 `create_batch_with_tasks()`；已有课程自动 overlap，只有缺失片段才会生成 batch/任务并入队。
- 标准传统录播用 `Cover` 去查询参数后把 `/000.jpg` 替换为同目录 `/VGA.mp4`；`CloudVod=true` 暂时明确跳过，避免错误猜路径或扫描其他录播。
- 新增 `tools/smartclass/browser_bridge.ps1`：仅监听 `127.0.0.1:8790`，通过 CDP 附加真实 CourseList 页面，调用页面自己的 `services.CreateGetMyVideosRequest()`；不读取/保存 Cookie value、密码、`platform_token` 或 `csrkToken`。
- 浏览器桥每轮第一页在官方 API 前先做一次 `GET /UserSpace/CourseList.aspx`，与过夜实验已经验证有效的 10 分钟保活行为保持一致；第 2 页以后不重复 heartbeat。
- 本地验证全部通过：`cargo fmt --check`、`cargo check`、`cargo test`（24 个单元测试 + 11 个 API 集成测试）、`cargo clippy --all-targets --all-features -- -D warnings`。
- N100 `campus-box` 已通过 `59.110.9.119:26000` 恢复访问并 fast-forward 到 `b6f19d2`；N100 端 `cargo check` 与 `cargo test` 均通过，单元 24/24、API 集成 11/11。
- N100 已重新构建 release；生产 SQLite `/home/zjhsteven/.local/state/classflow/data/classflow.db` 当前约 206 条历史任务，重启前没有 `pending/running` 任务。
- N100 `/etc/classflow/backend.env` 已启用 SmartClass Collector：600 秒轮询、21 天首次回扫、2 天增量回看、本机桥 `127.0.0.1:8790`。服务于 2026-09-20 22:52 +08 重启成功并保持 active。
- 已建立临时 Windows -> N100 反向 SSH：N100 的 `127.0.0.1:8790` 可实际访问 Windows 浏览器桥；`/health` 成功，课程列表请求也成功到达页面。由于当前 SmartClass 已未登录，Collector 第一轮正确记录“未授权”并等待 10 分钟，没有误创建任务。
- 当前临时测试形态依赖 Windows 浏览器桥与反向 SSH；最终无人值守方案应在 N100/N1 安装 Chromium，使用独立持久 profile 正常登录一次后让本机桥长期保活。当前 N100 尚未安装 Chromium/Chrome。
- 23:10 后已重新确认 Windows `Chrome-CDP` 的真实登录实例位于 `D:\AppData\Chrome\Chrome-CDP\User Data`、远程调试端口 `9222`；桥已固定绑定该端口，不再依赖自动浏览器探测。
- 已修复两个真实运行问题：登录后旧 CourseList 标签页的 `strCookie=0` 会造成误判，现改为以官方 `CreateGetMyVideosRequest()` 实际结果判定；Windows native stdout 编码会破坏中文 JSON，现桥进程显式统一 UTF-8。
- N100 通过浏览器桥实测 `2026-09-01..2026-09-20` 返回 `authenticated=true`、`TotalCount=21`、第一页 12 条，第一条课程为“医学人口学”，说明“登录态 -> 反向 SSH -> 浏览器桥 -> SmartClass 官方课程列表”链路已打通。
- 生产环境 `CLASSFLOW_DEFAULT_SEMESTER` 已从旧的 `2025-2026-2` 修正为 `2026-2027-1`；随后重启 ClassFlow 触发首次 21 天回扫。
- 23:11 首次回扫成功：`2026-08-31..2026-09-20` 共发现 21 条录播，`新增任务=21`，`cloud_vod跳过=0`，`invalid跳过=0`。
- 回扫后 SQLite 实测：17 个任务处于 `pending/queued`，4 个任务已经进入 `running/downloading`；最先下载的包括医学人口学与流行病学，说明“发现 -> overlap -> 入队 -> worker 下载”整条 ClassFlow 链路已经实际运行。
- 浏览器桥已从临时前台调试会话切换为 Windows 隐藏常驻进程（PID `32964`）；Windows -> N100 反向 SSH 隧道继续由隐藏 `ssh.exe`（PID `34660`）维持，N100 本地仍通过 `127.0.0.1:8790` 访问桥。
- 常驻化后再次从 N100 实测课程列表：`authenticated=true`、`TotalCount=21`、第一页 12 条，说明隐藏桥 + 反向 SSH 并未破坏登录链路。
- 真实流水线继续推进：最先 4 个 SmartClass 任务已从 `running/downloading` 进入 `running/transcribing`，其余 17 个仍 `pending/queued`；本地 Qwen sidecar 已对 `audio.m4a` 开始实际转写并持续产出文本。



















## 2026-10-28 ClassFlow 摘要截断根因与双端架构改造（已部署）
- [x] 根因已取证：RQCI Evidence 2026-10-28 20:02:44.967 CST 的 final 仍处 in_progress、end_turn=null，内容仅 `## 通知与`；ClassFlow 旧判定错误地把 channel=final 当完成；20:03:01.695 同消息完整为1263字符。
- [x] ClassFlow 新 Notes/Title/Summary 分别消费 RQCI 公共 Job completed 结果，正常任务不再轮询 /conversations/.../messages；旧任务仅按严格 endTurn+status 恢复。
- [x] 业务摘要需包含 ## 本堂讲了什么，正文合理长度，不合格只允许一次幂等修正；77 单元与11 API测试、fmt、Clippy通过。
- [x] RQCI 340/340 测试、Windows daemon 新版运行；N1 (n1-campus-frp / n1-migrate) 已在 2026-10-28 23:49 CST 切换 ARM64 backend SHA256=602bb3316f1f3f1d75024b7caff357c0dab7b129386fae04a0f0dd5a5897da4b；service active、health=ok、远端 Job API 调用成功。
- [x] 切换前备份位于 /home/zjhsteven/ClassFlow/deploy-backups/rqci-job-api-20261028/，SQLite quick_check=ok，旧 backend.previous 可回滚。
- [x] 通过 scripts/repair-truncated-summary.py 对讲座 46624d4c731244940faebb7139550627be9410ffd2c20161e65e948580e82fc3 做幂等预检/精确事务修复：summary 6→1263字符，ordinal31→32，邮件重投递。N1 23:52:24投递成功，Gmail 15:52Z收到新邮件 id=1a183366ba854912，原始 MIME 含完整章节与核心结论。
- [ ] 后续观察新课程的首次端到端 Job 实际提交/完成，不为了测试而额外消耗 ChatGPT 额度。

# 36B-Host-G · Agent 平台运行与生产隔离评估

**建议接受本次静态评估，交独立验收。建议否决当前候选的生产启用。** Windows 有 AppContainer 与 Job Object 的合成证据，Host-F 有宿主请求与审计组合的合成证据。三平台均缺安装态受限 Agent 与生产宿主链路的联合证据。第 36 项整体和第 39 项继续待验，第 08 项及其依赖继续挂起，第 19、38 项中要求 Agent 持有认证材料或复用已认证会话的接法继续停用。 [任务单](db-step-36b-host-g-implementation.json) · [任务台账第 36–39 项](../docs/tasks/active/task-20261201-database-middleware-expansion.md#L310) · [状态台账](state.json#L620) · [数据库验收清单](review-checklist.md#L17)

本轮对 `opspub` 分支 `d178796d5cca71e045ea7a19ce65a60adb9aed24` 的工作树做静态核对。核对方式为文本检索、源码与配置阅读、探针文件 SHA-256 和第 08 项三文件 blob 哈希比对。历史动态结果引自已有报告。本轮动态实测为零，覆盖范围限于指定报告，独立验收待办。 [36B 原评估](db-step-36b-assessment-result.md) · [宿主契约最终复验](db-step-36b-host-contract-review-rework-1.md)

## 运行链路与证据

| 核对面 | 当前源码事实 | 既有证据与适用范围 |
| --- | --- | --- |
| Windows 探针 | 原生启动器用 `SECURITY_CAPABILITIES` 指定零能力 AppContainer，用 `JOB_LIST` 在首条探针代码运行前加入匿名 Job。Job 唯一句柄不可继承并启用 `KILL_ON_JOB_CLOSE`。创建进程时关闭句柄继承。Python 入口创建唯一配置与 NTFS 夹具，仅给容器 SID 执行入口所需访问及 `allowed` 目录修改权限，低完整性标签限于该目录。 | Windows x64 `26300.9818`、NTFS、非提升用户的独立复验通过。普通对照可读合成 SQLite 与标记文件。容器对照许可目录操作成功，宿主样本访问和同级创建均返回 `5`。三代探针在关闭 Job 后全部退出，父探针先退出时两个后代也都退出。配置清理证据止于删除 API 返回 `S_OK`，系统存储残留与创建阶段中断待验。生产管道继承、真实凭据后端、网络、最低版本和 Job 嵌套待验。 [探针启动](db-step-36b-windows-probe/probe.c#L302) · [ACL 和夹具](db-step-36b-windows-probe/run-probe.py#L80) · [独立验收](db-step-36b-windows-review-result.md) |
| 第 35 项生命周期 | `prepare_launch` 验证绝对规范路径，Windows 额外约束盘符和 `.exe` 并设 `CREATE_NO_WINDOW`。每次用独立临时目录、清空环境、最小临时环境变量、标准输入输出管道、丢弃 stderr。监督器用 `kill_on_drop`，显式停止等待直接子进程后清目录，失败留在 `CleanupPending` 或未确认状态。握手预算 5 秒，传输单槽串行，读取帧上限 1 MiB，协议最多 60 秒。发帧后取消给 500 ms 等 ACK 和原请求终态，逾期退出会话。此路径缺 OS 沙箱与进程树终止域。Tauri 的退出钩子只收尾 MCP、终端和 SFTP。 | Windows 合成对端已复验直接子进程、异常退出、锁定目录、显式停机与再启动顺序。后台发布 `CleanupPending` 前与 stop/restart 交叠时可能先返回旧错误，解锁后的再次调用可恢复。安装态退出、子孙回收和 Unix 行为待验。 [生命周期](../src-tauri/src/services/database_agent.rs#L57) · [启动](../src-tauri/src/services/database_agent.rs#L341) · [传输](../src-tauri/src/services/database_agent/transport.rs#L93) · [桌面退出](../src-tauri/src/lib.rs#L347) · [第 35 项最终复验](db-step-35-review-rework-2-result.md) |
| Host-A/B 与 36A | A 取主体权限、资源策略、连接和协商能力交集，冻结结构化只读目标和分页范围。B 由宿主先分配请求 ID，绑定会话 UUID、代次及传输身份。一次性引用绑定请求、连接、动作与对象范围，最长 30 秒，锁内消费和登记在途，关闭撤销待用引用。单代次最多签发 1024 个请求，提供过期回收入口。 | A 的目标与续页反例、B 的会话错配、单次消费、撤销竞争和旧代次拒绝有合成证据。真实进程句柄、管道和生产主体来源绑定待验。 [36A 最终复验](db-step-36a-review-rework-1-result.md) · [Host-A 验收](db-step-36b-host-a-review-result.md) · [Host-B 验收](db-step-36b-host-b-review-result.md) · [签发与回收](../src-tauri/src/services/database_agent/host_handoff.rs#L332) |
| Host-C/D | C 用各自独立的配置代次与凭据代次，读取前后及最终准入复核，合成秘密仅在宿主执行回调借用。D 仲裁唯一终态，清理另记，须确认驱动停止、在途登记清除，取消场景还须协议确认。 | C 验证同一 `credentials_ref` 轮换、竞态及固定错误投影。D 最终复验关闭准入前伪终态，验证迟到结果丢弃和清理门禁。真实 keyring 与驱动、进程树退出、线程调度待验。 [Host-C 验收](db-step-36b-host-c-review-result.md) · [Host-D 最终复验](db-step-36b-host-d-review-rework-1-result.md) |
| Host-E/F | E 的隔离 SQLite 使用私有缓存、独占写所有者和 `synchronous=FULL`，请求 ID 唯一。首写 attempt 后才回调执行，终态落盘后才返回结果。恢复补写同 ID 或记 `interrupted/pending`。F 的 `host_service` 私有，以合成时钟、传输、凭据和驱动拼接 A–E。存在待确认回收时拒绝新入口。当前源码检索未发现该组合入口接入 Tauri Command 或实际 `DatabaseAgent` 监督器。 | F 验收的首写故障保持零凭据读、零驱动调用，终写故障封闭入口并扣留结果，恢复无重放。合成敏感标记未进入对应帧和审计。E 补测验证共享缓存场景下第二恢复者无法中断活跃所有者。生产 `AuditService` 接线、应用数据目录权限、真实审计持久性与回收证据待验。 [Host-E 最终复验](db-step-36b-host-e-review-rework-1-result.md) · [Host-F 验收](db-step-36b-host-f-review-result.md) · [组合入口](../src-tauri/src/services/database_agent/host_service.rs#L124) · [隔离审计 DAO](../src-tauri/src/services/database_agent/host_audit/sqlite.rs#L13) · [通用审计服务](../src-tauri/src/services/audit.rs#L15) |

### 既有命令与证据位置

- Windows 实现报告记载 MSVC `/W4 /WX /O2 /MT /std:c17 /utf-8` 与 `/subsystem:windows /entry:wmainCRTStartup` 构建。`python run-probe.py <模式> probe.exe` 的 `host-access`、`container-access`、`tree-kill`、`tree-parent-exit` 四个模式最终退出均为 `0`。实现证据为 `%TEMP%\opspub-db36b-win-9c4857a1\final` 的 15–19 批，独立证据为 `%TEMP%\opspub-db36b-review-18915e52` 的 01–05、08 日志。早期启动错误 `2`、`203` 与额外 Job 成员断言失败均保留原裁决。本轮只核对两份源文件哈希，`probe.c` 和 `run-probe.py` 与历史报告 SHA-256 一致。 [实现命令与日志](db-step-36b-windows-implementation-result.md#环境与复验命令) · [独立命令与日志](db-step-36b-windows-review-result.md#独立复验命令与读数)
- 第 35 项最终复验用 `cargo test --offline --locked --lib <过滤词> -- --nocapture --test-threads=1` 在隔离最小 crate 运行，证据为 `%TEMP%\opspub-db35-review-r2-5e011b59`。Host-F 独立复验用 `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib <过滤词> -- --test-threads=1`，`host_service::tests::core_` 5 项、`faults_` 3 项，均通过且退出 `0`，报告另列 A–E 与 36A 回归，目标缓存 `%TEMP%\opspub-db36b-host-b-review-target`。第 37 项最终复验报告列同类离线命令及 `%TEMP%\opspub-db37-review-rework1-f71f38d4`，Windows NTFS 隔离服务层 13 项通过。 [35 最终证据](db-step-35-review-rework-2-result.md#分批实测) · [F 命令与退出码](db-step-36b-host-f-review-result.md#实际命令与退出码) · [37 命令与退出码](db-step-37-review-rework-1-result.md#独立实测)

## Windows、Linux、macOS 能力矩阵

最低环境列是**建议的首轮验收环境与必须具备的条件**。三个生产最低版本均未验证，候选环境和 CI runner 版本用于规划；最终支持范围按最低目标镜像的安装态证据声明。

| 平台 | 最低环境与当前状态 | 进程身份、回收、句柄与临时目录 | 网络与系统凭据 | 驱动、签名与安装升级 |
| --- | --- | --- | --- | --- |
| Windows | 建议首批 Windows 11 24H2 x64 受支持版次，普通用户、本机 NTFS、可用 WebView2。实际证据仅 `26300.9818`。最低版本须支持 AppContainer 创建和原子 Job 加入，包括目标安装器与企业 Job 环境。 | 合成已见零能力容器、三代回收、父先退出和夹具访问控制。安装态须查真实容器 SID 与能力、Job 成员、句柄白名单和 EOF，验证宿主崩溃、嵌套 Job、临时配置创建中断、目录锁和重启清理。 | 宿主使用 Windows Credential Manager。需用隔离账号证明宿主可读合成条目、容器读取拒绝，并验证目标环境无回环豁免或非预期 IPv4、IPv6、DNS 和代理访问。 | 第 37 项本机 NTFS 服务层写入已验。实际 NSIS 冷装、升级、卸载、WebView2、受信任安装路径 ACL、运行时/驱动载入及主程序和 helper 的 Authenticode 待验。 [探针验收](db-step-36b-windows-review-result.md) · [NTFS 写入](../src-tauri/src/services/database_driver/windows_store.rs#L102) |
| Linux | 建议首批 Ubuntu 22.04 x86_64 桌面、WebKitGTK 4.1、可用会话 Secret Service。按所选后端验证用户/挂载/网络 namespace、`no_new_privs`、seccomp 或等效控制、可用的 cgroup v2 或等效进程域。内核、发行版与服务管理器最低版本待实测。 | 本项目缺生产隔离启动器与历史动态证据。候选需证明受限主体和挂载视图、整个进程域回收、仅继承 RPC fd、驱动目录只读及专属临时根。涵盖后台后代和重挂父进程，宿主退出后按进程域确认。 | 证明 Agent 无会话 D-Bus/Secret Service 访问及 HOME、应用数据库、宿主运行时 socket 访问。宿主桌面 keyring 缺失、锁定或超时时拒绝准入。验证 Agent 出站及回环受策略约束。 | CI 声明 DEB/AppImage。当前驱动管理可读清单，写入返回 `DRIVER_STORAGE_UNSUPPORTED`。验证发行方式依赖、产物来源与完整性、安装/替换权限、只读状态与提示。写入能力需要独立证据。 [CI 构建矩阵](../.github/workflows/release.yml#L57) · [导入守卫](../src-tauri/src/services/database_driver.rs#L234) |
| macOS | 建议首批 macOS 15，Apple Silicon、Intel 分别验。要求受支持的签名与公证链、可执行架构匹配、可用 Keychain 和可执行受限 helper。最低系统版本及 arm64/x64 的支持均待实测。 | 缺项目内独立受限 launcher。拟议独立签名 helper，验签产物的 App Sandbox 与最小 entitlement，并验证整个进程域在主动停机、宿主崩溃和父先退出时收束。核对 RPC fd、临时容器、宿主用户目录与数据库拒绝。 | 宿主使用 Keychain。验证 helper 无宿主 Keychain 条目读权与访问组授权，锁定/交互被拒时宿主失败关闭。校验 helper 网络行为及有效 entitlements。 | CI 声明 APP/DMG 两架构。驱动包当前可读清单、禁止写入。验收 helper 与嵌套二进制签名、公证及 Gatekeeper、安装路径和升级后身份，验证包内容与实际加载版本。 [macOS 打包配置](../src-tauri/tauri.conf.json#L45) · [现有主应用 entitlements](../src-tauri/Entitlements.plist) · [写入守卫](../src-tauri/src/services/database_driver.rs#L311) |

Tauri 基础配置启用 NSIS 和 `v1Compatible` 更新产物。发布工作流用参数覆盖各平台 bundle 类型，要求 updater 签名变量，未见主配置声明 DB Agent `externalBin`、Agent 资源或 Agent 最低 OS，当前 Cargo 清单也未声明生产 Agent bin。工作流的 macOS 签名/公证说明在注释中，构建步骤未见对应 Apple 变量接线。主应用启用 hardened runtime，plist 放行 JIT、未签名可执行内存、关闭库验证、网络 client/server，未声明 `com.apple.security.app-sandbox`。任何生产 helper 都应按实际签名结果单独验收。Tauri 更新包验签、各平台执行签名/信任和 OS 沙箱均有独立判据。 [Tauri 更新及 bundle](../src-tauri/tauri.conf.json#L21) · [Cargo 清单](../src-tauri/Cargo.toml#L1) · [发布构建](../.github/workflows/release.yml#L167) · [Entitlements](../src-tauri/Entitlements.plist)

## 生产门槛与停止条件

1. **第 36 项的凭据和真实入口。** 宿主独占系统凭据、认证材料、已认证连接和取消句柄。Agent 的连接授权材料限于一次性 `connection_ref`。验证生产权限源、真实进程和传输绑定、同引用轮换、最终连接目标及权限、重放与续页隔离。宿主凭据可读与 Agent 拒绝须在同一隔离环境用专用测试条目对照，覆盖 keyring 缺失、锁定、损坏、读取超时和并发轮换。首写失败或准入前失效时驱动调用为零。检查 argv/env、RPC、临时文件、日志、审计、诊断和前端投影。若 Agent 可取得凭据、宿主 SQLite、认证连接或非授权句柄，停用该入口。依赖 08 的生产路径须先通过 08 对目标边界和 SQL 分类的独立复验。台账严格认证模型下，要求 Agent JDBC 直连持有认证材料的资源接法建议否决。 [凭据原则](../docs/tasks/active/task-20261201-database-middleware-expansion.md#L387) · [宿主契约](db-step-36b-host-contract-result.md#宿主请求契约) · [08 阻断](db-step-08-review-3-result.md) · [系统后端特性](../src-tauri/Cargo.toml#L54)
2. **平台隔离和网络。** 安装态启动前验证受限身份、整个进程终止域、可执行路径与只读资源、临时根访问控制以及仅继承指定管道或 fd。对照缺少沙箱前置、权限错误、错误身份、未经许可的句柄、管道对端冒用与越权文件访问，断言关闭入口。建议宿主 broker 模式下默认拒绝 Agent 网络，验 IPv4、IPv6、回环、DNS、代理及本地服务边界，批准的宿主出口单独核对。临时目录验同级、父级、链接/重解析点、崩溃遗留与清理失败。任一强制边界无法建立或复验时禁用该平台 Agent，禁止回退到普通子进程。 [Windows 未验证项](db-step-36b-windows-review-result.md#未验证与裁决) · [平台隔离评估](db-step-36b-assessment-result.md#三平台拟议隔离与停止条件)
3. **取消、关闭与回收。** 单调预算覆盖排队、宿主读凭据、连接、执行和结果校验。验证显式 stop、宿主退出、崩溃、进程父先退出、协议半帧、取消 ACK 乱序/缺失、驱动阻塞、代次失效和安装升级竞争。以驱动取消完成、进程域清空、管道关闭、引用/游标撤销和工作目录清理分别观测。请求终态唯一，迟到结果不交付，清理待确认时隔离会话并阻止接单和重启复用，恢复后使用新代次且无原请求重放。任何关键确认无法完成时保持入口关闭。 [35 最终复验](db-step-35-review-rework-2-result.md) · [取消契约](db-step-36b-host-contract-result.md#取消撤销和终态)
4. **生产审计落盘。** 以同一 request ID 关联持久 attempt、至多一个请求终态和独立清理状态。白名单字段覆盖主体、连接 ID、资源、动作、会话代次、耗时及结果分类，排除引用值、游标、认证材料、DSN、SQL、行数据与原始驱动错误。验首写失败零读凭据/零执行，终写失败零结果交付并闭锁，重启后按原 ID 补记中断或清理，检查文件权限、并发所有者、锁、磁盘满、异常退出后的实际落盘记录。无法提供持久审计、恢复或既有策略/审批覆盖时停用相关入口。 [隔离审计实现](../src-tauri/src/services/database_agent/host_audit.rs#L158) · [现有审计服务](../src-tauri/src/services/audit.rs#L15) · [Host-F 故障证据](db-step-36b-host-f-review-result.md#反例核查)
5. **第 39 项的发布产物与驱动。** 按平台、架构、最低 OS 和安装形态留最终产物摘要、有效签名、包内 helper/运行时清单、最低依赖、干净安装与旧版覆盖、升级中断及卸载后的实际结果。校验启动路径和兼容版本，验证缺驱动、错架构、协议不匹配及沙箱不可用的固定错误和禁用提示。离线驱动包须确认许可证和可信渠道的 SHA-256，验证落盘原子性、回滚、篡改拒绝、校验到载入的文件身份及运行时兼容。现有 Windows NTFS 证据只覆盖管理服务，Linux/macOS 将写入缺口明确呈现。证据缺失时保留对应平台或驱动能力待验，签名失效、旧数据破坏、驱动越权或校验失败时停止该产物或资源放行。最终回归还须收齐清单的构建、Rust 检查/测试和安装态验证。 [第 37 项最终复验](db-step-37-review-rework-1-result.md) · [任务台账停止条件](../docs/tasks/active/task-20261201-database-middleware-expansion.md#L425) · [数据库验收清单](review-checklist.md#L17)

## 后续独立验收批次

批次时间为候选与隔离环境齐备后的验收估时。各批保存候选版本或产物摘要、OS/架构/用户权限、命令及退出码、预期与实际断言、脱敏日志路径、清理结果与未验证项。任一批出现停止条件即关停相应候选并记录证据。批次 1–5 可沿用合成夹具与故障注入。批次 6 和 7 需要相应接线或产物，按后续验收范围独立执行。

| 顺序与时长 | 独立验收交付 | 当批通过条件 |
| --- | --- | --- |
| 1 · 静态基线与产物清单 · 20–30 分钟 | 三平台拟支持范围、安装格式、Agent 与驱动/运行时来源、签名策略、生产授权和审计接线图。 | 能定位每项阻断到具体入口、前置条件或缺失产物。保持 08 依赖入口关闭，确认 Rust 宿主独占认证。 |
| 2 · Windows 安装态身份与回收 · 35–45 分钟 | 最低候选镜像的令牌、Job PID/句柄、RPC 继承、父先退出、宿主异常退出、临时目录和 profile 清理记录。 | 受限身份在执行前成立，完整回收三代及资源。对嵌套 Job 或 ACL 注入失败，入口明确拒绝且可证明无残留。 |
| 3 · Linux 受限启动 · 35–45 分钟 | 候选镜像的进程身份、fd、文件/临时挂载、私有总线访问拒绝、进程域终止记录。 | 最低环境成立，后代全回收。缺安全所需内核或会话能力时能观察到关闭。 |
| 4 · macOS 签名 helper 与回收 · 35–45 分钟/架构 | 从安装包核验有效签名和 entitlements、身份、fd、文件拒绝、退出与崩溃清理记录。 | 目标架构签名及沙箱生效，完整回收后代，签名或授权不满足时关闭。 |
| 5 · 凭据库拒绝与网络负证据 · 25–40 分钟/平台 | 宿主和受限 Agent 的合成条目正负对照，离线隔离环境内的回环/IPv4/IPv6/DNS 控制夹具，环境、帧、磁盘和日志投影。 | 宿主完成授权读取，Agent 对条目及未许可网络均被拒绝。源缺失、锁定、轮换等反例无未经授权的调用。 |
| 6 · 安装态驱动、升级和降级状态 · 30–45 分钟/平台与安装形态 | 干净安装、旧版覆盖、升级中断、卸载，校验 helper、离线驱动与运行时，记录缺失、篡改、回滚及禁用提示。 | 签名/完整性可复核，旧数据和凭据引用稳定，更新后仍受隔离，损坏或不支持的包无法加载。 |
| 7 · 生产宿主链路与持久审计 · 35–45 分钟/目标平台 | 在获准的隔离环境，以安装态接线和可控适配器验同 ID、真实准入、取消、撤销、故障落盘及重启恢复。按资源另列真实驱动资格证据。 | attempt 先于敏感执行，终态先于交付，驱动和进程域分别确认停止，故障关闭且恢复无重放。通过后依据资源及平台证据裁决 36/39，生产依赖仍须满足 08 的独立复验。 |

参考技能为 `check`、`security-permissions` 和 `tauri-packaging`。

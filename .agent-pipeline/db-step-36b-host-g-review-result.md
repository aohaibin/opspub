# 36B-Host-G 独立静态验收

## 结论

**本批静态验收通过，建议接受 Host-G 评估报告作为生产门槛和后续验收编排依据。生产 Agent 候选阻断，不能据此开启生产入口。** 本轮只读扫描，未运行测试、编译、桌面应用、界面或 Agent，也未访问真实凭据、数据库和网络。

本报告区分三类证据。

- **源码事实**：当前工作树源码、Tauri/Cargo/发布配置和任务台账中可以直接核对的内容。
- **合成证据**：既有 Windows 探针和 Host-A 至 Host-F 隔离测试报告中明确标注的合成输入、模拟时钟、内存传输、隔离 SQLite 或合成进程结果。
- **未验证**：没有本项目安装态、生产入口、真实凭据/数据库/驱动、真实网络或目标平台运行结果支撑的事项。

依据包括 36B 原评估、Windows 隔离报告及独立复验、Host-A 至 Host-F 最终验收、Windows 生命周期复验、任务台账、`review-checklist.md`、`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`、`src-tauri/Entitlements.plist`、`.github/workflows/release.yml` 和 `scripts/publish-release.ps1`。

## 阻断项

### 生产启用被阻断

1. **当前没有生产宿主调用链。** 静态报告和源码检索均未证明 `host_service` 已接入 Tauri Command 或实际 `DatabaseAgent` 监督器，也未证明 `CredentialService`、生产数据库连接、驱动执行、`AuditService` 和审批链形成一条安装态调用链。第 36 项仍未完成，第 08 项及依赖入口继续挂起。
2. **三平台安装态隔离缺证。** Windows 只有合成探针在单一环境中的零能力 AppContainer、Job Object 和三代进程回收证据。没有安装态 Agent 的令牌/容器、句柄白名单、管道身份、宿主崩溃和最低版本证据。Linux 没有受限启动器或动态隔离证据。macOS 没有独立 helper 的签名、沙箱和回收证据。
3. **凭据和网络负证据缺失。** 现有证据没有在同一隔离环境证明宿主可读系统凭据而 Agent 被拒绝，也没有覆盖 keyring 缺失、锁定、损坏、超时、轮换和 IPv4/IPv6/DNS/回环/代理边界。Agent 直连 JDBC 且持有认证材料的模式不符合当前严格凭据边界，应保持停用。
4. **发布、安装、升级和审计闭环未验。** 未验证冷装、旧版覆盖、升级中断、卸载、包内 helper/运行时、代码签名、公证、Gatekeeper/Authenticode、更新后隔离身份、持久审计实际落盘和重启恢复。Host-E 返工报告还注明本轮未重跑其全量测试、`cargo check` 和格式检查。

任一平台无法在执行前建立受限身份、无法回收整个进程域、无法证明凭据拒绝或无法完成审计/清理确认时，应关闭该平台入口，不得回退为普通同用户子进程。

## 非阻断项

- Windows 合成探针的既有证据可作为后续安装态验收基线。最终复验中，容器对同级合成 SQLite、凭据标记和新建文件返回 `ERROR_ACCESS_DENIED`，许可目录读写删除成功，三代探针及父先退场景在关闭 Job 后均退出。配置清理仍只核到删除 API 返回值。
- Host-A、B、C、D、F 的最终报告均把结论限制在内部策略、请求交接、凭据代次、终态仲裁或合成组合入口。它们没有声称真实凭据、驱动、进程树、网络或生产入口通过。Host-D 保留超时分类竞态作为非阻断项。
- Host-E 首次共享缓存问题已有返工反例通过，但返工复验使用既有隔离缓存重跑定向测试，未完成该模块全量复验。该项不应被改写为完整生产审计通过。
- `tauri.conf.json` 启用 NSIS 和 `v1Compatible` updater 产物，发布工作流要求 updater 私钥并构建 Windows、macOS ARM/Intel、Linux 矩阵。`publish-release.ps1` 检查安装包和 updater 签名文件的数量及 base64 格式。这些是发布流程的源码事实，不是已签名安装包的验收证据。
- `Cargo.toml` 显式启用 Windows Native、Apple Native 和 Secret Service keyring 后端。该配置说明宿主凭据后端选择，不证明目标环境可用或受限 Agent 无法访问它。

## 平台能力矩阵

| 平台 | 源码事实 | 合成证据 | 未验证与生产判定 |
| --- | --- | --- | --- |
| Windows | 生命周期代码校验绝对 `.exe`、清空环境、只设临时目录变量、stdio JSON-RPC、`kill_on_drop` 和 `CREATE_NO_WINDOW`。当前正式 Agent 启动源码没有 AppContainer、受限 token 或 Job Object 接线。 | Windows 11 x64 `26300.9818`、NTFS、非提升用户的独立探针验证零能力 AppContainer、ACL 夹具和三代 Job 回收。 | 最低支持版本、安装态身份和句柄白名单、Credential Manager 拒绝、网络、真实桌面退出、宿主崩溃、嵌套 Job、profile 残留、NSIS/Authenticode/升级均未验证。生产入口阻断。 |
| Linux | Cargo 有 Unix 文件能力依赖，当前桌面启动路径没有 namespace、seccomp/Landlock、独立 uid、cgroup 或专用 helper 接线。 | 无本项目 Linux Agent 隔离动态证据。CI 仅声明 Ubuntu 22.04 DEB/AppImage 构建矩阵。 | Secret Service、HOME/应用数据库/D-Bus 拒绝、网络、进程组回收、内核/发行版最低版本、驱动落盘、签名安装升级均未验证。生产入口阻断。 |
| macOS | 主应用启用 hardened runtime，引用 `Entitlements.plist`。plist 放行 JIT、未签名可执行内存、关闭库验证、网络 client/server，未声明 `com.apple.security.app-sandbox`，未见 Agent helper 产物接线。 | 无本项目 macOS helper 沙箱或回收动态证据。CI 声明 ARM/Intel APP/DMG 构建矩阵。 | 签名、公证、App Sandbox、Keychain 访问组、网络范围、fd/临时容器、后代回收、Gatekeeper、安装升级和架构最低版本均未验证。生产入口阻断。 |

## 后续 7 批次独立性

任务单和 36B 评估将后续验收拆为可独立留证的 7 批次。该拆分可接受，但每批的合成通过不能替代生产通过。

1. **静态基线与产物清单**：核对平台范围、安装格式、Agent/驱动来源、签名策略、授权和审计接线。保持第 08 项入口关闭，确认宿主独占认证。
2. **Windows 安装态身份与回收**：在最低候选镜像核对令牌、Job PID/句柄、RPC 继承、父先退出、宿主异常、临时目录和 profile 清理。
3. **Linux 受限启动**：在选定发行版核对身份、fd、文件/临时挂载、D-Bus/Secret Service 拒绝和进程域终止。
4. **macOS 签名 helper 与回收**：从安装包核验签名、entitlement、架构、文件拒绝、主动停止、崩溃和父先退出清理。
5. **凭据库拒绝与网络负证据**：分别证明宿主/Agent 对合成凭据条目的正负权限，并验证 IPv4、IPv6、DNS、回环和代理边界。
6. **安装态驱动、升级和降级状态**：验证干净安装、旧版覆盖、升级中断、卸载、helper/驱动完整性、篡改拒绝、回滚和禁用提示。
7. **生产宿主链路与持久审计**：在获准隔离环境验证同一 request ID、真实准入、取消/撤销、故障落盘、重启恢复、驱动停止和进程域清空。通过后再按资源裁决第 36/39 项，且仍依赖第 08 项独立复验。

每批必须记录候选版本或产物摘要、OS/架构/用户权限、实际命令和退出码、预期/实际断言、脱敏日志、清理结果和未验证项。批次 1–5 可使用合成夹具和故障注入，批次 6–7 必须有真实接线或发布产物。任一批触发凭据泄露、未授权句柄/文件/网络访问、进程域未清空、审计无法落盘、签名/完整性失败或恢复重放，立即关闭相应平台或资源能力。

## 建议

- 接受本报告和 Windows/Host-A–F 的证据分层，保留所有“合成”标签，不把测试退出码或源码配置写成生产通过。
- 先完成批次 1–2，明确实际 Agent 启动器接线并在最低 Windows 安装态复验。没有受限身份和完整进程树回收证据时，不开放 Windows Agent。
- 按批次 3–5 分别建立 Linux/macOS 隔离和凭据/网络负证据。Linux 缺安全能力或 Secret Service，macOS 缺有效 sandbox entitlement 时固定失败关闭。
- 批次 6 收齐签名、安装、升级、卸载和驱动证据，特别核对当前发布流程中 macOS 签名/公证变量是否实际接线。批次 7 才能核对生产 `AuditService`、真实 keyring、可控适配器和重启恢复。
- 第 08 项当前仍有 PostgreSQL CLI 目标边界和 SQL 权限分类阻断，依赖它的生产数据库入口不得因 36B 合成批次通过而放行。

本轮未修改源码、配置或任务台账，未提交任何文件。

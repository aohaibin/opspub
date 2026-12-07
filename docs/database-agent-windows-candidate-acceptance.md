# 36B Windows 正式 Agent 候选验收契约

**当前状态：正式候选准入阻断，G1 安装态各项均未验证，Windows 生产 Agent 入口保持关闭。** 本文是静态准入和待测清单。依据为当前工作区的 [36B 收尾评估「下一最小可执行批次」](../.agent-pipeline/db-step-36b-closeout-assessment.md#下一最小可执行批次)和 [G1 独立静态复核](../.agent-pipeline/db-step-36b-g1-review-result.md)，两份报告均为本地工作区资料。

## 既有证据

- Windows-1 在 Windows 11 x64 `26300.9818`、NTFS、非提升会话验证了合成探针的零能力 AppContainer、文件 ACL、三代 Job 回收和父进程先退出。Windows-2 专用 NSIS 夹具验证了 helper 安装路径、摘要和合成 stdio 协议。Windows-3A/B 验证范围为独立受限启动器及惰性 NSIS 夹具中的 IPC、正常退出、取消和显式关闭。 [Windows-1](../.agent-pipeline/db-step-36b-windows-review-result.md) · [Windows-2](../.agent-pipeline/db-step-36b-windows-2-review-rework-1-result.md) · [Windows-3A](../.agent-pipeline/db-step-36b-windows-3a-review-result.md) · [Windows-3B](../.agent-pipeline/db-step-36b-windows-3b-review-result.md)
- Windows-4A 通过单条空 blob 合成 Generic Credential 的读取拒绝与正常清理。Windows-4B 的通过范围限于有界 TCP 回环夹具，安装态观测来自返工回执，系统拒绝归因和生产网络隔离继续阻断。 [Windows-4A](../.agent-pipeline/db-step-36b-windows-4a-review-rework-1-result.md) · [Windows-4B](../.agent-pipeline/db-step-36b-windows-4b-review-rework-1-result.md)
- 正式基础配置声明 NSIS，正式配置和发布工作流未接入 Agent helper。候选覆盖用 `externalBin` 将目标 `x86_64-pc-windows-msvc` 的 `opspub-db-agent-x86_64-pc-windows-msvc.exe` 装为 `$INSTDIR\opspub-db-agent.exe`，该相对路径仅有夹具证据。`DatabaseAgent::for_trusted_executable` 和 `HostService::new` 的调用见于测试，正式数据库入口和桌面退出回调尚缺对应接线。留存 0.1.1 安装器缺候选构建关联及内层载荷清单。 [正式配置](../src-tauri/tauri.conf.json) · [发布工作流](../.github/workflows/release.yml) · [候选配置](../src-tauri/tauri.conf.db-agent-candidate.json) · [桌面入口](../src-tauri/src/lib.rs) · [G1 复核](../.agent-pipeline/db-step-36b-g1-review-result.md)

## 准入输入

以下各项待提供并核对，收齐后方可安排正式安装态实测。

- [ ] **候选及构建记录。** 提供完整候选提交 SHA、OpsPub 版本、构建记录或 CI run 链接、目标三元组与实际合并的 Tauri 配置。记录正式发布流程如何构建 helper 并通过 `externalBin`、资源或安装器接线纳入主产品，关联同一次构建的最终产物。
- [ ] **NSIS 与包内清单。** 提供上述正式构建的 Windows x64 NSIS 安装包、文件名及发布侧 SHA-256。交付包内文件清单，列出 helper 的目标架构、包内及安装根目录下的相对路径、SHA-256，以及适用的签名策略。独立复算安装包摘要并与交付记录核对。
- [ ] **可信来源与桌面调用点。** 说明 helper 身份、期望摘要的可信来源和随候选更新的规则。标出实际安装路径解析、桌面初始化或数据库 Command 启动、Broker 与 IPC 绑定、停止及退出回收的调用点，并标明受限启动顺序与失败关闭分支。Rust 宿主持有凭据和已认证连接，Agent 仅接收一次性 `connection_ref`、结构化只读动作和有界数据。
- [ ] **匹配的 Windows 镜像。** 声明拟支持的最低 Windows 版本、版次、完整 build 和系统/包架构。准备匹配的离线隔离镜像、本机 NTFS、非提升测试账户及可用的 WebView2，记录 Runtime 版本和安装条件。Windows 11 24H2 x64 是 G1 首轮候选，最低支持 build 待声明并实测。 [G1 恢复条件](../.agent-pipeline/db-step-36b-g1-review-result.md#恢复条件)

## 正式安装态实测清单

从该 NSIS 包冷装，使用已安装的 OpsPub 桌面入口和合成数据执行。以下为待验证的通过判据。

| 场景 | 待验证判据 |
| --- | --- |
| 安装位置、身份与完整性 | 核对包内清单、落盘 helper 及实际子进程映像。路径从受信任安装根和清单相对路径解析，目录 ACL 符合约束，启动前 SHA-256 与可信预期一致，实际映像绑定到已校验文件。记录适用签名策略的验签结果。 |
| 首条 Agent 代码前的限制 | 在首线程恢复前核对实际进程映像、非提升宿主与预期用户 SID、AppContainer 标志、容器 SID、零能力及 Job 成员关系。验证 Job 禁止脱离且最后句柄关闭会终止成员，留存创建、核验、恢复线程的顺序证据。 |
| IPC 句柄白名单 | 证明 RPC 对端与该受限进程绑定，逐项核对继承清单，仅开放声明的 RPC 所需端点。用无关可继承句柄作负对照，覆盖宿主并发创建进程，验证白名单外的句柄未继承或泄漏，关闭相应端点后得到预期 EOF。 |
| 正常退出与进程域回收 | 分别观察 helper 正常退出、宿主主动停止和实际桌面退出。保留停止及等待结果、Job 成员 PID、进程句柄终态和 IPC EOF，确认整个 Job 清空。 |
| 异常退出与进程域回收 | 覆盖 Agent 超时或异常退出、Agent 父进程先退出、桌面宿主崩溃及嵌套 Job。用无害父、子、孙对端观测允许的进程树全部回收。若正式策略只允许一个活动进程，验证后代创建被拒且无残留。嵌套 Job 无法满足约束时验证拒绝启动。 |
| 临时目录与 profile | 核对专属目录及 ACL，验证许可目录内的合成读写和目录外的合成文件拒绝。覆盖正常收尾、创建中断、宿主异常、目录持锁或回收失败及重启恢复。以实际路径、ACL、AppContainer profile 注册和目录的事后状态确认回收，记录仍待处理的残留。 |
| 失败关闭 | 验证缺失或错误架构的 helper、路径或摘要不符，以及受限令牌、Job、ACL 或 IPC 约束设置或核验失败时明确拒绝启动。已创建的挂起进程须终止并回收，禁止恢复线程或回退为普通同用户子进程。发生 IPC 身份不匹配或回收无法确认时，停止相关 Agent 能力并记录失败和残留。 |

每项记录候选提交、NSIS 与 helper 摘要、安装相对路径、镜像 build/架构/账户权限/WebView2、操作与退出码、预期和实际结果、脱敏观测及清理结果。缺候选、匹配镜像或关键观测时标记**未验证**，保留准入阻断。身份、句柄、进程域或资源回收有任一实测失败时，记录失败并保持生产入口关闭。36B 正式安装与桌面集成及第 39 项等待各自的正式证据与裁决。 [G1 判据与恢复条件](../.agent-pipeline/db-step-36b-g1-review-result.md#未验证)

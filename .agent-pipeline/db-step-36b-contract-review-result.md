# 36B Windows 正式 Agent 候选验收契约独立审查

**静态契约审查通过。正式候选准入仍阻断，G1 安装态各项未验证，Windows 生产 Agent 入口保持关闭。** 专项契约覆盖收尾评估和 G1 要求的准入输入、安装态观测和失败关闭判据。本轮核对当前工作区文档、相关打包配置和桌面调用点，仅新增本报告，未构建、测试、安装或启动应用。 [收尾评估](db-step-36b-closeout-assessment.md#L31) · [专项契约](../docs/database-agent-windows-candidate-acceptance.md) · [G1 独立复核](db-step-36b-g1-review-result.md#L33)

## 阻断项

1. **正式候选和桌面接线缺证。** 正式配置与发布工作流尚未纳入 Agent helper，现有候选覆盖与 NSIS 夹具仅支持候选路径。留存 0.1.1 安装器缺候选构建关联及内层载荷清单。恢复验收须提供关联到同一次正式构建的候选提交、构建记录、NSIS 包与摘要、包内 helper 清单，以及从正式桌面入口解析、受限启动、绑定 IPC 和退出回收的调用链。 [专项契约](../docs/database-agent-windows-candidate-acceptance.md#L9) · [G1 独立复核](db-step-36b-g1-review-result.md#L5) · [Windows-2 独立复验](db-step-36b-windows-2-review-rework-1-result.md#L44)
2. **最低支持环境与正式安装态证据缺失。** Windows 11 24H2 x64 为首轮预选环境，最低支持 build 待声明。缺匹配镜像或任一关键观测时，该项须记录为未验证。正式安装与桌面集成以及第 39 项继续等待各自的实测和裁决。 [专项契约](../docs/database-agent-windows-candidate-acceptance.md#L18) · [G1 未验证项](db-step-36b-g1-review-result.md#L21) · [收尾评估](db-step-36b-closeout-assessment.md#L21)
3. **Windows 系统级网络隔离仍阻断生产放行。** 4B 返工的安装态观测来自实现方回执，独立返工复验覆盖判据与失败控制流。受限探针在每条 750 ms 预算内未建连，四个夹具端点零接受，原生拒绝码为 0/3。可归因到同一进程和流的系统拒绝证据仍缺。此项独立挂起，即使后续取得 G1 安装态证据也须单独裁决。 [4B 独立返工复验](db-step-36b-windows-4b-review-rework-1-result.md#L29) · [状态台账](state.json#L474)

## 覆盖核对

| 审查项 | 专项契约覆盖 |
| --- | --- |
| 候选、构建、NSIS、摘要和路径 | 完整提交 SHA、版本、CI 或构建记录、目标三元组、实际合并配置、同次构建的 NSIS、独立复算安装包 SHA-256、helper 包内及安装相对路径与摘要。 [准入输入](../docs/database-agent-windows-candidate-acceptance.md#L15) |
| 最低 Windows 环境 | 最低版本、版次、完整 build、系统与包架构、离线隔离镜像、NTFS、非提升账户、WebView2 版本与安装条件。 [镜像要求](../docs/database-agent-windows-candidate-acceptance.md#L18) |
| helper 身份与摘要 | 期望摘要信任源及更新规则、安装根和相对路径解析、ACL、启动前摘要、实际映像与已校验文件的绑定，以及适用的验签结果。 [可信来源](../docs/database-agent-windows-candidate-acceptance.md#L17) · [身份与完整性](../docs/database-agent-windows-candidate-acceptance.md#L26) |
| 受限身份、Job、IPC | 首线程恢复前核对 SID、零能力 AppContainer、Job 成员与防脱离。核对 RPC 对端绑定、句柄白名单、无关句柄负对照、并发继承和 EOF。 [受限启动与 IPC](../docs/database-agent-windows-candidate-acceptance.md#L27) |
| 退出、进程域、临时目录和 profile | 正常退出、主动停止、桌面退出、异常与超时、父先退、宿主崩溃、嵌套 Job。以 Job PID、句柄终态及实际目录、ACL 和 profile 注册状态证明回收。 [退出与清理](../docs/database-agent-windows-candidate-acceptance.md#L29) |
| 失败关闭和证据边界 | helper 路径、架构、摘要或隔离条件异常时拒绝启动并回收挂起进程，禁止普通权限回退。IPC 身份不符或回收无法确认时停用相关能力。历史探针与专用 NSIS 夹具仅作合成基线，正式 G1 逐项待证。 [既有证据](../docs/database-agent-windows-candidate-acceptance.md#L5) · [失败关闭与记录](../docs/database-agent-windows-candidate-acceptance.md#L32) |

## 非阻断项

- 通用验收清单只列数据库通用回归和 Windows 打包启动。增加一条指向专项契约的链接，可让从通用清单进入的验收者找到 G1 门槛。专项契约已有完整条目。 [通用清单](review-checklist.md#L17) · [专项契约](../docs/database-agent-windows-candidate-acceptance.md#L11)
- 将目录持锁时拒绝再次启动、解锁后复核清理才恢复，以及 Agent 超时和异常退出分别留证写入场景判据。当前已要求覆盖持锁与重启恢复，且回收无法确认时停用能力。 [专项契约](../docs/database-agent-windows-candidate-acceptance.md#L29) · [G1 实施报告恢复条件](db-step-36b-g1-implementation-result.md#L36)

已参考 `check` 技能。

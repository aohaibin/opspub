# 第 36B 宿主契约首次返工独立静态复验

**结论：建议通过本次契约返工，进入隔离合成开发，生产入口继续禁用。**

本轮只复验首次返工中 A/B 边界、C/D 配置与凭据代次，以及同一 `credentials_ref` 轮换和驱动准入竞态要求。没有重做已完成步骤，没有构建、运行测试、启动 Agent、访问真实凭据库、数据库或网络资源。第 08 项保持挂起。

## 范围与依据

- `.agent-pipeline/review-checklist.md` 数据库与中间件段。
- `.agent-pipeline/db-step-36b-host-contract-review.md` 首轮独立静态评审。
- `.agent-pipeline/db-step-36b-host-contract-result.md` 首次返工候选契约。
- `.agent-pipeline/db-step-36b-assessment-result.md`、`.agent-pipeline/db-step-36b-windows-review-result.md` 及状态台账。
- `src-tauri/src/services/database_agent.rs`、`src-tauri/src/services/database_agent/transport.rs`、`src-tauri/src/services/database_connection_ref.rs`、`src-tauri/src/services/database_connection.rs`、`src-tauri/src/services/resource_connection.rs`。

## 复验结果

### A 仅承担纯授权策略

**返工契约已关闭原边界歧义。** 候选明确 A 接收主体、策略、连接快照、能力、结构化动作/目标、分页和预算，输出冻结范围或固定拒绝。允许结果只供 B 绑定会话后构造可信授权。A 的最低门槛还明确要求零可信授权构造、零引用签发、零凭据读取和零驱动调用。[候选契约第 1 节](db-step-36b-host-contract-result.md#宿主请求契约)。

**源码仍未提供 A 的实现入口。** 现有引用管理器的 `TrustedAuthorization::new` 和 `ConnectionRefManager::issue` 属于独立引用组件，不能据此证明 A 已接入纯策略服务。该缺口在本轮属于未验证的后续合成开发内容，不把引用组件误算为 A 已完成。

### B 先绑定请求和会话后签发

**返工契约已明确正确顺序。** B 必须预分配宿主 `RequestId`，绑定已就绪的会话代次、实际进程和管道，确认会话有效后再构造 `TrustedAuthorization`、签发引用和构造线协议请求，传输层沿用同一 ID。重启产生新会话 ID，签发 TTL 不超过 30 秒。[候选契约第 3 节](db-step-36b-host-contract-result.md#宿主请求契约)

**当前源码仍暴露接线缺口。** `DatabaseAgent::execute` 在获得请求槽后调用 `new_request(call)`，而 `transport::new_request` 自行生成 UUID。当前 `Session` 没有宿主会话 ID 或代次，未见把同一预分配 ID 传入引用签发和线协议构造的调用链。[database_agent.rs:200-264](../src-tauri/src/services/database_agent.rs#L200) [transport.rs:25-28](../src-tauri/src/services/database_agent/transport.rs#L25) [database_connection_ref.rs:134-163](../src-tauri/src/services/database_connection_ref.rs#L134)

这不再是返工契约文字的阻断，但在 B 接线合成验证完成前，属于生产接入阻断。

### C/D 分开核对配置代次与凭据代次

**返工契约已补齐分离要求。** 配置代次覆盖连接配置冻结快照，凭据代次由凭据来源独立提供。两者分别由 C 在驱动准入前复核，删除、重建和轮换均使旧代次失效。[候选契约“配置代次与凭据代次”](db-step-36b-host-contract-result.md#配置代次与凭据代次)

**同一引用轮换已明确为必须覆盖的反例。** 候选明确凭据轮换即使 `credentials_ref` 保持不变也必须使旧代次失效，凭据代次不能从凭据内容派生，也不得写入线协议。该要求直接关闭首轮“引用相等不等于秘密未轮换”的语义漏洞。

**现有数据库连接代码尚未满足该契约。** `get_password` 在写锁内只重新查询并比较 `credentials_ref`，随后读取 keyring 条目，没有独立配置代次、凭据代次或同引用变更令牌。[database_connection.rs:1138-1155](../src-tauri/src/services/database_connection.rs#L1138)

### 同引用轮换与驱动准入竞态

**返工契约给出了可检验的并发顺序。** C/D 要求把代次变更、关闭接单和驱动准入置于同一宿主同步边界。消费前失效、消费后读取前轮换、读取后准入前轮换都必须在代次不符时保持零驱动调用并释放材料。驱动已准入时，必须先登记在途和取消句柄，随后撤销受影响引用/游标、取消驱动并丢弃迟到结果。[候选契约“C 与 D 的并发交接”](db-step-36b-host-contract-result.md#配置代次与凭据代次) [C/D 批次门槛](db-step-36b-host-contract-result.md#开发批次依赖与测试门槛)

**当前源码没有该原子交接实现。** 引用管理器只在一把锁内校验并移除待用引用，不保存配置代次、凭据代次、在途驱动或取消句柄。`cancel` 和 `revoke_session` 只处理待用引用，不能证明已消费任务的驱动已停止。[database_connection_ref.rs:266-344](../src-tauri/src/services/database_connection_ref.rs#L266) [database_connection_ref.rs:347-425](../src-tauri/src/services/database_connection_ref.rs#L347)

因此同引用轮换、三种准入竞态和“准入后撤销”均为未验证，并构成生产入口的阻断条件。

## 阻断项

以下阻断针对生产接入或把候选宣称为已完成宿主闭环，不针对本次契约文字进入隔离合成开发：

1. B 的预分配请求 ID、会话代次、实际进程/管道绑定尚未接入 `DatabaseAgent` 的执行路径，当前线协议仍自行生成请求 ID。
2. C/D 的配置代次和独立凭据代次尚未在源码中存在，现有凭据复核只比较 `credentials_ref`，无法证明同一引用背后的秘密轮换已失效。
3. 驱动准入与代次变更、在途登记、取消句柄和迟到结果丢弃尚未形成原子交接，不能证明准入前零驱动调用或准入后撤销已停止驱动。

## 非阻断项

- A 的纯策略、结构化动作/目标、分页和固定拒绝边界已清楚，可在不触碰第 08 项、真实凭据和真实驱动的前提下独立进入合成开发。
- 宿主持有凭据、Agent 只获得短期一次性 `connection_ref` 的安全方向保持一致。该方向仍需后续接线和平台验证证明。
- 36A 已有引用的一次消费、会话撤销、TTL 和请求 ID 绑定机制可作为 B 的组件基础，但不等于完成 B 的宿主调用链。
- Windows 合成隔离沿用既有独立验收结论，不在本轮重做，也不扩大为生产隔离或真实凭据验收。

## 未验证

- A/B 的实际合成接线、统一 `RequestId` 的审计关联、会话代次与实际进程/管道绑定。
- 配置代次来源、凭据代次来源、同一 `credentials_ref` 轮换检测，以及消费前、读取前、准入前三类竞态。
- 已准入驱动的取消确认、游标/引用失效、迟到结果丢弃和单一终态。
- 审计首写/终写失败关闭、恢复和不重放。
- 生产 Windows Credential Manager、真实数据库/驱动、网络、安装更新、Linux/macOS 平台边界。

## 建议裁决

建议接受本次首次返工对 A/B 与 C/D 契约边界的修订，允许 A 纯策略和隔离审计模型进入合成开发，B、C、D 按依赖顺序推进。建议否决任何把当前 `credentials_ref` 相等当作凭据未轮换证明，或在未统一预分配请求 ID、会话代次和驱动准入同步边界前开启生产入口的方案。第 08 项继续挂起，生产入口继续禁用。

本轮只新增本报告，未修改候选源码、未构建、未运行测试、未暂存、未提交。

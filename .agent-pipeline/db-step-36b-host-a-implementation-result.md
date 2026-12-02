# 36B-Host-A 实施结论

**未完成，停止于首批定向测试通过。** 用户要求收束并复核候选范围。独立验收待进行，建议暂缓接受当前候选。

## 工作树改动

- `src-tauri/src/services/database_agent/host_policy.rs` 新增宿主纯策略候选。使用合成主体、策略、连接及能力快照和注入的单调时钟，校验五种只读动作、目标、有效期、预算及分页。输出冻结范围或固定拒绝。续页需要内部已验证的游标上下文。
- `src-tauri/src/services/database_agent/host_policy/tests.rs` 新增 9 个合成用例，已运行其中 4 个。
- `src-tauri/src/services/database_agent.rs` 增加内部模块声明，供 crate 编译和测试。
- `src-tauri/src/services/database_connection_ref.rs` 调整目标校验的可见性，复用命名空间和对象的成员判断，增加按动作和目标收窄授权范围的逻辑。该改动触及已完成的 36A 模块，是本轮主动做出的实现选择，范围待裁决。
- `src-tauri/src/services/database_connection.rs`、`src-tauri/src/services/resource_connection.rs` 和 `src-tauri/src/database/mod.rs` 的修改已出现在本轮开始时的 `git status -s` 中。本轮未编辑这些文件，第 08 项继续挂起。

## 已执行验证

以下命令从仓库根目录执行。Cargo 使用离线模式和既有临时编译缓存 `CARGO_TARGET_DIR=$env:TEMP\opspub-db36a-target`。

| 命令 | 退出码 | 实测结果 |
| --- | ---: | --- |
| `rustfmt --edition 2021 --config skip_children=true src-tauri/src/services/database_agent/host_policy.rs src-tauri/src/services/database_agent/host_policy/tests.rs` | 0 | 格式化两份新 Rust 源码。 |
| `rustfmt --edition 2021 --config skip_children=true --check src-tauri/src/services/database_agent.rs src-tauri/src/services/database_connection_ref.rs src-tauri/src/services/database_agent/host_policy.rs src-tauri/src/services/database_agent/host_policy/tests.rs` | 0 | 四份候选 Rust 源码通过格式检查。 |
| `git diff --check` | 0 | 已跟踪文件无空白错误，Git 提示 LF/CRLF 转换。 |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib services::database_agent::host_policy::tests::policy_ -- --test-threads=1` | 0 | Rust 库测试目标完成编译，4 通过、0 失败、253 过滤。覆盖五动作的允许和范围冻结、主体与连接错配、快照代次错配、权限与能力缺失、授权有效期和预算。已有 `AlertRule` 未使用警告。 |

## 未验证与范围裁决

- `target_` 和 `page_` 的 5 个定向用例已随库测试目标编译，尚未运行。动作与目标形状、字面标识符、对象越权、分页上下限及跨主体、快照和授权范围的续页拒绝仍待实测。独立 `cargo check` 与 36A 兼容性也未验证。
- 候选以连接 ID 和两个独立代次定位宿主冻结快照。代次的权威来源、游标的实际签发与会话撤销、实际数据投影及驱动准入均未验证。本轮测试只使用合成输入，未启动应用或 Agent，未构造 `TrustedAuthorization`、签发引用、访问网络或使用真实资料。
- 若独立验收将纯策略的文件边界定为独立模块，建议把范围收窄逻辑保留在新模块，并让 36A 接口变更单独裁决。当前源码保留在工作树，未暂存、提交或推送。

参考技能为 `architecture-design`、`security-permissions`、`rust-fundamentals` 和 `test-development`。

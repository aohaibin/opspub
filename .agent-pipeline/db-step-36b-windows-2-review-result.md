# 36B-Windows-2 独立验收报告

**结论：建议否决本批协议验收，暂不进入后续总控通过裁决。** 候选的默认配置隔离、Windows x64 构建、Tauri NSIS 安装路径及主要只读协议反例均有实测证据。独立复现发现 helper 在协商完成后仍接受重复协商并可返回成功，违反共享协议对协商结果固定到会话的约定，且现有测试没有覆盖该反例。

## 复核范围

依据 `.agent-pipeline/review-checklist.md` 数据库与中间件段、`.agent-pipeline/db-step-36b-windows-2-implementation-result.md` 及 `.agent-pipeline/db-step-36b-windows-2-implementation.json`，仅复核报告列出的 helper、构建脚本、Tauri 覆盖配置、验证脚本和其声明的 NSIS 证据。未修改业务代码、暂存或提交；没有读取真实 keyring、用户凭据、真实数据库、网络或生产服务器。项目任务工具不可用，按记录和本次验证均未启动项目服务或 OpsPub 桌面。

## 实际检查与证据

| 检查项 | 实际命令或证据 | 结果 |
| --- | --- | --- |
| 候选协议测试 | `python -W error::ResourceWarning src-tauri/db-agent-candidate/verify.py` | 7 项通过。覆盖握手、版本不兼容终止、能力为空、五类只读调用拒绝、引用重放、敏感字段/路径/任意方法拒绝、超时预算/取消、argv 与帧大小/UTF-8/重复字段，以及默认和覆盖配置摘要关系。 |
| 重复协商反例 | 以合成 JSON-RPC 输入向构建出的 `opspub-db-agent-x86_64-pc-windows-msvc.exe` 连续发送两次 `agent.negotiate` | 退出码 0，连续两次均收到成功 `protocolVersion: 1`。违反 `src-tauri/src/database_agent_protocol.rs` 顶部“协商结果固定到会话”的协议约定。 |
| 离线依赖树 | `cargo tree --offline --locked --manifest-path src-tauri/db-agent-candidate/Cargo.toml --target x86_64-pc-windows-msvc` | 成功。直接依赖为 serde、serde_json、uuid，未链接桌面后端、keyring 或数据库驱动。 |
| Rust 格式 | `rustfmt --edition 2021 --config skip_children=true --check src-tauri/db-agent-candidate/src/main.rs` | 退出码 0。 |
| 默认 Rust 构建入口 | `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 退出码 0，耗时约 2 分 12 秒。仅有 `AlertRule` 和 `is_restart_nginx` 两项既有未使用警告。 |
| 前端默认构建入口 | `pnpm build` | 退出码 0。Vite 提示一个大于 500 kB 的 chunk，为非阻断构建警告。 |
| 默认打包配置 | `src-tauri/tauri.conf.json` 与 `.dev.json` | 默认配置 `mainBinaryName` 为 `OpsPub`，bundle active 为 true，未声明 `externalBin`。dev 覆盖同样无 `externalBin`。候选覆盖仅包含 `bundle.externalBin = ["target/db-agent-candidate/opspub-db-agent"]`。 |
| Tauri 打包清单 | `src-tauri/target/db-agent-candidate/nsis-verification/x86_64-pc-windows-msvc/release/nsis/x64/installer.nsi` | 实际 NSIS 脚本在 `$INSTDIR` 下将目标三元组 EXE 重命名为 `opspub-db-agent.exe`，卸载段删除同名文件。安装脚本里的源路径为本机绝对构建路径，未验证可移植性。 |
| NSIS 安装和安装态验证 | 对报告中的合成夹具安装包用 `/S /D=<TEMP 隔离目录>` 安装，随后对安装目录 EXE 执行 `verify.py` | 安装退出码 0。安装目录包含 helper、合成主程序和卸载器。安装态 7 项验证通过。使用 NSIS 卸载器后安装目录消失，卸载退出码 0。 |
| Helper 产物来源摘要 | 验证脚本暂存 EXE、Tauri 复制的 Cargo EXE，以及报告中安装态 EXE 摘要 | 暂存和 Cargo 输出实际均为 `41FF22A051EB2C3DE6EF11ABA976560C141FD570BEC1289488F3E8F092EE4D1C`；实现记录称安装态摘要相同。独立安装态验证脚本还比较安装 EXE 与暂存 EXE 摘要。 |

## 阻断项

- **重复协商违反协议状态约束。** `src-tauri/db-agent-candidate/src/main.rs` 的 `Session::respond` 在 `Call::Negotiate` 分支无论 `self.negotiated` 当前值都会再次执行协商并返回成功。独立反例确认此行为。应使已协商会话拒绝再次协商并结束会话，或按协议既定错误处理，并为重复协商增加测试。生产入口关闭降低了当前暴露面，但不消除候选协议不符合要求的问题。

## 非阻断项

- 候选没有真实数据库驱动，能力列表为空，五种只读动作均拒绝为 `operation_unsupported`。在候选定位下这是明确 fail-closed 行为，不应据此宣称数据库只读能力已可用。
- helper 在进程内消耗并记录最多 4096 个引用，同一引用重放或容量耗尽时均拒绝。实际宿主签发、到期、会话和操作绑定不属于此候选提供的隔离能力，不能由该集合替代。
- 当前候选调用不执行异步数据库工作，取消返回 `notPending`。运行中取消、超时中断和取消宽限期没有可验证的驱动操作，本次不将静态拒绝结果扩展解释为真实运行时取消已完成。
- 独立构建脚本固定 Windows x64 MSVC target、`--offline --locked`，复制目标后缀 sidecar 到 Tauri 预期路径。脚本没有额外验证构建产物存在或复制前后摘要，本次人工执行后由验证脚本和安装测试补足了产物核对。
- Tauri 覆盖通过显式 `--config` 提供，默认 `tauri.conf.json` 与 dev 配置不含 helper 外部二进制声明。默认 `pnpm build` 和默认 Rust `cargo check` 均通过，未观察到本批覆盖改变默认构建入口。

## 未验证

- 未执行生产 OpsPub 主程序的完整 Windows 发布构建、代码签名、升级、正式安装和正式卸载。已实测的是独立合成主程序和隔离标识符的 Tauri NSIS 夹具。
- 未验证不同 checkout 路径、CI runner 或干净工作区是否能复现 NSIS 脚本中的绝对 sidecar 源路径；报告内记录该路径只证明当前工作区打包成功。
- 未验证安装态沙箱/AppContainer 或 Job 限制、句柄白名单、崩溃回收、最低支持 Windows 版本、真实驱动边界与网络限制。
- 没有运行 `cargo test`。本次范围是候选 helper 与安装接线，`cargo check` 及候选 7 项运行时脚本已执行；数据库全量测试不作为本批验收实测。
- 数据库 Agent 生产入口是否在所有调用路径上关闭没有通过启动桌面或运行生产宿主验证。只读查看 `src-tauri/src/main.rs` 可见既有通用 MCP `--mcp-stdio` 入口，但它不是本批新增的数据库 helper 接线。该入口与数据库 Agent 的绑定关系未验证，不据此断言 MCP 已暴露数据库 Agent。

## 需决策

- 建议本批先按阻断项修复并重跑重复协商反例及 7 项候选测试，再由总控裁决。修复前不建议将 36B-Windows-2 标记通过。
- 默认构建/发布入口没有纳入 helper，只有显式候选覆盖会打入 helper。该发布接线是否按后续阶段纳入生产由总控另行决定，本报告不建议据此启用生产 Agent。

已参考技能：`check`、`bug-detective`、`tauri-packaging`、`security-permissions`、`json-serialization`、`test-development`、`git-workflow`。

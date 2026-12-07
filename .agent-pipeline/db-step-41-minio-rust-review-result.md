# 第 41 项 MinIO Rust 定向复测独立审查

## 结论

**通过，无阻断项。** 第 41 项报告记录的 Windows 本机 Rust 定向复测退出码为 0，14 项通过。对照当前实现、测试及第 25 项原验收缺口，游标上下文绑定、会话累计对象/页数上限和下载前置完整性检查均有 Rust 用例覆盖。50 页上限的运行时用例也证明即使空页或游标不断前进，浏览会话仍会有界终止；重复 continuation token 的专门分支仅有静态依据，未被现有用例实际命中。因此，此次复测足以补齐第 25 项此前缺少的返工后 Rust 动态验证证据。

本审查未运行构建或测试。第 41 项报告是本轮运行结果依据，审查另对当前源码和测试断言作了静态核对。

## 阻断

无。

## 非阻断

- **下载完整性失败与既有目标文件的组合没有直接断言。** `fake_download_is_bounded_and_never_replaces_files` 先成功创建目标文件，再验证拒绝覆盖及非 200 响应后原内容仍为 `object`。`download_checks_independent_length_etag_and_checksum_before_publish` 则在目标原先不存在时验证长度、ETag 和 SHA-256 失败，并确认目录没有残留文件。两组断言分别覆盖保留原文件和校验失败不发布，但没有直接测试“校验失败且目标已有旧内容”这一组合。Windows 暂存发布仅在写回调成功后改名，失败时由 `StagedFile::Drop` 清理暂存句柄；源码路径支持旧目标保持不变，因此不阻断本次 Rust 缺口关闭。后续可将完整性失败用例放到预置旧目标上，并直接断言旧字节未变。[下载测试](../src-tauri/src/services/database_connection/minio_browser.rs#L1134) · [校验测试](../src-tauri/src/services/database_connection/minio_browser.rs#L1171) · [Windows 暂存发布](../src-tauri/src/services/database_driver/windows_store.rs#L57)
- **缺少 ETag 与 SHA-256 时只能检测长度错误。** `DownloadExpectation` 要求 HEAD 提供长度，并在可用时绑定强 ETag、MD5 形 ETag 或完整对象 SHA-256；如果 HEAD/GET 均没有可用 ETag 或 checksum，长度相同但内容不同的 GET 正文仍会通过。该边界不影响本轮已覆盖的短读、超读、长度差异、ETag 和 checksum 校验，但代表服务端未提供内容校验元数据时不能保证识别同长度内容损坏。现有实现保留对不提供这些可选字段的 S3 兼容端点的支持。[校验期望与正文验证](../src-tauri/src/services/database_connection/minio_browser/download.rs#L30)
- **循环游标用例没有实际命中循环分支。** `empty_pages_and_token_cycles_cannot_bypass_page_budget` 先翻到 50 页预算，最后一页返回 `next_cursor = None` 并关闭会话。随后测试用 `cursor = None` 依次启动三个新会话，再返回 `a`、`b`、`a`，没有让同一会话的 `seen` 集合处理重复 token。`pagination.rs` 的实现仍在收到重复 continuation token 时设置 `truncated` 并关闭会话，静态路径没有发现反例；该测试应改为在预算耗尽前沿同一 cursor 传递 `a → b → a`，属于动态覆盖缺口，不阻断本轮已获得的 Rust 复测证据。[测试](../src-tauri/src/services/database_connection/minio_browser/pagination.rs#L286) · [重复 token 处理](../src-tauri/src/services/database_connection/minio_browser/pagination.rs#L135)
- **本轮仅动态验证 Windows 本机假 HTTP 和临时文件路径。** 真实 MinIO、SSH 隧道、原生保存对话框及 Linux/macOS 路径未实测。该限制与本次定向 Rust 缺口无关。[第 41 项复测记录](db-step-41-minio-rust-retest-result.md)

## 覆盖核对

- 游标会话绑定窗口 owner、连接 ID 与配置快照、Bucket、前缀和 limit；续页校验服务端生成的一次性 UUID，并拒绝过期、重放或并发游标。用例对不同 owner、连接、凭据引用、Bucket、前缀、limit 和代次逐项拒绝，并用 panic 闭包证明未进入上游 fetch。[会话实现](../src-tauri/src/services/database_connection/minio_browser/pagination.rs#L71) · [游标作用域测试](../src-tauri/src/services/database_connection/minio_browser/pagination.rs#L167)
- 每个会话最多 1,000 个对象、50 页。剩余对象预算会约束上游 `max-keys`；达到预算且仍有 continuation token 时关闭会话并返回 `truncated`。用例实际覆盖 1,000 个对象边界和空页持续翻页。循环 token 的实现有静态检查，但现有测试未真正命中重复 token 分支，见上面的非阻断漏测。[预算实现](../src-tauri/src/services/database_connection/minio_browser/pagination.rs#L13) · [预算测试](../src-tauri/src/services/database_connection/minio_browser/pagination.rs#L212)
- 下载在 GET 前执行 HEAD，GET 绑定可用强 ETag 和 `If-Match`，并检查 HEAD/GET 长度、ETag、可用 checksum、正文实际长度及可用的 MD5/SHA-256。失败发生在发布之前；测试覆盖校验成功、长度不符、短读、超读、ETag 不符、SHA-256 不符、无 Content-Length 的限额探测及既有目标拒绝覆盖。[下载入口](../src-tauri/src/services/database_connection/minio_browser.rs#L794) · [完整性测试](../src-tauri/src/services/database_connection/minio_browser.rs#L1171) · [限额测试](../src-tauri/src/services/database_connection/minio_browser.rs#L1246)
- 第 41 项执行记录为 `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib minio_browser --target-dir E:/huancun/codex/opspub/target` 退出码 0，14 项通过、0 项失败、452 项过滤。仅执行了定向测试，不能推断全量 Cargo 测试通过。

已参考技能：`check`、`bug-detective`、`test-development`。

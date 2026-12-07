# 第 41 项 MinIO Rust 定向复测

## 执行结果

| 命令 | 退出码 | 结果 |
| --- | --- | --- |
| `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib minio_browser --target-dir E:/huancun/codex/opspub/target` | 0 | 14 项通过，0 项失败，0 项忽略，452 项被过滤。构建报告 4 条未使用代码警告。 |
| `git diff --check -- scripts/test-minio-browser.mjs src-tauri/src/services/database_connection/minio_browser.rs src-tauri/src/services/database_connection/minio_browser/download.rs src-tauri/src/services/database_connection/minio_browser/pagination.rs src/pages/database/MinioBrowser.tsx` | 0 | 无输出。相同五个路径的 `git status --short` 也无输出，检查范围限于 MinIO 浏览器实现和专属测试。 |

首轮 Cargo 输出显示同样的 14 项通过，进程启动方式未读到 Cargo 退出码。使用同一命令复跑取得上表中的退出码和测试数量。两次运行均未报告 target 锁或磁盘空间不足。

定向用例覆盖游标作用域与代次绑定、对象与分页累计上限、分页游标循环、下载长度与 ETag 及 checksum 校验、下载失败时保留原文件。

## 环境与限制

- 2026-12-07，本地 Windows NT 10.0.26300，PowerShell 5.1，Cargo 1.96.0，rustc 1.96.0，`x86_64-pc-windows-msvc`。
- 复用了 `.cargo/config.toml` 指定的现有 E 盘 Cargo target。仅在测试进程环境中把 `TEMP`、`TMP` 和 `TMPDIR` 指到 E 盘独立临时目录。工具钩子拦截了清理该临时日志目录的操作，理由是 PowerShell 使用绝对路径删除。日志留在 `E:/huancun/codex/opspub/minio-retest-66b7fc54e6704db4a517b3a1fc4faa4d`。
- 测试使用本机回环模拟 HTTP 和临时文件。本次覆盖 Windows 上的 Rust 定向用例。真实 MinIO、远程 SSH、原生保存对话框及 Linux/macOS 仍未验证。
- 工作区写入限于本报告。代码、Cargo 配置及共享 target 的清理操作均不在本次变更范围内。未提交或推送。

已参考 `test-development` 和 `check` 技能。

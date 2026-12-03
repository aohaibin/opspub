# 36B-Windows-4A 第 1 轮返工回执

**建议关闭 P1 清理阻断，通过本批合成凭据验证，待独立复验。** 已用 6 个替身测试核对异常与补偿路径，并在原 NSIS 夹具上用一条新随机合成条目复跑。生产入口继续关闭。 [独立验收回执](db-step-36b-windows-4a-review-result.md)

## 第 1 批　清理责任

- 普通宿主确认精确目标不存在后，在 Cargo `target` 下排他创建并同步恢复记录。记录只有本轮随机目标、Generic 类型和会话持久级别。`CredWriteW` 成功后立即启用清理守卫，随后才允许对照和可失败的日志输出。Rust 栈展开时，守卫也会执行清理。 [清理守卫](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/cleanup.rs)
- 每次 `CredDeleteW` 后均在普通运行器内对同一目标独立调用 `CredReadW`，记录两个 Win32 结果。首次复读未确认 `1168` 时再执行一次同目标删除与复读，最多两次。确认 `1168` 后移除恢复记录。两次后仍未确认时返回错误，保留 `src-tauri/target/db-agent-windows-launcher/debug/examples/<本轮合成目标>.recovery.txt`。记录独立于日志管道与 NSIS 卸载目录。若保留记录，建议由同一普通登录会话依据记录核对精确目标和类型、完成删除并以 `1168` 确认后再清理记录。 [运行器和 Win32 调用](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/runner.rs)
- 返工改动为 `runner.rs`、新增 `cleanup.rs` 与 `cleanup_tests.rs`，以及本回执。无需数据迁移。 [替身测试](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/cleanup_tests.rs)

## 第 2 批　替身验证

定向测试退出 `0`，`6 passed`。以下故障均由替身触发，未访问 Windows 凭据库。测试断言创建前恢复记录已存在，核对删除和复读调用顺序、次数、错误码及恢复记录内容。 [替身测试日志](../src-tauri/target/db-agent-windows-launcher/4a-rework-1-substitutes.log)

| 注入 | 结果 |
| --- | --- |
| 创建后的输出和结果输出均返回 `BrokenPipe` | 删除 `0`，复读 `1168`，恢复记录移除，返回原输出错误 |
| 探针返回错误 | 删除 `0`，复读 `1168`，恢复记录移除，返回探针错误 |
| 首次删除失败 | 首次删除 `5`、复读 `0`，补偿删除 `0`、复读 `1168`，恢复记录移除 |
| 持续删除失败且结果输出失败 | 两次均删除 `5`、复读 `0`，返回清理错误并保留精确记录 |
| 删除成功但复读失败 | 首次删除 `0`、复读 `5`，补偿复读 `1168` 后移除恢复记录 |
| 观察阶段栈展开 | 守卫执行一次删除及复读，确认 `1168` 后移除恢复记录 |

## 第 3 批　安装态复跑与清理

2026-12-03（UTC+08:00）在 Windows 11 Home 26H2 x64 `26300.9818`、非提升普通会话和本机 NTFS 上执行，分支 `opspub`、HEAD `bcfb14d`。NSIS 包 SHA-256 为 `047139318183C96DD2D955BACA85C6534D84A47F01913E49B4F9598B4AA97986`，安装目录两种身份运行的同一探针 SHA-256 为 `AD8B879FCCA28E68326310336BD380AC43506CA1CF129FC5E34AA528BB28856F`。仅创建 `opspub-db36b4a-cred-1101c44d31344262bb0ddc4ee4f0ba16` 一条空 blob、会话持久型 Generic Credential，`CredWriteW=0`。本轮凭据调用均限定该精确目标。 [安装态日志](../src-tauri/target/db-agent-windows-launcher/4a-rework-1-validation.log)

| 验证 | PID | `TokenIsAppContainer` | `CredReadW` |
| --- | ---: | ---: | ---: |
| 普通宿主，创建前 | 32472 | `0` | `1168` |
| 普通宿主，创建后 | 28736 | `0` | `0` |
| 现有受限启动器 | 33912 | `1` | `5` |
| 普通宿主，受限探针退出后 | 39260 | `0` | `0` |
| 普通运行器，显式删除后 | 运行器内独立 API 调用 | — | `1168` |

首次 `CredDeleteW=0`，未触发第二次尝试。四个探针、运行器、安装器、卸载器与脚本退出码均为 `0`。日志记录受限启动器在恢复线程前通过令牌、Job 与映像核验，以及随后移除 AppContainer profile 目录与临时 ACL、工作目录、探针子目录和安装。事后按精确路径和 PID 检查，四个探针进程、恢复记录、临时根和固定卸载注册项均不存在。

以下命令均退出 `0`。Git 索引为空，返工前后既有受跟踪差异哈希均为 `ac5715001fbe6cb1b838a1a58a0c66349762f579`。未暂存、提交或推送。

```powershell
cargo test --locked --offline --manifest-path src-tauri/db-agent-candidate/windows-launcher/Cargo.toml --target-dir src-tauri/target/db-agent-windows-launcher --example installed_fixture credential_fixture::cleanup::tests -- --test-threads=1
cargo clippy --locked --offline --manifest-path src-tauri/db-agent-candidate/windows-launcher/Cargo.toml --target-dir src-tauri/target/db-agent-windows-launcher --all-targets -- -D warnings
powershell.exe -NoProfile -File .\scripts\verify-db-agent-installed-fixture.ps1 -CredentialIsolation
cargo fmt --manifest-path src-tauri/db-agent-candidate/windows-launcher/Cargo.toml -- --check
git diff --check
```

替身日志 SHA-256 为 `A62E192E0BE854154E2D18A384C8F2EEE4FC61A152CF0149CA9855C5A968C7E4`。安装态日志 SHA-256 为 `1975F792F985E35E831D61AAAF72592C754DF1FEFE45B9F43B48F42B079BC741`。

## 未验证

输出中断、探针故障、删除失败和栈展开的覆盖来自替身。未在真实 Win32 调用上注入故障，也未验证强制终止、断电和跨登录会话恢复。最低 Windows 版本、专用隔离账号、非空 blob、其他凭据类型与持久级别、网络及生产宿主超出本轮实测范围。既有 3B 验收沿用原裁决。

参考技能为 `bug-detective`、`test-development`、`rust-fundamentals` 和 `check`。

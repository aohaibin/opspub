# 36B-Windows-4A Windows 安装态合成凭据隔离实施回执

**建议通过本批合成凭据隔离验收，待独立复验。** 在非提升的 Windows 11 Home 26H2 x64 `26300.9818`、本机固定 NTFS 盘上，同一安装态探针对同一条随机命名的 Generic Credential 实测普通宿主读取成功，零能力 AppContainer 读取返回 `5`（`ERROR_ACCESS_DENIED`）。精确删除返回 `0`，普通宿主再读返回 `1168`（`ERROR_NOT_FOUND`）。本批仅裁决这一条目的原生 Win32 读取边界。 [任务书](db-step-36b-windows-4a-implementation.json) · [原始验证日志](../src-tauri/target/db-agent-windows-launcher/4a-validation-1.log)

## 第 1 批　基线与夹具

2026-12-03（UTC+08:00），分支 `opspub`，HEAD `bcfb14d`。沿用 `2cf5870` 的 NSIS 安装与清理脚本，以及已验收的受限启动器。使用 Windows PowerShell `5.1.26100.9818` 和 Rust/Cargo `1.96.0`，目标为 `x86_64-pc-windows-msvc`。安装器、原包 helper 和本地编译探针的 SHA-256 均在执行前核对。探针位于本轮 NSIS 安装目录下的新子目录，两种身份运行同一个物理文件。安装包内的惰性主程序和原 helper 仅参与产物核对。 [Host-G 第 5 批](db-step-36b-host-g-implementation-result.md#后续独立验收批次) · [3B 实施](db-step-36b-windows-3b-implementation-result.md) · [3B 独立复验](db-step-36b-windows-3b-review-result.md) · [数据库验收清单](review-checklist.md#数据库与中间件扩展通用验收)

| 实际复算对象 | SHA-256 |
| --- | --- |
| 已验收 NSIS 包和本次执行副本 | `047139318183C96DD2D955BACA85C6534D84A47F01913E49B4F9598B4AA97986` |
| NSIS 生成脚本 | `DC0D14F0114534D58C4C0FE03A03AFEEC7332164EFAAA4856856CD8C87764AC9` |
| 既有暂存和安装态原 helper，执行前后 | `9A63F06101180ABC6132495C9EA1A7C792457A106D9189D17C97F3C758B1DA80` |
| 本地编译和本轮安装目录探针副本 | `AD8B879FCCA28E68326310336BD380AC43506CA1CF129FC5E34AA528BB28856F` |
| 4A 原始日志 | `DAD29FF297E7E1389607B9756B52D797A2674D98E0872EECB63F949590E04602` |

## 第 2 批　对照与读取结果

测试进程从随机 UUIDv4 工作目录派生唯一目标 `opspub-db36b4a-cred-4c8d1dbb953f433c9fbed82f546f77b3`。在普通宿主确认目标为 `1168` 后，用 `CredWriteW` 创建 `CRED_PERSIST_SESSION` 的空 blob 条目。选用当前会话和零字节 blob 验证条目访问结果，探针直接释放 `CredReadW` 返回的结构，输出限于令牌标志与 API 状态。全部凭据调用使用该精确目标和 `CRED_TYPE_GENERIC`。本轮未枚举凭据、接触真实条目或尝试绕过隔离。

| 顺序 | PID | `TokenIsAppContainer` | `CredReadW` 结果 | 进程退出码 |
| --- | ---: | ---: | --- | ---: |
| 普通宿主，创建前 | 36800 | `0` | `1168` `ERROR_NOT_FOUND` | `0` |
| 普通宿主，创建后 | 20492 | `0` | `0` 成功 | `0` |
| 现有受限启动器 | 15324 | `1` | `5` `ERROR_ACCESS_DENIED` | `0` |
| 普通宿主，受限探针退出后 | 30248 | `0` | `0` 成功 | `0` |
| 普通宿主，精确删除后 | 6052 | `0` | `1168` `ERROR_NOT_FOUND` | `0` |

运行器确认自身 `TokenElevation=0`。现有启动器在恢复受限子进程前强制核验同一用户 SID、预期 AppContainer SID、零能力、单进程 Job 和已加载映像身份。探针独立读出 `TokenIsAppContainer=1`。临时 AppContainer SID 在五个夹具路径上获读取和执行权限。探针退出码 `0` 表示取得有效观测，访问结果以 Win32 列为准。 [受限启动器](../src-tauri/db-agent-candidate/windows-launcher/src/lib.rs) · [身份校验](../src-tauri/db-agent-candidate/windows-launcher/src/identity.rs)

## 第 3 批　清理与复跑命令

- `CredDeleteW` 对该精确目标返回 `0`。同一普通探针的删除后对照返回 `1168`。夹具核对本轮 profile 目录、AppContainer ACL、工作目录和探针安装子目录已清除。
- NSIS 安装器和卸载器、测试构建与运行器、外层 PowerShell 均退出 `0`。原有夹具注册表状态通过脚本复核，卸载注册项、快捷方式、安装目录和临时根目录均无残留。事后用日志中的五个精确 PID 调用 `Get-Process -Id`，均不存在，并再次核对临时根和夹具卸载键不存在。
- 格式检查、定向 Clippy、PowerShell 语法检查和 `git diff --check` 均退出 `0`。本批六个测试源文件的编码均为 UTF-8 无 BOM。排除本批路径后，既有工作树差异哈希始终为 `0a988e77583d97e8b752a5f557ed0522a2c076fe`。Git 索引为空，HEAD 为 `bcfb14d`，未暂存、提交或推送。

在仓库根目录运行以下命令。脚本内部离线构建两个 examples，并静默安装、执行和卸载已验收夹具。

```powershell
powershell.exe -NoProfile -File .\scripts\verify-db-agent-installed-fixture.ps1 -CredentialIsolation
cargo fmt --manifest-path src-tauri/db-agent-candidate/windows-launcher/Cargo.toml -- --check
cargo clippy --locked --offline --manifest-path src-tauri/db-agent-candidate/windows-launcher/Cargo.toml --target-dir src-tauri/target/db-agent-windows-launcher --example installed_fixture --example credential_read_probe -- -D warnings
git diff --check
git diff --cached --name-only
```

## 变更文件与兼容范围

- 安装态脚本新增显式 `-CredentialIsolation` 入口，现有 Rust example 根据选项分流到凭据验证。 [PowerShell 脚本](../scripts/verify-db-agent-installed-fixture.ps1) · [安装态 example](../src-tauri/db-agent-candidate/windows-launcher/examples/installed_fixture.rs)
- 独立探针只调用 `CredReadW`。测试运行器负责合成条目的创建、精确删除、普通与受限对照及资源回收。共享目标校验限定 UUIDv4 目录名。 [探针](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_read_probe.rs) · [测试运行器](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/runner.rs) · [目标校验](../src-tauri/db-agent-candidate/windows-launcher/examples/credential_fixture/target.rs)
- Win32 Credentials 功能仅在独立 launcher crate 的开发依赖启用。改动范围为测试夹具和本回执，无数据迁移。 [测试依赖](../src-tauri/db-agent-candidate/windows-launcher/Cargo.toml)

## 未验证与裁决边界

本轮覆盖单一非提升用户登录会话、单一系统版本和一个空 blob 的会话持久型 Generic Credential。专用隔离账号、最低支持版本、其他凭据类型和持久级别、非空 blob、凭据轮换及库缺失、锁定、损坏和超时均未验证。生产宿主、真实 keyring 接线、网络、升级、签名及 3B 已验的协议和生命周期不在本批。生产入口继续关闭。

参考技能为 `test-development`、`rust-fundamentals` 和 `check`。

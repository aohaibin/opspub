# 36B-Windows-3B Windows NSIS 安装态受限启动实测

**建议通过 36B-Windows-3B 的独立合成夹具验收。生产宿主接入仍待裁决。** 在 Windows 11 Home 26H2 x64 `26300.9818`、本地 NTFS、非提升身份下，从已安装的 Windows-2 NSIS 夹具位置成功运行受限 helper，完成普通协商、正常等待、等待超时后主动取消和显式关闭。最终复跑退出 0。工作树候选待独立复验，Git 索引为空。[任务单](db-step-36b-windows-3b-implementation.json) · [最终日志](../src-tauri/target/db-agent-windows-launcher/3b-validation-3.log)

## 产物来源和候选文件

2026-12-03（UTC+08:00）执行。分支 `opspub`，HEAD `0b31c60107f86016f654edb8f49e988904d5b677`。沿用 `48c0731` 验收的显式 NSIS 包和 `0b31c60` 验收的 Windows 启动器。选择复用已有包，构建来源沿用 Windows-2 的最终返工记录和独立复验记录。本次复制安装器到新的 `%TEMP%` 目录后再次校验，安装器使用 `/S /NS /D=...`，产品名为 `OpsPubDbAgentCandidate36B2Fixture`。根目录 `opspub-db36b3b-<GUID>` 下的实际安装位置为 `fixture app`，其中的 `opspub-db-agent.exe` 直接交给启动器。构建工具为 Rust/Cargo 1.96.0、`x86_64-pc-windows-msvc`、Windows PowerShell 5.1。项目任务系统接口在本会话不可用，本批运行对象均为独立夹具。[Windows-2 构建记录](db-step-36b-windows-2-rework-1-result.md) · [Windows-2 最终验收](db-step-36b-windows-2-review-rework-1-result.md) · [Windows-3A 最终验收](db-step-36b-windows-3a-review-result.md) · [G1 独立复核](db-step-36b-g1-review-result.md) · [通用验收清单](review-checklist.md)

| 实际复算对象 | SHA-256 |
| --- | --- |
| Windows-2 NSIS 包和运行用临时副本 | `047139318183C96DD2D955BACA85C6534D84A47F01913E49B4F9598B4AA97986` |
| 对应的生成脚本 `installer.nsi` | `DC0D14F0114534D58C4C0FE03A03AFEEC7332164EFAAA4856856CD8C87764AC9` |
| Windows-2 暂存 helper、安装态 helper 的运行前与运行后 | `9A63F06101180ABC6132495C9EA1A7C792457A106D9189D17C97F3C758B1DA80` |
| 已安装的惰性主程序 | `2FB372E3D6201F4941F3483BC6DC7F97DF6105F47C977A5BBC0553365B40EF9E` |
| 已安装的卸载器 | `F3DC2E03DC78AE002A236F15C57A67E35A8AA53D1B966F6B0D1C7A11D2EC65A2` |
| 本机离线构建的独立 `installed_fixture.exe` | `23B45D62713318FCF641C66A0DDDB851FDE2E0311101173154AAF5C6432AE677` |

- PowerShell 脚本校验固定产物、安装文件清单、ACL 和非提升会话，编译并运行受限启动夹具，最后卸载和检查残留。[verify-db-agent-installed-fixture.ps1](../scripts/verify-db-agent-installed-fixture.ps1)
- Rust example 通过已验收启动器公开接口启动同一个已安装 helper。它以单进程串行执行，每条消息使用独立合成 UUID，比较完整 JSON-RPC 回执。读取期限为 5 秒且单帧上限为 4 KiB，向合成 helper 串行写入固定小帧。启动器的单次进程等待上限为 10 秒。[installed_fixture.rs](../src-tauri/db-agent-candidate/windows-launcher/examples/installed_fixture.rs) · [已有启动器](../src-tauri/db-agent-candidate/windows-launcher/src/lib.rs)
- 本实施报告是第三个新增文件。记录以外的证据保留在 Git 忽略的 `src-tauri/target/db-agent-windows-launcher/`。`git diff --exit-code 0b31c60 --` 对既有启动器、候选 helper、主 Cargo 配置及锁文件、默认和 dev Tauri 配置、权限和桌面入口的受跟踪路径返回 0。第 08 项三份既有改动使用前后 SHA-256 核对一致。

## 最终运行观测

- PowerShell 验明临时根目录由当前用户所有且禁用 ACL 继承，目录仅含该用户的完全控制 ACE。安装目录和三个载荷文件继承同一用户的完全控制。每次运行额外授予对应 AppContainer SID 对根目录、安装目录、helper 的读取执行权限。工作目录对该 SID 仅授予继承式修改权限，并设置低完整性标签。夹具回读了 ACE 和完整性标签。卸载前复验已恢复当前用户专属 ACL。
- 独立执行体查询自身 `TokenElevation` 为 `0`。已验收启动器在每次恢复初始线程前成功执行其内置的 Job、令牌、映像核验。启动器据此要求受限进程的用户 SID 与启动器一致、AppContainer SID 匹配、能力数为 0、Job 含该进程且活动进程数和上限均为 1，并复核实际映像文件身份。夹具用通过该接口成功启动并完成协商作为运行证据，令牌与 Job 的内部字段来自原有启动器的强制校验。
- 三轮运行均验证额外的可继承管道写端未进入 helper。父侧关闭自己的写端后观察到 EOF，同一 helper 在专用管道上完成版本 1 协商并返回空能力列表，随后确认进程仍存活。每个回执均精确匹配请求 ID。

| 运行方式 | PID | 实测结果 |
| --- | ---: | --- |
| 关闭 stdin，调用 `wait()` | 8680 | 进程正常退出，退出码 `0`，进程句柄已发出退出信号，stdout、stderr 均到达 EOF。 |
| 保持 stdin 开放，先 `wait()`，再 `cancel()` | 27636 | `agent.cancel` 对合成未挂起请求回复 `notPending`，首次等待到达超时，主动终止 Job 后进程退出码为 `0x000004c7`，两个输出流到达 EOF。 |
| 保持 stdin 开放，调用 `close()` | 46292 | 显式关闭 Job 后进程句柄发出退出信号，两个输出流到达 EOF。本次进程退出码为 `0`。 |

三次运行均确认 profile 目录在启动前存在，完成后消失，对应工作目录已删除。静默卸载退出 0，安装目录和 HKCU 卸载项消失。夹具历史产品键的默认值恢复到原路径，快捷方式和临时根目录均不存在。事后以三轮日志中的 9 个 PID 查询，现存进程数为 0。三轮临时根目录均已从磁盘移除。

## 复跑命令及退出码

从仓库根目录执行。首次运行中三种生命周期均通过，安装器、执行体和卸载器均退出 0，外层脚本退出 1。失败原因是以 PowerShell 注册表提供程序返回的只读句柄恢复隔离夹具的预存产品值。已使用限定到该产品键的可写句柄恢复原值，核对并删除了剩余的安装器临时副本和空目录。脚本随后改为以可写句柄恢复产品值，并在独立的 `finally` 分支执行临时目录清理。第二轮与最终轮均退出 0。[首轮日志](../src-tauri/target/db-agent-windows-launcher/3b-validation-1.log) · [第二轮日志](../src-tauri/target/db-agent-windows-launcher/3b-validation-2.log)

```powershell
powershell -NoProfile -File .\scripts\verify-db-agent-installed-fixture.ps1
cargo fmt --manifest-path src-tauri/db-agent-candidate/windows-launcher/Cargo.toml -- --check
cargo clippy --locked --offline --manifest-path src-tauri/db-agent-candidate/windows-launcher/Cargo.toml --target-dir src-tauri/target/db-agent-windows-launcher --example installed_fixture -- -D warnings
git diff --check
git diff --cached --name-only
```

最终脚本内的 `cargo build --quiet --locked --offline --manifest-path $manifest --target-dir $targetDir --example installed_fixture`、`Start-Process -FilePath $packageCopy -ArgumentList "/S /NS /D=$install" -WindowStyle Hidden -PassThru -Wait`、`& $runner $id`、`Start-Process -FilePath $uninstaller -ArgumentList '/S' -WindowStyle Hidden -PassThru -Wait` 均退出 0。格式检查、Clippy 和 Git 差异检查均退出 0。Git 差异检查仅提示既有修改文件的行尾转换。

## 未验证和裁决

- 最低支持版本镜像、生产宿主并发创建进程、嵌套 Job、父进程异常退出与重启恢复、桌面退出、生产安装 ACL 与受信摘要更新规则、签名和 updater 本批均未验证。Windows-2 产物的干净环境重构建本批未做。
- 本批证据覆盖合成 helper 的已有协议与单进程 Job。真实服务、真实数据、凭据、驱动、网络和审计属于后续生产验收。建议仅裁决独立合成夹具通过，生产入口继续等待对应环境和独立实测证据。[G1 恢复条件](db-step-36b-g1-review-result.md#恢复条件)

参考技能为 `tauri-packaging`、`rust-fundamentals`、`test-development` 和 `check`。

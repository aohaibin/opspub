# OpsPub 36B-Windows-2 第 1 轮返工独立复验

**建议通过本轮候选验收，关闭“已协商会话接受重复协商”阻断。** 旧包安装态复现了原问题。新暂存 EXE 和新包安装态的同版本、异版本重协商均返回带本次请求 ID 的 `-32600`，随后主动退出。首次版本不兼容仍返回带请求 ID 的 `-32001` 并主动退出。

复验时间为 2026-12-03 08:54（UTC+08:00），分支为 `opspub`，基线 HEAD 为 `7b20c56`。按数据库扩展任务台账和流水线记录定位本批次，已读数据库验收清单、前轮审查和本轮返工记录。项目任务启动接口在本会话不可用，本次执行对象为独立 helper 和惰性 NSIS 夹具，OpsPub 桌面与服务未启动。请求 ID 和参数均为合成资料。[数据库扩展台账](../docs/tasks/active/task-20261201-database-middleware-expansion.md) · [流水线状态](state.json) · [验收清单](review-checklist.md) · [前轮审查](db-step-36b-windows-2-review-result.md) · [返工记录](db-step-36b-windows-2-rework-1-result.md)

## 第一批 · 协议独立实测

用独立 Python 探针直接和 helper 的 stdin/stdout 交换 JSON-RPC 帧。每条请求使用独立合成 UUID。先把整组请求写入管道并精确比较输出 JSON 对象及顺序，再在新 EXE 上保持父进程的 stdin 打开，等待子进程自行退出并读到 stdout EOF。三个预期终止的序列均预先排入后续请求，避免把父进程关闭 stdin 导致的退出作为握手终止证据。首次 `[2]` 不兼容之后也排入了一个可兼容的 `[1]` 握手。

| 合成请求序列 | 旧包安装态 | 新暂存 EXE 与新包安装态 |
| --- | --- | --- |
| 首次 `[1]` → 能力发现 | 返回 `protocolVersion: 1` 及空能力列表 | 返回相同结果，两条响应均匹配请求 ID |
| 首次 `[1]` → 重复 `[1]` → 能力发现 → `[1]` | 第二次协商成功，后续两条请求也有响应，共四条 | 首次成功，第二条返回 `-32600 Invalid Request` 并携带重复请求 ID。共两条响应，随后 EOF |
| 首次 `[1]` → 重复 `[2]` → 能力发现 → `[1]` | 第二条返回 `-32001`，共两条响应 | 第二条返回 `-32600 Invalid Request` 并携带重复请求 ID。共两条响应，随后 EOF |
| 首次 `[2]` → 能力发现 → `[1]` | 一条 `-32001 Incompatible protocol version`，ID 匹配 | 一条相同错误，ID 匹配，随后 EOF |

全部序列的 helper 退出码为 0，stderr 为空。对新暂存和新安装态分别验证了三种终止序列在父端 stdin 尚未关闭时主动退出。样例 UUID 的最后一段分别为首个兼容握手 `000000000011`、同版本重协商 `000000000024`、异版本或首次不兼容请求 `000000000034`、后续能力发现 `00000000005b` 和后续握手 `0000000000c8`。

候选自带测试仅复跑两项相关用例，退出码 0。Rust 格式检查退出码 0。独立探针经 PowerShell 将脚本送入 `python -B -W error::ResourceWarning - $helper $label`，其中 `$label` 对应旧版或新版断言。

```powershell
$sidecar = 'src-tauri/target/db-agent-candidate/opspub-db-agent-x86_64-pc-windows-msvc.exe'
python -B -W error::ResourceWarning src-tauri/db-agent-candidate/verify.py $sidecar CandidateTests.test_repeat_negotiation_ends_session CandidateTests.test_incompatible_version_ends_session
rustfmt --edition 2021 --config skip_children=true --check src-tauri/db-agent-candidate/src/main.rs
```

从源码看，已建立会话由 `Session::negotiate` 先检查协商状态。失败响应携带当前请求 ID，经 `send` 刷出后以 `ControlFlow::Break` 结束 stdio 循环。共享协议要求协商结果固定到会话，且允许带 ID 的 `InvalidRequest`，本轮用 `-32600` 表示当前会话状态拒绝重复请求。默认和 dev Tauri 配置中均无 `externalBin`，该 helper 仅由候选覆盖声明。[候选实现](../src-tauri/db-agent-candidate/src/main.rs#L133) · [回归用例](../src-tauri/db-agent-candidate/verify.py#L79) · [共享协议](../src-tauri/src/database_agent_protocol.rs) · [候选覆盖](../src-tauri/tauri.conf.db-agent-candidate.json)

## 第二批 · 新旧产物及独立安装态

证据根目录为 `src-tauri/target/db-agent-candidate/`。旧、新包分别取自 `nsis-verification/` 与 `nsis-verification-rework-1/`，两者安装器相对路径均为 `x86_64-pc-windows-msvc/release/bundle/nsis/OpsPubDbAgentCandidate36B2Fixture_0.1.1_x64-setup.exe`。安装前使用 `Get-FileHash -Algorithm SHA256` 核对包摘要。两包各自静默安装到独立的 `%TEMP%/opspub-db36b2-review-<版本>-<GUID>`，并从该目录直接执行 helper 完成第一批的协议探针。

| 独立取得的证据 | SHA-256 |
| --- | --- |
| 旧 NSIS 包 | `735E6D696E0D2414CFB2077E2FD26F8400AC74C21975BBE08653846F45F36986` |
| 旧安装态 helper | `41FF22A051EB2C3DE6EF11ABA976560C141FD570BEC1289488F3E8F092EE4D1C` |
| 新 NSIS 包 | `047139318183C96DD2D955BACA85C6534D84A47F01913E49B4F9598B4AA97986` |
| 新 Cargo 输出、新暂存 EXE、新安装态 helper | `9A63F06101180ABC6132495C9EA1A7C792457A106D9189D17C97F3C758B1DA80` |
| 旧生成脚本 `installer.nsi` | `752F51FD8AEDE47B45586C56546BFD30099F72917A7CDC833C885395C8955A30` |
| 新生成脚本 `installer.nsi` | `DC0D14F0114534D58C4C0FE03A03AFEEC7332164EFAAA4856856CD8C87764AC9` |
| 两包各自的夹具主程序构建输出及安装副本 | `2FB372E3D6201F4941F3483BC6DC7F97DF6105F47C977A5BBC0553365B40EF9E` |

两个生成脚本经 `git diff --no-index` 比较，差异只有夹具主程序和中文语言文件的源目录。新脚本第 608 行设置输出到 `$INSTDIR`，第 622 行将 sidecar 安装为 `opspub-db-agent.exe`，第 741 行在卸载时删除该文件。两包安装退出码均为 0，安装目录均仅含 helper、惰性主程序和卸载器，HKCU 卸载项中的路径与隔离目录匹配。两包卸载退出码均为 0，隔离目录及 HKCU 卸载项均已移除。

```powershell
Start-Process -FilePath $package -ArgumentList "/S /NS /D=$install" -WindowStyle Hidden -Wait -PassThru
Start-Process -FilePath $uninstaller -ArgumentList '/S' -WindowStyle Hidden -Wait -PassThru
```

## 阻断项

本轮复验范围内无剩余阻断。原阻断在已核验摘要的旧、新安装态产物上完成对照复验。

## 非阻断项

- 两版静默卸载都保留夹具产品键 `HKCU\Software\opsentr\OpsPubDbAgentCandidate36B2Fixture` 的默认安装位置值。两版生成脚本均将删除该键放在删除应用数据的条件分支内。本次卸载清除了安装目录和 Windows 卸载项，复验后已恢复该夹具值至复验前的路径。该旧路径当前不存在。
- 正常握手后的能力发现仍实测为空列表。本批验收对象是 Windows helper 候选与显式打包接线。

## 未验证

- 正式 OpsPub 发布包、签名、升级、生产桌面与宿主调用、受限身份下运行、真实数据库驱动及网络行为。
- 干净 runner 上重新构建和打包的可重复性。本次核验并运行已有产物，未重新打包，也未重复执行上一轮的全量候选验证、前端或桌面构建。
- 本轮覆盖的是可解码的协商请求。畸形协商帧及其会话处理未复验。

## 需决策

建议总控将 `36B-Windows-2` 第 1 轮返工裁决为通过，并关闭原协议阻断。正式包纳入 helper 和启用生产 Agent 的裁决仍由后续安装与桌面集成阶段依据实测作出。

参考技能为 `task-tracker`、`check`、`test-development` 和 `tauri-packaging`。

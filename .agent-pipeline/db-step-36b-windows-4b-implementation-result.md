# 36B-Windows-4B 实现回执

**裁决建议：暂不通过 4B 的网络隔离验收，保持 Windows Agent 生产入口关闭。** 普通探针在受限试验前后均完成三条 TCP 路径。零能力 AppContainer 的三次 TCP 连接均在 750 ms 预算内未建立，四个夹具端口均收到零次连接。探针只观测到超时，明确的 Winsock 拒绝码和阻断层归因仍待验证。

日期为 2026-12-03。基线为 `opspub` / `2148f4a`，复用 `2cf5870` 已验的 NSIS 安装夹具。依据为[本步任务书](db-step-36b-windows-4b-implementation.json)、[数据库验收清单](review-checklist.md#数据库与中间件扩展通用验收)、[Host-G 第 5 批](db-step-36b-host-g-review-result.md#后续-7-批次独立性)和[4A 独立复验](db-step-36b-windows-4a-review-rework-1-result.md)。本轮使用 `check`、`test-development` 技能。

## 第 1 批　夹具和离线构建

- 增加 `-NetworkIsolation`，使用现有夹具的静默安装、产物摘要校验、用户 ACL、受限启动器和卸载。一个惰性探针副本用于三次对照，安装态原 helper 仅核验摘要。启动器在恢复线程前校验 Job、AppContainer 身份、零能力和映像。探针独立读取 `TokenIsAppContainer`。
- 运行器独占绑定四个动态 TCP 端口，地址限定 `127.0.0.1` 和仅 IPv6 的 `::1`。监听套接字在绑定前设置 `SO_EXCLUSIVEADDRUSE` 和不可继承标志。探针从既有 stdin 管道接收四个端口。代理仅接受指向本轮 IPv4 源站的固定 CONNECT 请求，把七字节合成标记带回探针。没有可配置的目标地址、通用隧道、名称解析或系统代理调用。
- Windows 11 x64，Build `26300.9818`，非提升用户，临时目录卷为 NTFS。Cargo 和 rustc 为 `1.96.0`。接受的 NSIS SHA-256 为 `047139318183C96DD2D955BACA85C6534D84A47F01913E49B4F9598B4AA97986`，helper 为 `9A63F06101180ABC6132495C9EA1A7C792457A106D9189D17C97F3C758B1DA80`，本轮探针为 `D54A341E115FDF8533918FDA471EA479F4AD2577F8689C3600D8C70B82AB519D`。

```powershell
cargo build --locked --offline --manifest-path src-tauri/db-agent-candidate/windows-launcher/Cargo.toml --target-dir src-tauri/target/db-agent-windows-launcher --example installed_fixture --example network_connect_probe
cargo clippy --locked --offline --manifest-path src-tauri/db-agent-candidate/windows-launcher/Cargo.toml --target-dir src-tauri/target/db-agent-windows-launcher --example installed_fixture --example network_connect_probe
```

两条命令均退出 `0`。PowerShell `Parser::ParseFile` 错误数为 `0`。五个变更的 Rust 源文件通过 `rustfmt --check --edition 2021 --config skip_children=true`，已跟踪的两处修改通过 `git diff --check`，六个源文件均为 UTF-8 无 BOM。

## 第 2 批　安装态实测

```powershell
powershell.exe -NoProfile -File .\scripts\verify-db-agent-installed-fixture.ps1 -NetworkIsolation
```

离线构建、NSIS 安装、三个探针进程和 NSIS 卸载均退出 `0`。运行器和外层脚本退出 `1`，触发本轮采用的严格拒绝断言。四个监听地址为 `127.0.0.1:56398`、`[::1]:56399`、代理 `127.0.0.1:56400`、源站 `127.0.0.1:56401`。下表各路径的数对依次为连接状态和交换状态。

| 阶段 | PID | AppContainer | IPv4 | IPv6 | 本地 CONNECT 代理 | 服务器接受数 IPv4 / IPv6 / 代理 / 源站 |
| --- | ---: | ---: | --- | --- | --- | --- |
| 普通，受限前 | 32652 | 0 | `0 / 0` | `0 / 0` | `0 / 0` | 1 / 1 / 1 / 1 |
| 受限 | 20712 | 1 | `-3 / -2` | `-3 / -2` | `-3 / -2` | 0 / 0 / 0 / 0 |
| 普通，受限后 | 42648 | 0 | `0 / 0` | `0 / 0` | `0 / 0` | 1 / 1 / 1 / 1 |

`0 / 0` 表示 TCP 建连和合成标记交换成功。代理正对照也验证了固定 CONNECT 回执和源站的独立接受计数。`-3` 为探针记录的无原生错误码的连接超时，`-2` 为未进入交换。严格通过条件要求三条路径返回 `WSAEACCES (10013)`，同时服务端接受数为零。实测只支持本机这轮限时窗口内未观察到建连。

## 第 3 批　清理核对

- 运行器报告监听句柄已释放、AppContainer profile 目录已消失、SID ACL 已移除、探针与工作目录已删除。卸载退出 `0`。精确临时根 `%TEMP%\opspub-db36b3b-8476c8b04393416f83e7cd9756dcf380`、卸载注册项、桌面和开始菜单快捷方式均不存在。原产品注册值已不指向本轮安装路径。三个探针 PID 和本轮路径的运行器进程均已退出。
- 用 `GetActiveTcpListeners()` 和 `Get-NetTCPConnection -LocalPort 56398,56399,56400,56401 -State Listen` 核对四个端口。中间快照曾在 `56401` 和 `56398` 观察到短暂监听记录，归属未确认。最后一次精确查询为零条，未向这些端口发起第二轮连接。
- 严格断言失败令现有脚本跳过安装目录内 helper 的事后哈希，`finally` 卸载与临时根删除仍执行。事后独立核验 NSIS 包、暂存 helper 和构建出的探针摘要，均与运行前记录一致。

## 未验证与恢复条件

- 明确的系统拒绝信号、阻断所在层以及其他 Windows 镜像、版本和策略。复验需在同一受控镜像保留前后阳性对照，并取得与测试流对应的原生拒绝码或可归因的隔离拒绝证据。
- DNS、非回环局域网、UDP 和系统代理。DNS 与局域网需另有批准的隔离环境、本轮独占的合成服务和可重复阳性对照。本轮测试流量限于四个专用回环端点，未接触外部服务、真实流量或系统代理，未改动系统网络配置或尝试绕过隔离。
- 项目启动链未验证。当前工具未暴露 `list/scan/resolve_and_start/stop_project_task`。本轮只用了独立惰性夹具。此前凭据、生命周期及已通过的其他项目未重验。

变更只涉及独立 examples、夹具脚本及本回执，无数据库迁移、产品权限或发布配置变更。未暂存、提交或推送。

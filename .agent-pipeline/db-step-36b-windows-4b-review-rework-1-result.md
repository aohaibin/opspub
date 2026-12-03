# 36B-Windows-4B 第 1 轮返工独立复验

**建议通过 4B 本机有界回环夹具返工。Windows 系统级网络隔离仍阻断验收，建议继续关闭 Windows Agent 生产入口。** 本轮独立复验采用源码检查、缓存判据测试和只读替身。安装态回环、真实卸载及清理实测引用实现方返工回执。

日期为 2026-12-03。本机为 Windows 11 x64 `26300.9818` 非提升会话。依据为[数据库验收清单](review-checklist.md#数据库与中间件扩展通用验收)、[原评审](db-step-36b-windows-4b-review-result.md)、[返工回执](db-step-36b-windows-4b-rework-1-result.md)和 [4B 任务书](db-step-36b-windows-4b-implementation.json)。参考 `check` 和 `test-development`。

## 第 1 批　有界观测与运行前核对

- **静态通过。** 同一摘要的惰性探针在前后两次普通身份对照中均须完成三条路径的 TCP 建连及交换，四个端点各接受一次。受限阶段须回报 AppContainer 身份，三条路径均须报告建连失败且未进入交换，四个端点接受数均为零。建连后交换失败仍判失败。监听线程出错时保留已计数值并标记 `counts_complete=false`，该阶段不能通过。`10013` 单独计数。判据通过输出位于监听关闭、工作目录和探针清理之后，受限阶段另核对 profile 目录和 SID 授权清理。[运行器](../src-tauri/db-agent-candidate/windows-launcher/examples/network_fixture/runner.rs#L31)
- **安全核对完成。** 探针的三条路径只接收本轮端口号，单条建连预算 `750 ms`。监听是不可继承的独占 IPv4、IPv6-only 回环套接字。固定 CONNECT 请求的唯一上游为夹具自己的回环源站。`Get-FileHash -Algorithm SHA256` 读回已验 NSIS 包、生成的安装脚本和暂存 helper，三个摘要均与脚本固定值一致。核对 NSIS 当前用户安装模式、空 WebView2 安装与最低版本配置，非提升会话及本地 NTFS 临时卷。[探针](../src-tauri/db-agent-candidate/windows-launcher/examples/network_connect_probe.rs#L38) · [监听](../src-tauri/db-agent-candidate/windows-launcher/examples/network_fixture/listener.rs#L95) · [PowerShell 夹具](../scripts/verify-db-agent-installed-fixture.ps1#L12)
- **本轮实测。** PowerShell `Parser.ParseFile` 返回零个解析错误。执行以下既有判据测试二进制，退出 `0`，`3 passed`，`6 filtered out`。`.d` 包含 `network_fixture/runner.rs`，当前 launcher 源码及清单的文件时间均早于该二进制。二进制 SHA-256 为 `BAEA7155C27550FBFB4FD348B6C707462C26DE9F8978E62E875BFF7D00B831CD`。覆盖超时和原生拒绝均满足零建连判据、任一受限建连或接受即失败，以及正对照交换和接受数完整性。

```powershell
& .\src-tauri\target\db-agent-windows-launcher\debug\examples\installed_fixture-0394a71a467a1326.exe network_fixture::tests --test-threads=1
```

## 第 2 批　失败路径与清理

**本轮只读替身实测。** 用 PowerShell `Parser.ParseFile` 按 AST 提取源脚本的运行器调用与捕获、4B 卸载前核验和最终错误汇报。用 `ScriptBlock::Create` 执行三个片段，以内存函数替代运行器、摘要与 ACL 检查。替身不启动探针、安装或卸载进程。三组都按顺序调用 helper 摘要、根目录 ACL、安装目录 ACL、helper ACL。AST 确认四项核验位于卸载 `finally` 之前，最终错误汇报位于卸载和后续核对之后。[核验分支](../scripts/verify-db-agent-installed-fixture.ps1#L139) · [清理和汇报](../scripts/verify-db-agent-installed-fixture.ps1#L171)

| 场景 | 四项核验 | 记录错误 | 最终结果 |
| --- | --- | ---: | --- |
| 运行器 `0`，核验均成功 | 全执行 | 0 | 无异常 |
| 运行器 `17`，根目录 ACL 抛错 | 全执行，后两项继续 | 2 | 同时抛出运行器错误和根目录 ACL 错误 |
| 运行器启动抛错，helper 摘要抛错 | 全执行，三项 ACL 继续 | 2 | 同时抛出启动错误和摘要错误 |

**非阻断。** 卸载、注册恢复、临时根删除或事后核验若抛错，脚本仍以失败退出，嵌套 `finally` 继续尝试适用的清理。清理或事后核验的异常可先于末尾汇总抛出，导致最终异常正文不保留先前运行器错误。真实清理故障未注入。[清理和汇报](../scripts/verify-db-agent-installed-fixture.ps1#L171)

## 第 3 批　安装态证据与未验证

- **实现方实测。** 返工回执记录 `powershell.exe -NoProfile -NonInteractive -File .\scripts\verify-db-agent-installed-fixture.ps1 -NetworkIsolation` 的运行器与外层脚本均退出 `0`。普通身份前后每路均为 `0 / 0`，四端点接受数均为 `1 / 1 / 1 / 1`。受限身份每路 `-3 / -2`，接受数 `0 / 0 / 0 / 0`，三阶段计数完整，原生 `10013` 为 `0/3`。回执还记录真实 helper 摘要与 ACL、profile 目录、临时目录、三个进程、四个监听、快捷方式、注册状态及源产物的清理或复核结果。失败替身中真实 NSIS 卸载退出 `0`，卸载前检查和清理后复核均有记录。[返工回执第 2、3 批](db-step-36b-windows-4b-rework-1-result.md#第-2-批安装态回环实测)
- **本轮未验证。** 独立安装态复跑未执行。本地 `PreToolUse` 钩子因命令含 .NET 对 Windows 绝对路径的递归目录删除而拦截整批运行，故本轮没有独立重测真实回环、安装卸载、文件 ACL 或 OS 清理结果。缓存测试未重新构建。实时监听 PID 与 profile 注册项也没有本轮独立证据。复验期间未联网、未使用真实服务、未改系统策略、未尝试隔离绕过。
- **系统级阻断。** 现有运行只证明指定 `750 ms` 预算及夹具接受队列观察范围内的结果。超时原因、是否发包、Windows 阻断层以及与探针和流匹配的系统拒绝事件均未验证。DNS、非回环局域网、UDP、系统代理、其他 Windows 版本和生产入口不在已证范围。[原评审归因边界](db-step-36b-windows-4b-review-result.md#阻断项) · [返工回执未验证项](db-step-36b-windows-4b-rework-1-result.md#仍未验证)

## 需决策

推荐总控接收第 1 轮夹具返工，记录证据级别为「本轮判据和失败控制流独立复验通过，安装态实测来自返工回执」。系统级隔离验收继续阻断，Windows Agent 生产入口继续关闭。系统签署前需在获准的受控 Windows 镜像中取得可关联同一受限探针和测试流的系统拒绝证据。

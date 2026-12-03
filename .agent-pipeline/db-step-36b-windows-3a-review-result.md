# 36B-Windows-3A 独立验收

**通过独立 Windows 受限启动候选验收。生产桌面接入仍需独立裁决。** 基线为 `opspub` 的 `48c0731`，验收对象为工作树新增的七个 crate 文件。审阅了验收清单数据库段、任务书、实施报告与三轮原始输出，随后独立重跑四项本地合成测试。 [验收清单](review-checklist.md#数据库与中间件扩展通用验收) · [任务书](db-step-36b-windows-3a-implementation.json) · [实施报告](db-step-36b-windows-3a-implementation-result.md)

## 阻断项

- 3A 独立候选范围内未发现阻断项。
- **阻断生产宿主接入。** 并发进程创建时的 stdio 隔离、安装路径及其 ACL、可信摘要来源及更新规则、拟支持最低 Windows build 均缺少验收。建议 3B 优先采用独立启动进程，或证明宿主所有并发进程创建遵守同一继承约束。建议保留单活动进程 Job。若未来驱动需要多进程，应重新验收协议对端归属、子进程限制与整个 Job 的回收。 [启动器契约](../src-tauri/db-agent-candidate/windows-launcher/src/lib.rs#L93) · [实施边界与决策](db-step-36b-windows-3a-implementation-result.md#未验证与需决策)

## 源码审阅与实测

- 固定 helper 文件名，逐级打开目录并拒绝重解析点及离线条目，持有文件句柄期间核验单链接、SHA-256 和挂起进程报告路径对应的文件身份。创建挂起进程时提交零能力 AppContainer、Job 和 stdio 清单。恢复前核对目标进程 Job 成员身份、活动进程数与限额、同用户 SID、AppContainer SID、零能力及映像身份。错误路径终止本次挂起进程，源码中没有普通子进程后备入口。 [映像校验](../src-tauri/db-agent-candidate/windows-launcher/src/image.rs#L37) · [启动顺序](../src-tauri/db-agent-candidate/windows-launcher/src/lib.rs#L111) · [令牌校验](../src-tauri/db-agent-candidate/windows-launcher/src/identity.rs#L108)
- 私有 stdio 完成两次带独立请求 ID 的协商与能力发现，版本为 1，能力为空。额外可继承管道写端排除在清单外，父侧关闭其本地副本后观察到 EOF，此时 helper 进程仍存活。关闭实际 stdin 后 helper 退出 0，stdout 和 stderr 均达到 EOF。 [协议测试](../src-tauri/db-agent-candidate/windows-launcher/src/tests.rs#L297)
- 主动取消、关闭和 Drop 均观察到进程退出信号及两个输出流 EOF。主动取消退出码为 `0x000004c7`，关闭和 Drop 本次为 0，回收以进程信号和 EOF 为准。错误摘要和硬链接触发拒绝。恢复线程前加做的不同 profile SID 核验触发失败，测试通过保留的进程句柄观察到退出信号、取消码和 stdout EOF。 [回收与拒绝测试](../src-tauri/db-agent-candidate/windows-launcher/src/tests.rs#L320)
- 环境探针确认合成标记未继承，合成宿主专用文件返回拒绝访问。独立复跑中 7 份临时夹具及相应 profile 清理断言通过，另 1 个对照 profile 的目录删除断言通过。夹具源文件和合成标记内容的前后校验通过，复跑输出列出的 5 个运行 PID 事后查询结果为 0。 [清理断言](../src-tauri/db-agent-candidate/windows-launcher/src/tests.rs#L158) · [环境测试](../src-tauri/db-agent-candidate/windows-launcher/src/tests.rs#L420)

## 非阻断项与未验证

- 测试观察到存活进程的零时长状态检查返回 `WAIT_TIMEOUT`。源码中的 10 秒等待上限与 Job 活动计数有界轮询已审阅，完整超时、超时后重试、Windows API 异常导致清理失败，以及读取和写入 stdio 的生产调用方超时策略未实测。3B 的调用方需明确协议期限和超时后的回收责任。 [等待和回收](../src-tauri/db-agent-candidate/windows-launcher/src/lib.rs#L284)
- NSIS 安装目录内运行、最低支持 build、生产宿主并发、嵌套 Job、父进程崩溃或退出后恢复、注册表残留与多代子进程未验证。真实凭据、数据库、网络、驱动、审计和桌面入口属于后续范围。

## 独立复跑记录

Windows 11 Home 26H2 x64 `26300.9818`，管理员组有效身份检查为 `False`。使用现成 Windows-2 helper 和已建成的合成探针。两者 SHA-256 分别为 `9A63F06101180ABC6132495C9EA1A7C792457A106D9189D17C97F3C758B1DA80` 和 `065A48684B564E01647634ADBAF894D9E5D9B05A8FE4B06A37E87F0B3D7CB6BE`，均与实施记录一致。独立夹具直接由 Cargo 启动，无项目服务需要启动。

```powershell
$manifest = 'src-tauri/db-agent-candidate/windows-launcher/Cargo.toml'
$env:CARGO_TARGET_DIR = Join-Path (Get-Location) 'src-tauri/target/db-agent-windows-launcher'
$env:OPSPUB_DB36B3A_HELPER = Join-Path (Get-Location) 'src-tauri/target/db-agent-candidate/opspub-db-agent-x86_64-pc-windows-msvc.exe'
$env:OPSPUB_DB36B3A_ENV_PROBE = Join-Path $env:CARGO_TARGET_DIR 'debug/examples/environment_probe.exe'
$env:OPSPUB_DB36B3A_SYNTHETIC = 'synthetic-db36b3a-marker'
Get-FileHash $env:OPSPUB_DB36B3A_HELPER,$env:OPSPUB_DB36B3A_ENV_PROBE
cargo test --locked --offline --manifest-path $manifest --lib -- --nocapture --test-threads=1
cargo fmt --manifest-path $manifest -- --check
git diff --exit-code 48c0731 -- src-tauri/Cargo.toml src-tauri/Cargo.lock src-tauri/tauri.conf.json src-tauri/capabilities src-tauri/db-agent-candidate
git ls-files --others --exclude-standard src-tauri/db-agent-candidate/windows-launcher
Get-Process -Id 22644,37240,20000,34184,41052 -ErrorAction SilentlyContinue | Measure-Object | Select-Object -ExpandProperty Count
```

`cargo test` 退出 0，4 通过，0 失败，耗时 2.94 秒，覆盖 5 个恢复执行的进程和 1 个恢复前终止的进程。`cargo fmt` 退出 0，限定路径的基线 diff 退出 0，新增候选目录通过未跟踪文件清单和源码单独审阅。实施原始日志为 `src-tauri/target/db-agent-windows-launcher/3a-validation-1.log` 至 `3a-validation-3.log`，均记录 4 通过。验收仅新增本报告，暂存区为空。

参考技能为 `check` 和 `test-development`。

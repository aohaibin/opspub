# 36B-Windows-2 第 1 轮返工结果

重复协商阻断已修复，建议按本轮产物复验。已协商的 helper 收到再次发起的 `agent.negotiate` 后，返回带该请求 ID 的 JSON-RPC `-32600 Invalid Request`，刷出回执后终止会话。首次协商无共同版本仍返回 `-32001` 并终止。

本轮只修改 `src-tauri/db-agent-candidate/src/main.rs` 和 `src-tauri/db-agent-candidate/verify.py`，另写本报告。helper 将协商处理集中到 `Session::negotiate`，用 `ControlFlow` 明确通知 stdio 循环继续或终止。共享 v1 协议没有指定重复协商专用错误码，本轮选用已有的 `InvalidRequest` 表示当前会话状态不接受这一调用。回归分别在首次成功协商后再次发送 `[1]` 和 `[2]`，核对错误码、请求 ID、退出码及后续能力发现没有回执。现有首次不兼容版本用例同时通过。

## 分批实测

从仓库根目录执行。测试对象为合成请求、独立 helper 和沿用的惰性 NSIS 主程序夹具。项目任务系统接口当前不可用，未启动项目服务或桌面应用。

| 实际命令 | 退出码 | 结果 |
| --- | ---: | --- |
| `python -W error::ResourceWarning src-tauri/db-agent-candidate/verify.py $sidecar CandidateTests.test_repeat_negotiation_ends_session` | 1 | 修复前旧 EXE 上两个子例均复现。重复 `[1]` 再次返回成功并处理后续能力发现，重复 `[2]` 返回 `-32001`。 |
| `rustfmt --edition 2021 --config skip_children=true src-tauri/db-agent-candidate/src/main.rs` | 0 | 格式化 helper。 |
| `& .\scripts\build-db-agent-candidate.ps1` | 0 | 离线锁定重建 Windows x64 helper，构建目录与 Tauri 暂存目录的 EXE 摘要相同，且与旧 EXE 摘要不同。 |
| `rustfmt --edition 2021 --config skip_children=true --check src-tauri/db-agent-candidate/src/main.rs` | 0 | 格式检查通过。 |
| `python -W error::ResourceWarning src-tauri/db-agent-candidate/verify.py $sidecar CandidateTests.test_repeat_negotiation_ends_session` | 0 | 新 EXE 上两个子例均返回 `-32600`，会话终止。 |
| `python -W error::ResourceWarning src-tauri/db-agent-candidate/verify.py` | 0 | 暂存 EXE 的 8 项候选验证全部通过。 |
| `pnpm exec tauri bundle --ci --no-sign --bundles nsis --target $triple --config src-tauri/tauri.conf.db-agent-candidate.json --config $verificationConfig` | 0 | 生成新 NSIS 夹具包。惰性主程序仍有缺少 `__TAURI_BUNDLE_TYPE` 标记的提示。 |
| `Start-Process -FilePath $package -ArgumentList "/S /D=$install" -WindowStyle Hidden -Wait -PassThru` | 0 | 新包安装目录包含同层的夹具主程序、`opspub-db-agent.exe` 和卸载器。 |
| `python -W error::ResourceWarning src-tauri/db-agent-candidate/verify.py $helper` | 0 | 从新包安装目录执行，8 项验证全部通过，helper 摘要与暂存 EXE 一致。 |
| `Start-Process -FilePath $fixtureUninstaller -ArgumentList '/S' -WindowStyle Hidden -Wait -PassThru` | 0 | 夹具安装目录及 HKCU 卸载项均已移除。 |

`$triple` 为 `x86_64-pc-windows-msvc`。 `$sidecar` 为 `src-tauri/target/db-agent-candidate/opspub-db-agent-x86_64-pc-windows-msvc.exe`。新证据根目录为 `src-tauri/target/db-agent-candidate/nsis-verification-rework-1/`，其绝对路径用作 `CARGO_TARGET_DIR`。沿用旧证据目录 `nsis-verification/` 中的 `offline-fixture.json`（`$verificationConfig`）和惰性主程序 EXE。打包设置 `CARGO_NET_OFFLINE=true`，工具镜像模板指向本地 `file:///opspub-db36b-no-download/{owner}/{repo}/{tag}/{filename}`，测试覆盖禁用 WebView2 下载和 updater 产物。 `$package` 为新生成的安装器，`$install` 为新证据目录下的 `install`，`$helper` 和 `$fixtureUninstaller` 为其中对应 EXE。

## 新旧 NSIS 证据

旧 NSIS 包可沿用为接线历史基线。旧版反例使用修复前的暂存 EXE 复现。修复后安装态协议的验收证据取自本轮重新生成并安装的新包。

| 证据 | SHA-256 |
| --- | --- |
| 旧 helper | `41FF22A051EB2C3DE6EF11ABA976560C141FD570BEC1289488F3E8F092EE4D1C` |
| 旧 NSIS 夹具安装器 | `735E6D696E0D2414CFB2077E2FD26F8400AC74C21975BBE08653846F45F36986` |
| 新构建、暂存和安装态 helper | `9A63F06101180ABC6132495C9EA1A7C792457A106D9189D17C97F3C758B1DA80` |
| 新 `x86_64-pc-windows-msvc/release/nsis/x64/installer.nsi` | `DC0D14F0114534D58C4C0FE03A03AFEEC7332164EFAAA4856856CD8C87764AC9` |
| 新 `x86_64-pc-windows-msvc/release/bundle/nsis/OpsPubDbAgentCandidate36B2Fixture_0.1.1_x64-setup.exe` | `047139318183C96DD2D955BACA85C6534D84A47F01913E49B4F9598B4AA97986` |

新生成脚本第 608 行设置 `$INSTDIR`，第 622 行将带目标三元组的 EXE 安装为 `opspub-db-agent.exe`，第 741 行在卸载时删除它。

## 边界

正式 OpsPub 安装包、受限身份、生产启动与真实驱动行为仍待验证。验证使用合成资料和离线构建。第 08 项三个文件的原始内容哈希与返工前一致。Git 索引为空，候选留在工作树等待独立验收。

参考技能为 `bug-detective`、`test-development` 和 `tauri-packaging`。

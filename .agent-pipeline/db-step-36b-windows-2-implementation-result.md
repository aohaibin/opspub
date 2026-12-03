# 36B-Windows-2 实施结果

Windows x64 helper 与 Tauri `externalBin` 候选已交付独立验收。离线构建通过，Tauri 生成的 NSIS 夹具实际安装了 helper，安装目录内运行的 7 项验证通过，夹具卸载成功。桌面与 MCP 的生产 Agent 入口继续关闭。Git HEAD 为 `7b20c56ef955a3e094f812dae42906c0fcefd720`，本批按更新后的任务书留在工作树。

## 候选范围

| 文件 | 内容 |
| --- | --- |
| `src-tauri/db-agent-candidate/src/main.rs` | 独立 stdio 进程。复用现有 JSON-RPC v1 解析和回执，桌面成功结果所需的元数据类型在候选中不可构造。 |
| `src-tauri/db-agent-candidate/Cargo.toml`、`Cargo.lock` | 独立构建和锁文件。Windows x64 依赖树的直接依赖为 serde、serde_json 和 uuid。 |
| `scripts/build-db-agent-candidate.ps1` | 离线、锁定构建，在 Tauri 目录的 `target/db-agent-candidate/` 放置带目标三元组的 EXE。 |
| `src-tauri/tauri.conf.db-agent-candidate.json` | 通过显式 `--config` 合并的打包覆盖配置。NSIS 将 `opspub-db-agent-x86_64-pc-windows-msvc.exe` 安装为 `$INSTDIR\opspub-db-agent.exe`。 |
| `src-tauri/db-agent-candidate/verify.py` | 合成 stdio 进程测试和 Tauri 配置、安装文件摘要检查。接受安装后的 EXE 路径。 |

helper 逐行读取 UTF-8 JSON，帧上限 4 KiB（包含行结束符）。不兼容协议版本返回 `-32001` 并结束会话。协商后能力列表为空，五种结构化只读动作在候选中统一返回 v1 的 `RpcError::Unsupported`（`-32003`，对应 `operation_unsupported`）。引用格式沿用 `cr_` 加规范 UUID v4。候选在进程内记录最多 4096 个已处理引用，重放或容量耗尽返回 `-32004`。宿主仍负责可信签发、有效期、会话和操作的绑定。

协议拒绝未声明字段、重复字段、任意 SQL、命令和写方法。候选额外将命名空间和对象限制为 ASCII 字母、数字与下划线，第一个字符为字母或下划线。候选拒绝非空游标。进程拒绝额外 argv，无环境变量配置入口，stdout 只回固定协议结构，stderr 无应用日志。数据库请求同步进入拒绝终态，已结束或未知请求的取消回执为 `notPending`，自取消和越界超时预算返回 `-32602`。

## 实测命令

本机为 Windows build 26300，Rust 1.96.0，目标 `x86_64-pc-windows-msvc`，Tauri CLI 2.10.1，NSIS 3.11。当前工具目录没有 `list_project_tasks`、`scan_project_tasks`、`resolve_and_start_task`。验证仅使用本地构建、独立 helper 和 NSIS 夹具，未启动 OpsPub 桌面或项目服务。

| 实际命令 | 退出码 | 结果 |
| --- | ---: | --- |
| `cargo generate-lockfile --offline --manifest-path src-tauri/db-agent-candidate/Cargo.toml` | 0 | 生成独立锁文件。 |
| `& .\scripts\build-db-agent-candidate.ps1` | 101、101、0 | 前两次分别因整体桌面模型依赖及共享读取结果的 `name` 字段缺失而编译失败。修正候选的线类型依赖后产出 Windows x64 EXE。 |
| `cargo tree --offline --locked --manifest-path src-tauri/db-agent-candidate/Cargo.toml --target x86_64-pc-windows-msvc` | 0 | 直接依赖仅三项，未链接桌面后端、keyring 或数据库驱动。 |
| `rustfmt --edition 2021 --config skip_children=true --check src-tauri/db-agent-candidate/src/main.rs` | 0 | helper 源码格式通过。 |
| `cargo check --offline --locked --manifest-path src-tauri/Cargo.toml --lib` | 0、0 | 先通过 `TAURI_CONFIG` 注入候选覆盖配置，再以默认配置复核。两次仅见既有未使用警告。前者生成 `debug/opspub-db-agent.exe`，与暂存 EXE 同摘要。目标缓存为 `$env:TEMP/opspub-db36b-host-b-review-target`。 |
| `python src-tauri/db-agent-candidate/verify.py` | 0 | 构建目录 EXE 的 7 项测试通过。首轮摘要检查有文件未关闭警告，已修复。 |
| `python -W error::ResourceWarning src-tauri/db-agent-candidate/verify.py "$env:CARGO_TARGET_DIR/debug/opspub-db-agent.exe"` | 0 | Tauri 构建脚本复制出的 EXE 通过 7 项测试和摘要校验，未再报告文件未关闭警告。 |
| `rustc --edition=2021 --target x86_64-pc-windows-msvc -O $fixtureSrc -o (Join-Path $release "$fixture.exe")` | 0 | 编译惰性主程序夹具，源码为 `fn main() {}`。 |
| `pnpm exec tauri bundle --ci --no-sign --bundles nsis --target x86_64-pc-windows-msvc --config src-tauri/tauri.conf.db-agent-candidate.json --config $verificationConfig` | 0 | Tauri 调用本地 NSIS 并生成安装包。惰性主程序无 `__TAURI_BUNDLE_TYPE`，因此 CLI 报该标记未写入。 |
| `Start-Process -FilePath $package -ArgumentList "/S /D=$install" -WindowStyle Hidden -Wait -PassThru` | 0 | 安装目录有夹具主程序、helper 和卸载器。夹具主程序与构建输入摘要一致。 |
| `python -W error::ResourceWarning src-tauri/db-agent-candidate/verify.py (Join-Path $install 'opspub-db-agent.exe')` | 0 | 从安装位置运行的 7 项通过。覆盖协商、空能力、无驱动回执、引用重放、敏感字段、路径和任意动作、超时预算及取消、argv 与分帧。 |
| `Start-Process -FilePath $fixtureUninstaller -ArgumentList '/S' -WindowStyle Hidden -Wait -PassThru` | 0 | 测试安装目录及对应 HKCU 卸载键均已移除。首次组合验证命令在执行前被 PreToolUse 拦截，原因是使用 `Remove-Item` 删除 Windows 绝对路径。实测使用 NSIS 自带卸载流程完成清理。 |
| `git hash-object --no-filters src-tauri/src/database/mod.rs src-tauri/src/services/database_connection.rs src-tauri/src/services/resource_connection.rs` | 0 | 三个候选原始摘要分别为 `353324afa0b81aca87b2d6b605155d2749641fd5`、`a5c111a17fc7e9790307d6e4ff5900dbf4abd61c`、`038c6c434b22ac4c6ea3a44587571fb4158b78f7`，与开始时一致。 |

## 安装证据

证据目录为 `src-tauri/target/db-agent-candidate/nsis-verification/`，打包时 `CARGO_TARGET_DIR` 指向该目录的绝对路径。$fixture 为 `OpsPubDbAgentCandidate36B2Fixture`，$fixtureSrc 为证据目录下的 `fixture.rs`，$release 为同目录下的 `x86_64-pc-windows-msvc/release`。设置了 `CARGO_NET_OFFLINE=true`，工具下载镜像模板设为本地 `file:///opspub-db36b-no-download/{owner}/{repo}/{tag}/{filename}`。$verificationConfig 为证据目录下的 `offline-fixture.json`。该临时覆盖设置独立的产品名、主程序名和标识 `com.opsentr.dbagentcandidate36b2fixture`，关闭 updater 产物，WebView2 安装模式设为 `skip`。因此夹具与已装 OpsPub 使用不同的安装目录和注册项。

- 生成的 `release/nsis/x64/installer.nsi` 第 608 行设定 `$INSTDIR`，第 622 行复制带目标后缀的 helper 并安装为 `opspub-db-agent.exe`，第 741 行删除该文件。脚本 SHA-256 为 `752F51FD8AEDE47B45586C56546BFD30099F72917A7CDC833C885395C8955A30`。
- 安装包为 `release/bundle/nsis/OpsPubDbAgentCandidate36B2Fixture_0.1.1_x64-setup.exe`，SHA-256 为 `735E6D696E0D2414CFB2077E2FD26F8400AC74C21975BBE08653846F45F36986`。
- 暂存文件、Tauri 复制到 Cargo 输出的文件、安装后 EXE 的 SHA-256 均为 `41FF22A051EB2C3DE6EF11ABA976560C141FD570BEC1289488F3E8F092EE4D1C`。
- `git diff --cached --name-only` 退出 0，索引为空。已有变更保留在工作树。

## 未验证与裁决

- 生产 OpsPub 主程序的完整重构建、签名、安装、升级和卸载未验证。此次实测覆盖 Tauri NSIS 夹具的清单生成、实际安装路径、二进制一致性及卸载。
- 安装态受限启动、AppContainer/Job、管道句柄白名单、桌面退出与崩溃回收、真实网络边界及最低 Windows 版本未验证。
- helper 没有在途驱动操作。实际操作超时、运行中取消及取消宽限期未验证。已实测超时预算校验、即时拒绝终态与取消回执。
- 未访问真实 keyring、数据库、凭据、网络或生产服务器。Host-A 至 Host-F、Broker、第 08 项及发布路径均未改动。本批可进入独立验收，生产启用仍阻断。

参考技能为 `tauri-packaging`、`security-permissions`、`json-serialization`、`test-development` 和 `git-workflow`。

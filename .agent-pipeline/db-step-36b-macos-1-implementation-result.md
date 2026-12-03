# 36B-macOS-1 实施回执

**静态核验已完成。macOS 动态验收阻断，生产 Agent 入口继续关闭。** 当前宿主为 Windows 11 x64，会话可见范围内未找到可用的已登记隔离 macOS 环境。建议接受本回执作为静态交付，待目标环境具备后复验 helper。基线为 `opspub` 分支的 `504d5cefc1f8f68697754f3c54ee87848d919336`，沿用 `dfc1aad` 的宿主分页和 `2cf5870` 的 Windows 合成夹具结果。 [任务单](db-step-36b-macos-1-implementation.json) · [数据库验收清单](review-checklist.md#L17) · [Host-G 实施](db-step-36b-host-g-implementation-result.md#L22) · [Host-G 复验](db-step-36b-host-g-review-result.md#L34) · [Linux 回执](db-step-36b-linux-1-implementation-result.md)

## 实际检查

| 检查 | 读数 |
| --- | --- |
| `Get-Content -Raw -Encoding UTF8`、`git rev-parse --verify HEAD`、`git branch --show-current` | 退出码均为 `0`。任务单读取成功，HEAD 与指定基线一致。 |
| `Get-CimInstance Win32_OperatingSystem`、系统 `UBR` 查询、`RuntimeInformation` | 查询成功。Windows 11 Home，版本 `10.0.26300.9818`，系统与会话进程均为 `X64`。 |
| `Get-Command` | 在当前命令搜索范围内，`sw_vers`、`codesign`、`spctl`、`xcrun`、`plutil`、`hdiutil`、`lipo` 及所查 QEMU、VirtualBox、VMware、Hyper-V 管理入口均未找到。 |
| `wsl.exe --list --verbose` | 退出码 `0`，仅列 `docker-desktop`，状态 `Stopped`，WSL 2。 |
| 项目任务及环境目录 | 会话工具目录中 `list_project_tasks`、`scan_project_tasks`、`resolve_and_start_task`、`stop_project_task` 和 macOS 环境管理接口匹配数为 `0`。仓库文件名筛查只定位到本步 macOS 任务单，常规 ARM/Intel Cargo target、`release/bundle/macos` 和 `release/bundle/dmg` 目录均不存在。全量任务登记状态未验证，无项目任务被启动。 |
| 配置和入口 | `git show 504d5ce:<path>` 读取工作流、基础与候选 Tauri JSON、主应用 plist 和归档脚本均返回 `0`。JSON/XML 解析成功。限定路径的 `git grep -n -I -o` 对 `APPLE_*`、`notarytool`、`codesign`、`stapler`、`spctl`、`com.apple.security.app-sandbox` 等入口返回 `1`（零匹配）。Command 与应用状态范围内的 Agent 注册检索同样返回 `1`。 |

检查限于本机、提交内容、配置和变量名。签名密钥、凭据及其值均未读取。没有发起编译、启动探针、连接真实服务、访问网络或执行发布流程。

## 签名、沙箱与产物接线

| 检查项 | 基线事实与缺口 |
| --- | --- |
| 双架构与最低系统 | CI 声明 `macos-latest` → `aarch64-apple-darwin`、`macos-15-intel` → `x86_64-apple-darwin`，均传 `--bundles app,dmg` 和相应 `--target`。Intel 步骤另设 `OPENSSL_DIR`。Tauri 基础配置为 `nsis`，产物类型由 CI 的参数覆盖。仓库未显式配置 `bundle.macOS.minimumSystemVersion`。与锁文件一致的本地 Tauri CLI 2.10.1 schema 声明默认值为 `10.13`，双架构最终产物的部署目标和运行最低版本仍待实测。 [矩阵](../.github/workflows/release.yml#L57) · [Intel 依赖](../.github/workflows/release.yml#L131) · [基础配置](../src-tauri/tauri.conf.json#L45) |
| Apple 签名与公证 | `tauri-apps/tauri-action@v0` 的构建环境声明了 `GITHUB_TOKEN`、`TAURI_SIGNING_PRIVATE_KEY`、`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`。后两项服务于 Tauri updater 签名。Developer ID 与公证仅有注释，构建步骤缺少 `APPLE_*` 接线，基础配置缺少 `signingIdentity`，仓库工作流未声明独立的 Apple 代码签名、公证或 stapling 步骤。Apple 身份导入、实际签名、公证票据及 Gatekeeper 结果均未验证。恢复时只核目标工作流选择的输入名，例如 `APPLE_CERTIFICATE`、`APPLE_CERTIFICATE_PASSWORD`、`APPLE_SIGNING_IDENTITY` 及 Apple ID 公证方案的 `APPLE_ID`、`APPLE_PASSWORD`、`APPLE_TEAM_ID`。 [构建步骤](../.github/workflows/release.yml#L167) · [macOS 配置](../src-tauri/tauri.conf.json#L58) |
| 主应用与 helper 权限 | 主应用配置 `hardenedRuntime: true` 并引用 `Entitlements.plist`。plist 中 JIT、未签名可执行内存、关闭库验证、网络 client 和 server 五项均为 `true`，缺少 `com.apple.security.app-sandbox`。独立 helper 需要单独签名并核对其实际生效的最小 entitlements，避免携带主应用这些权限。Tauri Capabilities 作用于 WebView IPC，helper 的文件权限和进程回收需要 macOS 侧约束。 [主应用授权](../src-tauri/Entitlements.plist#L5) · [Capabilities](../src-tauri/capabilities/default.json#L6) |
| helper 与安装产物 | 基础和 dev 配置均未接入 Agent sidecar。只有候选 overlay 声明 `externalBin`，实际安装验证入口为 Windows NSIS 夹具。两个 macOS 矩阵项都未传该 overlay，也未提供独立 helper 的 Mach-O 构建、嵌入位置、签名顺序、启动验签、描述符白名单或进程域控制。发布归档脚本按架构检查 DMG、`.app.tar.gz` 数量和 updater `.sig` 的存在与 Base64 格式，缺少包内 helper、Apple 签名和公证校验。 [候选 overlay](../src-tauri/tauri.conf.db-agent-candidate.json#L4) · [CI 参数](../.github/workflows/release.yml#L183) · [归档检查](../scripts/publish-release.ps1#L86) |

## 可复用机制

- 可沿用惰性候选 helper 的协议协商、合成载荷和有界帧处理，以及 `dfc1aad` 的宿主 Broker 分页与结果投影。现有监督器提供环境清空、标准输入输出管道、握手超时、直接子进程退出和临时目录清理状态，可复用其中的协议和生命周期状态。macOS 的签名判定、运行时沙箱、额外 fd 隔离与整个进程域回收缺少对应实现和动态证据。 [候选入口](../src-tauri/db-agent-candidate/src/main.rs#L13) · [传输](../src-tauri/src/services/database_agent/transport.rs#L17) · [Broker](../src-tauri/src/services/database_agent/host_broker.rs#L19) · [监督器](../src-tauri/src/services/database_agent.rs#L342)
- `2cf5870` 的 NSIS 夹具可复用观察项，包括从安装目录启动、额外管道 EOF、正常与取消退出、临时根和进程清理。AppContainer、Job Object 与 Windows 安装态读数只适用于原平台。 [Windows 独立复验](db-step-36b-windows-3b-review-result.md)

## 恢复条件与最低复验组合

恢复条件为已登记、获准使用的隔离 macOS 环境和可供验收的独立惰性 helper 产物。采用 Host-G 建议的 macOS 15 作为首轮候选，Apple Silicon 和 Intel 各一次原生运行，记录 OS build、运行架构、用户权限及工具版本。若提供单一架构，只报告该架构的结果。环境任务按 `list_project_tasks` → 按需 `scan_project_tasks` → `resolve_and_start_task` → `stop_project_task` 流程处理。 [Host-G 验收环境](db-step-36b-host-g-implementation-result.md#L30)

1. **产物与签名。** 从本地夹具 DMG 取出 APP，核对 updater 归档解包后的对应 APP。记录包和 helper 的 SHA-256、包内相对路径、Mach-O 架构与最低部署目标。用 `codesign --verify --strict` 分别验外层 APP 和 helper，再从 helper 签名提取实际 entitlements。验证 App Sandbox 生效，确认无不必要的网络、宿主 Keychain 访问组或主应用权限。Developer ID、公证票据和 Gatekeeper 仅在有获准的预签名、已贴票据样本时作离线检查，否则标记未验证。合成签名只证明夹具所测边界。
2. **文件和专用管道。** 在隔离数据根布置合成 HOME 文件、应用库占位和同级文件，证明普通对照可读，受限 helper 对这些文件的实际打开及越界创建被拒绝。每次启动时，helper 应能在专属许可目录完成写入、读取和删除。宿主与 helper 记录 fd 和握手，验证专用 RPC 管道可用，事先打开的无关合成文件及管道不可用，并观测退出 EOF。
3. **有界停止与失败关闭。** 在预设单调时限内覆盖正常退出、显式停止、无应答超时、宿主异常退出，以及父探针先于合成后代退出。以进程域内所有 PID 退出、管道 EOF、工作目录清理为独立判据。另验缺 helper、错架构、签名无效、沙箱授权缺失和清理逾期时拒绝准入或继续隔离，且无普通子进程回退。保留命令、退出码、耗时及清理后观测。

本轮阻断项为目标环境、独立 helper 接线和动态证据缺失。公证、Gatekeeper、最低支持版本、正式安装升级及实际 Keychain 和网络行为均未验证。第 08 项及其生产依赖未纳入本步，生产入口放行仍需独立裁决。

本轮仅新增本回执。既有批次文件、源码和配置保留。未暂存、未提交、未推送。参考技能为 `tauri-packaging`、`security-permissions`。

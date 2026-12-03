# 36B-macOS-1 独立验收

**裁决建议：接受静态实施回执，挂起 macOS 动态验收，否决在当前证据下启用生产 Agent。** 本轮以 `opspub` 的 `504d5cefc1f8f68697754f3c54ee87848d919336` 为基线。宿主分页 `dfc1aad` 和 Windows 合成夹具 `2cf5870` 采用既有验收结论。macOS 复核限于本地配置、接线标记和环境元数据。 [任务书](db-step-36b-macos-1-implementation.json) · [实施回执](db-step-36b-macos-1-implementation-result.md) · [验收清单](review-checklist.md#L17) · [Host-G 实施](db-step-36b-host-g-implementation-result.md#L30) · [Host-G 复验](db-step-36b-host-g-review-result.md#L40)

## 第一批 · 本地环境

| 实际检查 | 读数 |
| --- | --- |
| `git rev-parse --verify HEAD`、`git branch --show-current` | 均退出 `0`，提交和分支与回执一致。`git --no-optional-locks diff 504d5ce --name-only -- <限定配置及接线路径>` 退出 `0`、无输出。 |
| `Get-CimInstance`、注册表 `UBR`、`RuntimeInformation` | 查询成功。Windows 11 Home `10.0.26300.9818`，系统和会话进程均为 `X64`。`HypervisorPresent=True`，范围仅限宿主检测到 hypervisor。 |
| `Get-Command`、`Test-Path`、`wsl.exe --list --verbose` | 检查的 14 个命令均未解析到，包括 `sw_vers`、`codesign`、`spctl`、`otool`、`vtool` 及常用 VM 工具。Program Files 两处的指定 VirtualBox、VMware 和 QEMU 路径均返回 `False`。WSL 退出 `0`，仅有已停止的 `docker-desktop`（WSL 2）。 |
| 会话工具目录、仓库文件名和产物目录 | `list_project_tasks`、`scan_project_tasks`、`resolve_and_start_task`、`stop_project_task` 及 macOS 环境工具匹配数为 `0`。`Test-Path` 检查 7 个常规 macOS Cargo 目标及 bundle 目录均为 `False`。`rg --files --hidden` 对 `.dmg`、`.app.tar.gz`、`.vmx`、`.vbox`、`.utm` 的限定扫描退出 `1`（零匹配，排除依赖和目标缓存，遵循忽略规则）。 |

本会话没有可验证的已登记、获准使用的隔离 macOS 环境。全量任务登记状态、扫描范围外的本地镜像和产物均未验证。宿主 hypervisor 检测结果单独记录。

## 第二批 · 静态反例复核

1. **平台覆盖和 helper 入包。** `git ls-tree --name-only 504d5ce:src-tauri` 和本地同级配置文件名检查均找到基础、dev、候选三个 Tauri 配置以及主应用 `Entitlements.plist`，未见 macOS 专用覆盖。三份 JSON 和 plist 读取、解析成功。唯一跟踪的工作流声明 `macos-latest` → `aarch64-apple-darwin`、`macos-15-intel` → `x86_64-apple-darwin`，两项都传 `--bundles app,dmg` 及目标架构，覆盖基础的 `nsis`。只有候选 overlay 有 `externalBin`。引用检索退出 `0`，命中 Windows x64 构建脚本和 NSIS 夹具脚本，两个 macOS 矩阵均未传候选配置。runner 实际可用性及包内 Mach-O 未验证。 [矩阵](../.github/workflows/release.yml#L64) · [参数](../.github/workflows/release.yml#L183) · [候选 overlay](../src-tauri/tauri.conf.db-agent-candidate.json#L4) · [候选构建](../scripts/build-db-agent-candidate.ps1#L3) · [NSIS 夹具](../scripts/verify-db-agent-installed-fixture.ps1#L12)
2. **签名与系统版本。** 限定工作流、脚本和接线路径的 `git grep -n -I -o` 对 `APPLE_*`、`notarytool`、`codesign`、`stapler`、`spctl` 等标记退出 `1`。发布步骤声明 Tauri updater 签名变量名，基础配置缺少 `signingIdentity`。归档脚本核对按架构命名的资产数量、`.sig` 文件及 Base64 格式。显式 Developer ID、公证和贴票据接线缺失，打包器默认行为、runner 外部状态和实际签名身份均未验证。锁文件与本机 CLI 均为 `2.10.1`，schema 的 `minimumSystemVersion` 默认 `10.13`。两种架构实际 Mach-O 最低部署目标和最低可运行版本未验证。 [发布步骤](../.github/workflows/release.yml#L167) · [macOS 配置](../src-tauri/tauri.conf.json#L58) · [归档检查](../scripts/publish-release.ps1#L86) · [锁文件](../pnpm-lock.yaml#L81)
3. **主应用权限与启动边界。** plist 五个键全部为 `true`，分别允许 JIT、未签名可执行内存、关闭库验证、网络 client 和 server。配置启用 hardened runtime，plist 未声明 `com.apple.security.app-sandbox`。宽泛入口检索退出 `0`，唯一命中 `lib.rs:3` 的 `database_agent_protocol` 模块声明。缩小到 `DatabaseAgent`、服务调用或候选名的注册及构建入口检索退出 `1`。监督器标记显示绝对路径、规范化、文件检查、清空环境、stdio 和 5 秒握手上限，以及直接子进程和工作区清理。当前接线缺少 macOS helper 身份校验、实际沙箱、fd 白名单和全进程域回收证据。5 秒仅是协议握手预算，停止与崩溃回收上限未验证。 [授权 plist](../src-tauri/Entitlements.plist#L5) · [协议模块](../src-tauri/src/lib.rs#L3) · [清理路径](../src-tauri/src/services/database_agent.rs#L73) · [启动路径](../src-tauri/src/services/database_agent.rs#L342)

## 阻断项

- **环境和样本。** 当前会话缺可验证的隔离 macOS 执行环境和可追溯的目标架构 helper 安装夹具。文件拒绝、专用管道和进程回收均未验证。
- **helper 接线。** 当前 macOS 产物声明缺独立 helper 接入。任何动态验收候选需提供拟实际使用的受限启动器及其签名身份规则，才能验证准入、失败关闭和停止回收。普通 stdio 成功和直接子进程退出仅能覆盖各自的局部断言。

## 非阻断项

- 协议协商、有界帧、合成载荷和宿主分页可作为 macOS 夹具的共用功能。Windows 夹具的安装路径、额外 fd 或管道、退出和清理观察项可以沿用，平台隔离结果按原平台保留。 [候选入口](../src-tauri/db-agent-candidate/src/main.rs#L41) · [传输](../src-tauri/src/services/database_agent/transport.rs#L17) · [Windows 夹具复验](db-step-36b-windows-3b-review-result.md)
- macOS 15 作为首轮候选。Developer ID、公证票据、Gatekeeper、正式升级、最低支持版本以及真实 Keychain 和网络边界仍未验证。缺预签名且已贴票据的合规样本时，App Sandbox 合成夹具可单独取得有限结论，发行信任继续挂起。 [Host-G 能力矩阵](db-step-36b-host-g-implementation-result.md#L30)

## 第三批 · 动态恢复条件与判据

恢复前需要已登记且获准使用的隔离 macOS、普通测试账号、离线校验工具、可追溯的惰性 helper 安装夹具及受限启动器。建议 Apple Silicon 和 Intel 各跑一次原生 macOS 15。仅有单一架构时按实测架构给出阶段结论。登记工具恢复后沿用任务书的 `list_project_tasks` → 按需 `scan_project_tasks` → `resolve_and_start_task` → `stop_project_task` 流程。

1. **包与身份。** 在同一架构分别核对 DMG 内的 APP 和 updater 归档解包后的 APP。记录 SHA-256、包内相对路径、运行架构、Mach-O 最低部署目标和 `Info.plist` 声明，核对实际启动的 helper 与包内样本相符。外层 APP 和 helper 分别检查签名完整性，另以启动器的预期身份要求或受控夹具固定摘要检查来源。读取 helper 实际生效的 entitlements，确认独立 App Sandbox、权限最小且无多余网络、Keychain 访问组或主应用授权。加入签名结构有效但身份不符的合成样本，检验提前拒绝。Developer ID、公证票据和 Gatekeeper 用获准的预签名、已贴票据样本作离线检查，判据无法判定时记录未验证。
2. **文件和 fd。** 在隔离根布置合成 HOME、应用数据和同级文件，先记录同一普通账号对照的访问成功，再验证受限 helper 打开及越界创建失败，并在专属许可目录完成写、读、删。覆盖同级目录及链接指向隔离根外合成文件的拒绝。父进程预先打开无关合成文件和管道，逐项核对 helper 的继承结果，记录 RPC 请求应答和关闭后的 EOF。独立检查 EOF 与进程存活状态。
3. **有限时间回收与拒绝准入。** 用单调时钟对正常退出、显式停止、无应答、测试宿主异常退出和 helper 父进程先退出分别计时。异常退出由独立观察者记录整个进程域的存活成员、RPC EOF 与工作区清理。缺 helper、错架构、无效签名、身份错误、无有效沙箱或清理超期时验证拒绝或持续隔离，排除普通子进程回退和过早重启。每条记录产物摘要、OS build、运行架构、权限、工具版本、命令、退出码、耗时和实际断言。

本次动态证据为零。第 08 项及既有通过步骤沿用原裁决。参考技能为 `database-ops`、`check`、`tauri-packaging`、`security-permissions`。

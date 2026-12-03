# 36B-Linux-1 实施与环境核验

## 结论

**本机没有可用的隔离 Linux 环境，本批不交付或启用 Linux 启动候选，建议暂缓并否决本步动态验收。** 本机为 Windows 11，唯一 WSL 发行版是已停止的 Docker Desktop 内部发行版，Docker 引擎也未运行。没有安装或启动系统组件，没有访问真实凭据、数据库、网络或服务器。生产入口保持关闭。

基线 HEAD 为 `dfc1aad`，分支为 `opspub`。工作区已有多项未提交和未跟踪改动，本批仅新增本回执文件，没有修改源码、配置、任务台账或其他已有文件。

## 环境实测

| 检查 | 实测结果 |
| --- | --- |
| 操作系统 | Microsoft Windows 11 Home，版本 `10.0.26300`，Build `26300`，x64。 |
| WSL 发行版 | `wsl.exe --list --verbose` 仅列 `docker-desktop`，状态 `Stopped`，WSL 版本 `2`。没有 Ubuntu 或其他可用 Linux 用户发行版。 |
| Docker | `docker info --format '{{.OSType}}|{{.OperatingSystem}}'` 无法连接 `npipe:////./pipe/dockerDesktopLinuxEngine`，退出码 `1`；`com.docker.service` 为 `Stopped`。 |
| Linux 虚拟化/沙箱工具 | `bwrap`、`bubblewrap`、`firejail`、`qemu-system-x86_64`、`qemu-system-aarch64`、`vboxmanage`、`vmrun`、`multipass`、`podman` 均未找到。Docker CLI 存在，但 daemon 不可用。 |
| Hypervisor | `Win32_ComputerSystem.HypervisorPresent=True`；`vmcompute` 为 `Stopped`，`WslService` 为 `Running`。仅检测到 hypervisor 不构成可用 Linux 隔离环境。 |
| 可选 Windows 功能查询 | `Get-WindowsOptionalFeature -Online` 对三个目标功能均返回“需要提升权限”；功能启用状态未验证。本批不请求提权。 |
| 项目任务工具 | 当前工具目录未发现 `list_project_tasks`、`scan_project_tasks`、`resolve_and_start_task` 或 Linux/容器环境管理接口。没有启动项目或桌面应用。 |

## 评估依据

- `.github/workflows/release.yml` 声明 Linux 构建目标为 `ubuntu-22.04`，打包 `deb,appimage`。构建步骤列出的系统包有 `libwebkit2gtk-4.1-dev`、`libayatana-appindicator3-dev`、`librsvg2-dev`、`patchelf`、`build-essential`、`curl`、`wget`、`file`、`libssl-dev`、`libxdo-dev`。这些是 CI 构建依赖，不代表本机安装或沙箱依赖已满足。
- `.agent-pipeline/db-step-36b-host-g-implementation-result.md` 将首批 Linux 验收环境建议为 Ubuntu 22.04 x86_64 桌面、WebKitGTK 4.1 和可用的会话 Secret Service。目标还需验证用户/挂载/网络 namespace、`no_new_privs`、seccomp 或等效控制、cgroup v2 或等效进程域，以及 fd、目录、D-Bus 和进程回收边界。
- `.agent-pipeline/db-step-36b-host-g-review-result.md` 记录项目当前没有 Linux 受限启动器或动态隔离证据，Linux 生产入口应保持阻断。
- 任务列出的 36B-Host 现有 Broker 与协议仍是候选集成边界。本机缺少 Linux，无法在目标平台编译、运行或验证独立 helper，因此本批不新增猜测性的 Linux 启动代码。

## 命令与退出码

下列命令均在本机只读执行，未调用外部网络或服务器。PowerShell 的原生命令错误与报告的本机读数一并保留。

| 命令 | 退出码/结果 |
| --- | --- |
| `git status -s; git branch --show-current; git rev-parse --short HEAD` | `0`；分支 `opspub`，HEAD `dfc1aad`，工作区存在任务开始前的既有改动。 |
| `Get-Content -Raw -Encoding UTF8 .agent-pipeline/db-step-36b-linux-1-implementation.json` | `0`；读取任务范围成功。 |
| `Get-CimInstance Win32_OperatingSystem \| Select-Object Caption,Version,BuildNumber,OSArchitecture \| Format-List` | `0`；Windows 11 Home / `10.0.26300` / `26300` / 64-bit。 |
| `wsl.exe --list --quiet` | `0`；仅输出 `docker-desktop`。 |
| `wsl.exe --list --verbose` | `0`；`docker-desktop` 为 `Stopped`、WSL 2。 |
| `docker info --format '{{.OSType}}\|{{.OperatingSystem}}'` | `1`；无法连接 Docker Desktop Linux engine named pipe。 |
| `Get-Service com.docker.service` | 查询成功；服务 `Stopped`，启动类型 `Manual`。 |
| `podman info --format '{{.Host.OS}}\|{{.Host.Arch}}'` | `1`；`podman` 命令不存在。 |
| `Get-Command bwrap,bubblewrap,firejail,qemu-system-x86_64,qemu-system-aarch64,vboxmanage,vmrun,multipass,podman` | 检查结果均缺失。 |
| `Get-CimInstance Win32_ComputerSystem \| Select-Object HypervisorPresent,Model \| Format-List` | `0`；`HypervisorPresent=True`，型号 `21AHA017CD`。 |
| `Get-Service vmcompute,hns,LxssManager,WslService` | 查询结果中 `hns`、`WslService` 为 `Running`，`vmcompute` 为 `Stopped`；未列出的服务未报告状态。 |
| `Get-WindowsOptionalFeature -Online -FeatureName <name>`（`VirtualMachinePlatform`、`Microsoft-Hyper-V-All`、`Containers-DisposableClientVM`） | 三项查询均因当前进程未提升而拒绝，启用状态未验证。 |
| 工具目录筛选 `list_project_tasks`、`scan_project_tasks`、`resolve_and_start_task`、Linux/容器/虚拟机工具 | 未发现匹配工具；只读目录检查完成。 |

## 可恢复条件与最小验证路径

恢复本步需要提供已存在且获准使用的隔离 Linux 环境，不需要在本机临时安装或配置共享服务。建议以仓库已声明的 Ubuntu 22.04 x86_64 桌面为首轮目标，并记录镜像/系统版本、内核、架构、运行用户、会话和隔离后端版本。桌面会话中的 Secret Service 仅用于合成可用性检查，不读取或创建真实凭据。

环境就绪后，基于独立 helper 和合成夹具验证以下项目：

1. 启动前检查 namespace、`no_new_privs`、seccomp 或等效策略、进程域控制及合成 Secret Service 前置条件。任一缺失都返回固定错误，且不创建普通同权限子进程作为回退。
2. 用专用 RPC 管道启动 helper，记录父子双方 fd 清单，证明只有所需管道可继承，其他合成 fd 不可用。
3. 将 helper 工作目录限制到每次启动独立的合成临时根，证明它无法读取合成宿主文件、HOME/应用数据库夹具和合成 D-Bus/Secret Service socket，并验证只读资源挂载边界。
4. 验证正常退出、显式取消、父进程先退出和多代合成子进程停止；确认进程域退出、管道关闭、临时目录清理。清理失败需保持会话隔离且阻止重启复用。
5. 单独检查缺安全前置条件、错误身份、目录创建失败、取消超时和清理失败时的关闭行为。记录每条命令、退出码、PID/进程域、fd、文件可达性和清理结果。

以上为恢复后的验证计划，不是本机已执行或通过的测试。构建系统包列表仅按仓库 CI 工作流核对，沙箱后端和 Secret Service 的版本/运行状态尚未实测。

## 未验证与建议

- Ubuntu 22.04 内核和发行版最低版本、Linux helper 编译、启动和取消、专用 fd、namespace、seccomp/Landlock、cgroup/systemd 进程域、目录挂载、合成文件/D-Bus 拒绝、Secret Service 条件及失败关闭均未验证。
- DEB/AppImage 安装态、包内 helper、签名/完整性、升级/卸载、网络隔离、真实凭据隔离、真实数据库/驱动、生产 Agent 调用链和审计均未验证。本任务禁止访问的真实资源没有被访问。
- **建议裁决：本机环境门未满足，拒绝本步 Linux 动态实现验收并保持 Linux 生产 Agent 入口关闭。** 提供现成隔离 Ubuntu 环境后，重新执行上述合成验证；在取得完整证据前不得将 CI 的 Ubuntu 构建矩阵视为 Linux 沙箱支持证明。

## 文件变更与版本控制

- 新增：`.agent-pipeline/db-step-36b-linux-1-implementation-result.md`。
- 未修改 Rust/前端源码、配置或其他已有文件。
- 未暂存、未提交、未推送。

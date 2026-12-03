# OpsPub 36B-Linux-1 独立验收

## 推荐裁决

**接受静态环境核验报告。当前轮次的 Linux 动态验收建议否决并挂起，建议保持 Linux 生产 Agent 入口关闭。** 本次在基线 `dfc1aadc8bb23bc152baa9e425f5bb8f9ea5e7e1` 上复核了 Windows 宿主、当前用户的 WSL、Docker 本地端点和仓库 CI 配置。在获准核查的范围内，未确认有可执行受限启动合成夹具的隔离 Linux 目标。静态报告可作为实施任务允许的缺环境回执归档，受限启动候选及运行证据仍待交付。

验收依据为数据库与中间件扩展通用验收清单、36B-Linux-1 实施任务和回执、Host-G 的 Linux 批次，以及任务台账第 36、39 项。 [验收清单](review-checklist.md#数据库与中间件扩展通用验收) · [实施任务](db-step-36b-linux-1-implementation.json) · [实施回执](db-step-36b-linux-1-implementation-result.md) · [Host-G 验收](db-step-36b-host-g-review-result.md#平台能力矩阵) · [任务台账](../docs/tasks/active/task-20261201-database-middleware-expansion.md#L314)

## 独立实测

| 检查命令或查询方式 | 退出码与读数 |
| --- | --- |
| `git rev-parse HEAD 'dfc1aad^{commit}'` | `0`。两个值均为 `dfc1aadc8bb23bc152baa9e425f5bb8f9ea5e7e1`。 |
| `Get-CimInstance Win32_OperatingSystem`、`Get-CimInstance Win32_ComputerSystem` | 查询成功，探测脚本退出 `0`。Windows 11 Home，`10.0.26300`，Build `26300`，64 位，`HypervisorPresent=True`。 |
| `wsl.exe --list --quiet`、`wsl.exe --list --verbose` | 各自退出 `0`。当前用户仅列出 `docker-desktop`，详情为 `Stopped`、WSL `2`。 |
| `Get-Service -Name` 逐项查询 | 探测脚本退出 `0`。`com.docker.service`、`vmcompute` 均为 `Stopped`，`hns`、`WslService` 均为 `Running`，未返回 `LxssManager` 或 `vmms`。 |
| `Get-Command docker.exe -CommandType Application`、`[System.IO.Directory]::GetFiles('\\.\pipe\')`、`Get-Process` | 探测脚本退出 `0`。检测到 Docker CLI。`dockerDesktopLinuxEngine`、`docker_engine`、`dockerDesktopWindowsEngine` 三个常见本地命名管道均未出现。按 `Docker Desktop`、`com.docker.backend`、`com.docker.proxy`、`dockerd`、`containerd`、`vmmemWSL` 筛选，进程匹配数为 `0`。 |
| `Get-Command` 逐项查询沙箱、虚拟机、容器及 CI 工具 | 探测脚本退出 `0`。未找到 `bwrap`、`bubblewrap`、`firejail`、`qemu-system-x86_64`、`qemu-system-aarch64`、`vboxmanage`、`vmrun`、`multipass`、`podman`、`nerdctl`、`Get-VM`、`act`、`act_runner`、`gitlab-runner`。检测到 `gh`。当前会话工具目录未发现项目任务或容器管理接口。 |
| `Get-Service`、`Get-Process` 筛选本机 CI runner | 探测脚本退出 `0`。GitHub Actions、Gitea、GitLab 和 Azure Pipelines 常见 Windows runner 服务名与进程名匹配数分别为 `0`。结论限于本机常见名称筛选。 |
| `Get-WindowsOptionalFeature -Online -FeatureName <name>`、`Get-CimInstance Win32_OptionalFeature` | 三次前者查询均报 `The requested operation requires elevation.`，外层捕获错误后退出 `0`。后者查询成功，`VirtualMachinePlatform` 返回 `InstallState=1`（已启用），未列出 `Microsoft-Hyper-V-All` 和 `Containers-DisposableClientVM`，后两者启用状态未验证。 |
| `git ls-tree -r --name-only dfc1aad -- .github/workflows`、`git show dfc1aad:.github/workflows/release.yml`、`git grep` 定向检索工作流 | 前两条各退出 `0`。基线只有 `release.yml`，Linux 发布矩阵声明 `ubuntu-22.04` 与 `--bundles deb,appimage`，列有 WebKitGTK 4.1 等打包依赖。检索 `bwrap`、`unshare`、`seccomp`、`dbus-run-session`、`cgroup`、`36b-linux`、`self-hosted` 等标记退出 `1`，无匹配。工作流中未找到本步隔离验证作业或项目自托管 runner 声明。 [发布矩阵](../.github/workflows/release.yml#L66) · [Ubuntu 依赖](../.github/workflows/release.yml#L115) |

## 阻断项

- **缺少已确认可用的隔离 Linux 目标。** 当前用户没有可直接使用的 WSL Linux 用户发行版。Docker 的本地端点和进程读数支持当前无可用标准引擎的判断，容器清单和容器内隔离能力未验证。本机 CI runner 未检出，仓库工作流提供 Ubuntu 发布构建定义，远端 runner 可用性未验证。
- **缺少受限启动动态证据。** 候选 helper 的编译、受限身份与内核隔离能力、RPC 专用管道及无关 fd、独立工作目录和挂载边界、合成宿主文件与合成 D-Bus/Secret Service 端点访问拒绝、正常退出和取消时进程域回收、前置条件缺失时的失败关闭均未验证。

## 非阻断项

- 实施回执的 `docker info` 退出 `1` 属于实现方实测。独立复验的 Docker CLI 探测脚本因包含清除当前进程环境变量的 `Remove-Item` 被本机 `PreToolUse` 规则拦截，脚本未执行，没有独立的 `docker info` 退出码。独立证据来自本地命名管道、服务及进程查询。
- 本轮复核补充确认了 `VirtualMachinePlatform` 已启用。Hypervisor 读数与 Windows 功能查询属于宿主状态，其他用户的 WSL、未登记 VM 和非标准容器端点仍未验证。
- Ubuntu 22.04 x86_64 桌面是 Host-G 推荐的首轮候选。最低内核与发行版版本、具体沙箱后端能力和安装态均未验证。远端 CI 的镜像、排队及运行状态也未验证。本轮涉及的 Linux 构建信息来自基线工作流。 [Host-G 实施矩阵](db-step-36b-host-g-implementation-result.md#windowslinuxmacos-能力矩阵)

## 恢复动态验收的条件

待已有且获准使用的隔离 Linux 目标可用，在同一环境记录发行版、内核、架构、运行身份和候选沙箱设施版本。执行独立 helper 与合成夹具，留存上述动态项目的命令、退出码、fd、访问结果、进程域和清理证据。缺少必要安全能力时需能观察到明确拒绝启动。

本次查询限于本机状态和工作区文件，未启动服务、容器、WSL 发行版或 CI 作业，未访问远端、真实凭据或数据库。交付物为本验收回执。

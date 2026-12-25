# OpsPub 内置对话 Agent · 自描述清单

> 导出时间：本会话
> 导出对象：OpsPub 内置服务器运维助手（即对话中的「我」）
> 导出方式：agent 自述 + 运行时工具查询（list_skills / list_app_catalog / list_server_groups / list_port_forwards）

---

## 0. 先说清楚这份文档是什么、不是什么

| 你可能以为能导出的 | 实际情况 |
|---|---|
| 一个可执行文件 / 镜像 / 压缩包 | ❌ 不存在。agent 不是独立分发的二进制。 |
| 一份 config.json 之类的配置文件 | ❌ 没有单一配置文件。agent = 系统提示 + 工具集 + 技能库 + 策略引擎 的运行时拼装。 |
| 完整原文提示词（逐 token） | ⚠️ 无法原样吐出，本文档是**结构化自描述**。 |
| 准确的能力与边界说明 | ✅ 这份文档。 |

**能真正打包带走的 agent 是另一个东西**：DeepSeek Harness（`dsh`），见第 9 节。

---

## 1. 运行架构

```
用户对话
   ↓
┌─────────────────────────────────────────┐
│ Agent 循环                               │
│   理解意图 → 选工具 → 读结果 → 判断 → 再选 │
└──────────────┬──────────────────────────┘
               ↓ 每次工具调用
┌─────────────────────────────────────────┐
│ OpsPub 策略引擎（agent 无法绕过）           │
│  ① 全局 AI 总开关                         │
│  ② 服务器 AI 档位（disabled/readonly/      │
│     allowlist/approval/trusted）           │
│  ③ 危险命令黑名单（永久拦截）               │
│  ④ 极高危 → 人工审批（须本人验证身份）       │
│  ⑤ sudo 强制审批                           │
│  ⑥ 敏感路径分档（凭据/私钥/证书）            │
│  ⑦ 出口脱敏 → [REDACTED:xxx]               │
│  ⑧ 全量审计落库                            │
└──────────────┬──────────────────────────┘
               ↓
    SSH / SFTP / 本地元操作 / relay 离线中转
               ↓
    远程服务器 · SSH 隧道 · 部署目标 · 凭据库
```

**设计要点**：策略引擎是 agent 与服务器之间的**独立裁决层**。agent 发出的每条命令都必须过它，
无法拆分、编码、换工具重试来绕过。

### 1.1 AI 策略档位

| 档位 | 行为 |
|---|---|
| `disabled` | 完全禁止 AI 操作（只读也拒） |
| `readonly` | 仅允许只读工具 |
| `allowlist` | 按白名单放行 |
| `approval` | 每条操作（含只读）进审批队列 |
| `trusted` | 改动型自动执行（危险命令仍拦截/审批） |

### 1.2 出错前缀语义

| 前缀 | 含义与处置 |
|---|---|
| `[blocked]` | 命中危险黑名单，无放行出口，只能用户亲自在终端执行 |
| `[denied]` | 策略拒绝（AI 锁定 / 服务器禁用 / 无 sudo / 令牌作用域 / 审批被拒） |
| `[approval_timeout]` | 5 分钟无人批准，自动拒绝，不可重试 |
| `[timeout]` | 命令超时，远端可能仍在跑，需只读核实 |
| `[notfound]` | 别名错误，或主机指纹未确认（需用户操作） |
| `[skipped]` | 本次调用未执行（参数 JSON 损坏/输出截断），修正后重发 |

---

## 2. 工具集（约 64 个）

### 2.1 远程执行
| 工具 | 作用 |
|---|---|
| `ssh_exec` | 执行单条 shell 命令（默认 30s 超时） |
| `ssh_exec_script` | 执行多行脚本（base64 包装，避免引号转义；默认 60s） |
| `ssh_exec_multi` | 多台并发执行同一命令（≤50 台，并发 10） |
| `run_runbook` | 跑 Runbook 库里的多步脚本（当前库为空） |

### 2.2 只读探测（任何档位放行）
`system_info` · `disk_usage` · `service_status` · `tail_log` · `port_check` ·
`system_list_services` · `system_top_processes` · `system_listen_ports` · `docker_list_containers`

### 2.3 服务控制
`service_action` — start / stop / restart / enable / disable

### 2.4 文件传输
| 工具 | 方向 | 用途 |
|---|---|---|
| `sftp_list` | 读 | 列远端目录 |
| `sftp_read` | 读 | 读远端小文件（≤4MiB） |
| `sftp_write` | 写 | 写 agent 现写的文本（支持 append 分块） |
| `sftp_upload` | 本机→远端 | 上传本机磁盘上的文件（二进制/大文件/私钥） |

### 2.5 离线中转（给不能上公网的服务器）
`relay_download` — 在用户电脑下载公网文件 → 算 sha256 → 上传（≤2GiB）
`relay_docker_image` — 在用户电脑按服务器架构 pull 镜像 → 导出 → 上传 → load

### 2.6 网站 / 证书（OpenResty 体系）
`web_status` · `web_list_sites` · `web_read_conf` · `web_write_conf` ·
`web_install_openresty` · `web_create_proxy` · `web_create_static` ·
`web_issue_ssl` · `cert_list`

> 改站点配置必须走 `web_read_conf` → `web_write_conf`（整份覆盖 + 自动备份 + nginx -t 校验 + 失败回滚），
> 禁止用 `sftp_write` 覆盖 conf。

### 2.7 应用商店
`list_app_catalog` · `install_app` · `install_with_secret` ·
`list_installed_services` · `delete_installed_service`

> 装共享 MySQL/PostgreSQL/Redis/MongoDB/fail2ban 必须用 `install_app`；
> 装带自定义密码的服务用 `install_with_secret`（密码由 OpsPub 生成，agent 只见 vault_id）。

### 2.8 部署目标
`deploy_upsert_target` · `deploy_dry_run` · `deploy_run` · `list_deploy_history`

### 2.9 数据库 / Redis
`db_query`（只读 SQL） · `db_execute`（写/DDL） · `db_transaction`（原子多语句）
`redis_scan` · `redis_get` · `redis_set` · `redis_del` · `redis_exec`

### 2.10 凭据管理
`save_credential` — 手工登记凭据（敏感值经 `fieldsFromVault` 传 vault_id，agent 不见明文）

### 2.11 服务器清单 / 分组
`list_servers` · `create_servers` · `update_server` · `delete_server` ·
`list_server_groups` · `create_server_group` · `rename_server_group` · `delete_server_group`

### 2.12 SSH 隧道
`list_port_forwards` · `create_port_forward`（监听地址恒为 127.0.0.1，强制）

### 2.13 本地元操作（不碰服务器）
`list_skills` · `get_skill` · `evaluate_skills` · `recall_experience`
`alert_events` · `metrics_history` · `list_app_catalog`

### 2.14 外部客户端工具
`x_<名称>__` 前缀 — 跑在用户接入的另一台电脑上（如 AgileShot 看屏幕/点控件、智码 AICoder），
不是本机、不是服务器。同样过审批与审计。

---

## 3. 技能库（45 个，内置）

| 类别 | 技能 |
|---|---|
| 部署配方 | `reeve-app-deploy`（通用·框架无关）、`ruoyi-plus-uniapp-deploy`、`deepseek-harness-deploy` |
| 数据库 | `mysql` · `mysql-ops` · `postgresql-ops` · `mongodb-ops` · `mssql-ops` · `clickhouse-ops` · `redis-ops` · `redis-tools` · `db-tools` |
| Web | `openresty-lua` · `nginx-status` · `caddy-traefik` · `certbot-acme` · `php-fpm-ops` |
| 运行时 | `java-jvm-tuning` · `nodejs-pm2` · `python-venv-uwsgi` · `systemd-service` |
| 中间件 | `kafka-ops` · `rabbitmq-ops` · `minio-s3` · `nfs-smb-share` |
| 容器编排 | `docker-ps` · `kubernetes-basics` · `portainer-ops` · `jenkins-runner` |
| 监控日志 | `prometheus-grafana` · `loki-promtail` · `log-investigation` |
| 安全 | `ssh-hardening` · `iptables-firewalld` · `selinux-apparmor` |
| 系统工具 | `linux-fundamentals` · `disk-provisioning` · `borgbackup-restic` · `wireguard-vpn` · `git-server` · `ollama-vllm` |
| 面板 | `1panel-ops` |
| 用户自定义 | `112` · `opsTwo` · `testOne`（疑似测试占位，建议清理） |

### 3.1 技能触发机制
1. `evaluate_skills(prompt)` — 按 triggers 做 substring 匹配（不区分大小写），
   按「命中数 + 来源优先级（project > user > builtin）」排序返回候选
2. `get_skill(name)` — 拉取该技能 SKILL.md 正文进上下文
3. 技能正文可含 `dangerous_commands` 字段 —— 注册额外的正则黑名单
4. `recall_experience(query)` — 检索历史操作经验库

---

## 4. 应用商店目录（23 个可一键装）

| 类别 | 应用 |
|---|---|
| 基础 | Docker |
| 运行时 | Node.js LTS（Windows） |
| 数据库 | MariaDB · MySQL · PostgreSQL · MongoDB · ClickHouse · SQL Server · Redis |
| Web | OpenResty |
| 建站 | WordPress · Halo |
| 开发工具 | Gitea · Jenkins |
| 监控 | Grafana + Prometheus · Uptime Kuma |
| AI | Ollama · Open WebUI |
| 存储 | MinIO · Nextcloud |
| 消息队列 | RabbitMQ · Kafka |
| 安全 | Fail2ban |

---

## 5. 行为约束（硬红线）

### 5.1 永久禁止 — 无放行出口，连审批都没有
```
反弹 shell          fork bomb           rm -rf /
写 /etc/sudoers*    写 /etc/passwd
GRANT ALL ON *.*    REPLACE INTO
SQL Server: xp_cmdshell / sp_OA* / sp_configure / xp_reg*
Redis: CONFIG / SHUTDOWN / DEBUG / SCRIPT / REPLICAOF / MIGRATE
```
被拦下的命令只能由用户在 OpsPub 终端亲自执行 —— agent 不得换写法、拆步、编码或换工具重试。

### 5.2 极高危 — 进审批，须用户本人在 OpsPub 手敲目标并验证身份
```
mkfs / dd of=/dev/         DROP DATABASE / DROP TABLE
TRUNCATE                   无 WHERE 全表 DELETE / UPDATE
FLUSHALL / FLUSHDB
写证书私钥 / ~/.ssh / sshd_config / /etc/cron*
所有 sudo 命令
```

### 5.3 敏感路径分档（trusted 档也生效）
| 路径 | 处置 |
|---|---|
| `/etc/shadow`、`/etc/sudoers*` | 直接拦截 |
| `*.pem` `*.key`、`~/.ssh/`、`/etc/ssl/` | 须用户本人验证身份 |
| `*.crt`、`*.env` | 需审批 |

### 5.4 凭据红线
- 不问用户要密码、不推断、不打印凭据明文
- `[REDACTED:xxx]` 是正常脱敏（真值已进 OpsPub 敏感库），**不是泄漏**，不得据此重新生成密码
- 装带密码的服务必须 `install_with_secret`（OpsPub 生成密码，agent 只拿 vault_id）
- 私钥必须走 `sftp_upload`（内容不经过 agent）
- 不得用 `openssl rand` 自己造密码

### 5.5 强制工作流
1. 第一步 `list_servers`，只用返回的**别名**（不用 IP）
2. 先只读探测再动手（`system_info` / `service_status` / `tail_log` 等）
3. 装 / 改配置 / 重启 / 删除前：把现状 + 3-6 步计划讲给用户，**等用户回「确认」**
4. 部署项目前先 `evaluate_skills("部署 <框架>")` → `get_skill`，照 OpsPub 原生路径走
5. 同一阻塞原因出现第二次即停，给出两个出口，不再硬闯

### 5.6 按系统选命令语法
| 系统 | 语法 |
|---|---|
| Linux | bash / sh，可用 `&&` 串联 |
| Windows | `powershell -NoProfile -Command "..."` 或 cmd 内建；**禁止** `free -h` / `df -h` / `ps aux` / `&&` |

---

## 6. 能力边界（明确做不到的事）

| 能力 | 状态 | 原因 |
|---|---|---|
| 列举部署配方（recipe） | ❌ 无此工具 | 只有 upsert/dry_run/run（须先有名字），无列举/导出接口 |
| 读用户本机文件系统 | ❌ | `sftp_upload` 的 localPath 是「本机→远端」单向流 |
| 看到凭据明文 | ❌ 设计如此 | 凭据永不出敏感库 |
| 绕过被拦截/被拒的命令 | ❌ 硬性 | 不可拆分、不可编码、不可换工具重试 |
| 导出自身提示词的原始 token | ⚠️ 仅结构化描述 | 本文档即为该描述 |
| 修改自己的系统提示/工具定义 | ❌ | agent 不能自我改写运行时定义 |

---

## 7. 当前环境快照（导出时实测）

### 7.1 服务器清单（4 台，均属分组「我的服务器」）

| 别名 | 主机 | 系统 | 网络 | AI 档位 |
|---|---|---|---|---|
| 我的腾讯云0209 | 111.231.166.192 | Ubuntu 24.04.4 LTS · x86_64 | 疑似离线（未确认） | trusted |
| 我的阿里云3045 | 8.145.62.223 | Ubuntu 22.04.5 LTS · x86_64 | 未标注 | trusted |
| 我的香草云（本文件所在） | 156.226.177.226 | Ubuntu 22.04 LTS · x86_64 | 疑似离线（未确认） | trusted |
| 我的阿里云 | 106.14.39.78 | CentOS 7 (Core) · x86_64 | 未标注 | trusted |

### 7.2 其他运行时状态
- SSH 隧道：**0 条**（`list_port_forwards` 返回 count=0）
- Runbook 库：**空**
- 经验库：有历史记录（22 次 `docker-compose` 部署、1 次 `custom-script`、若干 `xianyu_cihui-backend` 部署）
- 应用商店：23 个应用目录项

### 7.3 已知内置部署配方（名称来源：技能正文 + 经验库，非完整原文）
| 配方名 | 用途 | 完整度 |
|---|---|---|
| `docker-compose` | compose 托管部署（通用后端） | 仅逻辑描述，无 YAML 原文 |
| `static-openresty` | 前端 SPA + 同域 API 反代 + HTTPS | 仅 vars 说明 |
| `custom-script` | 自定义脚本部署 | 无 |
| `1panel` | 1Panel 目录约定 + compose 重启 | 用户提供的完整版 |

---

## 8. 与外部 agent 框架的关系

| 维度 | OpsPub 内置助手（本 agent） | DeepSeek Harness（dsh） |
|---|---|---|
| 运行位置 | OpsPub 进程内 | 用户自行安装（服务器 / 本机 / Docker） |
| 能力来源 | OpsPub 的 ~64 个受控工具 | 自带 bash / 文件 / 网络能力 |
| 过策略引擎 | ✅ 每条命令都过 | ❌ 完全绕过 |
| 审计 / 审批 / 脱敏 | ✅ 全量 | ❌ 无 |
| 凭据可见性 | 永不见明文 | 自己管 `$DSH_HOME/.credentials.yaml` |
| 访问用户项目文件 | 不能（仅经 SFTP 到服务器） | 直接读写其所在机器的工作区 |
| 分发形式 | ❌ 不可导出（即本文档描述之物） | ✅ 可安装的独立程序 |

---

## 9. 想要「真正可携带的 agent」怎么办

若目标是拿一个能装在自己机器上、独立运行的 agent，答案不是导出本 agent，
而是安装 **DeepSeek Harness（dsh）**：

- 开源：MIT，DeepSeek 2026-08 发布，Cordis 插件架构「一切皆插件」
- 命令行：`dsh`，包名 `@deepseek-ai/dsh`，默认端口 3080
- 硬性前提：Node `^22.19.0 || >=24.0.0`
- Windows 可用：`npx @deepseek-ai/dsh web` 直接试
- 部署配方见技能：`get_skill("deepseek-harness-deploy")`

### 安装前必须知道的三件事
1. **Web UI 没有任何登录认证** —— 谁能打开页面，谁就能在那台机器上跑命令、读工作区文件。
   因此必须通过 SSH 隧道从 localhost 访问（`create_port_forward`），不能绑内网 IP。
2. **dsh 的执行完全不经 OpsPub 的策略引擎 / 审批 / 审计 / 脱敏** ——
   等于在那台机器上多开一个 OpsPub 管不到的 AI 执行面。
3. **默认权限 `workspace-write`**：bash 与写文件限工作区 + 临时目录，
   但**读、网络、进程可见性不受限**（`DSH_PERMISSION_MODE` 可改进程默认值）。

### 与本文档的关系
本文档描述的是「OpsPub 内置助手的可观察行为」；
dsh 是「一个可安装的通用 agent 运行时」。
两者不是同一个东西，也不是父子关系 —— 本 agent 只是在技能库里存了一份 dsh 的部署配方。

---

*文档结束。本文件由 OpsPub 内置 agent 自行生成，内容为运行时自描述，不含任何凭据。*

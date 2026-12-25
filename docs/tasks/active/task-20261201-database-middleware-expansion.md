# 任务：数据库与中间件扩展平台

**状态**: 🟢 进行中
**创建时间**: 2026-12-01
**更新时间**: 2026-12-01
**Git 分支**: opspub
**相关参考**: [DBX](https://github.com/t8y2/dbx)
**当前进度**: 7 / 45 项完成

---

## 需求描述

在 OpsPub 当前数据库连接能力的基础上，增加常用 SQL 数据库、非关系型数据库和中间件连接与操作能力。目标是建立可持续扩展的资源接入平台，不直接复制 DBX 的前端或完整运行时。

当前基础能力包括 SQLite、MySQL/MariaDB、PostgreSQL、Oracle、SQL Server、Redis、MongoDB、ClickHouse，以及连接测试、SSH 隧道、凭据管理、数据库对象树、SQL 查询、表结构、字段操作和导出。

本任务必须保持以下约束。

- 凭据继续由系统凭据管理器保存，前端和 Agent 不接收长期明文密码。
- 数据库查询和中间件操作继续通过 Rust Commands → Services → 适配器执行。
- 只读、写入、破坏性操作分离，写入继续经过生产保护、策略、审批和审计。
- 不支持的能力必须在界面明确显示，不得显示一个按钮后再返回笼统的“暂不支持”。
- 旧连接数据和旧 API 保持兼容，升级后不要求用户重新输入密码。
- 第一阶段不追求 100 多种类型，优先完成常用 SQL、Redis/MongoDB 能力补全和核心中间件观测。

---

## 方案设计

### 方案 A：全部使用 Rust 原生驱动

- **描述**: 每种数据库和中间件在 Rust 适配器层直接接入对应 crate。
- **优点**: 凭据、超时、取消、审计和打包链路统一，运行时依赖少。
- **缺点**: 驱动数量和方言差异会快速增加，长尾数据库维护成本高。
- **适用范围**: DuckDB、Elasticsearch/OpenSearch、Kafka、RabbitMQ、NATS、Consul、ZooKeeper 等优先类型。

### 方案 B：全部使用外部 Agent 或 JDBC

- **描述**: OpsPub 启动受控 Agent，数据库驱动运行在 Agent 中，通过 JSON-RPC 返回统一结果。
- **优点**: 接入 DB2、达梦、KingbaseES 和其他 JDBC 数据源较快。
- **缺点**: 需要处理 Agent 下载、版本、启动、崩溃、凭据引用、跨平台运行时和签名。
- **适用范围**: 长尾数据库和暂时没有稳定 Rust 驱动的类型。

### 最终选择

采用“原生 Rust 驱动 + 受控 Agent”混合方案。

1. 常用类型优先原生接入，保证安全策略和运行稳定性。
2. 长尾 SQL 数据库通过 Agent 扩展，避免把所有 JDBC 驱动编译进主程序。
3. Agent 只能使用一次性 `connection_ref`，不得读取 OpsPub 的凭据文件或绕过后端策略。
4. UI、连接模型和能力矩阵保持统一，数据库与中间件按资源类别展示自己的操作界面。

---

## 目标资源范围

### 第一优先级 SQL 数据库

- DuckDB
- TiDB
- OceanBase MySQL 模式
- Doris
- StarRocks
- openGauss
- GaussDB

### 第二优先级 SQL 数据库

- 达梦 DM
- KingbaseES
- DB2
- CockroachDB
- H2

### 第一优先级非关系型数据库

- Elasticsearch
- OpenSearch
- Redis 能力补全
- MongoDB 能力补全
- DuckDB 分析查询和文件数据库

### 第一优先级中间件

- Kafka
- RabbitMQ
- MQTT

### 第二优先级中间件和基础设施

- NATS
- Consul
- ZooKeeper
- MinIO
- CouchDB

---

## 统一资源模型

将现有 `DatabaseConnection` 逐步扩展为兼容资源连接模型。第一阶段不删除旧字段，使用兼容字段和能力快照逐步迁移。

```text
ResourceConnection
├── id / name / group
├── category: sql | key-value | document | search | message-queue | object-storage
├── engine / driver / mode
├── server_id / endpoint / database_or_namespace
├── credentials_ref
├── ssh_tunnel / tls_config
├── ai_policy / production_protection
├── capabilities
└── created_at / updated_at
```

统一适配器能力如下。

```text
test_connection
list_namespaces
list_objects
inspect_object
execute_read
execute_write
export
close
```

具体资源只声明自己支持的能力。SQL 数据库不应强制 Redis、Kafka 或 MinIO 实现表结构操作。

---

## 详细实现步骤

### 阶段 0：能力清单与兼容基线

- [x] 1. 建立本任务台账，冻结范围、架构路线和第一批资源。
- [x] 2. 盘点现有数据库模型、Commands、Services、前端 API 和数据库页面，记录旧字段与旧命令的兼容关系。
- [x] 3. 建立资源能力矩阵，逐项标记连接测试、命名空间、对象树、只读查询、写入、导出、结构操作和审批等级。
- [x] 4. 确认各数据库和中间件的 Rust crate、协议兼容性、许可证、Windows 构建要求和运行时依赖。
- [x] 5. 定义统一错误码、超时、取消、分页、脱敏、连接池和 Agent 错误映射。
- [x] 6. 定义资源分类、连接分组和能力快照的迁移格式，并补充旧数据兼容测试。

#### 现有实现盘点（2026-12-01）

| 层 | 已核实实现 | 兼容约束 |
|---|---|---|
| Rust 模型 | `DatabaseConnection` 持久字段为 id/name/server_id/engine/host/port/username/database_name/db_index/生产保护/SSH 隧道/AI 档位/时间戳；密码不在模型中。 | 新字段必须 serde default 或来自新表，旧连接反序列化和数据库查询不能要求新列。 |
| SQLite Schema | `database_connections` 在 v7→v8 创建，字段目前没有通用 category、driver、TLS 参数、分组或 capability JSON。 | 采用后续迁移，不重建或清空旧表，保留现有凭据条目名 `database-{id}`。 |
| Commands | 已有连接 CRUD、草稿/已保存连接测试、SQL 查询、数据库/表/字段/DDL、Redis key/value、Mongo collection/document 查询。 | 继续保留已注册 command 名和参数；新能力增加独立 command 或兼容扩展。 |
| Services | `DatabaseConnectionService` 承担校验、凭据读写、生产库判断和协议分发；部分操作使用 Rust crate，部分借助所选服务器 SSH 执行远端 CLI。 | 现有 SQL 风险判断依赖 SQL 前缀，新增写操作必须统一接入既有策略/审批/审计，不在前端授权。 |
| 前端 API | `src/lib/api/database.ts` 封装现有 invoke，engine 类型列出 9 个类型并保留 `| string`。 | 不能只收窄 TS union 导致旧连接无法编辑或展示。 |
| 页面 | 数据库主页面位于 `src/pages/workbench/views/DatabaseView.tsx`；数据库一级菜单页面是另一入口。主工作台已有 SQL、Redis、Mongo 专属区域和连接弹窗。 | 新资源应按 category 进入对应视图，不能把 Redis/MQ 对象塞进 SQL 表字段编辑器。 |
| 驱动/运行环境 | `Cargo.toml` 有 rusqlite、mysql、oracle-rs、tiberius；未发现 PostgreSQL、Redis、MongoDB、ClickHouse 原生 crate。上述若干类型现通过远端 `psql`、`redis-cli`、`mongosh`、`clickhouse-client` 执行。 | 需将“应用原生连接”和“远端 CLI 操作”区分呈现与验收，不能把远端客户端可用等同于桌面端内置驱动。 |

#### 当前能力矩阵（代码静态盘点，真实服务器联调尚未验证）

| 资源 | 连接测试 | 命名空间/对象 | 只读数据 | 写入 | 导出 | 结构/管理 | 当前执行方式及风险 |
|---|---|---|---|---|---|---|---|
| SQLite | 支持 | 库、表/视图、字段 | SQL 查询 | SQL；受生产保护前缀规则 | CSV/SQL 文件 | 字段增删、DDL | 本机 rusqlite；需继续确认策略闭环和文件权限。 |
| MySQL/MariaDB | 支持 | 库、表/视图、字段 | SQL 查询 | SQL；生产保护 | CSV/SQL 文件 | 字段增删、DDL | Rust mysql crate；已有 SSH 隧道路径。 |
| PostgreSQL | 支持路径 | 库、表/视图 | SQL 查询 | SQL；生产保护 | CSV/SQL 文件 | 部分结构查询/操作 | 远端 `psql`，依赖 SSH 目标机安装客户端，凭据经命令构造的脱敏和 shell 参数安全需专项审查。 |
| Oracle | 支持 | 服务名、对象查询 | SQL 查询 | SQL；生产保护 | CSV/SQL 文件 | 部分结构查询/操作 | Rust `oracle-rs`；须核实 crate maturity、许可证、平台和 TLS/Oracle 客户端依赖。 |
| SQL Server | 支持 | 数据库、表/视图、字段 | SQL 查询 | SQL；生产保护 | CSV/SQL 文件 | 字段增删、DDL | Rust `tiberius`；已有 Rustls 初始化修复，需回归 Windows/TLS。 |
| ClickHouse | 支持路径 | 数据库、表 | SQL 查询 | SQL；生产保护 | 查询结果导出 | 部分结构操作 | 远端 `clickhouse-client`，依赖目标机客户端。 |
| Redis | 支持路径 | Key 分页扫描、类型 | GET/值读取 | 当前 UI/API 未见通用写接口 | 未见专用导出 | TTL 展示需核实 | 远端 `redis-cli`；大 Key/二进制值和 ACL/TLS 场景待验证。 |
| MongoDB | 支持路径 | 数据库/集合 | 文档分页查询 | 当前 UI/API 未见通用写接口 | 受控导出待补 | 文档/索引结构未完整 | 远端 `mongosh`；URI/密码参数安全及 TLS 场景待验证。 |
| DuckDB、TiDB、OceanBase、Doris、StarRocks、openGauss、GaussDB、DM、KingbaseES、DB2、CockroachDB、H2 | 未实现 | 未实现 | 未实现 | 未实现 | 未实现 | 未实现 | 协议兼容不能只按产品名推定，逐驱动做互操作测试。 |
| Elasticsearch/OpenSearch、Kafka、RabbitMQ、MQTT、NATS、Consul、ZooKeeper、MinIO、CouchDB | 未实现 | 未实现 | 未实现 | 未实现 | 未实现 | 未实现 | 需要各自协议客户端、能力模型和资源级策略。 |

注：此矩阵只说明仓库代码路径，不代表对应远程服务已实测可用。阶段 0 完成前仍须核对驱动许可证、连接库实际版本、超时与取消能力，以及多平台打包依赖。

#### 驱动与运行时评估

| 方向 | 当前核验结果 | 计划处置 |
|---|---|---|
| DuckDB | `duckdb 1.20001.0`，MIT，最低 Rust 1.88，默认绑定包含本地 C/C++ 构建链。 | 先用 feature 最小化的原生适配器做文件查询和只读导出，Windows CI 必须单独验证产物。 |
| PostgreSQL 兼容族 | `tokio-postgres 0.7.18`，MIT/Apache-2.0，最低 Rust 1.85；可覆盖 PostgreSQL、openGauss、部分 GaussDB/CockroachDB，但方言不能自动等同。 | 先做协议能力标记和只读探测，再逐产品登记方言差异；旧 `psql` 路径保留为兼容回退。 |
| MongoDB | `mongodb 3.10.2`，Apache-2.0，最低 Rust 1.88，默认 Rustls/TLS 和 DNS resolver 会增加依赖体积。 | 先补现有 `mongosh` 路径的分页、脱敏和错误契约；原生驱动作为后续可选 feature，避免首批打包风险。 |
| Redis | 公开候选 `redis 2.0.0-rc.4`，BSD-3-Clause，最低 Rust 1.96；当前为远端 `redis-cli`。 | 首批保持受控 CLI 兼容，等稳定版 API 和 Windows TLS/ACL 测试完成后再切原生驱动。 |
| Kafka | `rdkafka 0.40.0`，MIT，但默认绑定 `librdkafka`，涉及 CMake/压缩库/SSL 选项。 | 首批只做协议探测设计，不将 `rdkafka` 直接加入主程序；优先受控 Agent 或独立适配器。 |
| RabbitMQ/MQTT | 需要分别评估 `lapin`/`rumqttc` 的 TLS、断线重连和 Windows 构建，不与 Kafka 共用实现。 | 先做统一资源模型和只读观测接口，再按连接稳定性单独接入。 |
| Oracle/SQL Server | 已有 `oracle-rs` 和 `tiberius`，但 Oracle crate 的平台、客户端和许可证边界仍需在目标构建机验证；SQL Server 使用 Rustls。 | 保持现有实现，补充构建矩阵、TLS 错误映射和集成测试，不在本批重写。 |

以上版本与许可证来自当前 `cargo info --registry crates-io` 结果，尚未代表项目已经锁定这些依赖。新增依赖须在 Cargo.lock、Windows 打包和离线构建中各自验证后才能进入生产路线。

#### 统一错误和执行契约（阶段 0 冻结）

资源适配器统一返回 `Result<ResourceResult, AppError>`，前端 Command 继续转换为现有 `CommandError { code, message }`。新增资源错误码采用以下稳定前缀，旧 command 的错误码不改名。

| 错误码 | 含义 | 前端行为 |
|---|---|---|
| `RESOURCE_UNSUPPORTED` | 资源或动作未实现 | 隐藏执行按钮或显示明确的“不支持”能力说明。 |
| `RESOURCE_INVALID_CONFIG` | 主机、端口、命名空间或参数无效 | 定位表单字段，不删除已保存凭据。 |
| `RESOURCE_AUTH_REQUIRED` | 凭据不存在或一次性引用失效 | 引导凭据设置，不把密码写入错误文本。 |
| `RESOURCE_CONNECT_TIMEOUT` | 连接或握手超时 | 显示重试入口，保留旧连接状态。 |
| `RESOURCE_CANCELLED` | 用户主动取消 | 结束当前任务，不标记为连接损坏。 |
| `RESOURCE_AGENT_UNAVAILABLE` | Agent 缺失、崩溃或版本不匹配 | 显示安装/导入校验入口，不自动下载未知驱动。 |
| `RESOURCE_POLICY_BLOCKED` | 策略或审批阻断 | 显示策略原因和审批状态，禁止换路径重试。 |
| `RESOURCE_REMOTE_FAILURE` | 目标服务返回协议或命令失败 | 保留原始服务错误的脱敏摘要和下一步建议。 |

所有列表接口必须接收 `limit` 和可选 `cursor`，默认上限 200；适配器必须在分页边界停止，不得一次读取无界结果。连接测试、查询和 Agent 调用都要使用可取消的超时上下文。日志和错误消息必须经过现有脱敏器，禁止输出密码、私钥、完整 DSN 和 token。

#### 资源迁移格式（阶段 0 冻结）

第一阶段不改写旧 `database_connections` 记录。新增兼容字段由 schema 迁移补齐，旧字段仍作为展示和回退来源。

```json
{
  "category": "sql",
  "driver": "mysql-native",
  "mode": "native",
  "namespace": "appdb",
  "credentialsRef": "database-42",
  "tls": { "enabled": false, "verify": true },
  "capabilities": {
    "testConnection": true,
    "listNamespaces": true,
    "listObjects": true,
    "inspectObject": true,
    "executeRead": true,
    "executeWrite": true,
    "export": true,
    "schemaMutation": true
  }
}
```

兼容规则如下。

- `engine` 继续保留并作为旧数据读取入口，`driver` 缺失时按 engine 推导。
- `category` 缺失时按 engine 映射，SQL 类型为 `sql`，Redis 为 `key-value`，MongoDB 为 `document`，ClickHouse 为 `sql`。
- `mode` 缺失时按现有实现推导为 `native` 或 `remote-cli`，新 Agent 类型明确写 `agent`。
- `credentialsRef` 默认指向现有 `database-{id}` 系统凭据条目，升级不迁移明文密码。
- `capabilities` 缺失时由后端能力注册表生成，前端不得根据按钮猜测支持范围。

阶段 0 的兼容测试至少覆盖旧数据库文件读取、旧字段为空、旧凭据条目存在/缺失、未知 engine 展示和重复迁移幂等性。

**阶段验收**

- 旧连接全部可读取，旧凭据不需要重新输入。
- 每个候选资源有明确的“支持操作”和“暂不支持操作”。
- 每个写操作有策略等级和审批入口。
- 依赖许可证和运行时风险已经记录。

### 阶段 1：统一连接中心

- [x] 7. 在 `src-tauri/src/models/mod.rs` 增加兼容的资源分类、连接模式、能力快照和连接参数类型。
- [ ] 8. 在 `src-tauri/src/services/` 增加连接参数校验、能力注册、凭据引用和 SSH/TLS 配置转换。
- [ ] 9. 在 `src-tauri/src/commands/` 暴露资源列表、连接测试、保存、更新、删除和能力查询 Commands。
- [ ] 10. 在 `src/lib/api/` 和 `src/types/` 增加类型安全的资源 API 与能力类型。
- [ ] 11. 将数据库连接弹窗改为按资源类别和引擎动态显示字段，保留密码、SSH 隧道、TLS、生产保护和 AI 档位。
- [ ] 12. 优化连接树，加入分类、分组、收藏、最近使用、搜索、折叠、加载状态和连接诊断结果。
- [ ] 13. 处理连接中断、凭据缺失、Agent 不可用、超时和对象加载失败状态。

**阶段验收**

- 现有 SQLite、MySQL/MariaDB、PostgreSQL、Oracle、SQL Server、Redis、MongoDB、ClickHouse 连接流程回归通过。
- 新旧连接字段可以互相读取，迁移不会删除服务器或凭据。
- 亮色、暗色和最小窗口下连接弹窗底部按钮可见。

### 阶段 2：常用 SQL 扩展

- [ ] 14. 接入 DuckDB，支持文件连接、表/视图浏览、只读分析查询和结果导出。
- [ ] 15. 接入 TiDB，复用 MySQL 协议适配器并增加兼容性标记。
- [ ] 16. 接入 OceanBase，区分 MySQL 模式和 Oracle 模式。
- [ ] 17. 接入 Doris 和 StarRocks，支持 MySQL 协议、库表浏览和分析查询。
- [ ] 18. 接入 openGauss 和 GaussDB，复用 PostgreSQL 兼容能力并记录方言差异。
- [ ] 19. 接入达梦、KingbaseES、DB2 和 CockroachDB，优先完成 Agent 基础查询与元数据。
- [ ] 20. 为每类 SQL 数据库补充驱动测试、连接测试、对象树、分页查询、CSV/SQL 导出和错误提示。
- [ ] 21. 增加方言能力矩阵，按数据库类型控制表结构修改、函数、过程、索引和事务按钮。

**阶段验收**

- 每个第一批 SQL 数据库可完成连接测试、命名空间列表、表/视图列表、只读查询和导出。
- 连接失败不会删除凭据或污染旧连接。
- SQL 写入和结构修改均经过策略和审批。

### 阶段 3：非关系型数据库

- [ ] 22. 补全 Redis，支持 Key 搜索、分页扫描、值查看、TTL、类型展示和只读模式。
- [ ] 23. 补全 MongoDB，支持数据库、集合、文档查询、分页、JSON 展示和受控导出。
- [ ] 24. 接入 Elasticsearch/OpenSearch，支持集群状态、索引、Mapping、只读搜索和结果导出。
- [ ] 25. 接入 MinIO，支持连接测试、Bucket、对象列表、元数据、下载和受控上传。
- [ ] 26. 为非关系型资源设计独立页面，不复用 SQL 表/字段编辑器。
- [ ] 27. 为危险操作增加资源级规则，例如 Redis FLUSH、Mongo drop、ES 删除索引和 MinIO 批量删除。

**阶段验收**

- 非关系型资源的对象树、数据浏览和错误状态与资源语义一致。
- 默认只读操作可以工作，写操作具备明确的审批卡片和审计记录。
- 大结果集采用分页或上限保护，禁止一次性加载无限数据。

### 阶段 4：中间件接入

- [ ] 28. 接入 Kafka，支持集群、Topic、分区、消费者组、消息只读查看和导出。
- [ ] 29. 接入 RabbitMQ，支持 vhost、Exchange、Queue、绑定、消费者和消息只读查看。
- [ ] 30. 接入 MQTT，支持 Broker、Topic、订阅、消息观测和连接状态。
- [ ] 31. 接入 NATS、Consul、ZooKeeper，优先完成健康状态和只读资源浏览。
- [ ] 32. 将中间件入口独立为消息和基础设施分类，避免与 SQL 数据库混用。
- [ ] 33. 为发布消息、确认消息、删除队列、删除 Topic、删除节点和修改配置增加审批规则。

**阶段验收**

- 第一批 Kafka、RabbitMQ、MQTT 至少完成连接、资源列表、状态查看、只读消息查看和错误提示。
- 写入、删除和配置变更不会绕过 AI 策略、审批和审计。
- 连接断开、消费超时和消息过大时界面仍可恢复。

### 阶段 5：受控 Agent 与长尾数据库

- [x] 34. 定义 Agent JSON-RPC 协议、版本协商、能力发现、错误码和取消机制。
- [x] 35. 实现 Agent 启动、停止、超时、崩溃恢复、日志脱敏和版本校验。
- [ ] 36. 实现一次性 `connection_ref`，Agent 不读取系统凭据管理器和本地数据库文件。
- [x] 37. 增加驱动包授权、离线导入、SHA-256 校验和回滚。本机 Windows NTFS 服务层通过独立复验，当前写入仅支持本机 Windows NTFS。桌面端到端流程与跨平台编译、运行和打包仍待验证。
- [ ] 38. 接入 DB2、达梦、KingbaseES 和其他高价值 JDBC 数据源。
- [ ] 39. 验证 Windows、Linux、macOS 打包和 Agent 运行时路径。

**阶段验收**

- Agent 不接收长期明文凭据。
- Agent 崩溃、超时、版本不匹配和驱动缺失有可读错误。
- Agent 调用结果仍进入 OpsPub 审计，写操作仍通过 OpsPub 审批。

### 阶段 6：统一回归和发布

- [ ] 40. 建立每类资源的连接、只读、写入拒绝、审批、导出和断线回归清单。
- [ ] 41. 补齐 Rust 单元测试、适配器集成测试和前端关键交互测试。
- [ ] 42. 验证旧连接、旧凭据、已有数据库历史和 AI 相关配置升级后仍可使用。
- [ ] 43. 验证亮色/暗色、默认窗口/最小窗口、Windows 安装包和无网络环境。
- [ ] 44. 更新用户可见的支持矩阵、限制说明、驱动安装说明和故障排查入口。
- [ ] 45. 生成逐资源验收记录，确认后再拆分发布版本。

---

## 架构文件范围

### Rust 后端

- `src-tauri/src/models/mod.rs`
- `src-tauri/src/commands/database.rs`
- `src-tauri/src/services/database_connection.rs`
- `src-tauri/src/services/` 下新增资源适配器模块
- `src-tauri/src/error.rs`
- `src-tauri/src/lib.rs`
- `src-tauri/Cargo.toml`

### React 前端

- `src/pages/database/index.tsx`
- `src/pages/workbench/views/DatabaseView.tsx`
- `src/lib/api/database.ts`
- `src/types/` 下数据库与资源类型
- `src/pages/database/` 或 `src/pages/workbench/views/` 下新增 Redis、Mongo、搜索和中间件视图
- `src/styles/` 或数据库模块样式文件

### Agent 运行时

- `src-tauri/src/services/agent/`
- `src-tauri/src/commands/agent.rs`
- Agent 协议和版本清单
- 驱动包缓存、签名与离线导入目录

---

## 安全策略

### 永久阻断

- Redis `FLUSHALL`、`FLUSHDB`、`SHUTDOWN`、`CONFIG`
- MongoDB `dropDatabase`、`drop`、无条件批量删除
- Elasticsearch/OpenSearch 删除索引和无条件批量删除
- Kafka 删除 Topic、批量修改分区和副本
- RabbitMQ 删除 Queue/Exchange、批量确认消息
- MinIO 删除 Bucket 和批量删除对象
- Consul、ZooKeeper 批量删除资源

### 审批操作

- SQL DDL、批量 DML、删除表、清空表
- Redis SET、DEL、EXPIRE 和脚本执行
- MongoDB 写入、更新和删除
- 搜索索引写入和删除
- Kafka 发布消息、RabbitMQ 发布或确认消息
- MinIO 上传、覆盖和删除对象

### 凭据原则

- 凭据只由 Rust 后端从系统凭据管理器读取。
- 前端只传连接 ID 或一次性授权引用。
- Agent 只接收短生命周期 `connection_ref`。
- 日志、错误、审计和模型上下文不得出现密码、私钥、连接字符串密钥和令牌。

---

## 当前验收标准

### 连接和兼容

- [ ] 旧连接列表、编辑、测试和删除流程不回归。
- [ ] 连接失败不删除凭据。
- [ ] SSH 隧道和 TLS 错误显示具体下一步。

### 资源能力

- [ ] 每种资源显示真实能力矩阵。
- [ ] 不支持的操作不显示或明确标为不支持。
- [ ] 所有列表有分页、上限或虚拟滚动策略。

### 安全和审计

- [ ] 写操作命中策略和审批。
- [ ] 永久阻断命令没有绕过路径。
- [ ] Agent 操作可追溯到连接、资源、动作和结果。

### 构建和回归

- [ ] `pnpm build` 通过。
- [ ] `cargo check` 通过。
- [ ] 相关 `cargo test` 通过。
- [ ] Windows 打包后可启动，驱动缺失时有可读提示。

---

## 风险与停止条件

- 驱动许可证、分发限制或商业驱动问题未确认时，暂停该类型接入。
- 某类数据库无法在 Windows、Linux、macOS 统一运行时，转入 Agent 评估，不直接污染主程序依赖。
- Agent 无法做到凭据隔离、超时取消、审计和审批复用时，不进入生产功能。
- 某个资源只支持危险写操作而没有可靠的只读能力时，只提供连接状态，不开放操作入口。
- 同一类资源连续两次出现无法解释的连接或数据损坏问题，先暂停该类型并记录问题，不继续扩展数量。

---

## 当前进度

**已完成**: 原计划勾选 10 / 45 项，包括第 01–07、34、35、37 项。第 37 项通过范围为本机 Windows NTFS 服务层，桌面端到端与跨平台验证仍待完成。

**正在进行**: 第 42 项旧数据升级验收中的 MCP 授权修复。结构化授权、签发认证和备份恢复令牌失效已分批通过独立验收。备份恢复子批本地提交为 `ed7b9a7`。桌面端签发和失效提示已派发，完整升级验收仍开放。

**下一步操作**:

1. 完成桌面令牌签发、恢复失效提示和独立验收。
2. 核对恢复后的 SSH 凭据身份绑定，完成授权消费者、审批及队列的结构化范围复核。
3. 解除第 08 项阻断后，推进统一连接中心、各类资源接入及整体验收。批次裁决和挂起明细见[编排台账](../../../.agent-pipeline/state.json)。

**已代决（可逆的范围选择）**:

- 达梦和 DB2 纳入后续受控 Agent 阶段，首期只保留 SQL 方言与协议调研。
- Kafka、RabbitMQ、MQTT 第一阶段优先只读观测，发布、确认、删除和配置变更继续走审批后续实现。
- Agent 首版只允许用户导入经 SHA-256 校验的离线驱动包，暂不自动下载驱动。

**阻塞问题**: 第 08 项的 PostgreSQL CLI 连接目标边界和通用 SQL 权限归类尚未通过，依赖它的资源接入仍挂起。第 42 项仍有 SSH 凭据恢复绑定和 MCP 授权接入缺口。Agent 的生产安装链路、跨平台动态隔离，以及最终完整构建、Windows 安装运行和离线回归仍待验证。

---

## 变更记录

### 2026-12-01

**变更类型**: 任务创建与方案冻结

- 根据 DBX 参考分析建立混合驱动路线。
- 将目标拆分为常用 SQL、非关系型、中间件和 Agent 长尾四个产品阶段。
- 明确凭据、审批、审计和旧数据兼容是每个阶段的硬验收条件。

**变更类型**: 阶段 0 代码盘点与范围定界

- 盘点 Rust 模型、SQLite v7→v8 数据库连接表、现有 Commands/Services、TypeScript API 和数据库工作台页面。
- 建立资源能力矩阵，区分原生驱动、远端 CLI 和未实现资源；静态盘点不冒充真实服务器联调。
- 核对 DuckDB、PostgreSQL、MongoDB、Redis、Kafka 候选 crate 的版本、最低 Rust 版本、许可证及构建风险。
- 冻结统一错误契约和资源迁移兼容规则；旧 API、连接数据和 `database-{id}` 系统凭据引用必须保留。
- 旧数据兼容测试通过 v24→v25 的隔离数据库迁移用例覆盖；真实用户数据升级仍需在 Windows 打包回归中验证。

### 2026-12-01

**变更类型**: 阶段 0 收尾与阶段 1 模型迁移

- 将数据库 Schema 从 v24 迁移到 v25，新增 category、connection_mode、capabilities_json、driver、namespace、credentials_ref、tls_config。
- 旧连接按现有 engine 推导资源分类、执行模式和 driver，空凭据引用回退为 `database-{id}`，不改变系统凭据存储。
- Rust `DatabaseConnection`、Service 写入路径和前端数据库 API 类型已同步，旧 command 名和输入字段保持兼容。
- 新增 v24 旧连接迁移测试，实测 `cargo check`、迁移测试和 `pnpm build` 通过。


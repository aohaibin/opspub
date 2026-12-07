# 第 38 项静态兼容矩阵独立文档验收

验收日期：2026-12-07  
验收范围：第 38 项静态兼容矩阵，以及 36B、38、39 项的收尾边界。  
结论：通过，无阻断项。

## 阻断

无。指定材料没有把候选 JDBC 驱动、协议兼容线索或只读能力计划表述为已接入或可用于生产。

## 非阻断

1. **许可证登记不是许可批准。** 兼容矩阵将 IBM、达梦和人大金仓许可列为专有许可/分发风险，并要求按具体版本核对授权、再分发和安装包嵌入条款。矩阵没有附具体许可证版本、条款引用或审查凭据，但明确把许可证依据列为后续输入和生产停止条件。因此这属于仍待完成的生产输入，不构成静态资料误报。
2. **驱动资料仍为候选识别信息。** 常见 Maven 坐标、驱动类和协议描述被明确标注为候选信息而非依赖声明。文件也要求用可追溯安装包、许可证依据和目标数据库版本固定适配器版本，边界清楚。

## 核对记录

- **候选/已接入边界：通过。** JDBC 矩阵说明静态资料完成不代表驱动接入、数据库连接或 Agent 获准生产运行，并将三类资源的生产状态写为“待安装包验证，当前不支持”。支持矩阵也限定为候选驱动、协议/许可风险和只读计划。见 `docs/database-jdbc-agent-compatibility-matrix.md:3`、`:9-13`、`:23`，`docs/database-resource-support-matrix.md:47-50`、`:65`。
- **许可证与分发：通过，批准状态仍待核验。** IBM JCC、达梦和 KingbaseES 的再分发、嵌包及更新包使用均需按条款核对；默认不自动下载或随主程序发布。没有将许可风险登记表述成许可已获批。见 `docs/database-jdbc-agent-compatibility-matrix.md:19-21`、`:63`、`:77`。
- **平台范围：通过。** Windows/Linux/macOS 的 JVM、驱动、架构、目标数据库等组合明确未验证；Windows NTFS 服务层写入证据没有外推为驱动互操作或三平台支持。三平台安装态和进程隔离属于生产放行条件。见 `docs/database-jdbc-agent-compatibility-matrix.md:19-21`、`:65`，`docs/database-resource-support-matrix.md:47-49`。
- **宿主凭据隔离：通过。** Rust 宿主持有凭据和已认证连接，Agent 只使用一次性 `connection_ref` 和结构化只读动作；明确禁止 Agent 接收密码、DSN、认证句柄及相关长期凭据，并规定失败关闭。见 `docs/database-jdbc-agent-compatibility-matrix.md:27-37`。
- **只读计划：通过。** 连接测试、元数据、对象树、结构读取、有界参数化 SELECT、受控导出、取消与错误恢复均标为计划，并要求真实证据后才可显示为可用；任意 SQL、DML、DDL 和管理操作明确不支持。见 `docs/database-jdbc-agent-compatibility-matrix.md:39-51`。
- **安装包验证与 36B/38/39 收尾：通过。** 矩阵要求可追溯安装包、摘要、来源、许可证记录、目标三元组/JVM、正式 Broker 定位、三平台安装态、真实数据库互操作及独立复验。36B 收尾盘点将正式桌面接线与安装态挂起、允许 38 做静态资料、39 等实际产物与运行证据。见 `docs/database-jdbc-agent-compatibility-matrix.md:59-67`，`.agent-pipeline/db-step-36b-closeout-assessment.md:7-9`、`:23-29`、`:42`。
- **state 与任务单：一致。** `.agent-pipeline/state.json` 将 `step38StaticBatch.status` 记为 `completed_static_production_pending`，生产状态为 `pending_installation_package_validation_currently_unsupported`，并将 `36B installation and desktop integration` 与 `38-39` 保留在 pending。任务单第 38、39 项仍未勾选，表达实现/生产验收未完成；第 38 静态资料完成并不要求勾选“接入”实施项。见 `.agent-pipeline/state.json` 的 `databaseExpansion.step38StaticBatch` 与 `databaseExpansion.pending`，`docs/tasks/active/task-20261201-database-middleware-expansion.md:312-317`。

## 验收边界

本次按工作区现有文档只读审查，未运行测试、构建或目标数据库/安装包验证。依据 `.agent-pipeline/review-checklist.md` 的数据库扩展验收要求，记录了结论、阻断/非阻断项、证据位置及未验证输入。

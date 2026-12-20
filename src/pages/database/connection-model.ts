import type { DatabaseConnection, DatabaseConnectionInput, DatabaseEngine, ResourceCategory } from "../../lib/api/database";

export const CONNECTION_ENGINES = [
  { value: "mysql", label: "MySQL", category: "sql", port: 3306, user: "root" },
  { value: "mariadb", label: "MariaDB", category: "sql", port: 3306, user: "root" },
  { value: "tidb", label: "TiDB", category: "sql", port: 4000, user: "root" },
  { value: "postgresql", label: "PostgreSQL", category: "sql", port: 5432, user: "postgres" },
  { value: "sqlite", label: "SQLite", category: "sql", port: 0, user: "" },
  { value: "oracle", label: "Oracle", category: "sql", port: 1521, user: "" },
  { value: "sqlserver", label: "Microsoft SQL Server", category: "sql", port: 1433, user: "sa" },
  { value: "dm", label: "达梦 DM", category: "sql", port: 5236, user: "SYSDBA" },
  { value: "clickhouse", label: "ClickHouse", category: "sql", port: 8123, user: "default" },
  { value: "redis", label: "Redis", category: "key-value", port: 6379, user: "" },
  { value: "mongodb", label: "MongoDB", category: "document", port: 27017, user: "" },
  { value: "elasticsearch", label: "Elasticsearch", category: "search", port: 9200, user: "elastic" },
  { value: "opensearch", label: "OpenSearch", category: "search", port: 9200, user: "admin" },
  { value: "minio", label: "MinIO", category: "object-storage", port: 9000, user: "minioadmin" },
] as const satisfies readonly {
  value: DatabaseEngine; label: string; category: ResourceCategory; port: number; user: string;
}[];

export interface ConnectionFields {
  name: string;
  category: ResourceCategory;
  engine: string;
  serverId?: number;
  host?: string;
  path?: string;
  port?: number;
  username?: string;
  databaseName?: string;
  dbIndex?: number;
  password?: string;
  minioTlsEnabled?: boolean;
  isProdProtect?: boolean;
  prodDatabases?: string;
  prodDbList?: string;
  sshTunnel?: boolean;
  aiTier?: string;
}

export interface DatabaseMutationState {
  executeWrite: boolean;
  schemaMutation: boolean;
  status: "allowed" | "unsupported";
  message?: string;
}

/**
 * Derive UI mutation access from the capability matrix. Missing flags retain
 * legacy behavior, while an explicit false closes the mutation entry point.
 */
export function databaseMutationState(capabilities: DatabaseConnection["capabilities"] | undefined): DatabaseMutationState {
  const executeWrite = capabilities?.executeWrite !== false;
  const schemaMutation = capabilities?.schemaMutation !== false;
  const unsupported = !executeWrite || !schemaMutation;
  return {
    executeWrite,
    schemaMutation,
    status: unsupported ? "unsupported" : "allowed",
    ...(unsupported ? {
      message: "当前连接为只读，不支持写入、DDL、结构修改或数据库删除。需要审批的变更请使用具备写权限的连接。",
    } : {}),
  };
}

// 与 Rust normalize_engine 的历史别名一致，列表和表单共用。
const ENGINE_ALIASES = new Map([
  ["postgres", "postgresql"],
  ["mongo", "mongodb"],
  ["microsoft sql server", "sqlserver"],
  ["mssql", "sqlserver"],
  ["sql_server", "sqlserver"],
  ["sql-server", "sqlserver"],
  ["dameng", "dm"],
  ["dm8", "dm"],
  ["达梦", "dm"],
]);

export function engineOption(engine: string) {
  const key = engine.trim().toLowerCase();
  const normalized = ENGINE_ALIASES.get(key) ?? key;
  return CONNECTION_ENGINES.find(({ value }) => value === normalized);
}

export type DatabaseWorkspace = "sql" | "redis" | "mongodb" | "search" | "minio"
  | "messaging" | "infrastructure" | "unsupported";

const MIDDLEWARE_ENGINES = new Map<string, { label: string; workspace: "messaging" | "infrastructure" }>([
  ["kafka", { label: "Kafka", workspace: "messaging" }],
  ["rabbitmq", { label: "RabbitMQ", workspace: "messaging" }],
  ["mqtt", { label: "MQTT", workspace: "messaging" }],
  ["nats", { label: "NATS", workspace: "messaging" }],
  ["consul", { label: "Consul", workspace: "infrastructure" }],
  ["zookeeper", { label: "ZooKeeper", workspace: "infrastructure" }],
]);

export function connectionEngineLabel(engine: string): string {
  return engineOption(engine)?.label ?? MIDDLEWARE_ENGINES.get(engine.trim().toLowerCase())?.label ?? engine;
}

export function connectionWorkspace(record: { engine: string; category?: string | null }): DatabaseWorkspace {
  // 旧记录的类别可能缺失，Consul 和 ZooKeeper 也可能由后端归入 SQL。
  const middleware = MIDDLEWARE_ENGINES.get(record.engine.trim().toLowerCase());
  if (middleware) return middleware.workspace;
  const category = record.category?.trim().toLowerCase();
  if (category === "message-queue" || category === "messaging") return "messaging";
  if (category === "infrastructure") return "infrastructure";
  if (category === "middleware") return "unsupported";

  // 只为已接入的引擎打开数据库工作区，避免旧记录仅凭类别进入 SQL 或其他数据库协议。
  const engine = engineOption(record.engine);
  if (engine?.category === "sql") return "sql";
  if (engine?.category === "search") return "search";
  if (engine?.value === "redis" || engine?.value === "mongodb" || engine?.value === "minio") return engine.value;
  return "unsupported";
}

export function hasDatabaseWorkspace(workspace: DatabaseWorkspace): boolean {
  return workspace !== "messaging" && workspace !== "infrastructure" && workspace !== "unsupported";
}

export function connectionDefaults(engine: string, serverId?: number): Partial<ConnectionFields> {
  const option = engineOption(engine);
  if (!option) return {};
  const local = option.value === "sqlite";
  return {
    category: option.category,
    engine: option.value,
    serverId: local ? 0 : serverId ?? (option.value === "minio" ? 0 : undefined),
    host: local ? undefined : "127.0.0.1",
    port: option.port,
    username: option.user,
    dbIndex: 0,
    ...(option.value === "minio" ? { minioTlsEnabled: true } : {}),
    sshTunnel: !local && option.category !== "key-value" && option.value !== "dm"
      && (option.value !== "minio" || Boolean(serverId)),
  };
}

export function connectionEditFields(saved: DatabaseConnection): ConnectionFields {
  const option = engineOption(saved.engine);
  const local = option?.value === "sqlite";
  return {
    name: saved.name,
    category: option?.category ?? saved.category ?? "sql",
    engine: option?.value ?? saved.engine,
    serverId: saved.serverId,
    host: local ? undefined : saved.host,
    path: local ? saved.host : undefined,
    port: saved.port,
    username: saved.username,
    databaseName: saved.databaseName,
    ...(option?.value === "minio" ? { minioTlsEnabled: minioUsesTls(saved.tlsConfig) } : {}),
    dbIndex: saved.dbIndex,
    isProdProtect: saved.isProdProtect,
    prodDatabases: saved.prodDatabases,
    prodDbList: saved.prodDbList,
    sshTunnel: saved.sshTunnel,
    aiTier: saved.aiTier || "default",
  };
}

export function connectionInput(
  fields: ConnectionFields,
  saved?: Pick<DatabaseConnection, "isProdProtect" | "prodDatabases" | "prodDbList" | "tlsConfig">,
): Omit<DatabaseConnectionInput, "connectionId"> {
  const engine = engineOption(fields.engine)?.value ?? fields.engine;
  const local = engine === "sqlite";
  const redis = engine === "redis";
  return {
    name: fields.name.trim(),
    engine,
    serverId: local ? 0 : Number(fields.serverId),
    host: (local ? fields.path : fields.host)?.trim() ?? "",
    port: local ? 0 : fields.port ?? 0,
    username: !local && !redis ? fields.username?.trim() : undefined,
    databaseName: !local && !redis ? fields.databaseName?.trim() : undefined,
    dbIndex: redis ? fields.dbIndex ?? 0 : undefined,
    password: !local ? fields.password || undefined : undefined,
    ...(engine === "minio" && fields.minioTlsEnabled !== minioUsesTls(saved?.tlsConfig)
      ? { minioTlsEnabled: fields.minioTlsEnabled } : {}),
    isProdProtect: fields.isProdProtect ?? saved?.isProdProtect ?? false,
    // validateFields 只返回注册字段。未显示的列表沿用旧值，显式清空仍传空串。
    prodDatabases: (!local && !redis ? fields.prodDatabases : undefined) ?? saved?.prodDatabases,
    prodDbList: (redis ? fields.prodDbList : undefined) ?? saved?.prodDbList,
    sshTunnel: !local && Boolean(fields.sshTunnel),
    aiTier: fields.aiTier || "default",
  };
}

function minioUsesTls(config: string | undefined): boolean {
  try {
    return JSON.parse(config || "{}")?.enabled !== false;
  } catch {
    return true;
  }
}

export function tlsLabel(config: DatabaseConnection["tlsConfig"] | undefined) {
  try {
    const tls: unknown = JSON.parse(config || "{}");
    if (tls && typeof tls === "object" && !Array.isArray(tls)) {
      const { enabled, verify } = tls as { enabled?: unknown; verify?: unknown };
      if (enabled === false) return "已关闭";
      if (enabled === true) return verify === false ? "已启用，未校验证书" : "已启用，校验证书";
      if (enabled === undefined && verify === undefined) return "沿用驱动默认配置";
    }
  } catch {
    // 旧记录的原值继续由服务端保留和校验。
  }
  return "已有配置需检查";
}

export interface ConnectionIssue {
  kind: "auth" | "ssh-auth" | "agent" | "timeout" | "disconnected" | "remote-command" | "remote-output"
    | "policy" | "unsupported" | "config" | "other";
  text: string;
}

export const agentUnavailable: ConnectionIssue = {
  kind: "agent",
  text: "当前版本无法运行此 Agent 连接。可以为同一目标新建使用已支持引擎的连接。",
};

export function connectionIssue(error: unknown, fallback: string, agent = false): ConnectionIssue | null {
  let detail = error;
  if (typeof error === "string") {
    try { detail = JSON.parse(error) as unknown; } catch { /* 兼容旧 IPC 字符串 */ }
  }
  const structured = detail && typeof detail === "object"
    ? detail as { code?: unknown; errorCode?: unknown; ok?: unknown; message?: unknown } : undefined;
  const code = structured?.code ?? (structured?.ok === false ? structured.errorCode : undefined);
  const message = (typeof structured?.message === "string" ? structured.message : typeof detail === "string" ? detail : "").trim();
  if (code === "RESOURCE_CANCELLED") return null;
  if (code === "RESOURCE_POLICY_BLOCKED" || code === "PERMISSION_DENIED" || /^\[(?:denied|blocked|approval_timeout)\]/i.test(message))
    return { kind: "policy", text: "操作受策略或审批限制。请检查权限与审批结果。" };
  if (code === "SSH_CREDENTIAL_REBIND_REQUIRED")
    return { kind: "ssh-auth", text: "SSH 凭据不可用。请在服务器菜单完成验证或重新绑定，再重试。" };
  if (code === "RESOURCE_AUTH_REQUIRED")
    return { kind: "auth", text: "数据库凭据缺失或无效。请编辑连接并保存有效密码，再重试。" };
  if (code === "DRIVER_MISSING")
    return { kind: "unsupported", text: "远端 redis-cli 不支持 --json。请升级到支持该选项的版本后重新搜索。" };
  if (code === "RESOURCE_AGENT_UNAVAILABLE" || (agent && code === "RESOURCE_UNSUPPORTED")) return agentUnavailable;
  if (code === "RESOURCE_CONNECT_TIMEOUT")
    return { kind: "timeout", text: "连接超时。请检查目标地址、端口及 SSH 隧道，再重试。" };
  if (code === "RESOURCE_CONNECTION_INTERRUPTED")
    return { kind: "disconnected", text: "远程数据库 SSH 连接已中断。请检查服务器连接，再重新诊断。" };
  if (code === "RESOURCE_CLI_UNKNOWN")
    return { kind: "remote-command", text: "远程客户端执行失败，原因未确定。请核对连接配置和客户端状态，再重新诊断。" };
  if (code === "RESOURCE_SSH_UNKNOWN")
    return { kind: "remote-output", text: "远程数据库 SSH 通道操作失败，原因未确定。请检查服务器连接，再重新诊断。" };
  if (code === "RESOURCE_UNSUPPORTED")
    return { kind: "unsupported", text: "当前引擎或驱动尚不支持此操作。" };
  if (code === "RESOURCE_INVALID_CONFIG" || code === "INVALID_INPUT")
    return { kind: "config", text: "连接配置无效。请检查归属、地址、端口和数据库参数。" };
  // 旧 IPC 会折叠不同根因。固定错误只说明失败阶段，不能据此判断密码或超时。
  if (/^读取数据库客户端(?:输出|诊断)失败$/.test(message))
    return { kind: "remote-output", text: "远程客户端输出读取失败，返回结果未区分中断、超时或其他读取错误。请检查 SSH 会话并重新诊断。" };
  if (/^数据库(?:命令失败|客户端执行失败)（退出码 -?\d+）(?:，请检查凭据和服务连接)?$/.test(message))
    return { kind: "remote-command", text: "远程客户端执行失败，返回结果未提供具体原因。请核对连接凭据和远程客户端状态，再重新诊断。" };
  if (/^SSH (?:密码|密钥|公钥)?认证失败|^请先完成 SSH 验证|^SSH 凭据(?:缺失|无效|需重新绑定)|^Permission denied \(publickey/i.test(message))
    return { kind: "ssh-auth", text: "SSH 凭据不可用。请在服务器菜单完成验证或重新绑定，再重试。" };
  if (/^数据库凭据(?:缺失|无效)|^数据库测试凭据缺失|\baccess denied for user\b|\bpassword authentication failed\b|^(?:\(error\) |ERR )?(?:NOAUTH|WRONGPASS)\b|^MongoServerError:\s*Authentication failed\b|\bORA-01017\b/i.test(message))
    return { kind: "auth", text: "数据库凭据缺失或无效。请编辑连接并保存有效密码，再重试。" };
  if (/^(?:数据库 |资源 )?Agent.{0,24}(?:不可用|未安装|缺失|崩溃|版本不匹配|unavailable|not found)/i.test(message))
    return agentUnavailable;
  if (/^(?:设置|清除) SSH (?:读取|写入)超时失败/.test(message))
    return { kind: "remote-output", text: "SSH 会话的超时配置失败。请检查服务器连接并重新诊断。" };
  if (/连接超时|读取超时|操作超时|\btimed out\b|\b(?:connection|operation|socket|read) timeout\b|\bETIMEDOUT\b/i.test(message))
    return { kind: "timeout", text: "连接超时。请检查目标地址、端口及 SSH 隧道，再重试。" };
  if (/连接.{0,10}(?:中断|断开|拒绝|重置)|connection (?:refused|reset|closed|lost)|lost connection|broken pipe|unexpected eof|network is unreachable|ECONN(?:RESET|REFUSED)|no route to host/i.test(message))
    return { kind: "disconnected", text: "无法建立或维持连接。请检查服务状态和 SSH 隧道，再重新诊断。" };
  // 旧驱动的错误可能包含地址、DSN 或凭据，统一只显示已分类的恢复说明。
  return { kind: "other", text: fallback };
}

export function matchesSavedTarget(input: Omit<DatabaseConnectionInput, "connectionId">, saved: DatabaseConnection) {
  return input.serverId === saved.serverId && input.host === saved.host && input.port === saved.port
    && Boolean(input.sshTunnel) === saved.sshTunnel
    && (input.username ?? "") === saved.username && (input.databaseName ?? "") === saved.databaseName
    && (input.dbIndex ?? 0) === saved.dbIndex && input.minioTlsEnabled === undefined;
}

export type ConnectionFilter = "all" | "favorite" | "recent" | "production";

export function filterConnections<T extends { id: string; isProdProtect: boolean; prodDatabases?: string; prodDbList?: string }>(
  items: T[], filter: ConnectionFilter, favorites: string[], recent: string[],
): T[] {
  if (filter === "favorite") return items.filter(({ id }) => favorites.includes(id));
  if (filter === "recent") {
    const byId = new Map(items.map((item) => [item.id, item]));
    return recent.flatMap((id) => byId.get(id) ?? []);
  }
  if (filter === "production") return items.filter((item) => item.isProdProtect || item.prodDatabases?.trim() || item.prodDbList?.trim());
  return items;
}

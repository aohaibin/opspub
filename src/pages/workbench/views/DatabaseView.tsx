import React, { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Button, Dropdown, Form, Input, Modal, Switch, Table, message } from "antd";
import { Link } from "react-router-dom";
import { open as openFile, save } from "@tauri-apps/plugin-dialog";
import {
  Database,
  Key,
  Leaf,
  Plus,
  History,
  Code2,
  Search,
  HardDrive,
  Inbox,
  Sparkles,
  Play,
  GitMerge,
  AlertTriangle,
  CheckCircle2,
  Eye,
  X,
  Download,
  RefreshCw,
  RotateCw,
  Zap,
  Copy,
  Trash2,
  FileCode,
  List,
  ChevronRight,
  Folder,
  Table2,
  Terminal,
  Pencil,
  Settings2,
  Activity,
  ChevronsUpDown,
  Star,
} from "lucide-react";
import { getErrorMessage } from "@/lib/api/client";
import { databaseApi, type DatabaseColumnItem, type DatabaseConnection, type DatabaseQueryResult, type DatabaseTableItem, type MongoCollectionItem, type RedisKeyDetail, type RedisKeyPage, type RedisScanPosition } from "@/lib/api/database";
import { WorkspaceSidebarSlot } from "@/components/layout/WorkspaceNavigation";
import DatabaseDriverPackages from "@/pages/database/DatabaseDriverPackages";
import ConnectionDialog from "@/pages/database/ConnectionDialog";
import SearchBrowser from "@/pages/database/SearchBrowser";
import { agentUnavailable, connectionIssue, engineOption, filterConnections, tlsLabel, type ConnectionFilter, type ConnectionIssue } from "@/pages/database/connection-model";
import MinioBrowser from "@/pages/database/MinioBrowser";
import { modulePath } from "@/navigation/modules";
import { resourceConnectionApi } from "@/lib/api/resource-connection";
import { fileApi } from "@/lib/api/file";
import { serverApi } from "@/lib/api/server";
import { useWorkbenchRuntime } from "../context";

export type DatabaseSubTab = "sql" | "redis" | "mongodb" | "search" | "minio";

interface DbConnectionItem {
  record: DatabaseConnection;
  id: string;
  serverId: number;
  name: string;
  server: string;
  type: string;
  host: string;
  port: string;
  user: string;
  database?: string;
  isProdProtect: boolean;
  prodDatabases?: string;
  sshTunnel: boolean;
  aiTier: string;
  createdAt: string;
}

interface RedisConnectionItem {
  record: DatabaseConnection;
  id: string;
  serverId: number;
  name: string;
  server: string;
  type: "Redis";
  host: string;
  port: string;
  dbIndex: string;
  isProdProtect: boolean;
  prodDbList?: string;
  sshTunnel: boolean;
  aiTier: string;
  createdAt: string;
}

interface SqlTabItem {
  id: string;
  title: string;
  sql: string;
}

interface DatabaseObjectGroup {
  key: string;
  label: string;
  items: DatabaseTableItem[];
}

type QueryRow = Record<string, string>;
type ExportKind = "queryCsv" | "tableCsv" | "tableSql" | "databaseSql";

function DatabaseError({ label, error, retry, retryLabel = "重试", edit, create }: {
  label: string;
  error: string | ConnectionIssue;
  retry?: () => void;
  retryLabel?: string;
  edit?: () => void;
  create?: () => void;
}) {
  const issue = typeof error === "string" ? undefined : error;
  const canEdit = issue?.kind === "auth" || issue?.kind === "config" || issue?.kind === "remote-command";
  const canRetry = issue?.kind !== "policy" && issue?.kind !== "unsupported" && issue?.kind !== "agent";
  return (
    <div role="alert" className="min-w-0 break-words rounded-md border border-[var(--border)] bg-[var(--bg-secondary)] p-2 text-xs">
      <div className="font-medium text-[var(--danger)]">{label}</div>
      <div className="mt-1 whitespace-pre-wrap text-[var(--text-primary)]">{typeof error === "string" ? error : error.text}</div>
      <div className="flex flex-wrap gap-2">
        {edit && canEdit && <Button className="mt-2" size="small" onClick={edit}>编辑连接</Button>}
        {(issue?.kind === "ssh-auth" || issue?.kind === "remote-output" || issue?.kind === "disconnected" || issue?.kind === "timeout") && (
          <Link className="mt-2 inline-flex items-center rounded border border-[var(--border)] px-2 py-0.5" to={modulePath("servers")}>打开服务器页</Link>
        )}
        {create && issue?.kind === "agent" && <Button className="mt-2" size="small" onClick={create}>新建受支持的连接</Button>}
        {retry && canRetry && <Button className="mt-2" size="small" onClick={retry}>{retryLabel}</Button>}
      </div>
    </div>
  );
}

function escapeCsv(value: string) {
  return `"${value.replace(/"/g, '""')}"`;
}

const SQL_KEYWORDS = [
  "SELECT", "FROM", "WHERE", "AND", "OR", "NOT", "JOIN", "LEFT JOIN", "RIGHT JOIN",
  "INNER JOIN", "ON", "AS", "ORDER BY", "GROUP BY", "HAVING", "LIMIT", "OFFSET",
  "INSERT INTO", "VALUES", "UPDATE", "SET", "DELETE FROM", "CREATE TABLE", "ALTER TABLE",
  "DISTINCT", "COUNT", "SUM", "AVG", "MIN", "MAX", "NULL", "IS NULL", "LIKE", "IN",
];

function getSqlSuggestions(sql: string, caret: number, tableNames: string[]) {
  const beforeCaret = sql.slice(0, caret);
  const tokenMatch = beforeCaret.match(/[\w$]+$/);
  if (!tokenMatch) return { start: caret, items: [] as string[], tableContext: false };

  const prefix = tokenMatch[0].toLowerCase();
  const start = caret - tokenMatch[0].length;
  const tableContext = /\b(from|join|update|into|table)\s+[\w$]*$/i.test(beforeCaret);
  const source = tableContext ? tableNames : SQL_KEYWORDS;
  const items = source
    .filter((item) => item.toLowerCase().startsWith(prefix) && item.toLowerCase() !== prefix)
    .slice(0, 8);
  return { start, items, tableContext };
}

function displayEngineName(engine: string): string {
  return engineOption(engine)?.label ?? engine;
}

const SQL_ENGINE_GROUP_ORDER = ["MySQL", "PostgreSQL", "Oracle", "SQLite", "Microsoft SQL Server", "MariaDB", "ClickHouse"];
const SQL_ENGINE_GROUP_STYLES: Record<string, { icon: string; badge: string; rail: string }> = {
  MySQL: { icon: "text-amber-400", badge: "border-amber-500/30 bg-amber-500/10 text-amber-300", rail: "border-amber-500/40" },
  PostgreSQL: { icon: "text-indigo-400", badge: "border-indigo-500/30 bg-indigo-500/10 text-indigo-300", rail: "border-indigo-500/40" },
  Oracle: { icon: "text-rose-400", badge: "border-rose-500/30 bg-rose-500/10 text-rose-300", rail: "border-rose-500/40" },
  SQLite: { icon: "text-sky-400", badge: "border-sky-500/30 bg-sky-500/10 text-sky-300", rail: "border-sky-500/40" },
  "Microsoft SQL Server": { icon: "text-blue-400", badge: "border-blue-500/30 bg-blue-500/10 text-blue-300", rail: "border-blue-500/40" },
  MariaDB: { icon: "text-teal-400", badge: "border-teal-500/30 bg-teal-500/10 text-teal-300", rail: "border-teal-500/40" },
  ClickHouse: { icon: "text-orange-400", badge: "border-orange-500/30 bg-orange-500/10 text-orange-300", rail: "border-orange-500/40" },
};

type ConnectionItem = DbConnectionItem | RedisConnectionItem;
type Diagnosis = { status: "running" } | { status: "ok"; latencyMs: number | null } | { status: "error"; issue: ConnectionIssue };

const TREE_PREFS_KEY = "opspub.database.connection-tree";
const QUICK_FILTERS: Array<{ value: ConnectionFilter; label: string }> = [
  { value: "all", label: "全部" },
  { value: "favorite", label: "收藏" },
  { value: "recent", label: "最近使用" },
  { value: "production", label: "生产保护" },
];

function readTreePreferences(): { favorites: string[]; recent: string[] } {
  try {
    const value = JSON.parse(localStorage.getItem(TREE_PREFS_KEY) ?? "{}");
    const ids = (items: unknown) => Array.isArray(items)
      ? [...new Set(items.filter((id): id is string => typeof id === "string" && /^\d+$/.test(id)))]
      : [];
    return { favorites: ids(value?.favorites), recent: ids(value?.recent).slice(0, 20) };
  } catch {
    return { favorites: [], recent: [] };
  }
}

function groupDatabaseObjects(items: DatabaseTableItem[]): DatabaseObjectGroup[] {
  const groups = new Map<string, DatabaseTableItem[]>();
  items.forEach((item) => {
    const normalized = item.tableType.trim().toLowerCase();
    const key = normalized.includes("view")
      ? "view"
      : normalized.includes("procedure") || normalized.includes("proc")
        ? "procedure"
        : normalized.includes("function") || normalized.includes("func")
          ? "function"
          : normalized.includes("trigger")
            ? "trigger"
            : normalized.includes("index") || normalized.includes("idx")
              ? "index"
              : "table";
    groups.set(key, [...(groups.get(key) ?? []), item]);
  });

  const categories: Array<[string, string]> = [
    ["table", "表"],
    ["view", "视图"],
    ["procedure", "存储过程"],
    ["function", "函数"],
    ["trigger", "触发器"],
    ["index", "索引"],
  ];
  return categories.map(([key, label]) => ({
    key,
    label,
    items: groups.get(key) ?? [],
  }));
}

function databaseDisplayName(connection: Pick<DbConnectionItem, "type" | "host">, databaseName: string): string {
  if (connection.type !== "SQLite") return databaseName;
  if (databaseName.includes(" (")) return databaseName;
  const fileName = connection.host.split(/[\\/]/).filter(Boolean).pop();
  return fileName ? `${databaseName} (${fileName})` : databaseName;
}

export const DatabaseView: React.FC<{ hostScoped?: boolean }> = ({ hostScoped = false }) => {
  const { server } = useWorkbenchRuntime();

  // 子标签状态
  const [subTab, setSubTab] = useState<DatabaseSubTab>("sql");
  const subTabRef = useRef(subTab);

  // 连接列表
  const [sqlConnections, setSqlConnections] = useState<DbConnectionItem[]>([]);
  const sqlConnectionsRef = useRef(sqlConnections);
  const [redisConnections, setRedisConnections] = useState<RedisConnectionItem[]>([]);
  const [mongoConnections, setMongoConnections] = useState<DbConnectionItem[]>([]);
  const [searchConnections, setSearchConnections] = useState<DbConnectionItem[]>([]);
  const [minioConnections, setMinioConnections] = useState<DbConnectionItem[]>([]);
  const [filterText, setFilterText] = useState("");
  const [listAttempt, setListAttempt] = useState(0);
  const [listLoading, setListLoading] = useState(true);
  const [listError, setListError] = useState("");
  // 主机工作台以当前服务器打开，独立数据库页仍默认显示全部连接。
  const [serverFilter, setServerFilter] = useState(hostScoped && server ? String(server.id) : "all");
  const [selectedConnectionId, setSelectedConnectionId] = useState<string | null>(null);
  const [expandedConnectionIds, setExpandedConnectionIds] = useState<Record<string, boolean>>({});
  const [expandedEngineGroups, setExpandedEngineGroups] = useState<Record<string, boolean>>({});
  const [treeQuickFilter, setTreeQuickFilter] = useState<ConnectionFilter>("all");
  const [treePreferences, setTreePreferences] = useState(readTreePreferences);
  const [diagnosis, setDiagnosis] = useState<Record<string, Diagnosis>>({});
  const probeRequests = useRef(new Map<string, symbol>());
  const [historyOpen, setHistoryOpen] = useState(false);
  const [snippetsOpen, setSnippetsOpen] = useState(false);
  const [queryHistory, setQueryHistory] = useState<Array<{ sql: string; createdAt: string }>>([]);
  const [serverNames, setServerNames] = useState<Record<number, string>>({});
  const [availableServers, setAvailableServers] = useState<Array<{ id: number; alias: string; hostname: string; port: number }>>([]);
  const [databaseOptions, setDatabaseOptions] = useState<Record<string, string[]>>({});
  const [databaseLoading, setDatabaseLoading] = useState<Record<string, boolean>>({});
  const [databaseErrors, setDatabaseErrors] = useState<Record<string, ConnectionIssue | null>>({});
  const [databaseObjects, setDatabaseObjects] = useState<Record<string, DatabaseTableItem[]>>({});
  const [databaseObjectLoading, setDatabaseObjectLoading] = useState<Record<string, boolean>>({});
  const [databaseObjectErrors, setDatabaseObjectErrors] = useState<Record<string, ConnectionIssue | null>>({});
  const databaseRequests = useRef(new Map<string, symbol>());
  const objectRequests = useRef(new Map<string, symbol>());
  const [expandedDatabaseKeys, setExpandedDatabaseKeys] = useState<Record<string, boolean>>({});
  const [expandedObjectGroupKeys, setExpandedObjectGroupKeys] = useState<Record<string, boolean>>({});
  const [structureOpen, setStructureOpen] = useState(false);
  const [structureLoading, setStructureLoading] = useState(false);
  const [structureTables, setStructureTables] = useState<DatabaseTableItem[]>([]);
  const [structureError, setStructureError] = useState<ConnectionIssue | null>(null);
  const [selectedTable, setSelectedTable] = useState<DatabaseTableItem | null>(null);
  const [tableColumns, setTableColumns] = useState<DatabaseColumnItem[]>([]);
  const [tableColumnsLoading, setTableColumnsLoading] = useState(false);
  const [tableColumnsError, setTableColumnsError] = useState<ConnectionIssue | null>(null);
  const tableRequest = useRef(0);
  const [columnModalOpen, setColumnModalOpen] = useState(false);
  const [columnForm] = Form.useForm();
  const [contextMenu, setContextMenu] = useState<{
    kind: "connection" | "database";
    connection: DbConnectionItem;
    databaseName?: string;
    x: number;
    y: number;
  } | null>(null);
  const [createTableOpen, setCreateTableOpen] = useState(false);
  const [createTableForm] = Form.useForm();
  const [sqlSuggestions, setSqlSuggestions] = useState<string[]>([]);
  const [activeSqlSuggestion, setActiveSqlSuggestion] = useState(0);
  const [suggestingTable, setSuggestingTable] = useState(false);
  const sqlEditorRef = useRef<HTMLTextAreaElement>(null);

  // 查询标签页
  const [sqlTabs, setSqlTabs] = useState<SqlTabItem[]>([
    { id: "1", title: "查询 1", sql: "" },
  ]);
  const [activeTabId, setActiveTabId] = useState<string>("1");

  // AI Prompt 与执行库
  const [aiPrompt, setAiPrompt] = useState("");
  const [aiGenerating, setAiGenerating] = useState(false);
  const [selectedDb, setSelectedDb] = useState<string>("");
  const [executing, setExecuting] = useState(false);
  const [queryResult, setQueryResult] = useState<DatabaseQueryResult | null>(null);
  const [queryError, setQueryError] = useState<ConnectionIssue | null>(null);
  const [exportError, setExportError] = useState("");
  const [schemaExportError, setSchemaExportError] = useState("");
  const [exporting, setExporting] = useState(false);
  const queryRequest = useRef(0);
  const target = useRef({ connectionId: null as string | null, databaseName: "" });
  const tableTarget = useRef<{ table: DatabaseTableItem | null }>({ table: null });
  const exportRequests = useRef(new Map<ExportKind, symbol>());

  useLayoutEffect(() => {
    subTabRef.current = subTab;
    sqlConnectionsRef.current = sqlConnections;
  }, [sqlConnections, subTab]);

  useLayoutEffect(() => {
    const requests = exportRequests.current;
    return () => requests.clear();
  }, []);

  const [redisPage, setRedisPage] = useState<RedisKeyPage | null>(null);
  const [redisPattern, setRedisPattern] = useState("*");
  const [redisDetail, setRedisDetail] = useState<{ key: string; detail: RedisKeyDetail } | null>(null);
  const [mongoCollections, setMongoCollections] = useState<MongoCollectionItem[]>([]);
  const [mongoDocuments, setMongoDocuments] = useState<QueryRow[]>([]);
  const [browserError, setBrowserError] = useState<{ label: string; issue: ConnectionIssue; retry: () => void } | null>(null);
  const browserRequest = useRef(0);

  const [connectionDialog, setConnectionDialog] = useState<{ preset: string; editing?: DatabaseConnection; defaultServerId?: number } | null>(null);
  const [detailConnection, setDetailConnection] = useState<DbConnectionItem | RedisConnectionItem | null>(null);

  const mapConnection = (connection: DatabaseConnection, aliases = serverNames): DbConnectionItem | RedisConnectionItem => {
    const base = {
      record: connection,
      id: String(connection.id),
      serverId: connection.serverId,
      name: connection.name,
      server: connection.serverId === 0 ? "本机" : aliases[connection.serverId] ?? `server-${connection.serverId}`,
      host: connection.host,
      port: String(connection.port),
      isProdProtect: connection.isProdProtect,
      sshTunnel: connection.sshTunnel,
      aiTier: connection.aiTier,
      createdAt: connection.createdAt,
    };
    if (displayEngineName(connection.engine) === "Redis") {
      return {
        ...base,
        type: "Redis",
        dbIndex: String(connection.dbIndex),
        prodDbList: connection.prodDbList,
      };
    }
    return {
      ...base,
      type: displayEngineName(connection.engine),
      user: connection.username,
      database: connection.namespace || connection.databaseName,
      prodDatabases: connection.prodDatabases,
    };
  };

  useEffect(() => {
    try { localStorage.setItem(TREE_PREFS_KEY, JSON.stringify(treePreferences)); } catch { /* 仍保留会话内筛选 */ }
  }, [treePreferences]);

  const rememberConnection = (id: string) => setTreePreferences((current) => ({
    ...current, recent: [id, ...current.recent.filter((entry) => entry !== id)].slice(0, 20),
  }));

  const toggleFavorite = (id: string) => setTreePreferences((current) => ({
    ...current,
    favorites: current.favorites.includes(id) ? current.favorites.filter((entry) => entry !== id) : [...current.favorites, id],
  }));

  useEffect(() => {
    let cancelled = false;
    setListLoading(true);
    setListError("");
    const listConnections = async () => {
      const connections: DatabaseConnection[] = [];
      let cursor: number | null = null;
      do {
        const page = await resourceConnectionApi.list({ cursor });
        if (cancelled) return connections;
        connections.push(...page.items);
        cursor = page.nextCursor;
      } while (cursor !== null);
      return connections;
    };
    // 服务器别名暂时不可用时，仍保留所有连接的访问入口。
    void Promise.all([listConnections(), serverApi.list().catch(() => null)])
      .then(([connections, servers]) => {
        if (cancelled) return;
        const aliases = servers ? Object.fromEntries(servers.map((item) => [item.id, item.alias])) : serverNames;
        if (servers) {
          setServerNames(aliases);
          setAvailableServers(servers.map((item) => ({ id: item.id, alias: item.alias, hostname: item.hostname, port: item.port })));
        }
        const mapped = connections.map((connection) => mapConnection(connection, aliases));
        setSqlConnections(mapped.filter((connection): connection is DbConnectionItem => connection.type !== "Redis" && connection.type !== "MongoDB" && connection.record.category !== "search" && connection.record.engine !== "minio"));
        setRedisConnections(mapped.filter((connection): connection is RedisConnectionItem => connection.type === "Redis"));
        setMongoConnections(mapped.filter((connection): connection is DbConnectionItem => connection.type === "MongoDB"));
        setSearchConnections(mapped.filter((connection): connection is DbConnectionItem => connection.record.category === "search"));
        setMinioConnections(mapped.filter((connection): connection is DbConnectionItem => connection.record.engine === "minio"));
      })
      .catch((error) => {
          if (!cancelled) setListError(connectionIssue(error, "无法读取本地连接列表。请重试。")?.text ?? "");
      })
      .finally(() => {
        if (!cancelled) setListLoading(false);
      });
    return () => { cancelled = true; };
  }, [listAttempt]);

  useEffect(() => {
    const closeMenu = () => setContextMenu(null);
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") setContextMenu(null);
    };
    document.addEventListener("click", closeMenu);
    document.addEventListener("keydown", closeOnEscape);
    return () => {
      document.removeEventListener("click", closeMenu);
      document.removeEventListener("keydown", closeOnEscape);
    };
  }, []);

  const activeConnections = useMemo(() => {
    if (subTab === "redis") return redisConnections;
    if (subTab === "mongodb") return mongoConnections;
    if (subTab === "search") return searchConnections;
    if (subTab === "minio") return minioConnections;
    return sqlConnections;
  }, [minioConnections, mongoConnections, redisConnections, searchConnections, sqlConnections, subTab]);

  const canAccessSqlSchema = (connection: ConnectionItem | null | undefined) =>
    subTabRef.current === "sql" && connection?.record.category === "sql";

  const treeSearch = filterText.trim().toLowerCase();
  const matchesTreeSearch = (...values: string[]) =>
    !treeSearch || values.some((value) => value.toLowerCase().includes(treeSearch));
  const matchesConnection = (connection: DbConnectionItem | RedisConnectionItem) =>
    matchesTreeSearch(connection.name, connection.server, connection.host, connection.type,
      "database" in connection ? connection.database ?? "" : "");
  const matchesObject = (item: DatabaseTableItem) => matchesTreeSearch(item.name, item.tableType);
  const matchesDatabase = (connectionId: string, name: string) =>
    matchesTreeSearch(name) || (databaseObjects[`${connectionId}:${name}`] ?? []).some(matchesObject);
  const filteredConnections = filterConnections<ConnectionItem>(activeConnections.filter((connection) =>
    (serverFilter === "all" || String(connection.serverId) === serverFilter) &&
    (matchesConnection(connection) || (databaseOptions[connection.id] ?? []).some((name) => matchesDatabase(connection.id, name))),
  ), treeQuickFilter, treePreferences.favorites, treePreferences.recent);

  const sqlConnectionGroups = (() => {
    const groups = new Map<string, Array<DbConnectionItem | RedisConnectionItem>>();
    filteredConnections.forEach((connection) => {
      const engine = displayEngineName(connection.type);
      groups.set(engine, [...(groups.get(engine) ?? []), connection]);
    });
    const entries = [...groups.entries()];
    return (treeQuickFilter === "recent" ? entries : entries
      .sort(([left], [right]) => {
        const leftIndex = SQL_ENGINE_GROUP_ORDER.indexOf(left);
        const rightIndex = SQL_ENGINE_GROUP_ORDER.indexOf(right);
        if (leftIndex < 0 && rightIndex < 0) return left.localeCompare(right);
        if (leftIndex < 0) return 1;
        if (rightIndex < 0) return -1;
        return leftIndex - rightIndex;
      }))
      .map(([engine, connections]) => ({ engine, connections }));
  })();

  const selectedConnection = useMemo(
    () => activeConnections.find((connection) => connection.id === selectedConnectionId) ?? null,
    [activeConnections, selectedConnectionId],
  );

  const clearQueryResult = () => {
    queryRequest.current += 1;
    setQueryResult(null);
    setQueryError(null);
    setExportError("");
    setExporting(false);
    setExecuting(false);
  };

  const selectTableTarget = (table: DatabaseTableItem | null) => {
    const previous = tableTarget.current.table;
    if (previous?.name !== table?.name || previous?.tableType !== table?.tableType) {
      tableTarget.current = { table };
      clearQueryResult();
      setSchemaExportError("");
    }
    setSelectedTable(table);
  };

  const clearTable = () => {
    tableRequest.current += 1;
    selectTableTarget(null);
    setTableColumns([]);
    setTableColumnsError(null);
    setTableColumnsLoading(false);
  };

  const selectTarget = (connectionId: string | null, databaseName = "", force = false) => {
    const previous = target.current;
    if (!force && previous.connectionId === connectionId && previous.databaseName === databaseName) return;
    target.current = { connectionId, databaseName };
    setSelectedConnectionId(connectionId);
    setSelectedDb(databaseName);
    clearTable();
    clearQueryResult();
    setSchemaExportError("");
    setStructureOpen(false);
    setStructureLoading(false);
    setStructureTables([]);
    setStructureError(null);
    setSqlSuggestions([]);
    setRedisPage(null);
    setRedisDetail(null);
    setMongoCollections([]);
    setMongoDocuments([]);
    setBrowserError(null);
    browserRequest.current += 1;
  };

  const selectEngine = (engine: DatabaseSubTab) => {
    if (engine === subTab) return;
    selectTarget(null);
    setFilterText("");
    subTabRef.current = engine;
    setSubTab(engine);
  };

  const beginExport = (kind: ExportKind) => {
    const selection = target.current;
    const table = tableTarget.current;
    const query = queryRequest.current;
    const requiresCurrentQuery = kind === "queryCsv" || kind === "tableCsv";
    const request = Symbol();
    exportRequests.current.set(kind, request);
    // 比较选择记录的身份，即使切走后又选回同一个库表，旧导出也应作废。
    return () => exportRequests.current.get(kind) === request
      && target.current === selection
      && tableTarget.current === table
      && (!requiresCurrentQuery || queryRequest.current === query);
  };

  const selectConnection = (connection: ConnectionItem, loadObjects = true) => {
    rememberConnection(connection.id);
    if (target.current.connectionId !== connection.id) {
      selectTarget(connection.id, "database" in connection ? connection.database ?? "" : "");
    }
    setExpandedConnectionIds((current) => ({ ...current, [connection.id]: true }));
    if (loadObjects && connection.type !== "MongoDB" && connection.type !== "Redis" && connection.record.category !== "search" && connection.record.engine !== "minio" && connection.record.capabilities?.listNamespaces !== false) {
      void handleLoadSqlDatabases(connection.id, true);
    }
  };

  const clearConnectionStatus = (id: string) => {
    probeRequests.current.delete(id);
    databaseRequests.current.delete(id);
    for (const key of objectRequests.current.keys()) {
      if (key.startsWith(`${id}:`)) objectRequests.current.delete(key);
    }
    setDiagnosis((current) => Object.fromEntries(Object.entries(current).filter(([key]) => key !== id)));
    setDatabaseOptions((current) => Object.fromEntries(Object.entries(current).filter(([key]) => key !== id)));
    setDatabaseLoading((current) => ({ ...current, [id]: false }));
    setDatabaseErrors((current) => ({ ...current, [id]: null }));
    const withoutObjects = <T,>(current: Record<string, T>) =>
      Object.fromEntries(Object.entries(current).filter(([key]) => !key.startsWith(`${id}:`)));
    setDatabaseObjects(withoutObjects);
    setDatabaseObjectErrors(withoutObjects);
    setDatabaseObjectLoading(withoutObjects);
  };

  const diagnoseConnection = async (connection: ConnectionItem) => {
    const { id, record } = connection;
    if (record.capabilities?.testConnection === false || probeRequests.current.has(id)) return false;
    const request = Symbol();
    probeRequests.current.set(id, request);
    setDiagnosis((current) => ({ ...current, [id]: { status: "running" } }));
    try {
      // 旧探针保留部分错误细节。界面仅显示归类后的恢复文案。
      const result = await databaseApi.testSaved(record.id);
      if (probeRequests.current.get(id) !== request) return false;
      if (!result.ok) throw result;
      setDiagnosis((current) => ({ ...current, [id]: { status: "ok", latencyMs: result.latencyMs } }));
      return true;
    } catch (error) {
      if (probeRequests.current.get(id) !== request) return false;
      const issue = connectionIssue(error, "诊断失败。请检查连接配置和服务状态后重试。", record.connectionMode === "agent");
      setDiagnosis((current) => {
        if (issue) return { ...current, [id]: { status: "error", issue } };
        return Object.fromEntries(Object.entries(current).filter(([key]) => key !== id));
      });
      return false;
    } finally {
      if (probeRequests.current.get(id) === request) probeRequests.current.delete(id);
    }
  };

  const objectIssue = (id: string, error: unknown, fallback: string) =>
    connectionIssue(error, fallback, activeConnections.find((connection) => connection.id === id)?.record.connectionMode === "agent");

  const handleLoadSqlDatabases = async (
    connectionId: string,
    selectFirst = false,
    force = false,
  ) => {
    const selection = target.current;
    const selectDefault = (names: string[]) => {
      if (!selectFirst || selection.connectionId !== connectionId || target.current !== selection || !names.length) return;
      const name = names.includes(selection.databaseName) ? selection.databaseName : names[0];
      selectTarget(connectionId, name);
      setExpandedDatabaseKeys((current) => ({ ...current, [`${connectionId}:${name}`]: true }));
      void handleLoadDatabaseObjects(connectionId, name, force);
    };
    if (!force && Object.prototype.hasOwnProperty.call(databaseOptions, connectionId)) {
      selectDefault(databaseOptions[connectionId]);
      return;
    }
    // 同一连接的列表刷新只采纳最近发出的请求。
    const request = Symbol();
    databaseRequests.current.set(connectionId, request);
    setDatabaseErrors((current) => ({ ...current, [connectionId]: null }));
    setDatabaseLoading((current) => ({ ...current, [connectionId]: true }));
    try {
      const names = await databaseApi.listDatabases(Number(connectionId));
      if (databaseRequests.current.get(connectionId) !== request) return;
      setDatabaseOptions((current) => ({ ...current, [connectionId]: names }));
      selectDefault(names);
    } catch (error) {
      if (databaseRequests.current.get(connectionId) === request) {
        setDatabaseErrors((current) => ({ ...current, [connectionId]: objectIssue(connectionId, error, "数据库列表读取失败。请重试加载。") }));
      }
    } finally {
      if (databaseRequests.current.get(connectionId) === request) {
        databaseRequests.current.delete(connectionId);
        setDatabaseLoading((current) => ({ ...current, [connectionId]: false }));
      }
    }
  };

  const handleLoadDatabaseObjects = async (connectionId: string, databaseName: string, force = false) => {
    const connection = sqlConnectionsRef.current.find((item) => item.id === connectionId);
    if (!canAccessSqlSchema(connection)) return false;

    const key = `${connectionId}:${databaseName}`;
    if (objectRequests.current.has(key)) return false;
    if (!force && Object.prototype.hasOwnProperty.call(databaseObjects, key)) return true;

    const request = Symbol();
    objectRequests.current.set(key, request);
    setDatabaseObjectErrors((current) => ({ ...current, [key]: null }));
    setDatabaseObjectLoading((current) => ({ ...current, [key]: true }));
    try {
      const objects = await databaseApi.listTables(Number(connectionId), databaseName);
      if (objectRequests.current.get(key) !== request) return false;
      setDatabaseObjects((current) => ({ ...current, [key]: objects }));
      return true;
    } catch (error) {
      if (objectRequests.current.get(key) === request) {
        setDatabaseObjectErrors((current) => ({ ...current, [key]: objectIssue(connectionId, error, "未能读取库表对象。请重试加载。") }));
      }
      return false;
    } finally {
      if (objectRequests.current.get(key) === request) {
        objectRequests.current.delete(key);
        setDatabaseObjectLoading((current) => ({ ...current, [key]: false }));
      }
    }
  };

  const handleCreateTable = async () => {
    if (!selectedConnectionId || !selectedDb) return;
    try {
      const values = await createTableForm.validateFields();
      const tableName = String(values.name).trim();
      const columns = String(values.columns).trim();
      if (!/^[A-Za-z_][A-Za-z0-9_$]*$/.test(tableName)) {
        throw new Error("表名只能包含字母、数字、下划线或 $，且不能以数字开头");
      }
      await databaseApi.query(Number(selectedConnectionId), `CREATE TABLE ${tableName} (${columns});`, selectedDb);
      message.success(`表 ${tableName} 已创建`);
      setCreateTableOpen(false);
      createTableForm.resetFields();
      const key = `${selectedConnectionId}:${selectedDb}`;
      setDatabaseObjects((current) => {
        const next = { ...current };
        delete next[key];
        return next;
      });
      await handleLoadDatabaseObjects(selectedConnectionId, selectedDb);
    } catch (error) {
      if (error && typeof error === "object" && "errorFields" in error) return;
      message.error(getErrorMessage(error));
    }
  };

  const handleRunSqlFile = async (connectionId: string, databaseName: string) => {
    const selection = target.current;
    const request = queryRequest.current;
    try {
      const selected = await openFile({
        title: "选择 SQL 文件",
        multiple: false,
        directory: false,
        filters: [{ name: "SQL 文件", extensions: ["sql", "txt"] }],
      });
      const path = Array.isArray(selected) ? selected[0] : selected;
      if (!path) return;
      const sql = await fileApi.readText(path);
      if (target.current !== selection || queryRequest.current !== request) return;
      if (!sql.trim()) {
        message.warning("SQL 文件为空");
        return;
      }
      updateCurrentTabSql(sql);
      await runSql(connectionId, databaseName, sql);
    } catch (error) {
      if (target.current === selection && queryRequest.current === request) {
        clearQueryResult();
        setQueryError(objectIssue(connectionId, error, "SQL 文件执行失败。请检查语句和执行权限。"));
      }
    }
  };

  const handleDumpDatabaseSql = async (connectionId: string, databaseName: string) => {
    const connection = activeConnections.find((item) => item.id === connectionId);
    if (!canAccessSqlSchema(connection)) return;
    if (target.current.connectionId !== connectionId || target.current.databaseName !== databaseName) return;
    const isCurrent = beginExport("databaseSql");
    setSchemaExportError("");
    try {
      const key = `${connectionId}:${databaseName}`;
      let objects = databaseObjects[key];
      if (!objects) {
        objects = await databaseApi.listTables(Number(connectionId), databaseName);
        if (!isCurrent()) return;
        const loadedObjects = objects;
        setDatabaseObjects((current) => ({ ...current, [key]: loadedObjects }));
      }
      const tables = objects.filter((item) => {
        const type = item.tableType.toLowerCase();
        return type === "table" || type === "base table" || type.includes("table");
      });
      if (tables.length === 0) {
        message.info("当前数据库没有可导出的表");
        return;
      }
      const definitions = await Promise.all(tables.map((table) =>
        databaseApi.tableDdl(Number(connectionId), databaseName, table.name),
      ));
      if (!isCurrent()) return;
      const path = await save({
        title: "导出数据库 SQL",
        defaultPath: `${databaseName}-schema.sql`,
        filters: [{ name: "SQL 文件", extensions: ["sql"] }],
      });
      if (!path || !isCurrent()) return;
      await fileApi.writeText(path, `-- Database: ${databaseName}\n\n${definitions.join("\n\n")}`);
      if (isCurrent()) message.success(`数据库 SQL 已导出到 ${path}`);
    } catch (error) {
      if (isCurrent()) setSchemaExportError(getErrorMessage(error));
    }
  };

  const handleDbContextAction = async (action: string) => {
    const current = contextMenu;
    setContextMenu(null);
    if (!current) return;
    const connectionId = current.connection.id;
    if (current.kind === "connection") {
      if (action === "reconnect" || action === "test") {
        if (await diagnoseConnection(current.connection) && action === "reconnect" && current.connection.record.capabilities?.listNamespaces !== false) {
          await handleLoadSqlDatabases(connectionId, true, true);
        }
      } else if (action === "edit") {
        handleEditDbConnection(current.connection);
      } else if (action === "copy") {
        try {
          await navigator.clipboard.writeText(current.connection.name);
          message.success("连接名称已复制");
        } catch (error) {
          message.error(getErrorMessage(error));
        }
      } else if (action === "delete") {
        handleDeleteConnection(current.connection);
      }
      return;
    }

    const databaseName = current.databaseName;
    if (!databaseName) return;
    if (action === "search") {
      clearTable();
      const engine = current.connection.type.toLowerCase();
      const searchSql = engine === "sqlite"
        ? "SELECT name, type FROM sqlite_master WHERE type IN ('table', 'view') ORDER BY name;"
        : engine === "oracle"
          ? "SELECT table_name FROM user_tables ORDER BY table_name;"
          : engine === "clickhouse"
            ? "SHOW TABLES;"
            : `SELECT table_name, table_type FROM information_schema.tables WHERE table_schema = '${databaseName}';`;
      updateCurrentTabSql(`-- 在数据库 ${databaseName} 中查询\n${searchSql}`);
      message.info("已将数据库搜索语句放入 SQL 编辑器");
    } else if (action === "createTable") {
      createTableForm.resetFields();
      setCreateTableOpen(true);
    } else if (action === "runSql") {
      await handleRunSqlFile(connectionId, databaseName);
    } else if (action === "dumpSql") {
      await handleDumpDatabaseSql(connectionId, databaseName);
    } else if (action === "tableList") {
      clearTable();
      setExpandedDatabaseKeys((expanded) => ({ ...expanded, [`${connectionId}:${databaseName}`]: true }));
      await handleLoadDatabaseObjects(connectionId, databaseName);
    } else if (action === "copy") {
      try {
        await navigator.clipboard.writeText(databaseName);
        message.success("数据库名称已复制");
      } catch (error) {
        message.error(getErrorMessage(error));
      }
    } else if (action === "refresh") {
      if (await handleLoadDatabaseObjects(connectionId, databaseName, true)) message.success("数据库对象已刷新");
    } else if (action === "delete") {
      if (current.connection.type === "SQLite") {
        message.warning("SQLite 不支持删除数据库节点，请直接管理数据库文件");
        return;
      }
      Modal.confirm({
        title: `删除数据库“${databaseName}”？`,
        content: "该操作会执行 DROP DATABASE，数据库中的表和数据将永久删除。",
        okText: "确认删除",
        okButtonProps: { danger: true },
        cancelText: "取消",
        onOk: async () => {
          try {
            await databaseApi.query(Number(connectionId), `DROP DATABASE ${databaseName};`, databaseName);
            setDatabaseOptions((current) => ({ ...current, [connectionId]: (current[connectionId] ?? []).filter((item) => item !== databaseName) }));
            if (target.current.connectionId === connectionId && target.current.databaseName === databaseName) {
              selectTarget(connectionId);
            }
            message.success(`数据库 ${databaseName} 已删除`);
          } catch (error) {
            message.error(getErrorMessage(error));
          }
        },
      });
    }
  };

  const handleSelectTable = async (connectionId: string, databaseName: string, table: DatabaseTableItem) => {
    const connection = sqlConnections.find((item) => item.id === connectionId);
    if (!connection || table.tableType.toLowerCase().includes("view") === false && table.tableType.toLowerCase() !== "table" && table.tableType.toLowerCase() !== "base table") {
      return;
    }
    selectTarget(connectionId, databaseName);
    const request = ++tableRequest.current;
    selectTableTarget(table);
    setTableColumns([]);
    setTableColumnsError(null);
    setTableColumnsLoading(true);
    // 编辑器立即跟随本次点击，慢返回的字段请求只更新对应表。
    updateCurrentTabSql(`SELECT * FROM ${table.name} LIMIT 100;`);
    try {
      const columns = await databaseApi.listColumns(Number(connectionId), databaseName, table.name);
      if (tableRequest.current === request) setTableColumns(columns);
    } catch (error) {
      if (tableRequest.current === request) setTableColumnsError(objectIssue(connectionId, error, "字段读取失败。请重试加载。"));
    } finally {
      if (tableRequest.current === request) setTableColumnsLoading(false);
    }
  };

  const refreshSelectedTable = async () => {
    if (!selectedConnectionId || !selectedDb || !selectedTable) return;
    await handleSelectTable(selectedConnectionId, selectedDb, selectedTable);
  };

  const handleAddColumn = async () => {
    if (!selectedConnectionId || !selectedDb || !selectedTable) return;
    try {
      const values = await columnForm.validateFields();
      await databaseApi.addColumn({
        connectionId: Number(selectedConnectionId),
        databaseName: selectedDb,
        tableName: selectedTable.name,
        name: values.name.trim(),
        dataType: values.dataType.trim(),
        nullable: values.nullable !== false,
        defaultValue: values.defaultValue?.trim() || undefined,
      });
      message.success("字段已创建");
      setColumnModalOpen(false);
      columnForm.resetFields();
      await refreshSelectedTable();
    } catch (error) {
      if (error && typeof error === "object" && "errorFields" in error) return;
      message.error(getErrorMessage(error));
    }
  };

  const handleDropColumn = (column: DatabaseColumnItem) => {
    if (!selectedConnectionId || !selectedDb || !selectedTable) return;
    if (column.primaryKey) {
      message.warning("主键字段不能直接删除，请先调整表约束");
      return;
    }
    Modal.confirm({
      title: `删除字段“${column.name}”？`,
      content: "删除字段会直接修改远端表结构，请确认已备份数据。",
      okText: "删除字段",
      okButtonProps: { danger: true },
      cancelText: "取消",
      onOk: async () => {
        try {
          await databaseApi.dropColumn(Number(selectedConnectionId), selectedDb, selectedTable.name, column.name);
          message.success("字段已删除");
          await refreshSelectedTable();
        } catch (error) {
          message.error(getErrorMessage(error));
        }
      },
    });
  };

  const handleExportTableCsv = async () => {
    const { connectionId, databaseName } = target.current;
    const { table } = tableTarget.current;
    if (!connectionId || !databaseName || !table) return;
    const isCurrent = beginExport("tableCsv");
    try {
      const result = await databaseApi.query(Number(connectionId), `SELECT * FROM ${table.name};`, databaseName);
      if (!isCurrent()) return;
      const csv = [
        result.columns.map(escapeCsv).join(","),
        ...result.rows.map((row) => row.map(escapeCsv).join(",")),
      ].join("\n");
      const path = await save({
        title: "导出表 CSV",
        defaultPath: `${table.name}-${Date.now()}.csv`,
        filters: [{ name: "CSV 文件", extensions: ["csv"] }],
      });
      if (!path || !isCurrent()) return;
      await fileApi.writeText(path, `\uFEFF${csv}`);
      if (isCurrent()) message.success(`CSV 已导出到 ${path}`);
    } catch (error) {
      if (isCurrent()) message.error(getErrorMessage(error));
    }
  };

  const handleExportTableSql = async () => {
    const { connectionId, databaseName } = target.current;
    const { table } = tableTarget.current;
    if (!connectionId || !databaseName || !table) return;
    const isCurrent = beginExport("tableSql");
    try {
      const ddl = await databaseApi.tableDdl(Number(connectionId), databaseName, table.name);
      if (!isCurrent()) return;
      const path = await save({
        title: "导出表 SQL",
        defaultPath: `${table.name}-schema.sql`,
        filters: [{ name: "SQL 文件", extensions: ["sql"] }],
      });
      if (!path || !isCurrent()) return;
      await fileApi.writeText(path, ddl);
      if (isCurrent()) message.success(`SQL 已导出到 ${path}`);
    } catch (error) {
      if (isCurrent()) message.error(getErrorMessage(error));
    }
  };

  const toggleDatabaseNode = (connection: DbConnectionItem, databaseName: string) => {
    const key = `${connection.id}:${databaseName}`;
    const nextExpanded = !expandedDatabaseKeys[key];
    setExpandedDatabaseKeys((current) => ({ ...current, [key]: nextExpanded }));
    selectTarget(connection.id, databaseName);
    clearTable();
    if (nextExpanded) void handleLoadDatabaseObjects(connection.id, databaseName);
  };

  const toggleObjectGroup = (databaseKey: string, groupKey: string) => {
    const key = `${databaseKey}:${groupKey}`;
    setExpandedObjectGroupKeys((current) => ({ ...current, [key]: !(current[key] ?? groupKey === "table") }));
  };

  // 当前活跃标签的 SQL 内容
  const currentTab = sqlTabs.find((t) => t.id === activeTabId) || sqlTabs[0];
  const selectQueryTab = (id: string) => {
    if (id === activeTabId) return;
    clearQueryResult();
    setSqlSuggestions([]);
    setActiveTabId(id);
  };
  const updateCurrentTabSql = (val: string) => {
    setSqlTabs((prev) =>
      prev.map((t) => (t.id === activeTabId ? { ...t, sql: val } : t))
    );
  };

  const refreshSqlSuggestions = (sql: string, caret: number) => {
    const result = getSqlSuggestions(sql, caret, structureTables.map((table) => table.name));
    setSqlSuggestions(result.items);
    setSuggestingTable(result.tableContext);
    setActiveSqlSuggestion(0);
  };

  const applySqlSuggestion = (suggestion: string) => {
    const editor = sqlEditorRef.current;
    if (!editor) return;
    const caret = editor.selectionStart;
    const result = getSqlSuggestions(currentTab.sql, caret, structureTables.map((table) => table.name));
    const nextSql = `${currentTab.sql.slice(0, result.start)}${suggestion}${currentTab.sql.slice(caret)}`;
    const nextCaret = result.start + suggestion.length;
    updateCurrentTabSql(nextSql);
    setSqlSuggestions([]);
    requestAnimationFrame(() => {
      editor.focus();
      editor.setSelectionRange(nextCaret, nextCaret);
    });
  };

  const handleSqlEditorKeyDown = (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (sqlSuggestions.length === 0) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const direction = event.key === "ArrowDown" ? 1 : -1;
      setActiveSqlSuggestion((current) => (current + direction + sqlSuggestions.length) % sqlSuggestions.length);
    } else if (event.key === "Enter" || event.key === "Tab") {
      event.preventDefault();
      applySqlSuggestion(sqlSuggestions[activeSqlSuggestion]);
    } else if (event.key === "Escape") {
      setSqlSuggestions([]);
    }
  };

  // 添加新 SQL 标签
  const handleAddNewSqlTab = () => {
    const nextNum = sqlTabs.length + 1;
    const newId = String(Date.now());
    const newTab: SqlTabItem = {
      id: newId,
      title: `查询 ${nextNum}`,
      sql: "",
    };
    setSqlTabs((prev) => [...prev, newTab]);
    selectQueryTab(newId);
    message.info(`已新建 [${newTab.title}] 工作区`);
  };

  // 关闭 SQL 标签
  const handleCloseSqlTab = (id: string, e: React.MouseEvent) => {
    e.stopPropagation();
    if (sqlTabs.length <= 1) {
      message.warning("至少保留一个查询标签");
      return;
    }
    const nextTabs = sqlTabs.filter((t) => t.id !== id);
    setSqlTabs(nextTabs);
    if (activeTabId === id) {
      selectQueryTab(nextTabs[nextTabs.length - 1].id);
    }
  };

  // AI 生成 SQL
  const handleAiGenerate = () => {
    setAiGenerating(true);
    message.loading({ content: "🤖 AI 正在基于数据库 Schema 生成优化 SQL...", key: "aiGen" });
    setTimeout(() => {
      const promptLower = aiPrompt.toLowerCase();
      let generatedSql = "";
      if (promptLower.includes("用户") || promptLower.includes("状态")) {
        generatedSql =
          "-- AI 根据需求生成：统计各状态用户数量及活跃时间\nSELECT status, COUNT(*) AS user_count, MAX(last_login_time) AS latest_active\nFROM sys_users\nGROUP BY status\nORDER BY user_count DESC;";
      } else if (promptLower.includes("天") || promptLower.includes("订单")) {
        generatedSql =
          "-- AI 根据需求生成：按天聚合订单总量\nSELECT DATE(created_at) AS order_date, COUNT(*) AS total_orders, SUM(amount) AS total_revenue\nFROM sys_orders\nGROUP BY DATE(created_at)\nORDER BY order_date DESC LIMIT 30;";
      } else {
        generatedSql =
          "-- AI 生成优化 SQL\nSELECT id, username, email, role, status, created_at\nFROM sys_users\nORDER BY id DESC\nLIMIT 24;";
      }
      updateCurrentTabSql(generatedSql);
      setAiGenerating(false);
      message.success({ content: "✨ AI 已成功生成 SQL 脚本", key: "aiGen" });
    }, 600);
  };

  // 快捷试词点击
  const handleSetSample = (sql: string) => {
    updateCurrentTabSql(sql);
    message.info("已载入快捷 SQL 查询");
  };

  const runSql = async (connectionId: string, databaseName: string, sql: string) => {
    clearQueryResult();
    const request = queryRequest.current;
    setExecuting(true);
    try {
      const result = await databaseApi.query(Number(connectionId), sql, databaseName);
      if (request === queryRequest.current) setQueryResult(result);
    } catch (error) {
      if (request === queryRequest.current) setQueryError(objectIssue(connectionId, error, "SQL 执行失败。请检查语句和执行权限。"));
    } finally {
      if (request === queryRequest.current) setExecuting(false);
    }
  };

  // 执行 SQL
  const handleExecuteSql = async () => {
    const sql = currentTab?.sql?.trim();
    if (!sql) {
      message.warning("⚠️ 请输入或由 AI 生成要执行的 SQL 语句");
      return;
    }
    if (!selectedConnection) {
      message.warning("请先在左侧连接树选择数据库连接");
      return;
    }
    if (!selectedDb) {
      message.warning("请先选择要执行的数据库");
      return;
    }
    setQueryHistory((current) => [
      { sql, createdAt: new Date().toLocaleString() },
      ...current,
    ].slice(0, 50));
    await runSql(selectedConnection.id, selectedDb, sql);
  };

  // 解释 SQL 执行计划：通过远端数据库的 EXPLAIN 返回真实结果。
  const handleExplainSql = async () => {
    const sql = currentTab?.sql?.trim();
    if (!sql) {
      message.warning("⚠️ 请输入要分析解释的 SQL 语句");
      return;
    }
    if (!selectedConnection || selectedConnection.type === "Redis" || selectedConnection.type === "MongoDB") {
      message.warning("请先选择 SQL 数据库连接");
      return;
    }
    if (!selectedDb) {
      message.warning("请先选择要执行的数据库");
      return;
    }
    const explainSql = /^\s*explain\b/i.test(sql) ? sql : `EXPLAIN ${sql}`;
    await runSql(selectedConnection.id, selectedDb, explainSql);
  };

  // 清空编辑器
  const handleClearSql = () => {
    updateCurrentTabSql("");
    clearQueryResult();
    message.info("SQL 编辑器已清空");
  };

  const handleOpenDbModal = (preset = "mysql") => setConnectionDialog({ preset });

  const handleEditDbConnection = (connection: DbConnectionItem | RedisConnectionItem) => {
    setConnectionDialog({ preset: connection.record.engine, editing: connection.record });
  };

  const handleSavedConnection = (connection: DatabaseConnection) => {
    const mapped = mapConnection(connection);
    const replaceOrAppend = <T extends { id: string },>(items: T[], item: T) =>
      items.some(({ id }) => id === item.id) ? items.map((entry) => entry.id === item.id ? item : entry) : [...items, item];
    const category: DatabaseSubTab = "dbIndex" in mapped ? "redis" : mapped.type === "MongoDB" ? "mongodb" : mapped.record.category === "search" ? "search" : mapped.record.engine === "minio" ? "minio" : "sql";
    if ("dbIndex" in mapped) setRedisConnections((items) => replaceOrAppend(items, mapped));
    else if (mapped.type === "MongoDB") setMongoConnections((items) => replaceOrAppend(items, mapped));
    else if (mapped.record.category === "search") setSearchConnections((items) => replaceOrAppend(items, mapped));
    else if (mapped.record.engine === "minio") setMinioConnections((items) => replaceOrAppend(items, mapped));
    else {
      const nextSqlConnections = replaceOrAppend(sqlConnectionsRef.current, mapped);
      sqlConnectionsRef.current = nextSqlConnections;
      setSqlConnections(nextSqlConnections);
    }

    if (serverFilter !== "all" && serverFilter !== String(mapped.serverId)) setServerFilter("all");
    subTabRef.current = category;
    setSubTab(category);
    setTreeQuickFilter("all");
    setFilterText("");
    setExpandedEngineGroups((current) => ({ ...current, [mapped.type]: true }));
    clearConnectionStatus(mapped.id);
    selectTarget(mapped.id, "database" in mapped ? mapped.database ?? "" : "", true);
    rememberConnection(mapped.id);
    setExpandedConnectionIds((current) => ({ ...current, [mapped.id]: true }));
    if (category === "sql" && connection.capabilities?.listNamespaces !== false) void handleLoadSqlDatabases(mapped.id, true, true);
    setConnectionDialog(null);
    message.success("连接已保存");
  };

  const handleDeleteConnection = (connection: DbConnectionItem | RedisConnectionItem) => {
    Modal.confirm({
      title: "删除数据库连接？",
      content: `将删除连接“${connection.name}”，系统凭据也会一并移除。`,
      okText: "删除",
      okButtonProps: { danger: true },
      cancelText: "取消",
      onOk: async () => {
        try {
          await resourceConnectionApi.remove(Number(connection.id));
          clearConnectionStatus(connection.id);
          setTreePreferences(({ favorites, recent }) => ({
            favorites: favorites.filter((id) => id !== connection.id),
            recent: recent.filter((id) => id !== connection.id),
          }));
          setSqlConnections((items) => items.filter((item) => item.id !== connection.id));
          setRedisConnections((items) => items.filter((item) => item.id !== connection.id));
          setMongoConnections((items) => items.filter((item) => item.id !== connection.id));
          setSearchConnections((items) => items.filter((item) => item.id !== connection.id));
          setMinioConnections((items) => items.filter((item) => item.id !== connection.id));
          if (target.current.connectionId === connection.id) selectTarget(null);
          message.success("数据库连接已删除");
        } catch (error) {
          message.error(getErrorMessage(error));
        }
      },
    });
  };

  const handleProbeSelectedConnection = async () => {
    if (!selectedConnection) return;
    const selection = target.current;
    if (!await diagnoseConnection(selectedConnection) || target.current !== selection) return;
    if (selectedConnection.type === "Redis") await handleLoadRedisKeys();
    else if (selectedConnection.type === "MongoDB") await handleLoadMongoCollections();
  };

  const loadBrowserData = async (
    label: string,
    load: (apply: (update: () => void) => void) => Promise<void>,
  ) => {
    if (!selectedConnection) return;
    const request = ++browserRequest.current;
    const apply = (update: () => void) => {
      if (browserRequest.current === request) update();
    };
    setExecuting(true);
    setBrowserError(null);
    try {
      await load(apply);
    } catch (error) {
      const issue = objectIssue(selectedConnection.id, error, "对象读取失败。请重试加载。");
      if (issue) apply(() => setBrowserError({ label, issue, retry: () => void loadBrowserData(label, load) }));
    } finally {
      apply(() => setExecuting(false));
    }
  };

  const handleLoadRedisKeys = async (position: RedisScanPosition | null = null) => {
    if (!selectedConnection || selectedConnection.type !== "Redis") return;
    const capabilities = selectedConnection.record.capabilities;
    if (capabilities?.executeRead === false || capabilities?.listObjects === false) return;
    const pattern = redisPattern || "*";
    await loadBrowserData("无法加载 Redis 键", async (apply) => {
      const page = await databaseApi.redisScan(Number(selectedConnection.id), pattern, position);
      apply(() => {
        setRedisPage(page);
        setRedisDetail(null);
      });
    });
  };

  const handleReadRedisValue = async (key: string) => {
    if (!selectedConnection || selectedConnection.type !== "Redis") return;
    const capabilities = selectedConnection.record.capabilities;
    if (capabilities?.executeRead === false || capabilities?.inspectObject === false) return;
    setRedisDetail(null);
    await loadBrowserData("无法读取 Redis 键值", async (apply) => {
      const detail = await databaseApi.redisInspect(Number(selectedConnection.id), key);
      apply(() => setRedisDetail({ key, detail }));
    });
  };

  const handleLoadMongoCollections = async () => {
    if (!selectedConnection || selectedConnection.type !== "MongoDB") return;
    await loadBrowserData("无法加载 MongoDB 集合", async (apply) => {
      const collections = await databaseApi.mongoCollections(Number(selectedConnection.id));
      apply(() => {
        setMongoCollections(collections);
        setMongoDocuments([]);
      });
    });
  };

  const handleReadMongoCollection = async (collection: string) => {
    if (!selectedConnection || selectedConnection.type !== "MongoDB") return;
    setMongoDocuments([]);
    await loadBrowserData("无法读取 MongoDB 集合文档", async (apply) => {
      const raw = await databaseApi.mongoQuery(Number(selectedConnection.id), collection);
      const parsed: unknown = JSON.parse(raw || "[]");
      if (!Array.isArray(parsed)) throw new Error("MongoDB 返回的数据格式无效");
      const rows = parsed.map((document) => {
        if (!document || typeof document !== "object") return { value: String(document) };
        return Object.fromEntries(Object.entries(document).map(([key, value]) => [
          key,
          typeof value === "string" ? value : JSON.stringify(value),
        ]));
      });
      apply(() => setMongoDocuments(rows));
    });
  };

  // 查询结果按服务端返回的列名动态生成，避免把结果强行映射成演示用户表。
  const resultColumns = queryResult?.columns.map((column, index) => ({
    title: column,
    key: index,
    render: (_value: unknown, row: string[]) => <span className="font-mono">{row[index] ?? ""}</span>,
  }));

  const handleExportCsv = async () => {
    if (!queryResult?.columns.length || exporting) return;
    const { columns, rows } = queryResult;
    const isCurrent = beginExport("queryCsv");
    const csv = [
      columns.map(escapeCsv).join(","),
      ...rows.map((row) => columns.map((_, index) => escapeCsv(row[index] ?? "")).join(",")),
    ].join("\r\n");
    setExportError("");
    setExporting(true);
    try {
      const path = await save({
        title: "导出查询结果",
        defaultPath: `query-result-${Date.now()}.csv`,
        filters: [{ name: "CSV 文件", extensions: ["csv"] }],
      });
      if (!path || !isCurrent()) return;
      await fileApi.writeText(path, `\uFEFF${csv}`);
      if (isCurrent()) message.success(`CSV 已导出到 ${path}`);
    } catch (error) {
      if (isCurrent()) setExportError(getErrorMessage(error));
    } finally {
      if (isCurrent()) setExporting(false);
    }
  };

  const handleCopyJson = async () => {
    if (!queryResult?.rows.length) return;
    try {
      const { columns, rows } = queryResult;
      // 重名列无法映射到 JSON 对象，保留有序列与值以免丢失数据。
      const data = new Set(columns).size === columns.length
        ? rows.map((row) => Object.fromEntries(columns.map((column, index) => [column, row[index] ?? ""])))
        : { columns, rows };
      await navigator.clipboard.writeText(JSON.stringify(data, null, 2));
      message.success("结果集 JSON 已复制");
    } catch (error) {
      message.error(getErrorMessage(error));
    }
  };

  const handleShowStructure = async () => {
    if (!selectedConnection || !canAccessSqlSchema(selectedConnection)) {
      message.warning("请先选择 SQL 数据库连接");
      return;
    }
    if (!selectedDb) {
      message.warning("请先选择要查看结构的数据库");
      return;
    }
    setStructureLoading(true);
    setStructureOpen(true);
    setStructureError(null);
    setStructureTables([]);
    const selection = target.current;
    try {
      const tables = await databaseApi.listTables(Number(selectedConnection.id), selectedDb);
      if (target.current === selection) setStructureTables(tables);
    } catch (error) {
      if (target.current === selection) {
        setStructureError(objectIssue(selectedConnection.id, error, "数据库结构读取失败。请重试加载。"));
      }
    } finally {
      if (target.current === selection) setStructureLoading(false);
    }
  };

  // 连接信息与库选择是两个独立层级，选中连接后就应显示连接名称和地址。
  const hasActiveConnection = Boolean(selectedConnection);
  const selectedConnectionEndpoint = selectedConnection
    ? selectedConnection.type === "SQLite"
      ? selectedConnection.host
      : `${selectedConnection.host}:${selectedConnection.port}`
    : "";
  const selectedDatabaseTables = selectedConnectionId && selectedDb
    ? (databaseObjects[`${selectedConnectionId}:${selectedDb}`] ?? []).filter((item) => {
      const type = item.tableType.trim().toLowerCase();
      return type === "table" || type === "base table" || type.includes("table");
    })
    : [];
  const selectedDatabaseKey = `${selectedConnectionId}:${selectedDb}`;
  const connectionListState = listLoading
    ? <div role="status" className="p-2 text-xs text-[var(--text-secondary)]">正在加载已保存连接…</div>
    : listError && <DatabaseError label="无法加载已保存连接" error={listError} retry={() => setListAttempt((count) => count + 1)} />;
  const engineOptions = [
    { key: "sql", label: "SQL 数据库", icon: Database, connections: sqlConnections },
    { key: "redis", label: "Redis", icon: Key, connections: redisConnections },
    { key: "mongodb", label: "MongoDB", icon: Leaf, connections: mongoConnections },
    { key: "search", label: "搜索引擎", icon: Search, connections: searchConnections },
    { key: "minio", label: "MinIO", icon: HardDrive, connections: minioConnections },
  ] as const;
  const treeEngines = sqlConnectionGroups.map(({ engine }) => engine);
  const selectedDiagnosis = selectedConnection ? diagnosis[selectedConnection.id] : undefined;
  const selectedAgentUnavailable = selectedConnection?.record.connectionMode === "agent"
    && selectedConnection.record.capabilities?.testConnection === false ? agentUnavailable : null;
  const editSelectedConnection = selectedConnection ? () => handleEditDbConnection(selectedConnection) : undefined;
  const createSupportedConnection = selectedConnection ? () => setConnectionDialog({
    preset: engineOption(selectedConnection.record.engine)?.value ?? "mysql",
    defaultServerId: selectedConnection.serverId > 0 ? selectedConnection.serverId : undefined,
  }) : undefined;
  const browserIssue = browserError && (
    <div className="p-2"><DatabaseError label={browserError.label} error={browserError.issue} retry={browserError.retry}
      edit={editSelectedConnection} create={createSupportedConnection} /></div>
  );
  const redisCanRead = selectedConnection?.type === "Redis" && selectedConnection.record.capabilities?.executeRead !== false;
  const redisCanScan = redisCanRead && selectedConnection?.record.capabilities?.listObjects !== false;
  const redisCanInspect = redisCanRead && selectedConnection?.record.capabilities?.inspectObject !== false;

  const diagnosticLabel = (id: string) => {
    const result = diagnosis[id];
    if (result?.status === "running") return "诊断中";
    if (result?.status === "error") return "诊断失败";
    if (result?.status === "ok") return result.latencyMs == null ? "连接可用" : `${result.latencyMs} ms`;
    return "未诊断";
  };

  const favoriteButton = (connection: ConnectionItem) => {
    const favorite = treePreferences.favorites.includes(connection.id);
    return <Button size="small" type="text" title={favorite ? "取消收藏" : "收藏连接"}
      aria-label={`${favorite ? "取消收藏" : "收藏"} ${connection.name}`} aria-pressed={favorite}
      onClick={() => toggleFavorite(connection.id)} icon={<Star size={13} className={favorite ? "fill-current text-amber-500" : ""} />} />;
  };

  const diagnosisButton = (connection: ConnectionItem) => (
    <Button size="small" type="text" title={`连接诊断 · ${diagnosticLabel(connection.id)}`} aria-label={`诊断 ${connection.name}`}
      disabled={connection.record.capabilities?.testConnection === false}
      loading={diagnosis[connection.id]?.status === "running"}
      icon={<Activity size={13} className={diagnosis[connection.id]?.status === "error" ? "text-[var(--danger)]" : ""} />}
      onClick={() => { selectConnection(connection, false); void diagnoseConnection(connection); }} />
  );

  const treeTools = (preset: string) => (
    <>
      <div className="flex shrink-0 items-center gap-1">
        <Button block size="small" disabled={listLoading} icon={<Plus size={14} />} onClick={() => handleOpenDbModal(preset)}>新建连接</Button>
        <Button size="small" title="诊断当前连接" aria-label="诊断当前连接" icon={<Activity size={14} />}
          loading={selectedDiagnosis?.status === "running"}
          disabled={!selectedConnection || selectedConnection.record.capabilities?.testConnection === false}
          onClick={() => { if (selectedConnection) void diagnoseConnection(selectedConnection); }} />
        <Button size="small" title="折叠或展开全部分组" aria-label="折叠或展开全部分组" icon={<ChevronsUpDown size={14} />}
          disabled={!treeEngines.length || Boolean(treeSearch)} onClick={() => setExpandedEngineGroups((current) => {
            const expand = treeEngines.every((engine) => current[engine] === false);
            return { ...current, ...Object.fromEntries(treeEngines.map((engine) => [engine, expand])) };
          })} />
      </div>
      <Input size="small" allowClear prefix={<Search size={13} />} value={filterText} onChange={(event) => setFilterText(event.target.value)}
        aria-label="搜索连接和对象" placeholder={subTab === "sql" ? "搜索连接 / 库 / 对象" : "搜索连接或实例"} />
      <div className="flex shrink-0 flex-wrap gap-1" aria-label="连接快捷筛选">
        {QUICK_FILTERS.map(({ value, label }) => (
          <Button key={value} size="small" type={treeQuickFilter === value ? "primary" : "default"}
            aria-pressed={treeQuickFilter === value} onClick={() => setTreeQuickFilter(value)}>{label}</Button>
        ))}
      </div>
    </>
  );

  const simpleConnectionTree = (engine: "Redis" | "MongoDB" | "搜索引擎" | "MinIO", Icon: typeof Key, preset: string = engine) => {
    const expanded = Boolean(treeSearch || expandedEngineGroups[engine] !== false);
    return (
      <aside aria-label={`${engine} 连接树`} className="glass-card flex min-h-0 flex-col space-y-2 rounded-lg border border-[var(--border)] p-3">
        {treeTools(preset)}
        <div className="min-h-0 flex-1 space-y-1.5 overflow-y-auto">
          {connectionListState || (filteredConnections.length === 0 ? (
            <div role="status" className="p-4 text-center text-xs text-[var(--text-secondary)]">没有匹配的连接</div>
          ) : (
            <>
              <Button block size="small" aria-expanded={expanded} icon={<ChevronRight size={13} className={expanded ? "rotate-90" : ""} />}
                onClick={() => setExpandedEngineGroups((current) => ({ ...current, [engine]: !expanded }))}>
                {engine} · {filteredConnections.length}
              </Button>
              {expanded && filteredConnections.map((connection) => (
                <div key={connection.id} className="flex min-w-0 items-center gap-0.5 rounded-md border border-[var(--border)] px-1 py-1">
                  <button type="button" aria-pressed={selectedConnectionId === connection.id}
                    className="flex min-w-0 flex-1 items-center gap-1.5 rounded px-1 py-1 text-left text-xs aria-pressed:bg-[var(--nav-active-bg)]"
                    onClick={() => selectConnection(connection)}>
                    <Icon size={13} className="shrink-0" /><span className="truncate" title={connection.name}>{connection.name}</span>
                  </button>
                  {favoriteButton(connection)}
                  {diagnosisButton(connection)}
                  <Dropdown trigger={["click"]} menu={{
                    items: [{ key: "detail", label: "查看详情" }, { key: "edit", label: "编辑连接" }, { key: "delete", label: "删除连接", danger: true }],
                    onClick: ({ key }) => {
                      if (key === "detail") setDetailConnection(connection);
                      else if (key === "edit") handleEditDbConnection(connection);
                      else handleDeleteConnection(connection);
                    },
                  }}><Button type="text" size="small" title="连接操作" aria-label={`${connection.name} 操作`} icon={<Settings2 size={13} />} /></Dropdown>
                </div>
              ))}
            </>
          ))}
        </div>
      </aside>
    );
  };

  return (
    <div className="h-full min-h-0 flex flex-col gap-2.5 overflow-hidden select-none">
      {!hostScoped && (
        <WorkspaceSidebarSlot>
          <nav aria-label="数据库引擎" className="space-y-1 border-t border-[var(--border)] px-2 pt-2">
            <h3 className="px-1.5 text-[11px] font-semibold text-[var(--text-secondary)]">数据库引擎</h3>
            {engineOptions.map(({ key, label, icon: Icon, connections }) => (
              <button
                key={key}
                type="button"
                aria-current={subTab === key ? "true" : undefined}
                className="flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs text-[var(--text-secondary)] hover:bg-[var(--surface-800)] aria-current:bg-[var(--nav-active-bg)] aria-current:text-[var(--nav-active-text)]"
                onClick={() => selectEngine(key)}
              >
                <Icon size={14} aria-hidden />
                {label}
                <span className="ml-auto tabular-nums">{connections.filter((item) => serverFilter === "all" || String(item.serverId) === serverFilter).length}</span>
              </button>
            ))}
          </nav>
        </WorkspaceSidebarSlot>
      )}
      {/* 顶部横条工具栏 (截图 1) */}
      <div className="flex flex-wrap items-center justify-between gap-3 pb-2 border-b border-slate-800">
        <div className="flex items-center space-x-2">
          {/* 子标签按钮组 */}
          <div className="flex items-center space-x-1 p-0.5 rounded-lg bg-surface-950 border border-slate-800 text-xs">
            <button
              type="button"
              aria-pressed={subTab === "sql"}
              onClick={() => selectEngine("sql")}
              className={`px-3 py-1 rounded font-medium flex items-center space-x-1.5 transition cursor-pointer ${
                subTab === "sql" ? "bg-surface-800 text-white" : "text-slate-400 hover:text-white"
              }`}
            >
              <Database className={`w-3.5 h-3.5 ${subTab === "sql" ? "text-teal-400" : ""}`} />
              <span>SQL 数据库</span>
            </button>
            <button
              type="button"
              aria-pressed={subTab === "redis"}
              onClick={() => selectEngine("redis")}
              className={`px-3 py-1 rounded font-medium flex items-center space-x-1.5 transition cursor-pointer ${
                subTab === "redis" ? "bg-surface-800 text-white" : "text-slate-400 hover:text-white"
              }`}
            >
              <Key className={`w-3.5 h-3.5 ${subTab === "redis" ? "text-teal-400" : ""}`} />
              <span>Redis</span>
            </button>
            <button
              type="button"
              aria-pressed={subTab === "mongodb"}
              onClick={() => selectEngine("mongodb")}
              className={`px-3 py-1 rounded font-medium flex items-center space-x-1.5 transition cursor-pointer ${
                subTab === "mongodb" ? "bg-surface-800 text-white" : "text-slate-400 hover:text-white"
              }`}
            >
              <Leaf className={`w-3.5 h-3.5 ${subTab === "mongodb" ? "text-teal-400" : ""}`} />
              <span>MongoDB</span>
            </button>
            <button
              type="button"
              aria-pressed={subTab === "search"}
              onClick={() => selectEngine("search")}
              className={`px-3 py-1 rounded font-medium flex items-center space-x-1.5 transition cursor-pointer ${
                subTab === "search" ? "bg-surface-800 text-white" : "text-slate-400 hover:text-white"
              }`}
            >
              <Search className={`w-3.5 h-3.5 ${subTab === "search" ? "text-teal-400" : ""}`} />
              <span>搜索引擎</span>
            </button>
            <button type="button" aria-pressed={subTab === "minio"} onClick={() => selectEngine("minio")}
              className={`px-3 py-1 rounded font-medium flex items-center space-x-1.5 transition cursor-pointer ${subTab === "minio" ? "bg-surface-800 text-white" : "text-slate-400 hover:text-white"}`}>
              <HardDrive className={`w-3.5 h-3.5 ${subTab === "minio" ? "text-teal-400" : ""}`} />
              <span>MinIO</span>
            </button>
          </div>

        </div>

        {/* 右侧服务器筛选 */}
        <div className="flex items-center space-x-2 text-xs">
          {!hostScoped && <DatabaseDriverPackages />}
          <select
            aria-label="数据库服务器筛选"
            value={serverFilter}
            onChange={(event) => {
              const next = event.target.value;
              if (next !== "all" && String(selectedConnection?.serverId) !== next) selectTarget(null);
              setServerFilter(next);
            }}
            className="rounded-lg border border-[var(--border)] bg-[var(--bg-primary)] px-3 py-1.5 text-xs text-[var(--text-primary)] focus:border-[var(--accent)] focus:outline-none cursor-pointer"
          >
            <option value="all">全部服务器</option>
            {sqlConnections.some((connection) => connection.serverId === 0) && <option value="0">本机</option>}
            {Object.entries(serverNames).map(([id, alias]) => (
              <option key={id} value={id}>{alias}{availableServers.find((item) => String(item.id) === id) ? ` (${availableServers.find((item) => String(item.id) === id)?.hostname})` : ""}</option>
            ))}
            {server && !serverNames[server.id] && <option value={String(server.id)}>{server.alias} ({server.hostname})</option>}
          </select>
        </div>
      </div>

      {/* 当前连接状态栏：连接树未选中时保持原型中的引导提示 */}
      <div className="flex items-center justify-between gap-3 px-1 text-xs shrink-0">
        <div className="flex items-center gap-2 min-w-0">
          {hasActiveConnection && selectedConnection ? (
            <>
              <span className={`h-2 w-2 rounded-full shrink-0 ${selectedDiagnosis?.status === "ok" ? "bg-emerald-400" : selectedDiagnosis?.status === "error" ? "bg-[var(--danger)]" : "bg-slate-500"}`} />
              <div className="min-w-0 leading-tight">
                <div className="flex items-center gap-1.5 min-w-0">
                  <span className={`font-medium truncate ${selectedConnection.type === "Redis" ? "text-rose-400" : selectedConnection.type === "MongoDB" ? "text-emerald-400" : "text-teal-400"}`} title={selectedConnection.name}>
                    {selectedConnection.name || `${displayEngineName(selectedConnection.type)} @ ${selectedConnection.server}`}
                  </span>
                  <span className="shrink-0 rounded border border-slate-700 bg-surface-950/70 px-1 py-0.5 font-mono text-[9px] text-slate-500">
                    {displayEngineName(selectedConnection.type)}
                  </span>
                </div>
                <div className="mt-0.5 truncate font-mono text-[10px] text-slate-500" title={`${selectedConnection.server} · ${selectedConnectionEndpoint}`}>
                  {selectedConnection.server} · {selectedConnectionEndpoint}
                </div>
              </div>
              <span className="text-slate-500 mx-1">/</span>
              <span className="text-slate-200 font-medium truncate">
                {"dbIndex" in selectedConnection ? `DB${selectedConnection.dbIndex}` : selectedConnection.type === "MongoDB" ? (selectedConnection.database || "admin") : (selectedDb || "未选库")}
              </span>
              {canAccessSqlSchema(selectedConnection) && (
                <div className="flex items-center gap-2 ml-1">
                  <button
                    type="button"
                    onClick={() => void handleShowStructure()}
                    className="px-2.5 py-1 rounded bg-surface-900 hover:bg-surface-800 text-slate-300 border border-slate-800 flex items-center gap-1 transition"
                  >
                    <Table2 className="w-3.5 h-3.5 text-slate-400" />
                    <span>结构</span>
                  </button>
                  <Dropdown trigger={["click"]} menu={{
                    items: [
                      { key: "csv", label: "查询结果 CSV", disabled: !queryResult?.columns.length || exporting },
                      { key: "sql", label: "数据库结构 SQL", disabled: !selectedDb },
                    ],
                    onClick: ({ key }) => {
                      if (key === "csv") void handleExportCsv();
                      else void handleDumpDatabaseSql(selectedConnection.id, selectedDb);
                    },
                  }}>
                    <Button size="small" icon={<Download size={14} />}>导出</Button>
                  </Dropdown>
                </div>
              )}
            </>
          ) : (
            <span className="text-slate-400">← 在左侧连接树选择连接</span>
          )}
        </div>

        {/* 历史与片段按钮 */}
        <div className="flex items-center space-x-1.5 text-xs shrink-0">
          <button
            type="button"
            onClick={() => setHistoryOpen(true)}
            className="px-2.5 py-1 rounded-lg bg-surface-900 hover:bg-surface-800 text-slate-300 hover:text-white border border-slate-800 flex items-center space-x-1.5 transition cursor-pointer"
          >
            <History className="w-3.5 h-3.5" />
            <span>历史</span>
          </button>
          <button
            type="button"
            onClick={() => setSnippetsOpen(true)}
            className="px-2.5 py-1 rounded-lg bg-surface-900 hover:bg-surface-800 text-slate-300 hover:text-white border border-slate-800 flex items-center space-x-1.5 transition cursor-pointer"
          >
            <Code2 className="w-3.5 h-3.5" />
            <span>片段</span>
          </button>
        </div>
      </div>

      {/* 视图 1: SQL 数据库 (截图 1) */}
      {selectedAgentUnavailable && <DatabaseError label="连接暂不可用" error={selectedAgentUnavailable} create={createSupportedConnection} />}
      {selectedConnection && selectedDiagnosis?.status === "error" && (
        <div className="shrink-0">
          <DatabaseError label="连接诊断失败" error={selectedDiagnosis.issue}
            retry={() => void diagnoseConnection(selectedConnection)} retryLabel="重新诊断"
            edit={editSelectedConnection} create={createSupportedConnection} />
        </div>
      )}
      {subTab === "sql" && (
        <div className="flex-1 min-h-0 grid grid-cols-[minmax(230px,27%)_minmax(0,1fr)] gap-3 overflow-hidden">
          {/* 左栏：连接树 */}
          <aside aria-label="数据库连接树" className="glass-card p-3 rounded-xl border border-slate-800 bg-surface-950/60 flex flex-col min-h-0 overflow-hidden space-y-2.5">
            {treeTools("mysql")}
            {connectionListState || (filteredConnections.length === 0 ? (
              <div className="py-8 text-center text-xs text-[var(--text-secondary)]" role="status">
                {treeSearch ? "已加载的连接和库表中无匹配项" : treeQuickFilter !== "all" ? "没有符合筛选条件的连接" : serverFilter !== "all" ? "此服务器没有 SQL 连接" : "还没有连接"}
              </div>
            ) : (
              /* 连接树列表 */
              <div className="flex-1 min-h-0 overflow-y-auto custom-scrollbar pr-1 space-y-2 text-xs">
                {sqlConnectionGroups.map(({ engine, connections }) => {
                  const isEngineExpanded = Boolean(treeSearch || (expandedEngineGroups[engine] ?? true));
                  const engineStyle = SQL_ENGINE_GROUP_STYLES[engine] ?? {
                    icon: "text-slate-400",
                    badge: "border-slate-700 bg-surface-950/70 text-slate-400",
                    rail: "border-slate-700/60",
                  };
                  return (
                    <section key={engine} className="space-y-1.5">
                      <button
                        type="button"
                        aria-expanded={isEngineExpanded}
                        onClick={() => setExpandedEngineGroups((current) => ({ ...current, [engine]: !(current[engine] ?? true) }))}
                        className="flex w-full items-center justify-between gap-2 rounded-lg border border-slate-800 bg-surface-900/80 px-2.5 py-2 text-left transition hover:border-slate-700 hover:bg-surface-850"
                      >
                        <span className="flex min-w-0 items-center gap-2">
                          <ChevronRight className={`h-4 w-4 shrink-0 text-slate-400 transition-transform ${isEngineExpanded ? "rotate-90" : ""}`} />
                          <Database className={`h-4 w-4 shrink-0 ${engineStyle.icon}`} />
                          <span className="truncate text-xs font-semibold text-[var(--text-primary)]">{engine}</span>
                        </span>
                        <span className={`shrink-0 rounded-full border px-2 py-0.5 font-mono text-[11px] font-medium ${engineStyle.badge}`}>{connections.length}</span>
                      </button>
                      {isEngineExpanded && (
                        <div className={`ml-3 space-y-1.5 border-l-2 py-1 pl-3 ${engineStyle.rail}`}>
                          {connections.map((conn) => {
                            const sqlConnection = conn as DbConnectionItem;
                            const namespaceError = databaseErrors[conn.id];
                            const isSelected = selectedConnectionId === conn.id;
                            const isExpanded = Boolean(expandedConnectionIds[conn.id] || (treeSearch && !matchesConnection(conn)));
                            const connectionDatabases = databaseOptions[conn.id] ?? [];
                            return (
                  <div
                    key={conn.id}
                    className={`rounded-lg border overflow-hidden transition ${isSelected ? "border-teal-500/50 bg-teal-500/10" : "border-slate-800 bg-surface-900/40"}`}
                  >
                    <div
                      className="flex items-center gap-1.5 p-2 hover:bg-surface-800/60 transition select-none"
                      onContextMenu={(event) => {
                        event.preventDefault();
                        event.stopPropagation();
                        if (target.current.connectionId !== conn.id) selectConnection(conn, false);
                        setExpandedConnectionIds((expanded) => ({ ...expanded, [conn.id]: true }));
                        setContextMenu({ kind: "connection", connection: sqlConnection, x: event.clientX, y: event.clientY });
                      }}
                    >
                      <button
                        type="button"
                        onClick={(event) => {
                          event.stopPropagation();
                          setExpandedConnectionIds((current) => ({ ...current, [conn.id]: !current[conn.id] }));
                          if (!isExpanded && conn.record.capabilities?.listNamespaces !== false) void handleLoadSqlDatabases(conn.id);
                        }}
                        className="shrink-0 text-slate-500 hover:text-slate-200"
                        aria-label={isExpanded ? "收起连接" : "展开连接"}
                        aria-expanded={isExpanded}
                      >
                          <ChevronRight className={`w-3.5 h-3.5 transition-transform ${isExpanded ? "rotate-90" : ""}`} />
                      </button>
                      {conn.type === "SQLite" ? <div className="w-5 h-5 rounded-md border border-sky-400/50 bg-sky-500/10 text-sky-300 flex items-center justify-center text-[10px] font-bold shrink-0">S</div> : <Database className={`w-4 h-4 shrink-0 ${engineStyle.icon}`} />}
                      <button type="button" aria-pressed={isSelected} className="min-w-0 flex-1 text-left" onClick={() => selectConnection(conn)}>
                        <span className={`block truncate text-xs font-semibold ${isSelected ? "text-[var(--nav-active-text)]" : "text-[var(--text-primary)]"}`} title={conn.name}>{conn.name || `${displayEngineName(conn.type)} @ ${conn.server}`}</span>
                      </button>
                      <div className="flex shrink-0 items-center gap-1.5">
                        {conn.sshTunnel && <span className="rounded border border-cyan-500/30 bg-cyan-500/10 px-1.5 py-0.5 text-[10px] font-medium text-cyan-300">SSH</span>}
                      </div>
                      {favoriteButton(conn)}
                      {diagnosisButton(conn)}
                    </div>
                    {isExpanded && <div className="border-t border-slate-800/60 bg-surface-950/40 px-2 pb-2 pt-1.5 text-slate-300 text-xs">
                      {namespaceError && <DatabaseError label="无法加载数据库" error={namespaceError} edit={() => handleEditDbConnection(conn)}
                        retry={() => void handleLoadSqlDatabases(conn.id, isSelected, true)} />}
                      {connectionDatabases.filter((name) => matchesConnection(conn) || matchesDatabase(conn.id, name)).map((databaseName) => {
                        const databaseKey = `${conn.id}:${databaseName}`;
                        const isDatabaseExpanded = Boolean(expandedDatabaseKeys[databaseKey] || (treeSearch && !matchesConnection(conn)));
                        const objects = databaseObjects[databaseKey] ?? [];
                        const filterObjects = treeSearch && !matchesConnection(conn) && !matchesTreeSearch(databaseName);
                        const objectGroups = groupDatabaseObjects(filterObjects ? objects.filter(matchesObject) : objects);
                        return (
                          <div key={databaseName} className="rounded-md">
                            <button
                              type="button"
                              aria-expanded={isDatabaseExpanded}
                              className={`flex w-full items-center gap-1.5 rounded-md px-1.5 py-1.5 text-left transition hover:bg-[var(--bg-hover)] ${selectedDb === databaseName && selectedConnectionId === conn.id ? "bg-[var(--nav-active-bg)] text-[var(--nav-active-text)]" : "text-[var(--text-primary)]"}`}
                              onClick={() => toggleDatabaseNode(sqlConnection, databaseName)}
                              onContextMenu={(event) => {
                                event.preventDefault();
                                event.stopPropagation();
                                selectTarget(conn.id, databaseName);
                                setContextMenu({ kind: "database", connection: sqlConnection, databaseName, x: event.clientX, y: event.clientY });
                              }}
                            >
                              <ChevronRight className={`h-3 w-3 shrink-0 text-slate-500 transition-transform ${isDatabaseExpanded ? "rotate-90" : ""}`} />
                              <Folder className="h-3.5 w-3.5 shrink-0 text-teal-400" />
                              <span className="min-w-0 flex-1 truncate" title={databaseDisplayName(sqlConnection, databaseName)}>{databaseDisplayName(sqlConnection, databaseName)}</span>
                            </button>
                            {isDatabaseExpanded && (
                              <div className="ml-5 border-l border-teal-500/20 pl-2">
                                {databaseObjectLoading[databaseKey] && <div className="px-1.5 py-1 text-[10px] text-slate-500">正在加载表和视图…</div>}
                                {databaseObjectErrors[databaseKey] && (
                                  <DatabaseError label="无法加载库表对象" error={databaseObjectErrors[databaseKey]} edit={() => handleEditDbConnection(conn)} retry={() => void handleLoadDatabaseObjects(conn.id, databaseName, true)} />
                                )}
                                {!databaseObjectLoading[databaseKey] && !databaseObjectErrors[databaseKey] && objects.length === 0 && (
                                  <span className="block px-1.5 py-1 text-[11px] text-[var(--text-secondary)]">暂无库表对象</span>
                                )}
                                {objectGroups.filter((group) => group.items.length > 0).map((group) => {
                                  const groupKey = `${databaseKey}:${group.key}`;
                                  const isGroupExpanded = Boolean(filterObjects || (expandedObjectGroupKeys[groupKey] ?? group.key === "table"));
                                  const groupIcon = group.key === "view"
                                    ? <Eye className="h-3.5 w-3.5 text-amber-400" />
                                    : group.key === "table"
                                      ? <Table2 className="h-3.5 w-3.5 text-blue-400" />
                                      : group.key === "procedure"
                                        ? <Settings2 className="h-3.5 w-3.5 text-cyan-400" />
                                        : <GitMerge className="h-3.5 w-3.5 text-emerald-400" />;
                                  return (
                                    <div key={group.key} className="mb-0.5 last:mb-0">
                                      <button
                                        type="button"
                                        aria-expanded={isGroupExpanded}
                                        onClick={() => toggleObjectGroup(databaseKey, group.key)}
                                        className="flex w-full items-center justify-between rounded px-1.5 py-1.5 text-left text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)]"
                                      >
                                        <span className="flex min-w-0 items-center gap-1.5">
                                          <ChevronRight className={`h-3 w-3 shrink-0 text-slate-500 transition-transform ${isGroupExpanded ? "rotate-90" : ""}`} />
                                          {groupIcon}
                                          <span>{group.label}</span>
                                        </span>
                                        <span className="text-[var(--text-secondary)]">{group.items.length}</span>
                                      </button>
                                      {isGroupExpanded && (
                                        <div className="ml-4 border-l border-slate-700/50 pl-1.5">
                                          {group.items.map((item) => (
                                            <button
                                              key={`${group.key}-${item.name}`}
                                              type="button"
                                              aria-pressed={isSelected && selectedDb === databaseName && selectedTable?.name === item.name}
                                              className="flex w-full items-center justify-between rounded px-1.5 py-1 text-left text-xs text-[var(--text-primary)] transition hover:bg-[var(--bg-hover)] aria-pressed:bg-[var(--nav-active-bg)] aria-pressed:text-[var(--nav-active-text)]"
                                              onClick={() => void handleSelectTable(conn.id, databaseName, item)}
                                            >
                                              <span className="flex min-w-0 items-center gap-1.5 truncate">
                                                {group.key === "view" ? <Eye className="h-3 w-3 shrink-0 text-amber-400" /> : group.key === "procedure" ? <Settings2 className="h-3 w-3 shrink-0 text-cyan-400" /> : <Table2 className="h-3 w-3 shrink-0 text-blue-400" />}
                                                <span className="truncate" title={item.name}>{item.name}</span>
                                              </span>
                                              <span className="ml-2 shrink-0 font-mono text-[10px] text-slate-500">{item.tableType}</span>
                                            </button>
                                          ))}
                                        </div>
                                      )}
                                    </div>
                                  );
                                })}
                              </div>
                            )}
                          </div>
                        );
                      })}
                      {databaseLoading[conn.id] && <div className="py-1 text-slate-400">正在加载数据库…</div>}
                      {conn.record.capabilities?.listNamespaces === false ? (
                        <div className="py-1 text-[var(--text-secondary)]">当前驱动不支持浏览数据库</div>
                      ) : !databaseLoading[conn.id] && !databaseErrors[conn.id] && !databaseOptions[conn.id] && (
                        <button type="button" className="py-1 text-[var(--accent)]" onClick={() => void handleLoadSqlDatabases(conn.id, isSelected)}>加载数据库列表</button>
                      )}
                      {!databaseLoading[conn.id] && !databaseErrors[conn.id] && databaseOptions[conn.id]?.length === 0 && (
                        <span className="block py-1 text-[var(--text-secondary)]">此连接没有可用数据库</span>
                      )}
                    </div>}
                  </div>
                            );
                          })}
                        </div>
                      )}
                    </section>
                  );
                })}
              </div>
            ))}
          </aside>

          {/* 右栏：SQL 查询编辑器与 AI 辅助 */}
          <div className="glass-card rounded-xl border border-slate-800 bg-surface-950/60 flex flex-col h-full min-h-0 min-w-0 overflow-hidden">
            {/* 标签栏 */}
            <div className="flex items-center justify-between px-3 py-1.5 bg-surface-900/90 border-b border-slate-800 text-xs">
              <div className="flex items-center space-x-1.5">
                <button
                  type="button"
                  onClick={handleAddNewSqlTab}
                  className="px-2.5 py-1 rounded text-slate-400 hover:text-white flex items-center space-x-1 transition cursor-pointer"
                >
                  <Plus className="w-3 h-3" />
                  <span>新 SQL</span>
                </button>
                {sqlTabs.map((tab) => (
                  <div
                    key={tab.id}
                    onClick={() => selectQueryTab(tab.id)}
                    className={`px-2.5 py-1 rounded flex items-center space-x-1.5 font-medium cursor-pointer transition ${
                      tab.id === activeTabId
                        ? "bg-surface-800 text-teal-300 border border-teal-500/30"
                        : "text-slate-400 hover:text-slate-200"
                    }`}
                  >
                    <span>{tab.title}</span>
                    <X
                      className="w-3 h-3 text-slate-400 hover:text-rose-400 cursor-pointer"
                      onClick={(e) => handleCloseSqlTab(tab.id, e)}
                    />
                  </div>
                ))}
              </div>
            </div>

            {/* AI 交互输入区 (截图 1) */}
            <div className="p-3 border-b border-slate-800/80 bg-surface-900/40 space-y-2">
              <div className="flex items-center space-x-2">
                <div className="relative flex-1 flex items-center bg-surface-950/80 border border-slate-700/80 rounded-lg px-2.5 py-1.5 focus-within:border-teal-500 transition">
                  <Sparkles className="w-4 h-4 text-teal-400 mr-2 shrink-0" />
                  <input
                    type="text"
                    value={aiPrompt}
                    onChange={(e) => setAiPrompt(e.target.value)}
                    onKeyDown={(e) => e.key === "Enter" && handleAiGenerate()}
                    placeholder="用一句话描述要查什么，AI 帮你写 SQL（例：统计每个状态的用户数）"
                    className="w-full bg-transparent text-xs text-slate-200 placeholder:text-slate-500 focus:outline-none"
                  />
                </div>
                <button
                  type="button"
                  onClick={handleAiGenerate}
                  disabled={aiGenerating}
                  className="flex items-center space-x-1.5 px-3 py-1.5 rounded-lg bg-teal-500 hover:bg-teal-600 disabled:opacity-50 text-white font-semibold text-xs transition cursor-pointer shadow-sm shrink-0"
                >
                  <Sparkles className="w-3.5 h-3.5" />
                  <span>AI 生成</span>
                </button>
              </div>

              {/* 试词气泡与方言 */}
              <div className="flex flex-wrap items-center justify-between text-[11px] text-slate-400">
                <div className="flex items-center space-x-2">
                  <span>试试:</span>
                  <button
                    type="button"
                    onClick={() => handleSetSample("SELECT * FROM sys_logs ORDER BY id DESC LIMIT 100;")}
                    className="px-2 py-0.5 rounded bg-surface-800 hover:bg-surface-700 text-slate-300 transition cursor-pointer"
                  >
                    查最近 100 条
                  </button>
                  <button
                    type="button"
                    onClick={() => handleSetSample("SELECT DATE(created_at) as day, count(*) as count FROM orders GROUP BY day;")}
                    className="px-2 py-0.5 rounded bg-surface-800 hover:bg-surface-700 text-slate-300 transition cursor-pointer"
                  >
                    按天统计量
                  </button>
                  <button
                    type="button"
                    onClick={() => handleSetSample("SELECT u.name, r.role_name FROM sys_user u LEFT JOIN sys_role r ON u.role_id = r.id;")}
                    className="px-2 py-0.5 rounded bg-surface-800 hover:bg-surface-700 text-slate-300 transition cursor-pointer"
                  >
                    联表查询
                  </button>
                  <button
                    type="button"
                    onClick={() => handleSetSample("DESCRIBE sys_user;")}
                    className="px-2 py-0.5 rounded bg-surface-800 hover:bg-surface-700 text-slate-300 transition cursor-pointer"
                  >
                    看表结构
                  </button>
                </div>
                <span className="font-mono text-slate-500">方言: any</span>
              </div>
            </div>

            {/* 当前库选择与警告提示 (截图 1) */}
            <div className="px-3 py-2 bg-surface-950/60 border-b border-slate-800/60 flex items-center space-x-3 text-xs">
              <div className="flex items-center space-x-1.5 text-slate-300">
                <span className="text-slate-400">当前库:</span>
                <select
                  aria-label="当前数据库"
                  value={selectedDb}
                  onChange={(event) => {
                    if (!selectedConnectionId) return;
                    const name = event.target.value;
                    selectTarget(selectedConnectionId, name);
                    if (name) {
                      setExpandedDatabaseKeys((expanded) => ({ ...expanded, [`${selectedConnectionId}:${name}`]: true }));
                      void handleLoadDatabaseObjects(selectedConnectionId, name);
                    }
                  }}
                  className="rounded border border-[var(--border)] bg-[var(--bg-primary)] px-2 py-0.5 text-xs text-[var(--text-primary)] focus:border-[var(--accent)] focus:outline-none"
                >
                  <option value="">选择要执行的库</option>
                  {(selectedConnection && "database" in selectedConnection
                    ? (databaseOptions[selectedConnection.id] ?? [])
                    : []
                  ).map((databaseName) => (
                    <option key={databaseName} value={databaseName}>{databaseDisplayName(selectedConnection as DbConnectionItem, databaseName)}</option>
                  ))}
                </select>
              </div>
              {!selectedDb && (
                <span className="text-amber-400 text-[11px] flex items-center space-x-1">
                  <AlertTriangle className="w-3.5 h-3.5" />
                  <span>未选库，SQL 可能执行失败</span>
                </span>
              )}
            </div>

            {/* 表结构、编辑器和结果共享滚动区，小窗口仍能访问执行和导出。 */}
            <div className="flex-1 min-h-0 overflow-y-auto custom-scrollbar flex flex-col">
            {schemaExportError && selectedConnection && selectedDb && (
              <div className="p-3"><DatabaseError label="无法导出数据库结构" error={schemaExportError} retry={() => void handleDumpDatabaseSql(selectedConnection.id, selectedDb)} /></div>
            )}
            {!selectedTable && selectedDb && selectedConnection && selectedConnection.type !== "Redis" && selectedConnection.type !== "MongoDB" && (
              <div className="shrink-0 border-b border-slate-800 bg-surface-900/60 px-3 py-2">
                <div className="flex items-center gap-2 mb-2 text-xs text-slate-300">
                  <Table2 className="w-3.5 h-3.5 text-blue-400" />
                  <span>数据库表</span>
                  <span className="text-[10px] text-slate-500">{selectedDb}</span>
                  <span className="ml-auto text-[10px] text-slate-500">{selectedDatabaseTables.length} 张表</span>
                </div>
                {databaseObjectLoading[selectedDatabaseKey] ? (
                  <div role="status" className="p-2 text-[var(--text-secondary)]">正在加载表和视图…</div>
                ) : databaseObjectErrors[selectedDatabaseKey] ? (
                  <DatabaseError label="无法加载数据库表" error={databaseObjectErrors[selectedDatabaseKey]} edit={editSelectedConnection} retry={() => void handleLoadDatabaseObjects(selectedConnection.id, selectedDb, true)} />
                ) : selectedDatabaseTables.length === 0 ? (
                  <div className="py-5 text-center text-xs text-slate-500">展开左侧“表”并选择一张表查看字段</div>
                ) : (
                  <div className="max-h-36 overflow-y-auto custom-scrollbar grid grid-cols-2 gap-1">
                    {selectedDatabaseTables.map((table) => (
                      <button key={table.name} type="button" onClick={() => void handleSelectTable(selectedConnectionId!, selectedDb, table)} className="flex items-center gap-2 rounded px-2 py-1.5 text-left text-xs text-slate-300 hover:bg-surface-800 hover:text-teal-200">
                        <Table2 className="w-3.5 h-3.5 text-blue-400 shrink-0" />
                        <span className="truncate">{table.name}</span>
                      </button>
                    ))}
                  </div>
                )}
              </div>
            )}

            {selectedTable && selectedConnection && selectedConnection.type !== "Redis" && selectedConnection.type !== "MongoDB" && (
              <div className="shrink-0 border-b border-slate-800 bg-surface-900/60">
                <div className="flex flex-wrap items-center gap-2 px-3 py-2 border-b border-slate-800/80">
                  <div className="min-w-0 mr-auto">
                    <div className="flex items-center gap-2 text-xs text-slate-200">
                      <Table2 className="w-3.5 h-3.5 text-blue-400 shrink-0" />
                      <span className="font-medium truncate">{selectedTable.name}</span>
                      <span className="text-[10px] text-slate-500">{selectedDb}</span>
                    </div>
                    <div className="mt-0.5 text-[10px] text-slate-500">{tableColumns.length} 个字段 · {displayEngineName(selectedConnection.type)}</div>
                  </div>
                  <Button size="small" onClick={clearTable}>返回表列表</Button>
                  <Button size="small" icon={<Table2 className="w-3 h-3" />} onClick={() => void refreshSelectedTable()}>查看结构</Button>
                  <Button size="small" icon={<RefreshCw className="w-3 h-3" />} loading={tableColumnsLoading} onClick={() => void refreshSelectedTable()}>刷新</Button>
                  <Button size="small" icon={<Plus className="w-3 h-3" />} onClick={() => { columnForm.resetFields(); setColumnModalOpen(true); }}>新建字段</Button>
                  <Button size="small" icon={<Download className="w-3 h-3" />} onClick={() => void handleExportTableCsv()}>导出 CSV</Button>
                  <Button size="small" icon={<Download className="w-3 h-3" />} onClick={() => void handleExportTableSql()}>导出 SQL</Button>
                </div>
                <div className="max-h-52 overflow-auto custom-scrollbar px-3 py-2">
                  {tableColumnsLoading ? <div role="status" className="py-7 text-center text-xs text-slate-500">正在读取表结构...</div> : tableColumnsError ? (
                    <DatabaseError label="无法读取表结构" error={tableColumnsError} edit={editSelectedConnection} retry={() => void refreshSelectedTable()} />
                  ) : tableColumns.length === 0 ? <div className="py-7 text-center text-xs text-slate-500">暂无字段信息</div> : (
                    <Table<DatabaseColumnItem>
                      rowKey="name"
                      size="small"
                      pagination={false}
                      dataSource={tableColumns}
                      className="ops-table text-xs"
                      columns={[
                        { title: "字段", dataIndex: "name", key: "name", render: (value: string, column) => <span className="font-mono text-slate-200">{value}{column.primaryKey && <span className="ml-1 text-amber-400">PK</span>}</span> },
                        { title: "类型", dataIndex: "dataType", key: "dataType", render: (value: string) => <span className="font-mono text-slate-300">{value}</span> },
                        { title: "可空", dataIndex: "nullable", key: "nullable", render: (value: boolean) => <span className={value ? "text-emerald-400" : "text-rose-300"}>{value ? "是" : "否"}</span> },
                        { title: "默认值", dataIndex: "defaultValue", key: "defaultValue", render: (value: string | null) => <span className="font-mono text-slate-400">{value || "-"}</span> },
                        { title: "操作", key: "action", width: 72, render: (_: unknown, column) => <Button type="link" danger size="small" disabled={column.primaryKey} onClick={() => handleDropColumn(column)}>删除</Button> },
                      ]}
                    />
                  )}
                </div>
              </div>
            )}

            {/* SQL 编辑器模拟区域 */}
            <div className="bg-[#090d16] p-3 font-mono text-xs text-slate-200 min-h-[140px] flex space-x-3 shrink-0 relative">
              <div className="text-slate-600 select-none text-right w-5 pt-0.5">1</div>
              <div className="relative flex-1 min-w-0">
                <textarea
                  aria-label="SQL 编辑器"
                  ref={sqlEditorRef}
                  value={currentTab.sql}
                  onChange={(event) => {
                    updateCurrentTabSql(event.target.value);
                    refreshSqlSuggestions(event.target.value, event.target.selectionStart);
                  }}
                  onClick={(event) => refreshSqlSuggestions(event.currentTarget.value, event.currentTarget.selectionStart)}
                  onKeyUp={(event) => {
                    if (!["ArrowUp", "ArrowDown", "Enter", "Tab", "Escape"].includes(event.key)) {
                      refreshSqlSuggestions(event.currentTarget.value, event.currentTarget.selectionStart);
                    }
                  }}
                  onKeyDown={handleSqlEditorKeyDown}
                  onBlur={() => window.setTimeout(() => setSqlSuggestions([]), 120)}
                  placeholder="选库后再写 SQL"
                  className="w-full min-h-[114px] resize-y bg-transparent border-0 focus:outline-none text-slate-200 placeholder:text-slate-600 font-mono text-xs leading-relaxed"
                  spellCheck={false}
                />
                {sqlSuggestions.length > 0 && (
                  <div className="absolute left-0 top-6 z-20 min-w-48 max-w-full overflow-hidden rounded-md border border-slate-700 bg-slate-900 shadow-xl">
                    <div className="px-2.5 py-1 border-b border-slate-800 text-[10px] text-slate-500">
                      {suggestingTable ? "表名建议" : "SQL 关键字"} · ↑↓ 选择 · Enter 补全
                    </div>
                    {sqlSuggestions.map((suggestion, index) => (
                      <button
                        key={suggestion}
                        type="button"
                        onMouseDown={(event) => event.preventDefault()}
                        onClick={() => applySqlSuggestion(suggestion)}
                        className={`block w-full px-2.5 py-1 text-left font-mono text-[11px] ${index === activeSqlSuggestion ? "bg-teal-500/20 text-teal-200" : "text-slate-300 hover:bg-slate-800"}`}
                      >
                        {suggestion}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            </div>
            <div className="px-3 py-1.5 bg-surface-950/70 border-b border-slate-800/70 text-[10px] text-slate-500">
              输入 SQL 关键字可查看补全；在 FROM / JOIN / UPDATE 后输入表名前，请先点击“看表结构”加载表名。
            </div>

            {/* 底部操作条 */}
            <div className="p-2.5 bg-surface-900/90 border-t border-b border-slate-800 flex items-center justify-between text-xs sticky top-0 z-10">
              <div className="flex items-center space-x-2">
                <button
                  type="button"
                  onClick={handleExecuteSql}
                  disabled={executing}
                  className="flex items-center space-x-1.5 px-3 py-1.5 rounded-lg bg-teal-500 hover:bg-teal-600 disabled:opacity-50 text-white font-semibold transition cursor-pointer shadow-sm"
                >
                  <Play className="w-3.5 h-3.5" />
                  <span>执行</span>
                </button>
                <button
                  type="button"
                  onClick={() => void handleExplainSql()}
                  className="flex items-center space-x-1.5 px-3 py-1.5 rounded-lg bg-surface-800 hover:bg-surface-700 text-slate-300 border border-slate-700 transition cursor-pointer"
                >
                  <GitMerge className="w-3.5 h-3.5" />
                  <span>解释</span>
                </button>
              </div>
              <button
                type="button"
                onClick={handleClearSql}
                className="px-2.5 py-1 rounded hover:bg-surface-800 text-slate-400 hover:text-white transition cursor-pointer"
              >
                <span>清空</span>
              </button>
            </div>

            {/* 执行结果展示区域 */}
            {queryError && <div className="p-3"><DatabaseError label="SQL 执行失败" error={queryError} edit={editSelectedConnection}
              create={createSupportedConnection} retryLabel="重新诊断"
              retry={selectedConnection && ["timeout", "disconnected", "remote-output", "remote-command"].includes(queryError.kind)
                ? () => void diagnoseConnection(selectedConnection) : undefined} /></div>}
            {queryResult && (
              <section aria-label="查询结果" className="flex shrink-0 flex-col border-t border-[var(--border)] bg-[var(--bg-primary)]">
                <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border)] bg-[var(--bg-secondary)] px-3 py-2 text-xs text-[var(--text-secondary)]">
                  <div role="status" className="flex flex-wrap items-center gap-x-2 gap-y-1">
                    <span className="flex items-center gap-1 font-medium text-[var(--success)]">
                      <CheckCircle2 className="w-3.5 h-3.5" />
                      <span>执行成功</span>
                    </span>
                    <span>{queryResult.columns.length ? `返回 ${queryResult.rows.length} 行` : `受影响 ${queryResult.affectedRows} 行`}</span>
                    <span className="tabular-nums">耗时 {queryResult.timeMs} ms</span>
                  </div>
                  {queryResult.columns.length > 0 && (
                    <div className="flex items-center gap-2">
                      <Button size="small" icon={<Download size={13} />} loading={exporting} onClick={() => void handleExportCsv()}>导出 CSV</Button>
                      <Button size="small" icon={<Copy size={13} />} disabled={!queryResult.rows.length} onClick={() => void handleCopyJson()}>复制 JSON</Button>
                    </div>
                  )}
                </div>
                {exportError && <div className="p-3"><DatabaseError label="无法导出查询结果" error={exportError} retry={() => void handleExportCsv()} /></div>}
                {!!queryResult.columns.length && (
                  <div className="max-h-56 overflow-auto select-text">
                    <Table<string[]>
                      rowKey={(_, index) => String(index)}
                      size="small"
                      columns={resultColumns}
                      dataSource={queryResult.rows}
                      pagination={false}
                      scroll={{ x: "max-content" }}
                      locale={{ emptyText: "查询未返回记录" }}
                      className="ops-table text-xs"
                    />
                  </div>
                )}
              </section>
            )}
            {!queryResult && !queryError && (
              <div role="status" className="flex min-h-24 flex-1 flex-col items-center justify-center bg-[var(--bg-primary)] py-6 text-xs text-[var(--text-secondary)]">
                <Terminal className="w-7 h-7 text-slate-700/60 mb-2" />
                <span>{executing ? "正在执行 SQL…" : "等待查询结果"}</span>
              </div>
            )}
            </div>
          </div>
        </div>
      )}

      {/* 视图 2: Redis (截图 4: media_1790640343145.png) */}
      {subTab === "redis" && (
        <div className="flex-1 min-h-0 grid grid-cols-[minmax(230px,27%)_minmax(0,1fr)] gap-3 overflow-hidden">
          {simpleConnectionTree("Redis", Key)}
          <div className="glass-card rounded-xl border border-slate-800 bg-surface-950/60 flex flex-col min-h-0 overflow-hidden">
            <div className="px-3 py-2 border-b border-slate-800 bg-surface-900/80 flex flex-wrap items-center gap-2 text-xs">
              <span className="text-slate-300 mr-auto">Redis 浏览器</span>
              <span className="text-slate-400">只读</span>
              <Input
                aria-label="Redis 键匹配模式"
                size="small"
                value={redisPattern}
                maxLength={1024}
                disabled={!redisCanScan || executing || selectedDiagnosis?.status === "running"}
                onChange={(event) => {
                  setRedisPattern(event.target.value);
                  setRedisPage(null);
                  setRedisDetail(null);
                  setBrowserError(null);
                }}
                onPressEnter={() => void handleLoadRedisKeys()}
                placeholder="键匹配，如 user:*"
                className="w-40 bg-surface-950"
              />
              <Button size="small" loading={selectedDiagnosis?.status === "running"} disabled={executing || !selectedConnection || selectedConnection.record.capabilities?.testConnection === false} onClick={() => void handleProbeSelectedConnection()}>测试连接</Button>
              <Button size="small" disabled={!redisCanScan || executing || selectedDiagnosis?.status === "running"} onClick={() => void handleLoadRedisKeys()}>搜索</Button>
            </div>
            {browserIssue}
            {!selectedConnection ? (
              <div className="flex-1 flex items-center justify-center text-center text-xs text-slate-500"><Inbox className="w-8 h-8 mr-2" />请先选择 Redis 连接</div>
            ) : (
              <div aria-busy={executing} className="flex-1 min-h-0 grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)] divide-x divide-slate-800">
                <div className="flex min-h-0 flex-col">
                  <div className="flex-1 overflow-y-auto custom-scrollbar p-2 space-y-1">
                    {!redisPage?.keys.length && (
                      <div className="p-4 text-center text-xs text-slate-500">
                        {executing ? "正在读取…" : !redisCanScan ? "当前连接不支持扫描键" : !redisPage ? "尚未搜索" : "本页没有匹配的键"}
                      </div>
                    )}
                    {redisPage?.keys.map((key) => (
                      <button key={key} type="button" title={key || "空键名"} aria-pressed={redisDetail?.key === key}
                        disabled={executing || !redisCanInspect}
                        onClick={() => void handleReadRedisValue(key)}
                        className={"w-full text-left px-2 py-1.5 rounded text-xs text-slate-300 font-mono truncate disabled:opacity-60 " + (redisDetail?.key === key ? "bg-surface-800" : "hover:bg-surface-800")}>
                        {key || "空键名"}
                      </button>
                    ))}
                  </div>
                  {redisPage && (
                    <div className="px-2 py-2 border-t border-slate-800 flex flex-wrap items-center justify-between gap-2 text-xs text-slate-400">
                      <span role={redisPage.budgetExhausted ? "status" : undefined}>
                        {redisPage.budgetExhausted ? "已达本次扫描上限，请缩小匹配范围后重新搜索" : redisPage.omittedKeys > 0 ? "部分键无法显示" : "本页 " + redisPage.keys.length + " 个键"}
                      </span>
                      <Button size="small" disabled={!redisCanScan || !redisPage.nextPosition || executing || selectedDiagnosis?.status === "running"} onClick={() => void handleLoadRedisKeys(redisPage.nextPosition)}>下一页</Button>
                    </div>
                  )}
                </div>
                <div className="overflow-auto p-3 text-xs text-slate-300">
                  {redisDetail ? (
                    <>
                      <div title={redisDetail.key || "空键名"} className="font-mono truncate">{redisDetail.key || "空键名"}</div>
                      <dl className="mt-2 flex flex-wrap gap-x-2 gap-y-1 text-slate-400">
                        <dt>类型</dt><dd className="m-0 font-mono">{redisDetail.detail.keyType}</dd>
                        <dt>TTL</dt>
                        <dd className="m-0">{redisDetail.detail.ttlSeconds === -2 ? "键已不存在" : redisDetail.detail.ttlSeconds === -1 ? "永久" : redisDetail.detail.ttlSeconds + " 秒"}</dd>
                      </dl>
                      {redisDetail.detail.value !== null ? (
                        <pre className="mt-3 mb-0 whitespace-pre-wrap break-all">{redisDetail.detail.value || "空字符串"}</pre>
                      ) : redisDetail.detail.ttlSeconds !== -2 && (
                        <div className="mt-3 text-slate-400">{redisDetail.detail.keyType === "string" ? "当前值无法作为 UTF-8 文本预览" : "当前类型仅显示元数据"}</div>
                      )}
                      {redisDetail.detail.truncated && <div className="mt-2 text-slate-400">预览已截断（最多 4 KiB）</div>}
                    </>
                  ) : <span className="text-slate-500">{redisCanInspect ? "选择一个键查看详情" : "当前连接不支持查看键详情"}</span>}
                </div>
              </div>
            )}
          </div>
        </div>
      )}

      {/* 视图 3: MongoDB */}
      {subTab === "mongodb" && (
        <div className="flex-1 min-h-0 grid grid-cols-[minmax(230px,27%)_minmax(0,1fr)] gap-3 overflow-hidden">
          {simpleConnectionTree("MongoDB", Leaf)}
          <div className="glass-card rounded-xl border border-slate-800 bg-surface-950/60 flex flex-col min-h-0 overflow-hidden">
            <div className="px-3 py-2 border-b border-slate-800 bg-surface-900/80 flex items-center gap-2 text-xs">
              <span className="text-slate-300 mr-auto">MongoDB 浏览器</span>
              <Button size="small" loading={selectedDiagnosis?.status === "running"} disabled={!selectedConnection || selectedConnection.record.capabilities?.testConnection === false} onClick={() => void handleProbeSelectedConnection()}>测试连接</Button>
              <Button size="small" loading={executing} disabled={!selectedConnection || selectedConnection.record.capabilities?.listObjects === false} onClick={() => void handleLoadMongoCollections()}>刷新集合</Button>
            </div>
            {browserIssue}
            {!selectedConnection ? (
              <div className="flex-1 flex items-center justify-center text-center text-xs text-slate-500"><Inbox className="w-8 h-8 mr-2" />请先选择 MongoDB 连接</div>
            ) : (
              <div className="flex-1 min-h-0 grid grid-cols-3 divide-x divide-slate-800">
                <div className="overflow-y-auto custom-scrollbar p-2 space-y-1">
                  {mongoCollections.length === 0 ? <div className="p-4 text-center text-xs text-slate-500">暂无集合，点击“刷新集合”加载</div> : mongoCollections.map((item) => (
                    <button key={item.name} type="button" onClick={() => void handleReadMongoCollection(item.name)} className="w-full text-left px-2 py-1.5 rounded hover:bg-surface-800 text-xs text-slate-300 font-mono truncate">{item.name}</button>
                  ))}
                </div>
                <div className="col-span-2 overflow-auto p-2">
                  <Table rowKey={(_, index) => `${index}`} size="small" pagination={false} dataSource={mongoDocuments} columns={Object.keys(mongoDocuments[0] ?? {}).map((column) => ({ title: column, dataIndex: column, key: column }))} className="ops-table text-xs" />
                </div>
              </div>
            )}
          </div>
        </div>
      )}

      {subTab === "search" && (
        <div className="flex-1 min-h-0 grid grid-cols-[minmax(230px,27%)_minmax(0,1fr)] gap-3 overflow-hidden">
          {simpleConnectionTree("搜索引擎", Search, "elasticsearch")}
          <div className="glass-card rounded-xl border border-slate-800 bg-surface-950/60 flex flex-col min-h-0 overflow-hidden">
            <div className="px-3 py-2 border-b border-slate-800 bg-surface-900/80 flex items-center gap-2 text-xs">
              <span className="text-slate-300 mr-auto">Elasticsearch / OpenSearch</span>
              <span className="text-[var(--text-secondary)]">只读</span>
              <Button size="small" loading={selectedDiagnosis?.status === "running"} disabled={!selectedConnection || selectedConnection.record.capabilities?.testConnection === false} onClick={() => void handleProbeSelectedConnection()}>测试连接</Button>
            </div>
            {selectedConnection?.record.category === "search" ? (
              <SearchBrowser key={`${selectedConnection.id}:${selectedConnection.record.updatedAt}`} connection={selectedConnection.record} />
            ) : (
              <div className="flex-1 flex items-center justify-center text-center text-xs text-slate-500"><Inbox className="w-8 h-8 mr-2" />请先选择 Elasticsearch / OpenSearch 连接</div>
            )}
          </div>
        </div>
      )}

      {subTab === "minio" && (
        <div className="flex-1 min-h-0 grid grid-cols-[minmax(230px,27%)_minmax(0,1fr)] gap-3 overflow-hidden">
          {simpleConnectionTree("MinIO", HardDrive, "minio")}
          <div className="glass-card rounded-lg border border-[var(--border)] flex flex-col min-h-0 overflow-hidden">
            <div className="px-3 py-2 border-b border-[var(--border)] flex items-center gap-2 text-xs">
              <span className="mr-auto">MinIO 对象存储</span>
              <Button size="small" loading={selectedDiagnosis?.status === "running"} disabled={!selectedConnection || selectedConnection.record.capabilities?.testConnection === false} onClick={() => void handleProbeSelectedConnection()}>测试连接</Button>
            </div>
            {selectedConnection?.record.engine === "minio" ? (
              <MinioBrowser key={`${selectedConnection.id}:${selectedConnection.record.updatedAt}`} connection={selectedConnection.record} />
            ) : (
              <div className="flex-1 flex items-center justify-center gap-2 text-xs text-[var(--text-secondary)]"><Inbox size={20} />请选择 MinIO 连接</div>
            )}
          </div>
        </div>
      )}

      {/* 底部全局状态栏固定在工作台底部 */}
      <div className="px-3 py-1.5 rounded-lg bg-surface-950/80 border border-slate-800 flex items-center justify-between text-[11px] text-slate-400 shrink-0">
        <div className="flex items-center space-x-3 font-mono min-w-0">
          <span className="flex items-center space-x-1.5 text-slate-300 truncate">
            <span className={`w-1.5 h-1.5 rounded-full ${selectedDiagnosis?.status === "ok" ? "bg-emerald-400" : "bg-slate-600"}`} />
            <span className="truncate" title={selectedConnection?.name}>{selectedConnection ? selectedConnection.name || `${displayEngineName(selectedConnection.type)} @ ${selectedConnection.server}` : "未选择数据库连接"}</span>
          </span>
          {selectedConnection && <>
            <span>·</span>
            <span role="status">{diagnosticLabel(selectedConnection.id)}</span>
            <span className="text-slate-400">{selectedConnection.type.toLowerCase()}</span>
            <span className="text-teal-400 bg-teal-500/10 px-1.5 py-0.5 rounded border border-teal-500/20 font-sans">支持 写操作记审计</span>
            {selectedConnection.sshTunnel && <span className="text-slate-500 font-sans">SSH 隧道</span>}
          </>}
        </div>
        <div className="flex items-center space-x-2 text-slate-400 font-sans shrink-0">
          <span>自动提交</span>
          <span className="w-1.5 h-1.5 rounded-full bg-emerald-400" />
        </div>
      </div>

      {contextMenu && (
        <div
          className="fixed z-[120] min-w-[190px] rounded-xl border border-slate-700/90 bg-[#0f172a] py-1 text-xs text-slate-200 shadow-2xl"
          style={{
            left: Math.min(contextMenu.x, Math.max(8, window.innerWidth - 220)),
            top: Math.min(contextMenu.y, Math.max(8, window.innerHeight - (contextMenu.kind === "connection" ? 250 : 330))),
          }}
          onClick={(event) => event.stopPropagation()}
          onContextMenu={(event) => event.preventDefault()}
        >
          {contextMenu.kind === "connection" ? (
            <>
              <button type="button" onClick={() => void handleDbContextAction("reconnect")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-800"><RotateCw className="h-3.5 w-3.5 text-teal-400" />重新连接 / 刷新</button>
              <button type="button" onClick={() => void handleDbContextAction("test")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-800"><Zap className="h-3.5 w-3.5 text-amber-400" />测试连接</button>
              <button type="button" onClick={() => void handleDbContextAction("edit")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-800"><Pencil className="h-3.5 w-3.5 text-blue-400" />编辑连接</button>
              <div className="my-1 border-t border-slate-800/80" />
              <button type="button" onClick={() => void handleDbContextAction("copy")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-800"><Copy className="h-3.5 w-3.5 text-slate-400" />复制连接名</button>
              <div className="my-1 border-t border-slate-800/80" />
              <button type="button" onClick={() => void handleDbContextAction("delete")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-rose-400 hover:bg-rose-500/10"><Trash2 className="h-3.5 w-3.5" />删除连接</button>
            </>
          ) : (
            <>
              <button type="button" onClick={() => void handleDbContextAction("search")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-800"><Search className="h-3.5 w-3.5 text-slate-400" />在此库中查询...</button>
              <div className="my-1 border-t border-slate-800/80" />
              <button type="button" onClick={() => void handleDbContextAction("createTable")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-800"><Plus className="h-3.5 w-3.5 text-blue-400" />新建表</button>
              <button type="button" onClick={() => void handleDbContextAction("runSql")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-800"><FileCode className="h-3.5 w-3.5 text-emerald-400" />运行 SQL 文件...</button>
              <button type="button" onClick={() => void handleDbContextAction("dumpSql")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-800"><Download className="h-3.5 w-3.5 text-amber-400" />导出 SQL 文件...</button>
              <button type="button" onClick={() => void handleDbContextAction("tableList")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-800"><List className="h-3.5 w-3.5 text-purple-400" />打开表清单</button>
              <div className="my-1 border-t border-slate-800/80" />
              <button type="button" onClick={() => void handleDbContextAction("copy")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-800"><Copy className="h-3.5 w-3.5 text-slate-400" />复制数据库名</button>
              <button type="button" onClick={() => void handleDbContextAction("refresh")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-800"><RefreshCw className="h-3.5 w-3.5 text-teal-400" />刷新</button>
              <div className="my-1 border-t border-slate-800/80" />
              <button type="button" onClick={() => void handleDbContextAction("delete")} className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-rose-400 hover:bg-rose-500/10"><Trash2 className="h-3.5 w-3.5" />删除数据库</button>
            </>
          )}
        </div>
      )}

      <Modal
        open={Boolean(detailConnection)}
        title="数据库连接详情"
        footer={null}
        onCancel={() => setDetailConnection(null)}
        width={480}
      >
        {detailConnection && <div className="space-y-3 py-2 text-xs">
          {[
            ["连接名称", detailConnection.name],
            ["数据库类型", displayEngineName(detailConnection.type)],
            ["归属服务器", detailConnection.server],
            [detailConnection.type === "SQLite" ? "数据库文件" : "主机地址", detailConnection.type === "SQLite" ? detailConnection.host : `${detailConnection.host}:${detailConnection.port}`],
            ["SSH 隧道", detailConnection.sshTunnel ? "已启用" : "未启用"],
            ["TLS", detailConnection.type === "SQLite" ? "不适用" : tlsLabel(detailConnection.record.tlsConfig)],
            ["生产库保护", detailConnection.isProdProtect ? "已启用" : "未启用"],
            ["AI 策略", detailConnection.aiTier],
          ].map(([label, value]) => <div key={label} className="grid grid-cols-[96px_1fr] gap-3 border-b border-slate-800 pb-2">
            <span className="text-slate-500">{label}</span><span className="text-slate-200 break-all">{value}</span>
          </div>)}
          <div className="flex justify-end pt-1">
            <Button size="small" onClick={() => {
              if (detailConnection) handleEditDbConnection(detailConnection);
              setDetailConnection(null);
            }}>编辑连接</Button>
          </div>
        </div>}
      </Modal>

      <Modal
        open={canAccessSqlSchema(selectedConnection) && structureOpen}
        title={`数据库结构${selectedDb ? ` · ${selectedDb}` : ""}`}
        footer={null}
        onCancel={() => setStructureOpen(false)}
        width={620}
      >
        {structureLoading ? (
          <div className="py-12 text-center text-xs text-slate-500">正在读取远端数据库结构…</div>
        ) : structureError ? (
          <DatabaseError label="无法加载数据库结构" error={structureError} edit={editSelectedConnection} retry={() => void handleShowStructure()} />
        ) : structureTables.length === 0 ? (
          <div className="py-12 text-center text-xs text-slate-500">当前数据库没有可展示的表或视图</div>
        ) : (
          <div className="max-h-[460px] overflow-y-auto space-y-1">
            {structureTables.map((table) => (
              <button
                key={`${table.tableType}-${table.name}`}
                type="button"
                className="w-full flex items-center justify-between px-3 py-2 rounded-lg border border-slate-800 bg-surface-950 hover:border-teal-500/40 text-left"
                onClick={() => {
                  updateCurrentTabSql(`SELECT * FROM ${table.name} LIMIT 100;`);
                  setStructureOpen(false);
                }}
              >
                <span className="flex items-center gap-2 text-xs text-slate-200"><Database className="w-3.5 h-3.5 text-teal-400" />{table.name}</span>
                <span className="text-[11px] text-slate-500">{table.tableType}</span>
              </button>
            ))}
          </div>
        )}
      </Modal>

      {/* 查询历史 */}
      <Modal
        open={createTableOpen}
        title={`新建表${selectedDb ? ` · ${selectedDb}` : ""}`}
        okText="创建表"
        cancelText="取消"
        onCancel={() => setCreateTableOpen(false)}
        onOk={() => void handleCreateTable()}
        maskClosable={false}
        width={520}
      >
        <Form form={createTableForm} layout="vertical" initialValues={{ columns: "id INTEGER PRIMARY KEY" }} className="pt-2">
          <Form.Item name="name" label="表名" rules={[{ required: true, message: "请输入表名" }, { pattern: /^[A-Za-z_][A-Za-z0-9_$]*$/, message: "表名只能包含字母、数字、下划线或 $" }]}>
            <Input placeholder="例如 audit_logs" />
          </Form.Item>
          <Form.Item name="columns" label="字段定义" rules={[{ required: true, message: "请输入字段定义" }]}>
            <Input.TextArea rows={5} placeholder="例如 id INTEGER PRIMARY KEY, created_at TIMESTAMP NOT NULL, message TEXT" />
          </Form.Item>
          <div className="text-[11px] leading-relaxed text-slate-500">字段定义会按当前数据库方言执行 CREATE TABLE，请使用逗号分隔字段和约束。</div>
        </Form>
      </Modal>

      <Modal
        open={columnModalOpen}
        title={`新建字段${selectedTable ? ` · ${selectedTable.name}` : ""}`}
        okText="创建字段"
        cancelText="取消"
        onCancel={() => setColumnModalOpen(false)}
        onOk={() => void handleAddColumn()}
        maskClosable={false}
        width={460}
      >
        <Form form={columnForm} layout="vertical" initialValues={{ nullable: true }} className="pt-2">
          <Form.Item name="name" label="字段名" rules={[{ required: true, message: "请输入字段名" }, { pattern: /^[A-Za-z_][A-Za-z0-9_$]*$/, message: "字段名只能包含字母、数字、下划线或 $" }]}>
            <Input placeholder="例如 created_at" />
          </Form.Item>
          <Form.Item name="dataType" label="字段类型" rules={[{ required: true, message: "请输入字段类型" }]}>
            <Input placeholder="例如 VARCHAR(255)、INTEGER、TIMESTAMP" />
          </Form.Item>
          <Form.Item name="nullable" label="允许 NULL" valuePropName="checked">
            <Switch />
          </Form.Item>
          <Form.Item name="defaultValue" label="默认值">
            <Input placeholder="可选，例如 0 或 CURRENT_TIMESTAMP" />
          </Form.Item>
        </Form>
      </Modal>

      <Modal
        open={historyOpen}
        title="SQL 执行历史"
        footer={null}
        onCancel={() => setHistoryOpen(false)}
        width={680}
      >
        <div className="max-h-[420px] overflow-y-auto space-y-2 pr-1">
          {queryHistory.length === 0 ? (
            <div className="py-10 text-center text-xs text-slate-500">暂无执行记录</div>
          ) : queryHistory.map((item, index) => (
            <button
              key={`${item.createdAt}-${index}`}
              type="button"
              onClick={() => { updateCurrentTabSql(item.sql); setHistoryOpen(false); }}
              className="w-full text-left p-2.5 rounded-lg border border-slate-800 bg-surface-950 hover:border-teal-500/40 transition"
            >
              <div className="text-[11px] text-slate-500 mb-1">{item.createdAt}</div>
              <code className="block whitespace-pre-wrap text-xs text-slate-300 font-mono">{item.sql}</code>
            </button>
          ))}
        </div>
      </Modal>

      {/* 常用 SQL 片段 */}
      <Modal
        open={snippetsOpen}
        title="SQL 常用片段"
        footer={null}
        onCancel={() => setSnippetsOpen(false)}
        width={560}
      >
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
          {[
            ["最近 100 条", "SELECT * FROM sys_user ORDER BY user_id DESC LIMIT 100;"],
            ["按天统计", "SELECT DATE(create_time) AS day, COUNT(*) AS count FROM sys_oper_log GROUP BY day;"],
            ["联表查询", "SELECT u.user_id, u.user_name, r.role_name FROM sys_user u LEFT JOIN sys_role r ON u.role_id = r.role_id;"],
            ["看表结构", "DESCRIBE sys_user;"],
          ].map(([label, sql]) => (
            <button
              key={label}
              type="button"
              onClick={() => { updateCurrentTabSql(sql); setSnippetsOpen(false); }}
              className="p-2.5 rounded-lg border border-slate-800 bg-surface-950 hover:border-teal-500/40 text-left transition"
            >
              <div className="text-xs text-slate-200 mb-1">{label}</div>
              <code className="text-[11px] text-slate-500 font-mono line-clamp-2">{sql}</code>
            </button>
          ))}
        </div>
      </Modal>

      {/* 模态框 1: 新建 DB 凭据 (截图 2 & 3: media_1790640307974.png / media_1790640317116.png) */}
      {connectionDialog && (
        <ConnectionDialog
          {...connectionDialog}
          defaultServerId={connectionDialog.defaultServerId ?? server?.id ?? (Number(serverFilter) > 0 ? Number(serverFilter) : availableServers[0]?.id)}
          servers={server && !availableServers.some(({ id }) => id === server.id) ? [...availableServers, server] : availableServers}
          onCancel={() => setConnectionDialog(null)}
          onSaved={handleSavedConnection}
        />
      )}

    </div>
  );
};

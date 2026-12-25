import { invoke } from "@tauri-apps/api/core";

export type DatabaseEngine = "sqlite" | "mysql" | "mariadb" | "tidb" | "postgresql" | "oracle" | "sqlserver" | "dm" | "redis" | "mongodb" | "elasticsearch" | "opensearch" | "clickhouse" | "minio";

export type ResourceCategory = "sql" | "key-value" | "document" | "search" | "message-queue" | "object-storage";
export type ConnectionMode = "native" | "remote-cli" | "agent";

export interface ResourceCapabilities {
  testConnection: boolean;
  listNamespaces: boolean;
  listObjects: boolean;
  inspectObject: boolean;
  executeRead: boolean;
  executeWrite: boolean;
  export: boolean;
  schemaMutation: boolean;
  compatibility?: string;
}

export interface DatabaseConnection {
  id: number;
  name: string;
  serverId: number;
  engine: DatabaseEngine | string;
  category: ResourceCategory;
  connectionMode: ConnectionMode;
  capabilities: ResourceCapabilities;
  driver: string;
  namespace: string;
  credentialsRef: string;
  tlsConfig: string;
  host: string;
  port: number;
  username: string;
  databaseName: string;
  dbIndex: number;
  isProdProtect: boolean;
  prodDatabases: string;
  prodDbList: string;
  sshTunnel: boolean;
  aiTier: string;
  createdAt: string;
  updatedAt: string;
}

export interface DatabaseConnectionInput {
  connectionId?: number;
  name: string;
  serverId: number;
  engine: DatabaseEngine | string;
  host: string;
  port: number;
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

export interface DatabaseProbeResult {
  ok: boolean;
  message: string;
  latencyMs: number | null;
  errorCode?: string;
}

export interface DatabaseQueryResult {
  columns: string[];
  rows: string[][];
  affectedRows: number;
  timeMs: number;
}

export interface RedisKeyItem {
  key: string;
  keyType: string;
}

export interface RedisScanPosition {
  cursor: string;
  offset: number;
  pagesScanned: number;
  signature: string;
}

export interface RedisKeyPage {
  keys: string[];
  nextPosition: RedisScanPosition | null;
  omittedKeys: number;
  budgetExhausted: boolean;
}

export interface RedisKeyDetail {
  keyType: string;
  ttlSeconds: number;
  value: string | null;
  truncated: boolean;
}

export interface MongoCollectionItem {
  name: string;
  documentCount: number | null;
}

export interface SearchIndexItem {
  index: string;
  health: string | null;
  status: string | null;
  docsCount: number | null;
  storeSize: string | null;
}

export interface SearchPage {
  index: string;
  items: Array<Record<string, unknown>>;
  total: number;
  from: number;
  size: number;
  hasMore: boolean;
}

export interface MinioBucket {
  name: string;
  creationDate: string | null;
}

export interface MinioObject {
  key: string;
  lastModified: string | null;
  etag: string | null;
  size: number;
}

export interface MinioObjectPage {
  bucket: string;
  items: MinioObject[];
  nextCursor: string | null;
  truncated: boolean;
}

export interface MinioObjectMetadata {
  bucket: string;
  key: string;
  contentLength: number;
  contentType: string | null;
  etag: string | null;
  lastModified: string | null;
}

export interface MinioDownloadResult {
  bytesWritten: number;
}

export interface DatabaseTableItem {
  name: string;
  tableType: string;
}

export interface DatabaseColumnItem {
  name: string;
  dataType: string;
  nullable: boolean;
  defaultValue?: string | null;
  primaryKey: boolean;
  autoIncrement: boolean;
  comment?: string | null;
}

export const databaseApi = {
  list: () => invoke<DatabaseConnection[]>("list_database_connections"),
  create: (input: DatabaseConnectionInput) =>
    invoke<DatabaseConnection>("add_database_connection", { input }),
  update: (id: number, input: DatabaseConnectionInput) =>
    invoke<DatabaseConnection>("update_database_connection", { id, input }),
  remove: (id: number) => invoke<boolean>("delete_database_connection", { id }),
  testDraft: (input: DatabaseConnectionInput) =>
    invoke<DatabaseProbeResult>("test_database_connection", { input }),
  testSaved: (id: number) =>
    invoke<DatabaseProbeResult>("test_saved_database_connection", { id }),
  query: (connectionId: number, sql: string, databaseName?: string) =>
    invoke<DatabaseQueryResult>("execute_database_query", {
      request: { connectionId, sql, databaseName: databaseName || null },
    }),
  listDatabases: (connectionId: number) =>
    invoke<string[]>("list_sql_databases", { connectionId }),
  listTables: (connectionId: number, databaseName?: string) =>
    invoke<DatabaseTableItem[]>("list_database_tables", {
      connectionId,
      databaseName: databaseName || null,
    }),
  listColumns: (connectionId: number, databaseName: string | undefined, tableName: string) =>
    invoke<DatabaseColumnItem[]>("list_database_columns", {
      connectionId,
      databaseName: databaseName || null,
      tableName,
    }),
  addColumn: (input: {
    connectionId: number;
    databaseName?: string;
    tableName: string;
    name: string;
    dataType: string;
    nullable: boolean;
    defaultValue?: string;
  }) => invoke<boolean>("add_database_column", { input }),
  dropColumn: (connectionId: number, databaseName: string | undefined, tableName: string, columnName: string) =>
    invoke<boolean>("drop_database_column", {
      connectionId,
      databaseName: databaseName || null,
      tableName,
      columnName,
    }),
  tableDdl: (connectionId: number, databaseName: string | undefined, tableName: string) =>
    invoke<string>("get_table_ddl", {
      connectionId,
      databaseName: databaseName || null,
      tableName,
    }),
  redisKeys: (connectionId: number, pattern = "*", limit = 200) =>
    invoke<RedisKeyItem[]>("list_redis_keys", { connectionId, pattern, limit }),
  redisValue: (connectionId: number, key: string) =>
    invoke<string>("get_redis_value", { connectionId, key }),
  redisScan: (connectionId: number, pattern: string, position: RedisScanPosition | null) =>
    invoke<RedisKeyPage>("scan_redis_keys", { connectionId, pattern, position }),
  redisInspect: (connectionId: number, key: string) =>
    invoke<RedisKeyDetail>("inspect_redis_key", { connectionId, key }),
  mongoCollections: (connectionId: number) =>
    invoke<MongoCollectionItem[]>("list_mongo_collections", { connectionId }),
  mongoQuery: (connectionId: number, collection: string, limit = 100) =>
    invoke<string>("query_mongo_collection", { connectionId, collection, limit }),
  searchClusterHealth: (connectionId: number) =>
    invoke<Record<string, unknown>>("search_cluster_health", { connectionId }),
  searchIndices: (connectionId: number) =>
    invoke<SearchIndexItem[]>("list_search_indices", { connectionId }),
  searchMapping: (connectionId: number, index: string) =>
    invoke<Record<string, unknown>>("get_search_mapping", { connectionId, index }),
  searchDocuments: (connectionId: number, index: string, query: string, from: number, size: number) =>
    invoke<SearchPage>("search_documents", { connectionId, index, query, from, size }),
  minioBuckets: (connectionId: number) =>
    invoke<MinioBucket[]>("list_minio_buckets", { connectionId }),
  minioObjects: (connectionId: number, bucket: string, cursor: string | null, limit = 100, prefix = "") =>
    invoke<MinioObjectPage>("list_minio_objects", { connectionId, bucket, cursor, limit, prefix }),
  minioObjectMetadata: (connectionId: number, bucket: string, key: string) =>
    invoke<MinioObjectMetadata>("get_minio_object_metadata", { connectionId, bucket, key }),
  downloadMinioObject: (connectionId: number, bucket: string, key: string) =>
    invoke<MinioDownloadResult | null>("download_minio_object", { connectionId, bucket, key }),
};

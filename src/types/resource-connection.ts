import type {
  DatabaseConnection,
  DatabaseConnectionInput,
  DatabaseProbeResult,
} from "@/lib/api/database";

export type {
  ConnectionMode,
  ResourceCapabilities,
  ResourceCategory,
} from "@/lib/api/database";

/** 与数据库 API 共用持久化模型，包括凭据引用、TLS 配置和 SSH 字段。 */
export type ResourceConnection = DatabaseConnection;
export type ResourceConnectionInput = Omit<DatabaseConnectionInput, "connectionId"> & {
  connectionId?: never;
};
export type ResourceConnectionProbeResult = DatabaseProbeResult;

export interface ResourceConnectionListOptions {
  limit?: number;
  cursor?: number | null;
}

export interface ResourceConnectionPage {
  items: ResourceConnection[];
  nextCursor: number | null;
}

export type ResourceConnectionTestRequest =
  | { kind: "draft"; input: ResourceConnectionInput }
  | { kind: "saved"; id: number };

export type ResourceConnectionCapabilityRequest =
  | { kind: "engine"; engine: string }
  | { kind: "saved"; id: number };

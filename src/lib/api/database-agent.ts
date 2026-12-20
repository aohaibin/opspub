import { invoke, parseCommandError } from "@/lib/api/client";

type ReadAction =
  | { kind: "testConnection" }
  | { kind: "listNamespaces"; limit: number }
  | { kind: "listObjects"; namespace: string; limit: number }
  | { kind: "inspectObject" | "readRows"; namespace: string; name: string; limit: number };

export interface DatabaseAgentRead {
  connectionId: number;
  timeoutMs: number;
  action: ReadAction;
}

export interface DatabaseAgentReply {
  request_id: string;
  result:
    | { kind: "connected" }
    | { kind: "namespaces" | "objects" | "columns"; count: number }
    | { kind: "rows"; columns: number; rows: ("redacted" | null)[][] };
}

export const databaseAgentApi = {
  async read(input: DatabaseAgentRead): Promise<DatabaseAgentReply> {
    try {
      return await invoke<DatabaseAgentReply>("read_database_agent", { input });
    } catch (error) {
      // 缺受限助手时保留宿主的拒绝结果，禁止改走其他连接模式。
      const failure = parseCommandError(error);
      if (typeof error === "object" && error !== null && "request_id" in error &&
          typeof error.request_id === "string") {
        throw { ...failure, request_id: error.request_id };
      }
      throw failure;
    }
  },
};

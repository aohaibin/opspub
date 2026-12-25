import { listen, emitTo } from "@tauri-apps/api/event";
import type { DatabaseQueryResult } from "@/lib/api/database";
import type { DetachedWorkspaceKind } from "./detached-workspace";

export interface SqlDraft {
  id: string; title: string; scope: string; sql: string;
  connectionId: string; db: string; result: DatabaseQueryResult | null;
}
export type WorkspaceMessage =
  | { type: "sql-init"; label: string; id: string }
  | { type: "sql-write"; id: string; patch: Partial<Pick<SqlDraft, "sql" | "db" | "result" >> }
  | { type: "state"; label: string; pinned: boolean; minimized: boolean; focused: boolean }
  | { type: "drag"; kind: DetachedWorkspaceKind; x: number; y: number; end: boolean; id: string }
  | { type: "companion"; serverId: number; kind: "terminal" | "sftp"; label: string }
  | { type: "assistant"; serverId?: number }
  | { type: "close-tab"; kind: DetachedWorkspaceKind; id: string };

export const sendMain = (payload: WorkspaceMessage) => emitTo("main", "workspace-message", payload);

// 仅在主 WebView 内存中保留拆出的 SQL，不把语句、结果放入 URL 或磁盘。
export const sqlDrafts = new Map<string, SqlDraft>();
export const sqlReturns = new Map<string, SqlDraft>();
export function returnSql(id: string, discard = false) {
  const draft = sqlDrafts.get(id);
  if (!draft) return;
  sqlDrafts.delete(id);
  if (!discard) sqlReturns.set(id, draft);
  window.dispatchEvent(new CustomEvent("workspace-sql-return", { detail: { id, discard } }));
}

export function onWorkspaceMessage(handler: (payload: WorkspaceMessage) => void) {
  return listen<WorkspaceMessage>("workspace-message", ({payload}) => handler(payload));
}

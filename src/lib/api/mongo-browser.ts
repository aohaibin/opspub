import { invoke } from "@tauri-apps/api/core";

export interface MongoPage<T> {
  items: T[];
  nextCursor: number | null;
  limitReached: boolean;
  truncated: boolean;
  exportToken: string | null;
}

export type MongoDocument = Record<string, unknown>;
type MongoTarget =
  | { kind: "databases" }
  | { kind: "collections"; database: string }
  | { kind: "documents"; database: string; collection: string };

function browse<T>(connectionId: number, target: MongoTarget, cursor: number | null, limit: number) {
  return invoke<MongoPage<T>>("browse_mongo", { connectionId, target, cursor, limit });
}

export const mongoBrowserApi = {
  databases: (id: number, cursor: number | null) => browse<string>(id, { kind: "databases" }, cursor, 25),
  collections: (id: number, database: string, cursor: number | null) =>
    browse<string>(id, { kind: "collections", database }, cursor, 25),
  documents: (id: number, database: string, collection: string, cursor: number | null, limit: number) =>
    browse<MongoDocument>(id, { kind: "documents", database, collection }, cursor, limit),
  exportPage: (connectionId: number, exportToken: string) =>
    invoke<number | null>("export_mongo_page", { connectionId, exportToken }),
  revokeExport: (exportToken: string) => invoke<void>("revoke_mongo_export", { exportToken }),
};

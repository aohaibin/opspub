import { message } from "antd";
import { create } from "zustand";
import { getErrorMessage } from "@/lib/api/client";
import { workspaceApi } from "@/lib/api/workspace";
import type { DetachedSftpTabSnapshot } from "@/pages/sftp/workspace-state";

export type DetachedWorkspaceKind = "terminal" | "sftp" | "sql";
export const kindName = { terminal: "终端", sftp: "SFTP", sql: "SQL" };
export interface DetachedWorkspaceItem {
  key: string;
  kind: DetachedWorkspaceKind;
  id: string;
  title: string;
  label: string;
  minimized?: boolean;
  pinned?: boolean;
}

interface DetachedWorkspaceState {
  items: DetachedWorkspaceItem[];
  foremost: string;
  detach: (kind: DetachedWorkspaceKind, id: string, title: string, snapshot?: DetachedSftpTabSnapshot) => Promise<string | undefined>;
  dock: (kind: DetachedWorkspaceKind, id: string) => Promise<void>;
  dockAll: (kind?: DetachedWorkspaceKind) => Promise<void>;
  focus: (kind: DetachedWorkspaceKind, id: string) => Promise<void>;
  remove: (kind: DetachedWorkspaceKind, id: string) => void;
}

const keyOf = (kind: DetachedWorkspaceKind, id: string) => kind + ":" + id;
const opening = new Set<string>();
export const useDetachedWorkspaceStore = create<DetachedWorkspaceState>((set, get) => ({
  items: [], foremost: "",
  detach: async (kind, id, title, snapshot) => {
    const key = keyOf(kind, id);
    if (opening.has(key)) return;
    opening.add(key);
    try {
      const label = await workspaceApi.open(kind, id, title, snapshot);
      set((state) => ({ foremost: key, items: state.items.some((entry) => entry.key === key)
        ? state.items : [...state.items, { key, kind, id, title, label }] }));
      return label;
    } catch (error) {
      message.error(getErrorMessage(error));
    } finally { opening.delete(key); }
  },
  dock: async (kind, id) => {
    // 以 Destroyed 为准：子窗口可能因正在传输或有未保存内容而取消关闭。
    try { await workspaceApi.dock(kind, id); }
    catch (error) { message.error(getErrorMessage(error)); }
  },
  dockAll: async (kind) => {
    for (const item of get().items) if (!kind || item.kind === kind) await get().dock(item.kind, item.id);
  },
  focus: async (kind, id) => {
    try {
      await workspaceApi.focus(kind, id);
      set({ foremost: keyOf(kind, id) });
    } catch (error) {
      message.error(getErrorMessage(error));
      if ((error as {code?: string})?.code === "WINDOW_NOT_FOUND") get().remove(kind, id);
    }
  },
  remove: (kind, id) => set((state) => ({ items: state.items.filter((item) => item.key !== keyOf(kind, id)) })),
}));

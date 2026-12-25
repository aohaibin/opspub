import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { message } from "antd";
import { create } from "zustand";
import { getErrorMessage } from "@/lib/api";
import type { DetachedSftpTabSnapshot } from "@/pages/sftp/workspace-state";

export type DetachedWorkspaceKind = "terminal" | "sftp";

export interface DetachedWorkspaceItem {
  key: string;
  kind: DetachedWorkspaceKind;
  id: string;
  title: string;
  native: true;
}

interface DetachedWorkspaceState {
  items: DetachedWorkspaceItem[];
  detach: (kind: DetachedWorkspaceKind, id: string, title: string, sftpSnapshot?: DetachedSftpTabSnapshot) => Promise<void>;
  dock: (kind: DetachedWorkspaceKind, id: string) => Promise<void>;
  dockAll: () => Promise<void>;
  focus: (kind: DetachedWorkspaceKind, id: string) => Promise<void>;
  remove: (kind: DetachedWorkspaceKind, id: string) => void;
}

const makeKey = (kind: DetachedWorkspaceKind, id: string) => `${kind}:${id}`;

export const useDetachedWorkspaceStore = create<DetachedWorkspaceState>((set, get) => ({
  items: [],
  detach: async (kind, id, title, sftpSnapshot?: DetachedSftpTabSnapshot) => {
    try {
      await invoke<string>("open_detached_workspace_window", {
        kind,
        id,
        title,
        sftpState: sftpSnapshot ? JSON.stringify(sftpSnapshot) : undefined,
      });
      const item: DetachedWorkspaceItem = { key: makeKey(kind, id), kind, id, title, native: true };
      set((state) => ({ items: state.items.some((entry) => entry.key === item.key)
        ? state.items.map((entry) => entry.key === item.key ? item : entry)
        : [...state.items, item] }));
    } catch (error) {
      message.error(getErrorMessage(error));
    }
  },
  dock: async (kind, id) => {
    try {
      await invoke<void>("dock_detached_workspace_window", { kind, id });
      get().remove(kind, id);
    } catch (error) {
      message.error(getErrorMessage(error));
    }
  },
  dockAll: async () => {
    const items = [...get().items];
    await Promise.allSettled(items.map((item) => invoke<void>("dock_detached_workspace_window", { kind: item.kind, id: item.id })));
    set({ items: [] });
  },
  focus: async (kind, id) => {
    try {
      await invoke<void>("focus_detached_workspace_window", { kind, id });
    } catch (error) {
      message.error(getErrorMessage(error));
      get().remove(kind, id);
    }
  },
  remove: (kind, id) => set((state) => ({ items: state.items.filter((item) => item.key !== makeKey(kind, id)) })),
}));

export async function subscribeDetachedWorkspaceEvents(onClosed: (kind: DetachedWorkspaceKind, id: string) => void) {
  return listen<{ kind: DetachedWorkspaceKind; id: string }>("detached-workspace-closed", ({ payload }) => {
    if (payload.kind === "terminal" || payload.kind === "sftp") onClosed(payload.kind, payload.id);
  });
}

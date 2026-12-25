import { useEffect, useRef } from "react";
import { useLocation } from "react-router-dom";
import { message } from "antd";
import { arrangeWindows } from "@/lib/api/workspace";
import { getErrorMessage } from "@/lib/api/client";
import { useDetachedWorkspaceStore } from "@/store/detached-workspace";
import type { DetachedSftpTabSnapshot } from "@/pages/sftp/workspace-state";

interface Target {
  id: string;
  title: string;
  snapshot?: DetachedSftpTabSnapshot;
}

export function useSessionWindow(
  kind: "terminal" | "sftp", enabled: boolean, target: Target | undefined,
  close: (id: string) => void, select: (id: string) => void,
) {
  const location = useLocation();
  const handled = useRef("");
  const actions = useRef({ close, select });
  actions.current = { close, select };
  useEffect(() => {
    if (!enabled) return;
    const handler = (event: Event) => {
      const detail = (event as CustomEvent).detail;
      if (detail.kind !== kind) return;
      if (event.type === "workspace-close-tab") actions.current.close(detail.id);
      else actions.current.select(detail.id);
    };
    window.addEventListener("workspace-close-tab", handler);
    window.addEventListener("workspace-docked", handler);
    return () => {
      window.removeEventListener("workspace-close-tab", handler);
      window.removeEventListener("workspace-docked", handler);
    };
  }, [kind, enabled]);

  // 等原页面完成验证、恢复目标会话后才拆出，不主动创建第二条连接。
  useEffect(() => {
    const origin = location.state?.companion;
    if (!enabled || !origin || !target || handled.current === location.key) return;
    const store = useDetachedWorkspaceStore.getState();
    if (!store.items.some(item => item.label === origin && item.kind !== kind)) return;
    handled.current = location.key;
    const opened = store.items.find(item => item.kind === kind && item.id === target.id);
    void (async () => {
      const label = opened?.label ?? await store.detach(kind, target.id, target.title, target.snapshot);
      if (label) await arrangeWindows([origin, label], "split");
    })().catch(e => message.error(getErrorMessage(e)));
  }, [enabled, kind, target, location.key, location.state]);
}

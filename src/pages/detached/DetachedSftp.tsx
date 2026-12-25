import { useEffect, useRef, useState } from "react";
import { Empty, Spin } from "antd";
import { emitTo, listen } from "@tauri-apps/api/event";
import { useSearchParams } from "react-router-dom";
import { getErrorMessage } from "@/lib/api/client";
import SftpPage from "@/pages/sftp";
import { useSftpWorkspaceStore, type DetachedSftpTabSnapshot } from "@/pages/sftp/workspace-state";
import type { WindowContext } from "./WindowAssistant";

export function DetachedSftp({ id, setContext }: { id: string; setContext:(value:WindowContext)=>void }) {
  const [searchParams] = useSearchParams();
  const stateParam = searchParams.get("state");
  const initializeDetached = useSftpWorkspaceStore((state) => state.initializeDetached);
  const initialized = useSftpWorkspaceStore((state) => state.initialized);
  const tabs = useSftpWorkspaceStore((state) => state.tabs);
  const tab = tabs.find((entry) => entry.id === id);
  const [error, setError] = useState<string>();
  const initialState = useRef<string | undefined>(undefined);

  useEffect(() => {
    if (initialized) return;
    if (!stateParam) { setError("未收到 SFTP 会话信息，请停靠后重试"); return; }
    try {
      const snapshot = JSON.parse(stateParam) as DetachedSftpTabSnapshot;
      if (snapshot.id !== id || snapshot.serverId == null || !snapshot.currentPath || snapshot.history.length === 0) {
        throw new Error("独立 SFTP 窗口缺少有效的目标标签状态");
      }
      initializeDetached(snapshot);
      initialState.current = JSON.stringify(snapshot);
    } catch (cause) {
      setError(getErrorMessage(cause));
    }
  }, [id, initializeDetached, initialized, stateParam]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listen<string>("detached-sftp-state", ({ payload }) => {
      if (disposed) return;
      try {
        const snapshot = JSON.parse(payload) as DetachedSftpTabSnapshot;
        if (snapshot.id !== id || snapshot.serverId == null || !snapshot.currentPath || snapshot.history.length === 0) {
          throw new Error("独立 SFTP 窗口缺少有效的目标标签状态");
        }
        initializeDetached(snapshot);
        initialState.current = JSON.stringify(snapshot);
        setError(undefined);
      } catch (cause) {
        setError(getErrorMessage(cause));
      }
    }).then((cleanup) => {
      if (disposed) cleanup();
      else unlisten = cleanup;
    });
    return () => { disposed = true; unlisten?.(); };
  }, [id, initializeDetached]);

  useEffect(() => {
    if (!initialized || !tab || tab.id !== id) return;
    setContext({title:tab.serverName + " · " + tab.serverHost,serverId:tab.serverId ?? undefined,text:tab.currentPath});
    const nextState = JSON.stringify({
      id: tab.id,
      serverId: tab.serverId,
      serverName: tab.serverName,
      serverHost: tab.serverHost,
      serverUser: tab.serverUser,
      currentPath: tab.currentPath,
      history: tab.history,
      historyIndex: tab.historyIndex,
    });
    if (nextState === initialState.current) return;
    initialState.current = nextState;
    void emitTo("main", "detached-sftp-path", {
      tabId: tab.id,
      currentPath: tab.currentPath,
      history: tab.history,
      historyIndex: tab.historyIndex,
    });
  }, [id, initialized, tab]);

  useEffect(() => {
    const inspect = (e: Event) => {
      const file = (e as CustomEvent<string>).detail;
      setContext({ title:tab?.serverName ?? "SFTP",serverId:tab?.serverId ?? undefined,text:file || tab?.currentPath });
    };
    window.addEventListener("workspace-file",inspect);
    return () => window.removeEventListener("workspace-file",inspect);
  }, [tab]);
  if (error) return <div className="detached-native-empty"><Empty description={error} /></div>;
  if (!initialized || !tab) return <div className="detached-native-empty"><Spin /><span>正在恢复 SFTP 会话…</span></div>;
  return <SftpPage active detachedTabId={id} />;
}

import { useEffect, useRef, useState, type ReactNode } from "react";
import { Empty, Spin, message } from "antd";
import { invoke } from "@tauri-apps/api/core";
import { emitTo, listen } from "@tauri-apps/api/event";
import { useParams, useSearchParams } from "react-router-dom";
import { PanelLeftClose, X } from "lucide-react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { TerminalPane } from "@/components/terminal/TerminalPane";
import { serverApi } from "@/lib/api/server";
import { TERMINAL_OUTPUT_EVENT, TERMINAL_STATUS_EVENT, terminalApi } from "@/lib/api/terminal";
import { getErrorMessage } from "@/lib/api";
import type { Server, TerminalOutputEvent, TerminalSessionInfo, TerminalStatusEvent } from "@/types";
import SftpPage from "@/pages/sftp";
import { useSftpWorkspaceStore, type DetachedSftpTabSnapshot } from "@/pages/sftp/workspace-state";
import "@/components/workspace/detached-workspace.css";

function DetachedFrame({ kind, title, id, children }: { kind: string; title: string; id: string; children: ReactNode }) {
  const returnToMain = async () => {
    try {
      await invoke("dock_detached_workspace_window", { kind, id });
    } catch (error) {
      message.error(getErrorMessage(error));
    }
  };
  const closeWindow = async () => {
    try {
      await getCurrentWindow().close();
    } catch (error) {
      // 原生关闭权限异常时仍尝试走后端兜底，避免留下不可操作的白色窗口。
      try {
        await invoke("dock_detached_workspace_window", { kind, id });
      } catch (fallbackError) {
        message.error(getErrorMessage(fallbackError ?? error));
      }
    }
  };
  return (
    <div className="detached-native-page">
      <header className="detached-native-toolbar">
        <div className="detached-native-title">
          <span className={`detached-native-badge ${kind}`}>{kind === "terminal" ? "终端" : "SFTP"}</span>
          <strong title={title}>{title}</strong>
          <small>独立窗口</small>
        </div>
        <div className="detached-native-actions">
          <button type="button" className="detached-native-dock" onClick={() => { void returnToMain(); }}>
            <PanelLeftClose size={14} />
            <span>归位到标签栏</span>
          </button>
          <button type="button" className="detached-native-close" onClick={() => { void closeWindow(); }} aria-label="关闭独立窗口" title="关闭独立窗口">
            <X size={15} />
            <span>关闭</span>
          </button>
        </div>
      </header>
      <main className="detached-native-content">{children}</main>
    </div>
  );
}

function DetachedTerminal({ id }: { id: string }) {
  const [session, setSession] = useState<TerminalSessionInfo | null>(null);
  const [server, setServer] = useState<Server | null>(null);
  const [output, setOutput] = useState("");
  const outputSequence = useRef(0);
  const [statusMessage, setStatusMessage] = useState("");

  useEffect(() => {
    let disposed = false;
    const load = async () => {
      try {
        const [sessions, servers] = await Promise.all([terminalApi.list(), serverApi.list()]);
        if (disposed) return;
        const found = sessions.find((item) => item.sessionId === id) ?? null;
        setSession(found);
        setOutput(found?.output ?? "");
        outputSequence.current = found?.outputSequence ?? 0;
        setStatusMessage(found?.message ?? "");
        setServer(found ? servers.find((item) => item.id === found.serverId) ?? null : null);
      } catch (error) {
        if (!disposed) message.error(getErrorMessage(error));
      }
    };
    void load();
    const unlisteners: Array<() => void> = [];
    const register = async <T,>(event: string, handler: (payload: T) => void) => {
      const cleanup = await listen<T>(event, ({ payload }) => { if (!disposed) handler(payload); });
      if (disposed) cleanup(); else unlisteners.push(cleanup);
    };
    void register<TerminalOutputEvent>(TERMINAL_OUTPUT_EVENT, (payload) => {
      if (payload.sessionId !== id || payload.sequence <= outputSequence.current) return;
      outputSequence.current = payload.sequence;
      setOutput((current) => current + payload.data);
    });
    void register<TerminalStatusEvent>(TERMINAL_STATUS_EVENT, (payload) => {
      if (payload.sessionId !== id) return;
      setSession((current) => current ? { ...current, status: payload.status, message: payload.message } : current);
      setStatusMessage(payload.message);
    });
    return () => { disposed = true; unlisteners.forEach((cleanup) => cleanup()); };
  }, [id]);

  if (!session || !server) return <div className="detached-native-empty"><Spin /><span>正在恢复终端会话…</span></div>;
  return (
    <TerminalPane
      session={session}
      server={server}
      output={output}
      statusMessage={statusMessage}
      onInput={(sessionId, data) => { void terminalApi.write(sessionId, data); }}
      onResize={(sessionId, cols, rows) => { void terminalApi.resize(sessionId, cols, rows); }}
      onFocus={() => undefined}
    />
  );
}

function DetachedSftp({ id }: { id: string }) {
  const [searchParams] = useSearchParams();
  const stateParam = searchParams.get("state");
  const initializeDetached = useSftpWorkspaceStore((state) => state.initializeDetached);
  const initialized = useSftpWorkspaceStore((state) => state.initialized);
  const tabs = useSftpWorkspaceStore((state) => state.tabs);
  const tab = tabs.find((entry) => entry.id === id);
  const [error, setError] = useState<string>();
  const initialState = useRef<string | undefined>(undefined);

  useEffect(() => {
    if (initialized || !stateParam) return;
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
    void emitTo("main", "detached-sftp-path", {
      tabId: tab.id,
      currentPath: tab.currentPath,
      history: tab.history,
      historyIndex: tab.historyIndex,
    });
  }, [id, initialized, tab]);

  if (error) return <div className="detached-native-empty"><Empty description={error} /></div>;
  if (!initialized || !tab) return <div className="detached-native-empty"><Spin /><span>正在恢复 SFTP 会话…</span></div>;
  return <SftpPage active detachedTabId={id} />;
}

export default function DetachedWorkspacePage() {
  const { kind, id = "" } = useParams<{ kind: string; id: string }>();
  const decodedId = id;
  if (kind !== "terminal" && kind !== "sftp") return <div className="detached-native-empty"><Empty description="不支持的独立窗口类型" /></div>;
  return (
    <DetachedFrame kind={kind} title={kind === "sftp" ? "SFTP 文件传输" : "SSH 终端"} id={decodedId}>
      {kind === "terminal" ? <DetachedTerminal id={decodedId} /> : <DetachedSftp id={decodedId} />}
    </DetachedFrame>
  );
}

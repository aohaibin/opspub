import { useEffect, useRef, useState } from "react";
import { Empty, Spin, message } from "antd";
import { listen } from "@tauri-apps/api/event";
import { Copy, Lock, Trash2 } from "lucide-react";
import { TerminalPane } from "@/components/terminal/TerminalPane";
import { serverApi } from "@/lib/api/server";
import { TERMINAL_OUTPUT_EVENT, TERMINAL_STATUS_EVENT, terminalApi } from "@/lib/api/terminal";
import { getErrorMessage } from "@/lib/api/client";
import type { Server, TerminalOutputEvent, TerminalSessionInfo, TerminalStatusEvent } from "@/types";
import { useSettingsStore } from "@/store/settings";
import type { WindowContext } from "./WindowAssistant";

const fail = (e: unknown) => message.error(getErrorMessage(e));
export function DetachedTerminal({ id, setContext }: { id: string; setContext:(value:WindowContext)=>void }) {
  const [error, setError] = useState("");
  const configuredFont = useSettingsStore(state => state.terminalFontSize);
  const [override, setFont] = useState<number>();
  const font = override ?? configuredFont;
  const [locked,setLocked] = useState(false);
  const [command,setCommand] = useState("");
  const [history,setHistory] = useState<string[]>([]);
  const [index,setIndex] = useState(0);
  const [filter,setFilter] = useState("");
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
        if (!found || !servers.some(s => s.id === found.serverId)) {
          setError("终端会话或服务器已不存在，请返回主窗口重新连接");
          return;
        }
        setSession(found);
        setOutput(found?.output ?? "");
        outputSequence.current = found?.outputSequence ?? 0;
        setStatusMessage(found?.message ?? "");
        setServer(found ? servers.find((item) => item.id === found.serverId) ?? null : null);
      } catch (error) {
        if (!disposed) setError(getErrorMessage(error));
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
      setOutput((current) => (current + payload.data).slice(-1000000));
    });
    void register<TerminalStatusEvent>(TERMINAL_STATUS_EVENT, (payload) => {
      if (payload.sessionId !== id) return;
      setSession((current) => current ? { ...current, status: payload.status, message: payload.message } : current);
      setStatusMessage(payload.message);
    });
    return () => { disposed = true; unlisteners.forEach((cleanup) => cleanup()); };
  }, [id]);


  useEffect(() => {
    if (!server) return;
    setContext({title: server.alias + " · " + server.username + "@" + server.hostname, serverId:server.id, text:output.slice(-6000),
      apply: value => setCommand(value.replace(/[\x00-\x1f\x7f]/g," "))});
  }, [server,output,setContext]);
  if (error) return <Empty description={error}/>;
  if (!session || !server) return <div className="detached-native-empty"><Spin/>正在恢复终端会话…</div>;
  const disabled = locked || session.status !== "connected";
  const run = async (cmd: string) => {
    if (disabled || !cmd.trim()) return;
    try {
      await terminalApi.write(id,cmd+"\r");
      const recent = [...history,cmd].slice(-80);
      setHistory(recent); setIndex(recent.length); setCommand("");
    } catch(e) { fail(e); }
  };
  const plain = () => output.replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, "");
  return <div className="dw-column">
    <div className="dw-line dw-tools">
      {["docker ps","df -h","free -h","ss -tulpn"].map(cmd => <button key={cmd} disabled={disabled} onClick={() => void run(cmd)}>{cmd}</button>)}
      <input placeholder="过滤日志…" value={filter} onChange={e => setFilter(e.target.value)}/>
      <button onClick={() => setFont(Math.max(10,font-1))}>A−</button>
      <button onClick={() => setFont(Math.min(32,font+1))}>A+</button>
      <button aria-pressed={locked} onClick={() => setLocked(!locked)}><Lock size={13}/>{locked?"只读保护":"只读锁"}</button>
      <button title="复制当前输出" onClick={() => void navigator.clipboard.writeText(plain()).then(() => message.success("已复制")).catch(fail)}><Copy size={14}/></button>
      <button title="清空屏幕" onClick={() => setOutput("")}><Trash2 size={14}/></button>
    </div>
    <div className="dw-pty">
      <TerminalPane session={session} server={server} output={output} statusMessage={statusMessage}
        readOnly={disabled || Boolean(filter)} fontOverride={font}
        onInput={(_,data) => {if (!disabled) void terminalApi.write(id,data).catch(fail);}}
        onResize={(_,cols,rows) => { if(session.status==="connected")void terminalApi.resize(id,cols,rows).catch(fail); }}
        onFocus={() => undefined}/>
      {filter && <pre>{plain().split("\n").filter(line=>line.toLowerCase().includes(filter.toLowerCase())).join("\n") || "没有匹配的日志"}</pre>}
    </div>
    <form className="dw-line dw-entry" onSubmit={e => {e.preventDefault(); void run(command);}}>
      <b>❯</b><input disabled={disabled} placeholder={locked?"只读保护已开启":"输入指令 · Enter 运行 · ↑ ↓ 历史"} value={command}
        onChange={e => setCommand(e.target.value)} onKeyDown={e => {
          if(e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
          e.preventDefault();
          const n=Math.min(history.length,Math.max(0,index+(e.key==="ArrowUp"?-1:1)));
          setIndex(n); setCommand(history[n] ?? "");
        }}/>
      <button className="dw-primary" disabled={disabled || !command.trim()}>运行</button>
    </form>
    <footer className="dw-status">SSH PTY · {id} <span>{session.status==="connected"?"已连接":statusMessage} · UTF-8 · {font}px</span></footer>
  </div>;
}

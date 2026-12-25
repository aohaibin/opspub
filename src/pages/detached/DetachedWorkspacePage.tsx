import { useEffect, useRef, useState } from "react";
import { Empty, Modal, message } from "antd";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow, PhysicalPosition } from "@tauri-apps/api/window";
import { useParams } from "react-router-dom";
import { Bot, Copy, CornerDownLeft, Database, FolderSync, GripVertical, Minus, Pin, Square, Terminal, X } from "lucide-react";
import { getErrorMessage } from "@/lib/api/client";
import { kindName, type DetachedWorkspaceKind } from "@/store/detached-workspace";
import { sendMain } from "@/store/window-bridge";
import { rememberSize } from "@/store/workspace-size";
import { isTransferActive, useSftpTransferStore } from "@/store/sftp-transfers";
import { SftpTransferWidget } from "@/components/layout/SftpTransferWidget";
import { WindowAssistant, type WindowContext } from "./WindowAssistant";
import { DetachedTerminal } from "./DetachedTerminal";
import { DetachedSql } from "./DetachedSql";
import { DetachedSftp } from "./DetachedSftp";
import "@/components/workspace/detached-workspace.css";

const icons = {terminal: Terminal, sftp: FolderSync, sql: Database};
const directions = {
  n: "North", s: "South", e: "East", w: "West",
  nw: "NorthWest", ne: "NorthEast", sw: "SouthWest", se: "SouthEast",
} as const;
const fail = (e: unknown) => message.error(getErrorMessage(e));

function Workspace({kind, id}: {kind: DetachedWorkspaceKind; id: string}) {
  const win = getCurrentWindow();
  const [context, setContext] = useState<WindowContext>({title:kindName[kind]});
  const [ai, setAi] = useState(false);
  const [pinned, setPinned] = useState(false);
  const [maximized, setMaximized] = useState(false);
  const [closing, setClosing] = useState(false);
  const drag = useRef<{x:number; y:number; moved:boolean} | null>(null);
  const Icon = icons[kind];
  const companion = kind === "terminal" ? "sftp" : "terminal";
  const busy = () => useSftpTransferStore.getState().tasks.some(t => t.ownerWindow === win.label && isTransferActive(t.status));
  const prevent = () => {
    if (busy()) { message.warning("本窗口还有传输任务，请最小化或等待传输完成"); return true; }
    if (document.querySelector("[data-workspace-busy]")) { message.warning("请先结束查询或完成文件编辑"); return true; }
    return false;
  };
  const sync = async () => {
    const [pin, min, max, focus] = await Promise.all([win.isAlwaysOnTop(),win.isMinimized(),win.isMaximized(),win.isFocused()]);
    setPinned(pin);
    setMaximized(max);
    await sendMain({type:"state", label:win.label, pinned:pin, minimized:min, focused:focus});
  };
  useEffect(() => {
    const refresh = () => { void sync().catch(fail); };
    let arranged: { width: number; height: number } | undefined;
    let pending: { width: number; height: number } | undefined;
    let timer: number | undefined;
    const flush = async () => {
      window.clearTimeout(timer);
      const size = pending;
      if (!size) return;
      const [min, max, scale] = await Promise.all([win.isMinimized(), win.isMaximized(), win.scaleFactor()]);
      if (pending !== size) return;
      pending = undefined;
      setMaximized(max);
      if (!min && !max && (arranged?.width !== size.width || arranged.height !== size.height)) {
        rememberSize(kind, size.width / scale, size.height / scale);
      }
    };
    const listeners = [win.onFocusChanged(refresh), listen("workspace-refresh",refresh),
      listen<{width:number; height:number}>("workspace-arranging", ({payload}) => { arranged = payload; }),
      win.onResized(({payload}) => {
        // 系统边框和自绘手柄都触发原生 resize；不要每帧查询窗口状态和刷新主窗口。
        pending = payload;
        window.clearTimeout(timer);
        timer = window.setTimeout(() => { void flush().catch(fail); refresh(); }, 150);
      }),
      win.onCloseRequested(async e => {
        if (prevent()) { e.preventDefault(); return; }
        await flush().catch(fail);
      })];
    refresh();
    const showAi = () => setAi(true);
    window.addEventListener("workspace-ai",showAi);
    return () => {
      window.clearTimeout(timer);
      pending = undefined;
      window.removeEventListener("workspace-ai",showAi);
      listeners.forEach(p => void p.then(off => off()));
    };
  }, []);
  const toggleMax = () => void win.toggleMaximize().then(sync).catch(fail);
  const closeTab = async () => {
    if (prevent()) return;
    await sendMain({type:"close-tab",kind,id});
    if (kind === "sql") await win.close();
    setClosing(false);
  };
  return <div className="detached-native-page" data-kind={kind}>
    {!maximized && Object.entries(directions).map(([edge, direction]) => (
      <div key={edge} aria-hidden="true" className="dw-resize" data-resize-dir={edge}
        onPointerDown={event => {
          if (!event.isPrimary || event.button !== 0) return;
          event.preventDefault();
          event.stopPropagation();
          void win.startResizeDragging(direction).catch(fail);
        }}/>
    ))}
    <header className="dw-header">
      <div className="dw-title" onDoubleClick={toggleMax} title="拖动移动窗口，拖回主窗口对应标签栏停靠"
        onPointerDown={e => {
          if (e.button !== 0) return;
          if (maximized) { void win.startDragging().catch(fail); return; }
          e.currentTarget.setPointerCapture(e.pointerId);
          drag.current = {x:e.clientX,y:e.clientY,moved:false};
        }}
        onPointerMove={e => {
          const start = drag.current;
          if (!start || !(e.buttons & 1)) return;
          if (!start.moved && Math.hypot(e.clientX-start.x,e.clientY-start.y)<4) return;
          start.moved = true;
          const scale = window.devicePixelRatio;
          void win.setPosition(new PhysicalPosition(Math.round((e.screenX-start.x)*scale),Math.round((e.screenY-start.y)*scale))).catch(fail);
          void sendMain({type:"drag",kind,id,x:e.screenX,y:e.screenY,end:false});
        }}
        onPointerCancel={() => {drag.current=null; void sendMain({type:"drag",kind,id,x:-99999,y:-99999,end:true});}}
        onPointerUp={e => {
          if (drag.current?.moved) void sendMain({type:"drag",kind,id,x:e.screenX,y:e.screenY,end:true});
          drag.current=null;
        }}>
        <GripVertical size={15}/><Icon size={16}/><b>{kindName[kind]}</b><strong>{context.title}</strong>
      </div>
      {kind !== "sql" && context.serverId && <button title={"并排打开同机"+kindName[companion]} onClick={() => void sendMain({type:"companion",serverId:context.serverId!,kind:companion,label:win.label}).catch(fail)}>
        {kind==="terminal"?<FolderSync size={15}/>:<Terminal size={15}/>}<span>同机{kindName[companion]}</span></button>}
      <button title="窗口 AI 助手" aria-pressed={ai} onClick={() => setAi(!ai)}><Bot size={16}/>AI</button>
      <button title={pinned?"取消置顶":"窗口置顶"} aria-pressed={pinned} onClick={() => void win.setAlwaysOnTop(!pinned).then(sync).catch(fail)}><Pin size={15}/></button>
      <button className="detached-native-dock" title="停靠回主标签栏" onClick={() => void win.close().catch(fail)}><CornerDownLeft size={15}/>停靠</button>
      <button title="最小化" onClick={() => void win.minimize().then(sync).catch(fail)}><Minus size={16}/></button>
      <button title={maximized?"还原":"最大化"} onClick={toggleMax}>{maximized?<Copy size={14}/>:<Square size={14}/>}</button>
      <button className="detached-native-close" aria-label="关闭独立窗口" title="关闭会话或停靠" onClick={() => setClosing(true)}><X size={17}/></button>
    </header>
    <div className="dw-body"><main className="detached-native-content">
      {kind === "terminal" ? <DetachedTerminal id={id} setContext={setContext}/> : kind === "sftp"
        ? <DetachedSftp id={id} setContext={setContext}/> : <DetachedSql id={id} setContext={setContext}/>}
    </main>
    <div hidden={!ai} className="dw-ai-host"><WindowAssistant context={context} kind={kind} close={() => setAi(false)}/></div></div>
    {kind === "sftp" && <SftpTransferWidget/>}
    <Modal open={closing} onCancel={() => setClosing(false)} title="关闭独立窗口" mask={{closable:false}}
      footer={<div className="dw-line"><button onClick={() => setClosing(false)}>取消</button>
        <button className="dw-danger" onClick={() => void closeTab().catch(fail)}>{kind==="sql"?"丢弃查询标签":"断开会话"}</button>
        <button className="dw-primary" onClick={() => {setClosing(false);void win.close().catch(fail);}}>停靠并保留</button></div>}>
      {kind==="sql"?"丢弃后无法恢复当前查询草稿。":"断开会话将同时关闭主窗口中的对应标签。"}
    </Modal>
  </div>;
}

export default function DetachedWorkspacePage() {
  const {kind,id} = useParams();
  if (!id || (kind!=="terminal" && kind!=="sftp" && kind!=="sql")) return <Empty description="独立窗口参数无效"/>;
  return <Workspace key={id} kind={kind} id={id}/>;
}

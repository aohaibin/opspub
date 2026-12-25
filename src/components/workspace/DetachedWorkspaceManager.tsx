import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useNavigate } from "react-router-dom";
import { CornerDownLeft, PanelsTopLeft, Pin, Columns2, LayoutGrid, Layers, Minus } from "lucide-react";
import { message, Popover } from "antd";
import { emitTo, listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { getErrorMessage } from "@/lib/api/client";
import { useAppStore } from "@/store/app";
import { arrangeWindows, nativeWindow, type Arrangement } from "@/lib/api/workspace";
import { kindName, useDetachedWorkspaceStore, type DetachedWorkspaceItem, type DetachedWorkspaceKind } from "@/store/detached-workspace";
import { onWorkspaceMessage, returnSql, sqlDrafts } from "@/store/window-bridge";
import { useSftpWorkspaceStore } from "@/pages/sftp/workspace-state";
import "./detached-workspace.css";

const fail = (e: unknown) => message.error(getErrorMessage(e));
const layouts = [["split", "并排", Columns2], ["grid", "网格", LayoutGrid], ["cascade", "级联", Layers]] as const;

export function DetachedWorkspaceManager() {
  const [open, setOpen] = useState(false);
  const { items, foremost, focus, dock, dockAll, remove } = useDetachedWorkspaceStore();
  const navigate = useNavigate();
  const nav = useRef(navigate);
  nav.current = navigate;
  useEffect(() => {
    const main = getCurrentWindow();
    let disposed = false;
    const closed = listen<{kind: DetachedWorkspaceKind; id: string}>("detached-workspace-closed", ({payload: {kind, id}}) => {
      if (disposed) return;
      remove(kind, id);
      if (kind === "sql") returnSql(id);
      if (kind === "sftp") useSftpWorkspaceStore.getState().selectTab(id, "left");
      window.dispatchEvent(new CustomEvent("workspace-docked", { detail: { kind, id } }));
    });
    const events = onWorkspaceMessage((p) => {
      if (disposed) return;
      if (p.type === "state") {
        useDetachedWorkspaceStore.setState((state) => {
          const item = state.items.find((entry) => entry.label === p.label);
          return !item ? state : {
            foremost: p.focused ? item.key : state.foremost,
            items: state.items.map((entry) => entry === item ? { ...entry, minimized: p.minimized, pinned: p.pinned } : entry),
          };
        });
      } else if (p.type === "sql-init") {
        const draft = sqlDrafts.get(p.id);
        if (draft && p.label.startsWith("detached-sql-")) void emitTo(p.label, "workspace-sql", draft);
      } else if (p.type === "sql-write") {
        const draft = sqlDrafts.get(p.id);
        if (draft) sqlDrafts.set(p.id, { ...draft, ...p.patch });
      } else if (p.type === "close-tab") {
        if (p.kind === "sql") returnSql(p.id, true);
        else window.dispatchEvent(new CustomEvent("workspace-close-tab", {detail:p}));
      } else if (p.type === "assistant" || p.type === "companion") {
        if (p.serverId) useAppStore.getState().setActiveServerId(p.serverId);
        if (p.type === "assistant") nav.current("/copilot");
        else nav.current("/" + p.kind, { state: { serverId: p.serverId, companion: p.label } });
        void main.show().then(() => main.unminimize()).then(() => main.setFocus()).catch(fail);
      } else if (p.type === "drag") {
        const zone = document.querySelector<HTMLElement>('[data-detach-dock-zone="' + p.kind + '"]');
        if (!zone || !zone.clientWidth) return;
        const rect = zone.getBoundingClientRect();
        const x = p.x - window.screenX, y = p.y - window.screenY;
        const over = x >= rect.left && x <= rect.right && y >= rect.top - 12 && y <= rect.bottom + 12;
        zone.classList.toggle("workspace-drop-active", over && !p.end);
        if (p.end && over) void dock(p.kind, p.id);
      }
    });
    return () => {
      disposed = true;
      for (const registration of [closed, events]) void registration.then((off) => off());
    };
  }, [remove, dock]);
  if (!items.length) return null;

  const arrange = (mode: Arrangement) => {
    setOpen(false);
    void arrangeWindows(items.map((item) => item.label), mode).catch(fail);
  };
  const toggle = async (item: DetachedWorkspaceItem) => {
    if (foremost === item.key && !item.minimized) await (await nativeWindow(item.label)).minimize();
    else await focus(item.kind, item.id);
  };
  const actions = layouts.map(([mode, label, Icon]) =>
    <button type="button" key={mode} title={label + "排布"} onClick={() => arrange(mode)}><Icon size={14}/>{label}</button>);
  const all = () => { setOpen(false); void dockAll(); };
  const panel = <div className="dw-menu">
    <div><strong>独立窗口 · {items.length}</strong><button onClick={all}>全部停靠归位</button></div>
    <div>{actions}</div>
    <section>{items.map((item) => <div key={item.key}>
      <button className="detached-workspace-manager-name" onClick={() => {setOpen(false); void focus(item.kind, item.id);}}>
        <b data-kind={item.kind}>{kindName[item.kind]}</b><span>{item.title}</span>{item.minimized && <Minus size={14}/>}
      </button>
      <button title="切换置顶" aria-pressed={!!item.pinned} onClick={() => void nativeWindow(item.label).then(win => win.setAlwaysOnTop(!item.pinned)).then(() => emitTo(item.label, "workspace-refresh")).catch(fail)}><Pin size={14}/></button>
      <button onClick={() => void dock(item.kind, item.id)}><CornerDownLeft size={14}/>归位</button>
    </div>)}</section>
  </div>;
  return <>
    <Popover placement="bottomRight" content={panel} trigger="click" open={open} onOpenChange={setOpen}>
      <button className="header-pill detached-workspace-manager-trigger" aria-expanded={open}><PanelsTopLeft size={15}/>独立窗口 <b>{items.length}</b></button>
    </Popover>
    {createPortal(<nav className="dw-taskbar" aria-label="独立窗口托盘">
      <div>{items.map((item) => <button key={item.key} data-kind={item.kind} aria-pressed={foremost === item.key && !item.minimized} title={item.title + (item.minimized ? " · 恢复" : " · 聚焦或最小化")} onClick={() => void toggle(item).catch(fail)}>
        {item.pinned && <Pin size={12}/>}<b>{kindName[item.kind]}</b><span>{item.title}</span>{item.minimized && <Minus size={14}/>}
      </button>)}</div>{actions}<button onClick={all}>归位</button>
    </nav>,document.body)}
  </>;
}

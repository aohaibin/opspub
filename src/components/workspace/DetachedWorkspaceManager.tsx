import { useEffect, useState } from "react";
import { CornerDownLeft, PanelsTopLeft } from "lucide-react";
import { subscribeDetachedWorkspaceEvents, useDetachedWorkspaceStore } from "@/store/detached-workspace";
import "./detached-workspace.css";

export function DetachedWorkspaceManager() {
  const [open, setOpen] = useState(false);
  const items = useDetachedWorkspaceStore((state) => state.items);
  const { focus, dock, dockAll, remove } = useDetachedWorkspaceStore();
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void subscribeDetachedWorkspaceEvents((kind, id) => {
      if (!disposed) remove(kind, id);
    }).then((cleanup) => {
      if (disposed) cleanup();
      else unlisten = cleanup;
    });
    return () => { disposed = true; unlisten?.(); };
  }, [remove]);
  if (items.length === 0) return null;

  return (
    <div className="detached-workspace-manager">
      <button type="button" className="header-pill detached-workspace-manager-trigger" onClick={() => setOpen((value) => !value)} aria-expanded={open}>
        <PanelsTopLeft size={15} aria-hidden />
        <span>独立窗口</span>
        <strong>{items.length}</strong>
      </button>
      {open && (
        <div className="detached-workspace-manager-popover" role="dialog" aria-label="独立窗口管理">
          <div className="detached-workspace-manager-heading">
            <strong>已拆出的会话</strong>
            <button type="button" onClick={dockAll}>全部归位</button>
          </div>
          <div className="detached-workspace-manager-list">
            {items.map((item) => (
              <div className="detached-workspace-manager-item" key={item.key}>
                <button type="button" className="detached-workspace-manager-name" onClick={() => { void focus(item.kind, item.id); setOpen(false); }}>
                  <span data-kind={item.kind}>{item.kind === "terminal" ? "终端" : "SFTP"}</span>
                  <strong title={item.title}>{item.title}</strong>
                </button>
                <button type="button" className="detached-workspace-manager-dock" title="停靠回标签栏" aria-label={`将${item.title}归位`} onClick={() => { void dock(item.kind, item.id); }}><CornerDownLeft size={14} /></button>
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}

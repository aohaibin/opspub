import { invoke } from "@tauri-apps/api/core";
import { emitTo } from "@tauri-apps/api/event";
import { preferredSize } from "@/store/workspace-size";
import { currentMonitor, PhysicalPosition, PhysicalSize, Window } from "@tauri-apps/api/window";
import type { DetachedWorkspaceKind } from "@/store/detached-workspace";
import type { DetachedSftpTabSnapshot } from "@/pages/sftp/workspace-state";

export type Arrangement = "split" | "grid" | "cascade";
export const workspaceApi = {
  open: (kind: DetachedWorkspaceKind, id: string, title: string, snapshot?: DetachedSftpTabSnapshot) =>
    invoke<string>("open_detached_workspace_window", {
      kind, id, title, preferredSize: preferredSize(kind), sftpState: snapshot && JSON.stringify(snapshot),
    }),
  focus: (kind: DetachedWorkspaceKind, id: string) => invoke<void>("focus_detached_workspace_window", { kind, id }),
  dock: (kind: DetachedWorkspaceKind, id: string) => invoke<void>("dock_detached_workspace_window", { kind, id }),
};

export async function nativeWindow(label: string) {
  const win = await Window.getByLabel(label);
  if (!win) throw new Error("找不到窗口，请刷新工作区");
  return win;
}

export async function arrangeWindows(labels: string[], mode: Arrangement) {
  if (!labels.length) return;
  const monitor = await currentMonitor();
  if (!monitor) throw new Error("无法读取当前显示器");
  const { position, size } = monitor.workArea;
  const scale = monitor.scaleFactor;
  const gap = Math.round(8 * scale);
  const cascade = mode === "cascade";
  const cols = mode === "split" ? labels.length : Math.ceil(Math.sqrt(labels.length));
  const rows = Math.ceil(labels.length / cols);
  const width = Math.floor((size.width - gap) / cols) - gap;
  const height = Math.floor((size.height - gap) / rows) - gap;
  if (!cascade && (width < 540 * scale || height < 360 * scale)) {
    throw new Error("当前屏幕放不下所有窗口，请减少窗口数量或选择级联");
  }
  // workArea 包含任务栏偏移；位置与尺寸统一用物理像素，兼容负坐标副屏。
  for (const [index, label] of labels.entries()) {
    const win = await nativeWindow(label);
    await win.unminimize();
    await win.unmaximize();
    const offset = gap + (index % 6) * Math.round(Math.min(28 * scale, size.height / 23));
    const target = cascade
      ? new PhysicalSize(Math.floor(size.width * .74), Math.floor(size.height * .74))
      : new PhysicalSize(width, height);
    // 排列只临时改变窗口布局，不覆盖用户拖拽设置的正常尺寸。
    await emitTo(label, "workspace-arranging", { width: target.width, height: target.height });
    await win.setSize(target);
    await win.setPosition(new PhysicalPosition(
      position.x + (cascade ? offset : gap + index % cols * (width + gap)),
      position.y + (cascade ? offset : gap + Math.floor(index / cols) * (height + gap)),
    ));
    await win.setFocus();
  }
}

import type { DetachedWorkspaceKind } from "./detached-workspace";

type WindowSize = [number, number];
const sizeKey = (kind: DetachedWorkspaceKind) => "opspub.workspace.size." + kind;

// 和窗口 AI 面板宽度一样，只在本机保存 UI 偏好，不保存会话 ID 或业务内容。
export function preferredSize(kind: DetachedWorkspaceKind): WindowSize | undefined {
  try {
    const size: unknown = JSON.parse(localStorage.getItem(sizeKey(kind)) ?? "null");
    if (Array.isArray(size) && size.length === 2 &&
        size.every(v => Number.isInteger(v) && v <= 65535) && size[0] >= 540 && size[1] >= 360) {
      return [size[0], size[1]];
    }
  } catch { /* 本地偏好损坏或不可读时沿用默认尺寸。 */ }
}

export function rememberSize(kind: DetachedWorkspaceKind, width: number, height: number) {
  if (width < 540 || height < 360) return;
  try {
    localStorage.setItem(sizeKey(kind), JSON.stringify([Math.round(width), Math.round(height)]));
  } catch { /* 存储不可用不应影响拖动、停靠或关闭。 */ }
}

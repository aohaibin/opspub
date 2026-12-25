/**
 * 新版工作区外壳。使用现有路由渲染页面，双轨和标题随当前路由同步。
 */

import { useCallback, useEffect, useMemo, useRef, useState, type MouseEvent } from "react";
import { Outlet, useLocation, useNavigate } from "react-router-dom";
import { getCurrentWindow, type Window } from "@tauri-apps/api/window";
import { ChevronRight, Search } from "lucide-react";
import { modulePath } from "@/navigation/modules";
import { translateModule } from "@/navigation/translations";
import { resolveWorkspace, WORKSPACE_DOMAINS, type WorkspaceDomain } from "@/navigation/workspace";
import { useAppStore } from "@/store/app";
import { useSettingsStore, windowShortcutModule, type WindowConfigItem } from "@/store/settings";
import TerminalPage from "@/pages/terminal";
import {
  WorkspaceNavigation,
  WorkspaceSidebarTarget,
  WORKSPACE_SIDEBAR_ID,
  workspaceDomainLabel,
} from "./WorkspaceNavigation";
import { WindowControls } from "./WindowControls";
import { BrandLogo } from "./BrandLogo";
import { AiLockControl } from "./header/AiLockControl";
import { McpAiUnlockModal } from "./header/McpAiUnlockModal";
import { SkinSwitcher } from "./header/SkinSwitcher";
import { VersionBadge } from "./header/VersionBadge";
import { WorkspaceHeaderShortcuts } from "./header/WorkspaceHeaderShortcuts";
import { CommandPalette } from "./CommandPalette";
import { SftpTransferWidget } from "./SftpTransferWidget";
import SftpPage from "@/pages/sftp";
import { DetachedWorkspaceManager } from "@/components/workspace/DetachedWorkspaceManager";

import "./workspace.css";

function getAppWindow(): Window | null {
  try {
    return getCurrentWindow();
  } catch {
    return null;
  }
}

/**
 * 顶栏的空白拖拽区。
 * 窗口开了 decorations: false，没有原生标题栏，拖拽只能自己实现；
 * 顶栏中间的空白区域作为拖拽区，避免把额外标题栏渲染到原型之外。
 */
function DragRegion() {
  const windowRef = useRef<Window | null>(getAppWindow());

  function handleMouseDown(e: MouseEvent) {
    if (e.buttons === 1 && windowRef.current) {
      if (e.detail === 2) {
        // 双击标题栏区域最大化 / 还原，符合桌面端习惯
        windowRef.current.toggleMaximize();
      } else {
        windowRef.current.startDragging();
      }
    }
  }

  return (
    <div
      className="workspace-drag-region"
      onMouseDown={handleMouseDown}
    />
  );
}

export function AppLayout() {
  const location = useLocation();
  const navigate = useNavigate();
  const { domain, module } = resolveWorkspace(location.pathname);
  const language = useSettingsStore((state) => state.language);
  const windowConfig = useSettingsStore((state) => state.windowConfig.window);
  const shortcuts = useMemo(() => windowConfig.filter(({ id, enabled, location }) =>
    enabled && location === "right" && windowShortcutModule(id)), [windowConfig]);
  const english = language === "en-US";
  const openSearch = useAppStore((state) => state.setCommandPaletteOpen);
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [sidebarTarget, setSidebarTarget] = useState<HTMLDivElement | null>(null);
  const sidebarToggle = useRef<HTMLButtonElement>(null);
  const restoreSidebarToggleFocus = useRef(false);

  const activateDomain = useCallback((next: WorkspaceDomain) => {
    setSidebarOpen(true);
    if (module && next.key === domain.key) return;
    void navigate(modulePath(next.modules[0]));
  }, [domain.key, module, navigate]);

  useEffect(() => {
    if (!restoreSidebarToggleFocus.current) return;
    restoreSidebarToggleFocus.current = false;
    sidebarToggle.current?.focus();
  }, [sidebarOpen]);

  useEffect(() => {
    function onKeyDown(event: KeyboardEvent) {
      if (event.defaultPrevented || event.isComposing || event.repeat) return;
      // 终端、编辑器和弹窗需要保留自己的数字输入和 Ctrl+B 行为。
      if (event.target instanceof Element && event.target.closest(
        'input, textarea, select, [contenteditable]:not([contenteditable="false"]), [role="textbox"], .xterm, [role="dialog"]',
      )) return;
      if (event.altKey || event.shiftKey) return;
      const isToggle = (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "b";
      if (isToggle) {
        event.preventDefault();
        if (document.getElementById(WORKSPACE_SIDEBAR_ID)?.contains(document.activeElement)) {
          restoreSidebarToggleFocus.current = true;
        }
        setSidebarOpen((open) => !open);
        return;
      }
      if (event.ctrlKey || event.metaKey) return;
      const destination = WORKSPACE_DOMAINS.find((item) => item.shortcut === event.key);
      if (destination) {
        event.preventDefault();
        activateDomain(destination);
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [activateDomain]);

  const terminalActive = module?.key === "terminal";
  const [terminalVisited, setTerminalVisited] = useState(terminalActive);
  const sftpActive = module?.key === "sftp";
  const [sftpVisited, setSftpVisited] = useState(sftpActive);
  useEffect(() => {
    if (terminalActive) setTerminalVisited(true);
  }, [terminalActive]);
  useEffect(() => {
    if (sftpActive) setSftpVisited(true);
  }, [sftpActive]);

  const domainLabel = workspaceDomainLabel(domain, language);
  const moduleLabel = module ? translateModule(module, language).title : undefined;
  const searchLabel = english ? "Search modules" : "搜索模块";
  const renderWindowItem = ({ id, showLabel, location }: WindowConfigItem) => {
    const labeled = showLabel ?? location !== "right";
    switch (id) {
      case "sidebar-toggle": return null;
      case "search": return <button key={id} type="button" className="workspace-search header-pill" title={`${searchLabel} (Ctrl+K)`} onClick={() => openSearch(true)}><Search size={15} aria-hidden /><span>{searchLabel}</span><kbd aria-hidden>Ctrl K</kbd></button>;
      case "version": return <VersionBadge key={id} showLabel={labeled} />;
      case "ai-lock": return <AiLockControl key={id} showLabel={labeled} />;
      case "skin": return <SkinSwitcher key={id} showLabel={showLabel === true && location === "right"} />;
      case "window-controls": return <div key={id} className="workspace-window-controls"><WindowControls /></div>;
      default: return null;
    }
  };
  const renderWindowZone = (location: "left" | "center" | "right") => windowConfig
    .filter((item) => item.enabled && item.location === location && !windowShortcutModule(item.id))
    .map(renderWindowItem);

  return (
    <div className="workspace-shell">
      <header className="workspace-header glass-nav">
        <div className="workspace-brand">
          <BrandLogo size={24} />
          <span>OpsPub</span>
        </div>
        <div className="workspace-header-zone workspace-header-zone-left">{renderWindowZone("left")}</div>
        <div className="workspace-breadcrumb" aria-label={english ? "Current location" : "当前位置"}>
          <span title={domainLabel}>{domainLabel}</span>
          {moduleLabel && (
            <>
              <ChevronRight size={13} aria-hidden />
              <span title={moduleLabel} aria-current="page">{moduleLabel}</span>
            </>
          )}
        </div>
        <DragRegion />
        <div className="workspace-header-zone workspace-header-zone-center">{renderWindowZone("center")}</div>
        <DragRegion />
        <DetachedWorkspaceManager />
        {shortcuts.length > 0 && <WorkspaceHeaderShortcuts items={shortcuts} activeModule={module?.key} language={language} />}
        <div className="workspace-header-controls">{renderWindowZone("right")}</div>
      </header>

      <div className="workspace-body">
        <WorkspaceNavigation
          activeDomain={domain}
          activeModuleKey={module?.key}
          language={language}
          sidebarOpen={sidebarOpen}
          onActivate={activateDomain}
          onToggle={() => setSidebarOpen((open) => !open)}
          sidebarToggleRef={sidebarToggle}
          sidebarRef={setSidebarTarget}
        />
        <main className="workspace-content custom-scrollbar" data-full-bleed={terminalActive || module?.key === "workbench" || module?.key === "settings"}>
          <WorkspaceSidebarTarget.Provider value={sidebarTarget}>
            {/* 终端首次访问后留在工作区，切换模块时继续保存会话输出和当前标签。 */}
            {(terminalActive || terminalVisited) && <TerminalPage active={terminalActive} />}
            {/* SFTP 页面保持挂载，浮动会话在切换模块后仍可浏览和传输。 */}
            {(sftpActive || sftpVisited) && <SftpPage active={sftpActive} />}
            <Outlet />
          </WorkspaceSidebarTarget.Provider>
        </main>
      </div>

      <CommandPalette />
      <McpAiUnlockModal />
      <SftpTransferWidget />
    </div>
  );
}

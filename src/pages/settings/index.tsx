import { useEffect, useRef, useState, type DragEvent, type KeyboardEvent, type MouseEvent, type ReactNode } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { Alert, AutoComplete, Button, Input, InputNumber, Modal, Select, Tag as AntTag, message, Switch } from "antd";
import { useLocation, useNavigate, useSearchParams } from "react-router-dom";
import { openUrl } from "@tauri-apps/plugin-opener";
import { open as openFileDialog, save as saveFileDialog } from "@tauri-apps/plugin-dialog";
import {
  AlertTriangle,
  ArrowLeft,
  ArrowDown,
  ArrowUp,
  AppWindow,
  Archive,
  AlertCircle,
  Check,
  ClipboardList,
  CircleHelp,
  Copy,
  Database,
  FileText,
  Download,
  Cloud,
  Database as DatabaseIcon,
  FolderOpen,
  HardDrive,
  Info,
  KeyRound,
  ExternalLink,
  Lock,
  Minus,
  Network,
  Plus,
  Palette,
  QrCode,
  Radio as RadioIcon,
  Plug,
  RefreshCw,
  Repeat,
  Upload,
  Power,
  ShieldCheck,
  Smartphone,
  Sparkles,
  Terminal,
  User,
  Users,
  Video,
  Globe,
  GripVertical,
  LayoutTemplate,
  RotateCcw,
  SlidersHorizontal,
  Type,
} from "lucide-react";
import { backupApi, configApi, getErrorMessage } from "@/lib/api";
import { WorkspaceSidebarSlot } from "@/components/layout/WorkspaceNavigation";
import { useUpdaterStore } from "@/store/updater";
import { AboutSettings } from "./AboutSettings";
import { ApprovalPolicySettings } from "@/pages/settings/ApprovalPolicySettings";
import type { BackupStorageEndpoint, BackupStorageInput } from "@/lib/api/backup";
import { DeviceChannelSettings, MobilePairingSettings } from "./DeviceSettings";
import { LogoColorSettings } from "./LogoColorSettings";
import { loadSettings, SETTINGS_KEYS, supportsWindowLabel, WINDOW_CONFIG_DEFAULTS, useSettingsStore, windowShortcutModule, type CloseBehavior, type TerminalCursorStyle, type TerminalFontSize, type TerminalLineHeight, type TerminalTheme, type UiFontFamily, type WindowConfig, type WindowConfigCategory, type WindowConfigItem, type WindowConfigLocation } from "@/store/settings";
import { translateModule } from "@/navigation/translations";
import { TERMINAL_CURSOR_OPTIONS, TERMINAL_FONT_FAMILY_OPTIONS, TERMINAL_FONT_SIZE_OPTIONS, TERMINAL_LINE_HEIGHT_OPTIONS, TERMINAL_SCROLLBACK_OPTIONS, TERMINAL_THEME_OPTIONS, type TerminalFontFamily, type TerminalRightClick } from "@/components/terminal/terminal-themes";
import { SKINS, useAppStore, type SkinId, type ThemeMode } from "@/store/app";
import { modelServiceApi } from "@/lib/api/model-service";
import { sftpApi } from "@/lib/api/sftp";
import type { ModelPreset, ModelProfile, ModelProfileInput, ModelProtocol, ModelVendor } from "@/types";
import { translateSettings } from "./translations";
import qqGroupQr from "@/assets/qq-group-qr.jpg";
import "./settings.css";

type SettingsSection =
  | "language"
  | "startup"
  | "window"
  | "window-config"
  | "appearance"
  | "ui-typography"
  | "sftp-transfer"
  | "sftp-drag"
  | "sftp-files"
  | "terminal-theme"
  | "terminal-behavior"
  | "models"
  | "proxy"
  | "whitelist"
  | "ssh-keys"
  | "approval-policy"
  | "lock"
  | "blacklist"
  | "audit-retention"
  | "backup"
  | "mobile-pairing"
  | "device-channel"
  | "legal"
  | "community";

const SETTINGS_PANELS = [
  { id: "general", label: "通用", icon: AppWindow },
  { id: "sftp", label: "SFTP 传输", icon: FolderOpen },
  { id: "terminal", label: "终端", icon: Terminal },
  { id: "ai", label: "AI 助手", icon: Sparkles },
  { id: "security", label: "安全与控制", icon: ShieldCheck },
  { id: "data", label: "数据与同步", icon: Database },
  { id: "about", label: "关于", icon: Info },
] as const;

export default function SettingsPage() {
  const navigate = useNavigate();
  const location = useLocation();
  const returnToCopilot = (location.state as { from?: string } | null)?.from === "copilot";
  const [searchParams, setSearchParams] = useSearchParams();
  const activePanel = SETTINGS_PANELS.find(({ id }) => id === searchParams.get("section"))
    ?? (returnToCopilot ? SETTINGS_PANELS[3] : SETTINGS_PANELS[0]);
  const settings = useSettingsStore();
  const availableVersion = useUpdaterStore((state) => state.update?.version);
  const t = (text: string) => translateSettings(text, settings.language);
  const theme = useAppStore((state) => state.theme);
  const skin = useAppStore((state) => state.skin);
  const setTheme = useAppStore((state) => state.setTheme);
  const setSkin = useAppStore((state) => state.setSkin);
  const [settingsLoading, setSettingsLoading] = useState(true);
  const [pendingPreferences, setPendingPreferences] = useState<string[]>([]);
  const [proxyAddress, setProxyAddress] = useState("");
  const [proxySaving, setProxySaving] = useState(false);
  const [outboundHosts, setOutboundHosts] = useState<string[]>([]);
  const [outboundHostDraft, setOutboundHostDraft] = useState("");
  const [outboundEnabled, setOutboundEnabled] = useState(false);
  const [outboundSaving, setOutboundSaving] = useState(false);
  const [auditRetentionDraft, setAuditRetentionDraft] = useState<number | null>();
  const auditRetentionDays = auditRetentionDraft === undefined ? settings.auditRetentionDays : auditRetentionDraft;
  const navRef = useRef<HTMLElement>(null);
  const preferenceBusy = (key: string) => settingsLoading || pendingPreferences.includes(key);
  const autoStart = settings.autoStart ?? settings.storedAutoStart;
  const autoStartDisabled = settingsLoading || settings.autoStartStatus !== "ready";
  const autoStartBusy = settingsLoading || settings.autoStartStatus === "loading" || settings.autoStartStatus === "saving";

  useEffect(() => {
    let alive = true;
    const configRead = loadSettings().then(() => {
      if (!alive) return;
      const restored = useSettingsStore.getState();
      setProxyAddress(restored.proxyAddress);
      setOutboundHosts(restored.outboundHosts);
      setOutboundEnabled(restored.outboundEnabled);
    }).catch((error) => {
      if (alive) message.error(getErrorMessage(error));
    }).finally(() => {
      if (alive) setSettingsLoading(false);
    });
    void settings.refreshAutoStart(configRead).catch((error) => {
      if (alive) message.error(getErrorMessage(error));
    });
    return () => { alive = false; };
  }, []);

  useEffect(() => {
    const nav = navRef.current;
    const sidebar = nav?.closest<HTMLElement>(".workspace-subnav-scroll");
    const current = nav?.querySelector('[aria-current="location"]');
    if (!sidebar || !current) return;
    const viewport = sidebar.getBoundingClientRect();
    const item = current.getBoundingClientRect();
    // 只滚动侧栏，折叠时也能为下次展开保留当前项的位置。
    if (item.top < viewport.top) sidebar.scrollTop += item.top - viewport.top;
    if (item.bottom > viewport.bottom) sidebar.scrollTop += item.bottom - viewport.bottom;
  }, [activePanel.id]);

  async function persistSetting(key: string, value: string) {
    try {
      await configApi.set(key, value);
    } catch (error) {
      message.error(getErrorMessage(error));
      throw error;
    }
  }

  async function changeAutoStart(enabled: boolean) {
    if (autoStartDisabled) return;
    const result = await settings.saveAutoStart(enabled);
    if (result === "saved") {
      message.success(enabled ? t("已加入系统登录启动") : t("已取消系统登录启动"));
    } else if (Array.isArray(result)) {
      for (const error of result) message.error(getErrorMessage(error));
    }
  }

  async function changeCloseBehavior(value: CloseBehavior) {
    await changePreference(value, settings.setCloseBehavior, SETTINGS_KEYS.closeBehavior, settings.closeBehavior);
  }

  async function changeLanguage(value: "zh-CN" | "en-US") {
    if (await changePreference(value, settings.setLanguage, SETTINGS_KEYS.language, settings.language)) {
      message.success(value === "en-US" ? "Language switched to English" : "已切换为简体中文");
    }
  }

  async function changeTerminalTheme(value: TerminalTheme) {
    await changePreference(value, settings.setTerminalTheme, SETTINGS_KEYS.terminalTheme, settings.terminalTheme);
  }

  function saveAuditRetention() {
    const days = auditRetentionDays;
    if (days === null || !Number.isInteger(days) || days < 0 || days > 3650) return;
    const save = async () => {
      if (await changePreference(days, settings.setAuditRetentionDays, SETTINGS_KEYS.auditRetentionDays, settings.auditRetentionDays)) {
        setAuditRetentionDraft(undefined);
        message.success(t("审计保留策略已保存"));
      }
    };
    if (days > 0 && (settings.auditRetentionDays === 0 || days < settings.auditRetentionDays)) {
      Modal.confirm({
        title: t("确认缩短审计保留期？"),
        content: t("下次读写审计时，超出新保留期的日志将被删除。"),
        okText: t("保存"),
        cancelText: t("取消"),
        onOk: save,
      });
    } else void save();
  }

  async function changePreference<T extends string | number | boolean>(
    value: T,
    setValue: (next: T) => void,
    key: string,
    previous: T,
  ) {
    if (preferenceBusy(key) || value === previous) return false;
    setPendingPreferences((pending) => [...pending, key]);
    setValue(value);
    try {
      await persistSetting(key, String(value));
      return true;
    } catch {
      setValue(previous);
      return false;
    } finally {
      setPendingPreferences((pending) => pending.filter((item) => item !== key));
    }
  }

  function normalizeProxyAddress(value: string): string | null {
    const trimmed = value.trim();
    if (!trimmed) return "";
    const candidate = /^[a-z]+:\/\//i.test(trimmed) ? trimmed : `http://${trimmed}`;
    try {
      const url = new URL(candidate);
      const host = url.hostname.toLowerCase();
      const isLoopback = host === "localhost" || host === "::1" || host === "[::1]" || /^127(?:\.\d{1,3}){3}$/.test(host);
      if (!isLoopback || !url.port || url.pathname !== "/" || url.search || url.hash) return null;
      if (!["http:", "https:", "socks5:"].includes(url.protocol)) return null;
      return `${url.protocol}//${url.host}`;
    } catch {
      return null;
    }
  }

  async function saveProxyAddress() {
    const normalized = normalizeProxyAddress(proxyAddress);
    if (normalized === null) {
      message.warning(t("代理地址仅支持本机地址和有效端口，例如 127.0.0.1:7890"));
      return;
    }
    setProxySaving(true);
    try {
      await configApi.set(SETTINGS_KEYS.proxyAddress, normalized);
      setProxyAddress(normalized);
      settings.setProxyAddress(normalized);
      message.success(normalized ? t("代理地址已保存") : t("已关闭全局代理地址"));
    } catch (error) {
      message.error(getErrorMessage(error));
    } finally {
      setProxySaving(false);
    }
  }

  function normalizeOutboundHost(value: string): string | null {
    const trimmed = value.trim();
    if (!trimmed) return null;
    const candidate = /^[a-z]+:\/\//i.test(trimmed) ? trimmed : `https://${trimmed}`;
    try {
      const url = new URL(candidate);
      if (url.username || url.password || url.port || (url.pathname !== "/" && url.pathname !== "") || url.search || url.hash) return null;
      const hostname = url.hostname.toLowerCase().replace(/^\*\./, "").replace(/\.$/, "");
      if (!hostname || !hostname.includes(".") || !/^[a-z0-9.-]+$/.test(hostname) || hostname.split(".").some((part) => !part || part.startsWith("-") || part.endsWith("-"))) return null;
      return hostname;
    } catch {
      return null;
    }
  }

  function addOutboundHost() {
    const host = normalizeOutboundHost(outboundHostDraft);
    if (!host) {
      message.warning(t("请输入有效域名或只含域名的 URL"));
      return;
    }
    if (outboundHosts.includes(host)) {
      message.info(t("该域名已添加"));
      return;
    }
    setOutboundHosts((current) => [...current, host].sort((a, b) => a.localeCompare(b)));
    settings.setOutboundHosts([...outboundHosts, host].sort((a, b) => a.localeCompare(b)));
    setOutboundHostDraft("");
  }

  async function saveOutboundSettings(nextHosts = outboundHosts, nextEnabled = outboundEnabled) {
    setOutboundSaving(true);
    try {
      await Promise.all([
        configApi.set(SETTINGS_KEYS.outboundHosts, JSON.stringify(nextHosts)),
        configApi.set(SETTINGS_KEYS.outboundEnabled, String(nextEnabled)),
      ]);
      message.success(t("出站地址设置已保存"));
    } catch (error) {
      message.error(getErrorMessage(error));
      throw error;
    } finally {
      setOutboundSaving(false);
    }
  }

  function selectSkin(id: SkinId) {
    setSkin(id);
    const nextTheme = SKINS.find((item) => item.id === id)?.family ?? "dark";
    void persistSetting("ui.theme", nextTheme).catch(() => undefined);
    void persistSetting("ui.skin", id).catch(() => undefined);
  }

  function selectTheme(mode: ThemeMode) {
    setTheme(mode);
    void persistSetting("ui.theme", mode).catch(() => undefined);
  }

  return (
    <>
      <WorkspaceSidebarSlot>
        <nav ref={navRef} className="ops-settings-nav" aria-label={t("设置分区")}>
          <div className="ops-settings-nav-group">
              {SETTINGS_PANELS.map(({ id, label, icon: Icon }) => (
                <button
                  key={id}
                  type="button"
                  aria-controls={activePanel.id === id ? `settings-panel-${id}` : undefined}
                  aria-current={activePanel.id === id ? "location" : undefined}
                  onClick={() => {
                    if (activePanel.id === id) return;
                    const next = new URLSearchParams(searchParams);
                    next.set("section", id);
                    setSearchParams(next, { state: location.state });
                  }}
                >
                  <Icon size={14} aria-hidden />
                  <span>{t(label)}</span>
                  {id === "about" && availableVersion && (
                    <em className="ops-about-nav-badge" aria-label={`${t("发现新版本")} v${availableVersion}`}>NEW</em>
                  )}
                </button>
              ))}
          </div>
        </nav>
      </WorkspaceSidebarSlot>

      <div key={activePanel.id} id={`settings-panel-${activePanel.id}`} className="ops-settings-page ops-settings-scroll custom-scrollbar" role="region" aria-labelledby="settings-title" tabIndex={0}>
        <div className="ops-settings-flow">
        <h1 id="settings-title" className="sr-only">{t(activePanel.label)}</h1>

        {activePanel.id === "general" && <>
        <SettingCard id="language" icon={<FileText size={15} />} title="界面语言" desc="切换后立即生效，并保存语言偏好。">
          <div className="ops-settings-options" role="group" aria-label={t("界面语言")}>
            <StaticButton disabled={preferenceBusy(SETTINGS_KEYS.language)} active={settings.language === "zh-CN"} onClick={() => void changeLanguage("zh-CN")}>简体中文</StaticButton>
            <StaticButton disabled={preferenceBusy(SETTINGS_KEYS.language)} active={settings.language === "en-US"} onClick={() => void changeLanguage("en-US")}>English</StaticButton>
          </div>
        </SettingCard>

        <SettingCard id="ui-typography" icon={<FileText size={15} />} title="界面文字" desc="调整应用界面基础字号与字体，设置会保存到本机。">
          <UiTypographySettings disabled={settingsLoading} />
        </SettingCard>

        <SettingCard id="startup" icon={<Power size={15} />} title="启动行为" desc="系统登录后自动启动 OpsPub，并按选择决定是否进入托盘。">
          <div className="space-y-3">
            <ToggleRow label="开机自启" desc="随系统登录启动 OpsPub" checked={autoStart} loading={autoStartBusy} disabled={autoStartDisabled} onChange={(value) => void changeAutoStart(value)} />
            <ToggleRow label="自启后收进托盘" desc="仅在系统启动应用时隐藏主窗口" checked={settings.startMinimized} onChange={(value) => void changePreference(value, settings.setStartMinimized, SETTINGS_KEYS.startMinimized, settings.startMinimized)} disabled={!autoStart || autoStartDisabled || preferenceBusy(SETTINGS_KEYS.startMinimized)} />
          </div>
        </SettingCard>

        <SettingCard id="window" icon={<AppWindow size={15} />} title="窗口与托盘" desc="点击主窗口关闭按钮时的行为。">
          <div className="ops-settings-options" role="group" aria-label={t("窗口与托盘")}>
            {([ ["ask", "每次询问"], ["minimize", "最小化到托盘"], ["exit", "直接退出"] ] as const).map(([value, label]) => (
              <StaticButton key={value} disabled={preferenceBusy(SETTINGS_KEYS.closeBehavior)} active={settings.closeBehavior === value} onClick={() => void changeCloseBehavior(value)}>{label}</StaticButton>
            ))}
          </div>
          <p className="mt-3 text-xs leading-relaxed text-[var(--text-secondary)]">{t("关闭后仍可保持后台服务与连接会话，双击托盘图标可以重新打开主窗口。")}</p>
        </SettingCard>

        <SettingCard id="window-config" icon={<LayoutTemplate size={15} />} title="主窗口栏与侧边栏" desc="配置主窗口顶部快捷入口和左侧业务菜单的显示与排序。">
          <WindowConfigurationSettings disabled={settingsLoading} categories={["window", "sidebar"]} />
        </SettingCard>

        <SettingCard id="appearance" icon={<Palette size={15} />} title="外观主题" desc="选择应用皮肤和明暗模式，预览会同步到整个应用。">
          <div className="ops-settings-options" role="group" aria-label={t("明暗模式")}>
            {([ ["system", "跟随系统"], ["dark", "暗色"], ["light", "亮色"] ] as const).map(([mode, label]) => (
              <StaticButton key={mode} active={theme === mode} onClick={() => selectTheme(mode)}>{label}</StaticButton>
            ))}
          </div>
          <div className="ops-settings-skin-groups">
            {([ ["dark", "暗色"], ["light", "亮色"] ] as const).map(([family, label]) => (
              <div key={family} role="group" aria-label={t(label)}>
                <h3>{t(label)}</h3>
                <div className="ops-settings-skins">
                  {SKINS.filter((item) => item.family === family).map((item) => {
                    const selected = theme === family && skin === item.id;
                    return (
                      <button key={item.id} type="button" className="ops-settings-preview" aria-pressed={selected} onClick={() => selectSkin(item.id)}>
                        <span className="ops-settings-swatch" style={{ backgroundColor: item.preview, color: item.swatch }} aria-hidden><i /><i /><i /></span>
                        <span className="ops-settings-preview-label">{t(item.name)}{selected && <Check size={13} aria-hidden />}</span>
                      </button>
                    );
                  })}
                </div>
              </div>
            ))}
          </div>
          <LogoColorSettings disabled={settingsLoading} />
        </SettingCard>

        </>}

        {activePanel.id === "sftp" && <SftpSettings disabled={settingsLoading} />}
        {activePanel.id === "sftp" && <WindowConfigurationSettings disabled={settingsLoading} categories={["sftp"]} />}

        {activePanel.id === "terminal" && <>
        <SettingCard id="terminal-theme" icon={<Terminal size={15} />} title="终端主题与渲染" desc="控制内嵌 SSH 终端的配色方案、字号与光标渲染样式。更改会立即应用到已连接的终端。">
          <div className="ops-settings-terminal-themes" role="group" aria-label={t("终端主题")}>
            {TERMINAL_THEME_OPTIONS.map((option) => (
              <button key={option.id} type="button" className="ops-settings-preview" disabled={preferenceBusy(SETTINGS_KEYS.terminalTheme)} aria-pressed={settings.terminalTheme === option.id} onClick={() => void changeTerminalTheme(option.id)}>
                <PreviewTerminal title={option.name} background={option.previewBackground} foreground={option.previewForeground} selected={settings.terminalTheme === option.id} />
                <span className="ops-settings-preview-label">{t(option.description)}</span>
              </button>
            ))}
          </div>
          <div className="ops-settings-terminal-controls">
            <TerminalSettingSelect label={t("终端字体")} value={settings.terminalFontFamily} options={TERMINAL_FONT_FAMILY_OPTIONS} translate={t} disabled={preferenceBusy(SETTINGS_KEYS.terminalFontFamily)} onChange={(value) => void changePreference<TerminalFontFamily>(value, settings.setTerminalFontFamily, SETTINGS_KEYS.terminalFontFamily, settings.terminalFontFamily)} />
            <TerminalSettingSelect label={t("终端字号")} value={settings.terminalFontSize} options={TERMINAL_FONT_SIZE_OPTIONS} translate={t} disabled={preferenceBusy(SETTINGS_KEYS.terminalFontSize)} onChange={(value) => void changePreference<TerminalFontSize>(value, settings.setTerminalFontSize, SETTINGS_KEYS.terminalFontSize, settings.terminalFontSize)} />
            <TerminalSettingSelect label={t("行高")} value={settings.terminalLineHeight} options={TERMINAL_LINE_HEIGHT_OPTIONS} translate={t} disabled={preferenceBusy(SETTINGS_KEYS.terminalLineHeight)} onChange={(value) => void changePreference<TerminalLineHeight>(value, settings.setTerminalLineHeight, SETTINGS_KEYS.terminalLineHeight, settings.terminalLineHeight)} />
            <TerminalSettingSelect label={t("光标样式")} value={settings.terminalCursorStyle} options={TERMINAL_CURSOR_OPTIONS} translate={t} disabled={preferenceBusy(SETTINGS_KEYS.terminalCursorStyle)} onChange={(value) => void changePreference<TerminalCursorStyle>(value, settings.setTerminalCursorStyle, SETTINGS_KEYS.terminalCursorStyle, settings.terminalCursorStyle)} />
          </div>
        </SettingCard>

        <SettingCard id="terminal-behavior" icon={<Terminal size={15} />} title="终端交互与会话保活" desc="设置选中复制、右键操作和历史回滚缓冲区。">
          <ToggleRow label="选中文本自动复制" desc="在终端拖选文本后写入系统剪贴板。" checked={settings.terminalAutoCopy} disabled={preferenceBusy(SETTINGS_KEYS.terminalAutoCopy)} onChange={(value) => void changePreference(value, settings.setTerminalAutoCopy, SETTINGS_KEYS.terminalAutoCopy, settings.terminalAutoCopy)} />
          <div className="ops-settings-terminal-controls mt-3 border-t border-[var(--border)] pt-3">
            <TerminalSettingSelect<TerminalRightClick> label={t("鼠标右键点击行为")} value={settings.terminalRightClick} options={[{ value: "menu", label: "弹出快捷菜单" }, { value: "paste", label: "粘贴剪贴板" }]} translate={t} disabled={preferenceBusy(SETTINGS_KEYS.terminalRightClick)} onChange={(value) => void changePreference(value, settings.setTerminalRightClick, SETTINGS_KEYS.terminalRightClick, settings.terminalRightClick)} />
            <TerminalSettingSelect label={t("历史回滚缓冲区")} value={settings.terminalScrollback} options={TERMINAL_SCROLLBACK_OPTIONS.map((value) => ({ value, label: `${value.toLocaleString(settings.language)} ${t("行")}` }))} translate={t} disabled={preferenceBusy(SETTINGS_KEYS.terminalScrollback)} onChange={(value) => void changePreference(value, settings.setTerminalScrollback, SETTINGS_KEYS.terminalScrollback, settings.terminalScrollback)} />
            <TerminalSettingSelect label={t("SSH 心跳间隔")} value={settings.terminalKeepalive} options={[15, 30, 60, 0].map((value) => ({ value, label: value ? `${value} s` : "禁用保活" }))} translate={t} disabled={preferenceBusy(SETTINGS_KEYS.terminalKeepalive)} onChange={(value) => void changePreference(value, settings.setTerminalKeepalive, SETTINGS_KEYS.terminalKeepalive, settings.terminalKeepalive)} />
          </div>
          <p className="mt-2 text-xs text-[var(--text-secondary)]">{t("心跳间隔对新建或重新连接的 SSH 终端生效。")}</p>
        </SettingCard>

        <WindowConfigurationSettings disabled={settingsLoading} categories={["terminal"]} />

        </>}

        {activePanel.id === "ai" && <>
        <SettingCard id="models" icon={<Sparkles size={17} />} title="模型服务" desc="管理模型服务商、接口端点与系统托管密钥；可测试连接、获取模型并导入或导出配置。">
          <ModelServiceSettings showReturnToCopilot={returnToCopilot} onReturnToCopilot={() => void navigate("/copilot")} />
        </SettingCard>

        <SettingCard id="proxy" icon={<Network size={17} />} title="网络代理" desc="配置本机 HTTP、HTTPS 或 SOCKS5 代理地址。留空可清除保存的地址。">
          <div className="flex max-w-2xl flex-col gap-2 sm:flex-row">
          <Input value={proxyAddress} onChange={(event) => setProxyAddress(event.target.value)} onPressEnter={() => void saveProxyAddress()} placeholder={t("例如 127.0.0.1:7890 或 socks5://127.0.0.1:1080")} className="font-mono text-sm" aria-label={t("本机代理地址")} />
            <Button type="primary" loading={proxySaving} onClick={() => void saveProxyAddress()} className="sm:min-w-28">{t("保存代理地址")}</Button>
          </div>
          <p className="mt-2 text-sm leading-6 text-[var(--text-secondary)]">{t("仅接受 localhost 或回环 IP，防止把代理端口暴露给局域网。留空表示清除地址。")}</p>
          <Alert className="mt-3" type="info" showIcon message={t("启用了“借用本机代理”的服务器会在下次连接时使用此地址。")}/>
        </SettingCard>

        <SettingCard id="whitelist" icon={<ShieldCheck size={17} />} title="AI 出站地址白名单" desc="维护允许域名列表。策略启停和域名数据保存在本机配置中。">
          <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
            <div className="min-w-0"><div className="text-sm font-semibold text-[var(--text-primary)]">{t("出站地址策略")}</div><p className="mt-1 text-sm leading-6 text-[var(--text-secondary)]">{t("启用后，名单可供后续 AI 命令审批策略使用；当前命令执行引擎尚未读取此列表。")}</p></div>
            <Switch checked={outboundEnabled} disabled={settingsLoading || outboundSaving} onChange={(checked) => {
              const previous = outboundEnabled;
              setOutboundEnabled(checked);
              settings.setOutboundEnabled(checked);
              void saveOutboundSettings(outboundHosts, checked).catch(() => {
                setOutboundEnabled(previous);
                settings.setOutboundEnabled(previous);
              });
            }} aria-label={t("启用出站地址白名单")} />
          </div>
          <div className="mt-4 border-t border-[var(--border)] pt-4">
            <label className="mb-2 block text-sm font-medium text-[var(--text-primary)]">{t("自定义放行域名")}</label>
            <div className="flex max-w-2xl gap-2">
              <Input value={outboundHostDraft} onChange={(event) => setOutboundHostDraft(event.target.value)} onPressEnter={addOutboundHost} placeholder={t("例如 corp.example.com 或 https://repo.example.com")} className="font-mono text-sm" />
              <Button icon={<Plus size={15} />} onClick={addOutboundHost} aria-label={t("添加域名")} title={t("添加域名")} />
            </div>
            <div className="mt-3 flex min-h-10 flex-wrap items-center gap-2 rounded-lg border border-[var(--border)] bg-surface-950/50 p-2.5">
              {outboundHosts.length ? outboundHosts.map((host) => <AntTag key={host} closable onClose={() => {
                const next = outboundHosts.filter((item) => item !== host);
                setOutboundHosts(next);
                settings.setOutboundHosts(next);
              }} className="!m-0 !px-2 !py-1 !font-mono !text-sm">{host}</AntTag>) : <span className="px-1 text-sm text-[var(--text-secondary)]">{t("尚未添加自定义域名")}</span>}
            </div>
            <p className="mt-2 text-sm leading-6 text-[var(--text-secondary)]">{t("输入完整 URL 时只保存主机名；支持子域名匹配的意图配置，但目前尚未进入命令执行判定。")}</p>
          </div>
          <div className="mt-4 flex justify-end border-t border-[var(--border)] pt-3">
            <Button type="primary" disabled={settingsLoading} loading={outboundSaving} onClick={() => void saveOutboundSettings().catch(() => undefined)}>{t("保存白名单")}</Button>
          </div>
        </SettingCard>

        </>}

        {activePanel.id === "security" && <>
        <SettingCard id="approval-policy" icon={<ShieldCheck size={15} />} title="审批策略" desc="与安全闸门共用此策略。每次更改都需要在本机通过系统身份验证。">
          <ApprovalPolicySettings />
        </SettingCard>

        <SettingCard id="ssh-keys" icon={<KeyRound size={15} />} title="SSH 密钥" desc="系统凭据管理器中的 SSH 身份与默认认证方式。">
          <div className="overflow-hidden rounded-lg border border-[var(--border)]"><div className="grid grid-cols-[1fr_120px_90px] border-b border-[var(--border)] bg-surface-900/70 px-3 py-2 text-xs text-[var(--text-secondary)]"><span>{t("身份")}</span><span>{t("类型")}</span><span>{t("状态")}</span></div><div className="grid grid-cols-[1fr_120px_90px] px-3 py-2.5 text-sm text-[var(--text-primary)]"><span className="font-mono">{t("系统凭据 · SSH")}</span><span>{t("密码 / 私钥")}</span><span className="text-[var(--success)]">{t("已托管")}</span></div></div>
        </SettingCard>

        <SettingCard id="lock" icon={<Lock size={15} />} title="主密码 / 应用锁定" desc="保护敏感 SSH 私钥、数据库密码和模型密钥。">
          <div className="grid gap-3 md:grid-cols-2"><div className="rounded-lg border border-[var(--border)] bg-surface-900/60 p-3"><div className="font-medium text-[var(--text-primary)]">{t("空闲超时自动锁定")}</div><p className="mt-1 text-xs text-[var(--text-secondary)]">{t("鼠标键盘无操作后锁定操作台")}</p><div className="mt-3 rounded-md border border-[var(--border)] bg-surface-950 px-2.5 py-1.5 text-sm text-[var(--text-primary)]">{t("15 分钟（推荐）")}</div></div><div className="flex flex-col justify-between rounded-lg border border-[var(--border)] bg-surface-900/60 p-3"><div><div className="font-medium text-[var(--text-primary)]">{t("应用主密码")}</div><p className="mt-1 text-xs text-[var(--text-secondary)]">{t("修改后重新派生本地加密根密钥")}</p></div><StaticButton>重设主密码</StaticButton></div></div>
        </SettingCard>

        <SettingCard id="blacklist" icon={<AlertTriangle size={15} />} title="命令黑名单" desc="危险命令默认拦截，所有命中记录都会进入审计日志。">
          <div className="overflow-hidden rounded-lg border border-[var(--border)]"><div className="grid grid-cols-[1fr_1fr_80px] border-b border-[var(--border)] bg-surface-900/70 px-3 py-2 text-xs text-[var(--text-secondary)]"><span>{t("规则")}</span><span>{t("说明")}</span><span>{t("来源")}</span></div>{[["rm -rf /", "删除根目录", "内置"], ["mkfs.*", "格式化磁盘", "内置"], ["DROP DATABASE", "删除数据库", "内置"]].map(([rule, desc, source]) => <div key={rule} className="grid grid-cols-[1fr_1fr_80px] border-b border-[var(--border)] px-3 py-2 text-sm last:border-0"><span className="font-mono text-[var(--danger)]">{rule}</span><span className="text-[var(--text-secondary)]">{t(desc)}</span><span className="text-[var(--text-secondary)]">{t(source)}</span></div>)}</div>
        </SettingCard>

        <SettingCard id="audit-retention" icon={<ClipboardList size={15} />} title="审计保留" desc="定期清理过期审计行，避免长期运行后本地数据库膨胀。">
          <div className="flex max-w-xs items-center gap-2">
            <InputNumber min={0} max={3650} precision={0} suffix={t("天")} value={auditRetentionDays} onChange={setAuditRetentionDraft} disabled={preferenceBusy(SETTINGS_KEYS.auditRetentionDays)} aria-label={t("审计保留天数")} />
            <Button type="primary" disabled={preferenceBusy(SETTINGS_KEYS.auditRetentionDays) || auditRetentionDays === null || auditRetentionDays === settings.auditRetentionDays} onClick={saveAuditRetention}>{t("保存")}</Button>
          </div>
          <p className="mt-2 text-xs text-[var(--text-secondary)]">{t("填写 0 可保留全部历史。变更在下次读写审计时生效。")}</p>
        </SettingCard>

        </>}

        {activePanel.id === "data" && <>
        <SettingCard id="backup" icon={<Archive size={15} />} title="备份与还原" desc="将本地工作区导出为加密备份，便于迁移到新设备或灾难恢复。">
          <BackupSettings />
        </SettingCard>

        <SettingCard id="mobile-pairing" icon={<Smartphone size={15} />} title="手机配对" desc="配对服务只绑定所选私网网卡，120 秒后自动关闭，绝不监听公网。">
          <MobilePairingSettings />
        </SettingCard>

        <SettingCard id="device-channel" icon={<RadioIcon size={15} />} title="设备通道" desc="让配对过的手机连回这台电脑，进行审批、应急锁定、AI 对话和知识库查询。">
          <DeviceChannelSettings />
        </SettingCard>
        </>}

        {activePanel.id === "about" && <>
        <AboutSettings />
        <SettingCard id="legal" icon={<FileText size={15} />} title="法律声明与隐私保障" desc="全量数据优先驻留本地，未经授权不向外部发送敏感信息。" hideHeader>
          <LegalNotice />
        </SettingCard>

        <SettingCard id="community" icon={<Users size={15} />} title="作者 & 社区" desc="获取项目更新、问题反馈和使用帮助。" hideHeader>
          <CommunitySettings />
        </SettingCard>

        </>}
        </div>
      </div>
    </>
  );
}
function SettingCard({ id, icon, title, desc, children, hideHeader = false }: { id: SettingsSection; icon: ReactNode; title: string; desc: string; children: ReactNode; hideHeader?: boolean }) {
  const language = useSettingsStore((state) => state.language);
  const label = translateSettings(title, language);
  return (
    <section id={`setting-${id}`} className={hideHeader ? undefined : "ops-settings-card"} aria-label={label}>
      {!hideHeader && <header className="ops-settings-card-heading">
        <span aria-hidden>{icon}</span>
        <div><h2>{label}</h2><p>{translateSettings(desc, language)}</p></div>
      </header>}
      {children}
    </section>
  );
}

const WINDOW_CONFIG_META: Record<WindowConfigCategory, { title: string; description: string }> = {
  window: { title: "窗口工具栏", description: "选择右上角显示的二级菜单快捷入口，调整顶栏工具的位置和显示方式。" },
  terminal: { title: "终端工具栏", description: "终端分屏、会话打开和辅助工具栏。" },
  sftp: { title: "SFTP 工具栏", description: "文件上传、下载、新建和目录操作。" },
  sidebar: { title: "侧边栏", description: "工作区业务域入口的显示和排序。" },
};

const WINDOW_CONFIG_LABELS: Record<string, string> = {
  "sidebar-toggle": "侧栏开关",
  search: "全局搜索",
  version: "版本信息",
  "ai-lock": "AI 操作锁定",
  skin: "主题皮肤",
  "window-controls": "窗口控制",
  "split-single": "单屏",
  "split-horizontal": "左右分屏",
  "split-vertical": "上下分屏",
  "split-quad": "四分屏",
  "sync-input": "同步输入",
  "open-terminal": "打开终端",
  monitor: "主机监控",
  commands: "快捷命令",
  sftp: "SFTP 工具",
  upload: "上传",
  download: "下载",
  ai: "AI 排障",
  settings: "终端设置",
  history: "命令历史",
  snippets: "脚本片段",
  "drawer-toggle": "辅助抽屉",
  "upload-folder": "上传文件夹",
  "new-folder": "新建文件夹",
  "new-file": "新建文件",
  filter: "文件过滤",
  "domain-ops": "主机运维",
  "domain-automation": "自动化中心",
  "domain-ai": "AI 智维中枢",
  "domain-gov": "安全与治理",
  "domain-alerts": "告警通知中心",
  "domain-settings": "系统设置",
  "module-servers": "服务器资产",
  "module-terminal": "远程终端",
  "module-workbench": "主机工作台",
  "module-sftp": "SFTP 文件传输",
  "module-database": "数据库工作台",
  "module-batch": "批量执行与下发",
  "module-deploy": "CI/CD 部署发布",
  "module-copilot": "智维助理",
  "module-mcp": "MCP",
  "module-skills": "技能",
  "module-inspector": "巡检",
  "module-credentials": "服务凭据",
  "module-sensitive": "敏感库",
  "module-security": "安全闸门与审批",
  "module-audit": "审计",
  "module-alerts": "告警",
  "module-settings": "系统设置",
  "仅配置当前应用中已经存在的控件，调整会立即应用并保存到本机。": "仅配置当前应用中已经存在的控件，调整会立即应用并保存到本机。",
  "全部恢复默认": "全部恢复默认",
  "自定义": "自定义",
  "当前未显示任何控件": "当前未显示任何控件",
  "恢复默认": "恢复默认",
  "完成": "完成",
  "上移": "上移",
  "下移": "下移",
  "左侧": "左侧",
  "中间": "中间",
  "右侧": "右侧",
  "工具栏": "工具栏",
  "工具栏侧栏": "工具栏侧栏",
  "主侧栏": "主侧栏",
  "次级侧栏": "次级侧栏",
  "隐藏": "隐藏",
};

const WINDOW_CONFIG_LOCATION_LABELS: Record<WindowConfigLocation, string> = {
  left: "左侧",
  center: "中间",
  right: "右侧",
  toolbar: "工具栏",
  rail: "工具栏侧栏",
  primary: "主侧栏",
  secondary: "次级侧栏",
  hidden: "隐藏",
};

function cloneWindowConfig(config: WindowConfig): WindowConfig {
  return Object.fromEntries((Object.keys(config) as WindowConfigCategory[]).map((category) => [
    category,
    config[category].map((item) => ({ ...item })),
  ])) as WindowConfig;
}

function WindowConfigurationSettings({ disabled, categories: visibleCategories }: { disabled: boolean; categories: WindowConfigCategory[] }) {
  const language = useSettingsStore((state) => state.language);
  const config = useSettingsStore((state) => state.windowConfig);
  const setConfig = useSettingsStore((state) => state.setWindowConfig);
  const [activeCategory, setActiveCategory] = useState<WindowConfigCategory | null>(null);
  const [saving, setSaving] = useState(false);
  const [draggingItem, setDraggingItem] = useState<{ category: WindowConfigCategory; id: string } | null>(null);
  const savingRef = useRef(false);
  const t = (text: string) => translateSettings(text, language);
  const labelFor = (item: WindowConfigItem) => {
    const module = windowShortcutModule(item.id);
    return module ? translateModule(module, language).title : t(WINDOW_CONFIG_LABELS[item.id] ?? item.id);
  };
  const visibleLabelItems = config.window.filter(({ id, enabled, location }) =>
    enabled && location === "right" && supportsWindowLabel(id));
  const anyLabels = visibleLabelItems.some((item) => item.showLabel);
  const allLabels = visibleLabelItems.length > 0 && visibleLabelItems.every((item) => item.showLabel);

  async function commit(next: WindowConfig, previous: WindowConfig) {
    if (disabled || savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    setConfig(next);
    try {
      await configApi.set(SETTINGS_KEYS.windowConfig, JSON.stringify(next));
    } catch (error) {
      setConfig(previous);
      message.error(getErrorMessage(error));
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  }

  function updateItem(category: WindowConfigCategory, id: string, patch: Partial<WindowConfigItem>) {
    const previous = cloneWindowConfig(config);
    const next = cloneWindowConfig(config);
    next[category] = next[category].map((item) => item.id === id ? { ...item, ...patch } : item);
    void commit(next, previous);
  }

  function setAllWindowLabels(showLabel: boolean) {
    const next = {
      ...config,
      window: config.window.map((item) => supportsWindowLabel(item.id) ? { ...item, showLabel } : item),
    };
    void commit(next, config);
  }

  function moveItem(category: WindowConfigCategory, index: number, direction: -1 | 1) {
    const current = config[category];
    const target = index + direction;
    if (target < 0 || target >= current.length) return;
    const previous = cloneWindowConfig(config);
    const next = cloneWindowConfig(config);
    const items = next[category];
    [items[index], items[target]] = [items[target], items[index]];
    void commit(next, previous);
  }

  function reorderItem(category: WindowConfigCategory, sourceId: string, targetId: string, insertAfter: boolean) {
    if (sourceId === targetId || savingRef.current) return;
    const previous = cloneWindowConfig(config);
    const next = cloneWindowConfig(config);
    const items = next[category];
    const sourceIndex = items.findIndex((item) => item.id === sourceId);
    if (sourceIndex < 0) return;
    const [source] = items.splice(sourceIndex, 1);
    const targetIndex = items.findIndex((item) => item.id === targetId);
    if (targetIndex < 0) return;
    items.splice(targetIndex + Number(insertAfter), 0, source);
    void commit(next, previous);
  }

  function handleDrop(event: DragEvent<HTMLElement>, category: WindowConfigCategory, targetId: string) {
    event.preventDefault();
    if (draggingItem?.category !== category) return;
    const bounds = event.currentTarget.getBoundingClientRect();
    const insertAfter = category === "window"
      ? event.clientX > bounds.left + bounds.width / 2
      : event.clientY > bounds.top + bounds.height / 2;
    reorderItem(category, draggingItem.id, targetId, insertAfter);
    setDraggingItem(null);
  }

  function handleOrderKeyDown(event: KeyboardEvent<HTMLDivElement>, category: WindowConfigCategory, index: number) {
    if (event.altKey && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
      event.preventDefault();
      moveItem(category, index, event.key === "ArrowUp" ? -1 : 1);
    }
  }

  function setAllItems(category: WindowConfigCategory, enabled: boolean) {
    const previous = cloneWindowConfig(config);
    const next = cloneWindowConfig(config);
    next[category] = next[category].map((item) => {
      const defaultLocation = WINDOW_CONFIG_DEFAULTS[category].find((entry) => entry.id === item.id)?.location ?? item.location;
      return { ...item, enabled, location: enabled ? defaultLocation : "hidden" };
    });
    void commit(next, previous);
  }

  function resetWindowOrder() {
    const previous = cloneWindowConfig(config);
    const next = cloneWindowConfig(config);
    const currentById = new Map(next.window.map((item) => [item.id, item]));
    next.window = WINDOW_CONFIG_DEFAULTS.window.map((item) => ({ ...item, ...currentById.get(item.id) }));
    void commit(next, previous);
  }

  function resetCategory(category: WindowConfigCategory) {
    const previous = cloneWindowConfig(config);
    const next = cloneWindowConfig(config);
    next[category] = WINDOW_CONFIG_DEFAULTS[category].map((item) => ({ ...item }));
    void commit(next, previous);
  }

  const categories = Object.keys(WINDOW_CONFIG_META) as WindowConfigCategory[];
  return (
    <div className="ops-window-config">
      {visibleCategories.length > 1 && <div className="ops-window-config-intro">
        <span>{t("仅配置当前应用中已经存在的控件，调整会立即应用并保存到本机。")}</span>
        <Button type="text" icon={<RotateCcw size={14} />} disabled={disabled || saving} onClick={() => {
          const previous = cloneWindowConfig(config);
          const next = cloneWindowConfig(config);
          visibleCategories.forEach((category) => { next[category] = WINDOW_CONFIG_DEFAULTS[category].map((item) => ({ ...item })); });
          void commit(next, previous);
        }}>{t("恢复当前分区默认")}</Button>
      </div>}
      <div className="ops-window-config-groups">
        {categories.filter((category) => visibleCategories.includes(category)).map((category) => {
          const items = config[category];
          const enabledCount = items.filter((item) => item.enabled && item.location !== "hidden").length;
          return (
            <section key={category} className="ops-window-config-group" aria-label={t(WINDOW_CONFIG_META[category].title)}>
              <div className="ops-window-config-group-head">
                <div><h3>{t(WINDOW_CONFIG_META[category].title)}</h3><p>{t(WINDOW_CONFIG_META[category].description)}</p></div>
                <div className="ops-window-config-group-actions"><span>{enabledCount} / {items.length}</span>{category === "window" && enabledCount > 0 && <Button size="small" type="text" disabled={disabled || saving} onClick={resetWindowOrder}>{t("恢复默认顺序")}</Button>}<Button size="small" icon={<SlidersHorizontal size={13} />} disabled={disabled || saving} onClick={() => setActiveCategory(category)}>{t("自定义")}</Button></div>
              </div>
              {category === "window" ? <div className="ops-window-config-preview-wrap">
                <div className="ops-window-config-preview-help">{t("显示顺序预览，按住图标拖动即可调整顶栏顺序。")}</div>
                <div className="ops-window-config-preview" aria-label={t("窗口工具栏显示顺序")}>
                  {items.filter((item) => item.enabled && item.location !== "hidden").map((item, index) => <span
                    key={item.id}
                    className={`ops-window-config-chip ${draggingItem?.id === item.id ? "is-dragging" : ""}`}
                    draggable={!disabled && !saving}
                    onDragStart={(event) => {
                      event.dataTransfer.effectAllowed = "move";
                      event.dataTransfer.setData("text/plain", item.id);
                      setDraggingItem({ category, id: item.id });
                    }}
                    onDragOver={(event) => { if (draggingItem?.category === category) event.preventDefault(); }}
                    onDrop={(event) => handleDrop(event, category, item.id)}
                    onDragEnd={() => setDraggingItem(null)}
                    title={`#${index + 1} ${labelFor(item)} · ${t(WINDOW_CONFIG_LOCATION_LABELS[item.location])}`}
                  >
                    <GripVertical size={12} aria-hidden />
                    <span className="ops-window-config-chip-index">{index + 1}</span>
                    <span>{labelFor(item)}</span>
                    <span className="ops-window-config-chip-location">{t(WINDOW_CONFIG_LOCATION_LABELS[item.location])}</span>
                  </span>)}
                  {enabledCount === 0 && <span className="ops-window-config-empty">{t("当前未显示任何控件")}</span>}
                </div>
              </div> : <div className="ops-window-config-preview">
                {items.filter((item) => item.enabled && item.location !== "hidden").map((item) => <span key={item.id} className="ops-window-config-chip">{t(WINDOW_CONFIG_LABELS[item.id] ?? item.id)}</span>)}
                {enabledCount === 0 && <span className="ops-window-config-empty">{t("当前未显示任何控件")}</span>}
              </div>}
              {category === "window" && (
                <div className="ops-window-config-preview-wrap">
                  <div className="ops-window-config-group-head">
                    <div>
                      <h3>{t("显示按钮名称")}</h3>
                      <p>{t("选择下方按钮单独显示名称，或使用开关统一切换。")}</p>
                    </div>
                    <div className="ops-window-config-group-actions">
                      <span>{t(allLabels ? "图标和名称" : anyLabels ? "部分显示名称" : "仅图标")}</span>
                      <Switch
                        aria-label={t("显示按钮名称")}
                        checked={anyLabels}
                        disabled={disabled || saving || visibleLabelItems.length === 0}
                        onChange={setAllWindowLabels}
                      />
                      {anyLabels && <Button size="small" disabled={disabled || saving} onClick={() => setAllWindowLabels(false)}>{t("全部仅图标")}</Button>}
                    </div>
                  </div>
                  <div className="ops-window-config-preview">
                    {visibleLabelItems.map((item) => {
                      const Icon = windowShortcutModule(item.id)?.icon ?? Type;
                      return (
                        <button
                          key={item.id}
                          type="button"
                          className="ops-window-config-chip ops-window-label-chip"
                          aria-pressed={item.showLabel === true}
                          disabled={disabled || saving}
                          onClick={() => updateItem("window", item.id, { showLabel: !item.showLabel })}
                        >
                          <Icon size={13} aria-hidden />
                          {labelFor(item)}
                        </button>
                      );
                    })}
                    {visibleLabelItems.length === 0 && <span className="ops-window-config-empty">{t("当前未显示任何控件")}</span>}
                  </div>
                </div>
              )}
            </section>
          );
        })}
      </div>
      <Modal
        open={activeCategory !== null}
        title={activeCategory ? t(WINDOW_CONFIG_META[activeCategory].title) : ""}
        width={activeCategory === "window" ? 680 : 560}
        mask={{ closable: false }}
        onCancel={() => setActiveCategory(null)}
        footer={<div className="ops-window-config-modal-footer"><Button onClick={() => activeCategory && resetCategory(activeCategory)} disabled={disabled || saving} icon={<RotateCcw size={14} />}>{t("恢复默认")}</Button><Button type="primary" onClick={() => setActiveCategory(null)}>{t("完成")}</Button></div>}
        destroyOnClose
      >
        {activeCategory && <div className="ops-window-config-list">
          {config[activeCategory].map((item, index) => (
            <div key={item.id} tabIndex={0} onKeyDown={(event) => handleOrderKeyDown(event, activeCategory, index)} className={`ops-window-config-row ${supportsWindowLabel(item.id) ? "has-label-option" : ""} ${item.enabled && item.location !== "hidden" ? "is-enabled" : "is-disabled"} ${draggingItem?.id === item.id ? "is-dragging" : ""}`} draggable={!disabled && !saving} onDragStart={(event) => { event.dataTransfer.effectAllowed = "move"; event.dataTransfer.setData("text/plain", item.id); setDraggingItem({ category: activeCategory, id: item.id }); }} onDragOver={(event) => { if (draggingItem?.category === activeCategory) event.preventDefault(); }} onDrop={(event) => handleDrop(event, activeCategory, item.id)} onDragEnd={() => setDraggingItem(null)}>
              <GripVertical size={14} className="ops-window-config-grip" aria-hidden />
              <span className="ops-window-config-index">{index + 1}</span>
              <span className="ops-window-config-name" title={labelFor(item)}>{labelFor(item)}</span>
              <Select className="ops-window-config-location-select" size="small" aria-label={labelFor(item)} value={item.location} disabled={disabled || saving} options={(() => {
                const options = activeCategory === "window"
                  ? windowShortcutModule(item.id) ? ["right", "hidden"] : ["left", "center", "right", "hidden"]
                  : activeCategory === "sidebar"
                    ? ["primary", "secondary", "hidden"]
                    : [WINDOW_CONFIG_DEFAULTS[activeCategory].find((entry) => entry.id === item.id)?.location ?? item.location, "hidden"];
                return Array.from(new Set(options)).map((value) => ({ value, label: t(WINDOW_CONFIG_LOCATION_LABELS[value as WindowConfigLocation]) }));
              })()} onChange={(value: WindowConfigLocation) => updateItem(activeCategory, item.id, { location: value, enabled: value !== "hidden" })} />
              {activeCategory === "window" && supportsWindowLabel(item.id) && <Select
                className="ops-window-config-label-select"
                size="small"
                aria-label={`${labelFor(item)} ${t("名称显示方式")}`}
                value={item.showLabel === true ? "label" : "icon"}
                disabled={disabled || saving}
                options={[{ value: "icon", label: t("仅图标") }, { value: "label", label: t("图标和名称") }]}
                onChange={(value: "icon" | "label") => updateItem("window", item.id, { showLabel: value === "label" })}
                popupMatchSelectWidth={false}
                suffixIcon={<Type size={13} />}
              />}
              <Switch size="small" aria-label={labelFor(item)} checked={item.enabled && item.location !== "hidden"} disabled={disabled || saving} onChange={(checked) => updateItem(activeCategory, item.id, { enabled: checked, location: checked && item.location === "hidden" ? WINDOW_CONFIG_DEFAULTS[activeCategory].find((entry) => entry.id === item.id)?.location ?? "toolbar" : item.location })} />
              <div className="ops-window-config-reorder"><Button type="text" size="small" aria-label={t("上移")} disabled={disabled || saving || index === 0} icon={<ArrowUp size={13} />} onClick={() => moveItem(activeCategory, index, -1)} /><Button type="text" size="small" aria-label={t("下移")} disabled={disabled || saving || index === config[activeCategory].length - 1} icon={<ArrowDown size={13} />} onClick={() => moveItem(activeCategory, index, 1)} /></div>
            </div>
          ))}
        </div>}
        {activeCategory && <div className="ops-window-config-modal-actions"><Button size="small" disabled={disabled || saving} onClick={() => setAllItems(activeCategory, true)}>{t("全部开启")}</Button><Button size="small" disabled={disabled || saving} onClick={() => setAllItems(activeCategory, false)}>{t("全部关闭")}</Button></div>}
      </Modal>
    </div>
  );
}

function UiTypographySettings({ disabled }: { disabled: boolean }) {
  const settings = useSettingsStore();
  const language = settings.language;
  const t = (text: string) => translateSettings(text, language);
  const [saving, setSaving] = useState(false);

  async function save<T extends string | number>(key: string, value: T, apply: (next: T) => void, previous: T) {
    if (disabled || saving || value === previous) return;
    setSaving(true);
    apply(value);
    try {
      await configApi.set(key, String(value));
    } catch (error) {
      apply(previous);
      message.error(getErrorMessage(error));
    } finally {
      setSaving(false);
    }
  }

  const changeSize = (value: number) => {
    if (value < 12 || value > 20) return;
    void save(SETTINGS_KEYS.uiFontSize, value, settings.setUiFontSize, settings.uiFontSize);
  };

  return <div className="space-y-4">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <div><div className="text-sm font-medium text-[var(--text-primary)]">{t("界面字号")}</div><p className="mt-1 text-xs text-[var(--text-secondary)]">{t("调整应用基础文字大小，12 到 20 px。")}</p></div>
      <div className="flex items-center gap-2">
        <Button aria-label={t("减小字号")} title={t("减小字号")} icon={<Minus size={14} />} disabled={disabled || saving || settings.uiFontSize <= 12} onClick={() => changeSize(settings.uiFontSize - 1)} />
        <span className="min-w-16 text-center font-mono text-sm text-[var(--text-primary)]">{settings.uiFontSize} px</span>
        <Button aria-label={t("增大字号")} title={t("增大字号")} icon={<Plus size={14} />} disabled={disabled || saving || settings.uiFontSize >= 20} onClick={() => changeSize(settings.uiFontSize + 1)} />
      </div>
    </div>
    <div className="ops-settings-options" role="group" aria-label={t("字号预设")}>
      {[12, 14, 18, 20].map((size) => <StaticButton key={size} active={settings.uiFontSize === size} disabled={disabled || saving} onClick={() => changeSize(size)}>{size} px</StaticButton>)}
      <Button type="text" icon={<RefreshCw size={14} />} disabled={disabled || saving || settings.uiFontSize === 14} onClick={() => changeSize(14)}>{t("恢复默认字号")}</Button>
    </div>
    <div className="flex flex-wrap items-center justify-between gap-3 border-t border-[var(--border)] pt-3">
      <div><div className="text-sm font-medium text-[var(--text-primary)]">{t("界面字体")}</div><p className="mt-1 text-xs text-[var(--text-secondary)]">{t("选择应用界面的字体族。")}</p></div>
      <Select className="w-full max-w-xs" aria-label={t("界面字体")} value={settings.uiFontFamily} disabled={disabled || saving} options={[
        { value: "system", label: t("系统默认") },
        { value: "rounded", label: t("圆润字体") },
        { value: "inter", label: "Inter" },
      ]} onChange={(value: UiFontFamily) => void save(SETTINGS_KEYS.uiFontFamily, value, settings.setUiFontFamily, settings.uiFontFamily)} />
    </div>
    <div className="rounded-md border border-[var(--border)] bg-surface-950/50 px-3 py-2 text-[var(--text-secondary)]" style={{ fontSize: settings.uiFontSize }}>
      {t("OpsPub 界面文字预览")}
    </div>
  </div>;
}

function SftpSettings({ disabled }: { disabled: boolean }) {
  const settings = useSettingsStore();
  const language = settings.language;
  const copy = (zh: string, en: string) => language === "en-US" ? en : zh;
  const [saving, setSaving] = useState(false);
  const busy = disabled || saving;

  async function persist<T extends string | number | boolean>(key: string, value: T, apply: (next: T) => void, previous: T) {
    if (busy || value === previous) return;
    setSaving(true);
    apply(value);
    try {
      await configApi.set(key, String(value));
    } catch (error) {
      apply(previous);
      message.error(getErrorMessage(error));
    } finally {
      setSaving(false);
    }
  }

  async function chooseDownloadDir() {
    try {
      const selected = await openFileDialog({ directory: true, multiple: false, title: copy("选择默认下载目录", "Choose default download folder"), defaultPath: settings.sftpDownloadDir || undefined });
      if (typeof selected !== "string" || !selected || busy) return;
      setSaving(true);
      const previous = settings.sftpDownloadDir;
      settings.setSftpDownloadDir(selected);
      try {
        await configApi.set(SETTINGS_KEYS.sftpDownloadDir, selected);
        message.success(copy("默认下载目录已保存", "Default download folder saved"));
      } catch (error) {
        settings.setSftpDownloadDir(previous);
        message.error(getErrorMessage(error));
      } finally {
        setSaving(false);
      }
    } catch (error) {
      message.error(getErrorMessage(error));
    }
  }

  return <>
    <SettingCard id="sftp-transfer" icon={<FolderOpen size={16} />} title="SFTP 传输" desc="设置默认下载目录、并发数和传输浮窗。">
    <div className="space-y-4">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <div className="min-w-0"><div className="text-sm font-medium text-[var(--text-primary)]">{copy("默认本地下载目录", "Default download folder")}</div><p className="mt-1 text-xs text-[var(--text-secondary)]">{copy("后台下载和拖拽下载的初始保存位置，下载时仍可选择其他目录。", "Initial destination for background and drag downloads. You can still choose another folder per download.")}</p></div>
      <div className="flex min-w-0 max-w-full flex-wrap items-center gap-2">
        <span className="min-w-0 max-w-full break-all font-mono text-xs text-[var(--text-secondary)]" title={settings.sftpDownloadDir}>{settings.sftpDownloadDir || copy("系统默认下载目录", "System Downloads folder")}</span>
        <Button disabled={busy} onClick={() => void chooseDownloadDir()}>{copy("选择目录", "Choose folder")}</Button>
        <Button icon={<FolderOpen size={14} />} disabled={busy} onClick={() => void sftpApi.openDownloadFolder().catch((error) => message.error(getErrorMessage(error)))}>{copy("打开目录", "Open folder")}</Button>
        <Button disabled={busy || !settings.sftpDownloadDir} onClick={() => void persist(SETTINGS_KEYS.sftpDownloadDir, "", settings.setSftpDownloadDir, settings.sftpDownloadDir)}>{copy("使用系统默认", "Use system default")}</Button>
      </div>
    </div>
    <div className="flex flex-wrap items-center justify-between gap-3 border-t border-[var(--border)] pt-3">
      <div><div className="text-sm font-medium text-[var(--text-primary)]">{copy("最大并发传输", "Maximum concurrent transfers")}</div><p className="mt-1 text-xs text-[var(--text-secondary)]">{copy("同时运行的上传或下载任务数。", "Number of upload or download tasks running at once.")}</p></div>
      <div className="ops-settings-options" role="group" aria-label={copy("最大并发传输", "Maximum concurrent transfers")}>
        {[2, 4, 6, 8].map((value) => <StaticButton key={value} active={settings.sftpMaxConcurrency === value} disabled={busy} onClick={() => void persist(SETTINGS_KEYS.sftpMaxConcurrency, value, settings.setSftpMaxConcurrency, settings.sftpMaxConcurrency)}>{value}</StaticButton>)}
      </div>
    </div>
    <div className="border-t border-[var(--border)] pt-3">
      <ToggleRow label="传输完成后自动收起浮窗" desc="所有任务完成后将进度面板收起为悬浮按钮" checked={settings.sftpAutoCollapse} disabled={busy} onChange={(value) => void persist(SETTINGS_KEYS.sftpAutoCollapse, value, settings.setSftpAutoCollapse, settings.sftpAutoCollapse)} />
    </div>
    </div>
    </SettingCard>
    <SettingCard id="sftp-drag" icon={<Upload size={16} />} title="拖拽与目录传输" desc="控制拖拽上传文件夹时是否递归传输。">
      <ToggleRow label="支持文件夹递归拖拽上传" desc="允许将本地文件夹拖入 SFTP 窗口并递归上传内容" checked={settings.sftpDragRecursive} disabled={busy} onChange={(value) => void persist(SETTINGS_KEYS.sftpDragRecursive, value, settings.setSftpDragRecursive, settings.sftpDragRecursive)} />
      <div className="mt-3 flex flex-wrap items-center justify-between gap-3 border-t border-[var(--border)] pt-3">
        <div className="text-sm font-medium text-[var(--text-primary)]">{copy("同名文件冲突策略", "File conflict strategy")}</div>
        <div className="ops-settings-options" role="group" aria-label={copy("同名文件冲突策略", "File conflict strategy")}>
          {([
            ["ask", copy("每次询问", "Ask every time")],
            ["overwrite", copy("覆盖", "Replace")],
            ["rename", copy("重命名", "Rename")],
            ["skip", copy("跳过", "Skip")],
          ] as const).map(([policy, label]) => (
            <StaticButton key={policy} active={settings.sftpConflictPolicy === policy} disabled={busy}
              onClick={() => void persist(SETTINGS_KEYS.sftpConflictPolicy, policy, settings.setSftpConflictPolicy, settings.sftpConflictPolicy)}>
              {label}
            </StaticButton>
          ))}
        </div>
      </div>
    </SettingCard>
    <SettingCard id="sftp-files" icon={<ShieldCheck size={16} />} title="文件显示" desc="设置远程文件列表的默认显示范围。">
      <ToggleRow label="默认显示隐藏文件" desc="在远程文件列表中显示 .ssh、.env 等点文件" checked={settings.sftpShowHidden} disabled={busy} onChange={(value) => void persist(SETTINGS_KEYS.sftpShowHidden, value, settings.setSftpShowHidden, settings.sftpShowHidden)} />
    </SettingCard>
  </>;
}
interface ModelDraft {
  id?: string;
  name: string;
  presetKey: string | null;
  protocol: ModelProtocol;
  baseUrl: string;
  model: string;
  extra: Record<string, string>;
  apiKey: string;
}

const EMPTY_MODEL_DRAFT: ModelDraft = {
  name: "", presetKey: null, protocol: "openai_compatible", baseUrl: "", model: "", extra: {}, apiKey: "",
};

function ModelServiceSettings({ showReturnToCopilot, onReturnToCopilot }: { showReturnToCopilot: boolean; onReturnToCopilot: () => void }) {
  const language = useSettingsStore((state) => state.language);
  const t = (text: string) => translateSettings(text, language);
  const [profiles, setProfiles] = useState<ModelProfile[]>([]);
  const [vendors, setVendors] = useState<ModelVendor[]>([]);
  const [presets, setPresets] = useState<ModelPreset[]>([]);
  const [loading, setLoading] = useState(true);
  const [modalOpen, setModalOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [draft, setDraft] = useState<ModelDraft>(EMPTY_MODEL_DRAFT);
  const [modelOptions, setModelOptions] = useState<string[]>([]);
  const [importOpen, setImportOpen] = useState(false);
  const [importText, setImportText] = useState("");
  const [importing, setImporting] = useState(false);
  const [currentModelId, setCurrentModelId] = useState(() => localStorage.getItem("ops_copilot_model_profile"));
  const [modelLimits, setModelLimits] = useState<{ contextWindow: number | null; maxOutput: number | null } | null>(null);

  async function loadData() {
    setLoading(true);
    try {
      const [profileRows, vendorRows] = await Promise.all([modelServiceApi.listProfiles(), modelServiceApi.listVendors()]);
      const presetRows = await Promise.all(vendorRows.flatMap((vendor) => vendor.presetKeys).map((key) => modelServiceApi.getPreset(key)));
      setProfiles(profileRows);
      setVendors(vendorRows);
      setPresets(presetRows.filter((preset): preset is ModelPreset => preset !== null));
    } catch (error) {
      message.error(getErrorMessage(error));
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => { void loadData(); }, []);

  function openNew() {
    setDraft({ ...EMPTY_MODEL_DRAFT });
    setModelOptions([]);
    setModelLimits(null);
    setModalOpen(true);
  }

  function openEdit(profile: ModelProfile) {
    setDraft({ id: profile.id, name: profile.name, presetKey: profile.presetKey, protocol: profile.protocol, baseUrl: profile.baseUrl, model: profile.model, extra: profile.extra, apiKey: "" });
    const preset = presets.find((item) => item.key === profile.presetKey);
    setModelOptions(preset?.models.map((model) => model.value) ?? []);
    const selectedModel = preset?.models.find((model) => model.value === profile.model);
    setModelLimits(selectedModel ? { contextWindow: selectedModel.contextWindow, maxOutput: selectedModel.maxOutput } : null);
    setModalOpen(true);
  }

  function choosePreset(key: string | null) {
    const preset = presets.find((item) => item.key === key);
    if (!preset) {
      setDraft((current) => ({ ...current, presetKey: null, protocol: "openai_compatible" }));
      setModelOptions([]);
      setModelLimits(null);
      return;
    }
    setDraft((current) => ({
      ...current,
      name: current.name || preset.label,
      presetKey: preset.key,
      protocol: preset.protocol,
      baseUrl: preset.baseUrl ?? current.baseUrl,
      model: preset.model || current.model,
      extra: { ...Object.fromEntries(preset.defaultExtra), ...current.extra },
    }));
    setModelOptions(preset.models.map((model) => model.value));
    const selectedModel = preset.models.find((model) => model.value === (preset.model || draft.model));
    setModelLimits(selectedModel ? { contextWindow: selectedModel.contextWindow, maxOutput: selectedModel.maxOutput } : null);
  }

  function changeModel(value: string) {
    setDraft((current) => ({ ...current, model: value }));
    const selectedModel = presets.find((preset) => preset.key === draft.presetKey)?.models.find((model) => model.value === value);
    setModelLimits(selectedModel ? { contextWindow: selectedModel.contextWindow, maxOutput: selectedModel.maxOutput } : null);
  }

  function toInput(value = draft): ModelProfileInput {
    return { id: value.id, name: value.name.trim(), presetKey: value.presetKey, protocol: value.protocol, baseUrl: value.baseUrl.trim(), model: value.model.trim(), extra: value.extra, apiKey: value.apiKey, enabled: true };
  }

  async function save() {
    if (!draft.name.trim()) { message.warning(t("请填写配置名称")); return; }
    if (!draft.model.trim()) { message.warning(t("请填写模型名称")); return; }
    if (!draft.baseUrl.trim() && !draft.presetKey) { message.warning(t("请填写接口地址")); return; }
    setSaving(true);
    try {
      await modelServiceApi.saveProfile(toInput());
      message.success(t("模型服务配置已保存"));
      setModalOpen(false);
      await loadData();
    } catch (error) {
      message.error(getErrorMessage(error));
    } finally {
      setSaving(false);
    }
  }

  async function verify() {
    setTesting(true);
    try {
      const outcome = await modelServiceApi.verify(toInput());
      if (outcome.ok && outcome.result) {
        const returnedModels = outcome.result.models;
        setModelOptions(returnedModels);
        setModelLimits(outcome.result.limits ? { contextWindow: outcome.result.limits.contextWindow, maxOutput: outcome.result.limits.maxOutput } : null);
        if (outcome.result.models.length > 0 && !returnedModels.includes(draft.model)) {
          setDraft((current) => ({ ...current, model: returnedModels[0] }));
        }
        message.success(`${t("连接成功 · ")}${outcome.result.latencyMs}${t(" ms，已获取 ")}${returnedModels.length}${t(" 个模型")}`);
        if (outcome.result.dropped > 0) message.info(`${t("已过滤 ")}${outcome.result.dropped}${t(" 个非对话模型")}`);
        if (!outcome.result.modelInList) message.warning(t("当前模型不在服务商返回的清单中，请确认模型名称"));
        return;
      }
      const error = outcome.error;
      if (!error) { message.error(t("模型服务验证失败")); return; }
      switch (error.code) {
        case "not_found":
          if (error.suggested_url) {
            Modal.confirm({ title: t("接口地址不存在"), content: `${t("可尝试服务商建议的地址：")}${error.suggested_url}`, okText: t("应用建议地址"), cancelText: t("稍后处理"), onOk: () => setDraft((current) => ({ ...current, baseUrl: error.suggested_url ?? current.baseUrl })) });
          } else message.error(`${t("接口地址不存在")}: ${error.requested_url}`);
          break;
        case "model_not_found":
          setModelOptions(error.available);
          message.warning(t("当前模型名称无效，已载入服务端可用模型"));
          break;
        case "missing_extra_field":
          message.error(`${t("请填写服务商要求的字段：")}${error.key}`);
          break;
        case "unreachable":
          message.error(error.proxy_hint ? t("无法连接到服务商；该站点可能需要配置网络代理") : t("无法连接到模型服务，请检查地址和网络后重试"));
          break;
        case "auth_failed":
          message.error(`${t("密钥验证失败：")}${error.detail}`);
          break;
        case "protocol_mismatch":
          message.error(`${t("该密钥要求 ")}${error.expect}${t(" 协议，请选择匹配的服务商预置")}`);
          break;
        default:
          message.error(t("模型服务返回了无法识别的响应，请检查配置"));
      }
    } catch (error) {
      message.error(getErrorMessage(error));
    } finally {
      setTesting(false);
    }
  }

  async function remove(profile: ModelProfile) {
    Modal.confirm({ title: t("删除模型服务配置"), content: `${t("确定删除“")}${profile.name}${t("”及其系统托管密钥吗？")}`, okText: t("删除"), okButtonProps: { danger: true }, cancelText: t("取消"), onOk: async () => {
      try {
        await modelServiceApi.deleteProfile(profile.id);
        if (currentModelId === profile.id) {
          localStorage.removeItem("ops_copilot_model_profile");
          setCurrentModelId(null);
        }
        message.success(t("配置已删除"));
        await loadData();
      }
      catch (error) { message.error(getErrorMessage(error)); }
    } });
  }

  function setDefaultModel(profile: ModelProfile) {
    localStorage.setItem("ops_copilot_model_profile", profile.id);
    setCurrentModelId(profile.id);
    message.success(`${t("已设为 AI 助手默认模型：")}${profile.name}`);
  }

  async function exportProfile(profile: ModelProfile) {
    try {
      const text = await modelServiceApi.exportProfile(profile.id);
      Modal.confirm({
        title: t("复制 ai.profile 配置"),
        content: profile.hasApiKey
          ? t("导出内容包含明文 API 密钥，仅复制到剪贴板，不会写入本地文件。请确认剪贴板使用完后及时清理。")
          : t("该配置未托管 API 密钥，将复制不含密钥的 ai.profile 配置。"),
        okText: t("复制配置"),
        cancelText: t("取消"),
        onOk: async () => {
          await navigator.clipboard.writeText(text);
          message.success(t("ai.profile 已复制到剪贴板"));
        },
      });
    } catch (error) {
      message.error(getErrorMessage(error));
    }
  }

  async function importProfiles() {
    setImporting(true);
    try {
      const imported = await modelServiceApi.importProfiles(importText);
      message.success(`${t("已导入 ")}${imported.profiles.length}${t(" 条模型服务配置")}${imported.skipped > 0 ? `${t("，跳过 ")}${imported.skipped}${t(" 条不兼容配置")}` : ""}`);
      setImportOpen(false);
      setImportText("");
      await loadData();
    } catch (error) {
      message.error(getErrorMessage(error));
    } finally {
      setImporting(false);
    }
  }

  const groupedPresetOptions = vendors.map((vendor) => ({
    label: vendor.groupLabel,
    options: presets.filter((preset) => preset.vendorId === vendor.id).map((preset) => ({ label: `${vendor.label} · ${preset.label}`, value: preset.key })),
  })).filter((group) => group.options.length > 0);
  const requiredExtraMissing = presets.find((preset) => preset.key === draft.presetKey)?.extraFields
    .some((field) => field.required && !(draft.extra[field.key] ?? "").trim()) ?? false;

  return <div className="space-y-3">
    {showReturnToCopilot && <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-indigo-500/25 bg-indigo-500/10 px-3 py-2.5">
      <div className="min-w-0"><div className="text-sm font-semibold text-[var(--accent)]">{t("AI 助手模型配置")}</div><p className="m-0 mt-0.5 text-xs leading-relaxed text-[var(--text-secondary)]">{t("配置完成后返回 AI 助手即可直接使用本次选择的模型。")}</p></div>
      <Button size="small" type="primary" ghost icon={<ArrowLeft size={13} />} onClick={onReturnToCopilot}>{t("返回 AI 助手")}</Button>
    </div>}
    <div className="flex flex-wrap items-center justify-between gap-3">
      <div className="text-base text-[var(--text-secondary)]">{language === "en-US" ? `${profiles.length} profiles · API keys are stored in the system credential manager` : `${profiles.length} 条配置 · API 密钥由系统凭据管理器托管`}</div>
      <div className="flex gap-2"><Button size="middle" onClick={() => setImportOpen(true)}>{t("粘贴导入")}</Button><Button size="middle" type="primary" onClick={openNew}>{t("新增模型服务")}</Button></div>
    </div>
    {loading ? <div className="rounded-lg border border-[var(--border)] px-3 py-6 text-center text-sm text-[var(--text-secondary)]">{t("正在读取模型服务配置...")}</div> : profiles.length === 0 ? <div className="rounded-lg border border-dashed border-[var(--border)] px-3 py-7 text-center"><div className="text-sm font-medium text-[var(--text-primary)]">{t("尚未配置模型服务")}</div><p className="mt-1 text-xs text-[var(--text-secondary)]">{t("添加后可在此管理、验证和导出模型配置。")}</p></div> : <div className="divide-y divide-[var(--border)] overflow-hidden rounded-lg border border-[var(--border)]">
      {profiles.map((profile) => <div key={profile.id} className="flex flex-wrap items-center justify-between gap-3 bg-surface-950/50 px-4 py-3.5">
        <div className="min-w-[220px] flex-1"><div className="flex flex-wrap items-center gap-2"><strong className="text-base font-semibold text-[var(--text-primary)]">{profile.name}</strong><span className="rounded border border-[var(--border)] px-2 py-1 text-sm text-[var(--text-secondary)]">{profile.protocol === "anthropic" ? "Anthropic" : t("OpenAI 兼容")}</span>{profile.hasApiKey ? <span className="text-sm text-[var(--success)]">{t("密钥已托管")}</span> : <span className="text-sm text-[var(--warning)]">{t("未配置密钥")}</span>}{currentModelId === profile.id && <span className="rounded border border-[var(--nav-active-border)] bg-[var(--nav-active-bg)] px-2 py-1 text-sm text-[var(--nav-active-text)]">{t("AI 默认")}</span>}</div><div className="mt-1.5 truncate font-mono text-sm text-[var(--text-secondary)]">{profile.model || t("未选择模型")} · {profile.baseUrl || t("使用预置端点")}</div></div>
        <div className="flex flex-wrap items-center gap-1"><Button type="text" size="middle" disabled={currentModelId === profile.id} onClick={() => setDefaultModel(profile)}>{currentModelId === profile.id ? t("当前默认") : t("设为默认")}</Button><Button type="text" size="middle" icon={<Copy size={15} />} onClick={() => void exportProfile(profile)}>{t("导出")}</Button><Button type="text" size="middle" onClick={() => openEdit(profile)}>{t("编辑")}</Button><Button type="text" size="middle" danger onClick={() => void remove(profile)}>{t("删除")}</Button></div>
      </div>)}
    </div>}

    <Modal title={<span className="text-sm font-bold">{t(draft.id ? "编辑模型服务" : "新增模型服务")}</span>} open={modalOpen} width={576} centered maskClosable={false} onCancel={() => setModalOpen(false)} confirmLoading={saving} styles={{ mask: { backgroundColor: "rgba(0,0,0,.8)", backdropFilter: "blur(3px)" }, container: { maxWidth: "calc(100vw - 32px)", padding: 0, overflow: "hidden", border: "1px solid var(--border)", background: "var(--bg-secondary)" }, header: { margin: 0, padding: "14px 20px", borderBottom: "1px solid var(--border)", background: "var(--bg-secondary)" }, body: { padding: 0 }, footer: { margin: 0, padding: "14px 20px", borderTop: "1px solid var(--border)", background: "var(--bg-primary)" } }} footer={<div className="flex items-center justify-between gap-3"><Button icon={<Plug size={14} />} loading={testing} disabled={requiredExtraMissing} onClick={() => void verify()}>{t("测试连接")}</Button><div className="flex items-center gap-2.5"><Button onClick={() => setModalOpen(false)}>{t("取消")}</Button><Button type="primary" loading={saving} onClick={() => void save()}>{t("确定")}</Button></div></div>}>
      <div className="max-h-[75vh] space-y-4 overflow-y-auto p-5 custom-scrollbar">
        <ModelField label="名称" required>
          <Input value={draft.name} placeholder={t("如：个人 Anthropic、公司 DeepSeek")} onChange={(event) => setDraft((current) => ({ ...current, name: event.target.value }))} />
        </ModelField>

        <ModelField label="服务商" required hint="选择服务商通信协议与官方预设">
          <Select allowClear showSearch optionFilterProp="label" className="w-full" value={draft.presetKey ?? undefined} options={groupedPresetOptions} placeholder={t("选择服务商，或留空使用自定义端点")} onChange={(key: string | undefined) => choosePreset(key ?? null)} />
        </ModelField>
        {draft.presetKey && (() => {
          const selected = presets.find((preset) => preset.key === draft.presetKey);
          return selected ? <div className="-mt-2 rounded-md border border-[var(--border)] bg-surface-950/60 px-3 py-2 text-sm text-[var(--text-secondary)]">{selected.isLocal ? t("本地服务：请先启动模型服务。") : selected.applyUrl ? <a className="text-[var(--nav-active-text)] hover:text-[var(--nav-active-text)]" href={selected.applyUrl} target="_blank" rel="noreferrer">{t("前往服务商申请密钥")}</a> : t("官方服务端点")}{selected.verifiedAt ? ` · ${t("预置核实于")}${selected.verifiedAt}` : t(" · 预置尚未实际核实")}</div> : null;
        })()}

        <ModelField label="API 接口地址 (Base URL)">
          <Input className="font-mono" value={draft.baseUrl} placeholder={t("保留服务商要求的完整版本路径，不会自动补 /v1")} onChange={(event) => setDraft((current) => ({ ...current, baseUrl: event.target.value }))} />
        </ModelField>

        <ModelField label="API 密钥" hint="密钥只保存在系统凭据管理器">
          <Input.Password className="font-mono" value={draft.apiKey} placeholder={t(draft.id ? "留空以保留已托管密钥" : "本地无鉴权服务可留空")} onChange={(event) => setDraft((current) => ({ ...current, apiKey: event.target.value }))} autoComplete="new-password" />
        </ModelField>

        <ModelField label="模型" required>
          <div className="flex items-center gap-2">
            <AutoComplete allowClear className="min-w-0 flex-1 font-mono" value={draft.model} options={modelOptions.map((model) => ({ label: model, value: model }))} filterOption={(input, option) => String(option?.value ?? "").toLowerCase().includes(input.toLowerCase())} placeholder={t("例如 claude-opus-5-5 或 deepseek-reasoner")} onChange={changeModel} onSelect={(model: string) => changeModel(model)} />
            <Button className="shrink-0" loading={testing} disabled={requiredExtraMissing} onClick={() => void verify()} icon={<RefreshCw size={14} />}>{t("获取")}</Button>
          </div>
          <p className="m-0 mt-1.5 text-sm leading-relaxed text-[var(--text-secondary)]">{modelOptions.length > 0 ? t("模型已加载，可从建议列表选择，也可手动输入其他模型名。") : t("下拉列表是服务商返回的可用模型；也可以直接输入自定义模型名。")}</p>
        </ModelField>

        <ModelField label="上下文窗口 / 单次输出上限 (tokens)" hint="模型列表接口返回的能力信息；未知时不会主动限制上下文。">
          <div className="grid grid-cols-2 gap-3">
            <LimitField label="窗口" value={modelLimits?.contextWindow} />
            <LimitField label="输出" value={modelLimits?.maxOutput} />
          </div>
        </ModelField>

        {draft.presetKey && presets.find((preset) => preset.key === draft.presetKey)?.extraFields.map((field) => (
          <ModelField key={field.key} label={field.label} required={field.required}>
            <Input value={draft.extra[field.key] ?? ""} placeholder={field.placeholder ?? ""} onChange={(event) => setDraft((current) => ({ ...current, extra: { ...current.extra, [field.key]: event.target.value } }))} />
          </ModelField>
        ))}

        {modelOptions.length > 0 && <p className="m-0 text-sm text-[var(--text-secondary)]">{t("已获取 ")}{modelOptions.length}{t(" 个可用模型。验证只请求模型列表，不会发起生成请求。")}</p>}
      </div>
    </Modal>

    <Modal title={t("粘贴 ai.profile 配置")} open={importOpen} width={560} centered maskClosable={false} onCancel={() => setImportOpen(false)} onOk={() => void importProfiles()} confirmLoading={importing} okText={t("导入并托管密钥")} cancelText={t("取消")}>
      <p className="mb-2 text-xs text-[var(--text-secondary)]">{t("支持单条 `ai.profile` 和 `ai.profile.bundle`。导入密钥后只保存到系统凭据管理器，不会写入配置文本。")}</p>
      <Input.TextArea rows={10} value={importText} onChange={(event) => setImportText(event.target.value)} placeholder={t("粘贴模型服务 JSON 配置")} />
    </Modal>
  </div>;
}

function ModelField({ label, required = false, hint, children }: { label: string; required?: boolean; hint?: string; children: ReactNode }) {
  return <label className="block space-y-1.5"><span className="flex items-center gap-1 text-sm text-[var(--text-primary)]"><span>{required && <span className="mr-1 text-[var(--danger)]">*</span>}{label}</span>{hint && <span title={hint} className="inline-flex cursor-help"><CircleHelp size={13} className="text-[var(--text-secondary)]" /></span>}</span>{children}</label>;
}

function LimitField({ label, value }: { label: string; value: number | null | undefined }) {
  return <div className="flex items-center overflow-hidden rounded-lg border border-[var(--border)] bg-surface-950/70"><span className="shrink-0 border-r border-[var(--border)] bg-surface-900 px-2.5 py-2 text-sm text-[var(--text-secondary)]">{label}</span><span className="min-w-0 flex-1 px-2.5 py-2 text-sm font-mono text-[var(--text-primary)]">{value == null ? "未知" : value.toLocaleString()}</span></div>;
}

function StaticButton({ active, children, disabled = false, onClick }: { active?: boolean; children: ReactNode; disabled?: boolean; onClick?: () => void }) {
  const language = useSettingsStore((state) => state.language);
  const label = typeof children === "string" ? translateSettings(children, language) : children;
  return <Button size="small" className="ops-settings-choice" aria-pressed={active} disabled={disabled || !onClick} onClick={onClick}>{label}</Button>;
}

function ToggleRow({ label, desc, checked, onChange, disabled = false, loading = false }: { label: string; desc: string; checked: boolean; onChange: (value: boolean) => void; disabled?: boolean; loading?: boolean }) {
  const language = useSettingsStore((state) => state.language);
  const name = translateSettings(label, language);
  return <div className={`flex flex-wrap items-center gap-3 ${disabled ? "opacity-50" : ""}`}><span className="w-32 shrink-0 text-xs text-[var(--text-primary)]">{name}</span><Switch aria-label={name} size="small" checked={checked} loading={loading} disabled={disabled} onChange={onChange} /><span className="text-xs text-[var(--text-secondary)]">{translateSettings(desc, language)}</span></div>;
}

function TerminalSettingSelect<T extends string | number>({ label, value, options, translate, disabled, onChange }: { label: string; value: T; options: Array<{ value: T; label: string }>; translate: (text: string) => string; disabled: boolean; onChange: (value: T) => void }) {
  return <label className="block min-w-0"><span className="mb-1.5 block text-xs font-medium text-[var(--text-secondary)]">{label}</span><Select aria-label={label} className="w-full" value={value} options={options.map((option) => ({ ...option, label: translate(option.label) }))} disabled={disabled} onChange={onChange} /></label>;
}

function PreviewTerminal({ title, background, foreground, selected }: { title: string; background: string; foreground: string; selected?: boolean }) {
  // 预览保留终端配色本身，不能被应用的亮色主题覆盖。
  return <div className="rounded-md p-2.5 font-mono text-xs leading-relaxed" style={{ background, color: foreground }}><div className="mb-1 font-semibold">{title}</div><div aria-hidden>$ <span className={selected ? "motion-safe:animate-pulse" : ""}>█</span></div></div>;
}

const QQ_GROUP_ID = "1044578293";
const WECHAT_GROUP_DOC_URL = "https://docs.qq.com/doc/DVmprbU5BamV4aUZh";

/** 官方品牌矢量图标（路径取自项目已安装的 @ant-design/icons，内联渲染避免 CSS layer 影响） */
function QqBrandIcon({ size = 22 }: { size?: number }) {
  return (
    <svg viewBox="64 64 896 896" width={size} height={size} fill="currentColor" aria-hidden="true">
      <path d="M824.8 613.2c-16-51.4-34.4-94.6-62.7-165.3C766.5 262.2 689.3 112 511.5 112 331.7 112 256.2 265.2 261 447.9c-28.4 70.8-46.7 113.7-62.7 165.3-34 109.5-23 154.8-14.6 155.8 18 2.2 70.1-82.4 70.1-82.4 0 49 25.2 112.9 79.8 159-26.4 8.1-85.7 29.9-71.6 53.8 11.4 19.3 196.2 12.3 249.5 6.3 53.3 6 238.1 13 249.5-6.3 14.1-23.8-45.3-45.7-71.6-53.8 54.6-46.2 79.8-110.1 79.8-159 0 0 52.1 84.6 70.1 82.4 8.5-1.1 19.5-46.4-14.5-155.8z" />
    </svg>
  );
}

function WechatBrandIcon({ size = 22 }: { size?: number }) {
  return (
    <svg viewBox="64 64 896 896" width={size} height={size} fill="currentColor" aria-hidden="true">
      <path d="M690.1 377.4c5.9 0 11.8.2 17.6.5-24.4-128.7-158.3-227.1-319.9-227.1C209 150.8 64 271.4 64 420.2c0 81.1 43.6 154.2 111.9 203.6a21.5 21.5 0 019.1 17.6c0 2.4-.5 4.6-1.1 6.9-5.5 20.3-14.2 52.8-14.6 54.3-.7 2.6-1.7 5.2-1.7 7.9 0 5.9 4.8 10.8 10.8 10.8 2.3 0 4.2-.9 6.2-2l70.9-40.9c5.3-3.1 11-5 17.2-5 3.2 0 6.4.5 9.5 1.4 33.1 9.5 68.8 14.8 105.7 14.8 6 0 11.9-.1 17.8-.4-7.1-21-10.9-43.1-10.9-66 0-135.8 132.2-245.8 295.3-245.8zm-194.3-86.5c23.8 0 43.2 19.3 43.2 43.1s-19.3 43.1-43.2 43.1c-23.8 0-43.2-19.3-43.2-43.1s19.4-43.1 43.2-43.1zm-215.9 86.2c-23.8 0-43.2-19.3-43.2-43.1s19.3-43.1 43.2-43.1 43.2 19.3 43.2 43.1-19.4 43.1-43.2 43.1zm586.8 415.6c56.9-41.2 93.2-102 93.2-169.7 0-124-120.8-224.5-269.9-224.5-149 0-269.9 100.5-269.9 224.5S540.9 847.5 690 847.5c30.8 0 60.6-4.4 88.1-12.3 2.6-.8 5.2-1.2 7.9-1.2 5.2 0 9.9 1.6 14.3 4.1l59.1 34c1.7 1 3.3 1.7 5.2 1.7a9 9 0 006.4-2.6 9 9 0 002.6-6.4c0-2.2-.9-4.4-1.4-6.6-.3-1.2-7.6-28.3-12.2-45.3-.5-1.9-.9-3.8-.9-5.7.1-5.9 3.1-11.2 7.6-14.5zM600.2 587.2c-19.9 0-36-16.1-36-35.9 0-19.8 16.1-35.9 36-35.9s36 16.1 36 35.9c0 19.8-16.2 35.9-36 35.9zm179.9 0c-19.9 0-36-16.1-36-35.9 0-19.8 16.1-35.9 36-35.9s36 16.1 36 35.9a36.08 36.08 0 01-36 35.9z" />
    </svg>
  );
}

function CommunitySettings() {
  const language = useSettingsStore((state) => state.language);
  const copy = (zh: string, en: string) => language === "en-US" ? en : zh;
  const [qqQrOpen, setQqQrOpen] = useState(false);

  async function copyValue(value: string, label: string) {
    try {
      await navigator.clipboard.writeText(value);
      message.success(copy(`${label}已复制`, `${label} copied`));
    } catch {
      message.error(copy("复制失败，请检查剪贴板权限", "Copy failed. Check clipboard permissions."));
    }
  }

  async function openExternal(event: MouseEvent<HTMLAnchorElement>) {
    // 浏览器保留原生链接行为；桌面端交给系统浏览器，避免替换当前工作区。
    if (!isTauri()) return;
    event.preventDefault();
    try {
      await openUrl(event.currentTarget.href);
    } catch (error) {
      message.error(getErrorMessage(error));
    }
  }

  const projectLinks: Array<{ key: string; icon: ReactNode; tone: string; title: string; desc: string; url: string }> = [
    { key: "website", icon: <Globe size={18} />, tone: "is-brand", title: copy("官网与文档", "Website & Docs"), desc: "https://www.opspub.com/", url: "https://www.opspub.com/" },
    { key: "download", icon: <Download size={18} />, tone: "is-info", title: copy("下载中心", "Downloads"), desc: "https://www.opspub.com/download", url: "https://www.opspub.com/download" },
    { key: "bilibili", icon: <Video size={18} />, tone: "is-pink", title: copy("B 站主页", "Bilibili profile"), desc: copy("关注更新与开发动态", "Follow updates and dev logs"), url: "https://space.bilibili.com/" },
    { key: "tutorial", icon: <Video size={18} />, tone: "is-pink", title: copy("视频讲解", "Video tutorials"), desc: copy("B 站使用教程与功能演示", "Tutorials and feature walkthroughs"), url: "https://www.bilibili.com/" },
  ];

  const contacts: Array<{ key: string; label: string; value: string; note: string; copyLabel: string }> = [
    { key: "qq", label: copy("QQ 号", "QQ ID"), value: "2397344434", note: copy("添加时请备注「来自 OpsPub」", "Mention “from OpsPub” when adding"), copyLabel: copy("复制 QQ 号", "Copy QQ ID") },
    { key: "wechat", label: copy("微信号", "WeChat ID"), value: "aohai3045", note: copy("添加时请备注「来自 OpsPub」", "Mention “from OpsPub” when adding"), copyLabel: copy("复制微信号", "Copy WeChat ID") },
  ];

  return <div className="ops-community-sections">
    <section className="ops-settings-card ops-about-card" aria-labelledby="settings-community-join-heading">
      <div className="ops-community-section-head">
        <h3 id="settings-community-join-heading">{copy("加入交流", "Join Community")}</h3>
      </div>
      <div className="ops-community-grid">
        {/* QQ 群主入口点击弹二维码；复制群号为独立兄弟按钮避免嵌套交互控件 */}
        <div className="ops-community-tile ops-community-tile-interactive">
          <button type="button" className="ops-community-tile-main" aria-haspopup="dialog" onClick={() => setQqQrOpen(true)} aria-label={copy(`查看 QQ 群 ${QQ_GROUP_ID} 二维码`, `View QQ Group ${QQ_GROUP_ID} QR code`)}>
            <span className="ops-community-icon is-qq" aria-hidden><QqBrandIcon size={22} /></span>
            <span className="min-w-0 flex-1 text-left">
              <span className="ops-community-title">
                <span>{copy("QQ 群", "QQ Group")}</span>
                <span className="ops-community-pill">{copy("二维码", "QR")}</span>
              </span>
              <span className="ops-community-desc">{copy(`群号 ${QQ_GROUP_ID}：提问、反馈和闲聊。`, `Group ${QQ_GROUP_ID}: Q&A, feedback, and chat.`)}</span>
            </span>
          </button>
          <div className="ops-community-tile-actions">
            <button type="button" className="ops-community-action-btn" onClick={() => void copyValue(QQ_GROUP_ID, copy("QQ 群号", "QQ Group ID"))} aria-label={copy("复制 QQ 群号", "Copy QQ Group ID")} title={copy("复制群号", "Copy group ID")}>
              <Copy size={14} />
            </button>
            <button type="button" className="ops-community-action-btn" aria-haspopup="dialog" onClick={() => setQqQrOpen(true)} aria-label={copy("打开 QQ 群二维码", "Open QQ Group QR code")} title={copy("扫码入群", "Show QR code")}>
              <QrCode size={14} />
            </button>
          </div>
        </div>

        {/* 微信群使用语义化外链，桌面端走 Tauri opener 插件直接跳转系统浏览器 */}
        <a
          href={WECHAT_GROUP_DOC_URL}
          target="_blank"
          rel="noopener noreferrer"
          className="ops-community-tile ops-community-tile-link"
          onClick={openExternal}
        >
          <span className="ops-community-icon is-wechat" aria-hidden><WechatBrandIcon size={22} /></span>
          <span className="min-w-0 flex-1">
            <span className="ops-community-title">{copy("微信群", "WeChat Group")}</span>
            <span className="ops-community-desc">{copy("点开腾讯文档，扫码加入。", "Open Tencent Docs to scan and join.")}</span>
          </span>
          <ExternalLink size={15} className="ops-community-link-icon" aria-hidden />
        </a>
      </div>
    </section>

    <section className="ops-settings-card ops-about-card" aria-labelledby="settings-community-projects-heading">
      <div className="ops-community-section-head">
        <h3 id="settings-community-projects-heading">{copy("项目与教程", "Projects & Tutorials")}</h3>
      </div>
      <div className="ops-community-grid">
        {projectLinks.map((item) => (
          <a
            key={item.key}
            href={item.url}
            target="_blank"
            rel="noopener noreferrer"
            className="ops-community-tile ops-community-tile-link"
            onClick={openExternal}
          >
            <span className={`ops-community-icon ${item.tone}`} aria-hidden>{item.icon}</span>
            <span className="min-w-0 flex-1">
              <span className="ops-community-title">{item.title}</span>
              <span className="ops-community-desc">{item.desc}</span>
            </span>
            <ExternalLink size={15} className="ops-community-link-icon" aria-hidden />
          </a>
        ))}
      </div>
    </section>

    <section className="ops-settings-card ops-about-card" aria-labelledby="settings-community-author-heading">
      <div className="ops-community-section-head">
        <h3 id="settings-community-author-heading">{copy("作者与联系", "Author & Contact")}</h3>
      </div>
      <div className="ops-community-grid">
        <div className="ops-community-tile ops-community-author">
          <span className="ops-community-icon is-author" aria-hidden><User size={18} /></span>
          <div className="min-w-0 flex-1">
            <span className="ops-community-title">{copy("软宁 Java 全栈 AI 架构师", "Ruoning · Java Full-stack AI Architect")}</span>
            <span className="ops-community-desc">{copy("专注运维自动化与 AI 工程落地，欢迎交流问题反馈与功能建议。", "Focused on ops automation and practical AI engineering.")}</span>
          </div>
        </div>
        {contacts.map((contact) => (
          <div key={contact.key} className="ops-community-tile ops-community-tile-interactive">
            <div className="flex min-w-0 flex-1 items-center gap-3">
              <span className={`ops-community-icon ${contact.key === "wechat" ? "is-wechat" : "is-qq"}`} aria-hidden>
                {contact.key === "wechat" ? <WechatBrandIcon /> : <QqBrandIcon />}
              </span>
              <div className="min-w-0">
                <div className="ops-community-title">
                  <span>{contact.label}</span>
                  <span className="ops-community-value">{contact.value}</span>
                </div>
                <div className="ops-community-desc">{contact.note}</div>
              </div>
            </div>
            <button type="button" className="ops-community-action-btn" onClick={() => void copyValue(contact.value, contact.label)} aria-label={contact.copyLabel} title={contact.copyLabel}>
              <Copy size={14} />
            </button>
          </div>
        ))}
      </div>
    </section>

    <Modal
      open={qqQrOpen}
      onCancel={() => setQqQrOpen(false)}
      rootClassName="ops-modal ops-qq-modal"
      styles={{ mask: { backdropFilter: "blur(3px)" } }}
      title={copy("加入 OpsPub QQ 交流群", "Join OpsPub QQ Group")}
      width={368}
      centered
      footer={
        <div className="ops-qq-modal-footer">
          <span className="font-mono text-[var(--text-secondary)]">{copy("群号", "ID")}: <strong className="text-[var(--text-primary)]">{QQ_GROUP_ID}</strong></span>
          <div className="flex items-center gap-2">
            <Button className="ops-qq-modal-btn" onClick={() => setQqQrOpen(false)}>{copy("关闭", "Close")}</Button>
            <Button className="ops-qq-modal-btn is-primary" type="primary" icon={<Copy size={14} />} onClick={() => void copyValue(QQ_GROUP_ID, copy("QQ 群号", "QQ Group ID"))}>{copy("复制群号", "Copy ID")}</Button>
          </div>
        </div>
      }
    >
      <div className="ops-qq-qr-box">
        <img src={qqGroupQr} alt={copy(`OpsPub 交流群二维码（群号 ${QQ_GROUP_ID}）`, `OpsPub QQ group QR code (${QQ_GROUP_ID})`)} className="ops-qq-qr-img" />
        <p className="text-center text-[var(--text-secondary)]">{copy("使用手机 QQ 扫描上方二维码加入交流群", "Scan with QQ mobile to join the group")}</p>
      </div>
    </Modal>
  </div>;
}

type BackupTab = "local" | "cloud" | "sync" | "storage";

function BackupSettings() {
  const language = useSettingsStore((state) => state.language);
  const copy = (zh: string, en: string) => language === "en-US" ? en : zh;
  const [tab, setTab] = useState<BackupTab>("local");
  const [password, setPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [restorePassword, setRestorePassword] = useState("");
  const [busy, setBusy] = useState<"export" | "restore" | null>(null);
  const [storageEndpoints, setStorageEndpoints] = useState<BackupStorageEndpoint[]>([]);
  const [selectedStorageId, setSelectedStorageId] = useState("");
  const [storageModalOpen, setStorageModalOpen] = useState(false);
  const [editingStorage, setEditingStorage] = useState<BackupStorageEndpoint | null>(null);
  const [storageForm, setStorageForm] = useState<BackupStorageInput>({ name: "", url: "", username: "", password: "", remoteDir: "opspub", enabled: true });
  const [storageBusy, setStorageBusy] = useState(false);
  const [remoteFilename, setRemoteFilename] = useState("");

  useEffect(() => {
    void loadStorageEndpoints();
  }, []);

  async function loadStorageEndpoints() {
    try {
      const endpoints = await backupApi.listStorage();
      setStorageEndpoints(endpoints);
      setSelectedStorageId((current) => endpoints.some((endpoint) => endpoint.id === current) ? current : endpoints.find((endpoint) => endpoint.enabled)?.id ?? "");
    } catch (error) {
      message.error(getErrorMessage(error));
    }
  }

  function openStorageForm(endpoint?: BackupStorageEndpoint) {
    setEditingStorage(endpoint ?? null);
    setStorageForm(endpoint
      ? { ...endpoint, password: "" }
      : { name: "", url: "", username: "", password: "", remoteDir: "opspub", enabled: true });
    setStorageModalOpen(true);
  }

  async function saveStorage() {
    setStorageBusy(true);
    try {
      const saved = await backupApi.saveStorage({ ...storageForm, ...(editingStorage ? { id: editingStorage.id } : {}) });
      await loadStorageEndpoints();
      setSelectedStorageId(saved.id);
      setStorageModalOpen(false);
      message.success(copy("存储端配置已保存", "Storage endpoint saved"));
    } catch (error) {
      message.error(getErrorMessage(error));
    } finally {
      setStorageBusy(false);
    }
  }

  async function testStorage(input = storageForm) {
    setStorageBusy(true);
    try {
      await backupApi.testStorage(input);
      message.success(copy("WebDAV 连接成功", "WebDAV connection succeeded"));
    } catch (error) {
      message.error(getErrorMessage(error));
    } finally {
      setStorageBusy(false);
    }
  }

  async function deleteStorage(endpoint: BackupStorageEndpoint) {
    Modal.confirm({
      title: copy("删除存储端？", "Delete storage endpoint?"),
      content: copy(`将删除“${endpoint.name}”的本地配置和系统托管密码，不会删除远端文件。`, `This removes “${endpoint.name}” and its locally stored credential. Remote files are not deleted.`),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await backupApi.deleteStorage(endpoint.id);
          await loadStorageEndpoints();
        } catch (error) {
          message.error(getErrorMessage(error));
        }
      },
    });
  }

  async function pushExistingBackup() {
    if (!selectedStorageId) return message.warning(copy("请先配置并选择一个启用的存储端", "Configure and select an enabled storage endpoint first"));
    const selection = await openFileDialog({ title: copy("选择要上传的加密备份", "Choose encrypted backup to upload"), multiple: false, directory: false, filters: [{ name: "OpsPub Backup", extensions: ["opspubbak"] }] });
    const path = Array.isArray(selection) ? selection[0] : selection;
    if (!path || typeof path !== "string") return;
    setBusy("export");
    try {
      const result = await backupApi.pushBackup(selectedStorageId, path);
      message.success(copy(`已上传 ${result}`, `Uploaded ${result}`));
    } catch (error) {
      message.error(getErrorMessage(error));
    } finally {
      setBusy(null);
    }
  }

  async function pullExistingBackup() {
    if (!selectedStorageId) return message.warning(copy("请先配置并选择一个启用的存储端", "Configure and select an enabled storage endpoint first"));
    const filename = remoteFilename.trim();
    if (!filename || filename.includes("/") || filename.includes("\\") || !filename.endsWith(".opspubbak")) return message.warning(copy("请输入远端 .opspubbak 文件名", "Enter a remote .opspubbak filename"));
    const path = await saveFileDialog({ title: copy("选择备份下载位置", "Choose backup download location"), defaultPath: filename, filters: [{ name: "OpsPub Backup", extensions: ["opspubbak"] }] });
    if (!path || typeof path !== "string") return;
    setBusy("restore");
    try {
      await backupApi.pullBackup(selectedStorageId, filename, path);
      message.success(copy("加密备份已下载", "Encrypted backup downloaded"));
    } catch (error) {
      message.error(getErrorMessage(error));
    } finally {
      setBusy(null);
    }
  }

  function validPassword(value: string) {
    const classes = [/[a-z]/, /[A-Z]/, /\d/, /[^A-Za-z0-9]/].filter((pattern) => pattern.test(value)).length;
    return value.length >= 16 || (value.length >= 12 && classes >= 3);
  }

  async function exportBackup() {
    if (!validPassword(password)) {
      message.warning(copy("备份密码需至少 12 位且包含 3 类字符，或至少 16 位", "Use at least 12 characters with 3 character classes, or 16 characters."));
      return;
    }
    if (password !== confirmPassword) {
      message.warning(copy("两次输入的备份密码不一致", "Backup passwords do not match"));
      return;
    }
    const path = await saveFileDialog({
      title: copy("选择备份保存位置", "Choose backup location"),
      defaultPath: `opspub-backup-${new Date().toISOString().slice(0, 10)}.opspubbak`,
      filters: [{ name: "OpsPub Backup", extensions: ["opspubbak"] }],
    });
    if (!path || typeof path !== "string") return;
    setBusy("export");
    try {
      await backupApi.exportWorkspace(path, password);
      message.success(copy("备份已加密导出", "Encrypted backup exported"));
      setConfirmPassword("");
    } catch (error) {
      message.error(getErrorMessage(error));
    } finally {
      setBusy(null);
    }
  }

  async function chooseRestoreFile() {
    const selection = await openFileDialog({
      title: copy("选择 OpsPub 备份文件", "Choose an OpsPub backup"),
      multiple: false,
      directory: false,
      filters: [{ name: "OpsPub Backup", extensions: ["opspubbak"] }],
    });
    const path = Array.isArray(selection) ? selection[0] : selection;
    if (!path || typeof path !== "string") return;
    if (!validPassword(restorePassword)) {
      message.warning(copy("请输入创建备份时使用的密码", "Enter the password used to create the backup"));
      return;
    }
    Modal.confirm({
      title: copy("确认还原工作区？", "Restore this workspace?"),
      content: copy("还原会覆盖当前本地数据库中的连接、配置和历史记录。系统凭据管理器中的密码、私钥和 API Key 不会从备份中覆盖。建议先导出当前工作区。", "Restoring replaces the local database connections, settings, and history. Passwords, private keys, and API keys in the system credential manager are not overwritten. Export the current workspace first."),
      okText: copy("确认还原", "Restore"),
      cancelText: copy("取消", "Cancel"),
      okButtonProps: { danger: true },
      onOk: async () => {
        setBusy("restore");
        try {
          await backupApi.restoreWorkspace(path, restorePassword);
          message.success(copy("工作区已还原，正在刷新页面", "Workspace restored. Reloading..."));
          window.setTimeout(() => window.location.reload(), 500);
        } catch (error) {
          message.error(getErrorMessage(error));
        } finally {
          setBusy(null);
        }
      },
    });
  }

  const tabs: Array<{ key: BackupTab; icon: ReactNode; zh: string; en: string }> = [
    { key: "local", icon: <HardDrive size={14} />, zh: "本地备份", en: "Local backup" },
    { key: "cloud", icon: <Cloud size={14} />, zh: "云端同步", en: "Cloud sync" },
    { key: "sync", icon: <Repeat size={14} />, zh: "多设备同步", en: "Multi-device sync" },
    { key: "storage", icon: <DatabaseIcon size={14} />, zh: "存储端", en: "Storage" },
  ];
  const tabButton = (key: BackupTab) => `flex items-center gap-1.5 border-b-2 pb-2.5 text-xs font-medium transition ${tab === key ? "border-[var(--accent)] text-[var(--accent)]" : "border-transparent text-[var(--text-secondary)] hover:text-[var(--text-primary)]"}`;

  return <div className="space-y-4 rounded-2xl border border-[var(--border)] bg-surface-900 p-4 shadow-[var(--shadow-sm)] sm:p-5">
    <div><div className="flex items-center gap-2 text-sm font-medium text-[var(--text-primary)]"><HardDrive size={16} className="text-[var(--accent)]" />{copy("备份与还原", "Backup & Restore")}</div><p className="mt-1 text-xs leading-relaxed text-[var(--text-secondary)]">{copy("把本地工作区导出为加密备份，便于迁移到新设备或灾难恢复。系统凭据管理器中的密码、私钥和 API Key 不会写入备份文件。", "Export the local workspace as an encrypted backup for migration or disaster recovery. Passwords, private keys, and API keys from the system credential manager are not written to the backup.")}</p></div>
    <div className="flex items-start gap-3 rounded-xl border border-amber-500/30 bg-amber-500/10 p-3.5 text-xs"><AlertCircle size={16} className="mt-0.5 shrink-0 text-[var(--warning)]" /><div className="space-y-1"><div className="font-bold text-[var(--warning)]">{copy("备份密码独立于应用主密码，请妥善保管", "The backup password is independent from the app master password")}</div><div className="text-[11px] leading-relaxed text-[var(--warning)]">{copy("忘记密码无法解密备份。备份包含本机 SQLite 工作区的全部数据（含审计与聊天历史）；系统凭据管理器中的密码、私钥和 API Key 不会导出。", "A forgotten password cannot decrypt the backup. It contains all local SQLite workspace data, including audit and chat history; passwords, private keys, and API keys in the system credential manager are excluded.")}</div></div></div>
    <div className="flex gap-5 overflow-x-auto border-b border-[var(--border)]">
      {tabs.map((item) => <button key={item.key} type="button" onClick={() => setTab(item.key)} className={tabButton(item.key)}>{item.icon}<span>{copy(item.zh, item.en)}</span></button>)}
    </div>

    {tab === "local" && <div className="grid grid-cols-1 gap-4 pt-1 lg:grid-cols-2">
      <div className="flex flex-col justify-between space-y-4 rounded-xl border border-[var(--border)] bg-surface-950/60 p-4">
        <div className="space-y-4"><div className="flex items-center gap-2 text-xs font-medium text-[var(--text-primary)]"><Upload size={14} className="text-[var(--accent)]" />{copy("完整工作区备份", "Full workspace backup")}</div><div className="rounded-lg border border-[var(--border)] bg-surface-950/50 p-3 text-xs leading-relaxed text-[var(--text-secondary)]">{copy("导出当前本机 SQLite 数据库中的全部数据，包括服务器配置、应用设置、策略、审计日志和聊天历史。系统凭据管理器中的密码与密钥另行托管，不包含在此文件中。", "Exports all data in the local SQLite database, including server settings, app settings, policies, audit logs, and chat history. Passwords and keys in the system credential manager are stored separately and are not included.")}</div><div className="space-y-2 border-t border-[var(--border)] pt-3"><div className="text-xs font-medium text-[var(--text-primary)]">{copy("设置备份密码", "Set backup password")}</div><Input.Password value={password} onChange={(event) => setPassword(event.target.value)} placeholder={copy("至少 12 位，或至少 16 位", "12+ characters, or 16+")} autoComplete="new-password" /><Input.Password value={confirmPassword} onChange={(event) => setConfirmPassword(event.target.value)} placeholder={copy("再次输入备份密码", "Repeat backup password")} autoComplete="new-password" /></div></div><Button type="primary" icon={<Upload size={14} />} loading={busy === "export"} onClick={() => void exportBackup()}>{copy("选择保存位置并导出", "Choose location and export")}</Button>
      </div>
      <div className="space-y-4 rounded-xl border border-[var(--border)] bg-surface-950/60 p-4"><div className="flex items-center gap-2 text-xs font-medium text-[var(--text-primary)]"><Download size={14} className="text-[var(--accent)]" />{copy("本地还原", "Restore local backup")}</div><button type="button" onClick={() => void chooseRestoreFile()} className="flex w-full items-center gap-2.5 rounded-xl border border-dashed border-[var(--border)] bg-surface-950/60 px-4 py-4 text-left text-xs text-[var(--text-primary)] transition hover:border-[var(--accent)] hover:bg-[var(--bg-hover)]"><FolderOpen size={17} className="text-[var(--text-secondary)]" /><span>{copy("选择备份文件 (.opspubbak)", "Choose backup file (.opspubbak)")}</span></button><Input.Password value={restorePassword} onChange={(event) => setRestorePassword(event.target.value)} placeholder={copy("输入备份密码后选择文件", "Enter backup password before choosing a file")} autoComplete="current-password" />{busy === "restore" && <div className="text-xs text-[var(--accent)]">{copy("正在还原工作区...", "Restoring workspace...")}</div>}</div>
    </div>}

    {(tab === "cloud" || tab === "sync") && <div className="space-y-4 rounded-xl border border-[var(--border)] bg-surface-950/60 p-4">
      <div className="flex flex-wrap items-center justify-between gap-3"><div><div className="text-xs font-medium text-[var(--text-primary)]">{copy(tab === "cloud" ? "云端备份文件" : "多设备备份同步", tab === "cloud" ? "Cloud backup files" : "Multi-device backup sync")}</div><div className="mt-1 text-[11px] text-[var(--text-secondary)]">{copy("仅上传已加密的 .opspubbak 文件；远端目录不会保存明文工作区数据。", "Only encrypted .opspubbak files are uploaded. No plaintext workspace data is stored remotely.")}</div></div><Button size="small" icon={<Plus size={13} />} onClick={() => { setTab("storage"); openStorageForm(); }}>{copy("新增存储端", "Add endpoint")}</Button></div>
      <Select className="w-full max-w-lg" placeholder={copy("选择存储端", "Select storage endpoint")} value={selectedStorageId || undefined} onChange={setSelectedStorageId} options={storageEndpoints.filter((item) => item.enabled).map((item) => ({ value: item.id, label: `${item.name} · ${item.url}` }))} />
      <div className="flex flex-wrap gap-2"><Button icon={<Upload size={14} />} loading={busy === "export"} disabled={!selectedStorageId} onClick={() => void pushExistingBackup()}>{copy("上传加密备份", "Upload encrypted backup")}</Button><Input value={remoteFilename} onChange={(event) => setRemoteFilename(event.target.value)} placeholder={copy("远端文件名.opspubbak", "remote-file.opspubbak")} className="max-w-xs" /><Button icon={<Download size={14} />} loading={busy === "restore"} disabled={!selectedStorageId} onClick={() => void pullExistingBackup()}>{copy("下载备份", "Download backup")}</Button></div>
      {storageEndpoints.length === 0 && <BackupEmptyState icon={<Cloud size={24} />} title={copy("尚未配置备份存储端", "No backup storage configured")} description={copy("添加 WebDAV 存储端后即可在设备间传输加密备份文件。", "Add a WebDAV endpoint to transfer encrypted backups between devices.")} onClick={() => { setTab("storage"); openStorageForm(); }} />}
    </div>}
    {tab === "storage" && <div className="space-y-3 rounded-xl border border-[var(--border)] bg-surface-950/60 p-4">
      <div className="flex flex-wrap items-center justify-between gap-2"><p className="text-xs leading-relaxed text-[var(--text-secondary)]">{copy("存储端使用 WebDAV。账号密码通过系统凭据管理器保存；远端仅存放本地加密生成的备份文件。", "WebDAV credentials are stored in the system credential manager. The remote endpoint only receives locally encrypted backups.")}</p><Button type="primary" size="small" icon={<Plus size={14} />} onClick={() => openStorageForm()}>{copy("新增存储端", "Add endpoint")}</Button></div>
      <div className="overflow-x-auto rounded-lg border border-[var(--border)]"><table className="w-full min-w-[620px] text-left text-xs"><thead className="bg-surface-950/70 text-[var(--text-secondary)]"><tr><th className="px-3 py-2">{copy("名称", "Name")}</th><th className="px-3 py-2">{copy("WebDAV 地址", "WebDAV URL")}</th><th className="px-3 py-2">{copy("远端目录", "Remote directory")}</th><th className="px-3 py-2">{copy("状态", "Status")}</th><th className="px-3 py-2 text-right">{copy("操作", "Actions")}</th></tr></thead><tbody>{storageEndpoints.length === 0 ? <tr><td colSpan={5} className="py-10 text-center text-[var(--text-secondary)]">{copy("还没有存储端配置", "No storage endpoints configured")}</td></tr> : storageEndpoints.map((endpoint) => <tr key={endpoint.id} className="border-t border-[var(--border)]"><td className="px-3 py-2.5 text-[var(--text-primary)]">{endpoint.name}</td><td className="max-w-[280px] truncate px-3 py-2.5 text-[var(--text-secondary)]" title={endpoint.url}>{endpoint.url}</td><td className="px-3 py-2.5 font-mono text-[var(--text-secondary)]">/{endpoint.remoteDir}</td><td className="px-3 py-2.5">{endpoint.enabled ? <AntTag color="green">{copy("启用", "Enabled")}</AntTag> : <AntTag>{copy("停用", "Disabled")}</AntTag>}</td><td className="px-3 py-2.5 text-right"><div className="flex justify-end gap-1"><Button size="small" onClick={() => void testStorage({ ...endpoint, password: "" })}>{copy("测试", "Test")}</Button><Button size="small" onClick={() => openStorageForm(endpoint)}>{copy("编辑", "Edit")}</Button><Button size="small" danger onClick={() => void deleteStorage(endpoint)}>{copy("删除", "Delete")}</Button></div></td></tr>)}</tbody></table></div>
    </div>}

    <Modal open={storageModalOpen} title={copy(editingStorage ? "编辑存储端" : "新增存储端", editingStorage ? "Edit storage endpoint" : "Add storage endpoint")} onCancel={() => setStorageModalOpen(false)} onOk={() => void saveStorage()} confirmLoading={storageBusy} okText={copy("保存", "Save")} cancelText={copy("取消", "Cancel")} maskClosable={false}>
      <div className="space-y-3 py-2"><Input value={storageForm.name} onChange={(event) => setStorageForm({ ...storageForm, name: event.target.value })} placeholder={copy("名称，例如 坚果云-运维", "Name, e.g. WebDAV backup")} /><Input value={storageForm.url} onChange={(event) => setStorageForm({ ...storageForm, url: event.target.value })} placeholder="https://dav.example.com/remote.php/dav/files/user" />
        <div className="flex flex-wrap gap-2 text-xs"><span className="text-[var(--text-secondary)]">{copy("快速填充：", "Quick fill:")}</span><button type="button" className="text-[var(--accent)]" onClick={() => setStorageForm({ ...storageForm, name: storageForm.name || "坚果云", url: "https://dav.jianguoyun.com/dav/", remoteDir: "opspub" })}>坚果云</button><button type="button" className="text-[var(--accent)]" onClick={() => setStorageForm({ ...storageForm, name: storageForm.name || "Nextcloud", url: "https://cloud.example.com/remote.php/dav/files/user", remoteDir: "opspub" })}>Nextcloud</button></div>
        <Input value={storageForm.username} onChange={(event) => setStorageForm({ ...storageForm, username: event.target.value })} placeholder={copy("WebDAV 账号", "WebDAV username")} /><Input.Password value={storageForm.password} onChange={(event) => setStorageForm({ ...storageForm, password: event.target.value })} placeholder={copy(editingStorage ? "留空则保留已保存的密码" : "WebDAV 应用密码", editingStorage ? "Leave empty to keep the saved password" : "WebDAV app password")} autoComplete="new-password" /><Input value={storageForm.remoteDir} onChange={(event) => setStorageForm({ ...storageForm, remoteDir: event.target.value })} placeholder={copy("远端目录", "Remote directory")} /><div className="flex items-center justify-between"><span className="text-xs text-[var(--text-secondary)]">{copy("启用此存储端", "Enable this endpoint")}</span><Switch checked={storageForm.enabled} onChange={(enabled) => setStorageForm({ ...storageForm, enabled })} /></div><Button loading={storageBusy} onClick={() => void testStorage({ ...storageForm, ...(editingStorage && !storageForm.password ? { password: "" } : {}) })}>{copy("测试连接", "Test connection")}</Button></div>
    </Modal>
  </div>;
}

function BackupEmptyState({ icon, title, description, onClick }: { icon: ReactNode; title: string; description: string; onClick?: () => void }) {
  return <div className="flex min-h-64 flex-col items-center justify-center rounded-xl border border-[var(--border)] bg-surface-950/60 p-8 text-center"><div className="mb-4 flex h-12 w-16 items-center justify-center rounded-xl border-2 border-dashed border-[var(--border)] bg-surface-850 text-[var(--text-secondary)]">{icon}</div><div className="text-xs font-medium text-[var(--text-primary)]">{title}</div><div className="mt-1 max-w-sm text-[11px] leading-relaxed text-[var(--text-secondary)]">{description}</div>{onClick && <Button type="link" className="mt-3" onClick={onClick}>{"去配置存储端"}</Button>}</div>;
}

function LegalNotice() {
  const language = useSettingsStore((state) => state.language);
  const [agreementOpen, setAgreementOpen] = useState(false);
  const copy = (zh: string, en: string) => language === "en-US" ? en : zh;

  function downloadText(filename: string, content: string) {
    const blob = new Blob([content], { type: "text/plain;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = filename;
    anchor.click();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  function downloadLegalSummary() {
    downloadText("opspub-legal-compliance.txt", [
      "OpsPub 法律声明与隐私保障 / Legal & Privacy",
      "===========================================",
      "数据存储：本地优先；敏感凭据：系统托管；遥测：默认关闭。",
      "Data storage: local first; credentials: system managed; telemetry: off by default.",
      "",
      "本文件为 OpsPub 客户端内置合规说明，不构成法律意见。请以项目 LICENSE 和实际部署环境的合同为准。",
    ].join("\n"));
    message.success(copy("合规说明已下载", "Compliance summary downloaded"));
  }

  function exportComplianceReport() {
    const report = {
      product: "OpsPub",
      generatedAt: new Date().toISOString(),
      dataStorage: "local-first",
      credentialStorage: "system-managed",
      telemetry: "off-by-default",
      policy: "The report describes client safeguards; it is not a legal certification.",
    };
    downloadText("opspub-compliance-report.json", JSON.stringify(report, null, 2));
    message.success(copy("本地合规报告已生成", "Local compliance report generated"));
  }

  return <>
    <div className="ops-legal-overview">
      <div className="ops-legal-overview-heading"><FileText size={16} aria-hidden /><span>{copy("法律声明 / 用户协议", "Legal Notices / User Agreement")}</span></div>
      <p>{copy("本软件（OpsPub）是独立第三方开发的 SSH 远程管理与 AI 受控接入桌面工具，与 Anthropic、OpenAI、Google 等 AI 厂商及 SSH 服务商无隶属关系。连接、凭据与操作由您本机发起，使用者应确保具有目标系统的合法授权并承担相应责任。", "OpsPub is an independently developed desktop tool for SSH management and controlled AI access. It is not affiliated with Anthropic, OpenAI, Google, or SSH providers. Connections, credentials, and operations are initiated from your device. You are responsible for authorization to access target systems and for your use of the software.")}</p>
      <div className="ops-legal-overview-actions"><Button icon={<FileText size={14} />} onClick={() => setAgreementOpen(true)}>{copy("查看《用户协议与免责声明》", "View User Agreement & Disclaimer")}</Button><span>{copy("协议版本：v1.0.0", "Agreement version: v1.0.0")}</span></div>
    </div>

    <Modal open={agreementOpen} title={copy("用户协议与免责声明", "User Agreement & Disclaimer")} width={740} onCancel={() => setAgreementOpen(false)} destroyOnClose
      footer={<div className="ops-legal-modal-footer"><Button icon={<Download size={14} />} onClick={downloadLegalSummary}>{copy("下载合规说明", "Download compliance summary")}</Button><Button icon={<ShieldCheck size={14} />} onClick={exportComplianceReport}>{copy("生成本地合规报告", "Generate local compliance report")}</Button><Button type="primary" onClick={() => setAgreementOpen(false)}>{copy("关闭", "Close")}</Button></div>}>
      <div className="ops-legal-modal-content">
        <div className="ops-legal-version">{copy("协议版本：v1.0.0", "Agreement version: v1.0.0")}</div>
        <div className="ops-legal-summary">{copy("本软件（OpsPub）是一款独立第三方开发的 SSH 远程服务器管理与 AI 受控接入桌面工具。SSH 连接、命令执行、SFTP 传输和 AI 操作均由您的本机发起。软件本身不提供云端服务，也不托管您的服务器或凭据。", "OpsPub is an independently developed desktop tool for SSH server management and controlled AI access. SSH connections, command execution, SFTP transfers, and AI operations are initiated from your device. The software does not provide cloud services or host your servers or credentials.")}</div>
        <div className="ops-legal-terms">
          <section><h3>{copy("一、软件性质", "1. Software")}</h3><p>{copy("OpsPub 是独立第三方开发的桌面客户端，与 Anthropic、OpenAI、Google 及 SSH 服务商、云厂商无隶属或代理关系。软件不包含 AI 模型，不提供模型推理、远程组网或云端服务器托管。AI 能力来自用户自行配置的模型服务，远程服务器由用户提供并负责。", "OpsPub is an independently developed desktop client and is not affiliated with or an agent of Anthropic, OpenAI, Google, SSH providers, or cloud vendors. It does not include AI models or provide model inference, remote networking, or cloud server hosting. AI capabilities use services configured by the user, and users provide and manage their remote servers.")}</p></section>
          <section><h3>{copy("二、服务器与凭据责任", "2. Servers and Credentials")}</h3><p>{copy("您必须拥有连接和操作目标服务器的合法授权，并遵守适用法律法规及所在组织的要求。您应妥善保管应用主密码及其他认证信息，并根据服务器敏感级别配置 AI 权限、审批和危险命令拦截策略。", "You must have legal authorization to connect to and operate target servers, and comply with applicable laws and organizational requirements. Protect your app master password and other authentication information. Configure AI permissions, approvals, and dangerous-command restrictions according to each server's sensitivity.")}</p></section>
          <section><h3>{copy("三、AI 操作责任", "3. AI Operations")}</h3><p>{copy("通过模型服务或 MCP 发起的 SSH 命令、SFTP 传输及其他操作均由您发起并由您承担最终责任。策略引擎、命令黑名单、审批队列和脱敏机制不替代您对操作目标、命令及影响范围的核验。请遵守所用模型服务商的服务条款，并在生产环境遵循最小权限原则。", "SSH commands, SFTP transfers, and other actions initiated through configured model services or MCP are your actions, and you remain responsible for them. Policy checks, command blocklists, approval queues, and redaction do not replace your review of targets, commands, and impact. Follow the model provider's terms and apply least privilege in production.")}</p></section>
          <section><h3>{copy("四、数据与隐私", "4. Data and Privacy")}</h3><p>{copy("服务器配置、审计记录和应用数据默认保存在本机。密码、私钥等敏感凭据由系统凭据管理器托管。软件不会主动收集并上传提示词、模型输出、API 密钥、SSH 凭据或业务数据。主动检查更新、调用模型 API、连接远程服务器或推送通知时，会按功能需要发起网络请求。", "Server configuration, audit records, and app data are stored locally by default. Passwords and private keys are managed by the system credential store. The software does not actively collect or upload prompts, model outputs, API keys, SSH credentials, or business data. Network requests occur when you check for updates, call model APIs, connect to remote servers, or send notifications.")}</p></section>
          <section><h3>{copy("五、商标与开源许可", "5. Trademarks and Open-source Licenses")}</h3><p>{copy("Anthropic、Claude、OpenAI、ChatGPT、Codex 等名称及标识归其各自权利人所有。第三方依赖遵循各自许可证，本项目的授权范围以仓库中的 LICENSE 文件为准。", "Anthropic, Claude, OpenAI, ChatGPT, Codex, and related marks belong to their respective owners. Third-party dependencies are governed by their respective licenses. The repository's LICENSE file defines this project's license terms.")}</p></section>
          <section><h3>{copy("六、免责声明", "6. Disclaimer")}</h3><p>{copy("本软件按现状提供，不作明示或暗示担保。因使用本软件、远程服务器、自动化操作或第三方模型服务造成的损失，由使用者依据适用法律和相关协议承担。开发者可修订本协议，并通过软件更新说明重大变更。", "The software is provided as-is without express or implied warranties. Users are responsible, subject to applicable law and agreements, for losses arising from use of the software, remote servers, automated operations, or third-party model services. The developer may revise this agreement and describe material changes in software updates.")}</p></section>
          <section><h3>{copy("七、生效与终止", "7. Effective Date and Termination")}</h3><p>{copy("本协议适用于 OpsPub 的安装和使用。您可随时停止使用并卸载软件。若您不同意本协议，请停止使用本软件。", "This agreement applies to installation and use of OpsPub. You may stop using and uninstall the software at any time. Stop using the software if you do not agree with this agreement.")}</p></section>
        </div>
      </div>
    </Modal>
  </>;
}

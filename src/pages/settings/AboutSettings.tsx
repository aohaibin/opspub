import { useEffect, useState } from "react";
import { getTauriVersion } from "@tauri-apps/api/app";
import { isTauri } from "@tauri-apps/api/core";
import { Button, Progress, message } from "antd";
import { Copy, Cpu, Hammer, Monitor, RefreshCw, Tag } from "lucide-react";
import { BrandLogo } from "@/components/layout/BrandLogo";
import { getErrorMessage } from "@/lib/api";
import { useSettingsStore } from "@/store/settings";
import { isUpdateBusy, percentDownloaded, updatePeriods, useUpdaterStore, type CheckInterval, type DownloadMode, type UpdatePreferences } from "@/store/updater";

const platforms: Record<string, { name: string; engine: string }> = {
  windows: { name: "Windows", engine: "WebView2" },
  macos: { name: "macOS", engine: "WKWebView" },
  linux: { name: "Linux", engine: "WebKitGTK" },
};

export function AboutSettings() {
  const language = useSettingsStore((state) => state.language);
  const { preferences, preferencesReady, saving, info, lastCheckedAt, status, update, progress, error, check, save, setModalOpen } = useUpdaterStore();
  const [tauriVersion, setTauriVersion] = useState("");
  const copy = (zh: string, en: string) => language === "en-US" ? en : zh;
  const busy = isUpdateBusy(status);
  const choicesDisabled = !preferencesReady || saving || busy;
  const { interval, downloadMode, source, channel } = preferences;
  const channelLabel = channel === "stable" ? copy("稳定版", "Stable") : copy("预览版", "Beta");
  const platform = info && (platforms[info.os] ?? { name: info.os, engine: "WebView" });
  const version = info ? `v${info.appVersion}` : "—";
  const infoFields = [
    { icon: Tag, label: copy("当前版本", "Current version"), value: version },
    { icon: Monitor, label: copy("运行平台", "Platform"), value: platform ? `${platform.name} · ${info?.arch}` : "—" },
    { icon: Hammer, label: copy("构建环境", "Build runtime"), value: tauriVersion ? `Tauri v${tauriVersion}` : "—" },
    { icon: Cpu, label: copy("桌面内核", "Desktop engine"), value: platform ? `Rust Core + ${platform.engine}` : "—" },
  ];
  const intervals: { value: CheckInterval; label: string }[] = [
    { value: "startup", label: copy("每次启动", "At startup") },
    { value: "daily", label: copy("每天一次", "Daily") },
    { value: "weekly", label: copy("每周一次", "Weekly") },
    { value: "hourly", label: copy("每小时", "Hourly") },
    { value: "manual", label: copy("仅手动检查", "Manual only") },
  ];
  const modes: { value: DownloadMode; title: string; description: string }[] = [
    { value: "auto_silent", title: copy("自动后台下载（推荐）", "Download in background (recommended)"), description: copy("下载完成后提示安装。", "Prompts when ready to install.") },
    { value: "notify_only", title: copy("仅提醒新版，手动下载", "Notify only"), description: copy("确认后再下载更新包。", "Downloads only on request.") },
    { value: "auto_quiet", title: copy("自动下载并在退出时静默更新", "Download and install silently on quit"), description: copy("更新包就绪且无 SFTP 传输时，退出应用自动安装。", "Installs on quit when ready and no SFTP transfers are active.") },
  ];
  const statusText = {
    idle: copy("等待检查", "Awaiting check"),
    checking: copy("正在检查", "Checking"),
    latest: copy("已是最新版本", "Up to date"),
    available: copy("有新版本", "Update available"),
    downloading: copy("正在下载", "Downloading"),
    ready: copy("更新包已就绪", "Ready to install"),
    installing: copy("正在安装", "Installing"),
    error: copy("检查失败", "Check failed"),
  }[status];
  const formatTime = (stamp: number) => new Intl.DateTimeFormat(language, { dateStyle: "medium", timeStyle: "short" }).format(stamp);
  const previousCheck = lastCheckedAt ? formatTime(lastCheckedAt) : copy("尚未检查", "Never checked");
  const nextCheck = interval === "manual" ? copy("仅手动检查", "Manual only")
    : interval === "startup" ? copy("随应用启动", "At app startup")
    : status === "ready" ? copy("待安装", "Pending installation")
    : lastCheckedAt && lastCheckedAt + updatePeriods[interval] > Date.now()
      ? formatTime(lastCheckedAt + updatePeriods[interval]) : copy("即将检查", "Scheduled soon");

  useEffect(() => {
    if (isTauri()) void getTauriVersion().then(setTauriVersion).catch(() => undefined);
  }, []);

  function setPreference(changes: Partial<UpdatePreferences>) {
    void save(changes).catch((cause) => message.error(getErrorMessage(cause)));
  }

  async function copyVersion() {
    try {
      await navigator.clipboard.writeText([
        `OpsPub ${version}`,
        ...infoFields.slice(1).map(({ label, value }) => `${label} · ${value}`),
        `${copy("更新通道", "Channel")} · ${channelLabel}`,
        `${copy("上次检查", "Last check")} · ${previousCheck}`,
      ].join("\n"));
      message.success(copy("版本信息已复制", "Version information copied"));
    } catch (cause) {
      message.error(getErrorMessage(cause));
    }
  }

  return (
    <>
      <section className="ops-settings-card ops-about-card" aria-labelledby="settings-about-heading">
        <header className="ops-about-heading">
          <div className="flex min-w-0 items-center gap-3.5">
            <div className="ops-about-logo"><BrandLogo size={28} /></div>
            <div className="min-w-0">
              <div className="flex items-center gap-2">
                <h2 id="settings-about-heading" className="text-lg font-bold">OpsPub</h2>
                <span className="ops-about-badge font-mono">{version}</span>
              </div>
              <p className="text-xs text-[var(--text-secondary)]">{copy("SSH 终端、SFTP 传输、自动化发布与受控 AI 运维。", "SSH, SFTP, automated deployments, and controlled AI operations.")}</p>
            </div>
          </div>
          <Button icon={<Copy size={15} />} disabled={!info} onClick={() => void copyVersion()}>{copy("复制版本信息", "Copy version information")}</Button>
        </header>
        <dl className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
          {infoFields.map(({ icon: Icon, label, value }) => (
            <div className="ops-about-fact" key={label}>
              <dt className="flex items-center gap-1.5 text-xs text-[var(--text-secondary)]"><Icon size={14} />{label}</dt>
              <dd className="mt-1 break-all font-mono text-sm font-semibold">{value}</dd>
            </div>
          ))}
        </dl>
      </section>

      <section className="ops-settings-card ops-about-card" aria-labelledby="settings-update-heading">
        <header className="ops-about-heading">
          <div>
            <h2 id="settings-update-heading" className="flex items-center gap-2 text-base font-semibold"><RefreshCw size={16} className="text-[var(--accent)]" />{copy("软件更新与自动下载", "Software Update & Auto-Download")}</h2>
            <p className="mt-1 text-xs text-[var(--text-secondary)]">{copy("配置检查频率与下载方式。安装前会校验更新包签名。", "Choose when to check and download. Update packages are verified before installation.")}</p>
          </div>
          <span className="ops-about-badge" role="status">{statusText}</span>
        </header>

        <div className="ops-about-setting ops-about-heading">
          <div>
            <h3 className="text-sm font-medium">{copy("自动检查更新频率", "Check frequency")}</h3>
            <p className="mt-1 text-xs text-[var(--text-secondary)]">{copy("上次检查", "Last check")} · {previousCheck}<br />{copy("下次检查", "Next check")} · {nextCheck}</p>
          </div>
          <div className="ops-about-choices" role="group" aria-label={copy("自动检查更新频率", "Check frequency")}>
            {intervals.map(({ value, label }) => <button key={value} type="button" aria-pressed={interval === value} disabled={choicesDisabled} onClick={() => setPreference({ interval: value })}>{label}</button>)}
          </div>
        </div>

        <div className="ops-about-setting space-y-2">
          <h3 id="settings-update-mode" className="text-sm font-medium">{copy("发现新版本后的处理方式", "When a new version is available")}</h3>
          <div className="ops-about-choices ops-about-modes" role="group" aria-labelledby="settings-update-mode">
            {modes.map(({ value, title, description }) => (
              <button key={value} type="button" aria-pressed={downloadMode === value} disabled={choicesDisabled} onClick={() => setPreference({ downloadMode: value })}>
                <span className="block font-semibold">{title}</span>
                <span className="mt-1 block text-xs text-[var(--text-secondary)]">{description}</span>
              </button>
            ))}
          </div>
        </div>

        <div className="ops-about-setting flex flex-wrap items-center justify-between gap-3">
          <div className="ops-about-choices items-center" role="group" aria-label={copy("更新源", "Update source")}>
            <span className="text-xs text-[var(--text-secondary)]">{copy("更新源", "Source")}</span>
            <button type="button" aria-pressed={source === "official"} disabled={choicesDisabled} onClick={() => setPreference({ source: "official" })}>{copy("官方源（官网 / GitHub）", "Official (website / GitHub)")}</button>
            <button type="button" aria-pressed={source === "mirror"} disabled={choicesDisabled} onClick={() => setPreference({ source: "mirror" })}>{copy("国内镜像（Gitee）", "China mirror (Gitee)")}</button>
          </div>
          <div className="ops-about-choices items-center" role="group" aria-label={copy("更新通道", "Update channel")}>
            <span className="text-xs text-[var(--text-secondary)]">{copy("更新通道", "Channel")}</span>
            <button type="button" aria-pressed={channel === "stable"} disabled={choicesDisabled} onClick={() => setPreference({ channel: "stable" })}>{copy("稳定版 (Stable)", "Stable")}</button>
            <button type="button" aria-pressed={channel === "beta"} disabled={choicesDisabled} onClick={() => setPreference({ channel: "beta" })}>{copy("预览版 (Beta)", "Beta")}</button>
          </div>
        </div>

        <div className="ops-about-setting ops-about-heading">
          <div className="min-w-0 flex-1">
            <div className="text-sm font-medium">{update ? `${copy("发现新版本", "New version available")} · OpsPub v${update.version}` : statusText}</div>
            {status === "downloading" && <Progress percent={percentDownloaded(progress)} showInfo={!!progress.total} status="active" />}
            {error && <p className="mt-1 break-words text-xs text-[var(--warning)]" role="alert">{error}</p>}
          </div>
          <div className="flex flex-wrap gap-2">
            <Button icon={<RefreshCw size={14} />} loading={status === "checking"} disabled={choicesDisabled || status === "ready"} onClick={() => void check()}>{copy("立即检查", "Check now")}</Button>
            {update && <Button type="primary" onClick={() => setModalOpen(true)}>{copy("查看更新并安装", "View and install update")}</Button>}
          </div>
        </div>
      </section>
    </>
  );
}

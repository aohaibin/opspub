import { Tooltip } from "antd";
import { CircleArrowDown, RotateCw } from "lucide-react";
import { useNavigate } from "react-router-dom";
import { useSettingsStore } from "@/store/settings";
import { isUpdateBusy, percentDownloaded, useUpdaterStore } from "@/store/updater";
import { HeaderDropdown } from "./HeaderDropdown";

export function VersionBadge({ showLabel }: { showLabel: boolean }) {
  const { info, status, update, error, progress, preferencesReady, saving, check, setModalOpen } = useUpdaterStore();
  const language = useSettingsStore((state) => state.language);
  const navigate = useNavigate();
  const copy = (zh: string, en: string) => language === "en-US" ? en : zh;
  const version = info ? `v${info.appVersion}` : "—";
  const label = status === "downloading" ? (progress.total ? `${percentDownloaded(progress)}%` : copy("下载中", "Downloading"))
    : status === "ready" ? copy("已就绪", "Ready")
    : status === "installing" ? copy("安装中", "Installing")
    : update ? copy("待更新", "Update available") : version;
  const tooltip = update
    ? `${version} → v${update.version} · ${label}`
    : `${version} · ${copy("版本与更新", "Version and updates")}`;

  return (
    <HeaderDropdown
      width={320}
      trigger={({ open, toggle }) => (
        <Tooltip title={open ? null : tooltip} placement="bottom" mouseEnterDelay={0.15}>
          <button
            type="button"
            className="workspace-header-status workspace-header-update"
            data-labeled={showLabel}
            data-state={status}
            aria-label={tooltip}
            aria-expanded={open}
            onClick={toggle}
          >
            <CircleArrowDown size={16} aria-hidden />
            {showLabel && <span>{label}</span>}
            {update && <span className="workspace-header-status-dot" aria-hidden />}
          </button>
        </Tooltip>
      )}
    >
      <div className="flex flex-col gap-2.5 text-xs text-[var(--text-primary)]">
        <div className="flex items-center justify-between gap-2">
          <strong>{copy("版本与更新", "Version and updates")}</strong>
          <span className="font-mono text-[var(--text-muted)]">{version}</span>
        </div>
        {update && (
          <button type="button" onClick={() => setModalOpen(true)} className="rounded-lg border border-[var(--border)] bg-[var(--bg-secondary)] p-2 text-left text-[var(--success)] hover:border-[var(--success)]">
            {copy("查看更新", "View update")} v{update.version} · {label}
          </button>
        )}
        <button
          type="button"
          onClick={() => void check()}
          disabled={!preferencesReady || saving || isUpdateBusy(status) || status === "ready"}
          className="flex items-center justify-center gap-1.5 rounded-lg border border-[var(--border)] bg-[var(--bg-secondary)] p-2 disabled:opacity-60"
        >
          <RotateCw size={12} className={status === "checking" ? "animate-spin" : undefined} />
          {status === "checking" ? copy("正在检查…", "Checking…") : copy("立即检查", "Check now")}
        </button>
        {error && <p role="alert" className="text-[var(--warning)]">{error}</p>}
        {status === "latest" && <p className="text-[var(--success)]">{copy("当前已是最新版本", "You’re up to date")}</p>}
        <button type="button" className="self-start text-[var(--nav-active-text)] hover:underline" onClick={() => navigate("/settings?section=about")}>
          {copy("更新设置", "Update settings")}
        </button>
      </div>
    </HeaderDropdown>
  );
}

import { Button, Modal, Progress } from "antd";
import { Download, RefreshCw } from "lucide-react";
import { formatReleaseDate, parseReleaseNotes } from "@/lib/release-notes.mjs";
import { useSettingsStore } from "@/store/settings";
import { percentDownloaded, useUpdaterStore } from "@/store/updater";

export function UpdateModal() {
  const { update, status, progress, error, info, preferences, modalOpen, setModalOpen, download, install } = useUpdaterStore();
  const english = useSettingsStore((state) => state.language) === "en-US";
  const copy = (zh: string, en: string) => english ? en : zh;
  if (!update) return null;
  const progressPercent = status === "ready" || status === "installing" ? 100 : percentDownloaded(progress);
  const releaseNotes = update.body ? parseReleaseNotes(update.body) : [];
  const busy = status === "installing";

  return (
    <Modal
      title={copy("OpsPub 软件更新", "OpsPub Software Update")}
      open={modalOpen}
      width={540}
      centered
      onCancel={() => setModalOpen(false)}
      closable={!busy}
      keyboard={!busy}
      mask={{ closable: !busy }}
      footer={<>
        <Button disabled={busy} onClick={() => setModalOpen(false)}>{copy("稍后", "Later")}</Button>
        {status === "available" && <Button type="primary" icon={<Download size={14} />} onClick={() => void download()}>{copy("下载更新", "Download update")}</Button>}
        {(status === "ready" || status === "installing") && (
          <Button type="primary" icon={<RefreshCw size={14} />} loading={busy} onClick={() => void install()}>
            {preferences.downloadMode === "auto_quiet" ? copy("立即安装", "Install now") : copy("安装并重启", "Install and restart")}
          </Button>
        )}
      </>}
    >
      <div className="space-y-4 text-sm">
        <div className="flex items-center justify-between rounded-xl border border-[var(--border)] bg-[var(--bg-secondary)] px-4 py-3">
          <div><div className="text-xs text-[var(--text-muted)]">{copy("当前版本", "Current version")}</div><div className="font-mono font-bold">{info ? `v${info.appVersion}` : "—"}</div></div>
          <span aria-hidden>→</span>
          <div className="text-right"><div className="text-xs text-[var(--text-muted)]">{copy("新版本", "New version")}</div><div className="font-mono font-bold text-[var(--success)]">v{update.version}</div></div>
        </div>
        <div aria-live="polite">
          {status === "downloading" && copy("正在下载并验证更新", "Downloading and verifying the update")}
          {status === "ready" && copy("更新包已验证，可以安装", "The update has been verified and is ready to install")}
          {status === "installing" && copy("正在启动安装程序", "Starting the installer")}
          {status !== "available" && <Progress percent={progressPercent} status={status === "downloading" ? "active" : undefined} />}
          {error && <p role="alert" className="text-[var(--warning)]">{error}</p>}
        </div>
        <div>
          <div className="mb-2 flex flex-wrap items-center justify-between gap-2 font-semibold">
            <span>{copy("更新内容", "Release notes")}</span>
            {update.date && <span className="text-xs font-normal text-[var(--text-muted)]">{formatReleaseDate(update.date)}</span>}
          </div>
          {releaseNotes.length > 0 ? (
            <ol className="max-h-48 list-decimal space-y-2 overflow-y-auto rounded-xl border border-[var(--border)] p-3.5 pl-8 leading-6 text-[var(--text-secondary)]">
              {releaseNotes.map((note, index) => <li key={`${index}:${note}`}>{note}</li>)}
            </ol>
          ) : <p className="text-xs text-[var(--text-muted)]">{copy("这个版本暂无更新说明。", "Release notes are unavailable for this version.")}</p>}
        </div>
      </div>
    </Modal>
  );
}

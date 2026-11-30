import { useEffect, useRef } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { Button, notification } from "antd";
import { useSettingsStore } from "@/store/settings";
import { isUpdateBusy, updatePeriods, useUpdaterStore } from "@/store/updater";
import { UpdateModal } from "./UpdateModal";

export function AppUpdater() {
  const interval = useUpdaterStore((state) => state.preferences.interval);
  const ready = useUpdaterStore((state) => state.preferencesReady);
  const saving = useUpdaterStore((state) => state.saving);
  const status = useUpdaterStore((state) => state.status);
  const lastCheckedAt = useUpdaterStore((state) => state.lastCheckedAt);
  const load = useUpdaterStore((state) => state.load);
  const check = useUpdaterStore((state) => state.check);
  const version = useUpdaterStore((state) => state.update?.version);
  const downloadMode = useUpdaterStore((state) => state.preferences.downloadMode);
  const setModalOpen = useUpdaterStore((state) => state.setModalOpen);
  const english = useSettingsStore((state) => state.language) === "en-US";
  const [notices, notificationHolder] = notification.useNotification();
  const startupHandled = useRef(false);
  const notified = useRef("");

  useEffect(() => {
    if (isTauri()) void load();
  }, [load]);

  useEffect(() => {
    if (!ready || saving || interval === "manual" || isUpdateBusy(status) || status === "ready") return;
    if (interval === "startup" && startupHandled.current) return;
    const delay = interval === "startup" ? 1500 : Math.max(1500, lastCheckedAt + updatePeriods[interval] - Date.now());
    const timer = window.setTimeout(() => {
      startupHandled.current = true;
      void check();
    }, delay);
    return () => window.clearTimeout(timer);
  }, [check, interval, lastCheckedAt, ready, saving, status]);

  useEffect(() => {
    if (!version || !((status === "available" && downloadMode === "notify_only") || (status === "ready" && downloadMode === "auto_silent"))) return;
    const key = `opspub-update-${version}-${status}`;
    if (notified.current === key) return;
    notified.current = key;
    const title = status === "ready"
      ? (english ? "OpsPub update ready to install" : "OpsPub 更新包已就绪")
      : (english ? "New OpsPub version available" : "发现 OpsPub 新版本");
    notices.info({
      key,
      title,
      description: `v${version}`,
      actions: <Button size="small" onClick={() => {
        notices.destroy(key);
        setModalOpen(true);
      }}>{english ? "View update" : "查看更新"}</Button>,
    });
  }, [downloadMode, english, notices, setModalOpen, status, version]);

  return <>{notificationHolder}<UpdateModal /></>;
}

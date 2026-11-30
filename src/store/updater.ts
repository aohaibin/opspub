import { create } from "zustand";
import { configApi, getErrorMessage, systemApi, updaterApi } from "@/lib/api";
import type { DownloadProgress, UpdateDetails, UpdateSelection } from "@/lib/api/updater";
import type { SystemInfo } from "@/types";

export const updatePeriods = {
  hourly: 60 * 60 * 1000,
  daily: 24 * 60 * 60 * 1000,
  weekly: 7 * 24 * 60 * 60 * 1000,
} as const;

export type CheckInterval = keyof typeof updatePeriods | "startup" | "manual";
export type DownloadMode = "auto_silent" | "notify_only" | "auto_quiet";
export type UpdateStatus = "idle" | "checking" | "latest" | "available" | "downloading" | "ready" | "installing" | "error";
export type UpdatePreferences = UpdateSelection & { interval: CheckInterval; downloadMode: DownloadMode };

const preferencesKey = "updater.preferences";
const lastCheckKey = ({ source, channel }: UpdateSelection) => `updater.last_check.${source}.${channel}`;
const defaultPreferences: UpdatePreferences = { interval: "daily", downloadMode: "auto_silent", source: "official", channel: "stable" };
const emptyProgress: DownloadProgress = { loaded: 0, total: null };

function parsePreferences(raw: string): UpdatePreferences {
  try {
    const value: Partial<UpdatePreferences> | null = JSON.parse(raw);
    const interval = value?.interval;
    return {
      interval: interval === "startup" || interval === "manual" || interval === "hourly" || interval === "daily" || interval === "weekly"
        ? interval : defaultPreferences.interval,
      downloadMode: value?.downloadMode === "notify_only" || value?.downloadMode === "auto_quiet" ? value.downloadMode : "auto_silent",
      source: value?.source === "mirror" ? "mirror" : "official",
      channel: value?.channel === "beta" ? "beta" : "stable",
    };
  } catch {
    return defaultPreferences;
  }
}

export function isUpdateBusy(status: UpdateStatus) {
  return status === "checking" || status === "downloading" || status === "installing";
}

export function percentDownloaded(progress: DownloadProgress) {
  return progress.total ? Math.min(100, Math.round(progress.loaded / progress.total * 100)) : 0;
}

interface UpdaterState {
  preferences: UpdatePreferences;
  preferencesReady: boolean;
  saving: boolean;
  info: SystemInfo | null;
  lastCheckedAt: number;
  status: UpdateStatus;
  update: UpdateDetails | null;
  progress: DownloadProgress;
  error: string;
  modalOpen: boolean;
  load: () => Promise<void>;
  save: (changes: Partial<UpdatePreferences>) => Promise<void>;
  check: () => Promise<void>;
  download: () => Promise<void>;
  install: () => Promise<void>;
  setModalOpen: (open: boolean) => void;
}

let initialization: Promise<void> | undefined;

export const useUpdaterStore = create<UpdaterState>((set, get) => ({
  preferences: defaultPreferences,
  preferencesReady: false,
  saving: false,
  info: null,
  lastCheckedAt: 0,
  status: "idle",
  update: null,
  progress: emptyProgress,
  error: "",
  modalOpen: false,
  load: () => initialization ??= Promise.allSettled([
    configApi.getAll().then((configs) => {
      const raw = configs.find((item) => item.key === preferencesKey)?.value;
      const preferences = raw ? parsePreferences(raw) : defaultPreferences;
      const lastCheck = Number(configs.find((item) => item.key === lastCheckKey(preferences))?.value);
      set({
        preferences,
        lastCheckedAt: Number.isFinite(lastCheck) && lastCheck > 0 && lastCheck <= Date.now() ? lastCheck : 0,
        preferencesReady: true,
      });
    }).catch((error) => set({ status: "error", error: getErrorMessage(error) })),
    systemApi.getSystemInfo().then((info) => set({ info })),
  ]).then(() => undefined),
  save: async (changes) => {
    const current = get();
    if (!current.preferencesReady || current.saving || isUpdateBusy(current.status)) return;
    const preferences = { ...current.preferences, ...changes };
    const sourceChanged = preferences.source !== current.preferences.source || preferences.channel !== current.preferences.channel;
    const quietChanged = (preferences.downloadMode === "auto_quiet") !== (current.preferences.downloadMode === "auto_quiet");
    set({ saving: true });
    try {
      await configApi.set(preferencesKey, JSON.stringify(preferences));
      if (sourceChanged || quietChanged) {
        // A change of feed or installer mode invalidates the signed package currently offered.
        if (current.update) await updaterApi.discard(current.update.id).catch(() => undefined);
        set({ preferences, status: "idle", update: null, error: "", progress: emptyProgress, lastCheckedAt: 0, modalOpen: false });
      } else {
        set({ preferences });
      }
    } finally {
      set({ saving: false });
    }
    if (current.update && quietChanged && !sourceChanged) await get().check();
    if (current.preferences.downloadMode === "notify_only" && preferences.downloadMode === "auto_silent") await get().download();
  },
  check: async () => {
    const { status, saving, preferences, preferencesReady } = get();
    if (!preferencesReady || saving || isUpdateBusy(status) || status === "ready") return;
    set({ status: "checking", error: "" });
    try {
      const update = await updaterApi.checkUpdate({ source: preferences.source, channel: preferences.channel }, preferences.downloadMode === "auto_quiet");
      set({ status: update ? "available" : "latest", update, progress: emptyProgress });
      if (update && preferences.downloadMode !== "notify_only") void get().download();
    } catch (error) {
      set({ status: "error", error: getErrorMessage(error), update: null });
    } finally {
      const lastCheckedAt = Date.now();
      set({ lastCheckedAt });
      void configApi.set(lastCheckKey(preferences), String(lastCheckedAt)).catch(() => undefined);
    }
  },
  download: async () => {
    const { status, update, saving } = get();
    if (!update || saving || status !== "available") return;
    set({ status: "downloading", progress: emptyProgress, error: "" });
    try {
      await updaterApi.download(update.id, (progress) => set({ progress }));
      set({ status: "ready" });
    } catch (error) {
      set({ status: "available", error: getErrorMessage(error) });
    }
  },
  install: async () => {
    const { status, update, saving } = get();
    if (!update || saving || status !== "ready") return;
    set({ status: "installing", error: "" });
    try {
      await updaterApi.install(update.id);
      // Windows leaves this process from the installer. Other desktop platforms return here.
      const { relaunch } = await import("@tauri-apps/plugin-process");
      await relaunch();
    } catch (error) {
      set({ status: "ready", error: getErrorMessage(error) });
    }
  },
  setModalOpen: (modalOpen) => set({ modalOpen }),
}));

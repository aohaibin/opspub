import { Channel } from "@tauri-apps/api/core";
import { invoke } from "./client";

export type UpdateSource = "official" | "mirror";
export type UpdateChannel = "stable" | "beta";
export type UpdateSelection = { source: UpdateSource; channel: UpdateChannel };

export interface UpdateDetails {
  id: string;
  version: string;
  date?: string | null;
  body?: string | null;
}

export interface DownloadProgress {
  loaded: number;
  total: number | null;
}

/** 更新相关 API */
export const updaterApi = {
  checkUpdate: (selection: UpdateSelection, quiet: boolean) =>
    invoke<UpdateDetails | null>("check_app_update", { selection, quiet }),
  download: (id: string, report: (progress: DownloadProgress) => void) => {
    const onProgress = new Channel<DownloadProgress>();
    onProgress.onmessage = report;
    return invoke<void>("download_app_update", { id, onProgress });
  },
  install: (id: string) => invoke<void>("install_app_update", { id }),
  discard: (id: string) => invoke<void>("discard_app_update", { id }),
  quit: () => invoke<void>("quit_app"),
};

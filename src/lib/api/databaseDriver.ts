import { invoke } from "@/lib/api/client";

export interface DriverVersionKey {
  driverId: string;
  version: string;
  sha256: string;
}

export interface DriverFileSelection {
  ticket: string;
  name: string;
}

export interface DriverVersionInfo {
  package: DriverVersionKey;
  sizeBytes: number;
  authorized: boolean;
  wasActivated: boolean;
  active: boolean;
  fileState: "present" | "missing" | "invalid" | "unreadable";
}

export const databaseDriverApi = {
  chooseFile: () => invoke<DriverFileSelection | null>("choose_database_driver_file"),
  clearFile: () => invoke<void>("clear_database_driver_file"),
  list: () => invoke<DriverVersionInfo[]>("list_database_driver_versions"),
  import: (request: {
    package: DriverVersionKey;
    ticket: string;
    authorized: boolean;
    trustedDigestConfirmed: boolean;
  }) => invoke<void>("import_database_driver", { request }),
  activate: (key: DriverVersionKey, confirmed: boolean) =>
    invoke<void>("activate_database_driver", { request: { package: key, confirmed } }),
  rollback: (key: DriverVersionKey, confirmed: boolean) =>
    invoke<void>("rollback_database_driver", { request: { package: key, confirmed } }),
};

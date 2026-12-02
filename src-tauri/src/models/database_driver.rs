use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DriverVersionKey {
    pub driver_id: String,
    pub version: String,
    pub sha256: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DriverImportRequest {
    pub package: DriverVersionKey,
    pub ticket: String,
    pub authorized: bool,
    pub trusted_digest_confirmed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverFileSelection {
    pub ticket: String,
    pub name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DriverVersionRequest {
    pub package: DriverVersionKey,
    pub confirmed: bool,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DriverFileState {
    Present,
    Missing,
    Invalid,
    Unreadable,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverVersionInfo {
    pub package: DriverVersionKey,
    pub size_bytes: u64,
    pub authorized: bool,
    pub was_activated: bool,
    pub active: bool,
    pub file_state: DriverFileState,
}

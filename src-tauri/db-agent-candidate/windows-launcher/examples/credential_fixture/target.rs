use std::{io, path::Path};

use uuid::Uuid;

pub(super) const PREFIX: &str = "opspub-db36b4a-cred-";

// 两种身份都只从本轮工作目录派生精确目标，探针不接受目标参数。
pub(super) fn for_work_dir(work: &Path) -> io::Result<Vec<u16>> {
    let name = work
        .file_name()
        .and_then(|leaf| leaf.to_str())
        .ok_or_else(|| io::Error::other("missing credential fixture directory name"))?;
    let id = name
        .strip_prefix(PREFIX)
        .and_then(|id| Uuid::parse_str(id).ok());
    if !id.is_some_and(|id| id.get_version_num() == 4 && format!("{PREFIX}{}", id.simple()) == name)
    {
        return Err(io::Error::other(
            "invalid credential fixture directory name",
        ));
    }
    Ok(name.encode_utf16().chain([0]).collect())
}

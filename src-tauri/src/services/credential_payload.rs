//! Windows 单条凭据限制为 2560 字节。长私钥分块存入系统凭据库，主条目只记录索引。
use keyring::{Entry, Error};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Manifest {
    opspub_chunk_id: uuid::Uuid,
    count: usize,
}

fn manifest(value: &str) -> Option<Manifest> {
    serde_json::from_str::<Manifest>(value)
        .ok()
        .filter(|m| m.count > 0 && m.count <= 128)
}

fn chunk_entry(service: &str, id: i64, m: &Manifest, index: usize) -> Result<Entry, Error> {
    chunk_entry_for(service, &format!("server-{id}"), m, index)
}

fn chunk_entry_for(
    service: &str,
    account: &str,
    m: &Manifest,
    index: usize,
) -> Result<Entry, Error> {
    Entry::new(service, &chunk_account(account, m.opspub_chunk_id, index))
}

pub(super) fn chunk_account(account: &str, chunk_id: uuid::Uuid, index: usize) -> String {
    format!("{account}-payload-{chunk_id}-{index}")
}

fn cleanup(service: &str, id: i64, m: &Manifest) {
    for i in 0..m.count {
        if let Ok(entry) = chunk_entry(service, id, m, i) {
            let _ = entry.delete_credential();
        }
    }
}
fn chunks(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut size = 0;
    for ch in value.chars() {
        if size + ch.len_utf16() > 1000 {
            out.push(std::mem::take(&mut current));
            size = 0;
        }
        current.push(ch);
        size += ch.len_utf16();
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}
pub(super) fn read(service: &str, id: i64, entry: &Entry) -> Result<String, Error> {
    let payload = entry.get_password()?;
    let Some(m) = manifest(&payload) else {
        return Ok(payload);
    };
    let mut value = String::new();
    for i in 0..m.count {
        value.push_str(&chunk_entry(service, id, &m, i)?.get_password()?);
    }
    Ok(value)
}
pub(super) fn write(service: &str, id: i64, entry: &Entry, payload: &str) -> Result<(), Error> {
    let old = match entry.get_password() {
        Ok(s) => Some(s),
        Err(Error::NoEntry) => None,
        Err(e) => return Err(e),
    };
    let parts = chunks(payload);
    let m = Manifest {
        opspub_chunk_id: uuid::Uuid::new_v4(),
        count: parts.len(),
    };
    if parts.len() > 128 {
        return Err(Error::TooLong("credential".into(), 128_000));
    }
    let result = (|| {
        if parts.len() == 1 {
            entry.set_password(payload)?;
        } else {
            for (i, part) in parts.iter().enumerate() {
                let item = chunk_entry(service, id, &m, i)?;
                item.set_password(part)?;
                if item.get_password()? != *part {
                    return Err(Error::NoEntry);
                }
            }
            // 所有分块落盘后才发布新索引，中途失败不会破坏原凭据。
            entry.set_password(&serde_json::to_string(&m).map_err(|_| Error::NoEntry)?)?;
        }
        if read(service, id, entry)? != payload {
            return Err(Error::NoEntry);
        }
        Ok(())
    })();
    if result.is_err() {
        if let Some(old) = &old {
            let _ = entry.set_password(old);
        } else {
            let _ = entry.delete_credential();
        }
        cleanup(service, id, &m);
    } else if let Some(old) = old.as_deref().and_then(manifest) {
        cleanup(service, id, &old);
    }
    result
}
pub(super) fn delete(service: &str, id: i64, entry: &Entry) -> Result<(), Error> {
    let old = match entry.get_password() {
        Ok(s) => s,
        Err(Error::NoEntry) => return Ok(()),
        Err(e) => return Err(e),
    };
    entry.delete_credential()?;
    if let Some(m) = manifest(&old) {
        cleanup(service, id, &m);
    }
    Ok(())
}

// 绑定凭据使用独立代次。复用分块格式，旧的数字 ID 凭据仍由上面的入口管理。
pub(super) fn generation_account(account: &str, generation: uuid::Uuid) -> String {
    format!("{account}-generation-{generation}")
}

pub(super) trait PayloadStore {
    fn get(&self, account: &str) -> Result<String, Error>;
    fn set(&self, account: &str, value: &str) -> Result<(), Error>;
    fn delete(&self, account: &str) -> Result<(), Error>;
}

struct SystemEntries<'a>(&'a str);

impl PayloadStore for SystemEntries<'_> {
    fn get(&self, account: &str) -> Result<String, Error> {
        Entry::new(self.0, account)?.get_password()
    }

    fn set(&self, account: &str, value: &str) -> Result<(), Error> {
        Entry::new(self.0, account)?.set_password(value)
    }

    fn delete(&self, account: &str) -> Result<(), Error> {
        Entry::new(self.0, account)?.delete_credential()
    }
}

pub(super) fn write_account_and_commit(
    service: &str,
    account: &str,
    previous_account: Option<&str>,
    payload: &str,
    commit: impl FnOnce(uuid::Uuid) -> Result<(), Error>,
) -> Result<(), Error> {
    stage_account_and_commit(
        &SystemEntries(service),
        account,
        previous_account,
        payload,
        commit,
    )
}

pub(super) fn stage_account_and_commit(
    store: &impl PayloadStore,
    account: &str,
    previous_account: Option<&str>,
    payload: &str,
    commit: impl FnOnce(uuid::Uuid) -> Result<(), Error>,
) -> Result<(), Error> {
    let parts = chunks(payload);
    if parts.is_empty() || parts.len() > 128 {
        return Err(Error::TooLong("credential".into(), 128_000));
    }

    let generation = uuid::Uuid::new_v4();
    let candidate = generation_account(account, generation);
    let m = Manifest {
        opspub_chunk_id: generation,
        count: parts.len(),
    };
    let mut attempted_chunks = 0;
    let mut attempted_main = false;
    let result = (|| {
        let main = if parts.len() == 1 {
            payload.to_owned()
        } else {
            for (index, part) in parts.iter().enumerate() {
                let chunk = chunk_account(&candidate, m.opspub_chunk_id, index);
                // 底层写入报错也可能留下条目，清理覆盖本次实际尝试写入的槽。
                attempted_chunks += 1;
                store.set(&chunk, part)?;
            }
            serde_json::to_string(&m).map_err(|_| Error::NoEntry)?
        };
        attempted_main = true;
        store.set(&candidate, &main)?;
        if store.get(&candidate)? != main {
            return Err(Error::NoEntry);
        }
        if parts.len() > 1 {
            for (index, part) in parts.iter().enumerate() {
                if store.get(&chunk_account(&candidate, m.opspub_chunk_id, index))? != *part {
                    return Err(Error::NoEntry);
                }
            }
        }

        // SQLite 提交是唯一的发布点。读者按已提交的代次寻找主槽与分块。
        commit(generation)
    })();

    if result.is_err() {
        if attempted_main {
            let _ = store.delete(&candidate);
        }
        for index in 0..attempted_chunks {
            let _ = store.delete(&chunk_account(&candidate, m.opspub_chunk_id, index));
        }
    } else if let Some(previous_account) = previous_account {
        // 已提交的代次与旧槽隔离。即使旧主槽删不掉，也尝试回收它原有的分块。
        let previous = store.get(previous_account).ok();
        let _ = store.delete(previous_account);
        if let Some(m) = previous.as_deref().and_then(manifest) {
            for index in 0..m.count {
                let _ = store.delete(&chunk_account(previous_account, m.opspub_chunk_id, index));
            }
        }
    }
    result
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        collections::HashMap,
    };

    const ACCOUNT: &str = "ssh-fixture";
    const SHARED_ACCOUNT: &str = "server-7";

    #[derive(Clone, Copy, PartialEq)]
    enum Fault {
        None,
        ChunkWrite,
        MainWrite,
        MainRead,
        ChunkRead,
    }

    pub(in crate::services) struct MemoryStore {
        entries: RefCell<HashMap<String, String>>,
        fault: Fault,
        pub(in crate::services) reject_deletes: bool,
    }

    impl PayloadStore for MemoryStore {
        fn get(&self, account: &str) -> Result<String, Error> {
            self.check(account, Fault::MainRead, Fault::ChunkRead)?;
            self.entries
                .borrow()
                .get(account)
                .cloned()
                .ok_or(Error::NoEntry)
        }

        fn set(&self, account: &str, value: &str) -> Result<(), Error> {
            // 注入写入后才返回错误，覆盖结果未知的存储故障。
            self.entries
                .borrow_mut()
                .insert(account.into(), value.into());
            self.check(account, Fault::MainWrite, Fault::ChunkWrite)
        }

        fn delete(&self, account: &str) -> Result<(), Error> {
            if self.reject_deletes {
                return Err(Error::Invalid("fixture".into(), "delete failed".into()));
            }
            self.entries.borrow_mut().remove(account);
            Ok(())
        }
    }

    impl MemoryStore {
        pub(in crate::services) fn new(entries: HashMap<String, String>) -> Self {
            Self {
                entries: RefCell::new(entries),
                fault: Fault::None,
                reject_deletes: false,
            }
        }

        pub(in crate::services) fn contents(&self) -> HashMap<String, String> {
            self.entries.borrow().clone()
        }

        fn check(&self, account: &str, main: Fault, chunk: Fault) -> Result<(), Error> {
            if account.starts_with("ssh-fixture-generation-")
                && self.fault
                    == if account.contains("-payload-") {
                        chunk
                    } else {
                        main
                    }
            {
                return Err(Error::Invalid("fixture".into(), "storage failed".into()));
            }
            Ok(())
        }

        fn read_selected(&self, generation: Option<uuid::Uuid>) -> Result<String, Error> {
            let account = generation
                .map(|id| generation_account(ACCOUNT, id))
                .unwrap_or_else(|| ACCOUNT.into());
            let main = self.get(&account)?;
            let Some(m) = manifest(&main) else {
                return Ok(main);
            };
            let mut payload = String::new();
            for index in 0..m.count {
                payload.push_str(&self.get(&chunk_account(&account, m.opspub_chunk_id, index))?);
            }
            Ok(payload)
        }
    }

    fn old_chunked_store() -> MemoryStore {
        let old = Manifest {
            opspub_chunk_id: uuid::Uuid::new_v4(),
            count: 2,
        };
        MemoryStore::new(HashMap::from([
            (
                ACCOUNT.into(),
                serde_json::to_string(&old).expect("manifest"),
            ),
            (
                chunk_account(ACCOUNT, old.opspub_chunk_id, 0),
                "old ".into(),
            ),
            (
                chunk_account(ACCOUNT, old.opspub_chunk_id, 1),
                "fixture".into(),
            ),
            (SHARED_ACCOUNT.into(), "unrelated fixture".into()),
        ]))
    }

    #[test]
    fn staged_write_or_read_failure_preserves_old_chunks_and_never_commits() {
        let candidate = "candidate fixture".repeat(100);
        for fault in [
            Fault::ChunkWrite,
            Fault::MainWrite,
            Fault::MainRead,
            Fault::ChunkRead,
        ] {
            let mut store = old_chunked_store();
            store.fault = fault;
            let baseline = store.entries.borrow().clone();
            let result =
                stage_account_and_commit(&store, ACCOUNT, Some(ACCOUNT), &candidate, |_| {
                    panic!("failed candidate must not commit")
                });
            assert!(result.is_err());
            assert_eq!(*store.entries.borrow(), baseline);
            assert_eq!(
                store.read_selected(None).expect("old chunks"),
                "old fixture"
            );
        }
    }

    #[test]
    fn commit_and_cleanup_failure_leave_only_old_generation_selected_then_retry() {
        for initial in [None, Some("old inline fixture"), Some("old fixture")] {
            for candidate in ["candidate fixture".to_owned(), "分块🧪".repeat(1300)] {
                let mut store = old_chunked_store();
                if initial != Some("old fixture") {
                    store
                        .entries
                        .borrow_mut()
                        .retain(|account, _| account == SHARED_ACCOUNT);
                    if let Some(old) = initial {
                        store
                            .entries
                            .borrow_mut()
                            .insert(ACCOUNT.into(), old.into());
                    }
                }
                let selected = Cell::new(None);
                let failed = Cell::new(None);
                store.reject_deletes = true;
                let previous = initial.map(|_| ACCOUNT);

                let result =
                    stage_account_and_commit(&store, ACCOUNT, previous, &candidate, |id| {
                        failed.set(Some(id));
                        assert_eq!(store.read_selected(selected.get()).ok().as_deref(), initial);
                        Err(Error::NoEntry)
                    });
                assert!(result.is_err());
                assert_eq!(store.read_selected(selected.get()).ok().as_deref(), initial);
                // 即使完整候选残留，已提交的代次也没有指向它。
                assert_eq!(
                    store.read_selected(failed.get()).expect("residual fixture"),
                    candidate
                );

                store.reject_deletes = false;
                stage_account_and_commit(&store, ACCOUNT, previous, "retry fixture", |id| {
                    assert_ne!(Some(id), failed.get());
                    selected.set(Some(id));
                    Ok(())
                })
                .expect("retry");
                assert_eq!(
                    store.read_selected(selected.get()).expect("selected"),
                    "retry fixture"
                );
                assert_eq!(
                    store.get(SHARED_ACCOUNT).expect("shared entry"),
                    "unrelated fixture"
                );
                assert!(matches!(store.get(ACCOUNT), Err(Error::NoEntry)));
                assert!(!store
                    .entries
                    .borrow()
                    .keys()
                    .any(|name| name.starts_with("ssh-fixture-payload-")));
            }
        }
    }

    #[test]
    fn replacement_cleanup_failure_does_not_report_committed_write_as_failed() {
        let mut store = old_chunked_store();
        store.reject_deletes = true;
        let selected = Cell::new(None);
        stage_account_and_commit(&store, ACCOUNT, Some(ACCOUNT), "new fixture", |id| {
            selected.set(Some(id));
            Ok(())
        })
        .expect("database committed even if the old credentials cannot be deleted");
        assert_eq!(
            store.read_selected(selected.get()).expect("new generation"),
            "new fixture"
        );
        assert_eq!(
            store.read_selected(None).expect("residual old generation"),
            "old fixture"
        );
    }

    #[test]
    fn failed_replacement_of_selected_generation_retains_prior_chunks() {
        let store = old_chunked_store();
        let selected = Cell::new(None);
        let prior = "previous fixture🧪".repeat(140);
        stage_account_and_commit(&store, ACCOUNT, Some(ACCOUNT), &prior, |id| {
            selected.set(Some(id));
            Ok(())
        })
        .expect("publish prior generation");
        let previous = generation_account(ACCOUNT, selected.get().expect("selected"));
        let baseline = store.contents();

        assert!(
            stage_account_and_commit(&store, ACCOUNT, Some(&previous), "replacement", |_| {
                Err(Error::NoEntry)
            })
            .is_err()
        );
        assert_eq!(store.contents(), baseline);
        assert_eq!(
            store.read_selected(selected.get()).expect("prior chunks"),
            prior
        );

        stage_account_and_commit(&store, ACCOUNT, Some(&previous), "replacement", |id| {
            selected.set(Some(id));
            Ok(())
        })
        .expect("publish replacement");
        assert_eq!(
            store.read_selected(selected.get()).expect("replacement"),
            "replacement"
        );
        assert!(!store
            .contents()
            .keys()
            .any(|name| name.starts_with(&previous)));
    }

    #[test]
    fn long_keys_and_unicode_roundtrip_in_bounded_chunks() {
        let value = "私钥🔐abc".repeat(3000);
        let chunks = super::chunks(&value);
        assert_eq!(chunks.concat(), value);
        assert!(chunks.iter().all(|s| s.encode_utf16().count() <= 1000));
    }

    #[test]
    #[ignore = "使用随机独立系统凭据条目验证长私钥落盘，测试后自动清理"]
    fn native_credential_payload_roundtrip_and_replace() {
        struct Cleanup {
            service: String,
            entry: Entry,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = delete(&self.service, 1, &self.entry);
            }
        }
        let service = format!("opspub-test-{}", uuid::Uuid::new_v4());
        let entry = Entry::new(&service, "fixture").expect("entry");
        let fixture = Cleanup { service, entry };
        let payload = "synthetic-private-key-🔐".repeat(700);
        write(&fixture.service, 1, &fixture.entry, &payload).expect("write long");
        // 重新创建 Entry，确认数据来自系统凭据库而非原对象内存。
        let reopened = Entry::new(&fixture.service, "fixture").expect("reopen");
        assert_eq!(read(&fixture.service, 1, &reopened).expect("read"), payload);
        let old = manifest(&reopened.get_password().expect("manifest")).expect("chunked");
        write(&fixture.service, 1, &reopened, "short fixture").expect("replace");
        assert_eq!(
            read(&fixture.service, 1, &reopened).expect("short"),
            "short fixture"
        );
        for index in 0..old.count {
            assert!(matches!(
                chunk_entry(&fixture.service, 1, &old, index)
                    .expect("chunk")
                    .get_password(),
                Err(Error::NoEntry)
            ));
        }
    }
}

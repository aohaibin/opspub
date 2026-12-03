use super::*;
use serde_json::{json, Value};
use std::{cell::RefCell, collections::HashMap};

const PASSWORD: &str = "fixture-password-marker";
const KEY_TEXT: &str = "fixture-key-text-marker";
const KEY_PATH: &str = "fixture-key-path-marker";
const PASSPHRASE: &str = "fixture-passphrase-marker";
const RAW_PAYLOAD: &str = "fixture-raw-payload-marker";
const PROVIDER_DETAIL: &str = "fixture-provider-detail-marker";

#[derive(Default)]
struct MemoryProvider {
    entries: HashMap<String, String>,
    reads: RefCell<Vec<String>>,
    error: Option<ProviderReadError>,
}

impl CredentialProvider for MemoryProvider {
    fn read(&self, account: &str) -> Result<Option<String>, ProviderReadError> {
        self.reads.borrow_mut().push(account.to_owned());
        match self.error {
            Some(error) => Err(error),
            None => Ok(self.entries.get(account).cloned()),
        }
    }
}

#[derive(Default)]
struct ConnectionRecorder {
    attempts: Vec<i64>,
}

impl ConnectionRecorder {
    fn connect_after_preflight(
        &mut self,
        db: &Database,
        id: i64,
        provider: &MemoryProvider,
    ) -> Result<ValidatedSshRoute, SshCredentialError> {
        let route = read_route_with_provider(db, id, provider)?;
        self.attempts
            .extend(route.hops.iter().map(|hop| hop.identity.server_id));
        Ok(route)
    }
}

fn db() -> Database {
    Database::init(":memory:").expect("initialize in-memory fixture")
}

fn add(db: &Database, alias: &str, auth: &str, bastion: Option<i64>) -> i64 {
    let id = db
        .add_server(
            alias,
            "host.invalid",
            22,
            "user",
            auth,
            "[]",
            "fixture",
            "readonly",
            "linux",
            "",
            false,
            false,
            bastion,
            "",
        )
        .expect("insert fixture");
    confirm(db, id, "aa");
    id
}

fn confirm(db: &Database, id: i64, hex: &str) {
    let fingerprint = format!("SHA256:{}", [hex; 32].join(":"));
    db.record_ssh_result(id, "verified", "fixture", &fingerprint, "")
        .expect("set fixture fingerprint");
}

fn envelope(db: &Database, id: i64, material: Value) -> (String, Value) {
    let identity = super::super::server_identity::read_ssh_binding_identity(db, id)
        .expect("read 42E2 identity fixture");
    assert_eq!(identity.binding_status, SshBindingStatus::Ready);
    let instance = identity.asset_instance_id.expect("instance ID");
    let payload = json!({
        "format": FORMAT,
        "version": ENVELOPE_VERSION,
        "asset_instance_id": instance,
        "identity_version": IDENTITY_VERSION,
        "identity_digest": identity.identity_digest.expect("identity digest"),
        "route_digest": identity.route_digest.expect("route digest"),
        "material": material,
    });
    (account_for(&instance), payload)
}

fn password_material() -> Value {
    json!({"method": "password", "password": PASSWORD})
}

fn reject(
    db: &Database,
    id: i64,
    provider: &MemoryProvider,
    expected: SshCredentialError,
) -> SshCredentialError {
    let mut connection = ConnectionRecorder::default();
    let result = connection.connect_after_preflight(db, id, provider);
    let error = result.err().expect("preflight must deny the connection");
    assert_eq!(error, expected);
    assert!(connection.attempts.is_empty());
    error
}

#[test]
fn matching_route_releases_material_in_root_to_target_order() {
    let db = db();
    let root = add(&db, "root", "password", None);
    let middle = add(&db, "middle", "agent", Some(root));
    let target = add(&db, "target", "key", Some(middle));
    let (root_account, root_envelope) = envelope(&db, root, password_material());
    let (target_account, target_envelope) = envelope(
        &db,
        target,
        json!({"method": "key_text", "private_key_text": KEY_TEXT, "passphrase": PASSPHRASE}),
    );
    let provider = MemoryProvider {
        entries: HashMap::from([
            (root_account.clone(), root_envelope.to_string()),
            (target_account.clone(), target_envelope.to_string()),
        ]),
        ..Default::default()
    };
    let mut connection = ConnectionRecorder::default();
    let route = connection
        .connect_after_preflight(&db, target, &provider)
        .expect("matching full chain");
    assert_eq!(connection.attempts, [root, middle, target]);
    assert_eq!(*provider.reads.borrow(), [target_account, root_account]);
    assert!(route.local_proxy.is_none());
    assert!(matches!(
        &route.hops[0].material,
        Some(SshCredentialMaterial::Password { password }) if password == PASSWORD
    ));
    assert!(route.hops[1].material.is_none());
    assert!(matches!(
        &route.hops[2].material,
        Some(SshCredentialMaterial::KeyText { private_key_text, passphrase })
            if private_key_text == KEY_TEXT && passphrase.as_deref() == Some(PASSPHRASE)
    ));
}

#[test]
fn mismatched_instance_and_each_digest_require_rebind() {
    let db = db();
    let target = add(&db, "target", "password", None);
    let (account, payload) = envelope(&db, target, password_material());
    let mut provider = MemoryProvider::default();
    for field in ["asset_instance_id", "identity_digest", "route_digest"] {
        let mut wrong = payload.clone();
        wrong[field] = json!("different-fixture-binding");
        provider.entries.insert(account.clone(), wrong.to_string());
        reject(
            &db,
            target,
            &provider,
            SshCredentialError::RebindRequired(RebindReason::BindingMismatch),
        );
    }
}

#[test]
fn changed_route_or_bad_bastion_binding_stops_all_connections() {
    let db = db();
    let root = add(&db, "root", "password", None);
    let target = add(&db, "target", "password", Some(root));
    let (root_account, root_payload) = envelope(&db, root, password_material());
    let (target_account, target_payload) = envelope(&db, target, password_material());
    let mut provider = MemoryProvider {
        entries: HashMap::from([
            (root_account.clone(), root_payload.to_string()),
            (target_account.clone(), target_payload.to_string()),
        ]),
        ..Default::default()
    };
    confirm(&db, root, "bb");
    let mismatch = || SshCredentialError::RebindRequired(RebindReason::BindingMismatch);
    reject(&db, target, &provider, mismatch());
    assert_eq!(*provider.reads.borrow(), [target_account.clone()]);

    // 更换为匹配新路由的目标信封后，根跳旧信封仍应阻止整条链连接。
    let (_, current_target) = envelope(&db, target, password_material());
    provider
        .entries
        .insert(target_account.clone(), current_target.to_string());
    provider.reads.get_mut().clear();
    reject(&db, target, &provider, mismatch());
    assert_eq!(*provider.reads.borrow(), [target_account, root_account]);
}

#[test]
fn unconfirmed_target_or_root_and_missing_asset_are_rejected_before_provider_reads() {
    let db = db();
    let root = add(&db, "root", "agent", None);
    let target = add(&db, "target", "password", Some(root));
    let provider = MemoryProvider::default();
    let unconfirmed = || SshCredentialError::UnverifiedRoute(SshBindingStatus::UnconfirmedHostKey);
    reject(
        &db,
        target + 1,
        &provider,
        SshCredentialError::UnverifiedRoute(SshBindingStatus::MissingAsset),
    );
    // record_ssh_result 保留空输入时的旧指纹，用新建未验证的资产模拟首次连接。
    let unverified = db
        .add_server(
            "unverified",
            "host.invalid",
            22,
            "user",
            "agent",
            "[]",
            "fixture",
            "readonly",
            "linux",
            "",
            false,
            false,
            None,
            "",
        )
        .expect("add an asset without fingerprint");
    reject(&db, unverified, &provider, unconfirmed());
    confirm(&db, root, "zz");
    reject(&db, target, &provider, unconfirmed());
    assert!(provider.reads.borrow().is_empty());
}

#[test]
fn agent_with_confirmed_route_never_uses_provider() {
    let db = db();
    let id = add(&db, "agent", "agent", None);
    let provider = MemoryProvider {
        error: Some(ProviderReadError::Unavailable),
        ..Default::default()
    };
    let mut connection = ConnectionRecorder::default();
    let route = connection
        .connect_after_preflight(&db, id, &provider)
        .expect("confirmed agent route");
    assert!(route.hops[0].material.is_none());
    assert_eq!(connection.attempts, [id]);
    assert!(provider.reads.borrow().is_empty());
}

#[test]
fn legacy_malformed_and_unknown_versions_fail_without_fallback() {
    let db = db();
    let id = add(&db, "target", "password", None);
    let (account, payload) = envelope(&db, id, password_material());
    let mut provider = MemoryProvider {
        entries: HashMap::from([(format!("server-{id}"), payload.to_string())]),
        ..Default::default()
    };
    let invalid = || SshCredentialError::RebindRequired(RebindReason::InvalidEnvelope);
    reject(
        &db,
        id,
        &provider,
        SshCredentialError::RebindRequired(RebindReason::Missing),
    );
    for legacy_or_invalid in [
        json!({"password": PASSWORD, "privateKeyPath": null}).to_string(),
        format!("{{broken:{RAW_PAYLOAD}"),
        payload.to_string().replace(
            &format!(r#""version":{ENVELOPE_VERSION}"#),
            &format!(r#""version":{ENVELOPE_VERSION},"version":99"#),
        ),
    ] {
        provider.entries.insert(account.clone(), legacy_or_invalid);
        reject(&db, id, &provider, invalid());
    }
    for version_field in ["version", "identity_version"] {
        let mut unsupported = payload.clone();
        unsupported[version_field] = json!(99);
        unsupported["material"] = json!({"future_layout": RAW_PAYLOAD});
        provider
            .entries
            .insert(account.clone(), unsupported.to_string());
        reject(
            &db,
            id,
            &provider,
            SshCredentialError::RebindRequired(RebindReason::UnsupportedVersion),
        );
    }
    assert_eq!(*provider.reads.borrow(), vec![account; 6]);
}

#[test]
fn validates_material_shape_and_keeps_failures_redacted() {
    let db = db();
    let id = add(&db, "key", "key", None);
    let good = json!({"method": "key_path", "private_key_path": KEY_PATH});
    let (account, payload) = envelope(&db, id, good);
    let mut provider = MemoryProvider::default();
    for bad in [
        password_material(),
        json!({"method": "key_path", "private_key_path": "   "}),
        json!({"method": "key_path", "private_key_path": KEY_PATH, "private_key_text": KEY_TEXT}),
        json!({"method": "key_text", "private_key_text": KEY_TEXT, "passphrase": format!("{PASSPHRASE}\0")}),
        json!({"method": "key_text", "private_key_text": KEY_TEXT, "extra": RAW_PAYLOAD}),
    ] {
        let mut malformed = payload.clone();
        malformed["material"] = bad;
        provider
            .entries
            .insert(account.clone(), malformed.to_string());
        let error = reject(
            &db,
            id,
            &provider,
            SshCredentialError::RebindRequired(RebindReason::InvalidEnvelope),
        );
        assert_redacted(&error);
    }
    provider.entries.insert(account, payload.to_string());
    let route = read_route_with_provider(&db, id, &provider).expect("valid key path shape");
    assert!(matches!(
        &route.hops[0].material,
        Some(SshCredentialMaterial::KeyPath { private_key_path, passphrase: None })
            if private_key_path == KEY_PATH
    ));
}

fn assert_redacted(error: &SshCredentialError) {
    let output = format!("{error} {error:?}");
    for marker in [
        PASSWORD,
        KEY_TEXT,
        KEY_PATH,
        PASSPHRASE,
        RAW_PAYLOAD,
        PROVIDER_DETAIL,
    ] {
        assert!(!output.contains(marker));
    }
}

#[test]
fn provider_errors_are_classified_without_returning_provider_details() {
    let db = db();
    let id = add(&db, "target", "password", None);
    let cases = [
        (
            KeyringError::NoStorageAccess(std::io::Error::other(PROVIDER_DETAIL).into()),
            SshCredentialError::StoreUnavailable,
        ),
        (
            KeyringError::BadEncoding(PROVIDER_DETAIL.as_bytes().to_vec()),
            SshCredentialError::RebindRequired(RebindReason::InvalidEnvelope),
        ),
    ];
    for (keyring_error, expected) in cases {
        let provider = MemoryProvider {
            error: classify_entry_read(Err(keyring_error)).err(),
            ..Default::default()
        };
        assert_redacted(&reject(&db, id, &provider, expected));
        assert_eq!(provider.reads.borrow().len(), 1);
    }
    assert!(matches!(
        classify_entry_read(Err(KeyringError::NoEntry)),
        Ok(None)
    ));
}

#[test]
fn bounded_chunks_assemble_and_missing_chunks_are_corrupt_not_absent() {
    let db = db();
    let id = add(&db, "target", "password", None);
    let (account, payload) = envelope(&db, id, password_material());
    let payload = payload.to_string();
    let chunk_id = uuid::Uuid::from_u128(1);
    let manifest = json!({"opspub_chunk_id": chunk_id, "count": 2}).to_string();
    let first = format!("{account}-payload-{chunk_id}-0");
    let second = format!("{account}-payload-{chunk_id}-1");
    let mut provider = MemoryProvider {
        entries: HashMap::from([
            (account.clone(), manifest),
            (first.clone(), payload[..100].to_owned()),
            (second.clone(), payload[100..].to_owned()),
        ]),
        ..Default::default()
    };
    let mut connection = ConnectionRecorder::default();
    assert!(connection
        .connect_after_preflight(&db, id, &provider)
        .is_ok());
    assert_eq!(connection.attempts, [id]);
    assert_eq!(
        *provider.reads.borrow(),
        [account.clone(), first, second.clone()]
    );

    provider.entries.remove(&second);
    let invalid = || SshCredentialError::RebindRequired(RebindReason::InvalidEnvelope);
    reject(&db, id, &provider, invalid());
    provider
        .entries
        .insert(second, "🔐".repeat(MAX_CHUNK_UNITS));
    reject(&db, id, &provider, invalid());
    provider.entries.insert(
        account,
        json!({"opspub_chunk_id": chunk_id, "count": MAX_CHUNKS + 1}).to_string(),
    );
    reject(&db, id, &provider, invalid());
}

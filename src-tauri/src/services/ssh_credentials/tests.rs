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

mod terminal_route {
    use super::*;
    use crate::{
        error::{AppError, CommandError},
        services::server::{connect_terminal_route, TerminalRouteTransport},
    };

    #[derive(Debug, PartialEq, Eq)]
    enum Event {
        Handshake(Option<i64>, i64),
        Fingerprint(i64),
        Authenticate(i64),
    }

    struct FakeTransport<'a> {
        provider: &'a MemoryProvider,
        reads_before_handshake: usize,
        changed_key: Option<i64>,
        events: Vec<Event>,
    }

    impl<'a> FakeTransport<'a> {
        fn new(provider: &'a MemoryProvider, reads_before_handshake: usize) -> Self {
            Self {
                provider,
                reads_before_handshake,
                changed_key: None,
                events: Vec::new(),
            }
        }

        fn connect(&mut self, db: &Database, id: i64) -> Result<i64, AppError> {
            connect_terminal_route(id, read_route_with_provider(db, id, self.provider), self)
        }
    }

    impl TerminalRouteTransport for FakeTransport<'_> {
        type Session = i64;

        fn handshake(
            &mut self,
            previous: Option<i64>,
            hop: &SshIdentityHop,
            _: Option<&str>,
        ) -> Result<i64, AppError> {
            assert_eq!(
                self.provider.reads.borrow().len(),
                self.reads_before_handshake
            );
            self.events.push(Event::Handshake(previous, hop.server_id));
            Ok(hop.server_id)
        }

        fn fingerprint(&mut self, session: &i64) -> Result<String, AppError> {
            self.events.push(Event::Fingerprint(*session));
            let byte = if Some(*session) == self.changed_key {
                "bb"
            } else {
                "aa"
            };
            Ok(format!("SHA256:{}", [byte; 32].join(":")))
        }

        fn authenticate(
            &mut self,
            session: &i64,
            hop: &SshIdentityHop,
            material: Option<SshCredentialMaterial>,
        ) -> Result<(), AppError> {
            assert_eq!(*session, hop.server_id);
            match (hop.auth_type.as_str(), material) {
                ("password", Some(SshCredentialMaterial::Password { password })) => {
                    assert!(password == PASSWORD);
                }
                (
                    "key",
                    Some(SshCredentialMaterial::KeyText {
                        private_key_text,
                        passphrase,
                    }),
                ) => {
                    assert!(
                        private_key_text == KEY_TEXT && passphrase.as_deref() == Some(PASSPHRASE)
                    );
                }
                ("agent", None) => {}
                _ => panic!("unexpected material for fixture hop"),
            }
            self.events.push(Event::Authenticate(hop.server_id));
            Ok(())
        }
    }

    fn saved_route(db: &Database) -> (i64, i64, MemoryProvider) {
        let root = add(db, "root", "key", None);
        let target = add(db, "target", "password", Some(root));
        let (root_account, root_payload) = envelope(
            db,
            root,
            json!({"method": "key_text", "private_key_text": KEY_TEXT, "passphrase": PASSPHRASE}),
        );
        let (target_account, target_payload) = envelope(db, target, password_material());
        let provider = MemoryProvider {
            entries: HashMap::from([
                (root_account, root_payload.to_string()),
                (target_account, target_payload.to_string()),
            ]),
            ..Default::default()
        };
        (root, target, provider)
    }

    #[test]
    fn direct_password_and_agent_verify_before_auth() {
        use Event::*;
        let db = db();
        let id = add(&db, "direct", "password", None);
        let (account, payload) = envelope(&db, id, password_material());
        let provider = MemoryProvider {
            entries: HashMap::from([(account, payload.to_string())]),
            ..Default::default()
        };
        let mut transport = FakeTransport::new(&provider, 1);
        assert_eq!(transport.connect(&db, id).expect("direct route"), id);
        assert_eq!(
            transport.events,
            [Handshake(None, id), Fingerprint(id), Authenticate(id)]
        );

        let agent = add(&db, "agent", "agent", None);
        provider.reads.borrow_mut().clear();
        let mut transport = FakeTransport::new(&provider, 0);
        assert_eq!(transport.connect(&db, agent).expect("agent route"), agent);
        assert_eq!(
            transport.events,
            [
                Handshake(None, agent),
                Fingerprint(agent),
                Authenticate(agent)
            ]
        );
        assert!(provider.reads.borrow().is_empty());
    }

    #[test]
    fn preflight_reads_both_hops_before_root_handshake_and_authenticates_in_order() {
        use Event::*;
        let db = db();
        let (root, target, provider) = saved_route(&db);
        let mut transport = FakeTransport::new(&provider, 2);

        assert_eq!(
            transport.connect(&db, target).expect("two-hop route"),
            target
        );
        assert_eq!(
            transport.events,
            [
                Handshake(None, root),
                Fingerprint(root),
                Authenticate(root),
                Handshake(Some(root), target),
                Fingerprint(target),
                Authenticate(target),
            ],
        );
    }

    #[test]
    fn changed_root_key_stops_before_any_auth_or_target_handshake() {
        use Event::*;
        let db = db();
        let (root, target, provider) = saved_route(&db);
        let mut transport = FakeTransport::new(&provider, 2);
        transport.changed_key = Some(root);

        let error = transport
            .connect(&db, target)
            .expect_err("deny changed root");
        assert!(error.to_string().contains("主机指纹已变化"));
        assert_eq!(transport.events, [Handshake(None, root), Fingerprint(root)]);
    }

    #[test]
    fn invalid_route_stops_before_any_provider_or_transport_call() {
        let db = db();
        let (root, target, provider) = saved_route(&db);
        let mut transport = FakeTransport::new(&provider, 0);
        assert!(matches!(
            transport.connect(&db, target + 1),
            Err(AppError::NotFound(_))
        ));

        confirm(&db, root, "zz");
        let error = transport
            .connect(&db, target)
            .expect_err("deny unconfirmed root");
        assert!(error.to_string().contains("确认主机公钥指纹"));
        assert!(provider.reads.borrow().is_empty());
        assert!(transport.events.is_empty());
    }

    #[test]
    fn rejected_payloads_and_provider_errors_emit_only_safe_command_errors() {
        let db = db();
        let (root, target, mut provider) = saved_route(&db);
        let (root_account, root_payload) = envelope(&db, root, password_material());
        let mut stale = root_payload.clone();
        stale["route_digest"] = json!(RAW_PAYLOAD);
        let mut unknown = root_payload;
        unknown["version"] = json!(99);
        for (payload, provider_error, code, reads) in [
            (None, None, "SSH_CREDENTIAL_REBIND_REQUIRED", 2),
            (
                Some(stale.to_string()),
                None,
                "SSH_CREDENTIAL_REBIND_REQUIRED",
                2,
            ),
            (
                Some(unknown.to_string()),
                None,
                "SSH_CREDENTIAL_REBIND_REQUIRED",
                2,
            ),
            (
                Some(RAW_PAYLOAD.to_owned()),
                None,
                "SSH_CREDENTIAL_REBIND_REQUIRED",
                2,
            ),
            (None, Some(ProviderReadError::Unavailable), "INTERNAL", 1),
        ] {
            provider.reads.get_mut().clear();
            provider.entries.remove(&root_account);
            provider.error = provider_error;
            if let Some(payload) = payload {
                provider.entries.insert(root_account.clone(), payload);
            }

            let mut transport = FakeTransport::new(&provider, 0);
            let error = transport
                .connect(&db, target)
                .expect_err("deny unsafe credentials");
            assert_eq!(provider.reads.borrow().len(), reads);
            assert!(transport.events.is_empty());
            let command_error = CommandError::from(error);
            assert_eq!(command_error.code, code);
            let serialized = serde_json::to_string(&command_error).expect("serialize rejection");
            for marker in [
                PASSWORD,
                KEY_TEXT,
                KEY_PATH,
                PASSPHRASE,
                RAW_PAYLOAD,
                PROVIDER_DETAIL,
            ] {
                assert!(!serialized.contains(marker));
            }
        }
    }
}

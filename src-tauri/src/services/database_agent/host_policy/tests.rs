use super::*;

const OPERATIONS: &[ReadOperation] = &[
    ReadOperation::TestConnection,
    ReadOperation::ListNamespaces,
    ReadOperation::ListObjects,
    ReadOperation::InspectObject,
    ReadOperation::ReadRows,
];
const CAPABILITIES: &[Capability] = &[
    Capability::TestConnection,
    Capability::ListNamespaces,
    Capability::ListObjects,
    Capability::InspectObject,
    Capability::ReadRows,
];
const NAMESPACE: &str = "合成.Sales";
const NAME: &str = " Order \"Line\".v1 ";
const CURSOR: &str = "cur_21436587-1234-4234-8234-123456789abc";
const OTHER_CURSOR: &str = "cur_21436587-1234-4234-8234-123456789abd";

struct Fixture {
    now: Instant,
    subject: AuthenticatedSubject<'static>,
    scope: AuthorizationScope,
    snapshot: ConnectionSnapshot<'static>,
    adapter: AdapterReadCapabilities<'static>,
}

impl Fixture {
    fn new() -> Self {
        let now = Instant::now();
        let version = ConnectionVersion {
            id: 21,
            config_generation: generation(4),
            credential_generation: generation(7),
        };
        Self {
            now,
            subject: AuthenticatedSubject {
                id: "synthetic-subject",
                permissions: OPERATIONS,
                valid_until: now + Duration::from_secs(60),
            },
            scope: scope(
                OPERATIONS,
                &[NAMESPACE, "other"],
                &[(NAMESPACE, NAME), ("other", NAME)],
            ),
            snapshot: ConnectionSnapshot {
                version,
                saved_capabilities: CAPABILITIES,
                max_page_size: 40,
            },
            adapter: AdapterReadCapabilities {
                connection: version,
                verified: CAPABILITIES,
            },
        }
    }

    fn policy(&self) -> ResourcePolicy<'_> {
        ResourcePolicy {
            subject_id: self.subject.id,
            connection: self.snapshot.version,
            scope: &self.scope,
            valid_until: self.now + Duration::from_secs(30),
        }
    }

    fn request(&self, operation: ReadOperation, target: ReadTarget) -> ReadRequest {
        ReadRequest {
            connection_id: self.snapshot.version.id,
            operation,
            target,
            page: (operation != ReadOperation::TestConnection).then(|| page(20, None)),
            budget: 10_000.try_into().expect("合成预算"),
            started_at: self.now,
        }
    }

    fn evaluate(&self, request: ReadRequest) -> Result<FrozenReadScope, ReadDenial> {
        self.evaluate_with(&self.policy(), request, None, self.now)
    }

    fn evaluate_with(
        &self,
        policy: &ResourcePolicy<'_>,
        request: ReadRequest,
        cursor: Option<&VerifiedCursorContext<'_>>,
        now: Instant,
    ) -> Result<FrozenReadScope, ReadDenial> {
        evaluate(
            &self.subject,
            policy,
            &self.snapshot,
            &self.adapter,
            request,
            cursor,
            now,
        )
    }
}

fn generation(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("合成代次")
}

fn scope(
    operations: &[ReadOperation],
    namespaces: &[&str],
    objects: &[(&str, &str)],
) -> AuthorizationScope {
    AuthorizationScope::new(
        operations.iter().copied(),
        namespaces.iter().map(|name| (*name).to_owned()),
        objects
            .iter()
            .map(|(namespace, name)| (namespace.to_string(), name.to_string())),
    )
    .expect("合成策略")
}

fn object(namespace: &str, name: &str) -> ReadTarget {
    ReadTarget::object(namespace, name).expect("合成对象")
}

fn page(limit: u16, cursor: Option<&str>) -> PageParams {
    PageParams {
        limit: limit.try_into().expect("合成页大小"),
        cursor: cursor.map(|value| value.to_owned().try_into().expect("合成游标")),
    }
}

#[test]
fn policy_freezes_each_supported_operation_and_only_its_visible_scope() {
    let fixture = Fixture::new();
    for (operation, target, namespaces, objects) in [
        (
            ReadOperation::TestConnection,
            ReadTarget::Connection,
            &[][..],
            &[][..],
        ),
        (
            ReadOperation::ListNamespaces,
            ReadTarget::Connection,
            &[NAMESPACE, "other"],
            &[],
        ),
        (
            ReadOperation::ListObjects,
            ReadTarget::namespace(NAMESPACE).expect("合成命名空间"),
            &[NAMESPACE],
            &[(NAMESPACE, NAME)],
        ),
        (
            ReadOperation::InspectObject,
            object(NAMESPACE, NAME),
            &[],
            &[(NAMESPACE, NAME)],
        ),
        (
            ReadOperation::ReadRows,
            object(NAMESPACE, NAME),
            &[],
            &[(NAMESPACE, NAME)],
        ),
    ] {
        let frozen = fixture
            .evaluate(fixture.request(operation, target.clone()))
            .expect("合成授权应允许");
        let binding = frozen.binding();
        assert_eq!(binding.subject_id, fixture.subject.id);
        assert!(binding.connection == fixture.snapshot.version);
        assert_eq!(binding.operation, operation);
        assert_eq!(binding.target, target);
        // 冻结列表范围会排序，同一集合的策略顺序不应影响续页。
        let mut namespaces = namespaces.to_vec();
        namespaces.sort_unstable();
        assert_eq!(binding.scope, scope(&[operation], &namespaces, objects));
        assert_eq!(
            binding.authorization_expires_at,
            fixture.policy().valid_until
        );
        assert_eq!(frozen.deadline(), fixture.now + Duration::from_secs(10));
        assert_eq!(
            frozen.page().map(|page| u16::from(page.limit)),
            (operation != ReadOperation::TestConnection).then_some(20)
        );
    }
}

#[test]
fn policy_denies_subject_connection_and_snapshot_mismatches() {
    let mut fixture = Fixture::new();
    let request = || fixture.request(ReadOperation::ReadRows, object(NAMESPACE, NAME));
    let mut policy = fixture.policy();
    policy.subject_id = "other-subject";
    assert_eq!(
        fixture
            .evaluate_with(&policy, request(), None, fixture.now)
            .err(),
        Some(ReadDenial::SubjectMismatch)
    );
    let mut policy = fixture.policy();
    policy.connection.id += 1;
    assert_eq!(
        fixture
            .evaluate_with(&policy, request(), None, fixture.now)
            .err(),
        Some(ReadDenial::ConnectionMismatch)
    );
    for id in [-1, 0, fixture.snapshot.version.id + 1] {
        let mut request = request();
        request.connection_id = id;
        assert_eq!(
            fixture.evaluate(request).err(),
            Some(ReadDenial::ConnectionMismatch)
        );
    }
    let mut policy = fixture.policy();
    policy.connection.config_generation = generation(5);
    assert_eq!(
        fixture
            .evaluate_with(&policy, request(), None, fixture.now)
            .err(),
        Some(ReadDenial::SnapshotMismatch)
    );
    let request = request();
    fixture.adapter.connection.credential_generation = generation(8);
    assert_eq!(
        fixture.evaluate(request).err(),
        Some(ReadDenial::SnapshotMismatch)
    );
}

#[test]
fn policy_requires_each_permission_and_capability_source() {
    let mut fixture = Fixture::new();
    let request =
        |fixture: &Fixture| fixture.request(ReadOperation::ReadRows, object(NAMESPACE, NAME));
    fixture.subject.permissions = &[ReadOperation::InspectObject];
    assert_eq!(
        fixture.evaluate(request(&fixture)).err(),
        Some(ReadDenial::ScopeDenied)
    );
    fixture.subject.permissions = OPERATIONS;
    let mut policy = fixture.policy();
    let denied_scope = scope(
        &[ReadOperation::InspectObject],
        &[NAMESPACE],
        &[(NAMESPACE, NAME)],
    );
    policy.scope = &denied_scope;
    assert_eq!(
        fixture
            .evaluate_with(&policy, request(&fixture), None, fixture.now)
            .err(),
        Some(ReadDenial::ScopeDenied)
    );

    fixture.snapshot.saved_capabilities = &[Capability::InspectObject];
    assert_eq!(
        fixture.evaluate(request(&fixture)).err(),
        Some(ReadDenial::CapabilityUnavailable)
    );
    fixture.snapshot.saved_capabilities = CAPABILITIES;
    fixture.adapter.verified = &[];
    assert_eq!(
        fixture.evaluate(request(&fixture)).err(),
        Some(ReadDenial::CapabilityUnavailable)
    );
}

#[test]
fn policy_checks_authorization_expiry_and_budget_with_injected_time() {
    let mut fixture = Fixture::new();
    let request =
        |fixture: &Fixture| fixture.request(ReadOperation::TestConnection, ReadTarget::Connection);
    let mut policy = fixture.policy();
    policy.valid_until = fixture.now + Duration::from_secs(3);
    let before_expiry = policy.valid_until - Duration::from_millis(1);
    let frozen = fixture
        .evaluate_with(&policy, request(&fixture), None, before_expiry)
        .expect("预算受授权有效期约束");
    assert_eq!(frozen.deadline(), policy.valid_until);
    assert_eq!(
        fixture
            .evaluate_with(&policy, request(&fixture), None, policy.valid_until)
            .err(),
        Some(ReadDenial::AuthorizationExpired)
    );
    let policy = fixture.policy();
    assert_eq!(
        fixture
            .evaluate_with(
                &policy,
                request(&fixture),
                None,
                fixture.now + Duration::from_secs(10)
            )
            .err(),
        Some(ReadDenial::BudgetExpired)
    );
    assert_eq!(
        fixture
            .evaluate_with(
                &policy,
                request(&fixture),
                None,
                fixture.now - Duration::from_millis(1)
            )
            .err(),
        Some(ReadDenial::BudgetExpired)
    );
    fixture.subject.valid_until = fixture.now;
    assert_eq!(
        fixture.evaluate(request(&fixture)).err(),
        Some(ReadDenial::AuthorizationExpired)
    );
}

#[test]
fn target_requires_the_exact_shape_and_object_grant() {
    let mut fixture = Fixture::new();
    for (operation, target) in [
        (ReadOperation::TestConnection, object(NAMESPACE, NAME)),
        (
            ReadOperation::ListNamespaces,
            ReadTarget::Namespace(NAMESPACE.into()),
        ),
        (ReadOperation::ListObjects, ReadTarget::Connection),
        (
            ReadOperation::InspectObject,
            ReadTarget::Namespace(NAMESPACE.into()),
        ),
        (ReadOperation::ReadRows, ReadTarget::Connection),
    ] {
        assert_eq!(
            fixture.evaluate(fixture.request(operation, target)).err(),
            Some(ReadDenial::InvalidTarget)
        );
    }
    for (operation, target) in [
        (
            ReadOperation::ListObjects,
            ReadTarget::Namespace("ungranted".into()),
        ),
        (ReadOperation::ReadRows, object(NAMESPACE, "ungranted")),
        (ReadOperation::InspectObject, object("ungranted", NAME)),
    ] {
        assert_eq!(
            fixture.evaluate(fixture.request(operation, target)).err(),
            Some(ReadDenial::ScopeDenied)
        );
    }
    fixture.scope = scope(OPERATIONS, &[NAMESPACE], &[]);
    let frozen = fixture
        .evaluate(fixture.request(
            ReadOperation::ListObjects,
            ReadTarget::Namespace(NAMESPACE.into()),
        ))
        .expect("列表可见对象集合为空");
    assert!(!frozen.binding().scope.contains_object(NAMESPACE, NAME));
    assert_eq!(
        fixture
            .evaluate(fixture.request(ReadOperation::ReadRows, object(NAMESPACE, NAME)))
            .err(),
        Some(ReadDenial::ScopeDenied)
    );
}

#[test]
fn target_preserves_literal_identifiers_and_rejects_malformed_values() {
    let fixture = Fixture::new();
    let operation = ReadOperation::ReadRows;
    let frozen = fixture
        .evaluate(fixture.request(operation, object(NAMESPACE, NAME)))
        .expect("保留点、引号、空格和多字节字符");
    assert_eq!(frozen.binding().target, object(NAMESPACE, NAME));
    for (namespace, name) in [
        ("合成.sales", NAME),
        (NAMESPACE, NAME.trim()),
        ("合成", "Sales. Order \"Line\".v1 "),
    ] {
        assert_eq!(
            fixture
                .evaluate(fixture.request(operation, object(namespace, name)))
                .err(),
            Some(ReadDenial::ScopeDenied)
        );
    }
    for name in [String::new(), "  ".into(), "x\0y".into(), "界".repeat(86)] {
        let target = ReadTarget::Object {
            namespace: NAMESPACE.into(),
            name,
        };
        assert_eq!(
            fixture.evaluate(fixture.request(operation, target)).err(),
            Some(ReadDenial::InvalidTarget)
        );
    }
    let max = "界".repeat(85) + "x";
    let scope = scope(OPERATIONS, &[NAMESPACE], &[(NAMESPACE, &max)]);
    let mut policy = fixture.policy();
    policy.scope = &scope;
    assert!(fixture
        .evaluate_with(
            &policy,
            fixture.request(operation, object(NAMESPACE, &max)),
            None,
            fixture.now
        )
        .is_ok());
}

#[test]
fn page_requires_shape_and_enforces_wire_and_host_bounds() {
    use crate::database_agent_protocol::{PageLimit, MAX_PAGE_SIZE, MAX_TIMEOUT_MS};

    let mut fixture = Fixture::new();
    let mut request = fixture.request(ReadOperation::TestConnection, ReadTarget::Connection);
    request.page = Some(page(1, None));
    assert_eq!(
        fixture.evaluate(request).err(),
        Some(ReadDenial::InvalidPagination)
    );
    let operation = ReadOperation::ListNamespaces;
    let mut request = fixture.request(operation, ReadTarget::Connection);
    request.page = None;
    assert_eq!(
        fixture.evaluate(request).err(),
        Some(ReadDenial::InvalidPagination)
    );
    for (max, limit, allowed) in [
        (40, 1, true),
        (40, 40, true),
        (40, 41, false),
        (0, 1, false),
        (201, MAX_PAGE_SIZE, true),
    ] {
        fixture.snapshot.max_page_size = max;
        let mut request = fixture.request(operation, ReadTarget::Connection);
        request.page = Some(page(limit, None));
        let result = fixture.evaluate(request);
        if allowed {
            let frozen = result.expect("合成分页上限内");
            assert_eq!(frozen.page().map(|page| u16::from(page.limit)), Some(limit));
        } else {
            assert_eq!(result.err(), Some(ReadDenial::InvalidPagination));
        }
    }
    assert!(PageLimit::try_from(0).is_err());
    assert!(PageLimit::try_from(MAX_PAGE_SIZE + 1).is_err());
    assert!(TimeoutMs::try_from(0).is_err());
    assert!(TimeoutMs::try_from(MAX_TIMEOUT_MS + 1).is_err());
}

#[test]
fn page_requires_matching_internal_cursor_and_uses_its_expiry() {
    let fixture = Fixture::new();
    let request = |cursor| {
        let mut request = fixture.request(ReadOperation::ReadRows, object(NAMESPACE, NAME));
        request.page = Some(page(10, cursor));
        request
    };
    let origin = fixture.evaluate(request(None)).expect("合成首页");
    let expires = fixture.now + Duration::from_secs(3);
    let verified = VerifiedCursorContext::from_verified(
        CURSOR.to_owned().try_into().expect("合成游标"),
        &origin,
        expires,
    );
    assert_eq!(
        fixture.evaluate(request(Some(CURSOR))).err(),
        Some(ReadDenial::CursorBindingInvalid)
    );
    for (cursor, now) in [
        (None, fixture.now),
        (Some(OTHER_CURSOR), fixture.now),
        (Some(CURSOR), expires),
    ] {
        assert_eq!(
            fixture
                .evaluate_with(&fixture.policy(), request(cursor), Some(&verified), now)
                .err(),
            Some(ReadDenial::CursorBindingInvalid)
        );
    }
    let mut continuation = request(Some(CURSOR));
    continuation.page = Some(page(5, Some(CURSOR)));
    let frozen = fixture
        .evaluate_with(
            &fixture.policy(),
            continuation,
            Some(&verified),
            expires - Duration::from_millis(1),
        )
        .expect("重新授权后的合成续页");
    assert_eq!(frozen.deadline(), expires);
    assert_eq!(frozen.page().map(|page| u16::from(page.limit)), Some(5));
}

#[test]
fn page_rejects_cross_subject_connection_generation_action_target_and_scope() {
    let mut fixture = Fixture::new();
    let new_request = |fixture: &Fixture, operation, target| {
        let mut request = fixture.request(operation, target);
        request.page = Some(page(20, Some(CURSOR)));
        request
    };
    let operation = ReadOperation::ReadRows;
    let origin = fixture
        .evaluate(fixture.request(operation, object(NAMESPACE, NAME)))
        .expect("合成首页");
    let verified = VerifiedCursorContext::from_verified(
        CURSOR.to_owned().try_into().expect("合成游标"),
        &origin,
        fixture.now + Duration::from_secs(15),
    );
    for (operation, target) in [
        (ReadOperation::InspectObject, object(NAMESPACE, NAME)),
        (operation, object("other", NAME)),
    ] {
        assert_eq!(
            fixture
                .evaluate_with(
                    &fixture.policy(),
                    new_request(&fixture, operation, target),
                    Some(&verified),
                    fixture.now
                )
                .err(),
            Some(ReadDenial::CursorBindingInvalid)
        );
    }
    let mut policy = fixture.policy();
    policy.valid_until += Duration::from_secs(1);
    assert_eq!(
        fixture
            .evaluate_with(
                &policy,
                new_request(&fixture, operation, object(NAMESPACE, NAME)),
                Some(&verified),
                fixture.now
            )
            .err(),
        Some(ReadDenial::CursorBindingInvalid)
    );

    let original_version = fixture.snapshot.version;
    for version in [
        ConnectionVersion {
            id: original_version.id + 1,
            ..original_version
        },
        ConnectionVersion {
            config_generation: generation(5),
            ..original_version
        },
        ConnectionVersion {
            credential_generation: generation(8),
            ..original_version
        },
    ] {
        fixture.snapshot.version = version;
        fixture.adapter.connection = version;
        assert_eq!(
            fixture
                .evaluate_with(
                    &fixture.policy(),
                    new_request(&fixture, operation, object(NAMESPACE, NAME)),
                    Some(&verified),
                    fixture.now
                )
                .err(),
            Some(ReadDenial::CursorBindingInvalid)
        );
    }
    fixture.snapshot.version = original_version;
    fixture.adapter.connection = original_version;
    fixture.subject.id = "another-synthetic-subject";
    assert_eq!(
        fixture
            .evaluate_with(
                &fixture.policy(),
                new_request(&fixture, operation, object(NAMESPACE, NAME)),
                Some(&verified),
                fixture.now
            )
            .err(),
        Some(ReadDenial::CursorBindingInvalid)
    );

    let list = ReadOperation::ListNamespaces;
    let origin = fixture
        .evaluate(fixture.request(list, ReadTarget::Connection))
        .expect("列表首页");
    let verified = VerifiedCursorContext::from_verified(
        CURSOR.to_owned().try_into().expect("合成游标"),
        &origin,
        fixture.now + Duration::from_secs(15),
    );
    fixture.scope = scope(OPERATIONS, &["other", NAMESPACE, NAMESPACE], &[]);
    assert!(fixture
        .evaluate_with(
            &fixture.policy(),
            new_request(&fixture, list, ReadTarget::Connection),
            Some(&verified),
            fixture.now
        )
        .is_ok());
    fixture.scope = scope(OPERATIONS, &["other"], &[]);
    assert_eq!(
        fixture
            .evaluate_with(
                &fixture.policy(),
                new_request(&fixture, list, ReadTarget::Connection),
                Some(&verified),
                fixture.now
            )
            .err(),
        Some(ReadDenial::CursorBindingInvalid)
    );
}

//! 逐次确认与连接授权、审计首写各自独立。当前只有合成宿主可构造来源与确认证明。

use super::{BoundAuthority, ConnectionVersion, Grant, Instant, ReadOperation, ReadTarget, Uuid};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Authority {
    subject: String,
    audit_subject: i64,
    requirement: Requirement,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Requirement {
    Denied,
    PerRequest,
    TwoApprovers,
}

impl Authority {
    pub(super) fn allows(&self, subject: &str, audit_subject: i64) -> bool {
        self.requirement == Requirement::PerRequest
            && self.subject == subject
            && self.audit_subject == audit_subject
    }

    #[cfg(test)]
    pub(super) fn fixture(requirement: Requirement) -> Self {
        Self {
            subject: "fixture-subject".into(),
            audit_subject: 1,
            requirement,
        }
    }
}

// 精确 Topic 只走进程内审批通道，不能使用审计摘要替代原值比较。
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Request {
    pub(super) id: Uuid,
    pub(super) audit_subject: i64,
    pub(super) subject: String,
    pub(super) version: ConnectionVersion,
    pub(super) operation: ReadOperation,
    pub(super) target: ReadTarget,
    pub(super) duration_ms: u64,
    pub(super) authorization_expires_at: Instant,
    pub(super) deadline: Instant,
}

impl Request {
    pub(super) fn for_grant(grant: &Grant) -> Self {
        let binding = grant.scope.binding();
        Self {
            id: grant.request.id(),
            audit_subject: grant.audit_subject,
            subject: binding.subject_id.clone(),
            version: binding.connection,
            operation: binding.operation,
            target: binding.target.clone(),
            duration_ms: grant.request.duration_ms(),
            authorization_expires_at: binding.authorization_expires_at.into(),
            deadline: grant.deadline(),
        }
    }
}

/// 不可复制、不可反序列化。只有该次申请的独占响应端能够交回一次证明。
pub(super) struct Confirmation {
    request: Request,
    live: BoundAuthority,
}

impl Confirmation {
    #[cfg(test)]
    pub(super) fn fixture(request: Request, live: &BoundAuthority) -> Self {
        Self {
            request,
            live: live.clone(),
        }
    }

    pub(super) fn consume(self, expected: &Request, live: &BoundAuthority) -> bool {
        self.request == *expected
            && self.live.matches(live)
            && self
                .live
                .source
                .allows(&expected.subject, expected.audit_subject)
            && Instant::now() < expected.deadline
    }
}

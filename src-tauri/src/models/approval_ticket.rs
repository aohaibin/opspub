//! 仅限后端的审批输入。主体是稳定的人员标识，不能从显示名、会话或设置许可构造。
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Subject(Uuid);

impl Subject {
    pub(crate) fn id(self) -> String {
        self.0.to_string()
    }

    // 真实身份适配器接入前，生产代码没有构造主体的途径。
    #[cfg(test)]
    pub(crate) fn synthetic(id: Uuid) -> Self {
        assert!(!id.is_nil());
        Self(id)
    }
}

/// 后端服务身份。生产适配器接入前不提供外部构造路径。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ServiceId(Uuid);

impl ServiceId {
    pub(crate) fn id(self) -> String {
        self.0.to_string()
    }

    #[cfg(test)]
    pub(crate) fn synthetic(id: Uuid) -> Self {
        assert!(!id.is_nil());
        Self(id)
    }
}

/// 申请方同时携带身份类别和身份 ID，来源类型由此枚举派生。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Applicant {
    Person(Subject),
    BackendAiService(ServiceId),
}

impl Applicant {
    pub(crate) fn source_type(self) -> &'static str {
        match self {
            Self::Person(_) => "human",
            Self::BackendAiService(_) => "backend_ai",
        }
    }

    pub(crate) fn id(self) -> String {
        match self {
            Self::Person(subject) => subject.id(),
            Self::BackendAiService(service) => service.id(),
        }
    }

    pub(crate) fn audit_id(self) -> String {
        format!("{}:{}", self.source_type(), self.id())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Quorum {
    Single = 1,
    Dual = 2,
}

#[derive(Clone, Copy)]
pub(crate) enum Decision {
    Approve,
    Reject,
}

#[derive(Clone)]
pub(crate) struct TicketRequest {
    pub request_id: Uuid,
    pub requester: Applicant,
    pub action: ActionDigest,
    pub server_id: i64,
    pub asset_instance_id: String,
    pub policy_revision: String,
    // 由后端策略解析后给出，投票和领取不能改票数。
    pub quorum: Quorum,
}

#[derive(Clone, Copy)]
pub(crate) struct ActionDigest([u8; 32]);

impl ActionDigest {
    // 绑定动作类型和完整的规范化输入，审计和票据均不存命令原文。
    pub(crate) fn new(kind: &str, payload: &[u8]) -> Option<Self> {
        if kind.trim().is_empty() || payload.is_empty() {
            return None;
        }
        let mut hash = Sha256::new();
        hash.update((kind.len() as u64).to_be_bytes());
        hash.update(kind.as_bytes());
        hash.update(payload);
        Some(Self(hash.finalize().into()))
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.0
    }
}

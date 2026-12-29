//! 系统身份验证只确认一次具体意图，不代表已通过业务策略或可无限期授权。
use std::time::{Duration, Instant};

use tauri::AppHandle;
use uuid::Uuid;

use super::approval_policy::{ApprovalMode, ApprovalPolicy};

#[cfg(windows)]
mod monitor;
#[cfg(windows)]
mod platform;
#[cfg(test)]
mod tests;

const PROMPT_LIMIT: Duration = Duration::from_secs(60);
const PROOF_LIMIT: Duration = Duration::from_secs(5);
// 耗时的 SID 复核必须在事务外完成。若此后写锁排队，不允许沿用陈旧的实时快照。
const COMMIT_LIMIT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum IdentityError {
    #[error("当前系统不支持本机身份验证")]
    Unsupported,
    #[error("系统身份验证不可用，请检查 Windows Hello 设置")]
    Unavailable,
    #[error("请在本机活动用户会话中从 OpsPub 主窗口进行验证")]
    NotInteractive,
    #[error("系统身份验证正在进行，请稍后再试")]
    Busy,
    #[error("已取消系统身份验证")]
    Canceled,
    #[error("系统身份验证未通过")]
    Rejected,
    #[error("系统身份验证超时，请重新确认")]
    Timeout,
    #[error("验证对象已改变，请重新确认")]
    Changed,
}

#[derive(PartialEq, Eq, Clone, Copy)]
struct Setting(ApprovalMode, bool);

impl From<&ApprovalPolicy> for Setting {
    fn from(policy: &ApprovalPolicy) -> Self {
        Self(policy.mode, policy.production_double_approval)
    }
}

impl Setting {
    fn description(self) -> String {
        let mode = match self.0 {
            ApprovalMode::Single => "单人",
            ApprovalMode::Dual => "双人",
            ApprovalMode::Adaptive => "智能分级",
        };
        let production = if self.1 { "开" } else { "关" };
        format!("{mode}（普通生产操作双人复核：{production}）")
    }
}

// 请求编号和系统提示均由 Rust 生成。即便变更值相同，两次请求也不得共用证明。
#[derive(PartialEq, Eq)]
pub(super) struct PolicyChange {
    id: Uuid,
    before: Setting,
    after: Setting,
}

impl PolicyChange {
    pub(super) fn new(before: &ApprovalPolicy, after: &ApprovalPolicy) -> Self {
        Self {
            id: Uuid::new_v4(),
            before: before.into(),
            after: after.into(),
        }
    }

    fn message(&self) -> String {
        format!(
            "OpsPub 更改审批策略：从{}改为{}。仅确认本次更改。",
            self.before.description(),
            self.after.description()
        )
    }

    pub(super) async fn verify(&self, app: &AppHandle) -> Result<PolicyProof, IdentityError> {
        #[cfg(windows)]
        {
            let deadline = Instant::now() + PROMPT_LIMIT;
            let verification = platform::verify(app, self.message(), deadline);
            self.collect(verification, deadline).await
        }
        #[cfg(not(windows))]
        {
            let _ = app;
            Err(IdentityError::Unsupported)
        }
    }

    async fn collect(
        &self,
        verification: impl std::future::Future<
            Output = Result<(Session, Instant, Session), IdentityError>,
        >,
        deadline: Instant,
    ) -> Result<PolicyProof, IdentityError> {
        let (before, verified_at, after) = tokio::time::timeout_at(deadline.into(), verification)
            .await
            .map_err(|_| IdentityError::Timeout)??;
        self.issue(before, verified_at, after, deadline)
    }

    fn issue(
        &self,
        before: Session,
        verified_at: Instant,
        after: Session,
        deadline: Instant,
    ) -> Result<PolicyProof, IdentityError> {
        let expires = (verified_at + PROOF_LIMIT).min(deadline);
        if Instant::now() >= expires {
            return Err(IdentityError::Timeout);
        }
        if before != after {
            return Err(IdentityError::Changed);
        }
        Ok(PolicyProof {
            request: self.id,
            session: before,
            expires,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WindowStamp {
    window: usize,
    generation: u64,
}

impl WindowStamp {
    fn check(self, observed: Result<Self, IdentityError>) -> Result<(), IdentityError> {
        if self != observed? {
            return Err(IdentityError::Changed);
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct Session {
    stamp: WindowStamp,
    console: u32,
    logon_time: i64,
    subject: String,
}

// 故意不实现 Clone、Serialize 和 Deserialize；成功或失败都消耗所有权。
pub(super) struct PolicyProof {
    request: Uuid,
    session: Session,
    expires: Instant,
}

impl PolicyProof {
    /// 在事务外复读当前控制台、用户 SID、登录时间、窗口及会话变更代次。
    pub(super) async fn recheck(self, app: &AppHandle) -> Result<CommitPermit, IdentityError> {
        #[cfg(windows)]
        {
            if Instant::now() >= self.expires {
                return Err(IdentityError::Timeout);
            }
            let (live, checked_at) = tokio::time::timeout_at(
                self.expires.into(),
                platform::session(app.clone(), self.session.stamp),
            )
            .await
            .map_err(|_| IdentityError::Timeout)??;
            self.ready(live, checked_at)
        }
        #[cfg(not(windows))]
        {
            let _ = app;
            Err(IdentityError::Unsupported)
        }
    }

    fn ready(self, live: Session, checked_at: Instant) -> Result<CommitPermit, IdentityError> {
        if self.session != live {
            return Err(IdentityError::Changed);
        }
        let expires = self.expires.min(checked_at + COMMIT_LIMIT);
        if Instant::now() >= expires {
            return Err(IdentityError::Timeout);
        }
        Ok(CommitPermit {
            proof: self,
            expires,
        })
    }
}

pub(super) struct CommitPermit {
    proof: PolicyProof,
    expires: Instant,
}

impl CommitPermit {
    /// 短事务内复读策略后、写入前消费。不等待 UI 消息或调用可能访问域控的 API。
    pub(super) fn consume(
        self,
        change: &PolicyChange,
        current: &ApprovalPolicy,
        proposed: &ApprovalPolicy,
    ) -> Result<String, IdentityError> {
        #[cfg(windows)]
        {
            self.consume_checked(change, current, proposed, monitor::current)
        }
        #[cfg(not(windows))]
        {
            let _ = (change, current, proposed);
            Err(IdentityError::Unsupported)
        }
    }

    fn consume_checked(
        self,
        change: &PolicyChange,
        current: &ApprovalPolicy,
        proposed: &ApprovalPolicy,
        check: impl FnOnce(&Session) -> Result<WindowStamp, IdentityError>,
    ) -> Result<String, IdentityError> {
        if self.proof.request != change.id
            || Setting::from(current) != change.before
            || Setting::from(proposed) != change.after
        {
            return Err(IdentityError::Changed);
        }
        let session = self.proof.session;
        session.stamp.check(check(&session))?;
        if Instant::now() >= self.expires {
            return Err(IdentityError::Timeout);
        }
        Ok(session.subject)
    }
}

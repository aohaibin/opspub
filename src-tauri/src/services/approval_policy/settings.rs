//! 策略变更只接受本地主窗口的完整意图，不把身份、证明或任意审计文本交给调用方。
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{ipc::InvokeBody, ipc::Request, Manager, Url, WebviewWindow};
use uuid::Uuid;

use super::{ApprovalMode, ApprovalPolicy, GatePolicy};
use crate::database::approval_policy::{ApprovalRows, PolicyUpdate};
use crate::database::Database;
use crate::error::{AppError, CommandError};
use crate::models::approval_policy::valid_revision;
use crate::services::approval_identity::{IdentityError, PolicyChange};

#[cfg(test)]
mod tests;

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct PolicySettings {
    #[serde(flatten)]
    policy: ApprovalPolicy,
    revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    input: Proposed,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Proposed {
    mode: String,
    production_double_approval: bool,
    revision: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Failure {
    Source,
    Invalid,
    Damaged,
    Conflict,
    Storage,
    Audit,
    Auth(IdentityError),
}

impl Failure {
    fn code(&self) -> &'static str {
        match self {
            Self::Source => "APPROVAL_SOURCE_DENIED",
            Self::Invalid => "APPROVAL_POLICY_INVALID",
            Self::Damaged => "APPROVAL_POLICY_DAMAGED",
            Self::Conflict => "APPROVAL_POLICY_CONFLICT",
            Self::Storage => "APPROVAL_POLICY_STORAGE",
            Self::Audit => "APPROVAL_POLICY_AUDIT_FAILED",
            Self::Auth(error) => match error {
                IdentityError::Unsupported => "APPROVAL_AUTH_UNSUPPORTED",
                IdentityError::Unavailable => "APPROVAL_AUTH_UNAVAILABLE",
                IdentityError::NotInteractive => "APPROVAL_AUTH_NOT_INTERACTIVE",
                IdentityError::Busy => "APPROVAL_AUTH_BUSY",
                IdentityError::Canceled => "APPROVAL_AUTH_CANCELED",
                IdentityError::Rejected => "APPROVAL_AUTH_REJECTED",
                IdentityError::Timeout => "APPROVAL_AUTH_TIMEOUT",
                IdentityError::Changed => "APPROVAL_AUTH_CHANGED",
            },
        }
    }
}

impl From<Failure> for CommandError {
    fn from(err: Failure) -> Self {
        Self {
            code: err.code().into(),
            message: match err {
                Failure::Source => "请在 OpsPub 本地主窗口操作审批策略".into(),
                Failure::Invalid => "审批策略参数无效".into(),
                Failure::Damaged => "已有审批配置无效，请先检查本地配置".into(),
                Failure::Conflict => "审批策略已变化，请刷新后重新确认".into(),
                Failure::Storage => "审批策略读取或保存失败，请检查本地存储与审计日志".into(),
                Failure::Audit => "审批策略未更改，且无法记录失败审计".into(),
                Failure::Auth(error) => error.to_string(),
            },
        }
    }
}

impl From<AppError> for Failure {
    fn from(_: AppError) -> Self {
        // SQLite 异常可能包含本地路径和原始值，不透传到错误或失败审计。
        Self::Storage
    }
}

fn trusted_page(label: &str, page: &Url, origin: Option<&str>, expected: &str) -> bool {
    label == "main"
        && page.username().is_empty()
        && page.password().is_none()
        && matches!(page.path(), "" | "/" | "/index.html")
        && !page.fragment().is_some_and(|s| s.starts_with("/detached/"))
        && page.query().is_none()
        && Url::parse(expected).is_ok_and(|base| {
            page.scheme() == base.scheme()
                && page.host_str() == base.host_str()
                && page.port() == base.port()
        })
        && (!cfg!(windows) || origin.is_some())
        && origin.is_none_or(|origin| origin == expected)
}

fn require_main(window: &WebviewWindow, request: &Request<'_>) -> Result<(), Failure> {
    // 调用者由 Tauri 注入。生产包不接受 Vite 来源，开发时仅认本项目固定的本机地址。
    let expected = if cfg!(debug_assertions) && tauri::is_dev() {
        "http://localhost:1420"
    } else if cfg!(windows) {
        "http://tauri.localhost"
    } else {
        "tauri://localhost"
    };
    let page = window.url().map_err(|_| Failure::Source)?;
    let values = request.headers().get_all("origin");
    let mut origins = values.iter();
    let origin = origins
        .next()
        .map(|v| v.to_str())
        .transpose()
        .map_err(|_| Failure::Source)?;
    if origins.next().is_some() || !trusted_page(window.label(), &page, origin, expected) {
        return Err(Failure::Source);
    }
    #[cfg(windows)]
    {
        let main = window
            .app_handle()
            .get_webview_window("main")
            .ok_or(Failure::Source)?;
        if main.hwnd().map_err(|_| Failure::Source)?
            != window.hwnd().map_err(|_| Failure::Source)?
        {
            return Err(Failure::Source);
        }
    }
    Ok(())
}

fn decode(rows: ApprovalRows) -> Result<(PolicySettings, GatePolicy), Failure> {
    let gate = GatePolicy::parse(rows.gate.as_deref()).map_err(|_| Failure::Damaged)?;
    let policy =
        ApprovalPolicy::decode(rows.mode.as_deref(), &gate).map_err(|_| Failure::Damaged)?;
    let revision = match rows.revision {
        None => "0".into(),
        Some(raw) if valid_revision(&raw) => raw,
        Some(_) => return Err(Failure::Damaged),
    };
    Ok((PolicySettings { policy, revision }, gate))
}

async fn read(db: Arc<Database>) -> Result<PolicySettings, Failure> {
    tokio::task::spawn_blocking(move || decode(db.approval_rows()?).map(|(settings, _)| settings))
        .await
        .map_err(|_| Failure::Storage)?
}

pub(crate) async fn get(
    db: Arc<Database>,
    window: &WebviewWindow,
    request: &Request<'_>,
) -> Result<PolicySettings, CommandError> {
    require_main(window, request)?;
    read(db).await.map_err(Into::into)
}

fn parse(body: &InvokeBody) -> Result<PolicySettings, Failure> {
    let InvokeBody::Json(json) = body else {
        return Err(Failure::Invalid);
    };
    let Envelope { input } = Envelope::deserialize(json).map_err(|_| Failure::Invalid)?;
    let policy = ApprovalPolicy {
        mode: match input.mode.as_str() {
            "single" => ApprovalMode::Single,
            "dual" => ApprovalMode::Dual,
            "adaptive" => ApprovalMode::Adaptive,
            _ => return Err(Failure::Invalid),
        },
        production_double_approval: input.production_double_approval,
    };
    Ok(PolicySettings {
        policy,
        revision: input.revision,
    })
}

fn mode_name(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::Single => "single",
        ApprovalMode::Dual => "dual",
        ApprovalMode::Adaptive => "adaptive",
    }
}

struct Pending {
    before: PolicySettings,
    proposed: ApprovalPolicy,
    change: PolicyChange,
}

impl Pending {
    fn new(before: PolicySettings, input: PolicySettings) -> Result<Self, Failure> {
        if before.revision != input.revision {
            return Err(Failure::Conflict);
        }
        let change = PolicyChange::new(&before.policy, &input.policy);
        Ok(Self {
            before,
            proposed: input.policy,
            change,
        })
    }

    fn commit(
        self,
        db: &Database,
        revision: Uuid,
        consume: impl FnOnce(
            &PolicyChange,
            &ApprovalPolicy,
            &ApprovalPolicy,
        ) -> Result<String, IdentityError>,
    ) -> Result<PolicySettings, Failure> {
        let revision = revision.to_string();
        db.commit_approval_change::<Failure>(|rows| {
            let (current, mut gate) = decode(rows)?;
            // 只比较审批字段和权威版本；其他偏好按事务内的最新值合并。A→B→A 也需重新验证。
            if current != self.before {
                return Err(Failure::Conflict);
            }
            gate.production_double_approval = Some(self.proposed.production_double_approval);
            let gate = serde_json::to_string(&gate).map_err(|_| Failure::Damaged)?;
            let mode = mode_name(self.proposed.mode);
            let summary = format!(
                "审批策略：{} → {}，普通生产操作双人复核：{} → {}",
                mode_name(current.policy.mode),
                mode,
                current.policy.production_double_approval,
                self.proposed.production_double_approval
            );
            let actor =
                consume(&self.change, &current.policy, &self.proposed).map_err(Failure::Auth)?;
            Ok(PolicyUpdate {
                mode,
                gate,
                revision: revision.clone(),
                actor,
                summary,
            })
        })?;
        Ok(PolicySettings {
            policy: self.proposed,
            revision,
        })
    }
}

async fn update(
    db: Arc<Database>,
    window: &WebviewWindow,
    request: &Request<'_>,
    id: Uuid,
) -> Result<PolicySettings, Failure> {
    require_main(window, request)?;
    let input = parse(request.body())?;
    let before = read(db.clone()).await?;
    let pending = Pending::new(before, input)?;
    if pending.before.policy == pending.proposed {
        return Ok(pending.before);
    }
    // 认证和可能访问域控的身份复查都在写事务之外；拒绝任何不再来自主窗口的请求。
    require_main(window, request)?;
    let proof = pending
        .change
        .verify(window.app_handle())
        .await
        .map_err(Failure::Auth)?;
    require_main(window, request)?;
    let permit = proof
        .recheck(window.app_handle())
        .await
        .map_err(Failure::Auth)?;
    require_main(window, request)?;
    tokio::task::spawn_blocking(move || {
        pending.commit(&db, id, |intent, current, proposed| {
            permit.consume(intent, current, proposed)
        })
    })
    .await
    .map_err(|_| Failure::Storage)?
}

pub(crate) async fn set(
    db: Arc<Database>,
    window: &WebviewWindow,
    request: &Request<'_>,
) -> Result<PolicySettings, CommandError> {
    let id = Uuid::new_v4();
    let result = update(db.clone(), window, request, id).await;
    finish(db, id, result).await
}

async fn finish(
    db: Arc<Database>,
    id: Uuid,
    result: Result<PolicySettings, Failure>,
) -> Result<PolicySettings, CommandError> {
    match result {
        Ok(settings) => Ok(settings),
        Err(error) => {
            let code = error.code();
            // 未成功消费许可就没有可信提交者，失败事件绝不使用前端声称的用户名。
            tokio::task::spawn_blocking(move || db.record_policy_failure(&id.to_string(), code))
                .await
                .map_err(|_| Failure::Audit)?
                .map_err(|_| Failure::Audit)?;
            Err(error.into())
        }
    }
}

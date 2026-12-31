//! 新票只产出一次性领取结果，不触发执行，也不参与旧数字审批 ID 的分配。
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{lock_state, now, Database, AI_APPROVAL_TIMEOUT_SECONDS, LOCK_KEY};
use crate::database::{approval_policy::read_rows, server_identity::is_asset_instance_id};
use crate::error::AppError;
use crate::models::approval_policy::{valid_revision, ApprovalMode, ApprovalPolicy, GatePolicy};
use crate::models::approval_ticket::{Applicant, Decision, Quorum, Subject, TicketRequest};

#[cfg(test)]
mod tests;

fn denied() -> AppError {
    AppError::InvalidInput("审批票无效、已处理或绑定已变化".into())
}

fn one(count: usize) -> Result<(), AppError> {
    if count != 1 {
        return Err(AppError::Custom("审批票或审计写入不完整".into()));
    }
    Ok(())
}

// 锁内读取策略和目标，避免在另一条连接更新配置后仍使用旧快照。
fn current_target(tx: &Connection, req: &TicketRequest, at: i64) -> Result<[u8; 32], AppError> {
    let rows = read_rows(tx)?;
    let policy = ApprovalPolicy::decode(
        rows.mode.as_deref(),
        &GatePolicy::parse(rows.gate.as_deref())?,
    )?;
    if req.request_id.is_nil()
        || !is_asset_instance_id(&req.asset_instance_id)
        || rows.revision.as_deref().is_some_and(|v| !valid_revision(v))
        || rows.revision.as_deref().unwrap_or("0") != req.policy_revision
        || (policy.mode == ApprovalMode::Dual && req.quorum != Quorum::Dual)
    {
        return Err(denied());
    }
    let unlock = tx
        .query_row(
            "SELECT value FROM app_config WHERE key=?1 AND deleted_at IS NULL",
            [LOCK_KEY],
            |r| r.get(0),
        )
        .optional()?;
    if lock_state(unlock, at).locked {
        return Err(denied());
    }

    // 资产实例防止行号复用。端点、执行用户或生产标记等原地变动也需重新申请。
    let snapshot: String = tx.query_row(
        "SELECT json_array(alias,hostname,port,username,ai_username,auth_type,
                host_key_fingerprint,ssh_credential_generation,bastion_id,use_local_proxy,
                connection_options,ai_policy,allow_sudo,tags,`group`)
         FROM servers WHERE id=?1 AND asset_instance_id=?2 AND protocol='ssh'
           AND os_type='linux' AND ai_policy IN ('trusted','autonomous','allowlist','approval','strict')",
        params![req.server_id,req.asset_instance_id], |r| r.get(0),
    ).optional()?.ok_or_else(denied)?;
    Ok(Sha256::digest(snapshot.as_bytes()).into())
}

fn audit(
    tx: &Connection,
    ticket: &str,
    req: &TicketRequest,
    actor: Applicant,
    event: &str,
    at: i64,
) -> Result<(), AppError> {
    // 每次投票独立关联，整库恢复按事件去重；不把票号塞入旧的整数 approval_id。
    let id = Uuid::new_v4().to_string();
    let description = format!(
        "ticket={ticket} request={} source={} asset={} revision={} required={}",
        req.request_id,
        req.requester.source_type(),
        req.asset_instance_id,
        req.policy_revision,
        req.quorum as i64
    );
    let subject = actor.audit_id();
    let fields = params![id, description, subject, event, at];
    one(tx.execute(
        "INSERT INTO audit_logs(task_id,event_type,server_alias,command,user,result,created_at)
         VALUES(?1,'approval_ticket','OpsPub',?2,?3,?4,datetime(?5,'unixepoch','localtime'))",
        fields,
    )?)?;
    // 触发器可能静默忽略、删除或改写审计；任一字段缺失都不提交。
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM audit_logs WHERE id=last_insert_rowid()
         AND task_id=?1 AND event_type='approval_ticket' AND approval_id IS NULL
         AND server_alias='OpsPub' AND command=?2 AND user=?3 AND result=?4
         AND created_at=datetime(?5,'unixepoch','localtime'))",
        fields,
        |r| r.get(0),
    )?;
    if !valid {
        return Err(AppError::Custom("审批票审计校验失败".into()));
    }
    Ok(())
}

struct State {
    status: String,
    requested_at: i64,
    expires_at: i64,
    approvals: i64,
    rejections: i64,
}

fn state(
    tx: &Connection,
    ticket: &str,
    req: &TicketRequest,
    target: &[u8],
) -> Result<State, AppError> {
    tx.query_row(
        "SELECT status,requested_at,expires_at,
            (SELECT count(DISTINCT subject) FROM ai_approval_votes v
             WHERE v.ticket_id=t.ticket_id AND decision='approve'
               AND NOT (t.source_type='human' AND subject=t.requester)
               AND decided_at>=t.requested_at AND decided_at<t.expires_at),
            (SELECT count(*) FROM ai_approval_votes v WHERE v.ticket_id=t.ticket_id AND decision='reject')
         FROM ai_approval_tickets t WHERE ticket_id=?1 AND request_id=?2 AND source_type=?3 AND requester=?4
            AND action_sha256=?5 AND server_id=?6 AND asset_instance_id=?7 AND target_sha256=?8
            AND policy_revision=?9 AND required_votes=?10",
        params![ticket,req.request_id.to_string(),req.requester.source_type(),req.requester.id(),req.action.bytes(),req.server_id,
                req.asset_instance_id,target,req.policy_revision,req.quorum as i64],
        |r| Ok(State{status:r.get(0)?,requested_at:r.get(1)?,expires_at:r.get(2)?,approvals:r.get(3)?,rejections:r.get(4)?}),
    ).optional()?.ok_or_else(denied)
}

enum Operation {
    Vote(Decision),
    Claim,
}

impl Database {
    pub(crate) fn issue_ticket(&self, req: &TicketRequest) -> Result<Uuid, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let at = now();
        let target = current_target(&tx, req, at)?;
        let id = Uuid::new_v4();
        let ticket = id.to_string();
        one(tx.execute(
            "INSERT INTO ai_approval_tickets(ticket_id,request_id,source_type,requester,action_sha256,server_id,
             asset_instance_id,target_sha256,policy_revision,required_votes,requested_at,expires_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![ticket,req.request_id.to_string(),req.requester.source_type(),req.requester.id(),req.action.bytes(),req.server_id,
                req.asset_instance_id,&target[..],req.policy_revision,req.quorum as i64,at,at+AI_APPROVAL_TIMEOUT_SECONDS],
        )?)?;
        audit(&tx, &ticket, req, req.requester, "issued", at)?;
        let saved = state(&tx, &ticket, req, &target)?;
        if saved.status != "pending"
            || saved.requested_at != at
            || saved.expires_at != at + AI_APPROVAL_TIMEOUT_SECONDS
            || saved.approvals != 0
            || saved.rejections != 0
        {
            return Err(denied());
        }
        tx.commit()?;
        Ok(id)
    }

    /// 只有后端解析出的人员 Subject 能投票，服务来源没有投票分支。
    pub(crate) fn vote_ticket(
        &self,
        id: Uuid,
        req: &TicketRequest,
        actor: Subject,
        decision: Decision,
    ) -> Result<(), AppError> {
        self.transition_ticket(
            id,
            req,
            Applicant::Person(actor),
            Operation::Vote(decision),
            now,
        )
    }

    /// 领取者必须是申请票时绑定的原申请人员。
    pub(crate) fn claim_ticket(
        &self,
        id: Uuid,
        req: &TicketRequest,
        actor: Applicant,
    ) -> Result<(), AppError> {
        self.transition_ticket(id, req, actor, Operation::Claim, now)
    }

    fn transition_ticket(
        &self,
        id: Uuid,
        req: &TicketRequest,
        actor: Applicant,
        op: Operation,
        clock: fn() -> i64,
    ) -> Result<(), AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // 必须拿到写锁后取时，等待另一个领取者期间也可能刚好过期。
        let at = clock();
        let ticket = id.to_string();
        let target = current_target(&tx, req, at)?;
        let before = state(&tx, &ticket, req, &target)?;
        let required = req.quorum as i64;
        if !matches!(before.status.as_str(), "pending" | "approved")
            || before.rejections != 0
            || at < before.requested_at
        {
            return Err(denied());
        }
        let (next, event, approvals, rejections) = if at >= before.expires_at {
            ("expired", "expired", before.approvals, 0)
        } else {
            match op {
                Operation::Vote(decision) => {
                    if before.status != "pending"
                        || actor == req.requester
                        || before.approvals >= required
                    {
                        return Err(denied());
                    }
                    let outcome = match decision {
                        Decision::Reject => ("rejected", "reject", before.approvals, 1),
                        Decision::Approve => {
                            let count = before.approvals + 1;
                            (
                                if count == required {
                                    "approved"
                                } else {
                                    "pending"
                                },
                                "approve",
                                count,
                                0,
                            )
                        }
                    };
                    one(tx.execute(
                        "INSERT INTO ai_approval_votes(ticket_id,subject,decision,decided_at) VALUES(?1,?2,?3,?4)",
                        params![ticket,actor.id(),outcome.1,at],
                    )?)?;
                    outcome
                }
                Operation::Claim => {
                    if actor != req.requester
                        || before.status != "approved"
                        || before.approvals != required
                    {
                        return Err(denied());
                    }
                    ("claimed", "claimed", required, 0)
                }
            }
        };
        one(tx.execute(
            "UPDATE ai_approval_tickets SET status=?1,claimed_at=CASE WHEN ?1='claimed' THEN ?2 END
             WHERE ticket_id=?3 AND status=?4 AND ((expires_at<=?2)=(?1='expired'))",
            params![next, at, ticket, before.status],
        )?)?;
        audit(&tx, &ticket, req, actor, event, at)?;
        let after = state(&tx, &ticket, req, &target)?;
        if after.status != next || after.approvals != approvals || after.rejections != rejections {
            return Err(denied());
        }
        tx.commit()?;
        // 过期和对应审计已提交；调用者绝不能把此次返回当成领取成功。
        if next == "expired" {
            return Err(AppError::InvalidInput("审批票已过期".into()));
        }
        Ok(())
    }
}

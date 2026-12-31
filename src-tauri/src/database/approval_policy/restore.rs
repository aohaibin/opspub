//! 整库恢复只接收备份中的普通偏好。审批版本与本机历史必须和数据一起提交。
use rusqlite::Transaction;
use uuid::Uuid;

use super::{read_rows, ApprovalRows, APPROVAL_MODE_KEY, APPROVAL_REVISION_KEY, GATE_POLICY_KEY};
use crate::error::AppError;
use crate::models::approval_policy::{valid_revision, ApprovalPolicy, GatePolicy};

#[cfg(test)]
mod tests;

pub(in crate::database) struct LocalPolicy {
    mode: Option<String>,
    production: Option<bool>,
    revision: String,
}

fn validated_gate(rows: &ApprovalRows) -> Result<GatePolicy, AppError> {
    let gate = GatePolicy::parse(rows.gate.as_deref())?;
    ApprovalPolicy::decode(rows.mode.as_deref(), &gate)?;
    if rows.revision.as_deref().is_some_and(|v| !valid_revision(v)) {
        return Err(AppError::InvalidInput(
            "审批策略版本无效，已取消恢复".into(),
        ));
    }
    Ok(gate)
}

pub(in crate::database) fn capture(tx: &Transaction<'_>) -> Result<LocalPolicy, AppError> {
    let rows = read_rows(tx)?;
    let gate = validated_gate(&rows)?;
    // id 只是库内行号。按完整事件去重，关联编号相同但内容不同则拒绝整次恢复。
    // 按本机原行号依次暂存，避免同一秒内的多条历史在反复恢复后乱序。
    tx.execute_batch(
        "CREATE TEMP TABLE restore_policy_audit (
            task_id TEXT PRIMARY KEY NOT NULL CHECK(length(task_id)>0),
            event_type TEXT NOT NULL, server_alias TEXT NOT NULL, command TEXT NOT NULL,
            user TEXT NOT NULL, result TEXT NOT NULL, created_at TEXT NOT NULL,
            approval_id INTEGER CHECK(approval_id IS NULL)
         );
         INSERT INTO temp.restore_policy_audit
         SELECT task_id,event_type,server_alias,command,user,result,created_at,approval_id
         FROM main.audit_logs WHERE event_type IN ('approval_policy_change','approval_policy_restore','approval_ticket')
         ORDER BY id;
         INSERT INTO temp.restore_policy_audit
         SELECT task_id,event_type,server_alias,command,user,result,created_at,approval_id
         FROM backup_db.audit_logs WHERE event_type IN ('approval_policy_change','approval_policy_restore','approval_ticket')
         EXCEPT SELECT * FROM temp.restore_policy_audit;",
    )?;
    Ok(LocalPolicy {
        mode: rows.mode,
        production: gate.production_double_approval,
        revision: rows.revision.unwrap_or_else(|| "0".into()),
    })
}

fn verify_restored_tickets(tx: &Transaction<'_>) -> Result<(), AppError> {
    // 整库复制时外键暂时关闭。即使源、目标完全一致，也不能接收快照中已有的孤立投票。
    let orphan: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check('ai_approval_votes', 'main'))",
        [],
        |row| row.get(0),
    )?;
    if orphan {
        return Err(AppError::Custom("恢复时审批投票外键校验失败".into()));
    }

    // 按列名比较双向差集，防止静默漏行、额外行和等量替换。唯一允许的变化是未终结票失效。
    let mismatch: bool = tx.query_row(
        "WITH expected_tickets AS (
            SELECT ticket_id,request_id,source_type,requester,action_sha256,server_id,asset_instance_id,
                   target_sha256,policy_revision,required_votes,requested_at,expires_at,
                   CASE WHEN status IN ('pending','approved') THEN 'invalidated' ELSE status END,
                   claimed_at
            FROM backup_db.ai_approval_tickets
         ), actual_tickets AS (
            SELECT ticket_id,request_id,source_type,requester,action_sha256,server_id,asset_instance_id,
                   target_sha256,policy_revision,required_votes,requested_at,expires_at,status,claimed_at
            FROM main.ai_approval_tickets
         ), expected_votes AS (
            SELECT ticket_id,subject,decision,decided_at FROM backup_db.ai_approval_votes
         ), actual_votes AS (
            SELECT ticket_id,subject,decision,decided_at FROM main.ai_approval_votes
         )
         SELECT EXISTS(SELECT * FROM expected_tickets EXCEPT SELECT * FROM actual_tickets)
             OR EXISTS(SELECT * FROM actual_tickets EXCEPT SELECT * FROM expected_tickets)
             OR EXISTS(SELECT * FROM expected_votes EXCEPT SELECT * FROM actual_votes)
             OR EXISTS(SELECT * FROM actual_votes EXCEPT SELECT * FROM expected_votes)",
        [],
        |row| row.get(0),
    )?;
    if mismatch {
        return Err(AppError::Custom("恢复时审批票或投票与快照不一致".into()));
    }
    Ok(())
}

pub(in crate::database) fn finish(
    tx: &Transaction<'_>,
    local: LocalPolicy,
) -> Result<(), AppError> {
    let restored = read_rows(tx)?;
    let mut gate = validated_gate(&restored)?;
    // 保留缺省与显式 true 的区别。旧快照没有闸门时也不能丢掉本机的显式 false。
    gate.production_double_approval = local.production;
    let merged_gate = if restored.gate.is_some() || local.production.is_some() {
        Some(serde_json::to_string(&gate)?)
    } else {
        None
    };
    let revision = Uuid::new_v4().to_string();
    // 备份中的票只作历史留存，不能把恢复前已消费的授权恢复为可用。
    tx.execute(
        "UPDATE main.ai_approval_tickets SET status='invalidated'
         WHERE status IN ('pending','approved')",
        [],
    )?;
    for (key, value) in [
        (APPROVAL_MODE_KEY, local.mode.as_deref()),
        (GATE_POLICY_KEY, merged_gate.as_deref()),
        (APPROVAL_REVISION_KEY, Some(revision.as_str())),
    ] {
        if let Some(value) = value {
            if tx.execute(
                "INSERT INTO main.app_config(key,value) VALUES(?1,?2)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value,deleted_at=NULL,
                    updated_at=datetime('now','localtime')",
                [key, value],
            )? != 1
            {
                return Err(AppError::Custom("恢复时审批策略写入不完整".into()));
            }
        } else {
            tx.execute("DELETE FROM main.app_config WHERE key=?1", [key])?;
        }
    }

    // 保留备份原有行号，仅给本机独有的历史和本次恢复分配新行号。
    // 恢复事件只关联本机版本，不声明用户已通过身份验证。
    let staged = tx.execute(
        "INSERT INTO temp.restore_policy_audit
         VALUES(?1,'approval_policy_restore','OpsPub',?2,'system','success',datetime('now','localtime'),NULL)",
        [&revision, &format!("整库恢复保留本机审批策略，原版本 {}", local.revision)],
    )?;
    if staged != 1 {
        return Err(AppError::Custom("恢复审计未写入".into()));
    }
    tx.execute_batch(
        "INSERT INTO main.audit_logs(task_id,event_type,server_alias,command,user,result,created_at,approval_id)
         SELECT a.* FROM temp.restore_policy_audit a
         LEFT JOIN main.audit_logs b ON b.task_id=a.task_id
         WHERE b.id IS NULL ORDER BY a.rowid;",
    )?;
    // SQLite 的 RAISE(IGNORE) 和 AFTER 触发器可能静默跳过或改写行，提交前逐项核实。
    let invalid: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT * FROM temp.restore_policy_audit
            EXCEPT SELECT task_id,event_type,server_alias,command,user,result,created_at,approval_id
            FROM main.audit_logs WHERE event_type IN ('approval_policy_change','approval_policy_restore','approval_ticket')
         ) OR EXISTS(
            SELECT b.task_id FROM main.audit_logs b JOIN temp.restore_policy_audit a ON b.task_id=a.task_id
            GROUP BY b.task_id HAVING count(*)<>1
         )",
        [],
        |r| r.get(0),
    )?;
    let saved = read_rows(tx)?;
    if invalid
        || saved.mode != local.mode
        || saved.gate != merged_gate
        || saved.revision != Some(revision)
    {
        return Err(AppError::Custom("恢复时审批策略或审计关联校验失败".into()));
    }
    verify_restored_tickets(tx)?;
    tx.execute_batch("DROP TABLE temp.restore_policy_audit;")?;
    Ok(())
}

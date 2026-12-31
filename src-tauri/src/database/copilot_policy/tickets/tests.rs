use super::*;
use crate::database::schema;
use crate::models::approval_ticket::{ActionDigest, Applicant, ServiceId};
use std::sync::{Arc, Barrier};
use tempfile::TempDir;

fn person() -> Subject {
    Subject::synthetic(Uuid::new_v4())
}

fn service() -> ServiceId {
    ServiceId::synthetic(Uuid::new_v4())
}

fn open(dir: &TempDir) -> Result<Database, AppError> {
    Database::init(
        dir.path()
            .join("synthetic.db")
            .to_str()
            .expect("fixture path"),
    )
}

fn fixture(quorum: Quorum) -> Result<(TempDir, Database, TicketRequest), AppError> {
    let dir = tempfile::tempdir()?;
    let db = open(&dir)?;
    db.set_ai_lock_until(Some(-1))?;
    let asset_instance_id = Uuid::new_v4().to_string();
    let service_id = service();
    db.conn.lock().expect("fixture").execute(
        "INSERT INTO servers(alias,hostname,ai_policy,os_type,asset_instance_id)
         VALUES('test','fixture.invalid','approval','linux',?1)",
        [&asset_instance_id],
    )?;
    Ok((
        dir,
        db,
        TicketRequest {
            request_id: Uuid::new_v4(),
            requester: Applicant::BackendAiService(service_id),
            action: ActionDigest::new("fixture", b"private-input").expect("action"),
            server_id: 1,
            asset_instance_id,
            policy_revision: "0".into(),
            quorum,
        },
    ))
}

fn sql(db: &Database, stmt: &str) -> Result<(), AppError> {
    db.conn.lock().expect("fixture").execute_batch(stmt)?;
    Ok(())
}

fn counts(db: &Database) -> Result<(String, i64, i64), AppError> {
    Ok(db.conn.lock().expect("fixture").query_row(
        "SELECT coalesce((SELECT status FROM ai_approval_tickets),'absent'),
         (SELECT count(*) FROM ai_approval_votes),
         (SELECT count(*) FROM audit_logs WHERE event_type='approval_ticket')",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?)
}

fn ticket_source(db: &Database) -> Result<String, AppError> {
    Ok(db.conn.lock().expect("fixture").query_row(
        "SELECT source_type FROM ai_approval_tickets",
        [],
        |r| r.get(0),
    )?)
}

#[test]
fn single_is_durable_and_invisible_to_legacy_claim() -> Result<(), AppError> {
    let (dir, db, req) = fixture(Quorum::Single)?;
    let id = db.issue_ticket(&req)?;
    assert!(db.issue_ticket(&req).is_err());
    assert!(db.take_ai_approval(1).is_err());
    assert!(db.list_ai_approvals()?.is_empty());
    assert!(db.claim_ticket(id, &req, req.requester).is_err());
    assert!(db
        .claim_ticket(id, &req, Applicant::BackendAiService(service()))
        .is_err());
    let voter = person();
    db.vote_ticket(id, &req, voter, Decision::Approve)?;
    drop(db);
    let db = open(&dir)?;
    assert!(db.take_ai_approval(1).is_err());
    assert!(db
        .claim_ticket(id, &req, Applicant::Person(person()))
        .is_err());
    db.claim_ticket(id, &req, req.requester)?;
    assert!(db.claim_ticket(id, &req, req.requester).is_err());
    assert!(db.issue_ticket(&req).is_err());
    assert_eq!(counts(&db)?, ("claimed".into(), 1, 3));
    assert_eq!(ticket_source(&db)?, "backend_ai");
    let audit: String = db.conn.lock().expect("fixture").query_row(
        "SELECT command FROM audit_logs WHERE event_type='approval_ticket' ORDER BY id LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    assert!(audit.contains("source=backend_ai"));
    let actors: Vec<String> = db
        .conn
        .lock()
        .expect("fixture")
        .prepare(
            "SELECT user FROM audit_logs WHERE event_type='approval_ticket' ORDER BY id",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    assert_eq!(actors.len(), 3);
    assert_eq!(actors[0], req.requester.audit_id());
    assert_eq!(actors[1], Applicant::Person(voter).audit_id());
    assert_eq!(actors[2], req.requester.audit_id());
    let leaked: bool = db.conn.lock().expect("fixture").query_row(
        "SELECT EXISTS(SELECT 1 FROM audit_logs WHERE command LIKE '%private-input%')",
        [],
        |r| r.get(0),
    )?;
    assert!(!leaked);
    Ok(())
}

#[test]
fn dual_requires_two_people_and_only_one_connection_can_claim() -> Result<(), AppError> {
    let (dir, db, req) = fixture(Quorum::Dual)?;
    let id = db.issue_ticket(&req)?;
    let alice = Uuid::new_v4();
    db.vote_ticket(id, &req, Subject::synthetic(alice), Decision::Approve)?;
    for decision in [Decision::Approve, Decision::Reject] {
        assert!(db
            .vote_ticket(id, &req, Subject::synthetic(alice), decision)
            .is_err());
    }
    assert!(db.claim_ticket(id, &req, req.requester).is_err());
    assert_eq!(counts(&db)?, ("pending".into(), 1, 2));
    db.vote_ticket(id, &req, person(), Decision::Approve)?;
    assert!(db
        .vote_ticket(id, &req, person(), Decision::Approve)
        .is_err());
    let barrier = Arc::new(Barrier::new(2));
    let workers = [open(&dir)?, open(&dir)?].map(|connection| {
        let req = req.clone();
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            barrier.wait();
            connection.claim_ticket(id, &req, req.requester)
        })
    });
    let outcomes = workers.map(|worker| worker.join().expect("claim worker"));
    assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|r| matches!(r, Err(AppError::InvalidInput(_))))
            .count(),
        1
    );
    assert_eq!(counts(&db)?, ("claimed".into(), 2, 4));
    Ok(())
}

#[test]
fn rejection_after_first_vote_is_terminal() -> Result<(), AppError> {
    let (_dir, db, req) = fixture(Quorum::Dual)?;
    let id = db.issue_ticket(&req)?;
    db.vote_ticket(id, &req, person(), Decision::Approve)?;
    db.vote_ticket(id, &req, person(), Decision::Reject)?;
    assert!(db
        .vote_ticket(id, &req, person(), Decision::Approve)
        .is_err());
    assert!(db.claim_ticket(id, &req, req.requester).is_err());
    assert!(db.issue_ticket(&req).is_err());
    assert_eq!(counts(&db)?, ("rejected".into(), 2, 3));
    Ok(())
}

#[test]
fn request_action_target_policy_and_actor_cannot_be_substituted() -> Result<(), AppError> {
    let (_dir, db, req) = fixture(Quorum::Single)?;
    let id = db.issue_ticket(&req)?;
    let changed = [
        TicketRequest {
            request_id: Uuid::new_v4(),
            ..req.clone()
        },
        TicketRequest {
            requester: Applicant::BackendAiService(service()),
            ..req.clone()
        },
        TicketRequest {
            requester: Applicant::Person(person()),
            ..req.clone()
        },
        TicketRequest {
            action: ActionDigest::new("other", b"private-input").expect("kind"),
            ..req.clone()
        },
        TicketRequest {
            action: ActionDigest::new("fixture", b"other").expect("input"),
            ..req.clone()
        },
        TicketRequest {
            server_id: 2,
            ..req.clone()
        },
        TicketRequest {
            asset_instance_id: Uuid::new_v4().to_string(),
            ..req.clone()
        },
        TicketRequest {
            policy_revision: Uuid::new_v4().to_string(),
            ..req.clone()
        },
        TicketRequest {
            quorum: Quorum::Dual,
            ..req.clone()
        },
    ];
    for other in &changed {
        assert!(db
            .vote_ticket(id, other, person(), Decision::Approve)
            .is_err());
    }
    assert!(sql(
        &db,
        "UPDATE ai_approval_tickets SET action_sha256=zeroblob(32)"
    )
    .is_err());
    assert!(sql(&db, "UPDATE ai_approval_tickets SET server_id=2").is_err());
    db.vote_ticket(id, &req, person(), Decision::Approve)?;
    for other in &changed {
        assert!(db.claim_ticket(id, other, other.requester).is_err());
    }
    db.set_ai_lock_until(None)?;
    assert!(db.claim_ticket(id, &req, req.requester).is_err());
    db.set_ai_lock_until(Some(-1))?;
    sql(&db, "UPDATE servers SET hostname='changed.invalid'")?;
    assert!(db.claim_ticket(id, &req, req.requester).is_err());
    sql(&db, "UPDATE servers SET hostname='fixture.invalid'")?;
    db.set_config("security.approvalRevision", &Uuid::new_v4().to_string())?;
    assert!(db.claim_ticket(id, &req, req.requester).is_err());
    assert_eq!(counts(&db)?, ("approved".into(), 1, 2));
    Ok(())
}

#[test]
fn human_and_backend_sources_are_bound_and_human_applicant_cannot_self_review(
) -> Result<(), AppError> {
    let (_dir, db, base) = fixture(Quorum::Single)?;
    let shared_id = Uuid::new_v4();
    let human = Subject::synthetic(shared_id);
    let service = ServiceId::synthetic(shared_id);
    let human_req = TicketRequest {
        requester: Applicant::Person(human),
        ..base.clone()
    };
    let id = db.issue_ticket(&human_req)?;
    assert_eq!(ticket_source(&db)?, "human");
    assert!(db
        .vote_ticket(id, &human_req, human, Decision::Approve)
        .is_err());

    let service_req = TicketRequest {
        requester: Applicant::BackendAiService(service),
        request_id: Uuid::new_v4(),
        ..base
    };
    assert!(db
        .vote_ticket(id, &service_req, person(), Decision::Approve)
        .is_err());
    let voter = person();
    db.vote_ticket(id, &human_req, voter, Decision::Approve)?;
    assert!(db
        .claim_ticket(id, &human_req, Applicant::BackendAiService(service))
        .is_err());
    db.claim_ticket(id, &human_req, Applicant::Person(human))?;

    let service_ticket = db.issue_ticket(&service_req)?;
    db.vote_ticket(service_ticket, &service_req, voter, Decision::Approve)?;
    assert!(db
        .claim_ticket(service_ticket, &service_req, Applicant::Person(human))
        .is_err());
    db.claim_ticket(
        service_ticket,
        &service_req,
        Applicant::BackendAiService(service),
    )?;
    Ok(())
}

#[test]
fn expiration_is_exclusive_even_after_quorum() -> Result<(), AppError> {
    for approved in [false, true] {
        let (_dir, db, req) = fixture(Quorum::Single)?;
        let id = db.issue_ticket(&req)?;
        let (start, end): (i64, i64) = db.conn.lock().expect("fixture").query_row(
            "SELECT requested_at,expires_at FROM ai_approval_tickets",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(end - start, 300);
        let (actor, op) = if approved {
            db.vote_ticket(id, &req, person(), Decision::Approve)?;
            (req.requester, Operation::Claim)
        } else {
            (Applicant::Person(person()), Operation::Vote(Decision::Approve))
        };
        assert!(db
            .transition_ticket(id, &req, actor, op, || now() + 300)
            .is_err());
        assert!(db.claim_ticket(id, &req, req.requester).is_err());
        assert_eq!(
            counts(&db)?,
            (
                "expired".into(),
                i64::from(approved),
                2 + i64::from(approved)
            )
        );
    }
    Ok(())
}

#[test]
fn audit_faults_rollback_ticket_vote_rejection_expiry_and_claim() -> Result<(), AppError> {
    let (_dir, db, req) = fixture(Quorum::Single)?;
    let ignore =
        "CREATE TEMP TRIGGER fault BEFORE INSERT ON audit_logs BEGIN SELECT RAISE(IGNORE); END;";
    let remove = "DROP TRIGGER fault";
    sql(&db, ignore)?;
    assert!(db.issue_ticket(&req).is_err());
    assert_eq!(counts(&db)?, ("absent".into(), 0, 0));
    sql(&db, remove)?;
    let id = db.issue_ticket(&req)?;
    let voter = person();
    sql(&db,"CREATE TEMP TRIGGER fault BEFORE INSERT ON audit_logs BEGIN SELECT RAISE(ABORT,'fixture'); END;")?;
    for decision in [Decision::Approve, Decision::Reject] {
        assert!(db.vote_ticket(id, &req, voter, decision).is_err());
        assert_eq!(counts(&db)?, ("pending".into(), 0, 1));
    }
    sql(&db, remove)?;
    db.vote_ticket(id, &req, voter, Decision::Approve)?;
    sql(&db,"CREATE TEMP TRIGGER fault AFTER INSERT ON audit_logs BEGIN UPDATE audit_logs SET user='wrong' WHERE id=NEW.id; END;")?;
    assert!(db.claim_ticket(id, &req, req.requester).is_err());
    assert!(db
        .transition_ticket(id, &req, req.requester, Operation::Claim, || now() + 300)
        .is_err());
    assert_eq!(counts(&db)?, ("approved".into(), 1, 2));
    sql(&db, remove)?;
    db.claim_ticket(id, &req, req.requester)?;
    Ok(())
}

#[test]
fn v31_upgrade_is_repeatable_and_old_snapshot_keeps_legacy_rows() -> Result<(), AppError> {
    let (dir, db, req) = fixture(Quorum::Single)?;
    let legacy = db.create_ai_approval(1, "fixture", "synthetic")?;
    sql(
        &db,
        "DROP TABLE ai_approval_votes; DROP TABLE ai_approval_tickets; PRAGMA user_version=31;",
    )?;
    let old = db.export_snapshot()?;
    drop(db);
    let db = open(&dir)?;
    {
        let conn = db.conn.lock().expect("fixture");
        schema::migrate(&conn)?;
        assert_eq!(schema::get_version(&conn)?, 33);
    }
    assert_eq!(counts(&db)?, ("absent".into(), 0, 0));
    let id = db.issue_ticket(&req)?;
    db.take_ai_approval(legacy.id)?;
    assert_eq!(counts(&db)?, ("pending".into(), 0, 1));
    db.restore_snapshot(&old)?;
    assert_eq!(
        db.get_ai_approval(legacy.id)?.expect("legacy").status,
        "pending"
    );
    assert!(db
        .vote_ticket(id, &req, person(), Decision::Approve)
        .is_err());
    assert_eq!(counts(&db)?, ("absent".into(), 0, 1));
    Ok(())
}

#[test]
fn v32_ticket_rows_backfill_human_source_and_restore_without_replay() -> Result<(), AppError> {
    let (dir, db, base) = fixture(Quorum::Single)?;
    let legacy_person = person();
    let req = TicketRequest {
        requester: Applicant::Person(legacy_person),
        ..base
    };
    let id = db.issue_ticket(&req)?;

    // 构造一个真实 v32 形状的合成快照，验证 v32 旧票升级时只补来源字段。
    sql(
        &db,
        "PRAGMA foreign_keys=OFF;
         CREATE TEMP TABLE old_ticket_rows AS SELECT * FROM ai_approval_tickets;
         CREATE TEMP TABLE old_vote_rows AS SELECT * FROM ai_approval_votes;
         DROP TRIGGER ai_ticket_immutable;
         DROP TRIGGER ai_vote_immutable;
         DROP TABLE ai_approval_votes;
         DROP TABLE ai_approval_tickets;
         CREATE TABLE ai_approval_tickets (
             ticket_id TEXT PRIMARY KEY NOT NULL,
             request_id TEXT NOT NULL UNIQUE,
             requester TEXT NOT NULL,
             action_sha256 BLOB NOT NULL CHECK(length(action_sha256)=32),
             server_id INTEGER NOT NULL,
             asset_instance_id TEXT NOT NULL,
             target_sha256 BLOB NOT NULL CHECK(length(target_sha256)=32),
             policy_revision TEXT NOT NULL,
             required_votes INTEGER NOT NULL CHECK(required_votes IN (1,2)),
             requested_at INTEGER NOT NULL,
             expires_at INTEGER NOT NULL CHECK(expires_at=requested_at+300),
             status TEXT NOT NULL DEFAULT 'pending'
                 CHECK(status IN ('pending','approved','rejected','expired','claimed','invalidated')),
             claimed_at INTEGER,
             CHECK((status='claimed')=(claimed_at IS NOT NULL)
             )
         ) STRICT;
         CREATE TABLE ai_approval_votes (
             ticket_id TEXT NOT NULL REFERENCES ai_approval_tickets(ticket_id),
             subject TEXT NOT NULL,
             decision TEXT NOT NULL CHECK(decision IN ('approve','reject')),
             decided_at INTEGER NOT NULL,
             PRIMARY KEY(ticket_id,subject)
         ) STRICT;
         CREATE TRIGGER ai_ticket_immutable
         BEFORE UPDATE OF ticket_id,request_id,requester,action_sha256,server_id,
             asset_instance_id,target_sha256,policy_revision,required_votes,requested_at,expires_at
         ON ai_approval_tickets BEGIN SELECT RAISE(ABORT,'immutable approval ticket'); END;
         CREATE TRIGGER ai_vote_immutable BEFORE UPDATE ON ai_approval_votes
         BEGIN SELECT RAISE(ABORT,'immutable approval vote'); END;
         INSERT INTO ai_approval_tickets
           SELECT ticket_id,request_id,requester,action_sha256,server_id,asset_instance_id,
                  target_sha256,policy_revision,required_votes,requested_at,expires_at,status,claimed_at
           FROM old_ticket_rows;
         INSERT INTO ai_approval_votes SELECT * FROM old_vote_rows;
         DROP TABLE old_ticket_rows;
         DROP TABLE old_vote_rows;
         PRAGMA user_version=32;
         PRAGMA foreign_keys=ON;",
    )?;
    let old_v32 = db.export_snapshot()?;

    let rollback_path = dir.path().join("migration-rollback-v32.db");
    std::fs::write(&rollback_path, &old_v32)?;
    let rollback = rusqlite::Connection::open(&rollback_path)?;
    rollback.execute_batch(
        "ALTER TABLE ai_approval_tickets ADD COLUMN source_type TEXT NOT NULL DEFAULT 'human';
         PRAGMA user_version=32;",
    )?;
    assert!(schema::migrate(&rollback).is_err());
    assert_eq!(schema::get_version(&rollback)?, 32);
    let has_source: bool = rollback.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('ai_approval_tickets') WHERE name='source_type')",
        [],
        |r| r.get(0),
    )?;
    assert!(has_source);
    assert_eq!(rollback.query_row::<i64, _, _>(
        "SELECT count(*) FROM sqlite_master WHERE type='trigger' AND name='ai_ticket_immutable'",
        [],
        |r| r.get(0),
    )?, 1);
    assert_eq!(rollback.query_row::<i64, _, _>(
        "SELECT count(*) FROM ai_approval_tickets",
        [],
        |r| r.get(0),
    )?, 1);
    drop(rollback);

    let legacy_path = dir.path().join("legacy-v32.db");
    std::fs::write(&legacy_path, &old_v32)?;
    let migrated = Database::init(legacy_path.to_str().expect("legacy path"))?;
    assert_eq!(ticket_source(&migrated)?, "human");
    assert!(migrated
        .vote_ticket(id, &req, legacy_person, Decision::Approve)
        .is_err());
    let other_person = person();
    migrated.vote_ticket(id, &req, other_person, Decision::Approve)?;
    let migrated_status: String = migrated.conn.lock().expect("fixture").query_row(
        "SELECT status FROM ai_approval_tickets",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(migrated_status, "approved");

    let (_local_dir, local, _) = fixture(Quorum::Single)?;
    local.restore_snapshot(&old_v32)?;
    assert_eq!(ticket_source(&local)?, "human");
    assert_eq!(counts(&local)?.0, "invalidated");
    assert!(local
        .vote_ticket(id, &req, person(), Decision::Approve)
        .is_err());
    assert!(local.claim_ticket(id, &req, req.requester).is_err());
    Ok(())
}

#[test]
fn restored_snapshot_cannot_replay_approved_or_pending_tickets() -> Result<(), AppError> {
    let (_dir, db, req) = fixture(Quorum::Single)?;
    let id = db.issue_ticket(&req)?;
    let pending = db.export_snapshot()?;
    db.vote_ticket(id, &req, person(), Decision::Approve)?;
    let approved = db.export_snapshot()?;
    db.claim_ticket(id, &req, req.requester)?;
    for snapshot in [&approved, &pending, &approved] {
        db.restore_snapshot(snapshot)?;
        assert_eq!(counts(&db)?.0, "invalidated");
        assert_eq!(counts(&db)?.2, 3);
        assert!(db
            .vote_ticket(id, &req, person(), Decision::Approve)
            .is_err());
        assert!(db.claim_ticket(id, &req, req.requester).is_err());
        assert!(db.take_ai_approval(1).is_err());
    }
    Ok(())
}

// 逐列保存合成库内容，避免只比较计数而漏掉相同数量的行被替换。
fn fixture_rows(db: &Database, table: &str) -> Result<Vec<Vec<rusqlite::types::Value>>, AppError> {
    let conn = db.conn.lock().expect("fixture");
    let mut query = conn.prepare(&format!("SELECT * FROM {table} ORDER BY 1,2"))?;
    let columns = query.column_count();
    let rows = query.query_map([], |row| (0..columns).map(|i| row.get(i)).collect())?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn assert_vote_integrity(db: &Database) -> Result<(), AppError> {
    let conn = db.conn.lock().expect("fixture");
    assert!(conn.pragma_query_value(None, "foreign_keys", |r| r.get::<_, bool>(0))?);
    let mut check = conn.prepare("PRAGMA main.foreign_key_check(ai_approval_votes)")?;
    assert!(check.query([])?.next()?.is_none());
    Ok(())
}

#[test]
fn restore_b1_silent_ticket_or_vote_loss_rolls_back_then_retries() -> Result<(), AppError> {
    let (_source_dir, source, req) = fixture(Quorum::Single)?;
    source.set_config("theme", "snapshot")?;
    let id = source.issue_ticket(&req)?;
    source.vote_ticket(id, &req, person(), Decision::Approve)?;
    assert_eq!(counts(&source)?, ("approved".into(), 1, 2));
    let snapshot = source.export_snapshot()?;
    // 只调整用于断言的源库，两个故障和重试都使用同一份已批准快照。
    sql(
        &source,
        "UPDATE ai_approval_tickets SET status='invalidated'",
    )?;
    for (table, expected) in [
        ("ai_approval_tickets", "审批投票外键校验失败"),
        ("ai_approval_votes", "审批票或投票与快照不一致"),
    ] {
        let (_local_dir, local, original) = fixture(Quorum::Dual)?;
        local.set_config("theme", "local")?;
        let local_id = local.issue_ticket(&original)?;
        local.vote_ticket(local_id, &original, person(), Decision::Approve)?;
        let tables = [
            "ai_approval_tickets",
            "ai_approval_votes",
            "audit_logs",
            "app_config",
            "servers",
        ];
        let before = tables.map(|name| fixture_rows(&local, name).expect("local rows"));
        sql(
            &local,
            &format!(
                "CREATE TEMP TRIGGER skip_row BEFORE INSERT ON main.{table}
             BEGIN SELECT RAISE(IGNORE); END;"
            ),
        )?;
        let err = local.restore_snapshot(&snapshot).expect_err("silent loss");
        assert!(err.to_string().contains(expected), "{table}: {err}");
        for (name, rows) in tables.into_iter().zip(before) {
            assert_eq!(fixture_rows(&local, name)?, rows, "{table}: {name}");
        }
        assert_vote_integrity(&local)?;
        sql(&local, "DROP TRIGGER skip_row")?;
        local.restore_snapshot(&snapshot)?;
        assert_vote_integrity(&local)?;
        assert_eq!(local.get_config("theme")?.as_deref(), Some("snapshot"));
        assert_eq!(counts(&local)?, ("invalidated".into(), 1, 4));
        for name in ["ai_approval_tickets", "ai_approval_votes"] {
            assert_eq!(fixture_rows(&local, name)?, fixture_rows(&source, name)?);
        }
    }
    Ok(())
}

#[test]
fn restore_b1_rejects_orphan_even_when_source_and_target_match() -> Result<(), AppError> {
    let (_source_dir, source, req) = fixture(Quorum::Single)?;
    let id = source.issue_ticket(&req)?;
    source.vote_ticket(id, &req, person(), Decision::Approve)?;
    sql(
        &source,
        "PRAGMA foreign_keys=OFF; DELETE FROM ai_approval_tickets; PRAGMA foreign_keys=ON;",
    )?;
    let (_dir, local, _) = fixture(Quorum::Single)?;
    local.set_config("theme", "original")?;
    let err = local
        .restore_snapshot(&source.export_snapshot()?)
        .expect_err("orphan vote");
    assert!(err.to_string().contains("审批投票外键校验失败"), "{err}");
    assert_eq!(local.get_config("theme")?.as_deref(), Some("original"));
    assert_eq!(counts(&local)?, ("absent".into(), 0, 0));
    assert_vote_integrity(&local)
}

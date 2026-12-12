impl CopilotService {
    pub fn request_mcp_approval(
        app: &AppHandle,
        token_id: i64,
        source_client: &str,
        task_id: &str,
    ) -> Result<AiApproval, AppError> {
        let state = app.state::<crate::state::AppState>();
        let db = &state.db;
        let now = chrono::Utc::now().timestamp();
        let task = db
            .get_mcp_operation_task(token_id, task_id)?
            .ok_or_else(|| AppError::NotFound("MCP 草稿不存在或不属于当前 Token".into()))?;
        if task.source_client != source_client {
            return Err(AppError::InvalidInput("MCP 调用来源与草稿不匹配".into()));
        }
        require_current_mcp_policy_inputs(db, &task)?;
        if task.status != crate::models::McpTaskStatus::Draft || task.expires_at <= now {
            return Err(AppError::InvalidInput("MCP 草稿已处理或过期".into()));
        }
        let preview: Value = serde_json::from_str(
            task.result
                .as_deref()
                .ok_or_else(|| AppError::InvalidInput("MCP 草稿缺少计划快照".into()))?,
        )
        .map_err(|error| AppError::InvalidInput(format!("MCP 草稿快照无效：{error}")))?;
        if preview["taskId"].as_str() != Some(task_id)
            || preview["executionState"].as_str() != Some("not_executed")
            || preview["approvalCreated"].as_bool() != Some(false)
        {
            return Err(AppError::InvalidInput("MCP 草稿快照校验失败".into()));
        }
        let steps = preview["steps"]
            .as_array()
            .ok_or_else(|| AppError::InvalidInput("MCP 草稿没有步骤".into()))?;
        let command_steps = task
            .steps
            .iter()
            .filter(|step| step.kind == "command")
            .collect::<Vec<_>>();
        if command_steps.is_empty() || command_steps.len() != steps.len() {
            return Err(AppError::InvalidInput(
                "MCP 计划命令步骤与快照不匹配".into(),
            ));
        }
        let server_id = command_steps[0]
            .target_server_id
            .ok_or_else(|| AppError::InvalidInput("MCP 计划缺少固定目标".into()))?;
        if task
            .steps
            .iter()
            .any(|step| step.target_server_id != Some(server_id))
        {
            return Err(AppError::InvalidInput("MCP 计划目标不一致".into()));
        }
        let server = db
            .get_server_by_id(server_id)?
            .ok_or_else(|| AppError::NotFound("MCP 计划目标已不存在".into()))?;
        if server.protocol == "rdp" || server.os_type != "linux" {
            return Err(AppError::InvalidInput(
                "MCP 审批仅支持 Linux SSH 服务器".into(),
            ));
        }
        let mut execution_steps = Vec::with_capacity(steps.len());
        let mut verification_steps = Vec::new();
        let mut primary_assessment = None;
        let mut primary_command = None;
        let mut max_risk_level = RiskLevel::LowReadOnly;
        for (index, (snapshot_step, task_step)) in steps.iter().zip(&command_steps).enumerate() {
            let task_verification = task
                .steps
                .iter()
                .find(|step| step.kind == "verification" && step.sequence == index as i64 * 2 + 1);
            let inputs = bound_mcp_policy_inputs(snapshot_step, task_step, task_verification)?;
            let normalized = normalize_mcp_command(&inputs.command);
            let command_hash = format!("{:x}", Sha256::digest(normalized.as_bytes()));
            if task_step.sequence != index as i64 * 2
                || task_step.status != crate::models::McpTaskStepStatus::Pending
                || snapshot_step["id"].as_str() != Some(task_step.id.as_str())
            {
                return Err(AppError::InvalidInput(
                    "MCP 计划命令哈希或顺序不匹配".into(),
                ));
            }
            let (action, controlled_verification) = mcp_action_for_command(&normalized)
                .ok_or_else(|| {
                    AppError::InvalidInput(format!(
                        "计划第 {} 步动作不受当前审批执行器支持",
                        index + 1
                    ))
                })?;
            let assessment =
                assess_mcp_command_step(db, &inputs.command, &action, &server.ai_policy)?;
            if risk_level_rank(assessment.level) > risk_level_rank(max_risk_level) {
                max_risk_level = assessment.level;
            }
            if index == 0 {
                primary_assessment = Some(assessment);
                primary_command = Some(inputs.command);
            }
            if let Some(command) = inputs.verification.as_deref() {
                CopilotPolicyService::authorize_plan_verification(
                    db,
                    server_id,
                    &server.alias,
                    command,
                )?;
            }
            let verification = inputs.verification.as_deref().map(normalize_mcp_command);
            if controlled_verification.is_some_and(|expected| Some(expected) != verification) {
                return Err(AppError::InvalidInput(
                    "MCP 后置验证内容与受控动作不匹配".into(),
                ));
            }
            if action == "mcp_readonly" && verification.is_none() {
                return Err(AppError::InvalidInput(
                    "只读 MCP 审批必须提供后置验证命令".into(),
                ));
            }
            if let Some(command) = verification.as_ref() {
                verification_steps.push(VerificationStep {
                    id: format!("mcp-verification-{}", index + 1),
                    label: format!("第 {} 步后置验证", index + 1),
                    command: command.clone(),
                    expected_result: if action == "mcp_readonly" {
                        "exit_code=0"
                    } else {
                        expected_service_state(&normalized).unwrap_or("active")
                    }
                    .into(),
                    required: true,
                });
            }
            execution_steps.push(PlanExecutionStep {
                id: snapshot_step["id"].as_str().unwrap_or_default().to_owned(),
                label: snapshot_step["label"]
                    .as_str()
                    .unwrap_or("未命名步骤")
                    .to_owned(),
                action,
                command: normalized,
                command_sha256: command_hash,
                verification_sha256: verification
                    .as_ref()
                    .map(|value| format!("{:x}", Sha256::digest(value.as_bytes()))),
                verification_command: verification,
            });
        }
        let first = execution_steps
            .first()
            .ok_or_else(|| AppError::InvalidInput("MCP 计划没有命令步骤".into()))?;
        let action = first.action.clone();
        let normalized = first.command.clone();
        let assessment = primary_assessment
            .ok_or_else(|| AppError::InvalidInput("MCP 计划没有可评估命令".into()))?;
        let server = McpApprovalAuthorization {
            db,
            token_id,
            server_id,
            server_alias: &server.alias,
            has_changes: execution_steps.iter().any(|step| step.action != "mcp_readonly"),
        }.check_current()?;
        let plan_id = uuid::Uuid::new_v4().to_string();
        let risk_level = match max_risk_level {
            RiskLevel::Extreme => ActionRiskLevel::Extreme,
            RiskLevel::High => ActionRiskLevel::High,
            RiskLevel::Medium => ActionRiskLevel::Medium,
            RiskLevel::LowReadOnly => ActionRiskLevel::LowReadonly,
            RiskLevel::Unknown => ActionRiskLevel::Unknown,
        };
        let plan = ActionPlan {
            id: plan_id.clone(),
            conversation_id: Some(format!("mcp:{}:{}", token_id, task_id)),
            action: action.clone(),
            summary: task.summary.clone(),
            original_request: format!(
                "MCP 客户端 {} / Token #{} 提交任务 {}",
                source_client, token_id, task_id
            ),
            original_command: primary_command
                .ok_or_else(|| AppError::InvalidInput("MCP 计划缺少原始命令".into()))?,
            normalized_command: normalized.clone(),
            command_sha256: format!("{:x}", Sha256::digest(normalized.as_bytes())),
            rule_version: policy_snapshot_version(&db.list_policy_rules(false)?),
            risk: PlanRiskAssessment {
                level: risk_level,
                reason: if assessment.level == max_risk_level {
                    assessment.reason
                } else {
                    format!(
                        "多步骤计划最高风险为 {:?}；首步：{}",
                        max_risk_level, assessment.reason
                    )
                },
                matched_rules: assessment.matched_rules,
                requires_approval: true,
            },
            targets: vec![ActionPlanTarget {
                server_id,
                server_alias: server.alias.clone(),
                role: "target".into(),
                status: "pending".into(),
            }],
            execution_steps,
            verification_steps,
            status: "pending_approval".into(),
            expires_at: task.expires_at,
            created_at: now,
        };
        let approval = db.publish_mcp_approval(&task, &plan, server_id)?;
        emit_approval_changed(app);
        AuditService::add_log(
            db,
            &server.alias,
            &normalized,
            "mcp",
            &format!(
                "pending_approval task_id={task_id} token_id={token_id} client={source_client}"
            ),
        )?;
        db.get_ai_approval(approval.id)?
            .ok_or_else(|| AppError::NotFound("MCP 审批创建后未找到".into()))
    }

    pub fn approve_and_execute(app: AppHandle, id: i64) -> Result<AiApproval, AppError> {
        let state = app.state::<crate::state::AppState>();
        let db = &state.db;
        // 已落库的执行审计只能走补写路径，不能再次批准或派发操作。
        let audit_retry = db.retry_mcp_execution_audit(id);
        if !matches!(audit_retry, Ok(false)) {
            emit_approval_changed(&app);
            audit_retry?;
            return db.get_ai_approval(id)?
                .ok_or_else(|| AppError::NotFound("审批记录不存在".into()));
        }
        let (approval, mcp_binding) = match db.take_ai_approval(id) {
            Ok(approval) => approval,
            Err(error) => {
                if let Ok(Some(item)) = db.get_ai_approval(id) {
                    let _ = AuditService::add_log(
                        db,
                        &item.server_alias,
                        &item.command,
                        "human",
                        &format!("blocked: {error}"),
                    );
                }
                return Err(error);
            }
        };
        let plan = match db.get_action_plan_for_approval(id)? {
            Some(plan) => plan,
            None => {
                if mcp_binding.is_some() {
                    db.fail_mcp_approval(
                        id,
                        Database::MCP_POLICY_INPUT_INVALIDATED,
                        Database::MCP_NEW_REQUEST_ID,
                    )?;
                } else {
                    db.finish_ai_approval(id, false, "缺少关联操作计划，未执行命令")?;
                }
                return Err(AppError::Custom("审批缺少关联操作计划".into()));
            }
        };
        let now = chrono::Utc::now().timestamp();
        if let Some(binding) = mcp_binding {
            return Self::approve_bound_mcp(app.clone(), db, &approval, &plan, &binding);
        }
        if plan.expires_at <= now || plan.status != "pending_approval" {
            db.finish_ai_approval(id, false, "操作计划已过期或状态不可执行")?;
            let _ = db.update_action_plan_status(&plan.id, "expired");
            let _ = db.update_approval_batch_status(&format!("batch-{}", plan.id), "expired");
            return Err(AppError::Custom("操作计划已过期或状态不可执行".into()));
        }
        let expected_hash = format!("{:x}", Sha256::digest(plan.normalized_command.as_bytes()));
        if plan.normalized_command != approval.command || plan.command_sha256 != expected_hash {
            db.finish_ai_approval(id, false, "操作计划命令哈希校验失败，未执行命令")?;
            let _ = db.update_action_plan_status(&plan.id, "failed");
            let _ = db.update_approval_batch_status(&format!("batch-{}", plan.id), "failed");
            return Err(AppError::Custom("操作计划命令哈希校验失败".into()));
        }
        let current_rules = db.list_policy_rules(false)?;
        if plan.rule_version != policy_snapshot_version(&current_rules) {
            db.finish_ai_approval(id, false, "策略规则版本已变化，请重新发起审批")?;
            let _ = db.update_action_plan_status(&plan.id, "failed");
            let _ = db.update_approval_batch_status(&format!("batch-{}", plan.id), "failed");
            return Err(AppError::Custom(
                "策略规则版本已变化，请重新发起审批".into(),
            ));
        }
        let current_assessment =
            CopilotPolicyService::assess_command(db, &plan.normalized_command)?;
        if matches!(current_assessment.level, RiskLevel::Extreme) || current_assessment.blocked {
            db.finish_ai_approval(id, false, "当前策略已阻断该操作，未执行命令")?;
            let _ = db.update_action_plan_status(&plan.id, "failed");
            let _ = db.update_approval_batch_status(&format!("batch-{}", plan.id), "failed");
            return Err(AppError::Custom("当前策略已阻断该操作".into()));
        }
        // 数据库存储的动作仍须按后端白名单复核，绝不从前端接收可执行命令。
        if !is_controlled_action(&approval.action, &approval.command) {
            db.finish_ai_approval(id, false, "动作不在受控白名单")?;
            let _ = db.update_action_plan_status(&plan.id, "failed");
            let _ = db.update_approval_batch_status(&format!("batch-{}", plan.id), "failed");
            return Err(AppError::Custom("审批动作不在受控白名单".into()));
        }
        if let Err(error) = AuditService::add_log(
            db,
            &approval.server_alias,
            &approval.command,
            "human",
            "approved",
        ) {
            db.finish_ai_approval(id, false, "审批审计记录失败，未执行命令")?;
            let _ = db.update_action_plan_status(&plan.id, "failed");
            let _ = db.update_approval_batch_status(&format!("batch-{}", plan.id), "failed");
            return Err(error);
        }

        if !plan.execution_steps.is_empty() {
            db.update_action_plan_status(&plan.id, "executing")?;
            db.update_approval_batch_status(&format!("batch-{}", plan.id), "executing")?;
            execute_approved_chat_plan(&app, id, &approval, &plan)?;
            return db
                .get_ai_approval(id)?
                .ok_or_else(|| AppError::NotFound("审批记录不存在".into()));
        }

        db.update_action_plan_status(&plan.id, "executing")?;
        db.update_approval_batch_status(&format!("batch-{}", plan.id), "executing")?;
        let result =
            run_service_preflight(db, approval.server_id, &approval.command).and_then(|()| {
                WorkbenchService::execute_with_timeout(
                    db,
                    WorkbenchCommandRequest {
                        server_id: approval.server_id,
                        command: approval.command.clone(),
                        password: None,
                        private_key_path: None,
                        passphrase: None,
                    },
                    30,
                )
            });
        let (mut success, mut detail) = match result {
            Ok(output) => (
                output.exit_code == 0,
                format!(
                    "exit_code={} {}",
                    output.exit_code,
                    redact_output(&output.stderr)
                ),
            ),
            Err(error) => (false, redact_output(&error.to_string())),
        };
        if success && (approval.action != "mcp_readonly" || !plan.verification_steps.is_empty()) {
            let verification_command = if approval.action == "mcp_readonly" {
                plan.verification_steps
                    .first()
                    .map(|step| step.command.clone())
                    .ok_or_else(|| AppError::Custom("MCP 审批缺少后置验证".into()))?
            } else {
                verification_command_for_action(&approval.action, &approval.command)
                    .ok_or_else(|| AppError::Custom("审批动作缺少后置验证".into()))?
            };
            let verification = CopilotPolicyService::authorize_plan_verification(
                db,
                approval.server_id,
                &approval.server_alias,
                &verification_command,
            )
            .and_then(|()| {
                WorkbenchService::execute_with_timeout(
                    db,
                    WorkbenchCommandRequest {
                        server_id: approval.server_id,
                        command: verification_command.clone(),
                        password: None,
                        private_key_path: None,
                        passphrase: None,
                    },
                    30,
                )
            });
            match verification {
                Ok(output)
                    if output.exit_code == 0
                        && (approval.action == "mcp_readonly"
                            || output.stdout.trim()
                                == expected_service_state(&approval.command)
                                    .unwrap_or("active")) =>
                {
                    detail.push_str(&format!(
                        "; verification={} {}",
                        approval.action,
                        output.stdout.trim()
                    ));
                }
                Ok(output) => {
                    success = false;
                    detail.push_str(&format!(
                        "; verification=failed exit_code={} output={}",
                        output.exit_code,
                        redact_output(&output.stdout)
                    ));
                }
                Err(error) => {
                    success = false;
                    detail.push_str(&format!(
                        "; verification=error {}",
                        redact_output(&error.to_string())
                    ));
                }
            }
        }
        db.finish_ai_approval(id, success, &detail)?;
        let final_status = if success { "completed" } else { "failed" };
        db.update_action_plan_status(&plan.id, final_status)?;
        db.update_approval_batch_status(&format!("batch-{}", plan.id), final_status)?;
        let event_details = format!(
            "approval_id={} success={} detail={}",
            approval.id, success, detail
        );
        let event_hash = format!(
            "{:x}",
            Sha256::digest(
                format!("{}|finished|copilot|{}|{}", plan.id, event_details, now).as_bytes()
            )
        );
        let _ = db.append_approval_event(
            &plan.id,
            Some(&format!("batch-{}", plan.id)),
            "finished",
            "copilot",
            &event_details,
            "",
            &event_hash,
            chrono::Utc::now().timestamp(),
        );
        emit_approval_changed(&app);
        AuditService::add_log(
            db,
            &approval.server_alias,
            &approval.command,
            "copilot",
            if success { "success" } else { "failed" },
        )?;
        db.get_ai_approval(id)?
            .ok_or_else(|| AppError::NotFound("审批记录不存在".into()))
    }

    fn approve_bound_mcp(
        app: AppHandle,
        db: &Database,
        approval: &AiApproval,
        plan: &ActionPlan,
        binding: &crate::models::McpApprovalBinding,
    ) -> Result<AiApproval, AppError> {
        let result = (|| {
            let task = db
                .get_mcp_operation_task(binding.token_id, &binding.task_id)?
                .ok_or_else(|| AppError::NotFound("MCP 审批任务不存在".into()))?;
            require_current_mcp_policy_inputs(db, &task)?;
            let inputs = match validate_mcp_approval_snapshot(&task, plan, &approval.command) {
                Ok(inputs) => inputs,
                Err(error) => {
                    db.invalidate_mcp_policy_input(&task)?;
                    return Err(error);
                }
            };
            if task.plan_id.as_deref() != Some(&plan.id)
                || task.status != crate::models::McpTaskStatus::PendingApproval
                || plan.status != "pending_approval"
            {
                return Err(AppError::InvalidInput(
                    "MCP 审批状态、有效期或规则版本已变化".into(),
                ));
            }
            let server = McpApprovalAuthorization {
                db,
                token_id: binding.token_id,
                server_id: approval.server_id,
                server_alias: &approval.server_alias,
                has_changes: plan.execution_steps.iter().any(|step| step.action != "mcp_readonly"),
            }.check_plan(plan, task.expires_at)?;
            reassess_mcp_approval_steps(db, &server, plan, &inputs)?;
            AuditService::add_log(
                db,
                &approval.server_alias,
                &approval.command,
                "human",
                "approved",
            )?;
            if !db.queue_mcp_approval(approval.id, &plan.id)? {
                return Err(AppError::InvalidInput(
                    "MCP 审批状态已变化，未进入执行队列".into(),
                ));
            }
            Ok::<(), AppError>(())
        })();
        if let Err(error) = result {
            db.fail_mcp_approval(
                approval.id,
                "approval_preflight_failed",
                &redact_output(&error.to_string()),
            )?;
            emit_approval_changed(&app);
            return Err(error);
        }

        emit(
            &app,
            "mcp-task",
            "MCP task queued for background execution",
            Some(&approval.server_alias),
            false,
        );
        let task_id = binding.task_id.clone();
        let id = approval.id;
        tauri::async_runtime::spawn_blocking(move || {
            if let Err(error) = execute_queued_mcp_approval(app, id, task_id) {
                log::error!("MCP 后台任务执行失败: {}", error);
            }
        });
        db.get_ai_approval(id)?
            .ok_or_else(|| AppError::NotFound("审批记录不存在".into()))
    }

}

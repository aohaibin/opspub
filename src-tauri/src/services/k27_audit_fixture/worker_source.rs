fn execute_queued_mcp_approval(
    app: AppHandle,
    approval_id: i64,
    task_id: String,
) -> Result<(), AppError> {
    let _execution_slot = MCP_EXECUTION_SLOT
        .lock()
        .map_err(|_| AppError::Custom("MCP execution slot is poisoned".into()))?;
    let state = app.state::<crate::state::AppState>();
    let db = &state.db;
    let binding = db
        .get_mcp_approval_binding(approval_id)?
        .ok_or_else(|| AppError::NotFound("MCP approval binding not found".into()))?;
    if binding.task_id != task_id {
        return Err(AppError::InvalidInput("MCP task binding changed".into()));
    }
    let audit_retry = db.retry_mcp_execution_audit(approval_id);
    if !matches!(audit_retry, Ok(false)) {
        emit_approval_changed(&app);
        return audit_retry.map(|_| ());
    }
    if !db.start_queued_mcp_approval(approval_id, &task_id, chrono::Utc::now().timestamp())? {
        return Ok(());
    }
    emit(
        &app,
        "mcp-task",
        "MCP task started",
        Some("background task"),
        false,
    );

    let task = db
        .get_mcp_operation_task(binding.token_id, &task_id)?
        .ok_or_else(|| AppError::NotFound("MCP task not found".into()))?;
    let approval = db
        .get_ai_approval(approval_id)?
        .ok_or_else(|| AppError::NotFound("approval not found".into()))?;
    let plan = db
        .get_action_plan_for_approval(approval_id)?
        .ok_or_else(|| AppError::NotFound("approval plan not found".into()))?;
    let authorization = McpApprovalAuthorization {
        db,
        token_id: binding.token_id,
        server_id: approval.server_id,
        server_alias: &approval.server_alias,
        has_changes: plan.execution_steps.iter().any(|step| step.action != "mcp_readonly"),
    };
    let result = (|| -> Result<(bool, String), AppError> {
        if plan.status != "executing" {
            return Err(AppError::InvalidInput(
                "MCP 审批计划未进入执行状态".into(),
            ));
        }
        let policy_inputs = validate_mcp_approval_snapshot(&task, &plan, &approval.command)?;
        let mut detail = String::new();
        let mut success = true;
        for (index, (execution_step, inputs)) in
            plan.execution_steps.iter().zip(&policy_inputs).enumerate()
        {
            if db.mcp_operation_task_cancel_requested(&task_id)? {
                detail.push_str("cancelled before next command step; remote commands already completed remain effective");
                db.skip_pending_mcp_operation_steps(
                    &task_id,
                    chrono::Utc::now().timestamp(),
                    "skipped after cancellation",
                )?;
                success = false;
                break;
            }
            let current_task = db
                .get_mcp_operation_task(binding.token_id, &task_id)?
                .ok_or_else(|| AppError::NotFound("MCP task not found".into()))?;
            authorization.check_step(&plan, current_task.expires_at, execution_step, inputs)?;
            let (current_action, _) =
                mcp_action_for_command(&execution_step.command).ok_or_else(|| {
                    AppError::InvalidInput("MCP command step is no longer supported".into())
                })?;
            if current_action != execution_step.action {
                return Err(AppError::InvalidInput(
                    "MCP step action or server policy changed".into(),
                ));
            }
            let command_step = current_task
                .steps
                .iter()
                .find(|step| step.kind == "command" && step.sequence == index as i64 * 2)
                .ok_or_else(|| AppError::InvalidInput("MCP command step is missing".into()))?;
            if command_step.input_sha256 != mcp_policy_input_sha256(&inputs.command) {
                return Err(AppError::InvalidInput(
                    "MCP command step hash changed".into(),
                ));
            }
            if let Some(command) = inputs.verification.as_deref() {
                CopilotPolicyService::authorize_plan_verification(
                    db,
                    approval.server_id,
                    &approval.server_alias,
                    command,
                )?;
            }
            if !db.transition_mcp_operation_step(
                &task_id,
                &command_step.id,
                crate::models::McpTaskStepStatus::Pending,
                crate::models::McpTaskStepStatus::Running,
                chrono::Utc::now().timestamp(),
                None,
                None,
            )? {
                return Err(AppError::InvalidInput(
                    "MCP command step was already processed".into(),
                ));
            }
            let deployment_run_id =
                DeploymentService::is_mcp_deployment_command(&execution_step.command)
                    .then(uuid::Uuid::new_v4);
            let output = if let Some(run_id) = deployment_run_id {
                let verification = execution_step
                    .verification_command
                    .as_deref()
                    .ok_or_else(|| AppError::InvalidInput("部署计划缺少健康验证命令".into()))?;
                validate_mcp_deployment_target(
                    db,
                    &execution_step.command,
                    verification,
                    approval.server_id,
                )?;
                authorization.check_step(&plan, current_task.expires_at, execution_step, inputs)?;
                DeploymentService::execute_mcp_command(
                    app.clone(),
                    &execution_step.command,
                    verification,
                    600,
                    run_id,
                )
            } else {
                run_service_preflight(db, approval.server_id, &execution_step.command).and_then(
                    |()| {
                        // 服务预检可能等待远端响应，分派主命令前重新读取授权。
                        authorization.check_step(&plan, current_task.expires_at, execution_step, inputs)?;
                        WorkbenchService::execute_with_timeout(
                            db,
                            WorkbenchCommandRequest {
                                server_id: approval.server_id,
                                command: execution_step.command.clone(),
                                password: None,
                                private_key_path: None,
                                passphrase: None,
                            },
                            30,
                        )
                    },
                )
            };
            let (command_ok, command_result, exit_code) = match output {
                Ok(output) => (
                    output.exit_code == 0,
                    format!(
                        "step={} exit_code={} {}",
                        index + 1,
                        output.exit_code,
                        redact_output(&output.stderr)
                    ),
                    Some(output.exit_code),
                ),
                Err(error) => (
                    false,
                    format!(
                        "step={} error={}",
                        index + 1,
                        redact_output(&error.to_string())
                    ),
                    None,
                ),
            };
            db.transition_mcp_operation_step(
                &task_id,
                &command_step.id,
                crate::models::McpTaskStepStatus::Running,
                if command_ok {
                    crate::models::McpTaskStepStatus::Succeeded
                } else {
                    crate::models::McpTaskStepStatus::Failed
                },
                chrono::Utc::now().timestamp(),
                Some(&command_result),
                exit_code,
            )?;
            if !detail.is_empty() {
                detail.push_str("; ");
            }
            detail.push_str(&command_result);
            if !command_ok {
                db.skip_pending_mcp_operation_steps(
                    &task_id,
                    chrono::Utc::now().timestamp(),
                    "skipped after a previous command failed",
                )?;
                success = false;
                break;
            }
            if let Some(verification_command) = execution_step.verification_command.as_deref() {
                if db.mcp_operation_task_cancel_requested(&task_id)? {
                    detail.push_str(
                        "; cancelled before verification; remote command may have completed",
                    );
                    db.skip_pending_mcp_operation_steps(
                        &task_id,
                        chrono::Utc::now().timestamp(),
                        "skipped after cancellation",
                    )?;
                    success = false;
                    break;
                }
                let current_task = db
                    .get_mcp_operation_task(binding.token_id, &task_id)?
                    .ok_or_else(|| AppError::NotFound("MCP task not found".into()))?;
                authorization.check_step(&plan, current_task.expires_at, execution_step, inputs)?;
                CopilotPolicyService::authorize_plan_verification(
                    db,
                    approval.server_id,
                    &approval.server_alias,
                    inputs.verification.as_deref().ok_or_else(|| {
                        AppError::InvalidInput("MCP original verification is missing".into())
                    })?,
                )?;
                let verification_step = current_task.steps.iter().find(|step| {
                    step.kind == "verification" && step.sequence == index as i64 * 2 + 1
                });
                if verification_step.is_none_or(|step| {
                    inputs
                        .verification
                        .as_deref()
                        .is_none_or(|command| step.input_sha256 != mcp_policy_input_sha256(command))
                }) {
                    return Err(AppError::InvalidInput(
                        "MCP verification step hash changed".into(),
                    ));
                }
                let step = verification_step.ok_or_else(|| {
                    AppError::InvalidInput("MCP verification step is missing".into())
                })?;
                if !db.claim_mcp_verification_step(
                    &task_id,
                    &step.id,
                    &step.input_sha256,
                    chrono::Utc::now().timestamp(),
                )? {
                    return Err(AppError::InvalidInput(
                        "MCP verification step could not be claimed; verification was not dispatched".into(),
                    ));
                }
                let verification = WorkbenchService::execute_with_timeout(
                    db,
                    WorkbenchCommandRequest {
                        server_id: approval.server_id,
                        command: verification_command.into(),
                        password: None,
                        private_key_path: None,
                        passphrase: None,
                    },
                    30,
                );
                let (verification_ok, verification_result, verification_exit_code) =
                    match verification {
                        Ok(output) => (
                            output.exit_code == 0
                                && (execution_step.action == "mcp_readonly"
                                    || execution_step.action.starts_with("mcp_deployment_")
                                    || output.stdout.trim()
                                        == expected_service_state(&execution_step.command)
                                            .unwrap_or("active")),
                            format!(
                                "verification_step={} exit_code={} output={}",
                                index + 1,
                                output.exit_code,
                                redact_output(&output.stdout)
                            ),
                            Some(output.exit_code),
                        ),
                        Err(error) => (
                            false,
                            format!(
                                "verification_step={} error={}",
                                index + 1,
                                redact_output(&error.to_string())
                            ),
                            None,
                        ),
                    };
                if let Some(run_id) = deployment_run_id {
                    if let Some((target_id, _, _, _)) =
                        DeploymentService::mcp_deployment_marker(&execution_step.command)
                    {
                        DeploymentService::record_mcp_verification(
                            db,
                            run_id,
                            &target_id,
                            verification_ok,
                            &verification_result,
                        )?;
                    }
                }
                if let Some(step) = verification_step {
                    db.transition_mcp_operation_step(
                        &task_id,
                        &step.id,
                        crate::models::McpTaskStepStatus::Running,
                        if verification_ok {
                            crate::models::McpTaskStepStatus::Succeeded
                        } else {
                            crate::models::McpTaskStepStatus::Failed
                        },
                        chrono::Utc::now().timestamp(),
                        Some(&verification_result),
                        verification_exit_code,
                    )?;
                }
                detail.push_str("; ");
                detail.push_str(&verification_result);
                if !verification_ok {
                    db.skip_pending_mcp_operation_steps(
                        &task_id,
                        chrono::Utc::now().timestamp(),
                        "skipped after verification failed",
                    )?;
                    success = false;
                    break;
                }
                if index + 1 < plan.execution_steps.len() {
                    db.transition_mcp_operation_task(
                        &task_id,
                        crate::models::McpTaskStatus::Verifying,
                        crate::models::McpTaskStatus::Executing,
                        chrono::Utc::now().timestamp(),
                        None,
                        None,
                    )?;
                }
            }
        }
        Ok((success, detail))
    })();

    let (success, detail) = match result {
        Ok(result) => result,
        Err(error) => (false, redact_output(&error.to_string())),
    };
    db.finish_running_mcp_approval(approval_id, success, &detail)?;
    let audit_result = db.retry_mcp_execution_audit(approval_id);
    emit_approval_changed(&app);
    audit_result?;
    Ok(())
}


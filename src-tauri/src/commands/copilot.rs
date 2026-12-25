use crate::error::CommandError;
use crate::models::{
    AiApproval, AiApprovalDetail, AiLockState, CopilotProgress, CopilotRequest, CopilotResponse,
};
use crate::services::copilot::CopilotService;
use tauri::Emitter;

#[tauri::command]
pub async fn copilot_chat(
    app: tauri::AppHandle,
    request: CopilotRequest,
) -> Result<CopilotResponse, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let request_id = request.request_id.clone();
        let result = CopilotService::chat(app.clone(), request);
        let (kind, stage, message): (&str, &str, String) = match &result {
            Ok(_) => ("done", "completed", "本轮处理完成".into()),
            Err(error) => ("error", "failed", error.to_string()),
        };
        let _ = app.emit(
            "copilot-progress",
            CopilotProgress {
                request_id,
                kind: kind.into(),
                stage: stage.into(),
                message,
                server_alias: None,
                tool: None,
                status: None,
                delta: None,
                round: None,
                step: None,
                tool_call_id: None,
                duration_ms: None,
                completed: true,
            },
        );
        result.map_err(CommandError::from)
    })
    .await
    .map_err(|error| CommandError {
        code: "INTERNAL".into(),
        message: format!("AI 助手任务异常终止: {error}"),
    })?
}

#[tauri::command]
pub async fn explain_copilot_command(
    app: tauri::AppHandle,
    profile_id: String,
    command_text: String,
) -> Result<String, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        CopilotService::explain_command(&app, &profile_id, &command_text)
            .map_err(CommandError::from)
    })
    .await
    .map_err(|error| CommandError {
        code: "INTERNAL".into(),
        message: format!("命令解析任务异常终止: {error}"),
    })?
}

#[tauri::command]
pub async fn ask_workspace_assistant(
    app: tauri::AppHandle,
    profile_id: String,
    prompt: String,
) -> Result<String, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        CopilotService::ask_workspace(&app, &profile_id, &prompt).map_err(CommandError::from)
    })
    .await
    .map_err(|_| CommandError {
        code: "INTERNAL".into(),
        message: "窗口助手任务异常终止".into(),
    })?
}

#[tauri::command]
pub fn get_ai_lock(app: tauri::AppHandle) -> Result<AiLockState, CommandError> {
    CopilotService::get_lock(&app).map_err(Into::into)
}

#[tauri::command]
pub fn set_ai_lock(app: tauri::AppHandle, duration: String) -> Result<AiLockState, CommandError> {
    CopilotService::set_lock(&app, &duration).map_err(Into::into)
}

#[tauri::command]
pub fn list_ai_approvals(app: tauri::AppHandle) -> Result<Vec<AiApproval>, CommandError> {
    CopilotService::list_approvals(&app).map_err(Into::into)
}

#[tauri::command]
pub fn list_ai_approval_details(
    app: tauri::AppHandle,
) -> Result<Vec<AiApprovalDetail>, CommandError> {
    CopilotService::list_approval_details(&app).map_err(Into::into)
}

#[tauri::command]
pub fn reject_ai_approval(
    app: tauri::AppHandle,
    id: i64,
    reason: Option<String>,
) -> Result<(), CommandError> {
    CopilotService::reject_approval(&app, id, reason.as_deref().unwrap_or("人工审批驳回"))
        .map_err(Into::into)
}

#[tauri::command]
pub async fn approve_ai_approval(
    app: tauri::AppHandle,
    id: i64,
) -> Result<AiApproval, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        CopilotService::approve_and_execute(app, id).map_err(CommandError::from)
    })
    .await
    .map_err(|error| CommandError {
        code: "INTERNAL".into(),
        message: format!("审批任务异常终止: {error}"),
    })?
}

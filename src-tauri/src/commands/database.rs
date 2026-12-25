use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::error::CommandError;
use crate::models::{
    DatabaseColumnInput, DatabaseColumnItem, DatabaseConnection, DatabaseConnectionInput,
    DatabaseProbeResult, DatabaseQueryRequest, DatabaseQueryResult, DatabaseTableItem,
    MongoCollectionItem, RedisKeyDetail, RedisKeyItem, RedisKeyPage, RedisScanPosition,
    SearchIndexItem, SearchPage,
};
use crate::services::database_connection::{
    DatabaseConnectionService, MinioBucket, MinioDownloadResult, MinioDownloadTarget, MinioObjectMetadata,
    MinioObjectPage, MongoBrowsePage, MongoBrowseTarget, MongoExportTarget,
};
use crate::state::AppState;

fn database_task_error(error: impl std::fmt::Display) -> CommandError {
    log::error!("数据库后台任务异常结束: {error}");
    CommandError {
        code: "INTERNAL".into(),
        message: format!("数据库后台任务异常结束: {error}"),
    }
}

#[tauri::command]
pub fn list_database_connections(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<DatabaseConnection>, CommandError> {
    DatabaseConnectionService::list(&state.db).map_err(CommandError::from)
}

#[tauri::command]
pub fn add_database_connection(
    state: tauri::State<'_, AppState>,
    input: DatabaseConnectionInput,
) -> Result<DatabaseConnection, CommandError> {
    DatabaseConnectionService::create(&state.db, input).map_err(CommandError::from)
}

#[tauri::command]
pub fn update_database_connection(
    state: tauri::State<'_, AppState>,
    id: i64,
    input: DatabaseConnectionInput,
) -> Result<DatabaseConnection, CommandError> {
    DatabaseConnectionService::update(&state.db, id, input).map_err(CommandError::from)
}

#[tauri::command]
pub fn delete_database_connection(
    state: tauri::State<'_, AppState>,
    id: i64,
) -> Result<bool, CommandError> {
    DatabaseConnectionService::delete(&state.db, id).map_err(CommandError::from)
}

#[tauri::command]
pub async fn test_database_connection(
    app: tauri::AppHandle,
    input: DatabaseConnectionInput,
) -> Result<DatabaseProbeResult, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::test_draft(&state.db, input).map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn test_saved_database_connection(
    app: tauri::AppHandle,
    id: i64,
) -> Result<DatabaseProbeResult, CommandError> {
    DatabaseConnectionService::test_saved(&app.state::<AppState>().db, id)
        .await
        .map_err(CommandError::from)
}

#[cfg(test)]
mod tests {
    use super::database_task_error;

    #[test]
    fn database_test_task_panic_becomes_a_command_error() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("create test runtime");
        let join_error = runtime.block_on(async {
            tokio::task::spawn_blocking(|| panic!("simulated database driver panic"))
                .await
                .expect_err("the simulated task must panic")
        });

        let command_error = database_task_error(join_error);
        assert_eq!(command_error.code, "INTERNAL");
        assert!(command_error
            .message
            .contains("simulated database driver panic"));
    }
}

#[tauri::command]
pub async fn execute_database_query(
    app: tauri::AppHandle,
    request: DatabaseQueryRequest,
) -> Result<DatabaseQueryResult, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::execute_query(&state.db, request).map_err(CommandError::from)
    })
    .await
    .map_err(|error| CommandError {
        code: "INTERNAL".into(),
        message: format!("数据库查询任务异常结束: {error}"),
    })?
}

#[tauri::command]
pub async fn list_sql_databases(
    app: tauri::AppHandle,
    connection_id: i64,
) -> Result<Vec<String>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::list_sql_databases(&state.db, connection_id)
            .map_err(CommandError::from)
    })
    .await
    .map_err(|error| CommandError {
        code: "INTERNAL".into(),
        message: format!("数据库列表查询任务异常结束: {error}"),
    })?
}

#[tauri::command]
pub async fn list_database_tables(
    app: tauri::AppHandle,
    connection_id: i64,
    database_name: Option<String>,
) -> Result<Vec<DatabaseTableItem>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::list_database_tables(
            &state.db,
            connection_id,
            database_name.as_deref(),
        )
        .map_err(CommandError::from)
    })
    .await
    .map_err(|error| CommandError {
        code: "INTERNAL".into(),
        message: format!("数据库结构查询任务异常结束: {error}"),
    })?
}

#[tauri::command]
pub async fn list_database_columns(
    app: tauri::AppHandle,
    connection_id: i64,
    database_name: Option<String>,
    table_name: String,
) -> Result<Vec<DatabaseColumnItem>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::list_database_columns(
            &state.db,
            connection_id,
            database_name.as_deref(),
            &table_name,
        )
        .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn add_database_column(
    app: tauri::AppHandle,
    input: DatabaseColumnInput,
) -> Result<bool, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::add_database_column(&state.db, input).map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn drop_database_column(
    app: tauri::AppHandle,
    connection_id: i64,
    database_name: Option<String>,
    table_name: String,
    column_name: String,
) -> Result<bool, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::drop_database_column(
            &state.db,
            connection_id,
            database_name.as_deref(),
            &table_name,
            &column_name,
        )
        .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn get_table_ddl(
    app: tauri::AppHandle,
    connection_id: i64,
    database_name: Option<String>,
    table_name: String,
) -> Result<String, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::get_table_ddl(
            &state.db,
            connection_id,
            database_name.as_deref(),
            &table_name,
        )
        .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn scan_redis_keys(
    app: tauri::AppHandle,
    connection_id: i64,
    pattern: String,
    position: Option<RedisScanPosition>,
) -> Result<RedisKeyPage, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::scan_redis_keys(&state.db, connection_id, &pattern, position)
            .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn inspect_redis_key(
    app: tauri::AppHandle,
    connection_id: i64,
    key: String,
) -> Result<RedisKeyDetail, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::inspect_redis_key(&state.db, connection_id, &key)
            .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn search_cluster_health(
    app: tauri::AppHandle,
    connection_id: i64,
) -> Result<serde_json::Value, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::search_cluster_health(&state.db, connection_id)
            .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn list_search_indices(
    app: tauri::AppHandle,
    connection_id: i64,
) -> Result<Vec<SearchIndexItem>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::list_search_indices(&state.db, connection_id)
            .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn get_search_mapping(
    app: tauri::AppHandle,
    connection_id: i64,
    index: String,
) -> Result<serde_json::Value, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::get_search_mapping(&state.db, connection_id, &index)
            .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn search_documents(
    app: tauri::AppHandle,
    connection_id: i64,
    index: String,
    query: String,
    from: u32,
    size: u32,
) -> Result<SearchPage, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::search_documents(&state.db, connection_id, &index, &query, from, size)
            .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn list_minio_buckets(
    app: tauri::AppHandle,
    connection_id: i64,
) -> Result<Vec<MinioBucket>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::list_minio_buckets(&state.db, connection_id)
            .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn list_minio_objects(
    window: WebviewWindow,
    connection_id: i64,
    bucket: String,
    prefix: Option<String>,
    cursor: Option<uuid::Uuid>,
    limit: Option<u16>,
) -> Result<MinioObjectPage, CommandError> {
    let owner = window.label().to_owned();
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::list_minio_objects(
            &state.db,
            &state.minio_browses,
            &owner,
            connection_id,
            &bucket,
            prefix.as_deref().unwrap_or_default(),
            cursor,
            limit.unwrap_or(100),
        )
        .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn get_minio_object_metadata(
    app: tauri::AppHandle,
    connection_id: i64,
    bucket: String,
    key: String,
) -> Result<MinioObjectMetadata, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::minio_object_metadata(&state.db, connection_id, &bucket, &key)
            .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn download_minio_object(
    window: WebviewWindow,
    connection_id: i64,
    bucket: String,
    key: String,
) -> Result<Option<MinioDownloadResult>, CommandError> {
    let app = window.app_handle().clone();
    let confirmed = DatabaseConnectionService::prepare_minio_download(
        &app.state::<AppState>().db, connection_id, &bucket, &key,
    )
        .map_err(CommandError::from)?;

    let (send, receive) = tokio::sync::oneshot::channel();
    // 使用固定建议名，避免远端对象键影响本地文件路径。
    let dialog = app.dialog().file().set_title("保存 MinIO 对象").set_file_name("minio-object.bin");
    #[cfg(any(windows, target_os = "macos"))]
    let dialog = dialog.set_parent(&window);
    dialog.save_file(move |selected| {
        let target = selected
            .map(|selected| {
                let path = selected.into_path().map_err(|_| {
                    crate::error::AppError::InvalidInput("请选择本地下载文件".into())
                })?;
                MinioDownloadTarget::bind(&path)
            })
            .transpose();
        let _ = send.send(target);
    });
    let Some(destination) = receive
        .await
        .map_err(database_task_error)?
        .map_err(CommandError::from)?
    else {
        return Ok(None);
    };
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::download_minio_object(
            &state.db,
            &confirmed,
            &bucket,
            &key,
            &destination,
        )
        .map(Some)
        .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn list_redis_keys(
    app: tauri::AppHandle,
    connection_id: i64,
    pattern: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<RedisKeyItem>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::list_redis_keys(
            &state.db,
            connection_id,
            pattern.as_deref(),
            limit.unwrap_or(200),
        )
        .map_err(CommandError::from)
    })
    .await
    .map_err(|error| CommandError {
        code: "INTERNAL".into(),
        message: format!("Redis 键查询任务异常结束: {error}"),
    })?
}

#[tauri::command]
pub async fn get_redis_value(
    app: tauri::AppHandle,
    connection_id: i64,
    key: String,
) -> Result<String, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::get_redis_value(&state.db, connection_id, &key)
            .map_err(CommandError::from)
    })
    .await
    .map_err(|error| CommandError {
        code: "INTERNAL".into(),
        message: format!("Redis 值查询任务异常结束: {error}"),
    })?
}

#[tauri::command]
pub async fn browse_mongo(
    window: WebviewWindow,
    connection_id: i64,
    target: MongoBrowseTarget,
    cursor: Option<u32>,
    limit: Option<u32>,
) -> Result<MongoBrowsePage, CommandError> {
    let owner = window.label().to_owned();
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::browse_mongo(
            &state.db,
            &state.mongo_exports,
            &owner,
            connection_id,
            target,
            cursor,
            limit,
        )
        .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn revoke_mongo_export(
    window: WebviewWindow,
    export_token: uuid::Uuid,
) -> Result<(), CommandError> {
    let owner = window.label().to_owned();
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<AppState>()
            .mongo_exports
            .revoke(&owner, export_token)
            .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn export_mongo_page(
    window: WebviewWindow,
    connection_id: i64,
    export_token: uuid::Uuid,
) -> Result<Option<usize>, CommandError> {
    let owner = window.label().to_owned();
    let prepare_owner = owner.clone();
    let app = window.app_handle().clone();
    let prepare_app = app.clone();
    let page = tauri::async_runtime::spawn_blocking(move || {
        let state = prepare_app.state::<AppState>();
        DatabaseConnectionService::prepare_mongo_export(
            &state.db,
            &state.mongo_exports,
            &prepare_owner,
            connection_id,
            export_token,
        )
    })
    .await
    .map_err(database_task_error)?
    .map_err(CommandError::from)?;

    let title = if page.truncated() {
        "导出当前页 MongoDB 文档（含裁切）"
    } else {
        "导出当前页 MongoDB 文档"
    };
    let (send, receive) = tokio::sync::oneshot::channel();
    // The renderer supplies neither a destination path nor the JSON to be written.
    let dialog = app
        .dialog()
        .file()
        .set_title(title)
        .set_file_name("mongo-page.json")
        .add_filter("JSON", &["json"]);
    #[cfg(any(windows, target_os = "macos"))]
    let dialog = dialog.set_parent(&window);
    dialog.save_file(move |selected| {
        // Capture the selected parent while handling the native result, before handing off.
        let target = selected
            .map(|selected| {
                let path = selected.into_path().map_err(|_| {
                    crate::error::AppError::InvalidInput("请选择本地 .json 文件。".into())
                })?;
                MongoExportTarget::bind(&path)
            })
            .transpose();
        let _ = send.send(target);
    });
    let Some(target) = receive
        .await
        .map_err(database_task_error)?
        .map_err(CommandError::from)?
    else {
        return Ok(None);
    };
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::save_mongo_export(
            &state.db,
            &state.mongo_exports,
            &owner,
            connection_id,
            export_token,
            &page,
            &target,
        )
        .map(Some)
        .map_err(CommandError::from)
    })
    .await
    .map_err(database_task_error)?
}

#[tauri::command]
pub async fn list_mongo_collections(
    app: tauri::AppHandle,
    connection_id: i64,
) -> Result<Vec<MongoCollectionItem>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::list_mongo_collections(&state.db, connection_id)
            .map_err(CommandError::from)
    })
    .await
    .map_err(|error| CommandError {
        code: "INTERNAL".into(),
        message: format!("MongoDB 集合查询任务异常结束: {error}"),
    })?
}

#[tauri::command]
pub async fn query_mongo_collection(
    app: tauri::AppHandle,
    connection_id: i64,
    collection: String,
    limit: Option<u32>,
) -> Result<String, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        DatabaseConnectionService::query_mongo_collection(
            &state.db,
            connection_id,
            &collection,
            limit.unwrap_or(100),
        )
        .map_err(CommandError::from)
    })
    .await
    .map_err(|error| CommandError {
        code: "INTERNAL".into(),
        message: format!("MongoDB 文档查询任务异常结束: {error}"),
    })?
}

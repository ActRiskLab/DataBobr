use crate::application::shared_canvas::{execute, SharedCanvasCommand};
use crate::runtime::state::ApplicationState;
use crate::runtime::RuntimeContext;
use crate::shared_canvas::{SharedCanvasInfo, SharedCanvasState, UpdateSharedCanvasRequest};
use std::sync::Arc;
use tauri::{AppHandle, Manager};

#[tauri::command]
pub async fn get_shared_canvas_state(app: AppHandle) -> Result<SharedCanvasState, String> {
    let value = execute(
        &app.state::<RuntimeContext>(),
        &app.state::<Arc<ApplicationState>>(),
        SharedCanvasCommand::GetState,
    )
    .await?;
    serde_json::from_value(value).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn update_shared_canvas_state(
    app: AppHandle,
    request: UpdateSharedCanvasRequest,
) -> Result<SharedCanvasState, String> {
    let value = execute(
        &app.state::<RuntimeContext>(),
        &app.state::<Arc<ApplicationState>>(),
        SharedCanvasCommand::UpdateState(request),
    )
    .await?;
    serde_json::from_value(value).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_shared_canvas_info(app: AppHandle) -> Result<SharedCanvasInfo, String> {
    let value = execute(
        &app.state::<RuntimeContext>(),
        &app.state::<Arc<ApplicationState>>(),
        SharedCanvasCommand::GetInfo,
    )
    .await?;
    serde_json::from_value(value).map_err(|e| e.to_string())
}

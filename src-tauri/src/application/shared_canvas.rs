use crate::runtime::{state::ApplicationState, RuntimeContext};
use crate::shared_canvas::{
    self, SharedCanvasInfo, SharedCanvasState, UpdateSharedCanvasRequest,
};
use serde_json::Value;

#[derive(Clone, Debug)]
pub enum SharedCanvasCommand {
    GetState,
    UpdateState(UpdateSharedCanvasRequest),
    GetInfo,
}

pub async fn execute(
    runtime: &RuntimeContext,
    state: &ApplicationState,
    command: SharedCanvasCommand,
) -> Result<Value, String> {
    match command {
        SharedCanvasCommand::GetState => {
            let guard = state.shared_canvas.read().await;
            serde_json::to_value(&*guard).map_err(|e| e.to_string())
        }
        SharedCanvasCommand::UpdateState(mut req) => {
            if req.source.is_none() {
                req.source = Some("gui".to_string());
            }
            let updated: SharedCanvasState =
                shared_canvas::apply_update(&state.shared_canvas, Some(&runtime.events), req).await;
            serde_json::to_value(updated).map_err(|e| e.to_string())
        }
        SharedCanvasCommand::GetInfo => {
            let info: SharedCanvasInfo = shared_canvas::current_info(runtime.paths.data_dir());
            serde_json::to_value(info).map_err(|e| e.to_string())
        }
    }
}

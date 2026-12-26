use seelen_core::{resource::WidgetId, system_state::CaseFanStatus};
use slu_ipc::{
    ServiceIpc,
    messages::{IpcResponse, SvcAction},
};

use crate::{error::Result, widgets::webview::WidgetWebviewLabel};

impl crate::tauri_handlers::Handlers {
    pub async fn get_case_fan_status(webview: tauri::WebviewWindow) -> Result<CaseFanStatus> {
        let widget = WidgetWebviewLabel::try_from_raw(webview.label())?.widget_id;
        if widget != WidgetId::known_settings() && widget != WidgetId::known_toolbar() {
            return Err("Only Settings and the toolbar can read case fan status".into());
        }
        request_status(SvcAction::GetCaseFanStatus).await
    }

    pub async fn set_case_fan_enabled(
        webview: tauri::WebviewWindow,
        enabled: bool,
    ) -> Result<CaseFanStatus> {
        require_settings(&webview)?;
        request_status(SvcAction::SetCaseFanEnabled(enabled)).await
    }
}

fn require_settings(webview: &tauri::WebviewWindow) -> Result<()> {
    if WidgetWebviewLabel::try_from_raw(webview.label())?.widget_id != WidgetId::known_settings() {
        return Err("Only Settings can access case fan controls".into());
    }
    Ok(())
}

async fn request_status(action: SvcAction) -> Result<CaseFanStatus> {
    match ServiceIpc::request(action).await? {
        IpcResponse::CaseFanStatus(status) => Ok(status),
        IpcResponse::Err(error) => Err(error.into()),
        IpcResponse::Success => Err("The desktop service did not return the fan status".into()),
    }
}

use std::{
    collections::VecDeque,
    fmt::Write as _,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use seelen_core::resource::WidgetId;
use tauri_plugin_dialog::DialogExt;

use crate::{
    error::Result, platform::paths, system_modules::monitors::MonitorManager,
    utils::atomic_write_file, widgets::webview::WidgetWebviewLabel,
};

const MAX_SOURCE_BYTES: u64 = 512 * 1024;
const MAX_EVENTS: usize = 150;

impl crate::tauri_handlers::Handlers {
    pub async fn export_desktop_diagnostics(
        webview: tauri::WebviewWindow,
    ) -> Result<Option<String>> {
        if WidgetWebviewLabel::try_from_raw(webview.label())?.widget_id
            != WidgetId::known_settings()
        {
            return Err("Only Settings can export desktop diagnostics".into());
        }
        tauri::async_runtime::spawn_blocking(move || {
            let Some(destination) = webview
                .dialog()
                .file()
                .set_parent(&webview)
                .set_file_name("MacDock-Win-diagnostics.txt")
                .add_filter("Text", &["txt"])
                .blocking_save_file()
            else {
                return Ok(None);
            };
            let path = destination.into_path().map_err(|error| error.to_string())?;
            let report = build_report(&paths::local_data_dir()?);
            atomic_write_file(&path, report.as_bytes())?;
            Ok(Some(path.to_string_lossy().into_owned()))
        })
        .await?
    }
}

fn build_report(local_data: &Path) -> String {
    let mut report = format!(
        "MacDock-Win desktop diagnostics\nVersion: {} ({})\nArchitecture: {}\n\n",
        env!("CARGO_PKG_VERSION"),
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        std::env::consts::ARCH,
    );
    report.push_str("Display layout\n");
    for (index, monitor) in MonitorManager::instance()
        .get_cached_data()
        .iter()
        .enumerate()
    {
        let width = monitor.rect.right.saturating_sub(monitor.rect.left);
        let height = monitor.rect.bottom.saturating_sub(monitor.rect.top);
        let _ = writeln!(
            report,
            "Display {}: {} x {}, scale {:.0}%, primary {}",
            index + 1,
            width,
            height,
            monitor.scale_factor * 100.0,
            monitor.is_primary,
        );
    }

    let logs = local_data.join("com.seelen.seelen-ui").join("logs");
    for (label, filename) in [
        ("Desktop (previous)", "Seelen UI.log.bak"),
        ("Desktop", "Seelen UI.log"),
        ("Service (previous)", "SLU Service.log.bak"),
        ("Service", "SLU Service.log"),
    ] {
        append_log(&mut report, label, &logs.join(filename), native_event);
    }
    append_log(
        &mut report,
        "ListRun",
        &local_data.join("Listrun").join("logs").join("listrun.log"),
        list_run_event,
    );
    report
}

fn append_log(report: &mut String, label: &str, path: &Path, event: fn(&str) -> Option<String>) {
    let _ = writeln!(report, "\n{label}");
    let Ok(tail) = read_tail(path) else {
        report.push_str("Log unavailable\n");
        return;
    };
    let mut events = VecDeque::with_capacity(MAX_EVENTS);
    for item in tail.lines().filter_map(event) {
        if events.len() == MAX_EVENTS {
            events.pop_front();
        }
        events.push_back(item);
    }
    if events.is_empty() {
        report.push_str("No matching events in recent log entries\n");
    }
    for item in events {
        let _ = writeln!(report, "{item}");
    }
}

fn read_tail(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let offset = file.metadata()?.len().saturating_sub(MAX_SOURCE_BYTES);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(MAX_SOURCE_BYTES).read_to_end(&mut bytes)?;
    let tail = String::from_utf8_lossy(&bytes);
    let tail = if offset == 0 {
        tail.as_ref()
    } else {
        tail.split_once('\n').map_or("", |(_, complete)| complete)
    };
    Ok(tail.to_owned())
}

fn native_event(line: &str) -> Option<String> {
    let (date, rest) = log_field(line)?;
    let (time, rest) = log_field(rest)?;
    let (level, rest) = log_field(rest)?;
    let (target, message) = log_field(rest)?;
    if !date_matches(date) || !time_matches(time) {
        return None;
    }
    let level: log::Level = level.parse().ok()?;
    let target = component_label(target);
    let message = message.trim();
    let event = match message {
        "status changed to: Creating" => "Widget creating",
        "status changed to: Mounting" => "Widget mounting",
        "status changed to: Ready" => "Widget ready",
        "status changed to: CrashedOnCreation" => "Widget creation failed",
        "Registering as Shell Bar" => "Registering shell bar",
        "Displays changed" => "Display configuration changed",
        "Display scaling changed" => "Display scaling changed",
        "Refreshing displays after session change" => "Refreshing displays after session change",
        "MonitorManagerEvent::ViewsChanged" => "Display layout updated",
        "All Checksums validated successfully" => "Bundle checksums validated",
        _ if message.starts_with("Started bundled ListRun") => "Bundled ListRun started",
        _ if message.starts_with("Starting Seelen UI") => "Desktop or service starting",
        _ if message.starts_with("Failed to register App Bar") => "App bar registration failed",
        _ if message.starts_with("A panic occurred") => "Process panic",
        _ if matches!(level, log::Level::Error | log::Level::Warn) => {
            "Operation reported a problem"
        }
        _ => return None,
    };
    let code = if matches!(level, log::Level::Error | log::Level::Warn) {
        error_code(message).map_or(String::new(), |code| format!(" ({code})"))
    } else {
        String::new()
    };
    Some(format!("{date} {time} [{level}] [{target}] {event}{code}"))
}

fn list_run_event(line: &str) -> Option<String> {
    let entry: serde_json::Value = serde_json::from_str(line).ok()?;
    let timestamp = entry["timestamp"].as_str()?;
    let date = timestamp.get(..10)?;
    let time = timestamp.get(11..19)?;
    if !date_matches(date) || !time_matches(time) || timestamp.as_bytes().get(10) != Some(&b'T') {
        return None;
    }
    let level: log::Level = entry["level"].as_str()?.parse().ok()?;
    let event = match entry["fields"]["message"].as_str()? {
        "hotkey registration failed" => "Hotkey registration failed",
        "index progress" if entry["fields"]["phase"] == "complete" => "Index pass completed",
        "index progress" if entry["fields"]["phase"] == "indexing" => "Indexing files",
        _ if matches!(level, log::Level::Error | log::Level::Warn) => {
            "Operation reported a problem"
        }
        _ => return None,
    };
    let elapsed = entry["fields"]["elapsed_ms"]
        .as_u64()
        .map_or(String::new(), |value| format!(" ({value} ms)"));
    Some(format!(
        "{date} {time} UTC [{level}] [ListRun] {event}{elapsed}"
    ))
}

fn component_label(target: &str) -> &'static str {
    match target.split('?').next().unwrap_or_default() {
        "@seelen/weg" => "Dock",
        "@seelen/fancy-toolbar" => "Top bar",
        "@seelen/apps-menu" => "Launchpad",
        "@seelen/settings" => "Settings",
        value if value.starts_with("seelen_ui::system_modules::monitors") => "Displays",
        value if value.starts_with("seelen_ui::listrun") => "ListRun",
        value if value.starts_with("slu_ipc::") => "IPC",
        value if value.starts_with("slu_service::") => "Service",
        _ => "Desktop",
    }
}

fn log_field(line: &str) -> Option<(&str, &str)> {
    line.strip_prefix('[')?.split_once(']')
}

fn date_matches(value: &str) -> bool {
    value.len() == 10
        && value.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

fn time_matches(value: &str) -> bool {
    value.len() == 8
        && value.bytes().enumerate().all(|(index, byte)| match index {
            2 | 5 => byte == b':',
            _ => byte.is_ascii_digit(),
        })
}

fn error_code(message: &str) -> Option<&str> {
    let at = message.find("0x")?;
    let value = message.get(at..at + 10)?;
    value[2..]
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit())
        .then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_error_codes_without_user_data_or_widget_query_parameters() {
        let message = r"[2026-11-30][17:10:00][ERROR][@seelen/weg?monitorId=PRIVATE] Could not open C:\Users\Private\file.txt for person@example.test (0x80070005)";
        assert_eq!(
            native_event(message).as_deref(),
            Some("2026-11-30 17:10:00 [ERROR] [Dock] Operation reported a problem (0x80070005)"),
        );
    }

    #[test]
    fn exports_listrun_events_without_file_names() {
        let message = r#"{"timestamp":"2026-11-30T09:20:59.516Z","level":"INFO","fields":{"message":"index progress","phase":"complete","root":"C:\\Users\\Private","elapsed_ms":200}}"#;
        assert_eq!(
            list_run_event(message).as_deref(),
            Some("2026-11-30 09:20:59 UTC [INFO] [ListRun] Index pass completed (200 ms)"),
        );
    }

    #[test]
    fn drops_unrecognized_trace_entries() {
        assert!(
            native_event("[2026-11-30][17:10:00][TRACE][unknown] Private window title").is_none()
        );
    }
}

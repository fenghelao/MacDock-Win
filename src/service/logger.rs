use std::sync::LazyLock;

use crate::{error::Result, platform};
#[cfg(all(debug_assertions, not(feature = "desktop-preview")))]
use owo_colors::OwoColorize;

fn default_log_level() -> log::LevelFilter {
    if let Ok(value) = std::env::var("SEELEN_LOG").or_else(|_| std::env::var("RUST_LOG")) {
        match value.trim().to_ascii_lowercase().as_str() {
            "trace" => return log::LevelFilter::Trace,
            "debug" => return log::LevelFilter::Debug,
            "info" => return log::LevelFilter::Info,
            "warn" | "warning" => return log::LevelFilter::Warn,
            "error" => return log::LevelFilter::Error,
            "off" => return log::LevelFilter::Off,
            _ => {}
        }
    }
    if cfg!(all(debug_assertions, not(feature = "desktop-preview"))) {
        log::LevelFilter::Debug
    } else {
        log::LevelFilter::Info
    }
}

pub struct SluServiceLogger {}

fn format_now() -> String {
    static FMT: LazyLock<Vec<time::format_description::BorrowedFormatItem>> = LazyLock::new(|| {
        time::format_description::parse_borrowed::<1>(
            "[[[year]-[month]-[day]][[[hour]:[minute]:[second]]",
        )
        .expect("valid time format")
    });

    time::OffsetDateTime::now_local()
        .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
        .format(&FMT)
        .unwrap_or_else(|_| "?time?".to_owned())
}

impl SluServiceLogger {
    const MAX_LOG_SIZE: u64 = 5 * 1024 * 1024; // 5MB

    /// Legacy cleanup: removes old Windows Event Log registry entries if present.
    /// No-op in the current fern-based implementation.
    pub fn uninstall_old_logging() -> Result<()> {
        Ok(())
    }

    pub fn register_panic_hook() {
        let base_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let cause = info
                .payload()
                .downcast_ref::<String>()
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    info.payload()
                        .downcast_ref::<&str>()
                        .unwrap_or(&"<cause unknown>")
                        .to_string()
                });

            let mut string_location = String::from("<location unknown>");
            if let Some(location) = info.location() {
                string_location = format!(
                    "{}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                );
            }

            log::error!("A panic occurred:\n  Cause: {cause}\n  Location: {string_location}");
            base_hook(info);
        }));
    }

    pub fn init() -> Result<()> {
        let logs_folder = platform::local_data_dir()?.join("logs");
        std::fs::create_dir_all(&logs_folder)?;

        let log_path = logs_folder.join("SLU Service.log");
        if log_path.exists() {
            let metadata = std::fs::metadata(&log_path)?;
            if metadata.len() > Self::MAX_LOG_SIZE {
                let bak_path = logs_folder.join("SLU Service.log.bak");
                std::fs::rename(&log_path, &bak_path)?;
            }
        }

        let file_dispatch = fern::Dispatch::new()
            .format(|out, message, record| {
                out.finish(format_args!(
                    "{}[{}][{}] {}",
                    format_now(),
                    record.level(),
                    record.target(),
                    message
                ))
            })
            .chain(fern::log_file(log_path)?);

        let level = default_log_level();
        let ipc_level = if level == log::LevelFilter::Trace {
            log::LevelFilter::Trace
        } else {
            level.min(log::LevelFilter::Info)
        };
        let dispatch = fern::Dispatch::new()
            .level(level)
            .level_for("slu_ipc", ipc_level)
            .chain(file_dispatch);

        #[cfg(all(debug_assertions, not(feature = "desktop-preview")))]
        let dispatch = dispatch.chain(
            fern::Dispatch::new()
                .format(|out, message, record| {
                    out.finish(format_args!(
                        "[{}][{}] {}",
                        match record.level() {
                            log::Level::Error => "ERROR".to_string(),
                            log::Level::Warn => "WARN~".to_string(),
                            log::Level::Info => "INFO~".to_string(),
                            log::Level::Debug => "DEBUG".to_string(),
                            log::Level::Trace => "TRACE".to_string(),
                        },
                        if record.level() == log::Level::Error {
                            record
                                .file()
                                .map(|f| {
                                    format!(
                                        "{}:{}",
                                        f.replace("\\", "/"),
                                        record.line().unwrap_or_default()
                                    )
                                })
                                .unwrap_or_else(|| record.target().to_owned())
                                .bright_red()
                                .to_string()
                        } else {
                            record.target().bright_black().to_string()
                        },
                        message
                    ))
                })
                .chain(std::io::stdout()),
        );

        dispatch.apply()?;
        Self::register_panic_hook();
        Ok(())
    }
}

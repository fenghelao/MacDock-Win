//! 统一错误模型。所有模块返回 [`AppResult`]，跨 IPC 时序列化为 `{ kind, message }`。

use serde::{Serialize, Serializer};

/// 应用级错误。新增变体时同步更新 [`AppError::kind`]。
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("I/O 错误：{0}")]
    Io(#[from] std::io::Error),

    #[error("数据库错误：{0}")]
    Db(#[from] rusqlite::Error),

    #[error("序列化错误：{0}")]
    Json(#[from] serde_json::Error),

    #[error("配置无效：{0}")]
    InvalidSetting(String),

    #[error("无法解析用户目录：{0}")]
    NoUserDir(&'static str),

    #[error("数据库迁移失败：{0}")]
    Migration(String),

    #[error("尚未实现：{0}")]
    NotImplemented(&'static str),

    #[error("应用状态不可用：{0}")]
    State(String),
}

impl AppError {
    /// 供前端分支判断的稳定错误类别。
    pub fn kind(&self) -> &'static str {
        match self {
            AppError::Io(_) => "io",
            AppError::Db(_) => "db",
            AppError::Json(_) => "json",
            AppError::InvalidSetting(_) => "invalid_setting",
            AppError::NoUserDir(_) => "no_user_dir",
            AppError::Migration(_) => "migration",
            AppError::NotImplemented(_) => "not_implemented",
            AppError::State(_) => "state",
        }
    }
}

impl Serialize for AppError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("AppError", 2)?;
        s.serialize_field("kind", self.kind())?;
        s.serialize_field("message", &self.to_string())?;
        s.end()
    }
}

pub type AppResult<T> = Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_kind_and_message() {
        let err = AppError::InvalidSetting("hotkey".into());
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(json["kind"], "invalid_setting");
        assert_eq!(json["message"], "配置无效：hotkey");
    }
}

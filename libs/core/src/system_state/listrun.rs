use schemars::JsonSchema;

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(all(feature = "gen-binds", not(feature = "salvo")), derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ListRunStatus {
    pub available: bool,
    pub running: bool,
    pub search_hotkey: String,
    pub quick_switch_hotkey: String,
    pub explorer_filter_hotkey: String,
    pub double_ctrl: bool,
    pub indexed_directories: usize,
}

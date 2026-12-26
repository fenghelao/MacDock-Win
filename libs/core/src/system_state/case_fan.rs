use schemars::JsonSchema;

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(all(feature = "gen-binds", not(feature = "salvo")), derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct CaseFanStatus {
    pub available: bool,
    pub enabled: bool,
    pub running: bool,
    pub temperature_c: Option<f32>,
    pub rpm: Option<f32>,
    pub duty_percent: Option<f32>,
    pub error: Option<String>,
}

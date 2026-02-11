use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

fn default_base_url() -> String {
    "https://api.prod.paradex.trade/v1".to_string()
}

fn default_log_dir() -> String {
    "log".to_string()
}

fn default_ws_bbo_max_age_ms() -> u64 {
    1000
}

fn default_ws_subscribe_timeout_secs() -> u64 {
    8
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_base_url")]
    pub base_url: String,
    pub wallet_address: String,
    pub private_key: String,
    pub coin: String,
    pub order_quantity: String,
    pub spread_threshold_pct: f64,
    pub depth_to_order_quantity_ratio: f64,
    pub big_side_depth_to_small_side_ratio: f64,
    pub open_to_close_delay_ms: u64,
    pub loop_interval_ms: u64,
    pub token_refresh_interval_minutes: u64,
    #[serde(default = "default_ws_bbo_max_age_ms")]
    pub ws_bbo_max_age_ms: u64,
    #[serde(default = "default_ws_subscribe_timeout_secs")]
    pub ws_subscribe_timeout_secs: u64,
    #[serde(default = "default_log_dir")]
    pub log_dir: String,
    pub position_epsilon_override: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            base_url: default_base_url(),
            wallet_address: "0xYourL2Address".to_string(),
            private_key: "0xYourTradingPrivateKey".to_string(),
            coin: "BTC".to_string(),
            order_quantity: "0.001".to_string(),
            spread_threshold_pct: 0.01,
            depth_to_order_quantity_ratio: 2.0,
            big_side_depth_to_small_side_ratio: 1.3,
            open_to_close_delay_ms: 200,
            loop_interval_ms: 500,
            token_refresh_interval_minutes: 4,
            ws_bbo_max_age_ms: default_ws_bbo_max_age_ms(),
            ws_subscribe_timeout_secs: default_ws_subscribe_timeout_secs(),
            log_dir: default_log_dir(),
            position_epsilon_override: None,
        }
    }
}

impl AppConfig {
    pub fn market(&self) -> String {
        format!("{}-USD-PERP", self.coin.trim().to_ascii_uppercase())
    }

    pub fn order_qty_decimal(&self) -> Result<Decimal> {
        Decimal::from_str_exact(self.order_quantity.trim())
            .context("config.order_quantity 不是合法小数")
    }

    pub fn epsilon_override_decimal(&self) -> Result<Option<Decimal>> {
        match &self.position_epsilon_override {
            Some(v) if !v.trim().is_empty() => Decimal::from_str_exact(v.trim())
                .map(Some)
                .context("config.position_epsilon_override 不是合法小数"),
            _ => Ok(None),
        }
    }
}

pub fn load_or_create_config(path: &Path) -> Result<AppConfig> {
    if !path.exists() {
        let cfg = AppConfig::default();
        let text = toml::to_string_pretty(&cfg).context("序列化默认 config 失败")?;
        fs::write(path, text).with_context(|| format!("写入默认 config 失败: {}", path.display()))?;
        return Ok(cfg);
    }

    let text = fs::read_to_string(path)
        .with_context(|| format!("读取 config 失败: {}", path.display()))?;
    let cfg: AppConfig = toml::from_str(&text)
        .with_context(|| format!("解析 config 失败: {}", path.display()))?;
    Ok(cfg)
}


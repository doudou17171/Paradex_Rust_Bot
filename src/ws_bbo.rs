use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::RwLock;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct BboSnapshot {
    pub bid: f64,
    pub ask: f64,
    pub bid_size: f64,
    pub ask_size: f64,
    pub age_ms: u64,
}

#[derive(Debug, Clone)]
struct BboState {
    bid: f64,
    ask: f64,
    bid_size: f64,
    ask_size: f64,
    last_update: Instant,
}

fn ws_url_from_base(base_url: &str) -> String {
    if base_url.contains("testnet") {
        "wss://ws.api.testnet.paradex.trade/v1".to_string()
    } else {
        "wss://ws.api.prod.paradex.trade/v1".to_string()
    }
}

fn pick_f64(v: &Value, key: &str) -> Option<f64> {
    if let Some(s) = v.get(key).and_then(|x| x.as_str()) {
        s.parse::<f64>().ok()
    } else {
        v.get(key).and_then(|x| x.as_f64())
    }
}

#[derive(Clone)]
pub struct WsBboManager {
    ws_url: String,
    market: String,
    state: Arc<RwLock<Option<BboState>>>,
    cancel: CancellationToken,
}

impl WsBboManager {
    pub fn new(base_url: &str, market: impl Into<String>) -> Self {
        Self {
            ws_url: ws_url_from_base(base_url),
            market: market.into(),
            state: Arc::new(RwLock::new(None)),
            cancel: CancellationToken::new(),
        }
    }

    pub async fn snapshot(&self) -> Option<BboSnapshot> {
        let st = self.state.read().await.clone()?;
        let age_ms = st.last_update.elapsed().as_millis() as u64;
        Some(BboSnapshot {
            bid: st.bid,
            ask: st.ask,
            bid_size: st.bid_size,
            ask_size: st.ask_size,
            age_ms,
        })
    }

    pub fn stop(&self) {
        self.cancel.cancel();
    }

    pub async fn start(&self, subscribe_timeout: Duration) -> Result<()> {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel::<Result<()>>();

        let ws_url = self.ws_url.clone();
        let market = self.market.clone();
        let state = self.state.clone();
        let cancel = self.cancel.clone();

        tokio::spawn(async move {
            let _ = run_ws(ws_url, market, state, cancel, ack_tx).await;
        });

        match timeout(subscribe_timeout, ack_rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_closed)) => bail!("ws 订阅确认通道已关闭"),
            Err(_) => bail!("ws 订阅超时"),
        }
    }
}

async fn run_ws(
    ws_url: String,
    market: String,
    state: Arc<RwLock<Option<BboState>>>,
    cancel: CancellationToken,
    ack_tx: tokio::sync::oneshot::Sender<Result<()>>,
) -> Result<()> {
    let mut ack_tx = Some(ack_tx);

    loop {
        if cancel.is_cancelled() {
            return Ok(());
        }

        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .context("ws 连接失败")?;

        let sub = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "subscribe",
            "params": { "channel": format!("bbo.{market}") },
            "id": 1,
        });

        ws.send(Message::Text(sub.to_string().into()))
            .await
            .context("ws 发送订阅失败")?;

        let ack = ws
            .next()
            .await
            .context("ws 在订阅确认前关闭")?
            .context("ws 读取订阅确认失败")?;

        let ack_text = match ack {
            Message::Text(t) => t.to_string(),
            Message::Binary(b) => String::from_utf8_lossy(&b).to_string(),
            other => {
                if let Some(tx) = ack_tx.take() {
                    let _ = tx.send(Err(anyhow::anyhow!("ws 订阅确认消息类型异常: {:?}", other)));
                }
                continue;
            }
        };

        let ack_v: Value = serde_json::from_str(&ack_text).context("解析 ws 订阅确认失败")?;
        if ack_v.get("error").is_some() {
            if let Some(tx) = ack_tx.take() {
                let _ = tx.send(Err(anyhow::anyhow!("ws 订阅返回错误: {ack_v}")));
            }
            return Ok(());
        }
        if let Some(tx) = ack_tx.take() {
            let _ = tx.send(Ok(()));
        }

        while let Some(msg) = ws.next().await {
            if cancel.is_cancelled() {
                let _ = ws.close(None).await;
                return Ok(());
            }

            let msg = match msg {
                Ok(m) => m,
                Err(_) => break,
            };

            let text = match msg {
                Message::Text(t) => t.to_string(),
                Message::Binary(b) => String::from_utf8_lossy(&b).to_string(),
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Close(_) => break,
                _ => continue,
            };

            let v: Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if v.get("method").and_then(|x| x.as_str()) != Some("subscription") {
                continue;
            }

            let data = v
                .get("params")
                .and_then(|x| x.get("data"))
                .cloned()
                .unwrap_or(Value::Null);

            let bid = pick_f64(&data, "bid")
                .or_else(|| pick_f64(&data, "best_bid"))
                .unwrap_or(0.0);
            let ask = pick_f64(&data, "ask")
                .or_else(|| pick_f64(&data, "best_ask"))
                .unwrap_or(0.0);
            let bid_size = pick_f64(&data, "bid_size")
                .or_else(|| pick_f64(&data, "bid_amount"))
                .unwrap_or(0.0);
            let ask_size = pick_f64(&data, "ask_size")
                .or_else(|| pick_f64(&data, "ask_amount"))
                .unwrap_or(0.0);

            if bid > 0.0 && ask > 0.0 {
                let mut w = state.write().await;
                *w = Some(BboState {
                    bid,
                    ask,
                    bid_size,
                    ask_size,
                    last_update: Instant::now(),
                });
            }
        }

        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}


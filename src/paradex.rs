use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use starknet_core::{
    crypto::compute_hash_on_elements,
    types::Felt,
    utils::{cairo_short_string_to_felt, starknet_keccak},
};
use starknet_signers::SigningKey;

#[derive(Debug, Clone)]
pub struct Fill {
    pub price: Decimal,
    pub size: Decimal,
    pub fee: Decimal,
    pub realized_pnl: Decimal,
}

#[derive(Debug, Clone)]
pub struct FillSummary {
    pub avg_price: Decimal,
    pub filled_size: Decimal,
    pub fee_total: Decimal,
    pub realized_pnl_total: Decimal,
}

#[derive(Debug, Clone)]
pub struct OrderAck {
    pub order_id: String,
    pub ack_latency_ms: u128,
}

#[derive(Debug, Clone, Deserialize)]
struct SystemConfig {
    starknet_chain_id: String,
}

#[derive(Debug, Clone, Deserialize)]
struct JwtToken {
    jwt_token: String,
}

#[derive(Debug, Clone)]
struct RuntimeCtx {
    base_url: String,
    domain_hash: Felt,
    auth_type_hash: Felt,
    order_type_hash: Felt,
}

#[derive(Debug)]
pub struct ParadexClient {
    http: reqwest::Client,
    pub base_url: String,
    pub wallet_address: String,
    private_key_hex: String,
    ctx: Option<RuntimeCtx>,
    jwt: Option<String>,
    jwt_obtained_at: Option<std::time::Instant>,
    jwt_refresh_after: Duration,
}

fn now_millis() -> Result<u128> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("系统时间异常: UNIX_EPOCH 之前")?
        .as_millis())
}

fn now_secs() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("系统时间异常: UNIX_EPOCH 之前")?
        .as_secs())
}

fn chain_id_to_felt(chain_id: &str) -> Result<Felt> {
    if chain_id.starts_with("0x") {
        Felt::from_hex(chain_id).context("chain id 十六进制格式错误")
    } else {
        cairo_short_string_to_felt(chain_id).context("chain id shortstring 格式错误")
    }
}

fn type_hash(encoded_type: &str) -> Felt {
    starknet_keccak(encoded_type.as_bytes())
}

fn domain_hash(chain_id: Felt) -> Result<Felt> {
    let domain_type = type_hash("StarkNetDomain(name:felt,chainId:felt,version:felt)");
    let name = cairo_short_string_to_felt("Paradex").context("Paradex shortstring 计算失败")?;
    Ok(compute_hash_on_elements(&[
        domain_type,
        name,
        chain_id,
        Felt::ONE,
    ]))
}

fn auth_message_hash(
    domain_hash: Felt,
    auth_type_hash: Felt,
    account: Felt,
    timestamp: u64,
    expiration: u64,
) -> Result<Felt> {
    let method = cairo_short_string_to_felt("POST").context("POST shortstring 计算失败")?;
    let path = cairo_short_string_to_felt("/v1/auth").context("/v1/auth shortstring 计算失败")?;
    let empty = cairo_short_string_to_felt("").context("empty shortstring 计算失败")?;

    let request_hash = compute_hash_on_elements(&[
        auth_type_hash,
        method,
        path,
        empty,
        Felt::from(timestamp),
        Felt::from(expiration),
    ]);

    let prefix = cairo_short_string_to_felt("StarkNet Message")
        .context("StarkNet Message shortstring 计算失败")?;
    Ok(compute_hash_on_elements(&[
        prefix,
        domain_hash,
        account,
        request_hash,
    ]))
}

fn order_message_hash(
    domain_hash: Felt,
    order_type_hash: Felt,
    account: Felt,
    timestamp_ms: u128,
    market: &str,
    side: &str,
    size: Decimal,
) -> Result<Felt> {
    let market_felt = cairo_short_string_to_felt(market)
        .with_context(|| format!("market shortstring 转换失败: {market}"))?;
    let side_felt = if side.eq_ignore_ascii_case("BUY") {
        Felt::ONE
    } else {
        Felt::TWO
    };
    let order_type_felt = cairo_short_string_to_felt("MARKET").context("MARKET shortstring 计算失败")?;

    let scaled = (size * Decimal::from(100_000_000u64))
        .trunc()
        .to_u128()
        .context("size 转换为 1e8 整数失败")?;

    let order_hash = compute_hash_on_elements(&[
        order_type_hash,
        Felt::from(timestamp_ms),
        market_felt,
        side_felt,
        order_type_felt,
        Felt::from(scaled),
        Felt::ZERO,
    ]);

    let prefix = cairo_short_string_to_felt("StarkNet Message")
        .context("StarkNet Message shortstring 计算失败")?;
    Ok(compute_hash_on_elements(&[
        prefix,
        domain_hash,
        account,
        order_hash,
    ]))
}

impl ParadexClient {
    pub fn new(
        http: reqwest::Client,
        base_url: impl Into<String>,
        wallet_address: impl Into<String>,
        private_key_hex: impl Into<String>,
    ) -> Self {
        Self {
            http,
            base_url: base_url.into(),
            wallet_address: wallet_address.into(),
            private_key_hex: private_key_hex.into(),
            ctx: None,
            jwt: None,
            jwt_obtained_at: None,
            jwt_refresh_after: Duration::from_secs(4 * 60),
        }
    }

    pub fn set_jwt_refresh_after(&mut self, after: Duration) {
        self.jwt_refresh_after = after;
    }

    pub async fn initialize(&mut self) -> Result<()> {
        let ctx = get_runtime_ctx(&self.http, &self.base_url).await?;
        self.ctx = Some(ctx);
        Ok(())
    }

    pub async fn ensure_jwt(&mut self) -> Result<()> {
        let expired = match self.jwt_obtained_at {
            None => true,
            Some(t0) => t0.elapsed() >= self.jwt_refresh_after,
        };
        if self.jwt.is_none() || expired {
            self.authenticate_interactive().await?;
        }
        Ok(())
    }

    async fn authenticate_interactive(&mut self) -> Result<()> {
        let ctx = self.ctx.clone().context("client 尚未 initialize")?;

        let account = Felt::from_hex(&self.wallet_address).context("wallet_address 十六进制格式错误")?;
        let private_key = Felt::from_hex(&self.private_key_hex).context("private_key 十六进制格式错误")?;
        let signing_key = SigningKey::from_secret_scalar(private_key);
        let public_key = signing_key.verifying_key().scalar();

        let ts = now_secs()?;
        let exp = ts + 24 * 60 * 60;
        let msg_hash = auth_message_hash(ctx.domain_hash, ctx.auth_type_hash, account, ts, exp)?;
        let sig = signing_key.sign(&msg_hash).context("auth 签名失败")?;

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(
            "PARADEX-STARKNET-ACCOUNT",
            HeaderValue::from_str(&self.wallet_address).context("account header 非法")?,
        );
        headers.insert(
            "PARADEX-STARKNET-SIGNATURE",
            HeaderValue::from_str(&format!(r#"["{}","{}"]"#, sig.r, sig.s))
                .context("signature header 非法")?,
        );
        headers.insert(
            "PARADEX-TIMESTAMP",
            HeaderValue::from_str(&ts.to_string()).context("timestamp header 非法")?,
        );
        headers.insert(
            "PARADEX-SIGNATURE-EXPIRATION",
            HeaderValue::from_str(&exp.to_string()).context("expiration header 非法")?,
        );

        let jwt: JwtToken = self
            .http
            .post(format!(
                "{}/auth/{:#x}?token_usage=interactive",
                ctx.base_url, public_key
            ))
            .headers(headers)
            .send()
            .await
            .context("interactive auth 请求失败")?
            .error_for_status()
            .context("interactive auth 状态码失败")?
            .json()
            .await
            .context("interactive auth 解析失败")?;

        self.jwt = Some(jwt.jwt_token);
        self.jwt_obtained_at = Some(std::time::Instant::now());
        Ok(())
    }

    pub async fn place_market_order(&mut self, market: &str, side: &str, size: Decimal) -> Result<String> {
        let ack = self.place_market_order_ack(market, side, size).await?;
        Ok(ack.order_id)
    }

    pub async fn place_market_order_ack(
        &mut self,
        market: &str,
        side: &str,
        size: Decimal,
    ) -> Result<OrderAck> {
        self.ensure_jwt().await?;

        let ts_ms = now_millis()?;
        let req = self.build_market_order_request(market, side, size, ts_ms)?;
        let send_started = std::time::Instant::now();
        let v: Value = self
            .http
            .execute(req)
            .await
            .context("下单请求发送失败")?
            .error_for_status()
            .context("下单返回非 2xx")?
            .json()
            .await
            .context("下单返回 json 解析失败")?;

        let order_id = v
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string();

        if order_id.is_empty() {
            anyhow::bail!("下单成功但未拿到 order id: {}", v);
        }

        Ok(OrderAck {
            order_id,
            ack_latency_ms: send_started.elapsed().as_millis(),
        })
    }

    pub async fn get_positions(&mut self) -> Result<Value> {
        self.ensure_jwt().await?;
        let jwt = self.jwt.as_ref().context("jwt 不存在")?;
        let v = self
            .http
            .get(format!("{}/positions", self.base_url))
            .header(AUTHORIZATION, format!("Bearer {jwt}"))
            .send()
            .await
            .context("GET /positions 失败")?
            .error_for_status()
            .context("GET /positions 返回非 2xx")?
            .json::<Value>()
            .await
            .context("解析 /positions 返回失败")?;
        Ok(v)
    }

    pub async fn get_markets(&mut self) -> Result<Value> {
        self.ensure_jwt().await?;
        let jwt = self.jwt.as_ref().context("jwt 不存在")?;
        let v = self
            .http
            .get(format!("{}/markets", self.base_url))
            .header(AUTHORIZATION, format!("Bearer {jwt}"))
            .send()
            .await
            .context("GET /markets 失败")?
            .error_for_status()
            .context("GET /markets 返回非 2xx")?
            .json::<Value>()
            .await
            .context("解析 /markets 返回失败")?;
        Ok(v)
    }

    pub async fn get_fills(&mut self, order_id: Option<&str>, page_size: u32) -> Result<Vec<Fill>> {
        self.ensure_jwt().await?;
        let jwt = self.jwt.as_ref().context("jwt 不存在")?;

        let mut req = self
            .http
            .get(format!("{}/fills", self.base_url))
            .header(AUTHORIZATION, format!("Bearer {jwt}"))
            .query(&[("page_size", page_size.to_string())]);
        if let Some(id) = order_id {
            req = req.query(&[("order_id", id)]);
        }

        let v: Value = req
            .send()
            .await
            .context("GET /fills 失败")?
            .error_for_status()
            .context("GET /fills 返回非 2xx")?
            .json()
            .await
            .context("解析 /fills 返回失败")?;

        let mut out = Vec::new();
        let results = v
            .get("results")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();

        for r in results {
            let oid = r
                .get("order_id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if oid.is_empty() {
                continue;
            }
            if let Some(filter) = order_id {
                if oid != filter {
                    continue;
                }
            }

            let price = r.get("price").and_then(parse_decimal_from_value).unwrap_or(Decimal::ZERO);
            let size = r.get("size").and_then(parse_decimal_from_value).unwrap_or(Decimal::ZERO);
            let fee = r.get("fee").and_then(parse_decimal_from_value).unwrap_or(Decimal::ZERO);
            let realized_pnl = r
                .get("realized_pnl")
                .and_then(parse_decimal_from_value)
                .unwrap_or(Decimal::ZERO);

            out.push(Fill {
                price,
                size,
                fee,
                realized_pnl,
            });
        }

        Ok(out)
    }

    pub async fn wait_fill_summary(
        &mut self,
        order_id: &str,
        expected_size: Decimal,
        max_wait: Duration,
    ) -> Result<FillSummary> {
        let threshold = expected_size * Decimal::new(9999, 4);
        let started = std::time::Instant::now();
        let mut last_fills: Vec<Fill> = Vec::new();

        loop {
            let fills = self.get_fills(Some(order_id), 100).await.unwrap_or_default();
            if !fills.is_empty() {
                let cur_size: Decimal = fills.iter().map(|f| f.size).sum();
                last_fills = fills;
                if expected_size.is_zero() || cur_size >= threshold {
                    break;
                }
            }

            if started.elapsed() >= max_wait {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        if last_fills.is_empty() {
            return Ok(FillSummary {
                avg_price: Decimal::ZERO,
                filled_size: Decimal::ZERO,
                fee_total: Decimal::ZERO,
                realized_pnl_total: Decimal::ZERO,
            });
        }

        let mut total_notional = Decimal::ZERO;
        let mut total_size = Decimal::ZERO;
        let mut total_fee = Decimal::ZERO;
        let mut total_realized_pnl = Decimal::ZERO;
        for f in &last_fills {
            total_notional += f.price * f.size;
            total_size += f.size;
            total_fee += f.fee;
            total_realized_pnl += f.realized_pnl;
        }

        let avg_price = if total_size.is_zero() {
            Decimal::ZERO
        } else {
            total_notional / total_size
        };

        Ok(FillSummary {
            avg_price,
            filled_size: total_size,
            fee_total: total_fee,
            realized_pnl_total: total_realized_pnl,
        })
    }

    fn build_market_order_request(
        &self,
        market: &str,
        side: &str,
        size: Decimal,
        signature_timestamp_ms: u128,
    ) -> Result<reqwest::Request> {
        let ctx = self.ctx.clone().context("client 尚未 initialize")?;
        let jwt = self.jwt.as_ref().context("jwt 不存在")?;

        let account = Felt::from_hex(&self.wallet_address).context("wallet_address 十六进制格式错误")?;
        let private_key = Felt::from_hex(&self.private_key_hex).context("private_key 十六进制格式错误")?;
        let signing_key = SigningKey::from_secret_scalar(private_key);

        let msg_hash = order_message_hash(
            ctx.domain_hash,
            ctx.order_type_hash,
            account,
            signature_timestamp_ms,
            market,
            side,
            size,
        )?;
        let sig = signing_key.sign(&msg_hash).context("order 签名失败")?;

        let payload = serde_json::json!({
            "market": market,
            "type": "MARKET",
            "side": side.to_ascii_uppercase(),
            "size": size.to_string(),
            "signature_timestamp": signature_timestamp_ms,
            "signature": format!(r#"["{}","{}"]"#, sig.r, sig.s),
        });

        let body = serde_json::to_vec(&payload).context("序列化下单 payload 失败")?;

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {jwt}")).context("auth header 非法")?,
        );

        self.http
            .post(format!("{}/orders", ctx.base_url))
            .headers(headers)
            .body(body)
            .build()
            .context("构建下单请求失败")
    }
}

async fn get_runtime_ctx(http: &reqwest::Client, base_url: &str) -> Result<RuntimeCtx> {
    let config: SystemConfig = http
        .get(format!("{base_url}/system/config"))
        .send()
        .await
        .context("GET /system/config 失败")?
        .error_for_status()
        .context("/system/config 返回非 2xx")?
        .json()
        .await
        .context("解析 /system/config 失败")?;

    let chain_id_felt = chain_id_to_felt(&config.starknet_chain_id)?;
    let d_hash = domain_hash(chain_id_felt)?;

    Ok(RuntimeCtx {
        base_url: base_url.to_string(),
        domain_hash: d_hash,
        auth_type_hash: type_hash("Request(method:felt,path:felt,body:felt,timestamp:felt,expiration:felt)"),
        order_type_hash: type_hash("Order(timestamp:felt,market:felt,side:felt,orderType:felt,size:felt,price:felt)"),
    })
}

fn parse_decimal_from_value(v: &Value) -> Option<Decimal> {
    if let Some(s) = v.as_str() {
        Decimal::from_str_exact(s).ok()
    } else if let Some(n) = v.as_f64() {
        Decimal::from_str(&n.to_string()).ok()
    } else if let Some(n) = v.as_i64() {
        Some(Decimal::from(n))
    } else {
        None
    }
}

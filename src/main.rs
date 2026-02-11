use std::io::{self, Read, Write};
use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use reqwest::Client;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

mod config;
mod logger;
mod paradex;
mod ws_bbo;

use config::{load_or_create_config, AppConfig};
use logger::Logger;
use paradex::{FillSummary, ParadexClient};
use ws_bbo::WsBboManager;

#[derive(Debug, Clone, Copy)]
enum TradeDirection {
    Long,
    Short,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LastLineKind {
    Other,
    Header,
    Data,
    InputPrompt,
}

#[derive(Debug, Default, Clone)]
struct CycleStats {
    round_volume: Decimal,
    round_pnl: Decimal,
    round_fee: Decimal,
    open_latency_ms: u128,
    close_latency_ms: u128,
}

#[derive(Debug, Default, Clone)]
struct Totals {
    cum_volume: Decimal,
    cum_pnl: Decimal,
    cum_fee: Decimal,
}

struct TablePrinter {
    last_line_kind: LastLineKind,
    waiting_visible: bool,
    waiting_char_width: usize,
}

impl TablePrinter {
    fn new() -> Self {
        Self {
            last_line_kind: LastLineKind::Other,
            waiting_visible: false,
            waiting_char_width: 0,
        }
    }

    fn clear_waiting_line(&mut self) {
        if !self.waiting_visible {
            return;
        }
        let clear_len = self.waiting_char_width.max(48);
        print!("\r{}\r", " ".repeat(clear_len));
        let _ = io::stdout().flush();
        self.waiting_visible = false;
        self.waiting_char_width = 0;
    }

    fn show_waiting(&mut self, elapsed: Duration) {
        let text = format!("等待条件满足中：{:.1}秒", elapsed.as_secs_f64());
        let width = UnicodeWidthStr::width(text.as_str());
        if self.waiting_visible && self.waiting_char_width > width {
            let blank = " ".repeat(self.waiting_char_width - width);
            print!("\r{}{}", text, blank);
        } else {
            print!("\r{}", text);
        }
        let _ = io::stdout().flush();
        self.waiting_visible = true;
        self.waiting_char_width = width;
    }

    fn ensure_header(&mut self) {
        if matches!(self.last_line_kind, LastLineKind::Header | LastLineKind::Data) {
            return;
        }
        let header = render_table_row(
            &[
                "轮数".to_string(),
                "累计交易量".to_string(),
                "累计盈亏".to_string(),
                "本轮万元损耗".to_string(),
                "总计万元损耗".to_string(),
                "累计手续费".to_string(),
                "总计万元损耗(含手续费)".to_string(),
                "开仓延迟ms".to_string(),
                "平仓延迟ms".to_string(),
            ],
            false,
        );
        println!("{header}");
        self.last_line_kind = LastLineKind::Header;
    }

    fn mark_non_table_output(&mut self) {
        self.clear_waiting_line();
        self.last_line_kind = LastLineKind::Other;
    }

    fn mark_input_prompt_printed(&mut self) {
        self.clear_waiting_line();
        self.last_line_kind = LastLineKind::InputPrompt;
    }

    fn print_row(&mut self, cycle_index: u32, totals: &Totals, cur: &CycleStats) {
        self.clear_waiting_line();
        self.ensure_header();

        let round_wear = if cur.round_volume.is_zero() {
            "-".to_string()
        } else {
            format_decimal_4(cur.round_pnl / (cur.round_volume / Decimal::from(10_000u32)))
        };
        let total_wear = if totals.cum_volume.is_zero() {
            "-".to_string()
        } else {
            format_decimal_4(totals.cum_pnl / (totals.cum_volume / Decimal::from(10_000u32)))
        };
        let total_wear_with_fee = if totals.cum_volume.is_zero() {
            "-".to_string()
        } else {
            format_decimal_4(
                (totals.cum_pnl + totals.cum_fee) / (totals.cum_volume / Decimal::from(10_000u32)),
            )
        };

        let row = render_table_row(
            &[
                cycle_index.to_string(),
                format_decimal_2(totals.cum_volume),
                format_decimal_4(totals.cum_pnl),
                round_wear,
                total_wear,
                format_decimal_6(totals.cum_fee),
                total_wear_with_fee,
                cur.open_latency_ms.to_string(),
                cur.close_latency_ms.to_string(),
            ],
            true,
        );
        println!("{row}");
        self.last_line_kind = LastLineKind::Data;
    }
}

const TABLE_COL_WIDTHS: [usize; 9] = [6, 16, 14, 14, 14, 14, 22, 12, 12];

fn align_display_width(s: &str, width: usize, right_align: bool) -> String {
    let current = UnicodeWidthStr::width(s);
    if current >= width {
        return s.to_string();
    }
    let pad = " ".repeat(width - current);
    if right_align {
        format!("{pad}{s}")
    } else {
        format!("{s}{pad}")
    }
}

fn render_table_row(cols: &[String], right_align: bool) -> String {
    cols.iter()
        .enumerate()
        .map(|(i, c)| align_display_width(c, TABLE_COL_WIDTHS[i], right_align))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(target_os = "windows")]
fn pause_on_exit_windows() {
    println!("\n程序结束，按 Enter 退出...");
    let mut buf = [0u8; 1];
    let _ = std::io::stdin().read(&mut buf);
}

#[cfg(not(target_os = "windows"))]
fn pause_on_exit_windows() {}

fn spread_pct(bid: f64, ask: f64) -> f64 {
    if bid <= 0.0 || ask <= 0.0 {
        return f64::INFINITY;
    }
    let mid = (bid + ask) / 2.0;
    if mid <= 0.0 {
        return f64::INFINITY;
    }
    ((ask - bid) / mid) * 100.0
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

fn decide_direction(s: &ws_bbo::BboSnapshot, cfg: &AppConfig) -> Option<TradeDirection> {
    let ratio = cfg.big_side_depth_to_small_side_ratio;

    if s.bid_size > s.ask_size && s.bid_size > ratio * s.ask_size {
        return Some(TradeDirection::Long);
    }
    if s.ask_size > s.bid_size && s.ask_size > ratio * s.bid_size {
        return Some(TradeDirection::Short);
    }
    None
}

fn market_increment_from_markets(markets: &Value, market: &str) -> Option<Decimal> {
    let arr = if let Some(a) = markets.get("results").and_then(|x| x.as_array()) {
        a
    } else {
        markets.as_array()?
    };

    for item in arr {
        let symbol = item
            .get("symbol")
            .and_then(|x| x.as_str())
            .unwrap_or_default();
        if symbol != market {
            continue;
        }
        if let Some(v) = item
            .get("order_size_increment")
            .and_then(parse_decimal_from_value)
        {
            return Some(v);
        }
    }
    None
}

fn net_position_from_positions(positions: &Value, market: &str) -> Decimal {
    let Some(arr) = positions.get("results").and_then(|x| x.as_array()) else {
        return Decimal::ZERO;
    };

    let mut net = Decimal::ZERO;
    for p in arr {
        let m = p.get("market").and_then(|x| x.as_str()).unwrap_or_default();
        if m != market {
            continue;
        }

        let size = p
            .get("size")
            .and_then(parse_decimal_from_value)
            .unwrap_or(Decimal::ZERO);
        if size.is_zero() {
            continue;
        }

        let side = p
            .get("side")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_ascii_uppercase();

        if side == "LONG" {
            net += size;
        } else if side == "SHORT" {
            net -= size;
        }
    }

    net
}

fn format_decimal_2(v: Decimal) -> String {
    format!("{:.2}", v.to_f64().unwrap_or(0.0))
}

fn format_decimal_4(v: Decimal) -> String {
    format!("{:.4}", v.to_f64().unwrap_or(0.0))
}

fn format_decimal_6(v: Decimal) -> String {
    format!("{:.6}", v.to_f64().unwrap_or(0.0))
}

fn summarize_fill(fill: &FillSummary) -> (Decimal, Decimal, Decimal) {
    (
        fill.avg_price * fill.filled_size,
        fill.fee_total,
        fill.realized_pnl_total,
    )
}

fn log_line_with_table(logger: &Logger, table: &mut TablePrinter, msg: impl AsRef<str>) {
    table.mark_non_table_output();
    logger.log_line(msg.as_ref());
}

fn ensure_input_prompt(table: &mut TablePrinter) {
    if table.last_line_kind == LastLineKind::InputPrompt {
        return;
    }
    println!("请输入【循环次数】（开仓平仓为一次循环）并按回车开始程序：");
    let _ = io::stdout().flush();
    table.mark_input_prompt_printed();
}

async fn read_loop_count() -> Result<u32> {
    let mut buf = String::new();
    io::stdin()
        .read_line(&mut buf)
        .context("读取循环次数失败")?;
    let n = buf.trim().parse::<u32>().context("循环次数必须是正整数")?;
    if n == 0 {
        anyhow::bail!("循环次数必须 >= 1");
    }
    Ok(n)
}

async fn ensure_flat_position(
    logger: &Logger,
    table: &mut TablePrinter,
    client: &mut ParadexClient,
    market: &str,
    epsilon: Decimal,
) -> Result<()> {
    let mut positions = client.get_positions().await?;
    let mut net = net_position_from_positions(&positions, market);

    if net.abs() < epsilon {
        return Ok(());
    }

    log_line_with_table(
        logger,
        table,
        format!(
            "仓位未归零，开始补平: net_position={}, epsilon={} (最多3次)",
            net, epsilon
        ),
    );

    for retry in 1..=3 {
        let side = if net > Decimal::ZERO { "SELL" } else { "BUY" };
        let qty = net.abs();

        let oid = client.place_market_order(market, side, qty).await?;
        log_line_with_table(
            logger,
            table,
            format!("补平第{}次: side={} qty={} order_id={}", retry, side, qty, oid),
        );

        tokio::time::sleep(Duration::from_millis(200)).await;

        positions = client.get_positions().await?;
        net = net_position_from_positions(&positions, market);
        if net.abs() < epsilon {
            return Ok(());
        }
    }

    anyhow::bail!(
        "补平失败: 3次后仓位仍未归零, net_position={}, epsilon={}",
        net,
        epsilon
    )
}

async fn run_cycle_if_ready(
    logger: &Logger,
    table: &mut TablePrinter,
    client: &mut ParadexClient,
    ws: &WsBboManager,
    cfg: &AppConfig,
    market: &str,
    order_qty: Decimal,
    epsilon: Decimal,
    _cycle_index: u32,
) -> Result<Option<CycleStats>> {
    let Some(snapshot) = ws.snapshot().await else {
        return Ok(None);
    };

    if snapshot.age_ms > cfg.ws_bbo_max_age_ms {
        return Ok(None);
    }

    let spread = spread_pct(snapshot.bid, snapshot.ask);
    if spread > cfg.spread_threshold_pct {
        return Ok(None);
    }

    let qty_f64 = order_qty
        .to_f64()
        .context("order_quantity 转 f64 失败")?;
    let need_depth = cfg.depth_to_order_quantity_ratio * qty_f64;
    if snapshot.bid_size < need_depth || snapshot.ask_size < need_depth {
        return Ok(None);
    }

    let Some(direction) = decide_direction(&snapshot, cfg) else {
        return Ok(None);
    };

    let (open_side, close_side) = match direction {
        TradeDirection::Long => ("BUY", "SELL"),
        TradeDirection::Short => ("SELL", "BUY"),
    };

    let open_ack = client
        .place_market_order_ack(market, open_side, order_qty)
        .await?;
    let open_id = open_ack.order_id;
    let open_latency_ms = open_ack.ack_latency_ms;
    let open_fill = client
        .wait_fill_summary(&open_id, order_qty, Duration::from_secs(8))
        .await?;

    tokio::time::sleep(Duration::from_millis(cfg.open_to_close_delay_ms)).await;

    let close_ack = client
        .place_market_order_ack(market, close_side, order_qty)
        .await?;
    let close_id = close_ack.order_id;
    let close_latency_ms = close_ack.ack_latency_ms;
    let close_fill = client
        .wait_fill_summary(&close_id, order_qty, Duration::from_secs(8))
        .await?;

    ensure_flat_position(logger, table, client, market, epsilon).await?;

    let (open_notional, open_fee, _open_realized) = summarize_fill(&open_fill);
    let (close_notional, close_fee, close_realized) = summarize_fill(&close_fill);

    Ok(Some(CycleStats {
        round_volume: open_notional + close_notional,
        round_pnl: close_realized,
        round_fee: open_fee + close_fee,
        open_latency_ms,
        close_latency_ms,
    }))
}

fn print_config_menu(cfg: &AppConfig, market: &str) {
    println!("当前config参数：");
    println!("API地址（base_url）: {}", cfg.base_url);
    println!("下单币种（coin）: {}", cfg.coin);
    println!("交易市场（market）: {}", market);
    println!("下单数量（order_quantity）: {}", cfg.order_quantity);
    println!("点差阈值%（spread_threshold_pct）: {}", cfg.spread_threshold_pct);
    println!(
        "深度/下单量系数（depth_to_order_quantity_ratio）: {}",
        cfg.depth_to_order_quantity_ratio
    );
    println!(
        "大边/小边深度系数（big_side_depth_to_small_side_ratio）: {}",
        cfg.big_side_depth_to_small_side_ratio
    );
    println!(
        "开仓到平仓间隔毫秒（open_to_close_delay_ms）: {}",
        cfg.open_to_close_delay_ms
    );
    println!("循环间隔毫秒（loop_interval_ms）: {}", cfg.loop_interval_ms);
    println!(
        "Token刷新分钟（token_refresh_interval_minutes）: {}",
        cfg.token_refresh_interval_minutes
    );
    println!(
        "BBO最大新鲜度毫秒（ws_bbo_max_age_ms）: {}",
        cfg.ws_bbo_max_age_ms
    );
    println!(
        "WS订阅超时秒（ws_subscribe_timeout_secs）: {}",
        cfg.ws_subscribe_timeout_secs
    );
    println!("日志目录（log_dir）: {}", cfg.log_dir);
    println!(
        "仓位归零阈值覆盖（position_epsilon_override）: {}",
        cfg.position_epsilon_override.as_deref().unwrap_or("")
    );
    println!("\n请输入【循环次数】（开仓平仓为一次循环）并按回车开始程序：");
    let _ = io::stdout().flush();
}

async fn run() -> Result<()> {
    let cfg = load_or_create_config(Path::new("config.toml"))?;
    let market = cfg.market();

    let mut table = TablePrinter::new();
    let logger = Logger::new(&cfg.log_dir)?;

    let order_qty = cfg.order_qty_decimal()?;
    if order_qty <= Decimal::ZERO {
        anyhow::bail!("config.order_quantity 必须 > 0");
    }
    if cfg.depth_to_order_quantity_ratio <= 0.0 {
        anyhow::bail!("config.depth_to_order_quantity_ratio 必须 > 0");
    }
    if cfg.big_side_depth_to_small_side_ratio <= 1.0 {
        anyhow::bail!("config.big_side_depth_to_small_side_ratio 建议 > 1");
    }
    if cfg.ws_bbo_max_age_ms == 0 {
        anyhow::bail!("config.ws_bbo_max_age_ms 必须 >= 1");
    }

    print_config_menu(&cfg, &market);
    table.mark_input_prompt_printed();

    let http = Client::builder()
        .tcp_nodelay(true)
        .pool_max_idle_per_host(8)
        .build()
        .context("构建 HTTP 客户端失败")?;

    let mut client = ParadexClient::new(
        http,
        cfg.base_url.clone(),
        cfg.wallet_address.clone(),
        cfg.private_key.clone(),
    );

    client.set_jwt_refresh_after(Duration::from_secs(cfg.token_refresh_interval_minutes * 60));
    client.initialize().await?;
    client.ensure_jwt().await?;

    let markets = client.get_markets().await?;
    let qty_step = market_increment_from_markets(&markets, &market).unwrap_or(order_qty);
    let default_epsilon = qty_step / Decimal::from(2u32);
    let epsilon = cfg.epsilon_override_decimal()?.unwrap_or(default_epsilon);
    if epsilon <= Decimal::ZERO {
        anyhow::bail!("计算得到的 epsilon 必须 > 0");
    }

    log_line_with_table(
        &logger,
        &mut table,
        format!("仓位归零阈值: epsilon={} (qty_step={})", epsilon, qty_step),
    );

    let ws = WsBboManager::new(&cfg.base_url, market.clone());
    ws.start(Duration::from_secs(cfg.ws_subscribe_timeout_secs))
        .await
        .context("启动 WS BBO 失败")?;
    log_line_with_table(&logger, &mut table, "WS BBO 已连接并订阅成功");

    loop {
        ensure_input_prompt(&mut table);
        let loop_count = read_loop_count().await?;

        log_line_with_table(
            &logger,
            &mut table,
            format!("启动参数: market={} loop_count={} qty={}", market, loop_count, order_qty),
        );

        let mut totals = Totals::default();

        for i in 1..=loop_count {
            let wait_started = Instant::now();
            let cycle_stats = loop {
                table.show_waiting(wait_started.elapsed());
                match run_cycle_if_ready(
                    &logger,
                    &mut table,
                    &mut client,
                    &ws,
                    &cfg,
                    &market,
                    order_qty,
                    epsilon,
                    i,
                )
                .await
                {
                    Ok(Some(stats)) => break stats,
                    Ok(None) => tokio::time::sleep(Duration::from_millis(100)).await,
                    Err(e) => {
                        log_line_with_table(&logger, &mut table, format!("第{}轮异常: {:#}", i, e));
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            };

            totals.cum_volume += cycle_stats.round_volume;
            totals.cum_pnl += cycle_stats.round_pnl;
            totals.cum_fee += cycle_stats.round_fee;
            table.print_row(i, &totals, &cycle_stats);

            if i < loop_count {
                let interval_wait = Duration::from_millis(cfg.loop_interval_ms);
                let interval_started = Instant::now();
                while interval_started.elapsed() < interval_wait {
                    table.show_waiting(interval_started.elapsed());
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }

        table.clear_waiting_line();
        log_line_with_table(&logger, &mut table, "程序执行完毕");
        ensure_input_prompt(&mut table);
    }
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("程序异常退出: {:#}", e);
    }
    pause_on_exit_windows();
}

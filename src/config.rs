use std::fs::File;
use std::io::{BufRead, BufReader};
use std::str::FromStr;

use crate::risk::RiskConfig;
use crate::signals::SignalConfig;
use crate::types::{
    Family, NewsSource, Sizing, UtcMode, parse_family, parse_mode, parse_news_source, parse_sizing,
    parse_utc_mode,
};

#[derive(Debug, Clone)]
pub struct Config {
    pub signal: SignalConfig,

    pub take_atr: f64,
    pub stop_atr: f64,
    pub hold_minutes: i32,

    pub min_atr_cost_ratio: f64,
    pub commission_per_million: f64,
    pub slippage_usd: f64,
    pub stop_slippage_usd: f64,

    pub session_start_hour_utc: i32,
    pub session_end_hour_utc: i32,
    pub trade_hours_utc: String,
    pub friday_cutoff_hour_utc: i32,
    pub news_source: NewsSource,
    pub news_block_minutes: i32,
    pub news_file: String,
    pub news_cover_hold: bool,
    pub utc_mode: UtcMode,
    pub fixed_utc_offset_hours: f64,

    pub risk: RiskConfig,
    pub max_spread_usd: f64,
    pub max_spread_points: f64,
    pub allow_live_account: bool,
    pub max_bar_gap_minutes: i32,

    pub magic: i32,
    pub deviation_points: i32,
    pub retries: i32,
    pub comment: String,

    pub log_trades: bool,
    pub log_signals: bool,
    pub show_panel: bool,
    pub journal_dir: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            signal: SignalConfig::default(),

            take_atr: 1.0,
            stop_atr: 2.0,
            hold_minutes: 5,

            min_atr_cost_ratio: 3.0,
            commission_per_million: 35.0,
            slippage_usd: 0.08,
            stop_slippage_usd: 0.08,

            session_start_hour_utc: 7,
            session_end_hour_utc: 17,
            trade_hours_utc: String::new(),
            friday_cutoff_hour_utc: 19,
            news_source: NewsSource::FileAndCal,
            news_block_minutes: 10,
            news_file: String::from("xau_scalp_news_utc.csv"),
            news_cover_hold: true,
            utc_mode: UtcMode::NyClose,
            fixed_utc_offset_hours: 2.0,

            risk: RiskConfig::default(),
            max_spread_usd: 0.50,
            max_spread_points: 0.0,
            allow_live_account: false,
            max_bar_gap_minutes: 5,

            magic: 260425,
            deviation_points: 30,
            retries: 3,
            comment: String::from("XauScalp"),

            log_trades: true,
            log_signals: false,
            show_panel: true,
            journal_dir: String::from("."),
        }
    }
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

fn trim(s: &str) -> &str {
    s.trim_matches(is_space)
}

fn norm_key(s: &str) -> String {
    let mut key: String = s
        .chars()
        .filter(|&c| !matches!(c, '_' | '-' | ' '))
        .map(|c| c.to_ascii_lowercase())
        .collect();

    if key.starts_with("inp") {
        key.replace_range(..3, "");
    }

    key
}

fn parse_value<T: FromStr>(s: &str) -> Option<T> {
    trim(s).parse::<T>().ok()
}

fn parse_double(s: &str) -> Option<f64> {
    parse_value::<f64>(s).filter(|v| v.is_finite())
}

fn parse_bool(s: &str) -> Option<bool> {
    match trim(s).to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn set<T>(field: &mut T, value: Option<T>) -> bool {
    match value {
        Some(value) => {
            *field = value;
            true
        }
        None => false,
    }
}

pub fn apply_config_kv(key: &str, value: &str, cfg: &mut Config) -> Result<(), String> {
    let success = match norm_key(key).as_str() {
        // Signal
        "family" => set(&mut cfg.signal.family, parse_family(trim(value))),
        "mode" => set(&mut cfg.signal.mode, parse_mode(trim(value))),
        "lookback" => set(&mut cfg.signal.lookback, parse_value(value)),
        "threshold" => set(&mut cfg.signal.threshold, parse_double(value)),
        "rsiperiod" => set(&mut cfg.signal.rsi_period, parse_value(value)),
        "rsilow" => set(&mut cfg.signal.rsi_low, parse_double(value)),
        "orbstartminuteutc" => set(&mut cfg.signal.orb_start_minute_utc, parse_value(value)),
        "orbrangeminutes" => set(&mut cfg.signal.orb_range_minutes, parse_value(value)),
        "orbwindowminutes" => set(&mut cfg.signal.orb_window_minutes, parse_value(value)),
        "entryhourutc" => set(&mut cfg.signal.entry_hour_utc, parse_value(value)),
        "atrperiod" => set(&mut cfg.signal.atr_period, parse_value(value)),

        // Trade
        "takeatr" => set(&mut cfg.take_atr, parse_double(value)),
        "stopatr" => set(&mut cfg.stop_atr, parse_double(value)),
        "holdminutes" => set(&mut cfg.hold_minutes, parse_value(value)),

        // Cost
        "minatrcostratio" => set(&mut cfg.min_atr_cost_ratio, parse_double(value)),
        "commissionpermillion" => set(&mut cfg.commission_per_million, parse_double(value)),
        "slippageusd" => set(&mut cfg.slippage_usd, parse_double(value)),
        "stopslippageusd" => set(&mut cfg.stop_slippage_usd, parse_double(value)),

        // Session
        "sessionstarthourutc" => set(&mut cfg.session_start_hour_utc, parse_value(value)),
        "sessionendhourutc" => set(&mut cfg.session_end_hour_utc, parse_value(value)),
        "tradehoursutc" => {
            cfg.trade_hours_utc = trim(value).to_owned();
            true
        }
        "fridaycutoffhourutc" => set(&mut cfg.friday_cutoff_hour_utc, parse_value(value)),

        // News
        "newssource" => set(&mut cfg.news_source, parse_news_source(trim(value))),
        "newsblockminutes" => set(&mut cfg.news_block_minutes, parse_value(value)),
        "newsfile" => {
            cfg.news_file = trim(value).to_owned();
            true
        }
        "newscoverhold" => set(&mut cfg.news_cover_hold, parse_bool(value)),

        // Clock
        "utcmode" => set(&mut cfg.utc_mode, parse_utc_mode(trim(value))),
        "fixedutcoffsethours" => set(&mut cfg.fixed_utc_offset_hours, parse_double(value)),

        // Risk
        "sizing" => set(&mut cfg.risk.sizing, parse_sizing(trim(value))),
        "riskpercent" => set(&mut cfg.risk.risk_percent, parse_double(value)),
        "leverage" => set(&mut cfg.risk.leverage, parse_double(value)),
        "fixedlots" => set(&mut cfg.risk.fixed_lots, parse_double(value)),
        "maxleverage" => set(&mut cfg.risk.max_leverage, parse_double(value)),
        "maxlots" => set(&mut cfg.risk.max_lots, parse_double(value)),
        "allowminlotoverride" => set(&mut cfg.risk.allow_min_lot_override, parse_bool(value)),
        "minlotmaxriskpercent" => set(&mut cfg.risk.min_lot_max_risk_percent, parse_double(value)),
        "marginuselimit" => set(&mut cfg.risk.margin_use_limit, parse_double(value)),

        // Limits
        "maxspreadusd" => set(&mut cfg.max_spread_usd, parse_double(value)),
        "maxspreadpoints" => set(&mut cfg.max_spread_points, parse_double(value)),
        "dailylosspercent" => set(&mut cfg.risk.daily_loss_percent, parse_double(value)),
        "dailyprofitlockpct" => set(&mut cfg.risk.daily_profit_lock_percent, parse_double(value)),
        "maxtradesperday" => set(&mut cfg.risk.max_trades_per_day, parse_value(value)),
        "maxconsecutiveloss" => set(&mut cfg.risk.max_consecutive_losses, parse_value(value)),
        "pauseminutes" => set(&mut cfg.risk.pause_minutes_after_losses, parse_value(value)),
        "equityfloorusd" => set(&mut cfg.risk.equity_floor, parse_double(value)),
        "maxdrawdownpercent" => set(&mut cfg.risk.max_drawdown_percent, parse_double(value)),
        "allowliveaccount" => set(&mut cfg.allow_live_account, parse_bool(value)),
        "maxbargapminutes" => set(&mut cfg.max_bar_gap_minutes, parse_value(value)),

        // Execution
        "magic" => set(&mut cfg.magic, parse_value(value)),
        "deviationpoints" => set(&mut cfg.deviation_points, parse_value(value)),
        "retries" => set(&mut cfg.retries, parse_value(value)),
        "comment" => {
            cfg.comment = trim(value).to_owned();
            true
        }

        // Logging
        "logtrades" => set(&mut cfg.log_trades, parse_bool(value)),
        "logsignals" => set(&mut cfg.log_signals, parse_bool(value)),
        "showpanel" => set(&mut cfg.show_panel, parse_bool(value)),
        "journaldir" => {
            cfg.journal_dir = trim(value).to_owned();
            true
        }

        _ => return Err(format!("unknown config key '{}'", key)),
    };

    if success {
        Ok(())
    } else {
        Err(format!("bad value '{}' for '{}'", value, key))
    }
}

pub fn load_config_file(path: &str, cfg: &mut Config) -> Result<(), String> {
    let file = File::open(path).map_err(|_| format!("cannot open config {}", path))?;

    let reader = BufReader::new(file);

    for (index, line) in reader.lines().enumerate() {
        let line_number = index + 1;

        let line = line.map_err(|e| format!("{}:{}: {}", path, line_number, e))?;

        let mut s = trim(&line);

        if s.is_empty() || s.starts_with('#') || s.starts_with(';') || s.starts_with('[') {
            continue;
        }

        if let Some(i) = s
            .as_bytes()
            .windows(2)
            .position(|w| is_space(char::from(w[0])) && matches!(w[1], b'#' | b';'))
        {
            s = trim(&s[..i + i]);
        }

        let (key, value) = s
            .split_once('=')
            .ok_or_else(|| format!("{}:{}: expected key = value", path, line_number))?;

        apply_config_kv(trim(key), trim(value), cfg)
            .map_err(|e| format!("{}:{}: {}", path, line_number, e))?;
    }

    Ok(())
}

pub fn parse_trade_hours(spec: &str) -> Result<([bool; 24], bool), String> {
    let mut ok = [false; 24];
    let mut enabled = false;

    const ERROR: &str = "trade hours: 0-23, ex) \"13, 14\" or \"13-15\"";

    for part in trim(spec).split(',') {
        let part = trim(part);

        if part.is_empty() {
            continue;
        }

        let (from, to) = part.split_once('-').unwrap_or((part, part));

        let from = parse_value::<i32>(from).ok_or_else(|| ERROR.to_owned())?;

        let to = parse_value::<i32>(to).ok_or_else(|| ERROR.to_owned())?;

        if from < 0 || to > 23 || to < from {
            return Err(ERROR.to_owned())?;
        }

        ok[from as usize..=to as usize].fill(true);
        enabled = true;
    }

    Ok((ok, enabled))
}

pub fn validate_config(c: &Config) -> Result<(), String> {
    let g = &c.signal;
    let r = &c.risk;

    let fail = |msg: &str| Err(msg.to_owned());

    if c.take_atr <= 0.0 || c.stop_atr <= 0.0 {
        return fail("TP/SL ATR multiple must be > 0");
    }

    if c.take_atr > 50.0 || c.stop_atr > 50.0 {
        return fail("TP/SL ATR multiple must be <= 50");
    }

    if !(1..=240).contains(&c.hold_minutes) {
        return fail("hold minutes: 1~240");
    }

    if g.atr_period < 2 || g.lookback < 1 || g.rsi_period < 2 {
        return fail("period too small");
    }

    if g.atr_period > 5000 || g.lookback > 5000 || g.rsi_period > 1000 {
        return fail("period too large");
    }

    if g.threshold < 0.0 {
        return fail("threshold must be >= 0");
    }

    if g.family == Family::Rsi && (g.rsi_low <= 0.0 || g.rsi_low >= 50.0) {
        return fail("rsi low: (0,50)");
    }

    if c.session_start_hour_utc < 0
        || c.session_end_hour_utc > 24
        || c.session_start_hour_utc >= c.session_end_hour_utc
    {
        return fail("session hours: 0 <= start < end <= 24");
    }

    if !(0..=24).contains(&c.friday_cutoff_hour_utc) {
        return fail("friday cutoff hour: 0~24");
    }

    if !(0..=720).contains(&c.news_block_minutes) {
        return fail("news block minutes: 0~720");
    }

    if c.fixed_utc_offset_hours < -14.0 || c.fixed_utc_offset_hours > 14.0 {
        return fail("fixed utc offset: -14~14");
    }

    if r.risk_percent <= 0.0 || r.risk_percent > 50.0 {
        return fail("risk % must be (0,50]");
    }

    if r.max_leverage <= 0.0 || r.leverage <= 0.0 {
        return fail("leverage must be > 0");
    }

    if r.sizing == Sizing::FixedLots && r.fixed_lots <= 0.0 {
        return fail("fixed lots must be > 0");
    }

    if r.max_lots < 0.0 {
        return fail("max lots can't be negative");
    }

    if r.min_lot_max_risk_percent < 0.0 {
        return fail("min lot max risk % can't be negative");
    }

    if c.min_atr_cost_ratio < 0.0
        || c.commission_per_million < 0.0
        || c.slippage_usd < 0.0
        || c.stop_slippage_usd < 0.0
    {
        return fail("cost inputs can't be negative");
    }

    if r.margin_use_limit <= 0.0 || r.margin_use_limit > 1.0 {
        return fail("margin use limit: (0,1]");
    }

    if r.daily_loss_percent < 0.0 || r.daily_loss_percent >= 100.0 {
        return fail("daily loss %: [0,100)");
    }

    if r.daily_profit_lock_percent < 0.0 {
        return fail("daily profit lock % can't be negative");
    }

    if r.max_trades_per_day < 0 || r.max_consecutive_losses < 0 || r.pause_minutes_after_losses < 0
    {
        return fail("trade/loss counters can't be negative");
    }

    if r.equity_floor < 0.0 {
        return fail("equity floor can't be negative");
    }

    if r.max_drawdown_percent < 0.0 || r.max_drawdown_percent >= 100.0 {
        return fail("max drawdown %: [0,100)");
    }

    if c.max_spread_usd <= 0.0 && c.max_spread_points <= 0.0 {
        return fail("a max spread (usd or points) is required");
    }

    if c.max_spread_points < 0.0 {
        return fail("max spread points can't be negative");
    }

    if c.max_bar_gap_minutes < 0 {
        return fail("max bar gap minutes can't be negative");
    }

    if !(0..=10000).contains(&c.deviation_points) {
        return fail("deviation points: 0~10000");
    }

    if !(1..=20).contains(&c.retries) {
        return fail("retries: 1~20");
    }

    if g.family == Family::Orb {
        if g.orb_range_minutes < 1 || g.orb_window_minutes < 1 {
            return fail("ORB minutes must be > 0");
        }

        let end = i64::from(g.orb_start_minute_utc)
            + i64::from(g.orb_range_minutes)
            + i64::from(g.orb_window_minutes);

        if g.orb_start_minute_utc < 0 || end > 1440 {
            return fail("ORB start+range+window must stay within one UTC day (<= 1440)");
        }
    }

    if g.family == Family::Hour && !(0..=23).contains(&g.entry_hour_utc) {
        return fail("entry hour: 0~23");
    }

    parse_trade_hours(&c.trade_hours_utc)?;

    Ok(())
}

pub fn dump_config(c: &Config) -> String {
    format!(
        concat!(
            "family={} mode={} lookback={} thr={:.2} ",
            "rsi={}/{:.1} atr={} | ",
            "tp={:.2} sl={:.2} hold={} | session={}-{} ",
            "hours='{}' fri={} news={}/{}m cover_hold={} utc={} | ",
            "sizing={} risk={:.2}% maxlev={:.0} maxlots={:.2} ",
            "minlot_override={}(<= {:.1}%) | ",
            "spread<={:.2}$ dailyloss={:.1}% maxdd={:.1}% floor={:.0}"
        ),
        c.signal.family.as_str(),
        c.signal.mode.as_str(),
        c.signal.lookback,
        c.signal.threshold,
        c.signal.rsi_period,
        c.signal.rsi_low,
        c.signal.atr_period,
        c.take_atr,
        c.stop_atr,
        c.hold_minutes,
        c.session_start_hour_utc,
        c.session_end_hour_utc,
        c.trade_hours_utc,
        c.friday_cutoff_hour_utc,
        c.news_source.as_str(),
        c.news_block_minutes,
        c.news_cover_hold as i32,
        c.utc_mode.as_str(),
        c.risk.sizing.as_str(),
        c.risk.risk_percent,
        c.risk.max_leverage,
        c.risk.max_lots,
        c.risk.allow_min_lot_override as i32,
        c.risk.min_lot_max_risk_percent,
        c.max_spread_usd,
        c.risk.daily_loss_percent,
        c.risk.max_drawdown_percent,
        c.risk.equity_floor,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trade_hours_and_validation() {
        let (_, enabled) = parse_trade_hours("").unwrap();

        assert!(!enabled);
        assert!(parse_trade_hours("24").is_err());
        assert!(parse_trade_hours("abc").is_err());

        let (ok, enabled) = parse_trade_hours("13-15, 20").unwrap();

        assert!(enabled);
        assert!(ok[13]);
        assert!(ok[14]);
        assert!(ok[15]);
        assert!(ok[20]);
        assert!(!ok[16]);

        let mut cfg = Config::default();

        assert!(validate_config(&cfg).is_ok());

        cfg.session_start_hour_utc = 18;

        assert!(validate_config(&cfg).is_err());
    }

    #[test]
    fn config_loader_rejects_typos() {
        let mut cfg = Config::default();

        assert!(apply_config_kv("InpFamily", "breakout", &mut cfg).is_ok());

        assert_eq!(cfg.signal.family, Family::Breakout);

        assert!(apply_config_kv("hold_minutes", "15", &mut cfg).is_ok());

        assert_eq!(cfg.hold_minutes, 15);

        assert!(apply_config_kv("HoldMinutez", "15", &mut cfg).is_err());

        assert!(apply_config_kv("RiskPercent", "1.0x", &mut cfg).is_err());

        assert!(apply_config_kv("RiskPercent", "nan", &mut cfg).is_err());
    }
}

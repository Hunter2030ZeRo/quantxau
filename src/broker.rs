use crate::market_features::BarFeatures;
use crate::smooth_bank::SmoothValues;
use crate::types::{Bar, Time};

#[derive(Debug, Clone)]
pub struct SymbolSpec {
    pub name: String,
    pub digits: i32,
    pub point: f64,
    pub tick_size: f64,
    pub tick_value_loss: f64,
    pub tick_value_profit: f64,
    pub contract_size: f64,
    pub vol_min: f64,
    pub vol_max: f64,
    pub vol_step: f64,
    pub stops_level: i32,
    pub freeze_level: i32,
}

impl Default for SymbolSpec {
    fn default() -> Self {
        Self {
            name: String::from("XAUUSD"),
            digits: 2,
            point: 0.01,
            tick_size: 0.01,
            tick_value_loss: 1.0,
            tick_value_profit: 1.0,
            contract_size: 100.0,
            vol_min: 0.01,
            vol_max: 100.0,
            vol_step: 0.01,
            stops_level: 0,
            freeze_level: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarginMode {
    Netting,
    Hedging,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Tick {
    pub time: Time,
    pub bid: f64,
    pub ask: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Position {
    pub ticket: u64,
    pub symbol: String,
    pub magic: i64,
    pub dir: i32,
    pub open_time: Time,
    pub open_price: f64,
    pub volume: f64,
    pub sl: f64,
    pub tp: f64,
}

pub mod rc {
    pub const REQUOTE: u32 = 10004;
    pub const REJECT: u32 = 10006;
    pub const PLACED: u32 = 10008;
    pub const DONE: u32 = 10009;
    pub const DONE_PARTIAL: u32 = 10010;
    pub const ERROR: u32 = 10011;
    pub const TIMEOUT: u32 = 10012;
    pub const INVALID_VOLUME: u32 = 10014;
    pub const INVALID_STOPS: u32 = 10016;
    pub const MARKET_CLOSED: u32 = 10018;
    pub const NO_MONEY: u32 = 10019;
    pub const PRICE_CHANGED: u32 = 10020;
    pub const PRICE_OFF: u32 = 10021;
    pub const TOO_MANY_REQUESTS: u32 = 10024;
    pub const NO_CHANGES: u32 = 10025;
    pub const CONNECTION: u32 = 10031;
    pub const POSITION_CLOSED: u32 = 10036;
}

#[derive(Debug, Clone)]
pub struct OrderResult {
    pub retcode: u32,
    pub price: f64,
    pub volume: f64,
    pub ticket: u64,
    pub message: String,
}

impl Default for OrderResult {
    fn default() -> Self {
        Self {
            retcode: rc::ERROR,
            price: 0.0,
            volume: 0.0,
            ticket: 0,
            message: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DealEntry {
    #[default]
    In,
    Out,
    InOut,
    OutBy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DealReason {
    Sl,
    Tp,
    StopOut,
    Expert,
    #[default]
    Other,
}

#[derive(Debug, Clone, Default)]
pub struct Deal {
    pub ticket: u64,
    pub position_id: u64,
    pub time: Time,
    pub symbol: String,
    pub magic: i64,
    pub side: i32,
    pub entry: DealEntry,
    pub reason: DealReason,
    pub volume: f64,
    pub price: f64,
    pub profit: f64,
    pub commission: f64,
    pub swap: f64,
    pub comment: String,
}

pub trait Broker {
    fn symbol(&self) -> &SymbolSpec;
    fn tick(&self) -> Option<Tick>;
    fn server_time(&self) -> Time;

    fn server_minus_gmt_seconds(&self) -> Option<i32> {
        None
    }

    fn is_tester(&self) -> bool;
    fn is_real_account(&self) -> bool;
    fn margin_mode(&self) -> MarginMode;

    fn equity(&self) -> f64;
    fn free_margin(&self) -> f64;

    fn calc_margin(&self, dir: i32, lots: f64, price: f64) -> Option<f64>;

    fn positions(&self) -> &[Position];

    fn market_order(
        &mut self,
        dir: i32,
        lots: f64,
        price: f64,
        sl: f64,
        tp: f64,
        deviation_points: i32,
        magic: i64,
        comment: &str,
    ) -> OrderResult;

    fn modify(&mut self, ticket: u64, sl: f64, tp: f64) -> OrderResult;

    fn close(&mut self, ticket: u64, deviation_points: i32, comment: &str) -> OrderResult;

    fn current_bar_time(&self) -> Time;

    fn copy_closed_bars(&self, count: i32, out: &mut Vec<Bar>) -> i32;

    fn bars_available(&self) -> i32;

    fn sleep_ms(&mut self, _ms: i32) {}

    fn pop_deal(&mut self) -> Option<Deal> {
        None
    }

    fn closed_bars(&self, _count: i32) -> Option<&[Bar]> {
        None
    }

    fn closed_history(&self) -> Option<&[Bar]> {
        None
    }

    fn closed_features(&self) -> Option<&[BarFeatures]> {
        None
    }

    fn closed_smooth(&self) -> SmoothValues {
        SmoothValues::default()
    }
}

pub trait Calendar {
    fn high_impact_usd(&mut self, from_srv: Time, to_srv: Time, out_srv: &mut Vec<Time>) -> bool;
}

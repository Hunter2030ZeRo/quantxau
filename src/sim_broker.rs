use std::collections::{BTreeMap, VecDeque};

use crate::broker::{
    Broker, Deal, DealEntry, DealReason, MarginMode, OrderResult, Position, SymbolSpec, Tick, rc,
};
use crate::log::log_error;
use crate::market_features::{BarFeatures, MarketFeatures};
use crate::smooth_bank::{SmoothBank, SmoothCurves, SmoothKey, SmoothValues};
use crate::types::{Bar, Time};

#[derive(Debug, Clone)]
pub struct SimConfig {
    pub symbol: SymbolSpec,
    pub initial_balance: f64,
    pub account_leverage: f64,
    pub default_spread_points: i32,
    pub commission_per_million: f64,
    pub slippage_usd: f64,
    pub stop_slippage_usd: f64,
    pub stop_out_level: f64,
    pub margin_mode: MarginMode,
    pub real_account: bool,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            symbol: SymbolSpec::default(),
            initial_balance: 10000.0,
            account_leverage: 100.0,
            default_spread_points: 25,
            commission_per_million: 35.0,
            slippage_usd: 0.0,
            stop_slippage_usd: 0.0,
            stop_out_level: 50.0,
            margin_mode: MarginMode::Hedging,
            real_account: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SimStats {
    pub trades: i32,
    pub wins: i32,
    pub losses: i32,

    pub exits_sl: i32,
    pub exits_tp: i32,
    pub exits_expert: i32,
    pub exits_stopout: i32,

    pub gross_profit: f64,
    pub gross_loss: f64,
    pub net: f64,
    pub commission: f64,

    pub max_dd_abs: f64,
    pub max_dd_pct: f64,
    pub peak_equity: f64,

    pub max_consec_losses: i32,

    pub final_balance: f64,
    pub final_equity: f64,
}

impl SimStats {
    pub fn profit_factor(&self) -> f64 {
        if self.gross_loss < 0.0 {
            self.gross_profit / -self.gross_loss
        } else if self.gross_profit > 0.0 {
            1e9
        } else {
            0.0
        }
    }
}

#[derive(Debug)]
pub struct SimBroker<'a> {
    bars: &'a [Bar],
    cfg: SimConfig,

    cur: usize,
    now: Time,

    bid: f64,
    ask: f64,
    balance: f64,

    positions: Vec<Position>,
    entry_comm: BTreeMap<u64, f64>,

    next_ticket: u64,
    next_deal: u64,

    deals: VecDeque<Deal>,

    stats: SimStats,
    consec_losses: i32,

    curve: Vec<(Time, f64)>,
    record_curve: bool,
    features: Option<&'a [BarFeatures]>,
    smooth: SmoothCurves<'a>,
}

impl<'a> SimBroker<'a> {
    pub fn new(bars: &'a [Bar], cfg: SimConfig) -> Self {
        let balance = cfg.initial_balance;

        let mut broker = Self {
            bars,
            cfg,

            cur: 0,
            now: 0,

            bid: 0.0,
            ask: 0.0,
            balance,

            positions: Vec::new(),
            entry_comm: BTreeMap::new(),

            next_ticket: 1,
            next_deal: 1,

            deals: VecDeque::new(),

            stats: SimStats {
                peak_equity: balance,
                ..Default::default()
            },

            consec_losses: 0,
            curve: Vec::new(),
            record_curve: true,
            features: None,
            smooth: SmoothCurves::default(),
        };

        if !broker.bars.is_empty() {
            broker.begin_bar(0);
        }

        broker
    }

    pub fn size(&self) -> usize {
        self.bars.len()
    }

    pub fn bars(&self) -> &[Bar] {
        &self.bars
    }

    pub fn stats(&self) -> &SimStats {
        &self.stats
    }

    pub fn balance(&self) -> f64 {
        self.balance
    }

    pub fn equity_curve(&self) -> &[(Time, f64)] {
        &self.curve
    }

    pub fn set_record_curve(&mut self, enabled: bool) {
        self.record_curve = enabled;
    }

    pub fn set_features(&mut self, features: &'a MarketFeatures<'_>) {
        assert!(
            std::ptr::eq(self.bars, features.bars()),
            "market features belong to a different dataset"
        );

        self.features = Some(features.values());
    }

    fn spread_of(&self, b: &Bar) -> f64 {
        let points = if b.spread_points >= 0 {
            b.spread_points
        } else {
            self.cfg.default_spread_points
        };

        f64::from(points) * self.cfg.symbol.point
    }

    fn round_px(&self, price: f64) -> f64 {
        let scale = 10.0_f64.powf(f64::from(self.cfg.symbol.digits));

        (price * scale).round() / scale
    }

    fn pnl(&self, p: &Position, exit_price: f64) -> f64 {
        let s = &self.cfg.symbol;

        let diff = if p.dir > 0 {
            exit_price - p.open_price
        } else {
            p.open_price - exit_price
        };

        let tv = if diff >= 0.0 {
            s.tick_value_profit
        } else {
            s.tick_value_loss
        };

        diff / s.tick_size * tv * p.volume
    }

    fn commission_for(&self, price: f64, lots: f64) -> f64 {
        self.cfg.commission_per_million / 1e6 * price * self.cfg.symbol.contract_size * lots
    }

    fn used_margin(&self) -> f64 {
        let mut margin = 0.0;

        for p in &self.positions {
            margin +=
                p.open_price * self.cfg.symbol.contract_size * p.volume / self.cfg.account_leverage;
        }

        margin
    }

    fn stops_valid(&self, dir: i32, sl: f64, tp: f64) -> bool {
        let minimum = f64::from(self.cfg.symbol.stops_level) * self.cfg.symbol.point;

        let reference = if dir > 0 { self.bid } else { self.ask };

        if sl > 0.0 {
            if dir > 0 && !(sl <= reference - minimum && sl < reference) {
                return false;
            }

            if dir < 0 && !(sl >= reference + minimum && sl > reference) {
                return false;
            }
        }

        if tp > 0.0 {
            if dir > 0 && !(tp >= reference + minimum && tp > reference) {
                return false;
            }

            if dir < 0 && !(tp <= reference - minimum && tp < reference) {
                return false;
            }
        }

        true
    }

    fn rejected(retcode: u32, message: &str) -> OrderResult {
        OrderResult {
            retcode,
            message: message.to_owned(),
            ..Default::default()
        }
    }

    fn fill_close(&mut self, idx: usize, price: f64, t: Time, reason: DealReason, cmt: &str) {
        let p = self.positions.remove(idx);
        let price = self.round_px(price);

        let profit = self.pnl(&p, price);
        let comm = self.commission_for(price, p.volume);

        self.balance += profit - comm;
        self.stats.commission += comm;

        let entry_comm = self.entry_comm.remove(&p.ticket).unwrap_or(0.0);

        let trade_net = profit - comm - entry_comm;

        self.stats.trades += 1;
        self.stats.net += trade_net;

        if trade_net >= 0.0 {
            self.stats.wins += 1;
            self.stats.gross_profit += trade_net;
            self.consec_losses = 0;
        } else {
            self.stats.losses += 1;
            self.stats.gross_loss += trade_net;

            self.consec_losses += 1;

            self.stats.max_consec_losses = self.stats.max_consec_losses.max(self.consec_losses);
        }

        match reason {
            DealReason::Sl => self.stats.exits_sl += 1,
            DealReason::Tp => self.stats.exits_tp += 1,
            DealReason::StopOut => self.stats.exits_stopout += 1,
            _ => self.stats.exits_expert += 1,
        }

        let d = Deal {
            ticket: self.next_deal,
            position_id: p.ticket,
            time: t,
            symbol: p.symbol,
            magic: p.magic,
            side: -p.dir,
            entry: DealEntry::Out,
            reason,
            volume: p.volume,
            price,
            profit,
            commission: -comm,
            comment: cmt.to_owned(),
            ..Default::default()
        };

        self.next_deal += 1;
        self.deals.push_back(d);
    }

    pub fn begin_bar(&mut self, i: usize) {
        self.cur = i;

        let b = self.bars[i];

        self.now = b.time;
        self.bid = b.open;
        self.ask = b.open + self.spread_of(&b);

        for k in (0..self.positions.len()).rev() {
            let p = &self.positions[k];

            let hit = if p.dir > 0 {
                if p.sl > 0.0 && self.bid <= p.sl {
                    Some((
                        self.bid - self.cfg.stop_slippage_usd,
                        DealReason::Sl,
                        "sl gap",
                    ))
                } else if p.tp > 0.0 && self.bid >= p.tp {
                    Some((self.bid, DealReason::Tp, "tp gap"))
                } else {
                    None
                }
            } else if p.sl > 0.0 && self.ask >= p.sl {
                Some((
                    self.ask + self.cfg.stop_slippage_usd,
                    DealReason::Sl,
                    "sl gap",
                ))
            } else if p.tp > 0.0 && self.ask <= p.tp {
                Some((self.ask, DealReason::Tp, "tp gap"))
            } else {
                None
            };

            if let Some((price, reason, comment)) = hit {
                self.fill_close(k, price, self.now, reason, comment);
            }
        }
    }

    pub fn end_bar(&mut self, i: usize) {
        let b = self.bars[i];
        let spread = self.spread_of(&b);
        let t_hit = b.time + 30;

        for k in (0..self.positions.len()).rev() {
            let p = &self.positions[k];

            let hit = if p.dir > 0 {
                let sl_hit = p.sl > 0.0 && b.low <= p.sl;
                let tp_hit = p.tp > 0.0 && b.high >= p.tp;

                if sl_hit {
                    Some((p.sl - self.cfg.stop_slippage_usd, DealReason::Sl, "sl"))
                } else if tp_hit {
                    Some((p.tp, DealReason::Tp, "tp"))
                } else {
                    None
                }
            } else {
                let sl_hit = p.sl > 0.0 && b.high + spread >= p.sl;

                let tp_hit = p.tp > 0.0 && b.low + spread <= p.tp;

                if sl_hit {
                    Some((p.sl + self.cfg.stop_slippage_usd, DealReason::Sl, "sl"))
                } else if tp_hit {
                    Some((p.tp, DealReason::Tp, "tp"))
                } else {
                    None
                }
            };

            if let Some((price, reason, comment)) = hit {
                self.fill_close(k, price, t_hit, reason, comment);
            }
        }

        self.now = b.time + 59;
        self.bid = b.close;
        self.ask = b.close + spread;

        let um = self.used_margin();

        if um > 0.0 && self.equity() / um * 100.0 < self.cfg.stop_out_level {
            log_error(format_args!(
                "STOP OUT: margin level {:.1}%",
                self.equity() / um * 100.0,
            ));

            while let Some(p) = self.positions.last() {
                let price = if p.dir > 0 { self.bid } else { self.ask };

                let idx = self.positions.len() - 1;

                self.fill_close(idx, price, self.now, DealReason::StopOut, "stop out");
            }
        }

        self.mark(self.now);
    }

    fn mark(&mut self, t: Time) {
        let eq = self.equity();

        if self.record_curve {
            self.curve.push((t, eq));
        }

        if eq > self.stats.peak_equity {
            self.stats.peak_equity = eq;
        }

        let dd = self.stats.peak_equity - eq;

        if dd > self.stats.max_dd_abs {
            self.stats.max_dd_abs = dd;
        }

        if self.stats.peak_equity > 0.0 {
            self.stats.max_dd_pct = self
                .stats
                .max_dd_pct
                .max(dd / self.stats.peak_equity * 100.0);
        }

        self.stats.final_balance = self.balance;
        self.stats.final_equity = eq;
    }

    pub fn close_all(&mut self, why: &str) {
        while let Some(p) = self.positions.last() {
            let price = if p.dir > 0 { self.bid } else { self.ask };

            let idx = self.positions.len() - 1;

            self.fill_close(idx, price, self.now, DealReason::Expert, why);
        }

        self.mark(self.now);
    }

    pub fn set_smooth_bank(
        &mut self,
        bank: &'a SmoothBank<'_>,
        atr: SmoothKey,
        ema: Option<SmoothKey>,
        rsi: Option<SmoothKey>,
    ) {
        assert!(
            std::ptr::eq(self.bars, bank.bars()),
            "smooth bank belongs to another dataset"
        );

        self.smooth = bank.select(atr, ema, rsi);
    }
}

impl Broker for SimBroker<'_> {
    fn symbol(&self) -> &SymbolSpec {
        &self.cfg.symbol
    }

    fn tick(&self) -> Option<Tick> {
        if self.bars.is_empty() {
            return None;
        }

        Some(Tick {
            time: self.now,
            bid: self.bid,
            ask: self.ask,
        })
    }

    fn server_time(&self) -> Time {
        self.now
    }

    fn is_tester(&self) -> bool {
        true
    }

    fn is_real_account(&self) -> bool {
        self.cfg.real_account
    }

    fn margin_mode(&self) -> MarginMode {
        self.cfg.margin_mode
    }

    fn closed_features(&self) -> Option<&[BarFeatures]> {
        Some(&self.features?[..self.cur])
    }

    fn equity(&self) -> f64 {
        let mut equity = self.balance;

        for p in &self.positions {
            equity += self.pnl(p, if p.dir > 0 { self.bid } else { self.ask });
        }

        equity
    }

    fn free_margin(&self) -> f64 {
        self.equity() - self.used_margin()
    }

    fn calc_margin(&self, _dir: i32, lots: f64, price: f64) -> Option<f64> {
        if self.cfg.account_leverage <= 0.0 {
            return None;
        }

        Some(price * self.cfg.symbol.contract_size * lots / self.cfg.account_leverage)
    }

    fn positions(&self) -> &[Position] {
        &self.positions
    }

    fn current_bar_time(&self) -> Time {
        if self.bars.is_empty() {
            0
        } else {
            self.bars[self.cur].time
        }
    }

    fn copy_closed_bars(&self, count: i32, out: &mut Vec<Bar>) -> i32 {
        out.clear();

        if count <= 0 {
            return 0;
        }

        let end = self.cur;
        let begin = end.saturating_sub(count as usize);

        out.extend_from_slice(&self.bars[begin..end]);

        out.len() as i32
    }

    fn bars_available(&self) -> i32 {
        self.cur as i32
    }

    fn pop_deal(&mut self) -> Option<Deal> {
        self.deals.pop_front()
    }

    fn market_order(
        &mut self,
        dir: i32,
        lots: f64,
        _price: f64,
        sl: f64,
        tp: f64,
        _deviation_points: i32,
        magic: i64,
        comment: &str,
    ) -> OrderResult {
        let s = &self.cfg.symbol;

        if dir != 1 && dir != -1 {
            return Self::rejected(rc::ERROR, "bad direction");
        }

        let steps = lots / s.vol_step;

        if !(lots >= s.vol_min - 1e-12)
            || lots > s.vol_max + 1e-12
            || (steps - steps.round().abs()) > 1e-6
        {
            return Self::rejected(rc::INVALID_VOLUME, "invalid volume");
        }

        if !self.stops_valid(dir, sl, tp) {
            return Self::rejected(rc::INVALID_STOPS, "invalid stops");
        }

        let px = self.round_px(if dir > 0 {
            self.ask + self.cfg.slippage_usd
        } else {
            self.bid - self.cfg.slippage_usd
        });

        let need = self.calc_margin(dir, lots, px).unwrap_or(0.0);

        if self.free_margin() < need {
            return Self::rejected(rc::NO_MONEY, "not enough money");
        }

        if self.cfg.margin_mode == MarginMode::Netting
            && self.positions.iter().any(|p| p.symbol == s.name)
        {
            return Self::rejected(rc::REJECT, "netting: position exists (sim)");
        }

        let ticket = self.next_ticket;
        self.next_ticket += 1;

        let p = Position {
            ticket,
            symbol: s.name.clone(),
            magic,
            dir,
            open_time: self.now,
            open_price: px,
            volume: lots,
            sl,
            tp,
        };

        self.positions.push(p);

        let comm = self.commission_for(px, lots);

        self.balance -= comm;
        self.entry_comm.insert(ticket, comm);
        self.stats.commission += comm;

        let d = Deal {
            ticket: self.next_deal,
            position_id: ticket,
            time: self.now,
            symbol: self.cfg.symbol.name.clone(),
            magic,
            side: dir,
            entry: DealEntry::In,
            reason: DealReason::Expert,
            volume: lots,
            price: px,
            commission: -comm,
            comment: comment.to_owned(),
            ..Default::default()
        };

        self.next_deal += 1;
        self.deals.push_back(d);

        OrderResult {
            retcode: rc::DONE,
            price: px,
            volume: lots,
            ticket,
            message: String::from("done"),
        }
    }

    fn modify(&mut self, ticket: u64, sl: f64, tp: f64) -> OrderResult {
        let Some(i) = self.positions.iter().position(|p| p.ticket == ticket) else {
            return Self::rejected(rc::POSITION_CLOSED, "position not found");
        };

        let p = &self.positions[i];

        if (p.sl - sl).abs() < 1e-9 && (p.tp - tp).abs() < 1e-9 {
            return OrderResult {
                retcode: rc::NO_CHANGES,
                ..Default::default()
            };
        }

        if !self.stops_valid(p.dir, sl, tp) {
            return Self::rejected(rc::INVALID_STOPS, "invalid stops");
        }

        self.positions[i].sl = sl;
        self.positions[i].tp = tp;

        OrderResult {
            retcode: rc::DONE,
            ticket,
            ..Default::default()
        }
    }

    fn close(&mut self, ticket: u64, _deviation_points: i32, comment: &str) -> OrderResult {
        let Some(i) = self.positions.iter().position(|p| p.ticket == ticket) else {
            return Self::rejected(rc::POSITION_CLOSED, "position not found");
        };

        let dir = self.positions[i].dir;

        let px = if dir > 0 {
            self.bid - self.cfg.slippage_usd
        } else {
            self.ask + self.cfg.slippage_usd
        };

        self.fill_close(i, px, self.now, DealReason::Expert, comment);

        OrderResult {
            retcode: rc::DONE,
            price: self.round_px(px),
            ticket,
            ..Default::default()
        }
    }

    fn closed_bars(&self, count: i32) -> Option<&[Bar]> {
        if count <= 0 {
            return Some(&[]);
        }

        let end = self.cur;
        let begin = end.saturating_sub(count as usize);

        Some(&self.bars[begin..end])
    }

    fn closed_history(&self) -> Option<&[Bar]> {
        Some(&self.bars[..self.cur])
    }

    fn closed_smooth(&self) -> SmoothValues {
        match self.cur.checked_sub(1) {
            Some(i) => self.smooth.at(i),
            None => SmoothValues::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{MINUTE, make_time};
    use crate::execution::Executor;

    fn flat_bars(n: usize) -> Vec<Bar> {
        let start = make_time(2024, 1, 2, 0, 0, 0);

        (0..n)
            .map(|i| Bar {
                time: start + i as Time * MINUTE,
                open: 2000.0,
                high: 2000.6,
                low: 1999.4,
                close: 2000.0,
                tick_volume: 100.0,
                spread_points: 25,
            })
            .collect()
    }

    #[test]
    fn executor_direction_and_stops_for_sell() {
        let bars = flat_bars(10);

        let mut b = SimBroker::new(&bars, SimConfig::default());

        let mut ex = Executor::default();
        ex.configure(7, 30, 3);

        let (_, naked) = ex.open(&mut b, -1, 0.1, 2.0, 1.0, "t").unwrap();

        assert!(!naked);

        let p = ex.own_position(&b).unwrap();

        assert_eq!(p.dir, -1);
        assert!(p.sl > p.open_price);
        assert!(p.tp < p.open_price);
    }

    #[test]
    fn closed_bars_exclude_current() {
        let bars = flat_bars(10);

        let mut b = SimBroker::new(&bars, SimConfig::default());

        b.begin_bar(5);

        let mut out = Vec::new();

        assert_eq!(b.copy_closed_bars(3, &mut out), 3);
        assert_eq!(out[0].time, b.bars()[2].time);
        assert_eq!(out[2].time, b.bars()[4].time);

        assert!(out[2].time < b.current_bar_time());
    }

    #[test]
    fn stop_loss_has_priority() {
        let mut bars = flat_bars(1);

        bars[0].spread_points = 0;
        bars[0].high = 2002.0;
        bars[0].low = 1998.0;

        let cfg = SimConfig {
            commission_per_million: 0.0,
            ..Default::default()
        };

        let mut b = SimBroker::new(&bars, cfg);

        let r = b.market_order(1, 0.1, 2000.0, 1999.0, 2001.0, 30, 7, "test");

        assert_eq!(r.retcode, rc::DONE);

        let entry = b.pop_deal().unwrap();
        assert_eq!(entry.entry, DealEntry::In);

        b.end_bar(0);

        let exit = b.pop_deal().unwrap();

        assert_eq!(exit.entry, DealEntry::Out);
        assert_eq!(exit.reason, DealReason::Sl);
        assert_eq!(exit.position_id, r.ticket);

        assert!(b.positions().is_empty());
        assert!(b.pop_deal().is_none());

        assert_eq!(b.stats().trades, 1);
        assert_eq!(b.stats().losses, 1);
        assert_eq!(b.stats().exits_sl, 1);

        assert!((b.stats().net + 10.0).abs() < 1e-9);
    }
}

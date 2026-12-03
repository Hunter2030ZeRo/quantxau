use crate::broker::{Broker, Calendar, Deal, DealEntry, MarginMode};
use crate::clock::{Clock, HOUR, MINUTE, format_time, hour_of_day, weekday};
use crate::config::{Config, parse_trade_hours, validate_config};
use crate::execution::Executor;
use crate::journal::Journal;
use crate::log::{log_debug, log_info, log_warn};
use crate::news::NewsFilter;
use crate::risk::RiskManager;
use crate::signals::SignalEngine;
use crate::smooth_bank::SmoothKey;
use crate::types::{Bar, Family, NewsSource, SignalInfo, Time, UtcMode};

pub struct XauScalp {
    cfg: Config,

    clock: Clock,
    signals: SignalEngine,
    news: NewsFilter,
    risk: RiskManager,
    exec: Executor,
    journal: Journal,

    hour_ok: [bool; 24],
    use_hours: bool,
    tester: bool,
    initialized: bool,

    last_bar: Time,
    entry_bar: Time,
    offset_checked_at: Time,

    entry_sl_dist: f64,
    entry_tp_dist: f64,

    opened: i32,
    sig_seen: i32,
    sig_blocked: i32,

    bar_buf: Vec<Bar>,
}

pub fn is_xau_symbol(sym: &str) -> bool {
    let bytes = sym.as_bytes();

    bytes.windows(3).any(|w| w.eq_ignore_ascii_case(b"XAU"))
        || bytes.windows(4).any(|w| w.eq_ignore_ascii_case(b"GOLD"))
}

impl XauScalp {
    pub fn new(cfg: Config, calendar: Option<Box<dyn Calendar>>) -> Self {
        let mut news = NewsFilter::default();
        news.set_calendar(calendar);

        Self {
            cfg,

            clock: Clock::default(),
            signals: SignalEngine::default(),
            news,
            risk: RiskManager::default(),
            exec: Executor::default(),
            journal: Journal::default(),

            hour_ok: [false; 24],
            use_hours: false,
            tester: false,
            initialized: false,

            last_bar: 0,
            entry_bar: 0,
            offset_checked_at: 0,

            entry_sl_dist: 0.0,
            entry_tp_dist: 0.0,

            opened: 0,
            sig_seen: 0,
            sig_blocked: 0,

            bar_buf: Vec::new(),
        }
    }

    pub fn init<B: Broker + ?Sized>(&mut self, broker: &B) -> Result<(), String> {
        validate_config(&self.cfg).map_err(|e| format!("bad input - {}", e))?;

        (self.hour_ok, self.use_hours) = parse_trade_hours(&self.cfg.trade_hours_utc)
            .map_err(|e| format!("bad input - {}", e))?;

        let sym = &broker.symbol().name;

        if !is_xau_symbol(sym) && self.cfg.max_spread_points <= 0.0 {
            return Err(format!("{} is not gold -> set MaxSpreadPoints", sym,));
        }

        self.tester = broker.is_tester();

        if !self.tester && broker.is_real_account() && !self.cfg.allow_live_account {
            return Err("REAL account blocked. \
                 set AllowLiveAccount=true after demo test"
                .to_owned());
        }

        self.clock.configure(
            self.cfg.utc_mode,
            self.cfg.fixed_utc_offset_hours,
            self.tester,
        );

        self.signals.configure(&self.cfg.signal);

        self.risk.configure(&self.cfg.risk, broker.equity());

        self.exec
            .configure(self.cfg.magic, self.cfg.deviation_points, self.cfg.retries);

        self.news
            .configure(self.cfg.news_source, self.cfg.news_block_minutes);

        if matches!(
            self.cfg.news_source,
            NewsSource::File | NewsSource::FileAndCal
        ) {
            let nl = self.news.load_file(&self.cfg.news_file);

            log_info(format_args!(
                "news {} loaded (last {} UTC)",
                nl.loaded,
                format_time(self.news.last_file_event(), false),
            ));

            if nl.loaded == 0 {
                log_warn(
                    "news filter is ON but no events were loaded \
                     - entries are NOT protected from news",
                );
            } else if self.news.last_file_event() < self.clock.server_to_utc(broker.server_time()) {
                log_warn(format_args!(
                    "news file has no future events (last {}) \
                     - update it",
                    format_time(self.news.last_file_event(), false),
                ));
            }
        }

        self.journal.configure(
            &self.cfg.journal_dir,
            "XauScalp",
            sym,
            self.tester,
            self.cfg.log_trades,
            self.cfg.log_signals,
            self.tester,
        );

        if let Some(p) = self.exec.own_position(broker) {
            self.entry_bar = p.open_time - p.open_time.rem_euclid(MINUTE);

            log_info(format_args!(
                "picked up #{} opened {}",
                p.ticket,
                format_time(p.open_time, true),
            ));
        }

        let need = self.signals.required_bars();

        if broker.bars_available() < need + 2 {
            log_warn(format_args!(
                "not enough M1 history yet ({} / {})",
                broker.bars_available(),
                need,
            ));
        }

        log_info(format_args!(
            "start - {} | TP {:.2} ATR, SL {:.2} ATR, hold {}m | {}",
            self.signals.describe(),
            self.cfg.take_atr,
            self.cfg.stop_atr,
            self.cfg.hold_minutes,
            self.clock.describe(broker.server_time()),
        ));

        self.initialized = true;

        Ok(())
    }

    pub fn deinit(&mut self) {
        self.initialized = false;
    }

    pub fn opened(&self) -> i32 {
        self.opened
    }

    pub fn signals_seen(&self) -> i32 {
        self.sig_seen
    }

    pub fn signals_blocked(&self) -> i32 {
        self.sig_blocked
    }

    pub fn risk(&self) -> &RiskManager {
        &self.risk
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    fn max_spread_price<B: Broker + ?Sized>(&self, broker: &B) -> f64 {
        if self.cfg.max_spread_points > 0.0 {
            self.cfg.max_spread_points * broker.symbol().point
        } else {
            self.cfg.max_spread_usd
        }
    }

    fn round_trip_cost<B: Broker + ?Sized>(&self, broker: &B, price: f64) -> f64 {
        let mut spread = self.exec.spread_price(broker);

        if !spread.is_finite() {
            spread = self.max_spread_price(broker);
        }

        let comm = self.cfg.commission_per_million / 1_000_000.0 * price;

        spread + 2.0 * self.cfg.slippage_usd + 2.0 * comm + self.cfg.stop_slippage_usd
    }

    fn in_session(&self, t_utc: Time) -> bool {
        let h = hour_of_day(t_utc);

        if self.use_hours {
            return self.hour_ok[h as usize];
        }

        h >= self.cfg.session_start_hour_utc && h < self.cfg.session_end_hour_utc
    }

    fn friday_cutoff(&self, t_utc: Time) -> bool {
        weekday(t_utc) == 5 && hour_of_day(t_utc) >= self.cfg.friday_cutoff_hour_utc
    }

    fn refresh_live_offset<B: Broker + ?Sized>(&mut self, broker: &B, bar_server: Time) {
        if self.tester || self.cfg.utc_mode != UtcMode::AutoLive {
            return;
        }

        if self.clock.live_offset_known() && bar_server - self.offset_checked_at < HOUR {
            return;
        }

        self.offset_checked_at = bar_server;

        if let Some(off) = broker.server_minus_gmt_seconds() {
            self.clock.set_live_offset(off);
        }
    }

    fn load_closed_bars<B: Broker + ?Sized>(&mut self, broker: &B) -> bool {
        let need = self.signals.required_bars();

        if let Some(history) = broker.closed_history() {
            let got = history.len().min(need as usize);

            if got < need.min(300) as usize {
                return false;
            }

            return self.signals.load_history_prepared(
                history,
                broker.closed_features(),
                broker.closed_smooth(),
                &self.clock,
            );
        }

        if let Some(bars) = broker.closed_bars(need) {
            if bars.len() < need.min(300) as usize {
                log_debug(format_args!("only {} M1 bars", bars.len(),));

                return false;
            }

            return self.signals.load(bars, &self.clock);
        }

        let got = broker.copy_closed_bars(need, &mut self.bar_buf);

        if got < need.min(300) {
            log_debug(format_args!("only {} M1 bars", got));

            return false;
        }

        self.signals.load(&self.bar_buf, &self.clock)
    }

    pub fn on_deal<B: Broker + ?Sized>(&mut self, broker: &B, d: &Deal) {
        if d.magic != self.cfg.magic || d.symbol.as_str() != broker.symbol().name.as_str() {
            return;
        }

        self.journal.deal(d);

        if matches!(d.entry, DealEntry::Out | DealEntry::OutBy) {
            self.risk
                .record_close(d.profit + d.commission + d.swap, d.time);

            self.entry_bar = 0;
            self.entry_sl_dist = 0.0;
            self.entry_tp_dist = 0.0;
        }
    }

    pub fn process_deals<B: Broker + ?Sized>(&mut self, broker: &mut B) {
        while let Some(deal) = broker.pop_deal() {
            self.on_deal(broker, &deal);
        }
    }

    fn manage_open_position<B: Broker + ?Sized>(&mut self, broker: &mut B, bar_server: Time) {
        let Some(p) = self.exec.own_position(broker) else {
            self.entry_bar = 0;
            return;
        };

        if self.entry_bar == 0 {
            self.entry_bar = p.open_time - p.open_time.rem_euclid(MINUTE);
        }

        let eq = broker.equity();

        if self.risk.halted() || self.risk.daily_loss_hit(eq) {
            let reason = if self.risk.halted() {
                "halted"
            } else {
                "daily loss limit"
            };

            self.exec.close(broker, p.ticket, reason);
            return;
        }

        if bar_server - self.entry_bar >= i64::from(self.cfg.hold_minutes) * MINUTE {
            self.exec.close(
                broker,
                p.ticket,
                &format!("time exit {}m", self.cfg.hold_minutes),
            );

            return;
        }

        if self.friday_cutoff(self.clock.server_to_utc(bar_server)) {
            self.exec.close(broker, p.ticket, "friday cutoff");
            return;
        }

        if p.sl <= 0.0 || p.tp <= 0.0 {
            let mut sl = self.entry_sl_dist;
            let mut tp = self.entry_tp_dist;

            if (sl <= 0.0 || tp <= 0.0) && self.load_closed_bars(broker) {
                sl = self.cfg.stop_atr * self.signals.last_atr();
                tp = self.cfg.take_atr * self.signals.last_atr();
            }

            if sl <= 0.0 || tp <= 0.0 || !self.exec.ensure_stops(broker, &p, sl, tp) {
                self.exec
                    .close(broker, p.ticket, "unprotected position (no SL/TP)");
            }
        }
    }

    fn block(&mut self, info: &mut SignalInfo, why: &str) {
        info.blocked_by.clear();
        info.blocked_by.push_str(why);

        self.sig_blocked += 1;

        self.journal.signal(info, "blocked");
    }

    fn try_enter<B: Broker + ?Sized>(&mut self, broker: &mut B, bar_server: Time) {
        if !self.load_closed_bars(broker) {
            return;
        }

        let (direction, value) = self.signals.direction();

        let mut info = SignalInfo {
            direction,
            value,
            atr: self.signals.last_atr(),
            close: self.signals.last_close(),
            bar_time_utc: self.signals.last_utc(),
            bar_time_server: self.signals.last_server(),
            ..Default::default()
        };

        if info.direction == 0 {
            self.journal.signal(&info, "none");
            return;
        }

        self.sig_seen += 1;

        let entry_utc = self.clock.server_to_utc(bar_server);
        let hold = i64::from(self.cfg.hold_minutes) * MINUTE;

        let mut why = String::new();

        let blk = if self.cfg.max_bar_gap_minutes > 0
            && bar_server - info.bar_time_server > i64::from(self.cfg.max_bar_gap_minutes) * MINUTE
        {
            "stale data / gap"
        } else if !self.in_session(entry_utc) {
            "session"
        } else if self.friday_cutoff(entry_utc) || self.friday_cutoff(entry_utc + hold) {
            "friday"
        } else if self.news.blocked(
            if self.cfg.news_cover_hold {
                entry_utc
            } else {
                info.bar_time_utc
            },
            if self.cfg.news_cover_hold {
                entry_utc + hold
            } else {
                info.bar_time_utc
            },
            &self.clock,
            broker.server_time(),
            self.tester,
        ) {
            "news"
        } else if self.exec.spread_price(broker) > self.max_spread_price(broker) {
            "spread"
        } else if self.cfg.min_atr_cost_ratio > 0.0
            && info.atr < self.cfg.min_atr_cost_ratio * self.round_trip_cost(broker, info.close)
        {
            "atr below cost ratio"
        } else if self.exec.foreign_position_on_symbol(broker)
            && broker.margin_mode() != MarginMode::Hedging
        {
            "foreign position (netting)"
        } else if !self.risk.can_open(bar_server, broker.equity(), &mut why) {
            why.as_str()
        } else {
            ""
        };

        if !blk.is_empty() {
            self.block(&mut info, blk);
            return;
        }

        let Some(tick) = broker.tick() else {
            return;
        };

        let price = if info.direction > 0 {
            tick.ask
        } else {
            tick.bid
        };

        let minimum = self.exec.min_stop_distance(broker) + (tick.ask - tick.bid);

        let sl_dist = (self.cfg.stop_atr * info.atr).max(minimum);

        let tp_dist = (self.cfg.take_atr * info.atr).max(minimum);

        let mut note = String::new();

        let lots = self.risk.lots(
            broker,
            price,
            sl_dist,
            self.round_trip_cost(broker, price),
            info.direction > 0,
            &mut note,
        );

        if lots <= 0.0 {
            self.block(&mut info, &format!("size: {}", note));
            return;
        }

        let cmt = format!(
            "{} {}",
            self.cfg.comment,
            if info.direction > 0 { "L" } else { "S" },
        );

        let result = self
            .exec
            .open(broker, info.direction, lots, sl_dist, tp_dist, &cmt);

        self.process_deals(broker);

        let Some((fill, naked)) = result else {
            self.journal.signal(&info, "order failed");
            return;
        };

        self.entry_bar = bar_server;
        self.entry_sl_dist = sl_dist;
        self.entry_tp_dist = tp_dist;

        self.opened += 1;
        self.risk.record_open();

        if let Some(p) = self.exec.own_position(broker) {
            let ensured = self.exec.ensure_stops(broker, &p, sl_dist, tp_dist);

            self.process_deals(broker);

            if !ensured && (naked || p.sl <= 0.0 || p.tp <= 0.0) {
                self.exec.close(broker, p.ticket, "could not attach stops");

                self.process_deals(broker);
            }
        }

        self.journal.signal(
            &info,
            &format!("opened {:.2} lots @{:.2} {}", lots, fill, note,),
        );
    }

    fn process_new_bar<B: Broker + ?Sized>(&mut self, broker: &mut B) {
        if !self.initialized {
            return;
        }

        self.process_deals(broker);

        let bar = broker.current_bar_time();

        if bar == 0 || bar == self.last_bar {
            return;
        }

        self.last_bar = bar;

        self.refresh_live_offset(broker, bar);

        self.risk.on_new_bar(bar, broker.equity());

        self.manage_open_position(broker, bar);

        self.process_deals(broker);

        if self.exec.own_position(broker).is_none() {
            self.try_enter(broker, bar);
        }
    }

    pub fn on_tick<B: Broker + ?Sized>(&mut self, broker: &mut B) {
        self.process_new_bar(broker);
    }

    pub fn on_timer<B: Broker + ?Sized>(&mut self, broker: &mut B) {
        self.process_new_bar(broker);
    }

    pub fn panel<B: Broker + ?Sized>(&self, broker: &B) -> String {
        let spread = self.exec.spread_price(broker);

        format!(
            concat!(
                "XauScalp  {}\n",
                "TP {:.2} ATR | SL {:.2} ATR | hold {} min\n",
                "ATR(M1,{}): {:.3}  spread: {:.3}  ",
                "need ATR >= {:.3}\n",
                "opened {}  signals {}  blocked {}\n",
                "{}{}{}"
            ),
            self.signals.describe(),
            self.cfg.take_atr,
            self.cfg.stop_atr,
            self.cfg.hold_minutes,
            self.cfg.signal.atr_period,
            self.signals.last_atr(),
            if spread.is_finite() { spread } else { -1.0 },
            self.cfg.min_atr_cost_ratio * self.round_trip_cost(broker, self.signals.last_close()),
            self.opened,
            self.sig_seen,
            self.sig_blocked,
            self.clock.describe(broker.server_time()),
            if self.risk.halted() { "\nHALTED: " } else { "" },
            if self.risk.halted() {
                self.risk.halt_reason()
            } else {
                ""
            },
        )
    }

    pub fn smooth_keys(&self) -> (SmoothKey, Option<SmoothKey>, Option<SmoothKey>) {
        self.signals.smooth_keys()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::data::synthetic_bars;
    use crate::sim_broker::{SimBroker, SimConfig};

    #[test]
    fn gold_symbol_detection() {
        assert!(is_xau_symbol("XAUUSD"));
        assert!(is_xau_symbol("xauusd.m"));
        assert!(is_xau_symbol("GOLD"));
        assert!(!is_xau_symbol("EURUSD"));
    }

    #[test]
    fn end_to_end_synthetic() {
        let bars = synthetic_bars(15, 7, 2000.0);

        let mut broker = SimBroker::new(&bars, SimConfig::default());

        let cfg = Config {
            news_source: NewsSource::Off,
            log_trades: false,
            log_signals: false,
            min_atr_cost_ratio: 0.5,
            hold_minutes: 5,
            ..Default::default()
        };

        let max_hold = i64::from(cfg.hold_minutes + 1) * MINUTE;

        let mut ea = XauScalp::new(cfg, None);

        ea.init(&broker).unwrap();

        for i in 1..broker.size() {
            broker.begin_bar(i);

            ea.on_tick(&mut broker);

            for p in broker.positions() {
                assert!(p.sl > 0.0);
                assert!(p.tp > 0.0);

                assert!(broker.server_time() - p.open_time <= max_hold);
            }

            broker.end_bar(i);

            ea.process_deals(&mut broker);
        }

        broker.close_all("end");

        ea.process_deals(&mut broker);
        ea.deinit();

        assert!(ea.signals_seen() > 0);
        assert!(ea.opened() > 0);

        assert_eq!(broker.stats().trades, ea.opened(),);

        assert!(broker.positions().is_empty());
        assert!(broker.pop_deal().is_none());
    }
}

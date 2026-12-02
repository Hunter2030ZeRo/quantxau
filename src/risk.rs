use std::fmt::{self, Write as _};

use crate::broker::{Broker, SymbolSpec};
use crate::clock::{MINUTE, day_number, format_time};
use crate::log::{log_error, log_warn};
use crate::types::{Sizing, Time};

#[derive(Debug, Clone, Copy)]
pub struct RiskConfig {
    pub sizing: Sizing,
    pub risk_percent: f64,
    pub leverage: f64,
    pub fixed_lots: f64,
    pub max_leverage: f64,
    pub max_lots: f64,
    pub allow_min_lot_override: bool,
    pub min_lot_max_risk_percent: f64,
    pub margin_use_limit: f64,
    pub daily_loss_percent: f64,
    pub daily_profit_lock_percent: f64,
    pub max_trades_per_day: i32,
    pub max_consecutive_losses: i32,
    pub pause_minutes_after_losses: i32,
    pub equity_floor: f64,
    pub max_drawdown_percent: f64,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            sizing: Sizing::RiskPercent,
            risk_percent: 1.0,
            leverage: 10.0,
            fixed_lots: 0.01,
            max_leverage: 400.0,
            max_lots: 5.0,
            allow_min_lot_override: true,
            min_lot_max_risk_percent: 3.0,
            margin_use_limit: 0.8,
            daily_loss_percent: 5.0,
            daily_profit_lock_percent: 0.0,
            max_trades_per_day: 30,
            max_consecutive_losses: 6,
            pause_minutes_after_losses: 60,
            equity_floor: 50.0,
            max_drawdown_percent: 50.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RiskManager {
    cfg: RiskConfig,
    day: i64,
    day_eq: f64,
    trades_today: i32,
    losses: i32,
    paused_until: Time,
    peak: f64,
    halted: bool,
    halt_reason: String,
}

impl Default for RiskManager {
    fn default() -> Self {
        Self {
            cfg: RiskConfig::default(),
            day: -1,
            day_eq: 0.0,
            trades_today: 0,
            losses: 0,
            paused_until: 0,
            peak: 0.0,
            halted: false,
            halt_reason: String::new(),
        }
    }
}

impl RiskManager {
    pub fn configure(&mut self, cfg: &RiskConfig, start_equity: f64) {
        self.cfg = *cfg;
        self.peak = start_equity;
        self.day = -1;
        self.day_eq = 0.0;
        self.trades_today = 0;
        self.losses = 0;
        self.paused_until = 0;
        self.halted = false;
        self.halt_reason.clear();
    }

    pub fn halted(&self) -> bool {
        self.halted
    }

    pub fn halt_reason(&self) -> &str {
        &self.halt_reason
    }

    pub fn consecutive_losses(&self) -> i32 {
        self.losses
    }

    pub fn paused_until(&self) -> Time {
        self.paused_until
    }

    pub fn record_open(&mut self) {
        self.trades_today += 1;
    }

    pub fn on_new_bar(&mut self, srv: Time, eq: f64) {
        let day = day_number(srv);

        if day != self.day {
            self.day = day;
            self.day_eq = eq;
            self.trades_today = 0;
        }

        if !eq.is_finite() {
            self.halt("equity is not a finite number");
            return;
        }

        if eq > self.peak {
            self.peak = eq;
        }

        let peak = self.peak;
        let max_dd = self.cfg.max_drawdown_percent;

        if !self.halted
            && self.cfg.max_drawdown_percent > 0.0
            && self.peak > 0.0
            && eq <= self.peak * (1.0 - self.cfg.max_drawdown_percent / 100.0)
        {
            self.halt(format_args!(
                "drawdown from peak {:.2} exceeds {:.1}%",
                peak, max_dd,
            ));
        }

        let eq_floor = self.cfg.equity_floor;

        if !self.halted && self.cfg.equity_floor > 0.0 && eq <= self.cfg.equity_floor {
            self.halt(format_args!(
                "equity {:.2} at or below floor {:.2}",
                eq, eq_floor,
            ));
        }
    }

    pub fn halt(&mut self, reason: impl fmt::Display) {
        if self.halted {
            return;
        }

        self.halted = true;
        self.halt_reason.clear();

        write!(&mut self.halt_reason, "{}", reason).expect("failed to format halt reason");

        log_error(format_args!("trading halted - {}", self.halt_reason));
    }

    pub fn daily_loss_hit(&self, eq: f64) -> bool {
        if self.cfg.daily_loss_percent <= 0.0 || self.day_eq <= 0.0 {
            return false;
        }

        eq <= self.day_eq * (1.0 - self.cfg.daily_loss_percent / 100.0)
    }

    pub fn daily_profit_locked(&self, eq: f64) -> bool {
        if self.cfg.daily_profit_lock_percent <= 0.0 || self.day_eq <= 0.0 {
            return false;
        }

        eq >= self.day_eq * (1.0 + self.cfg.daily_profit_lock_percent / 100.0)
    }

    pub fn can_open(&self, srv: Time, eq: f64, why: &mut String) -> bool {
        why.clear();

        if self.halted {
            why.push_str("halted: ");
            why.push_str(&self.halt_reason);
        } else if self.daily_loss_hit(eq) {
            why.push_str("daily loss limit");
        } else if self.daily_profit_locked(eq) {
            why.push_str("daily profit lock");
        } else if self.cfg.max_trades_per_day > 0
            && self.trades_today >= self.cfg.max_trades_per_day
        {
            why.push_str("max trades per day");
        } else if srv < self.paused_until {
            why.push_str("loss streak pause");
        }

        why.is_empty()
    }

    pub fn record_close(&mut self, net: f64, srv: Time) {
        if net < 0.0 {
            self.losses += 1;

            if self.cfg.max_consecutive_losses > 0 && self.losses >= self.cfg.max_consecutive_losses
            {
                self.paused_until = srv + i64::from(self.cfg.pause_minutes_after_losses) * MINUTE;

                log_warn(format_args!(
                    "{} losses in a row, pause until {}",
                    self.losses,
                    format_time(self.paused_until, false),
                ));

                self.losses = 0;
            }
        } else {
            self.losses = 0;
        }
    }

    pub fn loss_per_lot(&self, s: &SymbolSpec, dist: f64) -> f64 {
        let tv = if s.tick_value_loss > 0.0 {
            s.tick_value_loss
        } else {
            s.tick_value_profit
        };

        if s.tick_size <= 0.0 || tv <= 0.0 {
            let cs = if s.contract_size > 0.0 {
                s.contract_size
            } else {
                100.0
            };

            return dist * cs;
        }

        dist / s.tick_size * tv
    }

    pub fn round_down(s: &SymbolSpec, lots: f64) -> f64 {
        let step = if s.vol_step > 0.0 { s.vol_step } else { 0.01 };

        let steps = (lots / step + 1e-9).floor();
        let digits = ((-step.log10() - 1e-9).ceil() as i32).max(0);
        let scale = 10.0_f64.powf(f64::from(digits));

        (steps * step * scale).round() / scale
    }

    pub fn lots<B: Broker + ?Sized>(
        &self,
        broker: &B,
        price: f64,
        sl_dist: f64,
        cost_dist: f64,
        buy: bool,
        note: &mut String,
    ) -> f64 {
        let s = broker.symbol();
        let eq = broker.equity();

        let cs = if s.contract_size > 0.0 {
            s.contract_size
        } else {
            100.0
        };

        let notional = price * cs;

        note.clear();

        if !(eq > 0.0) || !(notional > 0.0) || !sl_dist.is_finite() || sl_dist <= 0.0 {
            note.push_str("no equity / bad input");
            return 0.0;
        }

        let risk_dist = sl_dist + cost_dist.max(0.0);
        let lpl = self.loss_per_lot(s, risk_dist);

        let mut lots = match self.cfg.sizing {
            Sizing::RiskPercent => {
                if lpl > 0.0 {
                    eq * self.cfg.risk_percent / 100.0 / lpl
                } else {
                    0.0
                }
            }
            Sizing::Leverage => eq * self.cfg.leverage / notional,
            Sizing::FixedLots => self.cfg.fixed_lots,
        };

        let lev_cap = eq * self.cfg.max_leverage / notional;

        if lots > lev_cap {
            lots = lev_cap;
            note.clear();
            note.push_str("capped by max leverage");
        }

        if self.cfg.max_lots > 0.0 && lots > self.cfg.max_lots {
            lots = self.cfg.max_lots;
            note.clear();
            note.push_str("capped by max lots");
        }

        let mut margin_cap = -1.0;

        if let Some(m1) = broker.calc_margin(if buy { 1 } else { -1 }, 1.0, price) {
            if m1 > 0.0 {
                margin_cap = broker.free_margin() * self.cfg.margin_use_limit / m1;

                if lots > margin_cap {
                    lots = margin_cap;
                    note.clear();
                    note.push_str("capped by free margin");
                }
            }
        }

        lots = Self::round_down(s, lots);

        if lots < s.vol_min {
            let min_lot_risk_pct = lpl * s.vol_min / eq * 100.0;

            let risk_ok = self.cfg.min_lot_max_risk_percent <= 0.0
                || min_lot_risk_pct <= self.cfg.min_lot_max_risk_percent;

            let margin_ok = margin_cap < 0.0 || margin_cap >= s.vol_min;

            if self.cfg.allow_min_lot_override && lev_cap >= s.vol_min && risk_ok && margin_ok {
                lots = s.vol_min;

                *note = format!("raised to minimum lot (risk {:.2}%)", min_lot_risk_pct,);
            } else {
                *note = if !risk_ok {
                    format!(
                        "below minimum lot (min lot would ask {:.2}%)",
                        min_lot_risk_pct,
                    )
                } else {
                    String::from("below minimum lot")
                };

                return 0.0;
            }
        }

        if s.vol_max > 0.0 && lots > s.vol_max {
            lots = Self::round_down(s, s.vol_max);
        }

        lots
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_lot_rounding() {
        let s = SymbolSpec::default();

        assert_eq!(RiskManager::round_down(&s, 0.30000000001), 0.3);
        assert_eq!(RiskManager::round_down(&s, 0.2999999), 0.29);
        assert_eq!(RiskManager::round_down(&s, 0.009), 0.0);
    }

    #[test]
    fn max_drawdown_halts_trading() {
        let cfg = RiskConfig::default();

        assert_eq!(cfg.max_drawdown_percent, 50.0);

        let mut risk = RiskManager::default();

        risk.configure(&cfg, 10000.0);

        risk.on_new_bar(0, 10000.0);
        assert!(!risk.halted());

        risk.on_new_bar(60, 5001.0);
        assert!(!risk.halted());

        risk.on_new_bar(120, 4999.0);
        assert!(risk.halted());

        let mut why = String::new();

        assert!(!risk.can_open(120, 4999.0, &mut why));

        // 평가금이 회복되어도 거래 중단 상태는 유지되어야 함
        risk.on_new_bar(180, 10000.0);
        assert!(risk.halted());
    }

    #[test]
    fn risk_consecutive_losses_pause() {
        use crate::clock::make_time;

        let cfg = RiskConfig {
            max_consecutive_losses: 3,
            pause_minutes_after_losses: 60,
            ..Default::default()
        };

        let mut rm = RiskManager::default();
        rm.configure(&cfg, 10000.0);

        let t = make_time(2024, 1, 2, 10, 0, 0);

        rm.on_new_bar(t, 10000.0);

        rm.record_close(-5.0, t);
        rm.record_close(-5.0, t);

        let mut why = String::new();

        assert!(rm.can_open(t, 10000.0, &mut why));

        rm.record_close(-5.0, t);

        assert_eq!(rm.paused_until(), t + 60 * MINUTE);

        assert!(!rm.can_open(t + 30 * MINUTE, 10000.0, &mut why,));

        assert_eq!(why, "loss streak pause");

        assert!(rm.can_open(t + 61 * MINUTE, 10000.0, &mut why,));

        rm.record_close(-5.0, t);
        rm.record_close(5.0, t);
        rm.record_close(-5.0, t);

        assert_eq!(rm.consecutive_losses(), 1);
    }
}

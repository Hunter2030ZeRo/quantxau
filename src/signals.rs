use crate::clock::{Clock, day_number, format_time, minute_of_day};
use crate::log::log_warn;
use crate::types::{Bar, Family, Mode, Time};

#[derive(Debug, Clone, Copy)]
pub struct SignalConfig {
    pub family: Family,
    pub mode: Mode,
    pub atr_period: i32,
    pub lookback: i32,
    pub threshold: f64,
    pub rsi_period: i32,
    pub rsi_low: f64,
    pub orb_start_minute_utc: i32,
    pub orb_range_minutes: i32,
    pub orb_window_minutes: i32,
    pub entry_hour_utc: i32,
}

impl Default for SignalConfig {
    fn default() -> Self {
        Self {
            family: Family::Rsi,
            mode: Mode::Fade,
            atr_period: 60,
            lookback: 7,
            threshold: 2.0,
            rsi_period: 7,
            rsi_low: 10.0,
            orb_start_minute_utc: 0,
            orb_range_minutes: 15,
            orb_window_minutes: 120,
            entry_hour_utc: 13,
        }
    }
}

#[derive(Debug, Default)]
pub struct SignalEngine {
    cfg: SignalConfig,

    high: Vec<f64>,
    low: Vec<f64>,
    close: Vec<f64>,
    volume: Vec<f64>,
    atr: f64,
    utc: Vec<Time>,

    last_open: f64,
    last_server: Time,
    last_utc: Time,

    n: usize,
}

impl SignalEngine {
    pub fn configure(&mut self, cfg: &SignalConfig) {
        self.cfg = *cfg;
        self.n = 0;
    }

    pub fn config(&self) -> &SignalConfig {
        &self.cfg
    }

    pub fn required_bars(&self) -> i32 {
        (self.cfg.atr_period * 20)
            .max(1600)
            .max(self.cfg.lookback * 20)
            .max(self.cfg.rsi_period * 40)
    }

    pub fn last_atr(&self) -> f64 {
        if self.n > 0 { self.atr } else { 0.0 }
    }

    pub fn last_close(&self) -> f64 {
        if self.n > 0 {
            self.close[self.n - 1]
        } else {
            0.0
        }
    }

    pub fn last_utc(&self) -> Time {
        if self.n > 0 { self.last_utc } else { 0 }
    }

    pub fn last_server(&self) -> Time {
        if self.n > 0 { self.last_server } else { 0 }
    }

    pub fn load(&mut self, bars: &[Bar], clock: &Clock) -> bool {
        self.n = 0;

        let count = bars.len();

        if count < 2 {
            return false;
        }

        let need_hl = matches!(
            self.cfg.family,
            Family::Breakout | Family::Orb | Family::Vwap
        );

        let need_volume = self.cfg.family == Family::Vwap;

        let need_utc = matches!(self.cfg.family, Family::Orb | Family::Vwap);

        self.close.resize(count, 0.0);

        if need_hl {
            self.high.resize(count, 0.0);
            self.low.resize(count, 0.0);
        } else {
            self.high.clear();
            self.low.clear();
        }

        if need_volume {
            self.volume.resize(count, 0.0);
        } else {
            self.volume.clear();
        }

        if need_utc {
            self.utc.resize(count, 0);
        } else {
            self.utc.clear();
        }

        let a = 2.0 / (f64::from(self.cfg.atr_period) + 1.0);
        let decay = 1.0 - a;

        let mut atr = 0.0;
        let mut prev = &bars[0];

        for (i, b) in bars.iter().enumerate() {
            if !b.open.is_finite()
                || !b.high.is_finite()
                || !b.low.is_finite()
                || !b.close.is_finite()
                || b.high < b.low
                || b.close <= 0.0
                || (i > 0 && b.time <= prev.time)
            {
                log_warn(format_args!(
                    "signal load: bad bar at {}, skipping this cycle",
                    format_time(b.time, false),
                ));

                return false;
            }

            self.close[i] = b.close;

            if need_hl {
                self.high[i] = b.high;
                self.low[i] = b.low;
            }

            if need_volume {
                self.volume[i] = b.tick_volume;
            }

            if need_utc {
                self.utc[i] = clock.server_to_utc(b.time);
            }

            let range = b.high - b.low;

            if i == 0 {
                atr = range;
            } else {
                let tr = range
                    .max((b.high - prev.close).abs())
                    .max((b.low - prev.close).abs());

                atr = a * tr + decay * atr;
            }

            prev = b;
        }

        let last = &bars[count - 1];

        self.last_open = last.open;
        self.last_server = last.time;

        self.last_utc = if need_utc {
            self.utc[count - 1]
        } else {
            clock.server_to_utc(last.time)
        };

        self.atr = atr;
        self.n = count;

        true
    }

    fn ema(&self, period: i32) -> f64 {
        let a = 2.0 / (f64::from(period) + 1.0);
        let mut value = self.close[0];

        for i in 1..self.n {
            value = a * self.close[i] + (1.0 - a) * value;
        }

        value
    }

    fn wilder_rsi(&self, period: i32) -> f64 {
        if period <= 0 {
            return 50.0;
        }

        let p = period as usize;

        if self.n <= p + 1 {
            return 50.0;
        }

        let mut gain = 0.0;
        let mut loss = 0.0;

        let pf = f64::from(period);

        for i in 1..self.n {
            let change = self.close[i] - self.close[i - 1];

            let up = if change > 0.0 { change } else { 0.0 };

            let down = if change < 0.0 { -change } else { 0.0 };

            if i <= p {
                gain += up / pf;
                loss += down / pf;
            } else {
                gain = (gain * (pf - 1.0) + up) / pf;
                loss = (loss * (pf - 1.0) + down) / pf;
            }
        }

        if loss == 0.0 {
            if gain == 0.0 { 50.0 } else { 100.0 }
        } else {
            100.0 - 100.0 / (1.0 + gain / loss)
        }
    }

    fn streak(&self) -> i32 {
        let mut count = 0;

        for i in 1..self.n {
            if self.close[i] > self.close[i - 1] {
                count = if count > 0 { count + 1 } else { 1 };
            } else if self.close[i] < self.close[i - 1] {
                count = if count < 0 { count - 1 } else { -1 };
            }
        }

        count
    }

    fn session_vwap(&self) -> f64 {
        let last = self.n - 1;
        let today = day_number(self.utc[last]);

        let mut pv = 0.0;
        let mut volume = 0.0;

        for i in (0..self.n).rev() {
            if day_number(self.utc[i]) != today {
                break;
            }

            let v = if self.volume[i] > 0.0 {
                self.volume[i]
            } else {
                1e-9
            };

            pv += (self.high[i] + self.low[i] + self.close[i]) / 3.0 * v;
        }

        if volume > 0.0 {
            pv / volume
        } else {
            self.close[last]
        }
    }

    fn opening_range(&self) -> i32 {
        let last = self.n - 1;
        let today = day_number(self.utc[last]);

        let mut first = last;

        while first > 0 && day_number(self.utc[first - 1]) == today {
            first -= 1;
        }

        let start = self.cfg.orb_start_minute_utc;
        let range_end = start + self.cfg.orb_range_minutes;
        let win_end = range_end + self.cfg.orb_window_minutes;

        let mut top = -1e18_f64;
        let mut bottom = 1e18_f64;
        let mut done = false;
        let mut result = 0;

        for i in first..=last {
            let m = minute_of_day(self.utc[i]);

            if m >= start && m < range_end {
                top = top.max(self.high[i]);
                bottom = bottom.min(self.low[i]);
            } else if m >= range_end && m < win_end && !done && top > -1e17 {
                let dir = if self.close[i] > top {
                    1
                } else if self.close[i] < bottom {
                    -1
                } else {
                    0
                };

                if dir != 0 {
                    done = true;

                    if i == last {
                        result = dir;
                    }
                }
            }
        }

        result
    }

    fn cross(&self, value: f64) -> i32 {
        if value > self.cfg.threshold {
            1
        } else if value < -self.cfg.threshold {
            -1
        } else {
            0
        }
    }

    fn raw_direction(&self) -> (i32, f64) {
        let last = self.n - 1;
        let atr = self.atr;
        let close = self.close[last];

        match self.cfg.family {
            Family::Breakout => {
                let n = self.cfg.lookback as usize;

                let Some(start) = last.checked_sub(n) else {
                    return (0, 0.0);
                };

                let mut top = self.high[start];
                let mut bottom = self.low[start];

                for k in start + 1..last {
                    top = top.max(self.high[k]);
                    bottom = bottom.min(self.low[k]);
                }

                if close > top {
                    (1, (close - top) / atr)
                } else if close < bottom {
                    (-1, (close - bottom) / atr)
                } else {
                    (0, 0.0)
                }
            }

            Family::ZScore => {
                let value = (close - self.ema(self.cfg.lookback)) / atr;

                (self.cross(value), value)
            }

            Family::Impulse => {
                let value = (close - self.last_open) / atr;

                (self.cross(value), value)
            }

            Family::Rsi => {
                let value = self.wilder_rsi(self.cfg.rsi_period);

                let dir = if value > 100.0 - self.cfg.rsi_low {
                    1
                } else if value < self.cfg.rsi_low {
                    -1
                } else {
                    0
                };

                (dir, value)
            }

            Family::Streak => {
                let streak = self.streak();

                let dir = if streak >= self.cfg.lookback {
                    1
                } else if streak <= -self.cfg.lookback {
                    -1
                } else {
                    0
                };

                (dir, f64::from(streak))
            }

            Family::Orb => {
                let dir = self.opening_range();

                (dir, f64::from(dir))
            }

            Family::Vwap => {
                let value = (close - self.session_vwap()) / atr;

                (self.cross(value), value)
            }

            Family::Momentum => {
                let n = self.cfg.lookback as usize;

                let Some(start) = last.checked_sub(n) else {
                    return (0, 0.0);
                };

                let value = (close - self.close[start]) / atr;

                (self.cross(value), value)
            }

            Family::Hour => {
                let m = minute_of_day(self.last_utc);
                let next_hour = (m / 60 + 1) % 24;

                let dir = if m % 60 == 59 && next_hour == self.cfg.entry_hour_utc {
                    1
                } else {
                    0
                };

                (dir, f64::from(m))
            }
        }
    }

    pub fn direction(&self) -> (i32, f64) {
        if self.n < 2 {
            return (0, 0.0);
        }

        let atr = self.atr;

        if !(atr > 0.0) || !atr.is_finite() {
            return (0, 0.0);
        }

        let (dir, value) = self.raw_direction();

        if !value.is_finite() {
            return (0, 0.0);
        }

        let dir = match self.cfg.mode {
            Mode::Follow => dir,
            Mode::Fade => -dir,
            Mode::ShortOnly => -dir.abs(),
        };

        (dir, value)
    }

    pub fn describe(&self) -> String {
        format!(
            "{}/{} lookback={} threshold={:.2} \
            rsi={}/{:.0} orb={}+{} hour={} atr={}",
            self.cfg.family.as_str(),
            self.cfg.mode.as_str(),
            self.cfg.lookback,
            self.cfg.threshold,
            self.cfg.rsi_period,
            self.cfg.rsi_low,
            self.cfg.orb_start_minute_utc,
            self.cfg.orb_range_minutes,
            self.cfg.entry_hour_utc,
            self.cfg.atr_period,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{HOUR, MINUTE, make_time};
    use crate::types::UtcMode;

    fn flat_bars(n: usize, start: Time) -> Vec<Bar> {
        (0..n)
            .map(|i| {
                let wobble = if i % 2 == 1 { 0.3 } else { -0.3 };

                Bar {
                    time: start + i as Time * MINUTE,
                    open: 2000.0,
                    close: 2000.0 + wobble,
                    high: 2000.6,
                    low: 1999.4,
                    tick_volume: 100.0,
                    spread_points: 20,
                }
            })
            .collect()
    }

    #[test]
    fn signals_use_chrnological_order_and_breakout_fires() {
        let mut clock = Clock::default();
        clock.configure(UtcMode::Fixed, 0.0, true);

        let mut bars = flat_bars(1700, make_time(2024, 5, 6, 0, 0, 0));

        let last = bars.last_mut().unwrap();

        last.open = 2000.0;
        last.high = 2005.0;
        last.low = 1999.9;
        last.close = 2004.5;

        let cfg = SignalConfig {
            family: Family::Breakout,
            mode: Mode::Follow,
            lookback: 20,
            ..Default::default()
        };

        let mut engine = SignalEngine::default();
        engine.configure(&cfg);

        assert!(engine.load(&bars, &clock));
        assert_eq!(engine.direction().0, 1);
        assert_eq!(engine.last_close(), 2004.5);
        assert_eq!(engine.last_server(), bars.last().unwrap().time);
    }

    #[test]
    fn rsi_fade_after_rally() {
        let mut clock = Clock::default();
        clock.configure(UtcMode::Fixed, 0.0, true);

        let mut bars = flat_bars(1700, make_time(2024, 5, 6, 0, 0, 0));
        let start = bars.len() - 12;

        for i in 0..12 {
            let b = &mut bars[start + i];

            b.open = 2000.0 + i as f64;
            b.close = 2001.0 + i as f64;
            b.low = b.open - 0.1;
            b.high = b.close + 0.1;
        }

        let mut engine = SignalEngine::default();

        assert!(engine.load(&bars, &clock));

        let (dir, value) = engine.direction();

        assert_eq!(dir, -1);
        assert!(value > 90.0);
    }

    #[test]
    fn hour_family_and_describe() {
        let mut clock = Clock::default();
        clock.configure(UtcMode::Fixed, 0.0, true);

        let start = make_time(2024, 5, 6, 0, 0, 0) - 1699 * MINUTE + 12 * HOUR + 59 * MINUTE;

        let bars = flat_bars(1700, start);

        assert_eq!(minute_of_day(bars.last().unwrap().time), 12 * 60 + 59);

        let cfg = SignalConfig {
            family: Family::Hour,
            mode: Mode::Follow,
            entry_hour_utc: 13,
            ..Default::default()
        };

        let mut engine = SignalEngine::default();
        engine.configure(&cfg);

        assert!(engine.load(&bars, &clock));
        assert_eq!(engine.direction().0, 1);
        assert!(engine.describe().starts_with("hour/follow"));
    }
}

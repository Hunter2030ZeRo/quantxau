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
    rsi_window: Option<RsiWindow>,
}

impl SignalEngine {
    pub fn configure(&mut self, cfg: &SignalConfig) {
        self.cfg = *cfg;
        self.n = 0;
        self.rsi_window = None;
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
            self.close.last().copied().unwrap_or(0.0)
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
        self.rsi_window = None;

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
        let volume = 0.0;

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
        if let Some(state) = &self.rsi_window {
            let value = state.value();

            let dir = if value > 100.0 - self.cfg.rsi_low {
                1
            } else if value < self.cfg.rsi_low {
                -1
            } else {
                0
            };

            return (dir, value);
        }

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

    pub(crate) fn load_rsi_history(&mut self, history: &[Bar], clock: &Clock) -> bool {
        let width = self.required_bars() as usize;
        let end = history.len();
        let start = end.saturating_sub(width);

        let window = &history[start..end];

        if self.cfg.family != Family::Rsi
            || self.cfg.rsi_period < 2
            || window.len() <= self.cfg.rsi_period as usize + 1
        {
            return self.load(window, clock);
        }

        let mut state = self
            .rsi_window
            .take()
            .filter(|s| s.width == width && s.end <= end && end - s.rebased_at < width);

        if let Some(s) = state.as_mut() {
            if !s.advance(history) {
                state = None;
            }
        }

        let Some(state) = state.or_else(|| RsiWindow::rebuild(history, width, &self.cfg)) else {
            return self.load(window, clock);
        };

        let last = &history[end - 1];

        self.last_open = last.open;
        self.last_server = last.time;
        self.last_utc = clock.server_to_utc(last.time);

        self.close.clear();
        self.close.push(last.close);

        self.atr = state.atr;
        self.n = end - start;

        self.rsi_window = Some(state);

        true
    }
}

#[derive(Debug)]
struct RsiWindow {
    start: usize,
    end: usize,
    width: usize,
    period: usize,
    rebased_at: usize,

    alpha: f64,
    beta: f64,
    atr_tail: f64,
    rsi_tail: f64,

    atr: f64,
    gain: f64,
    loss: f64,

    seed_gain: f64,
    seed_loss: f64,

    up_count: usize,
    down_count: usize,
}

impl RsiWindow {
    #[inline]
    fn range(b: &Bar) -> f64 {
        b.high - b.low
    }

    #[inline]
    fn true_range(prev: &Bar, b: &Bar) -> f64 {
        Self::range(b)
            .max((b.high - prev.close).abs())
            .max((b.low - prev.close).abs())
    }

    #[inline]
    fn changes(prev: &Bar, b: &Bar) -> (f64, f64) {
        let d = b.close - prev.close;

        (d.max(0.0), (-d).max(0.0))
    }

    #[inline]
    fn valid_bar(b: &Bar) -> bool {
        b.open.is_finite()
            && b.high.is_finite()
            && b.low.is_finite()
            && b.close.is_finite()
            && b.high >= b.low
            && b.close > 0.0
    }

    fn usable(&self) -> bool {
        self.atr.is_finite()
            && self.atr >= 0.0
            && self.gain.is_finite()
            && self.gain >= 0.0
            && self.loss.is_finite()
            && self.loss >= 0.0
            && self.seed_gain.is_finite()
            && self.seed_loss.is_finite()
    }

    fn rebuild(history: &[Bar], width: usize, cfg: &SignalConfig) -> Option<Self> {
        if cfg.rsi_period < 2 || cfg.atr_period < 2 {
            return None;
        }

        let period = cfg.rsi_period as usize;
        let end = history.len();
        let start = end.saturating_sub(width);

        if end - start <= period + 1 {
            return None;
        }

        let pf = f64::from(cfg.rsi_period);

        let alpha = 2.0 / (f64::from(cfg.atr_period) + 1.0);
        let beta = 1.0 - alpha;

        let first = &history[start];

        if !Self::valid_bar(first) {
            return None;
        }

        let mut state = Self {
            start,
            end,
            width,
            period,
            rebased_at: end,

            alpha,
            beta,
            atr_tail: beta.powi((width - 1) as i32),

            rsi_tail: ((pf - 1.0) / pf).powi((width - 1 - period) as i32),

            atr: Self::range(first),
            gain: 0.0,
            loss: 0.0,

            seed_gain: 0.0,
            seed_loss: 0.0,

            up_count: 0,
            down_count: 0,
        };

        for i in start + 1..end {
            let prev = &history[i - 1];
            let b = &history[i];

            if !Self::valid_bar(b) || b.time <= prev.time {
                return None;
            }

            let tr = Self::true_range(prev, b);

            state.atr = alpha * tr + beta * state.atr;

            let (up, down) = Self::changes(prev, b);

            state.up_count += usize::from(up > 0.0);
            state.down_count += usize::from(down > 0.0);

            if i <= start + period {
                state.gain += up / pf;
                state.loss += down / pf;

                state.seed_gain = state.gain;
                state.seed_loss = state.loss;
            } else {
                state.gain = (state.gain * (pf - 1.0) + up) / pf;
                state.loss = (state.loss * (pf - 1.0) + down) / pf;
            }
        }

        state.usable().then_some(state)
    }

    fn advance(&mut self, history: &[Bar]) -> bool {
        let pf = self.period as f64;

        while self.end < history.len() {
            let i = self.end;

            let prev = &history[i - 1];
            let b = &history[i];

            if !Self::valid_bar(b) || b.time <= prev.time {
                return false;
            }

            let tr = Self::true_range(prev, b);
            let (up, down) = Self::changes(prev, b);

            self.atr = self.alpha * tr + self.beta * self.atr;
            self.gain = (self.gain * (pf - 1.0) + up) / pf;
            self.loss = (self.loss * (pf - 1.0) + down) / pf;

            self.up_count += usize::from(up > 0.0);
            self.down_count += usize::from(down > 0.0);

            // Shift the window when it is full
            if self.end - self.start == self.width {
                let s = self.start;

                let old = &history[s];
                let next = &history[s + 1];

                // Correct the ATR init
                self.atr += self.atr_tail
                    * (Self::range(next)
                        - self.beta * Self::range(old)
                        - self.alpha * Self::true_range(old, next));

                let (old_up, old_down) = Self::changes(old, next);

                // Correct the RSI init
                self.gain += self.rsi_tail * ((self.seed_gain - old_up) / pf);
                self.loss += self.rsi_tail * ((self.seed_loss - old_down) / pf);

                // Update the rolling RSI seed
                let (new_up, new_down) =
                    Self::changes(&history[s + self.period], &history[s + self.period + 1]);

                self.seed_gain += (new_up - old_up) / pf;
                self.seed_loss += (new_down - old_down) / pf;

                self.up_count -= usize::from(old_up > 0.0);
                self.down_count -= usize::from(old_down > 0.0);

                self.start += 1;
            }

            if self.up_count == 0 {
                self.gain = 0.0;
            }

            if self.down_count == 0 {
                self.loss = 0.0;
            }

            self.end += 1;

            if !self.usable() {
                return false;
            }
        }

        true
    }

    fn value(&self) -> f64 {
        if self.loss == 0.0 {
            if self.gain == 0.0 { 50.0 } else { 100.0 }
        } else {
            100.0 - 100.0 / (1.0 + self.gain / self.loss)
        }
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

    #[test]
    fn incremental_rsi_matches_reference() {
        use crate::data::synthetic_bars;

        let bars = synthetic_bars(4, 42, 2000.0);

        let clock = Clock::default();

        let cfg = SignalConfig {
            family: Family::Rsi,
            ..Default::default()
        };

        let mut reference = SignalEngine::default();
        let mut incremental = SignalEngine::default();

        reference.configure(&cfg);
        incremental.configure(&cfg);

        let width = reference.required_bars() as usize;

        // Skipping bars also tests catch-up behavior.
        for end in (300..=bars.len()).step_by(3) {
            let history = &bars[..end];
            let start = end.saturating_sub(width);

            assert!(reference.load(&bars[start..end], &clock,));

            assert!(incremental.load_rsi_history(history, &clock,));

            let (ref_dir, ref_value) = reference.direction();
            let (inc_dir, inc_value) = incremental.direction();

            assert_eq!(ref_dir, inc_dir, "direction mismatch at {}", end);

            assert!(
                (ref_value - inc_value).abs() < 1e-8,
                "RSI mismatch at {}: {} != {}",
                end,
                ref_value,
                inc_value
            );

            assert!(
                (reference.last_atr() - incremental.last_atr()).abs() < 1e-9,
                "ATR mismatch at {}",
                end
            );

            assert_eq!(reference.last_close(), incremental.last_close(),);

            assert_eq!(reference.last_utc(), incremental.last_utc(),);
        }
    }
}

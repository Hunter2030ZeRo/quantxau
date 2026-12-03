use std::collections::VecDeque;

use crate::clock::{Clock, day_number, format_time, minute_of_day};
use crate::log::log_warn;
use crate::market_features::BarFeatures;
use crate::smooth_bank::{SmoothKey, SmoothKind, SmoothValues};
use crate::types::{Bar, Family, Mode, Time};

#[derive(Debug)]
enum SessionAccumulator {
    Vwap {
        pv: f64,
        volume: f64,
    },
    Orb {
        top: f64,
        bottom: f64,
        done: bool,
        direction: i32,
    },
}

impl SessionAccumulator {
    fn new(family: Family) -> Option<Self> {
        match family {
            Family::Vwap => Some(Self::Vwap {
                pv: 0.0,
                volume: 0.0,
            }),

            Family::Orb => Some(Self::Orb {
                top: -1e18,
                bottom: 1e18,
                done: false,
                direction: 0,
            }),

            _ => None,
        }
    }

    #[inline]
    fn vwap_term(b: &Bar) -> (f64, f64) {
        let v = if b.tick_volume > 0.0 {
            b.tick_volume
        } else {
            1e-9
        };

        let pv = (b.high + b.low + b.close) / 3.0 * v;

        (pv, v)
    }

    #[inline]
    fn push(&mut self, b: &Bar, utc: Time, cfg: &SignalConfig) {
        match self {
            Self::Vwap { pv, volume } => {
                let (p, v) = Self::vwap_term(b);

                *pv += p;
                *volume += v;
            }

            Self::Orb {
                top,
                bottom,
                done,
                direction,
            } => {
                *direction = 0;

                let m = minute_of_day(utc);

                let start = cfg.orb_start_minute_utc;
                let range_end = start + cfg.orb_range_minutes;
                let win_end = range_end + cfg.orb_window_minutes;

                if m >= start && m < range_end {
                    *top = (*top).max(b.high);
                    *bottom = (*bottom).min(b.low);
                } else if m >= range_end && m < win_end && !*done && *top > -1e17 {
                    let dir = if b.close > *top {
                        1
                    } else if b.close < *bottom {
                        -1
                    } else {
                        0
                    };

                    if dir != 0 {
                        *done = true;
                        *direction = dir;
                    }
                }
            }
        }
    }

    fn remove_vwap(&mut self, b: &Bar) {
        if let Self::Vwap { pv, volume } = self {
            let (p, v) = Self::vwap_term(b);

            *pv -= p;
            *volume -= v;
        }
    }

    fn usable(&self) -> bool {
        match self {
            Self::Vwap { pv, volume } => pv.is_finite() && volume.is_finite() && *volume > 0.0,

            Self::Orb { .. } => true,
        }
    }
}

#[derive(Debug, Default)]
struct BreakoutWindow {
    lookback: usize,
    end: usize,

    highs: VecDeque<usize>,
    lows: VecDeque<usize>,
}

impl BreakoutWindow {
    fn clear(&mut self) {
        self.lookback = 0;
        self.end = 0;

        self.highs.clear();
        self.lows.clear();
    }

    fn update(&mut self, history: &[Bar], lookback: usize) -> Option<(f64, f64)> {
        if lookback == 0 {
            return None;
        }

        // Exclude the latest closed bar
        let end = history.len().checked_sub(1)?;
        let start = end.checked_sub(lookback)?;

        if self.lookback != lookback || self.end > end {
            self.clear();
            self.lookback = lookback;
        }

        // Remove expired candidates
        while let Some(&i) = self.highs.front() {
            if i >= start {
                break;
            }

            self.highs.pop_front();
        }

        while let Some(&i) = self.lows.front() {
            if i >= start {
                break;
            }

            self.lows.pop_front();
        }

        // Process only newly available bars
        for i in self.end.max(start)..end {
            let b = &history[i];

            while let Some(&j) = self.highs.back() {
                if history[j].high > b.high {
                    break;
                }

                self.highs.pop_back();
            }

            self.highs.push_back(i);

            while let Some(&j) = self.lows.back() {
                if history[j].low < b.low {
                    break;
                }

                self.lows.pop_back();
            }

            self.lows.push_back(i);
        }

        self.end = end;

        let top = history[*self.highs.front()?].high;
        let bottom = history[*self.lows.front()?].low;

        Some((top, bottom))
    }
}

#[derive(Debug, Default)]
struct StreakWindow {
    width: usize,

    start: usize,
    end: usize,

    direction: i32,
    count: usize,
}

impl StreakWindow {
    fn clear(&mut self) {
        *self = Self::default();
    }

    #[inline]
    fn step(prev: &Bar, curr: &Bar) -> i32 {
        if curr.close > prev.close {
            1
        } else if curr.close < prev.close {
            -1
        } else {
            0
        }
    }

    fn update(&mut self, history: &[Bar], width: usize) -> i32 {
        let end = history.len();

        if end < 2 || width < 2 {
            self.clear();
            return 0;
        }

        let floor = end.saturating_sub(width);
        let first = floor + 1;

        // Reset on a changed window or discontinuous history.
        if self.width != width || self.end > end || self.end <= first {
            self.clear();

            self.width = width;
            self.start = first;
            self.end = first;
        }

        // Process newly available price changes.
        for i in self.end..end {
            let dir = Self::step(&history[i - 1], &history[i]);

            if dir == 0 {
                continue;
            }

            if dir != self.direction {
                self.direction = dir;
                self.count = 1;
                self.start = i;
            } else {
                self.count += 1;
            }
        }

        // Remove expired changes from the current streak.
        if self.start < first {
            if self.count != 0 {
                for i in self.start..first {
                    if Self::step(&history[i - 1], &history[i]) != 0 {
                        self.count -= 1;
                    }
                }
            }

            self.start = first;
        }

        if self.count == 0 {
            self.direction = 0;
            self.start = end;
        }

        self.end = end;

        self.direction * self.count as i32
    }
}

#[derive(Debug)]
struct SessionWindow {
    family: Family,
    width: usize,

    start: usize,
    end: usize,
    rebased_at: usize,

    day: Time,
    mapping: Option<i32>,

    acc: SessionAccumulator,
}

impl SessionWindow {
    fn rebuild(history: &[Bar], width: usize, cfg: &SignalConfig, clock: &Clock) -> Option<Self> {
        if history.is_empty() || width == 0 {
            return None;
        }

        let end = history.len();
        let floor = end.saturating_sub(width);

        let day = day_number(clock.server_to_utc(history[end - 1].time));

        let mut start = end - 1;

        while start > floor && day_number(clock.server_to_utc(history[start - 1].time)) == day {
            start -= 1;
        }

        let mut acc = SessionAccumulator::new(cfg.family)?;

        match cfg.family {
            Family::Vwap => {
                for b in history[start..end].iter().rev() {
                    // VWAP does not use the UTC argument.
                    acc.push(b, 0, cfg);
                }
            }

            Family::Orb => {
                for b in &history[start..end] {
                    acc.push(b, clock.server_to_utc(b.time), cfg);
                }
            }

            _ => return None,
        }

        if !acc.usable() {
            return None;
        }

        Some(Self {
            family: cfg.family,
            width,

            start,
            end,
            rebased_at: end,

            day,
            mapping: clock.server_offset_key(),

            acc,
        })
    }

    fn advance(
        &mut self,
        history: &[Bar],
        floor: usize,
        cfg: &SignalConfig,
        clock: &Clock,
    ) -> bool {
        for i in self.end..history.len() {
            let b = &history[i];

            let utc = clock.server_to_utc(b.time);
            let day = day_number(utc);

            if day != self.day {
                let Some(acc) = SessionAccumulator::new(self.family) else {
                    return false;
                };

                self.day = day;
                self.start = i;
                self.rebased_at = i + 1;
                self.acc = acc;
            }

            self.acc.push(b, utc, cfg);
        }

        self.end = history.len();

        if self.start < floor {
            if self.family == Family::Orb {
                // Expiration may change the opening range
                // and the first breakout.
                return false;
            }

            for b in &history[self.start..floor] {
                self.acc.remove_vwap(b);
            }

            self.start = floor;
        }

        self.acc.usable()
    }

    fn update(
        old: Option<Self>,
        history: &[Bar],
        width: usize,
        cfg: &SignalConfig,
        clock: &Clock,
    ) -> Option<Self> {
        let end = history.len();
        let floor = end.saturating_sub(width);

        if let Some(mut state) = old {
            if width > 0
                && state.width == width
                && state.family == cfg.family
                && state.mapping == clock.server_offset_key()
                && state.end > floor
                && state.end <= end
                && (cfg.family != Family::Vwap || end - state.rebased_at < width)
                && state.advance(history, floor, cfg, clock)
            {
                return Some(state);
            }
        }

        Self::rebuild(history, width, cfg, clock)
    }
}

#[derive(Debug)]
struct SmoothWindow<const ATR: bool> {
    start: usize,
    end: usize,
    width: usize,
    period: i32,
    rebased_at: usize,

    alpha: f64,
    beta: f64,
    tail: f64,

    value: f64,
}

type AtrWindow = SmoothWindow<true>;
type EmaWindow = SmoothWindow<false>;

impl<const ATR: bool> SmoothWindow<ATR> {
    #[inline]
    fn seed(b: &Bar) -> f64 {
        if ATR { b.high - b.low } else { b.close }
    }

    #[inline]
    fn sample(prev: &Bar, b: &Bar) -> f64 {
        if ATR {
            (b.high - b.low)
                .max((b.high - prev.close).abs())
                .max((b.low - prev.close).abs())
        } else {
            b.close
        }
    }

    #[inline]
    fn valid_bar(b: &Bar) -> bool {
        b.open.is_finite()
            && b.high.is_finite()
            && b.low.is_finite()
            && b.close.is_finite()
            && b.high >= b.low
            && b.close >= 0.0
    }

    #[inline]
    fn history_sample(history: &[Bar], features: Option<&[BarFeatures]>, i: usize) -> f64 {
        if ATR {
            if let Some(features) = features {
                return features[i].true_range;
            }
        }

        Self::sample(&history[i - 1], &history[i])
    }

    fn rebuild(
        history: &[Bar],
        width: usize,
        period: i32,
        features: Option<&[BarFeatures]>,
    ) -> Option<Self> {
        if period <= 0 || width < 2 {
            return None;
        }

        let end = history.len();
        let start = end.saturating_sub(width);

        if end - start < 2 {
            return None;
        }

        let first = &history[start];

        if !Self::valid_bar(first) {
            return None;
        }

        let alpha = 2.0 / (f64::from(period) + 1.0);
        let beta = 1.0 - alpha;

        let mut value = Self::seed(first);

        for i in start + 1..end {
            let prev = &history[i - 1];
            let b = &history[i];

            if !Self::valid_bar(b) || b.time <= prev.time {
                return None;
            }

            value = alpha * Self::history_sample(history, features, i) + beta * value;
        }

        if !value.is_finite() || value < 0.0 {
            return None;
        }

        Some(Self {
            start,
            end,
            width,
            period,
            rebased_at: end,

            alpha,
            beta,
            tail: beta.powi((width - 1) as i32),

            value,
        })
    }

    fn advance(&mut self, history: &[Bar], features: Option<&[BarFeatures]>) -> bool {
        while self.end < history.len() {
            let i = self.end;

            let prev = &history[i - 1];
            let b = &history[i];

            if !Self::valid_bar(b) || b.time <= prev.time {
                return false;
            }

            self.value =
                self.alpha * Self::history_sample(history, features, i) + self.beta * self.value;

            if self.end - self.start == self.width {
                let old = &history[self.start];
                let next = &history[self.start + 1];

                self.value += self.tail
                    * (Self::seed(next)
                        - self.beta * Self::seed(old)
                        - self.alpha * Self::history_sample(history, features, self.start + 1));
                self.start += 1;
            }

            self.end += 1;

            if !self.value.is_finite() || self.value < 0.0 {
                return false;
            }
        }

        true
    }

    fn update(
        old: Option<Self>,
        history: &[Bar],
        width: usize,
        period: i32,
        features: Option<&[BarFeatures]>,
    ) -> Option<Self> {
        if let Some(mut state) = old {
            if state.width == width
                && state.period == period
                && state.end <= history.len()
                && history.len() - state.rebased_at < width
                && state.advance(history, features)
            {
                return Some(state);
            }
        }

        Self::rebuild(history, width, period, features)
    }
}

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

impl SignalConfig {
    pub fn required_bars(&self) -> i32 {
        1600_i32
            .max(self.atr_period * 20)
            .max(self.lookback * 20)
            .max(self.rsi_period * 40)
    }

    pub fn smooth_keys(&self) -> (SmoothKey, Option<SmoothKey>, Option<SmoothKey>) {
        let width = self.required_bars() as usize;

        let atr = SmoothKey {
            kind: SmoothKind::Atr,
            width,
            period: self.atr_period,
        };

        let ema = if self.family == Family::ZScore {
            Some(SmoothKey {
                kind: SmoothKind::Ema,
                width,
                period: self.lookback,
            })
        } else {
            None
        };

        let rsi = if self.family == Family::Rsi {
            Some(SmoothKey {
                kind: SmoothKind::Rsi,
                width,
                period: self.rsi_period,
            })
        } else {
            None
        };

        (atr, ema, rsi)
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
    atr_window: Option<AtrWindow>,
    ema_window: Option<EmaWindow>,
    rsi_window: Option<RsiWindow>,
    session_window: Option<SessionWindow>,
    breakout_window: BreakoutWindow,
    streak_window: StreakWindow,

    cached_raw: Option<(i32, f64)>,
}

impl SignalEngine {
    pub fn configure(&mut self, cfg: &SignalConfig) {
        self.cfg = *cfg;
        self.n = 0;

        self.atr_window = None;
        self.ema_window = None;
        self.rsi_window = None;
        self.session_window = None;
        self.breakout_window.clear();
        self.streak_window.clear();

        self.cached_raw = None;
    }

    pub fn config(&self) -> &SignalConfig {
        &self.cfg
    }

    pub fn required_bars(&self) -> i32 {
        self.cfg.required_bars()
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

        self.atr_window = None;
        self.ema_window = None;
        self.rsi_window = None;
        self.session_window = None;

        self.cached_raw = None;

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

            volume += v;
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
        if let Some(raw) = self.cached_raw {
            return raw;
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

    pub(crate) fn load_history_with_features(
        &mut self,
        history: &[Bar],
        features: Option<&[BarFeatures]>,
        clock: &Clock,
    ) -> bool {
        self.load_history_prepared(history, features, SmoothValues::default(), clock)
    }

    pub(crate) fn load_history_prepared(
        &mut self,
        history: &[Bar],
        features: Option<&[BarFeatures]>,
        smooth: SmoothValues,
        clock: &Clock,
    ) -> bool {
        let features = features.filter(|f| f.len() == history.len());

        let width = self.required_bars() as usize;
        let end = history.len();
        let start = end.saturating_sub(width);

        let window = &history[start..end];

        self.n = 0;
        self.cached_raw = None;

        if window.len() < 2 {
            return self.load(window, clock);
        }

        let (atr_key, ema_key, rsi_key) = self.smooth_keys();

        let a = if let Some((_, value)) = smooth
            .atr
            .filter(|(k, v)| *k == atr_key && v.is_finite() && *v >= 0.0)
        {
            self.atr_window = None;
            value
        } else {
            let Some(atr) = AtrWindow::update(
                self.atr_window.take(),
                history,
                width,
                self.cfg.atr_period,
                features,
            ) else {
                return self.load(window, clock);
            };

            let value = atr.value;

            self.atr_window = Some(atr);

            value
        };
        let last = &window[window.len() - 1];
        let last_utc = clock.server_to_utc(last.time);

        let raw = if a <= 0.0 {
            (0, 0.0)
        } else {
            match self.cfg.family {
                Family::Rsi => {
                    if self.cfg.rsi_period < 2 || window.len() <= self.cfg.rsi_period as usize + 1 {
                        return self.load(window, clock);
                    }

                    let value = if let Some((_, value)) = smooth.rsi.filter(|(k, v)| {
                        Some(*k) == rsi_key && v.is_finite() && (0.0..=100.0).contains(v)
                    }) {
                        self.rsi_window = None;

                        value
                    } else {
                        let mut state = self.rsi_window.take().filter(|s| {
                            s.width == width && s.end <= end && end - s.rebased_at < width
                        });

                        if let Some(s) = state.as_mut() {
                            if !s.advance(history, features) {
                                state = None;
                            }
                        }

                        let Some(state) = state
                            .or_else(|| RsiWindow::rebuild(history, width, &self.cfg, features))
                        else {
                            return self.load(window, clock);
                        };

                        let value = state.value();

                        self.rsi_window = Some(state);

                        value
                    };

                    let dir = if value > 100.0 - self.cfg.rsi_low {
                        1
                    } else if value < self.cfg.rsi_low {
                        -1
                    } else {
                        0
                    };

                    (dir, value)
                }

                Family::ZScore => {
                    let key = ema_key.expect("ZScore requires EMA");

                    let ema_value = if let Some((_, value)) = smooth
                        .ema
                        .filter(|(k, v)| *k == key && v.is_finite() && *v >= 0.0)
                    {
                        self.ema_window = None;
                        value
                    } else {
                        let Some(ema) = EmaWindow::update(
                            self.ema_window.take(),
                            history,
                            width,
                            self.cfg.lookback,
                            features,
                        ) else {
                            return self.load(window, clock);
                        };

                        let value = ema.value;

                        self.ema_window = Some(ema);

                        value
                    };

                    let value = (last.close - ema_value) / a;

                    (self.cross(value), value)
                }

                Family::Impulse => {
                    let value = (last.close - last.open) / a;

                    (self.cross(value), value)
                }

                Family::Momentum => {
                    let n = self.cfg.lookback as usize;
                    let i = window.len() - 1;

                    if let Some(j) = i.checked_sub(n) {
                        let value = (last.close - window[j].close) / a;

                        (self.cross(value), value)
                    } else {
                        (0, 0.0)
                    }
                }

                Family::Hour => {
                    let m = minute_of_day(last_utc);
                    let next_hour = (m / 60 + 1) % 24;

                    let dir = if m % 60 == 59 && next_hour == self.cfg.entry_hour_utc {
                        1
                    } else {
                        0
                    };

                    (dir, f64::from(m))
                }

                Family::Breakout => {
                    let n = self.cfg.lookback as usize;

                    if n == 0 || n >= window.len() {
                        (0, 0.0)
                    } else if let Some((top, bottom)) = self.breakout_window.update(history, n) {
                        if last.close > top {
                            (1, (last.close - top) / a)
                        } else if last.close < bottom {
                            (-1, (last.close - bottom) / a)
                        } else {
                            (0, 0.0)
                        }
                    } else {
                        (0, 0.0)
                    }
                }

                Family::Streak => {
                    let streak = self.streak_window.update(history, width);

                    let dir = if streak >= self.cfg.lookback {
                        1
                    } else if streak <= -self.cfg.lookback {
                        -1
                    } else {
                        0
                    };

                    (dir, f64::from(streak))
                }

                Family::Orb | Family::Vwap => {
                    let Some(state) = SessionWindow::update(
                        self.session_window.take(),
                        history,
                        width,
                        &self.cfg,
                        clock,
                    ) else {
                        return self.load(window, clock);
                    };

                    let raw = match &state.acc {
                        SessionAccumulator::Vwap { pv, volume } => {
                            let vwap = *pv / *volume;
                            let value = (last.close - vwap) / a;

                            (self.cross(value), value)
                        }

                        SessionAccumulator::Orb { direction, .. } => {
                            (*direction, f64::from(*direction))
                        }
                    };

                    self.session_window = Some(state);

                    raw
                }
            }
        };

        self.last_open = last.open;
        self.last_server = last.time;
        self.last_utc = last_utc;

        self.close.clear();
        self.close.push(last.close);

        self.atr = a;
        self.n = window.len();

        self.cached_raw = Some(raw);

        true
    }

    pub(crate) fn load_history(&mut self, history: &[Bar], clock: &Clock) -> bool {
        self.load_history_with_features(history, None, clock)
    }

    fn history_streak(bars: &[Bar]) -> i32 {
        let mut sign = 0;
        let mut count = 0;

        for pair in bars.windows(2).rev() {
            let prev = pair[0].close;
            let curr = pair[1].close;

            let dir = if curr > prev {
                1
            } else if curr < prev {
                -1
            } else {
                continue;
            };

            if sign != 0 && sign != dir {
                break;
            }

            sign = dir;
            count += dir;
        }

        count
    }

    pub(crate) fn smooth_keys(&self) -> (SmoothKey, Option<SmoothKey>, Option<SmoothKey>) {
        self.cfg.smooth_keys()
    }
}

#[derive(Debug)]
struct RsiWindow {
    start: usize,
    end: usize,
    width: usize,
    period: usize,
    rebased_at: usize,
    rsi_tail: f64,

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

    #[inline]
    fn history_delta(history: &[Bar], features: Option<&[BarFeatures]>, i: usize) -> f64 {
        if let Some(features) = features {
            features[i].close_delta
        } else {
            history[i].close - history[i - 1].close
        }
    }

    fn usable(&self) -> bool {
        self.gain.is_finite()
            && self.gain >= 0.0
            && self.loss.is_finite()
            && self.loss >= 0.0
            && self.seed_gain.is_finite()
            && self.seed_gain >= 0.0
            && self.seed_loss.is_finite()
            && self.seed_loss >= 0.0
    }

    fn rebuild(
        history: &[Bar],
        width: usize,
        cfg: &SignalConfig,
        features: Option<&[BarFeatures]>,
    ) -> Option<Self> {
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

            rsi_tail: ((pf - 1.0) / pf).powi((width - 1 - period) as i32),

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

            let delta = Self::history_delta(history, features, i);

            let up = delta.max(0.0);
            let down = (-delta).max(0.0);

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

    fn advance(&mut self, history: &[Bar], features: Option<&[BarFeatures]>) -> bool {
        let pf = self.period as f64;

        while self.end < history.len() {
            let i = self.end;

            let prev = &history[i - 1];
            let b = &history[i];

            if !Self::valid_bar(b) || b.time <= prev.time {
                return false;
            }
            let delta = Self::history_delta(history, features, i);

            let up = delta.max(0.0);
            let down = (-delta).max(0.0);

            self.gain = (self.gain * (pf - 1.0) + up) / pf;
            self.loss = (self.loss * (pf - 1.0) + down) / pf;

            self.up_count += usize::from(up > 0.0);
            self.down_count += usize::from(down > 0.0);

            // Shift the window when it is full
            if self.end - self.start == self.width {
                let old_delta = Self::history_delta(history, features, self.start + 1);
                let new_delta =
                    Self::history_delta(history, features, self.start + self.period + 1);

                let old_up = old_delta.max(0.0);
                let old_down = (-old_delta).max(0.0);

                let new_up = new_delta.max(0.0);
                let new_down = (-new_delta).max(0.0);

                // Correct the RSI init
                self.gain += self.rsi_tail * ((self.seed_gain - old_up) / pf);
                self.loss += self.rsi_tail * ((self.seed_loss - old_down) / pf);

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
        rsi_from_averages(self.gain, self.loss)
    }
}

pub(crate) fn rsi_from_averages(gain: f64, loss: f64) -> f64 {
    if loss <= 0.0 {
        if gain == 0.0 { 50.0 } else { 100.0 }
    } else {
        100.0 - 100.0 / (1.0 + gain / loss)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{HOUR, MINUTE, make_time};
    use crate::market_features::MarketFeatures;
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

            assert!(incremental.load_history(history, &clock,));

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

    #[test]
    fn history_matches_reference() {
        use crate::data::synthetic_bars;

        let bars = synthetic_bars(4, 42, 2000.0);
        let clock = Clock::default();

        let families = [
            Family::Breakout,
            Family::ZScore,
            Family::Impulse,
            Family::Rsi,
            Family::Streak,
            Family::Orb,
            Family::Vwap,
            Family::Momentum,
            Family::Hour,
        ];

        for family in families {
            let cfg = SignalConfig {
                family,
                ..Default::default()
            };

            let mut reference = SignalEngine::default();
            let mut optimized = SignalEngine::default();

            reference.configure(&cfg);
            optimized.configure(&cfg);

            let width = reference.required_bars() as usize;

            for end in (300..=bars.len()).step_by(7) {
                let start = end.saturating_sub(width);

                assert!(reference.load(&bars[start..end], &clock,));

                assert!(optimized.load_history(&bars[..end], &clock,));

                let (rd, rv) = reference.direction();
                let (od, ov) = optimized.direction();

                if family == Family::Vwap && rd != od {
                    dbg!(
                        end,
                        rd,
                        od,
                        rv,
                        ov,
                        reference.last_atr(),
                        optimized.last_atr(),
                        reference.last_close(),
                        optimized.last_close(),
                        reference.session_vwap(),
                        reference.cfg.threshold,
                        &optimized.session_window,
                    );
                }

                assert_eq!(rd, od, "{family:?}: direction at {end}");

                assert!(
                    (rv - ov).abs() < 1e-8,
                    "{family:?}: value at {end}: {rv} != {ov}"
                );

                assert!(
                    (reference.last_atr() - optimized.last_atr()).abs() < 1e-9,
                    "{family:?}: ATR at {end}"
                );

                assert_eq!(reference.last_close(), optimized.last_close(),);

                assert_eq!(reference.last_utc(), optimized.last_utc(),);
            }
        }
    }

    #[test]
    fn history_with_features_matches_reference() {
        use crate::data::synthetic_bars;

        let bars = synthetic_bars(4, 42, 2000.0);
        let features = MarketFeatures::build(&bars, cfg!(feature = "portable-simd")).unwrap();
        let clock = Clock::default();

        let families = [
            Family::Breakout,
            Family::ZScore,
            Family::Impulse,
            Family::Rsi,
            Family::Streak,
            Family::Orb,
            Family::Vwap,
            Family::Momentum,
            Family::Hour,
        ];

        for family in families {
            let cfg = SignalConfig {
                family,
                ..Default::default()
            };

            let mut reference = SignalEngine::default();
            let mut optimized = SignalEngine::default();

            reference.configure(&cfg);
            optimized.configure(&cfg);

            let width = reference.required_bars() as usize;

            for end in (300..=bars.len()).step_by(7) {
                let start = end.saturating_sub(width);

                assert!(reference.load(&bars[start..end], &clock,));

                assert!(optimized.load_history_with_features(
                    &bars[..end],
                    Some(&features.values()[..end]),
                    &clock,
                ));

                let (rd, rv) = reference.direction();
                let (od, ov) = optimized.direction();

                if family == Family::Vwap && rd != od {
                    dbg!(
                        end,
                        rd,
                        od,
                        rv,
                        ov,
                        reference.last_atr(),
                        optimized.last_atr(),
                        reference.last_close(),
                        optimized.last_close(),
                        reference.session_vwap(),
                        reference.cfg.threshold,
                        &optimized.session_window,
                    );
                }

                assert_eq!(rd, od, "{family:?}: direction at {end}");

                assert!(
                    (rv - ov).abs() < 1e-8,
                    "{family:?}: value at {end}: {rv} != {ov}"
                );

                assert!(
                    (reference.last_atr() - optimized.last_atr()).abs() < 1e-9,
                    "{family:?}: ATR at {end}"
                );

                assert_eq!(reference.last_close(), optimized.last_close(),);

                assert_eq!(reference.last_utc(), optimized.last_utc(),);
            }
        }
    }

    #[test]
    fn session_window_expiration() {
        use crate::clock::make_time;
        use crate::types::UtcMode;

        let start = make_time(2024, 1, 2, 0, 0, 0);

        // Deliberately dense data to test session truncation.
        let bars: Vec<Bar> = (0..2200)
            .map(|i| {
                let close = if i == 0 {
                    2020.0
                } else if i >= 1600 {
                    2001.0
                } else {
                    2000.0
                };

                Bar {
                    time: start + i as Time,
                    open: close,
                    high: close + 0.1,
                    low: close - 0.1,
                    close,
                    tick_volume: if i % 7 == 0 { 0.0 } else { 100.0 },
                    spread_points: 25,
                }
            })
            .collect();

        for family in [Family::Orb, Family::Vwap] {
            let cfg = SignalConfig {
                family,
                ..Default::default()
            };

            let mut clock = Clock::default();

            let mut reference = SignalEngine::default();
            let mut optimized = SignalEngine::default();

            reference.configure(&cfg);
            optimized.configure(&cfg);

            let width = reference.required_bars() as usize;

            for (end, offset) in [
                (300_usize, 0.0),
                (900, 0.0),
                (1599, 0.0),
                (1600, 0.0),
                (1601, 0.0),
                (1602, 0.0),
                (1800, 0.0),
                (2200, 0.0),
                (2200, 1.0),
                (2200, 0.0),
            ] {
                clock.configure(UtcMode::Fixed, offset, true);

                let first = end.saturating_sub(width);

                assert!(reference.load(&bars[first..end], &clock,));

                assert!(optimized.load_history(&bars[..end], &clock,));

                // Ensure the optimized path is active.
                assert!(optimized.session_window.is_some());

                let (rd, rv) = reference.direction();
                let (od, ov) = optimized.direction();

                if family == Family::Vwap && rd != od {
                    dbg!(
                        end,
                        rd,
                        od,
                        rv,
                        ov,
                        reference.last_atr(),
                        optimized.last_atr(),
                        reference.last_close(),
                        optimized.last_close(),
                        reference.session_vwap(),
                        reference.cfg.threshold,
                        &optimized.session_window,
                    );
                }

                assert_eq!(rd, od, "{family:?}: direction at {end}");

                assert!((rv - ov).abs() < 1e-8, "{family:?}: {rv} != {ov} at {end}");
            }
        }
    }

    #[test]
    fn rolling_windows_match_reference() {
        let prices = [
            5.0, 5.0, 6.0, 7.0, 7.0, 7.0, 8.0, 8.0, 6.0, 6.0, 5.0, 5.0, 7.0, 7.0, 8.0, 8.0,
        ];

        let bars: Vec<Bar> = prices
            .iter()
            .enumerate()
            .map(|(i, &p)| Bar {
                time: i as Time * 60,
                open: p,
                high: p + 0.5,
                low: p - 0.5,
                close: p,
                tick_volume: 100.0,
                spread_points: 25,
            })
            .collect();

        let mut breakout = BreakoutWindow::default();
        let mut streak = StreakWindow::default();

        for width in [2_usize, 3, 5, 7, 16] {
            for end in [2_usize, 3, 3, 4, 6, 7, 10, 12, 16, 5, 12, 16] {
                let history = &bars[..end];
                let floor = end.saturating_sub(width);
                let window = &history[floor..];

                // Reference breakout.
                let n = width - 1;

                let expected_range = if n < window.len() {
                    let prior = &history[end - 1 - n..end - 1];

                    let mut top = f64::NEG_INFINITY;
                    let mut bottom = f64::INFINITY;

                    for b in prior {
                        top = top.max(b.high);
                        bottom = bottom.min(b.low);
                    }

                    Some((top, bottom))
                } else {
                    None
                };

                assert_eq!(
                    breakout.update(history, n),
                    expected_range,
                    "breakout: width={width}, end={end}"
                );

                // Reference streak.
                let mut expected_streak = 0_i32;

                for pair in window.windows(2) {
                    if pair[1].close > pair[0].close {
                        expected_streak = expected_streak.max(0) + 1;
                    } else if pair[1].close < pair[0].close {
                        expected_streak = expected_streak.min(0) - 1;
                    }
                }

                assert_eq!(
                    streak.update(history, width),
                    expected_streak,
                    "streak: width={width}, end={end}"
                );
            }
        }
    }

    #[test]
    fn smooth_bank_matches_reference() {
        use crate::data::synthetic_bars;
        use crate::market_features::MarketFeatures;
        use crate::smooth_bank::SmoothBank;

        let bars = synthetic_bars(4, 42, 2000.0);

        let features = MarketFeatures::build(&bars, false).unwrap();

        let keys: Vec<_> = [SmoothKind::Atr, SmoothKind::Ema, SmoothKind::Rsi]
            .into_iter()
            .flat_map(|kind| {
                [7, 14, 30, 60].map(|period| SmoothKey {
                    kind,
                    width: 300,
                    period,
                })
            })
            .collect();

        let scalar = SmoothBank::build(&features, keys.iter().copied(), false).unwrap();

        assert_eq!(scalar.stats().unique_keys, 12);
        assert_eq!(scalar.stats().scalar_series, 12);
        assert_eq!(scalar.stats().simd_batches, 0);
        assert_eq!(scalar.stats().simd_series(), 0);

        #[cfg(feature = "portable-simd")]
        let simd = SmoothBank::build(&features, keys.iter().copied(), true).unwrap();

        #[cfg(feature = "portable-simd")]
        {
            assert_eq!(simd.stats().unique_keys, 12);
            assert_eq!(simd.stats().scalar_series, 0);
            assert_eq!(simd.stats().simd_batches, 3);
            assert_eq!(simd.stats().simd_series(), 12);
        }

        for key in keys {
            let series = scalar.series(key).unwrap();

            #[cfg(feature = "portable-simd")]
            {
                let vectorized = simd.series(key).unwrap();

                assert_eq!(series.len(), vectorized.len());

                for (i, (&s, &v)) in series.iter().zip(vectorized).enumerate() {
                    let error = (s - v).abs();

                    assert!(
                        s.is_finite() && v.is_finite() && error <= 1e-12,
                        "{key:?}, index={i}, scalar={s}, simd={v}, error={error:.16e}",
                    )
                }
            }

            for end in (2..=bars.len()).step_by(7) {
                let history = &bars[..end];

                let f = Some(&features.values()[..end]);

                let expected = match key.kind {
                    SmoothKind::Atr => {
                        AtrWindow::rebuild(history, key.width, key.period, f)
                            .unwrap()
                            .value
                    }

                    SmoothKind::Ema => {
                        EmaWindow::rebuild(history, key.width, key.period, f)
                            .unwrap()
                            .value
                    }

                    SmoothKind::Rsi => {
                        if end <= key.period as usize + 1 {
                            continue;
                        }

                        let cfg = SignalConfig {
                            rsi_period: key.period,
                            ..Default::default()
                        };

                        RsiWindow::rebuild(history, key.width, &cfg, f)
                            .unwrap()
                            .value()
                    }
                };

                let actual = series[end - 1];

                assert!(
                    (expected - actual).abs() < 1e-8,
                    "{key:?}, end={end}: \
                     {expected} != {actual}"
                );
            }
        }
    }

    #[test]
    fn precomputation_path_matches_entire_strategy() {
        use crate::data::synthetic_bars;
        use crate::smooth_bank::SmoothBank;

        let bars = synthetic_bars(4, 42, 2000.0);
        let features = MarketFeatures::build(&bars, cfg!(feature = "portable-simd")).unwrap();
        let clock = Clock::default();

        let families = [
            Family::Breakout,
            Family::ZScore,
            Family::Impulse,
            Family::Rsi,
            Family::Streak,
            Family::Orb,
            Family::Vwap,
            Family::Momentum,
            Family::Hour,
        ];

        for family in families {
            let cfg = SignalConfig {
                family,
                ..Default::default()
            };

            let mut reference = SignalEngine::default();
            let mut optimized = SignalEngine::default();

            reference.configure(&cfg);
            optimized.configure(&cfg);

            let (atr, ema, rsi) = optimized.smooth_keys();

            let bank = SmoothBank::build(
                &features,
                std::iter::once(atr).chain(ema).chain(rsi),
                cfg!(feature = "portable-simd"),
            )
            .unwrap();

            let curves = bank.select(atr, ema, rsi);

            let width = reference.required_bars() as usize;

            for end in (300..=bars.len()).step_by(7) {
                let start = end.saturating_sub(width);

                assert!(reference.load(&bars[start..end], &clock,));

                assert!(optimized.load_history_prepared(
                    &bars[..end],
                    Some(&features.values()[..end]),
                    curves.at(end - 1),
                    &clock,
                ));

                let (rd, rv) = reference.direction();
                let (od, ov) = optimized.direction();

                if family == Family::Vwap && rd != od {
                    dbg!(
                        end,
                        rd,
                        od,
                        rv,
                        ov,
                        reference.last_atr(),
                        optimized.last_atr(),
                        reference.last_close(),
                        optimized.last_close(),
                        reference.session_vwap(),
                        reference.cfg.threshold,
                        &optimized.session_window,
                    );
                }

                assert_eq!(rd, od, "{family:?}: direction at {end}");

                assert!(
                    (rv - ov).abs() < 1e-8,
                    "{family:?}: value at {end}: {rv} != {ov}"
                );

                assert!(
                    (reference.last_atr() - optimized.last_atr()).abs() < 1e-9,
                    "{family:?}: ATR at {end}"
                );

                assert_eq!(reference.last_close(), optimized.last_close(),);

                assert_eq!(reference.last_utc(), optimized.last_utc(),);
            }
        }
    }
}

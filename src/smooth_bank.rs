use std::collections::BTreeMap;
use std::ops::{Add, Div, Mul, Sub};

use crate::market_features::{BarFeatures, MarketFeatures};
use crate::signals::rsi_from_averages;
use crate::types::Bar;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SmoothKind {
    Atr,
    Ema,
    Rsi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SmoothKey {
    pub kind: SmoothKind,
    pub width: usize,
    pub period: i32,
}

pub struct SmoothBank<'a> {
    bars: &'a [Bar],
    series: BTreeMap<SmoothKey, Vec<f64>>,
    stats: SmoothBuildStats,
}

impl<'a> SmoothBank<'a> {
    pub fn build(
        features: &MarketFeatures<'a>,
        keys: impl IntoIterator<Item = SmoothKey>,
        vectorized: bool,
    ) -> Result<Self, &'static str> {
        if vectorized && !cfg!(feature = "portable-simd") {
            return Err("portable SIMD is unavailable");
        }

        let bars = features.bars();

        if bars.iter().any(|b| !b.open.is_finite())
            || bars.windows(2).any(|w| w[0].time >= w[1].time)
            || features.values().iter().any(|v| {
                !v.true_range.is_finite() || v.true_range < 0.0 || !v.close_delta.is_finite()
            })
        {
            return Err("invalid market data");
        }

        let mut keys: Vec<_> = keys.into_iter().collect();

        if keys.iter().any(|k| {
            k.period <= 0
                || k.width < 2
                || k.width > i32::MAX as usize
                || k.kind == SmoothKind::Rsi && (k.period < 2 || k.width < k.period as usize + 2)
        }) {
            return Err("invalid smoothing parameters");
        }

        keys.sort_unstable();
        keys.dedup();

        let mut series = BTreeMap::new();

        let mut stats = SmoothBuildStats {
            unique_keys: keys.len(),
            ..Default::default()
        };

        for group in keys.chunk_by(|a, b| a.kind == b.kind && a.width == b.width) {
            for chunk in group.chunks(4) {
                #[cfg(feature = "portable-simd")]
                if vectorized && chunk.len() == 4 {
                    let four: [SmoothKey; 4] = chunk.try_into().unwrap();

                    let output = match four[0].kind {
                        SmoothKind::Rsi => generate_rsi_simd4(features, four),

                        _ => generate_simd4(features, four),
                    };

                    for (key, values) in four.into_iter().zip(output) {
                        series.insert(key, values);
                    }

                    stats.simd_batches += 1;

                    continue;
                }

                for &key in chunk {
                    let values = match key.kind {
                        SmoothKind::Rsi => generate_rsi_scalar(features, key),

                        _ => generate_scalar(features, key),
                    };

                    series.insert(key, values);

                    stats.scalar_series += 1;
                }
            }
        }

        if series
            .values()
            .flatten()
            .any(|&v| !v.is_finite() || v < 0.0)
        {
            return Err("invalid smoothing result");
        }

        debug_assert_eq!(stats.unique_keys, stats.scalar_series + stats.simd_series());

        Ok(Self {
            bars,
            series,
            stats,
        })
    }

    pub fn bars(&self) -> &'a [Bar] {
        self.bars
    }

    pub fn series(&self, key: SmoothKey) -> Option<&[f64]> {
        self.series.get(&key).map(Vec::as_slice)
    }

    pub fn select(
        &self,
        atr: SmoothKey,
        ema: Option<SmoothKey>,
        rsi: Option<SmoothKey>,
    ) -> SmoothCurves<'_> {
        SmoothCurves {
            atr: self.series(atr).map(|v| (atr, v)),

            ema: ema.and_then(|k| self.series(k).map(|v| (k, v))),

            rsi: rsi.and_then(|k| self.series(k).map(|v| (k, v))),
        }
    }

    pub fn stats(&self) -> SmoothBuildStats {
        self.stats
    }
}

fn coefficients(key: SmoothKey) -> (f64, f64, f64) {
    let alpha = 2.0 / (f64::from(key.period) + 1.0);
    let beta = 1.0 - alpha;
    let tail = beta.powi((key.width - 1) as i32);

    (alpha, beta, tail)
}

fn generate<V>(
    features: &MarketFeatures<'_>,
    key: SmoothKey,
    alpha: V,
    beta: V,
    tail: V,
    splat: impl Fn(f64) -> V,
    mut emit: impl FnMut(V),
) where
    V: Copy + Add<Output = V> + Sub<Output = V> + Mul<Output = V>,
{
    let bars = features.bars();
    let values = features.values();
    let width = key.width;

    if bars.is_empty() {
        return;
    }

    let seed = |i: usize| match key.kind {
        SmoothKind::Atr => bars[i].high - bars[i].low,
        SmoothKind::Ema => bars[i].close,
        SmoothKind::Rsi => unreachable!("RSI uses its own kernel"),
    };

    let sample = |i: usize| match key.kind {
        SmoothKind::Atr => values[i].true_range,
        SmoothKind::Ema => bars[i].close,
        SmoothKind::Rsi => unreachable!("RSI uses its own kernel"),
    };

    let mut value = splat(seed(0));
    let mut rebased_at = 1;

    emit(value);

    for i in 1..bars.len() {
        let end = i + 1;
        let start = end.saturating_sub(width);

        if end - rebased_at >= width {
            value = splat(seed(start));

            for j in start + 1..end {
                value = alpha * splat(sample(j)) + beta * value;
            }

            rebased_at = end;
        } else {
            value = alpha * splat(sample(i)) + beta * value;

            if start != 0 {
                let old = start - 1;

                value = value
                    + tail
                        * (splat(seed(start))
                            - beta * splat(seed(old))
                            - alpha * splat(sample(start)));
            }
        }

        emit(value);
    }
}

fn generate_scalar(features: &MarketFeatures<'_>, key: SmoothKey) -> Vec<f64> {
    let (alpha, beta, tail) = coefficients(key);

    let mut out = Vec::with_capacity(features.bars().len());

    generate(features, key, alpha, beta, tail, |x| x, |v| out.push(v));

    out
}

#[cfg(feature = "portable-simd")]
fn generate_simd4(features: &MarketFeatures<'_>, keys: [SmoothKey; 4]) -> [Vec<f64>; 4] {
    use std::simd::f64x4;

    debug_assert!(
        keys.iter()
            .all(|k| { k.kind == keys[0].kind && k.width == keys[0].width })
    );

    let coeff = keys.map(coefficients);

    let alpha = f64x4::from_array(coeff.map(|c| c.0));

    let beta = f64x4::from_array(coeff.map(|c| c.1));

    let tail = f64x4::from_array(coeff.map(|c| c.2));

    let mut out: [Vec<f64>; 4] = std::array::from_fn(|_| Vec::with_capacity(features.bars().len()));

    generate(features, keys[0], alpha, beta, tail, f64x4::splat, |v| {
        let lanes = v.to_array();

        for j in 0..4 {
            out[j].push(lanes[j]);
        }
    });

    out
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SmoothValues {
    pub atr: Option<(SmoothKey, f64)>,
    pub ema: Option<(SmoothKey, f64)>,
    pub rsi: Option<(SmoothKey, f64)>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SmoothCurves<'a> {
    atr: Option<(SmoothKey, &'a [f64])>,
    ema: Option<(SmoothKey, &'a [f64])>,
    rsi: Option<(SmoothKey, &'a [f64])>,
}

impl SmoothCurves<'_> {
    #[inline]
    pub fn at(&self, i: usize) -> SmoothValues {
        let point = |curve: Option<(SmoothKey, &[f64])>| {
            curve.and_then(|(key, values)| values.get(i).map(|&v| (key, v)))
        };

        SmoothValues {
            atr: point(self.atr),
            ema: point(self.ema),
            rsi: point(self.rsi),
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SmoothBuildStats {
    pub unique_keys: usize,
    pub scalar_series: usize,
    pub simd_batches: usize,
}

impl SmoothBuildStats {
    pub fn simd_series(&self) -> usize {
        self.simd_batches * 4
    }
}

#[inline]
fn split_delta(delta: f64) -> (f64, f64) {
    (delta.max(0.0), (-delta).max(0.0))
}

fn rebuild_rsi(
    values: &[BarFeatures],
    start: usize,
    end: usize,
    period: usize,
    mut emit: impl FnMut(usize, f64, f64),
) -> [f64; 4] {
    let p = period as f64;

    let mut gain = 0.0;
    let mut loss = 0.0;
    let mut seed_gain = 0.0;
    let mut seed_loss = 0.0;

    for i in start + 1..end {
        let (up, down) = split_delta(values[i].close_delta);

        if i - start <= period {
            gain += up / p;
            loss += down / p;

            seed_gain = gain;
            seed_loss = loss;
        } else {
            gain = (gain * (p - 1.0) + up) / p;
            loss = (loss * (p - 1.0) + down) / p;
        }

        emit(i, gain, loss);
    }

    [gain, loss, seed_gain, seed_loss]
}

fn rebuild_seed(values: &[BarFeatures], start: usize, period: usize) -> (f64, f64) {
    let p = period as f64;

    let mut gain = 0.0;
    let mut loss = 0.0;

    for v in &values[start + 1..=start + period] {
        let (up, down) = split_delta(v.close_delta);

        gain += up / p;
        loss += down / p;
    }

    (gain, loss)
}

fn generate_rsi<const N: usize, V>(
    features: &MarketFeatures<'_>,
    keys: [SmoothKey; N],
    pack: impl Fn([f64; N]) -> V,
    unpack: impl Fn(V) -> [f64; N],
) -> [Vec<f64>; N]
where
    V: Copy + Add<Output = V> + Sub<Output = V> + Mul<Output = V> + Div<Output = V>,
{
    let values = features.values();
    let width = keys[0].width;
    let periods = keys.map(|k| k.period as usize);

    let mut out: [Vec<f64>; N] = std::array::from_fn(|_| Vec::with_capacity(values.len()));

    if values.is_empty() {
        return out;
    }

    let splat = |x: f64| pack([x; N]);

    let p = pack(periods.map(|p| p as f64));
    let pm1 = p - splat(1.0);

    let tail = pack(periods.map(|p| {
        let pf = p as f64;

        ((pf - 1.0) / pf).powi((width - 1 - p) as i32)
    }));

    let warm_end = values.len().min(*periods.iter().max().unwrap() + 2);

    // Convert lane-major state into SIMD state.
    let pack_state = |states: [[f64; 4]; N]| -> [V; 4] {
        std::array::from_fn(|j| pack(std::array::from_fn(|lane| states[lane][j])))
    };

    // Initialize each lane using its own period.
    let states = std::array::from_fn(|lane| {
        out[lane].push(0.0);

        rebuild_rsi(values, 0, warm_end, periods[lane], |i, gain, loss| {
            let rsi = if i > periods[lane] {
                rsi_from_averages(gain, loss)
            } else {
                0.0
            };

            out[lane].push(rsi);
        })
    });

    let [mut gain, mut loss, mut seed_gain, mut seed_loss] = pack_state(states);

    let mut up_count = 0_usize;
    let mut down_count = 0_usize;

    for v in &values[1..warm_end] {
        up_count += usize::from(v.close_delta > 0.0);
        down_count += usize::from(v.close_delta < 0.0);
    }

    let invalid = |v: V| unpack(v).iter().any(|&x| !x.is_finite() || x < 0.0);

    for i in warm_end..values.len() {
        let end = i + 1;
        let start = end.saturating_sub(width);

        let delta = values[i].close_delta;
        let (up, down) = split_delta(delta);

        up_count += usize::from(delta > 0.0);
        down_count += usize::from(delta < 0.0);

        // Wilder smoothing.
        gain = (gain * pm1 + splat(up)) / p;
        loss = (loss * pm1 + splat(down)) / p;

        if start != 0 {
            let old = values[start].close_delta;

            let (old_up, old_down) = split_delta(old);

            up_count -= usize::from(old > 0.0);
            down_count -= usize::from(old < 0.0);

            // The new seed differs for each period.
            let new_up = pack(periods.map(|period| values[start + period].close_delta.max(0.0)));

            let new_down =
                pack(periods.map(|period| (-values[start + period].close_delta).max(0.0)));

            // Correct the finite-window smoothing state.
            gain = gain + tail * ((seed_gain - splat(old_up)) / p);

            loss = loss + tail * ((seed_loss - splat(old_down)) / p);

            seed_gain = seed_gain + (new_up - splat(old_up)) / p;

            seed_loss = seed_loss + (new_down - splat(old_down)) / p;
        }

        // Remove accumulated error when the exact state is zero.
        if up_count == 0 {
            gain = splat(0.0);
            seed_gain = splat(0.0);
        }

        if down_count == 0 {
            loss = splat(0.0);
            seed_loss = splat(0.0);
        }

        // Periodic rebase or recovery from numerical error.
        if end % width == 0 || invalid(gain) || invalid(loss) {
            let states = std::array::from_fn(|lane| {
                rebuild_rsi(values, start, end, periods[lane], |_, _, _| {})
            });

            [gain, loss, seed_gain, seed_loss] = pack_state(states);
        } else if invalid(seed_gain) || invalid(seed_loss) {
            let mut sg = unpack(seed_gain);
            let mut sl = unpack(seed_loss);

            for lane in 0..N {
                if !sg[lane].is_finite()
                    || !sl[lane].is_finite()
                    || sg[lane] < 0.0
                    || sl[lane] < 0.0
                {
                    (sg[lane], sl[lane]) = rebuild_seed(values, start, periods[lane]);
                }
            }

            seed_gain = pack(sg);
            seed_loss = pack(sl);
        }

        let gains = unpack(gain);
        let losses = unpack(loss);

        for lane in 0..N {
            out[lane].push(rsi_from_averages(gains[lane], losses[lane]));
        }
    }

    out
}

fn generate_rsi_scalar(features: &MarketFeatures<'_>, key: SmoothKey) -> Vec<f64> {
    let [series] = generate_rsi(features, [key], |v: [f64; 1]| v[0], |v: f64| [v]);

    series
}

#[cfg(feature = "portable-simd")]
fn generate_rsi_simd4(features: &MarketFeatures<'_>, keys: [SmoothKey; 4]) -> [Vec<f64>; 4] {
    use std::simd::f64x4;

    generate_rsi(features, keys, f64x4::from_array, f64x4::to_array)
}

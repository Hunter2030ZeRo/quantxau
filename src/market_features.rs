use crate::types::Bar;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BarFeatures {
    pub true_range: f64,
    pub close_delta: f64,
}

pub struct MarketFeatures<'a> {
    bars: &'a [Bar],
    values: Vec<BarFeatures>,
}

fn fill_scalar(bars: &[Bar], out: &mut [BarFeatures], start: usize) {
    for i in start..bars.len() {
        let b = &bars[i];
        let prev = &bars[i - 1];

        out[i] = BarFeatures {
            true_range: (b.high - b.low)
                .max((b.high - prev.close).abs())
                .max((b.low - prev.close).abs()),

            close_delta: b.close - prev.close,
        };
    }
}

#[cfg(feature = "portable-simd")]
fn fill_simd(bars: &[Bar], out: &mut [BarFeatures]) {
    use std::simd::{f64x4, num::SimdFloat};

    let mut i = 1;

    while i + 4 <= bars.len() {
        let curr = &bars[i..i + 4];
        let prev = &bars[i - 1..i + 3];

        let high = f64x4::from_array(std::array::from_fn(|j| curr[j].high));
        let low = f64x4::from_array(std::array::from_fn(|j| curr[j].low));
        let close = f64x4::from_array(std::array::from_fn(|j| curr[j].close));
        let prev_close = f64x4::from_array(std::array::from_fn(|j| prev[j].close));

        let tr = (high - low)
            .simd_max((high - prev_close).abs())
            .simd_max((low - prev_close).abs())
            .to_array();

        let delta = (close - prev_close).to_array();

        for j in 0..4 {
            out[i + j] = BarFeatures {
                true_range: tr[j],
                close_delta: delta[j],
            };
        }

        i += 4;
    }

    // Process the remaining bars
    fill_scalar(bars, out, i);
}

impl<'a> MarketFeatures<'a> {
    pub fn build(bars: &'a [Bar], vectorized: bool) -> Option<Self> {
        if bars.iter().any(|b| {
            !b.high.is_finite()
                || !b.low.is_finite()
                || !b.close.is_finite()
                || b.high < b.low
                || b.close <= 0.0
        }) {
            return None;
        }

        let mut values = vec![BarFeatures::default(); bars.len()];

        if let Some(b) = bars.first() {
            values[0] = BarFeatures {
                true_range: b.high - b.low,
                close_delta: 0.0,
            };
        }

        if vectorized {
            #[cfg(feature = "portable-simd")]
            {
                fill_simd(bars, &mut values);
            }

            #[cfg(not(feature = "portable-simd"))]
            {
                return None;
            }
        } else {
            fill_scalar(bars, &mut values, 1);
        }

        Some(Self { bars, values })
    }

    pub fn bars(&self) -> &'a [Bar] {
        self.bars
    }

    pub fn values(&self) -> &[BarFeatures] {
        &self.values
    }
}

#[cfg(all(test, feature = "portable-simd"))]
mod tests {
    use super::*;
    use crate::data::synthetic_bars;

    #[test]
    fn simd_matches_scalar() {
        let bars = synthetic_bars(4, 42, 2000.0);

        for n in [0, 1, 2, 3, 4, 5, 7, 32, bars.len()] {
            let input = &bars[..n];

            let scalar = MarketFeatures::build(input, false).unwrap();

            let simd = MarketFeatures::build(input, true).unwrap();

            assert_eq!(scalar.values(), simd.values(), "length = {n}",);
        }
    }
}

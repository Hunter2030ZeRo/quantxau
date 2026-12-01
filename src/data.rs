use std::borrow::Cow;
use std::fs::File;
use std::io::{BufRead, BufReader};

use crate::clock::{DAY, MINUTE, make_time, parse_time, weekday};
use crate::types::{Bar, Time};

#[derive(Debug, Clone, Default)]
pub struct LoadReport {
    pub rows: i32,
    pub loaded: i32,
    pub skipped: i32,
    pub duplicates: i32,
    pub unsorted: i32,
    pub first_error: String,
}

fn split(line: &str) -> Vec<&str> {
    let sep = if line.contains('\t') {
        '\t'
    } else if line.contains(',') {
        ','
    } else {
        ';'
    };

    line.split(sep)
        .map(|s| {
            s.trim_start_matches([' ', '\u{feff}'])
                .trim_end_matches(' ')
        })
        .collect()
}

fn num(s: &str) -> Option<f64> {
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_bar(line: &str) -> Option<Bar> {
    let clean: Cow<'_, str> = if line.contains(['\r', '"']) {
        Cow::Owned(line.replace(['\r', '"'], ""))
    } else {
        Cow::Borrowed(line)
    };

    let f = split(&clean);

    let (time, k) = if f.len() >= 2 && f[1].contains(':') && !f[0].contains(':') {
        (parse_time(&format!("{} {}", f[0], f[1]))?, 2)
    } else {
        (parse_time(f.first()?)?, 1)
    };

    let open = num(f.get(k)?)?;
    let high = num(f.get(k + 1)?)?;
    let low = num(f.get(k + 2)?)?;
    let close = num(f.get(k + 3)?)?;

    let tick_volume = f.get(k + 4).and_then(|s| num(s)).unwrap_or(0.0);

    let spread = if f.len() > k + 6 {
        num(f[k + 6])
    } else if f.len() == k + 6 {
        num(f[k + 5])
    } else {
        None
    };

    let spread_points = spread
        .filter(|&v| v >= 0.0)
        .map(f64::round)
        .filter(|&v| v <= f64::from(i32::MAX))
        .map(|v| v as i32)
        .unwrap_or(-1);

    Some(Bar {
        time: time - time.rem_euclid(MINUTE),
        open,
        high,
        low,
        close,
        tick_volume,
        spread_points,
    })
}

pub fn load_bars_csv(path: &str, out: &mut Vec<Bar>, rep: &mut LoadReport) -> bool {
    out.clear();
    *rep = LoadReport::default();

    let file = match File::open(path) {
        Ok(file) => file,
        Err(_) => {
            rep.first_error = format!("cannot open {}", path);
            return false;
        }
    };

    read_bars(BufReader::new(file), out, rep)
}

fn read_bars(reader: impl BufRead, out: &mut Vec<Bar>, rep: &mut LoadReport) -> bool {
    let mut io_ok = true;

    for line in reader.lines() {
        let line = match line {
            Ok(line) => line,
            Err(e) => {
                if rep.first_error.is_empty() {
                    rep.first_error = e.to_string();
                }

                io_ok = false;
                break;
            }
        };

        if line.is_empty() || line == "\r" {
            continue;
        }

        rep.rows += 1;

        let Some(b) = parse_bar(&line) else {
            if rep.rows > 1 && rep.first_error.is_empty() {
                rep.first_error = format!("line {}: {}", rep.rows, line);
            }

            rep.skipped += 1;
            continue;
        };

        if b.high < b.low
            || b.open > b.high + 1e-9
            || b.open < b.low - 1e-9
            || b.close > b.high + 1e-9
            || b.close < b.low - 1e-9
            || b.close <= 0.0
        {
            rep.skipped += 1;

            if rep.first_error.is_empty() {
                rep.first_error = format!("inconsistent OHLC at line {}", rep.rows);
            }

            continue;
        }

        if out.last().is_some_and(|prev| b.time <= prev.time) {
            rep.unsorted += 1;
        }

        out.push(b);
    }

    if rep.unsorted > 0 {
        out.sort_by_key(|b| b.time);
    }

    let before = out.len();

    out.dedup_by_key(|b| b.time);

    rep.duplicates = (before - out.len()) as i32;
    rep.loaded = out.len() as i32;

    io_ok && !out.is_empty()
}

struct Mt19937 {
    state: [u64; 312],
    index: usize,
    saved: Option<f64>,
}

impl Mt19937 {
    fn new(seed: u64) -> Self {
        let mut state = [0_u64; 312];

        state[0] = seed;

        for i in 1..312 {
            let prev = state[i - 1];

            state[i] = 6364136223846793005_u64
                .wrapping_mul(prev ^ (prev >> 62))
                .wrapping_add(i as u64);
        }

        Self {
            state,
            index: 312,
            saved: None,
        }
    }

    fn next_u64(&mut self) -> u64 {
        if self.index == 312 {
            const UPPER: u64 = 0xFFFFFFFF80000000;
            const LOWER: u64 = 0x000000007FFFFFFF;
            const MATRIX: u64 = 0xB5026F5AA96619E9;

            for i in 0..312 {
                let x = (self.state[i] & UPPER) | (self.state[(i + 1) % 312] & LOWER);

                let twist = if x & 1 != 0 { MATRIX } else { 0 };

                self.state[i] = self.state[(i + 156) % 312] ^ (x >> 1) ^ twist;
            }

            self.index = 0;
        }

        let mut x = self.state[self.index];

        self.index += 1;

        x ^= (x >> 29) & 0x5555555555555555;
        x ^= (x << 17) & 0x71D67FFFEDA60000;
        x ^= (x << 37) & 0xFFF7EEE000000000;
        x ^= x >> 43;

        x
    }

    fn uniform(&mut self) -> f64 {
        (self.next_u64() as f64 / 18446744073709551616.0).min(1.0 - f64::EPSILON / 2.0)
    }

    fn normal(&mut self) -> f64 {
        if let Some(value) = self.saved.take() {
            return value;
        }

        loop {
            let x = 2.0 * self.uniform() - 1.0;
            let y = 2.0 * self.uniform() - 1.0;
            let r2 = x * x + y * y;

            if r2 > 1.0 || r2 == 0.0 {
                continue;
            }

            let scale = (-2.0 * r2.ln() / r2).sqrt();

            self.saved = Some(x * scale);

            return y * scale;
        }
    }

    fn spread(&mut self) -> i32 {
        const RANGE: u64 = 24;
        const THRESHOLD: u64 = RANGE.wrapping_neg() % RANGE;

        loop {
            let product = u128::from(self.next_u64()) * u128::from(RANGE);

            if product as u64 >= THRESHOLD {
                return 12 + (product >> 64) as i32;
            }
        }
    }
}

pub fn synthetic_bars(days: i32, seed: u64, start_price: f64) -> Vec<Bar> {
    let mut bars = Vec::new();
    let mut rng = Mt19937::new(seed);

    let mut px = start_price;
    let mut day: Time = make_time(2024, 1, 1, 0, 0, 0);
    let mut made = 0;

    while made < days {
        let wd = weekday(day);

        if wd == 0 || wd == 6 {
            day += DAY;
            continue;
        }

        made += 1;

        for m in 60..24 * 60 - 1 {
            let h = m / 60;

            let sigma = if (9..20).contains(&h) { 0.45 } else { 0.18 };

            let mut b = Bar {
                time: day + i64::from(m) * MINUTE,
                open: px,
                ..Default::default()
            };

            let mut hi = px;
            let mut lo = px;

            for _ in 0..4 {
                px += sigma / 2.0 * rng.normal() - (px - start_price) * 1e-5;

                hi = hi.max(px);
                lo = lo.min(px);
            }

            b.close = (px * 100.0).round() / 100.0;
            b.open = (b.open * 100.0).round() / 100.0;

            b.high = ((hi * 100.0).round() / 100.0).max(b.open).max(b.close);
            b.low = ((lo * 100.0).round() / 100.0).min(b.open).min(b.close);

            b.tick_volume = 50.0 + rng.normal().abs() * 100.0;
            b.spread_points = rng.spread();

            bars.push(b);
        }

        day += DAY;
    }

    bars
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn csv_loading() {
        let csv = concat!(
            "time,open,high,low,close\n",
            "2024.01.02 13:02,2000,2001,1999,2000.5\n",
            "2024.01.02 13:01,2000,2001,1999,2000.5\n",
            "2024.01.02 13:01,2000,2001,1999,2000.8\n",
        );

        let mut bars = Vec::new();
        let mut rep = LoadReport::default();

        assert!(read_bars(Cursor::new(csv.as_bytes()), &mut bars, &mut rep,));

        assert_eq!(rep.rows, 4);
        assert_eq!(rep.loaded, 2);
        assert_eq!(rep.skipped, 1);
        assert_eq!(rep.duplicates, 1);

        assert!(bars[0].time < bars[1].time);
        assert_eq!(bars[0].close, 2000.5);
    }

    #[test]
    fn synthetic_data() {
        let bars = synthetic_bars(2, 7, 2000.0);

        assert_eq!(bars.len(), 2 * 1379);

        for b in &bars {
            assert!(b.high >= b.open);
            assert!(b.high >= b.close);
            assert!(b.low <= b.open);
            assert!(b.low <= b.close);
            assert!((12..=35).contains(&b.spread_points));
        }

        assert!(bars.windows(2).all(|w| w[0].time < w[1].time));
    }
}

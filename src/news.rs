use std::fs::File;
use std::io::{BufRead, BufReader};

use crate::broker::Calendar;
use crate::clock::{Clock, HOUR, MINUTE, parse_time};
use crate::log::log_warn;
use crate::types::{NewsSource, Time};

#[derive(Debug, Clone, Copy, Default)]
pub struct NewsLoadResult {
    pub loaded: i32,
    pub bad_lines: i32,
    pub opened: bool,
}

pub struct NewsFilter {
    src: NewsSource,
    win: i32,
    file: Vec<Time>,
    cal_events: Vec<Time>,
    cal: Option<Box<dyn Calendar>>,
    cal_until: Time,
    cal_at: Time,
    cal_failed: bool,
}

impl Default for NewsFilter {
    fn default() -> Self {
        Self {
            src: NewsSource::Off,
            win: 10,
            file: Vec::new(),
            cal_events: Vec::new(),
            cal: None,
            cal_until: 0,
            cal_at: 0,
            cal_failed: false,
        }
    }
}

impl NewsFilter {
    pub fn configure(&mut self, src: NewsSource, window_min: i32) {
        self.src = src;
        self.win = window_min;
    }

    pub fn set_calendar(&mut self, cal: Option<Box<dyn Calendar>>) {
        self.cal = cal;
    }

    pub fn load_file(&mut self, path: &str) -> NewsLoadResult {
        let mut r = NewsLoadResult::default();

        self.file.clear();

        let file = match File::open(path) {
            Ok(file) => file,
            Err(_) => {
                log_warn(format_args!("news file {} not found", path));
                return r;
            }
        };

        r.opened = true;

        let reader = BufReader::new(file);
        let mut first = true;

        for line in reader.lines() {
            let line = match line {
                Ok(line) => line,
                Err(e) => {
                    log_warn(format_args!("news file read error: {}", e));
                    break;
                }
            };

            let field = line
                .split([',', ';', '\t'])
                .next()
                .unwrap_or("")
                .trim_start_matches([' ', '\t', '\u{feff}']);

            if field.is_empty() || field.starts_with('#') {
                first = false;
                continue;
            }

            match parse_time(field) {
                Some(t) => self.file.push(t),
                None if !first => r.bad_lines += 1,
                None => {}
            }

            first = false;
        }

        self.file.sort_unstable();
        self.file.dedup();

        r.loaded = self.file.len() as i32;

        if r.bad_lines > 0 {
            log_warn(format_args!(
                "news file: {} unparsable line(s) skipped",
                r.bad_lines,
            ));
        }

        r
    }

    pub fn set_file_events(&mut self, utc: Vec<Time>) {
        self.file = utc;

        self.file.sort_unstable();
        self.file.dedup();
    }

    fn any_in(arr: &[Time], lo: Time, hi: Time) -> bool {
        let i = arr.partition_point(|&t| t < lo);

        arr.get(i).is_some_and(|&t| t <= hi)
    }

    fn refresh_calendar(&mut self, clock: &Clock, now: Time) {
        let Some(cal) = self.cal.as_mut() else {
            return;
        };

        if self.cal_failed && now - self.cal_at < HOUR {
            return;
        }

        if self.cal_until > now + 6 * HOUR && now - self.cal_at < HOUR {
            return;
        }

        self.cal_at = now;

        let from = now - 2 * HOUR;
        let to = now + 30 * HOUR;

        let mut srv = Vec::new();

        if !cal.high_impact_usd(from, to, &mut srv) {
            self.cal_failed = true;

            log_warn("calendar unavailable, using news file only");

            return;
        }

        self.cal_events.clear();

        self.cal_events
            .extend(srv.into_iter().map(|t| clock.server_to_utc(t)));

        self.cal_events.sort_unstable();

        self.cal_until = to;
        self.cal_failed = false;
    }

    pub fn blocked(
        &mut self,
        from_utc: Time,
        to_utc: Time,
        clock: &Clock,
        now_srv: Time,
        tester: bool,
    ) -> bool {
        if self.src == NewsSource::Off || self.win <= 0 {
            return false;
        }

        let window = i64::from(self.win) * MINUTE;

        let lo = from_utc - window;
        let hi = to_utc + window;

        if matches!(self.src, NewsSource::File | NewsSource::FileAndCal)
            && Self::any_in(&self.file, lo, hi)
        {
            return true;
        }

        if matches!(self.src, NewsSource::Calendar | NewsSource::FileAndCal) && !tester {
            self.refresh_calendar(clock, now_srv);

            if Self::any_in(&self.cal_events, lo, hi) {
                return true;
            }
        }

        false
    }

    pub fn last_file_event(&self) -> Time {
        self.file.last().copied().unwrap_or(0)
    }

    pub fn file_count(&self) -> i32 {
        self.file.len() as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::make_time;
    use crate::types::UtcMode;

    #[test]
    fn news_binary_search() {
        let mut nf = NewsFilter::default();

        nf.configure(NewsSource::File, 10);

        let ev: Vec<Time> = (0..24).map(|h| make_time(2024, 5, 3, h, 30, 0)).collect();

        nf.set_file_events(ev);

        let mut c = Clock::default();
        c.configure(UtcMode::Fixed, 0.0, true);

        let mut hits = 0;

        for h in 0..24 {
            let q = make_time(2024, 5, 3, h, 35, 0);

            hits += i32::from(nf.blocked(q, q, &c, q, true));
        }

        assert_eq!(hits, 24);

        let far = make_time(2024, 5, 3, 12, 5, 0);

        assert!(!nf.blocked(far, far, &c, far, true));

        assert!(nf.blocked(far, far + 30 * MINUTE, &c, far, true));
    }

    #[test]
    fn news_window_binaries() {
        let events = [100, 200, 300];

        assert!(NewsFilter::any_in(&events, 100, 100));
        assert!(NewsFilter::any_in(&events, 90, 100));
        assert!(!NewsFilter::any_in(&events, 101, 199));
        assert!(!NewsFilter::any_in(&events, 301, 400));
        assert!(!NewsFilter::any_in(&[], 0, 400));
    }
}

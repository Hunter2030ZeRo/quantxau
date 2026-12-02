use std::cell::Cell;

use crate::types::{Time, UtcMode};

pub const MINUTE: Time = 60;
pub const HOUR: Time = 3600;
pub const DAY: Time = 86400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CivilTime {
    pub year: i32,
    pub month: i32,
    pub day: i32,
    pub hour: i32,
    pub minute: i32,
    pub second: i32,
    pub day_of_week: i32,
}

impl Default for CivilTime {
    fn default() -> Self {
        Self {
            year: 1970,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
            day_of_week: 4,
        }
    }
}

pub fn minute_of_day(t: Time) -> i32 {
    (t.rem_euclid(DAY) / MINUTE) as i32
}

pub fn hour_of_day(t: Time) -> i32 {
    (t.rem_euclid(DAY) / HOUR) as i32
}

pub fn day_number(t: Time) -> Time {
    t.div_euclid(DAY)
}

pub fn weekday(t: Time) -> i32 {
    (t.div_euclid(DAY) + 4).rem_euclid(7) as i32
}

fn days_from_civil(y: i32, m: i32, d: i32) -> Time {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;

    let m = i64::from(m);
    let d = i64::from(d);

    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;

    era * 146097 + doe - 719468
}

fn civil_from_days(z: Time) -> (i32, i32, i32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;

    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;

    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;

    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);

    (y as i32, m as i32, d as i32)
}

fn days_in_month(y: i32, m: i32) -> i32 {
    match m {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => 0,
    }
}

fn read_int(s: &[u8], pos: &mut usize, digits: usize) -> Option<i32> {
    let end = pos.checked_add(digits)?;
    let mut value = 0;

    for &c in s.get(*pos..end)? {
        if !c.is_ascii_digit() {
            return None;
        }

        value = value * 10 + i32::from(c - b'0');
    }

    *pos = end;
    Some(value)
}

pub fn make_time(y: i32, m: i32, d: i32, hh: i32, mi: i32, ss: i32) -> Time {
    days_from_civil(y, m, d) * DAY + i64::from(hh) * HOUR + i64::from(mi) * MINUTE + i64::from(ss)
}

pub fn to_civil(t: Time) -> CivilTime {
    let days = t.div_euclid(DAY);
    let sec = t.rem_euclid(DAY);
    let (year, month, day) = civil_from_days(days);

    CivilTime {
        year,
        month,
        day,
        hour: (sec / HOUR) as i32,
        minute: ((sec % HOUR) / MINUTE) as i32,
        second: (sec % MINUTE) as i32,
        day_of_week: weekday(t),
    }
}

pub fn format_time(t: Time, seconds: bool) -> String {
    let c = to_civil(t);

    if seconds {
        format!(
            "{:04}.{:02}.{:02} {:02}:{:02}:{:02}",
            c.year, c.month, c.day, c.hour, c.minute, c.second
        )
    } else {
        format!(
            "{:04}.{:02}.{:02} {:02}:{:02}",
            c.year, c.month, c.day, c.hour, c.minute
        )
    }
}

pub fn parse_time(raw: &str) -> Option<Time> {
    let s = raw
        .trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0B' | '\x0C'))
        .as_bytes();

    let mut p = 0;

    let y = read_int(s, &mut p, 4)?;
    let sep = *s.get(p)?;

    if !matches!(sep, b'.' | b'-' | b'/') {
        return None;
    }

    p += 1;
    let m = read_int(s, &mut p, 2)?;

    if s.get(p) != Some(&sep) {
        return None;
    }

    p += 1;
    let d = read_int(s, &mut p, 2)?;

    let (mut hh, mut mi, mut ss) = (0, 0, 0);

    if p < s.len() {
        if !matches!(s[p], b' ' | b'T' | b'\t') {
            return None;
        }

        while matches!(s.get(p).copied(), Some(b' ' | b'T' | b'\t')) {
            p += 1;
        }

        hh = read_int(s, &mut p, 2)?;

        if s.get(p) != Some(&b':') {
            return None;
        }

        p += 1;
        mi = read_int(s, &mut p, 2)?;

        if s.get(p) == Some(&b':') {
            p += 1;
            ss = read_int(s, &mut p, 2)?;
        }

        if s.get(p) == Some(&b'.') {
            p += 1;

            while s.get(p).is_some_and(u8::is_ascii_digit) {
                p += 1;
            }
        }

        if s.get(p) == Some(&b'Z') {
            p += 1;
        }

        if p != s.len() {
            return None;
        }
    }

    if !(1970..=2200).contains(&y)
        || !(1..=12).contains(&m)
        || d < 1
        || d > days_in_month(y, m)
        || hh > 23
        || mi > 59
        || ss > 60
    {
        return None;
    }

    Some(make_time(y, m, d, hh, mi, ss))
}

#[derive(Debug, Clone)]
pub struct Clock {
    mode: UtcMode,
    fixed_off: i32,
    live_off: i32,
    live_known: bool,
    tester: bool,

    dst_cache: Cell<Option<DstBounds>>,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            mode: UtcMode::NyClose,
            fixed_off: 7200,
            live_off: 0,
            live_known: false,
            tester: false,

            dst_cache: Cell::new(None),
        }
    }
}

impl Clock {
    pub fn configure(&mut self, mode: UtcMode, fixed_hours: f64, tester: bool) {
        self.mode = mode;
        self.fixed_off = (fixed_hours * 3600.0).round() as i32;
        self.tester = tester;
        self.live_known = false;
    }

    pub fn set_live_offset(&mut self, seconds: i32) {
        self.live_off = ((f64::from(seconds) / 1800.0).round() * 1800.0) as i32;
        self.live_known = true;
    }

    pub fn live_offset_known(&self) -> bool {
        self.live_known
    }

    fn nth_sunday(y: i32, m: i32, nth: i32) -> Time {
        let first = make_time(y, m, 1, 0, 0, 0);
        let shift = (7 - weekday(first)) % 7;

        first + i64::from(shift + 7 * (nth - 1)) * DAY
    }

    pub fn us_dst(utc: Time) -> bool {
        let y = to_civil(utc).year;
        let start = Self::nth_sunday(y, 3, 2) + 7 * HOUR;
        let end = Self::nth_sunday(y, 11, 1) + 6 * HOUR;

        utc >= start && utc < end
    }

    #[inline]
    fn us_dst_cached(&self, utc: Time) -> bool {
        let bounds = match self.dst_cache.get() {
            Some(b) if utc >= b.year_start && utc < b.year_end => b,
            _ => {
                let year = to_civil(utc).year;

                let b = DstBounds {
                    year_start: make_time(year, 1, 1, 0, 0, 0),
                    year_end: make_time(year + 1, 1, 1, 0, 0, 0),

                    dst_start: Self::nth_sunday(year, 3, 2) + 7 * HOUR,
                    dst_end: Self::nth_sunday(year, 11, 1) + 6 * HOUR,
                };

                self.dst_cache.set(Some(b));

                b
            }
        };

        utc >= bounds.dst_start && utc < bounds.dst_end
    }

    pub fn offset_for_server(&self, srv: Time) -> i32 {
        if self.mode == UtcMode::Fixed {
            return self.fixed_off;
        }

        if self.mode == UtcMode::AutoLive && !self.tester && self.live_known {
            return self.live_off;
        }

        if self.us_dst_cached(srv - 3 * HOUR) {
            (3 * HOUR) as i32
        } else {
            (2 * HOUR) as i32
        }
    }

    pub fn server_to_utc(&self, srv: Time) -> Time {
        srv - i64::from(self.offset_for_server(srv))
    }

    pub fn utc_to_server(&self, utc: Time) -> Time {
        if self.mode == UtcMode::Fixed {
            return utc + i64::from(self.fixed_off);
        }

        if self.mode == UtcMode::AutoLive && !self.tester && self.live_known {
            return utc + i64::from(self.live_off);
        }

        utc + if self.us_dst_cached(utc) {
            3 * HOUR
        } else {
            2 * HOUR
        }
    }

    pub fn describe(&self, now_srv: Time) -> String {
        format!(
            "utc mode={} tester={} offset_now={:+.1}h",
            self.mode.as_str(),
            if self.tester { "yes" } else { "no" },
            f64::from(self.offset_for_server(now_srv)) / 3600.0,
        )
    }

    pub(crate) fn server_offset_key(&self) -> Option<i32> {
        if self.mode == UtcMode::Fixed {
            Some(self.fixed_off)
        } else if self.mode == UtcMode::AutoLive && !self.tester && self.live_known {
            Some(self.live_off)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct DstBounds {
    year_start: Time,
    year_end: Time,
    dst_start: Time,
    dst_end: Time,
}

#[cfg(test)]
mod tests {
    use crate::clock::{Clock, make_time};
    use crate::types::UtcMode;

    #[test]
    fn ny_close_offsets() {
        let mut clock = Clock::default();
        clock.configure(UtcMode::NyClose, 2.0, true);

        let winter = make_time(2024, 1, 1, 10, 0, 0);
        let summer = make_time(2024, 3, 11, 1, 0, 0);

        assert_eq!(clock.offset_for_server(winter), 7200);
        assert_eq!(clock.offset_for_server(summer), 10800);

        assert_eq!(
            clock.server_to_utc(summer),
            make_time(2024, 3, 10, 22, 0, 0)
        );
    }

    #[test]
    fn cached_dst_matches_reference() {
        let clock = Clock::default();

        let times = [
            make_time(2023, 12, 31, 23, 59, 59),
            make_time(2024, 1, 1, 0, 0, 0),
            make_time(2024, 3, 10, 6, 59, 59),
            make_time(2024, 3, 10, 7, 0, 0),
            make_time(2024, 11, 3, 5, 59, 59),
            make_time(2024, 11, 3, 6, 0, 0),
            make_time(2025, 1, 1, 0, 0, 0),
        ];

        for &utc in times.iter().chain(times.iter().rev()) {
            assert_eq!(Clock::us_dst(utc), clock.us_dst_cached(utc),);
        }
    }
}

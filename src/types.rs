pub type Time = i64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Breakout = 1,
    ZScore,
    Impulse,
    Rsi,
    Streak,
    Orb,
    Vwap,
    Momentum,
    Hour,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Follow,
    Fade,
    ShortOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sizing {
    RiskPercent,
    Leverage,
    FixedLots,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtcMode {
    AutoLive,
    NyClose,
    Fixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewsSource {
    Off,
    File,
    Calendar,
    FileAndCal,
}

#[derive(Debug, Clone, Copy)]
pub struct Bar {
    pub time: Time,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub tick_volume: f64,
    pub spread_points: i32,
}

impl Default for Bar {
    fn default() -> Self {
        Self {
            time: 0,
            open: 0.0,
            high: 0.0,
            low: 0.0,
            close: 0.0,
            tick_volume: 0.0,
            spread_points: -1,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SignalInfo {
    pub direction: i32,
    pub atr: f64,
    pub close: f64,
    pub value: f64,
    pub bar_time_server: Time,
    pub bar_time_utc: Time,
    pub blocked_by: String,
}

impl Family {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Breakout => "breakout",
            Self::ZScore => "zscore",
            Self::Impulse => "impulse",
            Self::Rsi => "rsi",
            Self::Streak => "streak",
            Self::Orb => "orb",
            Self::Vwap => "vwap",
            Self::Momentum => "momentum",
            Self::Hour => "hour",
        }
    }
}

impl Mode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Follow => "follow",
            Self::Fade => "fade",
            Self::ShortOnly => "short",
        }
    }
}

impl Sizing {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RiskPercent => "risk_percent",
            Self::Leverage => "leverage",
            Self::FixedLots => "fixed_lots",
        }
    }
}

impl UtcMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AutoLive => "auto-live",
            Self::NyClose => "ny-close",
            Self::Fixed => "fixed",
        }
    }
}

impl NewsSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::File => "file",
            Self::Calendar => "calendar",
            Self::FileAndCal => "file_and_cal",
        }
    }
}

fn normalize(s: &str) -> impl Iterator<Item = u8> + '_ {
    s.bytes()
        .filter(|&c| !matches!(c, b'_' | b'-' | b' '))
        .map(|c| c.to_ascii_lowercase())
}

fn lookup<E: Copy>(raw: &str, entries: &[(&str, E)]) -> Option<E> {
    entries
        .iter()
        .find(|(name, _)| normalize(raw).eq(normalize(name)))
        .map(|(_, value)| *value)
}

pub fn parse_family(s: &str) -> Option<Family> {
    lookup(
        s,
        &[
            ("breakout", Family::Breakout),
            ("zscore", Family::ZScore),
            ("impulse", Family::Impulse),
            ("rsi", Family::Rsi),
            ("streak", Family::Streak),
            ("orb", Family::Orb),
            ("vwap", Family::Vwap),
            ("momentum", Family::Momentum),
            ("hour", Family::Hour),
            ("1", Family::Breakout),
            ("2", Family::ZScore),
            ("3", Family::Impulse),
            ("4", Family::Rsi),
            ("5", Family::Streak),
            ("6", Family::Orb),
            ("7", Family::Vwap),
            ("8", Family::Momentum),
            ("9", Family::Hour),
        ],
    )
}

pub fn parse_mode(s: &str) -> Option<Mode> {
    lookup(
        s,
        &[
            ("follow", Mode::Follow),
            ("fade", Mode::Fade),
            ("short", Mode::ShortOnly),
            ("shortonly", Mode::ShortOnly),
            ("0", Mode::Follow),
            ("1", Mode::Fade),
            ("2", Mode::ShortOnly),
        ],
    )
}

pub fn parse_sizing(s: &str) -> Option<Sizing> {
    lookup(
        s,
        &[
            ("risk_percent", Sizing::RiskPercent),
            ("risk", Sizing::RiskPercent),
            ("leverage", Sizing::Leverage),
            ("fixed_lots", Sizing::FixedLots),
            ("fixed", Sizing::FixedLots),
            ("0", Sizing::RiskPercent),
            ("1", Sizing::Leverage),
            ("2", Sizing::FixedLots),
        ],
    )
}

pub fn parse_utc_mode(s: &str) -> Option<UtcMode> {
    lookup(
        s,
        &[
            ("auto-live", UtcMode::AutoLive),
            ("auto", UtcMode::AutoLive),
            ("ny-close", UtcMode::NyClose),
            ("ny", UtcMode::NyClose),
            ("fixed", UtcMode::Fixed),
            ("0", UtcMode::AutoLive),
            ("1", UtcMode::NyClose),
            ("2", UtcMode::Fixed),
        ],
    )
}

pub fn parse_news_source(s: &str) -> Option<NewsSource> {
    lookup(
        s,
        &[
            ("off", NewsSource::Off),
            ("file", NewsSource::File),
            ("calendar", NewsSource::Calendar),
            ("file_and_cal", NewsSource::FileAndCal),
            ("both", NewsSource::FileAndCal),
            ("0", NewsSource::Off),
            ("1", NewsSource::File),
            ("2", NewsSource::Calendar),
            ("3", NewsSource::FileAndCal),
        ],
    )
}

use std::fmt;
use std::io::{self, Write};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

static LOG_ENABLED: AtomicBool = AtomicBool::new(true);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum LogLevel {
    Debug = 0,
    #[default]
    Info,
    Warn,
    Error,
    Off,
}

struct LogState {
    level: LogLevel,
    prefix: String,
}

static STATE: Mutex<LogState> = Mutex::new(LogState {
    level: LogLevel::Info,
    prefix: String::new(),
});

pub fn set_log_level(lvl: LogLevel) {
    STATE.lock().unwrap().level = lvl;
    LOG_ENABLED.store(lvl != LogLevel::Off, Ordering::Relaxed);
}

pub fn log_level() -> LogLevel {
    STATE.lock().unwrap().level
}

pub fn set_log_prefix(prefix: &str) {
    let mut state = STATE.lock().unwrap();
    state.prefix.clear();
    state.prefix.push_str(prefix);
}

pub fn log_msg(lvl: LogLevel, msg: impl fmt::Display) {
    if !LOG_ENABLED.load(Ordering::Relaxed) {
        return;
    }

    let state = STATE.lock().unwrap();

    if lvl < state.level || lvl == LogLevel::Off {
        return;
    }

    let tag = match lvl {
        LogLevel::Debug => "DEBUG",
        LogLevel::Info => "INFO ",
        LogLevel::Warn => "WARN ",
        LogLevel::Error => "ERROR",
        LogLevel::Off => return,
    };

    let sep = if state.prefix.is_empty() { "" } else { " " };

    if lvl >= LogLevel::Warn {
        let _ = writeln!(
            io::stderr().lock(),
            "{}{}[{}] QuantXAU: {}",
            state.prefix,
            sep,
            tag,
            msg
        );
    } else {
        let _ = writeln!(
            io::stdout().lock(),
            "{}{}[{}] QuantXAU: {}",
            state.prefix,
            sep,
            tag,
            msg
        );
    }
}

pub fn log_debug(msg: impl fmt::Display) {
    log_msg(LogLevel::Debug, msg);
}

pub fn log_info(msg: impl fmt::Display) {
    log_msg(LogLevel::Info, msg);
}

pub fn log_warn(msg: impl fmt::Display) {
    log_msg(LogLevel::Warn, msg);
}

pub fn log_error(msg: impl fmt::Display) {
    log_msg(LogLevel::Error, msg);
}

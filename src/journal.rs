use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io;

use crate::async_io::CsvSink;
use crate::broker::{Deal, DealEntry, DealReason};
use crate::clock::format_time;
use crate::log::log_warn;
use crate::types::SignalInfo;

#[derive(Debug)]
pub struct Journal {
    trade_file: String,
    sig_file: String,
    trade_on: bool,
    sig_on: bool,

    trade_sink: RefCell<Option<CsvSink>>,
    sig_sink: RefCell<Option<CsvSink>>,
    write_error: RefCell<Option<io::Error>>,
}

impl Default for Journal {
    fn default() -> Self {
        Self {
            trade_file: String::new(),
            sig_file: String::new(),
            trade_on: true,
            sig_on: false,

            trade_sink: RefCell::new(None),
            sig_sink: RefCell::new(None),
            write_error: RefCell::new(None),
        }
    }
}

pub fn csv_safe(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            ',' | '\n' | '\r' | '"' | ';' => ' ',
            _ => c,
        })
        .collect()
}

impl Journal {
    pub fn configure(
        &mut self,
        dir: &str,
        prefix: &str,
        symbol: &str,
        tester: bool,
        trades: bool,
        signals: bool,
        truncate: bool,
    ) {
        if let Err(e) = self.finish() {
            log_warn(format_args!("cannot finish journal: {}", e));
        }
        let mode = if tester { "tester" } else { "live" };

        let sep = if !dir.is_empty() && !dir.ends_with('/') && !dir.ends_with('\\') {
            "/"
        } else {
            ""
        };

        let base = format!("{dir}{sep}{prefix}_{symbol}_{mode}");

        self.trade_file = format!("{base}_trades.csv");
        self.sig_file = format!("{base}_signals.csv");

        self.trade_on = trades;
        self.sig_on = signals;

        if truncate {
            if self.trade_on && File::create(&self.trade_file).is_err() {
                log_warn(format_args!("cannot truncate {}", self.trade_file));
            }

            if self.sig_on && File::create(&self.sig_file).is_err() {
                log_warn(format_args!("cannot truncate {}", self.sig_file));
            }
        }
    }

    pub fn trade_file(&self) -> &str {
        &self.trade_file
    }

    pub fn signal_file(&self) -> &str {
        &self.sig_file
    }

    fn append(&self, sink: &RefCell<Option<CsvSink>>, file: &str, header: &str, line: String) {
        let result = (|| -> io::Result<()> {
            let mut slot = sink.borrow_mut();

            if slot.is_none() {
                let out = OpenOptions::new().create(true).append(true).open(file)?;

                let empty = out.metadata()?.len() == 0;

                let mut writer = CsvSink::new(out);

                if empty {
                    writer.write_row(header.to_owned())?;
                }

                *slot = Some(writer);
            }

            slot.as_mut().unwrap().write_row(line)
        })();

        if let Err(e) = result {
            log_warn(format_args!("cannot write {}: {}", file, e));

            let mut error = self.write_error.borrow_mut();

            if error.is_none() {
                *error = Some(e);
            }
        }
    }

    pub fn signal(&self, s: &SignalInfo, action: &str) {
        if !self.sig_on {
            return;
        }

        let line = format!(
            "{},{},{},{:.5},{:.5},{:.5},{},{}",
            format_time(s.bar_time_server, false),
            format_time(s.bar_time_utc, false),
            s.direction,
            s.close,
            s.atr,
            s.value,
            csv_safe(&s.blocked_by),
            csv_safe(action),
        );

        self.append(
            &self.sig_sink,
            &self.sig_file,
            "bar_server,bar_utc,direction,close,atr,value,blocked_by,action",
            line,
        );
    }

    pub fn deal(&self, d: &Deal) {
        if !self.trade_on {
            return;
        }

        let entry = match d.entry {
            DealEntry::In => "in",
            DealEntry::Out => "out",
            DealEntry::InOut => "inout",
            DealEntry::OutBy => "outby",
        };

        let reason = match d.reason {
            DealReason::Sl => "sl",
            DealReason::Tp => "tp",
            DealReason::StopOut => "stopout",
            DealReason::Expert => "expert",
            DealReason::Other => "other",
        };

        let side = if d.side > 0 { "buy" } else { "sell" };

        let line = format!(
            "{},{},{},{},{},{:.2},{:.5},{:.2},{:.2},{:.2},{},{}",
            format_time(d.time, true),
            d.ticket,
            d.position_id,
            side,
            entry,
            d.volume,
            d.price,
            d.profit,
            d.commission,
            d.swap,
            reason,
            csv_safe(&d.comment),
        );

        self.append(
            &self.trade_sink,
            &self.trade_file,
            concat!(
                "time_server,deal,position,side,entry,volume,",
                "price,profit,commission,swap,reason,comment"
            ),
            line,
        );
    }

    pub fn finish(&self) -> io::Result<()> {
        let trades = self
            .trade_sink
            .borrow_mut()
            .take()
            .map(CsvSink::finish)
            .transpose();

        let signals = self
            .sig_sink
            .borrow_mut()
            .take()
            .map(CsvSink::finish)
            .transpose();

        if let Some(e) = self.write_error.borrow_mut().take() {
            return Err(e);
        }

        trades?;
        signals?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn journal_appends() {
        let dir = std::env::temp_dir().join(format!("xs_journal_test_{}", std::process::id()));

        fs::create_dir_all(&dir).unwrap();

        let mut journal = Journal::default();

        journal.configure(
            dir.to_str().unwrap(),
            "XsTest",
            "XAUUSD",
            true,
            true,
            true,
            true,
        );

        let s = SignalInfo {
            direction: 1,
            blocked_by: String::from("a,b"),
            ..Default::default()
        };

        journal.signal(&s, "x");
        journal.signal(&s, "y");

        journal.finish().unwrap();

        let content = fs::read_to_string(journal.signal_file()).unwrap();

        fs::remove_dir_all(&dir).unwrap();

        assert_eq!(content.lines().count(), 3);
        assert!(content.contains(",a b,x\r\n"));
        assert!(content.contains(",a b,y\r\n"));
    }
}

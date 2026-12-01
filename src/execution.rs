use crate::broker::{Broker, Position, rc};
use crate::log::{log_info, log_warn};

#[derive(Debug, Clone, Copy)]
pub struct Executor {
    magic: i64,
    retries: i32,
    dev: i32,
}

impl Default for Executor {
    fn default() -> Self {
        Self {
            magic: 0,
            retries: 3,
            dev: 30,
        }
    }
}

impl Executor {
    pub fn configure(&mut self, magic: i64, deviation_points: i32, retries: i32) {
        self.magic = magic;
        self.retries = retries.max(1);
        self.dev = deviation_points.max(0);
    }

    fn transient(r: u32) -> bool {
        matches!(
            r,
            rc::REQUOTE
                | rc::PRICE_CHANGED
                | rc::PRICE_OFF
                | rc::TIMEOUT
                | rc::CONNECTION
                | rc::TOO_MANY_REQUESTS
        )
    }

    fn ok(r: u32) -> bool {
        matches!(r, rc::DONE | rc::DONE_PARTIAL | rc::PLACED)
    }

    pub fn norm<B: Broker + ?Sized>(&self, broker: &B, price: f64) -> f64 {
        let s = broker.symbol();
        let scale = 10.0_f64.powf(f64::from(s.digits));

        let p = if s.tick_size > 0.0 {
            (price / s.tick_size).round() * s.tick_size
        } else {
            price
        };

        (p * scale).round() / scale
    }

    pub fn min_stop_distance<B: Broker + ?Sized>(&self, broker: &B) -> f64 {
        let s = broker.symbol();

        f64::from(s.stops_level.max(s.freeze_level)) * s.point
    }

    pub fn spread_price<B: Broker + ?Sized>(&self, broker: &B) -> f64 {
        match broker.tick() {
            Some(t) => t.ask - t.bid,
            None => f64::INFINITY,
        }
    }

    pub fn own_position<B: Broker + ?Sized>(&self, broker: &B) -> Option<Position> {
        let sym = &broker.symbol().name;

        broker
            .positions()
            .iter()
            .find(|p| p.symbol.as_str() == sym.as_str() && p.magic == self.magic)
            .cloned()
    }

    pub fn foreign_position_on_symbol<B: Broker + ?Sized>(&self, broker: &B) -> bool {
        let sym = &broker.symbol().name;

        broker
            .positions()
            .iter()
            .any(|p| p.symbol.as_str() == sym.as_str() && p.magic != self.magic)
    }

    pub fn open<B: Broker + ?Sized>(
        &self,
        broker: &mut B,
        dir: i32,
        lots: f64,
        sl_dist: f64,
        tp_dist: f64,
        cmt: &str,
    ) -> Option<(f64, bool)> {
        for a in 0..self.retries {
            let Some(t) = broker.tick() else {
                broker.sleep_ms(200);
                continue;
            };

            let price = if dir > 0 { t.ask } else { t.bid };

            let minimum = self.min_stop_distance(broker) + (t.ask - t.bid);

            let sg = sl_dist.max(minimum);
            let tg = tp_dist.max(minimum);

            let sl = self.norm(broker, if dir > 0 { price - sg } else { price + sg });

            let tp = self.norm(broker, if dir > 0 { price + tg } else { price - tg });

            let r = broker.market_order(dir, lots, price, sl, tp, self.dev, self.magic, cmt);

            if Self::ok(r.retcode) {
                let fill = if r.price > 0.0 { r.price } else { price };

                return Some((fill, false));
            }

            log_warn(format_args!(
                "open attempt {} failed rc={} {}",
                a + 1,
                r.retcode,
                r.message,
            ));

            if r.retcode == rc::INVALID_STOPS {
                let r2 = broker.market_order(dir, lots, price, 0.0, 0.0, self.dev, self.magic, cmt);

                if Self::ok(r2.retcode) {
                    let fill = if r2.price > 0.0 { r2.price } else { price };

                    log_warn(
                        "position opened WITHOUT stops - \
                        stops will be attatched immediately",
                    );

                    return Some((fill, true));
                }
            }

            if !Self::transient(r.retcode) {
                return None;
            }

            broker.sleep_ms(250);
        }

        None
    }

    pub fn ensure_stops<B: Broker + ?Sized>(
        &self,
        broker: &mut B,
        p: &Position,
        sl_dist: f64,
        tp_dist: f64,
    ) -> bool {
        let dir = p.dir;

        if dir != 1 && dir != -1 {
            return false;
        }

        let mut want_sl = self.norm(
            broker,
            if dir > 0 {
                p.open_price - sl_dist
            } else {
                p.open_price + sl_dist
            },
        );

        let mut want_tp = self.norm(
            broker,
            if dir > 0 {
                p.open_price + tp_dist
            } else {
                p.open_price - tp_dist
            },
        );

        let s = broker.symbol();
        let tol = s.tick_size.max(s.point) * 1.5;

        if p.sl > 0.0
            && p.tp > 0.0
            && (p.sl - want_sl).abs() <= tol
            && (p.tp - want_tp).abs() <= tol
        {
            return true;
        }

        let Some(now) = broker.tick() else {
            return false;
        };

        let minimum = self.min_stop_distance(broker);

        if dir > 0 {
            if now.bid <= want_sl {
                return self.close(broker, p.ticket, "stop already crossed");
            }

            if now.bid >= want_tp {
                return self.close(broker, p.ticket, "target already crossed");
            }

            want_sl = want_sl.min(self.norm(broker, now.bid - minimum - tol));

            want_tp = want_tp.max(self.norm(broker, now.bid + minimum + tol));
        } else {
            if now.ask >= want_sl {
                return self.close(broker, p.ticket, "stop already crossed");
            }

            if now.ask <= want_tp {
                return self.close(broker, p.ticket, "target already crossed");
            }

            want_sl = want_sl.max(self.norm(broker, now.ask + minimum + tol));

            want_tp = want_tp.min(self.norm(broker, now.ask - minimum - tol));
        }

        for a in 0..self.retries {
            let r = broker.modify(p.ticket, want_sl, want_tp);

            if Self::ok(r.retcode) || r.retcode == rc::NO_CHANGES {
                return true;
            }

            log_warn(format_args!(
                "modify attmpt {} failed rc={} {}",
                a + 1,
                r.retcode,
                r.message,
            ));

            if !Self::transient(r.retcode) {
                break;
            }

            broker.sleep_ms(250);
        }

        false
    }

    pub fn close<B: Broker + ?Sized>(&self, broker: &mut B, ticket: u64, why: &str) -> bool {
        for a in 0..self.retries {
            let exists = broker.positions().iter().any(|p| p.ticket == ticket);

            if !exists {
                return true;
            }

            let r = broker.close(ticket, self.dev, why);

            if Self::ok(r.retcode) || r.retcode == rc::POSITION_CLOSED {
                log_info(format_args!("closed #{} ({})", ticket, why,));

                return true;
            }

            log_warn(format_args!(
                "close attempt {} failed rc={} {}",
                a + 1,
                r.retcode,
                r.message,
            ));

            if !Self::transient(r.retcode) && r.retcode != rc::MARKET_CLOSED {
                return false;
            }

            broker.sleep_ms(300);
        }

        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retcode_classification() {
        assert!(Executor::ok(rc::DONE));
        assert!(Executor::ok(rc::DONE_PARTIAL));
        assert!(Executor::ok(rc::PLACED));

        assert!(Executor::transient(rc::TIMEOUT));
        assert!(Executor::transient(rc::REQUOTE));

        assert!(!Executor::ok(rc::ERROR));
        assert!(!Executor::transient(rc::INVALID_STOPS));
        assert!(!Executor::transient(rc::NO_MONEY));
    }
}

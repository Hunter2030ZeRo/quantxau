use std::env;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Instant;

use rayon::prelude::*;
use rayon::{ThreadPool, ThreadPoolBuilder};

use quantxau::broker::{Broker, MarginMode};
use quantxau::clock::{DAY, format_time, parse_time};
use quantxau::config::{Config, apply_config_kv, dump_config, load_config_file};
use quantxau::data::{LoadReport, load_bars_csv, synthetic_bars};
use quantxau::log::{LogLevel, log_error, log_info, log_warn, set_log_level, set_log_prefix};
use quantxau::market_features::MarketFeatures;
use quantxau::sim_broker::{SimBroker, SimConfig};
use quantxau::smooth_bank::SmoothBank;
use quantxau::strategy::XauScalp;
use quantxau::types::{Bar, Family, Time};

struct Args {
    data_path: Option<String>,
    config_path: Option<String>,
    equity_csv: Option<String>,
    symbol: String,
    sets: Vec<String>,

    synthetic_days: i32,
    seed: u64,

    balance: f64,
    account_leverage: f64,
    spread_points: i32,
    stops_level: i32,

    sim_commission: f64,
    sim_slippage: f64,
    sim_stop_slippage: f64,

    netting: bool,
    from: Option<Time>,
    to: Option<Time>,
    log_level: LogLevel,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            data_path: None,
            config_path: None,
            equity_csv: None,
            symbol: String::from("XAUUSD"),
            sets: Vec::new(),

            synthetic_days: 0,
            seed: 42,

            balance: 10000.0,
            account_leverage: 100.0,
            spread_points: 25,
            stops_level: 0,

            sim_commission: -1.0,
            sim_slippage: -1.0,
            sim_stop_slippage: -1.0,

            netting: false,
            from: None,
            to: None,
            log_level: LogLevel::Info,
        }
    }
}

fn usage() {
    println!(concat!(
        "usage: backtest (--data FILE.csv | --synthetic DAYS) [options]\n",
        "  --config FILE\n",
        "  --set KEY=VALUE\n",
        "  --from YYYY.MM.DD\n",
        "  --to YYYY.MM.DD\n",
        "  --symbol NAME\n",
        "  --balance N\n",
        "  --account-leverage N\n",
        "  --spread-points N\n",
        "  --sim-commission N\n",
        "  --sim-slippage USD\n",
        "  --sim-stop-slip USD\n",
        "  --stops-level PTS\n",
        "  --netting\n",
        "  --seed N\n",
        "  --equity-csv FILE\n",
        "  --log debug|info|warn|error|off"
    ));
}

fn parse_num<T: FromStr>(key: &str, value: &str) -> Result<T, String> {
    value
        .parse::<T>()
        .map_err(|_| format!("bad number for {}", key))
}

fn parse_double(key: &str, value: &str) -> Result<f64, String> {
    let n = parse_num::<f64>(key, value)?;

    if !n.is_finite() {
        return Err(format!("bad number for {}", key));
    }

    Ok(n)
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut result = Args::default();
    let mut args = env::args().skip(1);

    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("missing value for {}", arg))
        };

        match arg.as_str() {
            "-h" | "--help" => return Ok(None),

            "--data" => {
                result.data_path = Some(value()?);
            }
            "--config" => {
                result.config_path = Some(value()?);
            }
            "--equity-csv" => {
                result.equity_csv = Some(value()?);
            }
            "--symbol" => {
                result.symbol = value()?;
            }
            "--set" => {
                result.sets.push(value()?);
            }
            "--synthetic" => {
                result.synthetic_days = parse_num(&arg, &value()?)?;
            }
            "--seed" => {
                result.seed = parse_num(&arg, &value()?)?;
            }
            "--balance" => {
                result.balance = parse_double(&arg, &value()?)?;
            }
            "--account-leverage" => {
                result.account_leverage = parse_double(&arg, &value()?)?;
            }
            "--spread-points" => {
                result.spread_points = parse_num(&arg, &value()?)?;
            }
            "--stops-level" => {
                result.stops_level = parse_num(&arg, &value()?)?;
            }
            "--sim-commission" => {
                result.sim_commission = parse_double(&arg, &value()?)?;
            }
            "--sim-slippage" => {
                result.sim_slippage = parse_double(&arg, &value()?)?;
            }
            "--sim-stop-slip" => {
                result.sim_stop_slippage = parse_double(&arg, &value()?)?;
            }
            "--netting" => {
                result.netting = true;
            }
            "--from" | "--to" => {
                let time = parse_time(&value()?).ok_or_else(|| format!("bad date for {}", arg))?;

                if arg == "--from" {
                    result.from = Some(time);
                } else {
                    result.to = Some(time);
                }
            }
            "--log" => {
                result.log_level = match value()?.as_str() {
                    "debug" => LogLevel::Debug,
                    "info" => LogLevel::Info,
                    "warn" => LogLevel::Warn,
                    "error" => LogLevel::Error,
                    "off" => LogLevel::Off,
                    _ => return Err("invalid log level".into()),
                };
            }
            _ => {
                return Err(format!("unknown option {}", arg));
            }
        }
    }

    if result.data_path.is_some() == (result.synthetic_days > 0) {
        return Err("specify either --data or --synthetic".into());
    }

    if result.balance <= 0.0
        || result.account_leverage <= 0.0
        || result.spread_points < 0
        || result.stops_level < 0
        || result.synthetic_days < 0
    {
        return Err("invalid account or simulation parameters".into());
    }

    Ok(Some(result))
}

fn make_grid(base: &Config) -> Result<Vec<Config>, String> {
    const ATR_PERIODS: [i32; 4] = [14, 30, 45, 60];

    let (periods, thresholds) = match base.signal.family {
        Family::Rsi => (
            [5, 7, 9, 11, 14, 18, 21, 28],
            [5.0, 10.0, 15.0, 20.0, 25.0, 30.0, 35.0, 40.0],
        ),

        Family::ZScore => (
            [5, 7, 10, 14, 20, 30, 45, 60],
            [0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 2.5, 3.0],
        ),

        _ => {
            return Err("grid requires RSI or ZScore".to_string());
        }
    };

    let mut configs = Vec::with_capacity(256);

    for atr_period in ATR_PERIODS {
        for period in periods {
            for threshold in thresholds {
                let mut cfg = base.clone();

                cfg.signal.atr_period = atr_period;

                match cfg.signal.family {
                    Family::Rsi => {
                        cfg.signal.rsi_period = period;
                        cfg.signal.rsi_low = threshold;
                        cfg.signal.lookback = 7;
                    }

                    Family::ZScore => {
                        cfg.signal.lookback = period;
                        cfg.signal.threshold = threshold;
                        cfg.signal.rsi_period = 7;
                    }

                    _ => unreachable!(),
                }

                configs.push(cfg);
            }
        }
    }

    Ok(configs)
}

fn run_one<'a, R>(
    mut broker: SimBroker<'a>,
    cfg: Config,
    log_enabled: bool,
    smooth_bank: Option<&'a SmoothBank<'_>>,
    summarize: impl FnOnce(&SimBroker<'_>, &XauScalp) -> R,
) -> Result<R, String> {
    let mut ea = XauScalp::new(cfg, None);

    ea.init(&broker).map_err(|e| e.to_string())?;

    if let Some(bank) = smooth_bank {
        let (atr, ema, rsi) = ea.smooth_keys();

        broker.set_smooth_bank(bank, atr, ema, rsi);
    }

    for i in 1..broker.size() {
        if log_enabled {
            set_log_prefix(&format_time(broker.bars()[i].time, false));
        }

        broker.begin_bar(i);
        ea.on_tick(&mut broker);
        broker.end_bar(i);
        ea.process_deals(&mut broker);
    }

    broker.close_all("end of test");
    ea.process_deals(&mut broker);
    ea.deinit();

    ea.journal().finish().map_err(|e| e.to_string())?;

    Ok(summarize(&broker, &ea))
}

fn run_batch<C, R, F>(pool: &ThreadPool, bars: &[Bar], configs: Vec<C>, run: F) -> Vec<R>
where
    C: Send,
    R: Send,
    F: Fn(&[Bar], C) -> R + Send + Sync,
{
    pool.install(|| configs.into_par_iter().map(|cfg| run(bars, cfg)).collect())
}

fn run(args: Args) -> Result<(), (u8, String)> {
    let log_enabled = args.log_level != LogLevel::Off;
    set_log_level(args.log_level);

    let run_start = Instant::now();
    let timings = env::var_os("QUANTXAU_TIMINGS").is_some();

    let mut cfg = Config::default();

    if let Some(path) = &args.config_path {
        load_config_file(path, &mut cfg).map_err(|e| (2, e))?;
    }

    for kv in &args.sets {
        let (key, value) = kv
            .split_once('=')
            .ok_or_else(|| (2, format!("--set {}: expected KEY=VALUE", kv)))?;

        apply_config_kv(key, value, &mut cfg).map_err(|e| (2, format!("--set {}: {}", kv, e)))?;
    }

    let data_start = Instant::now();

    let mut bars = if args.synthetic_days > 0 {
        let bars = synthetic_bars(args.synthetic_days, args.seed, 2000.0);

        log_info(format_args!(
            "synthetic data: {} bars ({} days, seed {}) \
             - smoke test only",
            bars.len(),
            args.synthetic_days,
            args.seed,
        ));

        bars
    } else {
        let path = args
            .data_path
            .as_deref()
            .ok_or_else(|| (2, "missing data path".into()))?;

        let mut bars = Vec::new();
        let mut rep = LoadReport::default();

        if !load_bars_csv(path, &mut bars, &mut rep) {
            return Err((1, format!("no bars loaded: {}", rep.first_error)));
        }

        log_info(format_args!(
            "loaded {} bars from {} \
             (rows {}, skipped {}, dup {}, unsorted {})",
            rep.loaded, path, rep.rows, rep.skipped, rep.duplicates, rep.unsorted,
        ));

        if rep.skipped > 1 {
            log_warn(format_args!("first skipped line: {}", rep.first_error,));
        }

        bars
    };

    bars.retain(|b| {
        args.from.is_none_or(|t| b.time >= t) && args.to.is_none_or(|t| b.time < t + DAY)
    });

    let data_elapsed = data_start.elapsed();
    let init_start = Instant::now();

    if bars.len() < 2000 {
        return Err((
            1,
            format!("need at least 2000 M1 bars, have {}", bars.len()),
        ));
    }

    let mut sc = SimConfig::default();

    sc.symbol.name = args.symbol;
    sc.symbol.stops_level = args.stops_level;

    sc.initial_balance = args.balance;
    sc.account_leverage = args.account_leverage;
    sc.default_spread_points = args.spread_points;

    sc.commission_per_million = if args.sim_commission >= 0.0 {
        args.sim_commission
    } else {
        cfg.commission_per_million
    };

    sc.slippage_usd = if args.sim_slippage >= 0.0 {
        args.sim_slippage
    } else {
        cfg.slippage_usd
    };

    sc.stop_slippage_usd = if args.sim_stop_slippage >= 0.0 {
        args.sim_stop_slippage
    } else {
        cfg.stop_slippage_usd
    };

    sc.margin_mode = if args.netting {
        MarginMode::Netting
    } else {
        MarginMode::Hedging
    };

    let log_trades = cfg.log_trades;
    let log_signals = cfg.log_signals;

    if std::env::var_os("QUANTXAU_BATCH").is_some() {
        if log_trades || log_signals || log_enabled {
            return Err((
                2,
                "batch mode requires LogTrades=false, \
                 LogSignals=false and --log off"
                    .to_string(),
            ));
        }

        let prep_start = Instant::now();

        let features = match std::env::var("QUANTXAU_FEATURES").ok().as_deref() {
            Some("scalar") => Some(
                MarketFeatures::build(&bars, false)
                    .ok_or_else(|| (3, "scalar preprocessing failed".to_string()))?,
            ),

            Some("simd") => Some(
                MarketFeatures::build(&bars, true)
                    .ok_or_else(|| (3, "SIMD unavailable or invalid data".to_string()))?,
            ),

            None | Some("off") => None,

            Some(_) => {
                return Err((3, "invalid QUANTXAU_FEATURES value".to_string()));
            }
        };

        println!(
            "Feature preparation: {:.3} ms",
            prep_start.elapsed().as_secs_f64() * 1000.0,
        );
        let configs = if std::env::var_os("QUANTXAU_GRID").is_some() {
            make_grid(&cfg).map_err(|e| (3, e))?
        } else {
            vec![cfg.clone(); 256]
        };

        let jobs = configs.len();

        let smooth_mode = std::env::var("QUANTXAU_SMOOTH").unwrap_or_else(|_| "off".to_string());

        let smooth_start = Instant::now();

        let smooth_bank = match smooth_mode.as_str() {
            "off" => None,

            "scalar" | "simd" => {
                let features = features
                    .as_ref()
                    .ok_or_else(|| (3, "market features are required".to_string()))?;

                let keys = configs.iter().flat_map(|cfg| {
                    let (atr, ema, rsi) = cfg.signal.smooth_keys();

                    std::iter::once(atr).chain(ema).chain(rsi)
                });

                Some(
                    SmoothBank::build(features, keys, smooth_mode == "simd")
                        .map_err(|e| (3, e.to_string()))?,
                )
            }

            _ => {
                return Err((3, "invalid QUANTXAU_SMOOTH".to_string()));
            }
        };

        println!(
            "Smooth preparation: {:.3} ms",
            smooth_start.elapsed().as_secs_f64() * 1000.0,
        );

        if let Some(bank) = smooth_bank.as_ref() {
            let stats = bank.stats();

            println!("Unique indicators : {}", stats.unique_keys);
            println!("Scalar series     : {}", stats.scalar_series);
            println!("SIMD batches      : {}", stats.simd_batches);
            println!("SIMD series       : {}", stats.simd_series());
        }

        let execute = |bars: &[Bar], cfg: Config| {
            let mut broker = SimBroker::new(bars, sc.clone());

            broker.set_record_curve(false);

            if let Some(features) = features.as_ref() {
                broker.set_features(features);
            }

            run_one(broker, cfg, false, smooth_bank.as_ref(), |broker, _ea| {
                broker.equity()
            })
        };

        if std::env::var_os("QUANTXAU_SMOOTH_ONLY").is_some() {
            return Ok(());
        }

        // Serial baseline
        let serial_configs = configs.clone();
        let start = Instant::now();

        let serial = serial_configs
            .into_iter()
            .map(|cfg| execute(&bars, cfg))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| (3, e))?;

        let serial_time = start.elapsed();

        println!("\n============ Batch Performance ============");
        println!("Jobs: {jobs}");
        println!("Bars per job: {}", bars.len());

        println!("Serial: {:.3} ms", serial_time.as_secs_f64() * 1000.0,);

        // Parallel execution
        let max_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);

        let mut thread_counts = vec![1, 2, 4, 8, 16, 32];

        thread_counts.push(max_threads);
        thread_counts.sort_unstable();
        thread_counts.dedup();
        thread_counts.retain(|&n| n <= max_threads);

        for threads in thread_counts {
            let pool = ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .map_err(|e| (3, e.to_string()))?;

            let parallel_configs = configs.clone();

            let start = Instant::now();

            let parallel = run_batch(&pool, &bars, parallel_configs, &execute)
                .into_iter()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| (3, e))?;

            let elapsed = start.elapsed();

            // Validate deterministic execution.
            assert_eq!(serial, parallel);

            let speedup = serial_time.as_secs_f64() / elapsed.as_secs_f64();

            let efficiency = speedup / threads as f64 * 100.0;

            let throughput = jobs as f64 / elapsed.as_secs_f64();

            println!(
                "{threads:>2} threads: {:>9.3} ms | \
                 {:>6.2}x | {:>5.1}% efficiency | \
                 {:>8.1} backtests/s",
                elapsed.as_secs_f64() * 1000.0,
                speedup,
                efficiency,
                throughput,
            );
        }

        return Ok(());
    }

    let mut broker = SimBroker::new(&bars, sc);

    broker.set_record_curve(args.equity_csv.is_some());

    set_log_prefix(&format_time(broker.server_time(), false));

    log_info(format_args!("config: {}", dump_config(&cfg)));

    let mut ea = XauScalp::new(cfg, None);

    ea.init(&broker).map_err(|e| (3, e))?;

    let init_elapsed = init_start.elapsed();
    let loop_start = Instant::now();

    for i in 1..broker.size() {
        if log_enabled {
            set_log_prefix(&format_time(broker.bars()[i].time, false));
        }

        broker.begin_bar(i);

        ea.on_tick(&mut broker);

        broker.end_bar(i);

        ea.process_deals(&mut broker);
    }

    let loop_elapsed = loop_start.elapsed();

    broker.close_all("end of test");

    ea.process_deals(&mut broker);
    ea.deinit();

    ea.journal().finish().map_err(|e| (1, e.to_string()))?;

    set_log_prefix("");

    print_report(&broker, &ea, args.balance, log_trades, log_signals);

    if let Some(path) = &args.equity_csv {
        write_equity_curve(&broker, path).map_err(|e| (1, e.to_string()))?;

        println!("equity curve     : {}", path);
    }

    if timings {
        eprintln!("\n============ Performance ============");

        eprintln!(
            "Data preparation : {:.3} ms",
            data_elapsed.as_secs_f64() * 1000.0,
        );

        eprintln!(
            "Initialization   : {:.3} ms",
            init_elapsed.as_secs_f64() * 1000.0,
        );

        eprintln!(
            "Backtest loop    : {:.3} ms",
            loop_elapsed.as_secs_f64() * 1000.0,
        );

        eprintln!(
            "Total run        : {:.3} ms",
            run_start.elapsed().as_secs_f64() * 1000.0,
        );
    }

    Ok(())
}

fn print_report(
    broker: &SimBroker,
    ea: &XauScalp,
    balance: f64,
    log_trades: bool,
    log_signals: bool,
) {
    let s = broker.stats();
    let bars = broker.bars();

    let ret = (s.final_equity / balance - 1.0) * 100.0;

    let win_rate = if s.trades > 0 {
        100.0 * f64::from(s.wins) / f64::from(s.trades)
    } else {
        0.0
    };

    let avg_trade = if s.trades > 0 {
        s.net / f64::from(s.trades)
    } else {
        0.0
    };

    let score = if s.trades < 30 {
        0.0
    } else {
        s.net / s.max_dd_pct.max(1.0)
    };

    println!("\n================ XauScalp backtest ================");

    println!(
        "period           : {} -> {} ({} bars)",
        format_time(bars.first().unwrap().time, false),
        format_time(bars.last().unwrap().time, false),
        bars.len(),
    );

    println!(
        "signals / blocked: {} / {}   opened: {}",
        ea.signals_seen(),
        ea.signals_blocked(),
        ea.opened(),
    );

    println!(
        "trades           : {}  (win {} / loss {}, win rate {:.1}%)",
        s.trades, s.wins, s.losses, win_rate,
    );

    println!(
        "exits            : tp {}  sl {}  expert/time {}  stopout {}",
        s.exits_tp, s.exits_sl, s.exits_expert, s.exits_stopout,
    );

    println!(
        "net profit       : {:.2}  ({:.2}%)   commission {:.2}",
        s.net, ret, s.commission,
    );

    println!(
        "profit factor    : {:.3}   avg trade {:.2}",
        s.profit_factor(),
        avg_trade,
    );

    println!(
        "max drawdown     : {:.2} ({:.2}%)   max consec. losses {}",
        s.max_dd_abs, s.max_dd_pct, s.max_consec_losses,
    );

    println!("final equity     : {:.2}", s.final_equity);
    println!("OnTester score   : {:.4}", score);

    if ea.risk().halted() {
        println!("HALTED           : {}", ea.risk().halt_reason(),);
    }

    if log_trades {
        println!("trade journal    : {}", ea.journal().trade_file(),);
    }

    if log_signals {
        println!("signal journal   : {}", ea.journal().signal_file(),);
    }
}

fn write_equity_curve(broker: &SimBroker, path: &str) -> std::io::Result<()> {
    let file = File::create(path)?;
    let mut writer = BufWriter::new(file);

    writeln!(writer, "time_server,equity")?;

    let curve = broker.equity_curve();

    for &(time, equity) in curve.iter().step_by(60) {
        writeln!(writer, "{},{}", format_time(time, false), equity,)?;
    }

    if let Some(&(time, equity)) = curve.last() {
        writeln!(writer, "{},{}", format_time(time, false), equity,)?;
    }

    writer.flush()
}

fn run_entry(args: Args) -> Result<(), (u8, String)> {
    if env::var_os("QUANTXAU_ASYNC_IO").is_none() {
        return run(args);
    }

    #[cfg(feature = "async-io")]
    {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .map_err(|e| (3, e.to_string()))?;

        runtime.block_on(async {
            tokio::task::spawn_blocking(move || run(args))
                .await
                .map_err(|e| (3, e.to_string()))?
        })
    }

    #[cfg(not(feature = "async-io"))]
    {
        Err((2, "async I/O is disabled in this build".into()))
    }
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(args)) => args,

        Ok(None) => {
            usage();
            return ExitCode::SUCCESS;
        }

        Err(e) => {
            eprintln!("{}", e);
            usage();

            return ExitCode::from(2);
        }
    };

    match run_entry(args) {
        Ok(()) => ExitCode::SUCCESS,

        Err((code, message)) => {
            log_error(&message);
            ExitCode::from(code)
        }
    }
}

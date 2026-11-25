//! `decompile_fuzz`: run the decompiler's robustness fuzzer. See the README.

use decompile_fuzz::{Corpus, Strategy, minimize, run};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: decompile_fuzz [--strategy NAME]... [--seeds N] [--start SEED] \
                     [--seconds S] [--repro STRATEGY:SEED]\n\
                     strategies: consts data mutate bytes smith (default: all)";

fn main() {
    let mut strategies = Vec::new();
    let mut seeds: u64 = 1000;
    let mut start: u64 = 0;
    let mut seconds: Option<u64> = None;
    let mut repro: Option<(Strategy, u64)> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| exit(USAGE));
        match arg.as_str() {
            "--strategy" => {
                let name = value();
                strategies.push(Strategy::parse(&name).unwrap_or_else(|| exit(USAGE)));
            }
            "--seeds" => seeds = value().parse().unwrap_or_else(|_| exit(USAGE)),
            "--start" => start = value().parse().unwrap_or_else(|_| exit(USAGE)),
            "--seconds" => seconds = Some(value().parse().unwrap_or_else(|_| exit(USAGE))),
            "--repro" => {
                let v = value();
                let (name, seed) = v.split_once(':').unwrap_or_else(|| exit(USAGE));
                repro = Some((
                    Strategy::parse(name).unwrap_or_else(|| exit(USAGE)),
                    seed.parse().unwrap_or_else(|_| exit(USAGE)),
                ));
            }
            _ => exit(USAGE),
        }
    }
    if strategies.is_empty() {
        strategies = Strategy::ALL.to_vec();
    }

    let corpus = Corpus::load().unwrap_or_else(|e| exit(&e));
    let out_dir = decompile_fuzz::workspace().join("target/decompile_fuzz");
    std::fs::create_dir_all(&out_dir).expect("an output directory");

    if std::env::var_os("DECOMPILE_FUZZ_DUMP").is_some()
        && let Some((strategy, seed)) = repro
    {
        // Write the input before running it, for a case that takes the process down.
        let path = out_dir.join(format!("{}-{seed}.input.wasm", strategy.name()));
        if let Some(wasm) = decompile_fuzz::input(&corpus, strategy, seed) {
            std::fs::write(&path, wasm).expect("writing the input");
            eprintln!("input: {}", path.display());
        }
    }

    let plan: Vec<(Strategy, Vec<u64>)> = match repro {
        Some((strategy, seed)) => vec![(strategy, vec![seed])],
        None => strategies
            .iter()
            .map(|s| (*s, (start..start + seeds).collect()))
            .collect(),
    };
    // With a time budget, split it between the strategies.
    let share = seconds.map(|s| Duration::from_secs(s) / plan.len() as u32);

    let mut failures = 0;
    for (strategy, seeds) in plan {
        let begun = Instant::now();
        let mut stats = decompile_fuzz::Stats::default();
        let found = run(
            &corpus,
            strategy,
            seeds.into_iter(),
            share.map(|d| begun + d),
            &mut stats,
        );
        println!(
            "{:7} {:6} cases in {:6.1}s: {} decompiled, {} refused, {} not generated, {} failing",
            strategy.name(),
            stats.cases,
            begun.elapsed().as_secs_f64(),
            stats.decompiled,
            stats.refused,
            stats.skipped,
            stats.failed,
        );
        for f in &found {
            failures += 1;
            println!(
                "  FAIL --repro {}:{} (from {}, {} dictionary): {}",
                f.strategy.name(),
                f.seed,
                f.origin,
                if f.with_dictionary { "with" } else { "without" },
                f.failure.summary(),
            );
            let dict = f.with_dictionary.then_some(corpus.dictionary);
            let small = minimize(f, dict);
            let path = out_dir.join(format!("{}-{}.wasm", f.strategy.name(), f.seed));
            std::fs::write(&path, &small).expect("writing a failing input");
            println!(
                "       input ({} bytes, minimized from {}): {}",
                small.len(),
                f.wasm.len(),
                path.display()
            );
        }
    }
    std::process::exit(if failures == 0 { 0 } else { 1 });
}

fn exit(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(2)
}

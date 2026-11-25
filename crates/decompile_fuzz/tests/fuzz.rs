//! A short fuzz run, for `cargo test`. The `decompile_fuzz` binary runs longer ones.
//!
//! Needs the release sequences built, as the round-trip tests do:
//! `cargo build --release --target wasm32v1-none -p bench -p example -p interp --features wasm`.

use decompile_fuzz::{Corpus, Stats, Strategy, run};

/// Seeds per strategy: enough to exercise each, few enough for CI.
const SEEDS: u64 = 150;

#[test]
fn the_decompiler_survives_a_short_fuzz_run() {
    let corpus = Corpus::load().unwrap_or_else(|e| panic!("{e}"));
    let mut report = Vec::new();
    for strategy in Strategy::ALL {
        let mut stats = Stats::default();
        let found = run(&corpus, strategy, 0..SEEDS, None, &mut stats);
        for f in found {
            report.push(format!(
                "--repro {}:{} ({}, {} dictionary): {}",
                strategy.name(),
                f.seed,
                f.origin,
                if f.with_dictionary { "with" } else { "without" },
                f.failure.summary()
            ));
        }
        assert!(
            stats.decompiled > 0,
            "`{}` decompiled nothing: {stats:?}",
            strategy.name()
        );
    }
    assert!(
        report.is_empty(),
        "the decompiler failed on fuzzed input; reproduce with `cargo run --profile fuzz -p \
         decompile_fuzz -- <flag>`:\n  {}",
        report.join("\n  ")
    );
}

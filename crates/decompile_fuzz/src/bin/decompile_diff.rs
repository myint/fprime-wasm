//! `decompile_diff`: differential fuzzing of the decompiler. See the README.

use decompile_fuzz::diff::{self, Comparison, HOST_SEEDS, Scratch, Sizes};
use fprime_dictionary::Dictionary;
use fprime_wasm::decompile::{self, Options};
use std::path::Path;

const USAGE: &str = "usage: decompile_diff [--rounds N] [--batch N] [--start SEED]";

fn main() {
    let mut rounds: u64 = 1;
    let mut batch: u64 = 24;
    let mut start: u64 = 0;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || -> u64 {
            args.next()
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| exit(USAGE))
        };
        match arg.as_str() {
            "--rounds" => rounds = value(),
            "--batch" => batch = value(),
            "--start" => start = value(),
            _ => exit(USAGE),
        }
    }

    let root = decompile_fuzz::workspace();
    let dictionary = fprime_dictionary::parse(
        &root.join("fprime_dictionary/src/test/RefTopologyDictionary.json"),
    );
    let sizes = Sizes::new(&dictionary);
    let mut failures = 0;
    let mut stack_overflows = 0;
    let mut compared = 0;

    for round in 0..rounds {
        let seeds: Vec<u64> = (start + round * batch..start + (round + 1) * batch).collect();
        let scratch = Scratch::create().unwrap_or_else(|e| exit(&e.to_string()));
        for seed in &seeds {
            std::fs::write(
                scratch.bin(&format!("s{seed}")),
                diff::sequence(&dictionary, *seed),
            )
            .expect("writing a sequence");
        }
        let log = scratch.build().expect("running cargo");

        let mut built = 0;
        for seed in &seeds {
            let original = scratch.module(&format!("s{seed}"));
            if !original.is_file() {
                eprintln!("seed {seed}: the generated sequence did not compile (a generator bug)");
                eprintln!("{}", errors_for(&log, &format!("s{seed}")));
                continue;
            }
            built += 1;
            decompile_into(
                &dictionary,
                &original,
                &scratch.bin(&format!("rt{seed}")),
                *seed,
            );
        }
        let log = scratch.build().expect("running cargo");

        let mut overflows = Vec::new();
        for seed in &seeds {
            let original = scratch.module(&format!("s{seed}"));
            if !original.is_file() {
                continue;
            }
            let recompiled = scratch.module(&format!("rt{seed}"));
            if !recompiled.is_file() {
                failures += 1;
                println!(
                    "FAIL seed {seed}: the decompiled source did not compile: {}\n{}",
                    scratch.bin(&format!("rt{seed}")).display(),
                    errors_for(&log, &format!("rt{seed}"))
                );
                continue;
            }
            let a = std::fs::read(&original).expect("reading");
            let b = std::fs::read(&recompiled).expect("reading");
            compared += 1;
            for host in 0..HOST_SEEDS {
                match diff::classify(&diff::run(&a, &sizes, host), &diff::run(&b, &sizes, host)) {
                    Comparison::Same => {}
                    Comparison::StackOverflow {
                        original,
                        recompiled,
                    } => {
                        overflows.push(Overflow {
                            seed: *seed,
                            host,
                            original,
                            recompiled,
                        });
                        break;
                    }
                    Comparison::Different(difference) => {
                        failures += 1;
                        println!(
                            "FAIL seed {seed} (host {host}): {difference}\n  original: {}\n  \
                             decompiled: {}",
                            scratch.bin(&format!("s{seed}")).display(),
                            scratch.bin(&format!("rt{seed}")).display()
                        );
                        break;
                    }
                }
            }
        }
        let failed = recheck(&scratch, &dictionary, &sizes, &overflows);
        failures += failed;
        stack_overflows += overflows.len() - failed;
        println!(
            "round {round}: seeds {}..{}, {built} built; so far {compared} compared, \
             {failures} failing, {stack_overflows} stack overflows",
            seeds[0],
            seeds[seeds.len() - 1] + 1
        );
        if failures > 0 {
            // Keep the scratch crate as it is, for inspection.
            break;
        }
    }
    std::process::exit(if failures == 0 { 0 } else { 1 });
}

/// Guest stack the recompiled modules that overran theirs are rebuilt with.
const ROOMY_STACK: u32 = 4096;

/// A seed whose recompiled module overran the guest stack where the original did not.
struct Overflow {
    seed: u64,
    host: u64,
    original: usize,
    recompiled: usize,
}

/// Rebuild the recompiled modules that overran the guest stack with more of it, and
/// compare them with the originals again: past the overrun, a difference in what the
/// sequence does would otherwise go unseen. Returns how many of them still differ.
///
/// A decompilation that reads and writes the original's own addresses (`__MEMORY`)
/// cannot be given a bigger stack on its own: the stack would move under those
/// addresses. For those, the original is rebuilt with the bigger stack too, that is
/// decompiled (as `rb<seed>`), and the two are compared instead.
fn recheck(
    scratch: &Scratch,
    dictionary: &Dictionary,
    sizes: &Sizes,
    overflows: &[Overflow],
) -> usize {
    if overflows.is_empty() {
        return 0;
    }
    let absolute = |seed: u64| {
        std::fs::read_to_string(scratch.bin(&format!("rt{seed}")))
            .is_ok_and(|source| source.contains("__MEMORY"))
    };
    // (original, recompiled) bins to compare, both built with the bigger stack except a
    // plain recheck's original.
    let pair = |seed: u64| {
        if absolute(seed) {
            (format!("s{seed}"), format!("rb{seed}"))
        } else {
            (format!("s{seed}"), format!("rt{seed}"))
        }
    };
    let first: Vec<String> = overflows
        .iter()
        .map(|o| {
            if absolute(o.seed) {
                format!("s{}", o.seed)
            } else {
                format!("rt{}", o.seed)
            }
        })
        .collect();
    let mut log = scratch
        .build_with_stack(&first, ROOMY_STACK)
        .expect("running cargo");
    let mut second = Vec::new();
    for o in overflows.iter().filter(|o| absolute(o.seed)) {
        let original = scratch.module_with_stack(&format!("s{}", o.seed));
        if original.is_file() {
            decompile_into(
                dictionary,
                &original,
                &scratch.bin(&format!("rb{}", o.seed)),
                o.seed,
            );
            second.push(format!("rb{}", o.seed));
        }
    }
    if !second.is_empty() {
        log += &scratch
            .build_with_stack(&second, ROOMY_STACK)
            .expect("running cargo");
    }

    let mut failures = 0;
    for o in overflows {
        let Overflow {
            seed,
            host,
            original,
            recompiled,
        } = *o;
        let head = format!(
            "STACK seed {seed} (host {host}): the recompiled module overran the guest stack \
             ({recompiled} bytes at its deepest, the original {original})"
        );
        let (s_bin, r_bin) = pair(seed);
        let s_module = if absolute(seed) {
            scratch.module_with_stack(&s_bin)
        } else {
            scratch.module(&s_bin)
        };
        let r_module = scratch.module_with_stack(&r_bin);
        if !s_module.is_file() || !r_module.is_file() {
            failures += 1;
            let bin = if s_module.is_file() { &r_bin } else { &s_bin };
            println!(
                "FAIL seed {seed}: with a {ROOMY_STACK}-byte stack, {} did not build\n{}",
                scratch.bin(bin).display(),
                errors_for(&log, bin)
            );
            continue;
        }
        let a = std::fs::read(&s_module).expect("reading");
        let b = std::fs::read(&r_module).expect("reading");
        // Hosts on which the original overran its own stack compare as the same, as in
        // the first pass; a rebuild that overruns even this stack is reported, not failed.
        let outcome = (0..HOST_SEEDS).find_map(|host| {
            match diff::classify(&diff::run(&a, sizes, host), &diff::run(&b, sizes, host)) {
                Comparison::Same => None,
                other => Some((host, other)),
            }
        });
        let how = if absolute(seed) {
            format!("built with a {ROOMY_STACK}-byte stack and decompiled again as {r_bin}")
        } else {
            format!("with a {ROOMY_STACK}-byte stack")
        };
        match outcome {
            None => println!("{head}; {how}, it does the same"),
            Some((host, Comparison::StackOverflow { recompiled, .. })) => {
                println!("{head}; {how}, it overran that too (host {host}, {recompiled} bytes)")
            }
            Some((host, Comparison::Different(difference))) => {
                failures += 1;
                println!(
                    "FAIL seed {seed} (host {host}): {how}, {difference}\n  original: {}\n  \
                     decompiled: {}",
                    scratch.bin(&s_bin).display(),
                    scratch.bin(&r_bin).display()
                );
            }
            Some((_, Comparison::Same)) => unreachable!(),
        }
    }
    failures
}

/// Decompile the module at `wasm` into the source file `to`.
fn decompile_into(dictionary: &Dictionary, wasm: &Path, to: &Path, seed: u64) {
    let bytes = std::fs::read(wasm).expect("reading a module");
    let source = decompile::decompile(
        &bytes,
        Some(dictionary),
        None,
        &Options {
            crate_name: "fuzzseq".into(),
            source_name: format!("s{seed}.wasm"),
        },
    )
    .map(|d| decompile::format(&d.source))
    .unwrap_or_else(|e| panic!("seed {seed}: decompile failed: {e:#}"));
    std::fs::write(to, source).expect("writing");
}

/// The compiler's errors that name `bin`.
fn errors_for(log: &str, bin: &str) -> String {
    log.split("\n\n")
        .filter(|chunk| chunk.contains(&format!("src/bin/{bin}.rs")) && chunk.contains("error"))
        .take(3)
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn exit(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(2)
}

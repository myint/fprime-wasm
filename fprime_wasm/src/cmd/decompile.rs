//! `fprime-wasm decompile`: turn a compiled sequence back into Rust.

use super::cli::Decompile;
use super::dictionary;
use anyhow::{Context, Result};
use fprime_test::project::Project;
use fprime_wasm::decompile::{self, Options, Symbols};
use std::path::PathBuf;

pub fn run(args: &Decompile) -> Result<bool> {
    let wasm = std::fs::read(&args.module)
        .with_context(|| format!("could not read {}", args.module.display()))?;

    // Inside a sequence project, its dictionary and crate name are the defaults.
    let cwd = std::env::current_dir().context("could not read the current directory")?;
    let project = Project::find(&cwd).ok();

    let dictionary_path: Option<PathBuf> = match (&args.dictionary, &project) {
        (Some(path), _) => Some(path.clone()),
        (None, Some(project)) => {
            dictionary::existing(project.root()).map(|relative| project.root().join(relative))
        }
        (None, None) => None,
    };
    let dictionary = match &dictionary_path {
        Some(path) => Some(fprime_dictionary::try_parse(path).map_err(|err| anyhow::anyhow!(err))?),
        None => {
            eprintln!(
                "warning: no dictionary: pass --dictionary <path> to name commands, channels \
                 and parameters"
            );
            None
        }
    };

    let crate_name = match (&args.crate_name, &project) {
        (Some(name), _) => name.clone(),
        (None, Some(project)) => project.name()?.replace('-', "_"),
        (None, None) => "sequences".to_string(),
    };

    let source_name = args.module.file_name().map_or_else(
        || args.module.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );

    let symbols = symbols(args, &wasm)?;

    let decompiled = decompile::decompile(
        &wasm,
        dictionary.as_ref(),
        symbols.as_ref(),
        &Options {
            crate_name,
            source_name,
        },
    )?;

    for warning in &decompiled.warnings {
        eprintln!("warning: {warning}");
    }

    let source = decompile::format(&decompiled.source);
    match &args.output {
        Some(path) => {
            std::fs::write(path, &source)
                .with_context(|| format!("could not write {}", path.display()))?;
            eprintln!("wrote {}", path.display());
        }
        None => print!("{source}"),
    }
    Ok(true)
}

/// The symbol file given, or else the module's own: `<module>.sym` beside it, or in the
/// `deps/` directory beside it, which is where `spacewasm link` writes it when Cargo links
/// (Cargo copies only the module up out of `deps/`). A default that does not fit the module
/// is only worth a warning: it may be left over from another build.
fn symbols(args: &Decompile, wasm: &[u8]) -> Result<Option<Symbols>> {
    if let Some(path) = &args.symbols {
        let bytes =
            std::fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
        let symbols = Symbols::parse(&bytes, wasm)
            .with_context(|| format!("could not use the symbol file {}", path.display()))?;
        return Ok(Some(symbols));
    }
    if args.no_symbols {
        return Ok(None);
    }
    let beside = args.module.with_extension("sym");
    let in_deps = args.module.file_name().map(|name| {
        args.module
            .with_file_name("deps")
            .join(name)
            .with_extension("sym")
    });
    let mut refused = Vec::new();
    for path in std::iter::once(beside).chain(in_deps) {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        match Symbols::parse(&bytes, wasm) {
            Ok(symbols) => {
                eprintln!("using the symbol file {}", path.display());
                return Ok(Some(symbols));
            }
            Err(err) => refused.push(format!("{}: {err:#}", path.display())),
        }
    }
    for why in refused {
        eprintln!("warning: not using the symbol file {why}");
    }
    Ok(None)
}

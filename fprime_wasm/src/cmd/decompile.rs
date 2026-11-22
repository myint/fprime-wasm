//! `fprime-wasm decompile`: turn a compiled sequence back into Rust.

use super::cli::Decompile;
use super::dictionary;
use anyhow::{Context, Result};
use fprime_test::project::Project;
use fprime_wasm::decompile::{self, Options};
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

    let decompiled = decompile::decompile(
        &wasm,
        dictionary.as_ref(),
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

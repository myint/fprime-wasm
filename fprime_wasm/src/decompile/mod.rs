//! Turn a compiled sequence back into Rust.
//!
//! A sequence's `.wasm` keeps no names, but it keeps everything the sequence said to the
//! spacecraft: every command is an encoded `Fw::ComBuffer`, every channel and parameter
//! read names its id, every event its message. Read against the deployment's dictionary,
//! those are enough to write the sequence back in the DSL it was written in:
//!
//! ```text
//! (call $cmd (i32.const 512) (i32.const 13))     Ref.dpDemo.Dp(IMMEDIATE, 0, PROC_TYPE_NONE);
//! ```
//!
//! What cannot be lifted — arithmetic on values the module computed, control flow the
//! sequence wrote — is decompiled structurally, and what cannot be followed at all is left
//! as raw memory access and noted at the top of the output.
//!
//! The pipeline:
//!
//! 1. [`module`] reads the binary into structured instruction trees.
//! 2. [`exec`] walks `main` symbolically: [`sym`] values, [`memory`] bytes, library helpers
//!    inlined, branches into the library's own panics dropped, host calls lifted against
//!    the dictionary's [`layout`]s.
//! 3. [`tidy`] rewrites the branch-per-block output into ordinary `if`/`else` and drops
//!    what nothing reads.
//! 4. [`render`] prints it, with Rust types.

mod ast;
mod exec;
mod layout;
mod memory;
mod module;
mod render;
mod sym;
mod symbols;
mod tidy;

#[cfg(test)]
mod tests;

use anyhow::{Context, Result};
use fprime_dictionary::Dictionary;

pub use symbols::Symbols;

pub struct Options {
    /// The crate the sequence imports its dictionary API from: `use <crate>::*;`.
    pub crate_name: String,
    /// What the header says the source was.
    pub source_name: String,
}

pub struct Decompiled {
    pub source: String,
    /// What could not be lifted, also written at the top of `source`.
    pub warnings: Vec<String>,
}

/// `wasm` back into Rust. With its `symbols`, helpers and variables are named as the
/// source named them, and each call says which line of the source made it.
pub fn decompile(
    wasm: &[u8],
    dictionary: Option<&Dictionary>,
    symbols: Option<&Symbols>,
    options: &Options,
) -> Result<Decompiled> {
    let module = module::read(wasm)?;
    let main = *module
        .exports
        .get("main")
        .context("the module exports no `main`; a sequence's entry point is `main`")?;
    if module.function(main).is_none() {
        anyhow::bail!("the module's `main` is an import, not a function it defines");
    }

    let mut exec = exec::Exec::new(&module, dictionary);
    let mut functions = vec![exec.function(main, true)];
    let mut done = std::collections::BTreeSet::from([main]);
    while let Some(next) = exec.ctx.called.iter().copied().find(|f| !done.contains(f)) {
        done.insert(next);
        functions.push(exec.function(next, false));
    }

    let mut ctx = std::mem::take(&mut exec.ctx);
    for f in &mut functions {
        tidy::expand_edges(&mut f.body, &ctx.edges);
        tidy::tidy(&mut f.body, &ctx.calls, &mut ctx.vars, module.memory_bytes);
    }

    let mut warnings: Vec<String> = ctx.warnings.iter().cloned().collect();
    if dictionary.is_none() {
        warnings.insert(
            0,
            "no dictionary was given, so commands, channels and parameters are not named".into(),
        );
    }
    let mut file = render::File::new(
        &ctx.vars,
        &ctx.calls,
        &ctx.bufs,
        options.crate_name.clone(),
        options.source_name.clone(),
        warnings.clone(),
        symbols,
    );
    let source = file.render(&module, &functions, main);
    Ok(Decompiled { source, warnings })
}

/// `source` through `rustfmt`, when there is one to run; otherwise as it is. The
/// decompiler's own layout is valid Rust, just not `rustfmt`'s.
pub fn format(source: &str) -> String {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let child = Command::new("rustfmt")
        .args(["--edition", "2024"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return source.to_string();
    };
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(source.as_bytes()).is_err()
    {
        return source.to_string();
    }
    match child.wait_with_output() {
        Ok(out) if out.status.success() => {
            String::from_utf8(out.stdout).unwrap_or_else(|_| source.to_string())
        }
        _ => source.to_string(),
    }
}

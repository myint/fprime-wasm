//! Differential fuzzing: random sequences in the DSL, compiled, decompiled, compiled
//! again, and run against each other on the interpreter.
//!
//! The robustness strategies only show the decompiler does not crash. This shows its
//! output means what the module did: for each generated sequence, the original module and
//! the recompiled decompilation must have the same conversation with the host, under the
//! same scripted host behaviours.

use crate::{Rng, workspace};
use fprime_dictionary::{Dictionary, FloatKind, IntegerKind, TypeDefinition, TypeName};
use fprime_test::interpreter::{self, Limits, Report, Script};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;

/// Host behaviours each pair of modules is compared under.
pub const HOST_SEEDS: u64 = 12;
/// Host calls before a run is stopped, for sequences that loop.
const MAX_CALLS: usize = 64;

// ---------------------------------------------------------------------------------------
// Generating sequences

/// A random `main` body, against `dictionary`.
pub fn sequence(dictionary: &Dictionary, seed: u64) -> String {
    let mut g = Gen {
        rng: Rng::new(seed),
        dictionary,
        scopes: vec![Vec::new()],
        next_var: 0,
        inputs: BTreeSet::new(),
        outputs: BTreeSet::new(),
    };
    let mut body = String::new();
    if g.rng.below(2) == 0 {
        body.push_str("    set_fail_mode(FailMode::Permissive);\n");
    }
    let n = 1 + g.rng.below(8);
    for _ in 0..n {
        g.stmt(&mut body, 1);
    }

    let mut out = String::from(
        "#![no_std]\n#![no_main]\n\nuse fuzzseq::*;\n\n#[fprime_main]\npub fn main() {\n",
    );
    for port in &g.inputs {
        writeln!(out, "    let in{port} = serial_in!(u32, {port});").unwrap();
    }
    for port in &g.outputs {
        writeln!(out, "    let out{port} = serial_out!(u32, {port});").unwrap();
    }
    out.push_str(&body);
    out.push_str("}\n");
    out
}

struct Gen<'d> {
    rng: Rng,
    dictionary: &'d Dictionary,
    /// Integer variables in scope, innermost block last.
    scopes: Vec<Vec<(String, IntegerKind)>>,
    next_var: usize,
    inputs: BTreeSet<u32>,
    outputs: BTreeSet<u32>,
}

fn int_range(kind: IntegerKind) -> (i128, i128) {
    use IntegerKind::*;
    match kind {
        U8 => (0, u8::MAX.into()),
        I8 => (i8::MIN.into(), i8::MAX.into()),
        U16 => (0, u16::MAX.into()),
        I16 => (i16::MIN.into(), i16::MAX.into()),
        U32 => (0, u32::MAX.into()),
        I32 => (i32::MIN.into(), i32::MAX.into()),
        U64 => (0, u64::MAX.into()),
        I64 => (i64::MIN.into(), i64::MAX.into()),
    }
}

fn rust(kind: IntegerKind) -> &'static str {
    use IntegerKind::*;
    match kind {
        U8 => "u8",
        I8 => "i8",
        U16 => "u16",
        I16 => "i16",
        U32 => "u32",
        I32 => "i32",
        U64 => "u64",
        I64 => "i64",
    }
}

impl Gen<'_> {
    fn indent(out: &mut String, depth: usize) {
        for _ in 0..depth {
            out.push_str("    ");
        }
    }

    fn var(&mut self, kind: IntegerKind) -> String {
        let name = format!("x{}", self.next_var);
        self.next_var += 1;
        self.scopes.last_mut().unwrap().push((name.clone(), kind));
        name
    }

    fn any_var(&mut self) -> Option<(String, IntegerKind)> {
        let vars: Vec<_> = self.scopes.iter().flatten().cloned().collect();
        if vars.is_empty() {
            None
        } else {
            Some(vars[self.rng.below(vars.len())].clone())
        }
    }

    fn int_literal(&mut self, kind: IntegerKind) -> String {
        let (lo, hi) = int_range(kind);
        let v: i128 = match self.rng.below(4) {
            0 => lo,
            1 => hi,
            2 => (self.rng.below(5) as i128).clamp(lo, hi),
            _ => {
                let span = (hi - lo) as u128 + 1;
                lo + (u128::from(self.rng.next_u64()) % span) as i128
            }
        };
        format!("{v}{}", rust(kind))
    }

    fn int_expr(&mut self, kind: IntegerKind) -> String {
        match self.any_var() {
            Some((name, from)) if self.rng.below(2) == 0 => {
                if from == kind {
                    name
                } else {
                    format!("({name} as {})", rust(kind))
                }
            }
            _ => self.int_literal(kind),
        }
    }

    fn string(&mut self, size: u32, top: bool) -> String {
        let len = self.rng.below(size as usize + 6);
        let text: String = (0..len)
            .map(|_| (b'a' + self.rng.below(26) as u8) as char)
            .collect();
        if top {
            format!("{text:?}")
        } else {
            format!("StrTruncate::truncate({text:?})")
        }
    }

    fn value(&mut self, ty: &TypeName, top: bool) -> String {
        match ty {
            TypeName::Integer { name } => self.int_expr(*name),
            TypeName::Float { name } => {
                let v = (self.rng.below(2001) as f64 - 1000.0) / 8.0;
                match name {
                    FloatKind::F32 => format!("{v:?}f32"),
                    FloatKind::F64 => format!("{v:?}f64"),
                }
            }
            TypeName::Bool => (self.rng.below(2) == 0).to_string(),
            TypeName::String { size } => self.string(*size, top),
            TypeName::QualifiedIdentifier { name } => {
                match &self.dictionary.type_definitions[name] {
                    TypeDefinition::Alias(a) => {
                        let underlying = a.underlying_type.clone_type();
                        self.value(&underlying, top)
                    }
                    TypeDefinition::Enum(e) => {
                        let c =
                            &e.enumerated_constants[self.rng.below(e.enumerated_constants.len())];
                        c.name.clone()
                    }
                    TypeDefinition::Array(a) => {
                        let element = a.element_type.clone_type();
                        let items: Vec<String> =
                            (0..a.size).map(|_| self.value(&element, false)).collect();
                        format!("[{}]", items.join(", "))
                    }
                    TypeDefinition::Struct(s) => {
                        let short = s.qualified_name.rsplit('.').next().unwrap().to_string();
                        let members: Vec<(String, TypeName, Option<u32>)> = s
                            .members
                            .iter()
                            .map(|m| (m.name.clone(), m.type_name.clone_type(), m.size))
                            .collect();
                        let fields: Vec<String> = members
                            .into_iter()
                            .map(|(name, ty, size)| {
                                let v = match size {
                                    Some(n) => {
                                        let items: Vec<String> =
                                            (0..n).map(|_| self.value(&ty, false)).collect();
                                        format!("[{}]", items.join(", "))
                                    }
                                    None => self.value(&ty, false),
                                };
                                format!("{name}: {v}")
                            })
                            .collect();
                        format!("{short} {{ {} }}", fields.join(", "))
                    }
                }
            }
        }
    }

    fn command(&mut self) -> String {
        let commands = &self.dictionary.commands;
        let command = &commands[self.rng.below(commands.len())];
        let params: Vec<TypeName> = command
            .formal_params
            .iter()
            .map(|p| p.type_name.clone_type())
            .collect();
        let name = command.name.clone();
        let args: Vec<String> = params.iter().map(|t| self.value(t, true)).collect();
        format!("{name}({})", args.join(", "))
    }

    /// An integer channel or parameter, read into a new variable.
    fn read(&mut self, out: &mut String, depth: usize) {
        let mut points: Vec<(String, IntegerKind, bool)> = Vec::new();
        for c in &self.dictionary.telemetry_channels {
            if let Some(TypeName::Integer { name }) = self.dictionary.resolved_type(&c.type_name) {
                points.push((c.name.clone(), *name, true));
            }
        }
        for p in &self.dictionary.parameters {
            if let Some(TypeName::Integer { name }) = self.dictionary.resolved_type(&p.type_name) {
                points.push((p.name.clone(), *name, false));
            }
        }
        let (path, kind, channel) = points[self.rng.below(points.len())].clone();
        let var = self.var(kind);
        Self::indent(out, depth);
        if channel {
            writeln!(out, "let {var} = {path}().0;").unwrap();
        } else {
            writeln!(out, "let {var} = {path}();").unwrap();
        }
    }

    fn condition(&mut self) -> String {
        let Some((name, kind)) = self.any_var() else {
            return (self.rng.below(2) == 0).to_string();
        };
        let op = ["<", "<=", ">", ">=", "==", "!="][self.rng.below(6)];
        let k = self.int_literal(kind);
        let simple = format!("{name} {op} {k}");
        if self.rng.below(4) == 0 {
            let other = self.condition();
            let join = if self.rng.below(2) == 0 { "&&" } else { "||" };
            format!("{simple} {join} {other}")
        } else {
            simple
        }
    }

    fn block(&mut self, out: &mut String, depth: usize) {
        self.scopes.push(Vec::new());
        for _ in 0..1 + self.rng.below(3) {
            self.stmt(out, depth);
        }
        self.scopes.pop();
    }

    fn stmt(&mut self, out: &mut String, depth: usize) {
        let nesting = depth < 3;
        match self.rng.below(if nesting { 12 } else { 8 }) {
            0..=2 => {
                let call = self.command();
                Self::indent(out, depth);
                writeln!(out, "{call};").unwrap();
            }
            3 => {
                let call = self.command();
                Self::indent(out, depth);
                writeln!(out, "if {call} == CmdResponse::Ok {{").unwrap();
                self.block(out, depth + 1);
                Self::indent(out, depth);
                out.push_str("}\n");
            }
            4 => self.read(out, depth),
            5 => {
                let us = self.rng.below(2_000_000);
                Self::indent(out, depth);
                writeln!(out, "rsleep({us});").unwrap();
            }
            6 => {
                let sev = [
                    "WarningHi",
                    "WarningLow",
                    "ActivityHigh",
                    "ActivityLo",
                    "Diagnostic",
                ][self.rng.below(5)];
                let text = self.string(20, true);
                Self::indent(out, depth);
                writeln!(out, "message(EventSeverity::{sev}, {text});").unwrap();
            }
            7 => {
                let port = self.rng.below(3) as u32;
                Self::indent(out, depth);
                if self.rng.below(2) == 0 {
                    self.inputs.insert(port);
                    let var = self.var(IntegerKind::U32);
                    writeln!(out, "let {var} = in{port}.recv_block();").unwrap();
                } else {
                    self.outputs.insert(port);
                    let v = self.int_expr(IntegerKind::U32);
                    writeln!(out, "out{port}.send({v});").unwrap();
                }
            }
            8 | 9 => {
                let cond = self.condition();
                Self::indent(out, depth);
                writeln!(out, "if {cond} {{").unwrap();
                self.block(out, depth + 1);
                if self.rng.below(2) == 0 {
                    Self::indent(out, depth);
                    out.push_str("} else {\n");
                    self.block(out, depth + 1);
                }
                Self::indent(out, depth);
                out.push_str("}\n");
            }
            10 => {
                let port = self.rng.below(3) as u32;
                self.inputs.insert(port);
                self.scopes.push(Vec::new());
                let var = self.var(IntegerKind::U32);
                Self::indent(out, depth);
                writeln!(out, "if let Some({var}) = in{port}.recv_poll() {{").unwrap();
                self.block(out, depth + 1);
                self.scopes.pop();
                Self::indent(out, depth);
                out.push_str("}\n");
            }
            _ => {
                let n = 1 + self.rng.below(3);
                Self::indent(out, depth);
                writeln!(out, "for _ in 0..{n} {{").unwrap();
                self.block(out, depth + 1);
                Self::indent(out, depth);
                out.push_str("}\n");
            }
        }
    }
}

/// `TypeName` has no `Clone`.
trait CloneType {
    fn clone_type(&self) -> TypeName;
}

impl CloneType for TypeName {
    fn clone_type(&self) -> TypeName {
        match self {
            TypeName::Integer { name } => TypeName::Integer { name: *name },
            TypeName::Float { name } => TypeName::Float { name: *name },
            TypeName::Bool => TypeName::Bool,
            TypeName::String { size } => TypeName::String { size: *size },
            TypeName::QualifiedIdentifier { name } => {
                TypeName::QualifiedIdentifier { name: name.clone() }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Building

/// The scratch crate a round's sequences are built in.
pub struct Scratch {
    pub dir: PathBuf,
}

const DICTIONARY: &str = "fprime_dictionary/src/test/RefTopologyDictionary.json";

impl Scratch {
    pub fn create() -> std::io::Result<Scratch> {
        let root = workspace().canonicalize()?;
        let dir = root.join("target/decompile_diff/fuzzseq");
        let bins = dir.join("src/bin");
        if bins.exists() {
            std::fs::remove_dir_all(&bins)?;
        }
        // A module left from a previous round would stand in for one that failed to build.
        for target in ["target", "target-stack"] {
            let modules = dir.join(target).join("wasm32v1-none/release");
            if let Ok(entries) = std::fs::read_dir(&modules) {
                for entry in entries.flatten() {
                    if entry.path().extension().is_some_and(|e| e == "wasm") {
                        std::fs::remove_file(entry.path())?;
                    }
                }
            }
        }
        std::fs::create_dir_all(&bins)?;
        let path = |p: &str| root.join(p).display().to_string();
        // Its own workspace, with the repository's release profile: the modules must come
        // out of the same pipeline real sequences do.
        std::fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"fuzzseq\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\
                 publish = false\n\n[workspace]\n\n[dependencies]\nfprime_core = {{ path = \
                 {core:?} }}\n\n[build-dependencies]\nfprime_build = {{ path = {build:?} }}\n\n\
                 [lib]\ntest = false\n\n[profile.release]\nlto = true\nopt-level = \"s\"\n\
                 codegen-units = 1\npanic = \"abort\"\ndebug = false\nstrip = true\n",
                core = path("fprime_core"),
                build = path("fprime_build"),
            ),
        )?;
        std::fs::write(
            dir.join("build.rs"),
            format!(
                "pub fn main() {{\n    fprime_build::generate({:?});\n}}\n",
                path(DICTIONARY)
            ),
        )?;
        std::fs::write(
            dir.join("src/lib.rs"),
            "#![no_std]\n#![allow(nonstandard_style)]\n#![allow(dead_code)]\n\
             #![allow(unused_imports)]\n\ninclude!(concat!(env!(\"OUT_DIR\"), \
             \"/dictionary.rs\"));\npub use Defs::*;\npub use fprime_core::*;\n",
        )?;
        Ok(Scratch { dir })
    }

    pub fn bin(&self, name: &str) -> PathBuf {
        self.dir.join("src/bin").join(format!("{name}.rs"))
    }

    pub fn module(&self, name: &str) -> PathBuf {
        self.dir
            .join("target/wasm32v1-none/release")
            .join(format!("{name}.wasm"))
    }

    /// Build every bin; those that do not compile are left without a module, and their
    /// compiler output is returned.
    pub fn build(&self) -> std::io::Result<String> {
        // From the repository root, so its `.cargo/config.toml` (the linker wrapper that
        // runs `wasm-opt`, the target flags) applies.
        let out = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .current_dir(workspace())
            .args([
                "build",
                "--release",
                "--keep-going",
                "--target",
                "wasm32v1-none",
            ])
            .arg("--manifest-path")
            .arg(self.dir.join("Cargo.toml"))
            .env("CARGO_TARGET_DIR", self.dir.join("target"))
            .output()?;
        Ok(String::from_utf8_lossy(&out.stderr).into_owned())
    }

    /// Where [`Scratch::build_with_stack`] leaves the module of bin `name`.
    pub fn module_with_stack(&self, name: &str) -> PathBuf {
        self.dir
            .join("target-stack/wasm32v1-none/release")
            .join(format!("{name}.wasm"))
    }

    /// Build `bins` again with a guest stack of `bytes`, into a target directory of their
    /// own. The flag goes after the repository's `-zstack-size`, so it is the one the
    /// linker keeps.
    pub fn build_with_stack(&self, bins: &[String], bytes: u32) -> std::io::Result<String> {
        let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        command
            .current_dir(workspace())
            .args([
                "build",
                "--release",
                "--keep-going",
                "--target",
                "wasm32v1-none",
                "--config",
            ])
            .arg(format!(
                "target.wasm32v1-none.rustflags=[\"-Clink-args=-zstack-size={bytes}\"]"
            ))
            .arg("--manifest-path")
            .arg(self.dir.join("Cargo.toml"))
            .env("CARGO_TARGET_DIR", self.dir.join("target-stack"));
        for bin in bins {
            command.args(["--bin", bin]);
        }
        let out = command.output()?;
        Ok(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

// ---------------------------------------------------------------------------------------
// Comparing

/// Run `bytes` against a scripted host.
pub fn run(bytes: &[u8], sizes: &Sizes, seed: u64) -> Report {
    let script = Rc::new(RefCell::new(Host::new(seed, sizes.clone())));
    interpreter::run(bytes.to_vec(), &Limits::default(), Some(script))
        .expect("a module that built loads")
}

/// How two runs compare.
pub enum Comparison {
    Same,
    /// The recompiled module overran the guest stack (`-zstack-size=512`) where the
    /// original did not: recompiling changes frame sizes. Not a difference in what the
    /// sequence says, but one a deployment would see.
    StackOverflow {
        original: usize,
        recompiled: usize,
    },
    Different(String),
}

/// Bytes of guest stack a run used, at its deepest.
fn stack(report: &Report) -> usize {
    report.guest_stack.as_ref().map_or(0, |s| s.used)
}

/// Scratch a leaf function keeps below the stack pointer without moving it, at most:
/// `compiler_builtins`' unaligned `memcpy` takes 16 bytes.
const LEAF_SCRATCH: i32 = 16;

/// Whether a run overran its guest stack: it reached the bottom of the reservation,
/// moved the stack pointer below address 0 (one frame bigger than all the stack left),
/// trapped on memory before its first frame was even in place, or trapped on memory with
/// the stack all but full and no room below the stack pointer for a leaf function's
/// scratch (whose store then wrapped past the bottom of memory, leaving `used` short of
/// the reservation).
fn overflowed(report: &Report) -> bool {
    let trapped = matches!(
        &report.outcome,
        fprime_test::Outcome::Trapped(t) if t.contains("MemoryOutOfBounds")
    );
    report.guest_stack.as_ref().is_some_and(|s| {
        let leaf_overran = s.pointer < LEAF_SCRATCH && s.used + 64 >= s.reserved;
        s.used >= s.reserved || s.pointer < 0 || (trapped && (s.used == 0 || leaf_overran))
    })
}

/// How `recompiled` compares to `original`.
pub fn classify(original: &Report, recompiled: &Report) -> Comparison {
    match compare(original, recompiled) {
        None => Comparison::Same,
        // Past an overflow, what a run does depends on where its frames landed.
        Some(_) if overflowed(original) => Comparison::Same,
        Some(_) if overflowed(recompiled) => Comparison::StackOverflow {
            original: stack(original),
            recompiled: stack(recompiled),
        },
        Some(difference) => Comparison::Different(format!(
            "{difference} [guest stack: original {:?}, recompiled {:?}]",
            original.guest_stack, recompiled.guest_stack
        )),
    }
}

/// Where two runs first differ, if they do.
pub fn compare(original: &Report, recompiled: &Report) -> Option<String> {
    let outcome = |r: &Report| match &r.outcome {
        fprime_test::Outcome::Trapped(_) => "trapped".to_string(),
        other => format!("{other:?}"),
    };
    if outcome(original) != outcome(recompiled) {
        return Some(format!(
            "ended {:?} where the original ended {:?}",
            recompiled.outcome, original.outcome
        ));
    }
    let (a, b) = (&original.recording.calls, &recompiled.recording.calls);
    (0..a.len().max(b.len()))
        .find(|i| a.get(*i) != b.get(*i))
        .map(|i| {
            format!(
                "host call {i} was {:?} where the original made {:?} (both ended {:?})",
                b.get(i),
                a.get(i),
                original.outcome
            )
        })
}

/// A host that answers from a seed, as `crates/roundtrip` scripts one.
struct Host {
    rng: Rng,
    sizes: Sizes,
    calls: usize,
    messages: usize,
    clock: u64,
    style: u64,
}

impl Host {
    fn new(seed: u64, sizes: Sizes) -> Host {
        Host {
            rng: Rng::new(seed),
            sizes,
            calls: 0,
            messages: 0,
            clock: 1_000_000 * (seed + 1),
            style: seed % 3,
        }
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        match self.style {
            0 => {}
            1 => {
                for (i, b) in out.iter_mut().enumerate() {
                    if i % 4 == 3 || len < 4 {
                        *b = (self.rng.next_u64() % 4) as u8;
                    }
                }
            }
            _ => out.iter_mut().for_each(|b| *b = self.rng.next_u64() as u8),
        }
        out
    }
}

impl Script for Host {
    fn command(&mut self, _opcode: u32, _payload: &[u8]) -> Option<i32> {
        self.rng.next_u64().is_multiple_of(4).then_some(4)
    }

    fn telemetry(&mut self, id: i64) -> Option<Vec<u8>> {
        let len = *self.sizes.channels.get(&id)?;
        Some(self.bytes(len))
    }

    fn parameter(&mut self, id: i64) -> Option<Vec<u8>> {
        let len = *self.sizes.parameters.get(&id)?;
        Some(self.bytes(len))
    }

    fn serial_recv(&mut self, _port: i32, _blocking: bool) -> Option<Vec<u8>> {
        if self.messages >= 6 || self.rng.next_u64().is_multiple_of(3) {
            return None;
        }
        self.messages += 1;
        Some(self.bytes(4))
    }

    fn should_stop(&mut self) -> bool {
        self.calls += 1;
        self.calls > MAX_CALLS
    }

    fn now_us(&mut self) -> Option<u64> {
        self.clock += self.rng.next_u64() % 3_000_000;
        Some(self.clock)
    }
}

/// Wire sizes of every channel and parameter.
#[derive(Clone)]
pub struct Sizes {
    channels: HashMap<i64, usize>,
    parameters: HashMap<i64, usize>,
}

impl Sizes {
    pub fn new(dictionary: &Dictionary) -> Sizes {
        Sizes {
            channels: dictionary
                .telemetry_channels
                .iter()
                .map(|c| (c.id as i64, wire_size(dictionary, &c.type_name)))
                .collect(),
            parameters: dictionary
                .parameters
                .iter()
                .map(|p| (p.id as i64, wire_size(dictionary, &p.type_name)))
                .collect(),
        }
    }
}

fn wire_size(dictionary: &Dictionary, type_name: &TypeName) -> usize {
    match type_name {
        TypeName::Integer { name } => match name {
            IntegerKind::U8 | IntegerKind::I8 => 1,
            IntegerKind::U16 | IntegerKind::I16 => 2,
            IntegerKind::U32 | IntegerKind::I32 => 4,
            IntegerKind::U64 | IntegerKind::I64 => 8,
        },
        TypeName::Float {
            name: FloatKind::F32,
        } => 4,
        TypeName::Float {
            name: FloatKind::F64,
        } => 8,
        TypeName::Bool => 1,
        TypeName::String { size } => 2 + *size as usize,
        TypeName::QualifiedIdentifier { name } => match &dictionary.type_definitions[name] {
            TypeDefinition::Alias(a) => wire_size(dictionary, &a.underlying_type),
            TypeDefinition::Enum(e) => wire_size(dictionary, &e.representation_type),
            TypeDefinition::Array(a) => a.size as usize * wire_size(dictionary, &a.element_type),
            TypeDefinition::Struct(s) => s
                .members
                .iter()
                .map(|m| m.size.unwrap_or(1) as usize * wire_size(dictionary, &m.type_name))
                .sum(),
        },
    }
}

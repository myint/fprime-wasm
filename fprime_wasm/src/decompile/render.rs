//! Print the decompiled tree as Rust, in the sequencing DSL wherever a host call was
//! lifted.
//!
//! Wasm has four types and Rust has many, so every expression is printed with the Rust type
//! it has ([`Rt`]), and a cast goes in only where two disagree. A telemetry value read out
//! of a buffer is a `u32` field, not an `i32` load, and the comparison against it is
//! `value > 2`, not `(value as i32 as u32) > 2`.

use super::ast::*;
use super::exec::Decompiled;
use super::layout::{self, Layout, path_text};
use super::module::{BinOp, Ty, UnOp};
use super::sym::{BufId, CallId, S, Sym, VarId};
use super::tidy;
use fprime_dictionary::IntegerKind;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write;

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "gen", "macro",
    "override", "priv", "try", "typeof", "unsized", "virtual", "yield",
];

/// A dictionary name as a Rust identifier, raw where it is a keyword.
pub fn ident(name: &str) -> String {
    if KEYWORDS.contains(&name) {
        format!("r#{name}")
    } else {
        name.to_string()
    }
}

/// Whether `name` can be printed as a binding as it is: an identifier, not a keyword.
fn is_ident(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name != "_"
        && !KEYWORDS.contains(&name)
}

/// `CommandsDispatched` → `commands_dispatched`, for naming what a read returned.
pub fn snake(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (i, c) in chars.iter().enumerate() {
        if c.is_uppercase() {
            let prev = i.checked_sub(1).map(|p| chars[p]);
            let next = chars.get(i + 1);
            let boundary = match prev {
                Some(p) if p.is_lowercase() || p.is_ascii_digit() => true,
                Some(p) if p.is_uppercase() => next.is_some_and(|n| n.is_lowercase()),
                _ => false,
            };
            if boundary && !out.ends_with('_') {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(*c);
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    if KEYWORDS.contains(&out.as_str()) {
        out.push('_');
    }
    out
}

pub fn f32_text(v: f32) -> String {
    if v.is_nan() {
        "f32::NAN".into()
    } else if v.is_infinite() {
        if v > 0.0 {
            "f32::INFINITY"
        } else {
            "f32::NEG_INFINITY"
        }
        .into()
    } else {
        format!("{v:?}")
    }
}

pub fn f64_text(v: f64) -> String {
    if v.is_nan() {
        "f64::NAN".into()
    } else if v.is_infinite() {
        if v > 0.0 {
            "f64::INFINITY"
        } else {
            "f64::NEG_INFINITY"
        }
        .into()
    } else {
        format!("{v:?}")
    }
}

fn group_digits(digits: &str) -> String {
    let (sign, digits) = match digits.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", digits),
    };
    if digits.len() < 5 {
        return format!("{sign}{digits}");
    }
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push('_');
        }
        out.push(c);
    }
    format!("{sign}{out}")
}

/// The Rust type of a printed expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Rt {
    Int(IntegerKind),
    F32,
    F64,
    Bool,
    Enum {
        path: String,
        repr: IntegerKind,
        variants: Vec<(String, i64)>,
    },
    /// `fprime_core::CmdResponse`.
    Response,
    Other,
}

const RESPONSES: &[&str] = &[
    "Ok",
    "InvalidOpcode",
    "ValidationError",
    "FormatError",
    "ExecutionError",
    "Busy",
    "Cleared",
];

const PANICS: &[&str] = &[
    "RustPanic",
    "InvalidStatus",
    "CmdFailed",
    "TlmInvalid",
    "PrmUninit",
    "PrmInvalid",
    "InvalidEnum",
    "Truncated",
    "TimeBaseIncomparable",
    "TimeContextIncomparable",
];

fn severity(code: i32) -> Option<&'static str> {
    Some(match code {
        2 => "WarningHi",
        3 => "WarningLow",
        5 => "ActivityHigh",
        6 => "ActivityLo",
        7 => "Diagnostic",
        _ => return None,
    })
}

fn wasm_rt(ty: Ty) -> Rt {
    match ty {
        Ty::I32 => Rt::Int(IntegerKind::I32),
        Ty::I64 => Rt::Int(IntegerKind::I64),
        Ty::F32 => Rt::F32,
        Ty::F64 => Rt::F64,
    }
}

fn int_kind(bytes: u32, signed: bool) -> IntegerKind {
    use IntegerKind::*;
    match (bytes, signed) {
        (1, false) => U8,
        (1, true) => I8,
        (2, false) => U16,
        (2, true) => I16,
        (4, false) => U32,
        (4, true) => I32,
        (_, false) => U64,
        (_, true) => I64,
    }
}

fn rt_of(layout: &Layout) -> Rt {
    use fprime_dictionary::FloatKind;
    match layout {
        Layout::Int(k) => Rt::Int(*k),
        Layout::Float(FloatKind::F32) => Rt::F32,
        Layout::Float(FloatKind::F64) => Rt::F64,
        Layout::Bool => Rt::Bool,
        Layout::Enum {
            name,
            repr,
            variants,
        } => Rt::Enum {
            path: layout::rust_path(name),
            repr: *repr,
            variants: variants.clone(),
        },
        _ => Rt::Other,
    }
}

/// Whether `s` renders as bare literals only (a constant, or a choice between them), whose
/// integer type Rust cannot infer for a method call on them.
fn untyped(s: &Sym) -> bool {
    match s {
        Sym::I32(_) | Sym::I64(_) => true,
        Sym::Select(_, a, b) => untyped(a) && untyped(b),
        _ => false,
    }
}

fn rt_text(rt: &Rt) -> String {
    match rt {
        Rt::Int(k) => layout::int_rust(*k).into(),
        Rt::F32 => "f32".into(),
        Rt::F64 => "f64".into(),
        Rt::Bool => "bool".into(),
        Rt::Enum { path, .. } => path.clone(),
        Rt::Response => "CmdResponse".into(),
        Rt::Other => "_".into(),
    }
}

// Precedence, tightest first.
const ATOM: u8 = 16;
const UNARY: u8 = 15;
const CAST: u8 = 14;
const MUL: u8 = 13;
const ADD: u8 = 12;
const SHIFT: u8 = 11;
const BITAND: u8 = 10;
const BITXOR: u8 = 9;
const BITOR: u8 = 8;
const CMP: u8 = 7;
const AND: u8 = 6;
const OR: u8 = 5;
const LOWEST: u8 = 1;

#[derive(Debug, Clone)]
struct R {
    text: String,
    rt: Rt,
    prec: u8,
}

impl R {
    fn new(text: impl Into<String>, rt: Rt, prec: u8) -> R {
        R {
            text: text.into(),
            rt,
            prec,
        }
    }

    fn at(&self, prec: u8) -> String {
        if self.prec < prec {
            format!("({})", self.text)
        } else {
            self.text.clone()
        }
    }

    /// As the left operand of `<` or `<<`, where a trailing cast reads as generics: not
    /// only `x as u32 < 3` but `a ^ x as u32 < 3`, whose last operand is the cast.
    fn before_angle(&self, prec: u8) -> String {
        if self.prec == CAST || (self.prec >= prec && ends_with_cast(&self.text)) {
            format!("({})", self.text)
        } else {
            self.at(prec)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Binding {
    Var(VarId),
    Status(CallId),
    Buf(BufId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Checked,
    Permissive,
    /// Depends on the path that got here: the next command says which it needs.
    Unknown,
}

/// An import called as it is, through a declaration of its own.
struct RawImport {
    module: String,
    name: String,
    params: Vec<Ty>,
    results: Vec<Ty>,
}

/// Where `main`'s body lays the original's data into `__MEMORY`, if code needs it.
const IMAGE_MARK: &str = "\u{0}image\u{0}";

impl RawImport {
    /// Which of its arguments are addresses in the original's memory.
    fn pointers(&self) -> &'static [usize] {
        if self.module != "fprime_v1" {
            return &[];
        }
        match self.name.as_str() {
            "cmd" | "time" => &[0],
            "event" | "prm" | "serial_send" => &[1],
            "tlm" | "serial_recv" => &[1, 3],
            _ => &[],
        }
    }

    /// A Rust name for it. The import's own name may be anything at all; the
    /// declaration's `link_name` carries it.
    fn ident(&self, index: u32) -> String {
        let clean: String = self
            .name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let starts_well = clean.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
        if self.module == "fprime_v1"
            && clean == self.name
            && starts_well
            && !KEYWORDS.contains(&clean.as_str())
        {
            clean
        } else {
            format!("import{index}_{clean}")
        }
    }
}

/// Everything shared by the functions of one module.
pub struct File<'a> {
    pub vars: &'a [Var],
    pub calls: &'a [HostCall],
    pub bufs: &'a [Buf],
    pub crate_name: String,
    pub source_name: String,
    pub warnings: Vec<String>,
    /// Imports called directly, by function index: module, name, parameter and result
    /// types.
    raw_imports: BTreeMap<u32, RawImport>,
    globals: BTreeMap<u32, (Ty, Option<i64>)>,
    helpers: BTreeSet<&'static str>,
    /// Bytes of memory to reserve: the original's, when code uses its addresses.
    reserve: u64,
    /// Where the original's own addresses go, when code reads and writes memory as is:
    /// the top of its stack, below which an address is one of this module's own stack
    /// frames, and the end of its memory. See [`File::support`]'s `__at`.
    relocate: Option<(u64, u64)>,
    /// The original's data segments, as runs of bytes, to lay into `__MEMORY`.
    image: Vec<(u32, Vec<u8>)>,
    /// The symbol file, when one was given.
    symbols: Option<&'a super::Symbols>,
    /// Each decompiled function besides `main`: its name, and its parameters' names when
    /// the symbol file had them.
    helpers_named: HashMap<u32, (String, Option<Vec<String>>)>,
    /// The source line of each host call, as the comment after it says it.
    notes: HashMap<CallId, String>,
}

impl<'a> File<'a> {
    pub fn new(
        vars: &'a [Var],
        calls: &'a [HostCall],
        bufs: &'a [Buf],
        crate_name: String,
        source_name: String,
        warnings: Vec<String>,
        symbols: Option<&'a super::Symbols>,
    ) -> File<'a> {
        File {
            vars,
            calls,
            bufs,
            crate_name,
            source_name,
            warnings,
            raw_imports: BTreeMap::new(),
            globals: BTreeMap::new(),
            helpers: BTreeSet::new(),
            reserve: 0,
            relocate: None,
            image: Vec::new(),
            symbols,
            helpers_named: HashMap::new(),
            notes: HashMap::new(),
        }
    }

    pub fn render(
        &mut self,
        module: &super::module::Module,
        functions: &[Decompiled],
        main: u32,
    ) -> String {
        // Imports called directly get a declaration of their own, with their signature.
        for call in self.calls {
            if let HostKind::Raw { import, .. } = &call.kind
                && let Some(i) = module.imports.get(*import as usize)
            {
                // Its arguments may be the original's addresses.
                self.helpers.insert("absolute");
                self.raw_imports.insert(
                    *import,
                    RawImport {
                        module: i.module.clone(),
                        name: i.name.clone(),
                        params: i.ty.params.clone(),
                        results: i.ty.results.clone(),
                    },
                );
            }
        }
        for (i, g) in module.globals.iter().enumerate() {
            self.globals.insert(i as u32, (g.ty, g.init));
        }
        // The original's data lies above its stack (`rust-lld` puts the stack first).
        // Only a module laid out that way is relocated: one with data below where its
        // stack pointer starts (or past its memory) is not, and is left as it was.
        let top = module
            .stack_pointer()
            .and_then(|g| module.globals[g as usize].init)
            .filter(|&t| t > 0 && (t as u64) <= module.memory_bytes)
            .filter(|&t| {
                module
                    .data
                    .keys()
                    .all(|&a| i64::from(a) >= t && u64::from(a) < module.memory_bytes)
            });
        if let Some(top) = top {
            self.relocate = Some((top as u64, module.memory_bytes));
            for (&at, &byte) in &module.data {
                match self.image.last_mut() {
                    Some((start, run)) if *start as u64 + run.len() as u64 == u64::from(at) => {
                        run.push(byte)
                    }
                    _ => self.image.push((at, vec![byte])),
                }
            }
        }

        self.name_helpers(module, functions, main);
        let primary = self.note_lines();
        let mut bodies = Vec::new();
        for f in functions {
            let mut r = Func::new(self, f, f.index == main);
            let text = r.function(f);
            bodies.push(text);
        }
        // Memory read and written as is, at the original's addresses: those may lie past
        // the end of the recompiled module's own memory, which only holds its own data.
        // Reserve as many bytes as the original had, which makes it at least that big,
        // whatever size its pages are.
        if self.helpers.contains("absolute") && module.memory_bytes > 0 {
            self.reserve = module.memory_bytes;
        }
        let relocating = self.helpers.contains("absolute") && self.relocate.is_some();
        for body in &mut bodies {
            *body = body.replace(
                IMAGE_MARK,
                if relocating && !self.image.is_empty() {
                    "    unsafe { __image() };\n"
                } else {
                    ""
                },
            );
        }

        let mut out = String::new();
        writeln!(
            out,
            "//! Decompiled from `{}` by `fprime-wasm decompile`.",
            self.source_name
        )
        .unwrap();
        writeln!(out, "//!").unwrap();
        if self.symbols.is_some() {
            writeln!(
                out,
                "//! Comments and the original structure are gone: what is here is what the"
            )
            .unwrap();
            writeln!(
                out,
                "//! module does, written back in the sequencing DSL. Names the symbol"
            )
            .unwrap();
            writeln!(
                out,
                "//! file gave are the source's, and each call to the spacecraft says which line"
            )
            .unwrap();
            match &primary {
                Some(primary) => writeln!(
                    out,
                    "//! of the source made it: of `{primary}`, unless it names another."
                )
                .unwrap(),
                None => writeln!(out, "//! of the source made it.").unwrap(),
            }
        } else {
            writeln!(
                out,
                "//! Names, comments and the original structure are gone: what is here is what the"
            )
            .unwrap();
            writeln!(out, "//! module does, written back in the sequencing DSL.").unwrap();
        }
        if !self.warnings.is_empty() {
            writeln!(out, "//!").unwrap();
            writeln!(out, "//! Not everything could be lifted:").unwrap();
            for w in &self.warnings {
                // One comment line each, whatever a module's names hold.
                let w: String = w
                    .chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect();
                writeln!(out, "//! - {w}").unwrap();
            }
        }
        writeln!(out, "#![no_std]").unwrap();
        writeln!(out, "#![no_main]").unwrap();
        writeln!(out).unwrap();
        writeln!(out, "use {}::*;", self.crate_name).unwrap();
        for body in bodies {
            writeln!(out).unwrap();
            out.push_str(&body);
        }
        out.push_str(&self.support());
        out
    }

    /// Names for the functions decompiled alongside `main`: the source's, from the symbol
    /// file, made unique; otherwise `func_<index>`.
    fn name_helpers(
        &mut self,
        module: &super::module::Module,
        functions: &[Decompiled],
        main: u32,
    ) {
        let mut taken: HashSet<String> = HashSet::from(["main".to_string()]);
        for f in functions.iter().filter(|f| f.index != main) {
            let source = self.symbols.and_then(|symbols| {
                let code = &module.function(f.index)?.code;
                let (name, params) = symbols.function(code.start)?;
                let base = snake(super::symbols::last_segment(name));
                let params = params
                    .filter(|p| p.len() == f.params.len())
                    .map(|p| p.iter().map(|n| snake(n)).collect::<Vec<_>>());
                Some((base, params))
            });
            let (base, params) = match source {
                // `__`-prefixed names are the support code's.
                Some((base, params)) if !base.starts_with("__") => (base, params),
                _ => (format!("func_{}", f.index), None),
            };
            let mut name = base.clone();
            let mut n = 1;
            while !taken.insert(name.clone()) {
                name = format!("{base}_{n}");
                n += 1;
            }
            self.helpers_named.insert(f.index, (name, params));
        }
    }

    /// The comment for each host call: `line 12`, in the file most calls were made from,
    /// which it returns, and otherwise `path/to/file.rs:12`.
    fn note_lines(&mut self) -> Option<String> {
        let symbols = self.symbols?;
        let lines: Vec<(CallId, super::symbols::Line)> = self
            .calls
            .iter()
            .enumerate()
            .filter_map(|(c, call)| Some((c, symbols.line(call.site?)?)))
            .collect();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for (_, line) in &lines {
            *counts.entry(line.file.as_str()).or_default() += 1;
        }
        let primary = counts
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
            .map(|(file, _)| file.to_string());
        for (c, line) in &lines {
            let note = if Some(&line.file) == primary.as_ref() {
                format!("line {}", line.line)
            } else {
                symbols.display(line)
            };
            // One comment line, whatever a path holds.
            let note = note
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            self.notes.insert(*c, note);
        }
        primary.map(|file| {
            let shown = symbols.display(&super::symbols::Line { file, line: 0 });
            shown.trim_end_matches(":0").to_string()
        })
    }

    fn helper_name(&self, index: u32) -> String {
        self.helpers_named
            .get(&index)
            .map_or_else(|| format!("func_{index}"), |(name, _)| name.clone())
    }

    fn support(&self) -> String {
        let mut out = String::new();
        let modules: BTreeSet<&str> = self
            .raw_imports
            .values()
            .map(|i| i.module.as_str())
            .collect();
        for module in modules {
            writeln!(
                out,
                "\n#[link(wasm_import_module = {module:?})]\nunsafe extern \"C\" {{"
            )
            .unwrap();
            for (index, import) in self.raw_imports.iter().filter(|(_, i)| i.module == module) {
                let params: Vec<String> = import
                    .params
                    .iter()
                    .enumerate()
                    .map(|(i, t)| format!("a{i}: {}", t.rust()))
                    .collect();
                let ret = match import.results.first() {
                    Some(t) => format!(" -> {}", t.rust()),
                    None => String::new(),
                };
                let ident = import.ident(*index);
                if ident != import.name {
                    writeln!(out, "    #[link_name = {:?}]", import.name).unwrap();
                }
                writeln!(out, "    fn {ident}({}){ret};", params.join(", ")).unwrap();
            }
            out.push_str("}\n");
        }
        for (g, (ty, init)) in &self.globals {
            if self.helpers.contains(global_helper(*g)) {
                writeln!(
                    out,
                    "\nstatic mut GLOBAL_{g}: {} = {};",
                    ty.rust(),
                    init.unwrap_or(0)
                )
                .unwrap();
            }
        }
        if self.helpers.contains("memory") {
            out.push_str(
                "\n/// Linear memory the decompiler could not follow, read and written as is.\n\
                 unsafe fn __load<T>(address: usize) -> T {\n    \
                 unsafe { core::ptr::read_unaligned(address as *const T) }\n}\n\n\
                 unsafe fn __store<T>(address: usize, value: T) {\n    \
                 unsafe { core::ptr::write_unaligned(address as *mut T, value) }\n}\n",
            );
        }
        if self.reserve > 0 {
            write!(
                out,
                "\n/// As much memory as the original had: the addresses read and written as \
                 is are\n/// its, and may lie past the end of what this module needs for \
                 itself.\n\
                 #[used]\n\
                 static mut __MEMORY: [u8; {0}] = [0; {0}];\n",
                self.reserve
            )
            .unwrap();
            if let Some((top, end)) = self.relocate {
                write!(
                    out,
                    "\n/// Where the original's address `a` is here. Its data, and the memory \
                     past it, are\n/// in `__MEMORY`; below the top of its stack are this \
                     module's own stack frames.\n\
                     fn __at(a: usize) -> usize {{\n    \
                     if a >= {top} && a < {end} {{\n        \
                     (&raw mut __MEMORY) as usize + a\n    \
                     }} else {{\n        \
                     a\n    \
                     }}\n\
                     }}\n"
                )
                .unwrap();
                if !self.image.is_empty() {
                    out.push_str(
                        "\n/// The original's data segments, laid where its code expects \
                         them.\nunsafe fn __image() {\n    \
                         let memory = unsafe { &mut *(&raw mut __MEMORY) };\n",
                    );
                    for (at, run) in &self.image {
                        let bytes: String = run.iter().map(|b| format!("\\x{b:02x}")).collect();
                        writeln!(
                            out,
                            "    memory[{at}..{}].copy_from_slice(b\"{bytes}\");",
                            *at as usize + run.len()
                        )
                        .unwrap();
                    }
                    out.push_str("}\n");
                }
            }
        }
        if self.helpers.contains("frame") {
            out.push_str(
                "\n/// A stack frame kept as its bytes, aligned as the original's stack pointer \
                 was:\n/// the code that reads it may depend on that.\n\
                 #[repr(C, align(16))]\n\
                 struct __Frame<const N: usize>([u8; N]);\n",
            );
        }
        if self.helpers.contains("wire") {
            out.push_str(
                "\n/// `len` bytes at `offset` of `value`'s wire form, as an integer.\n\
                 fn __wire<T: Serializable, const N: usize>(\n    value: &T,\n    \
                 offset: usize,\n    len: usize,\n    big_endian: bool,\n) -> u64 {\n    \
                 let mut bytes = [0u8; N];\n    \
                 value.serialize_to(&mut bytes, &mut 0);\n    \
                 let mut out = 0u64;\n    \
                 for i in 0..len {\n        \
                 let byte = bytes[offset + if big_endian { i } else { len - 1 - i }];\n        \
                 out = (out << 8) | u64::from(byte);\n    }\n    out\n}\n",
            );
        }
        out
    }
}

fn global_helper(g: u32) -> &'static str {
    // Leaked once per global that is touched; a module has a handful at most.
    Box::leak(format!("global{g}").into_boxed_str())
}

/// One function being printed.
struct Func<'f, 'a> {
    file: &'f mut File<'a>,
    is_main: bool,
    /// The function's index, for what the symbol file says about it.
    index: Option<u32>,
    /// Source lines of the calls the next line printed makes, to say after it.
    pending: Vec<String>,
    names: HashMap<Binding, String>,
    taken: HashSet<String>,
    var_rt: HashMap<VarId, Rt>,
    used_bufs: HashSet<BufId>,
    used_status: HashSet<CallId>,
    read_vars: HashSet<VarId>,
    /// Frames with real memory: their extent.
    frames: BTreeMap<u32, (i32, i32)>,
    /// `serial_in!`/`serial_out!` handles to declare up front.
    ports: BTreeMap<String, String>,
    /// Each port's handle, by whether it sends and its index.
    port_names: HashMap<(bool, i64), String>,
    modes: HashMap<CallId, Mode>,
    loops: HashSet<LabelId>,
    /// Labels a `break` or `continue` names: the rest go unnamed.
    named: HashSet<LabelId>,
    /// The loops and labeled blocks around the statement being printed, innermost last.
    enclosing: Vec<LabelId>,
    /// Host calls written into the condition of the `if` right after them, as the
    /// source would: `if CMD() == CmdResponse::Ok`, not a `let` then the `if`.
    inlined: HashSet<CallId>,
    /// Bindings used outside the block that computes them: declared earlier, in the
    /// innermost block enclosing every use, and assigned where they were computed.
    hoisted: HashSet<Binding>,
    /// What to declare at the start of a block, keyed by the block's statement list.
    decls: HashMap<usize, Vec<Binding>>,
    /// Hoisted bindings assigned inside a loop, so more than once.
    reassigned: HashSet<Binding>,
    out: String,
    depth: usize,
}

impl<'f, 'a> Func<'f, 'a> {
    fn new(file: &'f mut File<'a>, f: &Decompiled, is_main: bool) -> Func<'f, 'a> {
        let mut r = Func {
            file,
            is_main,
            index: Some(f.index),
            pending: Vec::new(),
            names: HashMap::new(),
            taken: HashSet::new(),
            var_rt: HashMap::new(),
            used_bufs: HashSet::new(),
            used_status: HashSet::new(),
            read_vars: HashSet::new(),
            frames: BTreeMap::new(),
            ports: BTreeMap::new(),
            port_names: HashMap::new(),
            modes: HashMap::new(),
            loops: HashSet::new(),
            named: HashSet::new(),
            enclosing: Vec::new(),
            inlined: HashSet::new(),
            hoisted: HashSet::new(),
            decls: HashMap::new(),
            reassigned: HashSet::new(),
            out: String::new(),
            depth: 0,
        };
        // Parameters by the source's names, when the symbol file had them all.
        for (i, v) in f.params.iter().enumerate() {
            if let Some(name) = r.source_param(i as u32).filter(|n| is_ident(n)) {
                let name = r.fresh(&name, false);
                r.names.insert(Binding::Var(*v), name);
            }
        }
        r.survey(&f.body);
        r.scopes(&f.body);
        r
    }

    /// Find the bindings Rust's scoping would lose, and where to declare them instead.
    fn scopes(&mut self, body: &[Stmt]) {
        let mut declared: HashMap<Binding, Vec<usize>> = HashMap::new();
        let mut used: HashMap<Binding, Vec<Vec<usize>>> = HashMap::new();
        let mut chain = vec![key(body)];
        self.scope_walk(body, &mut chain, &mut declared, &mut used);
        let mut loop_bodies = HashSet::new();
        tidy::walk(body, &mut |stmt| {
            if let Stmt::Loop(_, inner) | Stmt::For(.., inner) = stmt {
                loop_bodies.insert(key(inner));
            }
        });

        // A host call's bindings move together: they are bound by one statement.
        let mut groups: Vec<Vec<Binding>> = Vec::new();
        let bufs = self.bufs();
        for b in declared.keys() {
            let call = match b {
                Binding::Status(c) => Some(*c),
                Binding::Buf(i) => Some(bufs[*i].call),
                Binding::Var(_) => None,
            };
            let group: Vec<Binding> = match call {
                Some(c) => std::iter::once(Binding::Status(c))
                    .chain(
                        bufs.iter()
                            .enumerate()
                            .filter(|(_, x)| x.call == c)
                            .map(|(i, _)| Binding::Buf(i)),
                    )
                    .collect(),
                None => vec![*b],
            };
            let group: Vec<Binding> = group
                .into_iter()
                .filter(|g| declared.contains_key(g) && self.names.contains_key(g))
                .collect();
            if !group.is_empty() && !groups.contains(&group) {
                groups.push(group);
            }
        }

        for group in groups {
            let decl = declared[&group[0]].clone();
            let mut common = decl.clone();
            for b in &group {
                for chain in used.get(b).into_iter().flatten() {
                    let n = common.iter().zip(chain).take_while(|(a, b)| a == b).count();
                    common.truncate(n);
                }
            }
            if common.len() < decl.len()
                && let Some(scope) = common.last()
            {
                let in_loop = decl[common.len()..].iter().any(|k| loop_bodies.contains(k));
                for b in &group {
                    self.hoisted.insert(*b);
                    if in_loop {
                        self.reassigned.insert(*b);
                    }
                    self.decls.entry(*scope).or_default().push(*b);
                }
            }
        }
        for list in self.decls.values_mut() {
            list.sort();
            list.dedup();
        }
    }

    fn scope_walk(
        &self,
        stmts: &[Stmt],
        chain: &mut Vec<usize>,
        declared: &mut HashMap<Binding, Vec<usize>>,
        used: &mut HashMap<Binding, Vec<Vec<usize>>>,
    ) {
        let calls = self.calls();
        let bufs = self.bufs();
        for stmt in stmts {
            match stmt {
                Stmt::Let(v, _) | Stmt::Load(v, ..) | Stmt::Intrinsic(Some(v), ..) => {
                    declared.insert(Binding::Var(*v), chain.clone());
                }
                Stmt::Call(_, _, results) => {
                    for v in results {
                        declared.insert(Binding::Var(*v), chain.clone());
                    }
                }
                Stmt::Host(c) => {
                    declared.insert(Binding::Status(*c), chain.clone());
                    for (i, b) in bufs.iter().enumerate() {
                        if b.call == *c {
                            declared.insert(Binding::Buf(i), chain.clone());
                        }
                    }
                }
                _ => {}
            }
            tidy::values(stmt, calls, &mut |s| {
                s.walk(&mut |v| {
                    let binding = match v {
                        Sym::Var(id, _) => Binding::Var(*id),
                        Sym::Status(c) => match &calls[*c].kind {
                            HostKind::SerialRecv {
                                block: false, data, ..
                            } => Binding::Buf(*data),
                            _ => Binding::Status(*c),
                        },
                        Sym::Value(b, ..) | Sym::Raw(b, ..) => Binding::Buf(*b),
                        _ => return,
                    };
                    used.entry(binding).or_default().push(chain.clone());
                })
            });
            match stmt {
                Stmt::If(_, a, b) => {
                    chain.push(key(a));
                    self.scope_walk(a, chain, declared, used);
                    chain.pop();
                    // `else if` is not a block of its own.
                    if let [Stmt::If(..)] = b.as_slice() {
                        self.scope_walk(b, chain, declared, used);
                    } else {
                        chain.push(key(b));
                        self.scope_walk(b, chain, declared, used);
                        chain.pop();
                    }
                }
                other => {
                    for child in other.children() {
                        chain.push(key(child));
                        self.scope_walk(child, chain, declared, used);
                        chain.pop();
                    }
                }
            }
        }
    }

    fn declare_hoisted(&mut self, stmts: &[Stmt]) {
        let Some(list) = self.decls.get(&key(stmts)).cloned() else {
            return;
        };
        for b in list {
            let mutable = if self.reassigned.contains(&b) {
                "mut "
            } else {
                ""
            };
            let line = format!("let {mutable}{};", self.name(b));
            self.line(&line);
        }
    }

    /// `let name = value;`, or `name = value;` for a hoisted binding.
    fn bind_text(&self, binding: Binding, value: &str) -> String {
        if self.hoisted.contains(&binding) {
            format!("{} = {value};", self.name(binding))
        } else {
            format!("let {} = {value};", self.name(binding))
        }
    }

    fn calls(&self) -> &'a [HostCall] {
        self.file.calls
    }

    fn bufs(&self) -> &'a [Buf] {
        self.file.bufs
    }

    /// Settle names, what is used, and the fail mode of each command, before printing.
    fn survey(&mut self, body: &[Stmt]) {
        let calls = self.calls();
        let bufs = self.bufs();
        self.read_vars = tidy::var_uses(body, calls).into_keys().collect();
        let mut used_bufs = HashSet::new();
        let mut used_status = HashSet::new();
        let mut frames: BTreeMap<u32, (i32, i32)> = BTreeMap::new();
        let mut note = |s: &S| {
            s.walk(&mut |v| match v {
                Sym::Raw(b, ..) | Sym::Value(b, ..) => {
                    used_bufs.insert(*b);
                }
                Sym::Status(c) => {
                    used_status.insert(*c);
                }
                Sym::Sp(f, o) => {
                    let e = frames.entry(*f).or_insert((*o, *o));
                    e.0 = e.0.min(*o);
                    e.1 = e.1.max(*o);
                }
                _ => {}
            })
        };
        tidy::walk(body, &mut |stmt| tidy::values(stmt, calls, &mut note));
        // Frame extents from the places themselves.
        tidy::walk(body, &mut |stmt| {
            let (f, lo, hi) = match stmt {
                Stmt::Load(_, Place::Frame(f, o), k) => (*f, *o, o.saturating_add(k.bytes as i32)),
                Stmt::Store(Place::Frame(f, o), _, n, _) => (*f, *o, o.saturating_add(*n as i32)),
                _ => return,
            };
            let e = frames.entry(f).or_insert((lo, hi));
            e.0 = e.0.min(lo);
            e.1 = e.1.max(hi);
        });
        // The executor folds alignment tests on the stack pointer, which a frame's base
        // has the 16-byte alignment of: start the copy there, and align it so.
        for e in frames.values_mut() {
            e.0 = e.0.wrapping_sub(e.0.rem_euclid(16));
        }
        self.used_bufs = used_bufs;
        self.used_status = used_status;
        self.frames = frames;

        // Loops, for labels.
        let mut loops = HashSet::new();
        tidy::walk(body, &mut |stmt| {
            if let Stmt::Loop(l, _) | Stmt::For(l, ..) = stmt {
                loops.insert(*l);
            }
        });
        self.loops = loops;
        let mut named = HashSet::new();
        named_labels(body, &mut Vec::new(), &mut named);
        self.named = named;

        let refs = tidy::refs(body, calls);
        let mut inlined = HashSet::new();
        inline_sites(body, calls, bufs, &refs, &mut inlined);
        self.inlined = inlined;

        // A `for` counter is `i`, `j`, `k` by how deep it is nested, as a person would
        // name it: loops side by side both count with `i`.
        fn counter_names(stmts: &[Stmt], depth: usize, out: &mut Vec<(VarId, &'static str)>) {
            for stmt in stmts {
                let deeper = match stmt {
                    Stmt::For(_, v, ..) => {
                        if let Some(name) = ["i", "j", "k"].get(depth) {
                            out.push((*v, name));
                        }
                        depth + 1
                    }
                    _ => depth,
                };
                for child in stmt.children() {
                    counter_names(child, deeper, out);
                }
            }
        }
        let mut counter_list = Vec::new();
        counter_names(body, 0, &mut counter_list);
        for (v, name) in counter_list {
            self.taken.insert(name.to_string());
            self.names.insert(Binding::Var(v), name.to_string());
        }

        // Names, in program order.
        let mut order: Vec<Binding> = Vec::new();
        tidy::walk(body, &mut |stmt| match stmt {
            Stmt::Let(v, _) | Stmt::Load(v, ..) | Stmt::Intrinsic(Some(v), ..) => {
                order.push(Binding::Var(*v))
            }
            Stmt::Call(_, _, results) => order.extend(results.iter().map(|v| Binding::Var(*v))),
            Stmt::Assign(v, _) | Stmt::For(_, v, ..) => order.push(Binding::Var(*v)),
            Stmt::Host(c) => {
                order.push(Binding::Status(*c));
                for (b, buf) in bufs.iter().enumerate() {
                    if buf.call == *c {
                        order.push(Binding::Buf(b));
                    }
                }
            }
            _ => {}
        });
        for binding in order {
            if self.names.contains_key(&binding) {
                continue;
            }
            // An inlined call's results are the call itself, named when printed.
            let call = match binding {
                Binding::Status(c) => Some(c),
                Binding::Buf(b) => Some(bufs[b].call),
                Binding::Var(_) => None,
            };
            if call.is_some_and(|c| self.inlined.contains(&c)) {
                continue;
            }
            if let Some(name) = self.source_name(binding) {
                let name = self.fresh(&name, false);
                self.names.insert(binding, name);
                continue;
            }
            let base = match binding {
                Binding::Var(v) => match self.file.vars[v].kind {
                    VarKind::Temp => "t".to_string(),
                    VarKind::Phi => "v".to_string(),
                    VarKind::Param(i) => format!("arg{i}"),
                    VarKind::Flag => "found".to_string(),
                },
                Binding::Status(c) => {
                    if !self.used_status.contains(&c) {
                        continue;
                    }
                    match &calls[c].kind {
                        HostKind::Command { .. } | HostKind::RawCommand(_) => "response".into(),
                        HostKind::SerialRecv { data, .. } => {
                            // A poll's status is the `Option` itself.
                            self.used_bufs.insert(*data);
                            continue;
                        }
                        _ => "status".into(),
                    }
                }
                Binding::Buf(b) => {
                    if !self.used_bufs.contains(&b) {
                        continue;
                    }
                    let buf = &bufs[b];
                    match (&calls[buf.call].kind, buf.role) {
                        (HostKind::Telemetry { path, .. }, BufRole::Value)
                        | (HostKind::Parameter { path, .. }, BufRole::Value) => {
                            snake(path.rsplit('.').next().unwrap_or(path))
                        }
                        (HostKind::Telemetry { path, .. }, BufRole::Time) => {
                            format!("{}_time", snake(path.rsplit('.').next().unwrap_or(path)))
                        }
                        (HostKind::Time(_), _) => "time".into(),
                        (HostKind::SerialRecv { .. }, BufRole::Data) => "received".into(),
                        _ => continue,
                    }
                }
            };
            let numbered = match binding {
                Binding::Var(v) => self.file.vars[v].kind != VarKind::Flag,
                _ => false,
            };
            let name = self.fresh(&base, numbered);
            self.names.insert(binding, name);
        }

        // Fail modes: a command whose status the library checked ran `Checked`.
        let mut commands = Vec::new();
        tidy::walk(body, &mut |stmt| {
            if let Stmt::Host(c) = stmt
                && matches!(
                    calls[*c].kind,
                    HostKind::Command { .. } | HostKind::RawCommand(_)
                )
            {
                commands.push(*c);
            }
        });
        for c in commands {
            let mode = if calls[c].checked {
                Mode::Checked
            } else {
                Mode::Permissive
            };
            self.modes.insert(c, mode);
        }
    }

    /// What the source called parameter `i` of this function, from the symbol file.
    fn source_param(&self, i: u32) -> Option<String> {
        let f = self.index?;
        let (_, params) = self.file.helpers_named.get(&f)?;
        params.as_ref()?.get(i as usize).cloned()
    }

    /// The variable the source bound what `binding` holds to, from the symbol file: the
    /// one variable declared on the line of its call whose type fits.
    fn source_name(&self, binding: Binding) -> Option<String> {
        let symbols = self.file.symbols?;
        let (c, want): (CallId, &[&str]) = match binding {
            Binding::Status(c) => (c, &["CmdResponse"]),
            Binding::Buf(b) => {
                let buf = &self.bufs()[b];
                let want: &[&str] = match (&self.calls()[buf.call].kind, buf.role) {
                    (HostKind::Telemetry { .. }, BufRole::Value)
                    | (HostKind::Parameter { .. }, BufRole::Value)
                    | (HostKind::SerialRecv { .. }, BufRole::Data) => &[],
                    (HostKind::Time(_), _) => &["TimeValue"],
                    _ => return None,
                };
                (buf.call, want)
            }
            Binding::Var(_) => return None,
        };
        let line = symbols.line(self.calls()[c].site?)?;
        let locals = symbols.locals(&line);
        // A value of a dictionary type: whatever the declared type, as long as it is not
        // one of the DSL's handles or a time, which a value is not.
        let fits = |ty: Option<&str>| match ty {
            Some(ty) if !want.is_empty() => want.contains(&ty),
            Some("Queue" | "Sender" | "TimeValue" | "CmdResponse") => false,
            // A `for` loop's iterator, which rustc names `iter`.
            Some(ty) if ty.starts_with("Range") || ty == "StepBy" || ty == "Rev" => false,
            _ => want.is_empty(),
        };
        let mut matching = locals.iter().filter(|l| fits(l.ty.as_deref()));
        let local = matching.next()?;
        if matching.next().is_some() || !is_ident(&local.name) {
            return None;
        }
        Some(local.name.clone())
    }

    fn fresh(&mut self, base: &str, numbered: bool) -> String {
        let mut candidate = if numbered {
            format!("{base}0")
        } else {
            base.to_string()
        };
        let mut n = 1;
        while self.taken.contains(&candidate) {
            candidate = format!("{base}{}{n}", if numbered { "" } else { "_" });
            n += 1;
        }
        self.taken.insert(candidate.clone());
        candidate
    }

    fn name(&self, binding: Binding) -> String {
        self.names
            .get(&binding)
            .cloned()
            .unwrap_or_else(|| match binding {
                Binding::Var(v) => format!("t{v}"),
                Binding::Status(c) => format!("status{c}"),
                Binding::Buf(b) => format!("value{b}"),
            })
    }

    // -----------------------------------------------------------------------------------
    // Functions and statements

    fn function(&mut self, f: &Decompiled) -> String {
        let mut text = String::new();
        let params: Vec<String> = f
            .params
            .iter()
            .map(|v| {
                let ty = self.file.vars[*v].ty;
                self.var_rt.insert(*v, wasm_rt(ty));
                format!("{}: {}", self.name(Binding::Var(*v)), ty.rust())
            })
            .collect();
        let ret = match f.results.first() {
            Some(t) => format!(" -> {}", t.rust()),
            None => String::new(),
        };
        if self.is_main {
            text.push_str("#[fprime_main]\npub fn main() {\n");
            text.push_str(IMAGE_MARK);
        } else {
            writeln!(
                text,
                "unsafe fn {}({}){ret} {{",
                self.file.helper_name(f.index),
                params.join(", ")
            )
            .unwrap();
        }

        self.depth = 1;
        let mut body = String::new();
        std::mem::swap(&mut self.out, &mut body);

        // Variables assigned where paths merge are declared up front. Each path into a
        // merge assigns once, so only one assigned in a loop needs to be `mut`.
        let mut phis = BTreeSet::new();
        let mut reassigned = HashSet::new();
        fn assigns(
            stmts: &[Stmt],
            vars: &[Var],
            in_loop: bool,
            phis: &mut BTreeSet<VarId>,
            again: &mut HashSet<VarId>,
        ) {
            let mut here = HashSet::new();
            for stmt in stmts {
                if let Stmt::Assign(v, _) = stmt
                    && vars[*v].kind != VarKind::Flag
                {
                    phis.insert(*v);
                    if in_loop || !here.insert(*v) {
                        again.insert(*v);
                    }
                }
                let looped = in_loop || matches!(stmt, Stmt::Loop(..) | Stmt::For(..));
                for child in stmt.children() {
                    assigns(child, vars, looped, phis, again);
                }
            }
        }
        assigns(&f.body, self.file.vars, false, &mut phis, &mut reassigned);
        for v in &phis {
            let ty = self.file.vars[*v].ty;
            self.var_rt.insert(*v, wasm_rt(ty));
            let mutable = if reassigned.contains(v) { "mut " } else { "" };
            let line = format!(
                "let {mutable}{}: {};",
                self.name(Binding::Var(*v)),
                ty.rust()
            );
            self.line(&line);
        }
        // A stack frame the decompiler could not follow, kept as its bytes: aligned as the
        // original's was, which the executor folded alignment tests with.
        for (f_id, (lo, hi)) in self.frames.clone() {
            self.file.helpers.insert("frame");
            let size = (i64::from(hi) - i64::from(lo)).max(1);
            self.line(&format!(
                "let mut __frame{f_id}_bytes = __Frame([0u8; {size}]);"
            ));
            self.line(&format!("let __frame{f_id} = &mut __frame{f_id}_bytes.0;"));
        }

        let all_permissive =
            !self.modes.is_empty() && self.modes.values().all(|m| *m == Mode::Permissive);
        let mut mode = Mode::Checked;
        if all_permissive && self.is_main {
            self.line("set_fail_mode(FailMode::Permissive);");
            mode = Mode::Permissive;
        }
        let mut header = std::mem::take(&mut self.out);

        self.block(&f.body, &mut mode);

        // Serial ports, declared once each, before anything uses them.
        let mut ports = String::new();
        for (name, decl) in &self.ports {
            writeln!(ports, "    let {name} = {decl};").unwrap();
        }
        header.push_str(&ports);

        let rendered = std::mem::take(&mut self.out);
        std::mem::swap(&mut self.out, &mut body);
        text.push_str(&header);
        text.push_str(&rendered);
        text.push_str("}\n");
        text
    }

    fn line(&mut self, text: &str) {
        for _ in 0..self.depth {
            self.out.push_str("    ");
        }
        if !self.pending.is_empty() {
            let notes = std::mem::take(&mut self.pending).join(", ");
            // After an opening brace, `rustfmt` would move it into the block: above, then.
            if text.ends_with('{') {
                writeln!(self.out, "// {notes}").unwrap();
                for _ in 0..self.depth {
                    self.out.push_str("    ");
                }
                self.out.push_str(text);
            } else {
                write!(self.out, "{text} // {notes}").unwrap();
            }
        } else {
            self.out.push_str(text);
        }
        self.out.push('\n');
    }

    /// Say where call `c` was made after the next line printed, which makes it.
    fn note(&mut self, c: CallId) {
        if let Some(note) = self.file.notes.get(&c)
            && !self.pending.contains(note)
        {
            self.pending.push(note.clone());
        }
    }

    fn block(&mut self, stmts: &[Stmt], mode: &mut Mode) {
        self.declare_hoisted(stmts);
        self.stmts(stmts, mode);
    }

    fn stmts(&mut self, stmts: &[Stmt], mode: &mut Mode) {
        for stmt in stmts {
            match stmt {
                Stmt::Host(c) if self.inlined.contains(c) => {
                    self.switch_mode(*c, mode);
                    self.inline(*c);
                }
                _ => self.stmt(stmt, mode),
            }
        }
    }

    /// Name an inlined call's results after the call, for the `if` that reads them.
    fn inline(&mut self, c: CallId) {
        self.note(c);
        match &self.calls()[c].kind {
            HostKind::Command { path, args } => {
                let args: Vec<String> = args.iter().map(|a| self.arg(a, false)).collect();
                let text = format!("{path}({})", args.join(", "));
                self.names.insert(Binding::Status(c), text);
            }
            HostKind::Telemetry { path, value, .. } => {
                let text = format!("{path}().0");
                self.names.insert(Binding::Buf(*value), text);
            }
            HostKind::Parameter { path, value } => {
                let text = format!("{path}()");
                self.names.insert(Binding::Buf(*value), text);
            }
            _ => unreachable!("only these are inlined"),
        }
    }

    /// `set_fail_mode` before command `c`, if it runs in a mode other than `mode`.
    fn switch_mode(&mut self, c: CallId, mode: &mut Mode) {
        if let Some(want) = self.modes.get(&c).copied()
            && want != *mode
        {
            let line = match want {
                Mode::Checked => "set_fail_mode(FailMode::Checked);",
                Mode::Permissive => "set_fail_mode(FailMode::Permissive);",
                Mode::Unknown => unreachable!("a command's own mode is known"),
            };
            self.line(line);
            *mode = want;
        }
        // The call is on the next line, not `set_fail_mode`'s.
        self.note(c);
    }

    fn nested(&mut self, open: &str, body: &[Stmt], mode: &mut Mode) {
        self.line(open);
        self.depth += 1;
        self.block(body, mode);
        self.depth -= 1;
    }

    /// `'l: ` before a loop, if anything names it.
    fn loop_label(&self, l: LabelId) -> String {
        if self.named.contains(&l) {
            format!("{}: ", self.label(l))
        } else {
            String::new()
        }
    }

    /// A `break`/`continue` of `l` needs no label: `l` is the innermost loop, with no
    /// labeled block in between (where Rust refuses an unlabeled one).
    fn bare(&self, l: LabelId) -> bool {
        self.enclosing.last() == Some(&l) && self.loops.contains(&l)
    }

    fn label(&self, l: LabelId) -> String {
        if self.loops.contains(&l) {
            format!("'l{l}")
        } else {
            format!("'b{l}")
        }
    }

    /// [`Self::stmt_inner`], keeping the fail mode honest across control flow: if anything
    /// inside a compound statement runs in a different mode, which mode holds after it (and,
    /// for a loop, at the top of its body) depends on the path.
    fn stmt(&mut self, stmt: &Stmt, mode: &mut Mode) {
        let compound = matches!(
            stmt,
            Stmt::If(..) | Stmt::Block(..) | Stmt::Loop(..) | Stmt::For(..) | Stmt::Match(..)
        );
        if !compound {
            return self.stmt_inner(stmt, mode);
        }
        let before = *mode;
        let mut uniform = true;
        tidy::walk(std::slice::from_ref(stmt), &mut |s| {
            if let Stmt::Host(c) = s
                && let Some(m) = self.modes.get(c)
                && Some(*m) != Some(before).filter(|b| *b != Mode::Unknown)
            {
                uniform = false;
            }
        });
        if !uniform && matches!(stmt, Stmt::Loop(..) | Stmt::For(..)) {
            *mode = Mode::Unknown;
        }
        self.stmt_inner(stmt, mode);
        *mode = if uniform { before } else { Mode::Unknown };
    }

    fn stmt_inner(&mut self, stmt: &Stmt, mode: &mut Mode) {
        match stmt {
            // A flag is declared where it starts false, and is a `bool`.
            Stmt::Let(v, value) if self.file.vars[*v].kind == VarKind::Flag => {
                self.var_rt.insert(*v, Rt::Bool);
                let truth = if value.as_i64() == Some(0) {
                    "false"
                } else {
                    "true"
                };
                let line = format!("let mut {} = {truth};", self.name(Binding::Var(*v)));
                self.line(&line);
            }
            Stmt::Assign(v, value) if self.file.vars[*v].kind == VarKind::Flag => {
                let truth = if value.as_i64() == Some(0) {
                    "false"
                } else {
                    "true"
                };
                let line = format!("{} = {truth};", self.name(Binding::Var(*v)));
                self.line(&line);
            }
            Stmt::Let(v, value) => {
                let r = self.expr(value, None);
                self.var_rt.insert(*v, r.rt.clone());
                let line = self.bind_text(Binding::Var(*v), &r.text);
                self.line(&line);
            }
            Stmt::Assign(v, value) => {
                let want = self
                    .var_rt
                    .get(v)
                    .cloned()
                    .unwrap_or_else(|| wasm_rt(self.file.vars[*v].ty));
                let r = self.expr(value, Some(&want));
                let line = format!("{} = {};", self.name(Binding::Var(*v)), r.text);
                self.line(&line);
            }
            Stmt::Load(v, place, kind) => {
                self.file.helpers.insert("memory");
                let addr = self.place(place);
                let loaded = match kind.ty {
                    Ty::F32 => "f32".to_string(),
                    Ty::F64 => "f64".to_string(),
                    _ => layout::int_rust(int_kind(kind.bytes, kind.signed)).to_string(),
                };
                // Narrow loads extend, and unsigned ones change type: either way a cast.
                let cast = if kind.ty.is_int() && (kind.bytes < kind.ty.bytes() || !kind.signed) {
                    format!(" as {}", kind.ty.rust())
                } else {
                    String::new()
                };
                self.var_rt.insert(*v, wasm_rt(kind.ty));
                let line = self.bind_text(
                    Binding::Var(*v),
                    &format!("unsafe {{ __load::<{loaded}>({addr}) }}{cast}"),
                );
                self.line(&line);
            }
            Stmt::Store(place, ty, bytes, value) => {
                self.file.helpers.insert("memory");
                let addr = self.place(place);
                let stored = match ty {
                    Ty::F32 => Rt::F32,
                    Ty::F64 => Rt::F64,
                    _ => Rt::Int(int_kind(*bytes, false)),
                };
                let v = self.expr(value, Some(&stored));
                let line = format!(
                    "unsafe {{ __store::<{}>({addr}, {}) }};",
                    rt_text(&stored),
                    v.text
                );
                self.line(&line);
            }
            Stmt::Host(c) => self.host(*c, mode),
            // `if a { if b { x } }` where `b` reads a call written into it, which `tidy`
            // could not join because the call sits between them: `if a && b { x }`. The
            // call runs only when `a` holds, either way, as long as that is a real `&&`
            // ([`super::sym::and_then`]). Not where the call needs `set_fail_mode`, which
            // cannot go in the condition.
            Stmt::If(c, then, els)
                if els.is_empty()
                    && let [Stmt::Host(call), Stmt::If(c2, inner, e2)] = then.as_slice()
                    && e2.is_empty()
                    && self.inlined.contains(call)
                    && self.modes.get(call).is_none_or(|m| m == mode)
                    && let Some(both) = super::sym::and_then(c.clone(), c2.clone()) =>
            {
                self.inline(*call);
                let cond = self.cond(&both);
                self.line(&format!("if {cond} {{"));
                self.depth += 1;
                self.declare_hoisted(then);
                self.block(inner, mode);
                self.depth -= 1;
                self.line("}");
            }
            Stmt::If(c, then, els) => {
                // `if !c { a } else { b }` reads better the right way round.
                let (cond, then, els) = if !els.is_empty()
                    && !matches!(els.as_slice(), [Stmt::If(..)])
                    && let Sym::Un(_, UnOp::Eqz, inner) = &**c
                    && super::sym::is_bool(inner)
                {
                    (self.cond(inner), els, then)
                } else {
                    (self.cond(c), then, els)
                };
                // Each arm starts in the mode the `if` was entered in.
                let start = *mode;
                self.nested(&format!("if {cond} {{"), then, mode);
                let mut els = els;
                loop {
                    match els.as_slice() {
                        [] => {
                            self.line("}");
                            break;
                        }
                        [Stmt::If(c2, t2, e2)] => {
                            let cond = self.cond(c2);
                            *mode = start;
                            self.nested(&format!("}} else if {cond} {{"), t2, mode);
                            els = e2;
                        }
                        _ => {
                            *mode = start;
                            self.nested("} else {", els, mode);
                            self.line("}");
                            break;
                        }
                    }
                }
            }
            Stmt::Block(l, body) => {
                let label = self.label(*l);
                self.enclosing.push(*l);
                self.nested(&format!("{label}: {{"), body, mode);
                self.enclosing.pop();
                self.line("}");
            }
            Stmt::Loop(l, body) => {
                // `loop { if c { break } rest }` is `while !c { rest }`, with the call the
                // test reads written into it. Not where that call needs `set_fail_mode`:
                // that cannot go in the condition.
                let exit = |s: &Stmt| match s {
                    Stmt::If(c, t, e)
                        if e.is_empty() && matches!(t.as_slice(), [Stmt::Break(x)] if x == l) =>
                    {
                        Some(c.clone())
                    }
                    _ => None,
                };
                let head = match body.as_slice() {
                    [Stmt::Host(call), test, ..]
                        if self.inlined.contains(call)
                            && self.modes.get(call).is_none_or(|m| m == mode) =>
                    {
                        exit(test).map(|c| (Some(*call), c, 2))
                    }
                    [test, ..] => exit(test).map(|c| (None, c, 1)),
                    _ => None,
                };
                if let Some((call, test, n)) = head {
                    if let Some(call) = call {
                        self.inline(call);
                    }
                    let cond = self.cond(&super::sym::eqz(test));
                    let open = format!("{}while {cond} {{", self.loop_label(*l));
                    self.enclosing.push(*l);
                    self.line(&open);
                    self.depth += 1;
                    self.declare_hoisted(body);
                    self.stmts(&body[n..], mode);
                    self.depth -= 1;
                    self.enclosing.pop();
                    self.line("}");
                    return;
                }
                let open = format!("{}loop {{", self.loop_label(*l));
                self.enclosing.push(*l);
                self.nested(&open, body, mode);
                self.enclosing.pop();
                self.line("}");
            }
            Stmt::For(l, v, counted, body) => {
                let ty = self.file.vars[*v].ty;
                self.var_rt.insert(*v, wasm_rt(ty));
                let counter = if self.read_vars.contains(v) {
                    self.name(Binding::Var(*v))
                } else {
                    "_".to_string()
                };
                let range = range_text(counted, ty, counter == "_");
                let open = format!("{}for {counter} in {range} {{", self.loop_label(*l));
                self.enclosing.push(*l);
                self.nested(&open, body, mode);
                self.enclosing.pop();
                self.line("}");
            }
            Stmt::Break(l) => {
                let line = match self.bare(*l) {
                    true => "break;".to_string(),
                    false => format!("break {};", self.label(*l)),
                };
                self.line(&line);
            }
            Stmt::Continue(l) => {
                let line = match self.bare(*l) {
                    true => "continue;".to_string(),
                    false => format!("continue {};", self.label(*l)),
                };
                self.line(&line);
            }
            Stmt::Return(values) => match values.first() {
                Some(v) => {
                    let r = self.expr(v, Some(&wasm_rt(v.ty())));
                    let line = format!("return {};", r.text);
                    self.line(&line);
                }
                None => self.line("return;"),
            },
            Stmt::Panic(code) => match code {
                0 => self.line("panic!();"),
                c => match PANICS.get(*c as usize) {
                    Some(name) => self.line(&format!("panic(PanicCode::{name});")),
                    None => self.line(&format!("panic!(\"fprime_v1 panic code {c}\");")),
                },
            },
            Stmt::Exit(code) => {
                let r = self.expr(code, Some(&Rt::Int(IntegerKind::I32)));
                let line = format!("exit({});", r.text);
                self.line(&line);
            }
            Stmt::Trap(why) if why == "unreachable" => self.line("unreachable!();"),
            Stmt::Trap(why) => self.line(&format!("unreachable!({why:?});")),
            Stmt::Edge(_) => {}
            Stmt::Match(s, arms, default) => {
                let scrutinee = self.expr(s, Some(&Rt::Int(IntegerKind::U32)));
                self.line(&format!("match {} {{", scrutinee.text));
                self.depth += 1;
                let start = *mode;
                let cases = arms.iter().map(|(cases, arm)| {
                    let pattern: Vec<String> = cases.iter().map(u32::to_string).collect();
                    (pattern.join(" | "), arm)
                });
                for (pattern, arm) in cases.chain([("_".to_string(), default)]) {
                    *mode = start;
                    if arm.is_empty() {
                        self.line(&format!("{pattern} => {{}}"));
                    } else {
                        self.nested(&format!("{pattern} => {{"), arm, mode);
                        self.line("}");
                    }
                }
                self.depth -= 1;
                self.line("}");
            }
            Stmt::Call(f, args, results) => {
                let args: Vec<String> = args
                    .iter()
                    .map(|a| self.expr(a, Some(&wasm_rt(a.ty()))).text)
                    .collect();
                let call = format!(
                    "unsafe {{ {}({}) }}",
                    self.file.helper_name(*f),
                    args.join(", ")
                );
                match results.first() {
                    Some(v) => {
                        self.var_rt.insert(*v, wasm_rt(self.file.vars[*v].ty));
                        let line = self.bind_text(Binding::Var(*v), &call);
                        self.line(&line);
                    }
                    None => self.line(&format!("{call};")),
                }
            }
            Stmt::GlobalSet(g, v) => {
                self.file.helpers.insert(global_helper(*g));
                let r = self.expr(v, Some(&wasm_rt(v.ty())));
                self.line(&format!("unsafe {{ GLOBAL_{g} = {} }};", r.text));
            }
            Stmt::Intrinsic(result, name, args) => {
                let args: Vec<String> = args
                    .iter()
                    .map(|a| self.expr(a, Some(&wasm_rt(a.ty()))).text)
                    .collect();
                let call = match *name {
                    "memory_size" => "core::arch::wasm32::memory_size(0) as i32".to_string(),
                    "memory_grow" => format!(
                        "core::arch::wasm32::memory_grow(0, {} as usize) as i32",
                        args.join(", ")
                    ),
                    other => format!("unimplemented!(\"{other}\")"),
                };
                match result.filter(|v| self.read_vars.contains(v)) {
                    Some(v) => {
                        self.var_rt.insert(v, wasm_rt(self.file.vars[v].ty));
                        let line = self.bind_text(Binding::Var(v), &call);
                        self.line(&line);
                    }
                    None => self.line(&format!("{call};")),
                }
            }
        }
    }

    fn place(&mut self, place: &Place) -> String {
        match place {
            Place::Abs(a) => {
                self.file.helpers.insert("absolute");
                if self.file.relocate.is_some() {
                    format!("__at({a})")
                } else {
                    format!("{a}")
                }
            }
            Place::Frame(f, o) => {
                let lo = self.frames.get(f).map_or(*o, |e| e.0);
                format!(
                    "__frame{f}.as_mut_ptr() as usize + {}",
                    i64::from(*o) - i64::from(lo)
                )
            }
            Place::Dyn(p, off) => {
                // Computed, so perhaps one of the original's addresses.
                self.file.helpers.insert("absolute");
                let r = self.expr(p, Some(&Rt::Int(IntegerKind::U32)));
                let address = if *off == 0 {
                    format!("{} as usize", r.before_angle(CAST))
                } else {
                    format!("{} as usize + {off}", r.before_angle(CAST))
                };
                if self.file.relocate.is_some() {
                    format!("__at({address})")
                } else {
                    address
                }
            }
        }
    }

    fn host(&mut self, c: CallId, mode: &mut Mode) {
        let call = &self.calls()[c];
        let status = self
            .names
            .get(&Binding::Status(c))
            .filter(|_| self.used_status.contains(&c))
            .cloned();
        let hoisted = self.hoisted.contains(&Binding::Status(c))
            || self
                .bufs()
                .iter()
                .enumerate()
                .any(|(i, b)| b.call == c && self.hoisted.contains(&Binding::Buf(i)));
        let bind = |call_text: String, name: Option<String>| match name {
            Some(n) if hoisted => format!("{n} = {call_text};"),
            Some(n) => format!("let {n} = {call_text};"),
            None => format!("{call_text};"),
        };

        if !matches!(
            call.kind,
            HostKind::Command { .. } | HostKind::RawCommand(_)
        ) {
            self.note(c);
        }
        match &call.kind {
            HostKind::Command { path, args } => {
                self.switch_mode(c, mode);
                let args: Vec<String> = args.iter().map(|a| self.arg(a, false)).collect();
                let text = format!("{path}({})", args.join(", "));
                let line = bind(text, status);
                self.line(&line);
            }
            HostKind::RawCommand(bytes) => {
                self.switch_mode(c, mode);
                let bytes: Vec<String> = bytes
                    .iter()
                    .map(|b| self.expr(b, Some(&Rt::Int(IntegerKind::U8))).text)
                    .collect();
                let text = format!("unsafe {{ command(&[{}]) }}", bytes.join(", "));
                let line = bind(text, status);
                self.line(&line);
            }
            HostKind::Telemetry { path, value, time } => {
                let v = self.buf_name(*value);
                let t = self.buf_name(*time);
                let line = match (v, t) {
                    (None, None) => format!("{path}();"),
                    (v, t) => format!(
                        "{}({}, {}) = {path}();",
                        if hoisted { "" } else { "let " },
                        v.unwrap_or_else(|| "_".into()),
                        t.unwrap_or_else(|| "_".into())
                    ),
                };
                self.line(&line);
            }
            HostKind::Parameter { path, value } => {
                let line = bind(format!("{path}()"), self.buf_name(*value));
                self.line(&line);
            }
            HostKind::Time(buf) => {
                let line = bind("now()".into(), self.buf_name(*buf));
                self.line(&line);
            }
            HostKind::Event {
                severity: sev,
                message,
            } => {
                let line = match severity(*sev) {
                    Some(name) => format!("message(EventSeverity::{name}, {message:?});"),
                    None => format!(
                        "unsafe {{ event({sev}, {message:?}.as_ptr() as i32, {} ) }};",
                        message.len()
                    ),
                };
                self.line(&line);
            }
            HostKind::Sleep { absolute, us } => {
                let r = self.expr(us, Some(&Rt::Int(IntegerKind::U64)));
                let f = if *absolute { "asleep" } else { "rsleep" };
                self.line(&format!("{f}({});", r.text));
            }
            HostKind::SerialSend { port, ty, value } => {
                let handle = self.port("serial_out", port, ty);
                let value = match ty {
                    SerialTy::Int(k) => self.expr(&value[0], Some(&Rt::Int(*k))).text,
                    SerialTy::Bytes(_) | SerialTy::Str(_) => {
                        let items: Vec<String> = value
                            .iter()
                            .map(|b| self.expr(b, Some(&Rt::Int(IntegerKind::U8))).text)
                            .collect();
                        format!("[{}]", items.join(", "))
                    }
                };
                self.line(&format!("{handle}.send({value});"));
            }
            HostKind::SerialRecv {
                port,
                ty,
                block,
                data,
            } => {
                let handle = self.port("serial_in", port, ty);
                let method = if *block { "recv_block" } else { "recv_poll" };
                let line = bind(format!("{handle}.{method}()"), self.buf_name(*data));
                self.line(&line);
            }
            HostKind::Raw {
                import,
                args,
                returns,
            } => {
                let (params, name, pointers) = match self.file.raw_imports.get(import) {
                    Some(raw) => (raw.params.clone(), raw.ident(*import), raw.pointers()),
                    None => (vec![], format!("import{import}"), &[][..]),
                };
                let relocating = self.file.relocate.is_some();
                let args: Vec<String> = args
                    .iter()
                    .enumerate()
                    .map(|(i, a)| {
                        if relocating && pointers.contains(&i) {
                            let r = self.expr(a, Some(&Rt::Int(IntegerKind::U32)));
                            return format!("__at({} as usize) as i32", r.before_angle(CAST));
                        }
                        let ty = params.get(i).copied().unwrap_or(a.ty());
                        self.expr(a, Some(&wasm_rt(ty))).text
                    })
                    .collect();
                let text = format!("unsafe {{ {name}({}) }}", args.join(", "));
                let line = if *returns {
                    bind(text, status)
                } else {
                    format!("{text};")
                };
                self.line(&line);
            }
        }
    }

    fn buf_name(&self, b: BufId) -> Option<String> {
        if self.used_bufs.contains(&b) {
            Some(self.name(Binding::Buf(b)))
        } else {
            None
        }
    }

    /// The handle for a serial port: declared once up front when the port is a constant;
    /// otherwise made where it is used, from the value it is computed from.
    fn port(&mut self, direction: &str, port: &S, ty: &SerialTy) -> String {
        let Some(index) = port.as_i64() else {
            let index = self.expr(port, Some(&Rt::Int(IntegerKind::I32))).text;
            return format!("{direction}!({}, {index})", ty.rust());
        };
        let sending = direction == "serial_out";
        if let Some(name) = self.port_names.get(&(sending, index)) {
            return name.clone();
        }
        let source = self
            .file
            .symbols
            .and_then(|symbols| symbols.port(sending, index))
            .filter(|name| is_ident(name))
            .map(str::to_string);
        // `-1` is a port only a broken module names; it still needs a name.
        let name = if let Some(name) = source {
            self.fresh(&name, false)
        } else if index < 0 {
            format!("{direction}_neg{}", index.unsigned_abs())
        } else {
            format!("{direction}_{index}")
        };
        self.ports
            .entry(name.clone())
            .or_insert_with(|| format!("{direction}!({}, {index})", ty.rust()));
        self.port_names.insert((sending, index), name.clone());
        name
    }

    fn arg(&mut self, arg: &Arg, qualified: bool) -> String {
        self.arg_at(arg, qualified, true)
    }

    fn arg_at(&mut self, arg: &Arg, qualified: bool, top: bool) -> String {
        match arg {
            Arg::Lit(text) => text.clone(),
            Arg::Str(text) if top => format!("{text:?}"),
            Arg::Str(text) => format!("StrTruncate::truncate({text:?})"),
            Arg::Enum(path, variant) => {
                if qualified {
                    format!("{path}::{}", ident(variant))
                } else {
                    ident(variant)
                }
            }
            Arg::Sym(s, layout) => self.expr(s, Some(&rt_of(layout))).text,
            Arg::Array(items) => {
                let items: Vec<String> = items
                    .iter()
                    .map(|a| self.arg_at(a, qualified, false))
                    .collect();
                format!("[{}]", items.join(", "))
            }
            Arg::Struct(name, fields) => {
                let short = name.rsplit('.').next().unwrap_or(name);
                let fields: Vec<String> = fields
                    .iter()
                    .map(|(f, a)| format!("{}: {}", ident(f), self.arg_at(a, qualified, false)))
                    .collect();
                format!("{} {{ {} }}", ident(short), fields.join(", "))
            }
            Arg::Cond(c, a, b) => {
                let cond = self.cond(c);
                let a = self.arg_at(a, true, top);
                let b = self.arg_at(b, true, top);
                format!("if {cond} {{ {a} }} else {{ {b} }}")
            }
        }
    }

    // -----------------------------------------------------------------------------------
    // Expressions

    fn cond(&mut self, s: &S) -> String {
        self.expr(s, Some(&Rt::Bool)).text
    }

    fn expr(&mut self, s: &S, want: Option<&Rt>) -> R {
        // `(x & 255) as u8` is `x as u8`: the cast drops what the mask does.
        if let Some(Rt::Int(k)) = want
            && let Sym::Bin(ty, BinOp::And, x, m) = &**s
            && ty.is_int()
            && let bits = layout::int_bytes(*k) * 8
            && bits < ty.bytes() * 8
            && let low = (1i64 << bits) - 1
            && m.as_i64().is_some_and(|m| m & low == low)
        {
            return self.expr(x, want);
        }
        let r = self.raw(s, want);
        match want {
            Some(w) => coerce(r, w),
            None => r,
        }
    }

    /// The Rust type `s` prints as, without printing it.
    fn nat(&self, s: &Sym) -> Rt {
        match s {
            Sym::I32(_) | Sym::Sp(..) => Rt::Int(IntegerKind::I32),
            Sym::I64(_) => Rt::Int(IntegerKind::I64),
            Sym::F32(_) => Rt::F32,
            Sym::F64(_) => Rt::F64,
            Sym::Var(v, ty) => self.var_rt.get(v).cloned().unwrap_or_else(|| wasm_rt(*ty)),
            Sym::Global(_, ty) => wasm_rt(*ty),
            Sym::Status(c) => match &self.calls()[*c].kind {
                HostKind::Command { .. } | HostKind::RawCommand(_) => Rt::Response,
                HostKind::SerialRecv { block: false, .. } => Rt::Other,
                _ => Rt::Int(IntegerKind::I32),
            },
            Sym::Value(b, off, len) => self
                .field(*b, *off, *len)
                .map(|(_, rt)| unsigned_bits(rt, s.ty()))
                .unwrap_or_else(|| wasm_rt(s.ty())),
            Sym::Raw(b, off, len) if *len == 1 => self
                .field(*b, *off, *len)
                .map(|(_, rt)| unsigned_bits(rt, s.ty()))
                .unwrap_or_else(|| wasm_rt(s.ty())),
            Sym::Raw(..) => wasm_rt(s.ty()),
            Sym::Bin(ty, op, a, b) => {
                let logical = matches!(op, BinOp::And | BinOp::Or | BinOp::Xor)
                    && self.nat(a) == Rt::Bool
                    && self.nat(b) == Rt::Bool;
                if op.is_compare() || logical {
                    Rt::Bool
                } else {
                    self.arith(*ty, *op, a, b)
                }
            }
            Sym::Un(ty, op, a) => match op {
                UnOp::Eqz => Rt::Bool,
                UnOp::Wrap => match self.nat(a) {
                    Rt::Int(IntegerKind::U64) => Rt::Int(IntegerKind::U32),
                    _ => Rt::Int(IntegerKind::I32),
                },
                UnOp::ExtendI32U => match self.nat(a) {
                    Rt::Int(k) if !layout::int_signed(k) => Rt::Int(IntegerKind::U64),
                    _ => Rt::Int(IntegerKind::I64),
                },
                UnOp::ExtendI32S => Rt::Int(IntegerKind::I64),
                UnOp::TruncF(signed, t) => Rt::Int(int_kind(t.bytes(), *signed)),
                UnOp::ConvertI(_, t) => wasm_rt(*t),
                UnOp::Reinterpret => match self.nat(a) {
                    Rt::F32 if *ty == Ty::I32 => Rt::F32,
                    Rt::F64 if *ty == Ty::I64 => Rt::F64,
                    _ => wasm_rt(super::sym::un_result(*ty, *op)),
                },
                _ => match self.nat(a) {
                    r @ Rt::Int(k) if ty.is_int() && layout::int_bytes(k) == ty.bytes() => r,
                    _ => wasm_rt(super::sym::un_result(*ty, *op)),
                },
            },
            Sym::Select(_, a, b) => {
                if a.is_const() {
                    self.nat(b)
                } else {
                    self.nat(a)
                }
            }
            Sym::Bswap(ty, n, a) => match self.nat(a) {
                r @ Rt::Int(k) if layout::int_bytes(k) == *n && *n == ty.bytes() => r,
                _ => wasm_rt(*ty),
            },
        }
    }

    /// The type an arithmetic operation is carried out in.
    fn arith(&self, ty: Ty, op: BinOp, a: &Sym, b: &Sym) -> Rt {
        use BinOp::*;
        if !ty.is_int() {
            return wasm_rt(ty);
        }
        let width = ty.bytes();
        let pick = |s: &Sym| -> Option<IntegerKind> {
            if s.is_const() {
                return None;
            }
            match self.nat(s) {
                Rt::Int(k) => Some(k),
                Rt::Enum { repr, .. } => Some(repr),
                Rt::Bool => Some(int_kind(width, false)),
                Rt::Response => Some(IntegerKind::I32),
                _ => None,
            }
        };
        let kind = pick(a).or_else(|| pick(b));
        let mut kind = match kind {
            Some(k) if layout::int_bytes(k) == width => k,
            Some(k) => int_kind(width, layout::int_signed(k)),
            None => int_kind(width, true),
        };
        let required = match op {
            DivS | RemS | ShrS | LtS | GtS | LeS | GeS => Some(true),
            DivU | RemU | ShrU | LtU | GtU | LeU | GeU => Some(false),
            _ => None,
        };
        if let Some(signed) = required
            && layout::int_signed(kind) != signed
        {
            kind = int_kind(width, signed);
        }
        Rt::Int(kind)
    }

    /// The field of buffer `b` at `[off, off + len)`, as Rust.
    fn field(&self, b: BufId, off: u32, len: u32) -> Option<(String, Rt)> {
        self.field_prec(b, off, len).map(|(text, rt, _)| (text, rt))
    }

    /// [`Self::field`], with the precedence of the text.
    fn field_prec(&self, b: BufId, off: u32, len: u32) -> Option<(String, Rt, u8)> {
        let buf = &self.bufs()[b];
        let name = self.names.get(&Binding::Buf(b))?.clone();
        let poll = matches!(
            self.calls()[buf.call].kind,
            HostKind::SerialRecv { block: false, .. }
        );
        let name = if poll {
            format!("{name}.unwrap()")
        } else {
            name
        };
        let layout = buf.layout.as_ref()?;
        if let Some((path, leaf)) = layout.leaf_at(off, len) {
            return Some((format!("{name}{}", path_text(&path)), rt_of(leaf), ATOM));
        }
        // A string's length prefix.
        if len == 2
            && let Some(path) = layout.string_at(off)
        {
            return Some((
                format!("{name}{}.len() as u16", path_text(&path)),
                Rt::Int(IntegerKind::U16),
                CAST,
            ));
        }
        // Part of one integer field: its low bytes are a truncation, others a shift.
        if let Some((path, Layout::Int(kind), start)) = layout.leaf_containing(off, len) {
            let width = layout::int_bytes(*kind);
            let shift = (width - (off - start) - len) * 8;
            let target = int_kind(len, false);
            let field = format!("{name}{}", path_text(&path));
            let text = if shift == 0 {
                format!("{field} as {}", layout::int_rust(target))
            } else {
                format!("({field} >> {shift}) as {}", layout::int_rust(target))
            };
            return Some((text, Rt::Int(target), CAST));
        }
        // Several bytes of a byte array: the integer they spell, big-endian.
        let leaves = layout.leaves_in(off, len)?;
        if matches!(len, 2 | 4 | 8)
            && leaves
                .iter()
                .all(|(_, l)| **l == Layout::Int(IntegerKind::U8))
        {
            let target = int_kind(len, false);
            let bytes: Vec<String> = leaves
                .iter()
                .map(|(p, _)| format!("{name}{}", path_text(p)))
                .collect();
            return Some((
                format!(
                    "{}::from_be_bytes([{}])",
                    layout::int_rust(target),
                    bytes.join(", ")
                ),
                Rt::Int(target),
                ATOM,
            ));
        }
        None
    }

    fn raw(&mut self, s: &S, want: Option<&Rt>) -> R {
        match &**s {
            Sym::I32(v) => self.literal(i64::from(*v), Ty::I32, want),
            Sym::I64(v) => self.literal(*v, Ty::I64, want),
            Sym::F32(bits) => {
                let text = f32_text(f32::from_bits(*bits));
                let prec = if text.starts_with('-') { UNARY } else { ATOM };
                R::new(text, Rt::F32, prec)
            }
            Sym::F64(bits) => {
                let text = f64_text(f64::from_bits(*bits));
                let prec = if text.starts_with('-') { UNARY } else { ATOM };
                R::new(text, Rt::F64, prec)
            }
            Sym::Var(v, ty) => R::new(
                self.name(Binding::Var(*v)),
                self.var_rt.get(v).cloned().unwrap_or_else(|| wasm_rt(*ty)),
                ATOM,
            ),
            Sym::Global(g, ty) => {
                self.file.helpers.insert(global_helper(*g));
                R::new(format!("unsafe {{ GLOBAL_{g} }}"), wasm_rt(*ty), ATOM)
            }
            Sym::Sp(f, o) => {
                let lo = self.frames.get(f).map_or(*o, |e| e.0);
                R::new(
                    format!(
                        "__frame{f}.as_mut_ptr() as i32 + {}",
                        i64::from(*o) - i64::from(lo)
                    ),
                    Rt::Int(IntegerKind::I32),
                    ADD,
                )
            }
            Sym::Status(c) => match &self.calls()[*c].kind {
                HostKind::SerialRecv {
                    block: false, data, ..
                } => {
                    // 0 when a message came: the `Option` is `Some`.
                    let name = self.name(Binding::Buf(*data));
                    R::new(
                        format!("{name}.is_none() as i32"),
                        Rt::Int(IntegerKind::I32),
                        CAST,
                    )
                }
                _ => R::new(self.name(Binding::Status(*c)), self.nat(s), ATOM),
            },
            Sym::Value(b, off, len) => match self.field_prec(*b, *off, *len) {
                Some((text, rt, prec)) => zero_extended(R::new(text, rt, prec), s.ty()),
                None => self.wire(*b, *off, *len, true),
            },
            Sym::Raw(b, off, len) => {
                if *len == 1
                    && let Some((text, rt)) = self.field(*b, *off, *len)
                {
                    return zero_extended(R::new(text, rt, ATOM), s.ty());
                }
                if self.bufs()[*b].role == BufRole::Written {
                    // The byte count a receive wrote: the size of the message, since
                    // deserialising it requires all of it.
                    let call = self.bufs()[*b].call;
                    let size = self
                        .bufs()
                        .iter()
                        .find(|x| x.call == call && x.role == BufRole::Data)
                        .map_or(0, |x| x.size);
                    return self.literal(i64::from(size), s.ty(), want);
                }
                match self.field_prec(*b, *off, *len) {
                    Some((text, Rt::Int(k), prec)) => {
                        let text = if prec < ATOM {
                            format!("({text})")
                        } else {
                            text
                        };
                        zero_extended(
                            R::new(format!("{text}.swap_bytes()"), Rt::Int(k), ATOM),
                            s.ty(),
                        )
                    }
                    _ => self.wire(*b, *off, *len, false),
                }
            }
            Sym::Bswap(ty, n, a) => {
                let kind = int_kind(*n, false);
                let inner = self.expr(a, Some(&Rt::Int(kind)));
                // A method call on bare literals does not compile: nothing fixes their type.
                let text = if untyped(a) {
                    format!("{}::swap_bytes({})", rt_text(&Rt::Int(kind)), inner.text)
                } else {
                    format!("{}.swap_bytes()", inner.at(ATOM))
                };
                let swapped = R::new(text, Rt::Int(kind), ATOM);
                if *n == ty.bytes() {
                    swapped
                } else {
                    coerce(swapped, &wasm_rt(*ty))
                }
            }
            Sym::Select(c, a, b) => {
                let rt = want.cloned().unwrap_or_else(|| self.nat(s));
                let cond = self.cond(c);
                let a = self.expr(a, Some(&rt));
                let b = self.expr(b, Some(&rt));
                // First in a block, `unsafe { x } as i64` is a statement and then a
                // stray `as`: an arm that starts with a block and goes on is
                // parenthesised.
                let arm = |r: &R| {
                    let block = ["unsafe {", "{", "if ", "match ", "loop "]
                        .iter()
                        .any(|p| r.text.starts_with(p));
                    if block && r.prec < ATOM {
                        format!("({})", r.text)
                    } else {
                        r.text.clone()
                    }
                };
                R::new(
                    format!("if {cond} {{ {} }} else {{ {} }}", arm(&a), arm(&b)),
                    rt,
                    LOWEST,
                )
            }
            Sym::Un(ty, op, a) => self.unary(*ty, *op, a, s, want),
            Sym::Bin(ty, op, a, b) => self.binary(*ty, *op, a, b, s),
        }
    }

    fn wire(&mut self, b: BufId, off: u32, len: u32, big_endian: bool) -> R {
        self.file.helpers.insert("wire");
        let buf = &self.bufs()[b];
        let name = self.name(Binding::Buf(b));
        let ty = if len > 4 { Ty::I64 } else { Ty::I32 };
        R::new(
            format!(
                "(__wire::<_, {}>(&{name}, {off}, {len}, {big_endian}) as {})",
                buf.size,
                ty.rust()
            ),
            wasm_rt(ty),
            ATOM,
        )
    }

    fn literal(&self, v: i64, ty: Ty, want: Option<&Rt>) -> R {
        let bits = ty.bytes();
        // The constant as a `k`, if `k` holds it: read signed or unsigned at the wasm width
        // as `k` is, so `-1` is `u32::MAX` against a `u32` and does not fit a `u8`.
        let as_kind = |k: IntegerKind| -> Option<String> {
            let width = layout::int_bytes(k) * 8;
            let value: i128 = match (layout::int_signed(k), bits) {
                (true, 4) => i128::from(v as i32),
                (true, _) => i128::from(v),
                (false, 4) => i128::from(v as u32),
                (false, _) => i128::from(v as u64),
            };
            let (min, max) = if layout::int_signed(k) {
                (-(1i128 << (width - 1)), (1i128 << (width - 1)) - 1)
            } else {
                (0, (1i128 << width) - 1)
            };
            (min..=max)
                .contains(&value)
                .then(|| group_digits(&value.to_string()))
        };

        match want {
            Some(Rt::Int(k)) => {
                if let Some(text) = as_kind(*k) {
                    let prec = if text.starts_with('-') { UNARY } else { ATOM };
                    return R::new(text, Rt::Int(*k), prec);
                }
            }
            Some(Rt::Bool) if v == 0 || v == 1 => {
                return R::new(if v == 1 { "true" } else { "false" }, Rt::Bool, ATOM);
            }
            Some(Rt::Enum { path, variants, .. }) => {
                if let Some((name, _)) = variants.iter().find(|(_, x)| *x == v) {
                    return R::new(
                        format!("{path}::{}", ident(name)),
                        want.unwrap().clone(),
                        ATOM,
                    );
                }
            }
            Some(Rt::Response) => {
                if let Some(name) = RESPONSES.get(v as usize).filter(|_| v >= 0) {
                    return R::new(format!("CmdResponse::{name}"), Rt::Response, ATOM);
                }
            }
            _ => {}
        }
        let kind = int_kind(bits, true);
        let text = as_kind(kind).unwrap_or_else(|| v.to_string());
        let prec = if text.starts_with('-') { UNARY } else { ATOM };
        R::new(text, Rt::Int(kind), prec)
    }

    fn unary(&mut self, ty: Ty, op: UnOp, a: &S, whole: &S, want: Option<&Rt>) -> R {
        match op {
            UnOp::Eqz => {
                if let Some(r) = self.zero_test(a, true) {
                    return r;
                }
                // `!(x == 0)` reads better as `x != 0`, and is `x` for a `bool`.
                if let Sym::Un(inner_ty, UnOp::Eqz, x) = &**a {
                    if self.nat(x) == Rt::Bool {
                        return self.expr(x, Some(&Rt::Bool));
                    }
                    let zero = super::sym::int(*inner_ty, 0);
                    return self.compare(*inner_ty, BinOp::Ne, x, &zero);
                }
                match self.nat(a) {
                    Rt::Bool => {
                        let inner = self.expr(a, Some(&Rt::Bool));
                        R::new(format!("!{}", inner.at(UNARY)), Rt::Bool, UNARY)
                    }
                    _ => {
                        let zero = if ty == Ty::I64 {
                            super::sym::i64c(0)
                        } else {
                            super::sym::i32c(0)
                        };
                        self.compare(ty, BinOp::Eq, a, &zero)
                    }
                }
            }
            UnOp::Wrap => {
                let target = match want {
                    Some(Rt::Int(k)) if layout::int_bytes(*k) == 4 => *k,
                    _ => match self.nat(whole) {
                        Rt::Int(k) => k,
                        _ => IntegerKind::I32,
                    },
                };
                let inner = self.expr(a, None);
                if inner.rt == Rt::Int(target) {
                    return inner;
                }
                R::new(
                    format!("{} as {}", inner.at(CAST), layout::int_rust(target)),
                    Rt::Int(target),
                    CAST,
                )
            }
            UnOp::ExtendI32U | UnOp::ExtendI32S => {
                let signed = op == UnOp::ExtendI32S;
                let inner = self.expr(a, None);
                let source_kind = match inner.rt {
                    Rt::Int(k) => Some(k),
                    _ => None,
                };
                // Extension keeps the value when the source's own signedness matches.
                let target = match want {
                    Some(Rt::Int(k)) if layout::int_bytes(*k) == 8 => *k,
                    _ => int_kind(8, signed),
                };
                let text = match source_kind {
                    Some(k) if layout::int_signed(k) == signed => {
                        format!("{} as {}", inner.at(CAST), layout::int_rust(target))
                    }
                    _ => {
                        let via = if signed { "i32" } else { "u32" };
                        format!(
                            "{} as {via} as {}",
                            inner.at(CAST),
                            layout::int_rust(target)
                        )
                    }
                };
                R::new(text, Rt::Int(target), CAST)
            }
            UnOp::ExtendS(bits) => {
                let narrow = match bits {
                    8 => "i8",
                    16 => "i16",
                    _ => "i32",
                };
                // Sign-extending a signed field of that width is just widening it.
                // Through zero extensions, and masks that keep the bits extended.
                let low = (1i64 << bits) - 1;
                let mut inner_sym = a;
                loop {
                    match &**inner_sym {
                        Sym::Un(_, UnOp::ExtendI32U | UnOp::Wrap, x) => inner_sym = x,
                        Sym::Bin(_, BinOp::And, x, m)
                            if m.as_i64().is_some_and(|m| m & low == low) =>
                        {
                            inner_sym = x
                        }
                        _ => break,
                    }
                }
                // A single byte reads the same either way round.
                let field = match &**inner_sym {
                    Sym::Value(b, off, len) => Some((*b, *off, *len)),
                    Sym::Raw(b, off, 1) => Some((*b, *off, 1)),
                    _ => None,
                };
                if let Some((b, off, len)) = field
                    && len * 8 == u32::from(bits)
                    && let Some((text, Rt::Int(k), prec)) = self.field_prec(b, off, len)
                    && layout::int_signed(k)
                {
                    let field = R::new(text, Rt::Int(k), prec);
                    return R::new(
                        format!("{} as {}", field.at(CAST), ty.rust()),
                        wasm_rt(ty),
                        CAST,
                    );
                }
                if let Rt::Int(k) = self.nat(inner_sym)
                    && layout::int_bytes(k) * 8 == u32::from(bits)
                    && layout::int_signed(k)
                {
                    let inner = self.expr(inner_sym, None);
                    return R::new(
                        format!("{} as {}", inner.at(CAST), ty.rust()),
                        wasm_rt(ty),
                        CAST,
                    );
                }
                let inner = self.expr(a, Some(&wasm_rt(ty)));
                R::new(
                    format!("{} as {narrow} as {}", inner.at(CAST), ty.rust()),
                    wasm_rt(ty),
                    CAST,
                )
            }
            UnOp::Reinterpret => {
                let natural = self.nat(a);
                let result = super::sym::un_result(ty, op);
                match (ty, natural) {
                    (Ty::I32, Rt::F32) | (Ty::I64, Rt::F64) => self.expr(a, None),
                    (Ty::I32 | Ty::I64, _) => {
                        let unsigned = int_kind(ty.bytes(), false);
                        let inner = self.expr(a, Some(&Rt::Int(unsigned)));
                        R::new(
                            format!("{}::from_bits({})", result.rust(), inner.text),
                            wasm_rt(result),
                            ATOM,
                        )
                    }
                    _ => {
                        let inner = self.expr(a, None);
                        R::new(
                            format!("{}.to_bits() as {}", inner.at(ATOM), result.rust()),
                            wasm_rt(result),
                            CAST,
                        )
                    }
                }
            }
            UnOp::Clz | UnOp::Ctz | UnOp::Popcnt => {
                let method = match op {
                    UnOp::Clz => "leading_zeros",
                    UnOp::Ctz => "trailing_zeros",
                    _ => "count_ones",
                };
                let inner = self.expr(a, Some(&wasm_rt(ty)));
                R::new(
                    format!("{}.{method}() as {}", inner.at(ATOM), ty.rust()),
                    wasm_rt(ty),
                    CAST,
                )
            }
            UnOp::TruncF(signed, t) => {
                let k = int_kind(t.bytes(), signed);
                let inner = self.expr(a, None);
                R::new(
                    format!("{} as {}", inner.at(CAST), layout::int_rust(k)),
                    Rt::Int(k),
                    CAST,
                )
            }
            UnOp::ConvertI(signed, t) => {
                let k = int_kind(ty.bytes(), signed);
                let inner = self.expr(a, Some(&Rt::Int(k)));
                R::new(
                    format!("{} as {}", inner.at(CAST), t.rust()),
                    wasm_rt(t),
                    CAST,
                )
            }
            UnOp::Demote | UnOp::Promote => {
                let result = super::sym::un_result(ty, op);
                let inner = self.expr(a, None);
                R::new(
                    format!("{} as {}", inner.at(CAST), result.rust()),
                    wasm_rt(result),
                    CAST,
                )
            }
            UnOp::Neg => {
                let inner = self.expr(a, Some(&wasm_rt(ty)));
                R::new(format!("-{}", inner.at(UNARY)), wasm_rt(ty), UNARY)
            }
            UnOp::Abs | UnOp::Sqrt | UnOp::Ceil | UnOp::Floor | UnOp::Trunc | UnOp::Nearest => {
                let method = match op {
                    UnOp::Abs => "abs",
                    UnOp::Sqrt => "sqrt",
                    UnOp::Ceil => "ceil",
                    UnOp::Floor => "floor",
                    UnOp::Trunc => "trunc",
                    _ => "round_ties_even",
                };
                let inner = self.expr(a, Some(&wasm_rt(ty)));
                R::new(format!("{}.{method}()", inner.at(ATOM)), wasm_rt(ty), ATOM)
            }
        }
    }

    /// `x == 0` where `x` is bytes of host buffers: every field it covers is zero.
    fn zero_test(&mut self, a: &S, equal: bool) -> Option<R> {
        let (b, off, len) = match &**a {
            Sym::Raw(b, off, len) | Sym::Value(b, off, len) => (*b, *off, *len),
            _ => return None,
        };
        let buf = &self.bufs()[b];
        let layout = buf.layout.as_ref()?;
        if len == 2
            && let Some(path) = layout.string_at(off)
        {
            let name = self.names.get(&Binding::Buf(b))?.clone();
            let not = if equal { "" } else { "!" };
            return Some(R::new(
                format!("{not}{name}{}.is_empty()", path_text(&path)),
                Rt::Bool,
                if equal { ATOM } else { UNARY },
            ));
        }
        let leaves = layout.leaves_in(off, len)?;
        let base = self.names.get(&Binding::Buf(b))?.clone();
        let base = if matches!(
            self.calls()[buf.call].kind,
            HostKind::SerialRecv { block: false, .. }
        ) {
            format!("{base}.unwrap()")
        } else {
            base
        };
        let mut parts = Vec::new();
        for (path, leaf) in leaves {
            let field = format!("{base}{}", path_text(&path));
            let (eq, ne) = (
                if equal { "==" } else { "!=" },
                if equal { "" } else { "!" },
            );
            parts.push(match rt_of(leaf) {
                Rt::Bool => {
                    format!("{ne}{}{field}", if equal { "!" } else { "" }).replace("!!", "")
                }
                Rt::F32 | Rt::F64 => format!("{field}.to_bits() {eq} 0"),
                Rt::Enum { repr, .. } => {
                    format!("({field} as {}) {eq} 0", layout::int_rust(repr))
                }
                _ => format!("{field} {eq} 0"),
            });
        }
        let joiner = if equal { " && " } else { " || " };
        let prec = if parts.len() > 1 {
            if equal { AND } else { OR }
        } else {
            CMP
        };
        Some(R::new(parts.join(joiner), Rt::Bool, prec))
    }

    fn compare(&mut self, ty: Ty, op: BinOp, a: &S, b: &S) -> R {
        use BinOp::*;
        // A zero test of host bytes, field by field.
        if ty.is_int() && matches!(op, Eq | Ne) {
            for (x, y) in [(a, b), (b, a)] {
                if y.as_i64() == Some(0)
                    && let Some(r) = self.zero_test(x, op == Eq)
                {
                    return r;
                }
            }
        }
        // A poll's status against 0: whether a message came.
        if matches!(op, Eq | Ne) {
            for (x, y) in [(a, b), (b, a)] {
                if let Sym::Status(c) = &**x
                    && let HostKind::SerialRecv {
                        block: false, data, ..
                    } = &self.calls()[*c].kind
                    && let Some(v) = y.as_i64()
                {
                    let name = self.name(Binding::Buf(*data));
                    let some = (v == 0) == (op == Eq);
                    let method = if some { "is_some" } else { "is_none" };
                    return R::new(format!("{name}.{method}()"), Rt::Bool, ATOM);
                }
            }
        }

        let text = match op {
            Eq => "==",
            Ne => "!=",
            LtS | LtU | FLt => "<",
            GtS | GtU | FGt => ">",
            LeS | LeU | FLe => "<=",
            GeS | GeU | FGe => ">=",
            _ => unreachable!("not a comparison"),
        };

        // Enumerations and responses compare to their constants by name.
        if matches!(op, Eq | Ne) {
            for (x, y, swapped) in [(a, b, false), (b, a, true)] {
                let natural = self.nat(x);
                if matches!(natural, Rt::Enum { .. } | Rt::Response)
                    && let Some(v) = y.as_i64()
                {
                    let lit = self.literal(v, y.ty(), Some(&natural));
                    if lit.rt == natural {
                        let xr = self.expr(x, None);
                        let (l, r) = if swapped {
                            (lit.at(CMP + 1), xr.at(CMP + 1))
                        } else {
                            (xr.at(CMP + 1), lit.at(CMP + 1))
                        };
                        return R::new(format!("{l} {text} {r}"), Rt::Bool, CMP);
                    }
                }
            }
        }

        let rt = if ty.is_int() {
            self.arith(ty, op, a, b)
        } else {
            wasm_rt(ty)
        };
        // Narrower fields compare in their own type when the other side fits.
        let rt = match (&rt, self.nat(a), self.nat(b)) {
            (Rt::Int(k), na, nb) => {
                let natural = if a.is_const() { nb } else { na };
                match natural {
                    Rt::Int(n)
                        if layout::int_signed(n) == layout::int_signed(*k)
                            && layout::int_bytes(n) < layout::int_bytes(*k) =>
                    {
                        let other = if a.is_const() { a } else { b };
                        if other.is_const()
                            && self
                                .literal(other.as_i64().unwrap(), other.ty(), Some(&Rt::Int(n)))
                                .rt
                                == Rt::Int(n)
                        {
                            Rt::Int(n)
                        } else {
                            rt.clone()
                        }
                    }
                    _ => rt.clone(),
                }
            }
            _ => rt,
        };
        let l = self.expr(a, Some(&rt));
        let r = self.expr(b, Some(&rt));
        R::new(
            format!("{} {text} {}", l.before_angle(CMP + 1), r.at(CMP + 1)),
            Rt::Bool,
            CMP,
        )
    }

    fn binary(&mut self, ty: Ty, op: BinOp, a: &S, b: &S, whole: &S) -> R {
        use BinOp::*;
        if op.is_compare() {
            return self.compare(ty, op, a, b);
        }

        // Truth values combine with `&&` and `||`.
        if matches!(op, And | Or | Xor) && self.nat(a) == Rt::Bool && self.nat(b) == Rt::Bool {
            let (text, prec) = match op {
                And => ("&&", AND),
                Or => ("||", OR),
                _ => ("!=", CMP),
            };
            let l = self.expr(a, Some(&Rt::Bool));
            let r = self.expr(b, Some(&Rt::Bool));
            // Comparisons do not chain in Rust: `a == b != c` does not parse.
            let left = if op == Xor { prec + 1 } else { prec };
            return R::new(
                format!("{} {text} {}", l.at(left), r.at(prec + 1)),
                Rt::Bool,
                prec,
            );
        }

        // A mask over an enumeration or a truth value the library already validated
        // changes nothing: every valid value fits.
        if op == And
            && let Some(mask) = b.as_i64()
        {
            let fits = match self.nat(a) {
                Rt::Enum { variants, .. } => {
                    variants.iter().all(|(_, v)| *v >= 0 && v & mask == *v)
                }
                Rt::Bool => mask & 1 == 1,
                _ => false,
            };
            if fits {
                return self.expr(a, None);
            }
        }

        let rt = match self.nat(whole) {
            Rt::Bool => wasm_rt(ty),
            other => other,
        };
        let l = self.expr(a, Some(&rt));
        match op {
            Rotl | Rotr => {
                let method = if op == Rotl {
                    "rotate_left"
                } else {
                    "rotate_right"
                };
                let r = self.expr(b, Some(&Rt::Int(IntegerKind::U32)));
                return R::new(format!("{}.{method}({})", l.at(ATOM), r.text), rt, ATOM);
            }
            FMin | FMax | FCopysign => {
                let method = match op {
                    FMin => "min",
                    FMax => "max",
                    _ => "copysign",
                };
                let r = self.expr(b, Some(&rt));
                return R::new(format!("{}.{method}({})", l.at(ATOM), r.text), rt, ATOM);
            }
            _ => {}
        }
        let (text, prec) = match op {
            Add => ("+", ADD),
            Sub => ("-", ADD),
            Mul => ("*", MUL),
            DivS | DivU | FDiv => ("/", MUL),
            RemS | RemU => ("%", MUL),
            And => ("&", BITAND),
            Or => ("|", BITOR),
            Xor => ("^", BITXOR),
            Shl => ("<<", SHIFT),
            ShrS | ShrU => (">>", SHIFT),
            _ => unreachable!("handled above"),
        };
        let r = if matches!(op, Shl | ShrS | ShrU) {
            self.expr(b, Some(&Rt::Int(IntegerKind::U32)))
        } else {
            self.expr(b, Some(&rt))
        };
        let left = if op == Shl {
            l.before_angle(prec)
        } else {
            l.at(prec)
        };
        R::new(format!("{left} {text} {}", r.at(prec + 1)), rt, prec)
    }
}

/// Whether `text` ends in `… as T`, outside any brackets.
fn ends_with_cast(text: &str) -> bool {
    let Some((_, ty)) = text.rsplit_once(" as ") else {
        return false;
    };
    !ty.is_empty()
        && ty
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == ':')
}

/// A statement list's identity, for the scope it is printed as.
fn key(stmts: &[Stmt]) -> usize {
    stmts.as_ptr() as usize
}

/// The host calls to write into the `if` right after them: a command whose response,
/// or a channel or parameter whose value, that `if` alone reads, once, where its
/// condition always evaluates it (not to the right of `&&`/`||`, which may skip it).
fn inline_sites(
    stmts: &[Stmt],
    calls: &[HostCall],
    bufs: &[Buf],
    refs: &HashMap<tidy::Bound, usize>,
    out: &mut HashSet<CallId>,
) {
    use tidy::Bound;
    let count = |b: Bound| refs.get(&b).copied().unwrap_or(0);
    for pair in stmts.windows(2) {
        let [Stmt::Host(c), Stmt::If(cond, ..)] = pair else {
            continue;
        };
        let read = match &calls[*c].kind {
            HostKind::Command { .. } => Bound::Status(*c),
            HostKind::Telemetry { value, time, .. } if count(Bound::Buf(*time)) == 0 => {
                Bound::Buf(*value)
            }
            HostKind::Parameter { value, .. } => Bound::Buf(*value),
            _ => continue,
        };
        if matches!(read, Bound::Buf(_)) && count(Bound::Status(*c)) != 0 {
            continue;
        }
        let hit = |s: &Sym| match (s, read) {
            (Sym::Status(x), Bound::Status(y)) => *x == y,
            (Sym::Value(b, ..) | Sym::Raw(b, ..), Bound::Buf(y)) => *b == y,
            _ => false,
        };
        // A read spanning several fields prints the value once per field (`a[0] == 0
        // && a[1] == 0`, `from_be_bytes([a[0], a[1]])`): inlined, that is a call per
        // field, after the first behind `&&`.
        let mut one_field = true;
        cond.walk(&mut |x| {
            if let Sym::Value(b, off, len) | Sym::Raw(b, off, len) = x
                && Bound::Buf(*b) == read
            {
                let fields = bufs[*b]
                    .layout
                    .as_ref()
                    .and_then(|l| l.leaves_in(*off, *len))
                    .map_or(0, |leaves| leaves.len());
                one_field &= fields <= 1;
            }
        });
        if count(read) == 1 && one_field && always_evaluated(cond, &hit) {
            out.insert(*c);
        }
    }
    for stmt in stmts {
        for child in stmt.children() {
            inline_sites(child, calls, bufs, refs, out);
        }
    }
}

/// Whether `s` reads what `hit` matches wherever it is evaluated: not only in the right
/// of an `&&`/`||` or in an arm of a `select`, which Rust may not evaluate.
fn always_evaluated(s: &Sym, hit: &dyn Fn(&Sym) -> bool) -> bool {
    if hit(s) {
        return true;
    }
    match s {
        Sym::Un(_, _, a) | Sym::Bswap(_, _, a) => always_evaluated(a, hit),
        Sym::Bin(_, BinOp::And | BinOp::Or, a, _) => always_evaluated(a, hit),
        Sym::Bin(_, _, a, b) => always_evaluated(a, hit) || always_evaluated(b, hit),
        Sym::Select(c, _, _) => always_evaluated(c, hit),
        _ => false,
    }
}

/// The labels a `break` or `continue` has to name: those that are not of the innermost
/// loop around it, by the rule [`Func::bare`] prints with.
fn named_labels(stmts: &[Stmt], enclosing: &mut Vec<LabelId>, named: &mut HashSet<LabelId>) {
    for stmt in stmts {
        match stmt {
            Stmt::Break(l) | Stmt::Continue(l) => {
                // Blocks are named where they are opened; only loops can go without.
                if enclosing.last() != Some(l) {
                    named.insert(*l);
                }
            }
            Stmt::Block(l, body) => {
                named.insert(*l);
                enclosing.push(*l);
                named_labels(body, enclosing, named);
                enclosing.pop();
            }
            Stmt::Loop(l, body) | Stmt::For(l, _, _, body) => {
                enclosing.push(*l);
                named_labels(body, enclosing, named);
                enclosing.pop();
            }
            other => {
                for child in other.children() {
                    named_labels(child, enclosing, named);
                }
            }
        }
    }
}

/// A counted loop's range: `a..b`, or reversed, or stepped. `anonymous` when the body
/// never reads the counter, so only the trip count matters: `0..n`.
fn range_text(c: &Counted, ty: Ty, anonymous: bool) -> String {
    let suffix = if ty == Ty::I64 { "i64" } else { "" };
    let num = |v: i64| format!("{}{suffix}", group_digits(&v.to_string()));
    let (lo, hi) = if c.step > 0 {
        (c.first, c.last)
    } else {
        (c.last, c.first)
    };
    if anonymous {
        return format!("0..{}", num(c.trips()));
    }
    // Exclusive where the end fits the type, as ranges are usually written.
    let max = if ty == Ty::I64 {
        i64::MAX
    } else {
        i64::from(i32::MAX)
    };
    let span = if hi < max {
        format!("{}..{}", num(lo), num(hi + 1))
    } else {
        format!("{}..={}", num(lo), num(hi))
    };
    match c.step {
        1 => span,
        -1 => format!("({span}).rev()"),
        s if s > 0 => format!("({span}).step_by({s})"),
        s => format!("({span}).rev().step_by({})", -s),
    }
}

/// A host read is the zero-extended bits of its field: a narrow signed field reads as its
/// unsigned counterpart, or widening it would sign-extend where the module did not.
fn unsigned_bits(rt: Rt, ty: Ty) -> Rt {
    match rt {
        Rt::Int(k) if layout::int_signed(k) && layout::int_bytes(k) < ty.bytes() => {
            Rt::Int(int_kind(layout::int_bytes(k), false))
        }
        other => other,
    }
}

/// [`unsigned_bits`], for a printed field.
fn zero_extended(r: R, ty: Ty) -> R {
    match unsigned_bits(r.rt.clone(), ty) {
        Rt::Int(u) if r.rt != Rt::Int(u) => R::new(
            format!("{} as {}", r.at(CAST), layout::int_rust(u)),
            Rt::Int(u),
            CAST,
        ),
        _ => r,
    }
}

/// `r` as a value of type `want`.
fn coerce(r: R, want: &Rt) -> R {
    if r.rt == *want || *want == Rt::Other {
        return r;
    }
    let cast = |r: &R, to: &str| R::new(format!("{} as {to}", r.at(CAST)), want.clone(), CAST);
    match (&r.rt, want) {
        (Rt::Int(_) | Rt::Bool | Rt::Enum { .. } | Rt::Response, Rt::Int(k)) => {
            cast(&r, layout::int_rust(*k))
        }
        (Rt::Int(_), Rt::Bool) => {
            R::new(format!("{} != 0", r.before_angle(CMP + 1)), Rt::Bool, CMP)
        }
        (Rt::Enum { repr, .. }, Rt::Bool) => R::new(
            format!("{} as {} != 0", r.at(CAST), layout::int_rust(*repr)),
            Rt::Bool,
            CMP,
        ),
        (Rt::Response, Rt::Bool) => R::new(
            format!("{} != CmdResponse::Ok", r.at(CMP + 1)),
            Rt::Bool,
            CMP,
        ),
        (Rt::F32 | Rt::F64, Rt::F32) => cast(&r, "f32"),
        (Rt::F32 | Rt::F64, Rt::F64) => cast(&r, "f64"),
        (Rt::F32 | Rt::F64, Rt::Int(k)) => R::new(
            format!("{}.to_bits() as {}", r.at(ATOM), layout::int_rust(*k)),
            want.clone(),
            CAST,
        ),
        _ => r,
    }
}

//! What the decompiler emits: a small Rust-shaped tree, still holding symbolic values so
//! that names and types can be settled once the whole function has been seen.

use super::layout::Layout;
use super::module::{LoadKind, Ty};
use super::sym::{BufId, CallId, S, VarId};

pub type LabelId = usize;
pub type EdgeId = usize;

#[derive(Debug, Clone, PartialEq)]
pub enum Place {
    Abs(u32),
    Frame(u32, i32),
    /// A pointer the decompiler could not resolve, plus a static offset.
    Dyn(S, u32),
}

#[derive(Debug, Clone)]
pub enum Stmt {
    /// An immutable binding of a value.
    Let(VarId, S),
    /// An assignment to a mutable variable, where control flow merges.
    Assign(VarId, S),
    /// A real load, where memory's contents are not known.
    Load(VarId, Place, LoadKind),
    /// A real store. Most are dropped again once nothing reads them back.
    Store(Place, Ty, u32, S),
    Host(CallId),
    If(S, Vec<Stmt>, Vec<Stmt>),
    Block(LabelId, Vec<Stmt>),
    Loop(LabelId, Vec<Stmt>),
    /// `for var in counted { body }`: a loop whose counter only ever holds constants, and
    /// that nothing outside the loop reads. Rust semantics: falling off the body is the
    /// next iteration.
    For(LabelId, VarId, Counted, Vec<Stmt>),
    Break(LabelId),
    Continue(LabelId),
    Return(Vec<S>),
    /// `fprime_v1.panic` with a constant code.
    Panic(i32),
    Exit(S),
    Trap(String),
    /// The assignments a branch carries into a merge, filled in once the merge is known.
    Edge(EdgeId),
    Match(S, Vec<(Vec<u32>, Vec<Stmt>)>, Vec<Stmt>),
    /// A call to a function that was not inlined, decompiled alongside.
    Call(u32, Vec<S>, Vec<VarId>),
    GlobalSet(u32, S),
    /// An operation with no idiomatic spelling: `memory.grow`, `call_indirect`.
    Intrinsic(Option<VarId>, &'static str, Vec<S>),
}

impl Stmt {
    /// Control never continues past this statement.
    pub fn diverges(&self) -> bool {
        matches!(
            self,
            Stmt::Break(_)
                | Stmt::Continue(_)
                | Stmt::Return(_)
                | Stmt::Panic(_)
                | Stmt::Exit(_)
                | Stmt::Trap(_)
        )
    }

    pub fn children_mut(&mut self) -> Vec<&mut Vec<Stmt>> {
        match self {
            Stmt::If(_, a, b) => vec![a, b],
            Stmt::Block(_, body) | Stmt::Loop(_, body) | Stmt::For(.., body) => vec![body],
            Stmt::Match(_, arms, default) => {
                let mut out: Vec<&mut Vec<Stmt>> = arms.iter_mut().map(|(_, b)| b).collect();
                out.push(default);
                out
            }
            _ => vec![],
        }
    }

    pub fn children(&self) -> Vec<&Vec<Stmt>> {
        match self {
            Stmt::If(_, a, b) => vec![a, b],
            Stmt::Block(_, body) | Stmt::Loop(_, body) | Stmt::For(.., body) => vec![body],
            Stmt::Match(_, arms, default) => {
                let mut out: Vec<&Vec<Stmt>> = arms.iter().map(|(_, b)| b).collect();
                out.push(default);
                out
            }
            _ => vec![],
        }
    }
}

/// The values a counted loop's counter takes: `first`, `first + step`, …, `last`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counted {
    pub first: i64,
    pub last: i64,
    /// Never zero.
    pub step: i64,
}

impl Counted {
    pub fn trips(&self) -> i64 {
        (self.last - self.first) / self.step + 1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    Temp,
    /// Assigned on each path into a merge.
    Phi,
    Param(u32),
    /// Made by `tidy`: set when a loop is left early, for the code that only runs when it
    /// was not. A `bool`: `Let` to 0 before the loop, `Assign`ed 1, read through `eqz`.
    Flag,
}

#[derive(Debug, Clone)]
pub struct Var {
    pub ty: Ty,
    pub kind: VarKind,
}

/// A command argument, decoded from the bytes the module encoded.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    /// Already Rust: a number, `true`.
    Lit(String),
    /// A string. A command takes a top-level one as `&str`; nested in an array or a
    /// struct, it is the `String<N>` the type holds.
    Str(String),
    /// An enumerated constant: the enum's Rust path, and the constant's name.
    Enum(String, String),
    /// A computed scalar of a dictionary type.
    Sym(S, Layout),
    Array(Vec<Arg>),
    Struct(String, Vec<(String, Arg)>),
    /// One of two values, on a condition: the arms of a `select`.
    Cond(S, Box<Arg>, Box<Arg>),
}

/// What a serial port carries, as far as its width says.
#[derive(Debug, Clone, PartialEq)]
pub enum SerialTy {
    Int(fprime_dictionary::IntegerKind),
    Bytes(u32),
    /// `String<N>`, recognised by its deserialiser checking the length prefix against `N`.
    Str(u32),
}

impl SerialTy {
    pub fn of_size(size: u32) -> SerialTy {
        use fprime_dictionary::IntegerKind::*;
        match size {
            1 => SerialTy::Int(U8),
            2 => SerialTy::Int(U16),
            4 => SerialTy::Int(U32),
            8 => SerialTy::Int(U64),
            n => SerialTy::Bytes(n),
        }
    }

    pub fn layout(&self) -> Layout {
        match self {
            SerialTy::Int(k) => Layout::Int(*k),
            SerialTy::Bytes(n) => Layout::Array {
                name: None,
                element: Box::new(Layout::Int(fprime_dictionary::IntegerKind::U8)),
                len: *n,
            },
            SerialTy::Str(n) => Layout::Str { capacity: *n },
        }
    }

    pub fn rust(&self) -> String {
        match self {
            SerialTy::Int(k) => super::layout::int_rust(*k).to_string(),
            SerialTy::Bytes(n) => format!("[u8; {n}]"),
            SerialTy::Str(n) => format!("String<{n}>"),
        }
    }
}

#[derive(Debug, Clone)]
pub enum HostKind {
    Command {
        path: String,
        args: Vec<Arg>,
    },
    /// A command the dictionary could not decode, sent as its bytes.
    RawCommand(Vec<S>),
    Telemetry {
        path: String,
        value: BufId,
        time: BufId,
    },
    Parameter {
        path: String,
        value: BufId,
    },
    Time(BufId),
    Event {
        severity: i32,
        message: String,
    },
    Sleep {
        absolute: bool,
        us: S,
    },
    SerialSend {
        port: S,
        ty: SerialTy,
        value: Vec<S>,
    },
    SerialRecv {
        port: S,
        ty: SerialTy,
        block: bool,
        data: BufId,
    },
    /// An import called as-is, through a declaration of its own.
    Raw {
        /// The import's function index.
        import: u32,
        args: Vec<S>,
        returns: bool,
    },
}

#[derive(Debug, Clone)]
pub struct HostCall {
    pub kind: HostKind,
    /// The status was checked by the library and not by the sequence: a command sent in
    /// `FailMode::Checked`, a channel read that panics if invalid.
    pub checked: bool,
    /// The code offset of the `call` in the decompiled function that made it, directly
    /// or through what was inlined: what a symbol file resolves to a source line.
    pub site: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufRole {
    Value,
    Time,
    /// What a serial receive wrote.
    Data,
    /// The byte count a serial receive wrote, little-endian.
    Written,
}

#[derive(Debug, Clone)]
pub struct Buf {
    pub call: CallId,
    pub role: BufRole,
    pub layout: Option<Layout>,
    pub size: u32,
}

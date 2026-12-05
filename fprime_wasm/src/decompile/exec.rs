//! Symbolic execution: walk a function once, folding everything that is known, and emit
//! statements for what is left.
//!
//! The walk is a partial evaluator over Wasm's structured control flow. Values are
//! [`Sym`]s, memory is [`Memory`], and a branch either folds (its condition is known), is
//! dropped (it only leads to a library panic the sequencing DSL implies, like
//! `CmdFailed` after a checked command), or becomes Rust control flow. Library helpers
//! are inlined, which is what dissolves a deserialiser into the field reads the sequence
//! actually made.

use super::ast::*;
use super::layout::{self, Layout};
use super::memory::{self, Addr, Byte, Image, Memory};
use super::module::{BinOp, Callee, FuncType, Instr, LoadKind, Module, Op, Ty, UnOp};
use super::sym::{self, BufId, CallId, S, Sym, VarId};
use fprime_dictionary::Dictionary;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

/// Loop bodies re-run until what they assume at the head holds at every back edge.
const MAX_LOOP_PASSES: usize = 8;
/// Calls inlined inside one another before the decompiler stops and calls instead.
const MAX_INLINE_DEPTH: usize = 12;
/// Instructions above which a function is decompiled on its own rather than inlined.
const MAX_INLINE_SIZE: usize = 1500;
/// Nodes a computed value may spell out before it is bound to a temporary.
const MAX_SPELLED: usize = 256;
/// Nested `select`s split when decoding one command.
const MAX_SPLITS: usize = 4;
/// Iterations a loop with a known trip count is unrolled for, at most.
const MAX_UNROLL: usize = 512;
/// Iterations unrolled in one function, all loops together: nested loops each retried by
/// the loop fixpoint would otherwise cost exponentially in their depth.
const UNROLL_FUEL: usize = 8192;
/// Host calls an unrolled loop may emit before it is kept a loop instead. None: unrolling
/// a loop around host calls makes the recompiled sequence bigger and, since each copy of
/// a call gets stack slots of its own, can overrun the 512-byte guest stack a sequence
/// links with. What unrolling is for is the library's copy loops, which call nothing.
const MAX_UNROLL_CALLS: usize = 0;
/// Bytes of one host buffer followed byte by byte, written or read. A real one (a
/// command, a channel's value, a serial message) is far smaller; a module may still pass
/// any length up to its memory, and following hundreds of megabytes per call, in memory
/// that is cloned at every branch, does not finish. Past this, a write is memory no
/// longer known and a read is not followed.
const MAX_HOST_WRITE: u32 = 1 << 12;

/// How a function that never returns ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanicKind {
    /// Panics with its first parameter as the code.
    Param,
    /// Panics with this code whatever it is passed.
    Const(i32),
}

/// What happens next, at some point of the program: the decompiler only cares whether it
/// is a panic, an exit, or the end of the function.
#[derive(Debug, Clone)]
enum Fate {
    Panic(i32),
    Exit(S),
    Trap,
    Return,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Terminal {
    /// The decompiled function's own end.
    Return,
    /// The end of an inlined call.
    Inline,
}

/// The instructions that run after some point: slices of enclosing bodies, innermost
/// first, then how the function ends.
#[derive(Debug, Clone)]
struct Cont<'m> {
    slices: Vec<&'m [Instr]>,
    terminal: Terminal,
}

impl<'m> Cont<'m> {
    fn then(&self, first: &'m [Instr]) -> Cont<'m> {
        let mut slices = vec![first];
        slices.extend(self.slices.iter().copied());
        Cont {
            slices,
            terminal: self.terminal,
        }
    }

    /// The first few instructions, through enclosing bodies.
    fn head(&self, n: usize) -> Vec<&'m Instr> {
        let mut out = Vec::new();
        for slice in &self.slices {
            for instr in slice.iter() {
                if !matches!(instr, Instr::Op(Op::Nop)) {
                    out.push(instr);
                }
                if out.len() == n {
                    return out;
                }
            }
        }
        out
    }

    /// The slice the first instruction is in: how many enclosing labels lie between it
    /// and where this continuation starts.
    fn first_level(&self) -> Option<usize> {
        self.slices
            .iter()
            .position(|slice| slice.iter().any(|i| !matches!(i, Instr::Op(Op::Nop))))
    }

    fn is_end(&self) -> bool {
        self.head(1).is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LabelKind {
    Block,
    Loop,
    Func,
}

#[derive(Debug, Clone)]
struct Label<'m> {
    id: LabelId,
    kind: LabelKind,
    arity: usize,
    cont: Cont<'m>,
    incoming: Vec<(State, EdgeId)>,
    /// A loop being unrolled: branches back to it are the next iteration, not code.
    unrolling: bool,
    /// An unrolled iteration branched back on a condition it could not decide.
    undecided: bool,
}

#[derive(Debug, Clone)]
pub struct State {
    locals: Vec<S>,
    globals: Vec<S>,
    mem: Memory,
    stack: Vec<S>,
    live: bool,
}

/// What a merge variable was assigned on each path into its merge.
#[derive(Debug, Clone)]
struct Phi {
    merge: usize,
    /// Per path: the value, the edge that carries it, and, for a constant (a pointer or a
    /// length, maybe), what memory held on that path.
    paths: Vec<(S, EdgeId, Option<Rc<Memory>>)>,
}

/// A merge of several paths, remembered so a call just after it can be moved back onto
/// them.
#[derive(Debug, Clone)]
struct Merge {
    id: usize,
    /// Host calls made before it.
    calls: usize,
    /// [`Memory::stamp`] of the merged memory: a state with another stamp is not this
    /// merge's result, or has forgotten something since, so its paths' memories may not
    /// say what it holds.
    stamp: u64,
    paths: Vec<(EdgeId, Rc<Memory>)>,
}

/// Everything a loop pass may change, so a pass can be undone.
#[derive(Debug, Clone, Default)]
pub struct Ctx<'m> {
    pub vars: Vec<Var>,
    pub calls: Vec<HostCall>,
    pub bufs: Vec<Buf>,
    pub edges: Vec<Vec<Stmt>>,
    labels: Vec<Label<'m>>,
    next_label: usize,
    pub warnings: BTreeSet<String>,
    /// Functions called and not inlined, to decompile alongside.
    pub called: BTreeSet<u32>,
    /// What each merge variable was assigned, on every path into its merge (which merge,
    /// and for a constant — a pointer or a length, maybe — what memory held on that path).
    phi_values: HashMap<VarId, Phi>,
    /// Status variables merged from commands sent one per path.
    merged_status: HashMap<VarId, Vec<CallId>>,
    /// The most recent merge of more than one path: what memory held on each.
    last_merge: Option<Merge>,
    /// The memories of the merge being made, for its variables to share.
    merge_memories: Vec<Rc<Memory>>,
    next_merge: usize,
}

/// Where [`Ctx`] stood, to undo a loop pass back to. Cheap where a clone of the context is
/// not: the tables only grow, so their lengths say what to drop, and only a few things
/// change in place.
struct Mark<'m> {
    vars: usize,
    calls: usize,
    bufs: usize,
    edges: Vec<usize>,
    /// The open labels: what reached each, and whether an unrolling one was undecided.
    labels: Vec<(usize, bool)>,
    checked: Vec<bool>,
    warnings: BTreeSet<String>,
    called: BTreeSet<u32>,
    last_merge: Option<Merge>,
    merge_memories: Vec<Rc<Memory>>,
    phantom: std::marker::PhantomData<&'m ()>,
}

impl<'m> Ctx<'m> {
    fn mark(&self) -> Mark<'m> {
        Mark {
            vars: self.vars.len(),
            calls: self.calls.len(),
            bufs: self.bufs.len(),
            edges: self.edges.iter().map(Vec::len).collect(),
            labels: self
                .labels
                .iter()
                .map(|l| (l.incoming.len(), l.undecided))
                .collect(),
            checked: self.calls.iter().map(|c| c.checked).collect(),
            warnings: self.warnings.clone(),
            called: self.called.clone(),
            last_merge: self.last_merge.clone(),
            merge_memories: self.merge_memories.clone(),
            phantom: std::marker::PhantomData,
        }
    }

    fn rollback(&mut self, mark: &Mark<'m>) {
        self.vars.truncate(mark.vars);
        self.calls.truncate(mark.calls);
        for (call, checked) in self.calls.iter_mut().zip(&mark.checked) {
            call.checked = *checked;
        }
        self.bufs.truncate(mark.bufs);
        self.edges.truncate(mark.edges.len());
        for (edge, len) in self.edges.iter_mut().zip(&mark.edges) {
            edge.truncate(*len);
        }
        self.labels.truncate(mark.labels.len());
        for (label, (incoming, undecided)) in self.labels.iter_mut().zip(&mark.labels) {
            label.incoming.truncate(*incoming);
            label.undecided = *undecided;
        }
        // Variables made since are gone, and their ids will be handed out again.
        self.phi_values.retain(|v, _| *v < mark.vars);
        self.merged_status.retain(|v, _| *v < mark.vars);
        self.warnings = mark.warnings.clone();
        self.called = mark.called.clone();
        self.last_merge = mark.last_merge.clone();
        self.merge_memories = mark.merge_memories.clone();
    }
}

pub struct Exec<'m> {
    pub module: &'m Module,
    pub dictionary: Option<&'m Dictionary>,
    pub ctx: Ctx<'m>,
    panics: HashMap<u32, PanicKind>,
    /// Functions that cannot return and end every path in a panic: `core::panicking`, and
    /// the panic handler behind it.
    rust_panics: HashSet<u32>,
    inline_stack: Vec<u32>,
    /// The code offsets of the `call`s being followed, outermost first: the first is
    /// where in the function being decompiled the call is.
    sites: Vec<u32>,
    /// What is left of [`UNROLL_FUEL`]. Not part of [`Ctx`]: undoing a loop pass must
    /// not refund it.
    unroll_fuel: usize,
    sp: Option<u32>,
    frame: u32,
    commands: HashMap<u64, usize>,
    channels: HashMap<u64, usize>,
    parameters: HashMap<u64, usize>,
}

/// One decompiled function.
pub struct Decompiled {
    pub index: u32,
    pub params: Vec<VarId>,
    pub results: Vec<Ty>,
    pub body: Vec<Stmt>,
}

impl<'m> Exec<'m> {
    pub fn new(module: &'m Module, dictionary: Option<&'m Dictionary>) -> Exec<'m> {
        let mut exec = Exec {
            module,
            dictionary,
            ctx: Ctx::default(),
            panics: panic_kinds(module),
            rust_panics: rust_panics(module),
            inline_stack: Vec::new(),
            sites: Vec::new(),
            unroll_fuel: UNROLL_FUEL,
            sp: module.stack_pointer(),
            frame: 0,
            commands: HashMap::new(),
            channels: HashMap::new(),
            parameters: HashMap::new(),
        };
        if let Some(d) = dictionary {
            exec.commands = d
                .commands
                .iter()
                .enumerate()
                .map(|(i, c)| (c.opcode, i))
                .collect();
            exec.channels = d
                .telemetry_channels
                .iter()
                .enumerate()
                .map(|(i, c)| (c.id, i))
                .collect();
            exec.parameters = d
                .parameters
                .iter()
                .enumerate()
                .map(|(i, p)| (p.id, i))
                .collect();
        }
        exec
    }

    pub fn panic_kind(&self, function: u32) -> Option<PanicKind> {
        self.panics.get(&function).copied()
    }

    /// Decompile function `index`. `entry` says it is `main`, which runs once on fresh
    /// memory, so the data image and the globals' initial values are what it sees.
    pub fn function(&mut self, index: u32, entry: bool) -> Decompiled {
        let module = self.module;
        let function = module
            .function(index)
            .expect("decompiling a defined function");

        let frame = self.frame;
        self.frame += 1;
        self.unroll_fuel = UNROLL_FUEL;
        // A merge in the last function decompiled says nothing about this one's memory.
        self.ctx.last_merge = None;
        self.ctx.merge_memories.clear();

        let mut params = Vec::new();
        let mut locals = Vec::new();
        for (i, ty) in function.ty.params.iter().enumerate() {
            let var = self.var(*ty, VarKind::Param(i as u32));
            params.push(var);
            locals.push(Rc::new(Sym::Var(var, *ty)));
        }
        for ty in &function.locals {
            locals.push(zero(*ty));
        }

        let globals = module
            .globals
            .iter()
            .enumerate()
            .map(|(i, g)| {
                if Some(i as u32) == self.sp {
                    Rc::new(Sym::Sp(frame, 0))
                } else if (entry || !g.mutable)
                    && let Some(init) = g.init
                {
                    match g.ty {
                        Ty::I32 => sym::i32c(init as i32),
                        Ty::I64 => sym::i64c(init),
                        Ty::F32 => Rc::new(Sym::F32(init as u32)),
                        Ty::F64 => Rc::new(Sym::F64(init as u64)),
                    }
                } else {
                    Rc::new(Sym::Global(i as u32, g.ty))
                }
            })
            .collect();

        let image = entry.then(|| {
            Rc::new(Image {
                data: module.data.clone(),
                size: module.memory_bytes,
            })
        });

        let mut st = State {
            locals,
            globals,
            mem: Memory::new(image),
            stack: Vec::new(),
            live: true,
        };

        let cont = Cont {
            slices: vec![],
            terminal: Terminal::Return,
        };
        let mut body = Vec::new();
        self.inline_stack.push(index);
        // The body is a label too: `br` to it is a return.
        self.push_label(LabelKind::Func, function.ty.results.len(), cont.clone());
        self.seq(&function.body, &cont, &mut st, &mut body);
        self.ctx.labels.pop();
        self.inline_stack.pop();
        if st.live {
            let n = function.ty.results.len();
            let results = st.stack.split_off(st.stack.len().saturating_sub(n));
            body.push(Stmt::Return(results));
        }

        Decompiled {
            index,
            params,
            results: function.ty.results.clone(),
            body,
        }
    }

    fn var(&mut self, ty: Ty, kind: VarKind) -> VarId {
        self.ctx.vars.push(Var { ty, kind });
        self.ctx.vars.len() - 1
    }

    fn temp(&mut self, ty: Ty) -> (VarId, S) {
        let v = self.var(ty, VarKind::Temp);
        (v, Rc::new(Sym::Var(v, ty)))
    }

    /// `v`, or a temporary bound to it if spelling it out would take more than
    /// [`MAX_SPELLED`] nodes. A value built from reused ones (`x * x`, over and over,
    /// through a local, a global or memory) is a small DAG that spells an enormous tree,
    /// which every pass that walks it and the printed source would take in full.
    fn named(&mut self, v: S, out: &mut Vec<Stmt>) -> S {
        if sym::spelled_size(&v, MAX_SPELLED) <= MAX_SPELLED {
            return v;
        }
        let (t, tv) = self.temp(v.ty());
        out.push(Stmt::Let(t, v));
        tv
    }

    /// Bytes the paths into the last merge disagreed on, which nothing has forgotten
    /// since: on each path, what that path's memory held there, assigned to a variable at
    /// the end of the path, as a merged stack value is. LLVM reads a value two branches
    /// both wrote once, after they meet (a telemetry read's time, checked where the
    /// branches that read different channels join).
    fn merged_load(&mut self, addr: Addr, kind: LoadKind, st: &State) -> Option<S> {
        let last = self.ctx.last_merge.as_ref()?;
        if last.stamp != st.mem.stamp
            || !st
                .mem
                .range(addr, kind.bytes)
                .iter()
                .all(|b| matches!(b, Byte::Unknown))
        {
            return None;
        }
        let values = last
            .paths
            .iter()
            .map(|(_, memory)| memory.load(addr, kind))
            .collect::<Option<Vec<S>>>()?;
        let edges: Vec<EdgeId> = last.paths.iter().map(|(e, _)| *e).collect();
        let var = self.var(kind.ty, VarKind::Phi);
        for (edge, value) in edges.into_iter().zip(values) {
            self.ctx.edges[edge].push(Stmt::Assign(var, value));
        }
        Some(Rc::new(Sym::Var(var, kind.ty)))
    }

    fn edge(&mut self) -> EdgeId {
        self.ctx.edges.push(Vec::new());
        self.ctx.edges.len() - 1
    }

    fn warn(&mut self, message: impl Into<String>) {
        self.ctx.warnings.insert(message.into());
    }

    fn push_label(&mut self, kind: LabelKind, arity: usize, cont: Cont<'m>) -> LabelId {
        let id = self.ctx.next_label;
        self.ctx.next_label += 1;
        self.ctx.labels.push(Label {
            id,
            kind,
            arity,
            cont,
            incoming: Vec::new(),
            unrolling: false,
            undecided: false,
        });
        id
    }

    fn label(&self, depth: u32) -> &Label<'m> {
        let labels = &self.ctx.labels;
        &labels[labels.len() - 1 - depth as usize]
    }

    fn label_mut(&mut self, depth: u32) -> &mut Label<'m> {
        let labels = &mut self.ctx.labels;
        let n = labels.len();
        &mut labels[n - 1 - depth as usize]
    }

    // -----------------------------------------------------------------------------------
    // Instruction sequences

    fn seq(&mut self, seq: &'m [Instr], cont: &Cont<'m>, st: &mut State, out: &mut Vec<Stmt>) {
        for (i, instr) in seq.iter().enumerate() {
            if !st.live {
                return;
            }
            let rest = cont.then(&seq[i + 1..]);
            match instr {
                Instr::Op(op) => self.op(op, &rest, st, out),
                Instr::Block(ty, body) => self.block(ty, body, &rest, st, out),
                Instr::Loop(ty, body) => self.looped(ty, body, &rest, st, out),
                Instr::If(ty, then, els) => self.cond(ty, then, els, &rest, st, out),
            }
        }
    }

    fn pop(&mut self, st: &mut State) -> S {
        match st.stack.pop() {
            Some(v) => v,
            None => {
                self.warn("the operand stack underflowed; the module is not valid");
                sym::i32c(0)
            }
        }
    }

    fn pop_n(&mut self, st: &mut State, n: usize) -> Vec<S> {
        let mut out: Vec<S> = (0..n).map(|_| self.pop(st)).collect();
        out.reverse();
        out
    }

    fn op(&mut self, op: &Op, rest: &Cont<'m>, st: &mut State, out: &mut Vec<Stmt>) {
        match op {
            Op::Nop => {}
            Op::Unreachable => {
                if !out.last().is_some_and(Stmt::diverges) {
                    out.push(Stmt::Trap("unreachable".into()));
                }
                st.live = false;
            }
            Op::I32Const(v) => st.stack.push(sym::i32c(*v)),
            Op::I64Const(v) => st.stack.push(sym::i64c(*v)),
            Op::F32Const(v) => st.stack.push(Rc::new(Sym::F32(*v))),
            Op::F64Const(v) => st.stack.push(Rc::new(Sym::F64(*v))),
            Op::LocalGet(i) => {
                let v = st.locals[*i as usize].clone();
                st.stack.push(v);
            }
            Op::LocalSet(i) => {
                let v = self.pop(st);
                let v = self.named(v, out);
                st.locals[*i as usize] = v;
            }
            Op::LocalTee(i) => {
                let v = self.pop(st);
                let v = self.named(v, out);
                st.locals[*i as usize] = v.clone();
                st.stack.push(v);
            }
            Op::GlobalGet(g) => {
                let v = st.globals[*g as usize].clone();
                st.stack.push(v);
            }
            Op::GlobalSet(g) => {
                let v = self.pop(st);
                if Some(*g) != self.sp || !matches!(*v, Sym::Sp(..)) {
                    out.push(Stmt::GlobalSet(*g, v.clone()));
                }
                st.globals[*g as usize] = v;
            }
            Op::Drop => {
                self.pop(st);
            }
            Op::Select => {
                let c = self.pop(st);
                let b = self.pop(st);
                let a = self.pop(st);
                let v = self.named(sym::select(c, a, b), out);
                st.stack.push(v);
            }
            Op::Un(ty, op) => {
                let a = self.pop(st);
                let v = self.named(sym::un(*ty, *op, a), out);
                st.stack.push(v);
            }
            Op::Bin(ty, op) => {
                let b = self.pop(st);
                let a = self.pop(st);
                let v = self.named(sym::bin(*ty, *op, a, b), out);
                st.stack.push(v);
            }
            Op::Load(kind, offset) => {
                let pointer = self.pop(st);
                let value = match Addr::of(&pointer, *offset) {
                    Some(addr) => match st
                        .mem
                        .load(addr, *kind)
                        .or_else(|| self.merged_load(addr, *kind, st))
                    {
                        Some(v) => v,
                        None => {
                            let (var, v) = self.temp(kind.ty);
                            out.push(Stmt::Load(var, place(addr), *kind));
                            // Keep the bytes that are known: a load that straddles the
                            // end of what was written still carries what was.
                            let bytes: Vec<Byte> = st
                                .mem
                                .range(addr, kind.bytes)
                                .into_iter()
                                .enumerate()
                                .map(|(j, b)| match b {
                                    Byte::Unknown if kind.ty.is_int() => {
                                        Byte::Part(v.clone(), j as u32)
                                    }
                                    other => other,
                                })
                                .collect();
                            if kind.ty.is_int()
                                && bytes
                                    .iter()
                                    .any(|b| !matches!(b, Byte::Part(p, _) if *p == v))
                            {
                                memory::assemble_le(&bytes, *kind).unwrap_or(v)
                            } else {
                                v
                            }
                        }
                    },
                    None => {
                        let (var, v) = self.temp(kind.ty);
                        out.push(Stmt::Load(var, Place::Dyn(pointer, *offset), *kind));
                        v
                    }
                };
                st.stack.push(value);
            }
            Op::Store(ty, bytes, offset) => {
                let value = self.pop(st);
                let pointer = self.pop(st);
                match Addr::of(&pointer, *offset) {
                    Some(addr) => {
                        st.mem.store(addr, &value, *bytes);
                        out.push(Stmt::Store(place(addr), *ty, *bytes, value));
                    }
                    None => {
                        // Somewhere unknown: in one frame if that is all it can be.
                        match self.frame_of(&pointer, 0) {
                            Some(f) => st.mem.forget_frame(f),
                            None => st.mem.wipe(),
                        }
                        out.push(Stmt::Store(
                            Place::Dyn(pointer, *offset),
                            *ty,
                            *bytes,
                            value,
                        ));
                    }
                }
            }
            Op::MemorySize => {
                let (var, v) = self.temp(Ty::I32);
                out.push(Stmt::Intrinsic(Some(var), "memory_size", vec![]));
                st.stack.push(v);
            }
            Op::MemoryGrow => {
                let pages = self.pop(st);
                let (var, v) = self.temp(Ty::I32);
                out.push(Stmt::Intrinsic(Some(var), "memory_grow", vec![pages]));
                st.stack.push(v);
            }
            Op::Br(depth) => {
                self.branch(*depth, st, out);
                st.live = false;
            }
            Op::BrIf(depth) => {
                let c = self.pop(st);
                self.br_if(*depth, c, rest, st, out);
            }
            Op::BrTable(targets, default) => {
                let index = self.pop(st);
                self.br_table(targets, *default, index, st, out);
                st.live = false;
            }
            Op::Return => {
                let depth = self
                    .ctx
                    .labels
                    .iter()
                    .rev()
                    .position(|l| l.kind == LabelKind::Func);
                match depth {
                    Some(d) => self.branch(d as u32, st, out),
                    None => {
                        let n = self.current_results();
                        let results = st.stack.split_off(st.stack.len().saturating_sub(n));
                        out.push(Stmt::Return(results));
                    }
                }
                st.live = false;
            }
            Op::Call(f, at) => {
                self.sites.push(*at);
                self.call(*f, st, out);
                self.sites.pop();
            }
            Op::CallIndirect(type_index) => {
                let _index = self.pop(st);
                self.warn(
                    "an indirect call (a trait object or `core::fmt`) was left as \
                     `unimplemented!()`",
                );
                let ty = self.type_of_index(*type_index);
                let args = self.pop_n(st, ty.params.len());
                let mut result = None;
                for t in &ty.results {
                    let (var, v) = self.temp(*t);
                    result = Some(var);
                    st.stack.push(v);
                }
                out.push(Stmt::Intrinsic(result, "call_indirect", args));
                st.mem.wipe();
            }
        }
    }

    fn type_of_index(&self, type_index: u32) -> FuncType {
        // Validation checks the index; nothing requires any function in the table to
        // have that type, so the table's are no stand-in for it.
        self.module
            .types
            .get(type_index as usize)
            .cloned()
            .unwrap_or(FuncType {
                params: vec![],
                results: vec![],
            })
    }

    fn current_results(&self) -> usize {
        self.inline_stack
            .last()
            .and_then(|f| self.module.func_type(*f))
            .map_or(0, |t| t.results.len())
    }

    // -----------------------------------------------------------------------------------
    // Control flow

    /// What `cont` does first, evaluated in `st`.
    fn fate(&self, cont: &Cont<'m>, st: &State) -> Fate {
        self.fate_at(cont, st, 0, 0)
    }

    /// The fate of branching to the label at `depth`: what follows its end, which is
    /// `depth + 1` labels out from here.
    fn label_fate(&self, cont: &Cont<'m>, depth: u32, st: &State) -> Fate {
        self.fate_at(cont, st, depth as isize + 1, 0)
    }

    /// [`Self::fate`], for a continuation whose first slice is `base` labels out from the
    /// innermost open one (`-1`: inside a label not pushed yet). Follows unconditional
    /// branches, since `wasm-opt` routes the library's panics through them.
    fn fate_at(&self, cont: &Cont<'m>, st: &State, base: isize, hops: u32) -> Fate {
        let head = cont.head(3);
        if let [Instr::Op(Op::Br(d)), ..] = head.as_slice()
            && hops < 8
            && let Some(level) = cont.first_level()
        {
            let depth = level as isize + *d as isize + base;
            let labels = &self.ctx.labels;
            if depth >= 0 && (depth as usize) < labels.len() {
                let label = &labels[labels.len() - 1 - depth as usize];
                if label.kind != LabelKind::Loop {
                    return self.fate_at(&label.cont, st, depth + 1, hops + 1);
                }
            }
            return Fate::Other;
        }
        let arg = |instr: &Instr| -> Option<S> {
            match instr {
                Instr::Op(Op::I32Const(c)) => Some(sym::i32c(*c)),
                Instr::Op(Op::LocalGet(i)) => st.locals.get(*i as usize).cloned(),
                _ => None,
            }
        };
        let callee = |instr: &Instr| match instr {
            Instr::Op(Op::Call(f, _)) => Some(*f),
            _ => None,
        };

        match head.as_slice() {
            [] => match cont.terminal {
                Terminal::Return => Fate::Return,
                Terminal::Inline => Fate::Other,
            },
            [Instr::Op(Op::Return), ..] if cont.terminal == Terminal::Return => Fate::Return,
            [Instr::Op(Op::Unreachable), ..] => Fate::Trap,
            [first, second, ..] if callee(second).is_some() && arg(first).is_some() => {
                let f = callee(second).unwrap();
                let a = arg(first).unwrap();
                if self.module.host_import(f) == Some("exit") {
                    return Fate::Exit(a);
                }
                match (self.panic_kind(f), a.as_i64()) {
                    (Some(PanicKind::Param), Some(code)) => Fate::Panic(code as i32),
                    (Some(PanicKind::Const(code)), _) => Fate::Panic(code),
                    _ => Fate::Other,
                }
            }
            [first, ..] => match callee(first).and_then(|f| self.panic_kind(f)) {
                Some(PanicKind::Const(code)) => Fate::Panic(code),
                _ => Fate::Other,
            },
        }
    }

    /// Whether a panic with `code`, taken when `cond` holds, is one the library raises
    /// itself on the way through a DSL call, rather than one the sequence wrote.
    fn implicit(&mut self, code: i32, cond: &Sym) -> bool {
        // A status merged from commands sent one per path is any of their statuses.
        let mut merged = Vec::new();
        cond.walk(&mut |s| {
            if let Sym::Var(v, _) = s
                && let Some(calls) = self.ctx.merged_status.get(v)
            {
                merged.extend(calls.iter().copied());
            }
        });
        let calls = &self.ctx.calls;
        let bufs = &self.ctx.bufs;
        let status_of = |pred: &dyn Fn(&HostKind) -> bool| {
            cond.any(&|s| matches!(s, Sym::Status(c) if pred(&calls[*c].kind)))
                || merged.iter().any(|c| pred(&calls[*c].kind))
        };
        let host_data = cond.any(&|s| matches!(s, Sym::Raw(..) | Sym::Value(..) | Sym::Status(_)));

        let implied = match code {
            2 => status_of(&|k| matches!(k, HostKind::Command { .. } | HostKind::RawCommand(_))),
            3 => status_of(&|k| matches!(k, HostKind::Telemetry { .. })),
            1 | 4 | 5 => status_of(&|k| !matches!(k, HostKind::Command { .. })),
            6..=9 => host_data,
            0 => cond.any(&|s| match s {
                Sym::Raw(b, ..) | Sym::Value(b, ..) => bufs[*b].role == BufRole::Written,
                Sym::Status(c) => matches!(calls[*c].kind, HostKind::SerialRecv { .. }),
                _ => false,
            }),
            _ => false,
        };

        if implied {
            self.learn_serial_type(code, cond);
        }
        if implied && code == 2 {
            let mut checked = merged;
            cond.walk(&mut |s| {
                if let Sym::Status(c) = s {
                    checked.push(*c);
                }
            });
            for c in checked {
                self.ctx.calls[c].checked = true;
            }
        }
        implied
    }

    /// A receive passes `size_of::<T>()` as its capacity, which is not the wire size
    /// `T::SIZE` that says what `T` is. The library's own checks on what arrived do say:
    /// slicing the buffer bounds the count by `T::SIZE`, and a `String<N>` checks its length
    /// prefix against `N`.
    fn learn_serial_type(&mut self, code: i32, cond: &Sym) {
        let Sym::Bin(_, op, a, b) = cond else {
            return;
        };
        let Some(k) = b.as_i64() else {
            return;
        };
        let bufs = &self.ctx.bufs;
        let (data, ty) = match (op, &**a) {
            // `count > N` panics, or (after `wasm-opt`) `count <= N` is the way on.
            // The slice bound is a Rust panic; the deserialiser's own checks are not it.
            (BinOp::GeU | BinOp::GtU | BinOp::LtU | BinOp::LeU, Sym::Raw(w, 0, 4))
                if code == 0 && bufs[*w].role == BufRole::Written =>
            {
                let size = match op {
                    BinOp::GeU | BinOp::LtU => k - 1,
                    _ => k,
                } as u32;
                let call = bufs[*w].call;
                let Some(data) = bufs
                    .iter()
                    .position(|x| x.call == call && x.role == BufRole::Data)
                else {
                    return;
                };
                if matches!(bufs[data].layout, Some(Layout::Str { .. })) {
                    return;
                }
                (data, SerialTy::of_size(size))
            }
            (BinOp::GtU | BinOp::LeU, Sym::Value(d, 0, 2))
                if code == 7
                    && bufs[*d].role == BufRole::Data
                    && (k as u32).checked_add(2) == Some(bufs[*d].size) =>
            {
                (*d, SerialTy::Str(k as u32))
            }
            _ => return,
        };
        let call = self.ctx.bufs[data].call;
        self.ctx.bufs[data].layout = Some(ty.layout());
        self.ctx.bufs[data].size = ty.layout().size();
        if let HostKind::SerialRecv { ty: t, .. } = &mut self.ctx.calls[call].kind {
            *t = ty;
        }
    }

    fn branch(&mut self, depth: u32, st: &State, out: &mut Vec<Stmt>) {
        let label = self.label(depth);
        let (id, kind, arity, unrolling) = (label.id, label.kind, label.arity, label.unrolling);

        // The decompiled function's own label, at the bottom: a return.
        if depth as usize + 1 == self.ctx.labels.len() {
            let results = st.stack[st.stack.len().saturating_sub(arity)..].to_vec();
            out.push(Stmt::Return(results));
            return;
        }

        if kind == LabelKind::Loop {
            let e = self.edge();
            self.label_mut(depth).incoming.push((st.clone(), e));
            if !unrolling {
                out.push(Stmt::Edge(e));
                out.push(Stmt::Continue(id));
            }
            return;
        }

        let cont = label.cont.clone();
        match self.label_fate(&cont, depth, st) {
            Fate::Panic(code) => {
                out.push(Stmt::Panic(code));
                return;
            }
            Fate::Exit(code) => {
                out.push(Stmt::Exit(code));
                return;
            }
            Fate::Trap => {
                out.push(Stmt::Trap("unreachable".into()));
                return;
            }
            Fate::Return
                if cont.is_end()
                    && arity == self.current_results()
                    && !self.ctx.labels[1..]
                        .iter()
                        .any(|l| l.kind == LabelKind::Func) =>
            {
                let results = st.stack[st.stack.len().saturating_sub(arity)..].to_vec();
                out.push(Stmt::Return(results));
                return;
            }
            _ => {}
        }

        let mut carried = st.clone();
        carried.stack = st.stack[st.stack.len().saturating_sub(arity)..].to_vec();
        let e = self.edge();
        self.label_mut(depth).incoming.push((carried, e));
        out.push(Stmt::Edge(e));
        out.push(Stmt::Break(id));
    }

    fn br_if(&mut self, depth: u32, c: S, rest: &Cont<'m>, st: &mut State, out: &mut Vec<Stmt>) {
        let c = sym::truthy(c);
        match c.as_i64() {
            Some(0) => return,
            Some(_) => {
                self.branch(depth, st, out);
                st.live = false;
                return;
            }
            None => {}
        }

        let target = self.label(depth);
        if target.unrolling {
            // Whether the loop goes round again depends on something unknown: it is a
            // real loop after all.
            self.label_mut(depth).undecided = true;
            return;
        }
        if target.kind != LabelKind::Loop {
            let cont = target.cont.clone();
            if let Fate::Panic(code) = self.label_fate(&cont, depth, st)
                && self.implicit(code, &c)
            {
                return;
            }
        }
        if let Fate::Panic(code) = self.fate(rest, st)
            && self.implicit(code, &c)
        {
            self.branch(depth, st, out);
            st.live = false;
            return;
        }

        let mut then = Vec::new();
        self.branch(depth, st, &mut then);
        out.push(Stmt::If(c, then, Vec::new()));
    }

    fn br_table(
        &mut self,
        targets: &[u32],
        default: u32,
        index: S,
        st: &mut State,
        out: &mut Vec<Stmt>,
    ) {
        if let Some(i) = index.as_i64() {
            let depth = targets.get(i as u32 as usize).copied().unwrap_or(default);
            self.branch(depth, st, out);
            return;
        }

        for depth in targets.iter().chain(std::iter::once(&default)) {
            if self.label(*depth).unrolling {
                self.label_mut(*depth).undecided = true;
            }
        }

        // Group the cases by target.
        let mut groups: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (i, t) in targets.iter().enumerate() {
            groups.entry(*t).or_default().push(i as u32);
        }

        // Targets that only panic in the library are dropped, and if one remains, the
        // table is a plain branch to it.
        let mut live = Vec::new();
        for depth in groups.keys().copied().chain(std::iter::once(default)) {
            if live.contains(&depth) {
                continue;
            }
            let label = self.label(depth);
            let implied = label.kind != LabelKind::Loop
                && matches!(
                    self.label_fate(&label.cont.clone(), depth, st),
                    Fate::Panic(code) if self.implicit(code, &index)
                );
            if !implied {
                live.push(depth);
            }
        }
        if live.len() == 1 {
            self.branch(live[0], st, out);
            return;
        }

        let mut arms = Vec::new();
        for (depth, cases) in groups {
            if depth == default {
                continue;
            }
            let mut body = Vec::new();
            self.branch(depth, st, &mut body);
            arms.push((cases, body));
        }
        let mut otherwise = Vec::new();
        self.branch(default, st, &mut otherwise);
        out.push(Stmt::Match(index, arms, otherwise));
    }

    fn block(
        &mut self,
        ty: &FuncType,
        body: &'m [Instr],
        rest: &Cont<'m>,
        st: &mut State,
        out: &mut Vec<Stmt>,
    ) {
        let params = self.pop_n(st, ty.params.len());
        let id = self.push_label(LabelKind::Block, ty.results.len(), rest.clone());
        let mut inner_state = st.clone();
        inner_state.stack = params;
        let mut inner = Vec::new();
        self.seq(body, rest, &mut inner_state, &mut inner);
        self.finish_block(id, inner_state, inner, st, out);
    }

    /// Close the innermost label: merge what reaches its end, and emit its body.
    fn finish_block(
        &mut self,
        id: LabelId,
        fallthrough: State,
        mut inner: Vec<Stmt>,
        st: &mut State,
        out: &mut Vec<Stmt>,
    ) {
        let mut label = self.ctx.labels.pop().expect("a label to close");
        debug_assert_eq!(label.id, id);
        if fallthrough.live {
            let mut carried = fallthrough.clone();
            carried.stack =
                fallthrough.stack[fallthrough.stack.len().saturating_sub(label.arity)..].to_vec();
            let e = self.edge();
            inner.push(Stmt::Edge(e));
            label.incoming.push((carried, e));
        }
        let base = st.stack.clone();
        *st = self.merge(label.incoming, label.arity, base);
        out.push(Stmt::Block(id, inner));
    }

    /// The state where `incoming` paths meet. Values they disagree on become variables,
    /// assigned on each path; memory they disagree on is forgotten.
    fn merge(&mut self, incoming: Vec<(State, EdgeId)>, arity: usize, base: Vec<S>) -> State {
        self.ctx.next_merge += 1;
        let Some((first, _)) = incoming.first() else {
            // Nothing reaches here.
            return State {
                locals: vec![],
                globals: vec![],
                mem: Memory::new(None),
                stack: base,
                live: false,
            };
        };
        let mut merged = first.clone();
        merged.stack = base;
        merged.live = true;

        if incoming.len() > 1 {
            // Each path's memory, once, shared by everything that remembers it.
            let memories: Vec<Rc<Memory>> = incoming
                .iter()
                .map(|(s, _)| Rc::new(s.mem.clone()))
                .collect();
            for (s, _) in &incoming[1..] {
                merged.mem = merged.mem.merge(&s.mem);
            }
            self.ctx.last_merge = Some(Merge {
                id: self.ctx.next_merge,
                calls: self.ctx.calls.len(),
                stamp: merged.mem.stamp,
                paths: incoming
                    .iter()
                    .zip(&memories)
                    .map(|((_, e), m)| (*e, m.clone()))
                    .collect(),
            });
            self.ctx.merge_memories = memories;
            for i in 0..merged.locals.len() {
                let values: Vec<S> = incoming.iter().map(|(s, _)| s.locals[i].clone()).collect();
                merged.locals[i] = self.phi(&values, &incoming);
            }
            for i in 0..merged.globals.len() {
                let values: Vec<S> = incoming.iter().map(|(s, _)| s.globals[i].clone()).collect();
                merged.globals[i] = self.phi(&values, &incoming);
            }
        }

        for k in 0..arity {
            let values: Vec<S> = incoming
                .iter()
                .map(|(s, _)| {
                    // Short only on a path the module never takes (a stack made
                    // polymorphic by a trap): any value will do.
                    (s.stack.len() + k)
                        .checked_sub(arity)
                        .and_then(|i| s.stack.get(i))
                        .cloned()
                        .unwrap_or_else(|| sym::i32c(0))
                })
                .collect();
            let v = if incoming.len() > 1 {
                self.phi(&values, &incoming)
            } else {
                values[0].clone()
            };
            merged.stack.push(v);
        }
        merged
    }

    fn phi(&mut self, values: &[S], incoming: &[(State, EdgeId)]) -> S {
        if values.iter().all(|v| sym::equal(v, &values[0])) {
            return values[0].clone();
        }
        let ty = values[0].ty();
        let var = self.var(ty, VarKind::Phi);
        for (value, (_, e)) in values.iter().zip(incoming) {
            self.ctx.edges[*e].push(Stmt::Assign(var, value.clone()));
        }
        let paths = values
            .iter()
            .zip(incoming)
            .enumerate()
            .map(|(i, (v, (_, e)))| {
                let memory = matches!(**v, Sym::I32(_))
                    .then(|| self.ctx.merge_memories.get(i).cloned())
                    .flatten();
                (v.clone(), *e, memory)
            })
            .collect();
        let phi = Phi {
            merge: self.ctx.next_merge,
            paths,
        };
        self.ctx.phi_values.insert(var, phi);
        Rc::new(Sym::Var(var, ty))
    }

    /// The frame a pointer can only point into, when every value it may hold is an address
    /// in that one frame: a pointer merged from two stack slots, say.
    fn frame_of(&self, pointer: &Sym, depth: u32) -> Option<u32> {
        if depth > 8 {
            return None;
        }
        match pointer {
            Sym::Sp(f, _) => Some(*f),
            Sym::Bin(Ty::I32, BinOp::Add | BinOp::Sub, x, c) if c.is_const() => {
                self.frame_of(x, depth + 1)
            }
            Sym::Select(_, a, b) => {
                let f = self.frame_of(a, depth + 1)?;
                (self.frame_of(b, depth + 1) == Some(f)).then_some(f)
            }
            Sym::Var(v, _) => {
                let paths = &self.ctx.phi_values.get(v)?.paths;
                let first = self.frame_of(&paths[0].0, depth + 1)?;
                paths[1..]
                    .iter()
                    .all(|(value, _, _)| self.frame_of(value, depth + 1) == Some(first))
                    .then_some(first)
            }
            _ => None,
        }
    }

    fn looped(
        &mut self,
        ty: &FuncType,
        body: &'m [Instr],
        rest: &Cont<'m>,
        st: &mut State,
        out: &mut Vec<Stmt>,
    ) {
        let params = self.pop_n(st, ty.params.len());
        let mut entry = st.clone();
        entry.stack = params;

        if self.unroll(ty, body, rest, &entry, st, out) {
            return;
        }

        let snapshot = self.ctx.mark();
        let mut phi_locals: BTreeSet<usize> = BTreeSet::new();
        let mut phi_globals: BTreeSet<usize> = BTreeSet::new();
        let mut forgotten: Vec<Addr> = Vec::new();

        for pass in 0..MAX_LOOP_PASSES {
            if pass > 0 {
                self.ctx.rollback(&snapshot);
            }
            let last = pass + 1 == MAX_LOOP_PASSES;
            if last {
                // Out of patience: assume nothing about anything the loop can touch.
                phi_locals = (0..entry.locals.len()).collect();
                forgotten.push(Addr::Abs(u32::MAX));
            }

            let mut head = entry.clone();
            let mut phis: Vec<(VarId, S)> = Vec::new();
            for &i in &phi_locals {
                let ty = entry.locals[i].ty();
                let var = self.var(ty, VarKind::Phi);
                phis.push((var, entry.locals[i].clone()));
                head.locals[i] = Rc::new(Sym::Var(var, ty));
            }
            for &i in &phi_globals {
                let ty = entry.globals[i].ty();
                let var = self.var(ty, VarKind::Phi);
                phis.push((var, entry.globals[i].clone()));
                head.globals[i] = Rc::new(Sym::Var(var, ty));
            }
            head.mem.forget(&forgotten);
            if last {
                head.mem.wipe();
            }
            // The head is where the back edges meet the entry: no merge before the loop
            // speaks for its memory, even where the forgotten bytes were unknown already.
            head.mem.restamp();

            let id = self.push_label(LabelKind::Loop, 0, rest.clone());
            let mut inner = Vec::new();
            let mut body_state = head.clone();
            self.seq(body, rest, &mut body_state, &mut inner);
            let label = self.ctx.labels.pop().expect("the loop's label");

            // Does every back edge agree with what the head assumed?
            let mut stable = true;
            for (back, _) in &label.incoming {
                for i in 0..head.locals.len() {
                    if !sym::equal(&back.locals[i], &head.locals[i]) && phi_locals.insert(i) {
                        stable = false;
                    }
                }
                for i in 0..head.globals.len() {
                    if !sym::equal(&back.globals[i], &head.globals[i]) && phi_globals.insert(i) {
                        stable = false;
                    }
                }
                let differ = head.mem.differences(&back.mem);
                for addr in differ {
                    if !forgotten.contains(&addr) {
                        forgotten.push(addr);
                        stable = false;
                    }
                }
            }

            if stable || last {
                // The phi variables start as the entry values, and each back edge
                // assigns what the next iteration starts with.
                for (var, value) in &phis {
                    out.push(Stmt::Assign(*var, value.clone()));
                }
                let phi_vars: Vec<VarId> = phis.iter().map(|(v, _)| *v).collect();
                for (back, e) in &label.incoming {
                    let mut assigns = Vec::new();
                    let mut k = 0;
                    for &i in &phi_locals {
                        let (var, _) = phis[k];
                        k += 1;
                        if *back.locals[i] != Sym::Var(var, back.locals[i].ty()) {
                            assigns.push((var, back.locals[i].clone()));
                        }
                    }
                    for &i in &phi_globals {
                        let (var, _) = phis[k];
                        k += 1;
                        if *back.globals[i] != Sym::Var(var, back.globals[i].ty()) {
                            assigns.push((var, back.globals[i].clone()));
                        }
                    }
                    let tangled = assigns.len() > 1
                        && assigns.iter().any(|(_, v)| {
                            v.any(&|s| matches!(s, Sym::Var(x, _) if phi_vars.contains(x)))
                        });
                    let mut stmts = Vec::new();
                    if tangled {
                        // Assigned all at once, as a back edge does: read them all first.
                        let mut temps = Vec::new();
                        for (var, value) in &assigns {
                            let (t, tv) = self.temp(value.ty());
                            stmts.push(Stmt::Let(t, value.clone()));
                            temps.push((*var, tv));
                        }
                        for (var, tv) in temps {
                            stmts.push(Stmt::Assign(var, tv));
                        }
                    } else {
                        for (var, value) in assigns {
                            stmts.push(Stmt::Assign(var, value));
                        }
                    }
                    self.ctx.edges[*e].extend(stmts);
                }

                if body_state.live {
                    inner.push(Stmt::Break(id));
                }
                out.push(Stmt::Loop(id, inner));
                let base = st.stack.clone();
                *st = body_state;
                if st.live {
                    let n = ty.results.len();
                    let results = st.stack.split_off(st.stack.len().saturating_sub(n));
                    st.stack = base;
                    st.stack.extend(results);
                }
                return;
            }
        }
    }

    /// Run a loop whose trip count the known values decide, one iteration after another,
    /// so its body folds like straight-line code. The copy loops `memcpy` and string
    /// truncation compile to vanish this way. `false` if the loop is a real one.
    fn unroll(
        &mut self,
        ty: &FuncType,
        body: &'m [Instr],
        rest: &Cont<'m>,
        entry: &State,
        st: &mut State,
        out: &mut Vec<Stmt>,
    ) -> bool {
        let snapshot = self.ctx.mark();
        let calls = self.ctx.calls.len();
        let mut state = entry.clone();
        let mut emitted = Vec::new();

        for _ in 0..MAX_UNROLL {
            if self.unroll_fuel == 0 {
                break;
            }
            self.unroll_fuel -= 1;
            let id = self.push_label(LabelKind::Loop, 0, rest.clone());
            self.ctx
                .labels
                .last_mut()
                .expect("the loop's label")
                .unrolling = true;
            let mut inner = Vec::new();
            let mut body_state = state.clone();
            self.seq(body, rest, &mut body_state, &mut inner);
            let label = self.ctx.labels.pop().expect("the loop's label");
            debug_assert_eq!(label.id, id);

            if label.undecided || self.ctx.calls.len() - calls > MAX_UNROLL_CALLS {
                break;
            }
            emitted.extend(inner);
            match (label.incoming.len(), body_state.live) {
                (0, _) => {
                    out.extend(emitted);
                    let base = st.stack.clone();
                    *st = body_state;
                    if st.live {
                        let n = ty.results.len();
                        let results = st.stack.split_off(st.stack.len().saturating_sub(n));
                        st.stack = base;
                        st.stack.extend(results);
                    }
                    return true;
                }
                (1, false) => {
                    let (next, _) = label.incoming.into_iter().next().expect("one back edge");
                    state = next;
                }
                _ => break,
            }
        }

        self.ctx.rollback(&snapshot);
        false
    }

    fn cond(
        &mut self,
        ty: &FuncType,
        then: &'m [Instr],
        els: &'m [Instr],
        rest: &Cont<'m>,
        st: &mut State,
        out: &mut Vec<Stmt>,
    ) {
        let c = sym::truthy(self.pop(st));
        let params = self.pop_n(st, ty.params.len());

        // A known condition, or an arm that is only an implied panic, leaves one arm. An
        // empty arm falls through to what follows the `if`, so that is its fate: `wasm-opt`
        // turns the library's checks into `if ok { …; return } panic(…)`.
        // The arms are inside the `if`'s label, which is not pushed yet.
        let then_fate = self.fate_at(&rest.then(then), st, -1, 0);
        let else_fate = self.fate_at(&rest.then(els), st, -1, 0);
        let only = match c.as_i64() {
            Some(0) => Some(els),
            Some(_) => Some(then),
            None => match (then_fate, else_fate) {
                (Fate::Panic(code), _) if self.implicit(code, &c) => Some(els),
                (_, Fate::Panic(code)) if self.implicit(code, &c) => Some(then),
                _ => None,
            },
        };

        let id = self.push_label(LabelKind::Block, ty.results.len(), rest.clone());
        let mut inner = Vec::new();
        let end = match only {
            Some(arm) => {
                let mut arm_state = st.clone();
                arm_state.stack = params;
                self.seq(arm, rest, &mut arm_state, &mut inner);
                arm_state
            }
            None => {
                let mut then_state = st.clone();
                then_state.stack = params.clone();
                let mut then_out = Vec::new();
                self.seq(then, rest, &mut then_state, &mut then_out);
                self.carry(then_state, &mut then_out);

                let mut else_state = st.clone();
                else_state.stack = params;
                let mut else_out = Vec::new();
                self.seq(els, rest, &mut else_state, &mut else_out);
                self.carry(else_state, &mut else_out);

                inner.push(Stmt::If(c, then_out, else_out));
                State {
                    live: false,
                    ..st.clone()
                }
            }
        };
        self.finish_block(id, end, inner, st, out);
    }

    /// An arm's fallthrough, as an edge to the innermost label.
    fn carry(&mut self, state: State, out: &mut Vec<Stmt>) {
        if !state.live {
            return;
        }
        let label = self.ctx.labels.last().expect("an arm's label");
        let arity = label.arity;
        let mut carried = state.clone();
        carried.stack = state.stack[state.stack.len().saturating_sub(arity)..].to_vec();
        let e = self.edge();
        out.push(Stmt::Edge(e));
        self.ctx
            .labels
            .last_mut()
            .expect("an arm's label")
            .incoming
            .push((carried, e));
    }

    // -----------------------------------------------------------------------------------
    // Calls

    fn call(&mut self, f: u32, st: &mut State, out: &mut Vec<Stmt>) {
        let module = self.module;
        let Some(callee) = module.callee(f) else {
            self.warn(format!("a call to function {f}, which does not exist"));
            st.live = false;
            return;
        };

        match callee {
            Callee::Import(import) => {
                let args = self.pop_n(st, import.ty.params.len());
                if import.module == "fprime_v1" {
                    self.host(f, &import.name, args, &import.ty, st, out);
                } else {
                    self.warn(format!(
                        "imports {:?}.{:?}, which is not part of the F Prime host interface",
                        import.module, import.name
                    ));
                    self.raw_host(f, &import.name, args, &import.ty, st, out);
                }
            }
            Callee::Defined(function) => {
                if self.panic_kind(f).is_none() && self.rust_panics.contains(&f) {
                    // A Rust panic: whatever it formats on the way, it ends in `panic(0)`.
                    self.pop_n(st, function.ty.params.len());
                    out.push(Stmt::Panic(0));
                    st.live = false;
                    return;
                }
                if let Some(kind) = self.panic_kind(f) {
                    let args = self.pop_n(st, function.ty.params.len());
                    let code = match kind {
                        PanicKind::Const(c) => Some(c),
                        PanicKind::Param => args.first().and_then(|a| a.as_i64()).map(|c| c as i32),
                    };
                    match code {
                        Some(code) => out.push(Stmt::Panic(code)),
                        None => out.push(Stmt::Trap("panic with a computed code".into())),
                    }
                    st.live = false;
                    return;
                }

                let inlinable = !self.inline_stack.contains(&f)
                    && self.inline_stack.len() < MAX_INLINE_DEPTH
                    && size(&function.body) <= MAX_INLINE_SIZE;
                if inlinable {
                    self.inline(f, st, out);
                } else {
                    let args = self.pop_n(st, function.ty.params.len());
                    let mut results = Vec::new();
                    for t in &function.ty.results {
                        let (var, v) = self.temp(*t);
                        results.push(var);
                        st.stack.push(v);
                    }
                    out.push(Stmt::Call(f, args, results));
                    self.ctx.called.insert(f);
                    st.mem.wipe();
                    for (i, g) in module.globals.iter().enumerate() {
                        if g.mutable && Some(i as u32) != self.sp {
                            st.globals[i] = Rc::new(Sym::Global(i as u32, g.ty));
                        }
                    }
                }
            }
        }
    }

    fn inline(&mut self, f: u32, st: &mut State, out: &mut Vec<Stmt>) {
        let function = self
            .module
            .function(f)
            .expect("inlining a defined function");
        let args = self.pop_n(st, function.ty.params.len());
        let mut locals = args;
        locals.extend(function.locals.iter().map(|t| zero(*t)));

        let caller_locals = std::mem::replace(&mut st.locals, locals);
        let caller_stack = std::mem::take(&mut st.stack);

        let cont = Cont {
            slices: vec![],
            terminal: Terminal::Inline,
        };
        let id = self.push_label(LabelKind::Func, function.ty.results.len(), cont.clone());
        self.inline_stack.push(f);
        let mut inner = Vec::new();
        self.seq(&function.body, &cont, st, &mut inner);
        self.inline_stack.pop();

        // The callee's locals are gone once it returns: no point merging them.
        for label in self.ctx.labels.iter_mut().rev() {
            if label.id == id {
                for (s, _) in &mut label.incoming {
                    s.locals.clear();
                }
                break;
            }
        }
        let mut end = std::mem::replace(
            st,
            State {
                locals: vec![],
                globals: vec![],
                mem: Memory::new(None),
                stack: vec![],
                live: false,
            },
        );
        end.locals.clear();
        let mut merged = State {
            locals: vec![],
            globals: end.globals.clone(),
            mem: end.mem.clone(),
            stack: caller_stack,
            live: true,
        };
        self.finish_block(id, end, inner, &mut merged, out);
        merged.locals = caller_locals;
        *st = merged;
    }

    // -----------------------------------------------------------------------------------
    // The host interface

    fn new_call(&mut self, kind: HostKind, out: &mut Vec<Stmt>) -> CallId {
        self.ctx.calls.push(HostCall {
            kind,
            checked: false,
            site: self.sites.first().copied(),
        });
        let id = self.ctx.calls.len() - 1;
        out.push(Stmt::Host(id));
        id
    }

    fn new_buf(&mut self, call: CallId, role: BufRole, layout: Option<Layout>, size: u32) -> BufId {
        self.ctx.bufs.push(Buf {
            call,
            role,
            layout,
            size,
        });
        self.ctx.bufs.len() - 1
    }

    /// The host wrote `size` bytes of buffer `buf` at `pointer`.
    fn host_wrote(&mut self, st: &mut State, pointer: &S, size: &S, buf: BufId) {
        match (Addr::of(pointer, 0), self.host_span(size)) {
            (Some(addr), Some(n)) => {
                for i in 0..n {
                    st.mem.set(addr.add(i), Byte::Host(buf, i));
                }
            }
            // Wider than any frame: it may reach anything.
            _ if self.span(size).is_some() && self.host_span(size).is_none() => st.mem.wipe(),
            // Into a buffer chosen at run time: one frame's, if that is all it can be.
            _ => match self.frame_of(pointer, 0) {
                Some(f) => st.mem.forget_frame(f),
                None => st.mem.wipe(),
            },
        }
    }

    fn bytes_at(&self, st: &State, pointer: &S, len: &S) -> Option<Vec<Byte>> {
        let addr = Addr::of(pointer, 0)?;
        // Longer than any buffer a sequence sends: not followed, as with a length known
        // only at run time.
        let len = self.host_span(len)?;
        Some(st.mem.range(addr, len))
    }

    /// A command (or an event: whatever `lift` reads from a buffer) chosen by the path
    /// taken. LLVM merges the tails of branches that each end in a command into one call:
    /// on a merged pointer (each branch's command in its own data), a merged length (each
    /// branch encoding into the same scratch buffer), or a `select` of two pointers. Each
    /// path's command is decoded in that path's memory and sent in an arm of a `match` on a
    /// merge variable (or an `if` on the `select`). The status is a merge variable of its
    /// own, which nothing reads for an event.
    fn per_path(
        &mut self,
        pointer: &S,
        len: &S,
        st: &State,
        out: &mut Vec<Stmt>,
        extra: &[&S],
        lift: &dyn Fn(&mut Self, &[Byte], &[i64]) -> Option<HostKind>,
    ) -> Option<S> {
        let status = |exec: &mut Self, kinds: Vec<HostKind>, var: VarId| -> Vec<Vec<Stmt>> {
            let mut ids = Vec::new();
            let bodies = kinds
                .into_iter()
                .map(|kind| {
                    let mut body = Vec::new();
                    let id = exec.new_call(kind, &mut body);
                    ids.push(id);
                    body.push(Stmt::Assign(var, Rc::new(Sym::Status(id))));
                    body
                })
                .collect();
            exec.ctx.merged_status.insert(var, ids);
            bodies
        };

        if let Sym::Select(..) = &**pointer {
            let len = self.host_span(len)?;
            let values = extra
                .iter()
                .map(|s| s.as_i64())
                .collect::<Option<Vec<i64>>>()?;
            // A choice between constant addresses, maybe nested (`a || b || c` choosing
            // one of two commands): each address's command, in the order of the leaves.
            fn leaves<'s>(p: &'s S, depth: u32, out: &mut Vec<&'s S>) -> Option<()> {
                match &**p {
                    Sym::Select(_, a, b) if depth < 8 => {
                        leaves(a, depth + 1, out)?;
                        leaves(b, depth + 1, out)
                    }
                    _ => {
                        p.as_i64()?;
                        out.push(p);
                        Some(())
                    }
                }
            }
            let mut addresses = Vec::new();
            leaves(pointer, 0, &mut addresses)?;
            let kinds = addresses
                .iter()
                .map(|p| {
                    let bytes = st.mem.range(Addr::Abs(p.as_i64()? as u32), len);
                    lift(self, &bytes, &values)
                })
                .collect::<Option<Vec<HostKind>>>()?;
            let var = self.var(Ty::I32, VarKind::Phi);
            let mut bodies = status(self, kinds, var).into_iter();
            // The leaves' bodies back into the shape of the choice.
            fn nest(p: &S, bodies: &mut impl Iterator<Item = Vec<Stmt>>) -> Vec<Stmt> {
                match &**p {
                    Sym::Select(c, a, b) => {
                        let then = nest(a, bodies);
                        let otherwise = nest(b, bodies);
                        vec![Stmt::If(c.clone(), then, otherwise)]
                    }
                    _ => bodies.next().unwrap_or_default(),
                }
            }
            out.extend(nest(pointer, &mut bodies));
            return Some(Rc::new(Sym::Var(var, Ty::I32)));
        }

        // The merge variables among pointer and length, which must be of one merge.
        let phi = |s: &S| match &**s {
            Sym::Var(v, _) => self.ctx.phi_values.get(v).map(|p| (s.clone(), p.clone())),
            _ => None,
        };
        let merged: Vec<(S, Phi)> = [pointer, len]
            .into_iter()
            .chain(extra.iter().copied())
            .filter_map(phi)
            .collect();
        if merged.windows(2).any(|w| w[0].1.merge != w[1].1.merge) {
            return None;
        }
        // On a path into a merge, by the edge that carries it: what `s` held.
        let value_on = |s: &S, edge: EdgeId| -> Option<i64> {
            match merged.iter().find(|(v, _)| v == s) {
                Some((_, p)) => p.paths.iter().find(|(_, e, _)| *e == edge)?.0.as_i64(),
                None => s.as_i64(),
            }
        };
        let decode =
            |exec: &mut Self, merge: usize, edge: EdgeId, on_path: &Memory| -> Option<HostKind> {
                let address = value_on(pointer, edge)? as u32;
                let length = exec.host_span(&sym::i64c(value_on(len, edge)?))?;
                let values = extra
                    .iter()
                    .map(|s| value_on(s, edge))
                    .collect::<Option<Vec<i64>>>()?;
                // On a path, a merge variable is what that path assigned it.
                let assigned: Vec<(Sym, S)> = exec
                    .ctx
                    .phi_values
                    .iter()
                    .filter(|(_, p)| p.merge == merge)
                    .filter_map(|(v, p)| {
                        let (value, _, _) = p.paths.iter().find(|(_, e, _)| *e == edge)?;
                        Some((Sym::Var(*v, value.ty()), value.clone()))
                    })
                    .collect();
                let on_this_path = |byte: Byte| match byte {
                    Byte::Part(v, i) => {
                        let v = assigned
                            .iter()
                            .fold(v, |v, (from, to)| v.substitute(from, to));
                        match v.const_bytes() {
                            Some(c) => Byte::Known(c[i as usize]),
                            None => Byte::Part(v, i),
                        }
                    }
                    other => other,
                };
                // Bytes written since the merge are as they are now; the rest, as on the path.
                let bytes: Vec<Byte> = (0..length)
                    .map(|j| match st.mem.get(Addr::Abs(address).add(j)) {
                        Byte::Unknown => on_path.get(Addr::Abs(address).add(j)),
                        known => on_this_path(known),
                    })
                    .collect();
                lift(exec, &bytes, &values)
            };

        // Just after a merge, with nothing sent since: each path's command goes back to the
        // end of that path, as the source had it, where its arguments are all in scope.
        if let Some(last) = self.ctx.last_merge.clone()
            && last.calls == self.ctx.calls.len()
            && last.stamp == st.mem.stamp
            && merged.iter().all(|(_, p)| p.merge == last.id)
        {
            let kinds = last
                .paths
                .iter()
                .map(|(edge, memory)| decode(self, last.id, *edge, memory))
                .collect::<Option<Vec<HostKind>>>();
            if let Some(kinds) = kinds {
                let var = self.var(Ty::I32, VarKind::Phi);
                let bodies = status(self, kinds, var);
                for (body, (edge, _)) in bodies.into_iter().zip(&last.paths) {
                    self.ctx.edges[*edge].extend(body);
                }
                return Some(Rc::new(Sym::Var(var, Ty::I32)));
            }
        }

        // Otherwise a `match` on a merge variable whose value tells the paths apart.
        let Some((scrutinee, chosen)) = merged.iter().find(|(_, p)| {
            let tags: Vec<_> = p.paths.iter().map(|(v, _, _)| v.as_i64()).collect();
            tags.iter().all(Option::is_some)
                && (0..tags.len()).all(|i| (0..i).all(|j| tags[i] != tags[j]))
        }) else {
            return self.per_address(pointer, len, st, out, extra, lift);
        };
        let mut tags: Vec<u32> = chosen
            .paths
            .iter()
            .map(|(v, _, _)| v.as_i64().map(|t| t as u32))
            .collect::<Option<_>>()?;
        let mut kinds = Vec::new();
        for (_, edge, memory) in &chosen.paths {
            kinds.push(decode(self, chosen.merge, *edge, memory.as_deref()?)?);
        }
        let var = self.var(Ty::I32, VarKind::Phi);
        let mut bodies = status(self, kinds, var);
        let default = bodies.pop()?;
        tags.pop();
        let arms = tags.into_iter().map(|t| vec![t]).zip(bodies).collect();
        out.push(Stmt::Match(scrutinee.clone(), arms, default));
        Some(Rc::new(Sym::Var(var, Ty::I32)))
    }

    /// A host call on a pointer that is one of a few constant addresses, however many
    /// merges deep (a variable assigned another merge's variable on one path): a `match`
    /// on the pointer, each arm the call those bytes make. Memory here is memory at the
    /// call, whichever address it is.
    fn per_address(
        &mut self,
        pointer: &S,
        len: &S,
        st: &State,
        out: &mut Vec<Stmt>,
        extra: &[&S],
        lift: &dyn Fn(&mut Self, &[Byte], &[i64]) -> Option<HostKind>,
    ) -> Option<S> {
        fn addresses(exec: &Exec<'_>, s: &S, depth: u32, out: &mut Vec<u32>) -> Option<()> {
            if depth > 8 || out.len() > 16 {
                return None;
            }
            match &**s {
                Sym::Select(_, a, b) => {
                    addresses(exec, a, depth + 1, out)?;
                    addresses(exec, b, depth + 1, out)
                }
                Sym::Var(v, _) => exec
                    .ctx
                    .phi_values
                    .get(v)?
                    .paths
                    .iter()
                    .try_for_each(|(value, _, _)| addresses(exec, value, depth + 1, out)),
                _ => {
                    let a = u32::try_from(s.as_i64()?).ok()?;
                    if !out.contains(&a) {
                        out.push(a);
                    }
                    Some(())
                }
            }
        }
        if !matches!(**pointer, Sym::Var(..)) {
            return None;
        }
        let len = self.host_span(len)?;
        let values = extra
            .iter()
            .map(|s| s.as_i64())
            .collect::<Option<Vec<i64>>>()?;
        let mut tags = Vec::new();
        addresses(self, pointer, 0, &mut tags)?;
        if tags.len() < 2 {
            return None;
        }
        let kinds = tags
            .iter()
            .map(|a| lift(self, &st.mem.range(Addr::Abs(*a), len), &values))
            .collect::<Option<Vec<HostKind>>>()?;
        let var = self.var(Ty::I32, VarKind::Phi);
        let mut ids = Vec::new();
        let mut bodies: Vec<Vec<Stmt>> = kinds
            .into_iter()
            .map(|kind| {
                let mut body = Vec::new();
                let id = self.new_call(kind, &mut body);
                ids.push(id);
                body.push(Stmt::Assign(var, Rc::new(Sym::Status(id))));
                body
            })
            .collect();
        self.ctx.merged_status.insert(var, ids);
        let default = bodies.pop()?;
        tags.pop();
        let arms = tags.into_iter().map(|t| vec![t]).zip(bodies).collect();
        out.push(Stmt::Match(pointer.clone(), arms, default));
        Some(Rc::new(Sym::Var(var, Ty::I32)))
    }

    /// A buffer length a host call was given, if it is a constant that fits the module's
    /// memory. A longer one traps on board; here it is too long to follow byte by byte.
    fn span(&self, len: &S) -> Option<u32> {
        let len = u64::try_from(len.as_i64()?).ok()?;
        (len <= self.module.memory_bytes).then_some(len as u32)
    }

    /// [`Self::span`] of a host buffer to follow byte by byte: not past
    /// [`MAX_HOST_WRITE`].
    fn host_span(&self, len: &S) -> Option<u32> {
        self.span(len).filter(|n| *n <= MAX_HOST_WRITE)
    }

    fn host(
        &mut self,
        import: u32,
        name: &str,
        args: Vec<S>,
        ty: &FuncType,
        st: &mut State,
        out: &mut Vec<Stmt>,
    ) {
        match (name, args.as_slice()) {
            ("cmd", [pointer, len]) => {
                let bytes = self.bytes_at(st, pointer, len);
                let kind = bytes.as_ref().and_then(|b| self.command(b));
                if let Some(kind) = kind {
                    let id = self.new_call(kind, out);
                    st.stack.push(Rc::new(Sym::Status(id)));
                } else if let Some(status) =
                    self.per_path(pointer, len, st, out, &[], &|exec, b, _| exec.command(b))
                {
                    st.stack.push(status);
                } else if let Some(kind) = bytes.as_ref().and_then(|b| self.raw_command(b)) {
                    let id = self.new_call(kind, out);
                    st.stack.push(Rc::new(Sym::Status(id)));
                } else {
                    self.raw_host(import, name, args, ty, st, out);
                }
            }
            ("tlm", [id, time_ptr, time_size, value_ptr, value_size]) => {
                let channel = id
                    .as_i64()
                    .and_then(|id| self.channels.get(&(id as u64)).copied());
                let (Some(dictionary), Some(channel)) = (self.dictionary, channel) else {
                    return self.raw_host(import, name, args, ty, st, out);
                };
                let channel = &dictionary.telemetry_channels[channel];
                let call = self.ctx.calls.len();
                let value_layout = layout::of(dictionary, &channel.type_name);
                let value_size = value_size.as_i64().unwrap_or(0) as u32;
                let value = self.new_buf(call, BufRole::Value, value_layout, value_size);
                let time = self.new_buf(
                    call,
                    BufRole::Time,
                    Some(layout::time(self.dictionary)),
                    layout::TIME_SIZE,
                );
                self.new_call(
                    HostKind::Telemetry {
                        path: channel.name.clone(),
                        value,
                        time,
                    },
                    out,
                );
                self.host_wrote(st, value_ptr, &sym::i32c(value_size as i32), value);
                self.host_wrote(st, time_ptr, time_size, time);
                st.stack.push(Rc::new(Sym::Status(call)));
            }
            ("prm", [id, value_ptr, value_size]) => {
                let parameter = id
                    .as_i64()
                    .and_then(|id| self.parameters.get(&(id as u64)).copied());
                let (Some(dictionary), Some(parameter)) = (self.dictionary, parameter) else {
                    return self.raw_host(import, name, args, ty, st, out);
                };
                let parameter = &dictionary.parameters[parameter];
                let call = self.ctx.calls.len();
                let size = value_size.as_i64().unwrap_or(0) as u32;
                let value = self.new_buf(
                    call,
                    BufRole::Value,
                    layout::of(dictionary, &parameter.type_name),
                    size,
                );
                self.new_call(
                    HostKind::Parameter {
                        path: parameter.name.clone(),
                        value,
                    },
                    out,
                );
                self.host_wrote(st, value_ptr, value_size, value);
                st.stack.push(Rc::new(Sym::Status(call)));
            }
            ("time", [pointer, size]) => {
                let call = self.ctx.calls.len();
                let buf = self.new_buf(
                    call,
                    BufRole::Time,
                    Some(layout::time(self.dictionary)),
                    layout::TIME_SIZE,
                );
                self.new_call(HostKind::Time(buf), out);
                self.host_wrote(st, pointer, size, buf);
            }
            ("event", [severity, pointer, len]) => {
                // A message is constant text: its bytes all known, and UTF-8.
                let lift = |severity: i64, bytes: &[Byte]| {
                    let known: Option<Vec<u8>> = bytes
                        .iter()
                        .map(|b| match b {
                            Byte::Known(v) => Some(*v),
                            _ => None,
                        })
                        .collect();
                    Some(HostKind::Event {
                        severity: severity as i32,
                        message: String::from_utf8(known?).ok()?,
                    })
                };
                let single = severity.as_i64().and_then(|s| {
                    self.bytes_at(st, pointer, len)
                        .and_then(|bytes| lift(s, &bytes))
                });
                match single {
                    Some(kind) => {
                        self.new_call(kind, out);
                    }
                    // Merged from branches that each emitted their own message, at a
                    // severity of their own or not.
                    None if self
                        .per_path(pointer, len, st, out, &[severity], &|_, b, v| lift(v[0], b))
                        .is_some() => {}
                    _ => {
                        self.warn(
                            "an event whose message is formatted at run time was left as a \
                             raw host call",
                        );
                        self.raw_host(import, name, args, ty, st, out)
                    }
                }
            }
            ("rsleep" | "asleep", [us]) => {
                self.new_call(
                    HostKind::Sleep {
                        absolute: name == "asleep",
                        us: us.clone(),
                    },
                    out,
                );
            }
            ("exit", [code]) => {
                out.push(Stmt::Exit(code.clone()));
                st.live = false;
            }
            ("panic", [code]) => {
                match code.as_i64() {
                    Some(c) => out.push(Stmt::Panic(c as i32)),
                    None => out.push(Stmt::Trap("panic with a computed code".into())),
                }
                st.live = false;
            }
            ("serial_send", [port, pointer, len]) => {
                let Some(bytes) = self.bytes_at(st, pointer, len) else {
                    return self.raw_host(import, name, args, ty, st, out);
                };
                let ty_of = SerialTy::of_size(bytes.len() as u32);
                let value = match &ty_of {
                    SerialTy::Int(k) => {
                        let t = if layout::int_bytes(*k) > 4 {
                            Ty::I64
                        } else {
                            Ty::I32
                        };
                        memory::assemble_be(&bytes, t).map(|v| vec![v])
                    }
                    SerialTy::Bytes(_) | SerialTy::Str(_) => bytes
                        .iter()
                        .map(|b| memory::assemble_be(std::slice::from_ref(b), Ty::I32))
                        .collect(),
                };
                let Some(value) = value else {
                    return self.raw_host(import, name, args, ty, st, out);
                };
                self.new_call(
                    HostKind::SerialSend {
                        port: port.clone(),
                        ty: ty_of,
                        value,
                    },
                    out,
                );
            }
            ("serial_recv", [port, pointer, size, written, block]) => {
                let (Some(n), Some(block)) = (size.as_i64(), block.as_i64()) else {
                    return self.raw_host(import, name, args, ty, st, out);
                };
                let serial = SerialTy::of_size(n as u32);
                let call = self.ctx.calls.len();
                let data = self.new_buf(call, BufRole::Data, Some(serial.layout()), n as u32);
                let count = self.new_buf(call, BufRole::Written, None, 4);
                self.new_call(
                    HostKind::SerialRecv {
                        port: port.clone(),
                        ty: serial,
                        block: block == 0,
                        data,
                    },
                    out,
                );
                self.host_wrote(st, pointer, size, data);
                self.host_wrote(st, written, &sym::i32c(4), count);
                st.stack.push(Rc::new(Sym::Status(call)));
            }
            _ => self.raw_host(import, name, args, ty, st, out),
        }
    }

    fn raw_host(
        &mut self,
        import: u32,
        name: &str,
        args: Vec<S>,
        ty: &FuncType,
        st: &mut State,
        out: &mut Vec<Stmt>,
    ) {
        self.warn(format!(
            "a {name:?} host call could not be lifted and is called directly"
        ));
        let returns = !ty.results.is_empty();
        let id = self.new_call(
            HostKind::Raw {
                import,
                args,
                returns,
            },
            out,
        );
        // One that writes may have written anywhere it was given a pointer to; one that
        // only reads (a command, an event, a send) leaves memory as it was.
        let reads_only = self.module.imports.get(import as usize).is_some_and(|i| {
            i.module == "fprime_v1"
                && matches!(
                    i.name.as_str(),
                    "cmd" | "event" | "serial_send" | "rsleep" | "asleep" | "exit" | "panic"
                )
        });
        if !reads_only {
            st.mem.wipe();
        }
        if returns {
            st.stack.push(Rc::new(Sym::Status(id)));
        }
        if matches!(name, "exit" | "panic") {
            st.live = false;
        }
    }

    // -----------------------------------------------------------------------------------
    // Commands

    /// Decode an encoded command against the dictionary.
    fn command(&mut self, bytes: &[Byte]) -> Option<HostKind> {
        self.decode_command(bytes, 0)
    }

    /// A command the dictionary cannot describe, as its bytes, if each is expressible.
    fn raw_command(&mut self, bytes: &[Byte]) -> Option<HostKind> {
        let values: Option<Vec<S>> = bytes
            .iter()
            .map(|b| memory::assemble_be(std::slice::from_ref(b), Ty::I32))
            .collect();
        if values.is_some() {
            self.warn("a command the dictionary does not describe is sent as raw bytes");
        }
        values.map(HostKind::RawCommand)
    }

    fn is_enum_field(&self, value: &Sym, enum_name: &str) -> bool {
        // Through the masks and zero extensions LLVM adds once it knows the range.
        let value = match value {
            Sym::Bin(_, BinOp::And, x, m) if m.is_const() => x,
            Sym::Un(_, UnOp::ExtendI32U | UnOp::Wrap, x) => x,
            _ => return self.is_enum_leaf(value, enum_name),
        };
        self.is_enum_field(value, enum_name)
    }

    fn is_enum_leaf(&self, value: &Sym, enum_name: &str) -> bool {
        let (Sym::Value(b, off, len) | Sym::Raw(b, off, len @ 1)) = value else {
            return false;
        };
        let leaf = self.ctx.bufs[*b]
            .layout
            .as_ref()
            .and_then(|l| l.leaf_at(*off, *len).map(|(_, leaf)| leaf.clone()));
        matches!(leaf, Some(Layout::Enum { name, .. }) if name == enum_name)
    }

    fn decode_command(&self, bytes: &[Byte], depth: usize) -> Option<HostKind> {
        // A byte computed by `select` between constants decodes both ways.
        if depth < MAX_SPLITS
            && let Some(cond) = find_select(bytes)
        {
            let yes = split(bytes, &cond, true);
            let no = split(bytes, &cond, false);
            let (
                HostKind::Command { path: p1, args: a1 },
                HostKind::Command { path: p2, args: a2 },
            ) = (
                self.decode_command(&yes, depth + 1)?,
                self.decode_command(&no, depth + 1)?,
            )
            else {
                return None;
            };
            if p1 != p2 || a1.len() != a2.len() {
                return None;
            }
            let args = a1
                .into_iter()
                .zip(a2)
                .map(|(a, b)| {
                    if a == b {
                        a
                    } else {
                        Arg::Cond(cond.clone(), Box::new(a), Box::new(b))
                    }
                })
                .collect();
            return Some(HostKind::Command { path: p1, args });
        }

        let dictionary = self.dictionary?;
        let opcode = known(bytes.get(0..4)?)?;
        let opcode = u32::from_be_bytes(opcode.try_into().ok()?);
        let command = &dictionary.commands[*self.commands.get(&u64::from(opcode))?];

        let mut at = 4usize;
        let mut args = Vec::new();
        for param in &command.formal_params {
            let layout = layout::of(dictionary, &param.type_name)?;
            args.push(decode(&layout, bytes, &mut at, &|s, name| {
                self.is_enum_field(s, name)
            })?);
        }
        if at != bytes.len() {
            return None;
        }
        Some(HostKind::Command {
            path: command.name.clone(),
            args,
        })
    }
}

fn place(addr: Addr) -> Place {
    match addr {
        Addr::Abs(a) => Place::Abs(a),
        Addr::Frame(f, o) => Place::Frame(f, o),
    }
}

fn zero(ty: Ty) -> S {
    match ty {
        Ty::I32 => sym::i32c(0),
        Ty::I64 => sym::i64c(0),
        Ty::F32 => Rc::new(Sym::F32(0)),
        Ty::F64 => Rc::new(Sym::F64(0)),
    }
}

fn size(body: &[Instr]) -> usize {
    body.iter()
        .map(|i| match i {
            Instr::Op(_) => 1,
            Instr::Block(_, b) | Instr::Loop(_, b) => 1 + size(b),
            Instr::If(_, a, b) => 1 + size(a) + size(b),
        })
        .sum()
}

fn known(bytes: &[Byte]) -> Option<Vec<u8>> {
    bytes
        .iter()
        .map(|b| match b {
            Byte::Known(v) => Some(*v),
            _ => None,
        })
        .collect()
}

fn find_select(bytes: &[Byte]) -> Option<S> {
    for b in bytes {
        if let Byte::Part(v, _) = b {
            let mut found = None;
            v.walk(&mut |s| {
                if found.is_none()
                    && let Sym::Select(c, a, b) = s
                    && a.is_const()
                    && b.is_const()
                {
                    found = Some(c.clone());
                }
            });
            if found.is_some() {
                return found;
            }
        }
    }
    None
}

fn split(bytes: &[Byte], cond: &S, truth: bool) -> Vec<Byte> {
    let value = sym::bool_sym(truth);
    bytes
        .iter()
        .map(|b| match b {
            Byte::Part(v, i) => {
                let v = v.substitute(cond, &value);
                match v.const_bytes() {
                    Some(c) => Byte::Known(c[*i as usize]),
                    None => Byte::Part(v, *i),
                }
            }
            other => other.clone(),
        })
        .collect()
}

/// Decode one value of `layout` at `at`, advancing it.
/// Whether a computed value is a host field of the named enumeration: the only computed
/// value a Rust enum argument can be.
type EnumField<'a> = &'a dyn Fn(&Sym, &str) -> bool;

fn decode(layout: &Layout, bytes: &[Byte], at: &mut usize, enum_field: EnumField) -> Option<Arg> {
    use fprime_dictionary::FloatKind;
    let take = |at: &mut usize, n: usize| -> Option<&[Byte]> {
        let slice = bytes.get(*at..*at + n)?;
        *at += n;
        Some(slice)
    };

    match layout {
        Layout::Int(kind) => {
            let n = layout::int_bytes(*kind) as usize;
            let slice = take(at, n)?;
            Some(match known(slice) {
                Some(v) => Arg::Lit(int_literal(&v, layout::int_signed(*kind))),
                None => {
                    let t = if n > 4 { Ty::I64 } else { Ty::I32 };
                    Arg::Sym(memory::assemble_be(slice, t)?, layout.clone())
                }
            })
        }
        Layout::Float(kind) => {
            let n = if *kind == FloatKind::F32 { 4 } else { 8 };
            let slice = take(at, n)?;
            Some(match known(slice) {
                Some(v) => Arg::Lit(float_literal(&v)),
                None => {
                    let (int_ty, ty) = if n == 4 {
                        (Ty::I32, Ty::I32)
                    } else {
                        (Ty::I64, Ty::I64)
                    };
                    let bits = memory::assemble_be(slice, int_ty)?;
                    Arg::Sym(sym::un(ty, UnOp::Reinterpret, bits), layout.clone())
                }
            })
        }
        Layout::Bool => {
            let slice = take(at, 1)?;
            Some(match known(slice) {
                Some(v) if v[0] == 0 => Arg::Lit("false".into()),
                Some(v) if v[0] == 1 => Arg::Lit("true".into()),
                Some(_) => return None,
                None => Arg::Sym(memory::assemble_be(slice, Ty::I32)?, layout.clone()),
            })
        }
        Layout::Enum {
            name: enum_name,
            repr,
            variants,
        } => {
            let n = layout::int_bytes(*repr) as usize;
            let slice = take(at, n)?;
            match known(slice) {
                Some(v) => {
                    let value = be_value(&v, layout::int_signed(*repr));
                    let (name, _) = variants.iter().find(|(_, x)| i128::from(*x) == value)?;
                    Some(Arg::Enum(layout::rust_path(enum_name), name.clone()))
                }
                None => {
                    let t = if n > 4 { Ty::I64 } else { Ty::I32 };
                    let value = memory::assemble_be(slice, t)?;
                    if !enum_field(&value, enum_name) {
                        return None;
                    }
                    Some(Arg::Sym(value, layout.clone()))
                }
            }
        }
        Layout::Str { capacity } => {
            let len = known(take(at, 2)?)?;
            let n = u16::from_be_bytes([len[0], len[1]]) as usize;
            if n > *capacity as usize {
                return None;
            }
            let text = String::from_utf8(known(take(at, n)?)?).ok()?;
            Some(Arg::Str(text))
        }
        Layout::Array { element, len, .. } => {
            let items = (0..*len)
                .map(|_| decode(element, bytes, at, enum_field))
                .collect::<Option<Vec<_>>>()?;
            Some(Arg::Array(items))
        }
        Layout::Struct { name, members } => {
            let fields = members
                .iter()
                .map(|(field, member)| {
                    Some((field.clone(), decode(member, bytes, at, enum_field)?))
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Arg::Struct(name.clone(), fields))
        }
    }
}

fn be_value(bytes: &[u8], signed: bool) -> i128 {
    let mut v: u128 = 0;
    for b in bytes {
        v = (v << 8) | u128::from(*b);
    }
    let bits = bytes.len() * 8;
    if signed && bits < 128 && (v >> (bits - 1)) & 1 == 1 {
        (v as i128) - (1i128 << bits)
    } else {
        v as i128
    }
}

fn int_literal(bytes: &[u8], signed: bool) -> String {
    be_value(bytes, signed).to_string()
}

pub fn float_literal(bytes: &[u8]) -> String {
    if bytes.len() == 4 {
        let v = f32::from_be_bytes(bytes.try_into().unwrap());
        super::render::f32_text(v)
    } else {
        let v = f64::from_be_bytes(bytes.try_into().unwrap());
        super::render::f64_text(v)
    }
}

/// Which functions only panic, and with what code.
pub fn panic_kinds(module: &Module) -> HashMap<u32, PanicKind> {
    let mut kinds: HashMap<u32, PanicKind> = HashMap::new();
    for (i, import) in module.imports.iter().enumerate() {
        if import.module == "fprime_v1" && import.name == "panic" {
            kinds.insert(i as u32, PanicKind::Param);
        }
    }

    let base = module.imports.len() as u32;
    loop {
        let mut changed = false;
        for (i, function) in module.functions.iter().enumerate() {
            let index = base + i as u32;
            if kinds.contains_key(&index) {
                continue;
            }
            let ops: Vec<&Op> = function
                .body
                .iter()
                .map(|instr| match instr {
                    Instr::Op(op) => Some(op),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
                .unwrap_or_default();
            let ops: Vec<&Op> = ops
                .into_iter()
                .filter(|op| !matches!(op, Op::Unreachable | Op::Nop))
                .collect();
            let kind = match ops.as_slice() {
                [Op::LocalGet(0), Op::Call(g, _)] if !function.ty.params.is_empty() => {
                    match kinds.get(g) {
                        Some(PanicKind::Param) => Some(PanicKind::Param),
                        Some(PanicKind::Const(c)) => Some(PanicKind::Const(*c)),
                        None => None,
                    }
                }
                [Op::I32Const(c), Op::Call(g, _)] => match kinds.get(g) {
                    Some(PanicKind::Param) => Some(PanicKind::Const(*c)),
                    Some(PanicKind::Const(k)) => Some(PanicKind::Const(*k)),
                    None => None,
                },
                [Op::Call(g, _)] | [Op::LocalGet(_), Op::Call(g, _)] => match kinds.get(g) {
                    Some(PanicKind::Const(k)) => Some(PanicKind::Const(*k)),
                    _ => None,
                },
                _ => None,
            };
            if let Some(kind) = kind {
                kinds.insert(index, kind);
                changed = true;
            }
        }
        if !changed {
            return kinds;
        }
    }
}

/// Functions that never return and only end in a panic. A function containing a loop is
/// left out: it may be a sequence's own `-> !` main loop rather than a panic.
pub fn rust_panics(module: &Module) -> HashSet<u32> {
    let base = module.imports.len() as u32;
    let mut panics: HashSet<u32> = module
        .imports
        .iter()
        .enumerate()
        .filter(|(_, i)| i.module == "fprime_v1" && i.name == "panic")
        .map(|(i, _)| i as u32)
        .collect();
    loop {
        let mut changed = false;
        for (i, function) in module.functions.iter().enumerate() {
            let index = base + i as u32;
            if panics.contains(&index) || has_loop(&function.body) {
                continue;
            }
            let mut walk = Diverge {
                panics: &panics,
                labels: Vec::new(),
                returns: false,
            };
            let falls_through = walk.seq(&function.body);
            if !falls_through && !walk.returns {
                panics.insert(index);
                changed = true;
            }
        }
        if !changed {
            return panics;
        }
    }
}

fn has_loop(body: &[Instr]) -> bool {
    body.iter().any(|i| match i {
        Instr::Loop(..) => true,
        Instr::Block(_, b) => has_loop(b),
        Instr::If(_, a, b) => has_loop(a) || has_loop(b),
        Instr::Op(_) => false,
    })
}

/// Whether control can leave a function normally.
struct Diverge<'a> {
    panics: &'a HashSet<u32>,
    /// For each open block: whether a branch reaches its end.
    labels: Vec<bool>,
    returns: bool,
}

impl Diverge<'_> {
    fn reach(&mut self, depth: u32) {
        let n = self.labels.len();
        match n.checked_sub(1 + depth as usize) {
            Some(i) => self.labels[i] = true,
            // The function's own label: a branch to it returns.
            None => self.returns = true,
        }
    }

    /// Whether the end of `seq` is reachable.
    fn seq(&mut self, seq: &[Instr]) -> bool {
        for instr in seq {
            let live = match instr {
                Instr::Op(Op::Unreachable | Op::Return) => {
                    if matches!(instr, Instr::Op(Op::Return)) {
                        self.returns = true;
                    }
                    false
                }
                Instr::Op(Op::Call(f, _)) => !self.panics.contains(f),
                Instr::Op(Op::Br(d)) => {
                    self.reach(*d);
                    false
                }
                Instr::Op(Op::BrIf(d)) => {
                    self.reach(*d);
                    true
                }
                Instr::Op(Op::BrTable(targets, default)) => {
                    for d in targets.iter().chain(std::iter::once(default)) {
                        self.reach(*d);
                    }
                    false
                }
                Instr::Op(_) => true,
                Instr::Block(_, body) => {
                    self.labels.push(false);
                    let end = self.seq(body);
                    let reached = self.labels.pop().unwrap_or(false);
                    end || reached
                }
                Instr::If(_, a, b) => {
                    self.labels.push(false);
                    let then_end = self.seq(a);
                    let else_end = self.seq(b);
                    let reached = self.labels.pop().unwrap_or(false);
                    then_end || else_end || reached
                }
                Instr::Loop(..) => true,
            };
            if !live {
                return false;
            }
        }
        true
    }
}

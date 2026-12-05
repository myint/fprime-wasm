//! A sequence module, read into the shape the decompiler walks: functions as trees of
//! structured instructions, plus the initial linear-memory image.
//!
//! Wasm control flow is already structured — `block`, `loop` and `if` nest, and a branch
//! names an enclosing construct — so the stack of `end`s is folded into a tree here and
//! nothing downstream has to track it.

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use wasmparser::{
    BlockType, CompositeInnerType, ConstExpr, DataKind, ExternalKind, Operator, Parser, Payload,
    TypeRef, ValType,
};

/// The four value types of WebAssembly 1.0, which is all `spacewasm` runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ty {
    I32,
    I64,
    F32,
    F64,
}

impl Ty {
    pub fn bytes(self) -> u32 {
        match self {
            Ty::I32 | Ty::F32 => 4,
            Ty::I64 | Ty::F64 => 8,
        }
    }

    pub fn is_int(self) -> bool {
        matches!(self, Ty::I32 | Ty::I64)
    }

    /// The Rust spelling of the type a fallback variable holds.
    pub fn rust(self) -> &'static str {
        match self {
            Ty::I32 => "i32",
            Ty::I64 => "i64",
            Ty::F32 => "f32",
            Ty::F64 => "f64",
        }
    }
}

fn ty(value: ValType) -> Result<Ty> {
    Ok(match value {
        ValType::I32 => Ty::I32,
        ValType::I64 => Ty::I64,
        ValType::F32 => Ty::F32,
        ValType::F64 => Ty::F64,
        other => bail!("{other:?} values are outside WebAssembly 1.0"),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuncType {
    pub params: Vec<Ty>,
    pub results: Vec<Ty>,
}

/// Binary operators, shared between widths: the operand type says which instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    DivS,
    DivU,
    RemS,
    RemU,
    And,
    Or,
    Xor,
    Shl,
    ShrS,
    ShrU,
    Rotl,
    Rotr,
    Eq,
    Ne,
    LtS,
    LtU,
    GtS,
    GtU,
    LeS,
    LeU,
    GeS,
    GeU,
    // Floating point. `Div`, `Lt` and friends have no signedness there.
    FDiv,
    FMin,
    FMax,
    FCopysign,
    FLt,
    FGt,
    FLe,
    FGe,
}

impl BinOp {
    pub fn is_compare(self) -> bool {
        use BinOp::*;
        matches!(
            self,
            Eq | Ne | LtS | LtU | GtS | GtU | LeS | LeU | GeS | GeU | FLt | FGt | FLe | FGe
        )
    }
}

/// Unary operators and conversions. `Convert` carries the source type in the
/// instruction's operand type and the destination in its own field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnOp {
    Eqz,
    Clz,
    Ctz,
    Popcnt,
    /// Sign-extend the low `n` bits in place (`i32.extend8_s` and friends).
    ExtendS(u8),
    Neg,
    Abs,
    Sqrt,
    Ceil,
    Floor,
    Trunc,
    Nearest,
    Wrap,
    ExtendI32S,
    ExtendI32U,
    /// Float to integer, `signed`, to `Ty`.
    TruncF(bool, Ty),
    /// Integer to float, `signed`, to `Ty`.
    ConvertI(bool, Ty),
    Demote,
    Promote,
    /// Same bits, the other type.
    Reinterpret,
}

/// A load: its width in bytes, whether it sign-extends, and what it produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LoadKind {
    pub ty: Ty,
    pub bytes: u32,
    pub signed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Unreachable,
    Nop,
    Br(u32),
    BrIf(u32),
    BrTable(Vec<u32>, u32),
    Return,
    /// The function called, and where the `call` is: its byte offset into the code
    /// section's contents, which is how a symbol file counts.
    Call(u32, u32),
    CallIndirect(u32),
    Drop,
    Select,
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),
    Load(LoadKind, u32),
    /// The value type stored, its width in bytes, and the static offset.
    Store(Ty, u32, u32),
    MemorySize,
    MemoryGrow,
    I32Const(i32),
    I64Const(i64),
    F32Const(u32),
    F64Const(u64),
    Un(Ty, UnOp),
    Bin(Ty, BinOp),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Instr {
    Block(FuncType, Vec<Instr>),
    Loop(FuncType, Vec<Instr>),
    If(FuncType, Vec<Instr>, Vec<Instr>),
    Op(Op),
}

#[derive(Debug, Clone)]
pub struct Function {
    pub ty: FuncType,
    /// Where its instructions lie, as byte offsets into the code section's contents.
    pub code: std::ops::Range<u32>,
    /// Declared locals, after the parameters.
    pub locals: Vec<Ty>,
    pub body: Vec<Instr>,
}

#[derive(Debug, Clone)]
pub struct Import {
    pub module: String,
    pub name: String,
    pub ty: FuncType,
}

#[derive(Debug, Clone)]
pub struct Global {
    pub ty: Ty,
    pub mutable: bool,
    /// The constant it starts with, as raw bits.
    pub init: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct Module {
    /// Function imports, which take the lowest function indices.
    pub imports: Vec<Import>,
    pub functions: Vec<Function>,
    pub globals: Vec<Global>,
    pub exports: BTreeMap<String, u32>,
    /// Active data segments laid onto linear memory: address to byte.
    pub data: BTreeMap<u32, u8>,
    /// Declared linear memory in bytes.
    pub memory_bytes: u64,
    /// Function table, for `call_indirect`.
    pub table: Vec<Option<u32>>,
    /// The type section, which `call_indirect` names its signature by.
    pub types: Vec<FuncType>,
}

/// What a function index refers to.
pub enum Callee<'a> {
    Import(&'a Import),
    Defined(&'a Function),
}

impl Module {
    pub fn callee(&self, index: u32) -> Option<Callee<'_>> {
        let imports = self.imports.len() as u32;
        if index < imports {
            self.imports.get(index as usize).map(Callee::Import)
        } else {
            let defined = index - imports;
            self.functions.get(defined as usize).map(Callee::Defined)
        }
    }

    pub fn function(&self, index: u32) -> Option<&Function> {
        match self.callee(index)? {
            Callee::Defined(f) => Some(f),
            Callee::Import(_) => None,
        }
    }

    pub fn func_type(&self, index: u32) -> Option<&FuncType> {
        match self.callee(index)? {
            Callee::Defined(f) => Some(&f.ty),
            Callee::Import(i) => Some(&i.ty),
        }
    }

    /// The `fprime_v1` import a function index names, if it is one.
    pub fn host_import(&self, index: u32) -> Option<&str> {
        match self.callee(index)? {
            Callee::Import(import) if import.module == "fprime_v1" => Some(&import.name),
            _ => None,
        }
    }

    /// The stack pointer: the first mutable `i32` global, which is where `rust-lld`
    /// always puts `__stack_pointer`.
    pub fn stack_pointer(&self) -> Option<u32> {
        self.globals
            .iter()
            .position(|g| g.mutable && g.ty == Ty::I32)
            .map(|i| i as u32)
    }
}

fn const_value(expr: &ConstExpr<'_>) -> Option<i64> {
    let mut reader = expr.get_operators_reader();
    match reader.read().ok()? {
        Operator::I32Const { value } => Some(i64::from(value)),
        Operator::I64Const { value } => Some(value),
        Operator::F32Const { value } => Some(i64::from(value.bits())),
        Operator::F64Const { value } => Some(value.bits() as i64),
        _ => None,
    }
}

pub fn read(bytes: &[u8]) -> Result<Module> {
    if bytes.len() < 8 || &bytes[..4] != b"\0asm" {
        bail!("not a Wasm module: it does not start with the \\0asm header");
    }

    // Everything below assumes a valid module: every local, label and function index in
    // range, every operand on the stack. Sign extension is the one post-1.0 feature the
    // reader also understands.
    let features = wasmparser::WasmFeatures::WASM1
        | wasmparser::WasmFeatures::SIGN_EXTENSION
        | wasmparser::WasmFeatures::CUSTOM_PAGE_SIZES;
    wasmparser::Validator::new_with_features(features)
        .validate_all(bytes)
        .context(
            "not a valid WebAssembly 1.0 module (mutable globals, sign extension and custom \
             page sizes allowed)",
        )?;

    let mut module = Module::default();
    let mut types: Vec<FuncType> = Vec::new();
    let mut declared: Vec<u32> = Vec::new();
    let mut bodies = 0usize;
    let mut code_start = 0u64;

    for payload in Parser::new(0).parse_all(bytes) {
        match payload.context("not a readable Wasm module")? {
            Payload::TypeSection(reader) => {
                for group in reader {
                    for sub in group?.into_types() {
                        let CompositeInnerType::Func(func) = &sub.composite_type.inner else {
                            bail!("non-function types are outside WebAssembly 1.0");
                        };
                        types.push(FuncType {
                            params: func
                                .params()
                                .iter()
                                .map(|v| ty(*v))
                                .collect::<Result<_>>()?,
                            results: func
                                .results()
                                .iter()
                                .map(|v| ty(*v))
                                .collect::<Result<_>>()?,
                        });
                    }
                }
            }
            Payload::ImportSection(reader) => {
                for group in reader {
                    for entry in group? {
                        let (_, import) = entry?;
                        match import.ty {
                            TypeRef::Func(index) | TypeRef::FuncExact(index) => {
                                module.imports.push(Import {
                                    module: import.module.to_owned(),
                                    name: import.name.to_owned(),
                                    ty: types
                                        .get(index as usize)
                                        .cloned()
                                        .context("import names a missing type")?,
                                });
                            }
                            _ => bail!(
                                "imports {}.{}, which is not a function; a sequence only \
                                 imports `fprime_v1` functions",
                                import.module,
                                import.name
                            ),
                        }
                    }
                }
            }
            Payload::FunctionSection(reader) => {
                for index in reader {
                    declared.push(index?);
                }
            }
            Payload::TableSection(reader) => {
                for table in reader {
                    let table = table?;
                    module.table = vec![None; table.ty.initial as usize];
                }
            }
            Payload::MemorySection(reader) => {
                for memory in reader {
                    let memory = memory?;
                    let page = memory.page_size_log2.map_or(65536u64, |log2| 1 << log2);
                    module.memory_bytes = memory.initial.saturating_mul(page);
                }
            }
            Payload::GlobalSection(reader) => {
                for global in reader {
                    let global = global?;
                    module.globals.push(Global {
                        ty: ty(global.ty.content_type)?,
                        mutable: global.ty.mutable,
                        init: const_value(&global.init_expr),
                    });
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export?;
                    if export.kind == ExternalKind::Func {
                        module.exports.insert(export.name.to_owned(), export.index);
                    }
                }
            }
            Payload::ElementSection(reader) => {
                for element in reader {
                    let element = element?;
                    let wasmparser::ElementKind::Active { offset_expr, .. } = element.kind else {
                        continue;
                    };
                    let Some(base) = const_value(&offset_expr) else {
                        continue;
                    };
                    if let wasmparser::ElementItems::Functions(functions) = element.items {
                        for (i, function) in functions.into_iter().enumerate() {
                            let slot = base as usize + i;
                            if module.table.len() <= slot {
                                module.table.resize(slot + 1, None);
                            }
                            module.table[slot] = Some(function?);
                        }
                    }
                }
            }
            Payload::DataSection(reader) => {
                for data in reader {
                    let data = data?;
                    if let DataKind::Active { offset_expr, .. } = data.kind {
                        let base = const_value(&offset_expr)
                            .context("a data segment's offset is not a constant")?
                            as u32;
                        for (i, byte) in data.data.iter().enumerate() {
                            // Past 4 GiB the module does not instantiate.
                            let address = u32::try_from(i)
                                .ok()
                                .and_then(|i| base.checked_add(i))
                                .context("a data segment runs past the end of memory")?;
                            module.data.insert(address, *byte);
                        }
                    }
                }
            }
            Payload::CodeSectionStart { range, .. } => code_start = range.start,
            Payload::CodeSectionEntry(body) => {
                let at = |offset: u64| (offset - code_start) as u32;
                let code = at(body.range().start)..at(body.range().end);
                let ty = declared
                    .get(bodies)
                    .and_then(|t| types.get(*t as usize))
                    .cloned()
                    .context("a function body has no declared type")?;
                bodies += 1;

                let mut locals = Vec::new();
                for local in body.get_locals_reader()? {
                    let (count, value) = local?;
                    let value = ty_of(value)?;
                    locals.extend(std::iter::repeat_n(value, count as usize));
                }

                let mut reader = body.get_operators_reader()?;
                let mut ops = Vec::new();
                while !reader.eof() {
                    let (op, offset) = reader.read_with_offset()?;
                    ops.push((op, at(offset)));
                }
                let body = structure(&ops, &types)?;
                // From its first instruction: the locals before it have no line.
                let start = ops.first().map_or(code.start, |(_, at)| *at);
                module.functions.push(Function {
                    ty,
                    code: start..code.end,
                    locals,
                    body,
                });
            }
            _ => {}
        }
    }

    module.types = types;
    Ok(module)
}

fn ty_of(value: ValType) -> Result<Ty> {
    ty(value)
}

fn block_type(block: BlockType, types: &[FuncType]) -> Result<FuncType> {
    Ok(match block {
        BlockType::Empty => FuncType {
            params: vec![],
            results: vec![],
        },
        BlockType::Type(value) => FuncType {
            params: vec![],
            results: vec![ty(value)?],
        },
        BlockType::FuncType(index) => types
            .get(index as usize)
            .cloned()
            .context("a block names a missing type")?,
    })
}

/// Fold the flat operator list into nested [`Instr`]s.
fn structure(ops: &[(Operator<'_>, u32)], types: &[FuncType]) -> Result<Vec<Instr>> {
    enum Open {
        Block(FuncType),
        Loop(FuncType),
        If(FuncType, Option<Vec<Instr>>),
    }

    let mut stack: Vec<(Open, Vec<Instr>)> = Vec::new();
    let mut current: Vec<Instr> = Vec::new();

    for (op, offset) in ops {
        match op {
            Operator::Call { function_index } => {
                current.push(Instr::Op(Op::Call(*function_index, *offset)))
            }
            Operator::Block { blockty } => {
                stack.push((Open::Block(block_type(*blockty, types)?), current));
                current = Vec::new();
            }
            Operator::Loop { blockty } => {
                stack.push((Open::Loop(block_type(*blockty, types)?), current));
                current = Vec::new();
            }
            Operator::If { blockty } => {
                stack.push((Open::If(block_type(*blockty, types)?, None), current));
                current = Vec::new();
            }
            Operator::Else => {
                let Some((Open::If(_, then @ None), _)) = stack.last_mut() else {
                    bail!("`else` outside an `if`");
                };
                *then = Some(std::mem::take(&mut current));
            }
            Operator::End => {
                let Some((open, parent)) = stack.pop() else {
                    // The function body's own `end`.
                    continue;
                };
                let body = std::mem::replace(&mut current, parent);
                current.push(match open {
                    Open::Block(t) => Instr::Block(t, body),
                    Open::Loop(t) => Instr::Loop(t, body),
                    Open::If(t, None) => Instr::If(t, body, Vec::new()),
                    Open::If(t, Some(then)) => Instr::If(t, then, body),
                });
            }
            other => current.push(Instr::Op(op_of(other)?)),
        }
    }

    if !stack.is_empty() {
        bail!("a function body ends inside a block");
    }
    Ok(current)
}

fn load(ty: Ty, bytes: u32, signed: bool, offset: u64) -> Op {
    Op::Load(LoadKind { ty, bytes, signed }, offset as u32)
}

fn op_of(op: &Operator<'_>) -> Result<Op> {
    use BinOp as B;
    use Ty::*;
    use UnOp as U;

    Ok(match op {
        Operator::Unreachable => Op::Unreachable,
        Operator::Nop => Op::Nop,
        Operator::Br { relative_depth } => Op::Br(*relative_depth),
        Operator::BrIf { relative_depth } => Op::BrIf(*relative_depth),
        Operator::BrTable { targets } => {
            let labels = targets.targets().collect::<Result<Vec<_>, _>>()?;
            Op::BrTable(labels, targets.default())
        }
        Operator::Return => Op::Return,
        Operator::Call { .. } => unreachable!("`structure` reads calls itself"),
        Operator::CallIndirect { type_index, .. } => Op::CallIndirect(*type_index),
        Operator::Drop => Op::Drop,
        Operator::Select | Operator::TypedSelect { .. } => Op::Select,
        Operator::LocalGet { local_index } => Op::LocalGet(*local_index),
        Operator::LocalSet { local_index } => Op::LocalSet(*local_index),
        Operator::LocalTee { local_index } => Op::LocalTee(*local_index),
        Operator::GlobalGet { global_index } => Op::GlobalGet(*global_index),
        Operator::GlobalSet { global_index } => Op::GlobalSet(*global_index),

        Operator::I32Load { memarg } => load(I32, 4, false, memarg.offset),
        Operator::I64Load { memarg } => load(I64, 8, false, memarg.offset),
        Operator::F32Load { memarg } => load(F32, 4, false, memarg.offset),
        Operator::F64Load { memarg } => load(F64, 8, false, memarg.offset),
        Operator::I32Load8S { memarg } => load(I32, 1, true, memarg.offset),
        Operator::I32Load8U { memarg } => load(I32, 1, false, memarg.offset),
        Operator::I32Load16S { memarg } => load(I32, 2, true, memarg.offset),
        Operator::I32Load16U { memarg } => load(I32, 2, false, memarg.offset),
        Operator::I64Load8S { memarg } => load(I64, 1, true, memarg.offset),
        Operator::I64Load8U { memarg } => load(I64, 1, false, memarg.offset),
        Operator::I64Load16S { memarg } => load(I64, 2, true, memarg.offset),
        Operator::I64Load16U { memarg } => load(I64, 2, false, memarg.offset),
        Operator::I64Load32S { memarg } => load(I64, 4, true, memarg.offset),
        Operator::I64Load32U { memarg } => load(I64, 4, false, memarg.offset),

        Operator::I32Store { memarg } => Op::Store(I32, 4, memarg.offset as u32),
        Operator::I64Store { memarg } => Op::Store(I64, 8, memarg.offset as u32),
        Operator::F32Store { memarg } => Op::Store(F32, 4, memarg.offset as u32),
        Operator::F64Store { memarg } => Op::Store(F64, 8, memarg.offset as u32),
        Operator::I32Store8 { memarg } => Op::Store(I32, 1, memarg.offset as u32),
        Operator::I32Store16 { memarg } => Op::Store(I32, 2, memarg.offset as u32),
        Operator::I64Store8 { memarg } => Op::Store(I64, 1, memarg.offset as u32),
        Operator::I64Store16 { memarg } => Op::Store(I64, 2, memarg.offset as u32),
        Operator::I64Store32 { memarg } => Op::Store(I64, 4, memarg.offset as u32),

        Operator::MemorySize { .. } => Op::MemorySize,
        Operator::MemoryGrow { .. } => Op::MemoryGrow,

        Operator::I32Const { value } => Op::I32Const(*value),
        Operator::I64Const { value } => Op::I64Const(*value),
        Operator::F32Const { value } => Op::F32Const(value.bits()),
        Operator::F64Const { value } => Op::F64Const(value.bits()),

        Operator::I32Eqz => Op::Un(I32, U::Eqz),
        Operator::I64Eqz => Op::Un(I64, U::Eqz),
        Operator::I32Clz => Op::Un(I32, U::Clz),
        Operator::I32Ctz => Op::Un(I32, U::Ctz),
        Operator::I32Popcnt => Op::Un(I32, U::Popcnt),
        Operator::I64Clz => Op::Un(I64, U::Clz),
        Operator::I64Ctz => Op::Un(I64, U::Ctz),
        Operator::I64Popcnt => Op::Un(I64, U::Popcnt),
        Operator::I32Extend8S => Op::Un(I32, U::ExtendS(8)),
        Operator::I32Extend16S => Op::Un(I32, U::ExtendS(16)),
        Operator::I64Extend8S => Op::Un(I64, U::ExtendS(8)),
        Operator::I64Extend16S => Op::Un(I64, U::ExtendS(16)),
        Operator::I64Extend32S => Op::Un(I64, U::ExtendS(32)),

        Operator::F32Neg => Op::Un(F32, U::Neg),
        Operator::F32Abs => Op::Un(F32, U::Abs),
        Operator::F32Sqrt => Op::Un(F32, U::Sqrt),
        Operator::F32Ceil => Op::Un(F32, U::Ceil),
        Operator::F32Floor => Op::Un(F32, U::Floor),
        Operator::F32Trunc => Op::Un(F32, U::Trunc),
        Operator::F32Nearest => Op::Un(F32, U::Nearest),
        Operator::F64Neg => Op::Un(F64, U::Neg),
        Operator::F64Abs => Op::Un(F64, U::Abs),
        Operator::F64Sqrt => Op::Un(F64, U::Sqrt),
        Operator::F64Ceil => Op::Un(F64, U::Ceil),
        Operator::F64Floor => Op::Un(F64, U::Floor),
        Operator::F64Trunc => Op::Un(F64, U::Trunc),
        Operator::F64Nearest => Op::Un(F64, U::Nearest),

        Operator::I32WrapI64 => Op::Un(I64, U::Wrap),
        Operator::I64ExtendI32S => Op::Un(I32, U::ExtendI32S),
        Operator::I64ExtendI32U => Op::Un(I32, U::ExtendI32U),
        Operator::I32TruncF32S => Op::Un(F32, U::TruncF(true, I32)),
        Operator::I32TruncF32U => Op::Un(F32, U::TruncF(false, I32)),
        Operator::I32TruncF64S => Op::Un(F64, U::TruncF(true, I32)),
        Operator::I32TruncF64U => Op::Un(F64, U::TruncF(false, I32)),
        Operator::I64TruncF32S => Op::Un(F32, U::TruncF(true, I64)),
        Operator::I64TruncF32U => Op::Un(F32, U::TruncF(false, I64)),
        Operator::I64TruncF64S => Op::Un(F64, U::TruncF(true, I64)),
        Operator::I64TruncF64U => Op::Un(F64, U::TruncF(false, I64)),
        Operator::F32ConvertI32S => Op::Un(I32, U::ConvertI(true, F32)),
        Operator::F32ConvertI32U => Op::Un(I32, U::ConvertI(false, F32)),
        Operator::F32ConvertI64S => Op::Un(I64, U::ConvertI(true, F32)),
        Operator::F32ConvertI64U => Op::Un(I64, U::ConvertI(false, F32)),
        Operator::F64ConvertI32S => Op::Un(I32, U::ConvertI(true, F64)),
        Operator::F64ConvertI32U => Op::Un(I32, U::ConvertI(false, F64)),
        Operator::F64ConvertI64S => Op::Un(I64, U::ConvertI(true, F64)),
        Operator::F64ConvertI64U => Op::Un(I64, U::ConvertI(false, F64)),
        Operator::F32DemoteF64 => Op::Un(F64, U::Demote),
        Operator::F64PromoteF32 => Op::Un(F32, U::Promote),
        Operator::I32ReinterpretF32 => Op::Un(F32, U::Reinterpret),
        Operator::I64ReinterpretF64 => Op::Un(F64, U::Reinterpret),
        Operator::F32ReinterpretI32 => Op::Un(I32, U::Reinterpret),
        Operator::F64ReinterpretI64 => Op::Un(I64, U::Reinterpret),

        Operator::I32Add => Op::Bin(I32, B::Add),
        Operator::I32Sub => Op::Bin(I32, B::Sub),
        Operator::I32Mul => Op::Bin(I32, B::Mul),
        Operator::I32DivS => Op::Bin(I32, B::DivS),
        Operator::I32DivU => Op::Bin(I32, B::DivU),
        Operator::I32RemS => Op::Bin(I32, B::RemS),
        Operator::I32RemU => Op::Bin(I32, B::RemU),
        Operator::I32And => Op::Bin(I32, B::And),
        Operator::I32Or => Op::Bin(I32, B::Or),
        Operator::I32Xor => Op::Bin(I32, B::Xor),
        Operator::I32Shl => Op::Bin(I32, B::Shl),
        Operator::I32ShrS => Op::Bin(I32, B::ShrS),
        Operator::I32ShrU => Op::Bin(I32, B::ShrU),
        Operator::I32Rotl => Op::Bin(I32, B::Rotl),
        Operator::I32Rotr => Op::Bin(I32, B::Rotr),
        Operator::I32Eq => Op::Bin(I32, B::Eq),
        Operator::I32Ne => Op::Bin(I32, B::Ne),
        Operator::I32LtS => Op::Bin(I32, B::LtS),
        Operator::I32LtU => Op::Bin(I32, B::LtU),
        Operator::I32GtS => Op::Bin(I32, B::GtS),
        Operator::I32GtU => Op::Bin(I32, B::GtU),
        Operator::I32LeS => Op::Bin(I32, B::LeS),
        Operator::I32LeU => Op::Bin(I32, B::LeU),
        Operator::I32GeS => Op::Bin(I32, B::GeS),
        Operator::I32GeU => Op::Bin(I32, B::GeU),

        Operator::I64Add => Op::Bin(I64, B::Add),
        Operator::I64Sub => Op::Bin(I64, B::Sub),
        Operator::I64Mul => Op::Bin(I64, B::Mul),
        Operator::I64DivS => Op::Bin(I64, B::DivS),
        Operator::I64DivU => Op::Bin(I64, B::DivU),
        Operator::I64RemS => Op::Bin(I64, B::RemS),
        Operator::I64RemU => Op::Bin(I64, B::RemU),
        Operator::I64And => Op::Bin(I64, B::And),
        Operator::I64Or => Op::Bin(I64, B::Or),
        Operator::I64Xor => Op::Bin(I64, B::Xor),
        Operator::I64Shl => Op::Bin(I64, B::Shl),
        Operator::I64ShrS => Op::Bin(I64, B::ShrS),
        Operator::I64ShrU => Op::Bin(I64, B::ShrU),
        Operator::I64Rotl => Op::Bin(I64, B::Rotl),
        Operator::I64Rotr => Op::Bin(I64, B::Rotr),
        Operator::I64Eq => Op::Bin(I64, B::Eq),
        Operator::I64Ne => Op::Bin(I64, B::Ne),
        Operator::I64LtS => Op::Bin(I64, B::LtS),
        Operator::I64LtU => Op::Bin(I64, B::LtU),
        Operator::I64GtS => Op::Bin(I64, B::GtS),
        Operator::I64GtU => Op::Bin(I64, B::GtU),
        Operator::I64LeS => Op::Bin(I64, B::LeS),
        Operator::I64LeU => Op::Bin(I64, B::LeU),
        Operator::I64GeS => Op::Bin(I64, B::GeS),
        Operator::I64GeU => Op::Bin(I64, B::GeU),

        Operator::F32Add => Op::Bin(F32, B::Add),
        Operator::F32Sub => Op::Bin(F32, B::Sub),
        Operator::F32Mul => Op::Bin(F32, B::Mul),
        Operator::F32Div => Op::Bin(F32, B::FDiv),
        Operator::F32Min => Op::Bin(F32, B::FMin),
        Operator::F32Max => Op::Bin(F32, B::FMax),
        Operator::F32Copysign => Op::Bin(F32, B::FCopysign),
        Operator::F32Eq => Op::Bin(F32, B::Eq),
        Operator::F32Ne => Op::Bin(F32, B::Ne),
        Operator::F32Lt => Op::Bin(F32, B::FLt),
        Operator::F32Gt => Op::Bin(F32, B::FGt),
        Operator::F32Le => Op::Bin(F32, B::FLe),
        Operator::F32Ge => Op::Bin(F32, B::FGe),
        Operator::F64Add => Op::Bin(F64, B::Add),
        Operator::F64Sub => Op::Bin(F64, B::Sub),
        Operator::F64Mul => Op::Bin(F64, B::Mul),
        Operator::F64Div => Op::Bin(F64, B::FDiv),
        Operator::F64Min => Op::Bin(F64, B::FMin),
        Operator::F64Max => Op::Bin(F64, B::FMax),
        Operator::F64Copysign => Op::Bin(F64, B::FCopysign),
        Operator::F64Eq => Op::Bin(F64, B::Eq),
        Operator::F64Ne => Op::Bin(F64, B::Ne),
        Operator::F64Lt => Op::Bin(F64, B::FLt),
        Operator::F64Gt => Op::Bin(F64, B::FGt),
        Operator::F64Le => Op::Bin(F64, B::FLe),
        Operator::F64Ge => Op::Bin(F64, B::FGe),

        other => bail!(
            "{other:?} is outside the WebAssembly 1.0 + mutable-globals set a sequence \
             compiles to"
        ),
    })
}

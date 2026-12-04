//! Symbolic values: what the decompiler knows about a Wasm value at a point in the program.
//!
//! Every constructor here folds what it can, so a value is always in a simplest-known
//! form. The folding that matters most is byte-swap recognition: F´ serialises big-endian
//! and Wasm is little-endian, so every value read from or written to a host buffer passes
//! through an idiom LLVM spells half a dozen ways (`rotr`/`xor`/`and`, `shl`/`shr_u`/`or`,
//! …). Rather than match those spellings, [`view`] tracks which source byte ends up in
//! each result byte, and a value whose bytes are a reversed copy of one source becomes
//! [`Sym::Bswap`] — whatever instructions computed it.

use super::module::{BinOp, Ty, UnOp};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub type S = Rc<Sym>;

/// Identifies a decompiler variable: a temporary, a merge of values (`phi`), or a parameter.
pub type VarId = usize;
/// Identifies a host call, in program order.
pub type CallId = usize;
/// Identifies a buffer a host call wrote.
pub type BufId = usize;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Sym {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
    Var(VarId, Ty),
    Un(Ty, UnOp, S),
    Bin(Ty, BinOp, S, S),
    Select(S, S, S),
    /// The stack pointer of decompiled frame `.0`, plus `.1`: an address in that frame.
    Sp(u32, i32),
    /// The status a host call returned.
    Status(CallId),
    /// `len` bytes a host call wrote into buffer `buf` at `off`, read as a little-endian
    /// integer (as a Wasm load of them would).
    Raw(BufId, u32, u32),
    /// The same bytes read big-endian: the value as the wire carried it.
    Value(BufId, u32, u32),
    /// The low `.1` bytes of `.2`, reversed, zero-extended to `.0`.
    Bswap(Ty, u32, S),
    /// A mutable global that is not the stack pointer, read where its value is unknown.
    Global(u32, Ty),
}

impl Sym {
    pub fn ty(&self) -> Ty {
        match self {
            Sym::I32(_) | Sym::Sp(..) | Sym::Status(_) => Ty::I32,
            Sym::I64(_) => Ty::I64,
            Sym::F32(_) => Ty::F32,
            Sym::F64(_) => Ty::F64,
            Sym::Var(_, t) | Sym::Global(_, t) | Sym::Bswap(t, ..) => *t,
            Sym::Un(t, op, ..) => un_result(*t, *op),
            Sym::Bin(t, op, ..) => {
                if op.is_compare() {
                    Ty::I32
                } else {
                    *t
                }
            }
            Sym::Select(_, a, _) => a.ty(),
            Sym::Raw(_, _, len) | Sym::Value(_, _, len) => {
                if *len <= 4 {
                    Ty::I32
                } else {
                    Ty::I64
                }
            }
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Sym::I32(v) => Some(i64::from(*v)),
            Sym::I64(v) => Some(*v),
            _ => None,
        }
    }

    pub fn is_const(&self) -> bool {
        matches!(self, Sym::I32(_) | Sym::I64(_) | Sym::F32(_) | Sym::F64(_))
    }

    /// Raw bits of a constant, as the little-endian bytes a store of it would write.
    pub fn const_bytes(&self) -> Option<[u8; 8]> {
        Some(match self {
            Sym::I32(v) => (i64::from(*v as u32)).to_le_bytes(),
            Sym::I64(v) => v.to_le_bytes(),
            Sym::F32(v) => u64::from(*v).to_le_bytes(),
            Sym::F64(v) => v.to_le_bytes(),
            _ => return None,
        })
    }

    /// The operands of this node, in order.
    fn operands(&self) -> impl Iterator<Item = &S> {
        let list = match self {
            Sym::Un(_, _, a) | Sym::Bswap(_, _, a) => [Some(a), None, None],
            Sym::Bin(_, _, a, b) => [Some(a), Some(b), None],
            Sym::Select(c, a, b) => [Some(c), Some(a), Some(b)],
            _ => [None, None, None],
        };
        list.into_iter().flatten()
    }

    /// Call `f` on this value and everything in it, in pre-order. A value shared at several
    /// places in it (`x * x`) may be visited more than once, but past the first
    /// [`PLAIN_WALK`] nodes each is visited at most once more, so the walk is linear in
    /// the DAG rather than in the tree it spells. `f` must not care how often it sees a
    /// node; for how often each one occurs, see [`Sym::walk_counted`].
    pub fn walk(&self, f: &mut dyn FnMut(&Sym)) {
        fn go(s: &Sym, f: &mut dyn FnMut(&Sym), left: &mut usize, seen: &mut PtrSet) {
            f(s);
            *left = left.saturating_sub(1);
            // Only a node with more than one owner can be reached twice. Small values are
            // walked as trees: tracking what was seen costs more than seeing again.
            let mut visit = |a: &S, left: &mut usize| {
                if *left > 0 || Rc::strong_count(a) == 1 || seen.insert(Rc::as_ptr(a)) {
                    go(a, f, left, seen);
                }
            };
            match s {
                Sym::Un(_, _, a) | Sym::Bswap(_, _, a) => visit(a, left),
                Sym::Bin(_, _, a, b) => {
                    visit(a, left);
                    visit(b, left);
                }
                Sym::Select(c, a, b) => {
                    visit(c, left);
                    visit(a, left);
                    visit(b, left);
                }
                _ => {}
            }
        }
        let mut left = PLAIN_WALK;
        go(self, f, &mut left, &mut PtrSet::default());
    }

    /// Call `f` on the distinct nodes of this value, with how many times each occurs in
    /// the tree the value spells (saturating; a node may be reported in several calls whose
    /// counts add up to that), in time linear in the DAG.
    pub fn walk_counted(&self, f: &mut dyn FnMut(&Sym, usize)) {
        if spelled_size_of(self, PLAIN_WALK) <= PLAIN_WALK {
            fn go(s: &Sym, f: &mut dyn FnMut(&Sym, usize)) {
                f(s, 1);
                for a in s.operands() {
                    go(a, f);
                }
            }
            return go(self, f);
        }
        // Nodes in post-order, so that each comes after everything that contains it once
        // the order is reversed.
        fn order<'a>(s: &'a Sym, index: &mut PtrMap<usize>, nodes: &mut Vec<&'a Sym>) {
            for a in s.operands() {
                if !index.contains_key(&Rc::as_ptr(a)) {
                    order(a, index, nodes);
                }
            }
            index.insert(s as *const Sym, nodes.len());
            nodes.push(s);
        }
        let mut index = PtrMap::default();
        let mut nodes = Vec::new();
        order(self, &mut index, &mut nodes);
        let mut count = vec![0usize; nodes.len()];
        *count.last_mut().expect("the root") = 1;
        for i in (0..nodes.len()).rev() {
            let n = count[i];
            for a in nodes[i].operands() {
                let j = index[&Rc::as_ptr(a)];
                count[j] = count[j].saturating_add(n);
            }
        }
        for (node, n) in nodes.iter().zip(count) {
            f(node, n);
        }
    }

    pub fn any(&self, pred: &dyn Fn(&Sym) -> bool) -> bool {
        let mut found = false;
        self.walk(&mut |s| found |= pred(s));
        found
    }

    /// The same value with every `from` replaced by `to`.
    pub fn substitute(self: &S, from: &Sym, to: &S) -> S {
        if **self == *from {
            return to.clone();
        }
        match &**self {
            Sym::Un(t, op, a) => un(*t, *op, a.substitute(from, to)),
            Sym::Bin(t, op, a, b) => bin(*t, *op, a.substitute(from, to), b.substitute(from, to)),
            Sym::Select(c, a, b) => select(
                c.substitute(from, to),
                a.substitute(from, to),
                b.substitute(from, to),
            ),
            Sym::Bswap(t, n, a) => bswap(*t, *n, a.substitute(from, to)),
            _ => self.clone(),
        }
    }
}

pub fn un_result(operand: Ty, op: UnOp) -> Ty {
    match op {
        UnOp::Eqz => Ty::I32,
        UnOp::Wrap => Ty::I32,
        UnOp::ExtendI32S | UnOp::ExtendI32U => Ty::I64,
        UnOp::TruncF(_, t) | UnOp::ConvertI(_, t) => t,
        UnOp::Demote => Ty::F32,
        UnOp::Promote => Ty::F64,
        UnOp::Reinterpret => match operand {
            Ty::I32 => Ty::F32,
            Ty::I64 => Ty::F64,
            Ty::F32 => Ty::I32,
            Ty::F64 => Ty::I64,
        },
        _ => operand,
    }
}

pub fn i32c(v: i32) -> S {
    Rc::new(Sym::I32(v))
}

pub fn i64c(v: i64) -> S {
    Rc::new(Sym::I64(v))
}

pub fn int(ty: Ty, v: i64) -> S {
    match ty {
        Ty::I64 => i64c(v),
        _ => i32c(v as i32),
    }
}

pub fn bool_sym(b: bool) -> S {
    i32c(i32::from(b))
}

/// `value != 0`, as an `i32` truth value.
pub fn truthy(value: S) -> S {
    if is_bool(&value) {
        return value;
    }
    eqz(eqz(value))
}

/// `a && b`, if both print as Rust `bool`s: only then is the `And` printed as `&&`,
/// which skips `b` when `a` is false. [`is_bool`] also admits a `select` of 0 and 1,
/// which prints as an integer, and an `And` of that is a bitwise `&` that evaluates
/// both sides.
pub fn and_then(a: S, b: S) -> Option<S> {
    let (a, b) = (truthy(a), truthy(b));
    (prints_bool(&a) && prints_bool(&b)).then(|| bin(Ty::I32, BinOp::And, a, b))
}

/// Whether `value` prints as a Rust `bool`: a comparison, a `!`, or those joined.
fn prints_bool(value: &Sym) -> bool {
    match value {
        Sym::Bin(_, op, ..) if op.is_compare() => true,
        Sym::Un(_, UnOp::Eqz, ..) => true,
        Sym::Bin(_, BinOp::And | BinOp::Or | BinOp::Xor, a, b) => prints_bool(a) && prints_bool(b),
        _ => false,
    }
}

/// Whether `value` is known to be 0 or 1.
pub fn is_bool(value: &Sym) -> bool {
    match value {
        Sym::Bin(_, op, ..) if op.is_compare() => true,
        Sym::Un(_, UnOp::Eqz, ..) => true,
        Sym::I32(0 | 1) => true,
        Sym::Select(_, a, b) => is_bool(a) && is_bool(b),
        Sym::Bin(_, BinOp::And | BinOp::Or, a, b) => is_bool(a) && is_bool(b),
        _ => false,
    }
}

pub fn eqz(value: S) -> S {
    let ty = value.ty();
    un(ty, UnOp::Eqz, value)
}

fn negate(op: BinOp) -> Option<BinOp> {
    use BinOp::*;
    Some(match op {
        Eq => Ne,
        Ne => Eq,
        LtS => GeS,
        GeS => LtS,
        LtU => GeU,
        GeU => LtU,
        GtS => LeS,
        LeS => GtS,
        GtU => LeU,
        LeU => GtU,
        _ => return None,
    })
}

pub fn un(ty: Ty, op: UnOp, a: S) -> S {
    if let Some(folded) = fold_un(ty, op, &a) {
        return folded;
    }

    // Only the low bits of a sign extension's operand matter; masking to them may let
    // the operand simplify (a byte swap whose upper bytes were junk, say).
    if let UnOp::ExtendS(bits) = op {
        let mask = int(ty, (1i64 << bits) - 1);
        let masked = bin(ty, BinOp::And, a.clone(), mask.clone());
        let simpler = !matches!(&*masked, Sym::Bin(_, BinOp::And, x, m) if *x == a && *m == mask);
        if simpler && masked != a {
            return Rc::new(Sym::Un(ty, op, masked));
        }
    }

    match (op, &*a) {
        // `!!cmp` is the comparison, and `!cmp` its negation (integers only: a float
        // comparison with a NaN is false both ways).
        (UnOp::Eqz, Sym::Un(_, UnOp::Eqz, inner)) if is_bool(inner) => return inner.clone(),
        (UnOp::Eqz, Sym::Bin(t, cmp, x, y)) if t.is_int() => {
            if let Some(neg) = negate(*cmp) {
                return bin(*t, neg, x.clone(), y.clone());
            }
        }
        (UnOp::Eqz, Sym::Select(c, x, y)) if x.is_const() && y.is_const() => {
            return select(c.clone(), eqz(x.clone()), eqz(y.clone()));
        }
        (UnOp::Wrap, Sym::Un(Ty::I32, UnOp::ExtendI32S | UnOp::ExtendI32U, inner)) => {
            return inner.clone();
        }
        (UnOp::Reinterpret, Sym::Un(_, UnOp::Reinterpret, inner)) => return inner.clone(),
        _ => {}
    }

    let built = Rc::new(Sym::Un(ty, op, a));
    recognise(built)
}

pub fn bin(ty: Ty, op: BinOp, a: S, b: S) -> S {
    use BinOp::*;

    if let Some(folded) = fold_bin(ty, op, &a, &b) {
        return folded;
    }

    // Addresses: the stack pointer moves by constants.
    if ty == Ty::I32 {
        match (op, &*a, &*b) {
            (Add, Sym::Sp(f, o), Sym::I32(c)) | (Add, Sym::I32(c), Sym::Sp(f, o)) => {
                return Rc::new(Sym::Sp(*f, o.wrapping_add(*c)));
            }
            (Sub, Sym::Sp(f, o), Sym::I32(c)) => return Rc::new(Sym::Sp(*f, o.wrapping_sub(*c))),
            (Sub, Sym::Sp(f, x), Sym::Sp(g, y)) if f == g => return i32c(x.wrapping_sub(*y)),
            // Two addresses in one frame compare as their offsets: a frame never wraps.
            (cmp, Sym::Sp(f, x), Sym::Sp(g, y)) if f == g && cmp.is_compare() => {
                let (x, y) = (*x, *y);
                return bool_sym(match cmp {
                    Eq => x == y,
                    Ne => x != y,
                    LtS | LtU => x < y,
                    GtS | GtU => x > y,
                    LeS | LeU => x <= y,
                    _ => x >= y,
                });
            }
            _ => {}
        }
        // The stack pointer is 16-byte aligned (the wasm32 C ABI), so the low bits of a
        // frame address are known, and with them every alignment check `memcpy` makes.
        if let (Some(c), Some(low)) = (b.as_i64(), low_bits(&a, 0)) {
            let m = STACK_ALIGN - 1;
            // `x & small`: just low bits, all known.
            if op == And && c & !m == 0 {
                return i32c((low & c) as i32);
            }
            // `x | small`, `x ^ small` and `x & !small` change only the low bits, so they
            // are `x` moved by a known amount: alignment fix-ups on a frame address.
            let moved = match op {
                Or if c & !m == 0 => Some((low | c) - low),
                Xor if c & !m == 0 => Some((low ^ c) - low),
                And if (c | m) == -1 => Some((low & c & m) - low),
                _ => None,
            };
            if let Some(delta) = moved {
                return bin(ty, Add, a, i32c(delta as i32));
            }
        }
    }

    let zero = |s: &Sym| s.as_i64() == Some(0);
    let ones = |s: &Sym| s.as_i64() == Some(-1);
    if ty.is_int() {
        match op {
            Add | Or | Xor | Shl | ShrU | ShrS | Rotl | Rotr if zero(&b) => return a,
            Add | Or | Xor if zero(&a) => return b,
            Sub if zero(&b) => return a,
            And if ones(&b) => return a,
            And if ones(&a) => return b,
            Mul if b.as_i64() == Some(1) => return a,
            // Constants to the right, and folded through a chain of additions.
            Add | Mul | And | Or | Xor | Eq | Ne if a.is_const() && !b.is_const() => {
                return bin(ty, op, b, a);
            }
            _ => {}
        }
        if op == Add
            && let (Sym::Bin(_, Add, x, c1), Some(c2)) = (&*a, b.as_i64())
            && let Some(c1) = c1.as_i64()
        {
            return bin(ty, Add, x.clone(), int(ty, c1.wrapping_add(c2)));
        }
        if op == Sub
            && let Some(c) = b.as_i64()
        {
            return bin(ty, Add, a, int(ty, c.wrapping_neg()));
        }
        // `(x << k) >> k`, arithmetic, sign-extends the low bits.
        if op == ShrS
            && let (Sym::Bin(_, Shl, x, k1), Some(k2)) = (&*a, b.as_i64())
            && k1.as_i64() == Some(k2)
        {
            let bits = i64::from(ty.bytes() * 8) - k2;
            if matches!(bits, 8 | 16 | 32) && !(ty == Ty::I32 && bits == 32) {
                return un(ty, UnOp::ExtendS(bits as u8), x.clone());
            }
        }
        // `bool == 0` and `bool != 0`, which is how a truth value is tested.
        if is_bool(&a) {
            match (op, b.as_i64()) {
                (Ne, Some(0)) | (Eq, Some(1)) => return a,
                (Eq, Some(0)) | (Ne, Some(1)) => return eqz(a),
                _ => {}
            }
        }
    }

    let built = Rc::new(Sym::Bin(ty, op, a, b));
    recognise(built)
}

const STACK_ALIGN: i64 = 16;

/// `value mod 16`, when the stack pointer's alignment determines it.
fn low_bits(value: &Sym, depth: u32) -> Option<i64> {
    use BinOp::*;
    if depth > 16 {
        return None;
    }
    let m = STACK_ALIGN - 1;
    match value {
        Sym::Sp(_, o) => Some(i64::from(*o) & m),
        Sym::I32(c) => Some(i64::from(*c) & m),
        Sym::Bin(Ty::I32, op @ (Add | Sub | Mul | And | Or | Xor | Shl), x, y) => {
            if *op == Shl {
                // Wasm takes an `i32` shift count mod 32.
                let shift = y.as_i64()? & 31;
                return Some((low_bits(x, depth + 1)? << shift) & m);
            }
            if *op == And {
                // A mask with its low bits clear zeroes them whatever `x` is.
                if let Some(c) = y.as_i64()
                    && c & m == 0
                {
                    return Some(0);
                }
            }
            let (x, y) = (low_bits(x, depth + 1)?, low_bits(y, depth + 1)?);
            Some(
                match op {
                    Add => x + y,
                    Sub => x - y,
                    Mul => x * y,
                    And => x & y,
                    Or => x | y,
                    _ => x ^ y,
                } & m,
            )
        }
        _ => None,
    }
}

/// Hashes a node's address: as cheap as hashing gets, and addresses are already spread.
#[derive(Default)]
struct PtrHasher(u64);

impl std::hash::Hasher for PtrHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 << 8 | u64::from(*b)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
    }
    fn write_usize(&mut self, n: usize) {
        // The multiply carries every bit of the address into the high half; the rotation
        // brings those down to the low bits a table indexes by.
        self.0 = (n as u64)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .rotate_left(32);
    }
}

type PtrBuild = std::hash::BuildHasherDefault<PtrHasher>;
type PtrSet = HashSet<*const Sym, PtrBuild>;
type PtrMap<V> = HashMap<*const Sym, V, PtrBuild>;

/// How many nodes `s` spells out as a tree, or `cap + 1` if that is more: in time
/// linear in `cap`, at most.
pub fn spelled_size(s: &S, cap: usize) -> usize {
    spelled_size_of(s, cap)
}

fn spelled_size_of(s: &Sym, cap: usize) -> usize {
    // Each node visited spends one of `left`, so this stops after `cap + 1` of them.
    fn go(s: &Sym, left: &mut usize) {
        if *left == 0 {
            return;
        }
        *left -= 1;
        for a in s.operands() {
            go(a, left);
        }
    }
    let mut left = cap + 1;
    go(s, &mut left);
    cap + 1 - left
}

/// Nodes of a value walked as a tree before shared ones are tracked.
const PLAIN_WALK: usize = 1024;

/// Structural equality, as `==` is, but in time linear in the nodes of `a` and `b`
/// rather than in the trees they spell: a value reused (`x * x`, sixty deep) is a small
/// DAG and an enormous tree, which `==` walks in full. Pairs already found equal are not
/// compared again.
pub fn equal(a: &S, b: &S) -> bool {
    fn go(a: &S, b: &S, seen: &mut HashSet<(*const Sym, *const Sym)>) -> bool {
        if Rc::ptr_eq(a, b) || seen.contains(&(Rc::as_ptr(a), Rc::as_ptr(b))) {
            return true;
        }
        let same = match (&**a, &**b) {
            (Sym::Un(t, op, x), Sym::Un(u, oq, y)) => t == u && op == oq && go(x, y, seen),
            (Sym::Bin(t, op, x1, x2), Sym::Bin(u, oq, y1, y2)) => {
                t == u && op == oq && go(x1, y1, seen) && go(x2, y2, seen)
            }
            (Sym::Select(c, x1, x2), Sym::Select(d, y1, y2)) => {
                go(c, d, seen) && go(x1, y1, seen) && go(x2, y2, seen)
            }
            (Sym::Bswap(t, n, x), Sym::Bswap(u, m, y)) => t == u && n == m && go(x, y, seen),
            (Sym::Un(..) | Sym::Bin(..) | Sym::Select(..) | Sym::Bswap(..), _)
            | (_, Sym::Un(..) | Sym::Bin(..) | Sym::Select(..) | Sym::Bswap(..)) => false,
            // Leaves.
            (x, y) => x == y,
        };
        if same {
            seen.insert((Rc::as_ptr(a), Rc::as_ptr(b)));
        }
        same
    }
    Rc::ptr_eq(a, b) || go(a, b, &mut HashSet::new())
}

pub fn select(c: S, a: S, b: S) -> S {
    match c.as_i64() {
        Some(0) => return b,
        Some(_) => return a,
        None => {}
    }
    if equal(&a, &b) {
        return a;
    }
    // `select(1, 0, c)` and `select(0, 1, c)` are the truth value itself.
    if is_bool(&c) {
        match (a.as_i64(), b.as_i64()) {
            (Some(1), Some(0)) if a.ty() == Ty::I32 => return c,
            (Some(0), Some(1)) if a.ty() == Ty::I32 => return eqz(c),
            _ => {}
        }
    }
    Rc::new(Sym::Select(truthy(c), a, b))
}

pub fn bswap(ty: Ty, n: u32, a: S) -> S {
    match &*a {
        Sym::Bswap(_, m, inner) if *m == n && inner.ty().bytes() == n => return inner.clone(),
        Sym::Raw(buf, off, len) if *len == n => {
            let value = Rc::new(Sym::Value(*buf, *off, *len));
            return widen(ty, value);
        }
        Sym::Value(buf, off, len) if *len == n => {
            return widen(ty, Rc::new(Sym::Raw(*buf, *off, *len)));
        }
        _ => {}
    }
    if let Some(bytes) = a.const_bytes() {
        let mut out = [0u8; 8];
        for i in 0..n as usize {
            out[i] = bytes[n as usize - 1 - i];
        }
        return int(ty, i64::from_le_bytes(out));
    }
    recognise(Rc::new(Sym::Bswap(ty, n, a)))
}

/// Zero-extend an integer to `ty`.
pub fn widen(ty: Ty, value: S) -> S {
    match (ty, value.ty()) {
        (Ty::I64, Ty::I32) => un(Ty::I32, UnOp::ExtendI32U, value),
        (Ty::I32, Ty::I64) => un(Ty::I64, UnOp::Wrap, value),
        _ => value,
    }
}

// ---------------------------------------------------------------------------------------
// Constant folding, with Wasm's semantics.

fn fold_un(ty: Ty, op: UnOp, a: &Sym) -> Option<S> {
    use UnOp::*;
    let result = match (ty, a) {
        (Ty::I32, Sym::I32(v)) => {
            let v = *v;
            match op {
                Eqz => i32c(i32::from(v == 0)),
                Clz => i32c(v.leading_zeros() as i32),
                Ctz => i32c(v.trailing_zeros() as i32),
                Popcnt => i32c(v.count_ones() as i32),
                ExtendS(8) => i32c(i32::from(v as i8)),
                ExtendS(16) => i32c(i32::from(v as i16)),
                ExtendI32S => i64c(i64::from(v)),
                ExtendI32U => i64c(i64::from(v as u32)),
                Reinterpret => Rc::new(Sym::F32(v as u32)),
                ConvertI(signed, Ty::F32) => Rc::new(Sym::F32(
                    if signed { v as f32 } else { v as u32 as f32 }.to_bits(),
                )),
                ConvertI(signed, Ty::F64) => Rc::new(Sym::F64(
                    if signed {
                        f64::from(v)
                    } else {
                        f64::from(v as u32)
                    }
                    .to_bits(),
                )),
                _ => return None,
            }
        }
        (Ty::I64, Sym::I64(v)) => {
            let v = *v;
            match op {
                Eqz => i32c(i32::from(v == 0)),
                Clz => i64c(i64::from(v.leading_zeros())),
                Ctz => i64c(i64::from(v.trailing_zeros())),
                Popcnt => i64c(i64::from(v.count_ones())),
                ExtendS(8) => i64c(i64::from(v as i8)),
                ExtendS(16) => i64c(i64::from(v as i16)),
                ExtendS(32) => i64c(i64::from(v as i32)),
                Wrap => i32c(v as i32),
                Reinterpret => Rc::new(Sym::F64(v as u64)),
                ConvertI(signed, Ty::F32) => Rc::new(Sym::F32(
                    if signed { v as f32 } else { v as u64 as f32 }.to_bits(),
                )),
                ConvertI(signed, Ty::F64) => Rc::new(Sym::F64(
                    if signed { v as f64 } else { v as u64 as f64 }.to_bits(),
                )),
                _ => return None,
            }
        }
        (Ty::F32, Sym::F32(bits)) => match op {
            Reinterpret => i32c(*bits as i32),
            Neg => Rc::new(Sym::F32(bits ^ 0x8000_0000)),
            Abs => Rc::new(Sym::F32(bits & 0x7fff_ffff)),
            Promote => Rc::new(Sym::F64(f64::from(f32::from_bits(*bits)).to_bits())),
            _ => return None,
        },
        (Ty::F64, Sym::F64(bits)) => match op {
            Reinterpret => i64c(*bits as i64),
            Neg => Rc::new(Sym::F64(bits ^ (1 << 63))),
            Abs => Rc::new(Sym::F64(bits & !(1 << 63))),
            Demote => Rc::new(Sym::F32((f64::from_bits(*bits) as f32).to_bits())),
            _ => return None,
        },
        _ => return None,
    };
    Some(result)
}

fn fold_bin(ty: Ty, op: BinOp, a: &Sym, b: &Sym) -> Option<S> {
    use BinOp::*;
    match ty {
        Ty::I32 => {
            let (Sym::I32(x), Sym::I32(y)) = (a, b) else {
                return None;
            };
            let (x, y) = (*x, *y);
            let (ux, uy) = (x as u32, y as u32);
            let b = |c: bool| Some(i32c(i32::from(c)));
            let v = match op {
                Add => x.wrapping_add(y),
                Sub => x.wrapping_sub(y),
                Mul => x.wrapping_mul(y),
                DivS if y != 0 && !(x == i32::MIN && y == -1) => x / y,
                DivU if y != 0 => (ux / uy) as i32,
                RemS if y != 0 => x.wrapping_rem(y),
                RemU if y != 0 => (ux % uy) as i32,
                And => x & y,
                Or => x | y,
                Xor => x ^ y,
                Shl => x.wrapping_shl(uy),
                ShrS => x.wrapping_shr(uy),
                ShrU => ux.wrapping_shr(uy) as i32,
                Rotl => ux.rotate_left(uy % 32) as i32,
                Rotr => ux.rotate_right(uy % 32) as i32,
                Eq => return b(x == y),
                Ne => return b(x != y),
                LtS => return b(x < y),
                LtU => return b(ux < uy),
                GtS => return b(x > y),
                GtU => return b(ux > uy),
                LeS => return b(x <= y),
                LeU => return b(ux <= uy),
                GeS => return b(x >= y),
                GeU => return b(ux >= uy),
                _ => return None,
            };
            Some(i32c(v))
        }
        Ty::I64 => {
            let (Sym::I64(x), Sym::I64(y)) = (a, b) else {
                return None;
            };
            let (x, y) = (*x, *y);
            let (ux, uy) = (x as u64, y as u64);
            let b = |c: bool| Some(i32c(i32::from(c)));
            let v = match op {
                Add => x.wrapping_add(y),
                Sub => x.wrapping_sub(y),
                Mul => x.wrapping_mul(y),
                DivS if y != 0 && !(x == i64::MIN && y == -1) => x / y,
                DivU if y != 0 => (ux / uy) as i64,
                RemS if y != 0 => x.wrapping_rem(y),
                RemU if y != 0 => (ux % uy) as i64,
                And => x & y,
                Or => x | y,
                Xor => x ^ y,
                Shl => x.wrapping_shl(uy as u32),
                ShrS => x.wrapping_shr(uy as u32),
                ShrU => ux.wrapping_shr(uy as u32) as i64,
                Rotl => ux.rotate_left((uy % 64) as u32) as i64,
                Rotr => ux.rotate_right((uy % 64) as u32) as i64,
                Eq => return b(x == y),
                Ne => return b(x != y),
                LtS => return b(x < y),
                LtU => return b(ux < uy),
                GtS => return b(x > y),
                GtU => return b(ux > uy),
                LeS => return b(x <= y),
                LeU => return b(ux <= uy),
                GeS => return b(x >= y),
                GeU => return b(ux >= uy),
                _ => return None,
            };
            Some(i64c(v))
        }
        // Float arithmetic is left alone: folding it would need Wasm's NaN rules.
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------
// Byte views: which source byte lands in each byte of a value.

/// One byte of a value: the XOR of zero or more source bytes. Empty is a zero byte. A
/// constant byte is a source of its own, marked by [`CONST_BYTE`].
type ByteSrc = Vec<(S, u32)>;

const CONST_BYTE: u32 = u32::MAX;
const VIEW_DEPTH: u32 = 24;

/// Whether two byte sources are one value, cheaply: the same node, or equal leaves. A
/// value LLVM rearranges is one node, read (from a local) at each use; a compound value
/// built twice is only a missed simplification, where comparing it in full, even with
/// [`equal`], made byte views too slow to finish on large modules.
fn same(a: &S, b: &S) -> bool {
    let leaf = |s: &S| {
        !matches!(
            **s,
            Sym::Un(..) | Sym::Bin(..) | Sym::Select(..) | Sym::Bswap(..)
        )
    };
    Rc::ptr_eq(a, b) || (leaf(a) && leaf(b) && a == b)
}

fn same_bytes(a: &ByteSrc, b: &ByteSrc) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|((x, i), (y, j))| i == j && same(x, y))
}

fn const_byte(c: u8) -> ByteSrc {
    if c == 0 {
        vec![]
    } else {
        vec![(i32c(i32::from(c)), CONST_BYTE)]
    }
}

fn as_const(byte: &ByteSrc) -> Option<u8> {
    match byte.as_slice() {
        [] => Some(0),
        [(c, CONST_BYTE)] => c.as_i64().map(|v| v as u8),
        _ => None,
    }
}

fn xor_bytes(a: &ByteSrc, b: &ByteSrc) -> Option<ByteSrc> {
    if let (Some(x), Some(y)) = (as_const(a), as_const(b)) {
        return Some(const_byte(x ^ y));
    }
    if as_const(a).is_some_and(|c| c != 0) || as_const(b).is_some_and(|c| c != 0) {
        return None;
    }
    let mut out = a.clone();
    for item in b {
        if let Some(i) = out
            .iter()
            .position(|x| x.1 == item.1 && same(&x.0, &item.0))
        {
            out.remove(i);
        } else {
            out.push(item.clone());
        }
    }
    Some(out)
}

/// The bytes of `s`, least significant first, or `None` when some byte is not a plain
/// (XOR of) source byte(s) or a constant.
fn view(s: &S, depth: u32) -> Option<Vec<ByteSrc>> {
    use BinOp::*;
    let width = s.ty().bytes() as usize;
    if !s.ty().is_int() {
        return None;
    }
    let leaf = || Some((0..width as u32).map(|i| vec![(s.clone(), i)]).collect());
    if let Some(bytes) = s.const_bytes() {
        return Some(bytes[..width].iter().map(|b| const_byte(*b)).collect());
    }
    if depth == 0 {
        return leaf();
    }

    match &**s {
        // Adding values whose bytes never overlap carries nothing: it is an `or`.
        // Otherwise the sum is a value of its own.
        Sym::Bin(_, Add, a, b) => {
            let disjoint = || -> Option<Vec<ByteSrc>> {
                let x = view(a, depth - 1)?;
                let y = view(b, depth - 1)?;
                x.iter()
                    .zip(&y)
                    .map(|(p, q)| match (as_const(p), as_const(q)) {
                        (Some(0), _) => Some(q.clone()),
                        (_, Some(0)) => Some(p.clone()),
                        _ => None,
                    })
                    .collect()
            };
            disjoint().or_else(leaf)
        }
        Sym::Bin(_, op @ (And | Or | Xor | Shl | ShrU | Rotl | Rotr), a, b) => match op {
            And => {
                let (x, mask) = if b.is_const() { (a, b) } else { (b, a) };
                let mask = mask.const_bytes()?;
                let x = view(x, depth - 1)?;
                x.into_iter()
                    .zip(mask)
                    .map(|(byte, m)| match (m, as_const(&byte)) {
                        (0xff, _) => Some(byte),
                        (0x00, _) => Some(vec![]),
                        (m, Some(c)) => Some(const_byte(c & m)),
                        _ => None,
                    })
                    .collect()
            }
            Or | Xor => {
                let x = view(a, depth - 1)?;
                let y = view(b, depth - 1)?;
                x.iter()
                    .zip(&y)
                    .map(|(p, q)| {
                        if *op == Xor {
                            xor_bytes(p, q)
                        } else if let (Some(c), Some(d)) = (as_const(p), as_const(q)) {
                            Some(const_byte(c | d))
                        } else if p.is_empty() {
                            Some(q.clone())
                        } else if q.is_empty() || same_bytes(p, q) {
                            Some(p.clone())
                        } else {
                            None
                        }
                    })
                    .collect()
            }
            _ => {
                let shift = b.as_i64()?;
                let bits = (width * 8) as i64;
                let shift = shift.rem_euclid(bits);
                if shift % 8 != 0 {
                    return None;
                }
                let k = (shift / 8) as usize;
                let x = view(a, depth - 1)?;
                let mut out = vec![vec![]; width];
                for (i, byte) in x.into_iter().enumerate() {
                    let to = match op {
                        Shl => (i + k < width).then_some(i + k),
                        ShrU => i.checked_sub(k),
                        Rotl => Some((i + k) % width),
                        Rotr => Some((i + width - k) % width),
                        _ => unreachable!(),
                    };
                    if let Some(to) = to {
                        out[to] = byte;
                    }
                }
                Some(out)
            }
        },
        Sym::Un(Ty::I64, UnOp::Wrap, a) => {
            let x = view(a, depth - 1)?;
            Some(x.into_iter().take(4).collect())
        }
        Sym::Un(Ty::I32, UnOp::ExtendI32U, a) => {
            let mut x = view(a, depth - 1)?;
            x.resize(8, vec![]);
            Some(x)
        }
        // A host read is zero-extended: its bytes past `len` are zero.
        Sym::Raw(_, _, len) | Sym::Value(_, _, len) => Some(
            (0..width as u32)
                .map(|i| {
                    if i < *len {
                        vec![(s.clone(), i)]
                    } else {
                        vec![]
                    }
                })
                .collect(),
        ),
        Sym::Bswap(_, n, a) => {
            let x = view(a, depth - 1)?;
            let n = *n as usize;
            let mut out = vec![vec![]; width];
            for (i, byte) in out.iter_mut().take(n).enumerate() {
                *byte = x.get(n - 1 - i)?.clone();
            }
            Some(out)
        }
        _ => leaf(),
    }
}

/// One byte of a value, where it is a constant or one byte of a single other value.
#[derive(Debug, Clone, PartialEq)]
pub enum ByteOf {
    Const(u8),
    Of(S, u32),
}

/// Each byte of `value`, least significant first, as far as it can be told apart.
pub fn bytes_of(value: &S) -> Option<Vec<Option<ByteOf>>> {
    let bytes = view(value, VIEW_DEPTH)?;
    Some(
        bytes
            .into_iter()
            .map(|b| match as_const(&b) {
                Some(c) => Some(ByteOf::Const(c)),
                None => match b.as_slice() {
                    [(s, i)] if *i != CONST_BYTE => Some(ByteOf::Of(s.clone(), *i)),
                    _ => None,
                },
            })
            .collect(),
    )
}

/// Replace a bit-twiddling expression with what it computes, when that is a plain
/// rearrangement of one value's bytes.
fn recognise(built: S) -> S {
    use BinOp::*;
    let worth_it = matches!(
        &*built,
        Sym::Bin(_, And | Or | Xor | Shl | ShrU | Rotl | Rotr, ..) | Sym::Bswap(..)
    );
    if !worth_it {
        return built;
    }
    let Some(bytes) = view(&built, VIEW_DEPTH) else {
        return built;
    };
    // Every byte known: a constant, whatever unknown values went into it.
    if let Some(known) = bytes.iter().map(as_const).collect::<Option<Vec<u8>>>() {
        let mut le = [0u8; 8];
        le[..known.len()].copy_from_slice(&known);
        return int(built.ty(), i64::from_le_bytes(le));
    }

    // Every byte is zero or a single source byte, all from the same source.
    let mut source: Option<&S> = None;
    let mut map: Vec<Option<u32>> = Vec::with_capacity(bytes.len());
    for byte in &bytes {
        match byte.as_slice() {
            [] => map.push(None),
            [(_, CONST_BYTE)] => return built,
            [(s, i)] => {
                if source.is_some_and(|known| !same(known, s)) {
                    return built;
                }
                source = Some(s);
                map.push(Some(*i));
            }
            _ => return built,
        }
    }
    let Some(source) = source else {
        return int(built.ty(), 0);
    };
    if Rc::ptr_eq(source, &built) {
        return built;
    }

    let ty = built.ty();
    let width = ty.bytes();
    // The low `n` result bytes are set, the rest zero.
    let n = map.iter().rposition(Option::is_some).map_or(0, |p| p + 1) as u32;
    if map[..n as usize].iter().any(Option::is_none) {
        return built;
    }

    let identity = (0..n).all(|i| map[i as usize] == Some(i));
    let reversed = (0..n).all(|i| map[i as usize] == Some(n - 1 - i));

    if identity {
        if n == width && source.ty() == ty {
            return source.clone();
        }
        if n == source.ty().bytes() {
            return widen(ty, source.clone());
        }
        // The low `n` bytes: a mask, spelled plainly.
        let mask = sym_mask(ty, n);
        let src = widen(ty, source.clone());
        if let Sym::Bin(_, And, x, m) = &*built
            && *x == src
            && *m == mask
        {
            return built;
        }
        return Rc::new(Sym::Bin(ty, And, src, mask));
    }
    if reversed && n > 1 {
        if let Sym::Bswap(_, m, x) = &*built
            && *m == n
            && x == source
        {
            return built;
        }
        return bswap(ty, n, source.clone());
    }
    built
}

fn sym_mask(ty: Ty, n: u32) -> S {
    int(ty, if n >= 8 { -1 } else { (1i64 << (n * 8)) - 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var() -> S {
        Rc::new(Sym::Var(0, Ty::I32))
    }

    #[test]
    fn recognises_the_rotate_xor_bswap32() {
        // What LLVM emits for `u32::swap_bytes` without the `bswap` instruction.
        let x = var();
        let rot16 = bin(Ty::I32, BinOp::Rotr, x.clone(), i32c(16));
        let xored = bin(Ty::I32, BinOp::Xor, x.clone(), rot16);
        let masked = bin(Ty::I32, BinOp::And, xored, i32c(-16711936));
        let shifted = bin(Ty::I32, BinOp::ShrU, masked, i32c(8));
        let rot8 = bin(Ty::I32, BinOp::Rotr, x.clone(), i32c(8));
        let swapped = bin(Ty::I32, BinOp::Xor, shifted, rot8);
        assert_eq!(swapped, bswap(Ty::I32, 4, x.clone()));
        assert_eq!(*swapped, Sym::Bswap(Ty::I32, 4, x));
    }

    #[test]
    fn recognises_the_shift_or_bswap16() {
        // `i32.load16_u` of two host bytes, swapped: the big-endian `u16` they hold.
        let x = Rc::new(Sym::Raw(0, 0, 2));
        let hi = bin(Ty::I32, BinOp::Shl, x.clone(), i32c(8));
        let lo = bin(Ty::I32, BinOp::ShrU, x.clone(), i32c(8));
        let both = bin(Ty::I32, BinOp::Or, hi, lo);
        let masked = bin(Ty::I32, BinOp::And, both, i32c(0xffff));
        assert_eq!(*masked, Sym::Value(0, 0, 2));
    }

    #[test]
    fn bytes_masked_off_an_unknown_are_constant() {
        // `(x << 8) + 113 & 255` is 113 whatever `x` is: how LLVM finished a string's last
        // byte in a sequence `decompile_diff` generated.
        let x = var();
        let shifted = bin(Ty::I32, BinOp::Shl, x, i32c(8));
        let sum = bin(Ty::I32, BinOp::Add, shifted, i32c(113));
        assert_eq!(bin(Ty::I32, BinOp::And, sum, i32c(255)), i32c(113));
    }

    #[test]
    fn aligning_a_frame_address_moves_it() {
        // 6 has bit 1 set already; `& -4` clears the low two bits of -10.
        let sp = Rc::new(Sym::Sp(0, 6));
        assert_eq!(*bin(Ty::I32, BinOp::Or, sp, i32c(2)), Sym::Sp(0, 6));
        let sp = Rc::new(Sym::Sp(0, -10));
        assert_eq!(*bin(Ty::I32, BinOp::And, sp, i32c(-4)), Sym::Sp(0, -12));
    }

    #[test]
    fn a_frame_address_has_known_low_bits() {
        let sp = Rc::new(Sym::Sp(0, -100));
        let neg = bin(Ty::I32, BinOp::Sub, i32c(0), sp);
        assert_eq!(bin(Ty::I32, BinOp::And, neg, i32c(3)), i32c(0));
    }

    #[test]
    fn a_shift_count_is_taken_mod_32_for_the_low_bits() {
        // `sp << 33` is `sp << 1`, as Wasm has it: found by `decompile_fuzz`, where a
        // count of 64 or more overflowed the shift itself.
        let sp = Rc::new(Sym::Sp(0, -100));
        // `sp << 33`: the low four bits of `-100 << 1` are 8; unmasked they would be 0.
        let shifted = Rc::new(Sym::Bin(Ty::I32, BinOp::Shl, sp, i32c(33)));
        assert_eq!(bin(Ty::I32, BinOp::And, shifted, i32c(15)), i32c(-200 & 15));
    }

    #[test]
    fn equal_values_built_apart_compare_in_linear_time() {
        // Two values built apart, each a chain of `x * x` sixty deep: small as shared
        // nodes, 2^60 as trees. `==` walks the trees and never finishes; byte views hung
        // that way on a wasm-smith module (`decompile_fuzz`, smith:21419922).
        let x = var();
        let chain = |last: S| {
            let v = (0..60).fold(x.clone(), |v, _| {
                Rc::new(Sym::Bin(Ty::I32, BinOp::Mul, v.clone(), v))
            });
            Rc::new(Sym::Bin(Ty::I32, BinOp::Add, v, last))
        };
        let (a, b) = (chain(i32c(1)), chain(i32c(1)));
        assert!(!Rc::ptr_eq(&a, &b));
        assert!(equal(&a, &b));
        assert!(!equal(&a, &chain(i32c(2))));
        // Byte views compare compound sources by identity: `a ^ b` stays, and finishes.
        bin(Ty::I32, BinOp::Xor, a.clone(), b.clone());
        // One value read twice is one node: `a ^ a` is zero, byte by byte.
        let doubled = Rc::new(Sym::Bin(Ty::I32, BinOp::Xor, a.clone(), a.clone()));
        // (Compared as numbers: a failing `assert_eq!` would print the trees.)
        assert_eq!(recognise(doubled).as_i64(), Some(0));
        assert!(Rc::ptr_eq(&select(var(), a.clone(), b), &a));
    }

    #[test]
    fn keeps_the_known_bytes_of_a_mixed_value() {
        let x = var();
        let high = bin(Ty::I32, BinOp::And, x.clone(), i32c(0xff00_0000u32 as i32));
        let mixed = bin(Ty::I32, BinOp::Or, high, i32c(0x0074_7372));
        let bytes = bytes_of(&mixed).unwrap();
        assert_eq!(bytes[0], Some(ByteOf::Const(0x72)));
        assert_eq!(bytes[2], Some(ByteOf::Const(0x74)));
        assert_eq!(bytes[3], Some(ByteOf::Of(x, 3)));
    }

    #[test]
    fn a_double_swap_is_the_value() {
        let x = var();
        assert_eq!(bswap(Ty::I32, 4, bswap(Ty::I32, 4, x.clone())), x);
    }

    #[test]
    fn negates_a_comparison() {
        let x = var();
        let lt = bin(Ty::I32, BinOp::LtU, x.clone(), i32c(3));
        assert_eq!(*eqz(lt), Sym::Bin(Ty::I32, BinOp::GeU, x, i32c(3)));
    }

    #[test]
    fn folds_the_stack_pointer() {
        let sp = Rc::new(Sym::Sp(0, 0));
        let frame = bin(Ty::I32, BinOp::Sub, sp, i32c(16));
        let slot = bin(Ty::I32, BinOp::Add, frame, i32c(12));
        assert_eq!(*slot, Sym::Sp(0, -4));
    }
}

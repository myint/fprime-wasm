//! Linear memory, one symbolic byte at a time.
//!
//! A sequence moves almost everything through memory: commands are encoded into a scratch
//! buffer, telemetry lands in a value buffer, a struct is deserialised field by field into
//! a stack slot. Tracking memory per byte is what lets a value written as an `i64.store`
//! and read back as two `i32.load`s, or a command assembled from constant and computed
//! parts, come out as the values the source wrote.

use super::module::{LoadKind, Ty, UnOp};
use super::sym::{self, BufId, S, Sym};
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Byte {
    Known(u8),
    /// Byte `.1` (little-endian) of a value stored whole.
    Part(S, u32),
    /// Byte `.1` of a buffer a host call wrote.
    Host(BufId, u32),
    Unknown,
}

/// An address the decompiler can name: absolute, or relative to a decompiled stack frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Addr {
    Abs(u32),
    Frame(u32, i32),
}

impl Addr {
    pub fn add(self, k: u32) -> Addr {
        match self {
            Addr::Abs(a) => Addr::Abs(a.wrapping_add(k)),
            Addr::Frame(f, o) => Addr::Frame(f, o.wrapping_add(k as i32)),
        }
    }

    /// The address a pointer value plus a static offset names, if it is a known one.
    pub fn of(pointer: &Sym, offset: u32) -> Option<Addr> {
        match pointer {
            Sym::I32(a) => Some(Addr::Abs((*a as u32).wrapping_add(offset))),
            Sym::Sp(f, o) => Some(Addr::Frame(*f, o.wrapping_add(offset as i32))),
            _ => None,
        }
    }
}

/// The module's data segments, which is what memory holds before `main` runs.
#[derive(Debug)]
pub struct Image {
    pub data: BTreeMap<u32, u8>,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct Memory {
    bytes: BTreeMap<Addr, Byte>,
    /// Where nothing has been written, absolute memory still holds the image — until
    /// something the decompiler cannot follow might have written anywhere.
    image: Option<Rc<Image>>,
    /// Which memory this is, as far as forgetting goes: a fresh value from [`stamp`] each
    /// time a byte is set unknown, a frame or everything is wiped, or paths merge. Two
    /// memories with one stamp are the same memory since then, give or take bytes that
    /// became known; a counter would not do, since memories that split before a merge
    /// can count to the same number.
    pub stamp: u64,
}

/// A value no memory has had as its stamp before.
fn stamp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Bytes are equal: as `==`, with a byte of a value compared by [`sym::equal`], which
/// takes time linear in the value's nodes rather than exponential.
fn same_byte(a: &Byte, b: &Byte) -> bool {
    match (a, b) {
        (Byte::Part(x, i), Byte::Part(y, j)) => i == j && sym::equal(x, y),
        _ => a == b,
    }
}

impl Memory {
    pub fn new(image: Option<Rc<Image>>) -> Memory {
        Memory {
            bytes: BTreeMap::new(),
            image,
            stamp: stamp(),
        }
    }

    fn default_at(&self, addr: Addr) -> Byte {
        match (addr, &self.image) {
            (Addr::Abs(a), Some(image)) if u64::from(a) < image.size => {
                Byte::Known(image.data.get(&a).copied().unwrap_or(0))
            }
            _ => Byte::Unknown,
        }
    }

    pub fn get(&self, addr: Addr) -> Byte {
        match self.bytes.get(&addr) {
            Some(byte) => byte.clone(),
            None => self.default_at(addr),
        }
    }

    pub fn set(&mut self, addr: Addr, byte: Byte) {
        if byte == Byte::Unknown {
            self.stamp = stamp();
        }
        self.bytes.insert(addr, byte);
    }

    pub fn range(&self, addr: Addr, len: u32) -> Vec<Byte> {
        (0..len).map(|i| self.get(addr.add(i))).collect()
    }

    /// Take a fresh stamp: this memory is where paths meet (a loop head, which the back
    /// edges reach), not the memory of any one path before.
    pub fn restamp(&mut self) {
        self.stamp = stamp();
    }

    /// Forget everything: something wrote memory the decompiler cannot see.
    pub fn wipe(&mut self) {
        self.stamp = stamp();
        self.bytes.clear();
        self.image = None;
    }

    /// Forget one frame: something wrote it at an offset the decompiler cannot follow.
    pub fn forget_frame(&mut self, frame: u32) {
        self.stamp = stamp();
        self.bytes
            .retain(|addr, _| !matches!(addr, Addr::Frame(f, _) if *f == frame));
    }

    /// Bytes on which `self` and `other` disagree.
    pub fn differences(&self, other: &Memory) -> Vec<Addr> {
        let mut keys: Vec<Addr> = self
            .bytes
            .keys()
            .chain(other.bytes.keys())
            .copied()
            .collect();
        keys.sort();
        keys.dedup();
        let mut out: Vec<Addr> = keys
            .into_iter()
            .filter(|k| !same_byte(&self.get(*k), &other.get(*k)))
            .collect();
        if !same_image(&self.image, &other.image) {
            // Every untouched absolute byte now disagrees; recorded as a wipe of the image.
            out.push(Addr::Abs(u32::MAX));
        }
        out
    }

    /// What both paths agree on.
    pub fn merge(&self, other: &Memory) -> Memory {
        let image = if same_image(&self.image, &other.image) {
            self.image.clone()
        } else {
            None
        };
        let mut merged = Memory {
            bytes: BTreeMap::new(),
            image,
            stamp: stamp(),
        };
        let keys: Vec<Addr> = self
            .bytes
            .keys()
            .chain(other.bytes.keys())
            .copied()
            .collect();
        for key in keys {
            let (a, b) = (self.get(key), other.get(key));
            let byte = if same_byte(&a, &b) { a } else { Byte::Unknown };
            merged.set(key, byte);
        }
        // Setting a byte unknown took a stamp of its own; any merge result is new memory.
        merged.stamp = stamp();
        // Absolute bytes neither side wrote: if one side still has the image and the other
        // does not, they are unknown, which is the merged default already.
        merged
    }

    /// Bytes that differ get forgotten, image included, as `differences` reported them.
    pub fn forget(&mut self, addrs: &[Addr]) {
        for addr in addrs {
            if *addr == Addr::Abs(u32::MAX) {
                // Keep what was written explicitly, forget the image beneath it.
                self.stamp = stamp();
                self.image = None;
            } else {
                self.set(*addr, Byte::Unknown);
            }
        }
    }

    pub fn store(&mut self, addr: Addr, value: &S, bytes: u32) {
        let constant = value.const_bytes();
        // Bytes that are constants, or bytes of some other value, are stored as those: a
        // value assembled from known and unknown parts stays known where it is.
        let parts = if constant.is_none() && value.ty().is_int() {
            sym::bytes_of(value)
        } else {
            None
        };
        for j in 0..bytes {
            let byte = match (&constant, &**value) {
                (Some(c), _) => Byte::Known(c[j as usize]),
                (None, Sym::Raw(buf, off, len)) if j < *len => Byte::Host(*buf, off + j),
                _ => match parts
                    .as_ref()
                    .and_then(|p| p.get(j as usize).cloned().flatten())
                {
                    Some(sym::ByteOf::Const(c)) => Byte::Known(c),
                    Some(sym::ByteOf::Of(s, i)) => match &*s {
                        Sym::Raw(buf, off, len) if i < *len => Byte::Host(*buf, off + i),
                        _ if s.ty().is_int() => Byte::Part(s, i),
                        _ => Byte::Part(value.clone(), j),
                    },
                    None => Byte::Part(value.clone(), j),
                },
            };
            self.set(addr.add(j), byte);
        }
    }

    /// What a load reads, if the bytes say: `None` means the decompiler has to emit a real
    /// load.
    pub fn load(&self, addr: Addr, kind: LoadKind) -> Option<S> {
        assemble_le(&self.range(addr, kind.bytes), kind)
    }
}

fn same_image(a: &Option<Rc<Image>>, b: &Option<Rc<Image>>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => Rc::ptr_eq(x, y),
        (None, None) => true,
        _ => false,
    }
}

/// A little-endian value from bytes, sign- or zero-extended as `kind` says.
pub fn assemble_le(bytes: &[Byte], kind: LoadKind) -> Option<S> {
    let n = bytes.len() as u32;
    let int_ty = match kind.ty {
        Ty::F32 => Ty::I32,
        Ty::F64 => Ty::I64,
        t => t,
    };

    let raw = assemble_int(bytes, int_ty)?;
    let extended = if kind.signed && n < int_ty.bytes() {
        let bits = (n * 8) as u8;
        match (int_ty, n) {
            (Ty::I64, 4) => sym::un(Ty::I32, UnOp::ExtendI32S, sym::un(Ty::I64, UnOp::Wrap, raw)),
            _ => sym::un(int_ty, UnOp::ExtendS(bits), raw),
        }
    } else {
        raw
    };

    Some(if kind.ty.is_int() {
        extended
    } else {
        sym::un(int_ty, UnOp::Reinterpret, extended)
    })
}

/// The zero-extended little-endian integer of `ty` the bytes spell.
fn assemble_int(bytes: &[Byte], ty: Ty) -> Option<S> {
    let n = bytes.len() as u32;

    // All constant.
    if bytes.iter().all(|b| matches!(b, Byte::Known(_))) {
        let mut buf = [0u8; 8];
        for (i, b) in bytes.iter().enumerate() {
            if let Byte::Known(v) = b {
                buf[i] = *v;
            }
        }
        return Some(sym::int(ty, i64::from_le_bytes(buf)));
    }

    // Consecutive host bytes.
    if let Byte::Host(buf, first) = bytes[0]
        && bytes
            .iter()
            .enumerate()
            .all(|(j, b)| *b == Byte::Host(buf, first + j as u32))
    {
        return Some(sym::widen(ty, Rc::new(Sym::Raw(buf, first, n))));
    }

    // Consecutive bytes of one stored value, from its lowest.
    if let Byte::Part(value, 0) = &bytes[0]
        && bytes
            .iter()
            .enumerate()
            .all(|(j, b)| matches!(b, Byte::Part(v, i) if v == value && *i == j as u32))
    {
        let width = value.ty().bytes();
        let as_int = match value.ty() {
            Ty::F32 => sym::un(Ty::F32, UnOp::Reinterpret, value.clone()),
            Ty::F64 => sym::un(Ty::F64, UnOp::Reinterpret, value.clone()),
            _ => value.clone(),
        };
        if n == width {
            return Some(sym::widen(ty, as_int));
        }
        let narrowed = sym::widen(ty, as_int);
        let mask = if n >= 8 { -1 } else { (1i64 << (n * 8)) - 1 };
        return Some(sym::bin(
            ty,
            super::module::BinOp::And,
            narrowed,
            sym::int(ty, mask),
        ));
    }

    // Byte by byte, which the byte-view folding may collapse again.
    let mut acc = sym::int(ty, 0);
    for (j, byte) in bytes.iter().enumerate() {
        let piece = byte_value(byte, ty)?;
        let shifted = sym::bin(
            ty,
            super::module::BinOp::Shl,
            piece,
            sym::int(ty, (j * 8) as i64),
        );
        acc = sym::bin(ty, super::module::BinOp::Or, acc, shifted);
    }
    Some(acc)
}

/// One byte as a zero-extended integer of `ty`.
fn byte_value(byte: &Byte, ty: Ty) -> Option<S> {
    use super::module::BinOp;
    Some(match byte {
        Byte::Known(v) => sym::int(ty, i64::from(*v)),
        Byte::Host(buf, off) => sym::widen(ty, Rc::new(Sym::Raw(*buf, *off, 1))),
        Byte::Part(value, i) => {
            let vty = match value.ty() {
                Ty::F32 => Ty::I32,
                Ty::F64 => Ty::I64,
                t => t,
            };
            let as_int = if value.ty().is_int() {
                value.clone()
            } else {
                sym::un(value.ty(), UnOp::Reinterpret, value.clone())
            };
            let shifted = sym::bin(vty, BinOp::ShrU, as_int, sym::int(vty, i64::from(i * 8)));
            let masked = sym::bin(vty, BinOp::And, shifted, sym::int(vty, 0xff));
            sym::widen(ty, masked)
        }
        Byte::Unknown => return None,
    })
}

/// A big-endian integer from `bytes`, as the wire carries it, zero-extended to `ty`.
pub fn assemble_be(bytes: &[Byte], ty: Ty) -> Option<S> {
    let n = bytes.len() as u32;
    let le = assemble_int(bytes, if n > 4 { Ty::I64 } else { Ty::I32 })?;
    if n == 1 {
        return Some(sym::widen(ty, le));
    }
    Some(sym::bswap(ty, n, le))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(bytes: &[(u32, u8)]) -> Memory {
        Memory::new(Some(Rc::new(Image {
            data: bytes.iter().copied().collect(),
            size: 1024,
        })))
    }

    #[test]
    fn reads_the_data_image() {
        let mem = image(&[(512, 1), (513, 2)]);
        let kind = LoadKind {
            ty: Ty::I32,
            bytes: 2,
            signed: false,
        };
        assert_eq!(mem.load(Addr::Abs(512), kind), Some(sym::i32c(0x0201)));
    }

    #[test]
    fn a_value_round_trips_through_a_store() {
        let mut mem = Memory::new(None);
        let v = Rc::new(Sym::Var(3, Ty::I64));
        mem.store(Addr::Frame(0, -8), &v, 8);
        let kind = LoadKind {
            ty: Ty::I64,
            bytes: 8,
            signed: false,
        };
        assert_eq!(mem.load(Addr::Frame(0, -8), kind), Some(v));
    }

    #[test]
    fn host_bytes_read_big_endian_are_the_value() {
        let bytes: Vec<Byte> = (0..4).map(|i| Byte::Host(7, 10 + i)).collect();
        assert_eq!(
            assemble_be(&bytes, Ty::I32).as_deref(),
            Some(&Sym::Value(7, 10, 4))
        );
    }

    #[test]
    fn a_swapped_store_read_big_endian_is_the_original() {
        let mut mem = Memory::new(None);
        let v = Rc::new(Sym::Var(1, Ty::I32));
        mem.store(Addr::Abs(100), &sym::bswap(Ty::I32, 4, v.clone()), 4);
        assert_eq!(assemble_be(&mem.range(Addr::Abs(100), 4), Ty::I32), Some(v));
    }
}

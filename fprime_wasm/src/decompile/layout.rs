//! Dictionary types as the byte layouts F´ serialises them to.
//!
//! Every wire type is fixed-size and big-endian: a struct is its members in index order, an
//! array its elements, a `string size N` a `u16` length then `N` bytes of room. So an
//! offset into a telemetry buffer names one field, and a command buffer decodes against
//! the command's formal parameters without anything else to go on.

use fprime_dictionary::{Dictionary, FloatKind, IntegerKind, TypeDefinition, TypeName};

const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub enum Layout {
    Int(IntegerKind),
    Float(FloatKind),
    Bool,
    Str {
        capacity: u32,
    },
    Enum {
        /// Dotted dictionary name.
        name: String,
        repr: IntegerKind,
        variants: Vec<(String, i64)>,
    },
    Array {
        name: Option<String>,
        element: Box<Layout>,
        len: u32,
    },
    Struct {
        name: String,
        members: Vec<(String, Layout)>,
    },
}

pub fn int_bytes(kind: IntegerKind) -> u32 {
    match kind {
        IntegerKind::U8 | IntegerKind::I8 => 1,
        IntegerKind::U16 | IntegerKind::I16 => 2,
        IntegerKind::U32 | IntegerKind::I32 => 4,
        IntegerKind::U64 | IntegerKind::I64 => 8,
    }
}

pub fn int_signed(kind: IntegerKind) -> bool {
    matches!(
        kind,
        IntegerKind::I8 | IntegerKind::I16 | IntegerKind::I32 | IntegerKind::I64
    )
}

pub fn int_rust(kind: IntegerKind) -> &'static str {
    match kind {
        IntegerKind::U8 => "u8",
        IntegerKind::I8 => "i8",
        IntegerKind::U16 => "u16",
        IntegerKind::I16 => "i16",
        IntegerKind::U32 => "u32",
        IntegerKind::I32 => "i32",
        IntegerKind::U64 => "u64",
        IntegerKind::I64 => "i64",
    }
}

/// One step from a value to one of its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Field(String),
    Index(u32),
}

pub fn path_text(path: &[Step]) -> String {
    let mut out = String::new();
    for step in path {
        match step {
            Step::Field(name) => {
                out.push('.');
                out.push_str(&super::render::ident(name));
            }
            Step::Index(i) => out.push_str(&format!("[{i}]")),
        }
    }
    out
}

impl Layout {
    pub fn size(&self) -> u32 {
        match self {
            Layout::Int(k) => int_bytes(*k),
            Layout::Float(FloatKind::F32) => 4,
            Layout::Float(FloatKind::F64) => 8,
            Layout::Bool => 1,
            Layout::Str { capacity } => 2 + capacity,
            Layout::Enum { repr, .. } => int_bytes(*repr),
            Layout::Array { element, len, .. } => element.size() * len,
            Layout::Struct { members, .. } => members.iter().map(|(_, m)| m.size()).sum(),
        }
    }

    pub fn is_scalar(&self) -> bool {
        matches!(
            self,
            Layout::Int(_) | Layout::Float(_) | Layout::Bool | Layout::Enum { .. }
        )
    }

    /// The scalar exactly spanning `[off, off + len)`, and the path to it.
    pub fn leaf_at(&self, off: u32, len: u32) -> Option<(Vec<Step>, &Layout)> {
        if self.is_scalar() {
            return (off == 0 && len == self.size()).then_some((vec![], self));
        }
        let (step, child, base) = self.child_containing(off)?;
        let (mut path, leaf) = child.leaf_at(off - base, len)?;
        path.insert(0, step);
        Some((path, leaf))
    }

    /// The scalar containing all of `[off, off + len)`, the path to it, and where it
    /// starts.
    pub fn leaf_containing(&self, off: u32, len: u32) -> Option<(Vec<Step>, &Layout, u32)> {
        if self.is_scalar() {
            return (off + len <= self.size()).then_some((vec![], self, 0));
        }
        let (step, child, base) = self.child_containing(off)?;
        let (mut path, leaf, start) = child.leaf_containing(off - base, len)?;
        path.insert(0, step);
        Some((path, leaf, start + base))
    }

    /// The string whose length prefix is exactly `[off, off + 2)`, and the path to it.
    pub fn string_at(&self, off: u32) -> Option<Vec<Step>> {
        match self {
            Layout::Str { .. } => (off == 0).then(Vec::new),
            _ if self.is_scalar() => None,
            _ => {
                let (step, child, base) = self.child_containing(off)?;
                let mut path = child.string_at(off - base)?;
                path.insert(0, step);
                Some(path)
            }
        }
    }

    /// The scalars that exactly tile `[off, off + len)`, in order.
    pub fn leaves_in(&self, off: u32, len: u32) -> Option<Vec<(Vec<Step>, &Layout)>> {
        let mut out = Vec::new();
        let mut at = off;
        while at < off + len {
            let (path, leaf) = self.leaf_starting(at)?;
            at += leaf.size();
            out.push((path, leaf));
        }
        (at == off + len).then_some(out)
    }

    fn leaf_starting(&self, off: u32) -> Option<(Vec<Step>, &Layout)> {
        if self.is_scalar() {
            return (off == 0).then_some((vec![], self));
        }
        let (step, child, base) = self.child_containing(off)?;
        let (mut path, leaf) = child.leaf_starting(off - base)?;
        path.insert(0, step);
        Some((path, leaf))
    }

    fn child_containing(&self, off: u32) -> Option<(Step, &Layout, u32)> {
        match self {
            Layout::Array { element, len, .. } => {
                let size = element.size();
                let index = off / size.max(1);
                (index < *len).then(|| (Step::Index(index), &**element, index * size))
            }
            Layout::Struct { members, .. } => {
                let mut base = 0;
                for (name, member) in members {
                    let size = member.size();
                    if off < base + size {
                        return Some((Step::Field(name.clone()), member, base));
                    }
                    base += size;
                }
                None
            }
            _ => None,
        }
    }
}

/// The layout of a dictionary type.
pub fn of(dictionary: &Dictionary, type_name: &TypeName) -> Option<Layout> {
    of_at(dictionary, type_name, 0)
}

fn of_at(dictionary: &Dictionary, type_name: &TypeName, depth: usize) -> Option<Layout> {
    if depth > MAX_DEPTH {
        return None;
    }
    Some(match type_name {
        TypeName::Integer { name } => Layout::Int(*name),
        TypeName::Float { name } => Layout::Float(*name),
        TypeName::Bool => Layout::Bool,
        TypeName::String { size } => Layout::Str { capacity: *size },
        TypeName::QualifiedIdentifier { name } => match dictionary.type_definitions.get(name)? {
            TypeDefinition::Alias(alias) => of_at(dictionary, &alias.underlying_type, depth + 1)?,
            TypeDefinition::Enum(e) => {
                let TypeName::Integer { name: repr } = &e.representation_type else {
                    return None;
                };
                Layout::Enum {
                    name: e.qualified_name.clone(),
                    repr: *repr,
                    variants: e
                        .enumerated_constants
                        .iter()
                        .map(|c| (c.name.clone(), c.value))
                        .collect(),
                }
            }
            TypeDefinition::Array(a) => Layout::Array {
                name: Some(a.qualified_name.clone()),
                element: Box::new(of_at(dictionary, &a.element_type, depth + 1)?),
                len: a.size,
            },
            TypeDefinition::Struct(s) => Layout::Struct {
                name: s.qualified_name.clone(),
                members: s
                    .members
                    .iter()
                    .map(|m| {
                        let layout = of_at(dictionary, &m.type_name, depth + 1)?;
                        let layout = match m.size {
                            // A member array: `size` copies of the member type.
                            Some(n) => Layout::Array {
                                name: None,
                                element: Box::new(layout),
                                len: n,
                            },
                            None => layout,
                        };
                        Some((m.name.clone(), layout))
                    })
                    .collect::<Option<_>>()?,
            },
        },
    })
}

/// `Fw.TimeValue`, from the dictionary when it defines one, which a deployment's does.
pub fn time(dictionary: Option<&Dictionary>) -> Layout {
    if let Some(dictionary) = dictionary {
        let name = TypeName::QualifiedIdentifier {
            name: "Fw.TimeValue".into(),
        };
        if let Some(layout) = of(dictionary, &name)
            && layout.size() == TIME_SIZE
        {
            return layout;
        }
    }
    Layout::Struct {
        name: "Fw.TimeValue".into(),
        members: vec![
            (
                "timeBase".into(),
                Layout::Enum {
                    name: "TimeBase".into(),
                    repr: IntegerKind::U16,
                    variants: vec![
                        ("TB_NONE".into(), 0),
                        ("TB_PROC_TIME".into(), 1),
                        ("TB_WORKSTATION_TIME".into(), 2),
                        ("TB_SC_TIME".into(), 3),
                    ],
                },
            ),
            ("timeContext".into(), Layout::Int(IntegerKind::U8)),
            ("seconds".into(), Layout::Int(IntegerKind::U32)),
            ("useconds".into(), Layout::Int(IntegerKind::U32)),
        ],
    }
}

/// `Fw::Time::SERIALIZED_SIZE`.
pub const TIME_SIZE: u32 = 11;

/// The Rust path a sequence names a dictionary type by: the generated module tree under
/// `Defs`, which the dictionary crate re-exports at its root.
pub fn rust_path(qualified: &str) -> String {
    qualified
        .split('.')
        .map(super::render::ident)
        .collect::<Vec<_>>()
        .join("::")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time() -> Layout {
        super::time(None)
    }

    #[test]
    fn time_is_eleven_bytes() {
        assert_eq!(time().size(), TIME_SIZE);
    }

    #[test]
    fn finds_a_field_by_offset() {
        let time = time();
        let (path, leaf) = time.leaf_at(3, 4).unwrap();
        assert_eq!(path_text(&path), ".seconds");
        assert_eq!(*leaf, Layout::Int(IntegerKind::U32));
        assert!(time.leaf_at(3, 2).is_none());
    }

    #[test]
    fn tiles_a_range_with_whole_fields() {
        let time = time();
        let leaves = time.leaves_in(2, 9).unwrap();
        let paths: Vec<String> = leaves.iter().map(|(p, _)| path_text(p)).collect();
        assert_eq!(paths, [".timeContext", ".seconds", ".useconds"]);
        assert!(time.leaves_in(1, 2).is_none());
    }

    #[test]
    fn finds_part_of_a_field() {
        let time = time();
        let (path, leaf, start) = time.leaf_containing(5, 2).unwrap();
        assert_eq!(path_text(&path), ".seconds");
        assert_eq!(*leaf, Layout::Int(IntegerKind::U32));
        assert_eq!(start, 3);
    }
}

//! What a `spacewasm` symbol file says about the module: the source line of each call,
//! the names of its functions, and the variables the source bound.
//!
//! `spacewasm link` (and `spacewasm split`) keep the module as linked, DWARF and all, as
//! `<bin>.sym` beside the module it uplinks. That file is a Wasm module itself, plus two
//! custom sections:
//!
//! * `spacewasm.code`: the 64-bit FNV-1a hash of the uplinked module's code section
//!   contents, little-endian. Only the code decides what an offset means, so this is
//!   what says the symbols are for this module.
//! * `spacewasm.offsets`: from each code byte of the uplinked module to the linked code
//!   byte `wasm-opt` optimised it from, both counted from their code section's contents:
//!   a LEB128 count, then per entry the LEB128 step in uplinked offset and the signed
//!   LEB128 step in linked offset. Absent when nothing was optimised.
//!
//! DWARF addresses are linked code offsets, so every lookup goes through the map first.
//! A module linked with its debug info and never split also works as its own symbol
//! file: its code hashes the same, and no map is needed.

use anyhow::{Context as _, Result, bail};
use gimli::Reader as _;
use gimli::constants::*;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use wasmparser::{BinaryReader, Parser, Payload};

type Reader = gimli::EndianRcSlice<gimli::LittleEndian>;

const CODE_SECTION: &str = "spacewasm.code";
const OFFSETS_SECTION: &str = "spacewasm.offsets";

/// A place in the source.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Line {
    pub file: String,
    pub line: u32,
}

/// A variable the source declared, by name, with the name of its type when DWARF has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Local {
    pub name: String,
    pub ty: Option<String>,
}

/// A function the module defines, as the source named it.
#[derive(Debug, Clone)]
struct Subprogram {
    /// Linked code offsets.
    range: std::ops::Range<u64>,
    /// Demangled, without hashes.
    name: String,
    /// The names of its parameters, in order. `None` when one has no name.
    params: Option<Vec<String>>,
}

/// A symbol file, read against the module it describes.
pub struct Symbols {
    /// Uplinked code offset to linked code offset, sorted. `None` when they agree.
    offsets: Option<Vec<(u64, u64)>>,
    context: addr2line::Context<Reader>,
    /// Named variables, by where they are declared.
    locals: HashMap<Line, Vec<Local>>,
    /// Where each serial port handle was made: `(sending, index)` to the line of its
    /// `serial_in!` or `serial_out!`.
    ports: HashMap<(bool, i64), Vec<Line>>,
    subprograms: Vec<Subprogram>,
    /// Compilation directories, longest first, to print paths relative to.
    roots: Vec<String>,
}

impl Symbols {
    /// `symbols`, a symbol file, for `module`, the module to decompile. An error when its
    /// code is not the code these symbols describe, or when it has no debug info.
    pub fn parse(symbols: &[u8], module: &[u8]) -> Result<Symbols> {
        let mut hash = None;
        let mut offsets = None;
        let mut dwarf: HashMap<String, Rc<[u8]>> = HashMap::new();
        let mut own_code = None;
        let mut old_format = false;

        for payload in Parser::new(0).parse_all(symbols) {
            match payload.context("the symbol file is not a readable Wasm module")? {
                Payload::CodeSectionStart { range, .. } => own_code = Some(range),
                Payload::CustomSection(section) => match section.name() {
                    CODE_SECTION => hash = Some(section.data().to_vec()),
                    OFFSETS_SECTION => offsets = Some(decode_offsets(section.data())?),
                    "spacewasm.module" => old_format = true,
                    name if name.starts_with(".debug_") => {
                        dwarf.insert(name.to_string(), Rc::from(section.data()));
                    }
                    _ => {}
                },
                _ => {}
            }
        }

        let code = code_hash(&module[code_range(module)?]);
        match hash {
            Some(hash) if hash != code => bail!(
                "the symbol file is for another build of this module: its code is not the code \
                 the symbols describe"
            ),
            Some(_) => {}
            // Not split: a linked module with its debug info describes itself.
            None => {
                let same = own_code.is_some_and(|range| {
                    code_hash(&symbols[range.start as usize..range.end as usize]) == code
                });
                if !same {
                    if old_format {
                        bail!(
                            "the symbol file was written by an older `spacewasm` (it has a \
                             `spacewasm.module` section); link again with `spacewasm` 0.8 or later"
                        );
                    }
                    bail!(
                        "the symbol file has no `{CODE_SECTION}` section, so it was not written by \
                         `spacewasm link` or `spacewasm split`, and its code is not this module's"
                    );
                }
            }
        }
        if dwarf.get(".debug_info").is_none_or(|info| info.is_empty()) {
            bail!(
                "the symbol file has no debug info: build with `debug = true` and `strip = false` \
                 in the profile"
            );
        }

        let dwarf = gimli::Dwarf::load(|id| {
            let bytes = dwarf.remove(id.name()).unwrap_or_else(|| Rc::from([]));
            Ok::<_, gimli::Error>(Reader::new(bytes, gimli::LittleEndian))
        })?;
        let dwarf = Arc::new(dwarf);
        let mut scan = Scan::default();
        scan.dwarf(&dwarf)
            .context("the symbol file's debug info is unreadable")?;
        let context = addr2line::Context::from_arc_dwarf(dwarf)
            .context("the symbol file's debug info is unreadable")?;

        let mut roots = scan.roots;
        roots.sort_by_key(|r| std::cmp::Reverse(r.len()));
        roots.dedup();
        Ok(Symbols {
            offsets,
            context,
            locals: scan.locals,
            ports: scan.ports,
            subprograms: scan.subprograms,
            roots,
        })
    }

    /// The linked code offset `offset`, an uplinked one, was optimised from. Instructions
    /// `wasm-opt` made up take the nearest mapped one before them.
    fn linked(&self, offset: u32) -> Option<u64> {
        let offset = u64::from(offset);
        match &self.offsets {
            None => Some(offset),
            Some(map) => {
                let i = map.partition_point(|&(at, _)| at <= offset);
                i.checked_sub(1).map(|i| map[i].1)
            }
        }
    }

    /// The line of the function the code at `offset` is in, rather than of what was
    /// inlined into it there: for a host call, the line of the source that made it.
    pub fn line(&self, offset: u32) -> Option<Line> {
        let address = self.linked(offset)?;
        let mut frames = self.context.find_frames(address).skip_all_loads().ok()?;
        let mut outermost = None;
        while let Ok(Some(frame)) = frames.next() {
            outermost = frame.location.or(outermost);
        }
        let location = outermost?;
        Some(Line {
            file: location.file?.to_string(),
            line: location.line?,
        })
    }

    /// `line`'s file, relative to the directory it was compiled in, and its line number.
    pub fn display(&self, line: &Line) -> String {
        let file = self
            .roots
            .iter()
            .find_map(|root| line.file.strip_prefix(root.as_str())?.strip_prefix('/'))
            .unwrap_or(&line.file);
        format!("{file}:{}", line.line)
    }

    /// The variables declared on `line`.
    pub fn locals(&self, line: &Line) -> &[Local] {
        self.locals.get(line).map_or(&[], Vec::as_slice)
    }

    /// The function whose first instruction is at `offset`: its demangled name, and its
    /// parameters' names when it has them all.
    pub fn function(&self, offset: u32) -> Option<(&str, Option<&[String]>)> {
        let address = self.linked(offset)?;
        self.subprograms
            .iter()
            .filter(|s| s.range.contains(&address))
            .min_by_key(|s| s.range.end - s.range.start)
            .map(|s| (s.name.as_str(), s.params.as_deref()))
    }

    /// The name the source gave serial port `index`'s handle, sending or receiving, when
    /// one variable holds it.
    pub fn port(&self, sending: bool, index: i64) -> Option<&str> {
        let want = if sending { "Sender" } else { "Queue" };
        let mut names = self
            .ports
            .get(&(sending, index))?
            .iter()
            .flat_map(|line| self.locals(line))
            .filter(|l| l.ty.as_deref() == Some(want))
            .map(|l| l.name.as_str());
        let name = names.next()?;
        names.all(|n| n == name).then_some(name)
    }
}

/// What the DWARF scan collects.
#[derive(Default)]
struct Scan {
    locals: HashMap<Line, Vec<Local>>,
    ports: HashMap<(bool, i64), Vec<Line>>,
    subprograms: Vec<Subprogram>,
    roots: Vec<String>,
}

impl Scan {
    fn dwarf(&mut self, dwarf: &gimli::Dwarf<Reader>) -> gimli::Result<()> {
        let mut headers = dwarf.units();
        while let Some(header) = headers.next()? {
            let unit = dwarf.unit(header)?;
            let unit = unit.unit_ref(dwarf);
            if let Some(dir) = &unit.comp_dir {
                self.roots.push(dir.to_string_lossy()?.into_owned());
            }
            let mut tree = unit.entries_tree(None)?;
            self.node(unit, tree.root()?)?;
        }
        Ok(())
    }

    fn node(
        &mut self,
        unit: gimli::UnitRef<'_, Reader>,
        node: gimli::EntriesTreeNode<'_, '_, '_, Reader>,
    ) -> gimli::Result<()> {
        let entry = node.entry().clone();
        let mut params: Vec<Option<String>> = Vec::new();
        let mut constant = None;
        let mut children = node.children();
        while let Some(child) = children.next()? {
            let e = child.entry();
            if e.tag() == DW_TAG_formal_parameter {
                params.push(name(unit, e)?);
                if constant.is_none() {
                    constant = e.attr(DW_AT_const_value)?.and_then(|a| {
                        a.sdata_value()
                            .or_else(|| a.udata_value().map(|v| v as i64))
                    });
                }
            }
            self.node(unit, child)?;
        }

        match entry.tag() {
            gimli::DW_TAG_variable => {
                let (Some(local), Some(line)) = (name(unit, &entry)?, place(unit, &entry, false)?)
                else {
                    return Ok(());
                };
                let ty = match entry.attr_value(DW_AT_type)? {
                    Some(gimli::AttributeValue::UnitRef(offset)) => {
                        let ty = unit.entry(offset)?;
                        name(unit, &ty)?.map(|n| short_type(&n))
                    }
                    _ => None,
                };
                self.locals
                    .entry(line)
                    .or_default()
                    .push(Local { name: local, ty });
            }
            gimli::DW_TAG_inlined_subroutine => {
                let Some(origin) = origin_name(unit, &entry)? else {
                    return Ok(());
                };
                let sending = if origin.contains("serial::Queue<") {
                    false
                } else if origin.contains("serial::Sender<") {
                    true
                } else {
                    return Ok(());
                };
                if origin.ends_with(">::new")
                    && let (Some(index), Some(line)) = (constant, place(unit, &entry, true)?)
                {
                    self.ports.entry((sending, index)).or_default().push(line);
                }
            }
            gimli::DW_TAG_subprogram => {
                let Some(low) = entry
                    .attr_value(DW_AT_low_pc)?
                    .map(|v| unit.attr_address(v))
                    .transpose()?
                    .flatten()
                else {
                    return Ok(());
                };
                let high = match entry.attr_value(DW_AT_high_pc)? {
                    Some(gimli::AttributeValue::Udata(len)) => low + len,
                    Some(v) => match unit.attr_address(v)? {
                        Some(high) => high,
                        None => return Ok(()),
                    },
                    None => return Ok(()),
                };
                let Some(raw) = linkage_name(unit, &entry)? else {
                    return Ok(());
                };
                self.subprograms.push(Subprogram {
                    range: low..high,
                    name: format!("{:#}", rustc_demangle::demangle(&raw)),
                    params: params.into_iter().collect(),
                });
            }
            _ => {}
        }
        Ok(())
    }
}

/// An entry's own `DW_AT_name`, not one it takes from an abstract origin: inlined library
/// code names its variables that way, and those are not the sequence's.
fn name(
    unit: gimli::UnitRef<'_, Reader>,
    entry: &gimli::DebuggingInformationEntry<'_, '_, Reader>,
) -> gimli::Result<Option<String>> {
    match entry.attr_value(DW_AT_name)? {
        Some(value) => Ok(Some(
            unit.attr_string(value)?.to_string_lossy()?.into_owned(),
        )),
        None => Ok(None),
    }
}

/// The linkage name of a subprogram, or of the declaration it completes.
fn linkage_name(
    unit: gimli::UnitRef<'_, Reader>,
    entry: &gimli::DebuggingInformationEntry<'_, '_, Reader>,
) -> gimli::Result<Option<String>> {
    for at in [DW_AT_linkage_name, DW_AT_MIPS_linkage_name, DW_AT_name] {
        if let Some(value) = entry.attr_value(at)? {
            return Ok(Some(
                unit.attr_string(value)?.to_string_lossy()?.into_owned(),
            ));
        }
    }
    for at in [DW_AT_specification, DW_AT_abstract_origin] {
        if let Some(gimli::AttributeValue::UnitRef(offset)) = entry.attr_value(at)? {
            let decl = unit.entry(offset)?;
            for at in [DW_AT_linkage_name, DW_AT_MIPS_linkage_name, DW_AT_name] {
                if let Some(value) = decl.attr_value(at)? {
                    return Ok(Some(
                        unit.attr_string(value)?.to_string_lossy()?.into_owned(),
                    ));
                }
            }
        }
    }
    Ok(None)
}

/// What an inlined call inlined, demangled.
fn origin_name(
    unit: gimli::UnitRef<'_, Reader>,
    entry: &gimli::DebuggingInformationEntry<'_, '_, Reader>,
) -> gimli::Result<Option<String>> {
    let Some(gimli::AttributeValue::UnitRef(offset)) = entry.attr_value(DW_AT_abstract_origin)?
    else {
        return Ok(None);
    };
    let origin = unit.entry(offset)?;
    Ok(linkage_name(unit, &origin)?.map(|raw| format!("{:#}", rustc_demangle::demangle(&raw))))
}

/// Where an entry was declared, or with `call`, where an inlined call was made.
fn place(
    unit: gimli::UnitRef<'_, Reader>,
    entry: &gimli::DebuggingInformationEntry<'_, '_, Reader>,
    call: bool,
) -> gimli::Result<Option<Line>> {
    let (file_at, line_at) = if call {
        (DW_AT_call_file, DW_AT_call_line)
    } else {
        (DW_AT_decl_file, DW_AT_decl_line)
    };
    let file = entry.attr(file_at)?.and_then(|a| a.udata_value());
    let line = entry.attr(line_at)?.and_then(|a| a.udata_value());
    let (Some(file), Some(line)) = (file, line) else {
        return Ok(None);
    };
    let Some(program) = &unit.line_program else {
        return Ok(None);
    };
    let header = program.header();
    let Some(entry) = header.file(file) else {
        return Ok(None);
    };
    Ok(Some(Line {
        file: render_file(unit, entry, header)?,
        line: line as u32,
    }))
}

/// A file's path, spelled as `addr2line` spells the files of its locations, so the two
/// can be compared.
fn render_file(
    unit: gimli::UnitRef<'_, Reader>,
    file: &gimli::FileEntry<Reader>,
    header: &gimli::LineProgramHeader<Reader>,
) -> gimli::Result<String> {
    let mut path = match &unit.comp_dir {
        Some(dir) => dir.to_string_lossy()?.into_owned(),
        None => String::new(),
    };
    if file.directory_index() != 0
        && let Some(directory) = file.directory(header)
    {
        push_path(&mut path, &unit.attr_string(directory)?.to_string_lossy()?);
    }
    push_path(
        &mut path,
        &unit.attr_string(file.path_name())?.to_string_lossy()?,
    );
    Ok(path)
}

fn push_path(path: &mut String, part: &str) {
    let rooted = |p: &str| p.starts_with('/') || p.get(1..3) == Some(":/");
    let windows = |p: &str| p.starts_with('\\') || p.get(1..3) == Some(":\\");
    if rooted(part) || windows(part) {
        *path = part.to_string();
        return;
    }
    let separator = if windows(path) { '\\' } else { '/' };
    if !path.is_empty() && !path.ends_with(separator) {
        path.push(separator);
    }
    path.push_str(part);
}

/// A type's name without its path or generic arguments: `core::option::Option<u32>` is
/// `Option`, `u32` stays `u32`.
fn short_type(name: &str) -> String {
    last_segment(name).to_string()
}

/// The last `::` segment of a path at the top level, without generic arguments.
pub fn last_segment(path: &str) -> &str {
    let mut depth = 0i32;
    let mut start = 0;
    let bytes = path.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'<' | b'(' | b'[' => depth += 1,
            b'>' | b')' | b']' => depth -= 1,
            b':' if depth == 0 && bytes.get(i + 1) == Some(&b':') => {
                start = i + 2;
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    let last = &path[start..];
    match last.find('<') {
        Some(0) | None => last,
        Some(at) => &last[..at],
    }
}

/// The range of `module`'s code section contents; empty for a module with none.
fn code_range(module: &[u8]) -> Result<std::ops::Range<usize>> {
    for payload in Parser::new(0).parse_all(module) {
        if let Payload::CodeSectionStart { range, .. } =
            payload.context("not a readable Wasm module")?
        {
            return Ok(range.start as usize..range.end as usize);
        }
    }
    Ok(0..0)
}

/// FNV-1a, as `spacewasm` writes it.
fn code_hash(code: &[u8]) -> Vec<u8> {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in code {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash.to_le_bytes().to_vec()
}

fn decode_offsets(bytes: &[u8]) -> Result<Vec<(u64, u64)>> {
    let damaged = || format!("the symbol file's `{OFFSETS_SECTION}` section is damaged");
    let mut reader = BinaryReader::new(bytes, 0);
    let count = reader.read_var_u32().with_context(damaged)?;
    if count as usize > bytes.len() / 2 {
        bail!(damaged());
    }
    let mut entries = Vec::with_capacity(count as usize);
    let (mut uplinked, mut linked) = (0u64, 0i64);
    for _ in 0..count {
        uplinked += reader.read_var_u64().with_context(damaged)?;
        linked += reader.read_var_i64().with_context(damaged)?;
        entries.push((uplinked, u64::try_from(linked).ok().with_context(damaged)?));
    }
    if !reader.eof() {
        bail!(damaged());
    }
    entries.sort_unstable();
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_hash_is_fnv_1a() {
        assert_eq!(code_hash(b""), 0xcbf2_9ce4_8422_2325u64.to_le_bytes());
        assert_eq!(code_hash(b"foobar"), 0x8594_4171_f739_67e8u64.to_le_bytes());
    }

    #[test]
    fn last_segments() {
        assert_eq!(last_segment("u32"), "u32");
        assert_eq!(last_segment("core::option::Option<u32>"), "Option");
        assert_eq!(
            last_segment("<fprime_core::serial::Queue<u32, 4>>::recv_block"),
            "recv_block"
        );
        assert_eq!(
            last_segment(
                "<bench::Defs::Fw::TimeValue as fprime_core::Serializable>::deserialize_from"
            ),
            "deserialize_from"
        );
        assert_eq!(last_segment("[u8; 4]"), "[u8; 4]");
    }

    #[test]
    fn offsets_round_trip() {
        // Two entries: (3, 10) and (5, 7).
        let bytes = [2, 3, 10, 2, 0x7d];
        assert_eq!(decode_offsets(&bytes).unwrap(), vec![(3, 10), (5, 7)]);
        assert!(decode_offsets(&[2, 3]).is_err());
    }
}

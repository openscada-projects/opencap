//! The PLC's symbol table and data type table, as TwinCAT uploads them (index groups 0xF00B and 0xF00E), and the
//! resolution of a variable name (`MAIN.stPump.rSpeed`, `GVL.arr[2]`) to a place in the device's memory.
//!
//! Both tables are read with plain Read commands, so no ReadWrite (and no symbol handle) is needed. The decoders check
//! every length: a table that lies about its sizes is an error, never a panic or an allocation of the announced size.
//!
//! Layouts (little endian), written from Beckhoff's documentation and cross-checked against the `ads` crate by
//! `tests/oracle.rs`:
//!
//! ```text
//! symbol entry    entry length 4 | index group 4 | index offset 4 | size 4 | ADS data type 4 | flags 2 | (array dim) 2 |
//!                 name length 2 | type length 2 | comment length 2 | name, 0, type, 0, comment, 0 | (more, skipped)
//! data type entry entry length 4 | version 4 | hash 4 | type hash 4 | size 4 | offset 4 | ADS data type 4 | flags 4 |
//!                 name length 2 | type length 2 | comment length 2 | array dimensions 2 | sub items 2 |
//!                 name, 0, type, 0, comment, 0 | array dimensions x (lower bound 4, elements 4) |
//!                 sub items x data type entry | (more, skipped)
//! ```

use std::collections::HashMap;

use crate::address::Part;

/// ADS data types (`ADST_*`).
pub mod adst {
    pub const VOID: u32 = 0;
    pub const INT16: u32 = 2;
    pub const INT32: u32 = 3;
    pub const REAL32: u32 = 4;
    pub const REAL64: u32 = 5;
    pub const INT8: u32 = 16;
    pub const UINT8: u32 = 17;
    pub const UINT16: u32 = 18;
    pub const UINT32: u32 = 19;
    pub const INT64: u32 = 20;
    pub const UINT64: u32 = 21;
    pub const STRING: u32 = 30;
    pub const WSTRING: u32 = 31;
    pub const REAL80: u32 = 32;
    pub const BIT: u32 = 33;
    /// A structure, an array or anything that is not one of the above.
    pub const BIGTYPE: u32 = 65;
}

/// A flag of a symbol that makes it unreadable as a plain value: reference, interface pointer, method.
const FLAG_REFERENCE: u32 = 0x04;
const FLAG_ITF_PTR: u32 = 0x10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub type_name: String,
    pub comment: String,
    pub group: u32,
    pub offset: u32,
    pub size: u32,
    pub base: u32,
    pub flags: u32,
}

/// One dimension of an array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dim {
    pub lower: i32,
    pub count: u32,
}

/// A data type (or a member of a structure: the same record).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TypeInfo {
    pub name: String,
    /// The type it is made of: an array's element type, an alias's target.
    pub type_name: String,
    pub comment: String,
    pub size: u32,
    /// For a member: its offset in the structure (`None` = placed elsewhere in memory, `AT %M..`).
    pub offset: Option<u32>,
    pub base: u32,
    pub flags: u32,
    pub dims: Vec<Dim>,
    pub fields: Vec<TypeInfo>,
}

// ---------------------------------------------------------------------------------------------------- decoding

struct Cursor<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.at.checked_add(n).filter(|e| *e <= self.b.len()).ok_or("the table ends inside an entry")?;
        let out = &self.b[self.at..end];
        self.at = end;
        Ok(out)
    }

    fn u16(&mut self) -> Result<u16, String> {
        let s = self.take(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn i32(&mut self) -> Result<i32, String> {
        self.u32().map(|u| u as i32)
    }

    /// `len` bytes of text and the byte after them (a zero in a real table). The terminator and the last text are
    /// allowed to be missing at the end of an entry: the pyads test server leaves out the last zero.
    fn text(&mut self, len: usize) -> Result<String, String> {
        let s = self.take(len)?;
        let out = String::from_utf8_lossy(s).into_owned();
        if self.at < self.b.len() {
            self.at += 1;
        }
        Ok(out)
    }

    fn rest(&self) -> usize {
        self.b.len() - self.at
    }
}

/// The next entry's bytes (its length field included) and what follows it.
fn split_entry(data: &[u8], min: usize) -> Result<(&[u8], &[u8]), String> {
    if data.len() < 4 {
        return Err("the table ends inside an entry".into());
    }
    let len = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    if len < min || len > data.len() {
        return Err(format!("an entry says it is {len} bytes: {} remain, at least {min} are needed", data.len()));
    }
    Ok((&data[..len], &data[len..]))
}

const SYMBOL_HEADER: usize = 30;
const TYPE_HEADER: usize = 42;

/// The symbol table (`SYMBOL_UPLOAD`). At most `max` entries.
pub fn parse_symbols(data: &[u8], max: usize) -> Result<Vec<Symbol>, String> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let (entry, next) = split_entry(rest, SYMBOL_HEADER)?;
        if out.len() >= max {
            return Err(format!("the symbol table has more than {max} entries"));
        }
        let mut c = Cursor { b: entry, at: 4 };
        let group = c.u32()?;
        let offset = c.u32()?;
        let size = c.u32()?;
        let base = c.u32()?;
        let flags = u32::from(c.u16()?);
        let _array_dim = c.u16()?;
        let (name_len, type_len, comment_len) = (usize::from(c.u16()?), usize::from(c.u16()?), usize::from(c.u16()?));
        let name = c.text(name_len)?;
        let type_name = c.text(type_len)?;
        let comment = if comment_len <= c.rest() { c.text(comment_len)? } else { String::new() };
        out.push(Symbol { name, type_name, comment, group, offset, size, base, flags });
        rest = next;
    }
    Ok(out)
}

fn parse_type_entry(entry: &[u8], depth: u32) -> Result<TypeInfo, String> {
    let mut c = Cursor { b: entry, at: 4 };
    let _version = c.u32()?;
    let _hash = c.u32()?;
    let _type_hash = c.u32()?;
    let size = c.u32()?;
    let offset = c.u32()?;
    let base = c.u32()?;
    let flags = c.u32()?;
    let (name_len, type_len, comment_len) = (usize::from(c.u16()?), usize::from(c.u16()?), usize::from(c.u16()?));
    let (dims, subs) = (usize::from(c.u16()?), usize::from(c.u16()?));
    let name = c.text(name_len)?;
    let type_name = c.text(type_len)?;
    let comment = c.text(comment_len)?;
    let mut array = Vec::with_capacity(dims.min(8));
    for _ in 0..dims {
        let lower = c.i32()?;
        let count = c.u32()?;
        array.push(Dim { lower, count });
    }
    let mut fields = Vec::new();
    if subs > 0 {
        if depth > 0 {
            return Err("a member of a structure has members of its own".into());
        }
        for _ in 0..subs {
            let tail = &entry[c.at..];
            let (sub, _) = split_entry(tail, TYPE_HEADER)?;
            fields.push(parse_type_entry(sub, depth + 1)?);
            c.at += sub.len();
        }
    }
    Ok(TypeInfo {
        name,
        type_name,
        comment,
        size,
        offset: if depth > 0 && offset != u32::MAX {
            Some(offset)
        } else if depth > 0 {
            None
        } else {
            Some(0)
        },
        base,
        flags,
        dims: array,
        fields,
    })
}

/// The data type table (`DATATYPE_UPLOAD`). At most `max` entries.
pub fn parse_types(data: &[u8], max: usize) -> Result<Vec<TypeInfo>, String> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let (entry, next) = split_entry(rest, TYPE_HEADER)?;
        if out.len() >= max {
            return Err(format!("the data type table has more than {max} entries"));
        }
        out.push(parse_type_entry(entry, 0)?);
        rest = next;
    }
    Ok(out)
}

/// The sizes `SYMBOL_UPLOAD_INFO2` reports: `(symbols, symbol table bytes, data types, data type table bytes)`.
pub fn parse_upload_info(data: &[u8]) -> Result<(u32, u32, u32, u32), String> {
    if data.len() < 16 {
        return Err(format!("the symbol upload info has {} bytes, 16 are needed", data.len()));
    }
    let u = |i: usize| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
    Ok((u(0), u(4), u(8), u(12)))
}

// ------------------------------------------------------------------------------------------------------ the table

/// A name the IEC type name says is a base type, for the data that the PLC reports as a compound type.
pub fn base_from_name(type_name: &str) -> u32 {
    let n = type_name.trim().to_ascii_uppercase();
    let n = n.split('(').next().unwrap_or("").trim();
    match n {
        "BOOL" => adst::BIT,
        "BYTE" | "USINT" => adst::UINT8,
        "SINT" => adst::INT8,
        "WORD" | "UINT" => adst::UINT16,
        "INT" => adst::INT16,
        "DWORD" | "UDINT" | "TIME" | "TIME_OF_DAY" | "TOD" | "DATE" | "DATE_AND_TIME" | "DT" => adst::UINT32,
        "DINT" => adst::INT32,
        "LWORD" | "ULINT" | "LTIME" => adst::UINT64,
        "LINT" => adst::INT64,
        "REAL" => adst::REAL32,
        "LREAL" => adst::REAL64,
        "STRING" => adst::STRING,
        "WSTRING" => adst::WSTRING,
        _ => adst::BIGTYPE,
    }
}

/// A variable or a part of one: where it is and what it is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub group: u32,
    pub offset: u32,
    /// Bytes of the whole thing (all elements of an array).
    pub size: u32,
    pub type_name: String,
    pub base: u32,
    pub flags: u32,
    pub comment: String,
    /// The dimensions still to be indexed (an array's own).
    pub dims: Vec<Dim>,
    /// The type of one element, when `dims` is not empty.
    pub element: String,
}

/// What a place is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A value of this ADS data type.
    Value(u32),
    Structure,
    Array,
    /// Reads as nothing: a pointer, reference, interface or a type this driver does not decode.
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// No such variable: the text names what was looked for.
    NotFound(String),
    /// The path goes into a structure or an array and the data type table is not loaded.
    NeedTypes,
    /// The variable exists but the path does not fit it (no such member, an index out of range, not an array).
    Invalid(String),
}

#[derive(Debug, Default)]
pub struct SymbolTable {
    pub symbols: Vec<Symbol>,
    by_name: HashMap<String, usize>,
    /// `None` until the data type table was uploaded.
    types: Option<HashMap<String, TypeInfo>>,
}

fn key(s: &str) -> String {
    s.to_lowercase()
}

impl SymbolTable {
    pub fn new(symbols: Vec<Symbol>) -> Self {
        let mut by_name = HashMap::with_capacity(symbols.len());
        for (i, s) in symbols.iter().enumerate() {
            by_name.entry(key(&s.name)).or_insert(i);
        }
        SymbolTable { symbols, by_name, types: None }
    }

    pub fn set_types(&mut self, types: Vec<TypeInfo>) {
        let mut map = HashMap::with_capacity(types.len());
        for t in types {
            map.entry(key(&t.name)).or_insert(t);
        }
        self.types = Some(map);
    }

    pub fn has_types(&self) -> bool {
        self.types.is_some()
    }

    pub fn symbol(&self, name: &str) -> Option<&Symbol> {
        self.by_name.get(&key(name)).map(|i| &self.symbols[*i])
    }

    fn type_of(&self, name: &str) -> Option<&TypeInfo> {
        self.types.as_ref()?.get(&key(name))
    }

    /// The element type of an array type: what the table says it is made of, else what its name says (`ARRAY [0..9]
    /// OF REAL`).
    fn element_name(&self, array_type: &TypeInfo) -> String {
        if !array_type.type_name.is_empty() {
            return array_type.type_name.clone();
        }
        let upper = array_type.name.to_ascii_uppercase();
        match upper.rfind(" OF ") {
            Some(at) => array_type.name[at + 4..].trim().to_string(),
            None => String::new(),
        }
    }

    /// The place of a symbol, shaped by its type when the data type table is there.
    pub fn place_of(&self, s: &Symbol) -> Place {
        let mut p = Place {
            group: s.group,
            offset: s.offset,
            size: s.size,
            type_name: s.type_name.clone(),
            base: s.base,
            flags: s.flags,
            comment: s.comment.clone(),
            dims: Vec::new(),
            element: String::new(),
        };
        self.shape(&mut p, None);
        p
    }

    /// Fill in the array dimensions and the effective base type of `p` from the type table. `own` are the dimensions
    /// a member record carries itself (its `type_name` is then the element type).
    fn shape(&self, p: &mut Place, own: Option<(&[Dim], &str)>) {
        match own {
            Some((dims, element)) if !dims.is_empty() => {
                p.dims = dims.to_vec();
                p.element = element.to_string();
            }
            _ => {
                if let Some(t) = self.type_of(&p.type_name) {
                    if !t.dims.is_empty() {
                        p.dims = t.dims.clone();
                        p.element = self.element_name(t);
                    }
                    if p.base == adst::BIGTYPE || p.base == adst::VOID {
                        // an alias or an enumeration: follow it to a base type
                        if t.base != adst::BIGTYPE && t.base != adst::VOID {
                            p.base = t.base;
                        }
                    }
                }
            }
        }
        if (p.base == adst::BIGTYPE || p.base == adst::VOID) && p.dims.is_empty() {
            let named = base_from_name(&p.type_name);
            if named != adst::BIGTYPE {
                p.base = named;
            }
        }
    }

    pub fn kind(&self, p: &Place) -> Kind {
        if p.flags & (FLAG_REFERENCE | FLAG_ITF_PTR) != 0 {
            return Kind::Unreadable;
        }
        if !p.dims.is_empty() {
            return Kind::Array;
        }
        match p.base {
            adst::BIGTYPE | adst::VOID => {
                if self.type_of(&p.type_name).is_some_and(|t| !t.fields.is_empty()) {
                    Kind::Structure
                } else if self.types.is_none() && !p.type_name.is_empty() {
                    // the type table is not loaded: a compound type cannot be told from a structure
                    Kind::Structure
                } else {
                    Kind::Unreadable
                }
            }
            adst::REAL80 => Kind::Unreadable,
            b => Kind::Value(b),
        }
    }

    /// The member of a structure.
    pub fn member(&self, p: &Place, name: &str) -> Result<Place, ResolveError> {
        if self.types.is_none() {
            return Err(ResolveError::NeedTypes);
        }
        let t = self.type_of(&p.type_name).filter(|t| !t.fields.is_empty() && p.dims.is_empty()).ok_or_else(|| {
            ResolveError::Invalid(format!("{} is not a structure: it has no member {name}", p.type_name))
        })?;
        let f = t
            .fields
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| ResolveError::Invalid(format!("{} has no member {name}", p.type_name)))?;
        let at = f.offset.ok_or_else(|| {
            ResolveError::Invalid(format!(
                "the member {name} is placed elsewhere in memory (AT %): address it by its own symbol"
            ))
        })?;
        let mut m = Place {
            group: p.group,
            offset: p.offset.saturating_add(at),
            size: f.size,
            type_name: f.type_name.clone(),
            base: f.base,
            flags: f.flags,
            comment: f.comment.clone(),
            dims: Vec::new(),
            element: String::new(),
        };
        self.shape(&mut m, Some((&f.dims, &f.type_name)));
        Ok(m)
    }

    /// The members of a structure, in the type's order.
    pub fn members(&self, p: &Place) -> Vec<(String, Place)> {
        let Some(t) = self.type_of(&p.type_name).filter(|t| !t.fields.is_empty() && p.dims.is_empty()) else {
            return Vec::new();
        };
        t.fields.iter().filter_map(|f| self.member(p, &f.name).ok().map(|m| (f.name.clone(), m))).collect()
    }

    fn element_size(p: &Place) -> Option<u32> {
        let total: u64 = p.dims.iter().map(|d| u64::from(d.count)).product();
        (total > 0).then(|| u32::try_from(u64::from(p.size) / total).ok()).flatten()
    }

    /// One element of an array. `ix` has one index per dimension.
    pub fn element(&self, p: &Place, ix: &[i64]) -> Result<Place, ResolveError> {
        if p.dims.is_empty() {
            return Err(ResolveError::Invalid(format!("{} is not an array", p.type_name)));
        }
        if ix.len() != p.dims.len() {
            return Err(ResolveError::Invalid(format!(
                "{} has {} dimension(s), {} index(es) given",
                p.type_name,
                p.dims.len(),
                ix.len()
            )));
        }
        let size = Self::element_size(p).ok_or_else(|| ResolveError::Invalid("an array without elements".into()))?;
        let mut linear: u64 = 0;
        for (d, i) in p.dims.iter().zip(ix) {
            let rel = i64::from(d.lower)
                .checked_neg()
                .and_then(|l| i.checked_add(l))
                .filter(|r| (0..i64::from(d.count)).contains(r));
            let Some(rel) = rel else {
                return Err(ResolveError::Invalid(format!(
                    "index {i} is outside {}..{}",
                    d.lower,
                    i64::from(d.lower) + i64::from(d.count) - 1
                )));
            };
            linear = linear * u64::from(d.count) + rel as u64;
        }
        let at = linear * u64::from(size);
        let offset =
            u32::try_from(u64::from(p.offset) + at).map_err(|_| ResolveError::Invalid("offset out of range".into()))?;
        let element = p.element.clone();
        let mut e = Place {
            group: p.group,
            offset,
            size,
            type_name: element,
            base: base_from_name(&p.element),
            flags: p.flags,
            comment: String::new(),
            dims: Vec::new(),
            element: String::new(),
        };
        if let Some(t) = self.type_of(&e.type_name) {
            e.base = if t.base != adst::BIGTYPE && t.base != adst::VOID { t.base } else { e.base };
        }
        self.shape(&mut e, None);
        Ok(e)
    }

    /// The elements of an array in memory order, at most `max` of them, with their indexes.
    pub fn elements(&self, p: &Place, max: usize) -> Vec<(Vec<i64>, Place)> {
        let mut out = Vec::new();
        let total: u64 = p.dims.iter().map(|d| u64::from(d.count)).product();
        let mut counter = vec![0i64; p.dims.len()];
        for _ in 0..total.min(max as u64) {
            let ix: Vec<i64> = counter.iter().zip(&p.dims).map(|(c, d)| c + i64::from(d.lower)).collect();
            if let Ok(e) = self.element(p, &ix) {
                out.push((ix, e));
            }
            // advance, the last dimension fastest
            for k in (0..counter.len()).rev() {
                counter[k] += 1;
                if counter[k] < i64::from(p.dims[k].count) {
                    break;
                }
                counter[k] = 0;
            }
        }
        out
    }

    /// The place a path names: the longest run of leading names that is a symbol, then members and indexes.
    pub fn resolve(&self, parts: &[Part]) -> Result<Place, ResolveError> {
        let names = parts.iter().take_while(|p| matches!(p, Part::Name(_))).count();
        let joined = |k: usize| -> String {
            parts[..k]
                .iter()
                .filter_map(|p| if let Part::Name(n) = p { Some(n.as_str()) } else { None })
                .collect::<Vec<_>>()
                .join(".")
        };
        let mut found = None;
        for k in (1..=names).rev() {
            let name = joined(k);
            let alt = name.strip_prefix('.').map(str::to_string);
            let symbol = self.symbol(&name).or_else(|| alt.as_deref().and_then(|a| self.symbol(a)));
            if let Some(s) = symbol {
                found = Some((s, k));
                break;
            }
        }
        let Some((symbol, used)) = found else {
            return Err(ResolveError::NotFound(joined(names.max(1))));
        };
        let mut place = self.place_of(symbol);
        for part in &parts[used..] {
            place = match part {
                Part::Name(n) => self.member(&place, n)?,
                Part::Index(ix) => {
                    if !place.dims.is_empty() && self.types.is_none() {
                        return Err(ResolveError::NeedTypes);
                    }
                    self.element(&place, ix)?
                }
            };
        }
        Ok(place)
    }

    /// Does resolving this path need the data type table (a member or an index after the symbol)?
    pub fn needs_types(&self, parts: &[Part]) -> bool {
        let names = parts.iter().take_while(|p| matches!(p, Part::Name(_))).count();
        for k in (1..=names).rev() {
            let name: String = parts[..k]
                .iter()
                .filter_map(|p| if let Part::Name(n) = p { Some(n.as_str()) } else { None })
                .collect::<Vec<_>>()
                .join(".");
            let alt = name.strip_prefix('.').map(str::to_string);
            if self.symbol(&name).is_some() || alt.as_deref().is_some_and(|a| self.symbol(a).is_some()) {
                return k < parts.len();
            }
        }
        false
    }
}

// ------------------------------------------------------------------------------------------------------------ tests

#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;

    fn le32(v: u32) -> [u8; 4] {
        v.to_le_bytes()
    }

    pub fn symbol_entry(
        name: &str,
        type_name: &str,
        group: u32,
        offset: u32,
        size: u32,
        base: u32,
        comment: &str,
    ) -> Vec<u8> {
        let len = SYMBOL_HEADER + name.len() + 1 + type_name.len() + 1 + comment.len() + 1;
        let mut e = Vec::new();
        for v in [len as u32, group, offset, size, base] {
            e.extend_from_slice(&le32(v));
        }
        e.extend_from_slice(&0u16.to_le_bytes());
        e.extend_from_slice(&0u16.to_le_bytes());
        for l in [name.len(), type_name.len(), comment.len()] {
            e.extend_from_slice(&(l as u16).to_le_bytes());
        }
        for s in [name, type_name, comment] {
            e.extend_from_slice(s.as_bytes());
            e.push(0);
        }
        e
    }

    pub fn type_entry(
        name: &str,
        type_name: &str,
        size: u32,
        offset: u32,
        base: u32,
        dims: &[(i32, u32)],
        subs: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut body = Vec::new();
        for l in [name.len(), type_name.len(), 0usize, dims.len(), subs.len()] {
            body.extend_from_slice(&(l as u16).to_le_bytes());
        }
        for s in [name, type_name, ""] {
            body.extend_from_slice(s.as_bytes());
            body.push(0);
        }
        for (lo, n) in dims {
            body.extend_from_slice(&lo.to_le_bytes());
            body.extend_from_slice(&le32(*n));
        }
        for s in subs {
            body.extend_from_slice(s);
        }
        let len = 4 + 4 * 7 + body.len();
        let mut e = Vec::new();
        e.extend_from_slice(&le32(len as u32));
        e.extend_from_slice(&le32(1)); // version
        e.extend_from_slice(&le32(0)); // hash
        e.extend_from_slice(&le32(0)); // type hash
        for v in [size, offset, base, 0] {
            e.extend_from_slice(&le32(v));
        }
        e.extend_from_slice(&body);
        e
    }

    /// `MAIN.stPump : ST_Pump { rSpeed REAL @0, bOn BOOL @4, aTemp ARRAY[1..3] OF INT @6 }`, `MAIN.arr : ARRAY[0..3] OF REAL`.
    pub fn sample() -> SymbolTable {
        let mut data = Vec::new();
        data.extend(symbol_entry("MAIN.nCount", "UDINT", 0x4040, 0, 4, adst::UINT32, "a counter"));
        data.extend(symbol_entry("MAIN.stPump", "ST_Pump", 0x4040, 16, 12, adst::BIGTYPE, ""));
        data.extend(symbol_entry("MAIN.arr", "ARRAY [0..3] OF REAL", 0x4040, 32, 16, adst::BIGTYPE, ""));
        data.extend(symbol_entry("GVL.sName", "STRING(20)", 0x4040, 64, 21, adst::STRING, ""));
        let mut table = SymbolTable::new(parse_symbols(&data, 100).unwrap());
        let field =
            |n: &str, t: &str, size, off, base, dims: &[(i32, u32)]| type_entry(n, t, size, off, base, dims, &[]);
        let mut types = Vec::new();
        types.extend(type_entry(
            "ST_Pump",
            "",
            12,
            0,
            adst::BIGTYPE,
            &[],
            &[
                field("rSpeed", "REAL", 4, 0, adst::REAL32, &[]),
                field("bOn", "BOOL", 1, 4, adst::BIT, &[]),
                field("aTemp", "INT", 6, 6, adst::INT16, &[(1, 3)]),
            ],
        ));
        types.extend(type_entry("ARRAY [0..3] OF REAL", "REAL", 16, 0, adst::BIGTYPE, &[(0, 4)], &[]));
        table.set_types(parse_types(&types, 100).unwrap());
        table
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::*;
    use super::*;

    fn names(path: &str) -> Vec<Part> {
        match crate::address::parse_ads_address(path).unwrap().target {
            crate::address::Target::Symbol { parts } => parts,
            _ => panic!(),
        }
    }

    #[test]
    fn symbols_and_types_decode() {
        let t = sample();
        assert_eq!(t.symbols.len(), 4);
        let s = t.symbol("main.ncount").unwrap();
        assert_eq!((s.group, s.offset, s.size, s.base, s.comment.as_str()), (0x4040, 0, 4, adst::UINT32, "a counter"));
        assert!(t.has_types());
    }

    #[test]
    fn names_resolve_to_places() {
        let t = sample();
        let p = t.resolve(&names("MAIN.nCount")).unwrap();
        assert_eq!((p.group, p.offset, p.size, t.kind(&p)), (0x4040, 0, 4, Kind::Value(adst::UINT32)));
        let p = t.resolve(&names("main.stpump.rspeed")).unwrap();
        assert_eq!((p.offset, p.size, t.kind(&p)), (16, 4, Kind::Value(adst::REAL32)));
        let p = t.resolve(&names("MAIN.stPump.bOn")).unwrap();
        assert_eq!((p.offset, t.kind(&p)), (20, Kind::Value(adst::BIT)));
        let p = t.resolve(&names("MAIN.stPump.aTemp[2]")).unwrap();
        assert_eq!((p.offset, p.size, t.kind(&p)), (16 + 6 + 2, 2, Kind::Value(adst::INT16)));
        let p = t.resolve(&names("MAIN.arr[3]")).unwrap();
        assert_eq!((p.offset, p.size, t.kind(&p)), (32 + 12, 4, Kind::Value(adst::REAL32)));
        assert_eq!(t.kind(&t.resolve(&names("MAIN.stPump")).unwrap()), Kind::Structure);
        assert_eq!(t.kind(&t.resolve(&names("MAIN.arr")).unwrap()), Kind::Array);
        assert_eq!(t.resolve(&names("GVL.sName")).unwrap().size, 21);
    }

    #[test]
    fn a_path_that_does_not_fit_is_said_why() {
        let t = sample();
        assert!(
            matches!(t.resolve(&names("MAIN.nCount.x")), Err(ResolveError::Invalid(_))),
            "member of a non-structure"
        );
        assert!(
            matches!(t.resolve(&names("MAIN.stPump.nope")), Err(ResolveError::Invalid(m)) if m.contains("no member nope"))
        );
        assert!(
            matches!(t.resolve(&names("MAIN.arr[4]")), Err(ResolveError::Invalid(m)) if m.contains("outside 0..3"))
        );
        assert!(matches!(t.resolve(&names("MAIN.arr[0,1]")), Err(ResolveError::Invalid(_))));
        assert!(matches!(t.resolve(&names("MAIN.nCount[0]")), Err(ResolveError::Invalid(_))));
        assert!(matches!(t.resolve(&names("Other.x")), Err(ResolveError::NotFound(_))));
        // without the data type table a member needs it
        let mut bare = SymbolTable::new(t.symbols.clone());
        assert!(bare.needs_types(&names("MAIN.stPump.rSpeed")));
        assert!(!bare.needs_types(&names("MAIN.nCount")));
        assert_eq!(bare.resolve(&names("MAIN.stPump.rSpeed")), Err(ResolveError::NeedTypes));
        assert!(bare.resolve(&names("MAIN.nCount")).is_ok());
        bare.set_types(Vec::new());
        assert!(matches!(bare.resolve(&names("MAIN.stPump.rSpeed")), Err(ResolveError::Invalid(_))));
    }

    #[test]
    fn members_and_elements_list_in_order() {
        let t = sample();
        let st = t.resolve(&names("MAIN.stPump")).unwrap();
        let m: Vec<(String, u32)> = t.members(&st).into_iter().map(|(n, p)| (n, p.offset)).collect();
        assert_eq!(m, [("rSpeed".to_string(), 16), ("bOn".to_string(), 20), ("aTemp".to_string(), 22)]);
        let arr = t.resolve(&names("MAIN.arr")).unwrap();
        let e: Vec<(Vec<i64>, u32)> = t.elements(&arr, 100).into_iter().map(|(i, p)| (i, p.offset)).collect();
        assert_eq!(e, [(vec![0], 32), (vec![1], 36), (vec![2], 40), (vec![3], 44)]);
        assert_eq!(t.elements(&arr, 2).len(), 2);
    }

    #[test]
    fn two_dimensions_are_row_major() {
        let mut data = symbol_entry("MAIN.m", "ARRAY [1..2, 0..2] OF INT", 0x4040, 100, 12, adst::BIGTYPE, "");
        data.extend(symbol_entry("MAIN.x", "INT", 0x4040, 0, 2, adst::INT16, ""));
        let mut t = SymbolTable::new(parse_symbols(&data, 10).unwrap());
        t.set_types(
            parse_types(
                &type_entry("ARRAY [1..2, 0..2] OF INT", "INT", 12, 0, adst::BIGTYPE, &[(1, 2), (0, 3)], &[]),
                10,
            )
            .unwrap(),
        );
        let p = t.resolve(&names("MAIN.m[2,1]")).unwrap();
        assert_eq!(p.offset, 100 + (3 + 1) * 2);
        let all = t.elements(&t.resolve(&names("MAIN.m")).unwrap(), 100);
        assert_eq!(all.len(), 6);
        assert_eq!(all[4].0, vec![2, 1]);
        assert_eq!(all[4].1.offset, 108);
    }

    #[test]
    fn a_damaged_table_is_an_error() {
        let good = symbol_entry("A", "INT", 1, 2, 2, adst::INT16, "");
        assert!(parse_symbols(&good, 10).is_ok());
        assert!(parse_symbols(&good[..good.len() - 5], 10).is_err(), "cut off");
        let mut lies = good.clone();
        lies[0..4].copy_from_slice(&1_000_000u32.to_le_bytes());
        assert!(parse_symbols(&lies, 10).is_err(), "a length longer than the table");
        let mut small = good.clone();
        small[0..4].copy_from_slice(&8u32.to_le_bytes());
        assert!(parse_symbols(&small, 10).is_err(), "a length shorter than the header");
        let mut names_too_long = good.clone();
        names_too_long[24..26].copy_from_slice(&5000u16.to_le_bytes());
        assert!(parse_symbols(&names_too_long, 10).is_err(), "a name longer than the entry");
        assert!(parse_symbols(&[good.clone(), good.clone()].concat(), 1).is_err(), "more entries than allowed");
        assert!(parse_symbols(&[1, 2], 10).is_err());
        // no panic on any prefix or any single byte changed
        let ty =
            type_entry("T", "", 4, 0, adst::BIGTYPE, &[(0, 2)], &[type_entry("f", "INT", 2, 0, adst::INT16, &[], &[])]);
        for n in 0..ty.len() {
            let _ = parse_types(&ty[..n], 10);
            let mut c = ty.clone();
            c[n] = c[n].wrapping_add(0x55);
            let _ = parse_types(&c, 10);
            let mut c = good.clone();
            if n < c.len() {
                c[n] = c[n].wrapping_add(0x55);
                let _ = parse_symbols(&c, 10);
            }
        }
    }

    #[test]
    fn upload_info_has_four_counts() {
        let mut d = Vec::new();
        for v in [3u32, 300, 2, 200, 0, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        assert_eq!(parse_upload_info(&d), Ok((3, 300, 2, 200)));
        assert!(parse_upload_info(&d[..12]).is_err());
    }

    #[test]
    fn iec_names_give_base_types() {
        assert_eq!(base_from_name("DINT"), adst::INT32);
        assert_eq!(base_from_name("STRING(80)"), adst::STRING);
        assert_eq!(base_from_name("time"), adst::UINT32);
        assert_eq!(base_from_name("ST_Pump"), adst::BIGTYPE);
    }
}

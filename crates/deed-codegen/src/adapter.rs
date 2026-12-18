//! The canonical ABI adapters, for the values that do not cross unchanged.
//!
//! [`crate::component`] wraps a core module in a component, and until now it
//! could only do that for exports whose values are the same value on both
//! sides: a number is an `s64` and a boolean is a `bool`, so lifting one is a
//! declaration. Anything wider than a word was refused, and
//! `design/decisions/2026-08-09-a-component-for-what-crosses-unchanged.md`
//! named the missing piece: `cabi_realloc` and the two halves of a string.
//!
//! This is that piece. A component's caller passes a string as a pointer and
//! a length into memory it asked the callee to allocate, and takes one back
//! through a return area the callee allocates. This backend passes a single
//! address to a header of two words followed by the bytes. Neither side is
//! going to change, so something has to stand between them, and that is what
//! is written here: a wrapper per export that takes the boundary's shape,
//! converts, calls the function the compiler already emitted, and converts
//! back.
//!
//! Two things this does not do, both on purpose.
//!
//! It does not touch the module the compiler produced. The wrappers are
//! appended, so every function keeps the index it had and every export keeps
//! the name it had; `deed build` and `deed build --component` still describe
//! one compiler. What goes inside the component is that module with more
//! functions in it, not a different one.
//!
//! And it does not free anything. `cabi_realloc` is the bump pointer every
//! other allocation in a compiled module already uses, which means a host that
//! calls a component in a loop grows its memory in a loop.
//! `design/decisions/2026-07-31-compiled-memory-reclamation.md` is the open
//! question that covers it, and it covers the whole backend rather than this
//! corner of it.

use crate::layout;
use crate::runtime::{TEXT, allocate, count_to, string_room};
use crate::wasm::{Func, FuncType, Ins, Module, ValType};

/// What the canonical ABI calls the allocator a component's caller uses.
///
/// The name is not a choice. A host lowering a string into a component looks
/// for this export by this spelling, so a module that spells it differently
/// gets a caller that cannot hand it anything.
pub const REALLOC: &str = "cabi_realloc";

/// What one exported value looks like on the boundary.
///
/// A primitive that is already the same value on both sides needs no
/// adapter. Everything else is either crossed by a canonical ABI shape
/// (`List`, `Record`, `Variant`) whose fields and elements are converted by
/// the wrapper, or is `Text`, whose bytes and character count differ between
/// the two layouts. Names are the WIT names assigned when the interface is
/// generated, so a record or choice appears in the component under the name
/// the `.wit` file uses.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Cross {
    /// `bool`. One core `i32`, zero or one, the same value on both sides.
    Bool,
    /// `s64`. One core `i64`, the same value on both sides.
    Signed64,
    /// `string`. Two core `i32`s going in, a pointer to two more coming back,
    /// and UTF-8 bytes in the module's own memory either way.
    Text,
    /// `list<T>`. Two core `i32`s going in, a pointer to two more coming
    /// back, and elements laid out in canonical memory order.
    List(Box<Cross>),
    /// A record with fields in declaration order.
    Record {
        name: String,
        fields: Vec<(String, Cross)>,
    },
    /// A choice: an ordered list of cases, each with at most one payload on
    /// the boundary but any number of Deed fields internally. A case with
    /// more than one field is written as an auxiliary record named
    /// `<variant>-<case>` in WIT, the same shape `generate_wit` prints.
    Variant { name: String, cases: Vec<CaseCross> },
}

/// One case of a [`Cross::Variant`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CaseCross {
    pub name: String,
    pub fields: Vec<(String, Cross)>,
}

impl Cross {
    /// The component model's byte for a primitive value type.
    ///
    /// `None` for anything with a shape of its own: those are defined types
    /// in the component type section and referred to by index.
    pub(crate) fn primitive_byte(&self) -> Option<u8> {
        match self {
            Cross::Bool => Some(0x7f),
            Cross::Signed64 => Some(0x78),
            Cross::Text => Some(0x73),
            Cross::List(_) | Cross::Record { .. } | Cross::Variant { .. } => None,
        }
    }

    /// Whether a value of this type is the same value on both sides.
    ///
    /// The whole of what "needs an adapter" means. An export where every
    /// answer here is `true` is lifted with no options and no wrapper, which
    /// is what keeps the components that worked before byte for byte what
    /// they were.
    pub fn crosses_unchanged(&self) -> bool {
        matches!(self, Cross::Bool | Cross::Signed64)
    }

    /// Whether this type, or anything inside it, is a named record or choice
    /// that needs a component type definition plus a naming type import.
    pub(crate) fn contains_named(&self) -> bool {
        match self {
            Cross::Record { .. } | Cross::Variant { .. } => true,
            Cross::List(elem) => elem.contains_named(),
            _ => false,
        }
    }

    /// The canonical ABI flat core types a value of this type presents.
    ///
    /// A scalar is one core value; strings and lists are a pointer and a
    /// length; a record concatenates its fields; a variant is an `i32`
    /// discriminant followed by the element-wise join of every case's payload
    /// flat types. `i64` wins over `i32` wherever any case needs it.
    pub(crate) fn flat(&self) -> Vec<ValType> {
        match self {
            Cross::Bool => vec![ValType::I32],
            Cross::Signed64 => vec![ValType::I64],
            Cross::Text | Cross::List(_) => vec![ValType::I32, ValType::I32],
            Cross::Record { fields, .. } => {
                let mut flat = Vec::new();
                for (_, ty) in fields {
                    flat.extend(ty.flat());
                }
                flat
            }
            Cross::Variant { cases, .. } => {
                let mut flat = vec![ValType::I32];
                flat.extend(variant_payload_flat(cases));
                flat
            }
        }
    }

    /// Byte size of this type in canonical component memory.
    pub(crate) fn canonical_size(&self) -> usize {
        match self {
            Cross::Bool => 1,
            Cross::Signed64 => 8,
            Cross::Text | Cross::List(_) => 8,
            Cross::Record { fields, .. } => record_layout(fields).1,
            Cross::Variant { cases, .. } => variant_layout(cases).size,
        }
    }

    /// Byte alignment of this type in canonical component memory.
    pub(crate) fn canonical_align(&self) -> usize {
        match self {
            Cross::Bool => 1,
            Cross::Signed64 => 8,
            Cross::Text | Cross::List(_) => 4,
            Cross::Record { fields, .. } => record_layout(fields).2,
            Cross::Variant { cases, .. } => variant_layout(cases).max_align.max(1),
        }
    }

    /// The stride between consecutive elements in a canonical list.
    fn element_stride(&self) -> usize {
        align_up(self.canonical_size(), self.canonical_align().max(1))
    }
}

fn internal_val_type(cross: &Cross) -> ValType {
    if matches!(cross, Cross::Bool) {
        ValType::I32
    } else {
        ValType::I64
    }
}

fn align_up(n: usize, a: usize) -> usize {
    if a <= 1 { n } else { (n + a - 1) & !(a - 1) }
}

/// The byte width of a canonical variant discriminant: one, two or four.
fn discriminant_size(cases: usize) -> usize {
    if cases <= 0x100 {
        1
    } else if cases <= 0x1_0000 {
        2
    } else {
        4
    }
}

/// Field offsets, aligned byte size and overall alignment of a canonical
/// record.
fn record_layout(fields: &[(String, Cross)]) -> (Vec<usize>, usize, usize) {
    let mut offsets = Vec::with_capacity(fields.len());
    let mut offset = 0;
    let mut align = 1;
    for (_, ty) in fields {
        let field_align = ty.canonical_align();
        offset = align_up(offset, field_align);
        offsets.push(offset);
        offset += ty.canonical_size();
        align = align.max(field_align);
    }
    (offsets, align_up(offset, align), align)
}

/// Canonical layout of one variant case's payload.
///
/// No fields is no payload; one field is that value; more than one is the
/// auxiliary record WIT names and lays out as a record. Internal variant
/// storage still writes the fields inline after the tag, which is why the
/// conversion keeps the case's field list rather than collapsing it here.
fn case_layout(fields: &[(String, Cross)]) -> (usize, usize) {
    match fields {
        [] => (0, 1),
        [(_, ty)] => (ty.canonical_size(), ty.canonical_align()),
        _ => {
            let (_, size, align) = record_layout(fields);
            (size, align)
        }
    }
}

fn case_field_offsets(fields: &[(String, Cross)]) -> Vec<usize> {
    match fields {
        [] => Vec::new(),
        [(_, _)] => vec![0],
        _ => record_layout(fields).0,
    }
}

struct VariantLayout {
    ds: usize,
    max_align: usize,
    payload_offset: usize,
    size: usize,
}

fn variant_layout(cases: &[CaseCross]) -> VariantLayout {
    let ds = discriminant_size(cases.len());
    let max_align = cases
        .iter()
        .map(|case| case_layout(&case.fields).1)
        .max()
        .unwrap_or(1)
        .max(1);
    let payload_offset = align_up(ds, max_align);
    let max_payload = cases
        .iter()
        .map(|case| case_layout(&case.fields).0)
        .max()
        .unwrap_or(0);
    VariantLayout {
        ds,
        max_align,
        payload_offset,
        size: align_up(payload_offset + max_payload, max_align),
    }
}

/// The joined flat payload types of a variant, after its discriminant.
fn variant_payload_flat(cases: &[CaseCross]) -> Vec<ValType> {
    let mut joined: Vec<ValType> = Vec::new();
    for case in cases {
        let mut flat = Vec::new();
        for (_, ty) in &case.fields {
            flat.extend(ty.flat());
        }
        let len = joined.len().max(flat.len());
        let mut next = Vec::with_capacity(len);
        for at in 0..len {
            let widened = matches!(joined.get(at), Some(ValType::I64))
                || matches!(flat.get(at), Some(ValType::I64));
            next.push(if widened { ValType::I64 } else { ValType::I32 });
        }
        joined = next;
    }
    joined
}

/// Whether a function with these boundary types needs an adapter and the
/// memory option.
///
/// Any value that does not cross unchanged needs one. A function whose
/// flattened parameters exceed [`MAX_FLAT_PARAMS`] also needs one even when
/// every type is a scalar, because the canonical ABI then passes a pointer
/// into memory and the compiled core function expects separate values.
pub(crate) fn needs_adapter(params: &[Cross], result: Option<&Cross>) -> bool {
    params.iter().any(|param| !param.crosses_unchanged())
        || result.is_some_and(|one| !one.crosses_unchanged())
        || params.iter().map(|param| param.flat().len()).sum::<usize>() > MAX_FLAT_PARAMS
}

/// One export the adapters have to stand in front of.
pub struct Crossing<'a> {
    /// The name the core module exports the compiled function under.
    pub name: &'a str,
    pub params: &'a [Cross],
    pub result: Option<Cross>,
}

/// What [`adapt`] added, so the component encoder can name it.
pub struct Added {
    /// The export name of each wrapper, in the order the crossings were given,
    /// or `None` where the export needed no wrapper.
    pub wrappers: Vec<Option<String>>,
}

/// Appends the adapters `crossings` need, and says what it added.
///
/// Returns `None` when nothing needed one, which is the case every component
/// this backend could already write is in. That is not an optimisation: a
/// component with no adapters lifts with no options, and a lift with options
/// naming a memory it does not use would be describing a boundary that is not
/// there.
pub fn adapt(module: &mut Module, crossings: &[Crossing<'_>]) -> Option<Added> {
    let needed: Vec<bool> = crossings
        .iter()
        .map(|one| needs_adapter(one.params, one.result.as_ref()))
        .collect();
    if !needed.iter().any(|one| *one) {
        return None;
    }

    let (ty, locals, body) = realloc();
    let type_index = module.intern_type(ty);
    let index = module.add_func(Func {
        type_index,
        locals,
        body,
    });
    module.export(REALLOC, index);
    module.names.push((index, REALLOC.to_string()));

    let mut wrappers = Vec::new();
    for (one, needed) in crossings.iter().zip(needed) {
        if !needed {
            wrappers.push(None);
            continue;
        }
        let called = module
            .exports
            .iter()
            .find(|(name, _)| name == one.name)
            .map(|(_, index)| *index)
            .expect("a crossing names an export of the module it is adapting");
        let (ty, locals, body) = wrapper(called, one);
        let type_index = module.intern_type(ty);
        let index = module.add_func(Func {
            type_index,
            locals,
            body,
        });
        // A Deed name cannot hold a full stop, so this collides with nothing a
        // program could have exported.
        let name = format!("{}.lift", one.name);
        module.export(name.clone(), index);
        module.names.push((index, name.clone()));
        wrappers.push(Some(name));
    }

    Some(Added { wrappers })
}

/// `cabi_realloc(original, held, align, wanted) -> address`.
///
/// The four arguments the canonical ABI gives an allocator: what was there,
/// how big it was, what alignment the caller needs, and how much it wants
/// now. A host calls it with a null and a zero to ask for room, which is the
/// only shape a string parameter uses.
///
/// The bump pointer every other allocation in a compiled module uses answers
/// all four, and hands back a word-aligned address, so nothing here has to
/// know about alignment beyond refusing to promise more than it has.
fn realloc() -> (FuncType, Vec<ValType>, Vec<Ins>) {
    const ORIGINAL: u32 = 0;
    const HELD: u32 = 1;
    const ALIGN: u32 = 2;
    const WANTED: u32 = 3;
    const OUT: u32 = 4;
    const I: u32 = 5;

    let mut body = vec![
        // An alignment this cannot promise is a wrong answer rather than a
        // slow one, and a wrong answer here is a value read at the wrong
        // address rather than an error anybody sees.
        Ins::LocalGet(ALIGN),
        Ins::I32Const(layout::WORD as i32),
        Ins::I32GtS,
        Ins::If {
            result: None,
            then: vec![Ins::Unreachable],
            otherwise: Vec::new(),
        },
        // Nothing was there, so there is nothing to keep, whatever the caller
        // said about how much of it there was.
        Ins::LocalGet(ORIGINAL),
        Ins::I32Eqz,
        Ins::If {
            result: None,
            then: vec![Ins::I32Const(0), Ins::LocalSet(HELD)],
            otherwise: Vec::new(),
        },
    ];
    body.extend(allocate(OUT, |ins| ins.extend(word_room(WANTED))));
    // What survives a move is the smaller of the two sizes. Growing keeps all
    // of it; shrinking keeps as much as still fits.
    body.extend([
        Ins::LocalGet(HELD),
        Ins::LocalGet(WANTED),
        Ins::I32GtS,
        Ins::If {
            result: None,
            then: vec![Ins::LocalGet(WANTED), Ins::LocalSet(HELD)],
            otherwise: Vec::new(),
        },
    ]);
    body.extend(count_to(
        I,
        HELD,
        vec![
            Ins::LocalGet(OUT),
            Ins::LocalGet(I),
            Ins::I32Add,
            Ins::LocalGet(ORIGINAL),
            Ins::LocalGet(I),
            Ins::I32Add,
            Ins::I32Load8U(0),
            Ins::I32Store8(0),
        ],
    ));
    body.extend([Ins::LocalGet(OUT), Ins::Return]);

    (
        FuncType {
            params: vec![ValType::I32, ValType::I32, ValType::I32, ValType::I32],
            results: vec![ValType::I32],
        },
        vec![ValType::I32, ValType::I32],
        body,
    )
}

/// `MAX_FLAT_PARAMS` from the canonical ABI: above this many flattened core
/// values the caller passes one `i32` pointer to the canonical memory layout
/// of all the parameters instead.
const MAX_FLAT_PARAMS: usize = 16;

/// A cursor through the core flat values of one parameter or nested payload.
struct Cursor<'a> {
    actual: &'a [ValType],
    /// Wasm local index of `actual[0]`.
    base: u32,
    pos: usize,
}

/// Code generator for one wrapper.
///
/// Everything is local based: each lifted value lands in a fresh wasm local
/// before it is stored or passed on. That costs locals but keeps the stack
/// clean around recursive conversions, and wasm locals are cheap.
struct Gen {
    code: Vec<Ins>,
    params: u32,
    locals: Vec<ValType>,
}

impl Gen {
    fn new(params: u32) -> Self {
        Gen {
            code: Vec::new(),
            params,
            locals: Vec::new(),
        }
    }

    fn local(&mut self, ty: ValType) -> u32 {
        let at = self.params + self.locals.len() as u32;
        self.locals.push(ty);
        at
    }

    fn i32_local(&mut self) -> u32 {
        self.local(ValType::I32)
    }

    fn i64_local(&mut self) -> u32 {
        self.local(ValType::I64)
    }

    fn emit(&mut self, ins: Ins) {
        self.code.push(ins);
    }

    /// Runs `body` with a fresh instruction buffer and hands back what it
    /// emitted, keeping locals allocated in the same wrapper.
    fn nested(&mut self, body: impl FnOnce(&mut Self)) -> Vec<Ins> {
        let saved = std::mem::take(&mut self.code);
        body(self);
        std::mem::replace(&mut self.code, saved)
    }

    /// Allocates `size` bytes from the module's bump heap, returning both the
    /// `i32` address and its `i64` value.
    ///
    /// Every allocation is rounded up to a word. The bump pointer is the
    /// module's allocator state as well as this wrapper's scratch space, and
    /// a canonical list of booleans or a return area for a small record can
    /// have a byte size that is not a multiple of eight; leaving the bump
    /// pointer unaligned breaks a later `cabi_realloc` call from the host.
    fn alloc_bytes(&mut self, size: Vec<Ins>) -> (u32, u32) {
        let raw = self.i64_local();
        let addr32 = self.i32_local();
        let mut rounded = size;
        rounded.extend([
            Ins::LocalSet(raw),
            Ins::LocalGet(raw),
            Ins::I64Const(layout::WORD as i64),
            Ins::LocalGet(raw),
            Ins::I64Const(layout::WORD as i64),
            Ins::I64RemS,
            Ins::I64Sub,
            Ins::I64Const(layout::WORD as i64),
            Ins::I64RemS,
            Ins::I64Add,
        ]);
        self.code
            .extend(allocate(addr32, |ins| ins.extend(rounded)));
        let addr64 = self.i64_local();
        self.code.extend([
            Ins::LocalGet(addr32),
            Ins::I64ExtendI32S,
            Ins::LocalSet(addr64),
        ]);
        (addr32, addr64)
    }

    fn alloc_const(&mut self, bytes: usize) -> (u32, u32) {
        self.alloc_bytes(vec![Ins::I64Const(bytes as i64)])
    }

    fn push_as_i64(&mut self, cross: &Cross, local: u32) {
        self.emit(Ins::LocalGet(local));
        if matches!(cross, Cross::Bool) {
            self.emit(Ins::I64ExtendI32S);
        }
    }

    fn store_internal_word(&mut self, block64: u32, word: usize, cross: &Cross, value: u32) {
        self.emit(Ins::LocalGet(block64));
        self.emit(Ins::I32WrapI64);
        self.push_as_i64(cross, value);
        self.emit(Ins::I64Store((word as u32) * layout::WORD));
    }

    fn load_internal_word(&mut self, block64: u32, word: usize, cross: &Cross) -> u32 {
        let out = self.local(internal_val_type(cross));
        self.emit(Ins::LocalGet(block64));
        self.emit(Ins::I32WrapI64);
        self.emit(Ins::I64Load((word as u32) * layout::WORD));
        if matches!(cross, Cross::Bool) {
            self.emit(Ins::I32WrapI64);
        }
        self.emit(Ins::LocalSet(out));
        out
    }

    /// Reads one core flat value from the cursor into a local of `want`,
    /// narrowing a slot another variant widened.
    fn read_slot(&mut self, cursor: &mut Cursor<'_>, want: ValType) -> u32 {
        let actual = cursor.actual[cursor.pos];
        let out = self.local(want);
        self.emit(Ins::LocalGet(cursor.base + cursor.pos as u32));
        match (actual, want) {
            (ValType::I32, ValType::I64) => self.emit(Ins::I64ExtendI32S),
            (ValType::I64, ValType::I32) => self.emit(Ins::I32WrapI64),
            _ => {}
        }
        self.emit(Ins::LocalSet(out));
        cursor.pos += 1;
        out
    }

    /// Runs `body` for `counter` from zero while `counter < limit`.
    fn count_to(&mut self, counter: u32, limit: u32, body: impl FnOnce(&mut Self)) {
        let mut inner = vec![
            Ins::LocalGet(counter),
            Ins::LocalGet(limit),
            Ins::I32GeS,
            Ins::BrIf(1),
        ];
        inner.extend(self.nested(body));
        inner.extend([
            Ins::LocalGet(counter),
            Ins::I32Const(1),
            Ins::I32Add,
            Ins::LocalSet(counter),
            Ins::Br(0),
        ]);
        self.code.extend([
            Ins::I32Const(0),
            Ins::LocalSet(counter),
            Ins::Block {
                result: None,
                body: vec![Ins::Loop {
                    result: None,
                    body: inner,
                }],
            },
        ]);
    }

    fn lower_text_locals(&mut self, pointer: u32, length: u32) -> u32 {
        let into = self.i32_local();
        let counter = self.i32_local();
        let characters = self.i32_local();
        self.code
            .extend(lower_text(pointer, length, into, counter, characters));
        let out = self.i64_local();
        self.code
            .extend([Ins::LocalGet(into), Ins::I64ExtendI32S, Ins::LocalSet(out)]);
        out
    }

    /// Builds the module's internal list from a canonical pointer and count.
    fn lower_list_locals(&mut self, element: &Cross, pointer: u32, count: u32) -> u32 {
        let stride = element.element_stride() as i32;
        let list_size = vec![
            Ins::LocalGet(count),
            Ins::I64ExtendI32S,
            Ins::I64Const(1),
            Ins::I64Add,
            Ins::I64Const(layout::WORD as i64),
            Ins::I64Mul,
        ];
        let (list32, list64) = self.alloc_bytes(list_size);
        self.code.extend([
            Ins::LocalGet(list32),
            Ins::LocalGet(count),
            Ins::I64ExtendI32S,
            Ins::I64Store(0),
        ]);
        let index = self.i32_local();
        self.count_to(index, count, |g| {
            let element_addr = g.i32_local();
            g.code.extend([
                Ins::LocalGet(pointer),
                Ins::LocalGet(index),
                Ins::I32Const(stride),
                Ins::I32Mul,
                Ins::I32Add,
                Ins::LocalSet(element_addr),
            ]);
            let value = g.lift_at(element, element_addr, 0);
            g.code.extend([
                Ins::LocalGet(list32),
                Ins::LocalGet(index),
                Ins::I32Const(layout::WORD as i32),
                Ins::I32Mul,
                Ins::I32Add,
            ]);
            g.push_as_i64(element, value);
            g.emit(Ins::I64Store(layout::WORD));
        });
        list64
    }

    /// Lifts one value from the core flat argument slot cursor.
    fn lift(&mut self, cross: &Cross, cursor: &mut Cursor<'_>) -> u32 {
        match cross {
            Cross::Bool => self.read_slot(cursor, ValType::I32),
            Cross::Signed64 => self.read_slot(cursor, ValType::I64),
            Cross::Text => {
                let pointer = self.read_slot(cursor, ValType::I32);
                let length = self.read_slot(cursor, ValType::I32);
                self.lower_text_locals(pointer, length)
            }
            Cross::List(element) => {
                let pointer = self.read_slot(cursor, ValType::I32);
                let count = self.read_slot(cursor, ValType::I32);
                self.lower_list_locals(element, pointer, count)
            }
            Cross::Record { fields, .. } => {
                let (_, block64) = self.alloc_const(fields.len() * layout::WORD as usize);
                for (at, (_, ty)) in fields.iter().enumerate() {
                    let value = self.lift(ty, cursor);
                    self.store_internal_word(block64, at, ty, value);
                }
                block64
            }
            Cross::Variant { cases, .. } => self.lift_variant_flat(cases, cursor),
        }
    }

    fn lift_variant_flat(&mut self, cases: &[CaseCross], cursor: &mut Cursor<'_>) -> u32 {
        let payload_len = variant_payload_flat(cases).len();
        let start_base = cursor.base;
        let disc = self.read_slot(cursor, ValType::I32);
        let payload_start = cursor.pos;
        let payload_actual: Vec<ValType> = if payload_len == 0 {
            Vec::new()
        } else {
            cursor.actual[payload_start..payload_start + payload_len].to_vec()
        };
        let payload_base = start_base + payload_start as u32;

        let tagged = cases.len() > 1;
        let tag_words = usize::from(tagged);
        let max_fields = cases
            .iter()
            .map(|case| case.fields.len())
            .max()
            .unwrap_or(0);
        let words = (tag_words + max_fields).max(1);
        let (block32, block64) = self.alloc_const(words * layout::WORD as usize);
        let _ = block32;
        if tagged {
            self.code.extend([
                Ins::LocalGet(block64),
                Ins::I32WrapI64,
                Ins::LocalGet(disc),
                Ins::I64ExtendI32S,
                Ins::I64Store(0),
            ]);
        }
        self.validate_discriminant(disc, cases.len());

        let out = self.i64_local();
        for (case_at, case) in cases.iter().enumerate() {
            let branch = self.nested(|g| {
                let mut child = Cursor {
                    actual: &payload_actual,
                    base: payload_base,
                    pos: 0,
                };
                for (field_at, (_, ty)) in case.fields.iter().enumerate() {
                    let value = g.lift(ty, &mut child);
                    g.store_internal_word(block64, tag_words + field_at, ty, value);
                }
                g.code.extend([Ins::LocalGet(block64), Ins::LocalSet(out)]);
            });
            self.code.extend([
                Ins::LocalGet(disc),
                Ins::I32Const(case_at as i32),
                Ins::I32Eq,
                Ins::If {
                    result: None,
                    then: branch,
                    otherwise: Vec::new(),
                },
            ]);
        }
        cursor.pos = payload_start + payload_len;
        out
    }

    fn validate_discriminant(&mut self, disc: u32, cases: usize) {
        self.code.extend([
            Ins::LocalGet(disc),
            Ins::I32Const(0),
            Ins::I32LtS,
            Ins::LocalGet(disc),
            Ins::I32Const(cases as i32),
            Ins::I32GeS,
            Ins::I32Or,
            Ins::If {
                result: None,
                then: vec![Ins::Unreachable],
                otherwise: Vec::new(),
            },
        ]);
    }

    /// Lifts one value from canonical memory at `addr + offset`.
    fn lift_at(&mut self, cross: &Cross, addr: u32, offset: u32) -> u32 {
        match cross {
            Cross::Bool => {
                let out = self.i32_local();
                self.code.extend([
                    Ins::LocalGet(addr),
                    Ins::I32Load8U(offset),
                    Ins::LocalSet(out),
                ]);
                out
            }
            Cross::Signed64 => {
                let out = self.i64_local();
                self.code.extend([
                    Ins::LocalGet(addr),
                    Ins::I64Load(offset),
                    Ins::LocalSet(out),
                ]);
                out
            }
            Cross::Text => {
                let pointer = self.i32_local();
                let length = self.i32_local();
                self.code.extend([
                    Ins::LocalGet(addr),
                    Ins::I32Load(offset),
                    Ins::LocalSet(pointer),
                    Ins::LocalGet(addr),
                    Ins::I32Load(offset + 4),
                    Ins::LocalSet(length),
                ]);
                self.lower_text_locals(pointer, length)
            }
            Cross::List(element) => {
                let pointer = self.i32_local();
                let count = self.i32_local();
                self.code.extend([
                    Ins::LocalGet(addr),
                    Ins::I32Load(offset),
                    Ins::LocalSet(pointer),
                    Ins::LocalGet(addr),
                    Ins::I32Load(offset + 4),
                    Ins::LocalSet(count),
                ]);
                self.lower_list_locals(element, pointer, count)
            }
            Cross::Record { fields, .. } => {
                let (_, block64) = self.alloc_const(fields.len() * layout::WORD as usize);
                let (offsets, _, _) = record_layout(fields);
                for (at, ((_, ty), field_offset)) in fields.iter().zip(offsets).enumerate() {
                    let value = self.lift_at(ty, addr, offset + field_offset as u32);
                    self.store_internal_word(block64, at, ty, value);
                }
                block64
            }
            Cross::Variant { cases, .. } => self.lift_variant_at(cases, addr, offset),
        }
    }

    fn read_discriminant_memory(&mut self, addr: u32, offset: u32, cases: usize) -> u32 {
        let out = self.i32_local();
        match discriminant_size(cases) {
            1 => self.code.extend([
                Ins::LocalGet(addr),
                Ins::I32Load8U(offset),
                Ins::LocalSet(out),
            ]),
            2 => self.code.extend([
                Ins::LocalGet(addr),
                Ins::I32Load8U(offset),
                Ins::LocalGet(addr),
                Ins::I32Load8U(offset + 1),
                Ins::I32Const(256),
                Ins::I32Mul,
                Ins::I32Add,
                Ins::LocalSet(out),
            ]),
            _ => self.code.extend([
                Ins::LocalGet(addr),
                Ins::I32Load(offset),
                Ins::LocalSet(out),
            ]),
        }
        out
    }

    fn lift_variant_at(&mut self, cases: &[CaseCross], addr: u32, offset: u32) -> u32 {
        let layout = variant_layout(cases);
        let disc = self.read_discriminant_memory(addr, offset, cases.len());
        self.validate_discriminant(disc, cases.len());
        let tagged = cases.len() > 1;
        let tag_words = usize::from(tagged);
        let max_fields = cases
            .iter()
            .map(|case| case.fields.len())
            .max()
            .unwrap_or(0);
        let words = (tag_words + max_fields).max(1);
        let (_, block64) = self.alloc_const(words * layout::WORD as usize);
        if tagged {
            self.code.extend([
                Ins::LocalGet(block64),
                Ins::I32WrapI64,
                Ins::LocalGet(disc),
                Ins::I64ExtendI32S,
                Ins::I64Store(0),
            ]);
        }
        let out = self.i64_local();
        for (case_at, case) in cases.iter().enumerate() {
            let branch = self.nested(|g| {
                let offsets = case_field_offsets(&case.fields);
                for (field_at, ((_, ty), field_offset)) in
                    case.fields.iter().zip(offsets).enumerate()
                {
                    let value = g.lift_at(
                        ty,
                        addr,
                        offset + layout.payload_offset as u32 + field_offset as u32,
                    );
                    g.store_internal_word(block64, tag_words + field_at, ty, value);
                }
                g.code.extend([Ins::LocalGet(block64), Ins::LocalSet(out)]);
            });
            self.code.extend([
                Ins::LocalGet(disc),
                Ins::I32Const(case_at as i32),
                Ins::I32Eq,
                Ins::If {
                    result: None,
                    then: branch,
                    otherwise: Vec::new(),
                },
            ]);
        }
        out
    }

    fn load_list_element(&mut self, list64: u32, index: u32, element: &Cross) -> u32 {
        let out = self.local(internal_val_type(element));
        self.code.extend([
            Ins::LocalGet(list64),
            Ins::I32WrapI64,
            Ins::LocalGet(index),
            Ins::I32Const(layout::WORD as i32),
            Ins::I32Mul,
            Ins::I32Add,
            Ins::I64Load(layout::WORD),
        ]);
        if matches!(element, Cross::Bool) {
            self.emit(Ins::I32WrapI64);
        }
        self.emit(Ins::LocalSet(out));
        out
    }

    fn load_internal_tag(&mut self, block64: u32) -> u32 {
        let tag = self.i32_local();
        self.code.extend([
            Ins::LocalGet(block64),
            Ins::I32WrapI64,
            Ins::I64Load(0),
            Ins::I32WrapI64,
            Ins::LocalSet(tag),
        ]);
        tag
    }

    /// Writes an internal value into canonical component memory at
    /// `addr + offset`.
    fn store_at(&mut self, cross: &Cross, value: u32, addr: u32, offset: u32) {
        match cross {
            Cross::Bool => self.code.extend([
                Ins::LocalGet(addr),
                Ins::LocalGet(value),
                Ins::I32Store8(offset),
            ]),
            Cross::Signed64 => self.code.extend([
                Ins::LocalGet(addr),
                Ins::LocalGet(value),
                Ins::I64Store(offset),
            ]),
            Cross::Text => self.code.extend([
                Ins::LocalGet(addr),
                Ins::LocalGet(value),
                Ins::I32WrapI64,
                Ins::I32Const(TEXT as i32),
                Ins::I32Add,
                Ins::I32Store(offset),
                Ins::LocalGet(addr),
                Ins::LocalGet(value),
                Ins::I32WrapI64,
                Ins::I64Load(layout::WORD),
                Ins::I32WrapI64,
                Ins::I32Store(offset + 4),
            ]),
            Cross::List(element) => {
                let count = self.i32_local();
                self.code.extend([
                    Ins::LocalGet(value),
                    Ins::I32WrapI64,
                    Ins::I64Load(0),
                    Ins::I32WrapI64,
                    Ins::LocalSet(count),
                ]);
                if matches!(**element, Cross::Signed64) {
                    // The internal list's elements already have the canonical
                    // eight-byte layout, so the boundary can point straight at
                    // them instead of copying the spine.
                    self.code.extend([
                        Ins::LocalGet(addr),
                        Ins::LocalGet(value),
                        Ins::I32WrapI64,
                        Ins::I32Const(layout::WORD as i32),
                        Ins::I32Add,
                        Ins::I32Store(offset),
                        Ins::LocalGet(addr),
                        Ins::LocalGet(count),
                        Ins::I32Store(offset + 4),
                    ]);
                } else {
                    let stride = element.element_stride() as i32;
                    let (buffer, _) = self.alloc_bytes(vec![
                        Ins::LocalGet(count),
                        Ins::I64ExtendI32S,
                        Ins::I64Const(i64::from(stride)),
                        Ins::I64Mul,
                    ]);
                    self.code.extend([
                        Ins::LocalGet(addr),
                        Ins::LocalGet(buffer),
                        Ins::I32Store(offset),
                        Ins::LocalGet(addr),
                        Ins::LocalGet(count),
                        Ins::I32Store(offset + 4),
                    ]);
                    let index = self.i32_local();
                    self.count_to(index, count, |g| {
                        let element_addr = g.i32_local();
                        g.code.extend([
                            Ins::LocalGet(buffer),
                            Ins::LocalGet(index),
                            Ins::I32Const(stride),
                            Ins::I32Mul,
                            Ins::I32Add,
                            Ins::LocalSet(element_addr),
                        ]);
                        let item = g.load_list_element(value, index, element);
                        g.store_at(element, item, element_addr, 0);
                    });
                }
            }
            Cross::Record { fields, .. } => {
                let (offsets, _, _) = record_layout(fields);
                for (at, ((_, ty), field_offset)) in fields.iter().zip(offsets).enumerate() {
                    let item = self.load_internal_word(value, at, ty);
                    self.store_at(ty, item, addr, offset + field_offset as u32);
                }
            }
            Cross::Variant { cases, .. } => self.store_variant_at(cases, value, addr, offset),
        }
    }

    fn store_discriminant_memory(&mut self, disc: u32, addr: u32, offset: u32, ds: usize) {
        match ds {
            1 => self.code.extend([
                Ins::LocalGet(addr),
                Ins::LocalGet(disc),
                Ins::I32Store8(offset),
            ]),
            2 => {
                self.code.extend([
                    Ins::LocalGet(addr),
                    Ins::LocalGet(disc),
                    Ins::I64ExtendI32S,
                    Ins::I64Const(256),
                    Ins::I64RemS,
                    Ins::I32WrapI64,
                    Ins::I32Store8(offset),
                    Ins::LocalGet(addr),
                    Ins::LocalGet(disc),
                    Ins::I64ExtendI32S,
                    Ins::I64Const(256),
                    Ins::I64DivS,
                    Ins::I32WrapI64,
                    Ins::I32Store8(offset + 1),
                ]);
            }
            _ => self.code.extend([
                Ins::LocalGet(addr),
                Ins::LocalGet(disc),
                Ins::I32Store(offset),
            ]),
        }
    }

    fn store_variant_at(&mut self, cases: &[CaseCross], value: u32, addr: u32, offset: u32) {
        let layout = variant_layout(cases);
        let tagged = cases.len() > 1;
        let tag_words = usize::from(tagged);
        let disc = if tagged {
            self.load_internal_tag(value)
        } else {
            let disc = self.i32_local();
            self.code.extend([Ins::I32Const(0), Ins::LocalSet(disc)]);
            disc
        };
        self.store_discriminant_memory(disc, addr, offset, layout.ds);
        if cases.len() == 1 {
            let case = &cases[0];
            let offsets = case_field_offsets(&case.fields);
            for (at, ((_, ty), field_offset)) in case.fields.iter().zip(offsets).enumerate() {
                let item = self.load_internal_word(value, tag_words + at, ty);
                self.store_at(
                    ty,
                    item,
                    addr,
                    offset + layout.payload_offset as u32 + field_offset as u32,
                );
            }
        } else {
            for (case_at, case) in cases.iter().enumerate() {
                let offsets = case_field_offsets(&case.fields);
                let branch = self.nested(|g| {
                    for (at, ((_, ty), field_offset)) in
                        case.fields.iter().zip(offsets.iter().copied()).enumerate()
                    {
                        let item = g.load_internal_word(value, tag_words + at, ty);
                        g.store_at(
                            ty,
                            item,
                            addr,
                            offset + layout.payload_offset as u32 + field_offset as u32,
                        );
                    }
                });
                self.code.extend([
                    Ins::LocalGet(disc),
                    Ins::I32Const(case_at as i32),
                    Ins::I32Eq,
                    Ins::If {
                        result: None,
                        then: branch,
                        otherwise: Vec::new(),
                    },
                ]);
            }
        }
    }

    /// Lowers an internal value whose canonical flat representation is one
    /// core value, returning the local holding that value.
    fn lower_single(&mut self, cross: &Cross, value: u32) -> u32 {
        match cross {
            Cross::Bool | Cross::Signed64 => value,
            Cross::Record { fields, .. } => {
                for (at, (_, ty)) in fields.iter().enumerate() {
                    if !ty.flat().is_empty() {
                        let field = self.load_internal_word(value, at, ty);
                        return self.lower_single(ty, field);
                    }
                }
                unreachable!("a record with one flat value has a field carrying it")
            }
            Cross::Variant { cases, .. } => {
                if cases.len() > 1 {
                    self.load_internal_tag(value)
                } else {
                    let disc = self.i32_local();
                    self.code.extend([Ins::I32Const(0), Ins::LocalSet(disc)]);
                    disc
                }
            }
            Cross::Text | Cross::List(_) => {
                unreachable!("text and lists have two flat values")
            }
        }
    }
}

/// The wrapper that stands in front of one export.
///
/// It takes the core signature the canonical ABI derives for the component
/// function: flattened parameters (or one pointer to their canonical memory
/// layout when they exceed [`MAX_FLAT_PARAMS`]), lifts each into the module's
/// own representation, calls the compiled export, and lowers the answer back
/// into a single flat result or a canonical memory return area.
fn wrapper(called: u32, one: &Crossing<'_>) -> (FuncType, Vec<ValType>, Vec<Ins>) {
    let mut flattened_params = Vec::new();
    let mut param_flats = Vec::new();
    for param in one.params {
        let flat = param.flat();
        param_flats.push(flat.clone());
        flattened_params.extend(flat);
    }
    let spilled = flattened_params.len() > MAX_FLAT_PARAMS;
    let core_params = if spilled {
        vec![ValType::I32]
    } else {
        flattened_params.clone()
    };
    let mut build = Gen::new(core_params.len() as u32);
    let mut internal_params = Vec::new();
    if spilled {
        // The pointer is the wrapper's only core parameter (local 0). Each
        // parameter sits in it aligned like a field of the canonical record
        // the canonical ABI lowers a long parameter list into.
        let mut offset = 0usize;
        for param in one.params {
            offset = align_up(offset, param.canonical_align());
            let local = build.lift_at(param, 0, offset as u32);
            internal_params.push(local);
            offset += param.canonical_size();
        }
    } else {
        let mut at = 0usize;
        for (index, param) in one.params.iter().enumerate() {
            let len = param_flats[index].len();
            let mut cursor = Cursor {
                actual: &flattened_params[at..at + len],
                base: at as u32,
                pos: 0,
            };
            let local = build.lift(param, &mut cursor);
            debug_assert_eq!(
                cursor.pos, len,
                "a lifted parameter consumes its flat slots"
            );
            internal_params.push(local);
            at += len;
        }
    }
    for local in &internal_params {
        build.emit(Ins::LocalGet(*local));
    }
    build.emit(Ins::Call(called));

    if let Some(result) = one.result.as_ref() {
        let answer = build.local(internal_val_type(result));
        build.emit(Ins::LocalSet(answer));
        let flat = result.flat();
        if flat.len() == 1 {
            let single = build.lower_single(result, answer);
            build.emit(Ins::LocalGet(single));
        } else if flat.len() > 1 {
            let size = result.canonical_size();
            let (area, _) = build.alloc_const(size);
            build.store_at(result, answer, area, 0);
            build.emit(Ins::LocalGet(area));
        }
    }
    build.emit(Ins::Return);

    let core_results = match one.result.as_ref() {
        None => Vec::new(),
        Some(result) => {
            let flat = result.flat();
            match flat.len() {
                0 => Vec::new(),
                1 => vec![flat[0]],
                _ => vec![ValType::I32],
            }
        }
    };
    (
        FuncType {
            params: core_params,
            results: core_results,
        },
        build.locals,
        build.code,
    )
}

/// Builds the value the module uses out of the pointer and length a caller
/// passed, leaving its address in `into`.
///
/// The character count is counted rather than carried, because the boundary
/// does not carry one: a caller says how many bytes there are and the layout
/// this backend uses says how many characters, and the only way from one to
/// the other is to look at the bytes. A byte begins a character unless it is
/// a UTF-8 continuation byte, which is the range from `0x80` to `0xbf`, so
/// the two comparisons below are exclusive and their sum is one or zero.
///
/// Two comparisons and an add rather than a mask: this backend's own runner
/// reads `i32.and` as the boolean operator the language has rather than the
/// bitwise one WebAssembly has, and nothing here may depend on which.
fn lower_text(pointer: u32, length: u32, into: u32, counter: u32, characters: u32) -> Vec<Ins> {
    let mut body = vec![Ins::I32Const(0), Ins::LocalSet(characters)];
    body.extend(count_to(
        counter,
        length,
        vec![
            Ins::LocalGet(characters),
            Ins::LocalGet(pointer),
            Ins::LocalGet(counter),
            Ins::I32Add,
            Ins::I32Load8U(0),
            Ins::I32Const(0x80),
            Ins::I32LtS,
            Ins::I32Add,
            Ins::LocalGet(pointer),
            Ins::LocalGet(counter),
            Ins::I32Add,
            Ins::I32Load8U(0),
            Ins::I32Const(0xc0),
            Ins::I32GeS,
            Ins::I32Add,
            Ins::LocalSet(characters),
        ],
    ));
    body.extend(allocate(into, |ins| ins.extend(string_room(length))));
    body.extend([
        Ins::LocalGet(into),
        Ins::LocalGet(characters),
        Ins::I64ExtendI32S,
        Ins::I64Store(0),
        Ins::LocalGet(into),
        Ins::LocalGet(length),
        Ins::I64ExtendI32S,
        Ins::I64Store(layout::WORD),
    ]);
    body.extend(count_to(
        counter,
        length,
        vec![
            Ins::LocalGet(into),
            Ins::I32Const(TEXT as i32),
            Ins::I32Add,
            Ins::LocalGet(counter),
            Ins::I32Add,
            Ins::LocalGet(pointer),
            Ins::LocalGet(counter),
            Ins::I32Add,
            Ins::I32Load8U(0),
            Ins::I32Store8(0),
        ],
    ));
    body
}

/// Pushes what `bytes` holds, rounded up so the next allocation starts on a
/// word.
///
/// A remainder rather than a mask, for the reason [`lower_text`] gives.
fn word_room(bytes: u32) -> Vec<Ins> {
    vec![
        Ins::LocalGet(bytes),
        Ins::I64ExtendI32S,
        Ins::I64Const(layout::WORD as i64),
        Ins::LocalGet(bytes),
        Ins::I64ExtendI32S,
        Ins::I64Const(layout::WORD as i64),
        Ins::I64RemS,
        Ins::I64Sub,
        Ins::I64Const(layout::WORD as i64),
        Ins::I64RemS,
        Ins::I64Add,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasm::{Func, FuncType, Module, ValType};

    /// A module exporting one function that takes an address and gives one
    /// back, which is what a compiled `fn greet(name: String) -> String` is.
    fn greeter() -> Module {
        let mut module = Module::new();
        module.memory_pages = Some(16);
        module.exported_memory = Some("memory".to_string());
        let ty = module.intern_type(FuncType {
            params: vec![ValType::I64],
            results: vec![ValType::I64],
        });
        let index = module.add_func(Func {
            type_index: ty,
            locals: vec![],
            body: vec![Ins::LocalGet(0)],
        });
        module.export("greet", index);
        module
    }

    fn text() -> Vec<Crossing<'static>> {
        vec![Crossing {
            name: "greet",
            params: &[Cross::Text],
            result: Some(Cross::Text),
        }]
    }

    /// The case that used to be everything: nothing needs an adapter, so
    /// nothing is added and the module is the one that came in.
    #[test]
    fn a_module_whose_values_all_cross_unchanged_is_left_alone() {
        let mut module = greeter();
        let before = module.clone();
        let added = adapt(
            &mut module,
            &[Crossing {
                name: "greet",
                params: &[Cross::Signed64],
                result: Some(Cross::Bool),
            }],
        );
        assert!(added.is_none());
        assert_eq!(module, before);
    }

    /// Text in either direction is enough on its own.
    ///
    /// An export taking a number and giving text back needs the allocator as
    /// much as one that takes text, and a check that asked for both would
    /// leave it without one.
    #[test]
    fn text_in_either_direction_is_enough_to_need_the_adapters() {
        for (params, result) in [
            (vec![Cross::Text], Some(Cross::Bool)),
            (vec![Cross::Signed64], Some(Cross::Text)),
            (vec![Cross::Text], None),
        ] {
            let mut module = greeter();
            let added = adapt(
                &mut module,
                &[Crossing {
                    name: "greet",
                    params: &params,
                    result: result.clone(),
                }],
            );
            let changed =
                added.is_some_and(|added| added.wrappers == vec![Some("greet.lift".to_string())]);
            assert!(changed, "{params:?} -> {result:?}");
        }
    }

    /// Every function the compiler emitted keeps its index, which is what
    /// makes the module inside a component the module beside it with more in
    /// it rather than a different one.
    #[test]
    fn the_wrappers_are_appended_and_move_nothing() {
        let mut module = greeter();
        let before = module.clone();
        adapt(&mut module, &text()).expect("text needs adapters");

        assert_eq!(module.funcs[..before.funcs.len()], before.funcs[..]);
        assert_eq!(module.exports[..before.exports.len()], before.exports[..]);
    }

    /// The allocator is exported under the name a caller looks for, and a
    /// wrapper under one no program could have taken.
    #[test]
    fn it_exports_the_allocator_and_a_wrapper_per_export_that_needs_one() {
        let mut module = greeter();
        let added = adapt(&mut module, &text()).expect("text needs adapters");

        let names: Vec<&str> = module
            .exports
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(names, vec!["greet", "cabi_realloc", "greet.lift"]);
        assert_eq!(added.wrappers, vec![Some("greet.lift".to_string())]);
    }

    /// An export that needs no wrapper does not get one even when another in
    /// the same module does, because a wrapper it does not need is a second
    /// path to the same answer for nothing.
    #[test]
    fn an_export_that_needs_no_wrapper_is_not_given_one() {
        let mut module = greeter();
        let ty = module.intern_type(FuncType {
            params: vec![ValType::I64],
            results: vec![ValType::I64],
        });
        let index = module.add_func(Func {
            type_index: ty,
            locals: vec![],
            body: vec![Ins::LocalGet(0)],
        });
        module.export("twice", index);

        let added = adapt(
            &mut module,
            &[
                Crossing {
                    name: "greet",
                    params: &[Cross::Text],
                    result: Some(Cross::Text),
                },
                Crossing {
                    name: "twice",
                    params: &[Cross::Signed64],
                    result: Some(Cross::Signed64),
                },
            ],
        )
        .expect("one of them needs adapters");

        assert_eq!(
            added.wrappers,
            vec![Some("greet.lift".to_string()), None],
            "the second export crosses unchanged"
        );
    }

    /// The wrapper's signature is the boundary's shape rather than the
    /// compiled function's: a string arrives as two values and comes back
    /// through one address.
    #[test]
    fn a_wrapper_takes_the_shape_the_boundary_has() {
        let mut module = greeter();
        adapt(&mut module, &text()).expect("text needs adapters");

        let wrapper = module.funcs.last().expect("a wrapper was added");
        let signature = &module.types[wrapper.type_index as usize];
        assert_eq!(signature.params, vec![ValType::I32, ValType::I32]);
        assert_eq!(signature.results, vec![ValType::I32]);
    }

    /// The bytes the format gives the primitives, and that an aggregate or
    /// list has no primitive byte of its own. Swapping them is a component
    /// that lies about what it takes.
    #[test]
    fn the_crossings_are_the_bytes_and_shapes_the_format_gives_them() {
        assert_eq!(Cross::Bool.primitive_byte(), Some(0x7f));
        assert_eq!(Cross::Signed64.primitive_byte(), Some(0x78));
        assert_eq!(Cross::Text.primitive_byte(), Some(0x73));

        let numbers = Cross::List(Box::new(Cross::Signed64));
        assert_eq!(numbers.primitive_byte(), None);
        assert!(!numbers.crosses_unchanged());
        let record = Cross::Record {
            name: "point".to_string(),
            fields: vec![("x".to_string(), Cross::Signed64)],
        };
        assert_eq!(record.primitive_byte(), None);
        assert!(record.contains_named());
        assert!(!record.crosses_unchanged());
        let variant = Cross::Variant {
            name: "shape".to_string(),
            cases: vec![CaseCross {
                name: "dot".to_string(),
                fields: Vec::new(),
            }],
        };
        assert_eq!(variant.primitive_byte(), None);
        assert!(variant.contains_named());
    }

    /// Which of them needs standing in front of, which is the question the
    /// whole module turns on.
    #[test]
    fn only_the_scalars_cross_unchanged() {
        assert!(Cross::Bool.crosses_unchanged());
        assert!(Cross::Signed64.crosses_unchanged());
        assert!(!Cross::Text.crosses_unchanged());
        assert!(!Cross::List(Box::new(Cross::Bool)).crosses_unchanged());
        let record = Cross::Record {
            name: "point".to_string(),
            fields: vec![("x".to_string(), Cross::Signed64)],
        };
        assert!(!record.crosses_unchanged());
    }

    /// The allocator grows the memory. A `cabi_realloc` that moved the bump
    /// pointer without growing is the bug `str_concat` had for two releases,
    /// and the caller writing into what it hands back is exactly the shape
    /// that hit it.
    #[test]
    fn the_allocator_grows_the_memory() {
        let (_, _, body) = realloc();
        let mut flat = Vec::new();
        flatten(&body, &mut flat);
        assert!(
            flat.contains(&Ins::MemoryGrow),
            "the allocator has to grow the memory it hands out"
        );
    }

    fn flatten(body: &[Ins], out: &mut Vec<Ins>) {
        for instruction in body {
            out.push(instruction.clone());
            match instruction {
                Ins::Block { body, .. } | Ins::Loop { body, .. } => flatten(body, out),
                Ins::If {
                    then, otherwise, ..
                } => {
                    flatten(then, out);
                    flatten(otherwise, out);
                }
                _ => {}
            }
        }
    }

    // -- what the wrappers do when they run ---------------------------------
    //
    // Everything above reads the module the adapters produced. None of it
    // notices a wrapper that reads its second parameter from the first slot,
    // and every one of those is a component that answers with somebody else's
    // text. So the rest of this runs them, through this backend's own runner,
    // by adding a function to the module that calls the wrapper and reports
    // what came back.

    /// Where a caller's bytes are put, and where the second string starts.
    const SOURCE: u32 = layout::HEAP_START;
    const OTHER: u32 = layout::HEAP_START + 64;
    /// Where the bump pointer starts, above both of them.
    const START: u32 = layout::HEAP_START + 128;

    /// A module holding two strings' bytes and one function standing in for a
    /// compiled one, under the name the crossings below use.
    fn standing_in(params: Vec<ValType>, results: Vec<ValType>, body: Vec<Ins>) -> Module {
        let mut module = Module::new();
        module.memory_pages = Some(16);
        module.exported_memory = Some("memory".to_string());
        module
            .data
            .push((layout::BUMP, i64::from(START).to_le_bytes().to_vec()));
        module.data.push((SOURCE, "dünya".as_bytes().to_vec()));
        module.data.push((OTHER, "second".as_bytes().to_vec()));
        let type_index = module.intern_type(FuncType { params, results });
        let index = module.add_func(Func {
            type_index,
            locals: vec![],
            body,
        });
        module.export("under_test", index);
        module
    }

    /// Adapts `module`, calls the wrapper with `args`, and hands back what
    /// `read` makes of the answer.
    fn answered(mut module: Module, crossing: Crossing<'_>, args: Vec<Ins>, read: Vec<Ins>) -> i64 {
        adapt(&mut module, &[crossing]).expect("something needed adapters");
        let lift = module
            .exports
            .iter()
            .find(|(name, _)| name == "under_test.lift")
            .expect("a wrapper was exported")
            .1;

        let type_index = module.intern_type(FuncType {
            params: vec![],
            results: vec![ValType::I64],
        });
        let mut body = args;
        body.push(Ins::Call(lift));
        body.extend(read);
        body.push(Ins::Return);
        let index = module.add_func(Func {
            type_index,
            locals: vec![ValType::I32],
            body,
        });
        module.export("ask", index);

        match crate::run::call(&module, "ask", &[]) {
            Ok(Some(crate::run::Value::I64(value))) => value,
            other => panic!("the wrapper did not answer: {other:?}"),
        }
    }

    /// What a caller passes for the first string. Five characters in six
    /// bytes, so a count taken from the wrong one is a different number.
    fn first() -> Vec<Ins> {
        vec![
            Ins::I32Const(SOURCE as i32),
            Ins::I32Const("dünya".len() as i32),
        ]
    }

    /// And for the second, which is six of each.
    fn second() -> Vec<Ins> {
        vec![Ins::I32Const(OTHER as i32), Ins::I32Const(6)]
    }

    /// How many bytes the return area says came back.
    fn bytes_back() -> Vec<Ins> {
        vec![
            Ins::LocalSet(0),
            Ins::LocalGet(0),
            Ins::I32Load(4),
            Ins::I64ExtendI32S,
        ]
    }

    /// How many characters the value behind the return area carries.
    fn characters_back() -> Vec<Ins> {
        vec![
            Ins::LocalSet(0),
            Ins::LocalGet(0),
            Ins::I32Load(0),
            Ins::I32Const(TEXT as i32),
            Ins::I32Sub,
            Ins::I64Load(0),
        ]
    }

    /// The byte at `at` of what came back.
    fn byte_back(at: i32) -> Vec<Ins> {
        vec![
            Ins::LocalSet(0),
            Ins::LocalGet(0),
            Ins::I32Load(0),
            Ins::I32Const(at),
            Ins::I32Add,
            Ins::I32Load8U(0),
            Ins::I64ExtendI32S,
        ]
    }

    /// A function taking one address and giving it straight back, which is
    /// what a compiled `fn greet(name: String) -> String` that changed nothing
    /// would be.
    fn echoing() -> Module {
        standing_in(
            vec![ValType::I64],
            vec![ValType::I64],
            vec![Ins::LocalGet(0), Ins::Return],
        )
    }

    fn one_string() -> Crossing<'static> {
        Crossing {
            name: "under_test",
            params: &[Cross::Text],
            result: Some(Cross::Text),
        }
    }

    /// The byte count crosses, the character count is worked out, and the
    /// bytes are copied rather than pointed at.
    ///
    /// `dünya` is five characters in six bytes, so a wrapper that carried the
    /// byte count into the character slot answers six here and is right about
    /// every ASCII string ever tested.
    #[test]
    fn a_string_arrives_with_its_bytes_and_its_character_count() {
        assert_eq!(
            answered(echoing(), one_string(), first(), bytes_back()),
            6,
            "six bytes"
        );
        assert_eq!(
            answered(echoing(), one_string(), first(), characters_back()),
            5,
            "five characters"
        );
        assert_eq!(
            answered(echoing(), one_string(), first(), byte_back(0)),
            i64::from(b'd')
        );
        assert_eq!(
            answered(echoing(), one_string(), first(), byte_back(5)),
            i64::from(b'a'),
            "the last byte is copied too"
        );
    }

    /// An empty string is a length of zero and a pointer nothing reads, and
    /// the loops that count and copy have to run zero times rather than once.
    #[test]
    fn an_empty_string_crosses_as_an_empty_string() {
        let none = vec![Ins::I32Const(SOURCE as i32), Ins::I32Const(0)];
        assert_eq!(
            answered(echoing(), one_string(), none.clone(), bytes_back()),
            0
        );
        assert_eq!(
            answered(echoing(), one_string(), none, characters_back()),
            0
        );
    }

    /// A string that is not the first parameter is read from the slots it is
    /// actually in.
    ///
    /// A wrapper reading fixed slots is right about `greet(name)` and hands
    /// the compiled function a number where it wants an address here.
    #[test]
    fn a_string_among_other_parameters_is_read_from_its_own_slots() {
        let mixed = Crossing {
            name: "under_test",
            params: &[Cross::Signed64, Cross::Text, Cross::Bool],
            result: Some(Cross::Text),
        };
        // Takes a number, an address and a boolean, and gives back the
        // address, so what comes out is the string if it landed in slot one.
        let module = standing_in(
            vec![ValType::I64, ValType::I64, ValType::I32],
            vec![ValType::I64],
            vec![Ins::LocalGet(1), Ins::Return],
        );
        let mut args = vec![Ins::I64Const(11)];
        args.extend(first());
        args.push(Ins::I32Const(1));

        assert_eq!(
            answered(module, mixed, args, characters_back()),
            5,
            "the string came back, so it went in where the function looks"
        );
    }

    /// And the values around it land where they belong too.
    ///
    /// The same shape, with the compiled function reporting the number and the
    /// boolean instead of the text, because a wrapper that got the string
    /// right can still have pushed the other two in the wrong order.
    #[test]
    fn the_values_around_a_string_land_where_they_belong() {
        let mixed = Crossing {
            name: "under_test",
            params: &[Cross::Signed64, Cross::Text, Cross::Bool],
            result: Some(Cross::Signed64),
        };
        let module = standing_in(
            vec![ValType::I64, ValType::I64, ValType::I32],
            vec![ValType::I64],
            vec![
                Ins::LocalGet(0),
                Ins::I64Const(10),
                Ins::I64Mul,
                Ins::LocalGet(2),
                Ins::I64ExtendI32S,
                Ins::I64Add,
                Ins::Return,
            ],
        );
        let mut args = vec![Ins::I64Const(11)];
        args.extend(first());
        args.push(Ins::I32Const(1));

        assert_eq!(answered(module, mixed, args, Vec::new()), 111);
    }

    /// Two strings at once are two values, not one written over the other.
    #[test]
    fn two_strings_do_not_overwrite_each_other() {
        let both = || Crossing {
            name: "under_test",
            params: &[Cross::Text, Cross::Text],
            result: Some(Cross::Text),
        };
        let giving_back = |slot: u32| {
            standing_in(
                vec![ValType::I64, ValType::I64],
                vec![ValType::I64],
                vec![Ins::LocalGet(slot), Ins::Return],
            )
        };
        let mut args = first();
        args.extend(second());

        assert_eq!(
            answered(giving_back(0), both(), args.clone(), characters_back()),
            5,
            "the first is still the first"
        );
        assert_eq!(
            answered(giving_back(1), both(), args.clone(), characters_back()),
            6,
            "and the second is still the second"
        );
        assert_eq!(
            answered(giving_back(1), both(), args.clone(), byte_back(0)),
            i64::from(b's'),
            "the second one's bytes are the second one's"
        );
        // The second value built has to go somewhere no parameter is, and a
        // slot chosen by counting the wrong way lands on the length the caller
        // passed. The character count survives that, because it is counted
        // before the slot is written; the byte count is the length itself, and
        // is what comes back wrong.
        assert_eq!(
            answered(giving_back(1), both(), args, bytes_back()),
            6,
            "and its length is its own"
        );
    }

    /// A result that is not text needs no return area, and the string going
    /// the other way still crosses.
    #[test]
    fn a_string_going_only_one_way_still_crosses() {
        let counting = Crossing {
            name: "under_test",
            params: &[Cross::Text],
            result: Some(Cross::Signed64),
        };
        // Reads the character count out of the value the wrapper built.
        let module = standing_in(
            vec![ValType::I64],
            vec![ValType::I64],
            vec![
                Ins::LocalGet(0),
                Ins::I32WrapI64,
                Ins::I64Load(0),
                Ins::Return,
            ],
        );
        assert_eq!(answered(module, counting, first(), Vec::new()), 5);
    }

    /// The allocator hands out room and moves on, which is the whole of what a
    /// caller lowering a string needs from it.
    #[test]
    fn the_allocator_hands_out_room_and_moves_on() {
        let mut module = echoing();
        adapt(&mut module, &[one_string()]).expect("adapters");
        let realloc = module
            .exports
            .iter()
            .find(|(name, _)| name == REALLOC)
            .expect("the allocator is exported")
            .1;

        let type_index = module.intern_type(FuncType {
            params: vec![],
            results: vec![ValType::I64],
        });
        let index = module.add_func(Func {
            type_index,
            locals: vec![],
            body: vec![
                // Ask twice, and give back the distance between the answers.
                Ins::I32Const(0),
                Ins::I32Const(0),
                Ins::I32Const(1),
                Ins::I32Const(9),
                Ins::Call(realloc),
                Ins::I32Const(0),
                Ins::I32Const(0),
                Ins::I32Const(1),
                Ins::I32Const(9),
                Ins::Call(realloc),
                Ins::I32Sub,
                Ins::I64ExtendI32S,
                Ins::Return,
            ],
        });
        module.export("twice", index);

        assert_eq!(
            crate::run::call(&module, "twice", &[]),
            Ok(Some(crate::run::Value::I64(-16))),
            "nine bytes rounded up to two words, and the second answer is above the first"
        );
    }

    /// And it keeps what was already there when a caller asks it to move
    /// something, which is the half of `cabi_realloc` that is not allocation.
    #[test]
    fn the_allocator_keeps_what_was_there() {
        let mut module = echoing();
        adapt(&mut module, &[one_string()]).expect("adapters");
        let realloc = module
            .exports
            .iter()
            .find(|(name, _)| name == REALLOC)
            .expect("the allocator is exported")
            .1;

        let type_index = module.intern_type(FuncType {
            params: vec![],
            results: vec![ValType::I64],
        });
        let index = module.add_func(Func {
            type_index,
            locals: vec![ValType::I32],
            body: vec![
                // Room for one byte, written into, then asked to grow.
                Ins::I32Const(0),
                Ins::I32Const(0),
                Ins::I32Const(1),
                Ins::I32Const(1),
                Ins::Call(realloc),
                Ins::LocalTee(0),
                Ins::I32Const(42),
                Ins::I32Store8(0),
                Ins::LocalGet(0),
                Ins::I32Const(1),
                Ins::I32Const(1),
                Ins::I32Const(32),
                Ins::Call(realloc),
                Ins::I32Load8U(0),
                Ins::I64ExtendI32S,
                Ins::Return,
            ],
        });
        module.export("moved", index);

        assert_eq!(
            crate::run::call(&module, "moved", &[]),
            Ok(Some(crate::run::Value::I64(42)))
        );
    }

    /// Well clear of where the bump pointer reaches in these tests, so a list
    /// written here is not something an allocation walks over.
    const AWAY: u32 = layout::HEAP_START + 4096;

    /// Three numbers as a caller passes them: the elements, and nothing in
    /// front of them.
    fn passed(count: i32) -> Vec<Ins> {
        let mut body = Vec::new();
        for at in 0..count {
            body.extend([
                Ins::I32Const(AWAY as i32 + at * layout::WORD as i32),
                Ins::I64Const(i64::from(at) + 1),
                Ins::I64Store(0),
            ]);
        }
        body.extend([Ins::I32Const(AWAY as i32), Ins::I32Const(count)]);
        body
    }

    /// One list parameter and a number back, so the answer can be anything
    /// the wrapper built.
    fn one_list() -> Crossing<'static> {
        static PARAMS: std::sync::OnceLock<Vec<Cross>> = std::sync::OnceLock::new();
        let params = PARAMS.get_or_init(|| vec![Cross::List(Box::new(Cross::Signed64))]);
        Crossing {
            name: "under_test",
            params,
            result: Some(Cross::Signed64),
        }
    }

    /// A list arrives with its length in front of the elements the caller
    /// passed, which is the layout everything else in this backend reads.
    #[test]
    fn a_list_arrives_with_its_length_and_its_elements() {
        let reads = |offset: u32| {
            standing_in(
                vec![ValType::I64],
                vec![ValType::I64],
                vec![
                    Ins::LocalGet(0),
                    Ins::I32WrapI64,
                    Ins::I64Load(offset),
                    Ins::Return,
                ],
            )
        };

        assert_eq!(answered(reads(0), one_list(), passed(3), vec![]), 3);
        for (at, expected) in [(1, 1), (2, 2), (3, 3)] {
            assert_eq!(
                answered(reads(at * layout::WORD), one_list(), passed(3), vec![]),
                expected,
                "element {at}"
            );
        }
    }

    /// An empty one is the case where the pointer points at no elements, and
    /// the length in front of them is the only thing written.
    #[test]
    fn an_empty_list_crosses_as_an_empty_list() {
        let module = standing_in(
            vec![ValType::I64],
            vec![ValType::I64],
            vec![
                Ins::LocalGet(0),
                Ins::I32WrapI64,
                Ins::I64Load(0),
                Ins::Return,
            ],
        );
        assert_eq!(answered(module, one_list(), passed(0), vec![]), 0);
    }

    /// Coming back, the boundary reads a pointer and a count out of a return
    /// area. The pointer is the list's own address a word along, because the
    /// word in front of the elements is the length and the caller is not
    /// expecting one.
    #[test]
    fn a_list_going_back_is_its_elements_and_a_count() {
        let stored = |count: i64| {
            let mut body = vec![
                Ins::I32Const(AWAY as i32),
                Ins::I64Const(count),
                Ins::I64Store(0),
            ];
            for at in 0..count {
                body.extend([
                    Ins::I32Const(AWAY as i32 + (at as i32 + 1) * layout::WORD as i32),
                    Ins::I64Const((at + 1) * 10),
                    Ins::I64Store(0),
                ]);
            }
            body.extend([Ins::I64Const(i64::from(AWAY)), Ins::Return]);
            standing_in(vec![], vec![ValType::I64], body)
        };

        let giving = || Crossing {
            name: "under_test",
            params: &[],
            result: Some(Cross::List(Box::new(Cross::Signed64))),
        };

        // The count, read out of the second half of the return area.
        assert_eq!(
            answered(
                stored(3),
                giving(),
                vec![],
                vec![Ins::I32Load(4), Ins::I64ExtendI32S]
            ),
            3
        );

        // The pointer, which is the list's address and a word.
        assert_eq!(
            answered(
                stored(3),
                giving(),
                vec![],
                vec![Ins::I32Load(0), Ins::I64ExtendI32S]
            ),
            i64::from(AWAY + layout::WORD)
        );

        // And what is actually at that pointer, which is the first element
        // rather than the length.
        assert_eq!(
            answered(
                stored(3),
                giving(),
                vec![],
                vec![Ins::I32Load(0), Ins::I64Load(0)]
            ),
            10
        );

        assert_eq!(
            answered(
                stored(0),
                giving(),
                vec![],
                vec![Ins::I32Load(4), Ins::I64ExtendI32S]
            ),
            0
        );
    }

    /// Boundary record fields are lifted into the module's eight-byte-per-
    /// field record layout before the compiled function is called.
    #[test]
    fn a_record_parameter_lands_in_the_modules_own_layout() {
        let record = Cross::Record {
            name: "point".to_string(),
            fields: vec![
                ("x".to_string(), Cross::Signed64),
                ("y".to_string(), Cross::Bool),
            ],
        };
        let params = [record];
        let crossing = || Crossing {
            name: "under_test",
            params: &params,
            result: Some(Cross::Signed64),
        };
        let module = || {
            standing_in(
                vec![ValType::I64],
                vec![ValType::I64],
                vec![
                    Ins::LocalGet(0),
                    Ins::I32WrapI64,
                    Ins::I64Load(0),
                    Ins::I64Const(10),
                    Ins::I64Mul,
                    Ins::LocalGet(0),
                    Ins::I32WrapI64,
                    Ins::I64Load(8),
                    Ins::I64Add,
                    Ins::Return,
                ],
            )
        };

        assert_eq!(
            answered(
                module(),
                crossing(),
                vec![Ins::I64Const(7), Ins::I32Const(1)],
                Vec::new()
            ),
            71
        );
        assert_eq!(
            answered(
                module(),
                crossing(),
                vec![Ins::I64Const(7), Ins::I32Const(0)],
                Vec::new()
            ),
            70
        );
    }

    /// A record returned by the module is written into the return area in the
    /// canonical ABI's aligned layout, not the module's flat word layout.
    #[test]
    fn a_record_result_comes_back_in_canonical_memory() {
        let record = Cross::Record {
            name: "point".to_string(),
            fields: vec![
                ("x".to_string(), Cross::Signed64),
                ("y".to_string(), Cross::Bool),
            ],
        };
        let params: [Cross; 0] = [];
        let crossing = || Crossing {
            name: "under_test",
            params: &params,
            result: Some(record.clone()),
        };
        let module = || {
            standing_in(
                vec![],
                vec![ValType::I64],
                vec![
                    Ins::I32Const(AWAY as i32),
                    Ins::I64Const(7),
                    Ins::I64Store(0),
                    Ins::I32Const(AWAY as i32 + 8),
                    Ins::I64Const(1),
                    Ins::I64Store(0),
                    Ins::I64Const(i64::from(AWAY)),
                    Ins::Return,
                ],
            )
        };

        assert_eq!(
            answered(
                module(),
                crossing(),
                Vec::new(),
                vec![Ins::LocalSet(0), Ins::LocalGet(0), Ins::I64Load(0)]
            ),
            7
        );
        assert_eq!(
            answered(
                module(),
                crossing(),
                Vec::new(),
                vec![
                    Ins::LocalSet(0),
                    Ins::LocalGet(0),
                    Ins::I32Load8U(8),
                    Ins::I64ExtendI32S
                ]
            ),
            1
        );
    }

    /// Bool list elements are one canonical byte each and eight bytes in the
    /// module, so the wrapper packs them going out and widens them coming in.
    #[test]
    fn a_list_of_bools_round_trips_between_one_byte_and_one_word() {
        let list = Cross::List(Box::new(Cross::Bool));
        let params = [list.clone()];
        let crossing = || Crossing {
            name: "under_test",
            params: &params,
            result: Some(list.clone()),
        };
        let module = || {
            let mut module = standing_in(
                vec![ValType::I64],
                vec![ValType::I64],
                vec![Ins::LocalGet(0), Ins::Return],
            );
            module.data.push((AWAY, vec![1, 0, 1]));
            module
        };
        let args = || vec![Ins::I32Const(AWAY as i32), Ins::I32Const(3)];

        assert_eq!(
            answered(
                module(),
                crossing(),
                args(),
                vec![
                    Ins::LocalSet(0),
                    Ins::LocalGet(0),
                    Ins::I32Load(4),
                    Ins::I64ExtendI32S
                ]
            ),
            3
        );
        let first_byte = vec![
            Ins::LocalSet(0),
            Ins::LocalGet(0),
            Ins::I32Load(0),
            Ins::LocalSet(0),
            Ins::LocalGet(0),
            Ins::I32Load8U(0),
            Ins::I64ExtendI32S,
        ];
        assert_eq!(
            answered(module(), crossing(), args(), first_byte.clone()),
            1
        );
        let mut second_byte = first_byte;
        let at = second_byte
            .iter()
            .position(|one| matches!(one, Ins::I32Load8U(_)))
            .expect("the byte load");
        second_byte[at] = Ins::I32Load8U(1);
        assert_eq!(answered(module(), crossing(), args(), second_byte), 0);
    }

    /// A wrapper's own allocations keep the bump pointer on a word boundary
    /// even when the canonical buffer is not a whole number of words.
    ///
    /// `list<bool>` has a one-byte element stride, so an outer wrapper that
    /// allocated exactly its byte count would leave the pointer at a
    /// non-word address and break the next `cabi_realloc` the host makes.
    #[test]
    fn wrapper_allocations_leave_the_bump_pointer_word_aligned() {
        let list = Cross::List(Box::new(Cross::Bool));
        let params = [list.clone()];
        let crossing = Crossing {
            name: "under_test",
            params: &params,
            result: Some(list),
        };
        let mut module = standing_in(
            vec![ValType::I64],
            vec![ValType::I64],
            vec![Ins::LocalGet(0), Ins::Return],
        );
        module.data.push((AWAY, vec![1, 0, 1]));
        adapt(&mut module, &[crossing]).expect("a bool list needs adapters");

        let type_index = module.intern_type(FuncType {
            params: vec![],
            results: vec![ValType::I64],
        });
        let check = module.add_func(Func {
            type_index,
            locals: vec![],
            body: vec![
                Ins::I32Const(layout::BUMP as i32),
                Ins::I64Load(0),
                Ins::I64Const(layout::WORD as i64),
                Ins::I64RemS,
                Ins::Return,
            ],
        });
        module.export("bump_rem", check);

        crate::run::call(
            &module,
            "under_test.lift",
            &[
                crate::run::Value::I32(AWAY as i32),
                crate::run::Value::I32(3),
            ],
        )
        .expect("the wrapper should run");
        assert_eq!(
            crate::run::call(&module, "bump_rem", &[]),
            Ok(Some(crate::run::Value::I64(0))),
            "an allocation of a three-byte canonical buffer still ends on a word"
        );
    }

    /// A choice parameter carries a discriminant then the joined slots of
    /// every case; the wrapper picks the case and writes its fields inline.
    #[test]
    fn a_choice_parameter_is_unpacked_into_the_modules_tagged_layout() {
        let shape = Cross::Variant {
            name: "shape".to_string(),
            cases: vec![
                CaseCross {
                    name: "dot".to_string(),
                    fields: Vec::new(),
                },
                CaseCross {
                    name: "circle".to_string(),
                    fields: vec![("radius".to_string(), Cross::Signed64)],
                },
            ],
        };
        let params = [shape];
        let crossing = || Crossing {
            name: "under_test",
            params: &params,
            result: Some(Cross::Signed64),
        };
        let module = || {
            standing_in(
                vec![ValType::I64],
                vec![ValType::I64],
                vec![
                    Ins::LocalGet(0),
                    Ins::I32WrapI64,
                    Ins::I64Load(0),
                    Ins::I64Const(100),
                    Ins::I64Mul,
                    Ins::LocalGet(0),
                    Ins::I32WrapI64,
                    Ins::I64Load(8),
                    Ins::I64Add,
                    Ins::Return,
                ],
            )
        };
        assert_eq!(
            answered(
                module(),
                crossing(),
                vec![Ins::I32Const(1), Ins::I64Const(5)],
                Vec::new()
            ),
            105
        );
    }

    /// A choice result is written as a discriminant byte followed by the
    /// selected case's payload at the canonical alignment.
    #[test]
    fn a_choice_result_comes_back_in_canonical_memory() {
        let shape = Cross::Variant {
            name: "shape".to_string(),
            cases: vec![
                CaseCross {
                    name: "dot".to_string(),
                    fields: Vec::new(),
                },
                CaseCross {
                    name: "circle".to_string(),
                    fields: vec![("radius".to_string(), Cross::Signed64)],
                },
            ],
        };
        let params: [Cross; 0] = [];
        let crossing = || Crossing {
            name: "under_test",
            params: &params,
            result: Some(shape.clone()),
        };
        let module = || {
            standing_in(
                vec![],
                vec![ValType::I64],
                vec![
                    Ins::I32Const(AWAY as i32),
                    Ins::I64Const(1),
                    Ins::I64Store(0),
                    Ins::I32Const(AWAY as i32 + 8),
                    Ins::I64Const(6),
                    Ins::I64Store(0),
                    Ins::I64Const(i64::from(AWAY)),
                    Ins::Return,
                ],
            )
        };
        assert_eq!(
            answered(
                module(),
                crossing(),
                Vec::new(),
                vec![
                    Ins::LocalSet(0),
                    Ins::LocalGet(0),
                    Ins::I32Load8U(0),
                    Ins::I64ExtendI32S
                ]
            ),
            1
        );
        assert_eq!(
            answered(
                module(),
                crossing(),
                Vec::new(),
                vec![Ins::LocalSet(0), Ins::LocalGet(0), Ins::I64Load(8)]
            ),
            6
        );
    }
}

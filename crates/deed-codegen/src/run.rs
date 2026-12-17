//! Running a WebAssembly module, so that what this backend emits can be
//! checked against what the interpreter does with the same program.
//!
//! A compiler whose output nothing runs is a compiler nothing tests. Every
//! runtime that could run it is a dependency, and this workspace has none, so
//! this is a small one over exactly the instructions [`crate::compile`]
//! emits. It is not a WebAssembly implementation: it does not validate, it
//! does not implement the instructions nothing here produces, and it is not
//! the thing a released `deed build` would ship. It is a test oracle that
//! happens to run.
//!
//! [`Host`] is the part that proves the capability model is enforced by
//! structure rather than by check. It offers a specific set of imports and
//! refuses, at link time, any module whose import section asks for something
//! the host does not offer. What the module does not import it cannot call,
//! because the function index for an unimported operation does not exist in
//! the module's index space.

use deed_diagnostics::Span;

use crate::wasm::{Ins, InstructionSpan, Module, SpanRole, ValType};

/// A value on the stack.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Value {
    I32(i32),
    I64(i64),
}

impl Value {
    pub fn as_i64(self) -> i64 {
        match self {
            Value::I32(value) => value as i64,
            Value::I64(value) => value,
        }
    }

    pub fn as_bool(self) -> bool {
        self.as_i64() != 0
    }

    fn zero(ty: ValType) -> Value {
        match ty {
            ValType::I32 => Value::I32(0),
            ValType::I64 => Value::I64(0),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Trap {
    /// `unreachable` with nothing left behind saying why.
    Unreachable,
    /// A contract, assertion or match that did not hold, with the code and
    /// sentence the compiled program left in memory before it stopped.
    ///
    /// The same two things the interpreter files a diagnostic with, so the
    /// two engines can be asked whether they stopped for the same reason
    /// rather than only whether they both stopped.
    Failed {
        code: String,
        message: String,
        span: Option<Span>,
        blame_caller: bool,
    },
    DivideByZero,
    /// Reached past the end of memory.
    OutOfBounds,
    /// Ran longer than the budget below allows.
    TooLong,
    /// The module asked the host for something, and this is not a host.
    ///
    /// Nothing missing here is going to be filled in: writing a line or
    /// reading a file are the host's to decide about, and a test oracle that
    /// decided them would be a program with authority nobody granted it. So
    /// this says which operation was wanted and stops, which is also the
    /// most useful thing it could say about a module that is going to be
    /// handed to a real embedder.
    NeedsAHost(String),
    /// The host was asked for something and turned the call down, with the
    /// reason it gave.
    ///
    /// The case this exists for is a module handing a host a number where a
    /// capability was wanted. A checked Deed program cannot do that -- a
    /// capability is a value with a type and nothing in the language makes
    /// one out of an integer -- but a host is handed modules, not programs,
    /// so it looks its arguments up in the table it kept rather than
    /// trusting what it was passed. See
    /// `design/decisions/2026-08-07-what-a-host-hands-a-compiled-program.md`.
    Refused(String),
    /// Something this small runner does not implement, named rather than
    /// silently skipped.
    Unimplemented(String),
    /// The module would not validate, the way a real engine would refuse it
    /// before running a byte: see [`crate::validate`].
    Invalid(String),
}

/// The result of running an exported function, with memory usage.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Outcome {
    /// What the function answered with, if it returns a value.
    pub value: Option<Value>,
    /// How many bytes were allocated while this call was running.
    pub allocated: u64,
    /// How many instructions the call ran.
    ///
    /// The same count the budget below spends, reported rather than only
    /// enforced. Two programs compared by this number are compared in a unit
    /// that does not depend on the machine the comparison ran on, which is
    /// what a measurement kept in a document needs to be.
    pub steps: u64,
}

impl std::fmt::Display for Trap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Trap::Unreachable => write!(f, "the program stopped"),
            Trap::Failed { code, message, .. } => write!(f, "{code}: {message}"),
            Trap::DivideByZero => write!(f, "divided by zero"),
            Trap::OutOfBounds => write!(f, "reached past the end of memory"),
            Trap::TooLong => write!(f, "ran too long"),
            Trap::NeedsAHost(what) => {
                write!(f, "`{what}` is the host's to answer, and this is not one")
            }
            Trap::Refused(why) => write!(f, "the host refused the call: {why}"),
            Trap::Unimplemented(what) => write!(f, "`{what}` is not implemented here"),
            Trap::Invalid(reason) => write!(f, "the module does not validate: {reason}"),
        }
    }
}

/// How many instructions one call may run before this gives up.
///
/// A budget rather than a timer: a test that fails when the machine is busy
/// is a test people learn to rerun, which is the reasoning `design/01-principles.md`
/// already applies to the scaling test.
const BUDGET: u64 = 5_000_000;

/// How many bytes a WebAssembly page is.
pub(crate) const PAGE: usize = 64 * 1024;

/// How far this runner will let a module's memory grow.
///
/// A test oracle inside a test binary, so the limit is about this process
/// rather than about the language: a program whose growth is unbounded should
/// stop here instead of taking the suite down with it. A real engine has its
/// own limit and refuses the same way, with -1.
const MEMORY_PAGES_CEILING: usize = 4096;

/// The type of a host-provided import implementation.
type HostFn = Box<dyn Fn(HostCall<'_>) -> Result<Option<Value>, Trap>>;

/// What a host implementation is handed when the module calls it.
///
/// The arguments, and the module's memory. Memory is the half that makes a
/// real operation possible at all: `Io.write(console, text)` hands the text
/// over as an address into the module's own memory, so a host that cannot
/// read memory cannot write a line, and a host that cannot write memory
/// cannot answer with one. Passing the arguments alone left every import
/// that carries anything but a number unimplementable.
///
/// Only the module's memory, and only for the length of the call. There is
/// no way from here to the module's functions, its table or its other
/// instances, which is the same boundary the import section already draws:
/// a host answers questions, it does not run inside the program.
pub struct HostCall<'a> {
    args: &'a [Value],
    memory: &'a mut [u8],
}

impl<'a> HostCall<'a> {
    /// A call, for a host that is not this runner.
    pub fn new(args: &'a [Value], memory: &'a mut [u8]) -> Self {
        Self { args, memory }
    }

    /// The argument at this position, or nothing when the call was shorter.
    pub fn arg(&self, at: usize) -> Option<Value> {
        self.args.get(at).copied()
    }

    /// The string the argument at this position points at.
    ///
    /// Read the way [`crate::layout`] writes one: a character count, a byte
    /// count, then the bytes.
    pub fn text(&self, at: usize) -> Option<String> {
        let address = self.arg(at)?.as_i64();
        if address <= 0 {
            return None;
        }
        let address = address as usize;
        let length = u64::from_le_bytes(
            self.memory
                .get(address + 8..address + 16)?
                .try_into()
                .ok()?,
        ) as usize;
        let bytes = self.memory.get(address + 16..address + 16 + length)?;
        String::from_utf8(bytes.to_vec()).ok()
    }

    /// Put a string into the module's memory and answer with its address.
    ///
    /// Allocated from the module's own bump pointer, so what comes back is
    /// an ordinary value of the program's: nothing here keeps a second heap
    /// the program would have no way to name.
    ///
    /// Nothing when the module has no room left. A host that quietly wrote
    /// past the end would be corrupting the program it is answering.
    pub fn write_text(&mut self, text: &str) -> Option<Value> {
        let bytes = text.as_bytes();
        let at = self.allocate(crate::layout::string_size(bytes.len()) as usize)?;
        let characters = text.chars().count() as u64;
        self.memory[at..at + 8].copy_from_slice(&characters.to_le_bytes());
        self.memory[at + 8..at + 16].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
        self.memory[at + 16..at + 16 + bytes.len()].copy_from_slice(bytes);
        Some(Value::I64(at as i64))
    }

    /// Put a list into the module's memory and answer with its address.
    ///
    /// The elements are whatever a value of that type is: a word each, an
    /// address for the boxed ones.
    pub fn write_list(&mut self, items: &[Value]) -> Option<Value> {
        let at = self.allocate(crate::layout::list_size(items.len()) as usize)?;
        self.memory[at..at + 8].copy_from_slice(&(items.len() as u64).to_le_bytes());
        for (index, item) in items.iter().enumerate() {
            let offset = at + crate::layout::element_offset(index) as usize;
            self.memory[offset..offset + 8].copy_from_slice(&item.as_i64().to_le_bytes());
        }
        Some(Value::I64(at as i64))
    }

    /// Put an aggregate into the module's memory and answer with its address.
    ///
    /// `tag` is the variant for a shape with more than one, and nothing for
    /// a record. Which tag is which is the layout's question rather than
    /// this one's.
    pub fn write_aggregate(&mut self, tag: Option<i64>, fields: &[Value]) -> Option<Value> {
        let tagged = tag.is_some();
        let at = self.allocate(crate::layout::aggregate_size(tagged, fields.len()) as usize)?;
        if let Some(tag) = tag {
            self.memory[at..at + 8].copy_from_slice(&tag.to_le_bytes());
        }
        for (index, field) in fields.iter().enumerate() {
            let offset = at + crate::layout::field_offset(tagged, index) as usize;
            self.memory[offset..offset + 8].copy_from_slice(&field.as_i64().to_le_bytes());
        }
        Some(Value::I64(at as i64))
    }

    /// Move the module's bump pointer along and answer with what it was.
    fn allocate(&mut self, size: usize) -> Option<usize> {
        let bump = crate::layout::BUMP as usize;
        let at = u64::from_le_bytes(self.memory.get(bump..bump + 8)?.try_into().ok()?) as usize;
        let end = at.checked_add(size)?;
        if at == 0 || end > self.memory.len() {
            return None;
        }
        self.memory[bump..bump + 8].copy_from_slice(&(end as u64).to_le_bytes());
        Some(at)
    }
}

/// A host that provides implementations for a specific, named set of imports.
///
/// Where [`call`] stops with [`Trap::NeedsAHost`] when it reaches an import,
/// a `Host` actually answers those calls -- with exactly the set it declares
/// and no wider. [`Host::link`] checks that the module's import section is
/// fully covered before anything runs. A module that imports something the
/// host does not offer is refused at link time, the way a real engine refuses
/// to instantiate rather than running until the first missing call.
///
/// # What this proves
///
/// Deed's capability row names the operations a function may use. The compiler
/// turns that row into the module's import section. A host that offers a
/// narrow set enforces the row by structure:
///
/// - A component whose row does not mention an operation does not import it.
///   The operation's function index does not exist in the module's index space,
///   so the module cannot call it regardless of what the host offers.
///
/// - A component whose row does mention an operation that the host cannot
///   satisfy is refused at link time, before a single byte of the module runs.
pub struct Host {
    offers: Vec<HostOffer>,
}

struct HostOffer {
    module: String,
    name: String,
    func: HostFn,
}

/// An import the module declares that this host does not offer.
///
/// Returned by [`Host::link`]. The module is refused before it runs, which is
/// the "refused at load time" property the capability model requires.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LinkError {
    /// The WASM namespace the module asked for (`"deed:io"`, for example).
    pub module: String,
    /// The operation name within that namespace (`"write"`, for example).
    pub name: String,
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the host does not offer `{}.{}`", self.module, self.name)
    }
}

/// A module that has been linked to a [`Host`]: every import is satisfied.
///
/// Running this does not stop at a [`Trap::NeedsAHost`]. The host answers
/// every import the module declares, and the module cannot reach anything the
/// host did not include in its offer list.
pub struct Linked<'a> {
    host: &'a Host,
    module: &'a Module,
}

impl std::fmt::Debug for Linked<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Linked")
            .field("imports", &self.module.imports.len())
            .field("offers", &self.host.offers.len())
            .finish()
    }
}

impl Default for Host {
    fn default() -> Self {
        Self::new()
    }
}

impl Host {
    /// A host that offers nothing.
    pub fn new() -> Self {
        Self { offers: Vec::new() }
    }

    /// Offer an implementation for one import.
    ///
    /// The module and name match what the WASM binary section declares:
    /// `"deed:io"` and `"write"` for `Io.write`, for example.
    pub fn offer(
        &mut self,
        module: &str,
        name: &str,
        func: impl Fn(HostCall<'_>) -> Result<Option<Value>, Trap> + 'static,
    ) -> &mut Self {
        self.offers.push(HostOffer {
            module: module.to_string(),
            name: name.to_string(),
            func: Box::new(func),
        });
        self
    }

    /// Whether this host answers for that import.
    ///
    /// What a host offers is the whole of what a module linked to it can
    /// reach, so it is worth being able to ask without having to link a
    /// module to find out.
    pub fn offers(&self, module: &str, name: &str) -> bool {
        self.implementation_for(module, name).is_some()
    }

    pub(crate) fn implementation_for(&self, module: &str, name: &str) -> Option<&HostFn> {
        self.offers
            .iter()
            .find(|o| o.module == module && o.name == name)
            .map(|o| &o.func)
    }

    /// Try to link a module against this host.
    ///
    /// Every import in the module's section must be on this host's offer list.
    /// A module that imports something the host does not offer is refused here,
    /// before a single instruction runs.
    pub fn link<'a>(&'a self, module: &'a Module) -> Result<Linked<'a>, LinkError> {
        for import in &module.imports {
            if self
                .implementation_for(&import.module, &import.name)
                .is_none()
            {
                return Err(LinkError {
                    module: import.module.clone(),
                    name: import.name.clone(),
                });
            }
        }
        Ok(Linked { host: self, module })
    }
}

impl Linked<'_> {
    /// Call an exported function, dispatching host imports to the offer list.
    pub fn call(&self, name: &str, args: &[Value]) -> Result<Option<Value>, Trap> {
        self.call_within(name, args, BUDGET)
    }

    /// The same, counting up to a budget the caller names.
    ///
    /// [`BUDGET`] is the size of a test. Running somebody's program is not a
    /// test: a fixed instruction count there stops a real program part way
    /// through and reports it as running too long, so whoever runs one says
    /// how far they are willing to count.
    pub fn call_within(
        &self,
        name: &str,
        args: &[Value],
        budget: u64,
    ) -> Result<Option<Value>, Trap> {
        if let Err(crate::validate::Invalid(reason)) = crate::validate::validate(self.module) {
            return Err(Trap::Invalid(reason));
        }
        let index = self
            .module
            .exports
            .iter()
            .find(|(exported, _)| exported == name)
            .map(|(_, index)| *index)
            .ok_or_else(|| Trap::Unimplemented(format!("no export named {name}")))?;
        let mut run = Run {
            module: self.module,
            fuel: budget,
            memory: memory_of(self.module),
            host: Some(self.host),
        };
        match run.call(index, args) {
            Err(Trap::Unreachable) => Err(run.why(None).unwrap_or(Trap::Unreachable)),
            other => other,
        }
    }

    /// Calls an export and returns the module's memory alongside its answer.
    ///
    /// An aggregate answer is an address in that memory, so a caller that
    /// wants to read a record or a `Result` the export returned needs the
    /// memory as well as the word. The CLI uses this to tell an `ok` entry
    /// point from an `err` one.
    pub fn call_within_with_memory(
        &self,
        name: &str,
        args: &[Value],
        budget: u64,
    ) -> Result<(Option<Value>, Vec<u8>), Trap> {
        if let Err(crate::validate::Invalid(reason)) = crate::validate::validate(self.module) {
            return Err(Trap::Invalid(reason));
        }
        let index = self
            .module
            .exports
            .iter()
            .find(|(exported, _)| exported == name)
            .map(|(_, index)| *index)
            .ok_or_else(|| Trap::Unimplemented(format!("no export named {name}")))?;
        let mut run = Run {
            module: self.module,
            fuel: budget,
            memory: memory_of(self.module),
            host: Some(self.host),
        };
        let outcome = match run.call(index, args) {
            Err(Trap::Unreachable) => Err(run.why(None).unwrap_or(Trap::Unreachable)),
            other => other,
        };
        let value = outcome?;
        Ok((value, run.memory))
    }
}

/// Calls an exported function.
///
/// Validates the whole module first, the way a real engine would refuse to
/// load it rather than run it: a module only this permissive runner accepts
/// is a module every other engine rejects, and that gap should be found
/// here rather than by somebody outside this workspace (see
/// [`crate::validate`], and #567 for the shape of the gap this closes).
pub fn call(module: &Module, name: &str, args: &[Value]) -> Result<Option<Value>, Trap> {
    Ok(call_measured(module, name, args)?.value)
}

/// Calls an export after letting the caller build its arguments in the
/// module's own memory.
pub fn call_prepared(
    module: &Module,
    name: &str,
    prepare: impl FnOnce(&mut HostCall<'_>) -> Result<Vec<Value>, Trap>,
) -> Result<(Option<Value>, Vec<u8>), Trap> {
    let index = validated_export(module, name)?;
    let mut memory = memory_of(module);
    let args = prepare(&mut HostCall::new(&[], &mut memory))?;
    let (outcome, memory) = run_export(module, index, &args, BUDGET, memory)?;
    Ok((outcome.value, memory))
}

/// Calls an exported function and reports what it allocated and ran.
pub fn call_measured(module: &Module, name: &str, args: &[Value]) -> Result<Outcome, Trap> {
    call_within(module, name, args, BUDGET)
}

/// The same, counting up to a budget the caller names.
///
/// [`BUDGET`] is the size of a test, not the size of every question a compiled
/// program can be asked. Walking a thousand-key structure a thousand times
/// runs more instructions than any test should and is still a finite,
/// deterministic number, so measuring it means saying how far you are willing
/// to count rather than moving the limit tests run under.
pub fn call_within(
    module: &Module,
    name: &str,
    args: &[Value],
    budget: u64,
) -> Result<Outcome, Trap> {
    Ok(call_within_and_memory(module, name, args, budget)?.0)
}

fn call_within_and_memory(
    module: &Module,
    name: &str,
    args: &[Value],
    budget: u64,
) -> Result<(Outcome, Vec<u8>), Trap> {
    let index = validated_export(module, name)?;
    run_export(module, index, args, budget, memory_of(module))
}

fn validated_export(module: &Module, name: &str) -> Result<u32, Trap> {
    if let Err(crate::validate::Invalid(reason)) = crate::validate::validate(module) {
        return Err(Trap::Invalid(reason));
    }

    module
        .exports
        .iter()
        .find(|(exported, _)| exported == name)
        .map(|(_, index)| *index)
        .ok_or_else(|| Trap::Unimplemented(format!("no export named {name}")))
}

fn run_export(
    module: &Module,
    index: u32,
    args: &[Value],
    budget: u64,
    memory: Vec<u8>,
) -> Result<(Outcome, Vec<u8>), Trap> {
    let mut run = Run {
        module,
        fuel: budget,
        memory,
        host: None,
    };
    let before = run.bump();
    match run.call(index, args) {
        // A trap that left something behind says what it was. Read here
        // rather than where the trap is raised, because the two words are
        // in memory and memory is what this owns.
        Err(Trap::Unreachable) => Err(run.why(None).unwrap_or(Trap::Unreachable)),
        Err(other) => Err(other),
        Ok(value) => {
            let outcome = Outcome {
                value,
                allocated: run.bump().saturating_sub(before),
                steps: budget.saturating_sub(run.fuel),
            };
            Ok((outcome, run.memory))
        }
    }
}

/// Linear memory, with whatever the data section placed already in it.
fn memory_of(module: &Module) -> Vec<u8> {
    let pages = module.memory_pages.unwrap_or(0) as usize;
    let mut memory = vec![0u8; pages * 64 * 1024];
    for (at, bytes) in &module.data {
        let at = *at as usize;
        if at + bytes.len() <= memory.len() {
            memory[at..at + bytes.len()].copy_from_slice(bytes);
        }
    }
    memory
}

struct Run<'a> {
    module: &'a Module,
    fuel: u64,
    memory: Vec<u8>,
    host: Option<&'a Host>,
}

/// What a block ended with: fell off the end, or jumped out of one.
enum Flow {
    Normal,
    /// Branch out of this many enclosing blocks, still counting down.
    Break(u32),
    Return,
}

impl Run<'_> {
    /// Where the bump pointer sits now, or zero when no memory is declared.
    fn bump(&self) -> u64 {
        self.memory
            .get(crate::layout::BUMP as usize..crate::layout::BUMP as usize + 8)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u64::from_le_bytes)
            .unwrap_or(0)
    }

    /// What the program left in memory about why it stopped, if anything.
    fn why(&self, span: Option<Span>) -> Option<Trap> {
        Some(Trap::Failed {
            code: self.string_at(crate::layout::FAILURE_CODE)?,
            message: self.string_at(crate::layout::FAILURE_MESSAGE)?,
            span,
            blame_caller: self.string_at(crate::layout::FAILURE_CODE)?.as_str()
                == deed_mir::codes::PRECONDITION_FAILED,
        })
    }

    fn site(&self, function: u32, site: u32) -> Option<InstructionSpan> {
        self.module
            .spans
            .iter()
            .find(|mapped| mapped.function == function)?
            .sites
            .get(site as usize)
            .copied()
    }

    /// The string whose address is in this word, read the way every string
    /// in a compiled module is laid out: a character count, a byte count,
    /// then the bytes.
    fn string_at(&self, word: u32) -> Option<String> {
        let address = u64::from_le_bytes(
            self.memory
                .get(word as usize..word as usize + 8)?
                .try_into()
                .ok()?,
        ) as usize;
        if address == 0 {
            return None;
        }
        let length = u64::from_le_bytes(
            self.memory
                .get(address + 8..address + 16)?
                .try_into()
                .ok()?,
        ) as usize;
        let bytes = self.memory.get(address + 16..address + 16 + length)?;
        String::from_utf8(bytes.to_vec()).ok()
    }

    /// How many arguments the function at this index takes, whether it is
    /// imported or defined here.
    fn arity(&self, index: u32) -> Result<usize, Trap> {
        let type_index = match (index as usize).checked_sub(self.module.imports.len()) {
            None => self.module.imports[index as usize].type_index,
            Some(at) => {
                self.module
                    .funcs
                    .get(at)
                    .ok_or(Trap::OutOfBounds)?
                    .type_index
            }
        };
        Ok(self.module.types[type_index as usize].params.len())
    }

    fn call(&mut self, index: u32, args: &[Value]) -> Result<Option<Value>, Trap> {
        let Some(at) = (index as usize).checked_sub(self.module.imports.len()) else {
            let import = &self.module.imports[index as usize];
            if let Some(host) = self.host
                && let Some(func) = host.implementation_for(&import.module, &import.name)
            {
                return func(HostCall {
                    args,
                    memory: &mut self.memory,
                });
            }
            return Err(Trap::NeedsAHost(format!(
                "{}.{}",
                import.module, import.name
            )));
        };
        let func = &self.module.funcs[at];
        let signature = &self.module.types[func.type_index as usize];

        let mut locals: Vec<Value> = args.to_vec();
        for ty in &func.locals {
            locals.push(Value::zero(*ty));
        }

        let mut stack = Vec::new();
        self.run(index, &func.body, &mut locals, &mut stack)?;

        Ok(match signature.results.first() {
            None => None,
            Some(_) => stack.pop(),
        })
    }

    fn run(
        &mut self,
        function: u32,
        body: &[Ins],
        locals: &mut Vec<Value>,
        stack: &mut Vec<Value>,
    ) -> Result<Flow, Trap> {
        for instruction in body {
            self.fuel = self.fuel.checked_sub(1).ok_or(Trap::TooLong)?;

            let (site, instruction) = match instruction {
                Ins::Marked { site, inner } => (Some(*site), inner.as_ref()),
                other => (None, other),
            };

            match instruction {
                Ins::Marked { .. } => unreachable!("markers are unwrapped above"),
                Ins::Unreachable => {
                    return Err(self
                        .why(
                            site.and_then(|site| {
                                self.site(function, site).map(|mapped| mapped.span)
                            }),
                        )
                        .unwrap_or(Trap::Unreachable));
                }
                Ins::Nop | Ins::Drop => {
                    if matches!(instruction, Ins::Drop) {
                        stack.pop();
                    }
                }
                Ins::Return => return Ok(Flow::Return),
                Ins::Br(depth) => return Ok(Flow::Break(*depth)),
                Ins::BrIf(depth) => {
                    if pop(stack)?.as_bool() {
                        return Ok(Flow::Break(*depth));
                    }
                }
                Ins::Block { body, .. } | Ins::Loop { body, .. } => {
                    let repeats = matches!(instruction, Ins::Loop { .. });
                    loop {
                        match self.run(function, body, locals, stack)? {
                            Flow::Normal => break,
                            Flow::Return => return Ok(Flow::Return),
                            Flow::Break(0) if repeats => continue,
                            Flow::Break(0) => break,
                            Flow::Break(depth) => return Ok(Flow::Break(depth - 1)),
                        }
                    }
                }
                Ins::If {
                    then, otherwise, ..
                } => {
                    let taken = if pop(stack)?.as_bool() {
                        then
                    } else {
                        otherwise
                    };
                    match self.run(function, taken, locals, stack)? {
                        Flow::Normal => {}
                        Flow::Return => return Ok(Flow::Return),
                        Flow::Break(0) => {}
                        Flow::Break(depth) => return Ok(Flow::Break(depth - 1)),
                    }
                }
                Ins::Call(index) => {
                    let count = self.arity(*index)?;
                    let at = stack.len() - count;
                    let args: Vec<Value> = stack.split_off(at);
                    let call_site = call_span(site.and_then(|site| self.site(function, site)));
                    if let Some(result) = self
                        .call(*index, &args)
                        .map_err(|trap| blame_call_site(trap, call_site))?
                    {
                        stack.push(result);
                    }
                }
                Ins::CallIndirect(_) => {
                    let slot = pop(stack)?.as_i64() as usize;
                    let index = *self.module.table.get(slot).ok_or(Trap::OutOfBounds)?;
                    let count = self.arity(index)?;
                    let at = stack.len() - count;
                    let args: Vec<Value> = stack.split_off(at);
                    let call_site = call_span(site.and_then(|site| self.site(function, site)));
                    if let Some(result) = self
                        .call(index, &args)
                        .map_err(|trap| blame_call_site(trap, call_site))?
                    {
                        stack.push(result);
                    }
                }
                Ins::LocalGet(index) => stack.push(locals[*index as usize]),
                Ins::LocalSet(index) => {
                    let value = pop(stack)?;
                    locals[*index as usize] = value;
                }
                Ins::LocalTee(index) => {
                    let value = *stack.last().ok_or(Trap::Unreachable)?;
                    locals[*index as usize] = value;
                }
                Ins::I32Const(value) => stack.push(Value::I32(*value)),
                Ins::I64Const(value) => stack.push(Value::I64(*value)),
                Ins::I32Eqz => {
                    let value = pop(stack)?.as_i64();
                    stack.push(Value::I32(if value == 0 { 1 } else { 0 }));
                }
                Ins::I64Eqz => {
                    let value = pop(stack)?.as_i64();
                    stack.push(Value::I32(if value == 0 { 1 } else { 0 }));
                }
                Ins::I32WrapI64 => {
                    let value = pop(stack)?.as_i64();
                    stack.push(Value::I32(value as i32));
                }
                Ins::I64ExtendI32S => {
                    let value = pop(stack)?.as_i64();
                    stack.push(Value::I64(value));
                }
                Ins::I64Load(offset) => {
                    let at = pop(stack)?.as_i64() as usize + *offset as usize;
                    stack.push(Value::I64(self.load(at)?));
                }
                Ins::I32Load(offset) => {
                    let at = pop(stack)?.as_i64() as usize + *offset as usize;
                    stack.push(Value::I32(self.load(at)? as i32));
                }
                Ins::I64Store(offset) | Ins::I32Store(offset) => {
                    // The width itself is [`crate::validate`]'s job now: a
                    // module that reaches here already validated, so
                    // whatever is on the stack is the width the store
                    // declared.
                    let value = pop(stack)?;
                    let at = pop(stack)?.as_i64() as usize + *offset as usize;
                    self.store(at, value.as_i64())?;
                }
                Ins::I32Load8U(offset) => {
                    let at = pop(stack)?.as_i64() as usize + *offset as usize;
                    let byte = *self.memory.get(at).ok_or(Trap::OutOfBounds)?;
                    stack.push(Value::I32(byte as i32));
                }
                Ins::I32Store8(offset) => {
                    let value = pop(stack)?.as_i64();
                    let at = pop(stack)?.as_i64() as usize + *offset as usize;
                    let place = self.memory.get_mut(at).ok_or(Trap::OutOfBounds)?;
                    *place = value as u8;
                }
                Ins::MemorySize => {
                    stack.push(Value::I32((self.memory.len() / PAGE) as i32));
                }
                Ins::MemoryGrow => {
                    let pages = pop(stack)?.as_i64();
                    let was = (self.memory.len() / PAGE) as i32;
                    // A ceiling, so a program whose growth is unbounded stops
                    // here rather than taking the machine down with it. The
                    // engine's answer for "I would rather not" is -1, and the
                    // module already handles it, so this is the same refusal
                    // a real engine under memory pressure gives.
                    let wanted = was as i64 + pages;
                    if pages < 0 || wanted > MEMORY_PAGES_CEILING as i64 {
                        stack.push(Value::I32(-1));
                    } else {
                        self.memory.resize(wanted as usize * PAGE, 0);
                        stack.push(Value::I32(was));
                    }
                }
                other => self.arithmetic(other, stack)?,
            }
        }
        Ok(Flow::Normal)
    }

    fn load(&self, at: usize) -> Result<i64, Trap> {
        let bytes = self
            .memory
            .get(at..at + 8)
            .ok_or(Trap::OutOfBounds)?
            .try_into()
            .expect("eight bytes");
        Ok(i64::from_le_bytes(bytes))
    }

    fn store(&mut self, at: usize, value: i64) -> Result<(), Trap> {
        let place = self.memory.get_mut(at..at + 8).ok_or(Trap::OutOfBounds)?;
        place.copy_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn arithmetic(&mut self, instruction: &Ins, stack: &mut Vec<Value>) -> Result<(), Trap> {
        let right = pop(stack)?.as_i64();
        let left = pop(stack)?.as_i64();

        let value = match instruction {
            Ins::I32Add | Ins::I64Add => Value::I64(left.wrapping_add(right)),
            Ins::I32Sub | Ins::I64Sub => Value::I64(left.wrapping_sub(right)),
            Ins::I32Mul | Ins::I64Mul => Value::I64(left.wrapping_mul(right)),
            Ins::I64Xor => Value::I64(left ^ right),
            Ins::I64DivS => {
                if right == 0 {
                    return Err(Trap::DivideByZero);
                }
                Value::I64(left.wrapping_div(right))
            }
            Ins::I64RemS => {
                if right == 0 {
                    return Err(Trap::DivideByZero);
                }
                Value::I64(left.wrapping_rem(right))
            }
            Ins::I32Eq | Ins::I64Eq => boolean(left == right),
            Ins::I32Ne | Ins::I64Ne => boolean(left != right),
            Ins::I32LtS | Ins::I64LtS => boolean(left < right),
            Ins::I32LeS | Ins::I64LeS => boolean(left <= right),
            Ins::I32GtS | Ins::I64GtS => boolean(left > right),
            Ins::I32GeS | Ins::I64GeS => boolean(left >= right),
            Ins::I32And => boolean(left != 0 && right != 0),
            Ins::I32Or => boolean(left != 0 || right != 0),
            other => return Err(Trap::Unimplemented(format!("{other:?}"))),
        };

        // An i32 operation on i64 operands only happens where the compiler
        // put booleans in, and those stay in range, so the width is decided
        // by what the instruction produces rather than by the operands.
        stack.push(match instruction {
            Ins::I32Add | Ins::I32Sub | Ins::I32Mul => Value::I32(value.as_i64() as i32),
            _ => value,
        });
        Ok(())
    }
}

fn boolean(value: bool) -> Value {
    Value::I32(if value { 1 } else { 0 })
}

fn pop(stack: &mut Vec<Value>) -> Result<Value, Trap> {
    stack.pop().ok_or(Trap::Unreachable)
}

fn call_span(mapped: Option<InstructionSpan>) -> Option<Span> {
    mapped
        .filter(|mapped| mapped.role == SpanRole::Call)
        .map(|mapped| mapped.span)
}

fn blame_call_site(trap: Trap, call_site: Option<Span>) -> Trap {
    match trap {
        Trap::Failed {
            code,
            message,
            span,
            blame_caller,
        } if code == deed_mir::codes::PRECONDITION_FAILED && blame_caller => Trap::Failed {
            code,
            message,
            span: call_site.or(span),
            blame_caller: false,
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasm::{Func, FuncType};

    fn module_with(body: Vec<Ins>, params: Vec<ValType>, results: Vec<ValType>) -> Module {
        let mut module = Module::new();
        let type_index = module.intern_type(FuncType { params, results });
        let func = module.add_func(Func {
            type_index,
            locals: Vec::new(),
            body,
        });
        module.export("f", func);
        module
    }

    /// A module that asks for more memory gets it, and the answer is the
    /// size it had before, which is what the growth loop compares against.
    #[test]
    fn growing_the_memory_answers_with_the_size_it_had() {
        let mut module = module_with(
            vec![
                Ins::I32Const(2),
                Ins::MemoryGrow,
                Ins::I64ExtendI32S,
                Ins::MemorySize,
                Ins::I64ExtendI32S,
                Ins::I64Add,
            ],
            vec![],
            vec![ValType::I64],
        );
        module.memory_pages = Some(3);

        // Three before, five after: the answer is the three, and the size it
        // is asked for afterwards is the five.
        assert_eq!(call(&module, "f", &[]), Ok(Some(Value::I64(8))));
    }

    /// A host that will not grow it answers -1, and the module is written to
    /// stop rather than carry on writing somewhere it does not have.
    ///
    /// Both halves matter and only together: a runner that always grew would
    /// pass a test for the first, and a module that ignored the answer would
    /// reach the end of memory somewhere else and blame the wrong
    /// instruction.
    #[test]
    fn a_growth_the_host_refuses_answers_with_minus_one() {
        let mut module = module_with(
            vec![Ins::I32Const(i32::MAX), Ins::MemoryGrow, Ins::I64ExtendI32S],
            vec![],
            vec![ValType::I64],
        );
        module.memory_pages = Some(1);

        assert_eq!(call(&module, "f", &[]), Ok(Some(Value::I64(-1))));
    }

    /// And asking for fewer pages than none is refused the same way rather
    /// than shrinking the memory under whatever is already in it.
    #[test]
    fn a_growth_of_less_than_nothing_is_refused() {
        let mut module = module_with(
            vec![Ins::I32Const(-1), Ins::MemoryGrow, Ins::I64ExtendI32S],
            vec![],
            vec![ValType::I64],
        );
        module.memory_pages = Some(2);

        assert_eq!(call(&module, "f", &[]), Ok(Some(Value::I64(-1))));
    }

    /// Asking for no more pages is not a refusal. A module that read it as
    /// one would stop the first time an allocation already fitted.
    #[test]
    fn a_growth_of_nothing_answers_the_size_it_already_had() {
        let mut module = module_with(
            vec![Ins::I32Const(0), Ins::MemoryGrow, Ins::I64ExtendI32S],
            vec![],
            vec![ValType::I64],
        );
        module.memory_pages = Some(4);

        assert_eq!(call(&module, "f", &[]), Ok(Some(Value::I64(4))));
    }

    /// The far edge of what this runner will hand out, on both sides of it.
    ///
    /// One page either way, because a limit that is only tested from a long
    /// way off is a limit whose comparison could be any of four.
    #[test]
    fn the_last_page_this_runner_will_give_is_the_last_one() {
        let grow_by = |pages: i32, start: u32| {
            let mut module = module_with(
                vec![Ins::I32Const(pages), Ins::MemoryGrow, Ins::I64ExtendI32S],
                vec![],
                vec![ValType::I64],
            );
            module.memory_pages = Some(start);
            call(&module, "f", &[])
        };

        let ceiling = MEMORY_PAGES_CEILING as i32;
        assert_eq!(
            grow_by(ceiling - 1, 1),
            Ok(Some(Value::I64(1))),
            "growing to exactly the ceiling is allowed"
        );
        assert_eq!(
            grow_by(ceiling, 1),
            Ok(Some(Value::I64(-1))),
            "and one page past it is not"
        );
    }

    /// The loop every allocation runs, on a memory small enough that the
    /// first growth answers with one page.
    ///
    /// A one is what a refusal is not, and the module tells them apart by the
    /// sign. Reading the sentinel as `1` stops a program the first time it
    /// grows a one-page memory, which every other test here is too big to
    /// notice.
    #[test]
    fn the_growth_loop_reads_a_size_of_one_as_a_size_and_not_a_refusal() {
        let mut body = vec![
            Ins::I32Const(crate::layout::BUMP as i32),
            Ins::I64Const(100 * 1024),
            Ins::I64Store(0),
        ];
        body.extend(crate::runtime::grow_to_fit());
        body.push(Ins::I64Const(7));

        let mut module = module_with(body, vec![], vec![ValType::I64]);
        module.memory_pages = Some(1);

        assert_eq!(call(&module, "f", &[]), Ok(Some(Value::I64(7))));
    }

    /// The loop every allocation runs, against a size nothing will grow to.
    ///
    /// It has to stop. Reading the refusal wrongly does not answer wrongly,
    /// it asks again forever, so what this pins is that the module stops at
    /// the instruction that could not be satisfied rather than somewhere
    /// later or never.
    #[test]
    fn the_growth_loop_stops_when_the_host_will_not_grow_it() {
        let mut body = vec![
            Ins::I32Const(crate::layout::BUMP as i32),
            Ins::I64Const(i64::from(i32::MAX) * 64 * 1024),
            Ins::I64Store(0),
        ];
        body.extend(crate::runtime::grow_to_fit());
        body.push(Ins::I64Const(0));

        let mut module = module_with(body, vec![], vec![ValType::I64]);
        module.memory_pages = Some(1);

        assert_eq!(call(&module, "f", &[]), Err(Trap::Unreachable));
    }

    #[test]
    fn arithmetic_comes_back_with_an_answer() {
        let module = module_with(
            vec![Ins::LocalGet(0), Ins::LocalGet(1), Ins::I64Add],
            vec![ValType::I64, ValType::I64],
            vec![ValType::I64],
        );
        let answer = call(&module, "f", &[Value::I64(2), Value::I64(3)]).expect("this runs");
        assert_eq!(answer, Some(Value::I64(5)));
    }

    #[test]
    fn a_branch_picks_one_arm_and_not_the_other() {
        let module = module_with(
            vec![
                Ins::LocalGet(0),
                Ins::If {
                    result: Some(ValType::I64),
                    then: vec![Ins::I64Const(10)],
                    otherwise: vec![Ins::I64Const(20)],
                },
            ],
            vec![ValType::I32],
            vec![ValType::I64],
        );
        assert_eq!(
            call(&module, "f", &[Value::I32(1)]),
            Ok(Some(Value::I64(10)))
        );
        assert_eq!(
            call(&module, "f", &[Value::I32(0)]),
            Ok(Some(Value::I64(20)))
        );
    }

    #[test]
    fn dividing_by_zero_says_so_rather_than_answering() {
        let module = module_with(
            vec![Ins::I64Const(1), Ins::I64Const(0), Ins::I64DivS],
            vec![],
            vec![ValType::I64],
        );
        assert_eq!(call(&module, "f", &[]), Err(Trap::DivideByZero));
    }

    /// A loop with no way out has to end the test rather than the machine.
    #[test]
    fn a_walk_that_never_ends_runs_out_of_budget() {
        let module = module_with(
            vec![Ins::Loop {
                result: None,
                body: vec![Ins::Br(0)],
            }],
            vec![],
            vec![],
        );
        assert_eq!(call(&module, "f", &[]), Err(Trap::TooLong));
    }

    #[test]
    fn an_export_nobody_declared_is_an_error_rather_than_a_panic() {
        let module = module_with(vec![], vec![], vec![]);
        assert!(matches!(
            call(&module, "nonesuch", &[]),
            Err(Trap::Unimplemented(_))
        ));
    }

    #[test]
    fn a_host_offer_matches_module_and_name_as_one_pair() {
        let mut host = Host::new();
        host.offer("deed:io", "read", |_| Ok(Some(Value::I64(1))));
        host.offer("deed:clock", "write", |_| Ok(Some(Value::I64(2))));

        assert!(host.implementation_for("deed:io", "write").is_none());

        host.offer("deed:io", "write", |_| Ok(Some(Value::I64(3))));
        let implementation = host
            .implementation_for("deed:io", "write")
            .expect("the exact offer should match");
        let mut memory = Vec::new();
        let nothing: [Value; 0] = [];
        assert_eq!(
            implementation(HostCall::new(&nothing, &mut memory)),
            Ok(Some(Value::I64(3)))
        );
    }

    /// The seam that makes a real host possible: a string argument is an
    /// address, and reading it is the difference between answering
    /// `Io.write` and only being able to count that it happened.
    #[test]
    fn a_host_reads_the_string_a_module_hands_it() {
        let mut memory = vec![0u8; 128];
        // A string at address 32: two characters, three bytes.
        memory[32..40].copy_from_slice(&2u64.to_le_bytes());
        memory[40..48].copy_from_slice(&3u64.to_le_bytes());
        memory[48..51].copy_from_slice("hé".as_bytes());

        let call = HostCall::new(&[Value::I64(32)], &mut memory);
        assert_eq!(call.text(0).as_deref(), Some("hé"));
        assert_eq!(call.text(1), None, "there is no second argument");
    }
    /// And the way back: what a host answers with has to be a value of the
    /// program's, allocated where the program allocates.
    ///
    /// A string carries two counts, and they answer different questions:
    /// `length` in the language counts characters, and reading the bytes back
    /// needs the byte count. A word that spells one of them out of the other
    /// is a word that is right until somebody writes an accent.
    #[test]
    fn a_host_writes_a_string_the_module_can_read_back() {
        let mut memory = vec![0u8; 128];
        memory[..8].copy_from_slice(&64u64.to_le_bytes());

        let nothing: [Value; 0] = [];
        let mut call = HostCall::new(&nothing, &mut memory);
        let answer = call.write_text("née").expect("there is room");
        assert_eq!(answer, Value::I64(64));

        let handed = [answer];
        let read = HostCall::new(&handed, &mut memory);
        assert_eq!(read.text(0).as_deref(), Some("née"));
        assert_eq!(
            u64::from_le_bytes(memory[64..72].try_into().unwrap()),
            3,
            "three characters"
        );
        assert_eq!(
            u64::from_le_bytes(memory[72..80].try_into().unwrap()),
            4,
            "four bytes, and the two counts are not the same question"
        );
        assert_eq!(
            u64::from_le_bytes(memory[..8].try_into().unwrap()),
            64 + crate::layout::string_size(4) as u64,
            "the bump pointer moves past what was written"
        );
    }

    /// A list, which is how `Io.list` and `Io.args` answer.
    ///
    /// The length goes first and the elements follow it, which is the whole
    /// of the layout and also three chances to write a word one slot out.
    #[test]
    fn a_host_writes_a_list_the_module_can_read_back() {
        let mut memory = vec![0u8; 128];
        memory[..8].copy_from_slice(&48u64.to_le_bytes());

        let nothing: [Value; 0] = [];
        let mut call = HostCall::new(&nothing, &mut memory);
        let list = call
            .write_list(&[Value::I64(7), Value::I64(9), Value::I64(11)])
            .expect("there is room");
        assert_eq!(list, Value::I64(48));

        let word = |at: usize| i64::from_le_bytes(memory[at..at + 8].try_into().unwrap());
        assert_eq!(word(48), 3, "the length comes first");
        assert_eq!(word(56), 7);
        assert_eq!(word(64), 9);
        assert_eq!(word(72), 11);
        assert_eq!(
            word(0),
            48 + crate::layout::list_size(3) as i64,
            "the bump pointer moves past the whole list"
        );
    }

    /// An aggregate, which is how every `Result` a host answers with is
    /// built. The tag goes first and the fields follow it.
    #[test]
    fn a_host_writes_an_aggregate_with_its_tag_first() {
        let mut memory = vec![0u8; 128];
        memory[..8].copy_from_slice(&32u64.to_le_bytes());

        let nothing: [Value; 0] = [];
        let mut call = HostCall::new(&nothing, &mut memory);
        let tagged = call
            .write_aggregate(Some(1), &[Value::I64(5)])
            .expect("there is room");
        assert_eq!(tagged, Value::I64(32));

        // A record has nothing to tell apart, so it has no tag and its first
        // field sits where the tag would have been.
        let mut call = HostCall::new(&nothing, &mut memory);
        let bare = call
            .write_aggregate(None, &[Value::I64(6)])
            .expect("there is room");

        let word = |at: usize| i64::from_le_bytes(memory[at..at + 8].try_into().unwrap());
        assert_eq!(word(32), 1, "the tag");
        assert_eq!(word(40), 5, "and the field after it");
        assert_eq!(word(bare.as_i64() as usize), 6);
    }

    /// A host that ran out of room says so rather than writing over the
    /// program it is answering.
    #[test]
    fn a_host_that_cannot_fit_an_answer_does_not_write_one() {
        let mut memory = vec![0u8; 24];
        memory[..8].copy_from_slice(&16u64.to_le_bytes());
        let nothing: [Value; 0] = [];
        let mut call = HostCall::new(&nothing, &mut memory);
        assert_eq!(call.write_text("more than fits"), None);
    }

    /// And one that exactly fits still fits.
    ///
    /// The half that makes the test above worth having: a host that refused
    /// every answer would pass it, and the boundary is where an off-by-one
    /// lives.
    #[test]
    fn a_host_answer_that_exactly_fills_what_is_left_is_written() {
        let room = crate::layout::string_size(2) as usize;
        let mut memory = vec![0u8; 64 + room];
        memory[..8].copy_from_slice(&64u64.to_le_bytes());
        let nothing: [Value; 0] = [];
        let mut call = HostCall::new(&nothing, &mut memory);
        let answer = call.write_text("hi").expect("it fits to the byte");

        let handed = [answer];
        assert_eq!(
            HostCall::new(&handed, &mut memory).text(0).as_deref(),
            Some("hi")
        );
    }

    #[test]
    fn only_call_sites_are_candidates_for_caller_blame() {
        let span = Span::new(10, 20);
        assert_eq!(
            call_span(Some(InstructionSpan {
                offset: 7,
                span,
                role: SpanRole::Call,
            })),
            Some(span)
        );
        assert_eq!(
            call_span(Some(InstructionSpan {
                offset: 7,
                span,
                role: SpanRole::Trap,
            })),
            None
        );
    }

    #[test]
    fn only_an_unassigned_precondition_moves_to_the_call_site() {
        let callee = Span::new(1, 2);
        let caller = Span::new(10, 20);
        let failed = |code: &str, blame_caller| Trap::Failed {
            code: code.to_string(),
            message: "failed".to_string(),
            span: Some(callee),
            blame_caller,
        };

        assert_eq!(
            blame_call_site(
                failed(deed_mir::codes::PRECONDITION_FAILED, true),
                Some(caller)
            ),
            Trap::Failed {
                code: deed_mir::codes::PRECONDITION_FAILED.to_string(),
                message: "failed".to_string(),
                span: Some(caller),
                blame_caller: false,
            }
        );
        assert_eq!(
            blame_call_site(
                failed(deed_mir::codes::PRECONDITION_FAILED, false),
                Some(caller)
            ),
            failed(deed_mir::codes::PRECONDITION_FAILED, false)
        );
        assert_eq!(
            blame_call_site(
                failed(deed_mir::codes::ASSERTION_FAILED, true),
                Some(caller)
            ),
            failed(deed_mir::codes::ASSERTION_FAILED, true)
        );
    }

    /// This runner does not validate on its own, but [`crate::call`] runs
    /// [`crate::validate::validate`] first, so a store handed the wrong
    /// width is refused before a byte of the module runs rather than
    /// silently accepted the way this runner alone would take it.
    #[test]
    fn a_store_handed_the_wrong_width_says_so_rather_than_running() {
        let mut module = module_with(
            vec![Ins::I32Const(0), Ins::I32Const(7), Ins::I64Store(0)],
            vec![],
            vec![],
        );
        module.memory_pages = Some(1);
        assert!(
            matches!(call(&module, "f", &[]), Err(Trap::Invalid(_))),
            "an i32 through an i64.store should be refused"
        );

        let mut widened = module_with(
            vec![
                Ins::I32Const(0),
                Ins::I32Const(7),
                Ins::I64ExtendI32S,
                Ins::I64Store(0),
            ],
            vec![],
            vec![],
        );
        widened.memory_pages = Some(1);
        assert_eq!(call(&widened, "f", &[]), Ok(None));
    }

    /// A byte goes where the offset says, and comes back from there.
    ///
    /// The offset is what makes these two instructions addressable rather
    /// than a pair that only ever reads address zero, and a string operation
    /// is nothing but a walk over offsets.
    #[test]
    fn a_byte_is_stored_and_loaded_at_the_offset_it_names() {
        let mut module = module_with(
            vec![
                // memory[24] = 200, through a base of 20 and an offset of 4
                Ins::I32Const(20),
                Ins::I32Const(200),
                Ins::I32Store8(4),
                // and read back the same way
                Ins::I32Const(16),
                Ins::I32Load8U(8),
                Ins::I64ExtendI32S,
                Ins::Return,
            ],
            vec![],
            vec![ValType::I64],
        );
        module.memory_pages = Some(1);
        assert_eq!(
            call(&module, "f", &[]),
            Ok(Some(Value::I64(200))),
            "a byte written at 20 + 4 is the byte read at 16 + 8"
        );
    }
}

//! Lowering the checked tree into [`crate::Program`].
//!
//! The tree this reads has already been resolved, typed and effect-checked,
//! so nothing here decides anything: a name is looked up rather than
//! resolved, a type is read off the table the checker filled rather than
//! inferred, and an operator's meaning comes from the type of its operands
//! rather than from a second set of rules. Anywhere this had to make a
//! judgement, it would be a second checker, and the two of them disagreeing
//! is the failure this arrangement exists to rule out.
//!
//! What is not lowered yet is refused by name. See [`Unlowered`].

use std::collections::{HashMap, HashSet};

use deed_ast::{self as ast, Item, Module};
use deed_diagnostics::Span;
use deed_resolve::{DefId, DefKind, Resolutions};
use deed_typeck::Tier;
use deed_typeck::Types;
use deed_typeck::ty::Ty as CheckedTy;

use crate::{BinaryOp, Block, Expr, Function, Local, Program, Stmt, Ty, UnaryOp};

/// A shape the lowering does not handle yet, named rather than approximated.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Unlowered {
    pub what: String,
    pub span: Span,
}

impl std::fmt::Display for Unlowered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is not lowered yet", self.what)
    }
}

fn unlowered(what: &str, span: Span) -> Unlowered {
    Unlowered {
        what: what.to_string(),
        span,
    }
}

#[derive(Clone, Copy)]
enum Nominal<'a> {
    Record(&'a ast::RecordDecl),
    Choice(&'a ast::ChoiceDecl),
}

impl Nominal<'_> {
    fn generics(&self) -> &[ast::Ident] {
        match self {
            Self::Record(record) => &record.generics,
            Self::Choice(choice) => &choice.generics,
        }
    }
}

/// One checked module, for a caller that has more than one.
///
/// A call into another module needs that module's syntax to lower a body
/// from, and its own resolutions and types to read it with. A `DefId` is an
/// index into one module's table and a `Span` is an offset into one file, so
/// neither means anything on the other side and the three travel together.
pub struct Alongside<'a> {
    pub module: &'a Module,
    pub resolutions: &'a Resolutions,
    pub types: &'a Types,
}

/// Lowers every function a module declares.
///
/// Takes the whole checked module rather than one function, because a call
/// needs the callee's index and a function may call one declared below it.
///
/// Test blocks are not lowered. See [`lower_with_tests`] for a version that
/// includes them.
pub fn lower(
    module: &Module,
    resolutions: &Resolutions,
    types: &Types,
) -> Result<Program, Unlowered> {
    lower_impl(module, resolutions, types, &[], false)
}

/// Lowers a module that calls into others, with those others alongside.
///
/// Only what is reached is lowered. A module that ships thirty functions and
/// is imported for one contributes one, which matters because the rest of it
/// may use shapes this backend cannot compile and refusing the whole program
/// over a function nobody called would be wrong.
pub fn lower_alongside(
    module: &Module,
    resolutions: &Resolutions,
    types: &Types,
    alongside: &[Alongside<'_>],
) -> Result<Program, Unlowered> {
    lower_impl(module, resolutions, types, alongside, false)
}

/// Lowers every function a module declares, and also lowers test blocks.
///
/// Test blocks that cannot be lowered are silently skipped; the backend
/// compiles a subset of the language on purpose. The blocks that do lower
/// are in [`Program::tests`].
///
/// See [`lower`] for the version without test blocks.
pub fn lower_with_tests(
    module: &Module,
    resolutions: &Resolutions,
    types: &Types,
) -> Result<Program, Unlowered> {
    lower_impl(module, resolutions, types, &[], true)
}

/// The same, with the modules this one calls into alongside.
pub fn lower_with_tests_alongside(
    module: &Module,
    resolutions: &Resolutions,
    types: &Types,
    alongside: &[Alongside<'_>],
) -> Result<Program, Unlowered> {
    lower_impl(module, resolutions, types, alongside, true)
}

/// Everything about one module that lowering a body from it needs.
///
/// Built for every module the caller handed over, before any body is
/// lowered, because a call into another module has to be able to read that
/// module's syntax with that module's tables and no others.
struct Unit<'a> {
    /// What the module calls itself, which is what a `use` on the other side
    /// names it by.
    path: String,
    module: &'a Module,
    resolutions: &'a Resolutions,
    types: &'a Types,
    layouts: HashMap<String, crate::LayoutId>,
    alias_types: HashMap<String, Ty>,
    aliases: HashMap<String, &'a ast::TypeAlias>,
    nominals: HashMap<String, Nominal<'a>>,
    /// Every function the module declares, in the order it declares them.
    order: Vec<&'a ast::FnDecl>,
    declarations: HashMap<String, &'a ast::FnDecl>,
    effects: HashMap<String, crate::EffectId>,
    signatures: HashMap<String, &'a ast::EffectDecl>,
    handlers: HashMap<String, &'a ast::HandlerDecl>,
    /// Which unit declares each handler this one can install.
    ///
    /// A handler's operations are code, and code is read against the tables
    /// of the module it was written in. Borrowing the declaration is enough to
    /// install one and not enough to lower it: every name in an operation body
    /// belongs to the other module's resolutions, so lowering it here found
    /// nothing at all.
    handler_from: HashMap<String, usize>,
    guards: HashMap<Span, Guard>,
    refinements: HashMap<DefId, Refinement<'a>>,
    /// Functions this module hands over as values or binds to an operator.
    ///
    /// Their contracts cannot be skipped on the strength of direct calls
    /// alone: an indirect call through the value can pass an argument that
    /// breaks a clause no direct caller would break.
    value_used: HashSet<DefId>,
}

struct Lowering<'a> {
    /// Every module the caller handed over, subject first.
    units: &'a [Unit<'a>],
    /// Which of them the body being lowered is written in.
    ///
    /// The fields below are that unit's, swapped in and out around a body
    /// from another module rather than looked up on every read: a `Span` is
    /// an offset into one file and a `DefId` is an index into one table, so
    /// reading a body with the wrong module's tables would answer rather than
    /// fail.
    at: usize,
    resolutions: &'a Resolutions,
    types: &'a Types,
    by_def: &'a HashMap<DefId, crate::FuncId>,
    layouts: &'a HashMap<String, crate::LayoutId>,
    alias_types: &'a HashMap<String, Ty>,
    /// Every layout the module declares, copied rather than borrowed so a
    /// closure body can be added to the program while one is being lowered.
    shapes: Vec<crate::Layout>,
    /// How many functions the program already has, since a closure body
    /// becomes one and needs to know its own index.
    declared: usize,
    /// Closure bodies, lifted out and appended once everything is lowered.
    lifted: Vec<Function>,
    /// What each type parameter stands for in this copy of the function.
    ///
    /// Empty for a function declaring none, which is most of them. A generic
    /// function is lowered once per set of type arguments it is called with,
    /// and this is what tells the copies apart.
    bindings: HashMap<String, Ty>,
    /// Every function the module declares, by name, so a generic one can be
    /// lowered again when a call needs a copy it does not have.
    declarations: &'a HashMap<String, &'a ast::FnDecl>,
    /// Which copies already exist, by the name they were given.
    instantiated: &'a mut HashMap<String, crate::FuncId>,
    /// Which effect each name stands for.
    effects: &'a HashMap<String, crate::EffectId>,
    /// What each effect declares, since a handler operation writes no types
    /// of its own and inherits them from here.
    signatures: &'a HashMap<String, &'a ast::EffectDecl>,
    handlers: &'a HashMap<String, &'a ast::HandlerDecl>,
    aliases: &'a HashMap<String, &'a ast::TypeAlias>,
    nominals: &'a HashMap<String, Nominal<'a>>,
    /// Which handlers have been lowered, by name: the effect they answer
    /// for, the shape of their state, and a function per operation. A
    /// handler is one set of bodies however many `with` blocks name it, so
    /// this is worked out once and the installations share it.
    answered: &'a mut HashMap<String, (crate::EffectId, crate::LayoutId, Vec<crate::FuncId>)>,
    /// Inside a handler operation: the shape of the state and the slot
    /// holding it. `None` everywhere else, which is what makes writing to
    /// state outside a handler impossible to lower rather than merely
    /// rejected.
    state: Option<(crate::LayoutId, Local)>,
    /// The shape the expression being lowered has to come out as, when
    /// something around it says so. Only an equality does today, and only a
    /// `Result` with a half nobody wrote down reads it.
    expected: Option<Ty>,
    function: Function,
    /// The accumulator of the walk being lowered, when that walk builds one
    /// list rather than one a turn.
    ///
    /// A slot rather than a name, so a `push` onto anything else inside the
    /// same body is still the copy it always was.
    appending: Option<Appending>,
    /// Where each bound name lives.
    slots: HashMap<DefId, Local>,
    /// Every refinement the checker could not settle, by the span of the
    /// expression that has to satisfy it.
    ///
    /// Read off the checker's own table rather than worked out again here,
    /// for the reason `deed_driver::Checked::guards` gives: when the two were
    /// separate the checker said "so it becomes a runtime check" over places
    /// that had no check.
    guards: &'a HashMap<Span, Guard>,
    /// What each refinement says, and what name it says it about.
    refinements: &'a HashMap<DefId, Refinement<'a>>,
    /// Whether a refinement's own predicate is being lowered.
    ///
    /// A predicate is an ordinary expression and is lowered as one, so
    /// without this a guard inside one would ask for itself forever.
    checking: bool,
    /// The postconditions checked on every return of the function being
    /// lowered. `None` in closures, handler operations and test bodies.
    postconditions: Option<Postconditions>,
    /// The locals holding `old(...)` values while an `ensures` clause is being
    /// lowered. Looked up by the span of the `old(...)` expression.
    old_values: HashMap<Span, Local>,
}

/// What a function has promised on the way out, lowered once per function.
struct Postconditions {
    /// Holds the value being returned, so every `ensures` clause and every
    /// return path read the same one.
    result: Local,
    /// The clauses to check, in source order, each already lowered.
    clauses: Vec<PostconditionClause>,
    /// `old(...)` captures, run after the preconditions and before the body.
    entry: Vec<Stmt>,
    /// The function name for the failure sentence.
    name: String,
}

/// One lowered `ensures` clause.
struct PostconditionClause {
    /// The Bool condition, with `result` already bound to a local.
    condition: Expr,
    /// Where to store the payload for this clause when the return type is a
    /// `Result`: `(local, layout, outcome variant)`.
    binding: Option<(Local, crate::LayoutId, usize)>,
    /// Which result outcome this clause applies to, when the return type is a
    /// `Result`. Guards both the payload read and the condition.
    guard_variant: Option<(crate::LayoutId, usize)>,
    /// The clause's span, for a failed postcondition trap.
    span: Span,
}

/// Where the walk being lowered writes the block it is building.
///
/// Both cases name a slot rather than a name, so a `push` onto anything else
/// inside the same body is still the copy it always was.
enum Appending {
    /// The accumulator is the list.
    Whole(Local),
    /// The accumulator is a record, and these of its fields are the lists.
    Fields(Local, Vec<usize>),
}

/// One refinement, as the lowering needs it.
struct Refinement<'a> {
    /// What has to hold, which is an ordinary expression.
    predicate: &'a ast::Expr,
    /// The `value` the predicate talks about. `None` for a predicate that
    /// never mentions it, which is a predicate with nothing to bind.
    subject: Option<DefId>,
    /// What the refinement is called, for the sentence a failure prints.
    name: String,
}

/// A refinement one expression has to satisfy at runtime.
#[derive(Clone, Copy)]
struct Guard {
    refinement: DefId,
    /// Whether the value is the one inside the `ok` rather than the
    /// expression itself. A `Result` that came back from a call has nothing
    /// naming its payload, so the obligation lands on the whole expression
    /// and has to say that what it is about is one level in.
    inside_ok: bool,
}

/// One module's tables, held while another module's are in place.
struct Entered<'a> {
    at: usize,
    resolutions: &'a Resolutions,
    types: &'a Types,
    layouts: &'a HashMap<String, crate::LayoutId>,
    alias_types: &'a HashMap<String, Ty>,
    declarations: &'a HashMap<String, &'a ast::FnDecl>,
    effects: &'a HashMap<String, crate::EffectId>,
    signatures: &'a HashMap<String, &'a ast::EffectDecl>,
    handlers: &'a HashMap<String, &'a ast::HandlerDecl>,
    aliases: &'a HashMap<String, &'a ast::TypeAlias>,
    nominals: &'a HashMap<String, Nominal<'a>>,
    guards: &'a HashMap<Span, Guard>,
    refinements: &'a HashMap<DefId, Refinement<'a>>,
}

mod body;
mod calls;
mod post;
mod setup;
mod tables;
mod walk;

use post::*;
use tables::*;

/// Which of the split operators an operator means here.
///
/// The surface language has five operators that mean more than one thing,
/// and the operand type is what tells them apart. That question is answered
/// once, here, so nothing downstream has to ask it again.
fn binary(op: ast::BinaryOp, operand: &Ty, span: Span) -> Result<BinaryOp, Unlowered> {
    Ok(match op {
        ast::BinaryOp::Add => match operand {
            Ty::Int => BinaryOp::AddInt,
            Ty::Str => BinaryOp::ConcatStr,
            _ => return Err(unlowered("`+` on this type", span)),
        },
        ast::BinaryOp::Sub => BinaryOp::SubInt,
        ast::BinaryOp::Mul => BinaryOp::MulInt,
        ast::BinaryOp::Div => BinaryOp::DivInt,
        ast::BinaryOp::Rem => BinaryOp::RemInt,
        ast::BinaryOp::Eq => BinaryOp::Eq,
        ast::BinaryOp::Ne => BinaryOp::Ne,
        ast::BinaryOp::And => BinaryOp::And,
        ast::BinaryOp::Or => BinaryOp::Or,
        ast::BinaryOp::Lt => order(operand, span, BinaryOp::LtInt, BinaryOp::LtStr)?,
        ast::BinaryOp::Le => order(operand, span, BinaryOp::LeInt, BinaryOp::LeStr)?,
        ast::BinaryOp::Gt => order(operand, span, BinaryOp::GtInt, BinaryOp::GtStr)?,
        ast::BinaryOp::Ge => order(operand, span, BinaryOp::GeInt, BinaryOp::GeStr)?,
    })
}

fn order(
    operand: &Ty,
    span: Span,
    on_int: BinaryOp,
    on_str: BinaryOp,
) -> Result<BinaryOp, Unlowered> {
    match operand {
        Ty::Int => Ok(on_int),
        Ty::Str => Ok(on_str),
        _ => Err(unlowered("an ordering on this type", span)),
    }
}

#[cfg(test)]
mod tests;

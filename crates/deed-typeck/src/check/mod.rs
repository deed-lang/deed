//! Type checking.
//!
//! Bidirectional and local. There is no global inference and no unification
//! variables, which is a decision worth stating plainly rather than leaving to
//! be inferred from the code.
//!
//! Three reasons. P2 puts a budget on how much language there is, and
//! Hindley-Milner is a lot of machinery to spend it on. P1 already requires a
//! signature to be complete, so the annotations that inference would save are
//! ones the language wants written anyway. And an error from local checking
//! points at the expression that caused it, rather than at wherever unification
//! happened to notice.
//!
//! The cost is real: every function annotates its parameters and its return
//! type. Inside a body, `let` still infers from its initialiser.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use deed_ast::{
    Accumulator, BinaryOp, Block, Ensures, Expr, FieldInit, FnDecl, HandlerDecl, Ident, Item,
    MatchArm, Module, Outcome, Pattern, Stmt, Type, TypeAlias, UnaryOp,
};
use deed_diagnostics::{Applicability, Diagnostic, FileId, Span};
use deed_resolve::{DefId, DefKind, ExportKind, Resolutions, RowLowering};

use crate::codes;
use crate::facts::{self, Facts, Guarantee, Promise, Range, Truth};
use crate::surface::{ClauseName, PRELUDE_MODULE, SurfaceItem, SurfaceRequires, World};
use crate::ty::{
    FieldTy, FnRow, Nominal, Obligation, Precondition, Tier, Ty, Types, VariantTy, bindings_for,
};

/// The prelude names that work on any type, so there is no one signature to
/// give them. Named in one place because the refusal and the note explaining it
/// have to agree: they did not, and a test that dropped one from the refusal
/// still passed on the strength of the other.
const GENERIC_BUILTINS: &[&str] = &["ok", "err", "at", "push", "repeat"];

pub struct Checked {
    pub types: Types,
    pub diagnostics: Vec<Diagnostic>,
}

impl Checked {
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(Diagnostic::is_error)
    }
}

/// Checks one resolved module. Always succeeds, possibly with diagnostics.
pub fn check(file: FileId, module: &Module, resolutions: &Resolutions, world: &World) -> Checked {
    let mut checker = Checker {
        file,
        resolutions,
        world,
        rows: RowLowering::of(module),
        types: Types::default(),
        diagnostics: Vec::new(),
        def_types: HashMap::new(),
        type_params: HashMap::new(),
        nominal_generics: HashMap::new(),
        effect_rows: module
            .items
            .iter()
            .filter_map(|item| match item {
                deed_ast::Item::Effect(effect) => {
                    Some((effect.name.name.clone(), effect.rows.clone()))
                }
                _ => None,
            })
            .collect(),
        enclosing_rows: Vec::new(),
        signatures: HashMap::new(),
        aliases: HashMap::new(),
        alias_targets: HashMap::new(),
        alias_stack: Vec::new(),
        returns: Vec::new(),
        facts: Facts::new(),
        refuting: false,
        in_closure: 0,
        outside_function: None,
        in_contract: false,
        walking: Vec::new(),
        operators: HashMap::new(),
        here: module
            .name
            .as_ref()
            .map(|name| name.to_string_path())
            .unwrap_or_default(),
    };

    checker.collect(module);
    checker.collect_operators(module);
    checker.check_duplicate_members(module);
    checker.check_module(module);

    Checked {
        types: checker.types,
        diagnostics: checker.diagnostics,
    }
}

#[derive(Clone)]
struct ParamTy {
    ty: Ty,
    span: Span,
}

/// Where a `return` or `?` inside the expression being checked goes.
///
/// A closure literal has no declared return type, so its site starts with no
/// type and takes the type of its first `return` (or its body's tail when it
/// has none). Returns inside a closure used to be checked against the
/// enclosing function's declared return type, which both accepted closures
/// whose returns disagreed with the `Fn(...) -> ...` type they were given and
/// rejected closures that returned a different type from their caller.
#[derive(Clone)]
enum ReturnSite {
    /// A declared function with its return type and the span it was written at.
    Function { ty: Ty, span: Span },
    /// A closure body. `returned` is the type of the first `return` seen, if
    /// any, and `tried` holds `?` error types that need the closure's final
    /// return type to be compared against.
    Closure {
        returned: Option<(Ty, Span)>,
        tried: Vec<(Ty, Span)>,
        span: Span,
    },
}

/// Where the expected type was written, for the label on a mismatch.
///
/// The file is `None` for the file being checked, which is everything except a
/// signature that came across a module boundary.
type Because = Option<(Option<FileId>, Span, String)>;

/// What is known about a value nothing in the source names.
///
/// There is one such value: the number inside the `ok` of a `Result` that came
/// back from a call. No expression stands for it, so what it is worth and where
/// it lives have to travel next to the `Result` that contains it.
#[derive(Clone, Copy, Default)]
struct Carried {
    /// The range a promise said it lands in.
    range: Option<Range>,
    /// Whether it is one level inside the expression being checked.
    inside_ok: bool,
}

/// The pieces of a `for`, so checking one takes an argument rather than seven.
struct Walk<'a> {
    binder: &'a Ident,
    index: Option<&'a Ident>,
    iterable: &'a Expr,
    accumulator: Option<&'a Accumulator>,
    keep: Option<&'a Expr>,
    body: &'a Block,
    span: Span,
}

/// What a caller has to guarantee, and the names the clauses talk about.
///
/// The clauses are kept as written rather than lowered to anything, because a
/// call site settles them by reading them with its own facts, and lowering
/// would mean deciding ahead of time which shapes are worth keeping.
#[derive(Debug)]
struct Requires {
    /// The definition of each parameter, in order, so a clause naming one can
    /// be told what was passed there.
    params: Vec<Option<DefId>>,
    origin: Origin,
}

/// Which module wrote the clauses, which decides how a name in one is read.
#[derive(Debug)]
enum Origin {
    /// This one. Every name in a clause resolves the way every other name in
    /// the file does.
    Here { clauses: Vec<Expr> },
    /// Another one, whose resolution this side does not have. The names were
    /// worked out where they were written and crossed as roles; see
    /// [`imported_name`] for the ids they stand for here.
    Elsewhere {
        /// The file the clauses are written in, so a label about one is drawn
        /// against the right bytes.
        file: FileId,
        declared: Rc<SurfaceRequires>,
    },
}

impl Requires {
    fn clauses(&self) -> &[Expr] {
        match &self.origin {
            Origin::Here { clauses } => clauses,
            Origin::Elsewhere { declared, .. } => &declared.clauses,
        }
    }
}

/// The id a name in an imported clause stands for while it is being read.
///
/// Invented rather than resolved, and safe to invent because nothing real ever
/// enters the table these are keys into. A call site building facts for an
/// imported clause writes them under exactly these ids and reads them back
/// under exactly these ids, so the numbers only have to agree with themselves.
/// The alternative, resolving the clause's spans against this module, would
/// not merely fail: it would answer about whatever this file happens to have
/// written at the same byte offset.
fn imported_name(name: ClauseName) -> DefId {
    match name {
        ClauseName::Length => DefId::from_raw(0),
        ClauseName::Param(index) => DefId::from_raw(index as u32 + 1),
    }
}

/// An operator, and the type it was written between two of: the module that
/// declares that type and its name there.
type OperatorKey = (BinaryOp, String, String);

/// The module a bound function is declared in, and its name there.
type OperatorTarget = (String, String);

#[derive(Clone)]
struct Signature {
    params: Vec<ParamTy>,
    ret: Ty,
    span: Span,
    /// Which file `span` and the parameter spans are offsets into. `None` is
    /// the file being checked, which is every signature declared at home.
    file: Option<FileId>,
    /// The type parameters this was declared with, in order, and where each
    /// was written. Empty for almost everything.
    generics: Vec<(String, Span)>,
    /// What the contract says a call performs, as a function type would write
    /// it. Named directly rather than called, a function is a value of that
    /// type, so this is what it has to fit.
    row: FnRow,
    /// What a call to this is known to hand back, from the declared return
    /// type and from the `ensures` clause. Promises nothing when nothing is.
    guarantee: Guarantee,
    /// The `where` clauses, for the call site to answer for.
    ///
    /// `None` rather than an empty list for the common case, so a signature
    /// with no contract costs no allocation. Shared, because a signature is
    /// cloned to instantiate it at a call and the clauses do not change.
    requires: Option<Rc<Requires>>,
}

/// The nominal type a variant or record pattern names.
enum PatternOwner {
    Local(DefId),
    External { module: String, name: String },
}

struct Checker<'a> {
    file: FileId,
    resolutions: &'a Resolutions,
    /// The lowered declarations of every other module being compiled.
    world: &'a World,
    /// How a row written in this module reads from anywhere else. The same
    /// lowering the exports table uses, so a row in a type and a row in a
    /// contract cannot mean two different things.
    rows: RowLowering,
    types: Types,
    diagnostics: Vec<Diagnostic>,
    /// Types of parameters, locals and handler state.
    def_types: HashMap<DefId, Ty>,
    /// Where each type parameter sits in the list its function declared.
    ///
    /// Keyed by definition, so two functions that both call theirs `T` never
    /// collide and the whole map can be one table rather than a stack of
    /// scopes.
    type_params: HashMap<DefId, (usize, Rc<str>)>,
    /// What each record and choice declared its type parameters as.
    ///
    /// Kept as names rather than a count, so a message about the wrong number
    /// of arguments can say which ones were wanted.
    nominal_generics: HashMap<DefId, Vec<String>>,
    /// The row variables each effect declared in this module takes.
    ///
    /// Keyed by name rather than by definition, because the two places that
    /// need it read a name off the syntax: a handler says which effect it
    /// implements, and an operation is written inside the effect that declares
    /// it.
    effect_rows: HashMap<String, Vec<deed_ast::Ident>>,
    /// Row variables in scope because of the declaration being walked rather
    /// than because of the signature being lowered. A handler's are its
    /// effect's, and they are empty everywhere else.
    enclosing_rows: Vec<deed_ast::Ident>,
    signatures: HashMap<DefId, Signature>,
    /// What each operator in scope means, by the type it was bound for.
    ///
    /// Keyed and answered by module path and type name rather than by
    /// definition, because a `DefId` is an index into one module's table and
    /// a binding travels with the type it was written for. The value is the
    /// module that declared the function and its name there, which is what
    /// both engines need to reach it: nothing imported the function, so
    /// nothing gave it a definition here.
    operators: HashMap<OperatorKey, OperatorTarget>,
    /// What this module is called, for keying its own bindings.
    here: String,
    aliases: HashMap<DefId, &'a TypeAlias>,
    alias_targets: HashMap<DefId, Ty>,
    alias_stack: Vec<DefId>,
    /// What `return` and `?` are targeting: the function being checked, or a
    /// closure body inside it.
    returns: Vec<ReturnSite>,
    /// What is known about the integers in scope, at the point being checked.
    ///
    /// This is the Proven tier. Without it, a refinement can only be
    /// discharged against a literal, which is a small enough slice of the tier
    /// that almost every refinement in real code became a runtime check.
    facts: Facts,
    /// Whether the expression being checked is one an `assert refuses` says
    /// will break its contract.
    ///
    /// A contract the checker can see will be broken is that statement being
    /// right rather than a mistake, so the two diagnostics that would report
    /// it are silent inside one, and nothing is recorded as discharged.
    refuting: bool,
    /// How many closure bodies deep the expression being checked is.
    ///
    /// A closure captures the frame by value, so every name it reads is a copy
    /// taken where the closure was written. Handler state is the one name that
    /// is not a frame binding, and reading it through a closure is `DEED4030`.
    /// A depth rather than a flag because a closure can be written inside a
    /// closure, and nothing else nests: a declaration cannot appear inside an
    /// expression, so the count is only ever unwound by the closure that
    /// raised it.
    in_closure: usize,
    /// What kind of non-function body is being checked, for `return` and `?`.
    ///
    /// A test block and a handler's `finally` block have no return type.
    /// Both used to pass `return` and `?` silently because the return stack
    /// was empty; the value of this explains what the statement or operator
    /// was written inside.
    outside_function: Option<&'static str>,
    /// Whether the expression being checked is a `where` or `ensures` clause.
    in_contract: bool,
    /// The binder of each `for` whose body is being checked, innermost last.
    ///
    /// An assignment is refused wherever it appears, but inside a walk the
    /// reader is almost always building something up, and this language
    /// spells that with the walk's own accumulator rather than with a
    /// mutable name. Knowing there is a walk around the assignment is what
    /// lets the message say the shape instead of only the rule.
    walking: Vec<String>,
}

mod calls;
mod collect;
mod helpers;
mod infer;
mod infer_calls;
mod module;
mod operators;
mod patterns;
mod walk;

use helpers::*;
pub use helpers::{io_signatures, is_capability};

#[cfg(test)]
mod tests;

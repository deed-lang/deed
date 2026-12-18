//! A mid-level IR for the native backend, lowered from the type- and
//! effect-checked tree `deed-typeck` and `deed-effects` already produce.
//!
//! See `design/05-backend.md` for why this exists and `crates/deed-codegen`
//! for what reads it.
//!
//! Everything here is explicit in a way the surface syntax is not: types are
//! resolved rather than inferred, locals are numbered rather than named, and
//! nothing needs a symbol table to read. That is the point of the layer. A
//! backend that had to resolve a name would be a second checker, and the two
//! of them disagreeing is the bug this split rules out.

pub mod lower;
pub mod reclaim;
pub mod reuse;
pub mod shape;

use deed_diagnostics::Span;

pub use lower::{
    Alongside, Unlowered, lower, lower_alongside, lower_with_tests, lower_with_tests_alongside,
};
pub use shape::{Provided, Walk, only_pushes, pushed_fields};

/// The diagnostic codes a compiled program can stop with.
///
/// The `DEED6xxx` range belongs to `deed-interp`, which owns the vocabulary
/// and documents what each code covers. These are the ones a compiled
/// program can reach, spelled here rather than depended on because the
/// dependency would run the wrong way: a backend that needed the interpreter
/// to build is a backend that could not replace it.
///
/// `crates/deed-driver/tests/failures.rs` pins them to the interpreter's, so
/// the copy cannot drift without something saying so.
pub mod codes {
    /// An `assert` that was not true.
    pub const ASSERTION_FAILED: &str = "DEED6001";
    /// A `where` clause that did not hold on entry.
    pub const PRECONDITION_FAILED: &str = "DEED6002";
    /// An `ensures` clause that did not hold on the way out.
    pub const POSTCONDITION_FAILED: &str = "DEED6003";
    /// A value that did not satisfy the refinement its type carries.
    pub const REFINEMENT_FAILED: &str = "DEED6004";
    /// Something the run could not do, which is where a match running out of
    /// arms lands.
    pub const NOT_RUNNABLE: &str = "DEED6006";
    /// A computation was abandoned by its handler via `abandon`.
    pub const ABANDONED: &str = "DEED6011";
}

/// The types a value can have at this level.
///
/// Deliberately smaller than `deed_typeck::Ty`. Refinements are gone: a
/// refinement is a claim about a value that the checker either proved or
/// turned into a runtime check, and either way what is left to compile is
/// the base type. Type parameters are gone too, because a generic function
/// reaches this layer once per set of type arguments it is called with.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Ty {
    Unit,
    Bool,
    Int,
    Str,
    /// A list of one element type, boxed because a list of lists is a list.
    List(Box<Ty>),
    /// A record or a choice, by the index of its layout in [`Program::layouts`].
    Aggregate(LayoutId),
    /// An opaque capability handle. Nothing in compiled code may look inside
    /// one, which is the whole of what a capability is.
    ///
    /// Not boxed: a handle is a number the host gave out and the program
    /// hands back, and it names nothing in the program's own memory. That is
    /// what makes it opaque rather than merely undocumented. A compiled
    /// program cannot forge one, because the only things it can do with a
    /// capability are pass it on and hand it to the host.
    Capability,
    /// A function value: a code pointer and a captured environment.
    Closure,
}

impl Ty {
    /// Whether a value of this type is a reference to something rather than
    /// a number that fits in a machine word.
    ///
    /// A property of the type rather than of any one use of it, which is why
    /// it is answered here and not at each load and store.
    pub fn is_boxed(&self) -> bool {
        matches!(self, Ty::Str | Ty::List(_) | Ty::Aggregate(_) | Ty::Closure)
    }
}

/// Which record or choice layout, by position in [`Program::layouts`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct LayoutId(pub usize);

/// Which function, by position in [`Program::functions`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct FuncId(pub usize);

/// Which slot within one function body.
///
/// Parameters come first, in order, so slot `i` of a function taking `n`
/// parameters is a parameter exactly when `i < n`. Nothing else needs to be
/// recorded about where a slot came from.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Local(pub usize);

/// How a record or a choice is laid out.
///
/// One shape for both, because a record is a choice with a single variant
/// and carrying that distinction this far would mean two of everything
/// below.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Layout {
    pub name: String,
    /// One entry per variant. A record has exactly one.
    pub variants: Vec<Variant>,
    /// Whether a `choice` declared this rather than a `record`.
    ///
    /// Not the same question as [`Layout::is_tagged`], which is about whether
    /// there is more than one variant to tell apart. A one-variant choice has
    /// nothing to tell apart and is still a choice, and the difference shows
    /// in the interpreter: it holds a variant with a name, where a record is
    /// bare fields. Hashing has to absorb the same thing on both sides, so
    /// this is the flag that says which.
    pub choice: bool,
}

impl Layout {
    /// Whether reading this has to look at a discriminant first.
    ///
    /// A record does not have one. There is nothing to tell apart, and a tag
    /// that is always zero would cost a word on every aggregate in the
    /// language.
    pub fn is_tagged(&self) -> bool {
        self.variants.len() > 1
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Variant {
    pub name: String,
    pub fields: Vec<Field>,
}

/// The variants of a synthesized `Result`, in the order they are laid out.
///
/// Nobody writes a `Result` down, so its layout is built rather than
/// declared, and the tag a compiled program compares against is the position
/// in this list. Anything outside the compiler that builds one -- a host
/// answering `Io.read`, for instance -- has to agree about which position is
/// which, and a second copy of that order is a silently inverted answer.
pub const RESULT_VARIANTS: [&str; 2] = ["ok", "err"];

/// Which tag a `Result` variant is written with.
pub fn result_variant(name: &str) -> Option<i64> {
    RESULT_VARIANTS
        .iter()
        .position(|variant| *variant == name)
        .map(|at| at as i64)
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Field {
    pub name: String,
    pub ty: Ty,
}

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct EffectId(pub usize);

/// An effect, reduced to what dispatch needs.
///
/// The operations are in declaration order and a `Perform` names one by
/// position, so nothing at this level does a lookup by string.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Effect {
    pub name: String,
    pub operations: Vec<String>,
    /// The world-level name an unhandled operation is imported under.
    ///
    /// `None` means the effect is its own interface and the import is named
    /// after it. Written down by `effect X from "wasi:random/random"`, which
    /// is the only way to ask a component's host for an interface somebody
    /// else defined.
    pub interface: Option<String>,
}

impl Effect {
    /// What a host offering this effect's operations calls itself.
    ///
    /// A namespace rather than a full name, because an operation is one entry
    /// inside it and the two are joined at the point of import.
    pub fn namespace(&self) -> String {
        match &self.interface {
            Some(interface) => interface.clone(),
            None => format!("deed:{}", self.name.to_lowercase()),
        }
    }
}

/// A whole program, ready to compile.
///
/// A test block lowered for the compiled path.
///
/// Each test block becomes a body function that runs its regular assertions.
/// Each `assert refuses` expression becomes a separate probe function. The
/// test runner calls the body and, for each probe, calls it and expects a
/// contract-failure trap.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TestBlock {
    /// The name string from the `test "..."` declaration.
    pub name: String,
    /// The exported name of the function that runs every assertion in the
    /// block except `assert refuses`. Takes no arguments, returns nothing.
    /// A trap from this function means the test failed.
    pub body: String,
    /// The exported name of one probe function per `assert refuses` in the
    /// block, in source order. The test runner calls each probe and passes
    /// only when it gets back a contract-failure trap.
    pub refuses: Vec<String>,
}

/// Self-contained on purpose: nothing here points back at a syntax tree, a
/// `SourceMap` or a resolution table. What a backend needs is in here, or it
/// was not lowered.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Program {
    pub layouts: Vec<Layout>,
    pub effects: Vec<Effect>,
    pub functions: Vec<Function>,
    /// Which function `deed run` calls, when the program has one.
    pub entry: Option<FuncId>,
    /// Test blocks, when the lowering was asked to include them.
    ///
    /// Empty when the module has no test blocks or when the lowering failed
    /// to lower any of them. A test block that fails to lower is skipped
    /// rather than failing the whole lowering, because the backend compiles
    /// a subset of the language on purpose.
    pub tests: Vec<TestBlock>,
    /// The test blocks that were skipped, and what stopped each one.
    ///
    /// Skipping is the right thing to do and saying nothing about it was not:
    /// a runner that drops a block it cannot compile and then reports how many
    /// passed is telling a reader a smaller number and calling it the whole.
    /// Twenty-seven of the corpus's hundred and thirty-eight tests went this
    /// way, including every one in the running example, and the output looked
    /// exactly like a clean run.
    pub skipped_tests: Vec<SkippedTest>,
}

/// A test block the backend could not lower, named, with the reason.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SkippedTest {
    /// The name string from the `test "..."` declaration.
    pub name: String,
    /// What the lowering said when it gave up.
    pub why: String,
}

impl Program {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_layout(&mut self, layout: Layout) -> LayoutId {
        self.layouts.push(layout);
        LayoutId(self.layouts.len() - 1)
    }

    pub fn add_function(&mut self, function: Function) -> FuncId {
        self.functions.push(function);
        FuncId(self.functions.len() - 1)
    }

    pub fn add_effect(&mut self, effect: Effect) -> EffectId {
        self.effects.push(effect);
        EffectId(self.effects.len() - 1)
    }

    pub fn layout(&self, id: LayoutId) -> &Layout {
        &self.layouts[id.0]
    }

    pub fn effect(&self, id: EffectId) -> &Effect {
        &self.effects[id.0]
    }

    pub fn function(&self, id: FuncId) -> &Function {
        &self.functions[id.0]
    }

    /// The function with this name, if there is one.
    ///
    /// Names are unique here. A generic function is lowered once per set of
    /// type arguments and each copy is named for the arguments it was
    /// lowered with, so two functions sharing a name is a bug in lowering
    /// rather than something to resolve at this level.
    pub fn find(&self, name: &str) -> Option<FuncId> {
        self.functions
            .iter()
            .position(|function| function.name == name)
            .map(FuncId)
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Function {
    /// Unique within a program, and the symbol the compiled body gets.
    pub name: String,
    pub params: Vec<Ty>,
    pub ret: Ty,
    /// The type of every slot, parameters first.
    pub locals: Vec<Ty>,
    pub body: Block,
    /// Whether this is an internal copy rather than a declaration at the
    /// source boundary, and so not exported from a compiled module.
    ///
    /// The reclamation pass appends specialised copies of functions it can
    /// hand a parameter to; they are called by index and are not names a
    /// program wrote or a host asked for.
    pub internal: bool,
}

impl Function {
    /// A function with parameters and nothing in it yet.
    pub fn new(name: impl Into<String>, params: Vec<Ty>, ret: Ty) -> Self {
        Function {
            name: name.into(),
            locals: params.clone(),
            params,
            ret,
            body: Block::of(Expr::Unit),
            internal: false,
        }
    }

    /// Adds a slot and hands back its number.
    pub fn add_local(&mut self, ty: Ty) -> Local {
        self.locals.push(ty);
        Local(self.locals.len() - 1)
    }

    pub fn local_ty(&self, local: Local) -> &Ty {
        &self.locals[local.0]
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Stmt {
    /// Bind a slot to a value.
    Assign { local: Local, value: Expr },
    /// Evaluate something for what it does rather than what it produces.
    Discard(Expr),
    /// End the enclosing function now.
    ///
    /// Carries the value to return, including `Expr::Unit` when the source
    /// wrote `return` with no value.
    Return { value: Expr },
    /// Stop with a contract failure.
    ///
    /// Only reached from an obligation the checker left `Guarded`. A `Proven`
    /// one emits nothing at all, which is the whole of what the tier buys at
    /// runtime.
    ///
    /// Carries the diagnostic code as well as the sentence, because a run
    /// that stops should say the same thing whichever engine ran it, and the
    /// code is what makes two messages comparable.
    Fail {
        code: String,
        message: String,
        span: Span,
    },
    /// Run the body while the condition holds, checking it first.
    ///
    /// A `for` in Deed is a fold over a list rather than a loop, and this is
    /// what it becomes: a counter, a bound, and a body that rebinds the
    /// accumulator. The language has no `while` statement and this is not
    /// one; nothing lowers to it except a walk whose turns a list already
    /// bounds.
    While { condition: Expr, body: Vec<Stmt> },
    /// Write one field of an aggregate in place.
    ///
    /// The only thing in this IR that changes something already built, and
    /// it exists for the only thing in the language that can: a handler's
    /// `state`. Nothing else lowers to it. A record is built once by `Make`
    /// and read by `Field` from then on.
    SetField {
        object: Expr,
        layout: LayoutId,
        variant: usize,
        field: usize,
        value: Expr,
    },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Expr {
    Unit,
    Bool(bool),
    Int(i64),
    Str(String),
    /// Read a slot.
    Local(Local),
    Unary {
        op: UnaryOp,
        operand: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
        span: Span,
    },
    /// A direct call to a known function.
    Call {
        func: FuncId,
        args: Vec<Expr>,
        span: Span,
    },
    /// A call through a function value, which carries its environment
    /// alongside the code pointer.
    CallIndirect {
        callee: Box<Expr>,
        args: Vec<Expr>,
        /// What comes back, since a code pointer does not say.
        ret: Box<Ty>,
        span: Span,
    },
    /// Build a record, or one variant of a choice.
    Make {
        layout: LayoutId,
        variant: usize,
        fields: Vec<Expr>,
    },
    /// Read one field of an aggregate.
    Field {
        value: Box<Expr>,
        layout: LayoutId,
        variant: usize,
        field: usize,
    },
    /// Which variant an aggregate holds, as a number.
    Discriminant {
        value: Box<Expr>,
        layout: LayoutId,
    },
    List {
        element: Box<Ty>,
        items: Vec<Expr>,
    },
    /// Both arms produce a value, because `if` is an expression in Deed.
    /// Flattening it into statements here would need a slot per branch and a
    /// join that nothing else in this IR has.
    If {
        condition: Box<Expr>,
        then: Box<Block>,
        otherwise: Box<Block>,
        ty: Box<Ty>,
    },
    /// Statements, then a value.
    Block(Box<Block>),
    /// What a value is made of, folded into one number.
    ///
    /// Its own shape rather than a [`Expr::Runtime`] call, for the reason
    /// `==` is: which code answers it depends on what was hashed, and a
    /// runtime name is one function. The type is carried because the walk is
    /// chosen from it.
    Hashed {
        value: Box<Expr>,
        ty: Box<Ty>,
    },
    /// A call into the runtime support library.
    ///
    /// The names are a closed set that [`runtime`] publishes. A backend does
    /// not need to know what any of them do, only how to call one.
    Runtime {
        name: &'static str,
        args: Vec<Expr>,
        ret: Box<Ty>,
    },
    /// One element of a list, by position, with nothing checking the bound.
    ///
    /// Total on purpose, and only produced where the bound is already known:
    /// a walk generates its own index from the list's own length. The
    /// prelude's `at`, which anybody can call with anything, is a different
    /// thing and still hands back a `Result`.
    ElementAt {
        list: Box<Expr>,
        index: Box<Expr>,
        element: Box<Ty>,
    },
    /// Run a block with a handler answering for an effect.
    ///
    /// The handler is in scope for the block and no longer once it ends,
    /// which is what makes this an expression that wraps a body rather than
    /// a statement that installs something. Nesting is what decides which
    /// handler answers: the innermost one that names the effect.
    Install {
        effect: EffectId,
        /// What the handler's `state` starts as, or `Unit` when it declares
        /// none. One cell per installation, not one per handler declaration,
        /// so two `with` blocks over the same handler do not share it.
        state: Box<Expr>,
        /// One function per operation the effect declares, in that order.
        /// Each takes the state cell first and its own parameters after.
        operations: Vec<FuncId>,
        body: Box<Block>,
        ty: Box<Ty>,
    },
    /// Perform an operation, answered by whichever handler is innermost.
    ///
    /// Which one that is cannot be read off the call site, because the
    /// function performing may have been called from inside any number of
    /// `with` blocks and is compiled once. So this is a search at runtime,
    /// and the thing it searches is the only piece of state the compiled
    /// program keeps that the source does not name.
    ///
    /// It is a search and a call, and nothing else. An operation runs once
    /// per `perform` and its answer is a return value, so there is no
    /// continuation to capture and nothing to resume. See `design/05-backend.md`.
    Perform {
        effect: EffectId,
        operation: usize,
        args: Vec<Expr>,
        ret: Box<Ty>,
    },
    /// A call to something the host supplies rather than the program.
    ///
    /// Everything a Deed program can do that is not arithmetic on its own
    /// memory is one of these: reading a file, writing a line, asking the
    /// clock, narrowing a capability. None of them are things a compiled
    /// module can do by itself, and that is the point rather than a
    /// limitation. The module says what it wants and whoever runs it
    /// decides, which is the same shape the language's capabilities already
    /// have.
    ///
    /// The name is `namespace.operation`, and it becomes a WebAssembly
    /// import. A call still needs the capability, which is the first
    /// argument: the effect row says what kind of thing is happening and the
    /// handle says which resource it happens to, and neither is enough
    /// alone. See `crates/deed-typeck/src/check.rs` for where that rule is
    /// stated and `design/04-capabilities.md` for why.
    Host {
        name: String,
        args: Vec<Expr>,
        ret: Box<Ty>,
    },
}

/// Statements, then the value the whole thing has.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub value: Expr,
}

impl Block {
    pub fn of(value: Expr) -> Self {
        Block {
            stmts: Vec::new(),
            value,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnaryOp {
    Not,
    Negate,
}

/// The operators, already resolved to one meaning each.
///
/// `+` on two strings and `+` on two numbers are separate entries here.
/// design/02-syntax.md counts five operators in the surface language that
/// mean more than one thing; all five are split by the time they reach this
/// layer, so nothing downstream has to ask what the operands were.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BinaryOp {
    AddInt,
    SubInt,
    MulInt,
    DivInt,
    RemInt,
    ConcatStr,
    /// Structural, and total: two values of the same type always compare.
    Eq,
    Ne,
    LtInt,
    LeInt,
    GtInt,
    GeInt,
    LtStr,
    LeStr,
    GtStr,
    GeStr,
    And,
    Or,
}

impl BinaryOp {
    pub fn result_ty(&self) -> Ty {
        match self {
            BinaryOp::AddInt
            | BinaryOp::SubInt
            | BinaryOp::MulInt
            | BinaryOp::DivInt
            | BinaryOp::RemInt => Ty::Int,
            BinaryOp::ConcatStr => Ty::Str,
            _ => Ty::Bool,
        }
    }
}

/// What the runtime library publishes.
///
/// Written out rather than spelled at each call site, so a typo is a compile
/// error in the compiler rather than a missing symbol in somebody's program.
pub mod runtime {
    pub const STR_CONCAT: &str = "deed_rt_str_concat";
    pub const STR_EQ: &str = "deed_rt_str_eq";
    pub const STR_CMP: &str = "deed_rt_str_cmp";
    pub const STR_LEN: &str = "deed_rt_str_len";
    pub const STR_SPLIT: &str = "deed_rt_str_split";
    pub const STR_JOIN: &str = "deed_rt_str_join";
    pub const STR_TRIM: &str = "deed_rt_str_trim";
    pub const STR_UPPER: &str = "deed_rt_str_upper";
    pub const STR_LOWER: &str = "deed_rt_str_lower";
    pub const STR_TO_INT: &str = "deed_rt_str_to_int";
    pub const INT_TO_STR: &str = "deed_rt_int_to_str";
    pub const LIST_NEW: &str = "deed_rt_list_new";
    pub const LIST_PUSH: &str = "deed_rt_list_push";
    /// Push onto a list the caller handed over as its only reference.
    ///
    /// The same answer as [`LIST_PUSH`] when the list is still where the bump
    /// pointer ends, written in place there; a copy otherwise. Safe only
    /// where the caller can no longer read the old list separately, which is
    /// what `reuse` summarises and the transformation checks.
    pub const LIST_PUSH_REUSING: &str = "deed_rt_list_push_reusing";
    pub const LIST_AT: &str = "deed_rt_list_at";
    pub const LIST_LEN: &str = "deed_rt_list_len";
    pub const LIST_REPEAT: &str = "deed_rt_list_repeat";
    /// An empty list with room for this many, for a walk that only pushes.
    ///
    /// Not something a program can write. See
    /// `design/decisions/2026-08-04-a-walk-that-only-pushes.md`: a walk whose
    /// accumulator is only ever pushed onto has no intermediate list anything
    /// can reach, so it builds one and this is how big it starts.
    pub const LIST_ROOM: &str = "deed_rt_list_room";
    /// A copy of a list with room for this many more after it.
    ///
    /// What [`LIST_ROOM`] is for a walk that starts from nothing. A walk that
    /// starts from a list it was handed cannot append to that list, because
    /// whoever handed it over still holds it, so it takes a copy once and
    /// appends to that.
    pub const LIST_ROOM_FROM: &str = "deed_rt_list_room_from";
    /// The same list, one longer, written where it stands.
    ///
    /// Safe only where [`LIST_ROOM`] reserved the room and nothing else holds
    /// the list, which is the pair of conditions that decision is about.
    pub const LIST_APPEND: &str = "deed_rt_list_append";
    pub const CONTRACT_FAILED: &str = "deed_rt_contract_failed";

    /// Every name above, so something can check a call against the set.
    pub const ALL: &[&str] = &[
        STR_CONCAT,
        STR_EQ,
        STR_CMP,
        STR_LEN,
        STR_SPLIT,
        STR_JOIN,
        STR_TRIM,
        STR_UPPER,
        STR_LOWER,
        STR_TO_INT,
        INT_TO_STR,
        LIST_NEW,
        LIST_PUSH,
        LIST_PUSH_REUSING,
        LIST_AT,
        LIST_LEN,
        LIST_REPEAT,
        LIST_ROOM,
        LIST_ROOM_FROM,
        LIST_APPEND,
        CONTRACT_FAILED,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The order a `Result` is laid out in, read by name.
    ///
    /// Anything outside the compiler that builds one -- a host answering
    /// `Io.read` -- asks this rather than writing the numbers down, so an
    /// inverted answer is a thing that cannot happen rather than a thing
    /// nobody noticed.
    #[test]
    fn a_result_is_an_ok_and_then_an_err() {
        assert_eq!(result_variant("ok"), Some(0));
        assert_eq!(result_variant("err"), Some(1));
        assert_eq!(result_variant("neither"), None);
    }

    fn effect(name: &str) -> Effect {
        Effect {
            name: name.to_string(),
            operations: Vec::new(),
            interface: None,
        }
    }

    /// An effect that says nothing is named after itself, and one that names
    /// an interface is named that. The first is a default rather than a
    /// convention: a program that invented an effect gets an import nobody
    /// else claims, and a program asking for one somebody else defined has to
    /// say so.
    #[test]
    fn an_effect_is_imported_under_the_interface_it_names_or_under_itself() {
        assert_eq!(effect("Random").namespace(), "deed:random");
        assert_eq!(
            Effect {
                name: "Random".to_string(),
                operations: Vec::new(),
                interface: Some("wasi:random/random".to_string()),
            }
            .namespace(),
            "wasi:random/random"
        );
    }

    fn layout(name: &str) -> Layout {
        Layout {
            name: name.to_string(),
            variants: Vec::new(),
            choice: false,
        }
    }

    /// Adding something hands back the identifier that reads it back.
    ///
    /// Worth asking directly rather than through a lowered program, because
    /// a program that numbered everything consistently wrong would still
    /// run: an installation and a `perform` comparing the same wrong number
    /// agree. What that would break is anybody reading the MIR, and this is
    /// what would say so.
    #[test]
    fn what_goes_in_comes_back_out_under_the_identifier_it_was_given() {
        let mut program = Program::new();

        let counter = program.add_effect(effect("Counter"));
        let clock = program.add_effect(effect("Clock"));
        assert_eq!(program.effect(counter).name, "Counter");
        assert_eq!(program.effect(clock).name, "Clock");
        assert_ne!(counter, clock);

        let pair = program.add_layout(layout("Pair"));
        let tone = program.add_layout(layout("Tone"));
        assert_eq!(program.layout(pair).name, "Pair");
        assert_eq!(program.layout(tone).name, "Tone");

        let first = program.add_function(Function::new("first", Vec::new(), Ty::Unit));
        let second = program.add_function(Function::new("second", Vec::new(), Ty::Unit));
        assert_eq!(program.function(first).name, "first");
        assert_eq!(program.function(second).name, "second");
        assert_eq!(program.find("second"), Some(second));
        assert_eq!(program.find("third"), None);
    }

    /// A choice has something to tell apart and a record does not.
    #[test]
    fn only_a_layout_with_more_than_one_variant_carries_a_tag() {
        let variant = |name: &str| Variant {
            name: name.to_string(),
            fields: Vec::new(),
        };

        assert!(
            !Layout {
                name: "Pair".to_string(),
                variants: vec![variant("Pair")],
                choice: false,
            }
            .is_tagged()
        );
        assert!(
            Layout {
                name: "Tone".to_string(),
                variants: vec![variant("Plain"), variant("Loud")],
                choice: true,
            }
            .is_tagged()
        );
    }

    /// Being a choice is not the same question as carrying a tag, and the
    /// case that separates them is a `choice` with one variant: nothing to
    /// tell apart, and still a variant with a name where a record has none.
    ///
    /// Held because hashing reads this rather than `is_tagged`, and reading
    /// the wrong one would make the compiled backend absorb a name the
    /// interpreter never sees. That is not a compile error and not a trap; it
    /// is two engines quietly disagreeing about what a value is.
    #[test]
    fn a_choice_with_one_variant_is_still_a_choice() {
        let one = Layout {
            name: "Only".to_string(),
            variants: vec![Variant {
                name: "Just".to_string(),
                fields: Vec::new(),
            }],
            choice: true,
        };

        assert!(!one.is_tagged());
        assert!(one.choice);
    }

    /// What lives in memory and what fits in a slot.
    #[test]
    fn a_type_says_whether_it_lives_in_memory() {
        assert!(!Ty::Unit.is_boxed());
        assert!(!Ty::Bool.is_boxed());
        assert!(!Ty::Int.is_boxed());
        assert!(Ty::Str.is_boxed());
        assert!(Ty::List(Box::new(Ty::Int)).is_boxed());
        assert!(Ty::Aggregate(LayoutId(0)).is_boxed());
    }
}

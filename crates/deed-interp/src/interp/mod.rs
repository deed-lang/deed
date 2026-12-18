//! A tree walking interpreter.
//!
//! Five passes decide what a program is allowed to do; this is the first thing
//! that does it. It exists mostly for one reason: two of the three verification
//! tiers in `design/02-syntax.md` need a runtime. `Guarded` obligations were
//! being recorded and never checked, which is exactly the quiet degradation the
//! design says must not happen.
//!
//! Runtime failures are [`Diagnostic`]s, not panics and not strings. A program
//! that fails while running is not a different kind of problem from one that
//! fails while being checked, and P7 does not stop applying because the
//! compiler finished.
//!
//! What this refuses falls into three kinds, and telling them apart is most of
//! what a runtime message has to do. Most of them are shapes `deed check`
//! turns down, so a run that meets one has been handed a file nobody checked
//! or has found a hole in the check. A few are the interpreter's own unfinished
//! work, on programs the checker accepts. And a few are neither: a contract
//! broken, arithmetic with no answer, a directory the run was never given.
//! Every message anything can reach is read by a test, and
//! `crates/deed-interp/tests/messages.rs` is where the reading is written
//! down, along with the argument for keeping the two arms nothing can reach.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use deed_ast::{
    BinaryOp, Block, Ensures, Expr, FieldInit, FnDecl, HandlerDecl, Ident, Item, Module, Outcome,
    Param, Pattern, Stmt, UnaryOp, children,
};
use deed_diagnostics::{ByNumber, Diagnostic, FileId, Span};
use deed_resolve::{DefId, DefKind, ExportKind, Resolutions};
use deed_rt::Hash;
use deed_rt::reach::{self, Reach};

use crate::codes;
use crate::sandbox;
use crate::value::{Capability, ClosureValue, Fields, Frame, Value, VariantValue};
use crate::watch::{FrameView, Paused, Watcher};

/// How deep a chain of calls may go before the interpreter gives up.
///
/// Not a language rule and not a promise about how much recursion is
/// reasonable. It is the number that decides whether an unbounded recursion
/// produces a diagnostic or takes the process down with it, and the second is
/// not an acceptable answer for a tool people point at code they have not read.
///
/// It is low, and deliberately. The interpreter walks the tree by recursion, so
/// one Deed frame costs several host frames, and this is a library that does not
/// get to choose the stack it is handed. A limit that only holds when the
/// caller was generous is not a limit. `deed` itself runs on a thread with far
/// more room than this needs, which is the margin rather than the budget.
const MAX_DEPTH: usize = 128;

/// How one `test` block went.
pub struct TestOutcome {
    pub name: String,
    pub span: Span,
    /// `None` when it passed.
    pub failure: Option<Diagnostic>,
}

impl TestOutcome {
    pub fn passed(&self) -> bool {
        self.failure.is_none()
    }
}

/// Every module the interpreter has the code of.
///
/// A call that goes through an import has to run in the module the body was
/// written in, using that module's resolutions. Reading the callee's names out
/// of the caller's scope would be a class of bug that does not announce itself,
/// so the current module is part of the interpreter's state rather than
/// something a call site remembers to pass.
#[derive(Default)]
pub struct Program<'a> {
    entries: Vec<Entry<'a>>,
}

struct Entry<'a> {
    path: Rc<str>,
    file: FileId,
    module: &'a Module,
    resolutions: &'a Resolutions,
    guards: Guards,
    rows: DeclaredRows,
    operators: OperatorCalls,
}

/// Where the type checker gave up, and on what.
///
/// The key is the expression that has to satisfy the refinement. It comes from
/// the checker rather than being worked out again here, because the two passes
/// disagreeing about what `Guarded` means is exactly how a tier turns into a
/// lie: the checker used to say "so it becomes a runtime check" at places the
/// interpreter never checked.
pub type Guards = HashMap<Span, Guard>;

/// What has to be checked at one span.
#[derive(Clone, Copy, Debug)]
pub struct Guard {
    /// The refinement the value has to satisfy.
    pub refinement: DefId,
    /// Whether the value is the number inside the `ok` rather than the
    /// expression itself.
    ///
    /// A `Result` that came back from a call has nothing naming its payload,
    /// so the obligation lands on the whole expression. Running the predicate
    /// against the `Result` fails whatever is inside it, which turned a check
    /// that should have passed into "the interpreter cannot run `>` on a
    /// Result and an Int".
    pub inside_ok: bool,
}

/// One entry of a row a function declared, as the module that wrote it sees it.
///
/// The same shape as the effect checker's own entry, kept separately so that
/// running a program does not depend on the pass that checked it. What crosses
/// is data.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RowItem {
    pub effect: DefId,
    /// `None` means every operation of the effect.
    pub operation: Option<String>,
}

/// What each function in a module declared it performs, by where its name was
/// written.
///
/// A span rather than a definition, because a handler operation has neither a
/// definition nor a name of its own outside the handler, and a handler
/// operation is where an effect is actually implemented.
///
/// The rows are the argument this language is making, and until this existed
/// the only thing that ever looked at one was the pass that produced it. With
/// it, every `test` block in every file is a check on that pass: the program
/// runs, and an effect performed inside a function that did not declare it is
/// reported against the compiler rather than against the program.
///
/// Not optional, for the same reason `Guards` is not. A caller that could
/// leave it out would be one that could turn the check off by forgetting.
pub type DeclaredRows = HashMap<Span, Vec<RowItem>>;

/// Which function each operator a module bound goes to, by where the operator
/// was written.
///
/// A `+` between two records is a call, and which call it is depends on the
/// types of the two values. A value here carries its fields and not the name
/// of its type, so this is the checker's answer rather than one worked out
/// again while running. Not optional, for the reason [`DeclaredRows`] is not:
/// a caller that could leave it out would be one that could turn `a + b` into
/// "cannot add these" by forgetting.
pub type OperatorCalls = HashMap<Span, (String, String)>;

impl<'a> Program<'a> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a module. A file with no `module` line cannot be imported, so it
    /// is registered under its own file name and nothing can reach it.
    ///
    /// `guards` is not optional on purpose. A caller that could leave it out
    /// would be a caller that could turn every runtime check off by forgetting
    /// something, silently, and the warning would still be printed. `rows` is
    /// not optional for the same reason: see [`DeclaredRows`].
    pub fn add(
        &mut self,
        file: FileId,
        module: &'a Module,
        resolutions: &'a Resolutions,
        guards: Guards,
        rows: DeclaredRows,
        operators: OperatorCalls,
    ) {
        let path = match &module.name {
            Some(name) => name.to_string_path(),
            None => format!("<file {}>", file.index()),
        };
        self.entries.push(Entry {
            path: Rc::from(path.as_str()),
            file,
            module,
            resolutions,
            guards,
            rows,
            operators,
        });
    }

    fn index_of(&self, file: FileId) -> Option<usize> {
        self.entries.iter().position(|entry| entry.file == file)
    }

    fn module(&self, file: FileId) -> Option<&'a Module> {
        self.entries
            .iter()
            .find(|entry| entry.file == file)
            .map(|entry| entry.module)
    }
}

/// Runs every `test` block in one of the program's modules.
pub fn run_tests(program: &Program, file: FileId) -> Vec<TestOutcome> {
    let Some(module) = program.module(file) else {
        return Vec::new();
    };

    module
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Test(test) => Some(test),
            _ => None,
        })
        .map(|test| {
            let mut interp = Interp::new(program, file);
            let failure = match interp.eval_block(&test.body) {
                Ok(_) | Err(Signal::Return(_)) => None,
                Err(Signal::Fail(diagnostic)) => Some(*diagnostic),
            };
            TestOutcome {
                name: test.name.clone(),
                span: test.name_span,
                failure,
            }
        })
        .collect()
}

/// What running a program produced.
pub struct Run {
    /// Lines written through a `Console`, in order.
    pub output: Vec<String>,
    /// `Err` when the program failed, which includes a contract it broke.
    pub result: Result<Value, Box<Diagnostic>>,
    /// Runtime profile, when one was requested.
    pub profile: Option<RuntimeProfile>,
}

/// How one function contributed to runtime.
#[derive(Clone, Debug)]
pub struct FunctionProfile {
    pub module: String,
    pub function: String,
    pub calls: u64,
    pub contract_checks: u64,
    pub handler_calls: u64,
    pub total: Duration,
    pub contract: Duration,
    pub handler: Duration,
}

/// Runtime profile for one `main` run.
#[derive(Clone, Debug)]
pub struct RuntimeProfile {
    pub total: Duration,
    pub functions: Vec<FunctionProfile>,
}

/// What the outside hands a running program.
///
/// One struct rather than a parameter each, and the reason is the history: the
/// arguments arrived first, then the hosts a program may reach, then the lines
/// on standard input, and each one doubled the entry points below so that the
/// caller who wanted nothing could not get the default wrong. Three of those
/// is five functions; a fourth would be eight. The default is still the one
/// that grants nothing, and it is `Given::default()`.
#[derive(Default)]
pub struct Given<'a> {
    /// What the program reads with `Io.args`.
    pub arguments: &'a [String],
    /// The hosts `sys.net` may reach. Nothing, unless a caller says otherwise.
    pub reach: Option<&'a Reach>,
    /// The lines `Io.line` hands back, in order.
    ///
    /// Handed over rather than read from the process, for the reason the root
    /// directory is: what a program is allowed to see is a decision, and a
    /// decision belongs at the call site. It is a list rather than a stream
    /// because the interpreter collects output rather than writing it, so a
    /// run here is already a batch rather than a conversation.
    pub input: &'a [String],
    /// The environment variables `Io.env` can answer about, by name.
    ///
    /// A list of what may be seen rather than a place to look, which is the
    /// `--allow` shape rather than the `--dir` one. An environment routinely
    /// carries credentials, so handing over the whole of it is handing over
    /// more than anybody meant to.
    pub environment: &'a [(String, String)],
}

/// Runs `main`, handing it the one `System` capability that exists.
///
/// There is no other way to obtain one, which is what makes reading `main`
/// enough to know the whole attack surface of a program.
///
/// `root` is the directory `sys.files` is rooted at, and the program can reach
/// nothing outside it. The caller supplies it rather than the runtime picking
/// one, because how much of the filesystem a program gets is a decision and
/// decisions belong at the call site. Everything in [`Given`] arrives the same
/// way and for the same reason: the runtime does not read the process's own
/// command line or its standard input, so nothing about how the compiler was
/// invoked can leak into the program it is running.
pub fn run_main(program: &Program, file: FileId, root: &Path, arguments: &[String]) -> Option<Run> {
    run_main_given(
        program,
        file,
        root,
        &Given {
            arguments,
            ..Given::default()
        },
        false,
    )
}

/// Runs `main` with whatever the caller is handing over, and nothing else.
///
/// The general form. The named ones above and below it exist so that a call
/// site granting nothing says so by not mentioning it, rather than by passing
/// an empty list it could have got wrong.
pub fn run_main_given(
    program: &Program,
    file: FileId,
    root: &Path,
    given: &Given<'_>,
    profile: bool,
) -> Option<Run> {
    run_main_inner(program, file, root, given, profile, None)
}

/// Runs `main` with the network granted as well.
///
/// Separate from [`run_main`] rather than a fifth parameter on it, because
/// every caller that does not name a host wants the same answer and the
/// answer is "nothing". A default that has to be spelled out at each call site
/// is a default one call site will get wrong, and the one it would get wrong
/// is the one that grants more than it meant to.
pub fn run_main_reaching(
    program: &Program,
    file: FileId,
    root: &Path,
    arguments: &[String],
    reach: &Reach,
) -> Option<Run> {
    run_main_given(
        program,
        file,
        root,
        &Given {
            arguments,
            reach: Some(reach),
            ..Given::default()
        },
        false,
    )
}

/// Runs `main` and records where runtime went.
pub fn run_main_profiled(
    program: &Program,
    file: FileId,
    root: &Path,
    arguments: &[String],
) -> Option<Run> {
    run_main_given(
        program,
        file,
        root,
        &Given {
            arguments,
            ..Given::default()
        },
        true,
    )
}

/// Runs `main`, reaching the given hosts, and records where runtime went.
pub fn run_main_profiled_reaching(
    program: &Program,
    file: FileId,
    root: &Path,
    arguments: &[String],
    reach: &Reach,
) -> Option<Run> {
    run_main_given(
        program,
        file,
        root,
        &Given {
            arguments,
            reach: Some(reach),
            ..Given::default()
        },
        true,
    )
}

/// Runs `main` with something watching every statement.
///
/// The watcher is handed over rather than borrowed. It is going to be told
/// about a run that is happening inside this call and there is nothing useful
/// to hand back afterwards, and taking it by reference would mean this
/// function's signature outlived the run it describes.
///
/// A run that is being watched keeps a call stack the others do not, so the
/// two are one function with a parameter rather than two copies of the setup:
/// a second copy is a second place for what `main` is handed to drift.
pub fn run_main_watched(
    program: &Program,
    file: FileId,
    root: &Path,
    arguments: &[String],
    reach: &Reach,
    watcher: Box<dyn Watcher>,
) -> Option<Run> {
    run_main_inner(
        program,
        file,
        root,
        &Given {
            arguments,
            reach: Some(reach),
            ..Given::default()
        },
        false,
        Some(watcher),
    )
}

fn run_main_inner(
    program: &Program,
    file: FileId,
    root: &Path,
    given: &Given<'_>,
    profile: bool,
    watcher: Option<Box<dyn Watcher>>,
) -> Option<Run> {
    let main = program
        .module(file)?
        .items
        .iter()
        .find_map(|item| match item {
            Item::Function(function) if function.sig.name.name == "main" => Some(function),
            _ => None,
        })?;

    let mut interp = Interp::new(program, file);
    if profile {
        interp.profile = Some(ProfileState::new());
    }
    interp.watcher = watcher;
    interp.entry = interp.promise_of(main);
    interp.root = sandbox::root(root).ok().map(Rc::from);
    interp.reach = Rc::new(given.reach.cloned().unwrap_or_else(Reach::none));
    interp.arguments = given
        .arguments
        .iter()
        .map(|argument| Rc::from(&**argument))
        .collect();
    interp.input = given.input.iter().map(|line| Rc::from(&**line)).collect();
    interp.environment = given
        .environment
        .iter()
        .map(|(name, value)| (Rc::from(&**name), Rc::from(&**value)))
        .collect();

    let span = main.sig.name.span;
    let args = main
        .sig
        .params
        .iter()
        .map(|_| (Value::Capability(Capability::System), span))
        .collect();

    let result = interp.call_from_outside(main, args, span);
    let profile = interp.runtime_profile();
    Some(Run {
        output: interp.output.clone(),
        result,
        profile,
    })
}

/// Non-local control flow.
///
/// `Return` is ordinary, `Fail` ends the program. The one thing that catches
/// is `assert refuses`, and it catches contract failures and nothing else.
enum Signal {
    Return(Value),
    Fail(Box<Diagnostic>),
}

/// Whether a runtime failure is a contract turning a value down.
///
/// The three ways a signature can refuse: what a caller had to guarantee, what
/// a function had to guarantee back, and what a refined type admits. Everything
/// else that can end a run is a program going wrong rather than a contract
/// doing its job, which is the line `assert refuses` is drawn along.
fn is_contract_failure(diagnostic: &Diagnostic) -> bool {
    matches!(
        diagnostic.code,
        codes::PRECONDITION_FAILED | codes::POSTCONDITION_FAILED | codes::REFINEMENT_FAILED
    )
}

/// Whether a runtime variant is the one a pattern named.
fn variant_is(variant: &VariantValue, id: &(Rc<str>, String)) -> bool {
    variant.origin == id.0 && variant.name == id.1
}

/// What a value is made of, folded into one number.
///
/// The same walk `==` does, in the same order, which is the whole of why
/// `a == b` implies `hash(a) == hash(b)`. Anywhere equality reads a word, this
/// absorbs one; anywhere equality compares a length or a tag first, this
/// absorbs it first. Without the length `[[1], [2]]` and `[[1, 2]]` would
/// agree, and without the tag two variants holding the same fields would.
///
/// `None` for a value with nothing to read, which is a closure, a function or
/// a capability. `DEED4032` refuses those before a program runs, so reaching
/// here means the checker was not asked.
fn hash_of(value: &Value) -> Option<i64> {
    let mut hash = Hash::new();
    absorb(&mut hash, value)?;
    Some(hash.done())
}

fn absorb(hash: &mut Hash, value: &Value) -> Option<()> {
    match value {
        Value::Unit => hash.word(0),
        Value::Int(number) => hash.word(*number),
        Value::Bool(yes) => hash.word(i64::from(*yes)),
        Value::Str(text) => {
            // The length first, so `["a", "bc"]` and `["ab", "c"]` differ by
            // more than the order their bytes arrive in.
            hash.word(text.chars().count() as i64);
            hash.text(text);
        }
        Value::List(elements) => {
            hash.word(elements.len() as i64);
            for element in elements.iter() {
                absorb(hash, element)?;
            }
        }
        Value::Record(fields) => {
            // Ordered by name, which is what `Fields` being a `BTreeMap` is
            // for: two records built in different orders are equal, so they
            // have to hash alike.
            hash.word(fields.len() as i64);
            for (name, held) in fields.iter() {
                hash.text(name);
                absorb(hash, held)?;
            }
        }
        Value::Variant(variant) => {
            // The variant's name and not the module that declared it, because
            // the compiled backend has a layout and no module path, and the
            // two engines have to agree. Two same-named variants from two
            // modules therefore hash alike and compare unequal, which is a
            // collision and not a mistake: equality decides, a hash only has
            // to agree with it in one direction.
            hash.text(&variant.name);
            hash.word(variant.fields.len() as i64);
            for (name, held) in variant.fields.iter() {
                hash.text(name);
                absorb(hash, held)?;
            }
        }
        Value::Result { ok, value } => {
            hash.word(i64::from(*ok));
            absorb(hash, value)?;
        }
        // Nothing to read. `DEED4032` refuses both before a program runs.
        Value::Capability(_) | Value::Closure(_) | Value::Function { .. } => return None,
    }
    Some(())
}

/// How a unary operator was written.
///
/// Here rather than on [`UnaryOp`], because the one thing that needs it is a
/// diagnostic and `BinaryOp::as_str` earns its place in the syntax tree by
/// being what the formatter prints.
fn unary_op_as_str(op: UnaryOp) -> &'static str {
    match op {
        UnaryOp::Neg => "-",
        UnaryOp::Not => "!",
    }
}

/// Walks one module's items once, so lookups during a run are by definition.
fn index_module<'a>(entry: &Entry<'a>) -> Code<'a> {
    let resolutions = entry.resolutions;
    let def_of = |ident: &Ident| resolutions.resolution(ident.span);

    let mut code = Code {
        path: Rc::clone(&entry.path),
        file: entry.file,
        resolutions,
        functions: HashMap::default(),
        handler_decls: HashMap::default(),
        refinements: HashMap::default(),
        subjects: HashMap::default(),
        guards: entry.guards.clone(),
        rows: entry.rows.clone(),
        operators: entry.operators.clone(),
        state_names: HashMap::default(),
        variant_names: HashMap::default(),
        plans: HashMap::default(),
    };

    for item in &entry.module.items {
        match item {
            Item::Function(function) => {
                if let Some(def) = def_of(&function.sig.name) {
                    code.functions.insert(def, function);
                }
            }
            Item::Handler(handler) => {
                if let Some(def) = def_of(&handler.name) {
                    code.handler_decls.insert(def, handler);
                }
                for field in &handler.state {
                    if let Some(def) = def_of(&field.name) {
                        code.state_names.insert(def, field.name.name.clone());
                    }
                }
            }
            Item::Choice(choice) => {
                for variant in &choice.variants {
                    if let Some(def) = def_of(&variant.name) {
                        code.variant_names.insert(def, variant.name.name.clone());
                    }
                }
            }
            Item::TypeAlias(alias) => {
                if let (Some(def), Some(predicate)) =
                    (def_of(&alias.name), alias.refinement.as_ref())
                {
                    code.refinements.insert(def, predicate);
                    // `value` is the only name the language introduces on its
                    // own. Resolution gives it a definition whose span is the
                    // alias name, which is what makes it findable from here
                    // without matching on the word.
                    if let Some((subject, _)) = resolutions.defs().find(|(_, data)| {
                        data.kind == DefKind::Local
                            && data.name == "value"
                            && data.span == alias.name.span
                    }) {
                        code.subjects.insert(def, subject);
                    }
                }
            }
            _ => {}
        }
    }

    code
}

type Eval<T> = Result<T, Signal>;

/// Which module declared something, and what it is called there.
///
/// Used for anything that has to be the same thing seen from two modules. A
/// `DefId` cannot do this: it is an index into one module's resolution table,
/// so two unrelated declarations can share a number and the same declaration
/// reached two ways cannot.
type Origin = (Rc<str>, String);

/// A handler installed by a `with` block.
struct Instance {
    handler: DefId,
    /// Which module the handler's operations are written in.
    ///
    /// A `with` block can name a handler from anywhere, and its bodies read
    /// that module's names, not the ones where the block was written.
    module: usize,
    effect: Origin,
    state: Fields,
}

/// One module's code, indexed the way the interpreter needs it.
struct Code<'a> {
    path: Rc<str>,
    file: FileId,
    resolutions: &'a Resolutions,
    functions: HashMap<DefId, &'a FnDecl, ByNumber>,
    handler_decls: HashMap<DefId, &'a HandlerDecl, ByNumber>,
    /// Type alias definition to the predicate it refines by.
    refinements: HashMap<DefId, &'a Expr, ByNumber>,
    /// Type alias definition to the `value` its predicate talks about.
    subjects: HashMap<DefId, DefId, ByNumber>,
    /// Expressions the checker could not settle, and what they have to satisfy.
    guards: Guards,
    /// What each function in this module declared it performs.
    rows: DeclaredRows,
    /// Which function each operator written in this module goes to.
    operators: OperatorCalls,
    /// Handler state definition to the field name it stands for.
    state_names: HashMap<DefId, String, ByNumber>,
    variant_names: HashMap<DefId, String, ByNumber>,
    /// What a call to each function here needs, keyed by where the name was
    /// written. Filled in as functions are called. A handler operation has no
    /// definition of its own but does have a span, which is the same reason
    /// `rows` is keyed that way.
    plans: HashMap<Span, Rc<CallPlan>, ByNumber>,
}

/// What one active call promised, so that what it does can be held to it.
///
/// `handled` is how many handlers were installed when the call started. An
/// effect answered by a handler installed after that was discharged by a `with`
/// block inside this call, and a `with` block is how an effect stops being the
/// caller's business. So only effects answered from further out are this
/// frame's to declare, which is the same rule the checker uses and the reason
/// a `with` block does not have to be mentioned in a row.
///
/// `handler` is set when the call is a handler operation, and says which
/// instance it belongs to. What such an operation performs is charged to
/// whoever installed the handler rather than to whoever happened to be on the
/// stack in between, because installing it is the decision that caused it.
/// Without this a function calling `Log.note` would owe whatever the handler
/// the caller chose does, which it cannot know and did not decide.
///
/// `promise` is `None` when the declaration's row holds a row variable. That
/// stands for whatever the caller passed, so the declaration alone does not say
/// what this call may perform, and the caller's own frame is where the question
/// has an answer. Such a frame is not held to anything and does not stop the
/// frames around it being held to theirs.
struct RowFrame {
    handled: usize,
    handler: Option<usize>,
    promise: Option<Rc<Promise>>,
}

struct Promise {
    name: String,
    allowed: Vec<(Origin, Option<String>)>,
}

impl Promise {
    /// Whether this row admits performing one operation.
    ///
    /// An entry naming the whole effect admits every operation on it, which is
    /// what `uses Log` means next to `uses Log.note`.
    fn covers(&self, effect: &Origin, operation: &str) -> bool {
        self.allowed.iter().any(|(declared, op)| {
            declared == effect && op.as_deref().is_none_or(|name| name == operation)
        })
    }
}

/// What every call to one function needs before its body can run.
///
/// All of it is a property of the declaration rather than of the call, and it
/// used to be worked out again on every call: a resolution lookup per
/// parameter to find out what the parameter binds, the promised row rebuilt
/// from the declaration's span, and two maps captured on entry for `old(...)`
/// and `unchanged(...)` whether or not anything could read them. That made a
/// call cost about four turns of a `for` on a function with no contract at
/// all, which is measured by `examples/interpreting.rs`.
///
/// Worked out the first time the function is called rather than for every
/// declaration up front, for the same reason closure bodies are: most of a
/// program is not reached by any given run.
struct CallPlan {
    /// What each parameter binds, in order. `None` for a parameter that did
    /// not resolve, which is a file with an error in it being run anyway.
    params: Vec<Option<DefId>>,
    /// The row the declaration promised, or `None` when there is nothing to
    /// hold a call to. See [`RowFrame`].
    promise: Option<Rc<Promise>>,
    /// Whether anything can read what a call captures on entry. That is what
    /// an `ensures` clause is for, and `old` and `unchanged` are refused
    /// outside one, so a function with no `ensures` has nothing to capture.
    captures: bool,
}

/// A closure expression, kept where a [`Value`] can point at it.
///
/// Filled in as closures are evaluated rather than by walking every module up
/// front, because most of them are never reached. One entry per closure
/// expression, not one per evaluation: a closure literal written inside a
/// `for` body or a function that calls itself is evaluated again on every turn,
/// and a table that grew each time would grow with what the program does rather
/// than with how much of it there is.
struct Closure<'a> {
    module: usize,
    params: &'a [Param],
    body: &'a Expr,
}

pub(crate) struct Interp<'a> {
    modules: Vec<Code<'a>>,
    by_path: HashMap<Rc<str>, usize>,
    /// Which module the running frame belongs to.
    current: usize,

    /// One per active call. Bindings are keyed by definition, which resolution
    /// already made unique, so blocks need no scopes of their own.
    ///
    /// Keyed by number rather than by SipHash, which is the other half of what
    /// reading a name costs. See `deed_diagnostics::hashing`.
    frames: Vec<Frame>,
    /// What each active call is allowed to perform, and what was already
    /// handled when it started. See [`Interp::check_row`].
    rows: Vec<RowFrame>,
    /// What the entry point declared, when this run has one.
    ///
    /// The row `main` writes down is the program's boundary: `deed build`
    /// turns each entry in it into an import in the component's world. So an
    /// effect that reaches here unhandled is a different situation from one
    /// that got loose inside the program, and the two want different
    /// sentences. `None` while running tests, which have no entry point and
    /// no boundary to reach.
    entry: Option<Promise>,
    /// How deep inside a contract clause the running code is.
    ///
    /// Contracts do not contribute to a row, so performing an effect while
    /// evaluating one is not something a signature has to admit to.
    in_contract: usize,
    handlers: Vec<Instance>,
    /// Which handler instance the running operation belongs to, if any.
    inside_handler: Vec<usize>,

    /// Values of `old(...)` captured on entry to the running call.
    olds: Vec<HashMap<Span, Value>>,
    /// Handler state captured on entry, for `unchanged(...)`.
    entry_states: Vec<HashMap<Origin, Fields>>,

    /// Bodies of the closures evaluated so far. See [`Closure`].
    closures: Vec<Closure<'a>>,
    /// Where each of those went, so evaluating the same literal twice finds
    /// the entry it made the first time. A module and a span name exactly one
    /// expression in the program.
    closure_at: HashMap<(usize, Span), usize, ByNumber>,

    /// Lines written through a `Console`. Collected rather than printed so the
    /// caller decides what to do with them, and so a test can read them.
    output: Vec<String>,
    /// A monotonic clock. Wall clock time would make every run different, and
    /// P8 says the default is deterministic.
    ticks: i64,
    /// Where `sys.files` is rooted. `None` when nothing granted one, which is
    /// the case for `test` blocks: a test that could reach the filesystem
    /// would be a test of the filesystem.
    root: Option<Rc<Path>>,
    /// What `sys.net` reaches. Empty when nothing granted a host, which is the
    /// case for `test` blocks and for every run that did not say `--allow`: a
    /// test that could reach the network would be a test of the network, and a
    /// run that reaches a host nobody named is the ambient authority the whole
    /// design is against.
    reach: Rc<Reach>,
    /// What the program was invoked with, for `Io.args`.
    ///
    /// Empty for a `test` block, for the same reason as `root`: a test whose
    /// answer depended on how the test runner was invoked would be a test of
    /// the test runner.
    arguments: Vec<Rc<str>>,
    /// The lines `Io.line` hands back, and how many of them have been read.
    ///
    /// Empty for a `test` block and for the playground, for the reason
    /// `arguments` is: a test whose answer depended on what somebody typed
    /// would be a test of the typing. A program that asks for a line when
    /// there are none left is told so rather than blocked, because there is
    /// nothing here that could ever arrive later.
    input: Vec<Rc<str>>,
    read_lines: usize,
    /// The environment variables this run was told to hand over.
    ///
    /// Empty everywhere but `deed run --env NAME`, so a test cannot depend on
    /// what the machine running it happens to be carrying.
    environment: Vec<(Rc<str>, Rc<str>)>,
    profile: Option<ProfileState>,
    /// Who is watching, if anybody is.
    ///
    /// `None` for every run that is not being debugged, which is nearly all
    /// of them, and the one thing the hot path pays is that question.
    watcher: Option<Box<dyn Watcher>>,
    /// The active calls, kept only while something is watching.
    ///
    /// [`Interp::frames`] cannot answer this. It gains an entry for a
    /// `finally` block and for a closure body as well as for a call, and it
    /// holds bindings rather than saying whose they are. A stack trace needs
    /// the name, the module and where the call has got to, and none of those
    /// are anywhere else.
    calls: Vec<CallRecord>,
}

/// One entry of the call stack a watcher sees.
struct CallRecord {
    function: String,
    /// Which module the call is executing in, and which file that is.
    ///
    /// Written when the call runs a statement rather than when it starts,
    /// because a call's module is settled inside its own body and a frame
    /// that has not run a statement yet is a frame nothing can be stopped in.
    module: usize,
    file: FileId,
    span: Span,
    /// Which entry of [`Interp::frames`] holds this call's bindings.
    frame: usize,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ProfileKey {
    module: String,
    function: String,
}

#[derive(Default)]
struct FunctionTotals {
    calls: u64,
    contract_checks: u64,
    handler_calls: u64,
    total: Duration,
    contract: Duration,
    handler: Duration,
}

struct ProfileState {
    started: Instant,
    stack: Vec<ProfileKey>,
    functions: HashMap<ProfileKey, FunctionTotals>,
}

impl ProfileState {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            stack: Vec::new(),
            functions: HashMap::new(),
        }
    }
}

/// What a callee that is a name turned out to name.
///
/// Everything else is a value, and the two are told apart before the arguments
/// are evaluated, because only a value can be an expression with something in
/// it to run.
enum Called {
    Function,
    Operation,
    Builtin,
    Imported,
}

mod calls;
mod contracts;
mod eval;
mod exec;
mod helpers;
mod perform;
mod state;

use helpers::*;

#[cfg(test)]
mod tests;

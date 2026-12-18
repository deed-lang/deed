use super::*;

impl<'a> Interp<'a> {
    pub(super) fn new(program: &Program<'a>, file: FileId) -> Self {
        let mut modules = Vec::new();
        let mut by_path = HashMap::new();

        for entry in &program.entries {
            by_path.insert(Rc::clone(&entry.path), modules.len());
            modules.push(index_module(entry));
        }

        Interp {
            current: program.index_of(file).unwrap_or(0),
            modules,
            by_path,
            frames: vec![Frame::default()],
            rows: Vec::new(),
            entry: None,
            in_contract: 0,
            handlers: Vec::new(),
            inside_handler: Vec::new(),
            olds: Vec::new(),
            entry_states: Vec::new(),
            closures: Vec::new(),
            closure_at: HashMap::default(),
            output: Vec::new(),
            ticks: 0,
            root: None,
            reach: Rc::new(Reach::none()),
            arguments: Vec::new(),
            input: Vec::new(),
            read_lines: 0,
            environment: Vec::new(),
            profile: None,
            watcher: None,
            calls: Vec::new(),
        }
    }

    pub(super) fn runtime_profile(&self) -> Option<RuntimeProfile> {
        let profile = self.profile.as_ref()?;
        let functions = profile
            .functions
            .iter()
            .map(|(key, totals)| FunctionProfile {
                module: key.module.clone(),
                function: key.function.clone(),
                calls: totals.calls,
                contract_checks: totals.contract_checks,
                handler_calls: totals.handler_calls,
                total: totals.total,
                contract: totals.contract,
                handler: totals.handler,
            })
            .collect();
        Some(RuntimeProfile {
            total: profile.started.elapsed(),
            functions,
        })
    }

    pub(super) fn enter_profiled_call(
        &mut self,
        function: &FnDecl,
    ) -> Option<(ProfileKey, Instant)> {
        let key = ProfileKey {
            module: self.here().to_string(),
            function: function.sig.name.name.clone(),
        };
        let profile = self.profile.as_mut()?;
        profile.stack.push(key.clone());
        Some((key, Instant::now()))
    }

    pub(super) fn finish_profiled_call(
        &mut self,
        started: Option<(ProfileKey, Instant)>,
        is_handler: bool,
    ) {
        let Some((key, start)) = started else {
            return;
        };
        let Some(profile) = self.profile.as_mut() else {
            return;
        };
        let elapsed = start.elapsed();

        let totals = profile.functions.entry(key.clone()).or_default();
        totals.calls += 1;
        totals.total += elapsed;
        if is_handler {
            totals.handler_calls += 1;
            totals.handler += elapsed;
        }

        profile.stack.pop();
    }

    pub(super) fn add_contract_time(&mut self, elapsed: Duration) {
        let Some(profile) = self.profile.as_mut() else {
            return;
        };
        let Some(key) = profile.stack.last().cloned() else {
            return;
        };
        let totals = profile.functions.entry(key).or_default();
        totals.contract_checks += 1;
        totals.contract += elapsed;
    }

    // -- the module the running frame belongs to ---------------------------

    pub(super) fn code(&self) -> &Code<'a> {
        &self.modules[self.current]
    }

    pub(super) fn resolutions(&self) -> &'a Resolutions {
        self.modules[self.current].resolutions
    }

    pub(super) fn operators(&self) -> &OperatorCalls {
        &self.modules[self.current].operators
    }

    pub(super) fn file(&self) -> FileId {
        self.modules[self.current].file
    }

    pub(super) fn here(&self) -> Rc<str> {
        Rc::clone(&self.modules[self.current].path)
    }

    pub(super) fn function(&self, def: DefId) -> Option<&'a FnDecl> {
        self.code().functions.get(&def).copied()
    }

    pub(super) fn handler_decl(&self, def: DefId) -> Option<&'a HandlerDecl> {
        self.code().handler_decls.get(&def).copied()
    }

    pub(super) fn refinement(&self, def: DefId) -> Option<&'a Expr> {
        self.code().refinements.get(&def).copied()
    }

    pub(super) fn subject(&self, def: DefId) -> Option<DefId> {
        self.code().subjects.get(&def).copied()
    }

    pub(super) fn state_name(&self, def: DefId) -> String {
        self.code().state_names[&def].clone()
    }

    /// The function an imported name refers to, and the module it lives in.
    pub(super) fn imported_function(&self, def: DefId) -> Option<(usize, &'a FnDecl)> {
        if self.resolutions().import(def)?.kind != ExportKind::Function {
            return None;
        }
        let module = self.resolutions().import_module(def)?;
        let index = *self.by_path.get(module)?;
        let name = &self.resolutions().def(def).name;

        // Only top level functions are in this map, so a handler operation
        // that happens to share a name cannot be reached by mistake.
        let there = &self.modules[index];
        let function = there
            .functions
            .iter()
            .find(|(id, _)| there.resolutions.def(**id).name == *name)
            .map(|(_, function)| *function)?;
        Some((index, function))
    }

    /// Which module declared a variant, and what it is called there.
    ///
    /// A local variant is declared here. One reached through an import was
    /// declared wherever the import points, and it has to keep that identity
    /// or the same variant would compare unequal to itself depending on which
    /// file the reader came through.
    pub(super) fn variant_id(&self, def: DefId) -> Option<(Rc<str>, String)> {
        let data = self.resolutions().def(def);
        match data.kind {
            DefKind::Variant => Some((self.here(), data.name.clone())),
            DefKind::Import => {
                if self.resolutions().import(def)?.kind != ExportKind::Variant {
                    return None;
                }
                let module = self.resolutions().import_module(def)?;
                let path = match self.by_path.get(module) {
                    Some(index) => Rc::clone(&self.modules[*index].path),
                    None => Rc::from(module),
                };
                Some((path, data.name.clone()))
            }
            _ => None,
        }
    }

    /// The same, for the property generator, which builds values from outside.
    pub(crate) fn variant_identity(&self, def: DefId) -> Option<(Rc<str>, String)> {
        self.variant_id(def)
    }

    /// Which module declared an effect, and what it is called there.
    pub(super) fn effect_id(&self, def: DefId) -> Option<Origin> {
        self.effect_id_in(self.current, def)
    }

    /// The same, resolved as the module at `index` sees it.
    pub(super) fn effect_id_in(&self, index: usize, def: DefId) -> Option<Origin> {
        let there = &self.modules[index];
        let data = there.resolutions.def(def);
        match data.kind {
            DefKind::Effect => Some((Rc::clone(&there.path), data.name.clone())),
            DefKind::Import => {
                if there.resolutions.import(def)?.kind != ExportKind::Effect {
                    return None;
                }
                let module = there.resolutions.import_module(def)?;
                let path = match self.by_path.get(module) {
                    Some(found) => Rc::clone(&self.modules[*found].path),
                    None => Rc::from(module),
                };
                Some((path, data.name.clone()))
            }
            // An operation names its effect through its parent, which is what
            // a `uses` row and a `dispatch` both start from.
            DefKind::EffectOp => {
                let parent = data.parent?;
                self.effect_id_in(index, parent)
            }
            // `Io` is declared by nobody, so it is named by the prelude rather
            // than by whichever module happened to ask. Two modules asking
            // about it have to get the same answer, or a row entry written in
            // one would not be the entry performed in the other.
            DefKind::Builtin => Some((Rc::from(deed_resolve::PRELUDE_MODULE), data.name.clone())),
            _ => None,
        }
    }

    pub(super) fn def_of(&self, ident: &Ident) -> Option<DefId> {
        self.resolutions().resolution(ident.span)
    }

    /// Calls a function from outside any running program.
    ///
    /// Contract checking happens inside [`Interp::call`], so a caller here gets
    /// precondition and postcondition failures without doing anything, which
    /// is what lets the property runner treat a precondition violation as an
    /// input to discard rather than reimplementing the check.
    pub(crate) fn call_from_outside(
        &mut self,
        function: &'a FnDecl,
        args: Vec<(Value, Span)>,
        span: Span,
    ) -> Result<Value, Box<Diagnostic>> {
        let file = self.file();
        match self.call(function, args, span, file, None) {
            Ok(value) | Err(Signal::Return(value)) => Ok(value),
            Err(Signal::Fail(diagnostic)) => Err(diagnostic),
        }
    }

    /// Whether a value satisfies the refinement `alias` declares.
    pub(crate) fn satisfies(&mut self, alias: DefId, predicate: &'a Expr, value: &Value) -> bool {
        self.eval_predicate(alias, predicate, value)
            .unwrap_or(false)
    }

    pub(crate) fn make(program: &Program<'a>, file: FileId) -> Self {
        Self::new(program, file)
    }

    pub(super) fn kind_of(&self, def: DefId) -> DefKind {
        self.resolutions().def(def).kind
    }

    pub(super) fn frame(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("there is always a frame")
    }

    // -- being watched -----------------------------------------------------

    /// Offers a watcher the point before `span` runs.
    ///
    /// One question on the hot path, asked once per statement, and everything
    /// else behind it. A run nobody is watching pays a null check.
    #[inline]
    pub(super) fn watch(&mut self, span: Span) {
        if self.watcher.is_some() {
            self.stop_at(span);
        }
    }

    /// Holds the program at `span` for as long as the watcher wants it.
    ///
    /// The watcher is taken out and put back rather than borrowed, because it
    /// is being handed the interpreter it lives in. Nothing runs while it is
    /// out: a watcher is told where the program is, not asked to move it.
    #[inline(never)]
    pub(super) fn stop_at(&mut self, span: Span) {
        let file = self.file();
        let current = self.current;
        if let Some(call) = self.calls.last_mut() {
            call.module = current;
            call.file = file;
            call.span = span;
        }

        let Some(mut watcher) = self.watcher.take() else {
            return;
        };
        watcher.at(Paused {
            interp: self,
            file,
            span,
        });
        self.watcher = Some(watcher);
    }

    /// Every active call, innermost first, with its bindings rendered.
    pub(crate) fn stack_view(&self, file: FileId, span: Span) -> Vec<FrameView> {
        let mut stack: Vec<FrameView> = self
            .calls
            .iter()
            .map(|call| FrameView {
                function: call.function.clone(),
                module: self.modules[call.module].path.to_string(),
                file: call.file,
                span: call.span,
                variables: self.bindings_of(call),
            })
            .collect();

        // The innermost call is about to run `span`, which is one statement
        // further on than the last one it was watched at. Saying otherwise
        // would point a reader at the line that has already happened.
        if let Some(innermost) = stack.last_mut() {
            innermost.file = file;
            innermost.span = span;
        }

        stack.reverse();
        stack
    }

    /// What one call can see, by name, sorted so two stops agree.
    pub(super) fn bindings_of(&self, call: &CallRecord) -> Vec<(String, String)> {
        let Some(frame) = self.frames.get(call.frame) else {
            return Vec::new();
        };
        let resolutions = self.modules[call.module].resolutions;
        let mut named: Vec<(String, String)> = frame
            .iter()
            .map(|(def, value)| (resolutions.def(*def).name.clone(), value.to_string()))
            .collect();
        named.sort();
        named
    }

    /// Lines written through a `Console` so far.
    pub(crate) fn written(&self) -> &[String] {
        &self.output
    }

    /// How many calls are active.
    pub(crate) fn active_calls(&self) -> usize {
        self.calls.len()
    }

    /// Binds a name in the running frame, replacing whatever was there.
    ///
    /// The one caller is `for`, and replacing is the point: each turn binds
    /// the element and the accumulator again rather than assigning to them.
    /// A binding keyed by definition makes that the same operation, and the
    /// definition is out of scope after the loop, so nothing can name what is
    /// left behind.
    pub(super) fn rebind(&mut self, ident: &Ident, value: Value) {
        if let Some(def) = self.def_of(ident) {
            self.frame().insert(def, value);
        }
    }

    // -- failures ----------------------------------------------------------

    pub(super) fn fail(&self, diagnostic: Diagnostic) -> Signal {
        Signal::Fail(Box::new(diagnostic))
    }

    /// Something the running program did that `deed check` refuses.
    ///
    /// Nearly everything that arrives here is a shape the type checker turns
    /// down: `+` on an Int and a Bool, a `for` over something that is not a
    /// list, a field on a number, a call with the wrong arity. The note used
    /// to say the opposite, that this was a gap in the interpreter rather than
    /// something the language forbids, so a reader who believed it would go
    /// looking for a missing feature when what they have is an unchecked file
    /// or a hole in the check.
    ///
    /// The "yet" went with it, for the same reason. It promised work that is
    /// not coming: the answer to every one of these is a diagnostic from an
    /// earlier pass, and there is nothing here left to implement.
    ///
    /// The rest of what arrives here are invariants nothing has violated,
    /// argued about at the bottom of `crates/deed-interp/tests/messages.rs`.
    ///
    /// The shapes that are not the checker's business no longer come through
    /// here at all: a call into a module the interpreter was never handed goes
    /// through [`Interp::no_code_for`], and `sys.files` in a program with no
    /// directory through an arm of its own. How this code's messages divide up
    /// is written down once, on [`codes::NOT_RUNNABLE`].
    ///
    /// There used to be a third helper for the two shapes the language allowed
    /// and the interpreter had not implemented, both of them handler state read
    /// from a closure. `DEED4030` refuses those where they are written, so the
    /// language does forbid them now and the note saying otherwise went with
    /// the helper.
    pub(super) fn not_runnable(&self, span: Span, what: &str) -> Signal {
        self.fail(
            Diagnostic::error(
                codes::NOT_RUNNABLE,
                self.file(),
                span,
                format!("the interpreter cannot run {what}"),
            )
            .with_primary_label("not runnable")
            .with_note(
                "nothing that passes `deed check` reaches this, so either this file was not checked or the check has a hole",
            ),
        )
    }

    /// A call whose body is in a module the interpreter was never given.
    ///
    /// Neither a gap in the interpreter nor a hole in the check: the name
    /// resolved, so the module is known and the call is honest, and what is
    /// missing is code the caller of this library did not hand over. That is
    /// what `crates/deed-interp/src/codes.rs` has said about it all along,
    /// while the message itself carried the note saying the language permits
    /// something the interpreter has not got round to.
    ///
    /// `file` is passed in because one of the two callers has already made the
    /// callee's module current, and `span` is the caller's either way.
    pub(super) fn no_code_for(&self, file: FileId, span: Span, def: DefId) -> Signal {
        let name = self.resolutions().def(def).name.clone();
        self.fail(
            Diagnostic::error(
                codes::NOT_RUNNABLE,
                file,
                span,
                format!("`{name}` was imported from a module whose code was not handed to the interpreter"),
            )
            .with_primary_label("no body to run")
            .with_note(
                "every module a program calls into has to be in the `Program`, and this one was resolved without being added",
            ),
        )
    }

    // -- expressions -------------------------------------------------------
}

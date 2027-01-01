use super::*;

impl<'a> Checker<'a> {
    pub(super) fn check_module(&mut self, module: &'a Module) {
        for item in &module.items {
            match item {
                Item::Function(function) => self.check_fn(function),
                Item::Handler(handler) => {
                    // The effect's row variables are in scope for the whole
                    // handler: its state holds values typed by one, and so
                    // does anything an operation body writes down.
                    self.enclosing_rows = self
                        .effect_rows
                        .get(&handler.effect.name)
                        .cloned()
                        .unwrap_or_default();
                    for field in &handler.state {
                        self.rows.declaring(&self.enclosing_rows.clone());
                        let ty = self.lower_type(&field.ty);
                        if let Some(def) = self.def_of(&field.name) {
                            self.def_types.insert(def, ty);
                        }
                    }
                    let effect_is_real = self.check_handler_effect(handler);
                    for operation in &handler.operations {
                        if !effect_is_real {
                            continue;
                        }
                        let declared = self.operation_signature(handler, operation);
                        self.check_fn_against(operation, declared);
                    }
                    // `finally` is part of the handler and can read and write
                    // state. Its value is discarded, so it is checked like a
                    // test body: any type is fine.
                    if let Some(finally) = &handler.finally {
                        self.outside_function = Some("a `finally` block");
                        self.check_block(finally);
                        self.outside_function = None;
                    }
                    self.check_handler_is_whole(handler);
                    self.enclosing_rows = Vec::new();
                }
                Item::Test(test) => {
                    self.outside_function = Some("a test block");
                    self.check_block(&test.body);
                    self.outside_function = None;
                }
                _ => {}
            }
        }
    }

    /// What the effect says a handler operation's signature is.
    ///
    /// A handler operation writes no types because the effect already declared
    /// them, so this is where they come from. Without it every parameter in
    /// every handler body was the unknown type, and unknown agrees with
    /// everything, so the piece of code holding the state and talking to the
    /// outside world was the least checked in the language.
    ///
    /// `None` when the effect cannot be found at all, in which case the
    /// resolver has already said so and inventing a complaint here would be
    /// piling on.
    pub(super) fn operation_signature(
        &mut self,
        handler: &'a HandlerDecl,
        operation: &'a FnDecl,
    ) -> Option<(Vec<Ty>, Ty)> {
        let name = operation.sig.name.name.as_str();
        let effect = self.def_of(&handler.effect)?;

        let found = match self.resolutions.def(effect).kind {
            DefKind::Import => self.imported_operation(effect, name),
            _ => self.local_operation(effect, name),
        };

        let Some((params, ret)) = found else {
            let effect_name = self.resolutions.def(effect).name.clone();
            let mut diagnostic = Diagnostic::error(
                codes::OPERATION_MISMATCH,
                self.file,
                operation.sig.name.span,
                format!("`{effect_name}` does not declare an operation called `{name}`"),
            )
            .with_primary_label("not part of the effect");
            diagnostic = self.effect_secondary(
                diagnostic,
                effect,
                handler.effect.span,
                "the effect this handler implements",
            );
            self.emit(diagnostic);
            return None;
        };

        if params.len() != operation.sig.params.len() {
            let effect_name = self.resolutions.def(effect).name.clone();
            let mut diagnostic = Diagnostic::error(
                codes::OPERATION_MISMATCH,
                self.file,
                operation.sig.name.span,
                format!(
                    "`{effect_name}.{name}` takes {} argument{}, and this takes {}",
                    params.len(),
                    if params.len() == 1 { "" } else { "s" },
                    operation.sig.params.len()
                ),
            )
            .with_primary_label("does not match the effect")
            .with_note("a handler operation writes no types because the effect declares them, so the shape has to line up");
            diagnostic = self.effect_secondary(
                diagnostic,
                effect,
                handler.effect.span,
                "the effect this handler implements",
            );
            self.emit(diagnostic);
            return None;
        }

        Some((params, ret))
    }

    /// Whether a handler's `implements` clause names an effect.
    ///
    /// The operations were checked one by one against the named declaration,
    /// which caught a wrong name only when the handler happened to declare an
    /// operation. A handler with none, or one whose effect resolved to a local
    /// record/type/choice/function, passed `deed check` and then failed when
    /// the handler was installed.
    pub(super) fn check_handler_effect(&mut self, handler: &'a HandlerDecl) -> bool {
        let Some(def) = self.def_of(&handler.effect) else {
            return true;
        };
        let what = match self.resolutions.def(def).kind {
            DefKind::Effect => return true,
            DefKind::Import => match self.resolutions.import(def).map(|export| export.kind) {
                Some(ExportKind::Effect) => return true,
                Some(kind) => kind.describe().to_string(),
                // The resolver already reported a missing module or export.
                None => return true,
            },
            other => format!("a {}", other.describe()),
        };
        let name = self.resolutions.def(def).name.clone();
        self.emit(
            Diagnostic::error(
                codes::IMPLEMENTS_NOT_EFFECT,
                self.file,
                handler.effect.span,
                format!("`{name}` is {what}, and a handler implements an effect"),
            )
            .with_primary_label("not an effect")
            .with_note(
                "an `effect` declaration names the operations a handler answers; a handler \
                 cannot implement a record, choice, type or function",
            ),
        );
        false
    }

    /// Points a secondary label at the effect a handler implements.
    ///
    /// Local effects sit on the use-site name already carried by
    /// `handler.effect.span`. Imported ones have a real declaration in another
    /// file now that the surface carries [`Declared`] for effects; without
    /// that the secondary only underlined the import name.
    pub(super) fn effect_secondary(
        &self,
        diagnostic: Diagnostic,
        effect: DefId,
        fallback: Span,
        why: &str,
    ) -> Diagnostic {
        match self.resolutions.def(effect).kind {
            DefKind::Import => {
                let Some(module) = self.resolutions.import_module(effect) else {
                    return diagnostic.with_secondary(fallback, why);
                };
                let effect_name = &self.resolutions.def(effect).name;
                match self.world.get(module, effect_name) {
                    Some(SurfaceItem::Effect { declared, .. }) => {
                        diagnostic.with_secondary_in(declared.file, declared.span, why)
                    }
                    _ => diagnostic.with_secondary(fallback, why),
                }
            }
            _ => {
                let span = self.resolutions.def(effect).span;
                if span.is_empty() {
                    diagnostic.with_secondary(fallback, why)
                } else {
                    diagnostic.with_secondary(span, why)
                }
            }
        }
    }

    /// An operation of an effect declared in this module.
    pub(super) fn local_operation(&self, effect: DefId, name: &str) -> Option<(Vec<Ty>, Ty)> {
        let operation = self.resolutions.defs().find_map(|(def, data)| {
            (data.kind == DefKind::EffectOp && data.parent == Some(effect) && data.name == name)
                .then_some(def)
        })?;
        let signature = self.signatures.get(&operation)?;
        Some((
            signature.params.iter().map(|p| p.ty.clone()).collect(),
            signature.ret.clone(),
        ))
    }

    /// An operation of an effect from another module.
    pub(super) fn imported_operation(&self, effect: DefId, name: &str) -> Option<(Vec<Ty>, Ty)> {
        let module = self.resolutions.import_module(effect)?;
        let effect_name = &self.resolutions.def(effect).name;
        let Some(SurfaceItem::Effect { operations, .. }) = self.world.get(module, effect_name)
        else {
            return None;
        };
        operations.get(name).cloned()
    }

    /// Checks that a handler implements every operation its effect declares.
    ///
    /// The other direction has been checked all along, in
    /// [`Checker::operation_signature`]: writing an operation the effect does
    /// not declare is DEED4021. Leaving one out was not checked anywhere, and
    /// the two are the same claim read from opposite ends.
    ///
    /// It matters because a `with` block discharges the effect and not the
    /// operations written inside the handler. So a caller declaring
    /// `uses Counter.total`, which is the caller doing everything right, could
    /// be handed a handler with no `total` and find out when the call reached
    /// it. Reporting it here means the handler is wrong where the handler is
    /// written, rather than at whichever call happened to need the gap.
    pub(super) fn check_handler_is_whole(&mut self, handler: &'a HandlerDecl) {
        let Some(effect) = self.def_of(&handler.effect) else {
            return;
        };
        let declared = match self.resolutions.def(effect).kind {
            DefKind::Import => self.imported_operation_names(effect),
            DefKind::Effect => self.local_operation_names(effect),
            // Not an effect at all. The resolver has already said so, and a
            // list of operations it does not have would be piling on.
            _ => return,
        };

        let written: HashSet<&str> = handler
            .operations
            .iter()
            .map(|operation| operation.sig.name.name.as_str())
            .collect();
        let missing: Vec<String> = declared
            .into_iter()
            .filter(|name| !written.contains(name.as_str()))
            .collect();
        if missing.is_empty() {
            return;
        }

        // The import's own name, not `name_of` on the import DefId (that is the
        // local alias table and is not the effect's spelling across the boundary).
        let effect_name = self.resolutions.def(effect).name.clone();
        let handler_name = &handler.name.name;
        let listed = missing
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let counted = if missing.len() == 1 {
            "one operation".to_string()
        } else {
            format!("{} operations", missing.len())
        };

        let mut diagnostic = Diagnostic::error(
            codes::HANDLER_MISSING_OPERATION,
            self.file,
            handler.name.span,
            format!("`{handler_name}` does not implement {listed}"),
        )
        .with_primary_label(format!("{counted} still to write"))
        .with_note(
            "a `with` block discharges the effect rather than the operations written inside the handler, so installing one is a claim that every call underneath has somewhere to go",
        );
        diagnostic = self.effect_secondary(
            diagnostic,
            effect,
            handler.effect.span,
            &format!("`{effect_name}` declares them"),
        );
        self.emit(diagnostic);
    }

    /// The operations of an effect declared in this module, in declaration
    /// order.
    pub(super) fn local_operation_names(&self, effect: DefId) -> Vec<String> {
        self.resolutions
            .defs()
            .filter(|(_, data)| data.kind == DefKind::EffectOp && data.parent == Some(effect))
            .map(|(_, data)| data.name.clone())
            .collect()
    }

    /// The operations of an effect from another module.
    pub(super) fn imported_operation_names(&self, effect: DefId) -> Vec<String> {
        let Some(module) = self.resolutions.import_module(effect) else {
            return Vec::new();
        };
        let effect_name = &self.resolutions.def(effect).name;
        let Some(SurfaceItem::Effect { operations, .. }) = self.world.get(module, effect_name)
        else {
            return Vec::new();
        };
        operations.keys().cloned().collect()
    }

    pub(super) fn check_fn(&mut self, function: &'a FnDecl) {
        self.check_fn_against(function, None);
    }

    pub(super) fn check_fn_against(
        &mut self,
        function: &'a FnDecl,
        declared: Option<(Vec<Ty>, Ty)>,
    ) {
        // A row variable means nothing outside the signature that declared it,
        // so what the rows in this body may name is set before anything in it
        // is lowered. A handler operation adds the ones its effect declared,
        // which are in scope for the whole handler rather than for any one
        // operation.
        let mut variables = function.sig.rows.clone();
        variables.extend(self.enclosing_rows.iter().cloned());
        self.rows.declaring(&variables);

        // Reuse the signature computed during collection where there is one.
        // Lowering the same annotation twice would report anything wrong with
        // it twice, which is a cascade from a single mistake.
        let signature = self
            .def_of(&function.sig.name)
            .and_then(|def| self.signatures.get(&def).cloned());

        let handler_operation = declared.is_some();
        let (param_types, ret) = match (&signature, declared) {
            // A handler operation. The effect said what the types are, and
            // anything written here as well would be a second source of truth.
            (_, Some((params, ret))) => (params, ret),
            (Some(signature), None) => (
                signature.params.iter().map(|p| p.ty.clone()).collect(),
                signature.ret.clone(),
            ),
            (None, None) => {
                let mut params = Vec::new();
                for param in &function.sig.params {
                    params.push(match &param.ty {
                        Some(ty) => self.lower_type(ty),
                        None => Ty::Unknown,
                    });
                }
                let ret = match &function.sig.ret {
                    Some(ty) => self.lower_type(ty),
                    None => Ty::Unit,
                };
                (params, ret)
            }
        };

        // A handler operation may leave its parameter and return types out
        // because the effect already declared them, but when it writes them
        // they have to agree with the effect. Ignoring the written types let
        // a handler declare `String` where the effect said `Int` and pass.
        if handler_operation {
            for (param, expected) in function.sig.params.iter().zip(&param_types) {
                if let Some(written) = &param.ty {
                    let written_ty = self.lower_type(written);
                    self.assign(&written_ty, expected, None, written.span(), None);
                }
            }
            if let Some(written) = &function.sig.ret {
                let written_ty = self.lower_type(written);
                self.assign(&written_ty, &ret, None, written.span(), None);
            }
        }

        for (param, ty) in function.sig.params.iter().zip(param_types) {
            if let Some(def) = self.def_of(&param.name) {
                self.types.record_declared(def, ty.clone());
                self.def_types.insert(def, ty);
            }
        }

        // A fresh set of facts per function. Nothing a caller knows survives
        // the call, because the body is checked against its own contract and
        // nothing else, which is P1.
        self.facts = Facts::new();
        for param in &function.sig.params {
            if let Some(def) = self.def_of(&param.name) {
                let admitted = self.declared_facts(def);
                if !admitted.range.is_any() {
                    self.facts.set(def, admitted.range);
                }
                // A refinement about how long something is is as much a fact
                // as one about what it is worth, and it belongs on the term
                // everything else reads. Without this a `NonEmptyList`
                // parameter knew nothing about its own length inside the body
                // that declared it.
                if !admitted.length.is_any() {
                    self.facts.note(facts::Term::Length(def), admitted.length);
                }
            }
        }

        let ret_span = function
            .sig
            .ret
            .as_ref()
            .map(Type::span)
            .unwrap_or(function.sig.name.span);

        // Contracts are part of the function, so `?` in a `where` or
        // `ensures` clause propagates through the same return type as the
        // body. Pushing it only after the clauses meant `?` there saw an
        // empty stack and was accepted even in a function that does not
        // return a `Result` or returns a different error type.
        self.returns.push(ReturnSite::Function {
            ty: ret.clone(),
            span: ret_span,
        });

        let was_in_contract = self.in_contract;
        self.in_contract = true;
        for requirement in &function.contract.requires {
            let ty = self.infer(requirement);
            self.assign(&ty, &Ty::Bool, Some(requirement), requirement.span(), None);
        }

        // A `where` clause is a fact about the body, not just a check on the
        // caller. This is where most of the Proven tier comes from: the
        // precondition usually says exactly what a refinement below it needs.
        for requirement in &function.contract.requires {
            self.facts = self.narrowed_by(requirement, true);
        }
        for obligation in &function.contract.ensures {
            // `result` is bound per obligation and its type depends on which
            // outcome the clause is about.
            let bound = match (&ret, obligation.outcome) {
                (Ty::Result(ok, _), Outcome::Ok) => (**ok).clone(),
                (Ty::Result(_, err), Outcome::Err) => (**err).clone(),
                (other, Outcome::Ok) => other.clone(),
                // A function that does not return a `Result` cannot fail, so
                // there is nothing sensible for an `err` clause to see.
                (_, Outcome::Err) => Ty::Unknown,
            };
            if let Some(def) = deed_resolve::result_def(&obligation.condition, self.resolutions) {
                self.def_types.insert(def, bound);
            }

            let ty = self.infer(&obligation.condition);
            self.assign(
                &ty,
                &Ty::Bool,
                Some(&obligation.condition),
                obligation.condition.span(),
                None,
            );
        }

        self.in_contract = was_in_contract;
        self.check_block_against(
            &function.body,
            &ret,
            Some((None, ret_span, "the declared return type".to_string())),
        );
        self.returns.pop();
    }

    /// Checks an expression against the type that was wanted.
    ///
    /// Local bidirectional checking, and the reason it exists is refinements.
    /// Inferring a body and then comparing the answer against the return type
    /// loses where each part of it was written, so the branch that established
    /// a fact is no longer the branch being checked and every refinement in a
    /// conditional falls back to a runtime guard.
    pub(super) fn check_against(&mut self, expr: &'a Expr, expected: &Ty, because: Because) -> Ty {
        let ty = self.check_against_inner(expr, expected, because);
        // The bidirectional path skips `infer`, which is where every other
        // expression gets its type written down. Without this an `if` or a
        // `match` in tail position is the one shape the compiler knows the
        // type of and never says, which the backend then cannot lower.
        self.types.record_expr(expr.span(), ty.clone());
        ty
    }

    pub(super) fn check_against_inner(
        &mut self,
        expr: &'a Expr,
        expected: &Ty,
        because: Because,
    ) -> Ty {
        match expr {
            Expr::If {
                condition,
                then_branch,
                else_branch,
                ..
            } => self.check_if(
                condition,
                then_branch,
                else_branch.as_deref(),
                Some((expected.clone(), because)),
            ),
            Expr::Match {
                scrutinee,
                arms,
                span,
            } => self.check_match(scrutinee, arms, *span, Some((expected.clone(), because))),
            Expr::For {
                binder,
                index,
                iterable,
                accumulator,
                keep,
                body,
                span,
            } => self.check_for_against(
                Walk {
                    binder,
                    index: index.as_ref(),
                    iterable,
                    accumulator: accumulator.as_ref(),
                    keep: keep.as_deref(),
                    body,
                    span: *span,
                },
                Some(expected.clone()),
            ),
            Expr::Block(block) => self.check_block_against(block, expected, because),
            other => {
                let ty = self.infer(other);
                self.assign(&ty, expected, Some(other), other.span(), because);
                ty
            }
        }
    }

    pub(super) fn check_block_against(
        &mut self,
        block: &'a Block,
        expected: &Ty,
        because: Because,
    ) -> Ty {
        let mut diverges = false;
        for stmt in &block.stmts {
            self.check_stmt(stmt);
            if matches!(stmt, Stmt::Return { .. } | Stmt::Abandon { .. }) {
                diverges = true;
            }
        }

        let ty = match &block.tail {
            Some(tail) => self.check_against(tail, expected, because),
            None if diverges => Ty::Never,
            None => {
                self.assign(&Ty::Unit, expected, None, block.span, because);
                Ty::Unit
            }
        };
        self.types.record_expr(block.span, ty.clone());
        ty
    }

    /// An `if`, with each branch checked knowing what its condition settled.
    ///
    /// `wanted` is the type the whole expression has to produce, when there is
    /// one. Without it the branches are only compared against each other,
    /// which is enough for types and not enough for refinements.
    pub(super) fn check_if(
        &mut self,
        condition: &'a Expr,
        then_branch: &'a Block,
        else_branch: Option<&'a Expr>,
        wanted: Option<(Ty, Because)>,
    ) -> Ty {
        let condition_ty = self.infer(condition);
        self.assign(
            &condition_ty,
            &Ty::Bool,
            Some(condition),
            condition.span(),
            None,
        );

        // This is the other half of the Proven tier. A guard above a value is
        // the ordinary way anyone establishes a refinement, and it only counts
        // if the branch is checked while the fact is still in scope.
        let outer = self.facts.clone();
        self.facts = self.narrowed_by(condition, true);

        let then_ty = match &wanted {
            Some((expected, because)) => {
                self.check_block_against(then_branch, expected, because.clone())
            }
            None => self.check_block(then_branch),
        };
        let after_then = self.facts.clone();

        match else_branch {
            Some(else_branch) => {
                self.facts = self.narrowed_from(&outer, condition, false);
                let else_ty = match &wanted {
                    Some((expected, because)) => {
                        self.check_against(else_branch, expected, because.clone())
                    }
                    None => self.infer(else_branch),
                };
                let after_else = self.facts.clone();

                // Past the `if`, only what both branches agree on survives,
                // unless one of them cannot fall through.
                self.facts = match (then_ty.absorbs(), else_ty.absorbs()) {
                    (true, false) => after_else,
                    (false, true) => after_then,
                    _ => after_then.join(&after_else),
                };

                if then_ty.absorbs() {
                    else_ty
                } else {
                    // Already checked against what was wanted, so comparing
                    // the branches again would report one mistake twice.
                    if wanted.is_none() {
                        self.assign(
                            &else_ty,
                            &then_ty,
                            Some(else_branch),
                            else_branch.span(),
                            Some((None, then_branch.span, "the other branch".to_string())),
                        );
                    }
                    // The branch that knows more decides. Taking the first one
                    // meant `if c { kept } else { push(kept, one) }` reported
                    // whatever `kept` started as, so writing the unchanged case
                    // first gave a list of unknown and writing it second did
                    // not. Two spellings of one filter should not typecheck
                    // differently.
                    settled(&then_ty, &else_ty)
                }
            }
            None => {
                // A guard that leaves settles the condition for everything
                // below it: after `if n <= 0 { return .. }` the rest of the
                // body knows `n` is at least one.
                self.facts = if then_ty.absorbs() {
                    self.narrowed_from(&outer, condition, false)
                } else {
                    outer.clone()
                };
                // An `if` with no `else` produces `()` when the condition is
                // false, whatever its then-branch produces. Checking the
                // then-branch against what was wanted was not enough: a body
                // whose tail was `if b { 1 }` in a function returning `Int`
                // passed and returned `()` when `b` was false.
                match &wanted {
                    Some((expected, because)) => {
                        self.assign(&Ty::Unit, expected, None, then_branch.span, because.clone());
                    }
                    None => {
                        self.assign(&then_ty, &Ty::Unit, None, then_branch.span, None);
                    }
                }
                Ty::Unit
            }
        }
    }

    pub(super) fn check_block(&mut self, block: &'a Block) -> Ty {
        // A `return` anywhere at this level means the end of the block is not
        // reachable. Coarse, and enough to type a body that ends in `return`.
        let mut diverges = false;
        for stmt in &block.stmts {
            self.check_stmt(stmt);
            if matches!(stmt, Stmt::Return { .. } | Stmt::Abandon { .. }) {
                diverges = true;
            }
        }

        let ty = match &block.tail {
            Some(tail) => self.infer(tail),
            None if diverges => Ty::Never,
            None => Ty::Unit,
        };
        self.types.record_expr(block.span, ty.clone());
        ty
    }

    pub(super) fn check_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Let {
                pattern, ty, init, ..
            } => {
                let init_ty = self.infer(init);
                let bound = match ty {
                    Some(annotation) => {
                        let declared = self.lower_type(annotation);
                        self.assign(
                            &init_ty,
                            &declared,
                            Some(init),
                            init.span(),
                            Some((None, annotation.span(), "declared here".to_string())),
                        );
                        declared
                    }
                    None => init_ty,
                };
                self.bind_pattern(pattern, &bound);
                if !self.pattern_always_matches(pattern) {
                    self.emit(
                        Diagnostic::error(
                            codes::REFUTABLE_LET,
                            self.file,
                            pattern.span(),
                            "this pattern does not always match, and a `let` has no second arm",
                        )
                        .with_primary_label("this `let` pattern can fail")
                        .with_note(
                            "a record has one shape and can be taken apart here; a choice \
                             variant, a `Result`, a literal or a boolean needs `match`",
                        ),
                    );
                }

                // Naming a value should not lose what was known about it.
                // Without this, `let n = f()` throws away the contract the
                // call site just read, and every proof would have to be
                // written as one long expression.
                if let Pattern::Path { segments, .. } = pattern
                    && let [ident] = segments.as_slice()
                    && let Some(def) = self.def_of(ident)
                {
                    let range = self.range_of(init).meet(self.declared_range(def));
                    self.facts.set(def, range);
                }
            }
            Stmt::Assign {
                target,
                value,
                span,
            } => {
                let actual = self.infer(value);
                let Some(def) = self.def_of(target) else {
                    return;
                };

                let kind = self.resolutions.def(def).kind;
                if kind != DefKind::State {
                    let declared = self.resolutions.def(def).span;
                    let mut diagnostic = Diagnostic::error(
                        codes::NOT_ASSIGNABLE,
                        self.file,
                        *span,
                        format!("`{}` is a {}, not handler state", target.name, kind.describe()),
                    )
                    .with_primary_label("cannot be assigned to")
                    .with_secondary(declared, "declared here")
                    .with_note(
                        "handler state is the only mutable thing in Deed, which is what lets an empty effect row mean a function cannot change anything",
                    );
                    // Inside a walk this is almost always somebody building a
                    // value up, and the rule alone leaves them looking for a
                    // mutable name they will not find.
                    if let Some(item) = self.walking.last() {
                        diagnostic = diagnostic.with_note(format!(
                            "a `for` carries what it is building: \
                             `for {item} in ... with {name} = ... {{ ... }}`, and the value \
                             of the block is `{name}` on the next turn",
                            name = target.name
                        ));
                    }
                    self.emit(diagnostic);
                    return;
                }

                self.closed_over_state(target, def, "assigned to inside a closure");
                if self.in_closure > 0 {
                    return;
                }

                let declared = self.def_types.get(&def).cloned().unwrap_or(Ty::Unknown);
                let field_span = self.resolutions.def(def).span;
                self.assign(
                    &actual,
                    &declared,
                    Some(value),
                    value.span(),
                    Some((None, field_span, "the state it is assigned to".to_string())),
                );

                // What was known about the old value is not known about the new
                // one. Handler state is the only thing in the language that can
                // be assigned twice, so this is the only place a fact can
                // outlive what it was about, and it did: after
                // `if count > 0 { count = 0 }` the checker still believed
                // `count` was positive and proved refinements with it.
                let range = self.range_of(value).meet(self.declared_range(def));
                self.facts.set(def, range);
            }
            Stmt::Return { value, span } => {
                let actual = match value {
                    Some(value) => self.infer(value),
                    None => Ty::Unit,
                };
                if self.returns.is_empty() {
                    if let Some(what) = self.outside_function {
                        self.emit(
                            Diagnostic::error(
                                codes::RETURN_OUTSIDE_FUNCTION,
                                self.file,
                                *span,
                                format!("`return` has nothing to return from inside {what}"),
                            )
                            .with_primary_label("outside a function"),
                        );
                    }
                    return;
                }
                let value_span = value.as_ref().map(Expr::span).unwrap_or(*span);
                match self.returns.last().cloned() {
                    Some(ReturnSite::Function { ty, span: ret_span }) => {
                        self.assign(
                            &actual,
                            &ty,
                            value.as_ref(),
                            value_span,
                            Some((None, ret_span, "the declared return type".to_string())),
                        );
                    }
                    Some(ReturnSite::Closure {
                        returned: Some((ty, ret_span)),
                        ..
                    }) => {
                        self.assign(
                            &actual,
                            &ty,
                            value.as_ref(),
                            value_span,
                            Some((None, ret_span, "the closure's return type".to_string())),
                        );
                    }
                    Some(ReturnSite::Closure { returned: None, .. }) => {
                        // First `return` in this closure: this value is the
                        // closure's return type. Later returns are checked
                        // against it, and the body's tail is checked when the
                        // closure is finished.
                        if let Some(ReturnSite::Closure { returned, .. }) = self.returns.last_mut()
                        {
                            *returned = Some((actual, value_span));
                        }
                    }
                    None => {}
                }
            }
            Stmt::Assert { condition, .. } => {
                let ty = self.infer(condition);
                self.assign(&ty, &Ty::Bool, Some(condition), condition.span(), None);
            }
            // The claim is that evaluating this breaks a contract, so the type
            // of the value it would have produced is not the question and any
            // type is fine.
            //
            // What is checked here is turned off while it runs. A contract the
            // checker can see will be broken is this statement agreeing with
            // it, not a mistake, so `DEED4025` and a violated refinement are
            // both silent inside one. Nothing is recorded either: a
            // precondition that is meant to fail is not an obligation anybody
            // discharged.
            Stmt::Refuses { subject, .. } => {
                let outer = self.refuting;
                self.refuting = true;
                self.infer(subject);
                self.refuting = outer;
            }
            // `abandon` is a diverging statement, like `return`. No type to
            // check: it never produces a value and the block it lives in is
            // marked diverging by `check_block_against`.
            Stmt::Abandon { .. } => {}
            Stmt::Expr(expr) => {
                let ty = self.infer(expr);
                self.discarded(&ty, expr);
            }
        }
    }

    /// A statement that produces a value nobody reads.
    ///
    /// A block's value is its tail, so every other expression in it is there
    /// for what it does rather than for what it is. When it produces `()` that
    /// is the whole story. When it produces something else the value has
    /// nowhere to go, and the two ways to arrive here are both mistakes: a
    /// result that was meant to be looked at, or a line that was meant to
    /// belong to the one above it.
    ///
    /// The second one is why this is here. An expression ends at the end of a
    /// line, so `let a = 1` with `-2` under it is two statements rather than
    /// one, which is the honest reading and still leaves a line doing nothing.
    /// Saying so is the difference between a rule that is right and a rule
    /// that helps.
    ///
    /// A warning rather than an error, because `let _ = f()` is how you say
    /// you meant it and a program should not have to be rewritten to keep
    /// compiling. `Unknown` and `Never` say nothing: the first is a type the
    /// checker does not have and the second is an expression that never
    /// produced a value at all.
    ///
    /// `f()?` is exempt. The value it drops is the success case, and the case
    /// worth not losing is the error, which `?` returns rather than discards.
    /// A statement written as `?` is a statement about the failure, so the rest
    /// of it going nowhere is what it says.
    pub(super) fn discarded(&mut self, ty: &Ty, expr: &Expr) {
        if matches!(ty, Ty::Unit | Ty::Unknown | Ty::Never) || matches!(expr, Expr::Try { .. }) {
            return;
        }

        let found = self.types.describe(ty);
        let advice = if matches!(ty, Ty::Result(..)) {
            // Worth its own sentence. Dropping an `Int` wastes a line and
            // dropping a `Result` loses the failure, which is the thing the
            // type was carrying and the reason it is a `Result` at all.
            "the failure case goes with it; use `?`, a `match`, or `let _ = ...` if that is what you meant"
        } else {
            "write `let _ = ...` if that is what you meant"
        };

        self.emit(
            Diagnostic::warning(
                codes::DISCARDED_VALUE,
                self.file,
                expr.span(),
                format!("this produces {found} and nothing reads it"),
            )
            .with_primary_label("the value goes nowhere")
            .with_note(advice)
            // The first fix the type checker has ever carried, and it is not
            // the shape the others are. A type that does not fit has no
            // obvious repair, which is why there were none. This one has
            // exactly one mechanical answer, and it is still a guess, because
            // the other way to arrive here is a value that was supposed to be
            // read and `let _ =` would bury that. An editor offers it and
            // `deed fix` leaves it alone.
            .with_fix(
                "say the value is being dropped",
                Span::new(expr.span().start, expr.span().start),
                "let _ = ",
                Applicability::MaybeIncorrect,
            ),
        );
    }
}

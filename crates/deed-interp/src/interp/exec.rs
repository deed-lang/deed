use super::*;

impl<'a> Interp<'a> {
    pub(super) fn install(&mut self, expr: &'a Expr) -> Eval<()> {
        let (path, fields): (&Expr, &[FieldInit]) = match expr {
            Expr::StructLit { path, fields, .. } => (path, fields),
            other => (other, &[]),
        };

        let def = match path {
            Expr::Ident(ident) => self.def_of(ident),
            _ => None,
        };
        let Some(def) = def else {
            return Err(self.not_runnable(expr.span(), "this handler"));
        };

        // A handler from another module is installed here and runs there, so
        // the instance remembers where its operations live.
        let Some((home, handler_def, declaration)) = self.handler_at(def) else {
            return Err(self.not_runnable(expr.span(), "this handler"));
        };

        let mut state = Fields::new();
        for field in fields {
            let value = match &field.value {
                Some(value) => self.eval(value)?,
                None => self.read(&field.name)?,
            };
            state.insert(field.name.name.clone(), value);
        }

        for field in &declaration.state {
            if !state.contains_key(&field.name.name) {
                let handler = declaration.name.name.clone();
                let missing = field.name.name.clone();
                return Err(self.fail(
                    Diagnostic::error(
                        codes::NOT_RUNNABLE,
                        self.file(),
                        expr.span(),
                        format!("`{handler}` needs an initial value for `{missing}`"),
                    )
                    .with_primary_label("incomplete handler")
                    .with_secondary(field.span, "declared here"),
                ));
            }
        }

        // The effect a handler implements is named where the handler is
        // written, so it is resolved in that module.
        let there = &self.modules[home];
        let Some(effect) = there
            .resolutions
            .resolution(declaration.effect.span)
            .and_then(|effect| self.effect_id_in(home, effect))
        else {
            return Err(self.not_runnable(expr.span(), "this handler's effect"));
        };

        self.handlers.push(Instance {
            handler: handler_def,
            module: home,
            effect,
            state,
        });
        Ok(())
    }

    /// The handler a name refers to, wherever it was declared.
    pub(super) fn handler_at(&self, def: DefId) -> Option<(usize, DefId, &'a HandlerDecl)> {
        if self.kind_of(def) == DefKind::Handler {
            return Some((self.current, def, self.handler_decl(def)?));
        }
        if self.resolutions().import(def)?.kind != ExportKind::Handler {
            return None;
        }

        let module = self.resolutions().import_module(def)?;
        let index = *self.by_path.get(module)?;
        let name = &self.resolutions().def(def).name;
        let there = &self.modules[index];
        there
            .handler_decls
            .iter()
            .find(|(_, declaration)| declaration.name.name == *name)
            .map(|(id, declaration)| (index, *id, *declaration))
    }

    // -- statements --------------------------------------------------------

    pub(super) fn eval_block(&mut self, block: &'a Block) -> Eval<Value> {
        for stmt in &block.stmts {
            self.exec(stmt)?;
        }
        match &block.tail {
            Some(tail) => {
                // A block's last expression is where a function that is one
                // expression long spends all of its time, so a debugger that
                // only stopped at statements could not stop in `fn answer()
                // -> Int { 42 }` at all.
                self.watch(tail.span());
                self.eval(tail)
            }
            None => Ok(Value::Unit),
        }
    }

    /// Runs the `finally` block of each handler installed at or after `base`,
    /// in reverse order (most recently installed first).
    ///
    /// `finally` always runs, regardless of whether the body succeeded,
    /// returned early, or failed. This is what makes it safe for a handler
    /// to acquire a resource: whatever ends the `with` block, the `finally`
    /// block will release it.
    ///
    /// When the incoming result is already a `Fail`, that failure is kept.
    /// If the body did not fail but a `finally` block fails, that failure is
    /// returned. A resource the body could see but `finally` could not clean
    /// up is still a problem worth reporting.
    pub(super) fn run_finally_blocks(&mut self, base: usize, incoming: Eval<Value>) -> Eval<Value> {
        // Walk from the most recently installed handler back to `base`.
        let top = self.handlers.len();
        if base == top {
            return incoming;
        }

        // Whether the incoming outcome is already a hard failure. If it is,
        // any failure in a `finally` block is secondary and is dropped so the
        // original reason the body stopped is what the caller sees.
        let body_failed = matches!(incoming, Err(Signal::Fail(_)));

        let mut outcome = incoming;

        for index in (base..top).rev() {
            let home = self.handlers[index].module;
            let handler_def = self.handlers[index].handler;

            let Some(declaration) = self.modules[home].handler_decls.get(&handler_def).copied()
            else {
                continue;
            };
            let Some(finally) = &declaration.finally else {
                continue;
            };

            // Run the `finally` block in the handler's module with the
            // handler's state accessible. A fresh frame holds any bindings
            // made inside the block.
            let caller = self.current;
            self.current = home;
            self.frames.push(Frame::default());
            self.rows.push(RowFrame {
                handled: self.handlers.len(),
                handler: Some(index),
                promise: None,
            });
            self.inside_handler.push(index);

            let finally_result = self.eval_block(finally);

            self.inside_handler.pop();
            self.rows.pop();
            self.frames.pop();
            self.current = caller;

            // Keep the original failure; only replace a non-failing outcome
            // with a `finally` failure.
            if !body_failed && let Err(signal) = finally_result {
                outcome = Err(signal);
            }
        }

        outcome
    }

    pub(super) fn exec(&mut self, stmt: &'a Stmt) -> Eval<()> {
        self.watch(stmt.span());
        match stmt {
            Stmt::Let {
                pattern,
                ty: _,
                init,
                ..
            } => {
                let value = self.eval(init)?;
                self.bind(&value, pattern);
                Ok(())
            }

            Stmt::Assign { target, value, .. } => {
                let value = self.eval(value)?;
                let Some(def) = self.def_of(target) else {
                    return Err(self.not_runnable(target.span, "this assignment"));
                };
                let Some(index) = self.inside_handler.last().copied() else {
                    return Err(self.not_runnable(target.span, "assignment from outside a handler"));
                };
                let name = self.state_name(def);
                self.handlers[index].state.insert(name, value);
                Ok(())
            }

            Stmt::Return { value, .. } => {
                let value = match value {
                    Some(value) => self.eval(value)?,
                    None => Value::Unit,
                };
                Err(Signal::Return(value))
            }

            // `abandon` unwinds the computation unconditionally.
            //
            // The abandoned computation does not receive a return value from
            // the effect operation; instead the stack unwinds through cleanup
            // blocks on installed handlers. `assert refuses` cannot catch this
            // because DEED6011 is not a contract failure.
            Stmt::Abandon { span } => Err(self.fail(
                Diagnostic::error(
                    codes::ABANDONED,
                    self.file(),
                    *span,
                    "this computation was abandoned by its handler",
                )
                .with_primary_label("abandoned here"),
            )),

            Stmt::Assert { condition, span } => {
                if self.condition(condition)? {
                    return Ok(());
                }
                Err(self.assertion_failed(condition, *span))
            }

            // The one place anything is caught, and it catches one thing.
            //
            // A contract failure ends the run, which meant the `Guarded` tier
            // was the one thing a Deed test could not reach: a file of examples
            // showing a guard refusing something could not pass. Once
            // preconditions were read at the call site the checker refused the
            // file outright, so the better the checking got the further out of
            // reach the check itself went.
            //
            // Contracts only. Overflow, a missing handler and a run that went
            // too deep are not contracts and are not caught, because catching
            // them would be a `try` with a small vocabulary rather than a
            // statement about what a signature promised.
            Stmt::Refuses { subject, span } => match self.eval(subject) {
                Err(Signal::Fail(diagnostic)) if is_contract_failure(&diagnostic) => Ok(()),
                Err(other) => Err(other),
                Ok(value) => Err(self.fail(
                    Diagnostic::error(
                        codes::ASSERTION_FAILED,
                        self.file(),
                        *span,
                        format!("this was supposed to break a contract, and it produced {value}"),
                    )
                    .with_primary_label("nothing refused it")
                    .with_note(
                        "`assert refuses` passes when a `where` clause, an `ensures` clause or a refinement turns the value down, and nothing else counts",
                    ),
                )),
            },

            Stmt::Expr(expr) => {
                self.eval(expr)?;
                Ok(())
            }
        }
    }

    /// A failed assertion, with both sides shown when the condition compares
    /// two things. "assertion failed" on its own sends the reader back to run
    /// it again by hand, which is the round trip this whole design is about.
    pub(super) fn assertion_failed(&mut self, condition: &'a Expr, span: Span) -> Signal {
        let detail = match condition {
            Expr::Binary {
                op:
                    op @ (BinaryOp::Eq
                    | BinaryOp::Ne
                    | BinaryOp::Lt
                    | BinaryOp::Le
                    | BinaryOp::Gt
                    | BinaryOp::Ge),
                lhs,
                rhs,
                ..
            } => match (self.eval(lhs), self.eval(rhs)) {
                (Ok(left), Ok(right)) => Some(format!(
                    "left is {left}, right is {right}, and `{}` is false",
                    op.as_str()
                )),
                _ => None,
            },
            _ => None,
        };

        let mut diagnostic = Diagnostic::error(
            codes::ASSERTION_FAILED,
            self.file(),
            condition.span(),
            "this assertion is not true",
        )
        .with_primary_label("evaluated to false")
        .with_secondary(span, "in this assert");

        if let Some(detail) = detail {
            diagnostic = diagnostic.with_note(detail);
        }

        self.fail(diagnostic)
    }

    // -- patterns ----------------------------------------------------------

    pub(super) fn matches(&self, value: &Value, pattern: &Pattern) -> bool {
        match pattern {
            Pattern::Wildcard(_) => true,
            Pattern::Int { value: n, .. } => value.as_int() == Some(*n),
            Pattern::Bool { value: b, .. } => value.as_bool() == Some(*b),
            Pattern::Str { value: s, .. } => match value {
                Value::Str(actual) => &**actual == s.as_str(),
                _ => false,
            },
            Pattern::Path { segments, .. } => match segments.last() {
                Some(last) => match self.resolutions().resolution(last.span) {
                    Some(def) => match self.variant_id(def) {
                        Some(id) => match value {
                            Value::Variant(variant) => variant_is(variant, &id),
                            _ => false,
                        },
                        // A binding matches anything.
                        None => true,
                    },
                    None => true,
                },
                None => false,
            },
            Pattern::Record { path, fields, .. } => {
                let Some(last) = path.last() else {
                    return false;
                };
                let Some(def) = self.resolutions().resolution(last.span) else {
                    return false;
                };
                if let Some(id) = self.variant_id(def) {
                    let Value::Variant(variant) = value else {
                        return false;
                    };
                    if !variant_is(variant, &id) {
                        return false;
                    }
                    return fields.iter().all(|field| {
                        let Some(pattern) = &field.pattern else {
                            return true;
                        };
                        variant
                            .fields
                            .get(&field.name.name)
                            .is_some_and(|held| self.matches(held, pattern))
                    });
                }
                if self.kind_of(def) == DefKind::Record || self.imported_record(def) {
                    let Value::Record(held) = value else {
                        return false;
                    };
                    return fields.iter().all(|field| {
                        let Some(pattern) = &field.pattern else {
                            return true;
                        };
                        held.get(&field.name.name)
                            .is_some_and(|inner| self.matches(inner, pattern))
                    });
                }
                false
            }
            Pattern::Tuple { path, elements, .. } => match value {
                Value::Result { ok, value: inner } => match self.builtin_name(path) {
                    Some(name) => {
                        (name == "ok") == *ok
                            && elements.iter().all(|element| self.matches(inner, element))
                    }
                    None => false,
                },
                _ => false,
            },
            Pattern::OneOf { alternatives, .. } => alternatives
                .iter()
                .any(|alternative| self.matches(value, alternative)),
            Pattern::Error(_) => false,
        }
    }

    /// The prelude name a pattern head refers to, if it is one.
    pub(super) fn builtin_name(&self, path: &[Ident]) -> Option<String> {
        let last = path.last()?;
        let def = self.resolutions().resolution(last.span)?;
        (self.kind_of(def) == DefKind::Builtin).then(|| self.resolutions().def(def).name.clone())
    }

    pub(super) fn bind(&mut self, value: &Value, pattern: &Pattern) {
        match pattern {
            Pattern::Tuple { elements, .. } => {
                let Value::Result { value: inner, .. } = value else {
                    return;
                };
                let inner = (**inner).clone();
                for element in elements {
                    self.bind(&inner, element);
                }
            }
            Pattern::Path { segments, .. } => {
                if let Some(only) = segments.first()
                    && segments.len() == 1
                    && let Some(def) = self.def_of(only)
                    && self.kind_of(def) == DefKind::Local
                {
                    self.frame().insert(def, value.clone());
                }
            }
            Pattern::Record { fields, .. } => {
                // A record and a variant with fields are matched the same
                // way, and the pattern reads the same either way. Leaving the
                // record out meant `err(OverLimit { limit: hit })` bound
                // nothing when `OverLimit` was a record, and the name it did
                // not bind was found missing where it was used rather than
                // where it was written.
                let held: Option<&Fields> = match value {
                    Value::Variant(variant) => Some(&variant.fields),
                    Value::Record(fields) => Some(fields),
                    _ => None,
                };
                let Some(held) = held else {
                    return;
                };
                for field in fields {
                    let Some(inner) = held.get(&field.name.name).cloned() else {
                        continue;
                    };
                    match &field.pattern {
                        Some(pattern) => self.bind(&inner, pattern),
                        None => {
                            if let Some(def) = self.def_of(&field.name) {
                                self.frame().insert(def, inner);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

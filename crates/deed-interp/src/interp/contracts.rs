use super::*;

impl<'a> Interp<'a> {
    /// Evaluates every `old(...)` and snapshots handler state, before the
    /// preconditions and body get a chance to change anything.
    pub(super) fn capture_entry_state(
        &mut self,
        requires: &'a [Expr],
        ensures: &'a [Ensures],
    ) -> Eval<()> {
        let mut olds = HashMap::new();
        let mut targets = Vec::new();
        for clause in requires {
            collect_olds(clause, &mut targets);
        }
        for obligation in ensures {
            collect_olds(&obligation.condition, &mut targets);
        }

        self.olds.push(HashMap::new());
        for (span, inner) in targets {
            match self.eval(inner) {
                Ok(value) => {
                    olds.insert(span, value);
                }
                Err(signal) => {
                    self.olds.pop();
                    return Err(signal);
                }
            }
        }
        self.olds.pop();
        self.olds.push(olds);

        let mut states = HashMap::new();
        for instance in &self.handlers {
            states.insert(instance.effect.clone(), instance.state.clone());
        }
        self.entry_states.push(states);

        Ok(())
    }

    pub(super) fn check_ensures(
        &mut self,
        function: &'a FnDecl,
        value: &Value,
        call_span: Span,
        call_file: FileId,
    ) -> Eval<()> {
        // The outcome is whatever the function actually produced. A function
        // that does not return a `Result` cannot fail, so everything it does is
        // an `ok` outcome.
        let outcome = match value {
            Value::Result { ok: false, .. } => Outcome::Err,
            _ => Outcome::Ok,
        };

        for obligation in &function.contract.ensures {
            if obligation.outcome != outcome {
                continue;
            }

            // `result` is what the function produced: the success value for an
            // `ok` clause, the error value for an `err` one.
            if let Some(def) = deed_resolve::result_def(&obligation.condition, self.resolutions()) {
                let bound = match (value, outcome) {
                    (Value::Result { value, .. }, _) => (**value).clone(),
                    (other, _) => other.clone(),
                };
                self.frame().insert(def, bound);
            }

            if !self.condition(&obligation.condition)? {
                let name = function.sig.name.name.clone();
                let diagnostic = Diagnostic::error(
                    codes::POSTCONDITION_FAILED,
                    self.file(),
                    obligation.span,
                    format!("`{name}` did not keep this promise"),
                )
                .with_primary_label("postcondition not met")
                .with_note("a postcondition failure is a bug in the function, not in the caller")
                // The other direction: this is filed against the function,
                // because a broken promise is the function's bug, and the
                // call that caught it can be anywhere. For a library function
                // called from twenty places that label is the diagnosis.
                .with_secondary_in(call_file, call_span, "called from here");
                return Err(self.fail(diagnostic));
            }
        }
        Ok(())
    }

    /// The `Guarded` tier, actually guarding something.
    ///
    /// Reached from one place: after evaluating an expression the checker
    /// recorded an obligation for. Every way a refined value can come into
    /// existence goes through there, which is the point. The old arrangement
    /// checked arguments and annotated `let`s and nothing else, so a return
    /// value carried a warning and no check.
    pub(super) fn guard(&mut self, guard: Guard, value: &Value, span: Span) -> Eval<()> {
        let refinement = guard.refinement;
        let Some(predicate) = self.refinement(refinement) else {
            return Ok(());
        };

        // The obligation is about the number inside the `ok`, so that is what
        // has to satisfy the predicate. An `err` carries no such number and
        // there is nothing to check.
        let value = if guard.inside_ok {
            match value.ok_payload() {
                Some(payload) => payload,
                None => return Ok(()),
            }
        } else {
            value.clone()
        };

        // The predicate talks about `value`, which is not in scope anywhere
        // else, so it is bound here.
        let started = self.profile.as_ref().map(|_| Instant::now());
        let passes = self.eval_predicate(refinement, predicate, &value)?;
        if let Some(started) = started {
            self.add_contract_time(started.elapsed());
        }
        if passes {
            return Ok(());
        }

        let name = self.refinement_name(refinement);
        Err(self.fail(
            // The sentence names the rule and the label names the value. The
            // compiled backend stops on the same refinement with the same
            // sentence, and it has no way to write an arbitrary value into
            // one, so a value in the sentence would be a second dialect of
            // the same failure. It is worth more under the source line
            // anyway, which is where the expression it is about is.
            Diagnostic::error(
                codes::REFINEMENT_FAILED,
                self.file(),
                span,
                format!("this value does not satisfy `{name}`"),
            )
            .with_primary_label(format!("{value} violates the refinement"))
            .with_secondary(predicate.span(), "the predicate it has to satisfy")
            .with_note("the compiler could not prove this statically, so it is checked here"),
        ))
    }

    pub(super) fn refinement_name(&self, def: DefId) -> String {
        self.resolutions().def(def).name.clone()
    }

    /// Evaluates a refinement predicate with `value` standing for the thing
    /// being checked.
    ///
    /// The predicate is an ordinary expression and is evaluated as one, in a
    /// frame of its own holding nothing but `value`. It used to be walked by a
    /// small interpreter with its own idea of which operators exist, so
    /// `length(value) > 0` was unrunnable while `value > 0` was fine, for no
    /// reason anybody could have predicted from the language.
    pub(super) fn eval_predicate(
        &mut self,
        alias: DefId,
        predicate: &'a Expr,
        value: &Value,
    ) -> Eval<bool> {
        let mut frame = Frame::default();
        if let Some(subject) = self.subject(alias) {
            frame.insert(subject, value.clone());
        }

        self.frames.push(frame);
        let held = self.condition(predicate);
        self.frames.pop();
        held
    }

    // -- construction ------------------------------------------------------

    pub(super) fn build(
        &mut self,
        path: &'a Expr,
        fields: &'a [FieldInit],
        span: Span,
    ) -> Eval<Value> {
        let def = match path {
            Expr::Ident(ident) => self.def_of(ident),
            Expr::Field { name, .. } => self.resolutions().resolution(name.span),
            _ => None,
        };

        let mut values = Fields::new();
        for field in fields {
            let value = match &field.value {
                Some(value) => self.eval(value)?,
                None => self.read(&field.name)?,
            };
            values.insert(field.name.name.clone(), value);
        }

        match def.map(|def| (def, self.kind_of(def))) {
            Some((_, DefKind::Record)) => Ok(Value::record(values)),
            Some((def, _)) => match self.variant_id(def) {
                Some((origin, name)) => Ok(Value::variant(origin, name, values)),
                // A record from another module has no nominal identity at
                // runtime either way, since records already compare by their
                // contents alone.
                None if self.imported_record(def) => Ok(Value::record(values)),
                None => Err(self.not_runnable(span, "this literal")),
            },
            _ => Err(self.not_runnable(span, "this literal")),
        }
    }

    /// Whether an imported name is a record in the module it came from.
    pub(super) fn imported_record(&self, def: DefId) -> bool {
        self.resolutions()
            .import(def)
            .is_some_and(|export| export.kind == ExportKind::Record)
    }
}

use super::*;

impl<'a> Interp<'a> {
    pub(super) fn call_expr(
        &mut self,
        callee: &'a Expr,
        args: &'a [Expr],
        span: Span,
    ) -> Eval<Value> {
        let def = match callee {
            Expr::Ident(ident) => self.def_of(ident),
            Expr::Field { name, .. } => self.resolutions().resolution(name.span),
            _ => None,
        };
        let named = def.and_then(|def| self.called_by_name(def).map(|kind| (def, kind)));

        // Nothing here is called by name, so the callee is a value and a value
        // can be a call of its own. It is evaluated before the arguments, in
        // the order the two are written; on every path below the callee is a
        // name and is never evaluated at all, so this is the only call whose
        // order can be observed.
        let Some((def, kind)) = named else {
            let target = self.eval(callee)?;
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push((self.eval(arg)?, arg.span()));
            }
            return self.call_value(target, values, span, callee.span());
        };

        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            values.push((self.eval(arg)?, arg.span()));
        }

        match kind {
            Called::Function => {
                let Some(function) = self.function(def) else {
                    return Err(self.not_runnable(callee.span(), "this call"));
                };
                let here = self.file();
                self.call(function, values, span, here, None)
            }
            Called::Operation => self.dispatch(def, values, span),
            Called::Builtin => {
                let name = self.resolutions().def(def).name.clone();
                let carried = values.first().map(|(value, _)| value.clone());
                match (name.as_str(), carried) {
                    ("ok", Some(value)) => Ok(Value::ok(value)),
                    ("err", Some(value)) => Ok(Value::err(value)),
                    // Characters, not bytes. A length that counted bytes would
                    // make `length("é")` two, and a refinement written against
                    // it would mean something different depending on which
                    // letters happened to be in the string.
                    ("length", Some(Value::Str(text))) => {
                        Ok(Value::Int(text.chars().count() as i64))
                    }
                    ("length", Some(Value::List(elements))) => {
                        Ok(Value::Int(elements.len() as i64))
                    }
                    // What a value is made of, in the order `==` reads it.
                    ("hash", Some(value)) => match hash_of(&value) {
                        Some(hash) => Ok(Value::Int(hash)),
                        None => Err(self.not_runnable(callee.span(), "hashing this")),
                    },
                    // An index nobody promised is there. Nothing in this
                    // language stops a program, so it comes back as an error
                    // value and the caller has to say what to do about it.
                    ("at", Some(Value::List(elements))) => {
                        let index = values.get(1).and_then(|(value, _)| value.as_int());
                        let found = index
                            .filter(|index| *index >= 0)
                            .and_then(|index| elements.get(index as usize));
                        Ok(match found {
                            Some(value) => Value::ok(value.clone()),
                            None => Value::err(Value::str(format!(
                                "index {} is outside a list of {}",
                                index.unwrap_or(0),
                                elements.len()
                            ))),
                        })
                    }
                    ("push", Some(Value::List(elements))) => {
                        let Some((value, _)) = values.get(1) else {
                            return Err(self.not_runnable(callee.span(), "this call"));
                        };
                        let mut extended = (*elements).clone();
                        extended.push(value.clone());
                        Ok(Value::list(extended))
                    }
                    // Having something a number of times, which a `for` cannot
                    // give because a `for` needs a list before it starts.
                    //
                    // A count of zero or less is the empty list rather than a
                    // refusal. The call this exists for is
                    // `repeat(" ", width - length(text))`, which goes negative
                    // exactly when the text is already wider than the column,
                    // and what it means there is no padding.
                    ("repeat", Some(value)) => {
                        let Some(count) = values.get(1).and_then(|(value, _)| value.as_int())
                        else {
                            return Err(self.not_runnable(callee.span(), "this call"));
                        };
                        let count = usize::try_from(count).unwrap_or(0);
                        Ok(Value::list(vec![value; count]))
                    }
                    ("split", Some(Value::Str(text))) => {
                        let Some((Value::Str(separator), _)) = values.get(1) else {
                            return Err(self.not_runnable(callee.span(), "this call"));
                        };
                        Ok(Value::list(split(&text, separator)))
                    }
                    ("join", Some(Value::List(elements))) => {
                        let Some((Value::Str(separator), _)) = values.get(1) else {
                            return Err(self.not_runnable(callee.span(), "this call"));
                        };
                        let mut text = String::new();
                        for (index, element) in elements.iter().enumerate() {
                            let Value::Str(piece) = element else {
                                return Err(self.not_runnable(callee.span(), "this call"));
                            };
                            if index > 0 {
                                text.push_str(separator);
                            }
                            text.push_str(piece);
                        }
                        Ok(Value::str(text))
                    }
                    ("to_string", Some(Value::Int(number))) => Ok(Value::str(number.to_string())),
                    // Space, tab, carriage return and newline, and not the
                    // Unicode whitespace table. That is a large amount of
                    // behaviour to hide behind a four letter name, and it
                    // would make what this does depend on a table nobody
                    // reading the signature can see.
                    ("trim", Some(Value::Str(text))) => {
                        Ok(Value::str(text.trim_matches(WHITESPACE)))
                    }
                    // The twenty-six letters and nothing else, for the reason
                    // `trim` gives above: deciding what an uppercase letter is
                    // in general needs a table, and a name this short may not
                    // depend on one a reader cannot see. Every other character
                    // comes back as it went in, so text in a script with no
                    // case survives rather than being mangled by a rule that
                    // was not written for it.
                    ("upper", Some(Value::Str(text))) => Ok(Value::str(text.to_ascii_uppercase())),
                    ("lower", Some(Value::Str(text))) => Ok(Value::str(text.to_ascii_lowercase())),
                    // Text that is not a number is not a mistake in the
                    // caller: it usually came from a file or an argument, and
                    // deciding what to do about it is the caller's job.
                    ("to_int", Some(Value::Str(text))) => Ok(match text.parse::<i64>() {
                        Ok(number) => Value::ok(Value::Int(number)),
                        Err(_) => Value::err(Value::str(format!("`{text}` is not a number"))),
                    }),
                    _ => Err(self.not_runnable(callee.span(), "this call")),
                }
            }
            // The body lives in another module and so do its names, so the
            // call runs with that module current. Reading the callee's names
            // out of the caller's scope would be a class of bug that does not
            // announce itself.
            Called::Imported => {
                let here = self.file();
                match self.imported_function(def) {
                    Some((module, function)) => {
                        let caller = self.current;
                        self.current = module;
                        let result = self.call(function, values, span, here, None);
                        self.current = caller;
                        result
                    }
                    None => Err(self.no_code_for(here, callee.span(), def)),
                }
            }
        }
    }

    /// Which of the four ways of being called by name this declaration is, if
    /// it is one of them.
    pub(super) fn called_by_name(&self, def: DefId) -> Option<Called> {
        match self.kind_of(def) {
            DefKind::Function => Some(Called::Function),
            DefKind::EffectOp => Some(Called::Operation),
            DefKind::Builtin => Some(Called::Builtin),
            DefKind::Import => Some(Called::Imported),
            _ => None,
        }
    }

    /// Calls whatever the callee produced, when it was not the name of
    /// anything callable.
    ///
    /// A closure and a function handed over as a value are values rather than
    /// declarations, so this is about what the callee evaluated to. It used to
    /// be about bare names alone, and a call written any other way was refused:
    /// `held.step(2)` and `chooser()(2)` both failed, while binding the very
    /// same value to a name on the line above and calling that one ran.
    pub(super) fn call_value(
        &mut self,
        target: Value,
        values: Vec<(Value, Span)>,
        span: Span,
        callee: Span,
    ) -> Eval<Value> {
        match target {
            Value::Closure(closure) => self.call_closure(&closure, values, span),
            // Through the same path a written-out call takes, so its contract
            // is checked rather than skipped by having been passed rather than
            // named.
            Value::Function { module, def } => {
                self.call_declared(module, def, values, span, callee)
            }
            _ => Err(self.not_runnable(callee, "this call")),
        }
    }

    /// Calls a function that was handed over as a value.
    ///
    /// The module is part of what was handed over, because a definition is an
    /// index into one module's table and reading the callee's names out of the
    /// caller's scope is a class of bug that does not announce itself.
    ///
    /// Nothing reaches the refusals below, which want a function value whose
    /// definition is an import with no body behind it, so swapping the file
    /// they are filed against leaves every test green. The caller's file is
    /// still threaded through rather than read off `self`, because it is the
    /// same rule as the one [`Interp::call_body`] is held to, and a site that
    /// only has to be right sometimes is a site that stops being right.
    pub(super) fn call_declared(
        &mut self,
        module: usize,
        def: DefId,
        args: Vec<(Value, Span)>,
        span: Span,
        callee_span: Span,
    ) -> Eval<Value> {
        let caller = self.current;
        let here = self.file();
        self.current = module;

        // Every span in the failures below is the caller's, so the caller's
        // module goes back on the front before one is built. `self.file()` is
        // whatever is current, and a diagnostic filed against the callee with
        // the caller's byte offsets underlines a line in the wrong file.
        let result = match self.kind_of(def) {
            DefKind::Function => match self.function(def) {
                Some(function) => self.call(function, args, span, here, None),
                None => {
                    self.current = caller;
                    Err(self.not_runnable(callee_span, "this call"))
                }
            },
            DefKind::Import => match self.imported_function(def) {
                Some((module, function)) => {
                    self.current = module;
                    self.call(function, args, span, here, None)
                }
                None => Err(self.no_code_for(here, callee_span, def)),
            },
            _ => {
                self.current = caller;
                Err(self.not_runnable(callee_span, "this call"))
            }
        };

        self.current = caller;
        result
    }

    /// Calls a function by the module that declares it and its name there.
    ///
    /// The one caller is a bound operator, which reaches a function nothing
    /// imported: there is no definition here to call it through, and the pair
    /// is what the checker could hand over.
    pub(super) fn call_named(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<(Value, Span)>,
        span: Span,
    ) -> Eval<Value> {
        let here = self.file();
        let Some(index) = self.by_path.get(module).copied() else {
            return Err(self.not_runnable(span, &format!("an operator declared in `{module}`")));
        };
        let there = &self.modules[index];
        let found = there
            .functions
            .iter()
            .find(|(id, _)| there.resolutions.def(**id).name == function)
            .map(|(_, declaration)| *declaration);
        let Some(declaration) = found else {
            return Err(self.not_runnable(span, &format!("`{function}` in `{module}`")));
        };

        let caller = self.current;
        self.current = index;
        let result = self.call(declaration, args, span, here, None);
        self.current = caller;
        result
    }

    pub(super) fn dispatch(
        &mut self,
        operation: DefId,
        args: Vec<(Value, Span)>,
        span: Span,
    ) -> Eval<Value> {
        let name = self.resolutions().def(operation).name.clone();
        let Some(effect) = self.resolutions().def(operation).parent else {
            return Err(self.not_runnable(span, "this effect operation"));
        };

        // The built-in effect has no handler to install, because the handler is
        // the outside world. Which part of it is decided by the capability that
        // was passed in, not by anything in scope.
        if self.resolutions().builtin("Io") == Some(effect) {
            self.hold_to_row(effect, &name, None, span)?;
            return self.perform_io(&name, &args, span);
        }

        let effect_name = self.resolutions().def(effect).name.clone();
        let id = self.effect_id(effect);
        let Some(index) = id
            .as_ref()
            .and_then(|id| self.handlers.iter().rposition(|found| found.effect == *id))
        else {
            if let Some(id) = &id
                && self.reaches_the_boundary(id, &name)
            {
                return Err(self.fail(
                    Diagnostic::error(
                        codes::NO_HANDLER,
                        self.file(),
                        span,
                        format!("`{effect_name}.{name}` is in `main`'s row, so the host answers it"),
                    )
                    .with_primary_label("nothing here answers this")
                    .with_note(format!(
                        "an effect that reaches `main` is the program's boundary, and `deed build` turns it into `import deed:{}.{name}` in the component's world",
                        effect_name.to_lowercase()
                    ))
                    .with_note(
                        "`deed run` is not a host and installs nothing, so either give the component to one, or handle the effect inside the program with a `with` block",
                    ),
                ));
            }
            return Err(self.fail(
                Diagnostic::error(
                    codes::NO_HANDLER,
                    self.file(),
                    span,
                    format!("no handler is installed for `{effect_name}`"),
                )
                .with_primary_label("nothing can perform this")
                .with_note("wrap the call in a `with` block naming a handler for the effect"),
            ));
        };

        let handler_def = self.handlers[index].handler;
        let home = self.handlers[index].module;
        self.hold_to_row(effect, &name, Some(index), span)?;
        let Some(declaration) = self.modules[home].handler_decls.get(&handler_def).copied() else {
            return Err(self.not_runnable(span, "this handler"));
        };
        let Some(operation_decl) = declaration
            .operations
            .iter()
            .find(|candidate| candidate.sig.name.name == name)
        else {
            // Unreachable from a file that checked, since DEED4029 refuses a
            // handler that leaves an operation out. Kept, and pointed at the
            // compiler rather than the program for the same reason DEED6010
            // is: the file was accepted, so a gap reaching here means the
            // check that accepted it was wrong.
            let handler_name = declaration.name.name.clone();
            return Err(self.fail(
                Diagnostic::error(
                    codes::NO_HANDLER,
                    self.file(),
                    span,
                    format!("the handler `{handler_name}` does not implement `{name}`"),
                )
                .with_primary_label("not implemented")
                .with_secondary(declaration.name.span, "this handler")
                .with_note(
                    "a handler has to implement every operation its effect declares, and this file was accepted, so this is a hole in the type checker rather than a mistake in the program; please report it",
                ),
            ));
        };

        let caller = self.current;
        let here = self.file();
        self.current = home;
        let result = self.call(operation_decl, args, span, here, Some(index));
        self.current = caller;
        result
    }
}

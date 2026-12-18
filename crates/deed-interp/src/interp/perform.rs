use super::*;

impl<'a> Interp<'a> {
    /// Performs a built-in operation.
    ///
    /// Every one of these takes the capability it acts on as its first
    /// argument, so a function that was not handed one cannot reach the
    /// outside world. Two of them, `open` and `make`, hand one back, and the
    /// rule that keeps the mechanism honest is not that a capability cannot be
    /// produced but that what comes back reaches strictly less than what went
    /// in. Nothing widens. `crates/deed-driver/tests/capabilities.rs` tests
    /// that for both, and `deed_typeck::io_signatures` is where the set of two
    /// is counted.
    pub(super) fn perform_io(
        &mut self,
        name: &str,
        args: &[(Value, Span)],
        span: Span,
    ) -> Eval<Value> {
        let capability = match args.first() {
            Some((Value::Capability(capability), _)) => capability.clone(),
            _ => {
                return Err(self.not_runnable(span, "an `Io` operation with no capability"));
            }
        };

        match (name, capability) {
            ("write", Capability::Console) => {
                let line = match args.get(1) {
                    Some((Value::Str(text), _)) => text.to_string(),
                    Some((other, _)) => other.to_string(),
                    None => String::new(),
                };
                self.output.push(line);
                Ok(Value::Unit)
            }
            // Reading from the console rather than writing to it. The same
            // capability and a separate entry in the row, which is the split
            // `read` and `save` make about a `Dir`: holding the console says
            // nothing about which direction a function may go, and a program
            // that reads what somebody typed behaves differently depending on
            // it, which is worth writing down in the signature.
            //
            // The line comes back without its terminator, and without a
            // carriage return in front of it, because which of those a line
            // ends with is a fact about the machine the input was typed on and
            // not about the program reading it.
            //
            // Running out is `err` rather than an empty string. A program that
            // cannot tell "somebody typed nothing" from "there is nothing left
            // to type" is a program that loops forever on the second one, and
            // an empty line is a real answer that has to stay one.
            ("line", Capability::Console) => Ok(match self.input.get(self.read_lines) {
                Some(line) => {
                    self.read_lines += 1;
                    Value::ok(Value::Str(Rc::clone(line)))
                }
                None => Value::err(Value::str("there is no more input")),
            }),
            // A monotonic count of milliseconds. Wall clock time would make
            // every run different, and P8 says the default is deterministic.
            ("now", Capability::Clock) => {
                self.ticks += 1;
                Ok(Value::Int(self.ticks))
            } // The machine's clock, in milliseconds since 1970. Separate from
            // `now` for the same reason `save` is separate from `read`: the
            // capability says which resource, the row says what is being done
            // to it, and the difference here is whether the program can give
            // the same answer twice.
            //
            // Negative before 1970 rather than an error. A clock set that far
            // back is a machine that is wrong, and the honest number for it is
            // a negative one; refusing to answer would be the operation
            // deciding it knows better than the machine it was asked about.
            ("epoch", Capability::Clock) => {
                let now = std::time::SystemTime::now();
                let millis = match now.duration_since(std::time::UNIX_EPOCH) {
                    Ok(since) => since.as_millis() as i64,
                    Err(before) => -(before.duration().as_millis() as i64),
                };
                Ok(Value::Int(millis))
            }
            // Data rather than authority, which is why it hands back a list
            // instead of something opaque. It takes the root capability all
            // the same, so a function that wants the arguments has to have
            // been handed everything, and everything below `main` gets the
            // values passed down like any other input.
            ("args", Capability::System) => Ok(Value::list(
                self.arguments
                    .iter()
                    .map(|argument| Value::Str(Rc::clone(argument)))
                    .collect(),
            )),
            // One variable, and only the ones this run was told to hand over.
            // An environment is whatever the machine was carrying and it
            // routinely carries credentials, so the runner grants names rather
            // than the whole of it, and a name nobody granted reads as absent.
            //
            // Absent and empty are told apart the way they are for a line:
            // a variable set to nothing is something somebody set.
            ("env", Capability::System) => {
                let wanted = self.io_name(args.get(1), span)?;
                Ok(
                    match self
                        .environment
                        .iter()
                        .find(|(name, _)| **name == *wanted)
                        .map(|(_, value)| Rc::clone(value))
                    {
                        Some(value) => Value::ok(Value::Str(value)),
                        None => Value::err(Value::str(format!(
                            "`{wanted}` was not granted to this program"
                        ))),
                    },
                )
            }
            // Enumerating rather than naming. A `Dir` plus `read` lets a
            // program read the file somebody told it about; a `Dir` plus
            // `list` lets it find out what is there, which is strictly more
            // and is why it is a separate entry in the row rather than
            // something `read` happens to allow.
            //
            // Files only, and sorted. Sorted because a caller that depends on
            // the order the filesystem felt like today is a caller with a bug
            // that appears on somebody else's machine. Files only because a
            // list holding two kinds of thing with no way to tell them apart
            // is the sort of thing that turns into a bug in the caller, and
            // nothing has yet needed to discover a subdirectory.
            ("list", Capability::Dir(root)) => Ok(match std::fs::read_dir(&*root) {
                Ok(entries) => {
                    let mut names: Vec<String> = entries
                        .filter_map(|entry| {
                            let entry = entry.ok()?;
                            entry.file_type().ok()?.is_file().then_some(())?;
                            entry.file_name().into_string().ok()
                        })
                        .collect();
                    names.sort();
                    Value::ok(Value::list(names.into_iter().map(Value::str).collect()))
                }
                Err(error) => Value::err(Value::str(format!("{error}"))),
            }),
            // Narrowing. The `Dir` that comes back reaches strictly less than
            // the one that went in, and there is no operation that goes the
            // other way, so authority only ever shrinks on the way down.
            ("open", Capability::Dir(root)) => {
                let name_arg = self.io_name(args.get(1), span)?;
                Ok(match sandbox::resolve(&root, &name_arg) {
                    Ok(path) if path.is_dir() => {
                        Value::ok(Value::Capability(Capability::Dir(Rc::from(path))))
                    }
                    Ok(_) => Value::err(Value::str(format!("`{name_arg}` is not a directory"))),
                    Err(refused) => Value::err(Value::str(refused.message(&name_arg))),
                })
            }
            ("read", Capability::Dir(root)) => {
                let name_arg = self.io_name(args.get(1), span)?;
                Ok(match sandbox::resolve(&root, &name_arg) {
                    Ok(path) => match std::fs::read_to_string(&path) {
                        Ok(text) => Value::ok(Value::str(text)),
                        Err(error) => Value::err(Value::str(format!("`{name_arg}`: {error}"))),
                    },
                    Err(refused) => Value::err(Value::str(refused.message(&name_arg))),
                })
            }
            // Writing goes through the same rules about names as reading, and
            // through a resolver that allows a file which is not there yet
            // without allowing one that is somewhere else.
            ("save", Capability::Dir(root)) => {
                let name_arg = self.io_name(args.get(1), span)?;
                let contents = match args.get(2) {
                    Some((Value::Str(text), _)) => text.to_string(),
                    Some((other, at)) => {
                        return Err(self.not_runnable(
                            *at,
                            &format!("a file's contents that are {}", other.describe()),
                        ));
                    }
                    None => return Err(self.not_runnable(span, "a save with nothing to save")),
                };
                Ok(match sandbox::resolve_new(&root, &name_arg) {
                    Ok(path) => match std::fs::write(&path, contents) {
                        Ok(()) => Value::ok(Value::Unit),
                        Err(error) => Value::err(Value::str(format!("`{name_arg}`: {error}"))),
                    },
                    Err(refused) => Value::err(Value::str(refused.message(&name_arg))),
                })
            }
            // Destroying rather than replacing, which is why it is its own
            // entry in the row and not something `save` happens to allow. A
            // program that writes the wrong bytes can be put back from what it
            // overwrote; one that deletes the wrong file cannot be put back
            // from anything.
            //
            // Files only, like `list`. Removing a directory is a different
            // operation with a different blast radius and nothing here wants
            // it. A name that is not there is an error rather than a success,
            // because "it was already gone" and "I removed it" are different
            // answers.
            //
            // `resolve` rather than `resolve_new`: the file has to be there,
            // and a symlink pointing out of the directory is refused rather
            // than followed out of it.
            ("remove", Capability::Dir(root)) => {
                let name_arg = self.io_name(args.get(1), span)?;
                Ok(match sandbox::resolve(&root, &name_arg) {
                    Ok(path) if path.is_dir() => {
                        Value::err(Value::str(format!("`{name_arg}` is a directory")))
                    }
                    Ok(path) => match std::fs::remove_file(&path) {
                        Ok(()) => Value::ok(Value::Unit),
                        Err(error) => Value::err(Value::str(format!("`{name_arg}`: {error}"))),
                    },
                    Err(refused) => Value::err(Value::str(refused.message(&name_arg))),
                })
            }
            // Making a place rather than putting something in one, which is
            // why the answer is a `Dir` and not a `()`. The one it hands back
            // is rooted inside the one it was given, so authority still only
            // shrinks: this is `open` on a directory that did not exist yet.
            //
            // Nothing may already be at the name, file or directory. "I made
            // it" and "it was already there" are different answers, and a
            // program that cannot tell them apart has a bug waiting, which is
            // the same reason a missing file is an error for `remove`.
            //
            // `resolve_new` because the name is not supposed to exist, and it
            // is the resolver that refuses a symlink sitting there pointing
            // out of the directory rather than following it.
            ("make", Capability::Dir(root)) => {
                let name_arg = self.io_name(args.get(1), span)?;
                Ok(match sandbox::resolve_new(&root, &name_arg) {
                    Ok(path) if path.exists() => {
                        Value::err(Value::str(format!("`{name_arg}` is already there")))
                    }
                    Ok(path) => match std::fs::create_dir(&path) {
                        Ok(()) => match sandbox::root(&path) {
                            Ok(made) => {
                                Value::ok(Value::Capability(Capability::Dir(Rc::from(made))))
                            }
                            Err(refused) => Value::err(Value::str(refused.message(&name_arg))),
                        },
                        Err(error) => Value::err(Value::str(format!("`{name_arg}`: {error}"))),
                    },
                    Err(refused) => Value::err(Value::str(refused.message(&name_arg))),
                })
            }
            // `open` on the other resource, and the one that has to hold for
            // the same reason: what comes back reaches a subset of what went
            // in, never more. Asking for a host this `Net` did not already
            // reach is refused rather than granted, so this cannot be used to
            // widen one, and `crates/deed-rt/src/reach.rs` is where that is
            // decided for every runtime rather than for this one.
            ("reach", Capability::Net(reach)) => {
                let host = self.io_name(args.get(1), span)?;
                Ok(match reach::narrow(&reach, &host) {
                    Ok(narrowed) => {
                        Value::ok(Value::Capability(Capability::Net(Rc::new(narrowed))))
                    }
                    Err(refused) => Value::err(Value::str(refused.message(&host))),
                })
            }
            // Asking a question of the other end. A status other than success
            // is an answer rather than an error: whether a 404 is a problem is
            // the caller's question and this cannot know, so the status is put
            // in front of the body and the program decides.
            ("fetch", Capability::Net(reach)) => {
                let url = self.io_name(args.get(1), span)?;
                Ok(Self::over_the_network(&reach, &url, "GET", None))
            }
            // Sending something that may change what is on the other end.
            // Separate from `fetch` in the row for the reason `save` is
            // separate from `read`.
            ("send", Capability::Net(reach)) => {
                let url = self.io_name(args.get(1), span)?;
                let body = self.io_name(args.get(2), span)?;
                Ok(Self::over_the_network(&reach, &url, "POST", Some(&body)))
            }
            (_, held) => Err(self.fail(
                Diagnostic::error(
                    codes::NO_HANDLER,
                    self.file(),
                    span,
                    format!("`Io.{name}` cannot be performed with a `{}`", held.name()),
                )
                .with_primary_label("wrong capability")
                .with_note("each operation acts on the kind of capability it was given"),
            )),
        }
    }

    /// The string argument of an `Io` operation: a filename, a host, a URL or
    /// a body.
    pub(super) fn io_name(&self, arg: Option<&(Value, Span)>, span: Span) -> Eval<String> {
        match arg {
            Some((Value::Str(text), _)) => Ok(text.to_string()),
            Some((other, at)) => Err(self.not_runnable(
                *at,
                &format!(
                    "an `Io` operation given {} where it wants text",
                    other.describe()
                ),
            )),
            None => Err(self.not_runnable(span, "an `Io` operation with an argument missing")),
        }
    }

    /// One request, and the answer as a `Result`.
    ///
    /// The rule itself is `deed_rt::http::over_the_network`, where both
    /// engines read it. This is the part that is about `Value`.
    pub(super) fn over_the_network(
        reach: &Reach,
        url: &str,
        method: &str,
        body: Option<&str>,
    ) -> Value {
        match deed_rt::http::over_the_network(reach, url, method, body) {
            Ok(text) => Value::ok(Value::str(text)),
            Err(why) => Value::err(Value::str(why)),
        }
    }

    /// Calls a closure, in the frame it was written in.
    ///
    /// No contract, because a closure cannot carry one, and no effect
    /// discharge, because the effects were already charged to the function
    /// that wrote it. That is a conservative rule rather than the right one:
    /// the right one puts the row in the closure's type and charges the call
    /// site, and it is still an open question in design/03-effects.md.
    pub(super) fn call_closure(
        &mut self,
        closure: &ClosureValue,
        args: Vec<(Value, Span)>,
        span: Span,
    ) -> Eval<Value> {
        // Before the module switch below. `span` is the call, which was
        // written here, and once `self.current` is the closure's module
        // `self.file()` is a different file for the same bytes.
        //
        // Unlike the same fix on [`Interp::call`], nothing can currently see
        // the difference, and it is worth saying why rather than leaving the
        // next reader to wonder. A closure cannot name itself, so a recursion
        // through one has to fetch it again at every turn, and that fetch is a
        // call one frame deeper than the closure call it feeds. The depth
        // limit therefore always trips on the fetch first. The two paths say
        // the same thing anyway, because the one that says something else is
        // the one that will be wrong when a closure can be reached without a
        // call in front of it.
        let call_file = self.file();

        let Some(&Closure {
            module,
            params,
            body,
        }) = self.closures.get(closure.code)
        else {
            return Err(self.not_runnable(span, "a closure the interpreter lost track of"));
        };

        if args.len() != params.len() {
            return Err(self.not_runnable(span, "a closure called with the wrong arity"));
        }

        let mut frame = closure.captured.clone();
        for (param, (value, _)) in params.iter().zip(&args) {
            if let Some(def) = self.modules[module].resolutions.resolution(param.name.span) {
                frame.insert(def, value.clone());
            }
        }

        let caller = self.current;
        self.current = module;
        self.frames.push(frame);
        let result = self
            .too_deep(call_file, span)
            .and_then(|()| self.eval(body));
        self.frames.pop();
        self.current = caller;
        // A `return` inside the closure returns from the closure, not from
        // whichever function happens to be evaluating the call. Letting the
        // signal escape turned `let y = g(); y + 100` into the outer function
        // returning the closure's value, which a compiled build did not do.
        match result {
            Ok(value) | Err(Signal::Return(value)) => Ok(value),
            Err(other) => Err(other),
        }
    }

    pub(super) fn call(
        &mut self,
        function: &'a FnDecl,
        args: Vec<(Value, Span)>,
        call_span: Span,
        call_file: FileId,
        handler: Option<usize>,
    ) -> Eval<Value> {
        let profile_call = self.enter_profiled_call(function);
        let plan = self.plan_of(function);

        let mut frame = Frame::default();
        for (def, (value, _)) in plan.params.iter().zip(&args) {
            if let Some(def) = def {
                frame.insert(*def, value.clone());
            }
        }

        self.frames.push(frame);
        if self.watcher.is_some() {
            self.calls.push(CallRecord {
                function: function.sig.name.name.clone(),
                module: self.current,
                file: call_file,
                span: call_span,
                frame: self.frames.len() - 1,
            });
        }
        self.rows.push(RowFrame {
            handled: self.handlers.len(),
            handler,
            promise: plan.promise.clone(),
        });
        if let Some(handler) = handler {
            self.inside_handler.push(handler);
        }

        let result = self
            .too_deep(call_file, call_span)
            .and_then(|()| self.call_body(function, call_span, call_file, plan.captures));

        if handler.is_some() {
            self.inside_handler.pop();
        }
        self.rows.pop();
        if self.watcher.is_some() {
            self.calls.pop();
        }
        self.frames.pop();
        self.finish_profiled_call(profile_call, handler.is_some());
        result
    }

    /// What a call to `function` needs, worked out once and kept.
    pub(super) fn plan_of(&mut self, function: &'a FnDecl) -> Rc<CallPlan> {
        let span = function.sig.name.span;
        if let Some(plan) = self.code().plans.get(&span) {
            return Rc::clone(plan);
        }

        let resolutions = self.resolutions();
        let plan = Rc::new(CallPlan {
            params: function
                .sig
                .params
                .iter()
                .map(|param| resolutions.resolution(param.name.span))
                .collect(),
            promise: self.promise_of(function).map(Rc::new),
            captures: !function.contract.ensures.is_empty()
                || function.contract.requires.iter().any(mentions_entry_state),
        });

        let current = self.current;
        self.modules[current].plans.insert(span, Rc::clone(&plan));
        plan
    }

    /// Whether this operation is one the entry point's row hands to the host.
    ///
    /// Asked of the row `main` wrote rather than of the frames on the stack:
    /// the question is what the program admits to at its boundary, and that is
    /// a property of one declaration. A run with no entry point, which is what
    /// running a test is, answers no.
    ///
    /// The same predicate [`Interp::check_row`] holds every active call to,
    /// rather than a second copy of it. Two copies of "does this row admit
    /// this" would be two chances to disagree about a row.
    pub(super) fn reaches_the_boundary(&self, effect: &Origin, operation: &str) -> bool {
        self.entry
            .as_ref()
            .is_some_and(|entry| entry.covers(effect, operation))
    }

    /// The row a declaration wrote down, when it says something a call can be
    /// held to.
    pub(super) fn promise_of(&self, function: &'a FnDecl) -> Option<Promise> {
        let items = self.code().rows.get(&function.sig.name.span)?;
        // A row variable stands for whatever the caller passed, so the
        // declaration alone does not say what this call may perform and there
        // is nothing here to hold it to. The caller's own frame is where that
        // question has an answer, and it is still checked.
        if items
            .iter()
            .any(|item| self.resolutions().def(item.effect).kind == DefKind::RowParam)
        {
            return None;
        }
        let allowed = items
            .iter()
            .filter_map(|item| Some((self.effect_id(item.effect)?, item.operation.clone())))
            .collect();
        Some(Promise {
            name: function.sig.name.name.clone(),
            allowed,
        })
    }

    /// Holds every active call to the row it declared.
    ///
    /// The rows are the argument this language is making, and the pass that
    /// produces them used to be the only thing that ever read one. This is the
    /// program itself disagreeing: an effect just happened, and here is a
    /// function on the stack that said it would not do that.
    ///
    /// Walked innermost first, because the two things that end the walk are
    /// both about how far out the effect reaches. A `with` block inside a frame
    /// answers for what is under it, so that frame and everything outside it
    /// are done with. And a handler operation charges what it performs to
    /// whoever installed the handler, so the frames between the `with` and here
    /// are not asked, which is what `barrier` is for.
    ///
    /// `answered_by` is the handler that took the operation, or `None` for the
    /// built-in effect, which nothing installs and every frame therefore owes.
    pub(super) fn check_row(
        &self,
        effect: &Origin,
        operation: &str,
        answered_by: Option<usize>,
    ) -> Option<String> {
        let mut barrier = usize::MAX;
        for frame in self.rows.iter().rev() {
            // The `with` that answered this is inside the frame, so the frame
            // discharged it, and so did everything further out.
            if let Some(index) = answered_by
                && frame.handled <= index
            {
                return None;
            }

            if frame.handled <= barrier
                && let Some(promise) = &frame.promise
                && !promise.covers(effect, operation)
            {
                return Some(promise.name.clone());
            }

            // A handler operation. What it performs belongs to the `with` that
            // installed it, so nothing between here and there is asked.
            if let Some(index) = frame.handler {
                barrier = barrier.min(index);
            }
        }
        None
    }

    /// Reports the first active call that did not declare what just happened.
    ///
    /// An error rather than a warning, and pointed at the compiler rather than
    /// at the program: the checker accepted this file, so if an effect got
    /// through then the check was wrong. Five ways for one to get through were
    /// found by hand and fixed in #131. This is how the next one announces
    /// itself.
    pub(super) fn hold_to_row(
        &mut self,
        effect: DefId,
        operation: &str,
        answered_by: Option<usize>,
        span: Span,
    ) -> Eval<()> {
        // A `where` or `ensures` clause describes state rather than changing
        // it, and an obligation that had to be paid for in permissions is an
        // obligation people stop writing. So a contract does not contribute to
        // a row, which means reading one cannot break it either. That is a
        // decision rather than an oversight; see `design/03-effects.md`.
        if self.in_contract > 0 {
            return Ok(());
        }
        let Some(id) = self.effect_id(effect) else {
            return Ok(());
        };
        let Some(name) = self.check_row(&id, operation, answered_by) else {
            return Ok(());
        };
        let effect_name = &id.1;
        Err(self.fail(
            Diagnostic::error(
                codes::ROW_NOT_KEPT,
                self.file(),
                span,
                format!("this performs `{effect_name}.{operation}`, and `{name}` is running and did not declare it"),
            )
            .with_primary_label("performed here")
            .with_note(
                "the file was accepted, so this is a hole in the effect checker rather than a mistake in the program; please report it",
            ),
        ))
    }

    /// Refuses to go any deeper, rather than letting the host stack decide.
    ///
    /// `Diverge` in a row says a function may not return. It does not make one
    /// return, so something has to answer for the case where it does not, and
    /// a runner that can be taken down by the program it is running is a runner
    /// nobody can point at an unfamiliar file.
    ///
    /// `file` is the caller's rather than `self.file()`. The span is the call,
    /// and by the time this runs the current module is the callee's, so a
    /// recursion that crosses a module boundary used to be reported at the
    /// caller's byte offsets inside the callee's file.
    pub(super) fn too_deep(&self, file: FileId, span: Span) -> Eval<()> {
        if self.frames.len() <= MAX_DEPTH {
            return Ok(());
        }
        Err(self.fail(
            Diagnostic::error(
                codes::TOO_DEEP,
                file,
                span,
                format!("this call went more than {MAX_DEPTH} deep"),
            )
            .with_primary_label("too deep")
            .with_note(
                "a function that can reach itself has to declare `Diverge`, and declaring it does not make it stop",
            ),
        ))
    }

    /// The part of a call that runs inside the new frame.
    ///
    /// `captures` is whether anything here could read what entering captures.
    /// A function with no `ensures` and no `old` or `unchanged` in it has
    /// nothing to snapshot for, and snapshotting anyway copied every installed
    /// handler's state on every call in a program that installs one.
    ///
    /// `call_file` is the caller's. See [`Interp::too_deep`]: a precondition
    /// failure is the caller's bug and points at the call, so it has to be
    /// filed against the file that call was written in.
    pub(super) fn call_body(
        &mut self,
        function: &'a FnDecl,
        call_span: Span,
        call_file: FileId,
        captures: bool,
    ) -> Eval<Value> {
        // Capture before the preconditions as well as before the body. A
        // `where` clause may read `old(...)` or `unchanged(...)` too, and
        // those read what the call recorded on entry; evaluating the clause
        // first found no recording and failed (or answered false) in a program
        // the checker accepted.
        if captures {
            self.in_a_contract(|me| {
                me.capture_entry_state(&function.contract.requires, &function.contract.ensures)
            })?;
        }

        // Preconditions first. A failure here is the caller's fault, so the
        // diagnostic points at the call and only mentions the clause.
        let mut failed = None;
        for requirement in &function.contract.requires {
            let held = match self.in_a_contract(|me| me.condition(requirement)) {
                Ok(value) => value,
                Err(signal) => {
                    if captures {
                        self.olds.pop();
                        self.entry_states.pop();
                    }
                    return Err(signal);
                }
            };
            if !held {
                let name = function.sig.name.name.clone();
                let diagnostic = Diagnostic::error(
                    codes::PRECONDITION_FAILED,
                    call_file,
                    call_span,
                    format!("this call does not satisfy what `{name}` requires"),
                )
                .with_primary_label("precondition not met")
                .with_note("a precondition failure is a bug in the caller")
                // The clause is in the callee and the call is in the caller,
                // and this is filed against the caller because that is whose
                // bug it is. So the label says which file it means. This used
                // to be dropped whenever the two differed, because a label
                // carried a span and no file and would have landed on
                // whatever happened to sit at those byte offsets in the wrong
                // one.
                .with_secondary_in(
                    self.file(),
                    requirement.span(),
                    "the clause that failed",
                );
                failed = Some(self.fail(diagnostic));
                break;
            }
        }
        if let Some(signal) = failed {
            if captures {
                self.olds.pop();
                self.entry_states.pop();
            }
            return Err(signal);
        }

        let outcome = self.eval_block(&function.body);
        let value = match outcome {
            Ok(value) => value,
            Err(Signal::Return(value)) => value,
            Err(other) => {
                if captures {
                    self.olds.pop();
                    self.entry_states.pop();
                }
                return Err(other);
            }
        };

        let obligations =
            self.in_a_contract(|me| me.check_ensures(function, &value, call_span, call_file));
        if captures {
            self.olds.pop();
            self.entry_states.pop();
        }
        obligations?;

        Ok(value)
    }
}

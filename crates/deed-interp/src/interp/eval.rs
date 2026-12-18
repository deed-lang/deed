use super::*;

impl<'a> Interp<'a> {
    /// Evaluates an expression, then makes good on whatever the checker said
    /// about it.
    ///
    /// The guard is here rather than at the handful of places that happened to
    /// need one, because the handful was wrong. A refined argument was checked
    /// and a refined return value was not, so the compiler printed "so it
    /// becomes a runtime check" over a check that did not exist. Hanging it off
    /// the span the checker recorded means the tier says one thing and the two
    /// passes cannot drift apart.
    pub(super) fn eval(&mut self, expr: &'a Expr) -> Eval<Value> {
        let value = self.eval_inner(expr)?;
        if let Some(guard) = self.code().guards.get(&expr.span()).copied() {
            self.guard(guard, &value, expr.span())?;
        }
        Ok(value)
    }

    pub(super) fn eval_inner(&mut self, expr: &'a Expr) -> Eval<Value> {
        match expr {
            Expr::Int { value, .. } => Ok(Value::Int(*value)),
            Expr::Str { value, .. } => Ok(Value::Str(value.as_str().into())),
            Expr::Bool { value, .. } => Ok(Value::Bool(*value)),
            Expr::Unit(_) => Ok(Value::Unit),

            Expr::Ident(ident) => self.read(ident),

            Expr::Field { receiver, name, .. } => {
                // A resolved name here is qualification, which resolution
                // already settled, and the only qualified thing that is a value
                // is a variant with no payload.
                if let Some(def) = self.resolutions().resolution(name.span)
                    && let Some((origin, variant)) = self.variant_id(def)
                {
                    return Ok(Value::variant(origin, variant, Fields::new()));
                }
                if let Some(limit) = expr.int_limit() {
                    return Ok(Value::Int(limit));
                }

                let receiver_value = self.eval(receiver)?;
                self.field(&receiver_value, receiver.span(), name)
            }

            Expr::Call { callee, args, span } => self.call_expr(callee, args, *span),

            Expr::List { elements, .. } => {
                let mut values = Vec::with_capacity(elements.len());
                for element in elements {
                    values.push(self.eval(element)?);
                }
                Ok(Value::list(values))
            }

            Expr::StructLit { path, fields, span } => self.build(path, fields, *span),

            Expr::Unary {
                op, operand, span, ..
            } => {
                let value = self.eval(operand)?;
                match (op, value) {
                    (UnaryOp::Neg, Value::Int(n)) => n
                        .checked_neg()
                        .map(Value::Int)
                        .ok_or_else(|| self.overflow(*span)),
                    (UnaryOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
                    // Named, like the binary case two arms down. "this
                    // operator on this value" told the reader nothing the
                    // caret had not already told them, and the sibling
                    // handling `1 + true` names both sides.
                    (op, other) => Err(self.not_runnable(
                        *span,
                        &format!("`{}` on {}", unary_op_as_str(*op), other.describe()),
                    )),
                }
            }

            Expr::Binary {
                op, lhs, rhs, span, ..
            } => self.binary(*op, lhs, rhs, *span),

            Expr::Try { operand, span } => {
                let value = self.eval(operand)?;
                match value {
                    Value::Result { ok: true, value } => Ok((*value).clone()),
                    // The rest of the body does not run. That is the whole
                    // point of the operator.
                    failure @ Value::Result { ok: false, .. } => Err(Signal::Return(failure)),
                    other => Err(self.not_runnable(
                        *span,
                        &format!("`?` on {}, which is not a Result", other.describe()),
                    )),
                }
            }

            Expr::If {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                let taken = self.condition(condition)?;
                if taken {
                    self.eval_block(then_branch)
                } else {
                    match else_branch {
                        Some(else_branch) => self.eval(else_branch),
                        None => Ok(Value::Unit),
                    }
                }
            }

            // A fold, run as one. Nothing is assigned: the binder and the
            // accumulator are bound again on each turn, and the block's value
            // is what the next turn starts with.
            Expr::For {
                binder,
                index,
                iterable,
                accumulator,
                keep,
                body,
                ..
            } => {
                let walked = self.eval(iterable)?;
                let Value::List(elements) = walked else {
                    return Err(self.not_runnable(
                        iterable.span(),
                        &format!("a `for` over {}", walked.describe()),
                    ));
                };

                let mut carried = match accumulator {
                    Some(accumulator) => self.eval(&accumulator.init)?,
                    None => Value::Unit,
                };

                for (position, element) in elements.iter().enumerate() {
                    // Before the turn, and before the element is bound,
                    // because this is deciding whether that turn happens at
                    // all. The accumulator has to be in place first, since
                    // what the walk has worked out so far is the only thing
                    // the condition has to go on.
                    if let Some(keep) = keep {
                        if let Some(accumulator) = accumulator {
                            self.rebind(&accumulator.name, carried.clone());
                        }
                        match self.eval(keep)? {
                            Value::Bool(true) => {}
                            Value::Bool(false) => break,
                            other => {
                                return Err(self.not_runnable(
                                    keep.span(),
                                    &format!("a `for` condition that is {}", other.describe()),
                                ));
                            }
                        }
                    }

                    self.rebind(binder, element.clone());
                    // Zero-based, like `at`. A `for` that counted from one
                    // while the only way to index counted from zero would be a
                    // trap rather than a convenience.
                    if let Some(index) = index {
                        self.rebind(index, Value::Int(position as i64));
                    }
                    if let Some(accumulator) = accumulator {
                        self.rebind(&accumulator.name, carried);
                    }
                    carried = self.eval_block(body)?;
                }

                Ok(carried)
            }

            Expr::Match {
                scrutinee,
                arms,
                span,
            } => {
                let value = self.eval(scrutinee)?;
                for arm in arms {
                    if self.matches(&value, &arm.pattern) {
                        self.bind(&value, &arm.pattern);
                        return self.eval(&arm.body);
                    }
                }
                Err(self.fail(
                    Diagnostic::error(
                        codes::NOT_RUNNABLE,
                        self.file(),
                        *span,
                        format!("no arm of this match accepted {value}"),
                    )
                    .with_primary_label("nothing matched")
                    .with_note("the type checker believes this match is exhaustive, so this is a bug in the interpreter or in the exhaustiveness check"),
                ))
            }

            Expr::Block(block) => self.eval_block(block),

            Expr::Closure {
                params, body, span, ..
            } => {
                let code = match self.closure_at.get(&(self.current, *span)) {
                    Some(found) => *found,
                    None => {
                        self.closures.push(Closure {
                            module: self.current,
                            params,
                            body,
                        });
                        let index = self.closures.len() - 1;
                        self.closure_at.insert((self.current, *span), index);
                        index
                    }
                };
                // Everything visible right now, by value. A closure cannot
                // leave the function that wrote it, so copying the frame is
                // never strictly necessary today; doing it anyway means the
                // answer does not depend on that staying true.
                Ok(Value::Closure(Rc::new(ClosureValue {
                    code,
                    captured: self.frames.last().cloned().unwrap_or_default(),
                })))
            }

            Expr::Old { span, .. } => match self.olds.last().and_then(|olds| olds.get(span)) {
                Some(value) => Ok(value.clone()),
                None => Err(self.not_runnable(*span, "`old` outside a contract")),
            },

            Expr::Unchanged { effect, span } => {
                // The same rule `old` has had all along, said out loud. Both
                // of these read what entering a call captured, and a call
                // captures for the sake of its `ensures` clauses, so outside
                // one there is nothing for either of them to be about. `old`
                // refused here already, by looking up a span no captured map
                // contains; this one used to answer from whatever the nearest
                // call that captured had, which is a different call.
                if self.in_contract == 0 {
                    return Err(self.not_runnable(*span, "`unchanged` outside a contract"));
                }
                let Some(def) = self.def_of(&effect.effect) else {
                    return Err(self.not_runnable(*span, "this effect reference"));
                };
                let Some(id) = self.effect_id(def) else {
                    return Err(self.not_runnable(*span, "this effect reference"));
                };
                let before = self
                    .entry_states
                    .last()
                    .and_then(|states| states.get(&id))
                    .cloned();
                let now = self.state_of(&id);
                Ok(Value::Bool(before == now))
            }

            Expr::With { handlers, body, .. } => {
                let base = self.handlers.len();
                let mut installed = Ok(());
                for handler in handlers {
                    installed = self.install(handler);
                    if installed.is_err() {
                        break;
                    }
                }
                let result = match installed {
                    Ok(()) => self.eval_block(body),
                    Err(signal) => Err(signal),
                };
                // Run `finally` blocks for every installed handler that has
                // one, from the most recently installed to the least recently
                // installed. This runs whether the body returned normally,
                // via `return`, a contract failure, or abandonment so that
                // any resource a handler acquired is always released.
                let result = self.run_finally_blocks(base, result);
                self.handlers.truncate(base);
                result
            }

            Expr::Error(span) => Err(self.not_runnable(*span, "code that did not compile")),
        }
    }

    pub(super) fn condition(&mut self, expr: &'a Expr) -> Eval<bool> {
        let value = self.eval(expr)?;
        value
            .as_bool()
            .ok_or_else(|| self.not_runnable(expr.span(), "a condition that is not a Bool"))
    }

    /// Runs something that is part of a contract rather than part of the
    /// program.
    ///
    /// A `where` or `ensures` clause reads state to describe it, and a
    /// contract does not contribute to a row, so a read that happens here is
    /// not something the signature has to admit to. Marked rather than
    /// inferred: the alternative is working out afterwards which effects were
    /// the contract's, which is the same question with less to go on.
    pub(super) fn in_a_contract<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> T {
        self.in_contract += 1;
        let started = self.profile.as_ref().map(|_| Instant::now());
        let result = run(self);
        if let Some(started) = started {
            self.add_contract_time(started.elapsed());
        }
        self.in_contract -= 1;
        result
    }

    pub(super) fn read(&mut self, ident: &Ident) -> Eval<Value> {
        let Some(def) = self.def_of(ident) else {
            return Err(self.not_runnable(ident.span, "an unresolved name"));
        };

        if self.kind_of(def) == DefKind::State {
            return self.read_state(def, ident.span);
        }
        // A variant with no payload is a value. One reached through an import
        // is the same value as the one built where it was declared, which is
        // what `variant_id` is for.
        if let Some((origin, variant)) = self.variant_id(def) {
            return Ok(Value::variant(origin, variant, Fields::new()));
        }

        match self.frames.last().and_then(|frame| frame.get(&def)) {
            Some(value) => Ok(value.clone()),
            // A declared function named where a value belongs. It is not in
            // any frame, because it is not a binding, and it is a value all
            // the same: `apply(double, 3)` has to hand `double` over somehow.
            None if matches!(self.kind_of(def), DefKind::Function | DefKind::Import) => {
                Ok(Value::Function {
                    module: self.current,
                    def,
                })
            }
            None => Err(self.not_runnable(
                ident.span,
                &format!("`{}`, which has no value here", ident.name),
            )),
        }
    }

    /// Reads handler state, out of the handler whose operation is running.
    ///
    /// Both refusals here are the same gap rather than two, and neither is
    /// reachable from a file `deed check` accepts. A state name is only in
    /// scope inside the handler that declared it, and the one shape that could
    /// carry a read out of the running operation was a closure: a closure
    /// captures the frame and the frame is not where state lives, so calling
    /// it after the operation returned looked in no handler at all and calling
    /// it inside another handler's operation looked in that one's table. When
    /// the two handlers shared a state name there was no refusal and no
    /// message, and the closure quietly answered with the other handler's
    /// number. `DEED4030` refuses that where it is written instead.
    pub(super) fn read_state(&self, def: DefId, span: Span) -> Eval<Value> {
        let Some(index) = self.inside_handler.last().copied() else {
            return Err(self.not_runnable(span, "handler state from outside a handler"));
        };
        let name = self.state_name(def);
        match self.handlers[index].state.get(&name) {
            Some(value) => Ok(value.clone()),
            None => Err(self.not_runnable(span, "handler state that was never initialised")),
        }
    }

    /// The state of the handler currently installed for `effect`.
    pub(super) fn state_of(&self, effect: &Origin) -> Option<Fields> {
        self.handlers
            .iter()
            .rev()
            .find(|instance| instance.effect == *effect)
            .map(|instance| instance.state.clone())
    }

    pub(super) fn field(&self, value: &Value, receiver: Span, name: &Ident) -> Eval<Value> {
        // `System` carries narrower capabilities. Taking one out is how
        // authority gets delegated, and it only ever narrows.
        if let Value::Capability(Capability::System) = value {
            return match name.name.as_str() {
                "console" => Ok(Value::Capability(Capability::Console)),
                "clock" => Ok(Value::Capability(Capability::Clock)),
                "files" => match &self.root {
                    Some(root) => Ok(Value::Capability(Capability::Dir(Rc::clone(root)))),
                    // Nothing granted a directory, so there is not one to hand
                    // out. Inventing the working directory here would be the
                    // ambient authority the whole design is against.
                    //
                    // The one message in this crate that a reader meets on a
                    // file that checked and a program that is right. It used
                    // to be phrased as a gap in the interpreter, which sent
                    // whoever typed `deed run --dir` at a directory that is
                    // not there looking in the compiler for their own typo.
                    None => Err(self.fail(
                        Diagnostic::error(
                            codes::NOT_RUNNABLE,
                            self.file(),
                            name.span,
                            "this program was not given a directory",
                        )
                        .with_primary_label("there is no `Dir` to hand out")
                        .with_note(
                            "`sys.files` hands out the directory the run was rooted at; `deed run` roots it at `--dir`, or at the working directory when there is no `--dir`, and a path it cannot open leaves the program with none",
                        ),
                    )),
                },
                // Unlike `files`, this always answers. A `Net` reaching no
                // hosts is a value, where a `Dir` rooted at no directory is
                // not, so the run that was granted nothing hands out a
                // capability that refuses every URL and names the rule, rather
                // than failing at the point the capability is taken out. The
                // program sees the same thing either way and one of the two
                // needs no second shape.
                "net" => Ok(Value::Capability(Capability::Net(Rc::clone(&self.reach)))),
                other => Err(self.not_runnable(
                    name.span,
                    &format!("`System.{other}`, which does not exist"),
                )),
            };
        }

        let fields = match value {
            Value::Record(fields) => &**fields,
            Value::Variant(variant) => &variant.fields,
            // The receiver rather than the name. Nothing is wrong with the
            // name: a value of the right shape would have had it, and what
            // the reader has to look at is the thing that turned out not to
            // be that shape.
            other => {
                return Err(
                    self.not_runnable(receiver, &format!("field access on {}", other.describe()))
                );
            }
        };

        match fields.get(&name.name) {
            Some(value) => Ok(value.clone()),
            None => Err(self.not_runnable(
                name.span,
                &format!("`{}`, which the value does not have", name.name),
            )),
        }
    }

    pub(super) fn binary(
        &mut self,
        op: BinaryOp,
        lhs: &'a Expr,
        rhs: &'a Expr,
        span: Span,
    ) -> Eval<Value> {
        use BinaryOp::*;

        // Short circuit before touching the right hand side, since the right
        // hand side can perform effects.
        if matches!(op, And | Or) {
            let left = self.condition(lhs)?;
            return match (op, left) {
                (And, false) => Ok(Value::Bool(false)),
                (Or, true) => Ok(Value::Bool(true)),
                _ => Ok(Value::Bool(self.condition(rhs)?)),
            };
        }

        let left = self.eval(lhs)?;
        let right = self.eval(rhs)?;

        // A module that gave this operator a meaning turns it into the call
        // the checker resolved. Read rather than worked out: the values here
        // carry their fields and not the name of their type.
        if let Some((module, function)) = self.operators().get(&span).cloned() {
            // A comparison asks the one binding for `<`. `a > b` is `b < a`
            // and `a <= b` is not `b < a`, so the operands are swapped and the
            // answer negated rather than a second function being looked up.
            let (swap, negate) = op.from_less_than();
            let args = if swap {
                vec![(right, rhs.span()), (left, lhs.span())]
            } else {
                vec![(left, lhs.span()), (right, rhs.span())]
            };
            let answer = self.call_named(&module, &function, args, span)?;
            return Ok(match (negate, &answer) {
                (true, Value::Bool(held)) => Value::Bool(!held),
                _ => answer,
            });
        }

        if matches!(op, Eq | Ne) {
            let equal = left == right;
            return Ok(Value::Bool(if op == Eq { equal } else { !equal }));
        }

        // Strings join and compare. Ordering is by bytes, which for text that
        // is all one script is the order anybody expects, and for text that is
        // not is a decision nobody should be making without a locale.
        if let (Value::Str(a), Value::Str(b)) = (&left, &right) {
            return match op {
                Add => Ok(Value::str(format!("{a}{b}"))),
                Lt => Ok(Value::Bool(a < b)),
                Le => Ok(Value::Bool(a <= b)),
                Gt => Ok(Value::Bool(a > b)),
                Ge => Ok(Value::Bool(a >= b)),
                _ => Err(self.not_runnable(span, &format!("`{}` on two Strings", op.as_str()))),
            };
        }

        let (Some(a), Some(b)) = (left.as_int(), right.as_int()) else {
            return Err(self.not_runnable(
                span,
                &format!(
                    "`{}` on {} and {}",
                    op.as_str(),
                    left.describe(),
                    right.describe()
                ),
            ));
        };

        let value = match op {
            Add => a.checked_add(b).map(Value::Int),
            Sub => a.checked_sub(b).map(Value::Int),
            Mul => a.checked_mul(b).map(Value::Int),
            Div => a.checked_div(b).map(Value::Int),
            Rem => a.checked_rem(b).map(Value::Int),
            Lt => Some(Value::Bool(a < b)),
            Le => Some(Value::Bool(a <= b)),
            Gt => Some(Value::Bool(a > b)),
            Ge => Some(Value::Bool(a >= b)),
            Eq | Ne | And | Or => unreachable!("handled above"),
        };

        value.ok_or_else(|| self.overflow(span))
    }

    pub(super) fn overflow(&self, span: Span) -> Signal {
        self.fail(
            Diagnostic::error(
                codes::ARITHMETIC,
                self.file(),
                span,
                "this arithmetic has no answer",
            )
            .with_primary_label("overflow, or division by zero")
            .with_note("`Int` is a 64 bit signed integer and does not wrap"),
        )
    }

    // -- calls -------------------------------------------------------------
}

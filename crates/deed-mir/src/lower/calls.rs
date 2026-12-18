use super::*;

impl Lowering<'_> {
    /// `with H { .. }`, or several handlers at once.
    ///
    /// Several nest, and the one written last is the innermost, so a program
    /// naming two handlers of the same effect gets the second. That falls
    /// out of the search `Perform` does rather than being arranged here.
    pub(super) fn install(
        &mut self,
        handlers: &[ast::Expr],
        body: &ast::Block,
        span: Span,
    ) -> Result<Expr, Unlowered> {
        let mut installations = Vec::new();
        for handler in handlers {
            // `InMemory { count: 0 }` gives the state its first value, and a
            // handler with no state is written bare.
            let (name, initial) = match handler {
                ast::Expr::Ident(ident) => (ident, Vec::new()),
                ast::Expr::StructLit { path, fields, .. } => match &**path {
                    ast::Expr::Ident(ident) => (ident, fields.clone()),
                    other => return Err(unlowered("a handler written this way", other.span())),
                },
                other => return Err(unlowered("a handler written this way", other.span())),
            };

            let (effect, shape, operations) = self.answer(&name.name, name.span)?;

            // In the order the state was declared, not the order it was
            // written, since the layout is what the operations read.
            let declared: Vec<(String, Ty)> = self.layout(shape).variants[0]
                .fields
                .iter()
                .map(|field| (field.name.clone(), field.ty.clone()))
                .collect();
            let written_in_order = initial
                .iter()
                .map(|given| given.name.name.as_str())
                .eq(declared.iter().map(|(name, _)| name.as_str()));
            let state = if written_in_order {
                let mut start = Vec::new();
                for (field, _) in &declared {
                    let written = initial
                        .iter()
                        .find(|init| init.name.name.as_str() == field.as_str())
                        .ok_or_else(|| unlowered("an installation missing a state field", span))?;
                    let value = match &written.value {
                        Some(value) => self.expr(value)?,
                        None => return Err(unlowered("a shorthand state field", written.span)),
                    };
                    start.push(value);
                }
                Expr::Make {
                    layout: shape,
                    variant: 0,
                    fields: start,
                }
            } else {
                // The initialisers are expressions too, evaluated left to
                // right as written, so run them in that order into
                // temporaries and place the results in the layout's order.
                let mut stmts = Vec::new();
                let mut locals: HashMap<String, Local> = HashMap::new();
                for written in &initial {
                    let (_, ty) = declared
                        .iter()
                        .find(|(name, _)| name.as_str() == written.name.name.as_str())
                        .ok_or_else(|| {
                            unlowered(
                                "an installation with a state field the handler does not declare",
                                written.span,
                            )
                        })?;
                    let value = match &written.value {
                        Some(value) => self.expr(value)?,
                        None => return Err(unlowered("a shorthand state field", written.span)),
                    };
                    let local = self.function.add_local(ty.clone());
                    stmts.push(Stmt::Assign { local, value });
                    locals.insert(written.name.name.clone(), local);
                }
                let mut start = Vec::new();
                for (name, _) in &declared {
                    let local = locals
                        .get(name)
                        .copied()
                        .ok_or_else(|| unlowered("an installation missing a state field", span))?;
                    start.push(Expr::Local(local));
                }
                Expr::Block(Box::new(Block {
                    stmts,
                    value: Expr::Make {
                        layout: shape,
                        variant: 0,
                        fields: start,
                    },
                }))
            };

            installations.push((effect, operations, state));
        }

        let ty = match &body.tail {
            Some(tail) => self.ty_at(tail.span())?,
            None => Ty::Unit,
        };
        let mut inner = Expr::Block(Box::new(self.block(body)?));

        // Written first means outermost, so they are wrapped from the inside.
        for (effect, operations, state) in installations.into_iter().rev() {
            inner = Expr::Install {
                effect,
                state: Box::new(state),
                operations,
                body: Box::new(Block::of(inner)),
                ty: Box::new(ty.clone()),
            };
        }

        Ok(inner)
    }

    /// Lowers a handler's operations, once per handler however many `with`
    /// blocks name it.
    ///
    /// Each operation becomes an ordinary function taking the state cell
    /// first and its own parameters after, which is the same shape a closure
    /// body gets and for the same reason: the code is one thing and what it
    /// works on is another.
    pub(super) fn answer(
        &mut self,
        name: &str,
        span: Span,
    ) -> Result<(crate::EffectId, crate::LayoutId, Vec<crate::FuncId>), Unlowered> {
        let owner = self.units[self.at].handler_from.get(name).copied();
        let key = format!("{}/{}", self.units[owner.unwrap_or(self.at)].path, name);
        if let Some(found) = self.answered.get(&key) {
            return Ok(found.clone());
        }

        // A handler declared in another module is lowered against that
        // module's tables. Installing one only needs the declaration, which
        // is why borrowing it was enough to get this far, but its operations
        // are code: every name in them was resolved over there, and read here
        // they resolved to nothing at all.
        let was = owner.map(|at| self.enter(at));
        let answered = self.answer_here(&key, name, span);
        if let Some(was) = was {
            self.leave(was);
        }
        answered
    }

    pub(super) fn answer_here(
        &mut self,
        key: &str,
        name: &str,
        span: Span,
    ) -> Result<(crate::EffectId, crate::LayoutId, Vec<crate::FuncId>), Unlowered> {
        let handler = *self
            .handlers
            .get(name)
            .ok_or_else(|| unlowered("a handler not declared here", span))?;
        // A `finally` block has to run on every exit from the handled block,
        // including a trap or an early return, and the compiled backend has
        // no cleanup frame for that. Dropping it silently made a program that
        // depends on cleanup answer the wrong thing; refuse the handler by
        // name instead, as every other unlowered shape is refused.
        if let Some(finally) = &handler.finally {
            return Err(unlowered("a handler with a `finally` block", finally.span));
        }
        let effect = *self
            .effects
            .get(handler.effect.name.as_str())
            .ok_or_else(|| unlowered("a handler for an effect not declared here", span))?;
        let declared = *self
            .signatures
            .get(handler.effect.name.as_str())
            .ok_or_else(|| unlowered("a handler for an effect not declared here", span))?;

        let mut held = Vec::new();
        for field in &handler.state {
            let bindings = self.bindings.clone();
            held.push(crate::Field {
                name: field.name.name.to_string(),
                ty: written(
                    &field.ty,
                    self.layouts,
                    self.aliases,
                    self.nominals,
                    &bindings,
                    &mut self.shapes,
                )?,
            });
        }

        // After the fields, since one of them may be a `Result` and that
        // appends a layout of its own.
        let shape = crate::LayoutId(self.shapes.len());
        self.shapes.push(crate::Layout {
            name: format!("state of {name}"),
            choice: false,
            variants: vec![crate::Variant {
                name: "state".to_string(),
                fields: held,
            }],
        });

        // Registered before the bodies are lowered, so an operation that
        // performs its own effect finds the functions rather than asking for
        // them again forever.
        let mut operations = Vec::new();
        for (position, _) in declared.operations.iter().enumerate() {
            operations.push(crate::FuncId(self.declared + self.lifted.len() + position));
        }
        self.answered
            .insert(key.to_string(), (effect, shape, operations.clone()));

        // Every operation the effect declares, in that order, so dispatch
        // can index rather than search. A handler that leaves one out did
        // not pass the checker.
        // Every operation gets its place in the list before any body is
        // lowered. A body may lift something of its own, a closure or a copy
        // of a generic function or a function from another module, and each
        // of those is pushed here too. So the second operation of a handler
        // whose first one lifted anything landed one slot past where the
        // numbers above said it was, and every `perform` after it reached a
        // function that answers a different question.
        let mut places = Vec::new();
        for signature in &declared.operations {
            let body = handler
                .operations
                .iter()
                .find(|operation| operation.sig.name.name == signature.name.name)
                .ok_or_else(|| unlowered("a handler missing an operation", handler.span))?;

            // The types come from the effect. A handler writes its parameter
            // names and nothing else, which is what keeps the two from
            // drifting apart.
            let mut params = vec![Ty::Aggregate(shape)];
            for param in &signature.params {
                params.push(match &param.ty {
                    Some(ty) => written(
                        ty,
                        self.layouts,
                        self.aliases,
                        self.nominals,
                        &self.bindings.clone(),
                        &mut self.shapes,
                    )?,
                    None => return Err(unlowered("an operation with no type", param.span)),
                });
            }
            let ret = match &signature.ret {
                None => Ty::Unit,
                Some(ty) => written(
                    ty,
                    self.layouts,
                    self.aliases,
                    self.nominals,
                    &self.bindings.clone(),
                    &mut self.shapes,
                )?,
            };

            self.lifted.push(Function::new(
                format!("{name}.{}", signature.name.name),
                params.clone(),
                ret.clone(),
            ));
            places.push((self.lifted.len() - 1, body, params, ret));
        }

        for (at, body, params, ret) in places {
            let outer_slots = std::mem::take(&mut self.slots);
            let outer_state = self.state.replace((shape, Local(0)));
            let outer_function =
                std::mem::replace(&mut self.function, Function::new("", params, ret));
            let outer_postconditions = self.postconditions.take();
            let outer_old_values = std::mem::take(&mut self.old_values);

            for (position, param) in body.sig.params.iter().enumerate() {
                if let Some(def) = self.resolutions.resolution(param.name.span) {
                    self.slots.insert(def, Local(position + 1));
                }
            }

            let lowered = self.block(&body.body);
            let done = std::mem::replace(&mut self.function, outer_function);
            self.slots = outer_slots;
            self.state = outer_state;
            self.postconditions = outer_postconditions;
            self.old_values = outer_old_values;
            let lowered = lowered?;

            self.lifted[at].locals = done.locals;
            self.lifted[at].body = lowered;
        }

        Ok((effect, shape, operations))
    }

    /// A closure becomes a top-level function and a value that points at it.    ///
    /// The value is a code pointer and an environment, laid out as an
    /// aggregate whose first field is the pointer and whose rest is whatever
    /// the body reads from outside itself. Nothing about it is special to
    /// this backend: it is the conversion every compiler does, written out
    /// because the alternative is a runtime that keeps frames alive and this
    /// language already refuses to let a closure outlive what it captured in
    /// any way that would need one.
    ///
    /// What it captures is worked out from what the body names, so a closure
    /// that reads nothing carries nothing.
    pub(super) fn closure(
        &mut self,
        params: &[ast::Param],
        body: &ast::Expr,
        span: Span,
    ) -> Result<Expr, Unlowered> {
        let captured: Vec<(DefId, Local)> = {
            let mut found = Vec::new();
            let mut seen = Vec::new();
            names_in(body, &mut seen);
            for name in seen {
                if let Some(def) = self.resolutions.resolution(name)
                    && let Some(local) = self.slots.get(&def)
                    && !found.iter().any(|(known, _)| *known == def)
                {
                    found.push((def, *local));
                }
            }
            found
        };

        // The environment holds one field per captured name, and the code
        // pointer sits in front of them so a call can find it without
        // knowing how many there are.
        let mut fields = vec![crate::Field {
            name: "code".to_string(),
            ty: Ty::Int,
        }];
        for (index, (_, local)) in captured.iter().enumerate() {
            fields.push(crate::Field {
                name: format!("held{index}"),
                ty: self.function.local_ty(*local).clone(),
            });
        }
        let shape = crate::LayoutId(self.shapes.len());
        self.shapes.push(crate::Layout {
            name: format!("closure at {}", span.start),
            choice: false,
            variants: vec![crate::Variant {
                name: "closure".to_string(),
                fields,
            }],
        });

        // The lifted body takes its environment first and its own parameters
        // after, which is the order a call has them in.
        let mut lifted_params = vec![Ty::Aggregate(shape)];
        for param in params {
            lifted_params.push(match &param.ty {
                Some(ty) => written(
                    ty,
                    self.layouts,
                    self.aliases,
                    self.nominals,
                    &self.bindings.clone(),
                    &mut self.shapes,
                )?,
                None => self.ty_at(param.span)?,
            });
        }
        let ret = self.ty_at(body.span())?;
        let index = self.declared + self.lifted.len();
        let lifted = Function::new(
            format!("closure{index}"),
            lifted_params.clone(),
            ret.clone(),
        );

        // The place is taken before the body is lowered, not after. A body
        // may lift something of its own: another closure, a copy of a generic
        // function, a wrapper for a function named as a value, or a handler's
        // operations. Each of those pushed first, so the closure landed one
        // slot past the number its own value carries, and calling it reached
        // whatever had taken that slot. `|| Task.fork(step)` is the shortest
        // way to see it: naming `step` as a value lifts a wrapper, and the
        // closure came out pointing at the wrapper.
        self.lifted.push(lifted);

        // Inside the body, a captured name reads out of the environment and
        // a parameter is a parameter. Saved and put back, because the
        // enclosing function goes on being lowered afterwards.
        let outer_slots = self.slots.clone();
        let outer_function = std::mem::replace(
            &mut self.function,
            Function::new(String::new(), lifted_params, ret),
        );

        for (position, param) in params.iter().enumerate() {
            if let Some(def) = self.resolutions.resolution(param.name.span) {
                self.slots.insert(def, Local(position + 1));
            }
        }
        let mut reads = Vec::new();
        for (at, (def, _)) in captured.iter().enumerate() {
            let ty = self.shapes[shape.0].variants[0].fields[at + 1].ty.clone();
            let local = self.function.add_local(ty);
            self.slots.insert(*def, local);
            reads.push(Stmt::Assign {
                local,
                value: Expr::Field {
                    value: Box::new(Expr::Local(Local(0))),
                    layout: shape,
                    variant: 0,
                    field: at + 1,
                },
            });
        }

        let outer_postconditions = self.postconditions.take();
        let outer_old_values = std::mem::take(&mut self.old_values);
        let lowered = self.expr(body);
        let done = std::mem::replace(&mut self.function, outer_function);
        self.postconditions = outer_postconditions;
        self.old_values = outer_old_values;
        let lowered = lowered?;
        let at = index - self.declared;
        self.lifted[at].locals = done.locals;
        self.lifted[at].body = Block {
            stmts: reads,
            value: lowered,
        };
        self.slots = outer_slots;

        let mut held = vec![Expr::Int(index as i64)];
        for (_, local) in &captured {
            held.push(Expr::Local(*local));
        }
        Ok(Expr::Make {
            layout: shape,
            variant: 0,
            fields: held,
        })
    }

    /// A `match` becomes a chain of `if`s over the discriminant.
    ///
    /// Nothing is lost by not having a jump table: the checker already
    /// refused a match that does not cover its choice, so the last arm is
    /// reached exactly when every earlier test failed and there is no
    /// fallthrough to invent. A table would be faster on a wide choice and
    /// there is no program yet where that is measurable.
    pub(super) fn match_arms(
        &mut self,
        scrutinee: &ast::Expr,
        arms: &[ast::MatchArm],
        span: Span,
    ) -> Result<Expr, Unlowered> {
        let subject_ty = self.ty_at(scrutinee.span())?;
        let Ty::Aggregate(layout) = subject_ty.clone() else {
            return Err(unlowered("a match on something other than a choice", span));
        };

        let held = self.function.add_local(subject_ty);
        let value = self.expr(scrutinee)?;

        // The whole match's recorded type, not the first arm's. When the
        // first arm leaves by `return` its block is `Never` (lowered as
        // `Unit`) while a later arm still produces the value; deriving the
        // chain's type from the first arm failed validation.
        let ty = self.ty_at(span)?;

        // Built back to front, so each arm's else is the chain below it.
        let mut chain = Block {
            stmts: vec![Stmt::Fail {
                code: crate::codes::NOT_RUNNABLE.to_string(),
                message: "no arm of this match applied".to_string(),
                span,
            }],
            value: Expr::Unit,
        };

        for arm in arms.iter().rev() {
            let (variants, bindings) = self.arm_pattern(&arm.pattern, layout)?;
            let mut stmts = Vec::new();
            for (path, name) in bindings {
                let mut read = Expr::Local(held);
                let mut field_ty = Ty::Unit;
                for (layout, variant, field) in path {
                    field_ty = self.layout(layout).variants[variant].fields[field]
                        .ty
                        .clone();
                    read = Expr::Field {
                        value: Box::new(read),
                        layout,
                        variant,
                        field,
                    };
                }
                let local = self.function.add_local(field_ty);
                if let Some(def) = self.resolutions.resolution(name.span) {
                    self.slots.insert(def, local);
                }
                stmts.push(Stmt::Assign { local, value: read });
            }

            let taken = Block {
                stmts,
                value: self.expr(&arm.body)?,
            };

            // No condition at all means this arm always applies, which is
            // what a catch-all is and what the last arm of an exhaustive
            // match on a single-variant layout is.
            let Some(condition) = self.discriminates(&variants, layout, held) else {
                chain = taken;
                continue;
            };

            chain = Block::of(Expr::If {
                condition: Box::new(condition),
                then: Box::new(taken),
                otherwise: Box::new(chain),
                ty: Box::new(ty.clone()),
            });
        }

        Ok(Expr::Block(Box::new(Block {
            stmts: vec![Stmt::Assign { local: held, value }],
            value: Expr::Block(Box::new(chain)),
        })))
    }

    /// `expr?`, which is the `match` on a `Result` that nobody wrote.
    ///
    /// The failure case ends the enclosing function, so the value the whole
    /// thing has is what the success case carries and the rest of the body
    /// only runs when there is one.
    ///
    /// The failure is rebuilt in the enclosing function's own `Result` rather
    /// than handed back as it arrived. The two are the same shape today and
    /// passing it along would work, but only until a layout moves under it,
    /// and this is the layer that is supposed to know.
    pub(super) fn propagate(&mut self, operand: &ast::Expr, span: Span) -> Result<Expr, Unlowered> {
        let subject = self.ty_at(operand.span())?;
        let Ty::Aggregate(layout) = subject.clone() else {
            return Err(unlowered("`?` on something that is not a Result", span));
        };
        let (ok, err) = self.outcomes(layout, span)?;

        // Where the failure goes, and the only thing this needs to know about
        // the function it is written in.
        let Ty::Aggregate(outer) = self.function.ret.clone() else {
            return Err(unlowered(
                "`?` in a function that does not answer with a Result",
                span,
            ));
        };
        let (_, outer_err) = self.outcomes(outer, span)?;

        let held = self.function.add_local(subject);
        let value = self.expr(operand)?;

        let failed = Expr::Binary {
            op: BinaryOp::Eq,
            left: Box::new(Expr::Discriminant {
                value: Box::new(Expr::Local(held)),
                layout,
            }),
            right: Box::new(Expr::Int(err as i64)),
            span,
        };

        let failed_value = Expr::Make {
            layout: outer,
            variant: outer_err,
            fields: vec![Expr::Field {
                value: Box::new(Expr::Local(held)),
                layout,
                variant: err,
                field: 0,
            }],
        };
        let failed_return = self.return_stmts(failed_value);

        Ok(Expr::Block(Box::new(Block {
            stmts: vec![
                Stmt::Assign { local: held, value },
                Stmt::Discard(Expr::If {
                    condition: Box::new(failed),
                    then: Box::new(Block {
                        stmts: failed_return,
                        value: Expr::Unit,
                    }),
                    otherwise: Box::new(Block::of(Expr::Unit)),
                    ty: Box::new(Ty::Unit),
                }),
            ],
            value: Expr::Field {
                value: Box::new(Expr::Local(held)),
                layout,
                variant: ok,
                field: 0,
            },
        })))
    }

    /// Which variant of a `Result` layout carries the answer and which the
    /// failure.
    ///
    /// Read off the layout rather than written down, so the one place that
    /// decides the order stays one place.
    pub(super) fn outcomes(
        &self,
        layout: crate::LayoutId,
        span: Span,
    ) -> Result<(usize, usize), Unlowered> {
        let variants = &self.layout(layout).variants;
        let at = |name: &str| variants.iter().position(|one| one.name == name);
        match (at("ok"), at("err")) {
            (Some(ok), Some(err)) => Ok((ok, err)),
            _ => Err(unlowered("`?` on something that is not a Result", span)),
        }
    }

    /// Whether the value in `held` is one of these variants.
    ///
    /// `None` when every variant is named, since a test that is always true
    /// is a branch nothing needs.
    pub(super) fn discriminates(
        &self,
        variants: &[usize],
        layout: crate::LayoutId,
        held: Local,
    ) -> Option<Expr> {
        if variants.len() == self.layout(layout).variants.len() {
            return None;
        }
        let mut condition: Option<Expr> = None;
        for variant in variants {
            let test = Expr::Binary {
                op: BinaryOp::Eq,
                left: Box::new(Expr::Discriminant {
                    value: Box::new(Expr::Local(held)),
                    layout,
                }),
                right: Box::new(Expr::Int(*variant as i64)),
                span: Span::new(0, 0),
            };
            condition = Some(match condition {
                None => test,
                Some(so_far) => Expr::Binary {
                    op: BinaryOp::Or,
                    left: Box::new(so_far),
                    right: Box::new(test),
                    span: Span::new(0, 0),
                },
            });
        }
        condition
    }

    /// Which variants an arm's pattern names, and what it binds.
    pub(super) fn arm_pattern<'p>(
        &self,
        pattern: &'p ast::Pattern,
        layout: crate::LayoutId,
    ) -> Result<Arm<'p>, Unlowered> {
        let held = self.layout(layout);
        Ok(match pattern {
            ast::Pattern::Wildcard(_) => ((0..held.variants.len()).collect(), Vec::new()),
            ast::Pattern::Path { segments, span } => {
                let name = segments
                    .last()
                    .ok_or_else(|| unlowered("an empty pattern", *span))?;
                let at = held
                    .variants
                    .iter()
                    .position(|variant| variant.name == name.name.as_str())
                    .ok_or_else(|| unlowered("a pattern naming no variant", *span))?;
                (vec![at], Vec::new())
            }
            ast::Pattern::Record { path, fields, span } => {
                let name = path
                    .last()
                    .ok_or_else(|| unlowered("an empty pattern", *span))?;
                let at = held
                    .variants
                    .iter()
                    .position(|variant| variant.name == name.name.as_str())
                    .ok_or_else(|| unlowered("a pattern naming no variant", *span))?;
                let mut bindings = Vec::new();
                for field in fields {
                    let index = held.variants[at]
                        .fields
                        .iter()
                        .position(|declared| declared.name == field.name.name.as_str())
                        .ok_or_else(|| unlowered("a field the variant does not have", *span))?;
                    // `{ limit }` binds `limit`, and `{ limit: reached }`
                    // binds `reached` to the same field. A dotted name here
                    // is not a binder and never reaches this pass: the
                    // resolver has nothing to resolve the first segment to
                    // and turns the program away.
                    let bound = match &field.pattern {
                        None => &field.name,
                        Some(ast::Pattern::Path { segments, span }) => segments
                            .last()
                            .ok_or_else(|| unlowered("an empty pattern", *span))?,
                        Some(ast::Pattern::Wildcard(_)) => continue,
                        // One level further in, which is the same read twice
                        // over. The inner pattern has to always apply, for
                        // the reason the one inside `err(..)` does: an arm
                        // has one condition and a pattern that could fail
                        // would need a second.
                        Some(other) => {
                            let field_ty = held.variants[at].fields[index].ty.clone();
                            let Ty::Aggregate(inner) = field_ty else {
                                return Err(unlowered("a pattern inside a pattern", other.span()));
                            };
                            let (named, held_by) = self.arm_pattern(other, inner)?;
                            if named.len() != self.layout(inner).variants.len() {
                                return Err(unlowered(
                                    "a pattern inside a pattern that has to be tested",
                                    other.span(),
                                ));
                            }
                            for (path, name) in held_by {
                                let mut reached = vec![(layout, at, index)];
                                reached.extend(path);
                                bindings.push((reached, name));
                            }
                            continue;
                        }
                    };
                    bindings.push((vec![(layout, at, index)], bound));
                }
                (vec![at], bindings)
            }
            // `ok(text)` and `err(why)`. The parser already refuses anything
            // but a plain binder inside one, so there is exactly one thing
            // being named and it is the variant's only field.
            ast::Pattern::Tuple {
                path,
                elements,
                span,
            } => {
                let name = path
                    .last()
                    .ok_or_else(|| unlowered("an empty pattern", *span))?;
                let at = held
                    .variants
                    .iter()
                    .position(|variant| variant.name == name.name.as_str())
                    .ok_or_else(|| unlowered("a pattern naming no variant", *span))?;

                let mut bindings = Vec::new();
                for (position, element) in elements.iter().enumerate() {
                    match element {
                        ast::Pattern::Wildcard(_) => {}
                        ast::Pattern::Path { segments, span } => {
                            let name = segments
                                .last()
                                .ok_or_else(|| unlowered("an empty pattern", *span))?;
                            bindings.push((vec![(layout, at, position)], name));
                        }
                        // One level in. `err(OverLimit { limit })` names a
                        // field of the record the failure holds, and what it
                        // reads is the same read twice over.
                        other => {
                            let Ty::Aggregate(inner) =
                                held.variants[at].fields[position].ty.clone()
                            else {
                                return Err(unlowered("a pattern inside a pattern", other.span()));
                            };
                            let (named, held_by) = self.arm_pattern(other, inner)?;
                            // Only where the inner pattern always applies.
                            // One that has to be tested would need a
                            // condition of its own, and the arm has one
                            // condition.
                            if named.len() != self.layout(inner).variants.len() {
                                return Err(unlowered(
                                    "a pattern inside a pattern that has to be tested",
                                    other.span(),
                                ));
                            }
                            for (path, name) in held_by {
                                let mut reached = vec![(layout, at, position)];
                                reached.extend(path);
                                bindings.push((reached, name));
                            }
                        }
                    }
                }
                (vec![at], bindings)
            }
            ast::Pattern::OneOf {
                alternatives,
                span: _,
            } => {
                let mut variants = Vec::new();
                for alternative in alternatives {
                    let (named, _) = self.arm_pattern(alternative, layout)?;
                    variants.extend(named);
                }
                (variants, Vec::new())
            }
            other => return Err(unlowered("this pattern", other.span())),
        })
    }
}

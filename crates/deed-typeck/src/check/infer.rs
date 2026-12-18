use super::*;

impl<'a> Checker<'a> {
    pub(super) fn infer(&mut self, expr: &'a Expr) -> Ty {
        let ty = self.infer_inner(expr);
        self.types.record_expr(expr.span(), ty.clone());
        ty
    }

    pub(super) fn infer_inner(&mut self, expr: &'a Expr) -> Ty {
        match expr {
            Expr::Int { .. } => Ty::Int,
            Expr::Str { .. } => Ty::Str,
            Expr::Bool { .. } => Ty::Bool,
            Expr::Unit(_) => Ty::Unit,
            Expr::Error(_) => Ty::Unknown,

            Expr::Ident(ident) => self.ident_ty(ident),

            Expr::Field { receiver, name, .. } => {
                // `Int.max` is a number rather than a field of anything, and
                // the resolution is asked first so a file that declared its
                // own `Int` still means what it wrote.
                if self.resolutions.resolution(name.span).is_none() && expr.int_limit().is_some() {
                    return Ty::Int;
                }
                // A qualified variant with no payload (`Color.Red`) has its
                // receiver spelled as a type name. Inferring the receiver
                // first reported `Color` as a non-value; the resolved member
                // says this path is a value without looking at `Color` as an
                // expression at all.
                if let Some(def) = self.resolutions.resolution(name.span)
                    && self.resolutions.def(def).kind == DefKind::Variant
                {
                    return self.variant_ty(def);
                }
                let receiver_ty = self.infer(receiver);
                // A resolved name here means the `.` was qualification, which
                // name resolution already settled. Nothing to look up.
                if let Some(def) = self.resolutions.resolution(name.span) {
                    return match self.resolutions.def(def).kind {
                        DefKind::Variant => self.variant_ty(def),
                        DefKind::EffectOp => {
                            self.not_a_value(name, "an effect operation");
                            Ty::Unknown
                        }
                        _ => Ty::Unknown,
                    };
                }
                self.field_ty(&receiver_ty, name)
            }

            Expr::Call { callee, args, .. } => self.infer_call(callee, args, expr.span()),

            Expr::List { elements, .. } => self.infer_list(elements),

            Expr::StructLit { path, fields, .. } => {
                self.infer_struct_lit(path, fields, expr.span())
            }

            Expr::Unary { op, operand, .. } => {
                let ty = self.infer(operand);
                let widened = self.widen(&ty);
                if widened.absorbs() {
                    return Ty::Unknown;
                }
                match op {
                    UnaryOp::Neg => {
                        self.assign(&widened, &Ty::Int, Some(operand), operand.span(), None);
                        Ty::Int
                    }
                    UnaryOp::Not => {
                        self.assign(&widened, &Ty::Bool, Some(operand), operand.span(), None);
                        Ty::Bool
                    }
                }
            }

            Expr::Binary {
                op, lhs, rhs, span, ..
            } => {
                let left = self.infer(lhs);
                let right = self.infer(rhs);
                let left = self.widen(&left);
                let right = self.widen(&right);
                self.binary_ty(*op, &left, &right, lhs, rhs, *span)
            }

            // `?` unwraps the success case and propagates the failure one, so
            // it only means something inside a function that can fail.
            Expr::Try { operand, span } => {
                let ty = self.infer(operand);
                if ty.absorbs() {
                    return Ty::Unknown;
                }

                let Ty::Result(ok_ty, err_ty) = ty else {
                    let described = self.types.describe(&ty);
                    self.emit(
                        Diagnostic::error(
                            codes::NOT_A_RESULT,
                            self.file,
                            *span,
                            format!("`?` needs a `Result`, and this is {described}"),
                        )
                        .with_primary_label("not a Result")
                        .with_note("`?` returns the error case and unwraps the success case"),
                    );
                    return Ty::Unknown;
                };

                match self.returns.last().cloned() {
                    Some(ReturnSite::Function {
                        ty: Ty::Result(_, expected_err),
                        span: ret_span,
                    }) => self.assign(
                        &err_ty,
                        &expected_err,
                        None,
                        operand.span(),
                        Some((
                            None,
                            ret_span,
                            "the error type this function returns".to_string(),
                        )),
                    ),
                    Some(ReturnSite::Function {
                        ty: other,
                        span: ret_span,
                    }) if !other.absorbs() => {
                        let described = self.types.describe(&other);
                        self.emit(
                            Diagnostic::error(
                                codes::TRY_NEEDS_RESULT_RETURN,
                                self.file,
                                *span,
                                format!("`?` can only be used in a function returning a `Result`, and this one returns {described}"),
                            )
                            .with_primary_label("nowhere to propagate the error to")
                            .with_secondary(ret_span, "the declared return type"),
                        );
                    }
                    Some(ReturnSite::Closure {
                        returned: Some((Ty::Result(_, expected_err), ret_span)),
                        ..
                    }) => self.assign(
                        &err_ty,
                        &expected_err,
                        None,
                        operand.span(),
                        Some((
                            None,
                            ret_span,
                            "the error type this closure returns".to_string(),
                        )),
                    ),
                    Some(ReturnSite::Closure {
                        returned: Some((other, ret_span)),
                        ..
                    }) if !other.absorbs() => {
                        let described = self.types.describe(&other);
                        self.emit(
                            Diagnostic::error(
                                codes::TRY_NEEDS_RESULT_RETURN,
                                self.file,
                                *span,
                                format!("`?` can only be used in a closure returning a `Result`, and this one returns {described}"),
                            )
                            .with_primary_label("nowhere to propagate the error to")
                            .with_secondary(ret_span, "the closure's return type"),
                        );
                    }
                    Some(ReturnSite::Closure { returned: None, .. }) => {
                        // The closure's return type is not known until its body
                        // has been checked; remember the error type and compare
                        // it with the finished closure type below.
                        if let Some(ReturnSite::Closure { tried, .. }) = self.returns.last_mut() {
                            tried.push((*err_ty, *span));
                        }
                    }
                    None => {
                        if let Some(what) = self.outside_function {
                            self.emit(
                                Diagnostic::error(
                                    codes::TRY_NEEDS_RESULT_RETURN,
                                    self.file,
                                    *span,
                                    format!("`?` can only be used in a function returning a `Result`, and this is {what}"),
                                )
                                .with_primary_label("nowhere to propagate the error to"),
                            );
                        }
                    }
                    _ => {}
                }

                *ok_ty
            }

            Expr::If {
                condition,
                then_branch,
                else_branch,
                ..
            } => self.check_if(condition, then_branch, else_branch.as_deref(), None),

            Expr::Match {
                scrutinee,
                arms,
                span,
            } => self.infer_match(scrutinee, arms, *span),

            Expr::For {
                binder,
                index,
                iterable,
                accumulator,
                keep,
                body,
                span,
            } => self.check_for(Walk {
                binder,
                index: index.as_ref(),
                iterable,
                accumulator: accumulator.as_ref(),
                keep: keep.as_deref(),
                body,
                span: *span,
            }),

            Expr::Block(block) => self.check_block(block),

            Expr::Closure {
                params,
                body,
                span: closure_span,
            } => {
                let mut param_types = Vec::new();
                for param in params {
                    let ty = param
                        .ty
                        .as_ref()
                        .map(|ty| self.lower_type(ty))
                        .unwrap_or(Ty::Unknown);
                    if let Some(def) = self.def_of(&param.name) {
                        self.def_types.insert(def, ty.clone());
                    }
                    param_types.push(ty);
                }
                self.in_closure += 1;
                self.returns.push(ReturnSite::Closure {
                    returned: None,
                    tried: Vec::new(),
                    span: *closure_span,
                });
                let body_ty = self.infer(body);
                let site = self.returns.pop();
                self.in_closure -= 1;
                let ret = match site {
                    Some(ReturnSite::Closure {
                        returned,
                        tried,
                        span: closure_span,
                    }) => {
                        let (ret, ret_span) = match returned {
                            Some((ty, ret_span)) => {
                                if !body_ty.absorbs() {
                                    self.assign(
                                        &body_ty,
                                        &ty,
                                        None,
                                        body.span(),
                                        Some((
                                            None,
                                            ret_span,
                                            "the closure's return type".to_string(),
                                        )),
                                    );
                                }
                                (ty, ret_span)
                            }
                            None => (body_ty, closure_span),
                        };
                        match &ret {
                            Ty::Result(_, expected_err) => {
                                for (err_ty, try_span) in tried {
                                    self.assign(
                                        &err_ty,
                                        expected_err,
                                        None,
                                        try_span,
                                        Some((
                                            None,
                                            ret_span,
                                            "the error type this closure returns".to_string(),
                                        )),
                                    );
                                }
                            }
                            other if !other.absorbs() => {
                                let described = self.types.describe(other);
                                for (_, try_span) in tried {
                                    self.emit(
                                        Diagnostic::error(
                                            codes::TRY_NEEDS_RESULT_RETURN,
                                            self.file,
                                            try_span,
                                            format!("`?` can only be used in a closure returning a `Result`, and this closure returns {described}"),
                                        )
                                        .with_primary_label("nowhere to propagate the error to")
                                        .with_secondary(closure_span, "this closure"),
                                    );
                                }
                            }
                            _ => {}
                        }
                        ret
                    }
                    _ => body_ty,
                };
                Ty::Fn {
                    params: param_types,
                    row: FnRow::Inferred,
                    ret: Box::new(ret),
                }
            }

            Expr::Old { expr, span } => {
                if !self.in_contract {
                    self.emit(
                        Diagnostic::error(
                            codes::CONTRACT_ONLY,
                            self.file,
                            *span,
                            "`old(...)` names a value on entry, and only a `where` or `ensures` clause has an entry",
                        )
                        .with_primary_label("outside a contract"),
                    );
                }
                self.infer(expr)
            }
            Expr::Unchanged { effect, span } => {
                if let Some(def) = self.def_of(&effect.effect) {
                    let data = self.resolutions.def(def);
                    let is_effect = data.kind == DefKind::Effect
                        || (data.kind == DefKind::Import
                            && self
                                .resolutions
                                .import(def)
                                .is_some_and(|export| export.kind == ExportKind::Effect));
                    if !is_effect {
                        let what = data.kind.describe();
                        let name = effect.effect.name.clone();
                        self.emit(
                            Diagnostic::error(
                                codes::UNCHANGED_NEEDS_EFFECT,
                                self.file,
                                *span,
                                format!("`unchanged` compares handler state, and `{name}` is {what}, not an effect"),
                            )
                            .with_primary_label("not an effect")
                            .with_note("write the effect whose state must stay the same, as `unchanged(Counter)`"),
                        );
                    }
                }
                if !self.in_contract {
                    self.emit(
                        Diagnostic::error(
                            codes::CONTRACT_ONLY,
                            self.file,
                            *span,
                            "`unchanged(...)` compares handler state across a call, and only a `where` or `ensures` clause describes a call",
                        )
                        .with_primary_label("outside a contract")
                        .with_note("write it in an `ensures` clause, as `ok => unchanged(Effect)`"),
                    );
                }
                Ty::Bool
            }

            Expr::With { handlers, body, .. } => {
                for handler in handlers {
                    let ty = self.infer(handler);
                    self.state_was_given(handler);
                    self.require_handler(handler, &ty);
                }
                self.check_block(body)
            }
        }
    }

    /// Refuses a `with` item whose type is not a handler declaration.
    pub(super) fn require_handler(&mut self, handler: &Expr, ty: &Ty) {
        let widened = self.widen(ty);
        if widened.absorbs() {
            return;
        }
        let is_handler = match &widened {
            Ty::Named { def, .. } => {
                matches!(self.types.nominal(*def), Some(Nominal::Handler { .. }))
            }
            Ty::External { .. } => {
                matches!(
                    self.external_item(&widened),
                    Some(SurfaceItem::Handler { .. })
                )
            }
            _ => false,
        };
        if is_handler {
            return;
        }
        let described = self.types.describe(&widened);
        self.emit(
            Diagnostic::error(
                codes::NOT_A_HANDLER,
                self.file,
                handler.span(),
                format!("`with` installs handlers, and this is {described}"),
            )
            .with_primary_label("not a handler"),
        );
    }

    /// A handler installed by name alone, with the state it declared left out.
    ///
    /// `with H { n: 0 }` is checked as a literal, so leaving a field out or
    /// naming one that is not there is already `DEED4002`. `with H { .. }`
    /// parses as the handler on its own followed by the block, the literal
    /// check never ran, and the missing field waited for the interpreter.
    /// Nothing about it needs waiting for: the state is declared here and
    /// whether a value was written is a fact about the source. See #820.
    pub(super) fn state_was_given(&mut self, handler: &'a Expr) {
        let Expr::Ident(ident) = handler else {
            return;
        };
        let Some(def) = self.def_of(ident) else {
            return;
        };
        match self.resolutions.def(def).kind {
            DefKind::Handler => {
                let Some(Nominal::Handler { state }) = self.types.nominal(def) else {
                    return;
                };
                let state = state.clone();
                let name = self.types.name_of(def).to_string();
                let declared_here = self.resolutions.def(def).span;
                self.check_literal_fields(
                    &state,
                    &[],
                    ident.span,
                    &name,
                    0,
                    Some((None, declared_here)),
                );
            }
            DefKind::Import => {
                let Some(module) = self.resolutions.import_module(def).map(str::to_string) else {
                    return;
                };
                let name = self.resolutions.def(def).name.clone();
                let Some(SurfaceItem::Handler {
                    state,
                    state_spans,
                    declared: at,
                }) = self.world.get(&module, &name)
                else {
                    return;
                };
                let state = state.clone();
                let state_spans = state_spans.clone();
                let at = *at;
                let declared = external_fields(&state, Some((&state_spans, at.file)));
                self.check_literal_fields(
                    &declared,
                    &[],
                    ident.span,
                    &name,
                    0,
                    Some((Some(at.file), at.span)),
                );
            }
            _ => {}
        }
    }

    /// Refuses a closure that names the handler state around it.
    ///
    /// Handler state is the one mutable thing in the language and its lifetime
    /// is the `with` block that installed the handler. A closure's is not: it
    /// is a value, it leaves through a function type, and it can be called
    /// after the block has ended or underneath a different handler entirely.
    /// The interpreter used to answer such a read out of whichever handler was
    /// innermost when the call landed, which is a wrong number rather than a
    /// refusal whenever two handlers share a state name.
    ///
    /// Capturing the handler was the other way out and it is refused here
    /// instead, because the closure's type would not say it. `Fn() -> Int`
    /// says the value takes nothing and performs nothing, and one that is also
    /// a live window onto a particular handler's state carries an input and a
    /// lifetime through a signature that mentions neither. See
    /// `design/03-effects.md`.
    ///
    /// Lexical rather than about where the closure ends up. Working out
    /// whether a particular closure escapes is escape analysis, and the reason
    /// a closure's effects are charged to whoever wrote it is that this
    /// language does not want to have to answer that question.
    pub(super) fn closed_over_state(&mut self, ident: &Ident, def: DefId, label: &str) {
        if self.in_closure == 0 || self.resolutions.def(def).kind != DefKind::State {
            return;
        }
        let declared = self.resolutions.def(def).span;
        let name = ident.name.clone();
        self.emit(
            Diagnostic::error(
                codes::CLOSURE_OVER_STATE,
                self.file,
                ident.span,
                format!("`{name}` is handler state, and this closure can outlive the handler"),
            )
            .with_primary_label(label)
            .with_secondary(declared, "the handler state it names")
            .with_note(
                "a closure captures the frame by value, so read the state into a local and let the closure carry that number",
            )
            .with_note(
                "a handler lives as long as the `with` block that installed it, and nothing in the closure's type says which handler it came from",
            ),
        );
    }

    pub(super) fn ident_ty(&mut self, ident: &Ident) -> Ty {
        let Some(def) = self.def_of(ident) else {
            return Ty::Unknown;
        };
        self.closed_over_state(ident, def, "read inside a closure");
        if let Some(ty) = self.def_types.get(&def) {
            return ty.clone();
        }
        match self.resolutions.def(def).kind {
            DefKind::Function => match self.signatures.get(&def) {
                // One expression has one type here, and a generic function
                // named rather than called has as many as there are ways to
                // call it. Making this work needs a polymorphic value, which
                // is a much larger thing than substituting at a call site.
                Some(signature) if !signature.generics.is_empty() => {
                    let names: Vec<&str> = signature
                        .generics
                        .iter()
                        .map(|(name, _)| name.as_str())
                        .collect();
                    let names = names.join(", ");
                    self.emit(
                        Diagnostic::error(
                            codes::GENERIC_AS_VALUE,
                            self.file,
                            ident.span,
                            format!(
                                "`{}` is generic, so naming it does not say what it is",
                                ident.name
                            ),
                        )
                        .with_primary_label(format!("nothing here says what `{names}` is"))
                        .with_note(
                            "call it, or write a closure that calls it at the type you want",
                        ),
                    );
                    Ty::Unknown
                }
                Some(signature) => Ty::Fn {
                    params: signature.params.iter().map(|p| p.ty.clone()).collect(),
                    row: signature.row.clone(),
                    ret: Box::new(signature.ret.clone()),
                },
                None => Ty::Unknown,
            },
            DefKind::Variant => self.variant_ty(def),
            DefKind::Import => self.imported_value_ty(def, ident),
            // A type name is not a value. Leaving this as `Unknown` would be
            // worse than wrong: `Unknown` absorbs, so `Io.write(Console, "hi")`
            // would sail through and the capability system would be decorative.
            DefKind::Type | DefKind::Record | DefKind::Choice => {
                self.not_a_value(ident, "a type");
                Ty::Unknown
            }
            DefKind::Effect => {
                self.not_a_value(ident, "an effect");
                Ty::Unknown
            }
            // A builtin with a signature is a function, so it has a type like
            // any other. The rest of the prelude is type names, and naming one
            // where a value belongs is the mistake `DEED4019` exists for.
            DefKind::Builtin => match self.signatures.get(&def) {
                Some(signature) => Ty::Fn {
                    params: signature.params.iter().map(|p| p.ty.clone()).collect(),
                    row: signature.row.clone(),
                    ret: Box::new(signature.ret.clone()),
                },
                // #818: these work on any type, so there is no one signature to
                // hand back. `Unknown` absorbs, so a bare one used to compare
                // equal to anything and reach the interpreter, which has no
                // value to give it either.
                None if GENERIC_BUILTINS.contains(&ident.name.as_str()) => {
                    self.not_a_value(ident, "a builtin that works on any type");
                    Ty::Unknown
                }
                None => {
                    self.not_a_value(ident, "a type");
                    Ty::Unknown
                }
            },
            // A handler names itself in a `with` block. It is not a value
            // anybody can do anything with, but it is a name for something,
            // and a name with no type is a name nothing is checked against.
            DefKind::Handler => Ty::Named {
                def,
                args: Vec::new(),
            },
            DefKind::TypeParam => {
                self.not_a_value(ident, "a type parameter");
                Ty::Unknown
            }
            DefKind::RowParam => {
                self.not_a_value(ident, "a row variable");
                Ty::Unknown
            }
            _ => Ty::Unknown,
        }
    }

    /// The type an imported name denotes when used as a value.
    pub(super) fn imported_value_ty(&mut self, def: DefId, ident: &Ident) -> Ty {
        let Some(module) = self.resolutions.import_module(def) else {
            return Ty::Unknown;
        };
        match self.world.get(module, &ident.name) {
            // Generic, so naming it says as little here as it does at home.
            // The message is the same one a local generic function gets,
            // because it is the same mistake and a module boundary does not
            // make it a different one.
            Some(SurfaceItem::Function { generics, .. }) if !generics.is_empty() => {
                let names = generics.join(", ");
                self.emit(
                    Diagnostic::error(
                        codes::GENERIC_AS_VALUE,
                        self.file,
                        ident.span,
                        format!(
                            "`{}` is generic, so naming it does not say what it is",
                            ident.name
                        ),
                    )
                    .with_primary_label(format!("nothing here says what `{names}` is"))
                    .with_note("call it, or write a closure that calls it at the type you want"),
                );
                Ty::Unknown
            }
            Some(SurfaceItem::Function {
                params, ret, row, ..
            }) => Ty::Fn {
                params: params.clone(),
                row: row.clone(),
                ret: Box::new(ret.clone()),
            },
            // A variant is a value of its choice. One with a payload written
            // bare is still that type; the struct literal path is what checks
            // the payload, and it is reached from somewhere else.
            Some(SurfaceItem::Variant {
                choice, generics, ..
            }) => Ty::External {
                module: Rc::from(module),
                name: Rc::clone(choice),
                args: vec![Ty::Unknown; generics.len()],
            },
            Some(SurfaceItem::Record { .. } | SurfaceItem::Choice { .. }) => {
                self.not_a_value(ident, "a type");
                Ty::Unknown
            }
            Some(SurfaceItem::Refinement { .. } | SurfaceItem::Alias { .. }) => {
                self.not_a_value(ident, "a type");
                Ty::Unknown
            }
            Some(SurfaceItem::Effect { .. }) => {
                // `Counter.bump` where `Counter` was imported does not resolve
                // to an operation yet, so the checker sees the effect name in
                // what looks like value position. Complaining here would be a
                // message about the wrong thing, and the effects pass already
                // says the row cannot be verified.
                Ty::Unknown
            }
            // A handler names itself in a `with` block, which goes through
            // here. It is not a value, but it is a name for something, and
            // leaving it as unknown would leave a hole in the one file that
            // could tell us about it.
            Some(SurfaceItem::Handler { .. }) => Ty::External {
                module: Rc::from(module),
                name: Rc::from(ident.name.as_str()),
                args: Vec::new(),
            },
            None => Ty::Unknown,
        }
    }

    pub(super) fn not_a_value(&mut self, ident: &Ident, what: &str) {
        let name = &ident.name;
        let mut diagnostic = Diagnostic::error(
            codes::NOT_A_VALUE,
            self.file,
            ident.span,
            format!("`{name}` is {what}, not a value"),
        )
        .with_primary_label(format!("`{name}` cannot be used here"));

        if matches!(
            name.as_str(),
            "System" | "Console" | "Clock" | "Dir" | "Net"
        ) {
            diagnostic = diagnostic.with_note(format!(
                "a `{name}` cannot be constructed, only received, which is the point: \
                 a function that was not handed one cannot reach one"
            ));
        }

        if GENERIC_BUILTINS.contains(&name.as_str()) {
            diagnostic = diagnostic.with_note(format!(
                "`{name}` works on any type, so it has no one type to be a value of; \
                 call it rather than naming it"
            ));
        }

        self.emit(diagnostic);
    }

    /// The type a variant produces, which is the choice it belongs to.
    ///
    /// Written bare, so nothing says what its type arguments are. A choice
    /// with parameters comes back applied to unknowns, which absorb, and that
    /// is the same answer `[]` gets for its element type: nothing was said, so
    /// nothing is claimed.
    pub(super) fn variant_ty(&self, variant: DefId) -> Ty {
        let Some(def) = self.resolutions.def(variant).parent else {
            return Ty::Unknown;
        };
        // A variant reached as `Choice.Variant` on an imported choice has the
        // import's definition as its parent, not a local nominal. Its type is
        // the imported choice's external type, with unknown arguments when
        // written bare.
        if self.resolutions.def(def).kind == DefKind::Import {
            let Some(module) = self.resolutions.import_module(def) else {
                return Ty::Unknown;
            };
            let name = self.resolutions.def(def).name.clone();
            let arity = match self.world.get(module, &name) {
                Some(SurfaceItem::Choice { generics, .. }) => generics.len(),
                _ => 0,
            };
            return Ty::External {
                module: Rc::from(module),
                name: Rc::from(name.as_str()),
                args: vec![Ty::Unknown; arity],
            };
        }
        Ty::Named {
            def,
            args: vec![Ty::Unknown; self.nominal_generics.get(&def).map_or(0, Vec::len)],
        }
    }

    pub(super) fn field_ty(&mut self, receiver: &Ty, name: &Ident) -> Ty {
        if receiver.absorbs() {
            return Ty::Unknown;
        }

        // `System` is the root of all authority, and its fields are the
        // narrower capabilities it carries. Handing one of them to a function
        // gives that function exactly that and nothing else.
        if receiver == &capability("System") {
            let narrower = match name.name.as_str() {
                "console" => Some("Console"),
                "clock" => Some("Clock"),
                "files" => Some("Dir"),
                "net" => Some("Net"),
                _ => None,
            };
            return match narrower {
                Some(narrower) => capability(narrower),
                None => {
                    self.emit(
                        Diagnostic::error(
                            codes::NO_SUCH_FIELD,
                            self.file,
                            name.span,
                            format!("`System` carries no `{}`", name.name),
                        )
                        .with_primary_label("no such capability")
                        .with_note("it carries `console`, `clock`, `files` and `net`"),
                    );
                    Ty::Unknown
                }
            };
        }

        let looked_through = self.widen(receiver);
        if let Ty::Named { def, args } = &looked_through
            && let Some(Nominal::Record { fields }) = self.types.nominal(*def)
            && let Some(field) = fields.iter().find(|field| field.name == name.name)
        {
            // The field type as this use of the record sees it. `left` on a
            // `Pair<Int, String>` is an `Int` rather than the `A` the
            // declaration wrote.
            return field.ty.substitute(&bindings_for(args));
        }
        if let Ty::External { args, .. } = &looked_through
            && let Some(SurfaceItem::Record { fields, .. }) = self.external_item(&looked_through)
            && let Some((_, ty)) = fields.iter().find(|(field, _)| *field == name.name)
        {
            return ty.substitute(&bindings_for(args));
        }

        let described = self.types.describe(receiver);
        let mut diagnostic = Diagnostic::error(
            codes::NO_SUCH_FIELD,
            self.file,
            name.span,
            format!("{described} has no field `{}`", name.name),
        )
        .with_primary_label("no such field");

        if let Ty::Named { def, .. } = looked_through
            && let Some(Nominal::Record { fields }) = self.types.nominal(def)
        {
            let available: Vec<&str> = fields.iter().map(|field| field.name.as_str()).collect();
            diagnostic = diagnostic.with_note(format!("it has {}", list(&available)));
            let at = self.resolutions.def(def).span;
            if !at.is_empty() {
                diagnostic = diagnostic.with_secondary(at, "declared here");
            }
        }
        if let Some(SurfaceItem::Record {
            fields,
            declared: at,
            ..
        }) = self.external_item(&looked_through)
        {
            let available: Vec<&str> = fields.iter().map(|(name, _)| name.as_str()).collect();
            diagnostic = diagnostic.with_note(format!("it has {}", list(&available)));
            if !at.span.is_empty() {
                diagnostic = diagnostic.with_secondary_in(at.file, at.span, "declared here");
            }
        }

        // `xs.length()` is what somebody writes on their first day, because
        // every language they came from has methods. `length` is here, it is
        // just a function, and "no such field" sends them looking for a field
        // rather than telling them the call is spelled the other way round.
        if self.resolutions.builtin(&name.name).is_some() {
            diagnostic = diagnostic.with_note(format!(
                "there are no methods: `{name}` is a function and takes the value as its \
                 first argument, so this is written `{name}(x)` rather than `x.{name}()`",
                name = name.name
            ));
        }

        self.emit(diagnostic);
        Ty::Unknown
    }
}

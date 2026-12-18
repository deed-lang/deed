use super::*;

impl<'a> Checker<'a> {
    /// Checks a call against a signature, working out its type parameters
    /// first.
    ///
    /// Every argument is inferred before anything is checked. A generic
    /// signature is not a signature until the arguments have said what its
    /// type parameters are, and it cannot say what the first parameter wanted
    /// without having looked at all of them.
    ///
    /// `name` is what to call it in an arity message, when there is a name
    /// worth using.
    pub(super) fn check_call_against(
        &mut self,
        signature: &Signature,
        callee: &'a Expr,
        args: &'a [Expr],
        span: Span,
        name: Option<String>,
    ) -> Ty {
        if args.len() != signature.params.len() {
            let what = match &name {
                Some(name) => format!("`{name}` takes"),
                None => "this takes".to_string(),
            };
            let mut diagnostic = Diagnostic::error(
                codes::WRONG_ARITY,
                self.file,
                span,
                format!(
                    "{what} {} argument{}, but {} {} given",
                    signature.params.len(),
                    if signature.params.len() == 1 { "" } else { "s" },
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ),
            )
            .with_primary_label("wrong number of arguments");
            if !signature.span.is_empty() {
                diagnostic = match signature.file {
                    Some(other) => {
                        diagnostic.with_secondary_in(other, signature.span, "declared here")
                    }
                    None => diagnostic.with_secondary(signature.span, "declared here"),
                };
            }
            self.emit(diagnostic);
        }

        let actual: Vec<Ty> = args.iter().map(|arg| self.infer(arg)).collect();
        let signature = self.instantiate(signature, &actual);

        // What the name in callee position turned out to mean, which for a
        // generic function is the type it was called at rather than the type
        // it was declared with. Recorded rather than inferred, because
        // inferring it would be a second complaint about a generic function
        // named where a value belongs, and this is a call.
        self.types.record_expr(
            callee.span(),
            Ty::Fn {
                params: signature.params.iter().map(|p| p.ty.clone()).collect(),
                row: signature.row.clone(),
                ret: Box::new(signature.ret.clone()),
            },
        );

        for (index, arg) in args.iter().enumerate() {
            let Some(param) = signature.params.get(index) else {
                continue;
            };
            let param_ty = param.ty.clone();
            let because = (!param.span.is_empty()).then(|| {
                (
                    signature.file,
                    param.span,
                    "the parameter it is passed to".to_string(),
                )
            });
            self.assign(&actual[index], &param_ty, Some(arg), arg.span(), because);
        }

        if let Some(requires) = signature.requires.clone() {
            self.check_preconditions(&requires, args, span, name);
        }
        signature.ret
    }

    /// Whether the call site can answer for what the callee requires.
    ///
    /// `design/02-syntax.md` has always said a precondition is checked at the
    /// call site when it can be proven there. It was not: a `where` clause was
    /// a fact for the callee's body and a check inside the callee at runtime,
    /// and nothing looked at it from where the call was written. So
    /// `halve(0 - 5)` against `where n >= 0` passed the checker in silence and
    /// failed when it ran.
    ///
    /// The runtime check stays whatever happens here, the same way an
    /// `ensures` clause is evaluated on every call whatever tier it landed in.
    /// What this adds is a call that provably breaks the contract being a
    /// mistake at check time rather than at run time, and a tier that says
    /// which calls were settled.
    pub(super) fn check_preconditions(
        &mut self,
        requires: &Requires,
        args: &'a [Expr],
        span: Span,
        name: Option<String>,
    ) {
        let facts = self.facts_for_call(requires, args);
        let called = match &name {
            Some(name) => format!("`{name}`"),
            None => "this".to_string(),
        };

        for clause in requires.clauses() {
            let outcome = self.clause_holds(requires, clause, &facts);

            // Inside an `assert refuses`, a clause that will not hold is the
            // statement being right, so nothing is reported and no tier is
            // recorded: a precondition that is meant to fail is not an
            // obligation anybody discharged, and counting one would say the
            // corpus is less proven than it is. What is recorded is that
            // somebody is aiming at this contract. The compiled backend drops
            // a callee's check when every recorded call proved the clause,
            // and this call is the one that needs the check to still be there.
            if self.refuting {
                if let Some(name) = &name {
                    self.types.push_refuted(name.clone());
                }
                continue;
            }

            let (tier, reason) = match outcome {
                Truth::Always => (Tier::Proven, None),
                Truth::Never => {
                    let diagnostic = Diagnostic::error(
                        codes::BROKEN_PRECONDITION,
                        self.file,
                        span,
                        format!("this call does not satisfy what {called} requires"),
                    )
                    .with_primary_label("the precondition does not hold here");
                    let diagnostic = match &requires.origin {
                        Origin::Here { .. } => {
                            diagnostic.with_secondary(clause.span(), "the clause it has to satisfy")
                        }
                        Origin::Elsewhere { file, .. } => diagnostic.with_secondary_in(
                            *file,
                            clause.span(),
                            "the clause it has to satisfy",
                        ),
                    };
                    self.emit(diagnostic.with_note(
                        "a precondition failure is a mistake in the caller, so it is reported here rather than inside the function",
                    ));
                    (Tier::Guarded, None)
                }
                Truth::Unknown(reason) => (Tier::Guarded, Some(reason)),
            };

            self.types.push_precondition(Precondition {
                span,
                tier,
                callee: name.clone().unwrap_or_default(),
                reason,
            });
        }
    }

    /// Whether one clause holds, read the way the module that wrote it meant.
    ///
    /// A clause written here is read with this module's resolver. One that
    /// crossed a boundary is read against the roles its own module worked out,
    /// and against nothing else: a call inside it names a function this side
    /// cannot look up, so it promises nothing rather than promising whatever a
    /// function of the same name here would.
    pub(super) fn clause_holds(&self, requires: &Requires, clause: &Expr, facts: &Facts) -> Truth {
        match &requires.origin {
            Origin::Here { .. } => {
                let (def_of, call) = self.env();
                let refined = self.refinements();
                let env = facts::Env {
                    def_of: &def_of,
                    length: self.resolutions.builtin("length"),
                    call: &call,
                    refined: &refined,
                };
                facts::holds(clause, facts, &env)
            }
            Origin::Elsewhere { declared, .. } => {
                let def_of = |expr: &Expr| match expr {
                    Expr::Ident(ident) => declared.name_at(ident.span).map(imported_name),
                    _ => None,
                };
                let env = facts::Env {
                    def_of: &def_of,
                    length: Some(imported_name(ClauseName::Length)),
                    call: &|_| Promise::any(),
                    // No type table on this side of the boundary, and the
                    // clause arrived without one.
                    refined: &|_| Range::ANY,
                };
                let outcome = facts::holds(clause, facts, &env);
                facts::thinned_by_boundary(clause, &env, outcome)
            }
        }
    }

    /// The caller's facts, said in the callee's parameter names.
    ///
    /// A clause talks about parameters and the facts are about arguments, so
    /// one has to be translated into the other. Each parameter gets the range
    /// of what was passed there, and where the argument is itself a term the
    /// differences between arguments come across too, which is what lets
    /// `where index < length(items)` be settled by a caller that checked the
    /// length.
    ///
    /// Nothing else crosses. A fact about a caller's local is not a fact about
    /// anything the clause can name.
    pub(super) fn facts_for_call(&mut self, requires: &Requires, args: &'a [Expr]) -> Facts {
        let mut mapped = Facts::new();
        let mut pairs: Vec<(facts::Term, facts::Term)> = Vec::new();

        for (index, arg) in args.iter().enumerate() {
            let Some(Some(param)) = requires.params.get(index).copied() else {
                continue;
            };
            let range = self.range_of(arg);
            mapped.set(param, range);

            // How long the argument is, said about the parameter, so a clause
            // written as `index < length(items)` has something to compare
            // against. A name brings whatever the caller knows and a literal
            // brings its own size.
            let length = {
                let (def_of, call) = self.env();
                let refined = self.refinements();
                let env = facts::Env {
                    def_of: &def_of,
                    length: self.resolutions.builtin("length"),
                    call: &call,
                    refined: &refined,
                };
                facts::length_of(arg, &self.facts, &env)
            };
            mapped.narrow(facts::Term::Length(param), length);

            if let Some(term) = self.term_of(arg) {
                pairs.push((facts::Term::Name(param), term));
                if let facts::Term::Name(passed) = term {
                    pairs.push((facts::Term::Length(param), facts::Term::Length(passed)));
                }
            }
        }

        for (left, from_left) in &pairs {
            for (right, from_right) in &pairs {
                let known = self.facts.difference(*from_left, *from_right);
                if !known.is_any() {
                    mapped.narrow_difference(*left, *right, known);
                }
            }
        }
        mapped
    }

    /// What a fact could be attached to, for an expression in this body.
    pub(super) fn term_of(&self, expr: &Expr) -> Option<facts::Term> {
        let (def_of, call) = self.env();
        let refined = self.refinements();
        let env = facts::Env {
            def_of: &def_of,
            length: self.resolutions.builtin("length"),
            call: &call,
            refined: &refined,
        };
        facts::term_of(expr, &env)
    }

    /// What a return type alone promises about the value coming back.
    ///
    /// A `Result` promises nothing usable here: the call site holds the
    /// wrapper, not the payload, and giving a range to a `Result` would be
    /// answering a question nobody asked.
    pub(super) fn guarantee_of(&mut self, ret: &Ty) -> Guarantee {
        match ret {
            Ty::Named { def, .. } => Guarantee::of(self.refinement_range(*def)),
            _ => Guarantee::any(),
        }
    }

    // -- types -------------------------------------------------------------

    pub(super) fn lower_type(&mut self, ty: &Type) -> Ty {
        match ty {
            Type::Unit(_) => Ty::Unit,
            Type::Error(_) => Ty::Unknown,
            Type::Named { name, args, span } => {
                // Arguments are lowered whatever happens, so mistakes inside
                // them get reported even when the head is not generic.
                let lowered_args: Vec<Ty> = args.iter().map(|arg| self.lower_type(arg)).collect();

                let Some(def) = self.def_of(name) else {
                    return Ty::Unknown;
                };

                let base = match self.resolutions.def(def).kind {
                    DefKind::Builtin => match name.name.as_str() {
                        "Int" => Ty::Int,
                        "String" => Ty::Str,
                        "Bool" => Ty::Bool,
                        // Capabilities are opaque. There is nothing to know
                        // about one except that you were handed it, and there
                        // is exactly one `Console`, so it is named under the
                        // prelude rather than under this module.
                        "System" | "Console" | "Clock" | "Dir" | "Net" => capability(&name.name),
                        "Result" => {
                            if lowered_args.len() == 2 {
                                return Ty::Result(
                                    Box::new(lowered_args[0].clone()),
                                    Box::new(lowered_args[1].clone()),
                                );
                            }
                            self.emit(
                                Diagnostic::error(
                                    codes::NOT_GENERIC,
                                    self.file,
                                    *span,
                                    format!(
                                        "`Result` takes exactly two type arguments, and {} {} given",
                                        lowered_args.len(),
                                        if lowered_args.len() == 1 { "was" } else { "were" }
                                    ),
                                )
                                .with_primary_label("wrong number of type arguments")
                                .with_note("it is written `Result<Value, Error>`"),
                            );
                            return Ty::Unknown;
                        }
                        "List" => {
                            if lowered_args.len() == 1 {
                                return Ty::List(Box::new(lowered_args[0].clone()));
                            }
                            self.emit(
                                Diagnostic::error(
                                    codes::NOT_GENERIC,
                                    self.file,
                                    *span,
                                    format!(
                                        "`List` takes exactly one type argument, and {} were given",
                                        lowered_args.len()
                                    ),
                                )
                                .with_primary_label("wrong number of type arguments")
                                .with_note("it is written `List<Element>`"),
                            );
                            return Ty::Unknown;
                        }
                        _ => Ty::Unknown,
                    },
                    // A name from another module. It has a type now, and the
                    // identity is the module path and the name rather than a
                    // `DefId`, which cannot mean anything outside the table it
                    // came from.
                    DefKind::Import => return self.imported_ty(def, name, &lowered_args, *span),
                    DefKind::Record | DefKind::Choice => {
                        let arity = self.nominal_generics.get(&def).map_or(0, Vec::len);
                        let declared_here = self.resolutions.def(def).span;
                        if !self.check_type_arity(
                            &name.name,
                            arity,
                            lowered_args.len(),
                            *span,
                            Some((None, declared_here)),
                        ) {
                            return Ty::Unknown;
                        }
                        return Ty::Named {
                            def,
                            args: lowered_args,
                        };
                    }
                    DefKind::Type => {
                        // An alias expands, so its parameters are substituted
                        // here rather than carried. `Table<String, Int>` is
                        // `List<Entry<String, Int>>` and there is no `Table`
                        // afterwards, which is what makes it a name for a type
                        // rather than a type.
                        let arity = self.nominal_generics.get(&def).map_or(0, Vec::len);
                        let declared_here = self.resolutions.def(def).span;
                        if !self.check_type_arity(
                            &name.name,
                            arity,
                            lowered_args.len(),
                            *span,
                            Some((None, declared_here)),
                        ) {
                            return Ty::Unknown;
                        }
                        let target = self.alias_ty(def);
                        if lowered_args.is_empty() {
                            return target;
                        }
                        let bindings: HashMap<usize, Ty> =
                            lowered_args.iter().cloned().enumerate().collect();
                        return target.substitute(&bindings);
                    }
                    // A type parameter of the function being checked. It only
                    // means anything inside that declaration, and every call
                    // site substitutes it away.
                    DefKind::TypeParam => match self.type_params.get(&def) {
                        Some((index, name)) => Ty::Param {
                            index: *index,
                            name: Rc::clone(name),
                        },
                        None => Ty::Unknown,
                    },
                    other => {
                        let mut diagnostic = Diagnostic::error(
                            codes::NOT_A_TYPE,
                            self.file,
                            name.span,
                            format!("`{}` is a {}, not a type", name.name, other.describe()),
                        )
                        .with_primary_label("not a type");
                        // Same pin the imported path already has: the name is a
                        // real declaration of the wrong kind, and "declared here"
                        // is where that kind is written.
                        let at = self.resolutions.def(def).span;
                        if !at.is_empty() {
                            diagnostic = diagnostic.with_secondary(at, "declared here");
                        }
                        self.emit(diagnostic);
                        Ty::Unknown
                    }
                };

                if !lowered_args.is_empty() && !base.absorbs() {
                    let described = self.types.describe(&base);
                    self.emit(
                        Diagnostic::error(
                            codes::NOT_GENERIC,
                            self.file,
                            *span,
                            format!("{described} does not take type arguments"),
                        )
                        .with_primary_label("unexpected type arguments")
                        .with_note("a function, a record and a choice may be generic; an alias and an effect may not"),
                    );
                }

                base
            }

            Type::Fn {
                params, row, ret, ..
            } => Ty::Fn {
                params: params.iter().map(|param| self.lower_type(param)).collect(),
                row: FnRow::Declared(self.rows.normalised(row)),
                ret: Box::new(self.lower_type(ret)),
            },
        }
    }

    /// Whether a type was applied to as many arguments as it was declared
    /// with.
    ///
    /// Exactly as many, in both directions. A signature is complete, so a
    /// `Pair` written with no arguments is as much a hole in one as a
    /// parameter with no type is, and filling it in with unknowns would make
    /// every use of it agree with everything.
    pub(super) fn check_type_arity(
        &mut self,
        name: &str,
        wanted: usize,
        given: usize,
        span: Span,
        declared_here: Option<(Option<FileId>, Span)>,
    ) -> bool {
        if wanted == given {
            return true;
        }

        let written = if wanted == 0 {
            format!("`{name}` takes no type arguments")
        } else {
            format!(
                "`{name}` takes {wanted} type argument{}",
                if wanted == 1 { "" } else { "s" }
            )
        };
        let mut diagnostic = Diagnostic::error(
            codes::NOT_GENERIC,
            self.file,
            span,
            format!(
                "{written}, and {given} {} given",
                if given == 1 { "was" } else { "were" }
            ),
        )
        .with_primary_label("wrong number of type arguments")
        .with_note(
            "a type argument is written out rather than left to be worked out, because a type is a signature's business and a signature is complete",
        );
        // The arity lives on the declaration. Without this pin the reader is
        // left counting angle brackets against a name that is already known.
        if let Some((file, at)) = declared_here
            && !at.is_empty()
        {
            diagnostic = match file {
                Some(other) => diagnostic.with_secondary_in(other, at, "declared here"),
                None => diagnostic.with_secondary(at, "declared here"),
            };
        }
        self.emit(diagnostic);
        false
    }

    /// The type an imported name denotes when used in type position.
    ///
    /// A transparent alias is expanded, because it was not a distinct type
    /// where it was declared and crossing a module boundary does not make it
    /// one. A refinement stays nominal for the same reason it does at home.
    pub(super) fn imported_ty(&mut self, def: DefId, name: &Ident, args: &[Ty], span: Span) -> Ty {
        let Some(module) = self.resolutions.import_module(def) else {
            return Ty::Unknown;
        };

        let arity = match self.world.get(module, &name.name) {
            Some(
                SurfaceItem::Record { generics, .. }
                | SurfaceItem::Choice { generics, .. }
                | SurfaceItem::Alias { generics, .. },
            ) => generics.len(),
            _ => 0,
        };
        let external = Ty::External {
            module: Rc::from(module),
            name: Rc::from(name.name.as_str()),
            args: args.to_vec(),
        };

        match self.world.get(module, &name.name) {
            // An alias is expanded, so it is whatever it was declared as and
            // takes nothing of its own beyond the parameters it wrote down. A
            // parameter on a refinement is a different question about what a
            // predicate may say, and `DEED4028` refuses it at the declaration.
            // The surface does not carry a declaration span for aliases yet.
            Some(SurfaceItem::Alias { target, .. }) => {
                let target = target.clone();
                if !self.check_type_arity(&name.name, arity, args.len(), span, None) {
                    return Ty::Unknown;
                }
                if args.is_empty() {
                    return target;
                }
                let bindings: HashMap<usize, Ty> = args.iter().cloned().enumerate().collect();
                target.substitute(&bindings)
            }
            Some(SurfaceItem::Record { declared, .. }) => {
                let pin = Some((Some(declared.file), declared.span));
                if !self.check_type_arity(&name.name, arity, args.len(), span, pin) {
                    return Ty::Unknown;
                }
                external
            }
            Some(SurfaceItem::Choice { .. } | SurfaceItem::Refinement { .. }) => {
                // Choice and refinement surfaces do not carry Declared today.
                if !self.check_type_arity(&name.name, arity, args.len(), span, None) {
                    return Ty::Unknown;
                }
                external
            }
            // A function or a handler is not a type, and the resolver already
            // said the name exists, so this is the only place to say what is
            // wrong with using it here.
            Some(other) => {
                let what = match other {
                    SurfaceItem::Function { .. } => "a function",
                    SurfaceItem::Effect { .. } => "an effect",
                    SurfaceItem::Handler { .. } => "a handler",
                    SurfaceItem::Variant { .. } => "a variant",
                    _ => "not a type",
                };
                // Point at the real declaration when the surface carries one.
                // The old secondary used the use-site span and said "declared
                // in `module`", which underlined the mistake twice and never
                // the place the name was written.
                let declared = match other {
                    SurfaceItem::Function { declared, .. }
                    | SurfaceItem::Handler { declared, .. }
                    | SurfaceItem::Variant { declared, .. }
                    | SurfaceItem::Effect { declared, .. } => Some(*declared),
                    _ => None,
                };
                let mut diagnostic = Diagnostic::error(
                    codes::NOT_A_TYPE,
                    self.file,
                    name.span,
                    format!("`{}` is {what}, not a type", name.name),
                )
                .with_primary_label("not a type");
                diagnostic = match declared {
                    Some(at) => diagnostic.with_secondary_in(
                        at.file,
                        at.span,
                        format!("declared in `{module}`"),
                    ),
                    None => diagnostic.with_secondary(name.span, format!("declared in `{module}`")),
                };
                self.emit(diagnostic);
                Ty::Unknown
            }
            // The module was not among the files being compiled, which the
            // resolver already reported. Nothing more to add.
            None => Ty::Unknown,
        }
    }

    /// The declaration behind an external type, if it can be found.
    pub(super) fn external_item(&self, ty: &Ty) -> Option<&'a SurfaceItem> {
        let Ty::External { module, name, .. } = ty else {
            return None;
        };
        self.world.get(module, name)
    }

    /// Expands a type alias. Refinements are nominal and stop here.
    pub(super) fn alias_ty(&mut self, def: DefId) -> Ty {
        if let Some(existing) = self.alias_targets.get(&def) {
            return existing.clone();
        }

        let Some(alias) = self.aliases.get(&def).copied() else {
            return Ty::Unknown;
        };

        if alias.refinement.is_some() {
            let ty = Ty::Named {
                def,
                args: Vec::new(),
            };
            self.alias_targets.insert(def, ty.clone());
            return ty;
        }

        if self.alias_stack.contains(&def) {
            self.emit(
                Diagnostic::error(
                    codes::TYPE_ALIAS_CYCLE,
                    self.file,
                    alias.name.span,
                    format!("the type alias `{}` expands to itself", alias.name.name),
                )
                .with_primary_label("cycle starts here"),
            );
            self.alias_targets.insert(def, Ty::Unknown);
            return Ty::Unknown;
        }

        self.alias_stack.push(def);
        let target = self.lower_type(&alias.ty);
        self.alias_stack.pop();
        self.alias_targets.insert(def, target.clone());
        target
    }

    /// A refinement seen as its base type. Widening is always safe.
    pub(super) fn widen(&self, ty: &Ty) -> Ty {
        if let Ty::Named { def, .. } = ty
            && let Some(Nominal::Refinement { base, .. }) = self.types.nominal(*def)
        {
            return base.clone();
        }
        if let Some(SurfaceItem::Refinement { base }) = self.external_item(ty) {
            return base.clone();
        }
        ty.clone()
    }

    /// Whether a value of one type fits where the other was wanted.
    ///
    /// Componentwise for `Result`, which is what makes `ok(x)` work without
    /// unification: it produces `Result<T, unknown>`, and unknown agrees with
    /// whatever the expected error type turns out to be.
    pub(super) fn compatible(&self, actual: &Ty, expected: &Ty) -> bool {
        if actual.absorbs() || expected.absorbs() {
            return true;
        }
        match (actual, expected) {
            (Ty::Result(a_ok, a_err), Ty::Result(e_ok, e_err)) => {
                self.compatible(a_ok, e_ok) && self.compatible(a_err, e_err)
            }
            // Componentwise for the same reason, which is what makes `[]`
            // work: it produces `List<unknown>`, and unknown agrees with
            // whatever the expected element type turns out to be.
            (Ty::List(actual), Ty::List(expected)) => self.compatible(actual, expected),
            // A declared generic type, compared the same way. The head has to
            // be the same declaration, which is what keeps a `Pair` from being
            // a `Box`, and the arguments are compared one by one, which is
            // what lets a bare `None` be an `Option<Int>`: nothing said what
            // its argument was, so it is unknown, and unknown absorbs.
            (
                Ty::Named { def: a_def, args },
                Ty::Named {
                    def: e_def,
                    args: expected,
                },
            ) => {
                a_def == e_def
                    && args.len() == expected.len()
                    && args
                        .iter()
                        .zip(expected)
                        .all(|(a, e)| self.compatible(a, e))
            }
            (
                Ty::External {
                    module: a_module,
                    name: a_name,
                    args,
                },
                Ty::External {
                    module: e_module,
                    name: e_name,
                    args: expected,
                },
            ) => {
                a_module == e_module
                    && a_name == e_name
                    && args.len() == expected.len()
                    && args
                        .iter()
                        .zip(expected)
                        .all(|(a, e)| self.compatible(a, e))
            }
            // Componentwise, for the same reason `Result` is: a closure with a
            // parameter the checker gave up on should not be a second error on
            // top of the first. Exactly matching otherwise, so a refined
            // parameter is a different function type from an unrefined one and
            // says so, rather than being quietly accepted in one direction.
            //
            // The row is the exception, and the only give in this function.
            // Refinements widen to their base, which is the checker's other
            // one, but that happens in `assign_carrying` after this has
            // already said no. See [`FnRow`].
            (
                Ty::Fn {
                    params: a_params,
                    row: a_row,
                    ret: a_ret,
                },
                Ty::Fn {
                    params: e_params,
                    row: e_row,
                    ret: e_ret,
                },
            ) => {
                a_params.len() == e_params.len()
                    && a_params
                        .iter()
                        .zip(e_params)
                        .all(|(a, e)| self.compatible(a, e))
                    && a_row.within(e_row)
                    && self.compatible(a_ret, e_ret)
            }
            _ => actual == expected,
        }
    }

    /// The value inside `ok(x)` or `err(x)`, when the expression is one.
    ///
    /// Returned separately so blame lands on the value rather than on the
    /// constructor around it, and so a refinement on the success type is
    /// discharged against `x` rather than against a `Result` that has no
    /// range.
    pub(super) fn result_parts<'e>(
        &self,
        expr: Option<&'e Expr>,
    ) -> (Option<&'e Expr>, Option<&'e Expr>) {
        let Some(Expr::Call { callee, args, .. }) = expr else {
            return (None, None);
        };
        let Some(def) = (match &**callee {
            Expr::Ident(ident) => self.def_of(ident),
            _ => None,
        }) else {
            return (None, None);
        };
        if self.resolutions.def(def).kind != DefKind::Builtin {
            return (None, None);
        }
        let inner = args.first();
        match self.resolutions.def(def).name.as_str() {
            "ok" => (inner, None),
            "err" => (None, inner),
            _ => (None, None),
        }
    }

    // -- assignment --------------------------------------------------------

    /// Checks that `actual` may be used where `expected` was required.
    ///
    /// `expr` is the expression producing the value, when there is one. It is
    /// what makes proving a refinement possible at all.
    pub(super) fn assign(
        &mut self,
        actual: &Ty,
        expected: &Ty,
        expr: Option<&Expr>,
        span: Span,
        because: Because,
    ) {
        self.assign_carrying(actual, expected, expr, Carried::default(), span, because);
    }

    /// The same, for a value that nothing in the source names.
    ///
    /// The case this exists for is the number inside the `ok` of a call that
    /// can fail: the expression at hand is the `Result`, the promise was about
    /// the payload, and without this there is nowhere to put the promise on the
    /// way past and no way to tell the runtime what to check.
    pub(super) fn assign_carrying(
        &mut self,
        actual: &Ty,
        expected: &Ty,
        expr: Option<&Expr>,
        carried: Carried,
        span: Span,
        because: Because,
    ) {
        // A function type says what a value of it performs, and whether a
        // value keeps that promise is a question for the pass that knows about
        // rows. Which values owe which row is this pass's question, so it
        // answers it here, before anything short circuits.
        //
        // A row variable is left alone. It has made room for anything, and
        // what it turned out to be is settled at the call site rather than
        // here.
        if let Ty::Fn {
            row: FnRow::Declared(allowed),
            ..
        } = expected
            && !allowed.iter().any(|entry| entry.variable)
        {
            self.types
                .require_row(expr.map(Expr::span).unwrap_or(span), allowed.clone());
        }

        if self.compatible(actual, expected) {
            return;
        }

        // `ok(n)` where the success type is refined. Without this, a guard
        // that establishes a refinement and then returns it fails to type
        // check, which is the ordinary shape for establishing one at all.
        if let (Ty::Result(a_ok, a_err), Ty::Result(e_ok, e_err)) = (actual, expected) {
            let (ok_expr, err_expr) = self.result_parts(expr);
            let ok_span = ok_expr.map(Expr::span).unwrap_or(span);
            let err_span = err_expr.map(Expr::span).unwrap_or(span);

            // A `Result` that came back from a call rather than from an `ok`
            // written here. Nothing names the payload, so its range is what
            // goes down instead of an expression, and the obligation has to
            // say that it is one level inside what it points at.
            let payload = match (ok_expr, expr) {
                (None, Some(expr)) => Carried {
                    range: Some(self.ok_range_of(expr)),
                    inside_ok: true,
                },
                _ => Carried::default(),
            };

            self.assign_carrying(a_ok, e_ok, ok_expr, payload, ok_span, because.clone());
            self.assign(a_err, e_err, err_expr, err_span, because);
            return;
        }

        // `[1, 2]` where the element type is refined. Same reasoning as the
        // `ok` above: the list has no range and nothing to check, the elements
        // do, so the obligation belongs on each of them. Only for a literal
        // written here, because that is the only case where anything names the
        // elements; a list that came back from a call falls through to the
        // mismatch below rather than being quietly accepted.
        if let (Ty::List(a_el), Ty::List(e_el)) = (actual, expected)
            && let Some(Expr::List { elements, .. }) = expr
            && !elements.is_empty()
        {
            let (a_el, e_el) = ((**a_el).clone(), (**e_el).clone());
            for element in elements {
                self.assign(&a_el, &e_el, Some(element), element.span(), because.clone());
            }
            return;
        }

        // Narrowing into a refinement is the interesting direction. The value
        // may already be refined by something else: going sideways is widening
        // out of one and back into the other, and the predicate that arrives is
        // often enough to discharge the predicate that is wanted.
        if let Ty::Named { def, .. } = expected
            && let Some(Nominal::Refinement { base, .. }) = self.types.nominal(*def)
        {
            let base = base.clone();
            // The same question the base type would have been asked, rather
            // than equality. `[]` is a `List<unknown>` and fits a `List<Int>`,
            // so it fits the base of a refinement over one, and the thing
            // wrong with `first_of([])` is the predicate rather than the type.
            // Asking for equality here said "expected NonEmptyList, found
            // List<_>", which is a true sentence about the wrong problem.
            if self.compatible(&self.widen(actual), &base) {
                let subject = match expr {
                    Some(expr) => Some(self.subject_of(expr)),
                    None => carried.range.map(facts::Subject::of),
                };
                self.discharge(*def, subject, expr, span, carried.inside_ok);
                return;
            }
        }

        // Widening out of one is always fine.
        if self.widen(actual) == *expected {
            return;
        }

        let found = self.types.describe(actual);
        let wanted = self.types.describe(expected);
        let mut diagnostic = Diagnostic::error(
            codes::TYPE_MISMATCH,
            self.file,
            span,
            format!("expected {wanted}, found {found}"),
        )
        .with_primary_label(format!("this is {found}"));

        if let Some((file, where_span, why)) = because {
            diagnostic = match file {
                Some(other) => diagnostic.with_secondary_in(other, where_span, why),
                None => diagnostic.with_secondary(where_span, why),
            };
        }

        self.emit(diagnostic);
    }

    /// Tries to prove that a value satisfies a refinement.
    ///
    /// Only constant expressions can be proven today, which is a small slice of
    /// the Proven tier and honestly not much. What matters is that an
    /// obligation that cannot be proven is recorded and said out loud rather
    /// than quietly becoming a runtime check.
    /// The range a definition's declared type admits, if it is refined.
    ///
    /// A parameter of type `Positive` is already known to be positive, and
    /// making the author write `where n > 0` next to it would be asking them
    /// to repeat the type in prose.
    pub(super) fn declared_range(&self, def: DefId) -> Range {
        self.declared_facts(def).range
    }

    /// Everything a definition's declared type admits, if it is refined.
    pub(super) fn declared_facts(&self, def: DefId) -> facts::Subject {
        let Some(Ty::Named {
            def: refinement, ..
        }) = self.def_types.get(&def)
        else {
            return facts::Subject::of(Range::ANY);
        };
        self.refinement_facts(*refinement)
    }

    /// The range a refinement admits, when its predicate is simple enough.
    pub(super) fn refinement_range(&self, refinement: DefId) -> Range {
        self.refinement_facts(refinement).range
    }

    /// The same, for everything the predicate pins down.
    pub(super) fn refinement_facts(&self, refinement: DefId) -> facts::Subject {
        let Some(alias) = self.aliases.get(&refinement) else {
            return facts::Subject::of(Range::ANY);
        };
        match &alias.refinement {
            Some(predicate) => {
                let (def_of, call) = self.env();
                // Blind about fields on purpose: a predicate is read against
                // `value`, and asking what a field read in it admits would
                // come straight back here for the type being read.
                let env = facts::Env {
                    def_of: &def_of,
                    length: self.resolutions.builtin("length"),
                    call: &call,
                    refined: &|_| Range::ANY,
                };
                facts::admitted_by(predicate, &env)
            }
            None => facts::Subject::of(Range::ANY),
        }
    }

    /// Turns an identifier into what it refers to, for the fact machinery.
    ///
    /// Captures the resolution table rather than the checker, so the result
    /// can be alive while the checker is being mutated.
    pub(super) fn resolver(&self) -> impl Fn(&Expr) -> Option<DefId> + use<'a> {
        let resolutions = self.resolutions;
        move |expr: &Expr| match expr {
            Expr::Ident(ident) => resolutions.resolution(ident.span),
            _ => None,
        }
    }

    /// What a call to `callee` is promised to hand back.
    ///
    /// Reading a promise is only honest if the promise is kept, and both of
    /// these are. An `ensures` clause is evaluated on the way out of every
    /// call, whatever tier it landed in, and a refined return type is checked
    /// against its predicate at the same point. So a caller holding the
    /// returned value is holding something that already passed. The tier on
    /// the callee's own obligation says how much was settled ahead of time; it
    /// does not say whether the check happens.
    ///
    /// This is the one place the reasoning leaves the function being checked,
    /// so it is also the one place a broken contract could launder itself into
    /// a proof somewhere else. That is why it reads what the callee declared
    /// and never what its body happens to do.
    ///
    /// A callee that can fail promises things about the number inside the
    /// `ok`, and the caller is holding the `Result`, so which of the two the
    /// promise is about is decided here and read back where the payload is
    /// taken out.
    pub(super) fn call_promise(&self, callee: &Expr) -> Promise {
        let def = match callee {
            Expr::Ident(ident) => self.def_of(ident),
            Expr::Field { name, .. } => self.resolutions.resolution(name.span),
            _ => None,
        };
        let Some(def) = def else {
            return Promise::any();
        };

        let promise = |ret: &Ty, guarantee: Guarantee| match ret {
            Ty::Result(_, _) => Promise::ok(guarantee),
            _ => Promise::value(guarantee),
        };

        if let Some(signature) = self.signatures.get(&def) {
            return promise(&signature.ret, signature.guarantee.clone());
        }

        // An imported function. Its refinement is opaque out here, which is
        // why bounds travel rather than the predicate: a range and a set of
        // differences say what the caller needs without exporting how the
        // callee decided any of it.
        let Some(module) = self.resolutions.import_module(def) else {
            return Promise::any();
        };
        match self.world.get(module, &self.resolutions.def(def).name) {
            Some(SurfaceItem::Function { ret, guarantee, .. }) => promise(ret, guarantee.clone()),
            _ => Promise::any(),
        }
    }

    /// What the fact machinery is allowed to look up while checking this body.
    pub(super) fn env(
        &self,
    ) -> (
        impl Fn(&Expr) -> Option<DefId> + use<'a>,
        impl Fn(&Expr) -> Promise + '_,
    ) {
        (self.resolver(), |callee: &Expr| self.call_promise(callee))
    }

    /// What a declared type admits, as the fact machinery asks it.
    pub(super) fn refinements(&self) -> impl Fn(&Expr) -> Range + '_ {
        |expr: &Expr| self.refined_range(expr)
    }

    /// What this expression's declared type admits, when that type is refined.
    ///
    /// The type table rather than the facts, because the value has no name
    /// here for anything to have narrowed. A record declaring `bottom:
    /// Positive` has said its field is positive, and until this existed the
    /// only place that survived was the literal that built it.
    pub(super) fn refined_range(&self, expr: &Expr) -> Range {
        match self.types.type_of(expr.span()) {
            Some(Ty::Named { def, .. }) => self.refinement_range(*def),
            _ => Range::ANY,
        }
    }

    pub(super) fn narrowed_by(&self, condition: &Expr, when_true: bool) -> Facts {
        self.narrowed_from(&self.facts, condition, when_true)
    }

    pub(super) fn narrowed_from(&self, base: &Facts, condition: &Expr, when_true: bool) -> Facts {
        let (def_of, call) = self.env();
        let refined = self.refinements();
        let env = facts::Env {
            def_of: &def_of,
            length: self.resolutions.builtin("length"),
            call: &call,
            refined: &refined,
        };
        facts::narrowed(condition, base, &env, when_true)
    }

    pub(super) fn range_of(&self, expr: &Expr) -> Range {
        let (def_of, call) = self.env();
        let refined = self.refinements();
        let env = facts::Env {
            def_of: &def_of,
            length: self.resolutions.builtin("length"),
            call: &call,
            refined: &refined,
        };
        facts::range_of(expr, &self.facts, &env)
    }

    /// The range the value inside the `ok` of `expr` lands in.
    pub(super) fn ok_range_of(&self, expr: &Expr) -> Range {
        let (def_of, call) = self.env();
        let refined = self.refinements();
        let env = facts::Env {
            def_of: &def_of,
            length: self.resolutions.builtin("length"),
            call: &call,
            refined: &refined,
        };
        facts::ok_range_of(expr, &self.facts, &env)
    }

    /// What is known about how long an expression is.
    pub(super) fn length_of(&self, expr: &Expr) -> Range {
        let (def_of, call) = self.env();
        let refined = self.refinements();
        let env = facts::Env {
            def_of: &def_of,
            length: self.resolutions.builtin("length"),
            call: &call,
            refined: &refined,
        };
        facts::length_of(expr, &self.facts, &env)
    }

    /// Where the arithmetic in `expr` can have no answer, if anywhere.
    pub(super) fn overflowing(&self, expr: &Expr) -> Option<Span> {
        let (def_of, call) = self.env();
        let refined = self.refinements();
        let env = facts::Env {
            def_of: &def_of,
            length: self.resolutions.builtin("length"),
            call: &call,
            refined: &refined,
        };
        facts::overflowing(expr, &self.facts, &env)
    }

    /// Whether the facts in scope settle a refinement predicate for a value.
    ///
    /// The value is a [`facts::Subject`] rather than an expression, because
    /// the interesting case is the one where nothing in the source names it:
    /// the number inside the `ok` of a call that can fail.
    pub(super) fn proves(&self, predicate: &Expr, subject: Option<facts::Subject>) -> Truth {
        let Some(subject) = subject else {
            return Truth::Unknown(facts::Reason::NothingNamesThisValue);
        };
        let with_subject = self.facts.with_subject(subject);
        let (def_of, call) = self.env();
        let refined = self.refinements();
        let env = facts::Env {
            def_of: &def_of,
            length: self.resolutions.builtin("length"),
            call: &call,
            refined: &refined,
        };
        facts::holds(predicate, &with_subject, &env)
    }

    /// Everything known about a value being checked against a refinement.
    ///
    /// A range answers `value > 0`. `length(value) > 0` is a question about
    /// how long the thing is, and it has two better answers than the default:
    /// a name is a term the body has been narrowing, and a literal says its
    /// own length out loud. The name only for a bare one, because `f(x)`
    /// produces a value nothing names and calling it the subject would mean
    /// two calls looked like one thing.
    pub(super) fn subject_of(&self, expr: &Expr) -> facts::Subject {
        let name = match expr {
            Expr::Ident(_) => self.resolver()(expr),
            _ => None,
        };
        facts::Subject::of(self.range_of(expr))
            .with_length(self.length_of(expr))
            .with_name(name)
    }

    /// Records the tier an obligation landed in, and says so when it is not
    /// the one the author probably wanted.
    ///
    /// The Proven tier is interval reasoning with a range for the difference
    /// between two names next to it: what is known about the integers in scope,
    /// from the contract, from the types, and from the conditions above this
    /// point. It cannot relate two names through anything but adding and
    /// subtracting, and it cannot see through a call, which is written down in
    /// `facts.rs` and in `design/02-syntax.md` rather than left to be
    /// discovered.
    ///
    /// `inside_ok` says the value is the number inside the `ok` of whatever is
    /// at `span`, which happens when a `Result` came back from a call and
    /// nothing here names its payload. The runtime has to know, or it runs the
    /// predicate against the `Result`.
    ///
    /// `expr` is only for the diagnostic. A proof that failed because the
    /// arithmetic in it has no answer looks like weak reasoning, and saying
    /// which operation is what tells the two apart.
    pub(super) fn discharge(
        &mut self,
        refinement: DefId,
        subject: Option<facts::Subject>,
        expr: Option<&Expr>,
        span: Span,
        inside_ok: bool,
    ) {
        let predicate = self
            .aliases
            .get(&refinement)
            .and_then(|alias| alias.refinement.as_ref());

        let outcome = match predicate {
            Some(predicate) => self.proves(predicate, subject),
            // Not a value nothing narrowed: there is no predicate at all to
            // check it against, which is not a shape this checker reasons
            // about any more than a condition it does not recognise is.
            None => Truth::Unknown(facts::Reason::NotAShapeTheCheckerReasonsAbout),
        };

        let name = self.types.name_of(refinement).to_string();
        let predicate_text = self
            .types
            .nominal(refinement)
            .and_then(|nominal| match nominal {
                Nominal::Refinement { predicate, .. } => Some(*predicate),
                _ => None,
            });

        match outcome {
            Truth::Always => self.types.push_obligation(Obligation {
                span,
                refinement,
                tier: Tier::Proven,
                inside_ok,
                reason: None,
            }),
            // Inside an `assert refuses`, a value the checker can see will not
            // satisfy the refinement is the statement being right.
            Truth::Never if self.refuting => {}
            Truth::Never => {
                let mut diagnostic = Diagnostic::error(
                    codes::VIOLATED_REFINEMENT,
                    self.file,
                    span,
                    format!("this value does not satisfy `{name}`"),
                )
                .with_primary_label("violates the refinement");
                if let Some(predicate) = predicate_text {
                    diagnostic =
                        diagnostic.with_secondary(predicate, "the predicate it has to satisfy");
                }
                self.emit(diagnostic);
            }
            Truth::Unknown(reason) => {
                let mut diagnostic = Diagnostic::warning(
                    codes::UNPROVEN_REFINEMENT,
                    self.file,
                    span,
                    format!("cannot prove this satisfies `{name}`, so it becomes a runtime check"),
                )
                .with_primary_label("checked at runtime")
                .with_note(format!(
                    "obligations are Proven, Tested or Guarded, and this one is Guarded because {}; see design/02-syntax.md",
                    reason.text()
                ));
                if let Some(predicate) = predicate_text {
                    diagnostic =
                        diagnostic.with_secondary(predicate, "the predicate it has to satisfy");
                }

                // What gets through. "cannot prove" covers two situations that
                // read the same and are not the same: nothing is known about
                // the value, and enough is known to name a value that fails.
                // A converter guarded by `n >= 0` for a `value > 0` refinement
                // is the second, and that is a mistake rather than a limit of
                // the checker, so the number it lets past is worth saying.
                if let Some(witness) = predicate
                    .map(facts::range_admitted_by)
                    .zip(subject.map(|subject| subject.range))
                    .and_then(|(admitted, known)| escapes(known, admitted))
                {
                    diagnostic = diagnostic.with_note(format!(
                        "when this is {witness} it does not satisfy `{name}`, and what is known about it here does not rule that out"
                    ));
                }

                // A proof that failed because the arithmetic has no answer
                // looks exactly like weak reasoning, and it is not the same
                // thing at all. `n + 1` where `n` is positive is not provably
                // positive because there is no sum to prove anything about
                // when `n` is the largest integer there is.
                if let Some(at) = expr.and_then(|expr| self.overflowing(expr)) {
                    diagnostic = diagnostic
                        .with_secondary(at, "this can have no answer")
                        .with_note(
                            "an operation with no answer produces no value, so nothing about the result follows; bounding what goes into it is what settles this",
                        );
                }

                self.emit(diagnostic);
                self.types.push_obligation(Obligation {
                    span,
                    refinement,
                    tier: Tier::Guarded,
                    inside_ok,
                    reason: Some(reason),
                });
            }
        }
    }

    // -- walking -----------------------------------------------------------
}

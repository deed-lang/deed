use super::*;

impl<'a> Checker<'a> {
    pub(super) fn def_of(&self, ident: &Ident) -> Option<DefId> {
        self.resolutions.resolution(ident.span)
    }

    pub(super) fn emit(&mut self, diagnostic: Diagnostic) {
        self.diagnostics.push(diagnostic);
    }

    // -- collecting --------------------------------------------------------

    /// Works out what each `operator` binding in this module means.
    ///
    /// Runs after every signature is known, because the shape of the function
    /// named is the whole question. What comes out is keyed by the type rather
    /// than by the function, since that is what a `+` written between two
    /// values has to be looked up by.
    pub(super) fn collect_operators(&mut self, module: &'a Module) {
        for item in &module.items {
            let Item::Operator(decl) = item else {
                continue;
            };
            if !decl.op.is_bindable() {
                continue;
            }
            let Some(def) = self.def_of(&decl.function) else {
                continue;
            };
            let Some(signature) = self.signatures.get(&def).cloned() else {
                continue;
            };

            let spelled = decl.op.as_str();
            let name = &decl.function.name;

            if !signature.generics.is_empty() {
                self.emit(
                    Diagnostic::error(
                        codes::OPERATOR_SHAPE,
                        self.file,
                        decl.span,
                        format!("`{name}` is generic, so `{spelled}` cannot mean it"),
                    )
                    .with_primary_label("a generic function cannot be an operator")
                    .with_note(
                        "the operand types are what choose the function, and a type parameter is not one of them yet",
                    ),
                );
                continue;
            }

            if signature.params.len() != 2 {
                let count = signature.params.len();
                self.emit(
                    Diagnostic::error(
                        codes::OPERATOR_SHAPE,
                        self.file,
                        decl.span,
                        format!("`{spelled}` sits between two values, and `{name}` takes {count}"),
                    )
                    .with_primary_label("wrong number of parameters"),
                );
                continue;
            }

            let left = &signature.params[0].ty;
            let right = &signature.params[1].ty;
            // An order answers whether, not with what. Everything else hands
            // back the type it was given, so that `a + b + c` reads the way it
            // is written.
            let answer = if decl.op == BinaryOp::Lt {
                Ty::Bool
            } else {
                left.clone()
            };
            if left != right || signature.ret != answer {
                let described = self.types.describe(left);
                let other = self.types.describe(right);
                let result = self.types.describe(&signature.ret);
                let wanted = if decl.op == BinaryOp::Lt {
                    "an order takes two of one type and says whether"
                } else {
                    "an operator takes two of one type and gives back that type"
                };
                self.emit(
                    Diagnostic::error(
                        codes::OPERATOR_SHAPE,
                        self.file,
                        decl.span,
                        format!(
                            "`{name}` takes {described} and {other} and gives back {result}, \
                             and {wanted}"
                        ),
                    )
                    .with_primary_label("not the shape this operator has")
                    .with_note(if decl.op == BinaryOp::Lt {
                        "`<` answers a question about two values rather than combining them, so a `Bool` is what it hands back"
                    } else {
                        "an operator hands back what it was given, so that `a + b + c` reads the way it is written"
                    }),
                );
                continue;
            }

            let Ty::Named { def: subject, args } = left else {
                let described = self.types.describe(left);
                self.emit(
                    Diagnostic::error(
                        codes::OPERATOR_SHAPE,
                        self.file,
                        decl.span,
                        format!("`{spelled}` cannot be given a meaning on {described}"),
                    )
                    .with_primary_label("not a type this module declares")
                    .with_note(
                        "a module binds an operator for a type it declares, so what `+` means on a type is decided in one file",
                    ),
                );
                continue;
            };

            if !args.is_empty() {
                let described = self.types.describe(left);
                self.emit(
                    Diagnostic::error(
                        codes::OPERATOR_SHAPE,
                        self.file,
                        decl.span,
                        format!("`{spelled}` cannot be given a meaning on {described}"),
                    )
                    .with_primary_label("a type with arguments")
                    .with_note(
                        "the binding would have to hold for every argument, which is the question traits answer",
                    ),
                );
                continue;
            }

            if !matches!(&signature.row, FnRow::Declared(entries) if entries.is_empty()) {
                self.emit(
                    Diagnostic::error(
                        codes::OPERATOR_SHAPE,
                        self.file,
                        decl.span,
                        format!("`{name}` performs something, so `{spelled}` cannot mean it"),
                    )
                    .with_primary_label("an operator performs nothing")
                    .with_note(
                        "an operator is reachable from a contract clause, and a clause that performs something is not a question about values",
                    ),
                );
                continue;
            }

            let subject = self.resolutions.def(*subject).name.clone();
            let key = (decl.op, self.here.clone(), subject);
            let target = (self.here.clone(), name.clone());
            if let Some((_, first)) = self.operators.insert(key, target) {
                let described = self.types.describe(left);
                self.emit(
                    Diagnostic::error(
                        codes::OPERATOR_SHAPE,
                        self.file,
                        decl.span,
                        format!("`{spelled}` already means `{first}` on {described}"),
                    )
                    .with_primary_label("bound twice")
                    .with_note("an operator between two values means one thing"),
                );
            }
        }

        self.collect_imported_operators();
    }

    /// The bindings the modules this one imports from wrote.
    ///
    /// Read rather than checked again: each was answered for where it was
    /// written, and a module that reported someone else's mistake would report
    /// it once per file that imports them. What is read here is the shape,
    /// because that is what says which type the binding is for.
    pub(super) fn collect_imported_operators(&mut self) {
        let found: Vec<(OperatorKey, OperatorTarget)> = self
            .world
            .operators()
            .filter_map(|(module, op, function)| {
                let SurfaceItem::Function {
                    params,
                    ret,
                    generics,
                    row,
                    ..
                } = self.world.get(module, function)?
                else {
                    return None;
                };
                if params.len() != 2 || !generics.is_empty() {
                    return None;
                }
                let answer = if op == BinaryOp::Lt {
                    &Ty::Bool
                } else {
                    &params[0]
                };
                if params[0] != params[1] || ret != answer {
                    return None;
                }
                if !matches!(row, FnRow::Declared(entries) if entries.is_empty()) {
                    return None;
                }
                let Ty::External {
                    module: owner,
                    name,
                    args,
                } = &params[0]
                else {
                    return None;
                };
                if !args.is_empty() || owner.as_ref() != module {
                    return None;
                }
                Some((
                    (op, owner.to_string(), name.to_string()),
                    (module.to_string(), function.to_string()),
                ))
            })
            .collect();

        for (key, target) in found {
            self.operators.entry(key).or_insert(target);
        }
    }

    /// Refuses a declaration that names one member twice.
    pub(super) fn check_duplicate_members(&mut self, module: &Module) {
        for item in &module.items {
            match item {
                Item::Record(record) => self.duplicate_member_names(
                    record.fields.iter().map(|field| &field.name),
                    &format!("record `{}`", record.name.name),
                ),
                Item::Choice(choice) => {
                    for variant in &choice.variants {
                        if let Some(fields) = &variant.fields {
                            self.duplicate_member_names(
                                fields.iter().map(|field| &field.name),
                                &format!("variant `{}`", variant.name.name),
                            );
                        }
                    }
                }
                Item::Effect(effect) => self.duplicate_member_names(
                    effect.operations.iter().map(|operation| &operation.name),
                    &format!("effect `{}`", effect.name.name),
                ),
                Item::Handler(handler) => self.duplicate_member_names(
                    handler
                        .operations
                        .iter()
                        .map(|operation| &operation.sig.name),
                    &format!("handler `{}`", handler.name.name),
                ),
                _ => {}
            }
        }
    }

    pub(super) fn duplicate_member_names<'b>(
        &mut self,
        names: impl IntoIterator<Item = &'b Ident>,
        what: &str,
    ) {
        let mut seen: HashSet<String> = HashSet::new();
        for name in names {
            if !seen.insert(name.name.clone()) {
                self.emit(
                    Diagnostic::error(
                        codes::DUPLICATE_MEMBER,
                        self.file,
                        name.span,
                        format!("`{what}` declares `{}` more than once", name.name),
                    )
                    .with_primary_label("declared again here"),
                );
            }
        }
    }

    pub(super) fn collect(&mut self, module: &'a Module) {
        for (name, params, ret) in io_signatures() {
            let Some(def) = self.resolutions.builtin(name) else {
                continue;
            };
            self.types.set_name(def, name.to_string());
            self.signatures.insert(
                def,
                Signature {
                    params: params
                        .into_iter()
                        .map(|ty| ParamTy {
                            ty,
                            span: Span::at(0),
                        })
                        .collect(),
                    ret,
                    span: Span::at(0),
                    file: None,
                    generics: Vec::new(),
                    // An operation performs its own effect and nothing else,
                    // so naming one where a function type was wanted is only
                    // allowed if that type made room for it.
                    row: FnRow::Declared(vec![deed_resolve::RowEntry {
                        module: PRELUDE_MODULE.to_string(),
                        effect: "Io".to_string(),
                        operation: Some(name.to_string()),
                        variable: false,
                    }]),
                    guarantee: Guarantee::any(),
                    requires: None,
                },
            );
        }

        // The prelude's own functions, which are not constructors and not
        // operations of an effect.
        //
        // `length` is the only one that promises anything beyond its type: a
        // length is never negative, and saying so here is what lets
        // `where length(name) > 0` land in the Proven tier instead of becoming
        // a runtime check.
        //
        // `split` and `join` are inverses, and so are `to_string` and
        // `to_int`. Each pair is here because a program that cannot take its
        // input apart or put its output together cannot read or print
        // anything, which is most of what a program does.
        //
        // `trim` is the one text operation that cannot be written in the
        // language, which is the test for whether something belongs in the
        // prelude at all.
        let lines = Ty::List(Box::new(Ty::Str));
        let functions: [(&str, Vec<Ty>, Ty, Guarantee); 8] = [
            (
                "length",
                vec![Ty::Str],
                Ty::Int,
                Guarantee::of(Range::between(0, i64::MAX)),
            ),
            (
                "split",
                vec![Ty::Str, Ty::Str],
                lines.clone(),
                Guarantee::any(),
            ),
            ("join", vec![lines, Ty::Str], Ty::Str, Guarantee::any()),
            ("trim", vec![Ty::Str], Ty::Str, Guarantee::any()),
            ("upper", vec![Ty::Str], Ty::Str, Guarantee::any()),
            ("lower", vec![Ty::Str], Ty::Str, Guarantee::any()),
            ("to_string", vec![Ty::Int], Ty::Str, Guarantee::any()),
            (
                "to_int",
                vec![Ty::Str],
                Ty::Result(Box::new(Ty::Int), Box::new(Ty::Str)),
                Guarantee::any(),
            ),
        ];

        for (name, params, ret, guarantee) in functions {
            let Some(def) = self.resolutions.builtin(name) else {
                continue;
            };
            self.types.set_name(def, name.to_string());
            self.signatures.insert(
                def,
                Signature {
                    params: params
                        .into_iter()
                        .map(|ty| ParamTy {
                            ty,
                            span: Span::at(0),
                        })
                        .collect(),
                    ret,
                    span: Span::at(0),
                    file: None,
                    generics: Vec::new(),
                    row: FnRow::Declared(Vec::new()),
                    guarantee,
                    requires: None,
                },
            );
        }

        for item in &module.items {
            match item {
                Item::TypeAlias(alias) => {
                    if let Some(def) = self.def_of(&alias.name) {
                        self.aliases.insert(def, alias);
                        self.types.set_name(def, alias.name.name.clone());
                    }
                }
                Item::Record(record) => {
                    if let Some(def) = self.def_of(&record.name) {
                        self.types.set_name(def, record.name.name.clone());
                    }
                }
                Item::Choice(choice) => {
                    if let Some(def) = self.def_of(&choice.name) {
                        self.types.set_name(def, choice.name.name.clone());
                    }
                    for variant in &choice.variants {
                        if let Some(def) = self.def_of(&variant.name) {
                            self.types.set_name(def, variant.name.name.clone());
                        }
                    }
                }
                Item::Effect(effect) => {
                    if let Some(def) = self.def_of(&effect.name) {
                        self.types.set_name(def, effect.name.name.clone());
                    }
                    for operation in &effect.operations {
                        if let Some(def) = self.def_of(&operation.name) {
                            self.types.set_name(def, operation.name.name.clone());
                        }
                    }
                }
                Item::Function(function) => {
                    if let Some(def) = self.def_of(&function.sig.name) {
                        self.types.set_name(def, function.sig.name.name.clone());
                    }
                }
                _ => {}
            }
        }

        for item in &module.items {
            match item {
                Item::TypeAlias(alias) => {
                    let Some(def) = self.def_of(&alias.name) else {
                        continue;
                    };
                    if let Some(predicate) = &alias.refinement {
                        // A predicate over a value whose type is not known yet
                        // is a different question from expanding a name, and
                        // it is not one this language has answered. What could
                        // `length(value) > 0` mean about a `T`? So the
                        // parameters are refused rather than accepted and
                        // quietly ignored.
                        if let Some(parameter) = alias.generics.first() {
                            self.emit(
                                Diagnostic::error(
                                    codes::REFINEMENT_TYPE_PARAM,
                                    self.file,
                                    parameter.span,
                                    format!(
                                        "`{}` has a predicate, so it cannot take `{}`",
                                        alias.name.name, parameter.name
                                    ),
                                )
                                .with_primary_label("a refinement takes no type parameters")
                                .with_secondary(predicate.span(), "the predicate it carries")
                                .with_note(
                                    "an alias with no predicate expands to what it names, so \
                                     parameters on one are the same substitution a `record` \
                                     does",
                                )
                                .with_note(
                                    "a predicate about a value whose type is not decided yet \
                                     has nothing it can say, and deciding what it could is a \
                                     larger question than this",
                                ),
                            );
                        }
                        let base = self.lower_type(&alias.ty);
                        self.types.set_nominal(
                            def,
                            alias.name.name.clone(),
                            Nominal::Refinement {
                                base: base.clone(),
                                predicate: predicate.span(),
                            },
                        );

                        // Read the predicate as the expression it is, with
                        // `value` standing for what it is about. Nothing here
                        // needs the answer: what this leaves behind is a type
                        // per span, and without those the compiled backend has
                        // no way to turn the predicate into the runtime check
                        // the checker says it becomes.
                        let subject = self
                            .resolutions
                            .defs()
                            .find(|(_, data)| {
                                data.kind == DefKind::Local
                                    && data.name == "value"
                                    && data.span == alias.name.span
                            })
                            .map(|(id, _)| id);
                        if let Some(subject) = subject {
                            self.def_types.insert(subject, base);
                        }
                        let ty = self.infer(predicate);
                        self.assign(&ty, &Ty::Bool, Some(predicate), predicate.span(), None);
                    } else {
                        self.declare_type_params(def, &alias.generics);
                        // Force the expansion now so a cycle is reported once,
                        // at the declaration, rather than at every use.
                        self.alias_ty(def);
                    }
                }
                Item::Record(record) => {
                    let Some(def) = self.def_of(&record.name) else {
                        continue;
                    };
                    self.declare_type_params(def, &record.generics);
                    let fields = self.lower_fields(&record.fields);
                    self.types.set_nominal(
                        def,
                        record.name.name.clone(),
                        Nominal::Record { fields },
                    );
                }
                Item::Choice(choice) => {
                    let Some(def) = self.def_of(&choice.name) else {
                        continue;
                    };
                    self.declare_type_params(def, &choice.generics);
                    let mut variants = Vec::new();
                    for variant in &choice.variants {
                        let Some(variant_def) = self.def_of(&variant.name) else {
                            continue;
                        };
                        let fields = variant
                            .fields
                            .as_ref()
                            .map(|fields| self.lower_fields(fields));
                        variants.push(VariantTy {
                            def: variant_def,
                            name: variant.name.name.clone(),
                            fields,
                            span: variant.span,
                        });
                    }
                    self.types.set_nominal(
                        def,
                        choice.name.name.clone(),
                        Nominal::Choice { variants },
                    );
                }
                Item::Effect(effect) => {
                    // An operation is called like a function and should be
                    // checked like one, so it gets the same signature entry.
                    //
                    // The effect's own row variables are in scope for every
                    // one of them, which is what makes `Fn() uses r -> ()` a
                    // type that takes anything rather than one that names an
                    // effect called `r`.
                    self.rows.declaring(&effect.rows);
                    for operation in &effect.operations {
                        let Some(def) = self.def_of(&operation.name) else {
                            continue;
                        };
                        let signature = self.lower_signature(operation);
                        self.signatures.insert(def, signature);
                    }
                    self.rows.declaring(&[]);
                }
                Item::Handler(handler) => {
                    let Some(def) = self.def_of(&handler.name) else {
                        continue;
                    };
                    // A handler's state may hold values typed by the effect's
                    // row variable: a queue of tasks is the reason this exists.
                    let variables = self
                        .effect_rows
                        .get(&handler.effect.name)
                        .cloned()
                        .unwrap_or_default();
                    self.rows.declaring(&variables);
                    let state = self.lower_fields(&handler.state);
                    self.rows.declaring(&[]);
                    self.types.set_nominal(
                        def,
                        handler.name.name.clone(),
                        Nominal::Handler { state },
                    );
                }
                Item::Function(function) => {
                    let Some(def) = self.def_of(&function.sig.name) else {
                        continue;
                    };
                    self.rows.declaring(&function.sig.rows);
                    let mut signature = self.lower_signature(&function.sig);
                    // A function named rather than called is a value, and
                    // what that value performs is what its contract says.
                    signature.row = FnRow::Declared(self.rows.normalised(&function.contract.uses));
                    signature.guarantee = signature
                        .guarantee
                        .meet(promised_by(&function.contract.ensures, &function.sig));
                    if !function.contract.requires.is_empty() {
                        signature.requires = Some(Rc::new(Requires {
                            params: function
                                .sig
                                .params
                                .iter()
                                .map(|param| self.def_of(&param.name))
                                .collect(),
                            origin: Origin::Here {
                                clauses: function.contract.requires.clone(),
                            },
                        }));
                    }
                    self.check_type_params_are_determined(&signature);
                    self.signatures.insert(def, signature);
                }
                _ => {}
            }
        }
    }

    pub(super) fn lower_fields(&mut self, fields: &[deed_ast::FieldDecl]) -> Vec<FieldTy> {
        fields
            .iter()
            .map(|field| FieldTy {
                name: field.name.name.clone(),
                ty: self.lower_type(&field.ty),
                span: field.span,
                file: None,
            })
            .collect()
    }

    /// Notes what a declaration's type parameters are called and where each
    /// sits, before anything that could name one is lowered.
    pub(super) fn declare_type_params_of(&mut self, generics: &[Ident]) {
        for (index, parameter) in generics.iter().enumerate() {
            if let Some(def) = self.def_of(parameter) {
                self.type_params
                    .insert(def, (index, Rc::from(parameter.name.as_str())));
                self.types.set_name(def, parameter.name.clone());
            }
        }
    }

    /// The same, for a record or a choice, which also has to remember how many
    /// arguments a use of it owes.
    pub(super) fn declare_type_params(&mut self, def: DefId, generics: &[Ident]) {
        self.declare_type_params_of(generics);
        self.nominal_generics.insert(
            def,
            generics
                .iter()
                .map(|parameter| parameter.name.clone())
                .collect(),
        );
    }

    pub(super) fn lower_signature(&mut self, sig: &deed_ast::FnSig) -> Signature {
        self.declare_type_params_of(&sig.generics);

        let mut params = Vec::new();
        for param in &sig.params {
            params.push(ParamTy {
                ty: match &param.ty {
                    Some(ty) => self.lower_type(ty),
                    None => Ty::Unknown,
                },
                span: param.span,
            });
        }

        let ret = match &sig.ret {
            Some(ty) => self.lower_type(ty),
            None => Ty::Unit,
        };

        let guarantee = self.guarantee_of(&ret);

        Signature {
            params,
            ret,
            span: sig.span,
            file: None,
            generics: sig
                .generics
                .iter()
                .map(|parameter| (parameter.name.clone(), parameter.span))
                .collect(),
            // Overwritten by the caller for a function with a contract. A
            // signature on its own says nothing about effects, and an effect
            // operation performs only its own.
            row: FnRow::Declared(Vec::new()),
            guarantee,
            requires: None,
        }
    }

    /// Checks that every type parameter can be worked out from a call.
    ///
    /// The only place a call site can look is the parameter types, so one that
    /// appears nowhere in them is one nothing can ever determine. Reported at
    /// the declaration rather than at every call, because the declaration is
    /// where the mistake is and a caller cannot fix it from where they are.
    pub(super) fn check_type_params_are_determined(&mut self, signature: &Signature) {
        for (index, (name, span)) in signature.generics.iter().enumerate() {
            if signature
                .params
                .iter()
                .any(|param| param.ty.mentions(index))
            {
                continue;
            }

            let note = if signature.ret.mentions(index) {
                "it appears in the return type, and a return type is what a call produces rather than something it can be worked out from"
            } else {
                "a type parameter is worked out by matching the parameter types against the arguments, so one that appears in none of them has nothing to match"
            };

            self.emit(
                Diagnostic::error(
                    codes::UNDETERMINED_TYPE_PARAM,
                    self.file,
                    *span,
                    format!("nothing at a call site says what `{name}` is"),
                )
                .with_primary_label("appears in no parameter's type")
                .with_note(note),
            );
        }
    }

    /// A signature with its type parameters worked out from the arguments.
    ///
    /// Hands back the signature unchanged when nothing in it is generic, which
    /// is almost every call.
    pub(super) fn instantiate(&self, signature: &Signature, actual: &[Ty]) -> Signature {
        if signature.generics.is_empty() {
            return signature.clone();
        }

        let mut bindings = HashMap::new();
        for (param, actual) in signature.params.iter().zip(actual) {
            param.ty.bind(actual, &mut bindings);
        }

        Signature {
            params: signature
                .params
                .iter()
                .map(|param| ParamTy {
                    ty: param.ty.substitute(&bindings),
                    span: param.span,
                })
                .collect(),
            ret: signature.ret.substitute(&bindings),
            span: signature.span,
            file: signature.file,
            generics: Vec::new(),
            row: signature.row.clone(),
            guarantee: signature.guarantee.clone(),
            // The clauses talk about parameters by name, and substituting a
            // type parameter does not change which name is which.
            requires: signature.requires.clone(),
        }
    }

    /// What another module's function looks like as a signature.
    ///
    /// `None` when the name is not a function there, which is every other kind
    /// of import and is somebody else's question.
    pub(super) fn imported_function_signature(&self, def: DefId) -> Option<Signature> {
        let module = self.resolutions.import_module(def)?;
        let name = &self.resolutions.def(def).name;
        let Some(SurfaceItem::Function {
            params,
            param_spans,
            ret,
            generics,
            row,
            guarantee,
            requires,
            declared,
        }) = self.world.get(module, name)
        else {
            return None;
        };

        Some(Signature {
            params: params
                .iter()
                .zip(param_spans)
                .map(|(ty, span)| ParamTy {
                    ty: ty.clone(),
                    span: *span,
                })
                .collect(),
            ret: ret.clone(),
            span: declared.span,
            file: Some(declared.file),
            generics: generics
                .iter()
                .map(|name| (name.clone(), Span::at(0)))
                .collect(),
            row: row.clone(),
            guarantee: guarantee.clone(),
            // A precondition crosses whole. It is not a proof the callee did,
            // it is a question the caller has to answer, and the caller is the
            // only one who can: `halve(0 - 5)` against `where n >= 0` used to
            // pass in silence purely because `halve` was written next door.
            // What still does not cross is a refinement predicate, for the
            // reason given at the top of `surface.rs`.
            requires: requires.as_ref().map(|declared_requires| {
                Rc::new(Requires {
                    params: (0..declared_requires.arity)
                        .map(|index| Some(imported_name(ClauseName::Param(index))))
                        .collect(),
                    origin: Origin::Elsewhere {
                        file: declared.file,
                        declared: Rc::clone(declared_requires),
                    },
                })
            }),
        })
    }
}

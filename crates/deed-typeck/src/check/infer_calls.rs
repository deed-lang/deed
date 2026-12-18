use super::*;

impl<'a> Checker<'a> {
    /// `[1, 2, 3]`
    ///
    /// The first element decides the element type and every other element is
    /// checked against it. There is no unification anywhere in this checker,
    /// so there is nothing to meet two candidate types with, and "the first
    /// one decides" is the only rule that fits in a sentence.
    ///
    /// `[]` is `List<unknown>`, which is what lets an empty list go where any
    /// list was wanted without an annotation on the literal itself.
    pub(super) fn infer_list(&mut self, elements: &'a [Expr]) -> Ty {
        let mut element = Ty::Unknown;
        for (index, expr) in elements.iter().enumerate() {
            let ty = self.infer(expr);
            if index == 0 {
                element = ty;
                continue;
            }
            let expected = element.clone();
            self.assign(
                &ty,
                &expected,
                Some(expr),
                expr.span(),
                Some((
                    None,
                    elements[0].span(),
                    "the first element, which decides the element type".to_string(),
                )),
            );
        }
        Ty::List(Box::new(element))
    }

    /// `length`, `at`, `push` and `repeat`.
    ///
    /// Typed here rather than through a [`Signature`], because a signature is
    /// a list of concrete types and none of these has one.
    ///
    /// That is where the similarity ends, and the difference matters enough
    /// to write down. `at`, `push` and `repeat` are here for a mechanical
    /// reason only: they are polymorphic in the element and the table holds
    /// concrete types. Nothing stops anyone writing them, and `std/table`
    /// writes the `at`-shaped one. They are not exempt from anything.
    ///
    /// `ok` and `err`, typed further down, are the ones that are. They
    /// return an error type that appears nowhere in their arguments, which
    /// is what [`Self::check_type_params_are_determined`] refuses, so they
    /// are a rule being broken rather than a table being missed.
    ///
    /// `length` is a third case and the only ad-hoc one in the prelude: its
    /// signature says `String` and the check below also takes a list, so one
    /// name covers two receivers. There is no overloading and no way to say
    /// "anything with a length", so this is the one prelude entry a user
    /// could not have written.
    ///
    /// The unknown type absorbing is what stands in for the unification
    /// there is none of.
    /// Whether a value of this type can be folded by `hash`.
    ///
    /// The top-level check used to name only a function or capability type
    /// directly, so a function or capability buried in a list, record, choice
    /// or `Result` passed `hash` and then failed at run time (or, compiled,
    /// folded an identity word). The check walks the shape the same way the
    /// hash itself does. A type parameter is allowed because a generic
    /// function may hash its parameter without a bound; recursive nominal
    /// types are visited once, which is enough to check every field.
    pub(super) fn is_hashable(&self, ty: &Ty) -> bool {
        let mut seen = HashSet::new();
        self.is_hashable_inner(ty, &mut seen)
    }

    pub(super) fn is_hashable_inner(&self, ty: &Ty, seen: &mut HashSet<String>) -> bool {
        if is_capability(ty) {
            return false;
        }
        match ty {
            Ty::Fn { .. } => false,
            Ty::List(element) => self.is_hashable_inner(element, seen),
            Ty::Result(ok, err) => {
                self.is_hashable_inner(ok, seen) && self.is_hashable_inner(err, seen)
            }
            Ty::Named { def, args } => {
                let key = format!("local:{}", def.index());
                if !seen.insert(key) {
                    return true;
                }
                match self.types.nominal(*def) {
                    Some(Nominal::Refinement { base, .. }) => self.is_hashable_inner(base, seen),
                    Some(Nominal::Record { fields }) => {
                        let bindings = bindings_for(args);
                        fields.iter().all(|field| {
                            self.is_hashable_inner(&field.ty.substitute(&bindings), seen)
                        })
                    }
                    Some(Nominal::Choice { variants }) => {
                        let bindings = bindings_for(args);
                        variants.iter().all(|variant| {
                            variant.fields.as_deref().is_none_or(|fields| {
                                fields.iter().all(|field| {
                                    self.is_hashable_inner(&field.ty.substitute(&bindings), seen)
                                })
                            })
                        })
                    }
                    Some(Nominal::Handler { .. }) => false,
                    None => true,
                }
            }
            Ty::External { module, name, args } => {
                let key = format!("external:{module}:{name}");
                if !seen.insert(key) {
                    return true;
                }
                match self.world.get(module, name) {
                    Some(SurfaceItem::Record { fields, .. }) => {
                        let bindings = bindings_for(args);
                        fields
                            .iter()
                            .all(|(_, ty)| self.is_hashable_inner(&ty.substitute(&bindings), seen))
                    }
                    Some(SurfaceItem::Choice { variants, .. }) => {
                        let bindings = bindings_for(args);
                        variants.iter().all(|variant| {
                            variant.fields.as_deref().is_none_or(|fields| {
                                fields.iter().all(|(_, ty)| {
                                    self.is_hashable_inner(&ty.substitute(&bindings), seen)
                                })
                            })
                        })
                    }
                    Some(SurfaceItem::Refinement { base }) => self.is_hashable_inner(base, seen),
                    Some(SurfaceItem::Handler { .. }) => false,
                    _ => true,
                }
            }
            Ty::Unknown
            | Ty::Never
            | Ty::Unit
            | Ty::Int
            | Ty::Str
            | Ty::Bool
            | Ty::Param { .. } => true,
        }
    }

    pub(super) fn infer_prelude_call(&mut self, name: &str, args: &'a [Expr], span: Span) -> Ty {
        let types: Vec<Ty> = args.iter().map(|arg| self.infer(arg)).collect();

        let wanted = if matches!(name, "length" | "hash") {
            1
        } else {
            2
        };
        if types.len() != wanted {
            self.emit(
                Diagnostic::error(
                    codes::WRONG_ARITY,
                    self.file,
                    span,
                    format!(
                        "`{name}` takes {wanted} argument{}, but {} {} given",
                        if wanted == 1 { "" } else { "s" },
                        types.len(),
                        if types.len() == 1 { "was" } else { "were" }
                    ),
                )
                .with_primary_label("wrong number of arguments"),
            );
            return Ty::Unknown;
        }

        // The one that builds a list rather than reading one, so its first
        // argument is the element and there is nothing to check about it: a
        // list of anything is a list.
        if name == "repeat" {
            self.assign(&types[1], &Ty::Int, Some(&args[1]), args[1].span(), None);
            return Ty::List(Box::new(types[0].clone()));
        }

        // A hash is the equality walk with a different accumulator, so what it
        // takes is what `==` takes, minus the two shapes with no parts to
        // read. A function value is equal to another when it is the same one,
        // so the only thing to hash is an address. A capability carries
        // nothing a program is allowed to know, which is what makes holding
        // one mean something.
        if name == "hash" {
            if !self.is_hashable(&types[0]) {
                let described = self.types.describe(&types[0]);
                self.emit(
                    Diagnostic::error(
                        codes::NOT_HASHABLE,
                        self.file,
                        args[0].span(),
                        format!("`hash` needs a value made of parts, and this is {described}"),
                    )
                    .with_primary_label("nothing to read")
                    .with_note(
                        "a hash reads what a value is made of: two functions are equal when \
                         they are the same function rather than when they hold the same thing, \
                         and a capability holds nothing a program may look at",
                    ),
                );
            }
            return Ty::Int;
        }

        let receiver = self.widen(&types[0]);

        // `length` predates lists and a `String` still has one. It is the same
        // question about a different thing, so it stayed one name.
        if name == "length" {
            if !receiver.absorbs() && !matches!(receiver, Ty::Str | Ty::List(_)) {
                let described = self.types.describe(&types[0]);
                self.emit(
                    Diagnostic::error(
                        codes::NOT_A_LIST,
                        self.file,
                        args[0].span(),
                        format!("`length` needs something with a length, and this is {described}"),
                    )
                    .with_primary_label("nothing to measure")
                    .with_note("`length` measures a `String` or a `List`"),
                );
            }
            return Ty::Int;
        }

        let Ty::List(element) = receiver else {
            // An unknown receiver already produced a diagnostic, or came from
            // a module that was not loaded. Either way a second complaint here
            // would be about the same mistake.
            if !receiver.absorbs() {
                let described = self.types.describe(&types[0]);
                self.emit(
                    Diagnostic::error(
                        codes::NOT_A_LIST,
                        self.file,
                        args[0].span(),
                        format!("`{name}` needs a list, and this is {described}"),
                    )
                    .with_primary_label("not a list"),
                );
            }
            return Ty::Unknown;
        };
        let element = *element;

        if name == "at" {
            self.assign(&types[1], &Ty::Int, Some(&args[1]), args[1].span(), None);
            // An index that is not there is not a mistake in the caller, and
            // nothing in this language stops a program, so it is an error
            // value like every other thing that can fail.
            return Ty::Result(Box::new(element), Box::new(Ty::Str));
        }

        self.assign(
            &types[1],
            &element,
            Some(&args[1]),
            args[1].span(),
            Some((
                None,
                args[0].span(),
                "the list it is pushed onto".to_string(),
            )),
        );
        // What is in the list after this, rather than what was in it before.
        // `[]` is a list of unknown, so pushing onto one used to hand back
        // another list of unknown and the element type never got worked out at
        // all. The value going in is the only thing that knows.
        Ty::List(Box::new(settled(&element, &types[1])))
    }

    pub(super) fn infer_call(&mut self, callee: &'a Expr, args: &'a [Expr], span: Span) -> Ty {
        let callee_def = match callee {
            Expr::Ident(ident) => self.def_of(ident),
            Expr::Field { name, .. } => self.resolutions.resolution(name.span),
            _ => None,
        };

        // `ok` and `err` are the two constructors the language provides. Each
        // says nothing about the other side, which is why the unknown type has
        // to absorb rather than unify.
        if let Some(def) = callee_def
            && self.resolutions.def(def).kind == DefKind::Builtin
        {
            let name = self.resolutions.def(def).name.clone();
            if name == "ok" || name == "err" {
                let mut types: Vec<Ty> = args.iter().map(|arg| self.infer(arg)).collect();
                if types.len() != 1 {
                    self.emit(
                        Diagnostic::error(
                            codes::WRONG_ARITY,
                            self.file,
                            span,
                            format!(
                                "`{name}` takes one argument, but {} were given",
                                types.len()
                            ),
                        )
                        .with_primary_label("wrong number of arguments"),
                    );
                    return Ty::Unknown;
                }
                let carried = types.remove(0);
                return if name == "ok" {
                    Ty::Result(Box::new(carried), Box::new(Ty::Unknown))
                } else {
                    Ty::Result(Box::new(Ty::Unknown), Box::new(carried))
                };
            }
            if matches!(name.as_str(), "length" | "at" | "push" | "repeat" | "hash") {
                return self.infer_prelude_call(&name, args, span);
            }
        }

        // An operation of an effect from another module. Its signature is in
        // that module's surface, so the call is checked the same way a local
        // one is. Without this the whole call had no type, so the arguments,
        // the arity and the result were all unchecked, which is the same hole
        // an imported name has had three times now.
        if let Some(def) = callee_def
            && !self.signatures.contains_key(&def)
            && let Some(signature) = self.imported_operation_signature(def)
        {
            let name = self.resolutions.def(def).name.clone();
            let (params, ret) = signature;
            if args.len() != params.len() {
                self.emit(
                    Diagnostic::error(
                        codes::WRONG_ARITY,
                        self.file,
                        span,
                        format!(
                            "`{name}` takes {} argument{}, but {} {} given",
                            params.len(),
                            if params.len() == 1 { "" } else { "s" },
                            args.len(),
                            if args.len() == 1 { "was" } else { "were" }
                        ),
                    )
                    .with_primary_label("wrong number of arguments"),
                );
            }
            for (index, arg) in args.iter().enumerate() {
                let actual = self.infer(arg);
                if let Some(param) = params.get(index) {
                    let param = param.clone();
                    self.assign(&actual, &param, Some(arg), arg.span(), None);
                }
            }
            return ret;
        }

        // A call to a function in another module. Its surface carries its type
        // parameters, so a generic one is worked out here exactly the way a
        // local one is. It cannot go through the function type path below,
        // because a function type never carries type parameters of its own.
        if let Some(def) = callee_def
            && self.resolutions.def(def).kind == DefKind::Import
            && let Some(signature) = self.imported_function_signature(def)
        {
            let name = self.resolutions.def(def).name.clone();
            return self.check_call_against(&signature, callee, args, span, Some(name));
        }

        // A direct call to a declared function, where the parameter spans are
        // available and a mismatch can point at the declaration.
        if let Some(def) = callee_def
            && let Some(signature) = self.signatures.get(&def).cloned()
        {
            let name = self.types.name_of(def).to_string();
            return self.check_call_against(&signature, callee, args, span, Some(name));
        }

        let callee_ty = self.infer(callee);
        match callee_ty {
            Ty::Fn { params, ret, .. } => {
                if args.len() != params.len() {
                    self.emit(
                        Diagnostic::error(
                            codes::WRONG_ARITY,
                            self.file,
                            span,
                            format!(
                                "this takes {} argument{}, but {} were given",
                                params.len(),
                                if params.len() == 1 { "" } else { "s" },
                                args.len()
                            ),
                        )
                        .with_primary_label("wrong number of arguments"),
                    );
                }

                // No instantiation here, and that is the point. A function
                // type never carries type parameters of its own: the `A` and
                // `B` in a `f: Fn(A) -> B` parameter belong to the function
                // that declared `f`, and inside that body they are settled
                // already. Substituting them would turn `f(x)` into an unknown
                // in the one place the answer was never in doubt.
                //
                // An imported generic function does not arrive here. It is
                // handled above, through its surface, where its parameters are
                // its own.
                for (index, arg) in args.iter().enumerate() {
                    let actual = self.infer(arg);
                    if let Some(param) = params.get(index) {
                        let param = param.clone();
                        self.assign(&actual, &param, Some(arg), arg.span(), None);
                    }
                }
                *ret
            }
            other if other.absorbs() => {
                for arg in args {
                    self.infer(arg);
                }
                Ty::Unknown
            }
            other => {
                let described = self.types.describe(&other);
                self.emit(
                    Diagnostic::error(
                        codes::NOT_CALLABLE,
                        self.file,
                        callee.span(),
                        format!("{described} is not a function"),
                    )
                    .with_primary_label("not callable"),
                );
                for arg in args {
                    self.infer(arg);
                }
                Ty::Unknown
            }
        }
    }

    pub(super) fn infer_struct_lit(
        &mut self,
        path: &'a Expr,
        fields: &'a [FieldInit],
        span: Span,
    ) -> Ty {
        let ctor = match path {
            Expr::Ident(ident) => self.def_of(ident),
            Expr::Field { name, .. } => self.resolutions.resolution(name.span),
            _ => None,
        };

        if let Some(def) = ctor {
            match self.resolutions.def(def).kind {
                DefKind::Record => {
                    if let Some(Nominal::Record { fields: declared }) = self.types.nominal(def) {
                        let declared = declared.clone();
                        let name = self.types.name_of(def).to_string();
                        let arity = self.nominal_generics.get(&def).map_or(0, Vec::len);
                        let declared_here = self.resolutions.def(def).span;
                        let args = self.check_literal_fields(
                            &declared,
                            fields,
                            span,
                            &name,
                            arity,
                            Some((None, declared_here)),
                        );
                        return Ty::Named { def, args };
                    }
                }
                DefKind::Variant => {
                    let parent = self.resolutions.def(def).parent;
                    if let Some(parent) = parent
                        && self.resolutions.def(parent).kind == DefKind::Import
                        && let Some(ty) = self.imported_literal(def, fields, span)
                    {
                        return ty;
                    }
                    let declared = parent
                        .and_then(|parent| self.types.nominal(parent))
                        .and_then(|nominal| match nominal {
                            Nominal::Choice { variants } => {
                                variants.iter().find(|variant| variant.def == def).cloned()
                            }
                            _ => None,
                        });
                    let arity = parent
                        .and_then(|parent| self.nominal_generics.get(&parent))
                        .map_or(0, Vec::len);
                    let mut args = vec![Ty::Unknown; arity];
                    if let Some(variant) = declared {
                        let name = variant.name.clone();
                        args = self.check_literal_fields(
                            variant.fields.as_deref().unwrap_or(&[]),
                            fields,
                            span,
                            &name,
                            arity,
                            Some((None, variant.span)),
                        );
                    }
                    return match parent {
                        Some(def) => Ty::Named { def, args },
                        None => Ty::Unknown,
                    };
                }
                // A handler is not a value, but the literal that installs one
                // is checked like a record's. Without this the whole literal
                // had no type, so `with InMemory { count: "hello" }` was
                // accepted and a missing field became a runtime failure.
                DefKind::Handler => {
                    if let Some(Nominal::Handler { state }) = self.types.nominal(def) {
                        let state = state.clone();
                        let name = self.types.name_of(def).to_string();
                        let declared_here = self.resolutions.def(def).span;
                        self.check_literal_fields(
                            &state,
                            fields,
                            span,
                            &name,
                            0,
                            Some((None, declared_here)),
                        );
                        return Ty::Named {
                            def,
                            args: Vec::new(),
                        };
                    }
                }
                // A record or a variant from another module is built the same
                // way. The field types came across in that module's surface,
                // so the check is the same one, only the blame span for the
                // declaration is missing because it is in a file this pass is
                // not looking at.
                DefKind::Import => {
                    if let Some(ty) = self.imported_literal(def, fields, span) {
                        return ty;
                    }
                }
                _ => {}
            }
        }

        let path_ty = self.infer(path);
        if !path_ty.absorbs() {
            let described = self.types.describe(&path_ty);
            let mut diagnostic = Diagnostic::error(
                codes::NOT_A_CONSTRUCTOR,
                self.file,
                path.span(),
                format!("{described} is not a record or a variant"),
            )
            .with_primary_label("cannot be built with a literal");
            // A named head that is the wrong kind of declaration: point at it.
            // Values without a declaration (parameters, locals) stay primary-only.
            if let Some(def) = ctor {
                let at = self.resolutions.def(def).span;
                if !at.is_empty() {
                    diagnostic = match self.resolutions.def(def).kind {
                        DefKind::Import => {
                            // Prefer the other file when the import is a real
                            // export; fall back to the use-site name if not.
                            match self.resolutions.import_module(def) {
                                Some(module) => {
                                    let name = self.resolutions.def(def).name.clone();
                                    match self.world.get(module, &name) {
                                        Some(
                                            SurfaceItem::Function { declared, .. }
                                            | SurfaceItem::Handler { declared, .. }
                                            | SurfaceItem::Effect { declared, .. }
                                            | SurfaceItem::Variant { declared, .. }
                                            | SurfaceItem::Record { declared, .. },
                                        ) => diagnostic.with_secondary_in(
                                            declared.file,
                                            declared.span,
                                            "declared here",
                                        ),
                                        _ => diagnostic.with_secondary(at, "declared here"),
                                    }
                                }
                                None => diagnostic.with_secondary(at, "declared here"),
                            }
                        }
                        _ => diagnostic.with_secondary(at, "declared here"),
                    };
                }
            }
            self.emit(diagnostic);
        }
        for field in fields {
            match &field.value {
                Some(value) => {
                    self.infer(value);
                }
                None => {
                    self.ident_ty(&field.name);
                }
            }
        }
        Ty::Unknown
    }

    /// An operation of an effect from another module.
    ///
    /// The resolver makes a definition for one on demand when a row or a call
    /// names it, and its parent is the import the effect came in through. That
    /// is the only handle this module has on it, so it is what the surface is
    /// looked up by.
    pub(super) fn imported_operation_signature(&self, def: DefId) -> Option<(Vec<Ty>, Ty)> {
        if self.resolutions.def(def).kind != DefKind::EffectOp {
            return None;
        }
        let effect = self.resolutions.def(def).parent?;
        if self.resolutions.def(effect).kind != DefKind::Import {
            return None;
        }
        self.imported_operation(effect, &self.resolutions.def(def).name)
    }

    /// A literal of a record or variant declared in another module.
    pub(super) fn imported_literal(
        &mut self,
        def: DefId,
        fields: &'a [FieldInit],
        span: Span,
    ) -> Option<Ty> {
        // A variant reached through an imported choice (`Color.Rgb { .. }`)
        // has its own definition whose parent is the imported choice; the
        // module is recorded on the parent rather than on the member.
        let module: Rc<str> = Rc::from(self.resolutions.import_module(def).or_else(|| {
            self.resolutions
                .def(def)
                .parent
                .and_then(|parent| self.resolutions.import_module(parent))
        })?);
        let name = self.resolutions.def(def).name.clone();

        match self.world.get(&module, &name)? {
            SurfaceItem::Record {
                fields: declared,
                field_spans,
                generics,
                declared: at,
            } => {
                let arity = generics.len();
                let declared = external_fields(declared, Some((field_spans, at.file)));
                let args = self.check_literal_fields(
                    &declared,
                    fields,
                    span,
                    &name,
                    arity,
                    Some((Some(at.file), at.span)),
                );
                Some(Ty::External {
                    module,
                    name: Rc::from(name.as_str()),
                    args,
                })
            }
            SurfaceItem::Variant {
                choice,
                fields: declared,
                field_spans,
                generics,
                declared: at,
            } => {
                let choice = Rc::clone(choice);
                let arity = generics.len();
                let declared = declared
                    .as_deref()
                    .map(|fields| {
                        external_fields(
                            fields,
                            field_spans.as_deref().map(|spans| (spans, at.file)),
                        )
                    })
                    .unwrap_or_default();
                let args = self.check_literal_fields(
                    &declared,
                    fields,
                    span,
                    &name,
                    arity,
                    Some((Some(at.file), at.span)),
                );
                Some(Ty::External {
                    module,
                    name: choice,
                    args,
                })
            }
            SurfaceItem::Handler {
                state,
                state_spans,
                declared: at,
            } => {
                let declared = external_fields(state, Some((state_spans, at.file)));
                self.check_literal_fields(
                    &declared,
                    fields,
                    span,
                    &name,
                    0,
                    Some((Some(at.file), at.span)),
                );
                Some(Ty::External {
                    module,
                    name: Rc::from(name.as_str()),
                    args: Vec::new(),
                })
            }
            // Not a constructor, which the fallthrough below reports the same
            // way it does for a local name.
            _ => None,
        }
    }

    /// Checks a literal against the fields it was declared with, and works out
    /// what its type arguments are while doing it.
    ///
    /// Every value is inferred before anything is checked, for the same reason
    /// a call infers every argument first: the declared field types are not
    /// types yet until the values have said what the type parameters are, and
    /// the first field cannot say what it wanted without the rest having been
    /// looked at.
    ///
    /// The answer is `arity` types long. A parameter no field mentioned comes
    /// back as unknown, which absorbs, and that is the same answer `[]` gets
    /// for its element type and `ok(x)` gets for its error type. A third
    /// answer to the same question would be a third thing to explain.
    pub(super) fn check_literal_fields(
        &mut self,
        declared: &[FieldTy],
        fields: &'a [FieldInit],
        span: Span,
        what: &str,
        arity: usize,
        declared_here: Option<(Option<FileId>, Span)>,
    ) -> Vec<Ty> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut given: Vec<(FieldTy, Ty, &FieldInit, Span)> = Vec::new();

        for init in fields {
            match declared
                .iter()
                .find(|field| field.name == init.name.name)
                .cloned()
            {
                Some(field) => {
                    if !seen.insert(field.name.clone()) {
                        self.emit(
                            Diagnostic::error(
                                codes::DUPLICATE_FIELD,
                                self.file,
                                init.name.span,
                                format!(
                                    "`{what}` is given `{}` twice in this literal",
                                    init.name.name
                                ),
                            )
                            .with_primary_label("given again here")
                            .with_note(
                                "each field is written once; the two values would disagree \
                                 about which one the literal holds",
                            ),
                        );
                        // Still infer the repeated value so a second mistake
                        // in it is reported, then keep the first as the one
                        // the literal is checked against.
                        match &init.value {
                            Some(value) => {
                                self.infer(value);
                            }
                            None => {
                                self.ident_ty(&init.name);
                            }
                        }
                        continue;
                    }
                    let actual = match &init.value {
                        Some(value) => self.infer(value),
                        // Shorthand: the label is also the value.
                        None => self.ident_ty(&init.name),
                    };
                    let value_span = init
                        .value
                        .as_ref()
                        .map(Expr::span)
                        .unwrap_or(init.name.span);
                    given.push((field, actual, init, value_span));
                }
                None => {
                    let available: Vec<&str> =
                        declared.iter().map(|field| field.name.as_str()).collect();
                    let mut diagnostic = Diagnostic::error(
                        codes::UNKNOWN_FIELD,
                        self.file,
                        init.name.span,
                        format!("`{what}` has no field `{}`", init.name.name),
                    )
                    .with_primary_label("no such field")
                    .with_note(format!("it has {}", list(&available)));
                    // Same pin MISSING_FIELDS already has: the declaration is
                    // where the real fields live, and a wrong name is the other
                    // half of the same question.
                    if let Some((file, at)) = declared_here
                        && !at.is_empty()
                    {
                        diagnostic = match file {
                            Some(other) => diagnostic.with_secondary_in(other, at, "declared here"),
                            None => diagnostic.with_secondary(at, "declared here"),
                        };
                    }
                    self.emit(diagnostic);
                    if let Some(value) = &init.value {
                        self.infer(value);
                    }
                }
            }
        }

        let mut bindings = HashMap::new();
        if arity > 0 {
            for (field, actual, _, _) in &given {
                field.ty.bind(actual, &mut bindings);
            }
        }

        for (field, actual, init, value_span) in &given {
            self.assign(
                actual,
                &field.ty.substitute(&bindings),
                init.value.as_ref(),
                *value_span,
                // An empty span means there is nothing to point at.
                (field.span != Span::at(0)).then(|| {
                    (
                        field.file,
                        field.span,
                        "the field it is assigned to".to_string(),
                    )
                }),
            );
        }

        let missing: Vec<&str> = declared
            .iter()
            .map(|field| field.name.as_str())
            .filter(|name| !seen.contains(*name))
            .collect();

        if !missing.is_empty() {
            let mut diagnostic = Diagnostic::error(
                codes::MISSING_FIELDS,
                self.file,
                span,
                format!("`{what}` is missing {}", list(&missing)),
            )
            .with_primary_label("incomplete literal")
            .with_note(
                "every field has to be given, because a partially built value is not a value",
            );
            if let Some((file, at)) = declared_here
                && !at.is_empty()
            {
                diagnostic = match file {
                    Some(other) => diagnostic.with_secondary_in(other, at, "declared here"),
                    None => diagnostic.with_secondary(at, "declared here"),
                };
            }
            self.emit(diagnostic);
        }

        (0..arity)
            .map(|index| bindings.get(&index).cloned().unwrap_or(Ty::Unknown))
            .collect()
    }
}

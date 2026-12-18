use super::*;

impl<'a> Checker<'a> {
    pub(super) fn infer_match(
        &mut self,
        scrutinee: &'a Expr,
        arms: &'a [MatchArm],
        span: Span,
    ) -> Ty {
        self.check_match(scrutinee, arms, span, None)
    }

    /// A `match`, with each arm checked knowing what its pattern bound.
    ///
    /// `wanted` is the type the whole expression has to produce, when there is
    /// one, and it is pushed into the arms for the same reason it is pushed
    /// into the branches of an `if`: an arm compared against the answer after
    /// the fact is no longer the arm being checked, and every refinement
    /// underneath it falls back to a runtime guard.
    pub(super) fn check_match(
        &mut self,
        scrutinee: &'a Expr,
        arms: &'a [MatchArm],
        span: Span,
        wanted: Option<(Ty, Because)>,
    ) -> Ty {
        let scrutinee_ty = self.infer(scrutinee);
        let payload = self.ok_range_of(scrutinee);

        let outer = self.facts.clone();
        let mut after: Option<Facts> = None;
        let mut result: Option<Ty> = None;

        for arm in arms {
            // One arm's bindings are not another's, and nor are the facts
            // about them.
            self.facts = outer.clone();
            self.bind_pattern(&arm.pattern, &scrutinee_ty);

            // `match f() { ok(n) => ..` is the other way the payload of a
            // fallible call comes out, and the name bound here is the only
            // thing that ever stands for it.
            if let Some(def) = self.ok_binding(&arm.pattern) {
                let range = payload.meet(self.declared_range(def));
                self.facts.set(def, range);
            }

            let arm_ty = match &wanted {
                Some((expected, because)) => {
                    self.check_against(&arm.body, expected, because.clone())
                }
                None => self.infer(&arm.body),
            };

            // Only an arm that can fall through says anything about what is
            // known past the `match`.
            if !arm_ty.absorbs() {
                after = Some(match after {
                    Some(existing) => existing.join(&self.facts),
                    None => self.facts.clone(),
                });
            }

            match &result {
                None => result = Some(arm_ty),
                Some(expected) if expected.absorbs() => result = Some(arm_ty),
                Some(expected) => {
                    // Already checked against what was wanted, so comparing the
                    // arms again would report one mistake twice.
                    if wanted.is_none() {
                        let expected = expected.clone();
                        self.assign(
                            &arm_ty,
                            &expected,
                            Some(&arm.body),
                            arm.body.span(),
                            Some((None, arms[0].span, "the first arm".to_string())),
                        );
                    }
                }
            }
        }

        self.facts = after.unwrap_or(outer);
        self.check_exhaustive(&scrutinee_ty, arms, span);
        result.unwrap_or(Ty::Never)
    }

    /// A choice is worth nothing if a case can be forgotten, so this is not
    /// optional. It is also worth nothing if a case can be swallowed, which is
    /// why a catch-all arm over a choice is rejected rather than accepted as
    /// coverage.
    pub(super) fn check_exhaustive(&mut self, scrutinee: &Ty, arms: &[MatchArm], span: Span) {
        if matches!(self.widen(scrutinee), Ty::Result(_, _)) {
            self.check_result_exhaustive(arms, span);
            return;
        }

        let widened = self.widen(scrutinee);
        if matches!(widened, Ty::Int | Ty::Str | Ty::Bool) {
            self.check_primitive_exhaustive(&widened, arms, span);
            return;
        }
        if let Some(SurfaceItem::Choice { variants, .. }) = self.external_item(&widened) {
            let names: Vec<String> = variants.iter().map(|v| v.name.clone()).collect();
            let choice = self.types.describe(&widened);
            self.check_named_exhaustive(&names, &choice, arms, span);
            return;
        }

        let Ty::Named { def, .. } = widened else {
            self.check_irrefutable_exhaustive(scrutinee, arms, span);
            return;
        };
        let Some(Nominal::Choice { variants }) = self.types.nominal(def).cloned() else {
            self.check_irrefutable_exhaustive(scrutinee, arms, span);
            return;
        };

        let mut covered: HashSet<DefId> = HashSet::new();
        let mut catch_all: Option<Span> = None;

        for arm in arms {
            for pattern in alternatives_of(&arm.pattern) {
                match pattern {
                    Pattern::Wildcard(span) => {
                        catch_all.get_or_insert(*span);
                    }
                    Pattern::Path { segments, .. } => {
                        if let Some(last) = segments.last() {
                            match self.resolutions.resolution(last.span) {
                                Some(def) if self.resolutions.def(def).kind == DefKind::Variant => {
                                    covered.insert(def);
                                }
                                // A bare binding matches every variant.
                                _ => {
                                    catch_all.get_or_insert(pattern.span());
                                }
                            }
                        }
                    }
                    Pattern::Tuple { path, .. } => {
                        if let Some(last) = path.last()
                            && let Some(def) = self.resolutions.resolution(last.span)
                        {
                            covered.insert(def);
                        }
                    }
                    Pattern::Record { path, fields, .. } => {
                        // A variant is covered only when its field patterns
                        // all match unconditionally. `One { n: 5 }` does not
                        // cover `One { n: 6 }`.
                        let covers = fields.iter().all(|field| {
                            field
                                .pattern
                                .as_ref()
                                .is_none_or(|pattern| !self.pattern_contains_test(pattern))
                        });
                        if covers
                            && let Some(last) = path.last()
                            && let Some(def) = self.resolutions.resolution(last.span)
                        {
                            covered.insert(def);
                        }
                    }
                    _ => {}
                }
            }
        }

        let name = self.types.name_of(def).to_string();

        if let Some(catch_all) = catch_all {
            self.emit(
                Diagnostic::error(
                    codes::CATCH_ALL_ON_CHOICE,
                    self.file,
                    catch_all,
                    format!("this arm matches every variant of `{name}`"),
                )
                .with_primary_label("catches everything")
                .with_secondary(span, "in this match")
                .with_note(format!(
                    "list the variants instead: adding one to `{name}` should break every match that has to care, and a catch-all arm is what stops that from happening"
                )),
            );
            return;
        }

        let missing: Vec<&str> = variants
            .iter()
            .filter(|variant| !covered.contains(&variant.def))
            .map(|variant| variant.name.as_str())
            .collect();

        if !missing.is_empty() {
            self.emit(
                Diagnostic::error(
                    codes::NON_EXHAUSTIVE_MATCH,
                    self.file,
                    span,
                    format!("this match does not cover {}", list(&missing)),
                )
                .with_primary_label("not exhaustive")
                .with_note(format!(
                    "every variant of `{name}` needs an arm, and there is no wildcard to fall back on"
                )),
            );
        }
    }

    /// Exhaustiveness for a scrutinee that is not a choice or `Result`.
    ///
    /// Records, lists, functions and `()` have no variants to list, so the
    /// only way to cover every value is an arm whose pattern cannot fail: `_`,
    /// a binding, or a record pattern whose sub-patterns are all irrefutable.
    /// Without this check an empty or literal-only match passed and failed at
    /// run time with `no arm of this match accepted`.
    pub(super) fn check_irrefutable_exhaustive(
        &mut self,
        scrutinee: &Ty,
        arms: &[MatchArm],
        span: Span,
    ) {
        let widened = self.widen(scrutinee);
        // Int, String and Bool have their own rules (literal arms can exhaust
        // Bool) and errors have already been reported.
        if matches!(
            widened,
            Ty::Int | Ty::Str | Ty::Bool | Ty::Unknown | Ty::Never
        ) {
            return;
        }
        if arms
            .iter()
            .any(|arm| self.pattern_is_irrefutable(&arm.pattern))
        {
            return;
        }
        let name = self.types.describe(scrutinee);
        self.emit(
            Diagnostic::error(
                codes::NON_EXHAUSTIVE_MATCH,
                self.file,
                span,
                format!("this match on {name} has no arm that matches every value"),
            )
            .with_primary_label("not exhaustive")
            .with_note(format!(
                "every value of {name} has to be handled, and an arm with a literal inside it \
                 only handles the values that literal matches; add a `_` arm"
            )),
        );
    }

    /// Exhaustiveness for the primitive scrutinees: `Int`, `Str` and `Bool`.
    ///
    /// A `match` on one of these used to pass with no catch-all arm, because
    /// only choices and `Result` were checked. A failed test run then reached
    /// "no arm of this match accepted `2`". `Int` and `Str` have more values
    /// than literal arms can list, so they need an arm that always matches;
    /// `Bool` is finite and can name both values or fall back to one.
    pub(super) fn check_primitive_exhaustive(
        &mut self,
        scrutinee: &Ty,
        arms: &[MatchArm],
        span: Span,
    ) {
        let mut catch_all = false;
        let mut booleans: HashSet<bool> = HashSet::new();
        let mut saw_error = false;

        for arm in arms {
            for pattern in alternatives_of(&arm.pattern) {
                match pattern {
                    Pattern::Wildcard(_) => catch_all = true,
                    Pattern::Path { segments, .. } => {
                        let is_variant = segments.last().is_some_and(|last| {
                            self.resolutions.resolution(last.span).is_some_and(|def| {
                                self.resolutions.def(def).kind == DefKind::Variant
                            })
                        });
                        if !is_variant {
                            // A local binding matches any value.
                            catch_all = true;
                        }
                    }
                    Pattern::Bool { value, .. } => {
                        booleans.insert(*value);
                    }
                    Pattern::Error(_) => saw_error = true,
                    _ => {}
                }
            }
        }

        if catch_all || saw_error {
            return;
        }

        if matches!(scrutinee, Ty::Bool) {
            let missing: Vec<&str> = [false, true]
                .into_iter()
                .filter(|value| !booleans.contains(value))
                .map(|value| if value { "true" } else { "false" })
                .collect();
            if !missing.is_empty() {
                self.emit(
                    Diagnostic::error(
                        codes::NON_EXHAUSTIVE_MATCH,
                        self.file,
                        span,
                        format!("this match does not cover {}", list(&missing)),
                    )
                    .with_primary_label("not exhaustive")
                    .with_note(
                        "a `Bool` match needs an arm for `true` and one for `false`, or a `_` arm",
                    ),
                );
            }
            return;
        }

        let name = self.types.describe(scrutinee);
        self.emit(
            Diagnostic::error(
                codes::NON_EXHAUSTIVE_MATCH,
                self.file,
                span,
                format!("this match on {name} has no arm that matches every value"),
            )
            .with_primary_label("not exhaustive")
            .with_note(format!(
                "{name} has more values than literal arms can list; add a `_` arm"
            )),
        );
    }

    /// A pattern that every value of its own shape matches.
    pub(super) fn pattern_is_irrefutable(&self, pattern: &Pattern) -> bool {
        match pattern {
            Pattern::Wildcard(_) => true,
            Pattern::Path { segments, .. } => segments.last().is_some_and(|last| {
                self.resolutions
                    .resolution(last.span)
                    .is_some_and(|def| self.resolutions.def(def).kind == DefKind::Local)
            }),
            Pattern::Record { path, fields, .. } => {
                let is_record =
                    path.last()
                        .and_then(|last| self.resolutions.resolution(last.span))
                        .is_some_and(|def| match self.resolutions.def(def).kind {
                            DefKind::Record => true,
                            DefKind::Import => self.resolutions.import(def).is_some_and(|export| {
                                export.kind == deed_resolve::ExportKind::Record
                            }),
                            _ => false,
                        });
                is_record
                    && fields.iter().all(|field| {
                        field
                            .pattern
                            .as_ref()
                            .is_none_or(|inner| self.pattern_is_irrefutable(inner))
                    })
            }
            Pattern::OneOf { alternatives, .. } => alternatives
                .iter()
                .any(|alternative| self.pattern_is_irrefutable(alternative)),
            Pattern::Int { .. }
            | Pattern::Str { .. }
            | Pattern::Bool { .. }
            | Pattern::Tuple { .. }
            | Pattern::Error(_) => false,
        }
    }

    /// Exhaustiveness for a choice declared in another module.
    ///
    /// The same two rules, matched by name rather than by `DefId`, because a
    /// variant from elsewhere has a local import def that says nothing about
    /// which variant of which choice it is.
    pub(super) fn check_named_exhaustive(
        &mut self,
        variants: &[String],
        choice: &str,
        arms: &[MatchArm],
        span: Span,
    ) {
        let mut covered: HashSet<String> = HashSet::new();
        let mut catch_all: Option<Span> = None;

        for arm in arms {
            for pattern in alternatives_of(&arm.pattern) {
                match pattern {
                    Pattern::Wildcard(span) => {
                        catch_all.get_or_insert(*span);
                    }
                    Pattern::Path { segments, .. } => match segments.last() {
                        Some(last) if variants.contains(&last.name) => {
                            covered.insert(last.name.clone());
                        }
                        // A bare binding matches every variant.
                        _ => {
                            catch_all.get_or_insert(pattern.span());
                        }
                    },
                    Pattern::Tuple { path, .. } => {
                        if let Some(last) = path.last() {
                            covered.insert(last.name.clone());
                        }
                    }
                    Pattern::Record { path, fields, .. } => {
                        let covers = fields.iter().all(|field| {
                            field
                                .pattern
                                .as_ref()
                                .is_none_or(|pattern| !self.pattern_contains_test(pattern))
                        });
                        if covers && let Some(last) = path.last() {
                            covered.insert(last.name.clone());
                        }
                    }
                    _ => {}
                }
            }
        }

        if let Some(catch_all) = catch_all {
            self.emit(
                Diagnostic::error(
                    codes::CATCH_ALL_ON_CHOICE,
                    self.file,
                    catch_all,
                    format!("this arm matches every variant of {choice}"),
                )
                .with_primary_label("catches everything")
                .with_secondary(span, "in this match")
                .with_note(
                    "list the variants instead: adding one to a choice should break every \
                     match that has to care, and that is as true across a module boundary \
                     as inside one",
                ),
            );
            return;
        }

        let missing: Vec<&str> = variants
            .iter()
            .filter(|name| !covered.contains(*name))
            .map(String::as_str)
            .collect();

        if !missing.is_empty() {
            self.emit(
                Diagnostic::error(
                    codes::NON_EXHAUSTIVE_MATCH,
                    self.file,
                    span,
                    format!("this match does not cover {}", list(&missing)),
                )
                .with_primary_label("not exhaustive")
                .with_note(format!(
                    "every variant of {choice} needs an arm, and there is no wildcard to fall back on"
                )),
            );
        }
    }

    /// A `Result` has two cases and the same rules apply: both have to be
    /// handled, and neither can be swallowed by a catch-all.
    pub(super) fn check_result_exhaustive(&mut self, arms: &[MatchArm], span: Span) {
        let mut covered: HashSet<&'static str> = HashSet::new();
        let mut catch_all: Option<Span> = None;

        for arm in arms {
            for pattern in alternatives_of(&arm.pattern) {
                match pattern {
                    Pattern::Wildcard(span) => {
                        catch_all.get_or_insert(*span);
                    }
                    Pattern::Path { .. } => {
                        catch_all.get_or_insert(pattern.span());
                    }
                    Pattern::Tuple { path, elements, .. } => {
                        // `ok(5)` does not cover `ok(6)`; only an irrefutable
                        // payload pattern covers the case.
                        let covers = elements
                            .iter()
                            .all(|element| !self.pattern_contains_test(element));
                        if !covers {
                            continue;
                        }
                        let name = path.last().and_then(|last| {
                            let def = self.resolutions.resolution(last.span)?;
                            Some(self.resolutions.def(def).name.clone())
                        });
                        match name.as_deref() {
                            Some("ok") => {
                                covered.insert("ok");
                            }
                            Some("err") => {
                                covered.insert("err");
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }

        if let Some(catch_all) = catch_all {
            self.emit(
                Diagnostic::error(
                    codes::CATCH_ALL_ON_CHOICE,
                    self.file,
                    catch_all,
                    "this arm matches both cases of the `Result`",
                )
                .with_primary_label("catches everything")
                .with_secondary(span, "in this match")
                .with_note("write `ok(...)` and `err(...)` instead, so the failure case cannot be handled by accident"),
            );
            return;
        }

        let missing: Vec<&str> = ["ok", "err"]
            .into_iter()
            .filter(|case| !covered.contains(case))
            .collect();

        if !missing.is_empty() {
            self.emit(
                Diagnostic::error(
                    codes::NON_EXHAUSTIVE_MATCH,
                    self.file,
                    span,
                    format!("this match does not cover {}", list(&missing)),
                )
                .with_primary_label("not exhaustive")
                .with_note("a `Result` has two cases and both need an arm"),
            );
        }
    }

    /// Whether a pattern contains a test (a literal) somewhere inside it.
    ///
    /// Used by exhaustiveness: an arm such as `One { n: 5 }` leaves other
    /// values of `One` unmatched and so does not cover the variant. A nested
    /// variant pattern is not treated as a test here: several arms may
    /// together cover the variants of the nested choice, as `err(TooBig { .. })`
    /// and `err(Empty)` do.
    pub(super) fn pattern_contains_test(&self, pattern: &Pattern) -> bool {
        match pattern {
            Pattern::Int { .. }
            | Pattern::Str { .. }
            | Pattern::Bool { .. }
            | Pattern::OneOf { .. } => true,
            Pattern::Wildcard(_) | Pattern::Path { .. } | Pattern::Error(_) => false,
            Pattern::Tuple { elements, .. } => elements
                .iter()
                .any(|element| self.pattern_contains_test(element)),
            Pattern::Record { fields, .. } => fields.iter().any(|field| {
                field
                    .pattern
                    .as_ref()
                    .is_some_and(|pattern| self.pattern_contains_test(pattern))
            }),
        }
    }

    /// The name an `ok(n)` pattern binds, when it binds exactly one.
    pub(super) fn ok_binding(&self, pattern: &Pattern) -> Option<DefId> {
        let Pattern::Tuple { path, elements, .. } = pattern else {
            return None;
        };
        let head = path.last()?;
        let head_def = self.resolutions.resolution(head.span)?;
        if self.resolutions.def(head_def).kind != DefKind::Builtin
            || self.resolutions.def(head_def).name != "ok"
        {
            return None;
        }

        let [Pattern::Path { segments, .. }] = elements.as_slice() else {
            return None;
        };
        let [only] = segments.as_slice() else {
            return None;
        };
        let def = self.def_of(only)?;
        (self.resolutions.def(def).kind == DefKind::Local).then_some(def)
    }

    pub(super) fn bind_pattern(&mut self, pattern: &Pattern, ty: &Ty) {
        match pattern {
            Pattern::Wildcard(_)
            // An alternative binds nothing, which the resolver enforces, so
            // there is nothing here to give a type to.
            | Pattern::OneOf { .. }
            | Pattern::Error(_) => {}
            Pattern::Int { value, span } => {
                self.check_literal_pattern(ty, Ty::Int, &format!("`{value}`"), *span);
            }
            Pattern::Str { value, span } => {
                self.check_literal_pattern(
                    ty,
                    Ty::Str,
                    &format!("the string `{}`", value.escape_debug()),
                    *span,
                );
            }
            Pattern::Bool { value, span } => {
                self.check_literal_pattern(ty, Ty::Bool, &format!("`{value}`"), *span);
            }

            Pattern::Path { segments, .. } => {
                if let Some(only) = segments.first()
                    && segments.len() == 1
                    && let Some(def) = self.def_of(only)
                    && self.resolutions.def(def).kind == DefKind::Local
                {
                    self.def_types.insert(def, ty.clone());
                    return;
                }
                // A path that names a variant is a test on the scrutinee's
                // choice, not a binder. A variant of some other choice never
                // matches this value, and used to check cleanly because a
                // path pattern binds nothing.
                let Some(last) = segments.last() else {
                    return;
                };
                let Some(def) = self.resolutions.resolution(last.span) else {
                    return;
                };
                let is_variant = match self.resolutions.def(def).kind {
                    DefKind::Variant => true,
                    DefKind::Import => self
                        .resolutions
                        .import(def)
                        .is_some_and(|export| export.kind == ExportKind::Variant),
                    _ => false,
                };
                if !is_variant {
                    return;
                }
                let Some((owner, _)) = self.pattern_owner(def, last) else {
                    return;
                };
                self.check_pattern_owner(ty, &owner, last, "matches");
            }

            Pattern::Tuple {
                path,
                elements,
                span,
            } => self.bind_result_pattern(path, elements, *span, ty),

            Pattern::Record { path, fields, span } => {
                let last = path.last();
                let resolved = last.and_then(|last| {
                    self.resolutions
                        .resolution(last.span)
                        .map(|def| (def, last))
                });
                let owned = resolved.and_then(|(def, last)| {
                    self.pattern_owner(def, last).map(|owner| (def, last, owner))
                });
                if let Some((_, last, (owner, declared_fields))) = &owned {
                    // The pattern names some other choice or record than the
                    // value being matched; the arm can never be taken.
                    self.check_pattern_owner(ty, owner, last, "matches");
                    let widened = self.widen(ty);
                    let declared = declared_fields.as_deref().unwrap_or(&[]);
                    if declared.is_empty() && !fields.is_empty() && !widened.absorbs() {
                        self.emit(
                            Diagnostic::error(
                                codes::PATTERN_MISMATCH,
                                self.file,
                                *span,
                                format!("`{}` has no fields, and this pattern names some", last.name),
                            )
                            .with_primary_label("this variant carries no fields"),
                        );
                    }
                    for field in fields {
                        let found = declared
                            .iter()
                            .find(|declared| declared.name == field.name.name);
                        if found.is_none() && !declared.is_empty() && !widened.absorbs() {
                            self.emit(
                                Diagnostic::error(
                                    codes::PATTERN_MISMATCH,
                                    self.file,
                                    field.name.span,
                                    format!("`{}` has no field `{}`", last.name, field.name.name),
                                )
                                .with_primary_label("no such field"),
                            );
                        }
                    }
                }
                let variant_fields = owned
                    .as_ref()
                    .and_then(|(_, _, (_, declared))| declared.clone());

                // What the scrutinee was applied to, so a binder reads at the
                // type the value actually has. `Some { value }` on an
                // `Option<Int>` binds an `Int` and not the `T` the choice was
                // declared with, and a binder that stayed a type parameter
                // would be a parameter of a declaration nobody is inside.
                let bindings = match self.widen(ty) {
                    Ty::Named { args, .. } | Ty::External { args, .. } => bindings_for(&args),
                    _ => HashMap::new(),
                };

                let mut seen: HashMap<&str, Span> = HashMap::new();
                for field in fields {
                    if let Some(first) = seen.get(field.name.name.as_str()) {
                        self.emit(
                            Diagnostic::error(
                                codes::DUPLICATE_PATTERN_FIELD,
                                self.file,
                                field.name.span,
                                format!("field `{}` is named twice in this pattern", field.name.name),
                            )
                            .with_primary_label("named again here")
                            .with_secondary(*first, "first named here")
                            .with_note(
                                "a pattern matches each field once; remove the repeated field",
                            ),
                        );
                    } else {
                        seen.insert(field.name.name.as_str(), field.name.span);
                    }

                    let field_ty = variant_fields
                        .as_ref()
                        .and_then(|fields| fields.iter().find(|f| f.name == field.name.name))
                        .map(|f| f.ty.substitute(&bindings))
                        .unwrap_or(Ty::Unknown);

                    match &field.pattern {
                        Some(pattern) => self.bind_pattern(pattern, &field_ty),
                        None => {
                            if let Some(def) = self.def_of(&field.name) {
                                self.def_types.insert(def, field_ty);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Whether a pattern matches every value of its type.
    ///
    /// A `let` has no second arm, so only these patterns may appear there.
    /// An unresolved name or an error pattern counts as matching to avoid a
    /// second complaint about one mistake.
    pub(super) fn pattern_always_matches(&self, pattern: &Pattern) -> bool {
        match pattern {
            Pattern::Wildcard(_) | Pattern::Error(_) => true,
            Pattern::Path { segments, .. } => {
                let Some(only) = segments.first() else {
                    return false;
                };
                if segments.len() != 1 {
                    return false;
                }
                match self.def_of(only) {
                    // A bare variant is refutable, and anything else a path
                    // resolved to is diagnosed by an earlier pass.
                    Some(def) => self.resolutions.def(def).kind != DefKind::Variant,
                    None => true,
                }
            }
            Pattern::Record { path, fields, .. } => {
                let Some(last) = path.last() else {
                    return false;
                };
                let Some(def) = self.resolutions.resolution(last.span) else {
                    return true;
                };
                let is_record = self.resolutions.def(def).kind == DefKind::Record
                    || (self.resolutions.def(def).kind == DefKind::Import
                        && self
                            .resolutions
                            .import(def)
                            .is_some_and(|export| export.kind == ExportKind::Record));
                if !is_record {
                    return false;
                }
                fields.iter().all(|field| {
                    field
                        .pattern
                        .as_ref()
                        .is_none_or(|pattern| self.pattern_always_matches(pattern))
                })
            }
            Pattern::Int { .. }
            | Pattern::Str { .. }
            | Pattern::Bool { .. }
            | Pattern::Tuple { .. }
            | Pattern::OneOf { .. } => false,
        }
    }

    /// Which choice or record a variant or record pattern names, and the
    /// fields it declares.
    pub(super) fn pattern_owner(
        &self,
        def: DefId,
        last: &Ident,
    ) -> Option<(PatternOwner, Option<Vec<FieldTy>>)> {
        let data = self.resolutions.def(def);
        match data.kind {
            DefKind::Record => {
                let fields = self.variant_fields(def)?;
                Some((PatternOwner::Local(def), Some(fields)))
            }
            DefKind::Variant => {
                let parent = data.parent?;
                if let Some(module) = self.resolutions.import_module(parent) {
                    let choice = &self.resolutions.def(parent).name;
                    let SurfaceItem::Choice { variants, .. } = self.world.get(module, choice)?
                    else {
                        return None;
                    };
                    let variant = variants.iter().find(|variant| variant.name == last.name)?;
                    let fields = variant.fields.as_ref().map(|fields| {
                        fields
                            .iter()
                            .map(|(name, ty)| FieldTy {
                                name: name.clone(),
                                ty: ty.clone(),
                                span: Span::at(0),
                                file: None,
                            })
                            .collect()
                    });
                    return Some((
                        PatternOwner::External {
                            module: module.to_string(),
                            name: choice.clone(),
                        },
                        fields,
                    ));
                }
                Some((PatternOwner::Local(parent), self.variant_fields(def)))
            }
            DefKind::Import => {
                let module = self.resolutions.import_module(def)?.to_string();
                let export = self.resolutions.import(def)?;
                let surface = self.world.get(&module, &last.name)?;
                match (export.kind, surface) {
                    (ExportKind::Record, SurfaceItem::Record { fields, .. }) => {
                        let fields = fields
                            .iter()
                            .map(|(name, ty)| FieldTy {
                                name: name.clone(),
                                ty: ty.clone(),
                                span: Span::at(0),
                                file: None,
                            })
                            .collect();
                        Some((
                            PatternOwner::External {
                                module,
                                name: last.name.clone(),
                            },
                            Some(fields),
                        ))
                    }
                    (ExportKind::Variant, SurfaceItem::Variant { choice, fields, .. }) => {
                        let fields = fields.as_ref().map(|fields| {
                            fields
                                .iter()
                                .map(|(name, ty)| FieldTy {
                                    name: name.clone(),
                                    ty: ty.clone(),
                                    span: Span::at(0),
                                    file: None,
                                })
                                .collect()
                        });
                        Some((
                            PatternOwner::External {
                                module,
                                name: choice.to_string(),
                            },
                            fields,
                        ))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Reports a pattern naming a choice or record other than the one the
    /// scrutinee has. A refinement widens to its base, and an unknown
    /// scrutinee stays quiet because a diagnostic is already on its way.
    pub(super) fn check_pattern_owner(
        &mut self,
        ty: &Ty,
        owner: &PatternOwner,
        last: &Ident,
        verb: &str,
    ) {
        let widened = self.widen(ty);
        if widened.absorbs() {
            return;
        }
        let matches = match (owner, &widened) {
            (PatternOwner::Local(def), Ty::Named { def: found, .. }) => def == found,
            (
                PatternOwner::External { module, name },
                Ty::External {
                    module: found_module,
                    name: found_name,
                    ..
                },
            ) => module.as_str() == found_module.as_ref() && name.as_str() == found_name.as_ref(),
            _ => false,
        };
        if matches {
            return;
        }
        let described = self.types.describe(&widened);
        let expected = match owner {
            PatternOwner::Local(def) => {
                let data = self.resolutions.def(*def);
                match data.kind {
                    DefKind::Choice => format!("a variant of `{}`", data.name),
                    _ => format!("the record `{}`", data.name),
                }
            }
            PatternOwner::External { name, .. } => format!("`{name}`"),
        };
        self.emit(
            Diagnostic::error(
                codes::PATTERN_MISMATCH,
                self.file,
                last.span,
                format!("`{}` {verb} {expected}, and this is {described}", last.name),
            )
            .with_primary_label("cannot match this type"),
        );
    }

    /// Whether a literal pattern can match a value of `ty` at all.
    ///
    /// Naming what the literal is (`5`, `"five"`, `true`) against a scrutinee
    /// of a different type used to check cleanly because a literal pattern has
    /// no binders for `bind_pattern` to type; the arm then never matched. A
    /// refinement widens to its base here as everywhere else, and an unknown
    /// scrutinee stays quiet because a diagnostic is already on its way.
    pub(super) fn check_literal_pattern(
        &mut self,
        ty: &Ty,
        expected: Ty,
        written: &str,
        span: Span,
    ) {
        let widened = self.widen(ty);
        if widened.absorbs() || widened == expected {
            return;
        }
        let described = self.types.describe(&widened);
        let expected = self.types.describe(&expected);
        self.emit(
            Diagnostic::error(
                codes::PATTERN_MISMATCH,
                self.file,
                span,
                format!("{written} can only match {expected}, and this is {described}"),
            )
            .with_primary_label("cannot match this type"),
        );
    }

    /// `ok(x)` and `err(e)`, the only patterns that carry a value positionally.
    ///
    /// Variants have named fields, so anything else in this shape can never
    /// match, and a pattern that can never match should say so rather than
    /// quietly falling through.
    pub(super) fn bind_result_pattern(
        &mut self,
        path: &[Ident],
        elements: &[Pattern],
        span: Span,
        ty: &Ty,
    ) {
        let head = path.last().and_then(|last| {
            let def = self.resolutions.resolution(last.span)?;
            (self.resolutions.def(def).kind == DefKind::Builtin)
                .then(|| self.resolutions.def(def).name.clone())
        });

        let inner = match (head.as_deref(), self.widen(ty)) {
            (Some("ok"), Ty::Result(ok, _)) => *ok,
            (Some("err"), Ty::Result(_, err)) => *err,
            (Some(name @ ("ok" | "err")), other) => {
                if !other.absorbs() {
                    let described = self.types.describe(&other);
                    self.emit(
                        Diagnostic::error(
                            codes::PATTERN_MISMATCH,
                            self.file,
                            span,
                            format!("`{name}(...)` matches a `Result`, and this is {described}"),
                        )
                        .with_primary_label("cannot match"),
                    );
                }
                Ty::Unknown
            }
            _ => {
                self.emit(
                    Diagnostic::error(
                        codes::PATTERN_MISMATCH,
                        self.file,
                        span,
                        "only `ok` and `err` carry a value in a pattern",
                    )
                    .with_primary_label("not a pattern that can match")
                    .with_note(
                        "variants have named fields, so they are matched with `Variant { field }`",
                    ),
                );
                Ty::Unknown
            }
        };

        if elements.len() != 1 {
            self.emit(
                Diagnostic::error(
                    codes::PATTERN_MISMATCH,
                    self.file,
                    span,
                    format!(
                        "this pattern binds {} values, and it should bind one",
                        elements.len()
                    ),
                )
                .with_primary_label("wrong number of bindings"),
            );
        }

        for element in elements {
            self.bind_pattern(element, &inner);
        }
    }

    pub(super) fn variant_fields(&self, named: DefId) -> Option<Vec<FieldTy>> {
        // A record is a shape with one set of fields and no parent, and a
        // pattern reads it the same way a variant's is read. Leaving it out
        // meant every name a record pattern bound had no type, which is not
        // an error anywhere and is a value the backend cannot compile.
        if let Some(Nominal::Record { fields }) = self.types.nominal(named) {
            return Some(fields.clone());
        }
        let parent = self.resolutions.def(named).parent?;
        match self.types.nominal(parent)? {
            Nominal::Choice { variants } => variants
                .iter()
                .find(|candidate| candidate.def == named)
                .and_then(|candidate| candidate.fields.clone()),
            _ => None,
        }
    }
}

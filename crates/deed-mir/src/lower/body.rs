use super::*;

impl Lowering<'_> {
    pub(super) fn block(&mut self, block: &ast::Block) -> Result<Block, Unlowered> {
        let mut stmts = Vec::new();
        for stmt in &block.stmts {
            match stmt {
                ast::Stmt::Let {
                    pattern,
                    init,
                    span,
                    ..
                } => {
                    let value = self.expr(init)?;
                    let ty = self.ty_at(init.span())?;
                    let local = self.function.add_local(ty.clone());
                    match pattern {
                        ast::Pattern::Path { segments, .. } if segments.len() == 1 => {
                            if let Some(def) = self.resolutions.resolution(segments[0].span) {
                                self.slots.insert(def, local);
                            }
                            stmts.push(Stmt::Assign { local, value });
                        }
                        ast::Pattern::Wildcard(_) => stmts.push(Stmt::Assign { local, value }),
                        // A `let` has no second arm, so the pattern has to
                        // always apply. The checker already refuses one that
                        // does not, and this reads the same paths a match arm
                        // reads rather than a second way of taking a value
                        // apart.
                        other => {
                            let Ty::Aggregate(layout) = ty else {
                                return Err(unlowered("a `let` that takes a value apart", *span));
                            };
                            let (named, bindings) = self.arm_pattern(other, layout)?;
                            if named.len() != self.layout(layout).variants.len() {
                                return Err(unlowered("a `let` that could fail", *span));
                            }
                            stmts.push(Stmt::Assign { local, value });
                            for (path, name) in bindings {
                                let mut read = Expr::Local(local);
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
                                let bound = self.function.add_local(field_ty);
                                if let Some(def) = self.resolutions.resolution(name.span) {
                                    self.slots.insert(def, bound);
                                }
                                stmts.push(Stmt::Assign {
                                    local: bound,
                                    value: read,
                                });
                            }
                        }
                    }
                }
                ast::Stmt::Expr(expr) => {
                    let value = self.expr(expr)?;
                    stmts.push(Stmt::Discard(value));
                }
                ast::Stmt::Assert { condition, span } => {
                    // An assertion that does not hold ends the run, and that
                    // is the same shape a broken contract has.
                    let checked = self.expr(condition)?;
                    stmts.push(Stmt::Discard(Expr::If {
                        condition: Box::new(checked),
                        then: Box::new(Block::of(Expr::Unit)),
                        otherwise: Box::new(Block {
                            stmts: vec![Stmt::Fail {
                                code: crate::codes::ASSERTION_FAILED.to_string(),
                                message: format!("an assertion at {} did not hold", span.start),
                                span: *span,
                            }],
                            value: Expr::Unit,
                        }),
                        ty: Box::new(Ty::Unit),
                    }));
                }
                ast::Stmt::Return { value, .. } => {
                    let value = match value {
                        Some(value) => self.expr(value)?,
                        None => Expr::Unit,
                    };
                    stmts.extend(self.return_stmts(value));
                }
                ast::Stmt::Abandon { span } => {
                    // `abandon` lowers to a contract-style failure with its
                    // own code. The compiled backend emits an `unreachable`
                    // the same way it does for any `Stmt::Fail`.
                    stmts.push(Stmt::Fail {
                        code: crate::codes::ABANDONED.to_string(),
                        message: format!(
                            "this computation was abandoned by its handler at {}",
                            span.start
                        ),
                        span: *span,
                    });
                }
                ast::Stmt::Assign {
                    target,
                    value,
                    span,
                } => {
                    // The only assignment the language has, and it writes a
                    // field of the enclosing handler's state. Outside one
                    // there is nothing to write to, and the resolver already
                    // said so.
                    let Some((shape, cell)) = self.state else {
                        return Err(unlowered("an assignment outside a handler", *span));
                    };
                    let field = self.layout(shape).variants[0]
                        .fields
                        .iter()
                        .position(|field| field.name == target.name.as_str())
                        .ok_or_else(|| {
                            unlowered("an assignment to something that is not state", *span)
                        })?;
                    let lowered = self.expr(value)?;
                    stmts.push(Stmt::SetField {
                        object: Expr::Local(cell),
                        layout: shape,
                        variant: 0,
                        field,
                        value: lowered,
                    });
                }
                ast::Stmt::Refuses { span, .. } => {
                    return Err(unlowered("`assert refuses`", *span));
                }
            }
        }

        let value = match &block.tail {
            Some(tail) => self.expr(tail)?,
            None => Expr::Unit,
        };
        Ok(Block { stmts, value })
    }

    /// One expression, with whatever the checker could not settle about it
    /// checked around it.
    ///
    /// Every way a refined value can come into existence goes through here,
    /// which is the point: the arrangement this replaces checked arguments
    /// and annotated `let`s and nothing else, so a return value carried a
    /// warning and no check.
    pub(super) fn expr(&mut self, expr: &ast::Expr) -> Result<Expr, Unlowered> {
        let lowered = self.raw_expr(expr)?;
        self.guarded(expr.span(), lowered)
    }

    /// What a refinement the checker left `Guarded` costs at runtime.
    ///
    /// The value is bound, the predicate is run against it, and a failure
    /// ends the run the way any contract failure does. Nothing at all when
    /// the checker settled it, which is the whole of what the tier buys.
    pub(super) fn guarded(&mut self, span: Span, value: Expr) -> Result<Expr, Unlowered> {
        if self.checking {
            return Ok(value);
        }
        let Some(guard) = self.guards.get(&span).copied() else {
            return Ok(value);
        };
        let Some(refinement) = self.refinements.get(&guard.refinement) else {
            return Ok(value);
        };
        let predicate = refinement.predicate;
        let name = refinement.name.clone();
        // A predicate that never says `value` says nothing about the value,
        // and there is nothing to bind it to.
        let Some(subject) = refinement.subject else {
            return Ok(value);
        };

        let ty = self.ty_at(span)?;
        let held = self.function.add_local(ty.clone());

        // What the predicate is about, and whether there is one to ask about.
        let (bound_ty, read, only_when) = if guard.inside_ok {
            let Ty::Aggregate(layout) = ty else {
                return Err(unlowered(
                    "a refinement on a `Result` this cannot see inside",
                    span,
                ));
            };
            let (ok, _) = self.outcomes(layout, span)?;
            let payload = self.layout(layout).variants[ok].fields[0].ty.clone();
            (
                payload,
                Expr::Field {
                    value: Box::new(Expr::Local(held)),
                    layout,
                    variant: ok,
                    field: 0,
                },
                Some(Expr::Binary {
                    op: BinaryOp::Eq,
                    left: Box::new(Expr::Discriminant {
                        value: Box::new(Expr::Local(held)),
                        layout,
                    }),
                    right: Box::new(Expr::Int(ok as i64)),
                    span,
                }),
            )
        } else {
            (ty, Expr::Local(held), None)
        };

        let bound = self.function.add_local(bound_ty);

        // The predicate talks about `value`, which is in scope nowhere else,
        // so it is bound here and whatever the name meant before is put back.
        let outer = self.slots.insert(subject, bound);
        self.checking = true;
        let condition = self.raw_expr(predicate);
        self.checking = false;
        match outer {
            Some(was) => {
                self.slots.insert(subject, was);
            }
            None => {
                self.slots.remove(&subject);
            }
        }

        let mut check = vec![
            Stmt::Assign {
                local: bound,
                value: read,
            },
            Stmt::Discard(Expr::If {
                condition: Box::new(condition?),
                then: Box::new(Block::of(Expr::Unit)),
                otherwise: Box::new(Block {
                    stmts: vec![Stmt::Fail {
                        code: crate::codes::REFINEMENT_FAILED.to_string(),
                        message: format!("this value does not satisfy `{name}`"),
                        span,
                    }],
                    value: Expr::Unit,
                }),
                ty: Box::new(Ty::Unit),
            }),
        ];

        if let Some(condition) = only_when {
            check = vec![Stmt::Discard(Expr::If {
                condition: Box::new(condition),
                then: Box::new(Block {
                    stmts: check,
                    value: Expr::Unit,
                }),
                otherwise: Box::new(Block::of(Expr::Unit)),
                ty: Box::new(Ty::Unit),
            })];
        }

        let mut stmts = vec![Stmt::Assign { local: held, value }];
        stmts.extend(check);
        Ok(Expr::Block(Box::new(Block {
            stmts,
            value: Expr::Local(held),
        })))
    }

    pub(super) fn raw_expr(&mut self, expr: &ast::Expr) -> Result<Expr, Unlowered> {
        Ok(match expr {
            ast::Expr::Int { value, .. } => Expr::Int(*value),
            ast::Expr::Bool { value, .. } => Expr::Bool(*value),
            ast::Expr::Str { value, .. } => Expr::Str(value.clone()),
            ast::Expr::Unit(_) => Expr::Unit,
            ast::Expr::Ident(ident) => {
                let def = self
                    .resolutions
                    .resolution(ident.span)
                    .ok_or_else(|| unlowered("a name nothing resolved", ident.span))?;
                match self.slots.get(&def) {
                    Some(local) => Expr::Local(*local),
                    // Not a local. Inside a handler operation it may be a
                    // field of the state, which is written bare the way a
                    // parameter is and reads out of the cell.
                    None => {
                        if let Some((shape, cell)) = self.state
                            && let Some(field) = self.layout(shape).variants[0]
                                .fields
                                .iter()
                                .position(|field| field.name == ident.name.as_str())
                        {
                            return Ok(Expr::Field {
                                value: Box::new(Expr::Local(cell)),
                                layout: shape,
                                variant: 0,
                                field,
                            });
                        }

                        // A function used as a value, which is a closure
                        // that captured nothing. Declared here or imported:
                        // both are a name that is not a local and not a
                        // variant, and the value is built the same way.
                        if let Some(def) = self.resolutions.resolution(ident.span)
                            && self.names_a_function(def)
                        {
                            return self.function_value(&ident.name, def, ident.span);
                        }

                        // So it is a variant carrying no fields, written
                        // bare the way this language writes them.
                        let (layout, variant) = self.variant_named(&ident.name, ident.span)?;
                        if !self.layout(layout).variants[variant].fields.is_empty() {
                            return Err(unlowered(
                                "a variant with fields written without them",
                                ident.span,
                            ));
                        }
                        Expr::Make {
                            layout,
                            variant,
                            fields: Vec::new(),
                        }
                    }
                }
            }
            ast::Expr::Unary { op, operand, .. } => Expr::Unary {
                op: match op {
                    ast::UnaryOp::Not => UnaryOp::Not,
                    ast::UnaryOp::Neg => UnaryOp::Negate,
                },
                operand: Box::new(self.expr(operand)?),
            },
            ast::Expr::Binary {
                op, lhs, rhs, span, ..
            } => {
                let operand = self.ty_at(lhs.span())?;
                let left = self.expr(lhs)?;
                // The left side is the shape the right side has to be, and it
                // is the only thing that says so when the right side is
                // `ok("twenty")`: what an `ok` holds says nothing about what
                // the `err` half would have held, and two `Result` layouts
                // hold different widths.
                let outer = self.expected.replace(operand.clone());
                let right = self.expr(rhs);
                self.expected = outer;
                let right = right?;

                // `&&` and `||` short-circuit: the right side only runs when
                // the left side has not already decided the answer. Emitted as
                // an `If` here because a plain binary operator in the backend
                // evaluates both operands, which ran `false && boom()`.
                if matches!(op, ast::BinaryOp::And | ast::BinaryOp::Or) {
                    let (then, otherwise) = match op {
                        ast::BinaryOp::And => (Block::of(right), Block::of(Expr::Bool(false))),
                        _ => (Block::of(Expr::Bool(true)), Block::of(right)),
                    };
                    return Ok(Expr::If {
                        condition: Box::new(left),
                        then: Box::new(then),
                        otherwise: Box::new(otherwise),
                        ty: Box::new(Ty::Bool),
                    });
                }

                if let Some((module, function)) = self.types.operators().get(span).cloned() {
                    let func = self.operator_target(&module, &function, *span)?;
                    // A comparison asks the one binding for `<`, so `a > b` is
                    // `b < a` and `a <= b` is not `b < a`. Swapping here rather
                    // than looking up a second function is what keeps the four
                    // from being able to disagree.
                    let (swap, negate) = op.from_less_than();
                    let args = if swap {
                        vec![right, left]
                    } else {
                        vec![left, right]
                    };
                    let call = Expr::Call {
                        func,
                        args,
                        span: *span,
                    };
                    return Ok(if negate {
                        Expr::Unary {
                            op: UnaryOp::Not,
                            operand: Box::new(call),
                        }
                    } else {
                        call
                    });
                }

                Expr::Binary {
                    op: binary(*op, &operand, *span)?,
                    left: Box::new(left),
                    right: Box::new(right),
                    span: *span,
                }
            }
            ast::Expr::Call { callee, args, span } => {
                // `Io.write(out, text)`. Nothing a compiled module can do by
                // itself, so it becomes a call to the host. The capability
                // is the first argument and stays there: the row says what
                // kind of thing is happening and the handle says which
                // resource, and neither is enough alone.
                if let ast::Expr::Field { receiver, name, .. } = &**callee
                    && let ast::Expr::Ident(qualifier) = &**receiver
                    && qualifier.name.as_str() == "Io"
                {
                    let ret = self.ty_at(*span)?;
                    let lowered = args
                        .iter()
                        .map(|arg| self.expr(arg))
                        .collect::<Result<Vec<_>, _>>()?;
                    return Ok(Expr::Host {
                        name: format!("io.{}", name.name),
                        args: lowered,
                        ret: Box::new(ret),
                    });
                }

                // `Log.note("hi")`. Whether the receiver is an effect or a
                // value is a question the resolver already answered, and the
                // effects table is what it comes out as here.
                if let ast::Expr::Field { receiver, name, .. } = &**callee
                    && let ast::Expr::Ident(qualifier) = &**receiver
                    && let Some(effect) = self.effects.get(qualifier.name.as_str()).copied()
                {
                    let operation = self
                        .signatures
                        .get(qualifier.name.as_str())
                        .and_then(|declared| {
                            declared
                                .operations
                                .iter()
                                .position(|sig| sig.name.name == name.name)
                        })
                        .ok_or_else(|| {
                            unlowered("an operation this effect does not declare", name.span)
                        })?;
                    let lowered = args
                        .iter()
                        .map(|arg| self.expr(arg))
                        .collect::<Result<Vec<_>, _>>()?;
                    return Ok(Expr::Perform {
                        effect,
                        operation,
                        args: lowered,
                        ret: Box::new(self.ty_at(*span)?),
                    });
                }

                let ast::Expr::Ident(name) = &**callee else {
                    // A callee that is not a name is a value, and a value can
                    // be a call of its own, so it is held in a local: the
                    // backend reads a `CallIndirect` callee twice, once for
                    // the environment and once for the code pointer, and
                    // evaluating `chooser()(n)` twice would run it twice.
                    //
                    // Held before the arguments are lowered, so what runs
                    // first is what is written first.
                    let callee_ty = self.ty_at(callee.span())?;
                    let held = self.function.add_local(callee_ty);
                    let value = self.expr(callee)?;
                    let lowered = args
                        .iter()
                        .map(|arg| self.expr(arg))
                        .collect::<Result<Vec<_>, _>>()?;
                    let ret = self.ty_at(*span)?;
                    return Ok(Expr::Block(Box::new(Block {
                        stmts: vec![Stmt::Assign { local: held, value }],
                        value: Expr::CallIndirect {
                            callee: Box::new(Expr::Local(held)),
                            args: lowered,
                            ret: Box::new(ret),
                            span: *span,
                        },
                    })));
                };
                let def = self
                    .resolutions
                    .resolution(name.span)
                    .ok_or_else(|| unlowered("a call to a name nothing resolved", name.span))?;

                let lowered = args
                    .iter()
                    .map(|arg| self.expr(arg))
                    .collect::<Result<Vec<_>, _>>()?;

                // A local holding a function value is called through the
                // value rather than by name, since which body it points at
                // is not known here.
                if let Some(local) = self.slots.get(&def).copied() {
                    let ret = self.ty_at(*span)?;
                    return Ok(Expr::CallIndirect {
                        callee: Box::new(Expr::Local(local)),
                        args: lowered,
                        ret: Box::new(ret),
                        span: *span,
                    });
                }

                // `by_def` is the module being compiled and only it: a
                // `DefId` is an index into one module's resolution table, so
                // a definition from somewhere else that happens to have the
                // same number would find a function here and call it. Which
                // is what happened, silently, to a recursive function in an
                // imported module: `run` in `std/task` reached whatever had
                // its number in the program that imported it.
                let known = (self.at == 0).then(|| self.by_def.get(&def)).flatten();
                match known {
                    Some(func) => Expr::Call {
                        func: *func,
                        args: lowered,
                        span: *span,
                    },
                    // Not something with a signature of its own. A generic
                    // declaration is one of these and gets a copy per set of
                    // type arguments; everything else is a name the language
                    // provides, and only the ones whose answer is already
                    // sitting in memory are here.
                    None => {
                        // A call into another module, lowered from the
                        // module it was written in.
                        if let Some(func) = self.crossed(def, args, *span)? {
                            return Ok(Expr::Call {
                                func,
                                args: lowered,
                                span: *span,
                            });
                        }

                        if let Some(found) = self.declarations.get(name.name.as_str())
                            && !found.sig.generics.is_empty()
                        {
                            let generics = found.sig.generics.clone();
                            let copy = self.instantiate(&name.name, &generics, args, *span)?;
                            return Ok(Expr::Call {
                                func: copy,
                                args: lowered,
                                span: *span,
                            });
                        }

                        let subject = match args.first() {
                            Some(first) => self.ty_at(first.span())?,
                            None => Ty::Unit,
                        };

                        // `ok(x)` and `err(x)`, the only way to build a
                        // `Result`. Which variant is which comes from the
                        // layout rather than from a number written here, so
                        // the two places that know the order are one place.
                        if matches!(name.name.as_str(), "ok" | "err") {
                            let layout = self.result_at(*span)?;
                            let variant = self
                                .layout(layout)
                                .variants
                                .iter()
                                .position(|held| held.name == name.name.as_str())
                                .ok_or_else(|| {
                                    unlowered("`ok` or `err` on something else", name.span)
                                })?;
                            return Ok(Expr::Make {
                                layout,
                                variant,
                                fields: lowered,
                            });
                        }

                        // Which walk answers this depends on what was hashed,
                        // the same way `==` does, so it carries its type
                        // rather than naming one runtime function.
                        if name.name == "hash" {
                            let value = lowered
                                .into_iter()
                                .next()
                                .ok_or_else(|| unlowered("`hash` with nothing", name.span))?;
                            return Ok(Expr::Hashed {
                                value: Box::new(value),
                                ty: Box::new(subject),
                            });
                        }

                        let which = match (name.name.as_str(), &subject) {
                            ("length", Ty::Str) => crate::runtime::STR_LEN,
                            ("length", Ty::List(_)) => crate::runtime::LIST_LEN,
                            ("at", _) => crate::runtime::LIST_AT,
                            // The accumulator of a walk that only pushes is
                            // written where it stands rather than copied. The
                            // slot is what identifies it, so a `push` onto
                            // anything else in the same body is still a copy.
                            ("push", _) if self.appends_in_place(lowered.first()) => {
                                crate::runtime::LIST_APPEND
                            }
                            ("push", _) => crate::runtime::LIST_PUSH,
                            ("repeat", _) => crate::runtime::LIST_REPEAT,
                            ("split", _) => crate::runtime::STR_SPLIT,
                            ("join", _) => crate::runtime::STR_JOIN,
                            ("trim", _) => crate::runtime::STR_TRIM,
                            ("upper", _) => crate::runtime::STR_UPPER,
                            ("lower", _) => crate::runtime::STR_LOWER,
                            ("to_string", _) => crate::runtime::INT_TO_STR,
                            ("to_int", _) => crate::runtime::STR_TO_INT,
                            (other, _) => {
                                return Err(unlowered(&format!("a call to `{other}`"), name.span));
                            }
                        };
                        // What the checker recorded for the call, rather than
                        // a type written here per name: `at` on a list of
                        // records and `at` on a list of numbers hand back
                        // different `Result`s and only the checker knows
                        // which.
                        let ret = self.ty_at(*span)?;
                        Expr::Runtime {
                            name: which,
                            args: lowered,
                            ret: Box::new(ret),
                        }
                    }
                }
            }
            ast::Expr::If {
                condition,
                then_branch,
                else_branch,
                span,
            } => {
                // Ask for the whole expression's type. Reading the then
                // branch's tail was wrong when that branch leaves by
                // `return`: it has no tail, the result is `Never`, and the
                // `if` still has the other branch's value type (`Int`), so
                // the module failed validation with a Unit-typed `if` that
                // left a value behind.
                let ty = self.ty_at(*span)?;
                let otherwise = match else_branch {
                    None => Block::of(Expr::Unit),
                    Some(other) => Block::of(self.expr(other)?),
                };
                Expr::If {
                    condition: Box::new(self.expr(condition)?),
                    then: Box::new(self.block(then_branch)?),
                    otherwise: Box::new(otherwise),
                    ty: Box::new(ty),
                }
            }
            ast::Expr::Block(block) => Expr::Block(Box::new(self.block(block)?)),
            ast::Expr::List { elements, span } => {
                let element = match elements.first() {
                    Some(first) => self.ty_at(first.span())?,
                    // Nothing to look at, and nothing that reads the element
                    // type of an empty list needs it to be right, since there
                    // is no element to read.
                    None => Ty::Unit,
                };
                let _ = span;
                Expr::List {
                    element: Box::new(element),
                    items: elements
                        .iter()
                        .map(|item| self.expr(item))
                        .collect::<Result<Vec<_>, _>>()?,
                }
            }
            ast::Expr::StructLit { path, fields, span } => {
                let ast::Expr::Ident(name) = &**path else {
                    return Err(unlowered("a literal with a dotted name", *span));
                };
                let (layout, variant) = self.variant_named(&name.name, *span)?;
                // Written in whatever order somebody typed, stored in the
                // order the layout declared, because a field's place is a
                // property of the type rather than of one literal.
                let declared: Vec<(String, Ty)> = self.layout(layout).variants[variant]
                    .fields
                    .iter()
                    .map(|field| (field.name.clone(), field.ty.clone()))
                    .collect();
                let written_in_order = fields
                    .iter()
                    .map(|given| given.name.name.as_str())
                    .eq(declared.iter().map(|(name, _)| name.as_str()));

                // Written in whatever order somebody typed, stored in the
                // order the layout declared, because a field's place is a
                // property of the type rather than of one literal. When the
                // written order differs, lower the field expressions in the
                // source order into temporaries first: a literal's fields are
                // evaluated as written, and the backend used to run them in
                // declaration order, so an effect in one field could observe
                // the wrong order.
                if !written_in_order {
                    let mut stmts = Vec::new();
                    let mut locals: HashMap<String, Local> = HashMap::new();
                    for written in fields {
                        let (_, ty) = declared
                            .iter()
                            .find(|(name, _)| name.as_str() == written.name.name.as_str())
                            .ok_or_else(|| {
                                unlowered(
                                    "a field this literal's type does not declare",
                                    written.span,
                                )
                            })?;
                        let local = match &written.value {
                            Some(value) => {
                                let lowered = self.expr(value)?;
                                let local = self.function.add_local(ty.clone());
                                stmts.push(Stmt::Assign {
                                    local,
                                    value: lowered,
                                });
                                local
                            }
                            None => {
                                let def =
                                    self.resolutions.resolution(written.name.span).ok_or_else(
                                        || unlowered("a shorthand field", written.name.span),
                                    )?;
                                match self.slots.get(&def) {
                                    Some(local) => *local,
                                    None => {
                                        return Err(unlowered(
                                            "a shorthand field naming something that is not a local",
                                            written.name.span,
                                        ));
                                    }
                                }
                            }
                        };
                        locals.insert(written.name.name.clone(), local);
                    }
                    let mut values = Vec::new();
                    for (name, _) in &declared {
                        let local = locals
                            .get(name)
                            .copied()
                            .ok_or_else(|| unlowered("a literal missing a field", *span))?;
                        values.push(Expr::Local(local));
                    }
                    let make = Expr::Make {
                        layout,
                        variant,
                        fields: values,
                    };
                    return Ok(if stmts.is_empty() {
                        make
                    } else {
                        Expr::Block(Box::new(Block { stmts, value: make }))
                    });
                }

                let mut values = Vec::new();
                for (field, _) in &declared {
                    let written = fields
                        .iter()
                        .find(|given| given.name.name.as_str() == field.as_str())
                        .ok_or_else(|| unlowered("a literal missing a field", *span))?;
                    values.push(match &written.value {
                        Some(value) => self.expr(value)?,
                        // `Pair { left, right }`, the shorthand.
                        None => {
                            let def = self
                                .resolutions
                                .resolution(written.name.span)
                                .ok_or_else(|| unlowered("a shorthand field", written.name.span))?;
                            match self.slots.get(&def) {
                                Some(local) => Expr::Local(*local),
                                None => {
                                    return Err(unlowered(
                                        "a shorthand field naming something that is not a local",
                                        written.name.span,
                                    ));
                                }
                            }
                        }
                    });
                }
                Expr::Make {
                    layout,
                    variant,
                    fields: values,
                }
            }
            ast::Expr::Field {
                receiver,
                name,
                span,
            } => {
                if let Some(limit) = expr.int_limit() {
                    return Ok(Expr::Int(limit));
                }

                let receiver_ty = self.ty_at(receiver.span())?;

                // `sys.console`. A capability has no fields to read: it is a
                // handle, and narrowing it is something only the host can
                // do. So this is a call rather than a load, which is also
                // what makes it impossible for a compiled program to widen
                // one by reaching into its own memory.
                if receiver_ty == Ty::Capability {
                    let held = self.expr(receiver)?;
                    return Ok(Expr::Host {
                        name: format!("sys.{}", name.name),
                        args: vec![held],
                        ret: Box::new(self.ty_at(*span)?),
                    });
                }

                let Ty::Aggregate(layout) = receiver_ty else {
                    return Err(unlowered("reading a field of this", *span));
                };
                let held = self.layout(layout);
                let (variant, field) = held
                    .variants
                    .iter()
                    .enumerate()
                    .find_map(|(at, one)| {
                        one.fields
                            .iter()
                            .position(|field| field.name == name.name.as_str())
                            .map(|index| (at, index))
                    })
                    .ok_or_else(|| unlowered("a field this type does not declare", *span))?;
                Expr::Field {
                    value: Box::new(self.expr(receiver)?),
                    layout,
                    variant,
                    field,
                }
            }
            ast::Expr::Match {
                scrutinee,
                arms,
                span,
            } => self.match_arms(scrutinee, arms, *span)?,
            ast::Expr::For {
                binder,
                index,
                iterable,
                accumulator,
                keep,
                body,
                span,
            } => self.walk(
                binder,
                index.as_ref(),
                iterable,
                accumulator.as_ref(),
                keep.as_deref(),
                body,
                *span,
            )?,
            ast::Expr::Closure { params, body, span } => self.closure(params, body, *span)?,
            ast::Expr::With {
                handlers,
                body,
                span,
            } => self.install(handlers, body, *span)?,
            ast::Expr::Try { operand, span } => self.propagate(operand, *span)?,
            ast::Expr::Old { span, .. } => {
                let Some(local) = self.old_values.get(span).copied() else {
                    return Err(unlowered("`old(...)` outside a postcondition", *span));
                };
                Expr::Local(local)
            }
            other => {
                return Err(unlowered("this expression", other.span()));
            }
        })
    }
}

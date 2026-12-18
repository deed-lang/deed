use super::*;

impl Lowering<'_> {
    /// Whether this `push` writes where it stands rather than copying.
    ///
    /// The first argument is what says so: the accumulator's own slot, or a
    /// field of it that the walk reserved room for. Anything else is a list
    /// somebody could still be holding.
    pub(super) fn appends_in_place(&self, first: Option<&Expr>) -> bool {
        match (&self.appending, first) {
            (Some(Appending::Whole(carried)), Some(Expr::Local(local))) => local == carried,
            (Some(Appending::Fields(carried, built)), Some(Expr::Field { value, field, .. })) => {
                matches!(&**value, Expr::Local(local) if local == carried) && built.contains(field)
            }
            _ => false,
        }
    }

    /// The accumulator a walk starts from, with the fields it builds reserved.
    ///
    /// `built` names them, because the rule is about the source; which slot
    /// each one is comes from the layout the literal already lowered to, so
    /// the two places that know a record's field order stay one place. The
    /// rule holds every turn to the same shape as this one, so a field is in
    /// the same place every turn. The indices reserved are written into
    /// `reserved`.
    pub(super) fn reserve(
        &mut self,
        start: Expr,
        built: &[String],
        list: Local,
        reserved: &mut Vec<usize>,
    ) -> Expr {
        let Expr::Make {
            layout,
            variant,
            mut fields,
        } = start
        else {
            return start;
        };

        let places: Vec<(usize, Ty)> = self.layout(layout).variants[variant]
            .fields
            .iter()
            .enumerate()
            .filter(|(_, field)| built.iter().any(|name| name == &field.name))
            .map(|(at, field)| (at, field.ty.clone()))
            .collect();
        for (at, ty) in places {
            fields[at] = Expr::Runtime {
                name: crate::runtime::LIST_ROOM,
                args: vec![Expr::Runtime {
                    name: crate::runtime::LIST_LEN,
                    args: vec![Expr::Local(list)],
                    ret: Box::new(Ty::Int),
                }],
                ret: Box::new(ty),
            };
            reserved.push(at);
        }

        Expr::Make {
            layout,
            variant,
            fields,
        }
    }

    /// A `for` walk: a counter, the list's own length as the bound, and a
    /// body that rebinds the accumulator.
    ///
    /// The index is generated here rather than read from the program, so
    /// every element read is inside the list by construction and none of
    /// them needs a bound check. That is the one place this backend indexes
    /// without asking, and it is why [`Expr::ElementAt`] exists separately
    /// from the prelude's `at`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn walk(
        &mut self,
        binder: &ast::Ident,
        index: Option<&ast::Ident>,
        iterable: &ast::Expr,
        accumulator: Option<&ast::Accumulator>,
        keep: Option<&ast::Expr>,
        body: &ast::Block,
        span: Span,
    ) -> Result<Expr, Unlowered> {
        let list_ty = self.ty_at(iterable.span())?;
        let Ty::List(element_ty) = list_ty.clone() else {
            return Err(unlowered("a walk over something that is not a list", span));
        };

        let list = self.function.add_local(list_ty);
        let counter = self.function.add_local(Ty::Int);
        let element = self.function.add_local((*element_ty).clone());

        // A walk whose accumulator is only ever pushed onto builds one list
        // rather than one a turn, and a record accumulator gets the same
        // argument one field at a time. Both are decided from the source
        // before any of it is lowered, because the rules are about what the
        // source does with a name. See
        // `design/decisions/2026-08-04-a-walk-that-only-pushes.md` and
        // `design/decisions/2026-08-04-a-walk-that-pushes-into-a-record.md`.
        //
        // Whether `length` here is the one the language provides is the one
        // thing the rules cannot see for themselves: shadowing a builtin is a
        // warning rather than an error, and a `length` a program wrote could
        // hand the accumulator to something that keeps it.
        let resolutions = self.resolutions;
        let provided = |span: Span| {
            resolutions
                .resolution(span)
                .is_some_and(|def| resolutions.def(def).kind == DefKind::Builtin)
        };
        let shape = accumulator.map(|one| crate::shape::Walk {
            name: &one.name.name,
            init: &one.init,
            keep,
            body,
        });
        // The rule is about the shape; that the accumulator is a list is a
        // question about its type, and this is where the type is known.
        let carries_a_list = match accumulator {
            Some(one) => matches!(self.ty_at(one.init.span())?, Ty::List(_)),
            None => false,
        };
        let in_place = carries_a_list
            && shape
                .as_ref()
                .is_some_and(|walk| crate::shape::only_pushes(walk, &provided));

        // A list accumulator answers no fields, because the two rules ask
        // about different shapes of what a walk starts from.
        let built_fields = match &shape {
            Some(walk) => crate::shape::pushed_fields(walk, &provided),
            None => Vec::new(),
        };

        let mut reserved = Vec::new();
        let (carried, start) = match accumulator {
            Some(one) => {
                let ty = self.ty_at(one.init.span())?;
                let value = if in_place {
                    // As long as the list being walked, which bounds how much
                    // it can grow. A walk that starts from a list it was
                    // handed copies that list in first, because whoever
                    // handed it over is still holding it.
                    let room = Expr::Runtime {
                        name: crate::runtime::LIST_LEN,
                        args: vec![Expr::Local(list)],
                        ret: Box::new(Ty::Int),
                    };
                    if crate::shape::starts_empty(&one.init) {
                        Expr::Runtime {
                            name: crate::runtime::LIST_ROOM,
                            args: vec![room],
                            ret: Box::new(ty.clone()),
                        }
                    } else {
                        let from = self.expr(&one.init)?;
                        Expr::Runtime {
                            name: crate::runtime::LIST_ROOM_FROM,
                            args: vec![from, room],
                            ret: Box::new(ty.clone()),
                        }
                    }
                } else {
                    let built = self.expr(&one.init)?;
                    self.reserve(built, &built_fields, list, &mut reserved)
                };
                (self.function.add_local(ty), value)
            }
            None => (self.function.add_local(Ty::Unit), Expr::Unit),
        };

        if let Some(one) = accumulator
            && let Some(def) = self.resolutions.resolution(one.name.span)
        {
            self.slots.insert(def, carried);
        }
        if let Some(def) = self.resolutions.resolution(binder.span) {
            self.slots.insert(def, element);
        }
        if let Some(at) = index
            && let Some(def) = self.resolutions.resolution(at.span)
        {
            self.slots.insert(def, counter);
        }

        let walked = self.expr(iterable)?;

        let mut condition = Expr::Binary {
            op: BinaryOp::LtInt,
            left: Box::new(Expr::Local(counter)),
            right: Box::new(Expr::Runtime {
                name: crate::runtime::LIST_LEN,
                args: vec![Expr::Local(list)],
                ret: Box::new(Ty::Int),
            }),
            span,
        };
        if let Some(more) = keep {
            // Read before each turn, with the accumulator in scope, which is
            // where the language already says it is read.
            condition = Expr::Binary {
                op: BinaryOp::And,
                left: Box::new(condition),
                right: Box::new(self.expr(more)?),
                span,
            };
        }

        let turn = {
            let outer = self.appending.take();
            self.appending = if in_place {
                Some(Appending::Whole(carried))
            } else if reserved.is_empty() {
                None
            } else {
                Some(Appending::Fields(carried, reserved))
            };
            let turn = self.block(body);
            self.appending = outer;
            turn?
        };
        let inner = vec![
            Stmt::Assign {
                local: element,
                value: Expr::ElementAt {
                    list: Box::new(Expr::Local(list)),
                    index: Box::new(Expr::Local(counter)),
                    element: element_ty,
                },
            },
            Stmt::Assign {
                local: carried,
                value: Expr::Block(Box::new(turn)),
            },
            Stmt::Assign {
                local: counter,
                value: Expr::Binary {
                    op: BinaryOp::AddInt,
                    left: Box::new(Expr::Local(counter)),
                    right: Box::new(Expr::Int(1)),
                    span,
                },
            },
        ];

        Ok(Expr::Block(Box::new(Block {
            stmts: vec![
                Stmt::Assign {
                    local: list,
                    value: walked,
                },
                Stmt::Assign {
                    local: counter,
                    value: Expr::Int(0),
                },
                Stmt::Assign {
                    local: carried,
                    value: start,
                },
                Stmt::While {
                    condition,
                    body: inner,
                },
            ],
            value: Expr::Local(carried),
        })))
    }

    /// Whether a name is a function, wherever it was declared.
    pub(super) fn names_a_function(&self, def: DefId) -> bool {
        match self.resolutions.def(def).kind {
            deed_resolve::DefKind::Function => true,
            deed_resolve::DefKind::Import => self
                .resolutions
                .import(def)
                .is_some_and(|export| export.kind == deed_resolve::ExportKind::Function),
            _ => false,
        }
    }

    /// A function used as a value, which is a closure that captured nothing.
    ///
    /// A call through a value passes the environment first and a call by name
    /// does not, so the two cannot be the same function however empty the
    /// environment is. What the value points at is a wrapper that takes the
    /// environment, ignores it, and calls the real one. One wrapper per
    /// function rather than one per mention, so `map(step, xs)` written twice
    /// costs one.
    pub(super) fn function_value(
        &mut self,
        name: &str,
        def: DefId,
        span: Span,
    ) -> Result<Expr, Unlowered> {
        // A function from another module is lowered in its own module first,
        // the same way a call into one is, and the wrapper is built over what
        // came back. `insert(m, k, v, cmp_string)` is the shape: the callback
        // a keyed library takes is named rather than written out, and the name
        // is an import.
        let known = (self.at == 0).then(|| self.by_def.get(&def)).flatten();
        let func = match known {
            Some(func) => *func,
            None => self
                .crossed(def, &[], span)?
                .ok_or_else(|| unlowered(&format!("the name `{name}`"), span))?,
        };
        let declaration = match self.declarations.get(name).copied() {
            Some(declaration) => declaration,
            None => self
                .resolutions
                .import_module(def)
                .and_then(|path| self.units.iter().find(|unit| unit.path == path))
                .and_then(|unit| unit.declarations.get(name).copied())
                .ok_or_else(|| unlowered(&format!("the name `{name}`"), span))?,
        };

        // The environment a value carries. Nothing is captured, so it holds
        // the code pointer and nothing else.
        let known = format!("{}/value of `{name}`", self.units[self.at].path);
        let shape = crate::LayoutId(self.shapes.len());
        self.shapes.push(crate::Layout {
            name: known.clone(),
            choice: false,
            variants: vec![crate::Variant {
                name: "closure".to_string(),
                fields: vec![crate::Field {
                    name: "code".to_string(),
                    ty: Ty::Int,
                }],
            }],
        });

        if let Some(index) = self.instantiated.get(&known).copied() {
            return Ok(Expr::Make {
                layout: shape,
                variant: 0,
                fields: vec![Expr::Int(index.0 as i64)],
            });
        }

        let mut params = vec![Ty::Aggregate(shape)];
        for param in &declaration.sig.params {
            let Some(ty) = &param.ty else {
                return Err(unlowered("a parameter with no type", param.span));
            };
            params.push(written(
                ty,
                self.layouts,
                self.aliases,
                self.nominals,
                &self.bindings.clone(),
                &mut self.shapes,
            )?);
        }
        let ret = match &declaration.sig.ret {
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

        let index = crate::FuncId(self.declared + self.lifted.len());
        self.instantiated.insert(known.clone(), index);
        let mut wrapper = Function::new(known, params, ret);
        wrapper.body = Block::of(Expr::Call {
            func,
            args: (1..=declaration.sig.params.len())
                .map(|position| Expr::Local(Local(position)))
                .collect(),
            span,
        });
        self.lifted.push(wrapper);

        Ok(Expr::Make {
            layout: shape,
            variant: 0,
            fields: vec![Expr::Int(index.0 as i64)],
        })
    }

    /// Which layout and which variant a name refers to.
    ///
    /// A record's only variant carries the record's own name, so one lookup
    /// answers both shapes.
    ///
    /// A generic choice has no layout until something asks for one at a set
    /// of type arguments, so a variant of one is not found by name at all.
    /// `Empty` and `Node` in `std/map` are that shape, and every test in that
    /// file writes one. What the checker recorded at the name says which
    /// `Map<K, V>` it is, and building that layout is the same work a call
    /// returning one would have done.
    pub(super) fn variant_named(
        &mut self,
        name: &str,
        span: Span,
    ) -> Result<(crate::LayoutId, usize), Unlowered> {
        if let Some(id) = self.layouts.get(name) {
            return Ok((*id, 0));
        }
        for (index, layout) in self.shapes.iter().enumerate() {
            if let Some(at) = layout
                .variants
                .iter()
                .position(|variant| variant.name == name)
            {
                return Ok((crate::LayoutId(index), at));
            }
        }
        if let Ok(Ty::Aggregate(id)) = self.ty_at(span)
            && let Some(at) = self
                .layout(id)
                .variants
                .iter()
                .position(|variant| variant.name == name)
        {
            return Ok((id, at));
        }

        Err(unlowered(&format!("the name `{name}`"), span))
    }
}

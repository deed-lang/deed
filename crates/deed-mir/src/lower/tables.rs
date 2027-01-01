use super::*;

/// Reads one module into the tables lowering a body from it needs.
///
/// Adds the layouts and effects it declares to `program`, so a layout id
/// means the same thing whichever module it came from.
pub(super) fn tables<'a>(
    module: &'a Module,
    resolutions: &'a Resolutions,
    types: &'a Types,
    program: &mut Program,
) -> Result<Unit<'a>, Unlowered> {
    // Every record and choice first, so a signature naming one can find it.
    // Two passes, and for the same reason as functions below: a record may
    // hold one declared under it.
    let mut layouts: HashMap<String, crate::LayoutId> = HashMap::new();

    // An alias is a name for something else, and a refinement is a claim
    // about a value rather than a shape it has, so both come out as whatever
    // they are written over. Nothing downstream needs to know either existed.
    let mut aliases: HashMap<String, &ast::TypeAlias> = HashMap::new();
    let mut nominals: HashMap<String, Nominal<'_>> = HashMap::new();
    for item in &module.items {
        match item {
            Item::TypeAlias(alias) => {
                aliases.insert(alias.name.name.to_string(), alias);
            }
            Item::Record(record) => {
                nominals.insert(record.name.name.to_string(), Nominal::Record(record));
            }
            Item::Choice(choice) => {
                nominals.insert(choice.name.name.to_string(), Nominal::Choice(choice));
            }
            _ => {}
        }
    }

    for item in &module.items {
        let (name, generics, choice) = match item {
            Item::Record(record) => (record.name.name.to_string(), &record.generics, false),
            Item::Choice(choice) => (choice.name.name.to_string(), &choice.generics, true),
            _ => continue,
        };
        if !generics.is_empty() {
            continue;
        }
        let id = program.add_layout(crate::Layout {
            name: name.clone(),
            variants: Vec::new(),
            choice,
        });
        layouts.insert(name, id);
    }

    // Taken out while the fields are filled in, because a field's type may
    // be a `Result`, and a `Result` is a layout nobody declared that has to
    // be appended as it is met.
    let mut shapes = std::mem::take(&mut program.layouts);

    for item in &module.items {
        match item {
            Item::Record(record) => {
                if !record.generics.is_empty() {
                    continue;
                }
                let id = layouts[record.name.name.as_str()];
                let variants = vec![crate::Variant {
                    name: record.name.name.to_string(),
                    fields: record
                        .fields
                        .iter()
                        .map(|field| {
                            Ok(crate::Field {
                                name: field.name.name.to_string(),
                                ty: written(
                                    &field.ty,
                                    &layouts,
                                    &aliases,
                                    &nominals,
                                    &HashMap::new(),
                                    &mut shapes,
                                )?,
                            })
                        })
                        .collect::<Result<Vec<_>, Unlowered>>()?,
                }];
                shapes[id.0].variants = variants;
            }
            Item::Choice(choice) => {
                if !choice.generics.is_empty() {
                    continue;
                }
                let id = layouts[choice.name.name.as_str()];
                let mut variants = Vec::new();
                for variant in &choice.variants {
                    let mut fields = Vec::new();
                    for field in variant.fields.iter().flatten() {
                        fields.push(crate::Field {
                            name: field.name.name.to_string(),
                            ty: written(
                                &field.ty,
                                &layouts,
                                &aliases,
                                &nominals,
                                &HashMap::new(),
                                &mut shapes,
                            )?,
                        });
                    }
                    variants.push(crate::Variant {
                        name: variant.name.name.to_string(),
                        fields,
                    });
                }
                shapes[id.0].variants = variants;
            }
            _ => {}
        }
    }
    program.layouts = shapes;

    let mut order: Vec<&ast::FnDecl> = Vec::new();
    let mut declarations: HashMap<String, &ast::FnDecl> = HashMap::new();
    for item in &module.items {
        if let Item::Function(function) = item {
            order.push(function);
            declarations.insert(function.sig.name.name.to_string(), function);
        }
    }

    // Effects, which dispatch reduces to a number and a position. What an
    // operation is called stays for the sake of anybody reading the MIR;
    // nothing looks one up by name after this.
    let mut effects: HashMap<String, crate::EffectId> = HashMap::new();
    let mut signatures: HashMap<String, &ast::EffectDecl> = HashMap::new();
    for item in &module.items {
        if let Item::Effect(effect) = item {
            let id = program.add_effect(crate::Effect {
                name: effect.name.name.to_string(),
                operations: effect
                    .operations
                    .iter()
                    .map(|operation| operation.name.name.to_string())
                    .collect(),
                interface: effect
                    .interface
                    .as_ref()
                    .map(|interface| interface.name.clone()),
            });
            effects.insert(effect.name.name.to_string(), id);
            signatures.insert(effect.name.name.to_string(), effect);
        }
    }

    let mut handlers: HashMap<String, &ast::HandlerDecl> = HashMap::new();
    for item in &module.items {
        if let Item::Handler(handler) = item {
            handlers.insert(handler.name.name.to_string(), handler);
        }
    }

    // What each alias comes out as, worked out once now that the layouts it
    // may name are all built.
    let mut alias_types: HashMap<String, Ty> = HashMap::new();
    let mut shapes = std::mem::take(&mut program.layouts);
    for (name, alias) in &aliases {
        if !alias.generics.is_empty() {
            continue;
        }
        if let Ok(lowered) = written(
            &alias.ty,
            &layouts,
            &aliases,
            &nominals,
            &HashMap::new(),
            &mut shapes,
        ) {
            alias_types.insert(name.clone(), lowered);
        }
    }
    program.layouts = shapes;

    // What each refinement says, and what it says it about. `value` is the
    // only name the language introduces on its own, and resolution gives it a
    // definition whose span is the alias name, which is what makes it findable
    // from here without matching on the word.
    let mut refinements: HashMap<DefId, Refinement<'_>> = HashMap::new();
    for alias in aliases.values() {
        let (Some(def), Some(predicate)) = (
            resolutions.resolution(alias.name.span),
            alias.refinement.as_ref(),
        ) else {
            continue;
        };
        let subject = resolutions
            .defs()
            .find(|(_, data)| {
                data.kind == deed_resolve::DefKind::Local
                    && data.name == "value"
                    && data.span == alias.name.span
            })
            .map(|(id, _)| id);
        refinements.insert(
            def,
            Refinement {
                predicate,
                subject,
                name: alias.name.name.to_string(),
            },
        );
    }

    // Everything the checker could not settle, which is what the compiled
    // program has to check for itself.
    let guards: HashMap<Span, Guard> = types
        .obligations()
        .iter()
        .filter(|obligation| obligation.tier == deed_typeck::Tier::Guarded)
        .map(|obligation| {
            (
                obligation.span,
                Guard {
                    refinement: obligation.refinement,
                    inside_ok: obligation.inside_ok,
                },
            )
        })
        .collect();

    Ok(Unit {
        path: module
            .name
            .as_ref()
            .map(ast::ModulePath::to_string_path)
            .unwrap_or_default(),
        module,
        resolutions,
        types,
        layouts,
        alias_types,
        aliases,
        nominals,
        order,
        declarations,
        effects,
        signatures,
        handlers,
        handler_from: HashMap::new(),
        guards,
        refinements,
        value_used: value_used_functions(module, resolutions),
    })
}

/// Every local function the module hands over as a value or operator target.
///
/// The checker records preconditions per direct call site, so a function
/// reached only through a function value has no entry there and its contract
/// cannot be skipped as "every caller proved it". Recording the mentions here
/// keeps that optimisation sound.
pub(super) fn value_used_functions(module: &Module, resolutions: &Resolutions) -> HashSet<DefId> {
    let mut used = HashSet::new();
    fn walk_block(block: &ast::Block, resolutions: &Resolutions, used: &mut HashSet<DefId>) {
        for stmt in &block.stmts {
            match stmt {
                ast::Stmt::Let { init, .. } => walk_expr(init, resolutions, used),
                ast::Stmt::Assign { value, .. } => walk_expr(value, resolutions, used),
                ast::Stmt::Return {
                    value: Some(value), ..
                } => walk_expr(value, resolutions, used),
                ast::Stmt::Assert { condition, .. } => walk_expr(condition, resolutions, used),
                ast::Stmt::Refuses { subject, .. } => walk_expr(subject, resolutions, used),
                ast::Stmt::Expr(expr) => walk_expr(expr, resolutions, used),
                ast::Stmt::Return { value: None, .. } | ast::Stmt::Abandon { .. } => {}
            }
        }
        if let Some(tail) = &block.tail {
            walk_expr(tail, resolutions, used);
        }
    }
    fn walk_expr(expr: &ast::Expr, resolutions: &Resolutions, used: &mut HashSet<DefId>) {
        match expr {
            ast::Expr::Call { callee, args, .. } => {
                let direct = matches!(
                    callee.as_ref(),
                    ast::Expr::Ident(ident)
                        if resolutions
                            .resolution(ident.span)
                            .is_some_and(|def| resolutions.def(def).kind == DefKind::Function)
                );
                if !direct {
                    walk_expr(callee, resolutions, used);
                }
                for arg in args {
                    walk_expr(arg, resolutions, used);
                }
            }
            ast::Expr::Ident(ident) => {
                if let Some(def) = resolutions.resolution(ident.span)
                    && resolutions.def(def).kind == DefKind::Function
                {
                    used.insert(def);
                }
            }
            _ => {
                let mut children = Vec::new();
                deed_ast::children(expr, &mut children);
                for child in children {
                    walk_expr(child, resolutions, used);
                }
            }
        }
    }
    fn walk_fn(function: &ast::FnDecl, resolutions: &Resolutions, used: &mut HashSet<DefId>) {
        for clause in &function.contract.requires {
            walk_expr(clause, resolutions, used);
        }
        for clause in &function.contract.ensures {
            walk_expr(&clause.condition, resolutions, used);
        }
        walk_block(&function.body, resolutions, used);
    }

    for item in &module.items {
        match item {
            Item::Function(function) => walk_fn(function, resolutions, &mut used),
            Item::Handler(handler) => {
                for operation in &handler.operations {
                    walk_fn(operation, resolutions, &mut used);
                }
                if let Some(finally) = &handler.finally {
                    walk_block(finally, resolutions, &mut used);
                }
            }
            Item::Test(test) => walk_block(&test.body, resolutions, &mut used),
            Item::Operator(operator) => {
                if let Some(def) = resolutions.resolution(operator.function.span)
                    && resolutions.def(def).kind == DefKind::Function
                {
                    used.insert(def);
                }
            }
            _ => {}
        }
    }
    used
}

pub(super) fn lower_impl(
    module: &Module,
    resolutions: &Resolutions,
    types: &Types,
    alongside: &[Alongside<'_>],
    include_tests: bool,
) -> Result<Program, Unlowered> {
    let mut program = Program::new();

    let mut units = vec![tables(module, resolutions, types, &mut program)?];
    for extra in alongside {
        // A module that cannot be read at all is one nothing here can call
        // into, which is a refusal at the call rather than at the file: a
        // program that imports something for one function should not be
        // turned away over the rest of it.
        if let Ok(unit) = tables(extra.module, extra.resolutions, extra.types, &mut program) {
            units.push(unit);
        }
    }

    // A type crosses a boundary the same way a function does. What it comes
    // out as is what the module that declared it built, so each module's
    // tables gain the names it borrowed rather than a copy of the shape,
    // which would give one record two layouts and make a value of it fit
    // neither.
    //
    // By name and only for what a `use` line asked for, so two modules that
    // both declare a `Point` keep their own.
    let mut pending: Vec<(usize, usize, String)> = units
        .iter()
        .enumerate()
        .flat_map(|(at, unit)| {
            unit.module.uses.iter().flat_map(move |used| {
                let path = used.path.to_string_path();
                used.names
                    .iter()
                    .map(move |name| (at, path.clone(), name.name.to_string()))
            })
        })
        .filter_map(|(at, path, name)| {
            let from = units.iter().position(|unit| unit.path == path)?;
            (from != at).then_some((at, from, name))
        })
        .collect();

    let mut taken: Vec<(usize, usize, String)> = Vec::new();
    while let Some(one) = pending.pop() {
        if taken.contains(&one) {
            continue;
        }
        taken.push(one.clone());
        let (at, from, name) = one;

        if let Some(id) = units[from].layouts.get(&name).copied() {
            units[at].layouts.insert(name.clone(), id);
        }
        if let Some(nominal) = units[from].nominals.get(&name).copied() {
            units[at].nominals.insert(name.clone(), nominal);
            // What a record's fields or a choice's variants are written over
            // may be another name that module declares and this one never
            // asked for. `use std/table.{Table}` is enough to need `Entry`,
            // which nobody writes down anywhere on this side.
            let mut named = Vec::new();
            match nominal {
                Nominal::Record(record) => {
                    for field in &record.fields {
                        names_in_type(&field.ty, &mut named);
                    }
                }
                Nominal::Choice(choice) => {
                    for variant in &choice.variants {
                        for field in variant.fields.iter().flatten() {
                            names_in_type(&field.ty, &mut named);
                        }
                    }
                }
            }
            for name in named {
                pending.push((at, from, name));
            }
        }
        if let Some(alias) = units[from].aliases.get(&name).copied() {
            units[at].aliases.insert(name.clone(), alias);
            let mut named = Vec::new();
            names_in_type(&alias.ty, &mut named);
            for name in named {
                pending.push((at, from, name));
            }
        }
        if let Some(ty) = units[from].alias_types.get(&name).cloned() {
            units[at].alias_types.insert(name.clone(), ty);
        }
        if let Some(id) = units[from].effects.get(&name).copied() {
            units[at].effects.insert(name.clone(), id);
        }
        if let Some(effect) = units[from].signatures.get(&name).copied() {
            units[at].signatures.insert(name.clone(), effect);
        }
        if let Some(handler) = units[from].handlers.get(&name).copied() {
            units[at].handlers.insert(name.clone(), handler);
            let owner = units[from].handler_from.get(&name).copied().unwrap_or(from);
            units[at].handler_from.insert(name.clone(), owner);
        }
        // A function's signature names types, and a `use` that asked for the
        // function had no reason to ask for them as well. `use
        // std/table.{set}` is the whole of what a program writes, and `set`
        // hands back a `Table<K, V>` over an `Entry<K, V>`, neither of which
        // appears anywhere on this side.
        if let Some(declaration) = units[from].declarations.get(&name).copied() {
            let mut named = Vec::new();
            for param in &declaration.sig.params {
                if let Some(ty) = &param.ty {
                    names_in_type(ty, &mut named);
                }
            }
            if let Some(ret) = &declaration.sig.ret {
                names_in_type(ret, &mut named);
            }
            for name in named {
                pending.push((at, from, name));
            }
        }
    }

    let mut shapes = std::mem::take(&mut program.layouts);

    // Two passes over functions: every signature first, so a body can call
    // anything the module declares regardless of where it sits in the file.
    // One pass would make calling forward an error, which is a rule this
    // language does not have.
    let mut by_def: HashMap<DefId, crate::FuncId> = HashMap::new();
    for declaration in &units[0].order {
        // A generic declaration has no one signature until a call says what
        // its parameters stand for, so it is lowered per instantiation
        // rather than once here.
        if !declaration.sig.generics.is_empty() {
            continue;
        }
        let name = declaration.sig.name.name.to_string();
        let mut params = Vec::new();
        for param in &declaration.sig.params {
            let Some(ty) = &param.ty else {
                return Err(unlowered("a parameter with no type", param.span));
            };
            params.push(written(
                ty,
                &units[0].layouts,
                &units[0].aliases,
                &units[0].nominals,
                &HashMap::new(),
                &mut shapes,
            )?);
        }
        let ret = match &declaration.sig.ret {
            None => Ty::Unit,
            Some(ty) => written(
                ty,
                &units[0].layouts,
                &units[0].aliases,
                &units[0].nominals,
                &HashMap::new(),
                &mut shapes,
            )?,
        };
        let id = program.add_function(Function::new(name, params, ret));
        if let Some(def) = resolutions.resolution(declaration.sig.name.span) {
            by_def.insert(def, id);
        }
    }
    program.layouts = shapes;

    let mut lifted: Vec<Function> = Vec::new();
    let mut instantiated: HashMap<String, crate::FuncId> = HashMap::new();
    let mut answered: HashMap<String, (crate::EffectId, crate::LayoutId, Vec<crate::FuncId>)> =
        HashMap::new();

    // Only the ones that got a signature above, in the same order, since a
    // generic declaration is lowered by the calls that name it rather than
    // once here.
    let concrete: Vec<&&ast::FnDecl> = units[0]
        .order
        .iter()
        .filter(|declaration| declaration.sig.generics.is_empty())
        .collect();

    for (index, declaration) in concrete.iter().enumerate() {
        let id = crate::FuncId(index);
        let mut lowering = Lowering::at(
            &units,
            0,
            &by_def,
            program.layouts.clone(),
            program.functions.len() + lifted.len(),
            &mut instantiated,
            &mut answered,
            program.functions[index].clone(),
        );

        for (position, param) in declaration.sig.params.iter().enumerate() {
            if let Some(def) = resolutions.resolution(param.name.span) {
                lowering.slots.insert(def, Local(position));
            }
        }

        lowering.postconditions = lowering.prepare_postconditions(declaration)?;
        let body = lowering.block(&declaration.body)?;
        let post = lowering.postconditions.take();
        let contract = lowering.contract(declaration)?;
        // A closure body adds a layout for its environment, so what the
        // lowering ended up with is what the program has.
        program.layouts = lowering.shapes;
        lifted.extend(lowering.lifted);
        let mut function = lowering.function;
        let body = finish_postcondition_body(body, post);
        function.body = Block {
            stmts: contract.into_iter().chain(body.stmts).collect(),
            value: body.value,
        };
        program.functions[id.0] = function;
    }

    for function in lifted {
        program.add_function(function);
    }

    // Lower test blocks into the program. Only when the caller asked for
    // them: test bodies may use features the backend cannot compile, and
    // adding them to a program that `deed build` will compile would break
    // files that used to compile cleanly.
    //
    // A test block that cannot be lowered is silently skipped: the backend
    // compiles a subset of the language on purpose. Each block that does lower
    // becomes a body function and one probe function per `assert refuses`.
    // See `crate::TestBlock` and `deed test --compiled`.
    if include_tests {
        let mut test_index: usize = 0;
        for item in &module.items {
            let ast::Item::Test(test) = item else {
                continue;
            };

            // Save enough state to roll back any partial work if the block fails.
            let prev_functions = program.functions.len();
            let saved_instantiated = instantiated.clone();
            let saved_answered = answered.clone();

            let outcome: Result<crate::TestBlock, Unlowered> = 'block: {
                let mut refuses_names: Vec<String> = Vec::new();

                // Lower one probe function per `assert refuses` statement.
                for (stmt_index, stmt) in test.body.stmts.iter().enumerate() {
                    let ast::Stmt::Refuses { subject, .. } = stmt else {
                        continue;
                    };
                    let probe_name = format!("__test_refuses_{test_index}_{stmt_index}__");
                    let probe_id = program.add_function(crate::Function::new(
                        probe_name.clone(),
                        vec![],
                        Ty::Unit,
                    ));
                    let mut lowering = Lowering::at(
                        &units,
                        0,
                        &by_def,
                        program.layouts.clone(),
                        program.functions.len(),
                        &mut instantiated,
                        &mut answered,
                        program.functions[probe_id.0].clone(),
                    );
                    let value = match lowering.expr(subject) {
                        Ok(v) => v,
                        Err(why) => break 'block Err(why),
                    };
                    program.layouts = lowering.shapes;
                    for f in lowering.lifted {
                        program.add_function(f);
                    }
                    let mut func = lowering.function;
                    func.body = Block {
                        stmts: vec![Stmt::Discard(value)],
                        value: Expr::Unit,
                    };
                    program.functions[probe_id.0] = func;
                    refuses_names.push(probe_name);
                }

                // Lower the body function, skipping `assert refuses` statements.
                let body_name = format!("__test_body_{test_index}__");
                let body_id =
                    program.add_function(crate::Function::new(body_name.clone(), vec![], Ty::Unit));
                let filtered = ast::Block {
                    stmts: test
                        .body
                        .stmts
                        .iter()
                        .filter(|s| !matches!(s, ast::Stmt::Refuses { .. }))
                        .cloned()
                        .collect(),
                    tail: test.body.tail.clone(),
                    span: test.body.span,
                };
                let mut lowering = Lowering::at(
                    &units,
                    0,
                    &by_def,
                    program.layouts.clone(),
                    program.functions.len(),
                    &mut instantiated,
                    &mut answered,
                    program.functions[body_id.0].clone(),
                );
                let body = match lowering.block(&filtered) {
                    Ok(b) => b,
                    Err(why) => break 'block Err(why),
                };
                program.layouts = lowering.shapes;
                for f in lowering.lifted {
                    program.add_function(f);
                }
                let mut func = lowering.function;
                func.body = body;
                program.functions[body_id.0] = func;

                Ok(crate::TestBlock {
                    name: test.name.clone(),
                    body: body_name,
                    refuses: refuses_names,
                })
            };

            match outcome {
                Ok(test_block) => program.tests.push(test_block),
                Err(why) => {
                    program.skipped_tests.push(crate::SkippedTest {
                        name: test.name.clone(),
                        why: why.to_string(),
                    });
                    program.functions.truncate(prev_functions);
                    instantiated = saved_instantiated;
                    answered = saved_answered;
                }
            }

            test_index += 1;
        }
    } // if include_tests

    program.entry = program.find("main");
    Ok(program)
}

/// The layout of a `Result`, built the first time one is named and found
/// after that.
///
/// A choice with two variants, which is a shape the backend already knows.
/// What makes it different from `Tone` or `CounterError` is that nobody
/// writes it down, so there is no declaration to hang it on and it has to be
/// synthesized. One per pair of types, since `Result<Int, String>` and
/// `Result<String, String>` hold different things and a shared layout would
/// read the wrong width out of memory.
///
/// Named for what it holds rather than numbered, so two calls asking for the
/// same one find it and anybody reading the MIR can tell them apart.
pub(super) fn result_layout(shapes: &mut Vec<crate::Layout>, ok: Ty, err: Ty) -> crate::LayoutId {
    let name = format!("Result<{ok:?}, {err:?}>");
    if let Some(at) = shapes.iter().position(|shape| shape.name == name) {
        return crate::LayoutId(at);
    }

    let variant = |name: &str, ty: Ty| crate::Variant {
        name: name.to_string(),
        fields: vec![crate::Field {
            name: "value".to_string(),
            ty,
        }],
    };
    let [good, bad] = crate::RESULT_VARIANTS;
    shapes.push(crate::Layout {
        name,
        variants: vec![variant(good, ok), variant(bad, err)],
        choice: true,
    });
    crate::LayoutId(shapes.len() - 1)
}

pub(super) fn instantiate_nominal(
    name: &str,
    args: &[Ty],
    span: Span,
    layouts: &HashMap<String, crate::LayoutId>,
    aliases: &HashMap<String, &ast::TypeAlias>,
    nominals: &HashMap<String, Nominal<'_>>,
    shapes: &mut Vec<crate::Layout>,
) -> Result<crate::LayoutId, Unlowered> {
    if args.is_empty()
        && let Some(id) = layouts.get(name)
    {
        return Ok(*id);
    }

    let nominal = match nominals.get(name) {
        Some(nominal) => nominal,
        None => {
            return Err(unlowered(&format!("the generic type `{name}`"), span));
        }
    };
    if nominal.generics().len() != args.len() {
        return Err(unlowered(&format!("the generic type `{name}`"), span));
    }

    let held = args
        .iter()
        .map(|ty| format!("{ty:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let instantiated = format!("{name}<{held}>");
    if let Some(at) = shapes.iter().position(|shape| shape.name == instantiated) {
        return Ok(crate::LayoutId(at));
    }

    let mut bindings = HashMap::new();
    for (generic, actual) in nominal.generics().iter().zip(args.iter().cloned()) {
        bindings.insert(generic.name.to_string(), actual);
    }

    let id = crate::LayoutId(shapes.len());
    shapes.push(crate::Layout {
        name: instantiated.clone(),
        variants: Vec::new(),
        choice: matches!(nominal, Nominal::Choice(_)),
    });

    let variants = match nominal {
        Nominal::Record(record) => vec![crate::Variant {
            name: record.name.name.to_string(),
            fields: record
                .fields
                .iter()
                .map(|field| {
                    Ok(crate::Field {
                        name: field.name.name.to_string(),
                        ty: written(&field.ty, layouts, aliases, nominals, &bindings, shapes)?,
                    })
                })
                .collect::<Result<Vec<_>, Unlowered>>()?,
        }],
        Nominal::Choice(choice) => {
            let mut variants = Vec::new();
            for variant in &choice.variants {
                let mut fields = Vec::new();
                for field in variant.fields.iter().flatten() {
                    fields.push(crate::Field {
                        name: field.name.name.to_string(),
                        ty: written(&field.ty, layouts, aliases, nominals, &bindings, shapes)?,
                    });
                }
                variants.push(crate::Variant {
                    name: variant.name.name.to_string(),
                    fields,
                });
            }
            variants
        }
    };
    shapes[id.0].variants = variants;
    Ok(id)
}

/// The MIR type of a type somebody wrote down.
///
/// A signature in this language is complete, so every type in one is written
/// rather than worked out, and reading it here asks the checker for nothing.
/// It also already passed the checker, so a name that is not one of these is
/// a type this backend has not got to rather than a mistake.
pub(super) fn written(
    ty: &ast::Type,
    layouts: &HashMap<String, crate::LayoutId>,
    aliases: &HashMap<String, &ast::TypeAlias>,
    nominals: &HashMap<String, Nominal<'_>>,
    bindings: &HashMap<String, Ty>,
    shapes: &mut Vec<crate::Layout>,
) -> Result<Ty, Unlowered> {
    written_in(
        ty,
        layouts,
        aliases,
        nominals,
        bindings,
        shapes,
        &mut Vec::new(),
    )
}

fn written_in(
    ty: &ast::Type,
    layouts: &HashMap<String, crate::LayoutId>,
    aliases: &HashMap<String, &ast::TypeAlias>,
    nominals: &HashMap<String, Nominal<'_>>,
    bindings: &HashMap<String, Ty>,
    shapes: &mut Vec<crate::Layout>,
    expanding: &mut Vec<String>,
) -> Result<Ty, Unlowered> {
    Ok(match ty {
        ast::Type::Unit(_) => Ty::Unit,
        ast::Type::Fn { .. } => Ty::Closure,
        ast::Type::Error(span) => return Err(unlowered("a type that did not parse", *span)),
        ast::Type::Named { name, args, span } => {
            // A type parameter or a module alias this name resolves to comes
            // before the builtin spellings below: `type Bool = System` is
            // `System` in this module, whatever the builtin of that name is.
            // A copy of a generic function was lowered for exactly what its
            // parameters stand for, and that is what a written parameter name
            // means here.
            if args.is_empty()
                && let Some(bound) = bindings.get(&name.name)
            {
                bound.clone()
            // A name already being expanded is not expanded again. An
            // imported alias declaration is copied into this module's table,
            // so following its target here can walk back into a local alias
            // of the same name and loop: `type System = Root` over an
            // imported `Root = System`. Reaching the name a second time
            // means the first expansion crossed into the scope that name was
            // written in, where a builtin spelling is the builtin.
            } else if !expanding.contains(&name.name)
                && let Some(alias) = aliases.get(&name.name)
            {
                let other = name.name.as_str();
                if alias.generics.len() != args.len() {
                    return Err(unlowered(&format!("the generic type `{other}`"), *span));
                }
                let mut alias_bindings = bindings.clone();
                for (generic, actual) in alias.generics.iter().zip(args) {
                    alias_bindings.insert(
                        generic.name.to_string(),
                        written_in(
                            actual, layouts, aliases, nominals, bindings, shapes, expanding,
                        )?,
                    );
                }
                expanding.push(name.name.clone());
                let lowered = written_in(
                    &alias.ty,
                    layouts,
                    aliases,
                    nominals,
                    &alias_bindings,
                    shapes,
                    expanding,
                );
                expanding.pop();
                lowered?
            } else {
                match (name.name.as_str(), args.len()) {
                    ("Int", 0) => Ty::Int,
                    ("Bool", 0) => Ty::Bool,
                    ("String", 0) => Ty::Str,
                    ("List", 1) => Ty::List(Box::new(written_in(
                        &args[0], layouts, aliases, nominals, bindings, shapes, expanding,
                    )?)),
                    ("Result", 2) => {
                        let ok = written_in(
                            &args[0], layouts, aliases, nominals, bindings, shapes, expanding,
                        )?;
                        let err = written_in(
                            &args[1], layouts, aliases, nominals, bindings, shapes, expanding,
                        )?;
                        Ty::Aggregate(result_layout(shapes, ok, err))
                    }
                    // The five capabilities the language provides. All one type
                    // here, because a handle is a handle: what a program may do
                    // with one is decided by the effect row and by which host
                    // operation it is handed to, and neither of those is a
                    // question about its representation.
                    // See `design/04-capabilities.md`.
                    ("System" | "Console" | "Clock" | "Dir" | "Net", 0) => Ty::Capability,
                    // A declared record or choice, generic or not:
                    // instantiate_nominal finds the layout a non-generic one
                    // already has, so there is no second path to it here.
                    (other, _) if nominals.contains_key(other) => {
                        let mut actuals = Vec::new();
                        for arg in args {
                            actuals.push(written_in(
                                arg, layouts, aliases, nominals, bindings, shapes, expanding,
                            )?);
                        }
                        Ty::Aggregate(instantiate_nominal(
                            other, &actuals, *span, layouts, aliases, nominals, shapes,
                        )?)
                    }
                    (other, _) => {
                        let what = if args.is_empty() {
                            format!("the type `{other}`")
                        } else {
                            format!("the generic type `{other}`")
                        };
                        return Err(unlowered(&what, *span));
                    }
                }
            }
        }
    })
}

pub(super) fn lower_ty(ty: &CheckedTy, span: Span) -> Result<Ty, Unlowered> {
    Ok(match ty {
        CheckedTy::Unit => Ty::Unit,
        CheckedTy::Bool => Ty::Bool,
        CheckedTy::Int => Ty::Int,
        CheckedTy::Str => Ty::Str,
        CheckedTy::List(element) => Ty::List(Box::new(lower_ty(element, span)?)),
        CheckedTy::Fn { .. } => Ty::Closure,
        // A refinement is a claim about a value that the checker either
        // proved or turned into a runtime check. Either way what is left to
        // compile is the base type, and this layer is where that is said.
        CheckedTy::Never => Ty::Unit,
        // The capabilities the language provides, which the checker files
        // as coming from the prelude. All one handle here, for the reason
        // `written` gives.
        CheckedTy::External { module, name, args }
            if &**module == "<prelude>"
                && args.is_empty()
                && matches!(&**name, "System" | "Console" | "Clock" | "Dir" | "Net") =>
        {
            Ty::Capability
        }
        other => {
            return Err(unlowered(&format!("a value of type `{other:?}`"), span));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An unknown name is refused by the arm that names it, not handed to
    /// `instantiate_nominal` to refuse with a generic spelling: the two
    /// refusals differ in what they call the type.
    #[test]
    fn an_unknown_type_name_is_refused_as_the_type_it_is() {
        let span = Span::new(0, 3);
        let ty = ast::Type::Named {
            name: ast::Ident::new("Foo", span),
            args: Vec::new(),
            span,
        };
        let mut shapes = Vec::new();
        let refused = written(
            &ty,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &mut shapes,
        )
        .expect_err("an undeclared type cannot be lowered");
        assert_eq!(refused.what, "the type `Foo`");
    }
}

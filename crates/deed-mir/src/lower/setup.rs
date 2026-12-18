use super::*;

impl<'a> Lowering<'a> {
    /// A lowering that reads bodies from one of the modules handed over.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn at(
        units: &'a [Unit<'a>],
        at: usize,
        by_def: &'a HashMap<DefId, crate::FuncId>,
        shapes: Vec<crate::Layout>,
        declared: usize,
        instantiated: &'a mut HashMap<String, crate::FuncId>,
        answered: &'a mut HashMap<String, (crate::EffectId, crate::LayoutId, Vec<crate::FuncId>)>,
        function: Function,
    ) -> Self {
        let unit = &units[at];
        Lowering {
            units,
            at,
            resolutions: unit.resolutions,
            types: unit.types,
            by_def,
            layouts: &unit.layouts,
            alias_types: &unit.alias_types,
            shapes,
            declared,
            lifted: Vec::new(),
            bindings: HashMap::new(),
            declarations: &unit.declarations,
            instantiated,
            effects: &unit.effects,
            signatures: &unit.signatures,
            handlers: &unit.handlers,
            aliases: &unit.aliases,
            nominals: &unit.nominals,
            answered,
            state: None,
            expected: None,
            function,
            appending: None,
            slots: HashMap::new(),
            guards: &unit.guards,
            refinements: &unit.refinements,
            checking: false,
            postconditions: None,
            old_values: HashMap::new(),
        }
    }

    /// Swaps in another module's tables, and hands back what was there.
    pub(super) fn enter(&mut self, at: usize) -> Entered<'a> {
        let unit = &self.units[at];
        Entered {
            at: std::mem::replace(&mut self.at, at),
            resolutions: std::mem::replace(&mut self.resolutions, unit.resolutions),
            types: std::mem::replace(&mut self.types, unit.types),
            layouts: std::mem::replace(&mut self.layouts, &unit.layouts),
            alias_types: std::mem::replace(&mut self.alias_types, &unit.alias_types),
            declarations: std::mem::replace(&mut self.declarations, &unit.declarations),
            effects: std::mem::replace(&mut self.effects, &unit.effects),
            signatures: std::mem::replace(&mut self.signatures, &unit.signatures),
            handlers: std::mem::replace(&mut self.handlers, &unit.handlers),
            aliases: std::mem::replace(&mut self.aliases, &unit.aliases),
            nominals: std::mem::replace(&mut self.nominals, &unit.nominals),
            guards: std::mem::replace(&mut self.guards, &unit.guards),
            refinements: std::mem::replace(&mut self.refinements, &unit.refinements),
        }
    }

    /// Puts back what [`Self::enter`] took.
    pub(super) fn leave(&mut self, was: Entered<'a>) {
        self.at = was.at;
        self.resolutions = was.resolutions;
        self.types = was.types;
        self.layouts = was.layouts;
        self.alias_types = was.alias_types;
        self.declarations = was.declarations;
        self.effects = was.effects;
        self.signatures = was.signatures;
        self.handlers = was.handlers;
        self.aliases = was.aliases;
        self.nominals = was.nominals;
        self.guards = was.guards;
        self.refinements = was.refinements;
    }
}

impl Lowering<'_> {
    /// The copy of a generic function this call goes to, lowering it if this
    /// is the first call with these type arguments.
    ///
    /// What each parameter stands for is read off the arguments, which the
    /// checker already agreed about, rather than worked out again here: a
    /// parameter written `List<T>` against an argument of `List<Int>` says
    /// `T` is `Int`, and every type parameter appears in a parameter's type
    /// because `DEED4023` refuses one that does not. That rule is what makes
    /// this possible without type arguments ever being written down.
    ///
    /// Named for what it was lowered for, so two copies cannot collide and
    /// the name in a stack trace says which one it is.
    pub(super) fn instantiate(
        &mut self,
        name: &str,
        generics: &[ast::Ident],
        args: &[ast::Expr],
        span: Span,
    ) -> Result<crate::FuncId, Unlowered> {
        let declaration = *self
            .declarations
            .get(name)
            .ok_or_else(|| unlowered("a call to something not declared here", span))?;

        let bindings = self.type_arguments(declaration, generics, args, span)?;

        // In the order the declaration wrote them. Sorted, `keys<Int, Str>`
        // and `keys<Str, Int>` were one name, so the second call reached the
        // first call's body and read the wrong half of every entry.
        let spelled: Vec<String> = generics
            .iter()
            .map(|generic| match bindings.get(generic.name.as_str()) {
                Some(ty) => format!("{ty:?}"),
                None => "?".to_string(),
            })
            .collect();
        let copy = format!("{name}<{}>", spelled.join(", "));

        if let Some(found) = self.instantiated.get(&copy) {
            return Ok(*found);
        }

        if bindings.len() != generics.len() {
            return Err(unlowered(
                &format!("a call to `{name}` whose type arguments this cannot work out"),
                span,
            ));
        }

        self.copy_of(declaration, copy, bindings)
    }

    /// What each type parameter stands for at this call.
    ///
    /// Read in the caller's tables, because the arguments are the caller's
    /// and their types are what say what the parameters stand for. Split out
    /// so a call into another module can work them out here and then lower
    /// the body over there.
    ///
    /// The return type is read as well as the arguments. A parameter that
    /// only appears inside a callback's type cannot be read off an argument,
    /// because a function value reaches this layer as one shape whatever it
    /// takes and hands back, and `map`'s `B` is exactly that. What the call
    /// itself came out as says it.
    pub(super) fn type_arguments(
        &mut self,
        declaration: &ast::FnDecl,
        generics: &[ast::Ident],
        args: &[ast::Expr],
        span: Span,
    ) -> Result<HashMap<String, Ty>, Unlowered> {
        let mut bindings: HashMap<String, Ty> = HashMap::new();
        for (param, arg) in declaration.sig.params.iter().zip(args) {
            let Some(written) = &param.ty else {
                continue;
            };
            let actual = self.ty_of_argument(arg)?;
            bind(written, &actual, generics, &mut bindings);
        }
        if bindings.len() != generics.len()
            && let Some(written) = &declaration.sig.ret
            && let Ok(actual) = self.ty_at(span)
        {
            bind(written, &actual, generics, &mut bindings);
        }

        // Last, what the checker recorded, for a parameter that appears only
        // inside a type somebody declared.
        if bindings.len() != generics.len() {
            let mut found = Vec::new();
            for (param, arg) in declaration.sig.params.iter().zip(args) {
                let (Some(written), Some(actual)) =
                    (&param.ty, self.types.type_of(arg.span()).cloned())
                else {
                    continue;
                };
                self.bind_checked(written, &actual, generics, &HashMap::new(), &mut found);
            }
            for (name, actual) in found {
                if bindings.contains_key(&name) {
                    continue;
                }
                if let Ok(lowered) = self.convert(&actual, span) {
                    bindings.insert(name, lowered);
                }
            }
        }

        // What is left is a parameter no argument said anything about, which
        // means no value of that type reached the call and none can come back
        // holding one. `holds([], key)` over a `Table<K, V>` is the shape: the
        // list is empty, so `V` is a type the call has no example of.
        //
        // A layout is still needed, because the empty list has an element
        // width, so it stands in as a number for the same reason an empty
        // list's element type does. See `Lowering::convert`.
        for generic in generics {
            bindings
                .entry(generic.name.clone())
                .or_insert_with(|| Ty::Int);
        }
        Ok(bindings)
    }

    /// What a type parameter stands for, read against what the checker
    /// recorded rather than against what the value came out as here.
    ///
    /// A generic type somebody declared reaches this layer as one layout per
    /// set of arguments, with the arguments gone: `Option<Int>` and
    /// `Option<String>` are two layouts and neither says what it holds. A
    /// parameter that appears only inside one of those cannot be read off the
    /// lowered type, and the checker still has what it stood for.
    ///
    /// `rename` carries the names an alias introduced. A parameter written
    /// `Table<K, V>` says nothing on its own: `Table` is a name for
    /// `List<Entry<K, V>>` with its own two parameters, and what the caller's
    /// `K` stands for is inside what the alias expands to, under whatever the
    /// alias called it.
    pub(super) fn bind_checked(
        &self,
        written: &ast::Type,
        actual: &CheckedTy,
        generics: &[ast::Ident],
        rename: &HashMap<String, String>,
        out: &mut Vec<(String, CheckedTy)>,
    ) {
        let ast::Type::Named { name, args, .. } = written else {
            return;
        };
        let name = match rename.get(name.name.as_str()) {
            Some(outer) => outer.clone(),
            None => name.name.to_string(),
        };

        if args.is_empty() {
            if generics
                .iter()
                .any(|one| one.name.as_str() == name.as_str())
            {
                out.push((name, actual.clone()));
            }
            return;
        }

        if let Some(alias) = self.aliases.get(name.as_str()).copied()
            && alias.generics.len() == args.len()
        {
            let mut inner = HashMap::new();
            for (generic, arg) in alias.generics.iter().zip(args) {
                if let ast::Type::Named {
                    name: written,
                    args,
                    ..
                } = arg
                    && args.is_empty()
                {
                    let outer = match rename.get(written.name.as_str()) {
                        Some(outer) => outer.clone(),
                        None => written.name.to_string(),
                    };
                    inner.insert(generic.name.to_string(), outer);
                }
            }
            self.bind_checked(&alias.ty, actual, generics, &inner, out);
            return;
        }

        // No guard on which name was written. The checker already accepted
        // the call, so the shapes line up and this is reading an answer
        // rather than searching for one, which is the same reasoning `bind`
        // gives for walking both in step.
        let actual_args: Vec<&CheckedTy> = match actual {
            CheckedTy::Named { args, .. } | CheckedTy::External { args, .. } => {
                args.iter().collect()
            }
            CheckedTy::List(element) => vec![element],
            CheckedTy::Result(ok, err) => vec![ok, err],
            _ => return,
        };
        for (written, actual) in args.iter().zip(actual_args) {
            self.bind_checked(written, actual, generics, rename, out);
        }
    }

    /// Lowers one copy of a declaration and hands back where it landed.
    ///
    /// The declaration is read in whatever tables are in place, so a call
    /// into another module enters that module first and this is the same
    /// piece of work either way.
    pub(super) fn copy_of(
        &mut self,
        declaration: &ast::FnDecl,
        copy: String,
        bindings: HashMap<String, Ty>,
    ) -> Result<crate::FuncId, Unlowered> {
        let params = declaration
            .sig
            .params
            .iter()
            .map(|param| match &param.ty {
                Some(ty) => written(
                    ty,
                    self.layouts,
                    self.aliases,
                    self.nominals,
                    &bindings,
                    &mut self.shapes,
                ),
                None => Err(unlowered("a parameter with no type", param.span)),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let ret = match &declaration.sig.ret {
            None => Ty::Unit,
            Some(ty) => written(
                ty,
                self.layouts,
                self.aliases,
                self.nominals,
                &bindings,
                &mut self.shapes,
            )?,
        };

        // Registered before the body is lowered, so a generic function that
        // calls itself with the same arguments finds the copy rather than
        // asking for another one forever.
        let id = crate::FuncId(self.declared + self.lifted.len());
        self.instantiated.insert(copy.clone(), id);
        self.lifted
            .push(Function::new(copy, params.clone(), ret.clone()));

        let outer_slots = std::mem::take(&mut self.slots);
        let outer_bindings = std::mem::replace(&mut self.bindings, bindings);
        let outer_function = std::mem::replace(&mut self.function, Function::new("", params, ret));
        let outer_postconditions = self.postconditions.take();
        let outer_old_values = std::mem::take(&mut self.old_values);

        for (position, param) in declaration.sig.params.iter().enumerate() {
            if let Some(def) = self.resolutions.resolution(param.name.span) {
                self.slots.insert(def, Local(position));
            }
        }

        let outcome: Result<_, Unlowered> = (|| {
            let post = self.prepare_postconditions(declaration)?;
            self.postconditions = post;
            let body = self.block(&declaration.body)?;
            let post = self.postconditions.take();
            let contract = self.contract(declaration)?;
            Ok((post, body, contract))
        })();
        let lowered = std::mem::replace(&mut self.function, outer_function);
        self.slots = outer_slots;
        self.bindings = outer_bindings;
        self.postconditions = outer_postconditions;
        self.old_values = outer_old_values;
        let (post, body, contract) = outcome?;

        let at = id.0 - self.declared;
        let body = finish_postcondition_body(body, post);
        self.lifted[at].locals = lowered.locals;
        self.lifted[at].body = Block {
            stmts: contract.into_iter().chain(body.stmts).collect(),
            value: body.value,
        };
        Ok(id)
    }

    /// A call into another module.
    ///
    /// The callee is lowered from its own syntax with its own tables, and
    /// only when something reaches it: a module that ships thirty functions
    /// and is imported for one contributes one, which matters because the
    /// rest of it may use shapes this backend cannot compile.
    /// The function a bound operator means.
    ///
    /// Reached by module and name rather than by definition, for the reason
    /// the checker recorded it that way: nothing imported the function, so
    /// there is no definition here that stands for it. Lowered as it is
    /// reached, the same way a call into another module is.
    pub(super) fn operator_target(
        &mut self,
        module: &str,
        function: &str,
        span: Span,
    ) -> Result<crate::FuncId, Unlowered> {
        let Some(at) = self.units.iter().position(|unit| unit.path == module) else {
            return Err(unlowered(
                &format!(
                    "an operator meaning `{function}`, whose module `{module}` was not compiled alongside"
                ),
                span,
            ));
        };
        let Some(declaration) = self.units[at].declarations.get(function).copied() else {
            return Err(unlowered(
                &format!("an operator meaning `{function}`, which `{module}` does not declare"),
                span,
            ));
        };

        let copy = format!("{module}/{function}<>");
        if let Some(found) = self.instantiated.get(&copy) {
            return Ok(*found);
        }
        let was = self.enter(at);
        let lowered = self.copy_of(declaration, copy, HashMap::new());
        self.leave(was);
        lowered
    }

    pub(super) fn crossed(
        &mut self,
        def: DefId,
        args: &[ast::Expr],
        span: Span,
    ) -> Result<Option<crate::FuncId>, Unlowered> {
        let (at, name) = match self.resolutions.def(def).kind {
            deed_resolve::DefKind::Import => {
                let name = self.resolutions.def(def).name.clone();
                let Some(path) = self.resolutions.import_module(def) else {
                    return Ok(None);
                };
                let path = path.to_string();
                let Some(at) = self.units.iter().position(|unit| unit.path == path) else {
                    return Err(unlowered(
                        &format!(
                            "a call to `{name}`, whose module `{path}` was not compiled alongside"
                        ),
                        span,
                    ));
                };
                (at, name)
            }
            // A call to something the module being read declares itself.
            // When that is not the module being compiled, its functions have
            // no index of their own and are lowered as they are reached, the
            // same way an imported one is. Nothing here is on the path of a
            // program that imports nothing.
            deed_resolve::DefKind::Function if self.at != 0 => {
                (self.at, self.resolutions.def(def).name.clone())
            }
            _ => return Ok(None),
        };
        let path = self.units[at].path.clone();
        let Some(declaration) = self.units[at].declarations.get(&name).copied() else {
            return Ok(None);
        };

        // What the type parameters stand for is read here, in the caller's
        // tables, because the arguments are the caller's.
        let generics = declaration.sig.generics.clone();
        let bindings = self.type_arguments(declaration, &generics, args, span)?;
        if bindings.len() != generics.len() {
            return Err(unlowered(
                &format!("a call to `{name}` whose type arguments this cannot work out"),
                span,
            ));
        }

        let spelled: Vec<String> = generics
            .iter()
            .map(|generic| match bindings.get(generic.name.as_str()) {
                Some(ty) => format!("{ty:?}"),
                None => "?".to_string(),
            })
            .collect();
        let copy = format!("{path}/{name}<{}>", spelled.join(", "));
        if let Some(found) = self.instantiated.get(&copy) {
            return Ok(Some(*found));
        }

        let was = self.enter(at);
        let lowered = self.copy_of(declaration, copy, bindings);
        self.leave(was);
        lowered.map(Some)
    }

    pub(super) fn layout(&self, id: crate::LayoutId) -> &crate::Layout {
        &self.shapes[id.0]
    }

    /// The checks a function's contract asks for on the way in.
    ///
    /// A `where` clause is answered where the call is written, and the
    /// checker already recorded how much each call site settled. A callee
    /// every caller proved cannot be reached with something its clause
    /// refuses, so it needs no check at all. One with a caller the checker
    /// could not follow keeps it.
    ///
    /// This is the one place a tier is worth something at runtime rather
    /// than in a report, and it is worth saying plainly: a precondition
    /// every caller proved costs no instructions.
    ///
    /// Per callee rather than per call site, which checks more than strictly
    /// needed and never less. Doing it per call site means translating the
    /// clause into the caller's names, which is a real piece of work the
    /// checker already does once and is not worth doing twice for what it
    /// would save.
    ///
    /// The interpreter checks every one of them, proven or not, because it
    /// has no compile step to spend the proof in. That difference cannot
    /// change an answer: a clause the checker proved is one no run can
    /// break, so the check that is skipped is one that would have passed.
    pub(super) fn contract(&mut self, declaration: &ast::FnDecl) -> Result<Vec<Stmt>, Unlowered> {
        let name = declaration.sig.name.name.as_str();
        // Only for a callee in the module being compiled. A call that came
        // from another module was answered for in the caller's table, which
        // the callee's own module never saw, so "every caller proved it" over
        // there is a statement about the wrong set of callers. A function
        // whose name is also used as a value can be called without a recorded
        // call site, so its precondition has to stay as well.
        let handed_over = self
            .resolutions
            .resolution(declaration.sig.name.span)
            .is_some_and(|def| self.units[self.at].value_used.contains(&def));
        if self.at == 0 && !handed_over && self.every_caller_proved(name) {
            return Ok(Vec::new());
        }

        let mut checks = Vec::new();
        for clause in &declaration.contract.requires {
            let condition = self.expr(clause)?;
            checks.push(Stmt::Discard(Expr::If {
                condition: Box::new(condition),
                then: Box::new(Block::of(Expr::Unit)),
                otherwise: Box::new(Block {
                    stmts: vec![Stmt::Fail {
                        code: crate::codes::PRECONDITION_FAILED.to_string(),
                        message: format!("this call does not satisfy what `{name}` requires"),
                        span: clause.span(),
                    }],
                    value: Expr::Unit,
                }),
                ty: Box::new(Ty::Unit),
            }));
        }
        Ok(checks)
    }

    /// Prepares every `ensures` clause this function can check.
    ///
    /// The clauses are lowered once here, with a slot for the return value
    /// and, for a `Result`, one for each outcome's payload. Each return path
    /// then stores into those slots and runs the checks before returning.
    /// Clauses naming `unchanged` or using `?` are left alone rather than
    /// turned into a postcondition the backend cannot express; everything
    /// else, including `old(...)`, is lowered to an ordinary expression.
    pub(super) fn prepare_postconditions(
        &mut self,
        declaration: &ast::FnDecl,
    ) -> Result<Option<Postconditions>, Unlowered> {
        let outer_old = std::mem::take(&mut self.old_values);
        let result = self.prepare_postconditions_inner(declaration);
        self.old_values = outer_old;
        result
    }

    pub(super) fn prepare_postconditions_inner(
        &mut self,
        declaration: &ast::FnDecl,
    ) -> Result<Option<Postconditions>, Unlowered> {
        let ret = self.function.ret.clone();
        let result_shape = match &ret {
            Ty::Aggregate(id) if self.layout(*id).name.starts_with("Result<") => Some(*id),
            _ => None,
        };
        let applicable: Vec<&ast::Ensures> = declaration
            .contract
            .ensures
            .iter()
            .filter(|obligation| {
                !postcondition_unsupported(&obligation.condition)
                    && (result_shape.is_some() || obligation.outcome == ast::Outcome::Ok)
            })
            .collect();
        if applicable.is_empty() {
            return Ok(None);
        }

        let mut old_nodes: Vec<(Span, &ast::Expr)> = Vec::new();
        for obligation in &applicable {
            collect_old_nodes(&obligation.condition, &mut old_nodes);
        }
        for (span, _) in &old_nodes {
            let ty = self.ty_at(*span)?;
            let local = self.function.add_local(ty);
            self.old_values.insert(*span, local);
        }
        let mut entry = Vec::new();
        for (span, inner) in &old_nodes {
            let local = self.old_values[span];
            let value = self.expr(inner)?;
            entry.push(Stmt::Assign { local, value });
        }

        let result = self.function.add_local(ret);
        let mut clauses = Vec::new();
        for obligation in applicable {
            let guard_variant = match result_shape {
                Some(layout) => {
                    let (ok, err) = self.outcomes(layout, obligation.span)?;
                    let variant = match obligation.outcome {
                        ast::Outcome::Ok => ok,
                        ast::Outcome::Err => err,
                    };
                    Some((layout, variant))
                }
                None => None,
            };
            let def = deed_resolve::result_def(&obligation.condition, self.resolutions);
            let mut binding = None;
            let mut previous = None;
            let mut inserted = None;
            if let Some(def) = def {
                let local = if let Some((layout, variant)) = guard_variant {
                    let payload = self.layout(layout).variants[variant].fields[0].ty.clone();
                    let local = self.function.add_local(payload);
                    binding = Some((local, layout, variant));
                    local
                } else {
                    result
                };
                previous = self.slots.insert(def, local);
                inserted = Some(def);
            }
            let condition = self.expr(&obligation.condition);
            if let Some(def) = inserted {
                match previous {
                    Some(old) => {
                        self.slots.insert(def, old);
                    }
                    None => {
                        self.slots.remove(&def);
                    }
                }
            }
            clauses.push(PostconditionClause {
                condition: condition?,
                binding,
                guard_variant,
                span: obligation.span,
            });
        }
        if clauses.is_empty() {
            return Ok(None);
        }
        Ok(Some(Postconditions {
            result,
            clauses,
            entry,
            name: declaration.sig.name.name.clone(),
        }))
    }

    /// The statements for one `return`, including any postcondition checks.
    pub(super) fn return_stmts(&self, value: Expr) -> Vec<Stmt> {
        let Some(post) = &self.postconditions else {
            return vec![Stmt::Return { value }];
        };
        let mut stmts = Vec::new();
        let value =
            append_postcondition_checks(post.result, &post.clauses, &post.name, value, &mut stmts);
        stmts.push(Stmt::Return { value });
        stmts
    }

    /// Whether every call to this function settled its preconditions.
    ///
    /// A function nothing calls answers yes, which is right: a clause that
    /// no call can break is a clause with nothing to check.
    ///
    /// A function an `assert refuses` aims at answers no however its calls
    /// settled. That call is written to break the clause and the checker
    /// records no tier for it, so without this the one caller that needs the
    /// check is the one caller nothing knew about.
    pub(super) fn every_caller_proved(&self, callee: &str) -> bool {
        if self.types.is_refuted(callee) {
            return false;
        }
        self.types
            .preconditions()
            .iter()
            .filter(|precondition| precondition.callee == callee)
            .all(|precondition| precondition.tier == Tier::Proven)
    }

    /// The MIR type of whatever the checker recorded at this span.
    ///
    /// A refinement is a claim about a value that the checker either proved
    /// or turned into a runtime check, so what is left to compile is the
    /// base type. A named type is a layout this pass already built, found by
    /// the name its definition carries.
    /// What an argument is, for working out a type parameter from it.
    ///
    /// A name that is already in a slot answers for itself when the checker
    /// could not. An accumulator is the case: `with seen = None` on an
    /// `Option<String>` is only settled by the body, and the name is read
    /// before that in the `while` above it.
    pub(super) fn ty_of_argument(&mut self, arg: &ast::Expr) -> Result<Ty, Unlowered> {
        match self.ty_at(arg.span()) {
            Ok(ty) => Ok(ty),
            Err(why) => {
                if let ast::Expr::Ident(ident) = arg
                    && let Some(def) = self.resolutions.resolution(ident.span)
                    && let Some(local) = self.slots.get(&def).copied()
                {
                    return Ok(self.function.local_ty(local).clone());
                }
                Err(why)
            }
        }
    }

    pub(super) fn ty_at(&mut self, span: Span) -> Result<Ty, Unlowered> {
        let ty = self
            .types
            .type_of(span)
            .ok_or_else(|| unlowered("a value the checker recorded no type for", span))?
            .clone();
        self.convert(&ty, span)
    }

    pub(super) fn convert(&mut self, ty: &CheckedTy, span: Span) -> Result<Ty, Unlowered> {
        Ok(match ty {
            // A type parameter, standing for whatever this copy of the
            // function was lowered for. The checker carries it by position
            // and by name; the name is what a call bound.
            CheckedTy::Param { name, .. } => match self.bindings.get(name.as_ref()) {
                Some(bound) => bound.clone(),
                None => return Err(unlowered(&format!("the type `{name}`"), span)),
            },
            // An empty list's element type is never known and never read,
            // because there is no element to read it off. It stands in as a
            // number rather than as `()`: a `()` has no representation at
            // all, so a walk over one counts elements that take no room, and
            // `filter([], ...)` came out as a function whose body disagreed
            // with itself about how much of the stack it had.
            CheckedTy::List(element) if matches!(**element, CheckedTy::Unknown) => {
                Ty::List(Box::new(Ty::Int))
            }
            CheckedTy::List(element) => Ty::List(Box::new(self.convert(element, span)?)),
            // A choice with two variants that nobody wrote down. See
            // [`result_layout`].
            //
            // One half may be unsettled, because `ok(4)` says what the
            // value is and nothing about what the error would have been.
            // The other half is in the signature, which in this language is
            // always complete, so that is where it comes from. Guessing
            // instead would be a program building one shape and reading
            // another, which is what a typed IR exists to rule out.
            CheckedTy::Result(ok, err) => {
                let settled = |half: &CheckedTy| !matches!(half, CheckedTy::Unknown);
                if settled(ok) && settled(err) {
                    let ok = self.convert(ok, span)?;
                    let err = self.convert(err, span)?;
                    Ty::Aggregate(result_layout(&mut self.shapes, ok, err))
                } else {
                    // One half is written and the other is not, which is what
                    // `ok(4)` is: what a success holds says nothing about
                    // what the error would have held. The function this is
                    // inside says the shape when it hands one back, and what
                    // this is being compared against says it otherwise. When
                    // neither does, the half nobody settled stands in as a
                    // number, the same as a type argument nothing says.
                    let context = [self.function.ret.clone(), self.expected.clone().unwrap_or(Ty::Unit)]
                        .into_iter()
                        .find(|ty| {
                            matches!(ty, Ty::Aggregate(id) if self.layout(*id).name.starts_with("Result<"))
                        });
                    match context {
                        Some(ty) => ty,
                        None => {
                            let ok = self.type_argument(ok, span)?;
                            let err = self.type_argument(err, span)?;
                            Ty::Aggregate(result_layout(&mut self.shapes, ok, err))
                        }
                    }
                }
            }
            CheckedTy::Named { def, args } if args.is_empty() => {
                let name = &self.resolutions.def(*def).name;
                match self.layouts.get(name.as_str()) {
                    Some(id) => Ty::Aggregate(*id),
                    // An alias is a name for something else, and a
                    // refinement is a claim about a value rather than a shape
                    // it has. Both come out as what they are written over.
                    None => match self.alias_types.get(name.as_str()) {
                        Some(ty) => ty.clone(),
                        None => return Err(unlowered(&format!("the type `{name}`"), span)),
                    },
                }
            }
            CheckedTy::Named { def, args } => {
                let name = &self.resolutions.def(*def).name;
                let actuals = args
                    .iter()
                    .map(|arg| self.type_argument(arg, span))
                    .collect::<Result<Vec<_>, _>>()?;
                Ty::Aggregate(instantiate_nominal(
                    name.as_str(),
                    &actuals,
                    span,
                    self.layouts,
                    self.aliases,
                    self.nominals,
                    &mut self.shapes,
                )?)
            }
            // A type that came from another module. The checker carries it
            // by module and name rather than by definition, for the reason a
            // `DefId` cannot cross: it is an index into one module's table.
            // The name is enough here, because the borrowing pass put what
            // the module that declared it built under that name.
            CheckedTy::External { module, name, args } if &**module != "<prelude>" => {
                let name = name.to_string();
                if args.is_empty() {
                    match self.layouts.get(name.as_str()) {
                        Some(id) => Ty::Aggregate(*id),
                        None => match self.alias_types.get(name.as_str()) {
                            Some(ty) => ty.clone(),
                            None => return Err(unlowered(&format!("the type `{name}`"), span)),
                        },
                    }
                } else {
                    let actuals = args
                        .iter()
                        .map(|arg| self.type_argument(arg, span))
                        .collect::<Result<Vec<_>, _>>()?;
                    Ty::Aggregate(instantiate_nominal(
                        name.as_str(),
                        &actuals,
                        span,
                        self.layouts,
                        self.aliases,
                        self.nominals,
                        &mut self.shapes,
                    )?)
                }
            }
            other => lower_ty(other, span)?,
        })
    }

    /// One type argument of a generic type, where not knowing it is allowed.
    ///
    /// `Empty` is a `Map<K, V>` and nothing at that name says what either
    /// stands for, because the value holds none of either. The layout still
    /// needs one, so it stands in as a number, which is what an empty list's
    /// element type already does and for the same reason: there is no element
    /// to read it off.
    pub(super) fn type_argument(&mut self, ty: &CheckedTy, span: Span) -> Result<Ty, Unlowered> {
        match ty {
            CheckedTy::Unknown => Ok(Ty::Int),
            other => self.convert(other, span),
        }
    }

    /// Which `Result` layout an `ok` or an `err` is building.
    pub(super) fn result_at(&mut self, span: Span) -> Result<crate::LayoutId, Unlowered> {
        match self.ty_at(span)? {
            Ty::Aggregate(id) if self.layout(id).name.starts_with("Result<") => Ok(id),
            _ => Err(unlowered("`ok` or `err` on something else", span)),
        }
    }
}

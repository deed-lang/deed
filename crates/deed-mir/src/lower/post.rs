use super::*;

/// Clauses the compiled backend cannot lower as a runtime check.
///
/// `unchanged` compares handler state snapshots, and `?` would lower into an
/// early return inside the check itself. Skipping the clause keeps a module
/// whose postcondition uses either compiling, which is what it did before any
/// `ensures` clause was lowered at all.
pub(super) fn postcondition_unsupported(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::Unchanged { .. } | ast::Expr::Try { .. } => true,
        _ => {
            let mut children = Vec::new();
            ast::children(expr, &mut children);
            children.into_iter().any(postcondition_unsupported)
        }
    }
}

/// Every `old(...)` in a condition, in the order found.
pub(super) fn collect_old_nodes<'e>(expr: &'e ast::Expr, out: &mut Vec<(Span, &'e ast::Expr)>) {
    if let ast::Expr::Old { expr: inner, span } = expr
        && !out.iter().any(|(seen, _)| *seen == *span)
    {
        out.push((*span, inner));
    }
    let mut children = Vec::new();
    ast::children(expr, &mut children);
    for child in children {
        collect_old_nodes(child, out);
    }
}

/// Stores the return value and runs every applicable postcondition check.
///
/// The value is assigned to one slot first, and each `Result` clause runs
/// inside a guard on that value's discriminant, so an `err` clause never
/// reads an `ok` payload (or the other way round) and its `result` binder is
/// filled only on the outcome it applies to.
pub(super) fn append_postcondition_checks(
    result: Local,
    clauses: &[PostconditionClause],
    name: &str,
    value: Expr,
    stmts: &mut Vec<Stmt>,
) -> Expr {
    stmts.push(Stmt::Assign {
        local: result,
        value,
    });
    for clause in clauses {
        let fail = Stmt::Fail {
            code: crate::codes::POSTCONDITION_FAILED.to_string(),
            message: format!("`{name}` did not keep this promise"),
            span: clause.span,
        };
        let check = Stmt::Discard(Expr::If {
            condition: Box::new(clause.condition.clone()),
            then: Box::new(Block::of(Expr::Unit)),
            otherwise: Box::new(Block {
                stmts: vec![fail],
                value: Expr::Unit,
            }),
            ty: Box::new(Ty::Unit),
        });
        if let Some((layout, variant)) = clause.guard_variant {
            let guard = Expr::Binary {
                op: BinaryOp::Eq,
                left: Box::new(Expr::Discriminant {
                    value: Box::new(Expr::Local(result)),
                    layout,
                }),
                right: Box::new(Expr::Int(variant as i64)),
                span: clause.span,
            };
            let mut body = Vec::new();
            if let Some((local, layout, variant)) = clause.binding {
                body.push(Stmt::Assign {
                    local,
                    value: Expr::Field {
                        value: Box::new(Expr::Local(result)),
                        layout,
                        variant,
                        field: 0,
                    },
                });
            }
            body.push(check);
            stmts.push(Stmt::Discard(Expr::If {
                condition: Box::new(guard),
                then: Box::new(Block {
                    stmts: body,
                    value: Expr::Unit,
                }),
                otherwise: Box::new(Block::of(Expr::Unit)),
                ty: Box::new(Ty::Unit),
            }));
        } else {
            stmts.push(check);
        }
    }
    Expr::Local(result)
}

/// Wraps a function's tail value in its postcondition checks and prefixes
/// the captured `old(...)` values that have to run before the body.
pub(super) fn finish_postcondition_body(mut body: Block, post: Option<Postconditions>) -> Block {
    let Some(Postconditions {
        result,
        clauses,
        entry,
        name,
    }) = post
    else {
        return body;
    };
    let tail = body.value;
    let mut tail_stmts = Vec::new();
    let value = append_postcondition_checks(result, &clauses, &name, tail, &mut tail_stmts);
    body.stmts.extend(tail_stmts);
    body.value = value;
    if !entry.is_empty() {
        let mut stmts = entry;
        stmts.extend(body.stmts);
        body.stmts = stmts;
    }
    body
}

/// Which variants an arm names, and where each name it binds reads from.
///
/// A binding is a path rather than one field, because a pattern may reach
/// through a value into what it holds: `err(OverLimit { limit })` names a
/// field of the record inside the failure.
pub(super) type Arm<'p> = (
    Vec<usize>,
    Vec<(Vec<(crate::LayoutId, usize, usize)>, &'p ast::Ident)>,
);

/// Matches a written parameter type against what an argument actually is,
/// recording what each type parameter must stand for.
///
/// Walks both in step and stops where they stop agreeing. There is no
/// unification here and none is needed: the checker already accepted the
/// call, so the shapes line up and this is reading an answer rather than
/// searching for one.
pub(super) fn bind(
    written: &ast::Type,
    actual: &Ty,
    generics: &[ast::Ident],
    out: &mut HashMap<String, Ty>,
) {
    match written {
        ast::Type::Named { name, args, .. } => {
            if args.is_empty()
                && generics.iter().any(|one| one.name == name.name)
                && !out.contains_key(name.name.as_str())
            {
                out.insert(name.name.to_string(), actual.clone());
                return;
            }
            if name.name.as_str() == "List"
                && args.len() == 1
                && let Ty::List(element) = actual
            {
                bind(&args[0], element, generics, out);
            }
        }
        // A row variable is not a type and carries nothing to bind; the
        // effect checker already answered what it stands for.
        ast::Type::Fn { .. } | ast::Type::Unit(_) | ast::Type::Error(_) => {}
    }
}

/// Every name a written type mentions, including inside its arguments.
pub(super) fn names_in_type(ty: &ast::Type, out: &mut Vec<String>) {
    if let ast::Type::Named { name, args, .. } = ty {
        out.push(name.name.to_string());
        for arg in args {
            names_in_type(arg, out);
        }
    }
}

/// Every name an expression mentions, by where it was written.
///
/// Used to work out what a closure captures. Over-approximating is safe here
/// and under-approximating is not, so this walks everything rather than
/// trying to know which positions can bind.
pub(super) fn names_in(expr: &ast::Expr, out: &mut Vec<Span>) {
    match expr {
        ast::Expr::Ident(ident) => out.push(ident.span),
        ast::Expr::Field { receiver, .. } => names_in(receiver, out),
        ast::Expr::Call { callee, args, .. } => {
            names_in(callee, out);
            for arg in args {
                names_in(arg, out);
            }
        }
        ast::Expr::List { elements, .. } => {
            for element in elements {
                names_in(element, out);
            }
        }
        ast::Expr::StructLit { fields, .. } => {
            for field in fields {
                out.push(field.name.span);
                if let Some(value) = &field.value {
                    names_in(value, out);
                }
            }
        }
        ast::Expr::Unary { operand, .. } => names_in(operand, out),
        ast::Expr::Binary { lhs, rhs, .. } => {
            names_in(lhs, out);
            names_in(rhs, out);
        }
        ast::Expr::Try { operand, .. } => names_in(operand, out),
        ast::Expr::If {
            condition,
            then_branch,
            else_branch,
            ..
        } => {
            names_in(condition, out);
            names_in_block(then_branch, out);
            if let Some(other) = else_branch {
                names_in(other, out);
            }
        }
        ast::Expr::Match {
            scrutinee, arms, ..
        } => {
            names_in(scrutinee, out);
            for arm in arms {
                names_in(&arm.body, out);
            }
        }
        ast::Expr::For {
            iterable,
            accumulator,
            keep,
            body,
            ..
        } => {
            names_in(iterable, out);
            if let Some(one) = accumulator {
                names_in(&one.init, out);
            }
            if let Some(more) = keep {
                names_in(more, out);
            }
            names_in_block(body, out);
        }
        ast::Expr::Block(block) => names_in_block(block, out),
        ast::Expr::Closure { body, .. } => names_in(body, out),
        ast::Expr::With { handlers, body, .. } => {
            for handler in handlers {
                names_in(handler, out);
            }
            names_in_block(body, out);
        }
        _ => {}
    }
}

pub(super) fn names_in_block(block: &ast::Block, out: &mut Vec<Span>) {
    for stmt in &block.stmts {
        match stmt {
            ast::Stmt::Let { init, .. } => names_in(init, out),
            ast::Stmt::Expr(expr) => names_in(expr, out),
            ast::Stmt::Assert { condition, .. } => names_in(condition, out),
            ast::Stmt::Assign { value, .. } => names_in(value, out),
            ast::Stmt::Return { value, .. } => {
                if let Some(value) = value {
                    names_in(value, out);
                }
            }
            ast::Stmt::Refuses { .. } => {}
            ast::Stmt::Abandon { .. } => {}
        }
    }
    if let Some(tail) = &block.tail {
        names_in(tail, out);
    }
}

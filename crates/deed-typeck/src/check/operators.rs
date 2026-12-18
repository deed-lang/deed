use super::*;

impl<'a> Checker<'a> {
    pub(super) fn binary_ty(
        &mut self,
        op: BinaryOp,
        left: &Ty,
        right: &Ty,
        lhs: &Expr,
        rhs: &Expr,
        span: Span,
    ) -> Ty {
        use BinaryOp::*;

        // If either side is unknown, the operator cannot say anything useful
        // and complaining about the other side would be guessing.
        let unknown = left.absorbs() || right.absorbs();

        match op {
            // `+` means two things, and so do the comparisons below. None of
            // them is ambiguous, for the same reason: a `String` is not an
            // `Int` and there is no conversion between them, so no expression
            // is unsure which meaning it wanted. What `+` has that they do not
            // is a result that changes shape with the meaning. Joining is
            // common enough that spelling it any other way would be a tax on
            // the most ordinary thing a program does, which is the argument
            // for this arm and not for theirs.
            Add if !unknown && (left == &Ty::Str || right == &Ty::Str) => {
                self.assign(
                    right,
                    &Ty::Str,
                    Some(rhs),
                    rhs.span(),
                    Some((None, lhs.span(), "joined with this".to_string())),
                );
                self.assign(
                    left,
                    &Ty::Str,
                    Some(lhs),
                    lhs.span(),
                    Some((None, rhs.span(), "joined with this".to_string())),
                );
                Ty::Str
            }
            Add | Sub | Mul | Div | Rem => {
                if unknown {
                    return Ty::Unknown;
                }
                if let Some((ty, target)) = self.bound_operator(op, left, right) {
                    self.types.record_operator(span, target);
                    return ty;
                }
                self.assign(left, &Ty::Int, Some(lhs), lhs.span(), None);
                self.assign(right, &Ty::Int, Some(rhs), rhs.span(), None);
                Ty::Int
            }
            Lt | Le | Gt | Ge => {
                if !unknown {
                    // Both sides have to agree, and then the thing they agree
                    // on has to be something with an order. Without the second
                    // half, comparing two records passed here and failed at
                    // runtime, which put the blame on the interpreter for
                    // something the type checker let through.
                    let before = self.diagnostics.len();
                    self.assign(
                        right,
                        left,
                        Some(rhs),
                        rhs.span(),
                        Some((None, lhs.span(), "compared with this".to_string())),
                    );
                    // Only when the sides agreed. Telling someone their two
                    // types do not match and then that the type they do not
                    // have has no ordering is two diagnostics for one mistake.
                    if self.diagnostics.len() == before {
                        // All four ask the one binding. An order is one thing,
                        // so `a > b` is `b < a` rather than a second thing a
                        // module could get to disagree with the first.
                        if let Some((_, target)) = self.bound_operator(Lt, left, right) {
                            self.types.record_operator(span, target);
                        } else {
                            self.require_order(left, span, op);
                        }
                    }
                }
                Ty::Bool
            }
            Eq | Ne => {
                if !unknown {
                    self.assign(
                        right,
                        left,
                        Some(rhs),
                        rhs.span(),
                        Some((None, lhs.span(), "compared with this".to_string())),
                    );
                }
                Ty::Bool
            }
            And | Or => {
                if !unknown {
                    self.assign(left, &Ty::Bool, Some(lhs), lhs.span(), None);
                    self.assign(right, &Ty::Bool, Some(rhs), rhs.span(), None);
                }
                Ty::Bool
            }
        }
    }

    /// Which function an operator between these two means, and what it answers
    /// with.
    ///
    /// Both sides have to be the same declared type, which is the whole
    /// lookup: there is nothing to infer and nothing to pick between. A
    /// refinement widens to its base first, so `Positive + Positive` finds
    /// what `Int` would have found and a refined library type finds its own.
    pub(super) fn bound_operator(
        &mut self,
        op: BinaryOp,
        left: &Ty,
        right: &Ty,
    ) -> Option<(Ty, (String, String))> {
        if self.operators.is_empty() {
            return None;
        }
        let left = self.widen(left);
        let right = self.widen(right);
        if left != right {
            return None;
        }
        // Nothing asks whether the type has arguments. A binding for one
        // could not have been collected: a function over `Pair<A, B>` is
        // generic and refused, and so is one over a type this module imported.
        // Asking again here would be a condition no program can make false.
        let key = match &left {
            Ty::Named { def, .. } => (
                op,
                self.here.clone(),
                self.resolutions.def(*def).name.clone(),
            ),
            Ty::External { module, name, .. } => (op, module.to_string(), name.to_string()),
            _ => return None,
        };
        let target = self.operators.get(&key)?.clone();
        let answer = if op == BinaryOp::Lt {
            Ty::Bool
        } else {
            left.clone()
        };
        Some((answer, target))
    }

    /// Insists that `ty` is something `<` could mean anything about.
    ///
    /// `Int` and `String` and nothing else. There is no trait system, so a
    /// record has no ordering anyone could define, and accepting the comparison
    /// on the grounds that it might mean something one day is how a type
    /// checker ends up not checking.
    ///
    /// `String` is here on purpose rather than by leftover, though it started
    /// as one: this rule replaced one that asked only that both sides agree,
    /// so text was already comparable and narrowing kept it. It stays because
    /// it is the only thing in the language that puts two pieces of text in an
    /// order and never ties two of them that differ. `length` and `to_int`
    /// both rank text and both tie, `ab` with `ba` and `007` with `7`, and
    /// `to_int` refuses everything that does not spell a number; `Io.list`
    /// sorts file names, which is a real order over text, but it wants a `Dir`,
    /// two entries in the row and a written file per comparison, and it ties
    /// whatever the filesystem does not tell apart. A record is refused and a
    /// caller who wants two ranked passes the comparison in, which asks that
    /// caller for nothing it does not already have to have, since the shape of
    /// a record does not say which field decides the order and some of those
    /// fields have no order of their own. Text is reachable as well:
    /// `split(s, "")` hands back the characters. What a comparator written
    /// over those cannot do is rank a character nobody typed into it, because
    /// there is no code point and `to_int` only speaks about text that spells
    /// a number, so the characters it turns into numbers are the ten digits
    /// and no letter. Refusing here would not make ordering text impossible,
    /// it would buy a hand-written alphabet per program that sorts names and a
    /// silent tie for everything outside it.
    ///
    /// `design/02-syntax.md` carries the argument and what it rules out, and
    /// the corpus carries the consequence nobody should meet by surprise,
    /// which is that `"10" < "9"`.
    pub(super) fn require_order(&mut self, ty: &Ty, at: Span, op: BinaryOp) {
        if matches!(self.widen(ty), Ty::Int | Ty::Str | Ty::Never) {
            return;
        }

        let described = self.types.describe(ty);
        let operator = op.as_str();
        self.emit(
            Diagnostic::error(
                codes::NOT_ORDERED,
                self.file,
                at,
                format!("`{operator}` needs an order, and there is none on {described}"),
            )
            .with_primary_label(format!("cannot be compared with `{operator}`"))
            .with_note(
                "`Int` and `String` are ordered; everything else can be compared with `==` but not ranked",
            ),
        );
    }
}

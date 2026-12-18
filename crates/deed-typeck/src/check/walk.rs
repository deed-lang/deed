use super::*;

impl<'a> Checker<'a> {
    /// `for n in numbers with sum = 0 { ... }`
    ///
    /// A fold, checked as one. The element type comes out of the list, the
    /// accumulator's type comes from what it starts as, and the body has to
    /// produce that same type because its value is what the next turn starts
    /// with. Leaving `with` off means an accumulator of `()`, so the body has
    /// to produce `()` and the loop is there for its effects.
    ///
    /// Nothing here is assigned. `sum` is a fresh binding on every turn, which
    /// is what lets the language have iteration without having a second
    /// mutable thing in it.
    ///
    /// `while so_far` stops the walk early. It is read before each turn with
    /// the accumulator in scope, so it needs one: a condition that can only
    /// read things the walk never changes either stops it before it starts or
    /// never stops it at all, and neither is a thing anybody meant to write.
    pub(super) fn check_for(&mut self, walk: Walk<'a>) -> Ty {
        self.check_for_against(walk, None)
    }

    /// The same, with what the whole walk has to produce when something above
    /// it said.
    ///
    /// The accumulator is the walk's value, so a walk in tail position of a
    /// function returning `Option<String>` starts with an accumulator of that
    /// type. Without it `with seen = None` is a variant of a generic choice
    /// with nothing saying what it holds, and every read of `seen` before the
    /// body settles it is a value the compiler knows nothing about.
    pub(super) fn check_for_against(&mut self, walk: Walk<'a>, wanted: Option<Ty>) -> Ty {
        let Walk {
            binder,
            index,
            iterable,
            accumulator,
            keep,
            body,
            span,
        } = walk;
        let iterable_ty = self.infer(iterable);
        let element = match self.widen(&iterable_ty) {
            Ty::List(element) => *element,
            other if other.absorbs() => Ty::Unknown,
            other => {
                let described = self.types.describe(&other);
                self.emit(
                    Diagnostic::error(
                        codes::NOT_A_LIST,
                        self.file,
                        iterable.span(),
                        format!("`for` walks a list, and this is {described}"),
                    )
                    .with_primary_label("not a list")
                    .with_note(
                        "there is one thing to walk in this language, and a `for` over \
                         anything else would need a way to say what walking means",
                    ),
                );
                Ty::Unknown
            }
        };

        if let Some(def) = self.def_of(binder) {
            self.def_types.insert(def, element);
        }

        // Where in the list the element was. Not negative, and below however
        // long the list is, which is the fact that makes it worth binding
        // rather than counting by hand: a walk that indexes something with it
        // can say so.
        if let Some(index) = index
            && let Some(def) = self.def_of(index)
        {
            self.def_types.insert(def, Ty::Int);
            self.facts.set(def, Range::between(0, i64::MAX));
            if let Some(walked) = self.term_of(iterable)
                && let facts::Term::Name(walked) = walked
            {
                self.facts.narrow_difference(
                    facts::Term::Name(def),
                    facts::Term::Length(walked),
                    Range::between(i64::MIN, -1),
                );
            }
        }

        // What the accumulator starts as is worked out before the loop, so it
        // is checked with the loop's own names still out of scope.
        let carried = match accumulator {
            Some(accumulator) => {
                let ty = match &wanted {
                    // What the walk has to produce is what the accumulator
                    // is, so an initialiser that says less than the context
                    // does is filled in from the context. `settled` rather
                    // than the context outright, and one level at a time, for
                    // the same reason it is used on what the body produced:
                    // where the initialiser knew, it wins.
                    Some(wanted) => {
                        let got = self.check_against(
                            &accumulator.init,
                            wanted,
                            Some((
                                None,
                                accumulator.span,
                                "what this walk has to produce".to_string(),
                            )),
                        );
                        let ty = settled(&got, wanted);
                        self.types.record_expr(accumulator.init.span(), ty.clone());
                        ty
                    }
                    None => self.infer(&accumulator.init),
                };
                if let Some(def) = self.def_of(&accumulator.name) {
                    self.def_types.insert(def, ty.clone());
                }
                ty
            }
            None => Ty::Unit,
        };

        // The body may run no times at all, so what is known afterwards is
        // what was known before it or what is known after it, and nothing
        // stronger. Same reasoning as an `if` with no `else`.
        let outer = self.facts.clone();

        if let Some(keep) = keep {
            if accumulator.is_none() {
                self.emit(
                    Diagnostic::error(
                        codes::WHILE_WITHOUT_ACCUMULATOR,
                        self.file,
                        keep.span(),
                        "a `while` on a `for` needs a `with`",
                    )
                    .with_primary_label("nothing here changes between turns")
                    .with_secondary(span, "this walk has no accumulator")
                    .with_note(
                        "the condition is about what the walk has worked out so far, and one \
                         that can only read what the walk never changes either stops it before \
                         it starts or never stops it at all",
                    ),
                );
            }
            let ty = self.infer(keep);
            self.assign(&ty, &Ty::Bool, Some(keep), keep.span(), None);
            // Read before each turn, so the body knows it held. What is known
            // after the loop does not, because the walk also ends by running
            // out of list.
            self.facts = self.narrowed_by(keep, true);
        }

        let because = match accumulator {
            Some(accumulator) => Some((
                None,
                accumulator.span,
                "the accumulator this has to produce again".to_string(),
            )),
            None => Some((
                None,
                span,
                "a `for` with no `with` produces `()` on every turn".to_string(),
            )),
        };
        self.walking.push(binder.name.to_string());
        let produced = self.check_block_against(body, &carried, because);
        self.walking.pop();
        self.facts = outer.join(&self.facts.clone());

        // What the accumulator ends up holding, rather than what it started
        // as. `[]` is a list of unknown until the body says what goes into it,
        // and reporting the initialiser's type handed a list of unknown to
        // whatever walked what the loop built. An unknown element agrees with
        // everything, so nothing done with those elements was checked.
        //
        // Only where the initialiser did not know. The loop may run no times
        // at all, so the answer has to accept what it started as, and where
        // that is a real type it wins: an accumulator that started as an `Int`
        // is an `Int` even if every turn happens to produce a `Positive`.
        settled(&carried, &produced)
    }
}

use super::*;

/// The patterns an arm actually tests against.
///
/// One, unless the arm names alternatives, in which case it is each of them.
/// Every exhaustiveness walk wants this and none of them wants to know the
/// difference: an arm reading `Plus | Times` covers both, exactly as two arms
/// would have, which is the point of the feature and the reason the rule about
/// catch-alls did not have to change to allow it.
pub(super) fn alternatives_of(pattern: &Pattern) -> &[Pattern] {
    match pattern {
        Pattern::OneOf { alternatives, .. } => alternatives,
        other => std::slice::from_ref(other),
    }
}

/// A builtin capability type.
///
/// Named under the prelude rather than under whichever module mentioned it,/// because there is exactly one `Console` and every module has to agree about
/// that. Naming it after the module would make the same capability compare
/// unequal to itself across a file boundary, which a test caught.
pub(super) fn capability(name: &str) -> Ty {
    Ty::External {
        module: Rc::from(PRELUDE_MODULE),
        name: Rc::from(name),
        args: Vec::new(),
    }
}

/// The signature of every `Io` operation.
///
/// Public because it is the only place the compiler writes down which
/// operations hand a capability back, and that is the claim the capability
/// argument rests on: authority narrows on the way down and there is no
/// operation that widens it. Three operations hand a capability back. Two
/// return a `Dir`, both of them rooted inside the one they were given; one
/// returns a `Net` reaching a subset of the hosts the one it was given
/// reached. Each has a test that climbing out of what came back is refused. A
/// fourth would need the same, and a declaration nothing outside this file can
/// read is a declaration nobody checks that against.
pub fn io_signatures() -> Vec<(&'static str, Vec<Ty>, Ty)> {
    // Every `Io` operation takes the capability it acts on as its first
    // argument. The row says what kind of thing is happening, the argument
    // says which resource it happens to, and neither is enough alone.
    let console = capability("Console");
    let clock = capability("Clock");
    let dir = capability("Dir");
    let net = capability("Net");

    // `open` hands back a narrower `Dir` and `read` hands back the file's
    // contents. Both can fail, because a path that is not there is not a
    // bug in the caller. So can `save`, for the same reason and for every
    // reason a disk has.
    let io_error = |ok: Ty| Ty::Result(Box::new(ok), Box::new(Ty::Str));

    vec![
        ("write", vec![console.clone(), Ty::Str], Ty::Unit),
        // Reading what somebody typed, on the capability that writes to them.
        // A line at a time, without its terminator, and `err` once there are
        // no more: an empty line is a real answer and has to stay one, so
        // running out cannot be spelled the same way.
        ("line", vec![console], io_error(Ty::Str)),
        ("now", vec![clock.clone()], Ty::Int),
        // The machine's clock, in milliseconds since 1970. A separate
        // entry in the row for the same reason `save` is separate from
        // `read`: holding a `Clock` says nothing about which of these a
        // function may do, and the difference between them is whether the
        // program gives the same answer twice.
        ("epoch", vec![clock], Ty::Int),
        ("open", vec![dir.clone(), Ty::Str], io_error(dir.clone())),
        ("read", vec![dir.clone(), Ty::Str], io_error(Ty::Str)),
        (
            "save",
            vec![dir.clone(), Ty::Str, Ty::Str],
            io_error(Ty::Unit),
        ),
        // Destroying rather than replacing. A separate entry in the row
        // for the same reason `save` is separate from `read`: what a
        // caller is handing over is which of these a function may do, and
        // holding the directory says nothing about that.
        ("remove", vec![dir.clone(), Ty::Str], io_error(Ty::Unit)),
        // Making a place rather than putting something in one. The `Dir`
        // it hands back is rooted inside the one it was given, so this is
        // `open` on a directory that did not exist yet rather than a way
        // to reach anything new.
        ("make", vec![dir.clone(), Ty::Str], io_error(dir)),
        // Enumerating rather than naming, which is why it takes the
        // directory and nothing else: there is no name to give, and
        // finding out what the names are is the whole operation.
        (
            "list",
            vec![capability("Dir")],
            io_error(Ty::List(Box::new(Ty::Str))),
        ),
        // The arguments a program was invoked with, which cannot fail to
        // exist: a program with none was given an empty list.
        (
            "args",
            vec![capability("System")],
            Ty::List(Box::new(Ty::Str)),
        ),
        // One variable of the environment, and `err` for every name the
        // runner was not told to hand over. The arguments were typed on the
        // line that started the program; the environment is whatever the
        // machine was carrying, so it is granted by name rather than read
        // whole.
        (
            "env",
            vec![capability("System"), Ty::Str],
            io_error(Ty::Str),
        ),
        // `open` for the network. What comes back reaches one host out of the
        // ones that went in, so the only direction is narrower, and asking for
        // a host this `Net` did not already reach is refused rather than
        // granted. A narrowing operation that can add a host is not one.
        ("reach", vec![net.clone(), Ty::Str], io_error(net.clone())),
        // Asking a question of the other end, and getting the answer as text.
        // Separate from `send` for the reason `read` is separate from `save`:
        // what a caller hands over is which of these a function may do.
        ("fetch", vec![net.clone(), Ty::Str], io_error(Ty::Str)),
        // Sending something that may change what is on the other end. The
        // answer comes back the same way, because a request that says nothing
        // about what happened is a request whose failure nobody can see.
        ("send", vec![net, Ty::Str, Ty::Str], io_error(Ty::Str)),
    ]
}

/// Whether `ty` is one of the five builtin capabilities.
///
/// The names live here rather than in a list somewhere, because this is the
/// function that builds them and a second copy is a second thing to keep in
/// step.
pub fn is_capability(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::External { module, name, .. }
            if &**module == PRELUDE_MODULE
                && matches!(&**name, "Console" | "Clock" | "Dir" | "Net" | "System")
    )
}

/// `carried` with the parts it did not know filled in from `produced`.
///
/// A `for` used to report what its accumulator started as, and `[]` starts as
/// a list of unknown. So `let kept = for x in xs with out = [] { push(out, x) }`
/// produced a list of unknown, and a walk over `kept` bound an element nothing
/// was known about, which agrees with everything and is checked against
/// nothing. That is the shape this repository has been caught by three times,
/// and the invariant that catches it found this one in the first program of the
/// second phase.
///
/// Where the initialiser knows, it wins, because the loop may run no times at
/// all and the answer has to accept what it started as. An accumulator that
/// started as an `Int` is an `Int` even if every turn happens to hand back a
/// `Positive`. `Never` never wins: a body that always returns says nothing
/// about a loop that took no turns.
pub(super) fn settled(carried: &Ty, produced: &Ty) -> Ty {
    match (carried, produced) {
        (Ty::Unknown, other) if !other.absorbs() => other.clone(),
        (Ty::List(started), Ty::List(ended)) => Ty::List(Box::new(settled(started, ended))),
        (Ty::Result(ok_started, err_started), Ty::Result(ok_ended, err_ended)) => Ty::Result(
            Box::new(settled(ok_started, ok_ended)),
            Box::new(settled(err_started, err_ended)),
        ),
        // A bare variant is its choice with unknown arguments, so a fold whose
        // accumulator starts at `None` and ends at `Some { value: 3 }` is the
        // same question one level in.
        (
            Ty::Named {
                def: started,
                args: started_args,
            },
            Ty::Named {
                def: ended,
                args: ended_args,
            },
        ) if started == ended && started_args.len() == ended_args.len() => Ty::Named {
            def: *started,
            args: settled_all(started_args, ended_args),
        },
        (
            Ty::External {
                module: started_module,
                name: started_name,
                args: started_args,
            },
            Ty::External {
                module: ended_module,
                name: ended_name,
                args: ended_args,
            },
        ) if started_module == ended_module
            && started_name == ended_name
            && started_args.len() == ended_args.len() =>
        {
            Ty::External {
                module: Rc::clone(started_module),
                name: Rc::clone(started_name),
                args: settled_all(started_args, ended_args),
            }
        }
        _ => carried.clone(),
    }
}

pub(super) fn settled_all(started: &[Ty], ended: &[Ty]) -> Vec<Ty> {
    started
        .iter()
        .zip(ended)
        .map(|(started, ended)| settled(started, ended))
        .collect()
}

/// What an `ensures` block promises about the returned value.
///
/// Only the `ok` outcome. A clause about the failure case says nothing about
/// the value a successful call hands back, which is the only thing a call site
/// is holding.
pub(super) fn promised_by(ensures: &[Ensures], sig: &deed_ast::FnSig) -> Guarantee {
    let params: Vec<&str> = sig
        .params
        .iter()
        .map(|param| param.name.name.as_str())
        .collect();

    ensures
        .iter()
        .filter(|clause| clause.outcome == Outcome::Ok)
        .fold(Guarantee::any(), |promise, clause| {
            promise.meet(facts::promised_by(&clause.condition, "result", &params))
        })
}

/// A value the checker knows is possible and the refinement turns down.
///
/// `None` when there is nothing to say: when everything known is admitted, so
/// the proof failed for some other reason, and when nothing is known at all,
/// where any number would be an invention rather than a finding. The witness
/// is taken from the end of the known range that sticks out, so it is the
/// nearest miss rather than an extreme.
pub(super) fn escapes(known: Range, admitted: Range) -> Option<i64> {
    let (
        Range::Bounded { low, high },
        Range::Bounded {
            low: ok,
            high: hi_ok,
        },
    ) = (known, admitted)
    else {
        return None;
    };
    if known.is_any() || admitted.is_any() {
        return None;
    }
    if low < ok {
        return Some(ok.checked_sub(1).unwrap_or(low).max(low));
    }
    if high > hi_ok {
        return Some(hi_ok.checked_add(1).unwrap_or(high).min(high));
    }
    None
}

/// Fields from another module's surface, as the checker's own field type.
///
/// `written` is where they are declared and which file that is. Records,
/// variants and handlers all carry those spans now; callers that still have
/// none pass `None` and the diagnostic points at nothing rather than at the
/// wrong place.
pub(super) fn external_fields(
    fields: &[(String, Ty)],
    written: Option<(&[Span], FileId)>,
) -> Vec<FieldTy> {
    fields
        .iter()
        .enumerate()
        .map(|(index, (name, ty))| {
            let (span, file) = match written {
                Some((spans, file)) => (
                    spans.get(index).copied().unwrap_or_else(|| Span::at(0)),
                    Some(file),
                ),
                None => (Span::at(0), None),
            };
            FieldTy {
                name: name.clone(),
                ty: ty.clone(),
                span,
                file,
            }
        })
        .collect()
}

pub(super) fn list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [only] => format!("`{only}`"),
        [rest @ .., last] => {
            let rest: Vec<String> = rest.iter().map(|item| format!("`{item}`")).collect();
            format!("{} and `{last}`", rest.join(", "))
        }
    }
}

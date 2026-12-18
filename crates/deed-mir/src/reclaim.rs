//! Reuses a list block when a caller can hand it over.
//!
//! [`crate::reuse`] answers, for each parameter, whether the callee is
//! finished with it and whether the result may still reach it. This pass is
//! the second half named by
//! `design/decisions/2026-08-09-what-a-callee-does-with-its-argument.md`:
//! where a caller holds the only reference and the callee pushes onto the
//! parameter, the push can write where the list stands instead of copying the
//! whole spine for one more element.
//!
//! Two things make that safe without changing any layout:
//!
//! - the parameter must occur exactly once in the callee, directly as the
//!   first argument of one `push` (or of a call that does the same in turn),
//!   so nothing in the callee can observe the old list beside that push;
//! - the specialised copy is only called where the argument is known to be
//!   the only reference: a fresh list literal, or the accumulator of a walk
//!   whose start is fresh and whose every mention is the hand-over.
//!
//! Even then, the runtime helper never assumes there is room. It writes in
//! place only when the list's end is still the bump pointer's end, and copies
//! otherwise. That keeps a list block without a capacity field, as
//! `design/decisions/2026-08-04-a-walk-that-only-pushes.md` requires, and
//! makes the shape measured in `crates/deed-driver/tests/allocation.rs` take
//! one block for the whole walk.

use std::collections::HashMap;

use crate::reuse::{Summaries, summarise};
use crate::runtime;
use crate::{Block, Expr, FuncId, Function, Local, Program, Stmt, Ty};

/// Specialises consuming functions and rewrites the calls that can hand a
/// list over. Returns the number of internal copies added.
pub fn reclaim(program: &mut Program) -> usize {
    let summaries = summarise(program);
    let originals = program.functions.clone();
    let base = originals.len();
    let mut reclaimer = Reclaimer {
        originals: &originals,
        summaries,
        base,
        clones: HashMap::new(),
        added: Vec::new(),
    };

    for function in program.functions.iter_mut().take(base) {
        let mut body = function.body.clone();
        reclaimer.rewrite_block(&mut body);
        function.body = body;
    }
    let added = reclaimer.added.len();
    program.functions.extend(reclaimer.added);
    added
}

/// What the single mention of a parameter does.
#[derive(Clone, Copy)]
enum Use {
    /// First argument of `push`.
    Push,
    /// Argument `param` of a call to `func`.
    Via { func: FuncId, param: usize },
    /// Somewhere this pass cannot hand the list over.
    Other,
}

struct Reclaimer<'a> {
    originals: &'a [Function],
    summaries: Summaries,
    base: usize,
    /// By original function index and parameter index.
    clones: HashMap<(usize, usize), FuncId>,
    added: Vec<Function>,
}

impl<'a> Reclaimer<'a> {
    /// The internal copy for `(func, param)`, made on first use.
    fn clone_for(&mut self, func: FuncId, param: usize) -> Option<FuncId> {
        if let Some(at) = self.clones.get(&(func.0, param)) {
            return Some(*at);
        }
        let usage = self.analyse(func, param, &mut Vec::new())?;
        let target = match usage {
            Use::Push => None,
            Use::Via {
                func: callee,
                param: cparam,
            } => Some(self.clone_for(callee, cparam)?),
            Use::Other => return None,
        };

        let original = self.originals.get(func.0)?.clone();
        let mut copy = original;
        copy.internal = true;
        let mut name = format!("{}.reuse{}", copy.name, param);
        while self
            .originals
            .iter()
            .chain(self.added.iter())
            .any(|one| one.name == name)
        {
            name.push('_');
        }
        copy.name = name;

        let local = Local(param);
        match usage {
            Use::Push => replace_push_block(&mut copy.body, local),
            Use::Via {
                func: callee,
                param: cparam,
            } => {
                let copy_id = target.expect("a chained use names a callee");
                let _ = replace_call_block(&mut copy.body, local, callee, cparam, copy_id);
            }
            Use::Other => unreachable!("only accepted uses are specialised"),
        }

        let id = FuncId(self.base + self.added.len());
        self.added.push(copy);
        self.clones.insert((func.0, param), id);
        Some(id)
    }

    /// Whether this parameter can be handed over, and what consumes it.
    fn analyse(
        &self,
        func: FuncId,
        param: usize,
        visiting: &mut Vec<(usize, usize)>,
    ) -> Option<Use> {
        if visiting.contains(&(func.0, param)) {
            return None;
        }
        let function = self.originals.get(func.0)?;
        if param >= function.params.len() || !matches!(function.params[param], Ty::List(_)) {
            return None;
        }
        if self.summaries.get(func).param(param).retained {
            return None;
        }
        if count_local_block(&function.body, Local(param)) != 1 {
            return None;
        }
        let usage = locate_block(&function.body, Local(param))?;
        match usage {
            Use::Push => Some(Use::Push),
            Use::Via {
                func: callee,
                param: cparam,
            } => {
                visiting.push((func.0, param));
                let accepted = self.analyse(callee, cparam, visiting).is_some();
                visiting.pop();
                accepted.then_some(usage)
            }
            Use::Other => None,
        }
    }

    fn rewrite_block(&mut self, block: &mut Block) {
        for stmt in &mut block.stmts {
            self.rewrite_stmt(stmt);
        }
        self.rewrite_expr(&mut block.value);
    }

    fn rewrite_stmt(&mut self, stmt: &mut Stmt) {
        match stmt {
            Stmt::Assign { value, .. } | Stmt::Discard(value) | Stmt::Return { value } => {
                self.rewrite_expr(value)
            }
            Stmt::Fail { .. } => {}
            Stmt::While { condition, body } => {
                self.rewrite_expr(condition);
                for stmt in body {
                    self.rewrite_stmt(stmt);
                }
            }
            Stmt::SetField { object, value, .. } => {
                self.rewrite_expr(object);
                self.rewrite_expr(value);
            }
        }
    }

    fn rewrite_expr(&mut self, expr: &mut Expr) {
        match expr {
            Expr::Unit | Expr::Bool(_) | Expr::Int(_) | Expr::Str(_) | Expr::Local(_) => {}
            Expr::Unary { operand, .. } => self.rewrite_expr(operand),
            Expr::Binary { left, right, .. } => {
                self.rewrite_expr(left);
                self.rewrite_expr(right);
            }
            Expr::Call { func, args, .. } => {
                for arg in args.iter_mut() {
                    self.rewrite_expr(arg);
                }
                let mut chosen = None;
                for (param, arg) in args.iter().enumerate() {
                    if matches!(arg, Expr::List { .. }) && self.can_consume(*func, param) {
                        chosen = Some(param);
                        break;
                    }
                }
                if let Some(param) = chosen
                    && let Some(copy) = self.clone_for(*func, param)
                {
                    *func = copy;
                }
            }
            Expr::CallIndirect { callee, args, .. } => {
                self.rewrite_expr(callee);
                for arg in args.iter_mut() {
                    self.rewrite_expr(arg);
                }
            }
            Expr::Make { fields, .. } => {
                for field in fields.iter_mut() {
                    self.rewrite_expr(field);
                }
            }
            Expr::Field { value, .. } | Expr::Discriminant { value, .. } => {
                self.rewrite_expr(value);
            }
            Expr::List { items, .. } => {
                for item in items.iter_mut() {
                    self.rewrite_expr(item);
                }
            }
            Expr::If {
                condition,
                then,
                otherwise,
                ..
            } => {
                self.rewrite_expr(condition);
                self.rewrite_block(then);
                self.rewrite_block(otherwise);
            }
            Expr::Block(block) => {
                self.rewrite_block(block);
                self.rewrite_walk(block);
            }
            Expr::Hashed { value, .. } => self.rewrite_expr(value),
            Expr::Runtime { args, .. } => {
                for arg in args.iter_mut() {
                    self.rewrite_expr(arg);
                }
            }
            Expr::ElementAt { list, index, .. } => {
                self.rewrite_expr(list);
                self.rewrite_expr(index);
            }
            Expr::Install { state, body, .. } => {
                self.rewrite_expr(state);
                self.rewrite_block(body);
            }
            Expr::Perform { args, .. } | Expr::Host { args, .. } => {
                for arg in args.iter_mut() {
                    self.rewrite_expr(arg);
                }
            }
        }
    }

    /// Whether `(func, param)` has an accepted single-use `push` body. Does
    /// not yet create the copy, so a caller can ask before choosing it.
    fn can_consume(&self, func: FuncId, param: usize) -> bool {
        self.analyse(func, param, &mut Vec::new()).is_some()
    }

    /// Rewrites a walk whose turn hands its fresh accumulator to a consuming
    /// call. The lowered walk has a fixed shape:
    ///
    /// ```text
    /// list = walked; counter = 0; carried = fresh;
    /// while counter < length(list):
    ///     element = list[counter];
    ///     carried = <turn>;
    ///     counter = counter + 1;
    /// carried
    /// ```
    ///
    /// The rewrite changes only the call the turn hands `carried` to, and
    /// only when that call has a single-use push body and every other mention
    /// of `carried` is a read of its length.
    fn rewrite_walk(&mut self, block: &mut Block) {
        if block.stmts.len() != 4 {
            return;
        }
        let value_local = match &block.value {
            Expr::Local(one) => *one,
            _ => return,
        };
        let (list, counter, carried) = match &block.stmts[..] {
            [
                Stmt::Assign { local: list, .. },
                Stmt::Assign {
                    local: counter,
                    value: Expr::Int(0),
                },
                Stmt::Assign {
                    local: carried,
                    value: Expr::List { .. },
                },
                Stmt::While { .. },
            ] => (*list, *counter, *carried),
            _ => return,
        };
        if value_local != carried {
            return;
        }

        let accepted = {
            let Stmt::While { condition, body } = &block.stmts[3] else {
                unreachable!("the shape was checked above");
            };
            if !reads_only_length(condition, carried) || body.len() != 3 {
                return;
            }
            let standard =
                is_element_step(&body[0], list, counter) && is_counter_step(&body[2], counter);
            if !standard {
                return;
            }
            let Stmt::Assign { local, value: turn } = &body[1] else {
                return;
            };
            if *local != carried {
                return;
            }
            let Some((func, param)) = tail_owned_call(turn, carried) else {
                return;
            };
            if count_local_stmt(&block.stmts[2], carried) != 0 {
                // The start expression is checked to be a list literal; this
                // also guards against a malformed shape mentioning `carried`.
                return;
            }
            match self.clone_for(func, param) {
                Some(copy) => Some(copy),
                None => return,
            }
        };
        let Some(copy) = accepted else {
            return;
        };
        if let Stmt::While { body, .. } = &mut block.stmts[3]
            && let Stmt::Assign { value: turn, .. } = &mut body[1]
        {
            set_tail_func(turn, copy);
        }
    }
}

fn is_local(expr: &Expr, local: Local) -> bool {
    matches!(expr, Expr::Local(one) if *one == local)
}

fn is_element_step(stmt: &Stmt, list: Local, counter: Local) -> bool {
    matches!(
        stmt,
        Stmt::Assign {
            value: Expr::ElementAt {
                list: list_expr,
                index: index_expr,
                ..
            },
            ..
        } if is_local(list_expr, list) && is_local(index_expr, counter)
    )
}

fn is_counter_step(stmt: &Stmt, counter: Local) -> bool {
    matches!(
        stmt,
        Stmt::Assign {
            local,
            value: Expr::Binary {
                op: crate::BinaryOp::AddInt,
                left,
                right,
                ..
            },
        } if *local == counter
            && is_local(left, counter)
            && matches!(&**right, Expr::Int(1))
    )
}

fn replace_push(expr: &mut Expr, local: Local) {
    match expr {
        Expr::Runtime { name, args, .. } => {
            if *name == runtime::LIST_PUSH && args.first().is_some_and(|a| is_local(a, local)) {
                *name = runtime::LIST_PUSH_REUSING;
            }
            for arg in args.iter_mut() {
                replace_push(arg, local);
            }
        }
        Expr::Call { args, .. }
        | Expr::CallIndirect { args, .. }
        | Expr::Make { fields: args, .. }
        | Expr::List { items: args, .. }
        | Expr::Perform { args, .. }
        | Expr::Host { args, .. } => {
            for arg in args.iter_mut() {
                replace_push(arg, local);
            }
        }
        Expr::Unary { operand, .. } => replace_push(operand, local),
        Expr::Binary { left, right, .. } => {
            replace_push(left, local);
            replace_push(right, local);
        }
        Expr::Field { value, .. }
        | Expr::Discriminant { value, .. }
        | Expr::Hashed { value, .. } => replace_push(value, local),
        Expr::If {
            condition,
            then,
            otherwise,
            ..
        } => {
            replace_push(condition, local);
            replace_push_block(then, local);
            replace_push_block(otherwise, local);
        }
        Expr::Block(block) => replace_push_block(block, local),
        Expr::ElementAt { list, index, .. } => {
            replace_push(list, local);
            replace_push(index, local);
        }
        Expr::Install { state, body, .. } => {
            replace_push(state, local);
            replace_push_block(body, local);
        }
        _ => {}
    }
}

fn replace_push_block(block: &mut Block, local: Local) {
    for stmt in &mut block.stmts {
        match stmt {
            Stmt::Assign { value, .. } | Stmt::Discard(value) | Stmt::Return { value } => {
                replace_push(value, local)
            }
            Stmt::Fail { .. } => {}
            Stmt::While { condition, body } => {
                replace_push(condition, local);
                for stmt in body {
                    replace_push_stmt(stmt, local);
                }
            }
            Stmt::SetField { object, value, .. } => {
                replace_push(object, local);
                replace_push(value, local);
            }
        }
    }
    replace_push(&mut block.value, local);
}

fn replace_push_stmt(stmt: &mut Stmt, local: Local) {
    match stmt {
        Stmt::Assign { value, .. } | Stmt::Discard(value) | Stmt::Return { value } => {
            replace_push(value, local)
        }
        Stmt::Fail { .. } => {}
        Stmt::While { condition, body } => {
            replace_push(condition, local);
            for stmt in body {
                replace_push_stmt(stmt, local);
            }
        }
        Stmt::SetField { object, value, .. } => {
            replace_push(object, local);
            replace_push(value, local);
        }
    }
}

fn replace_call(
    expr: &mut Expr,
    local: Local,
    callee_func: FuncId,
    param: usize,
    copy: FuncId,
) -> bool {
    match expr {
        Expr::Call { func, args, .. } => {
            if *func == callee_func && args.get(param).is_some_and(|a| is_local(a, local)) {
                *func = copy;
                return true;
            }
            args.iter_mut()
                .any(|arg| replace_call(arg, local, callee_func, param, copy))
        }
        Expr::CallIndirect { callee, args, .. } => {
            if replace_call(callee, local, callee_func, param, copy) {
                return true;
            }
            args.iter_mut()
                .any(|arg| replace_call(arg, local, callee_func, param, copy))
        }
        Expr::Unary { operand, .. } => replace_call(operand, local, callee_func, param, copy),
        Expr::Binary { left, right, .. } => {
            replace_call(left, local, callee_func, param, copy)
                || replace_call(right, local, callee_func, param, copy)
        }
        Expr::Make { fields, .. } | Expr::List { items: fields, .. } => fields
            .iter_mut()
            .any(|field| replace_call(field, local, callee_func, param, copy)),
        Expr::Field { value, .. }
        | Expr::Discriminant { value, .. }
        | Expr::Hashed { value, .. } => replace_call(value, local, callee_func, param, copy),
        Expr::If {
            condition,
            then,
            otherwise,
            ..
        } => {
            replace_call(condition, local, callee_func, param, copy)
                || replace_call_block(then, local, callee_func, param, copy)
                || replace_call_block(otherwise, local, callee_func, param, copy)
        }
        Expr::Block(block) => replace_call_block(block, local, callee_func, param, copy),
        Expr::Runtime { args, .. } | Expr::Perform { args, .. } | Expr::Host { args, .. } => args
            .iter_mut()
            .any(|arg| replace_call(arg, local, callee_func, param, copy)),
        Expr::ElementAt { list, index, .. } => {
            replace_call(list, local, callee_func, param, copy)
                || replace_call(index, local, callee_func, param, copy)
        }
        Expr::Install { state, body, .. } => {
            replace_call(state, local, callee_func, param, copy)
                || replace_call_block(body, local, callee_func, param, copy)
        }
        _ => false,
    }
}

fn replace_call_block(
    block: &mut Block,
    local: Local,
    callee: FuncId,
    param: usize,
    copy: FuncId,
) -> bool {
    for stmt in &mut block.stmts {
        if replace_call_stmt(stmt, local, callee, param, copy) {
            return true;
        }
    }
    replace_call(&mut block.value, local, callee, param, copy)
}

fn replace_call_stmt(
    stmt: &mut Stmt,
    local: Local,
    callee: FuncId,
    param: usize,
    copy: FuncId,
) -> bool {
    match stmt {
        Stmt::Assign { value, .. } | Stmt::Discard(value) | Stmt::Return { value } => {
            replace_call(value, local, callee, param, copy)
        }
        Stmt::Fail { .. } => false,
        Stmt::While { condition, body } => {
            if replace_call(condition, local, callee, param, copy) {
                return true;
            }
            body.iter_mut()
                .any(|stmt| replace_call_stmt(stmt, local, callee, param, copy))
        }
        Stmt::SetField { object, value, .. } => {
            replace_call(object, local, callee, param, copy)
                || replace_call(value, local, callee, param, copy)
        }
    }
}

/// Finds the single `Expr::Local(local)` and says what directly holds it.
fn locate_block(block: &Block, local: Local) -> Option<Use> {
    for stmt in &block.stmts {
        if let Some(use_of) = locate_stmt(stmt, local) {
            return Some(use_of);
        }
    }
    locate_expr(&block.value, local)
}

fn locate_stmt(stmt: &Stmt, local: Local) -> Option<Use> {
    match stmt {
        Stmt::Assign { value, .. } | Stmt::Discard(value) | Stmt::Return { value } => {
            locate_expr(value, local)
        }
        Stmt::Fail { .. } => None,
        Stmt::While { condition, body } => {
            if let Some(use_of) = locate_expr(condition, local) {
                return Some(use_of);
            }
            for stmt in body {
                if let Some(use_of) = locate_stmt(stmt, local) {
                    return Some(use_of);
                }
            }
            None
        }
        Stmt::SetField { object, value, .. } => {
            locate_expr(object, local).or_else(|| locate_expr(value, local))
        }
    }
}

fn locate_expr(expr: &Expr, local: Local) -> Option<Use> {
    match expr {
        Expr::Local(one) if *one == local => Some(Use::Other),
        Expr::Local(_) => None,
        Expr::Runtime { name, args, .. } => {
            if *name == runtime::LIST_PUSH && args.first().is_some_and(|a| is_local(a, local)) {
                return Some(Use::Push);
            }
            args.iter().find_map(|arg| locate_expr(arg, local))
        }
        Expr::Call { func, args, .. } => {
            let direct: Vec<usize> = args
                .iter()
                .enumerate()
                .filter(|(_, arg)| is_local(arg, local))
                .map(|(at, _)| at)
                .collect();
            if direct.len() == 1 {
                return Some(Use::Via {
                    func: *func,
                    param: direct[0],
                });
            }
            if direct.len() > 1 {
                return Some(Use::Other);
            }
            args.iter().find_map(|arg| locate_expr(arg, local))
        }
        Expr::CallIndirect { callee, args, .. } => locate_expr(callee, local)
            .or_else(|| args.iter().find_map(|arg| locate_expr(arg, local))),
        Expr::Unary { operand, .. } => locate_expr(operand, local),
        Expr::Binary { left, right, .. } => {
            locate_expr(left, local).or_else(|| locate_expr(right, local))
        }
        Expr::Make { fields, .. } | Expr::List { items: fields, .. } => {
            fields.iter().find_map(|field| locate_expr(field, local))
        }
        Expr::Field { value, .. }
        | Expr::Discriminant { value, .. }
        | Expr::Hashed { value, .. } => locate_expr(value, local),
        Expr::If {
            condition,
            then,
            otherwise,
            ..
        } => locate_expr(condition, local)
            .or_else(|| locate_block(then, local))
            .or_else(|| locate_block(otherwise, local)),
        Expr::Block(block) => locate_block(block, local),
        Expr::ElementAt { list, index, .. } => {
            locate_expr(list, local).or_else(|| locate_expr(index, local))
        }
        Expr::Install { state, body, .. } => {
            locate_expr(state, local).or_else(|| locate_block(body, local))
        }
        Expr::Perform { args, .. } | Expr::Host { args, .. } => {
            args.iter().find_map(|arg| locate_expr(arg, local))
        }
        _ => None,
    }
}

fn count_local_block(block: &Block, local: Local) -> usize {
    block
        .stmts
        .iter()
        .map(|stmt| count_local_stmt(stmt, local))
        .sum::<usize>()
        + count_local_expr(&block.value, local)
}

fn count_local_stmt(stmt: &Stmt, local: Local) -> usize {
    match stmt {
        Stmt::Assign { value, .. } | Stmt::Discard(value) | Stmt::Return { value } => {
            count_local_expr(value, local)
        }
        Stmt::Fail { .. } => 0,
        Stmt::While { condition, body } => {
            count_local_expr(condition, local)
                + body
                    .iter()
                    .map(|stmt| count_local_stmt(stmt, local))
                    .sum::<usize>()
        }
        Stmt::SetField { object, value, .. } => {
            count_local_expr(object, local) + count_local_expr(value, local)
        }
    }
}

fn count_local_expr(expr: &Expr, local: Local) -> usize {
    match expr {
        Expr::Local(one) if *one == local => 1,
        Expr::Unit | Expr::Bool(_) | Expr::Int(_) | Expr::Str(_) | Expr::Local(_) => 0,
        Expr::Unary { operand, .. } => count_local_expr(operand, local),
        Expr::Binary { left, right, .. } => {
            count_local_expr(left, local) + count_local_expr(right, local)
        }
        Expr::Call { args, .. }
        | Expr::Runtime { args, .. }
        | Expr::Perform { args, .. }
        | Expr::Host { args, .. } => args.iter().map(|arg| count_local_expr(arg, local)).sum(),
        Expr::CallIndirect { callee, args, .. } => {
            count_local_expr(callee, local)
                + args
                    .iter()
                    .map(|arg| count_local_expr(arg, local))
                    .sum::<usize>()
        }
        Expr::Make { fields, .. } => fields
            .iter()
            .map(|field| count_local_expr(field, local))
            .sum(),
        Expr::Field { value, .. }
        | Expr::Discriminant { value, .. }
        | Expr::Hashed { value, .. } => count_local_expr(value, local),
        Expr::List { items, .. } => items.iter().map(|item| count_local_expr(item, local)).sum(),
        Expr::If {
            condition,
            then,
            otherwise,
            ..
        } => {
            count_local_expr(condition, local)
                + count_local_block(then, local)
                + count_local_block(otherwise, local)
        }
        Expr::Block(block) => count_local_block(block, local),
        Expr::ElementAt { list, index, .. } => {
            count_local_expr(list, local) + count_local_expr(index, local)
        }
        Expr::Install { state, body, .. } => {
            count_local_expr(state, local) + count_local_block(body, local)
        }
    }
}

/// Whether every mention of `local` is a read of its length through the
/// builtin `length`, which is the only read a walk may keep.
fn reads_only_length(expr: &Expr, local: Local) -> bool {
    match expr {
        Expr::Local(one) if *one == local => false,
        Expr::Local(_) | Expr::Unit | Expr::Bool(_) | Expr::Int(_) | Expr::Str(_) => true,
        Expr::Runtime { name, args, .. }
            if *name == runtime::LIST_LEN && args.len() == 1 && is_local(&args[0], local) =>
        {
            true
        }
        Expr::Unary { operand, .. } => reads_only_length(operand, local),
        Expr::Binary { left, right, .. } => {
            reads_only_length(left, local) && reads_only_length(right, local)
        }
        Expr::Call { args, .. }
        | Expr::Runtime { args, .. }
        | Expr::Perform { args, .. }
        | Expr::Host { args, .. } => args.iter().all(|arg| reads_only_length(arg, local)),
        Expr::CallIndirect { callee, args, .. } => {
            reads_only_length(callee, local) && args.iter().all(|arg| reads_only_length(arg, local))
        }
        Expr::Make { fields, .. } => fields.iter().all(|field| reads_only_length(field, local)),
        Expr::Field { value, .. }
        | Expr::Discriminant { value, .. }
        | Expr::Hashed { value, .. } => reads_only_length(value, local),
        Expr::List { items, .. } => items.iter().all(|item| reads_only_length(item, local)),
        Expr::If {
            condition,
            then,
            otherwise,
            ..
        } => {
            reads_only_length(condition, local)
                && reads_only_length_block(then, local)
                && reads_only_length_block(otherwise, local)
        }
        Expr::Block(block) => reads_only_length_block(block, local),
        Expr::ElementAt { list, index, .. } => {
            reads_only_length(list, local) && reads_only_length(index, local)
        }
        Expr::Install { state, body, .. } => {
            reads_only_length(state, local) && reads_only_length_block(body, local)
        }
    }
}

fn reads_only_length_block(block: &Block, local: Local) -> bool {
    block.stmts.iter().all(|stmt| match stmt {
        Stmt::Assign { value, .. } | Stmt::Discard(value) | Stmt::Return { value } => {
            reads_only_length(value, local)
        }
        Stmt::Fail { .. } => true,
        Stmt::While { condition, body } => {
            reads_only_length(condition, local)
                && body.iter().all(|stmt| reads_only_length_stmt(stmt, local))
        }
        Stmt::SetField { object, value, .. } => {
            reads_only_length(object, local) && reads_only_length(value, local)
        }
    }) && reads_only_length(&block.value, local)
}

fn reads_only_length_stmt(stmt: &Stmt, local: Local) -> bool {
    match stmt {
        Stmt::Assign { value, .. } | Stmt::Discard(value) | Stmt::Return { value } => {
            reads_only_length(value, local)
        }
        Stmt::Fail { .. } => true,
        Stmt::While { condition, body } => {
            reads_only_length(condition, local)
                && body.iter().all(|stmt| reads_only_length_stmt(stmt, local))
        }
        Stmt::SetField { object, value, .. } => {
            reads_only_length(object, local) && reads_only_length(value, local)
        }
    }
}

/// The consuming call at the tail of a turn, when the turn mentions the
/// carried accumulator nowhere else.
fn tail_owned_call(expr: &Expr, carried: Local) -> Option<(FuncId, usize)> {
    match expr {
        Expr::Block(block) => {
            if block
                .stmts
                .iter()
                .any(|stmt| count_local_stmt(stmt, carried) != 0)
            {
                return None;
            }
            tail_owned_call(&block.value, carried)
        }
        Expr::Call { func, args, .. } => {
            let direct: Vec<usize> = args
                .iter()
                .enumerate()
                .filter(|(_, arg)| is_local(arg, carried))
                .map(|(at, _)| at)
                .collect();
            let total: usize = args.iter().map(|arg| count_local_expr(arg, carried)).sum();
            if direct.len() == 1 && total == 1 {
                Some((*func, direct[0]))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn set_tail_func(expr: &mut Expr, copy: FuncId) {
    match expr {
        Expr::Block(block) => set_tail_func(&mut block.value, copy),
        Expr::Call { func, .. } => *func = copy,
        _ => {}
    }
}

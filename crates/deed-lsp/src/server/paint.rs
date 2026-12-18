use super::util::*;
use super::*;

/// Appends fold ranges for one top-level item.
///
/// Every item with a body folds. `TypeAlias` has none. Handler operations are
/// nested one level and each fold independently.
/// The legend an editor is handed, and what an index into it means.
///
/// Short on purpose. Every entry is something the compiler already tells apart
/// on its own; a longer legend would be this server inventing distinctions to
/// fill it.
pub(super) const TOKEN_TYPES: [&str; 9] = [
    "keyword",
    "comment",
    "string",
    "number",
    "function",
    "type",
    "parameter",
    "variable",
    "enumMember",
];

pub(super) const PAINT_KEYWORD: u32 = 0;

pub(super) const PAINT_COMMENT: u32 = 1;

pub(super) const PAINT_STRING: u32 = 2;

pub(super) const PAINT_NUMBER: u32 = 3;

pub(super) const PAINT_FUNCTION: u32 = 4;

pub(super) const PAINT_TYPE: u32 = 5;

pub(super) const PAINT_PARAMETER: u32 = 6;

pub(super) const PAINT_VARIABLE: u32 = 7;

pub(super) const PAINT_VARIANT: u32 = 8;

/// Which legend entry a token is, or `None` for one that carries no colour.
///
/// Punctuation is `None`: an editor already draws brackets and commas, and a
/// server sending a type for every one of them would be sending most of the
/// file to say nothing.
pub(super) fn token_type(
    token: &deed_lexer::Token,
    resolutions: Option<&deed_resolve::Resolutions>,
) -> Option<u32> {
    use deed_lexer::TokenKind;
    Some(match &token.kind {
        TokenKind::Keyword(_) => PAINT_KEYWORD,
        TokenKind::Str(_) => PAINT_STRING,
        TokenKind::Int(_) | TokenKind::IntAtLimit => PAINT_NUMBER,
        TokenKind::Ident(name) => match resolutions
            .and_then(|found| found.resolution(token.span).map(|def| found.def(def).kind))
        {
            // `Int` and `length` are both builtins and one of them is a type.
            // Which is not a guess from the spelling: every type in this
            // language starts with a capital and no value does, which is the
            // rule the parser already decides `Int n = 3` by.
            Some(DefKind::Builtin) => {
                if name.chars().next().is_some_and(char::is_uppercase) {
                    PAINT_TYPE
                } else {
                    PAINT_FUNCTION
                }
            }
            Some(DefKind::Function | DefKind::EffectOp) => PAINT_FUNCTION,
            Some(
                DefKind::Record
                | DefKind::Choice
                | DefKind::Type
                | DefKind::Effect
                | DefKind::Handler
                | DefKind::TypeParam,
            ) => PAINT_TYPE,
            Some(DefKind::Variant) => PAINT_VARIANT,
            Some(DefKind::Param) => PAINT_PARAMETER,
            _ => PAINT_VARIABLE,
        },
        _ => return None,
    })
}

/// The protocol's encoding: five numbers a token, each line and column
/// relative to the token before it.
///
/// A token that spans lines is split at every newline, because the encoding
/// has no way to say a token is two lines long and an editor that received one
/// would colour to the end of the first line and stop. A block comment is the
/// only thing here that does span lines.
pub(super) fn encoded(document: &Document, spans: &[(u32, u32, u32)]) -> Vec<Json> {
    let text = &document.text;
    let mut data = Vec::new();
    let mut line = 0u32;
    let mut character = 0u32;

    for (start, end, kind) in spans {
        let mut from = *start as usize;
        for piece in text[*start as usize..*end as usize].split('\n') {
            if !piece.is_empty() {
                let at = document.lines.position(text, from as u32);
                let width = document
                    .lines
                    .position(text, (from + piece.len()) as u32)
                    .character
                    - at.character;
                let delta_line = at.line - line;
                let delta_start = if delta_line == 0 {
                    at.character - character
                } else {
                    at.character
                };
                data.extend([
                    Json::number(delta_line as i64),
                    Json::number(delta_start as i64),
                    Json::number(width as i64),
                    Json::number(*kind as i64),
                    Json::number(0),
                ]);
                line = at.line;
                character = at.character;
            }
            from += piece.len() + 1;
        }
    }

    data
}

pub(super) fn item_folds(document: &Document, item: &Item, ranges: &mut Vec<Json>) {
    match item {
        Item::Deprecate(_) | Item::Operator(_) => {}
        Item::Function(decl) => {
            if let Some(r) = body_fold(document, decl.body.span) {
                ranges.push(r);
            }
        }
        Item::Test(decl) => {
            if let Some(r) = body_fold(document, decl.body.span) {
                ranges.push(r);
            }
        }
        Item::Record(decl) => {
            if let Some(r) = body_fold(document, decl.span) {
                ranges.push(r);
            }
        }
        Item::Choice(decl) => {
            if let Some(r) = body_fold(document, decl.span) {
                ranges.push(r);
            }
        }
        Item::Effect(decl) => {
            if let Some(r) = body_fold(document, decl.span) {
                ranges.push(r);
            }
        }
        Item::Handler(decl) => {
            if let Some(r) = body_fold(document, decl.span) {
                ranges.push(r);
            }
            handler_operation_folds(document, decl, ranges);
        }
        Item::TypeAlias(_) => {}
    }
}

/// Appends fold ranges for the operation bodies inside a handler.
pub(super) fn handler_operation_folds(
    document: &Document,
    decl: &HandlerDecl,
    ranges: &mut Vec<Json>,
) {
    for operation in &decl.operations {
        if let Some(r) = body_fold(document, operation.body.span) {
            ranges.push(r);
        }
    }
}

/// A fold range for a span whose last character is `}`.
///
/// `startLine` is the line the span opens on, `endLine` is the line before `}`
/// so the brace stays on screen when collapsed. Returns `None` when the span
/// fits on a single line, or when there are no lines between the opener and
/// the closing brace.
pub(super) fn body_fold(document: &Document, span: Span) -> Option<Json> {
    let start_line = document.lines.position(&document.text, span.start).line;
    // span.end is exclusive; span.end - 1 is the `}` itself.
    let close_offset = span.end.saturating_sub(1);
    let close_line = document.lines.position(&document.text, close_offset).line;
    // Nothing to fold when the body is on one line.
    if close_line <= start_line {
        return None;
    }
    let end_line = close_line - 1;
    if end_line <= start_line {
        return None;
    }
    Some(Json::object(vec![
        ("startLine", Json::number(start_line as i64)),
        ("endLine", Json::number(end_line as i64)),
    ]))
}

/// Appends fold ranges for runs of consecutive `//` comments.
///
/// A blank line (or any non-line-comment trivia) ends a run. A run of one line
/// has nothing to collapse and produces no range.
pub(super) fn comment_folds(
    document: &Document,
    trivia: &[deed_lexer::Trivia],
    ranges: &mut Vec<Json>,
) {
    // (start_line, last_line) of the current run.
    let mut run: Option<(u32, u32)> = None;

    for item in trivia {
        if item.kind != deed_lexer::TriviaKind::Line {
            if let Some((start, end)) = run.take()
                && end > start
            {
                ranges.push(comment_fold(start, end));
            }
            continue;
        }

        let line = document
            .lines
            .position(&document.text, item.span.start)
            .line;
        run = match run {
            Some((start, end)) if line == end + 1 => Some((start, line)),
            Some((start, end)) => {
                if end > start {
                    ranges.push(comment_fold(start, end));
                }
                Some((line, line))
            }
            None => Some((line, line)),
        };
    }

    if let Some((start, end)) = run
        && end > start
    {
        ranges.push(comment_fold(start, end));
    }
}

pub(super) fn comment_fold(start_line: u32, end_line: u32) -> Json {
    Json::object(vec![
        ("startLine", Json::number(start_line as i64)),
        ("endLine", Json::number(end_line as i64)),
        ("kind", Json::string("comment")),
    ])
}

// -- selection range ---------------------------------------------------------

/// Pushes `span` onto `spans` only when it differs from the last entry.
///
/// Two equal spans are one step: the command appears to do nothing if an
/// expand-selection press produces a range identical to the one it started
/// with, so consecutive duplicates are collapsed before the chain is built.
pub(super) fn push_span_if_new(span: Span, spans: &mut Vec<Span>) {
    if spans.last() != Some(&span) {
        spans.push(span);
    }
}

/// Builds the selection range JSON chain from a slice of spans, innermost first.
///
/// Returns `null` when the slice is empty (no item contained the position).
pub(super) fn build_selection_chain(document: &Document, spans: &[Span]) -> Json {
    // Build from outermost inward so that each node can hold its parent.
    let mut chain: Option<Json> = None;
    for &span in spans.iter().rev() {
        let start = document.lines.position(&document.text, span.start);
        let end = document.lines.position(&document.text, span.end);
        let range = Json::object(vec![("start", position(start)), ("end", position(end))]);
        let mut fields = vec![("range", range)];
        if let Some(parent) = chain {
            fields.push(("parent", parent));
        }
        chain = Some(Json::object(fields));
    }
    chain.unwrap_or(Json::Null)
}

/// Collects selection-range spans for one top-level item, innermost first.
///
/// Walks into the body of functions, tests, and handler operations so that an
/// expression, the statement holding it, the block holding that, and the
/// declaration holding that each appear as a separate step.
pub(super) fn collect_item_spans(offset: u32, item: &Item, spans: &mut Vec<Span>) {
    let item_span = item.span();
    match item {
        Item::Function(decl) => collect_fn_spans(offset, decl, spans),
        Item::Test(decl) => collect_test_spans(offset, decl, spans),
        Item::Handler(decl) => collect_handler_spans(offset, decl, spans),
        Item::Deprecate(_)
        | Item::Operator(_)
        | Item::Record(_)
        | Item::Choice(_)
        | Item::Effect(_)
        | Item::TypeAlias(_) => {}
    }
    push_span_if_new(item_span, spans);
}

pub(super) fn collect_fn_spans(offset: u32, decl: &FnDecl, spans: &mut Vec<Span>) {
    // Contract first: `old(...)` only lives there, and a cursor on an ensures
    // clause should widen through the obligation before the body.
    if !collect_contract_spans(offset, &decl.contract, spans) {
        collect_block_spans(offset, &decl.body, spans);
    }
}

pub(super) fn collect_test_spans(offset: u32, decl: &TestDecl, spans: &mut Vec<Span>) {
    collect_block_spans(offset, &decl.body, spans);
}

/// Walks `where` / `ensures` expressions. Returns true when the offset landed
/// in one of them (so the caller does not also walk the body).
pub(super) fn collect_contract_spans(
    offset: u32,
    contract: &deed_ast::Contract,
    spans: &mut Vec<Span>,
) -> bool {
    for req in &contract.requires {
        if collect_expr_spans(offset, req, spans) {
            return true;
        }
    }
    for ens in &contract.ensures {
        if collect_expr_spans(offset, &ens.condition, spans) {
            // The whole ensures clause is a step above the condition alone.
            push_span_if_new(ens.span, spans);
            return true;
        }
    }
    false
}

pub(super) fn collect_handler_spans(offset: u32, decl: &HandlerDecl, spans: &mut Vec<Span>) {
    for op in &decl.operations {
        if op.span.contains(offset) {
            collect_block_spans(offset, &op.body, spans);
            push_span_if_new(op.span, spans);
            return;
        }
    }
}

/// Descends into a block, collecting spans innermost first, then pushes the
/// block's own span.
pub(super) fn collect_block_spans(offset: u32, block: &Block, spans: &mut Vec<Span>) {
    if !block.span.contains(offset) {
        return;
    }
    let found = block
        .stmts
        .iter()
        .any(|stmt| collect_stmt_spans(offset, stmt, spans));
    if !found && let Some(tail) = &block.tail {
        collect_expr_spans(offset, tail, spans);
    }
    push_span_if_new(block.span, spans);
}

/// Descends into a statement, collecting inner spans, then pushes the
/// statement's span.  Returns `true` when the offset is inside this statement.
pub(super) fn collect_stmt_spans(offset: u32, stmt: &Stmt, spans: &mut Vec<Span>) -> bool {
    let stmt_span = stmt.span();
    if !stmt_span.contains(offset) {
        return false;
    }
    match stmt {
        Stmt::Let { init, .. } => {
            collect_expr_spans(offset, init, spans);
        }
        Stmt::Assign { value, .. } => {
            collect_expr_spans(offset, value, spans);
        }
        Stmt::Return { value: Some(v), .. } => {
            collect_expr_spans(offset, v, spans);
        }
        Stmt::Assert { condition, .. } => {
            collect_expr_spans(offset, condition, spans);
        }
        Stmt::Refuses { subject, .. } => {
            collect_expr_spans(offset, subject, spans);
        }
        Stmt::Abandon { .. } => {}
        Stmt::Expr(expr) => {
            collect_expr_spans(offset, expr, spans);
        }
        Stmt::Return { value: None, .. } => {}
    }
    push_span_if_new(stmt_span, spans);
    true
}

/// Descends into an expression, collecting inner spans, then pushes the
/// expression's span.  Returns `true` when the offset is inside this
/// expression.
pub(super) fn collect_expr_spans(offset: u32, expr: &Expr, spans: &mut Vec<Span>) -> bool {
    let expr_span = expr.span();
    if !expr_span.contains(offset) {
        return false;
    }
    match expr {
        Expr::Unary { operand, .. } => {
            collect_expr_spans(offset, operand, spans);
        }
        Expr::Try { operand, .. } => {
            collect_expr_spans(offset, operand, spans);
        }
        Expr::Binary { lhs, rhs, .. } => {
            if !collect_expr_spans(offset, lhs, spans) {
                collect_expr_spans(offset, rhs, spans);
            }
        }
        Expr::Field { receiver, .. } => {
            collect_expr_spans(offset, receiver, spans);
        }
        Expr::Call { callee, args, .. } => {
            if !collect_expr_spans(offset, callee, spans) {
                for arg in args {
                    if collect_expr_spans(offset, arg, spans) {
                        break;
                    }
                }
            }
        }
        Expr::List { elements, .. } => {
            for elem in elements {
                if collect_expr_spans(offset, elem, spans) {
                    break;
                }
            }
        }
        Expr::StructLit { path, fields, .. } => {
            if !collect_expr_spans(offset, path, spans) {
                for field in fields {
                    if collect_field_spans(offset, field, spans) {
                        break;
                    }
                }
            }
        }
        Expr::If {
            condition,
            then_branch,
            else_branch,
            ..
        } => {
            if !collect_expr_spans(offset, condition, spans)
                && !collect_block_spans_checked(offset, then_branch, spans)
                && let Some(else_b) = else_branch
            {
                collect_expr_spans(offset, else_b, spans);
            }
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            if !collect_expr_spans(offset, scrutinee, spans) {
                for arm in arms {
                    if collect_arm_spans(offset, arm, spans) {
                        break;
                    }
                }
            }
        }
        Expr::For {
            iterable,
            accumulator,
            keep,
            body,
            ..
        } => {
            if !collect_expr_spans(offset, iterable, spans) {
                let found = accumulator
                    .as_ref()
                    .is_some_and(|acc| collect_expr_spans(offset, &acc.init, spans));
                if !found {
                    let found = keep
                        .as_ref()
                        .is_some_and(|k| collect_expr_spans(offset, k, spans));
                    if !found {
                        collect_block_spans(offset, body, spans);
                    }
                }
            }
        }
        Expr::Block(block) => {
            collect_block_spans(offset, block, spans);
        }
        Expr::Closure { body, .. } => {
            collect_expr_spans(offset, body, spans);
        }
        Expr::With { handlers, body, .. } => {
            let found = handlers
                .iter()
                .any(|h| collect_expr_spans(offset, h, spans));
            if !found {
                collect_block_spans(offset, body, spans);
            }
        }
        Expr::Old { expr, .. } => {
            collect_expr_spans(offset, expr, spans);
        }
        // Leaf nodes (Int, Str, Bool, Unit, Ident, Unchanged, Error) and
        // Expr::Block already handled above.
        _ => {}
    }
    push_span_if_new(expr_span, spans);
    true
}

/// Like `collect_block_spans` but returns whether the offset fell inside.
pub(super) fn collect_block_spans_checked(
    offset: u32,
    block: &Block,
    spans: &mut Vec<Span>,
) -> bool {
    if !block.span.contains(offset) {
        return false;
    }
    collect_block_spans(offset, block, spans);
    true
}

/// Descends into a struct-literal field. Returns `true` when the offset is
/// inside this field's span.
pub(super) fn collect_field_spans(offset: u32, field: &FieldInit, spans: &mut Vec<Span>) -> bool {
    if !field.span.contains(offset) {
        return false;
    }
    if let Some(val) = &field.value {
        collect_expr_spans(offset, val, spans);
    }
    push_span_if_new(field.span, spans);
    true
}

/// Descends into a match arm. Returns `true` when the offset is inside the
/// arm's span.
pub(super) fn collect_arm_spans(offset: u32, arm: &MatchArm, spans: &mut Vec<Span>) -> bool {
    if !arm.span.contains(offset) {
        return false;
    }
    collect_expr_spans(offset, &arm.body, spans);
    push_span_if_new(arm.span, spans);
    true
}

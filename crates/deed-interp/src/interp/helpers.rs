use super::*;

/// What `trim` takes off the ends.
///
/// Written out rather than deferred to `char::is_whitespace`, so that what the
/// function does is as long as its documentation and no longer. The Unicode
/// whitespace table is a large amount of behaviour to hide behind a four
/// letter name, and a program that needs it can say so in a name of its own.
pub(super) const WHITESPACE: [char; 4] = [' ', '\t', '\r', '\n'];

/// `split(text, separator)`, in characters rather than bytes.
///
/// An empty separator gives the characters. That is not a special case looking
/// for a home: the alternatives are an error the return type cannot express,
/// or an empty string between every pair of characters, which is what most
/// languages do and nobody wants. It also means walking a string needs no
/// second name in the prelude.
pub(super) fn split(text: &str, separator: &str) -> Vec<Value> {
    if separator.is_empty() {
        return text.chars().map(|c| Value::str(c.to_string())).collect();
    }
    text.split(separator).map(Value::str).collect()
}

/// Every `old(...)` inside an expression, as its span and what it wraps.
pub(super) fn collect_olds<'a>(expr: &'a Expr, out: &mut Vec<(Span, &'a Expr)>) {
    if let Expr::Old { expr: inner, span } = expr {
        out.push((*span, inner));
    }
    let mut next = Vec::new();
    children(expr, &mut next);
    for child in next {
        collect_olds(child, out);
    }
}

/// Whether an expression reads what entering a call recorded.
pub(super) fn mentions_entry_state(expr: &Expr) -> bool {
    if matches!(expr, Expr::Old { .. } | Expr::Unchanged { .. }) {
        return true;
    }
    let mut next = Vec::new();
    children(expr, &mut next);
    next.into_iter().any(mentions_entry_state)
}

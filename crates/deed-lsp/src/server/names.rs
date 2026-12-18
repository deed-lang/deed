use super::paint::*;
use super::*;

pub(super) fn initialize_result() -> Json {
    Json::object(vec![(
        "capabilities",
        Json::object(vec![
            // 1 is full sync. See the note in `didChange`.
            ("textDocumentSync", Json::number(1)),
            ("hoverProvider", Json::Bool(true)),
            ("inlayHintProvider", Json::Bool(true)),
            ("definitionProvider", Json::Bool(true)),
            ("typeDefinitionProvider", Json::Bool(true)),
            ("implementationProvider", Json::Bool(true)),
            ("referencesProvider", Json::Bool(true)),
            ("documentHighlightProvider", Json::Bool(true)),
            // `prepareProvider` is what lets an editor grey the command out
            // on a prelude name instead of asking for a new spelling and then
            // refusing it.
            (
                "renameProvider",
                Json::object(vec![("prepareProvider", Json::Bool(true))]),
            ),
            ("documentFormattingProvider", Json::Bool(true)),
            ("documentSymbolProvider", Json::Bool(true)),
            ("foldingRangeProvider", Json::Bool(true)),
            // The whole file each time and no delta. A delta is a second
            // encoding of the same answer, and the answer is a lex of one
            // document.
            (
                "semanticTokensProvider",
                Json::object(vec![
                    (
                        "legend",
                        Json::object(vec![
                            (
                                "tokenTypes",
                                Json::Array(
                                    TOKEN_TYPES.iter().map(|name| Json::string(*name)).collect(),
                                ),
                            ),
                            ("tokenModifiers", Json::Array(Vec::new())),
                        ]),
                    ),
                    ("full", Json::Bool(true)),
                ]),
            ),
            ("selectionRangeProvider", Json::Bool(true)),
            ("documentLinkProvider", Json::Bool(true)),
            ("workspaceSymbolProvider", Json::Bool(true)),
            // A `(` opens an argument list and a `,` moves to the next one.
            // Nothing else changes which parameter is being written, and an
            // editor asks again on its own after that.
            (
                "signatureHelpProvider",
                Json::object(vec![(
                    "triggerCharacters",
                    Json::Array(vec![Json::string("("), Json::string(",")]),
                )]),
            ),
            // Quick fixes only. A code action is also how editors offer
            // refactorings and source-wide commands, and this server has
            // neither: what it has is the patch a diagnostic already carries.
            (
                "codeActionProvider",
                Json::object(vec![(
                    "codeActionKinds",
                    Json::Array(vec![Json::string("quickfix")]),
                )]),
            ),
            // A dot is the one character that changes the answer completely,
            // and a brace is what opens a `use` list. Everything else an
            // editor asks about on its own schedule.
            (
                "completionProvider",
                Json::object(vec![(
                    "triggerCharacters",
                    Json::Array(vec![Json::string("."), Json::string("{")]),
                )]),
            ),
        ]),
    )])
}

/// The innermost name covering an offset, and what it refers to.
///
/// Innermost for the same reason a hover wants the innermost expression: in
/// `a.b` the cursor is inside both, and the one under it is the one to answer
/// about.
pub(super) fn narrowest_name(checked: &Checked, offset: u32) -> Option<(Span, DefId)> {
    checked
        .resolutions
        .names()
        .filter(|(span, _)| span.contains(offset))
        .min_by_key(|(span, _)| (span.end - span.start, span.start))
}

/// The contract of the function declared at `declared`, as it was written.
///
/// Quoted from the file rather than printed back from the tree, because the
/// review surface is somebody's own words and a second printer for them would
/// be a second opinion about what they wrote. Each clause is put on its own
/// line and its internal line breaks are flattened, because a wrapped
/// signature reads as one clause per line and a tooltip is not the place to
/// re-litigate the layout.
///
/// `None` for a contract with nothing in it. Most declarations in this
/// language have one, so writing an empty block under every other name would
/// be noise in the place a reader looks most.
///
/// `None` too for a name declared in another file. What crosses a module
/// boundary here is the type, which the line above already says; reaching the
/// other file's text would mean checking the workspace a second time on a
/// keystroke, and go to definition is one keypress and already goes there.
pub(super) fn contract_declared_at(
    checked: &Checked,
    text: &str,
    declared: Span,
) -> Option<String> {
    if declared.is_empty() {
        return None;
    }
    let function = checked.module.items.iter().find_map(|item| match item {
        Item::Function(function) if function.sig.name.span == declared => Some(function),
        _ => None,
    })?;
    let contract = &function.contract;
    if contract.is_empty() {
        return None;
    }

    let mut clauses: Vec<String> = Vec::new();
    let mut clause = |keyword: &str, parts: Vec<String>| {
        if !parts.is_empty() {
            clauses.push(format!("{keyword} {}", parts.join(", ")));
        }
    };
    clause(
        "where",
        contract
            .requires
            .iter()
            .map(|expr| quoted(text, expr.span()))
            .collect(),
    );
    clause(
        "uses",
        contract
            .uses
            .iter()
            .map(|effect| quoted(text, effect.span))
            .collect(),
    );
    clause(
        "ensures",
        contract
            .ensures
            .iter()
            .map(|ensures| quoted(text, ensures.span))
            .collect(),
    );

    Some(format!("```deed\n{}\n```", clauses.join("\n")))
}

/// The source between two offsets, on one line.
pub(super) fn quoted(text: &str, span: Span) -> String {
    text.get(span.as_range())
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// What kind of thing a name is, as a phrase rather than a word.
///
/// `DefKind::describe` hands back a bare noun because its callers write the
/// sentence around it. A tooltip is the sentence, so it puts the article on.
pub(super) fn with_article(kind: deed_resolve::DefKind) -> String {
    let word = kind.describe();
    let article = if word.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    format!("{article} {word}")
}

pub(super) fn publish(uri: &str, diagnostics: Vec<Json>) -> Json {
    notification(
        "textDocument/publishDiagnostics",
        Json::object(vec![
            ("uri", Json::string(uri)),
            ("diagnostics", Json::Array(diagnostics)),
        ]),
    )
}

pub(super) fn notification(method: &str, params: Json) -> Json {
    Json::object(vec![
        ("jsonrpc", Json::string("2.0")),
        ("method", Json::string(method)),
        ("params", params),
    ])
}

pub(super) fn result(id: &Json, value: Json) -> Json {
    Json::object(vec![
        ("jsonrpc", Json::string("2.0")),
        ("id", id.clone()),
        ("result", value),
    ])
}

pub(super) fn error(id: &Json, code: i64, message: &str) -> Json {
    Json::object(vec![
        ("jsonrpc", Json::string("2.0")),
        ("id", id.clone()),
        (
            "error",
            Json::object(vec![
                ("code", Json::number(code)),
                ("message", Json::string(message)),
            ]),
        ),
    ])
}

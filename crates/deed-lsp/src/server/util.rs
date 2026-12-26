use super::*;

/// The same, for a file the server has no open document for.
///
/// Builds the line index on the spot, because this happens once per jump into
/// another file rather than once per keystroke.
pub(super) fn range_in(text: &str, span: Span) -> Json {
    let lines = Lines::of(text);
    Json::object(vec![
        ("start", position(lines.position(text, span.start))),
        ("end", position(lines.position(text, span.end))),
    ])
}

/// Every checked file the editor could be pointed at, with its text.
///
/// A module that ships inside the compiler is left out. It has no URI because
/// there is no file behind it, and that is the same answer go to definition,
/// rename and workspace symbol already give: a location nobody can open is
/// worse than none.
pub(super) fn reachable<'a>(
    sources: &'a SourceMap,
    entries: &'a [Entry],
) -> Vec<(FileId, &'a str, &'a str)> {
    entries
        .iter()
        .filter_map(|entry| {
            let uri = entry.uri.as_deref()?;
            let file = entry.checked.file;
            Some((file, uri, sources.file(file).text()))
        })
        .collect()
}

/// Whether a kind of definition is something a module can export.
///
/// A `let` in some function body can share a name with an imported one, and
/// jumping to it would be an answer about a different thing entirely.
pub(super) fn declares(kind: DefKind) -> bool {
    matches!(
        kind,
        DefKind::Type
            | DefKind::Record
            | DefKind::Choice
            | DefKind::Variant
            | DefKind::Effect
            | DefKind::EffectOp
            | DefKind::Handler
            | DefKind::Function
    )
}

/// Whether some text is a name this language can hold.
///
/// Asked of the lexer rather than answered again here. A second definition of
/// what an identifier is would agree with the first until one of them changed,
/// and the failure would be a rename that produces a file that does not parse.
pub(super) fn is_identifier(text: &str) -> bool {
    let mut sources = SourceMap::new();
    let file = sources.add("<rename>", text);
    let lexed = deed_lexer::tokenize(file, text);
    if lexed.has_errors() {
        return false;
    }
    // One identifier and the end of the file. A keyword lexes as a keyword
    // rather than as a name, so this refuses `fn` without holding a second
    // copy of the keyword list.
    matches!(
        lexed
            .tokens
            .iter()
            .map(|token| &token.kind)
            .collect::<Vec<_>>()
            .as_slice(),
        [deed_lexer::TokenKind::Ident(_), deed_lexer::TokenKind::Eof]
    )
}

pub(super) fn item(label: &str, kind: i64, detail: &str) -> Json {
    Json::object(vec![
        ("label", Json::string(label)),
        ("kind", Json::number(kind)),
        ("detail", Json::string(detail)),
    ])
}

pub(super) fn label_of(item: &Json) -> String {
    item.at(&["label"])
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_string()
}

/// What an editor should draw next to a name.
///
/// The protocol's own list, so a record looks like a struct and a choice looks
/// like an enum wherever the editor already has an icon for one.
pub(super) fn kind_of(kind: DefKind) -> i64 {
    match kind {
        DefKind::Function | DefKind::EffectOp | DefKind::Builtin => FUNCTION,
        DefKind::Record | DefKind::Handler => STRUCT,
        DefKind::Choice => ENUM,
        DefKind::Variant => ENUM_MEMBER,
        DefKind::Effect => INTERFACE,
        DefKind::TypeParam | DefKind::RowParam | DefKind::Type => TYPE_PARAMETER,
        // An import is whatever it imported, and saying so would mean reading
        // the other module. The name is what somebody is typing.
        DefKind::Import => VARIABLE,
        DefKind::Param | DefKind::Local | DefKind::State => VARIABLE,
    }
}

/// What remains after a nested block comment starting at `/*`.
///
/// The slice walks forward one matched pattern at a time rather than an index
/// by arithmetic, so every arm that consumes text makes progress.
pub(super) fn skip_block_comment(mut rest: &[u8]) -> &[u8] {
    let mut depth = 1usize;
    match rest {
        [_, _, tail @ ..] => rest = tail,
        _ => return rest,
    }
    while depth > 0 {
        match rest {
            [b'/', b'*', tail @ ..] => {
                depth += 1;
                rest = tail;
            }
            [b'*', b'/', tail @ ..] => {
                depth -= 1;
                rest = tail;
            }
            [_, tail @ ..] => rest = tail,
            [] => break,
        }
    }
    rest
}

/// The name being called and the argument index, for the innermost call the
/// cursor is inside.
///
/// A scan rather than a walk of the tree, because the text this is asked
/// about is `f(` and half an argument, which does not parse.
///
/// Nesting is a stack rather than a counter so that a comma inside `[1, 2]`
/// or inside another call belongs to whatever opened it. Strings and line
/// comments are skipped, or a `(` in a message would open a call that never
/// closes and every later answer would be wrong.
pub(super) fn call_site(before: &str) -> Option<(u32, usize)> {
    let bytes = before.as_bytes();
    // (opening byte, offset of it, commas seen at this level)
    let mut open: Vec<(u8, usize, usize)> = Vec::new();
    let mut at = 0;

    while at < bytes.len() {
        match bytes[at] {
            b'"' => {
                at += 1;
                while at < bytes.len() && bytes[at] != b'"' {
                    // A quote that was escaped is inside the string, not the
                    // end of it.
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                let comment = &bytes[at + 2..];
                at = match comment
                    .iter()
                    .position(|&byte| matches!(byte, b'\n' | b'\r'))
                {
                    Some(offset) => at + 2 + offset,
                    None => bytes.len(),
                };
                continue;
            }
            // Block comments nest, and a bracket, quote or comma inside one
            // is comment text rather than syntax. Skipping them keeps a
            // comment in an argument list from closing the call or starting
            // a phantom string that swallowed the rest of the call.
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                let after = skip_block_comment(&bytes[at..]);
                at = bytes.len().saturating_sub(after.len());
                continue;
            }
            opener @ (b'(' | b'[' | b'{') => open.push((opener, at, 0)),
            b')' | b']' | b'}' => {
                open.pop();
            }
            b',' => {
                if let Some(frame) = open.last_mut() {
                    frame.2 += 1;
                }
            }
            _ => {}
        }
        at += 1;
    }

    // The innermost unclosed `(`. Anything nested inside it is still that
    // call's argument, so a cursor inside `f(g(x), [1, |2])` is on `f`'s
    // second argument and on `[`'s second element, and the call is the one
    // with a signature to show.
    let (_, paren, commas) = *open.iter().rev().find(|(byte, _, _)| *byte == b'(')?;

    // What is being called ends just before the bracket, allowing for the
    // space somebody may have left. A `(` with no name in front of it is a
    // grouping, not a call.
    let name_end = before[..paren].trim_end().len();
    let last = before[..name_end].chars().next_back()?;
    if !last.is_alphanumeric() && last != '_' {
        return None;
    }

    Some(((name_end - last.len_utf8()) as u32, commas))
}

/// The end of the expression a `.` was typed after.
///
/// `None` when the text does not end in a name preceded by a dot, which is
/// every other position. The offset points one before the dot, which is inside
/// the receiver, because that is what the type table is keyed by.
pub(super) fn receiver_of(before: &str) -> Option<u32> {
    let trimmed = before.trim_end_matches(|c: char| c.is_alphanumeric() || c == '_');
    let dot = trimmed.strip_suffix('.')?;
    // `1.` is not a receiver, it is a number somebody is still typing, and
    // there are no float literals to make it one.
    let last = dot.chars().next_back()?;
    if !last.is_alphanumeric() && last != '_' && last != ')' && last != ']' && last != '?' {
        return None;
    }
    Some((dot.len() - last.len_utf8()) as u32)
}

/// The module path of a `use` line the cursor is inside the braces of.
///
/// Read off the text rather than the tree, because a `use a/b.{ }` with
/// nothing in it yet is exactly the shape that does not parse.
pub(super) fn importing_from(before: &str) -> Option<String> {
    // A `use` list can span several lines while it is being typed. Find the
    // latest line that opens one rather than assuming the cursor shares its
    // line, and consider the whole text from there to the cursor.
    let mut start = None;
    let mut offset = 0;
    for line in before.split_inclusive('\n') {
        if line.trim_start().starts_with("use ") {
            start = Some(offset);
        }
        offset += line.len();
    }
    let rest = before[start?..].trim_start().strip_prefix("use ")?;
    let (path, names) = rest.split_once(".{")?;
    // A closed brace means the cursor is past the list, so this is not it.
    if names.contains('}') {
        return None;
    }
    let path = path.trim();
    (!path.is_empty()).then(|| path.to_string())
}

/// The declaring module and name of an effect definition, local or imported.
pub(super) fn effect_identity(checked: &Checked, def: DefId) -> Option<(String, String)> {
    let data = checked.resolutions.def(def);
    match data.kind {
        DefKind::Effect => Some((
            checked
                .module
                .name
                .as_ref()
                .map(|path| path.to_string_path())
                .unwrap_or_default(),
            data.name.clone(),
        )),
        DefKind::Import
            if checked
                .resolutions
                .import(def)
                .is_some_and(|export| export.kind == ExportKind::Effect) =>
        {
            Some((
                checked.resolutions.import_module(def)?.to_string(),
                data.name.clone(),
            ))
        }
        _ => None,
    }
}

/// The span of the declaration the cursor is inside.
///
/// Used to decide which locals to offer. An offset outside every item, such as
/// a blank line between two functions, has none, and nothing local is in scope
/// there anyway.
pub(super) fn enclosing_item(checked: &Checked, offset: u32) -> Option<Span> {
    checked
        .module
        .items
        .iter()
        .map(|item| item.span())
        .filter(|span| span.contains(offset))
        .min_by_key(|span| span.end - span.start)
}

pub(super) fn position(position: Position) -> Json {
    Json::object(vec![
        ("line", Json::number(position.line as i64)),
        ("character", Json::number(position.character as i64)),
    ])
}

pub(super) fn text_document_uri(message: &Json) -> Option<String> {
    message
        .at(&["params", "textDocument", "uri"])
        .and_then(Json::as_str)
        .map(str::to_string)
}

pub(super) fn position_of(message: &Json) -> Option<Position> {
    Some(Position::new(
        message
            .at(&["params", "position", "line"])
            .and_then(Json::as_i64)? as u32,
        message
            .at(&["params", "position", "character"])
            .and_then(Json::as_i64)? as u32,
    ))
}

/// The start and end of a `range` parameter.
pub(super) fn range_of(message: &Json) -> Option<(Position, Position)> {
    let corner = |which: &str| {
        Some(Position::new(
            message.at(&["params", "range", which, "line"])?.as_i64()? as u32,
            message
                .at(&["params", "range", which, "character"])?
                .as_i64()? as u32,
        ))
    };
    Some((corner("start")?, corner("end")?))
}

/// Whether a quick fix is among what the editor asked for.
///
/// `context.only` is how an editor says it wants one kind of action and not
/// the others. A kind answers for an entry when it is that entry or something
/// underneath it, and `quickfix` is the whole of what this server produces, so
/// an editor asking for anything more specific is asking for something that is
/// not here. Nothing there at all means everything.
pub(super) fn wants_quickfixes(message: &Json) -> bool {
    let Some(only) = message
        .at(&["params", "context", "only"])
        .and_then(Json::as_array)
    else {
        return true;
    };
    only.iter()
        .filter_map(Json::as_str)
        .any(|kind| kind == "quickfix")
}

/// Whether a span is close enough to a range to answer about.
///
/// Overlapping counts, and so does touching at either end. A cursor is a range
/// of width zero, and a cursor sitting immediately after the last character of
/// a misspelled name is where it is when someone has just finished typing it.
pub(super) fn touches(span: Span, start: u32, end: u32) -> bool {
    span.start <= end && start <= span.end
}

/// LSP completion item kinds, by the numbers the protocol gives them.
pub(super) const FUNCTION: i64 = 3;

pub(super) const FIELD: i64 = 5;

pub(super) const VARIABLE: i64 = 6;

pub(super) const INTERFACE: i64 = 8;

pub(super) const ENUM: i64 = 13;

pub(super) const ENUM_MEMBER: i64 = 20;

pub(super) const STRUCT: i64 = 22;

pub(super) const TYPE_PARAMETER: i64 = 25;

#[cfg(test)]
mod tests {
    use super::{call_site, receiver_of};

    #[test]
    fn call_site_stops_line_comment_at_cr() {
        let before = "// note\rcall(1, ";
        let (offset, arg) = call_site(before).expect("call after CR comment");
        assert_eq!(arg, 1);
        assert_eq!(offset as usize, before.find('(').unwrap() - 1);
    }

    #[test]
    fn call_site_skips_line_comments_to_lf_or_cr() {
        for before in [
            "// note\ncall(1, ",
            "// note\rcall(1, ",
            "// note\r\ncall(1, ",
        ] {
            let (offset, arg) = call_site(before).expect("call after comment");
            assert_eq!(arg, 1, "{before:?}");
            assert_eq!(offset as usize, before.find('(').unwrap() - 1, "{before:?}");
        }
    }

    #[test]
    fn call_site_ignores_syntax_inside_line_comments() {
        for before in [
            "// fake(\n",
            "// fake(\r",
            "// fake(",
            "// fake(,)\r",
            "// fake(\nreal(",
            "// fake(\rreal(",
            "some_long_name(//x\r)",
            "some_long_name(//x\n)",
        ] {
            let found = call_site(before);
            if before.ends_with("real(") {
                assert_eq!(found.expect("call after comment").1, 0, "{before:?}");
            } else {
                assert_eq!(found, None, "{before:?}");
            }
        }
    }

    #[test]
    fn call_site_resumes_at_the_right_place_after_a_long_comment() {
        for before in [
            "// a long comment\rx(",
            "// a long comment\nx(",
            "a_long_prefix(// a long comment\rx(",
        ] {
            let (offset, _) = call_site(before).expect("call after comment");
            assert_eq!(offset as usize, before.rfind('x').unwrap(), "{before:?}");
        }
    }

    #[test]
    fn call_site_points_at_start_of_trailing_non_ascii_character() {
        let before = "gün(";
        let (offset, arg) = call_site(before).expect("call site");
        assert_eq!(arg, 0);
        assert_eq!(offset as usize, before.find('n').unwrap());

        let before = "değerç(";
        let (offset, arg) = call_site(before).expect("call site");
        assert_eq!(arg, 0);
        assert_eq!(offset as usize, before.rfind('ç').unwrap());
    }

    #[test]
    fn receiver_of_points_at_start_of_trailing_non_ascii_character() {
        let before = "öğ.";
        let offset = receiver_of(before).expect("receiver offset");
        assert_eq!(offset as usize, before.rfind('ğ').unwrap());
    }
}

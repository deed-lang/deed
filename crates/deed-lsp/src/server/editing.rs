use super::names::*;
use super::util::*;
use super::*;

impl Server {
    /// Whether the thing under the cursor can be renamed, and where its name
    /// is written.
    ///
    /// An editor asks this before showing the box, so that a name nothing can
    /// be done about is greyed out rather than accepting a new spelling and
    /// then doing nothing with it.
    pub(super) fn prepare_rename(&self, message: &Json) -> Json {
        let Some((document, offset, checked)) = self.locate(message) else {
            return Json::Null;
        };
        let Some((span, def)) = narrowest_name(&checked, offset) else {
            return Json::Null;
        };
        // The prelude belongs to the language rather than to this workspace.
        if checked.resolutions.def(def).kind == DefKind::Builtin {
            return Json::Null;
        }
        self.range(document, span)
    }

    /// One name, everywhere it is written, replaced.
    ///
    /// The same set references answers with, always including the declaration,
    /// which is the difference between the two questions. It crosses module
    /// boundaries, so renaming an exported function rewrites the `use` line
    /// that brought it in as well: a rename that edited one file and broke
    /// another would be worse than no rename at all.
    ///
    /// What this deliberately does not do is decide whether the new name is a
    /// good one. A name that collides with something already in scope, or that
    /// shadows a prelude entry, is something the checker already has a
    /// diagnostic for, and answering it twice is how the two answers come to
    /// disagree.
    pub(super) fn rename(&self, id: &Json, message: &Json) -> Json {
        let Some(name) = message
            .at(&["params", "newName"])
            .and_then(Json::as_str)
            .map(str::to_string)
        else {
            return error(id, INVALID_REQUEST, "a rename needs a new name");
        };
        if !is_identifier(&name) {
            return error(
                id,
                INVALID_REQUEST,
                &format!("`{name}` is not a name this language can hold"),
            );
        }

        let Some((sources, found)) = self.occurrences(message, true) else {
            return error(
                id,
                INVALID_REQUEST,
                "there is nothing here that can be renamed",
            );
        };

        let changes: Vec<(String, Json)> = found
            .iter()
            .map(|file| {
                let text = sources.file(file.file).text();
                let edits = file
                    .spans
                    .iter()
                    .map(|span| {
                        Json::object(vec![
                            ("range", range_in(text, *span)),
                            ("newText", Json::string(&name)),
                        ])
                    })
                    .collect();
                (file.uri.clone(), Json::Array(edits))
            })
            .collect();

        result(
            id,
            Json::object(vec![(
                "changes",
                Json::Object(changes.into_iter().collect()),
            )]),
        )
    }

    /// The whole document, replaced by its canonical form.
    ///
    /// One edit rather than a minimal diff. The formatter answers with a whole
    /// file, working out which parts of it changed would be a second
    /// implementation of the same idea, and an editor collapses a replacement
    /// that changes nothing into nothing.
    pub(super) fn formatting(&self, message: &Json) -> Json {
        let Some(uri) = text_document_uri(message) else {
            return Json::Null;
        };
        let Some(document) = self.documents.get(&uri) else {
            return Json::Null;
        };

        let mut sources = SourceMap::new();
        let file = sources.add(uri, document.text.clone());
        // A file that does not parse is left alone. Reshaping one is guessing
        // at what was meant, and the guess would land in the working tree the
        // moment the editor saves.
        let Ok(formatted) = deed_fmt::format(file, &document.text) else {
            return Json::Array(Vec::new());
        };
        if formatted == document.text {
            return Json::Array(Vec::new());
        }

        let whole = Span::new(0, document.text.len() as u32);
        Json::Array(vec![Json::object(vec![
            ("range", self.range(document, whole)),
            ("newText", Json::string(formatted)),
        ])])
    }

    /// The fixes the diagnostics over a range are carrying.
    ///
    /// P7 says a diagnostic carries an applicable patch where the repair is
    /// unambiguous, and the lexer, the parser, the resolver and the row
    /// diagnostics all write one. Until now the only thing that could reach
    /// them was `deed fix` on a command line, which applies the
    /// machine-applicable ones and skips the rest, so the guesses were data
    /// nothing could ever read and the certain ones were only offered to
    /// somebody who had already left the editor. "cannot find `lenght`, did
    /// you mean `length`" knew the answer and made the reader type it.
    ///
    /// Which diagnostics: the ones whose primary span touches the range the
    /// editor asked about. A zero width range is a cursor, and a cursor
    /// resting at either end of a span counts, because that is where a cursor
    /// sits when someone has just finished typing the word.
    ///
    /// The diagnostics come from re-checking rather than from
    /// `context.diagnostics`. The editor's copy is whatever it was last told,
    /// and a fix whose span was worked out against older text edits the wrong
    /// bytes.
    ///
    /// [`Applicability`] carries straight over. A machine-applicable fix is
    /// the one `deed fix` would apply without being asked, so it is the
    /// preferred action; a guess is offered and never preferred. The editor
    /// already has a word for that distinction and this server already had the
    /// distinction, so nothing new is being decided here.
    pub(super) fn code_action(&self, message: &Json) -> Json {
        let Some(uri) = text_document_uri(message) else {
            return Json::Array(Vec::new());
        };
        let Some(document) = self.documents.get(&uri) else {
            return Json::Array(Vec::new());
        };
        if !wants_quickfixes(message) {
            return Json::Array(Vec::new());
        }
        let Some(range) = range_of(message) else {
            return Json::Array(Vec::new());
        };
        let start = document.lines.offset(&document.text, range.0);
        let end = document.lines.offset(&document.text, range.1);
        // The whole workspace rather than one file, out of the same single
        // check: an action carries the diagnostic it answers, and that
        // diagnostic can have a label about another file in it.
        let (sources, entries) = self.check_workspace();
        let Some(checked) = entries
            .iter()
            .find(|entry| entry.uri.as_deref() == Some(uri.as_str()))
            .map(|entry| &entry.checked)
        else {
            return Json::Array(Vec::new());
        };
        let elsewhere = reachable(&sources, &entries);

        let actions: Vec<Json> = checked
            .diagnostics
            .iter()
            // A diagnostic about another file can be reported here, and its
            // fix edits bytes this document does not have.
            .filter(|diagnostic| diagnostic.file == checked.file)
            .filter(|diagnostic| touches(diagnostic.primary.span, start, end))
            .filter_map(|diagnostic| {
                let fix = diagnostic.fix.as_ref()?;
                let edits: Vec<Json> = fix
                    .edits
                    .iter()
                    .map(|edit| {
                        Json::object(vec![
                            ("range", self.range(document, edit.span)),
                            ("newText", Json::string(&edit.replacement)),
                        ])
                    })
                    .collect();
                Some(Json::object(vec![
                    ("title", Json::string(&fix.message)),
                    ("kind", Json::string("quickfix")),
                    (
                        "diagnostics",
                        Json::Array(vec![self.render(document, diagnostic, &uri, &elsewhere)]),
                    ),
                    (
                        "isPreferred",
                        Json::Bool(fix.applicability == Applicability::MachineApplicable),
                    ),
                    (
                        "edit",
                        Json::object(vec![(
                            "changes",
                            Json::object(vec![(uri.as_str(), Json::Array(edits))]),
                        )]),
                    ),
                ]))
            })
            .collect();

        Json::Array(actions)
    }

    /// What the file declares, in the order it declares it.
    ///
    /// The outline, the breadcrumbs and the jump-to-symbol list are all this
    /// one answer. Nested rather than flat, because a variant belongs to its
    /// choice and a handler operation belongs to its handler, and a list that
    /// said otherwise would be a worse version of scrolling.
    ///
    /// Read off the parse tree rather than off the resolutions, so a file
    /// being typed into still has an outline. Everything else this server
    /// answers is about a name that resolved; an outline is about what is
    /// written, and half a declaration is still worth drawing.
    ///
    /// Two ranges each, and the difference between them is the point. `range`
    /// is the whole declaration, which is what an editor highlights when you
    /// pick it. `selectionRange` is the name, which is where the cursor lands.
    /// The signature of the call the cursor is inside, and which argument it
    /// is on.
    ///
    /// The whole thesis of the language is that the signature is the contract,
    /// and a call site is the one place a reader is deciding whether they can
    /// keep it. So this answers with the row as well as the types: what a call
    /// performs is part of what it costs, and it is not written at the call.
    ///
    /// Read off the text rather than the tree, for the reason completion is:
    /// `f(` with nothing after it does not parse, and that is exactly the
    /// moment somebody wants this.
    pub(super) fn signature_help(&self, message: &Json) -> Json {
        let Some((document, offset, checked)) = self.locate(message) else {
            return Json::Null;
        };
        let before = &document.text[..(offset as usize).min(document.text.len())];
        let Some((callee, active)) = call_site(before) else {
            return Json::Null;
        };
        let Some((_, Ty::Fn { params, row, ret })) = checked.types.at(callee) else {
            // Not a call of anything with a signature. A name the checker gave
            // up on lands here too, and saying nothing is better than
            // describing a type that is already wrong.
            return Json::Null;
        };

        let name = narrowest_name(&checked, callee)
            .map(|(_, def)| checked.resolutions.def(def).name.to_string())
            .unwrap_or_else(|| "fn".to_string());

        // Built a piece at a time because the protocol points at a parameter
        // by offset into the label, and the offsets count UTF-16 code units.
        let mut label = format!("{name}(");
        let mut ranges = Vec::new();
        for (index, param) in params.iter().enumerate() {
            if index > 0 {
                label.push_str(", ");
            }
            let start = label.encode_utf16().count();
            label.push_str(&checked.types.bare(param));
            ranges.push((start, label.encode_utf16().count()));
        }
        label.push(')');
        if let FnRow::Declared(entries) = row
            && !entries.is_empty()
        {
            let named: Vec<String> = entries
                .iter()
                .map(|entry| match &entry.operation {
                    Some(operation) => format!("{}.{operation}", entry.effect),
                    None => entry.effect.clone(),
                })
                .collect();
            label.push_str(&format!(" uses {}", named.join(", ")));
        }
        label.push_str(&format!(" -> {}", checked.types.bare(ret)));

        let parameters = ranges
            .into_iter()
            .map(|(start, end)| {
                Json::object(vec![(
                    "label",
                    Json::Array(vec![Json::number(start as i64), Json::number(end as i64)]),
                )])
            })
            .collect();

        Json::object(vec![
            (
                "signatures",
                Json::Array(vec![Json::object(vec![
                    ("label", Json::string(&label)),
                    ("parameters", Json::Array(parameters)),
                ])]),
            ),
            ("activeSignature", Json::number(0)),
            // Past the last parameter on a call with too many arguments. The
            // protocol says an out of range index is ignored, which is the
            // right answer: the extra argument is a mistake the checker
            // reports, and highlighting nothing is how this says it has
            // nothing left to offer.
            ("activeParameter", Json::number(active as i64)),
        ])
    }
}

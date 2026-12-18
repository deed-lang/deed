use super::paint::*;
use super::util::*;
use super::*;

impl Server {
    pub(super) fn document_symbol(&self, message: &Json) -> Json {
        let Some(uri) = text_document_uri(message) else {
            return Json::Null;
        };
        let Some(document) = self.documents.get(&uri) else {
            return Json::Null;
        };

        let mut sources = SourceMap::new();
        let file = sources.add(uri, document.text.clone());
        let lexed = deed_lexer::tokenize(file, &document.text);
        let parsed = deed_parser::parse(file, &lexed.tokens);

        let symbols = parsed
            .module
            .items
            .iter()
            .map(|item| self.symbol_of(document, item))
            .collect();
        Json::Array(symbols)
    }

    pub(super) fn symbol_of(&self, document: &Document, item: &Item) -> Json {
        match item {
            Item::Deprecate(decl) => self.symbol(
                document,
                &decl.old.name,
                kind::FIELD,
                decl.span,
                decl.old.span,
                Vec::new(),
            ),
            Item::Operator(decl) => self.symbol(
                document,
                decl.op.as_str(),
                kind::OPERATOR,
                decl.span,
                decl.op_span,
                Vec::new(),
            ),
            // The protocol has fewer kinds than this language has
            // declarations. A `type` is a named type with nothing to list
            // inside it, which is the closest thing to an interface the
            // protocol offers, and an `effect` is signatures with no bodies,
            // which is the other thing that word means. Sharing one is more
            // honest than picking a different icon for one of them because it
            // looks different.
            Item::TypeAlias(decl) => self.symbol(
                document,
                &decl.name.name,
                kind::INTERFACE,
                decl.span,
                decl.name.span,
                Vec::new(),
            ),
            Item::Record(decl) => self.symbol(
                document,
                &decl.name.name,
                kind::STRUCT,
                decl.span,
                decl.name.span,
                decl.fields
                    .iter()
                    .map(|field| {
                        self.symbol(
                            document,
                            &field.name.name,
                            kind::FIELD,
                            field.span,
                            field.name.span,
                            Vec::new(),
                        )
                    })
                    .collect(),
            ),
            Item::Choice(decl) => self.symbol(
                document,
                &decl.name.name,
                kind::ENUM,
                decl.span,
                decl.name.span,
                decl.variants
                    .iter()
                    .map(|variant| {
                        self.symbol(
                            document,
                            &variant.name.name,
                            kind::ENUM_MEMBER,
                            variant.span,
                            variant.name.span,
                            Vec::new(),
                        )
                    })
                    .collect(),
            ),
            Item::Effect(decl) => self.symbol(
                document,
                &decl.name.name,
                kind::INTERFACE,
                decl.span,
                decl.name.span,
                decl.operations
                    .iter()
                    .map(|operation| {
                        self.symbol(
                            document,
                            &operation.name.name,
                            kind::METHOD,
                            operation.span,
                            operation.name.span,
                            Vec::new(),
                        )
                    })
                    .collect(),
            ),
            // A handler is the one declaration with an implementation in it,
            // which is what a class is.
            Item::Handler(decl) => {
                let mut children: Vec<Json> = decl
                    .state
                    .iter()
                    .map(|field| {
                        self.symbol(
                            document,
                            &field.name.name,
                            kind::FIELD,
                            field.span,
                            field.name.span,
                            Vec::new(),
                        )
                    })
                    .collect();
                children.extend(decl.operations.iter().map(|operation| {
                    self.symbol(
                        document,
                        &operation.sig.name.name,
                        kind::METHOD,
                        operation.span,
                        operation.sig.name.span,
                        Vec::new(),
                    )
                }));
                self.symbol(
                    document,
                    &decl.name.name,
                    kind::CLASS,
                    decl.span,
                    decl.name.span,
                    children,
                )
            }
            Item::Function(decl) => self.symbol(
                document,
                &decl.sig.name.name,
                kind::FUNCTION,
                decl.span,
                decl.sig.name.span,
                Vec::new(),
            ),
            // Named by a string, so the name is quoted here too. An outline
            // that dropped the quotes would be showing a name nothing in the
            // file is spelled that way.
            Item::Test(decl) => self.symbol(
                document,
                &format!("test {:?}", decl.name),
                kind::FUNCTION,
                decl.span,
                decl.name_span,
                Vec::new(),
            ),
        }
    }

    /// What lines the editor can collapse in this file.
    ///
    /// Folding answers the same parse tree the outline reads, and a file that
    /// does not check still folds. Every declaration that has a body produces
    /// one range, and runs of consecutive `//` comments produce a second kind.
    ///
    /// The `endLine` is the last line kept inside the fold, which is the line
    /// before the closing `}` so that brace stays on screen when the body is
    /// collapsed.
    pub(super) fn folding_range(&self, message: &Json) -> Json {
        let Some(uri) = text_document_uri(message) else {
            return Json::Null;
        };
        let Some(document) = self.documents.get(&uri) else {
            return Json::Null;
        };

        let mut sources = SourceMap::new();
        let file = sources.add(uri, document.text.clone());
        let lexed = deed_lexer::tokenize(file, &document.text);
        let parsed = deed_parser::parse(file, &lexed.tokens);

        let mut ranges: Vec<Json> = Vec::new();

        for item in &parsed.module.items {
            item_folds(document, item, &mut ranges);
        }
        comment_folds(document, &lexed.trivia, &mut ranges);

        Json::Array(ranges)
    }

    /// What each token means, for an editor that colours from meaning.
    ///
    /// A TextMate grammar guesses from spelling; this is the compiler's own
    /// lexer, so the split between a keyword and a name cannot drift from the
    /// one the parser uses. What the lexer alone cannot say is what a name
    /// stands for, since `Console` and `console` are both an identifier to it,
    /// and that is what the resolver is asked: a name that resolves to a
    /// function is a function, one that resolves to a record is a type, and a
    /// name nothing resolved is a variable, which is what an editor shows for
    /// text somebody is still typing.
    ///
    /// A file that does not check still gets colour. The resolver's answers
    /// are read when there are any and skipped when there are not, rather than
    /// the whole request failing, because the moment a reader most wants
    /// colour is while the file is half-written.
    pub(super) fn semantic_tokens(&self, message: &Json) -> Json {
        let Some(uri) = text_document_uri(message) else {
            return Json::Null;
        };
        let Some(document) = self.documents.get(&uri) else {
            return Json::Null;
        };

        let mut sources = SourceMap::new();
        let file = sources.add(uri.clone(), document.text.clone());
        let lexed = deed_lexer::tokenize(file, &document.text);
        let checked = self.check_one(&uri);
        let resolutions = checked.as_ref().map(|one| &one.resolutions);

        let mut spans: Vec<(u32, u32, u32)> = Vec::new();
        for token in &lexed.tokens {
            let Some(kind) = token_type(token, resolutions) else {
                continue;
            };
            spans.push((token.span.start, token.span.end, kind));
        }
        for trivia in &lexed.trivia {
            spans.push((trivia.span.start, trivia.span.end, PAINT_COMMENT));
        }
        spans.sort_by_key(|(start, _, _)| *start);

        Json::object(vec![("data", Json::Array(encoded(document, &spans)))])
    }

    /// Which spans to select when the user asks to widen a selection.
    ///
    /// Reads the same parse tree as folding range, so a file that does not
    /// check still answers. Each position in `params.positions` gets one entry
    /// in the result, in the same order, innermost span first. Two positions
    /// that land in the same node produce the same chain; a position outside
    /// any item produces null for that entry.
    pub(super) fn selection_range(&self, message: &Json) -> Json {
        let Some(uri) = text_document_uri(message) else {
            return Json::Null;
        };
        let Some(document) = self.documents.get(&uri) else {
            return Json::Null;
        };

        let Some(positions) = message
            .at(&["params", "positions"])
            .and_then(Json::as_array)
            .filter(|a| !a.is_empty())
        else {
            return Json::Array(Vec::new());
        };

        let mut sources = SourceMap::new();
        let file = sources.add(uri, document.text.clone());
        let lexed = deed_lexer::tokenize(file, &document.text);
        let parsed = deed_parser::parse(file, &lexed.tokens);

        let result: Vec<Json> = positions
            .iter()
            .map(|pos| {
                let position = Position::new(
                    pos.at(&["line"]).and_then(Json::as_i64).unwrap_or(0) as u32,
                    pos.at(&["character"]).and_then(Json::as_i64).unwrap_or(0) as u32,
                );
                let offset = document.lines.offset(&document.text, position);
                let mut spans: Vec<Span> = Vec::new();
                for item in &parsed.module.items {
                    if item.span().contains(offset) {
                        collect_item_spans(offset, item, &mut spans);
                        break;
                    }
                }
                build_selection_chain(document, &spans)
            })
            .collect();

        Json::Array(result)
    }

    /// Every `use` path that names a file the editor can open.
    ///
    /// Go to definition answers about a name under the cursor. This answers
    /// about the module path itself: click `scratch/one` in
    /// `use scratch/one.{double}` and the file opens, without first landing
    /// on an imported name. A path that names a shipped module, or a module
    /// that is not in the workspace, is left alone, for the same reason go to
    /// definition does not invent a place to open for either of those.
    ///
    /// Reads the parse tree of this document only for the paths, then asks
    /// the workspace which of them have a URI. Checking still runs, because
    /// that is how a module's URI is known, but a file that does not check
    /// still gets links for the imports that resolve.
    pub(super) fn document_link(&self, message: &Json) -> Json {
        let Some(uri) = text_document_uri(message) else {
            return Json::Null;
        };
        let Some(document) = self.documents.get(&uri) else {
            return Json::Null;
        };

        let mut sources = SourceMap::new();
        let file = sources.add(uri.clone(), document.text.clone());
        let lexed = deed_lexer::tokenize(file, &document.text);
        let parsed = deed_parser::parse(file, &lexed.tokens);

        let (_, entries) = self.check_workspace();
        let mut links = Vec::new();
        for import in &parsed.module.uses {
            let path = import.path.to_string_path();
            let Some(target) = entries.iter().find_map(|entry| {
                let module = entry.checked.module.name.as_ref()?;
                if module.to_string_path() != path {
                    return None;
                }
                entry.uri.clone()
            }) else {
                continue;
            };
            links.push(Json::object(vec![
                ("range", self.range(document, import.path.span)),
                ("target", Json::string(target)),
            ]));
        }
        Json::Array(links)
    }

    /// Every declaration in the workspace whose name contains the query.
    ///
    /// The outline answers "what is in this file" and this answers "where is
    /// the thing I can only remember the name of", which is the question
    /// somebody has when they arrive in a workspace they did not write.
    ///
    /// Substring and case insensitive rather than fuzzy. An editor filters and
    /// ranks the answer again on its own terms, so a server that guessed at
    /// ranking would be guessing twice, and a substring is the one rule a
    /// person can predict without being told it.
    ///
    /// An empty query is every declaration. That is what an editor sends when
    /// the box is first opened, and answering it is how the list appears
    /// before anything is typed.
    pub(super) fn workspace_symbol(&self, message: &Json) -> Json {
        let query = message
            .at(&["params", "query"])
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_lowercase();

        let (sources, entries) = self.check_workspace();
        let mut symbols = Vec::new();

        for entry in &entries {
            // A module that ships inside the compiler is not somewhere this
            // workspace can be navigated to, so it is not in the box that
            // exists to navigate one.
            let Some(uri) = &entry.uri else {
                continue;
            };
            let text = sources.file(entry.checked.file).text();
            let container = entry
                .checked
                .module
                .name
                .as_ref()
                .map(|path| path.to_string_path());

            for (_, data) in entry.checked.resolutions.defs() {
                // A parameter or a `let` cannot be named from outside the
                // function that has it, so it is not something to jump to
                // across a workspace. An empty span is a name the compiler
                // supplied rather than one somebody wrote.
                if !declares(data.kind) || data.span.is_empty() {
                    continue;
                }
                if !data.name.to_lowercase().contains(&query) {
                    continue;
                }

                let mut fields = vec![
                    ("name", Json::string(&data.name)),
                    ("kind", Json::number(kind_of(data.kind))),
                    (
                        "location",
                        Json::object(vec![
                            ("uri", Json::string(uri)),
                            ("range", range_in(text, data.span)),
                        ]),
                    ),
                ];
                if let Some(container) = &container {
                    fields.push(("containerName", Json::string(container)));
                }
                symbols.push((data.name.to_string(), uri.clone(), Json::object(fields)));
            }
        }

        // By name, then by where it is, so that two files declaring the same
        // name come back in an order that does not move between calls.
        symbols.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
        Json::Array(symbols.into_iter().map(|(_, _, symbol)| symbol).collect())
    }

    pub(super) fn symbol(
        &self,
        document: &Document,
        name: &str,
        kind: i64,
        span: Span,
        selection: Span,
        children: Vec<Json>,
    ) -> Json {
        Json::object(vec![
            ("name", Json::string(name)),
            ("kind", Json::number(kind)),
            ("range", self.range(document, span)),
            ("selectionRange", self.range(document, selection)),
            ("children", Json::Array(children)),
        ])
    }
}

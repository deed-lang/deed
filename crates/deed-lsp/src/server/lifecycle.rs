use super::names::*;
use super::util::*;
use super::*;

impl Server {
    pub fn new() -> Self {
        Self::default()
    }

    /// Handles one message, and says what to send and whether to carry on.
    pub fn handle(&mut self, message: &Json) -> (Vec<Json>, Next) {
        let method = message.at(&["method"]).and_then(Json::as_str);
        let id = message.at(&["id"]).filter(|id| !id.is_null()).cloned();

        match (method, id) {
            (Some("exit"), _) => (Vec::new(), Next::Stop),
            (Some(method), Some(id)) => (vec![self.request(method, &id, message)], Next::Continue),
            (Some(method), None) => (self.notification(method, message), Next::Continue),
            // A response to something this server asked for. It asks for
            // nothing, so there is nothing this could be an answer to.
            (None, _) => (Vec::new(), Next::Continue),
        }
    }

    pub(super) fn request(&mut self, method: &str, id: &Json, message: &Json) -> Json {
        // Everything except `initialize` has to wait for it, and everything
        // after `shutdown` is refused. Without this a server answers questions
        // about state the editor has already torn down.
        if method != "initialize" && !self.initialized {
            return error(id, INVALID_REQUEST, "the server has not been initialized");
        }
        if self.shutting_down {
            return error(id, INVALID_REQUEST, "the server is shutting down");
        }

        match method {
            "initialize" => {
                if self.initialized {
                    return error(
                        id,
                        INVALID_REQUEST,
                        "the server has already been initialized",
                    );
                }
                self.initialized = true;
                self.workspace = Workspace::from_initialize(message);
                result(id, initialize_result())
            }
            "shutdown" => {
                self.shutting_down = true;
                result(id, Json::Null)
            }
            "textDocument/hover" => result(id, self.hover(message)),
            "textDocument/inlayHint" => result(id, self.inlay_hint(message)),
            "textDocument/definition" => result(id, self.definition(message)),
            "textDocument/typeDefinition" => result(id, self.type_definition(message)),
            "textDocument/implementation" => result(id, self.implementation(message)),
            "textDocument/references" => result(id, self.references(message)),
            "textDocument/documentHighlight" => result(id, self.document_highlight(message)),
            "textDocument/prepareRename" => result(id, self.prepare_rename(message)),
            // Answers with the whole response rather than a value, because
            // refusing a rename has to be an error: an editor told "here is an
            // edit with nothing in it" reports success and changes nothing.
            "textDocument/rename" => self.rename(id, message),
            "textDocument/formatting" => result(id, self.formatting(message)),
            "textDocument/codeAction" => result(id, self.code_action(message)),
            "textDocument/documentSymbol" => result(id, self.document_symbol(message)),
            "textDocument/foldingRange" => result(id, self.folding_range(message)),
            "textDocument/semanticTokens/full" => result(id, self.semantic_tokens(message)),
            "textDocument/selectionRange" => result(id, self.selection_range(message)),
            "textDocument/documentLink" => result(id, self.document_link(message)),
            "textDocument/signatureHelp" => result(id, self.signature_help(message)),
            "workspace/symbol" => result(id, self.workspace_symbol(message)),
            "textDocument/completion" => result(id, self.completion(message)),
            _ => error(
                id,
                METHOD_NOT_FOUND,
                &format!("`{method}` is not something this server does"),
            ),
        }
    }

    /// The document a request is about, the byte offset it points at, and what
    /// the compiler makes of it.
    pub(super) fn locate(&self, message: &Json) -> Option<(&Document, u32, Checked)> {
        let uri = text_document_uri(message)?;
        let document = self.documents.get(&uri)?;
        let position = position_of(message)?;
        let offset = document.lines.offset(&document.text, position);
        Some((document, offset, self.check_one(&uri)?))
    }

    pub(super) fn notification(&mut self, method: &str, message: &Json) -> Vec<Json> {
        match method {
            "textDocument/didOpen" => {
                let Some(uri) = text_document_uri(message) else {
                    return Vec::new();
                };
                let text = message
                    .at(&["params", "textDocument", "text"])
                    .and_then(Json::as_str)
                    .unwrap_or_default()
                    .to_string();
                self.documents.insert(uri.clone(), Document::new(text));
                self.published()
            }
            "textDocument/didChange" => {
                let Some(uri) = text_document_uri(message) else {
                    return Vec::new();
                };
                // Full sync only. Incremental sync is an optimisation, and an
                // optimisation that can desynchronise the server from the file
                // on disk is not one to take before it is measured.
                let Some(text) = message
                    .at(&["params", "contentChanges"])
                    .and_then(Json::as_array)
                    .and_then(|changes| changes.last())
                    .and_then(|change| change.get("text"))
                    .and_then(Json::as_str)
                else {
                    return Vec::new();
                };
                self.documents
                    .insert(uri.clone(), Document::new(text.to_string()));
                self.published()
            }
            "textDocument/didClose" => {
                let Some(uri) = text_document_uri(message) else {
                    return Vec::new();
                };
                self.documents.remove(&uri);
                // An empty list, not silence. A closed file whose squiggles
                // stayed behind is a file the editor keeps complaining about
                // forever.
                let mut sent = vec![publish(&uri, Vec::new())];
                // What is left may say something different now: the file on
                // disk takes over from the buffer that just went away.
                sent.extend(self.published());
                sent
            }
            _ => Vec::new(),
        }
    }

    /// Diagnostics for every open document.
    ///
    /// All of them, not just the one being typed in. A change in one file
    /// changes what another says: adding an export fixes an import somewhere
    /// else and removing one breaks it, and squiggles left describing a
    /// version of the workspace that no longer exists are worse than none.
    ///
    /// Only the open ones. A closed file's problems belong in the panel of a
    /// tool that was asked about the whole project, and an editor given
    /// diagnostics for a document it never opened has nowhere obvious to put
    /// them and no event that clears them.
    pub(super) fn published(&self) -> Vec<Json> {
        let (sources, entries) = self.check_workspace();
        self.publish_all(&sources, &entries)
    }

    /// The messages for a set of already checked entries.
    ///
    /// Split out from [`Self::published`] so that a test can hand it an entry
    /// with a problem in it. Nothing that ships inside the compiler fails to
    /// check today, and waiting for the day one does is not a test.
    pub(super) fn publish_all(&self, sources: &SourceMap, entries: &[Entry]) -> Vec<Json> {
        let elsewhere = reachable(sources, entries);
        entries
            .iter()
            .filter_map(|entry| {
                // A module that ships inside the compiler has no URI, so it
                // never gets past here. That is the answer to what happens
                // when one of them fails to check: nothing is said to the
                // person. It is not their file, they cannot open it and they
                // cannot fix it, and a squiggle they can do nothing about on a
                // document they never opened is worse than none. A shipped
                // module that stops checking is a broken compiler, and
                // `crates/deed-driver/tests/shipped.rs` is what fails then.
                let uri = entry.uri.as_ref()?;
                let document = self.documents.get(uri)?;
                let reported = entry
                    .checked
                    .diagnostics
                    .iter()
                    .map(|diagnostic| self.render(document, diagnostic, uri, &elsewhere))
                    .collect();
                Some(publish(uri, reported))
            })
            .collect()
    }

    /// Checks every open document together with the rest of the workspace.
    ///
    /// One pass rather than one per document. They are all in the same set of
    /// files, so checking them separately would be the same work several times
    /// over and could produce two answers that disagree about the same import.
    ///
    /// An open document's text comes from the editor rather than from disk,
    /// because the buffer is what the person is looking at and the file behind
    /// it may not have been saved.
    ///
    /// The modules that ship inside the compiler go on the end, after every
    /// file the person could open has been offered, so their own
    /// `std/string.deed` still wins. That is the command line tool's rule and
    /// literally its code: `deed check` accepted `use std/list` on three files
    /// in this repository while the editor put `DEED3007` under the same line,
    /// because this used to be the set of files nobody had told about them.
    ///
    /// The [`SourceMap`] comes back with the results because a question about
    /// one file can be answered in another, and turning a span in that other
    /// file into a range needs its text.
    pub(super) fn check_workspace(&self) -> (SourceMap, Vec<Entry>) {
        // Held before anything is checked, because which modules ship inside
        // the compiler is a question about all of them at once.
        let mut pending: Vec<(String, Option<String>, String)> = Vec::new();
        let mut open: Vec<Option<PathBuf>> = Vec::new();

        for (uri, document) in &self.documents {
            pending.push((uri.clone(), Some(uri.clone()), document.text.clone()));
            open.push(uri::to_path(uri).map(|path| canonical(&path)));
        }

        for path in self.workspace.files() {
            // Compared in canonical form, because the same file arrives from
            // two directions and they differ on Windows. Named in the form the
            // walk produced, because that is the form the editor gave us the
            // folder in, and a canonical path on Windows is a verbatim one
            // that no editor recognises.
            if open
                .iter()
                .any(|other| other.as_ref() == Some(&canonical(&path)))
            {
                continue;
            }
            // A file that cannot be read is not a reason to stop saying
            // anything about the one on the screen.
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            pending.push((
                path.display().to_string(),
                Some(uri::from_path(&path)),
                text,
            ));
        }

        for module in {
            // One resolution rule, shared with `deed check` and future
            // dependency resolution. The language server passes `|_| None`
            // because the whole workspace is already in `pending`: it cannot
            // fetch missing modules without blocking a keystroke on the
            // network, and it does not try. A module that is neither in the
            // workspace nor shipped is left for the resolver to report.
            let (_, shipped) = deed_driver::resolve_inputs(
                pending.iter().map(|(_, _, text)| text.as_str()),
                |_| None,
            );
            shipped
        } {
            let Some(text) = deed_driver::shipped_source(module) else {
                continue;
            };
            pending.push((format!("<shipped>/{module}.deed"), None, text.to_string()));
        }

        let mut sources = SourceMap::new();
        let mut ids = Vec::new();
        let mut uris = Vec::new();
        for (name, uri, text) in pending {
            ids.push(sources.add(name, text));
            uris.push(uri);
        }

        let entries = uris
            .into_iter()
            .zip(deed_driver::check_all(&sources, &ids))
            .map(|(uri, checked)| Entry { uri, checked })
            .collect();

        (sources, entries)
    }

    /// The same, for one document.
    pub(super) fn check_one(&self, uri: &str) -> Option<Checked> {
        let (_, checked) = self.check_workspace();
        checked
            .into_iter()
            .find(|entry| entry.uri.as_deref() == Some(uri))
            .map(|entry| entry.checked)
    }

    /// One diagnostic, as the protocol wants it.
    ///
    /// `elsewhere` is every file the editor could be sent to, so that a
    /// secondary label about another one lands there instead of being dropped
    /// or, worse, drawn over whatever sits at those byte offsets in this
    /// document. A module that ships inside the compiler is not in that list
    /// and its labels are left out, for the same reason nothing else leads
    /// into one: there is no file to open.
    pub(super) fn render(
        &self,
        document: &Document,
        diagnostic: &Diagnostic,
        uri: &str,
        elsewhere: &[(FileId, &str, &str)],
    ) -> Json {
        let mut message = diagnostic.message.clone();
        // The notes are where a diagnostic explains itself, and a hover that
        // dropped them would be a worse version of the terminal output.
        for note in &diagnostic.notes {
            message.push_str("\n\nnote: ");
            message.push_str(note);
        }

        let related: Vec<Json> = diagnostic
            .secondary
            .iter()
            .filter_map(|label| {
                let location = match label.file {
                    Some(other) if other != diagnostic.file => {
                        let (_, other_uri, text) =
                            elsewhere.iter().find(|(id, _, _)| *id == other)?;
                        Json::object(vec![
                            ("uri", Json::string(*other_uri)),
                            ("range", range_in(text, label.span)),
                        ])
                    }
                    _ => Json::object(vec![
                        ("uri", Json::string(uri)),
                        ("range", self.range(document, label.span)),
                    ]),
                };
                Some(Json::object(vec![
                    ("location", location),
                    ("message", Json::string(&label.message)),
                ]))
            })
            .collect();

        Json::object(vec![
            ("range", self.range(document, diagnostic.primary.span)),
            (
                "severity",
                Json::number(match diagnostic.severity {
                    Severity::Error => 1,
                    Severity::Warning => 2,
                }),
            ),
            ("code", Json::string(diagnostic.code)),
            ("source", Json::string("deed")),
            ("message", Json::string(message)),
            ("relatedInformation", Json::Array(related)),
        ])
    }

    pub(super) fn range(&self, document: &Document, span: Span) -> Json {
        let start = document.lines.position(&document.text, span.start);
        let end = document.lines.position(&document.text, span.end);
        Json::object(vec![("start", position(start)), ("end", position(end))])
    }
}

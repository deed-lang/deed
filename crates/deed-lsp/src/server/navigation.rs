use super::names::*;
use super::util::*;
use super::*;

impl Server {
    /// Where the name under the cursor was declared.
    ///
    /// An imported name leads to the file that declares it rather than to the
    /// `use` that brought it in. Nothing carries a `DefId` across the
    /// boundary to do that, because a `DefId` is an index into one module's
    /// table and means nothing outside it. What crosses is what already
    /// crosses everywhere else in this compiler: the module path and the name.
    ///
    /// A cursor on the path itself (`scratch/one` in `use scratch/one.{double}`)
    /// is the same question with no name on it. [`Self::document_link`] answers
    /// that for a click on the underline; go to definition is what most editors
    /// fire on Ctrl-click, so the path has to answer here too. A shipped module
    /// still has no file to open.
    pub(super) fn definition(&self, message: &Json) -> Json {
        let Some((document, offset, checked)) = self.locate(message) else {
            return Json::Null;
        };

        if let Some((_, def)) = narrowest_name(&checked, offset) {
            let data = checked.resolutions.def(def);
            if data.kind == DefKind::Import
                && let Some(location) = self.imported_definition(&checked, def)
            {
                return location;
            }
            if matches!(data.kind, DefKind::Variant | DefKind::EffectOp)
                && let Some(parent) = data.parent
                && let Some(location) =
                    self.imported_member_definition(&checked, parent, &data.name, data.kind)
            {
                return location;
            }

            let declared = checked.resolutions.def(def).span;
            // Builtins are declared nowhere. There is no file to open and no line
            // to jump to, and inventing one would land the cursor on whatever
            // happens to be at the top of the file.
            if declared.is_empty() {
                return Json::Null;
            }

            let uri = text_document_uri(message).unwrap_or_default();
            return Json::object(vec![
                ("uri", Json::string(uri)),
                ("range", self.range(document, declared)),
            ]);
        }

        // No resolved name under the cursor. The path of a `use` is not a
        // name in the resolution table (it names a module, not a definition),
        // so the walk above never sees it. Open the file that module is.
        self.definition_of_use_path(&checked, offset)
            .unwrap_or(Json::Null)
    }

    /// Where the type of the name under the cursor was declared.
    ///
    /// Go to definition on a variant lands on the variant. This lands on the
    /// choice that owns it. Same for an effect operation and its effect. Those
    /// are the two kinds the resolver already threads a parent through; nothing
    /// else in this language has a type declaration separate from its name.
    ///
    /// An imported variant is the same question on the other side of a `use`:
    /// the parent is either the imported choice (for `Color.Rgb`) or the choice
    /// that exported the variant (for a bare `use other.{Rgb}`). Both land in
    /// the file that declares the type, which is what go-to-definition already
    /// does for the name itself.
    ///
    /// `null` when the name has no parent type, which is most names and is not
    /// an error.
    pub(super) fn type_definition(&self, message: &Json) -> Json {
        let Some((document, offset, checked)) = self.locate(message) else {
            return Json::Null;
        };
        let Some((_, def)) = narrowest_name(&checked, offset) else {
            return Json::Null;
        };
        let data = checked.resolutions.def(def);
        match data.kind {
            DefKind::Variant | DefKind::EffectOp => {
                let Some(parent) = data.parent else {
                    return Json::Null;
                };
                // `Color.Rgb` when `Color` came from another file: the parent
                // is the import, and the choice lives in that file.
                if checked.resolutions.def(parent).kind == DefKind::Import {
                    return self
                        .imported_definition(&checked, parent)
                        .unwrap_or(Json::Null);
                }
                let declared = checked.resolutions.def(parent).span;
                if declared.is_empty() {
                    return Json::Null;
                }
                let uri = text_document_uri(message).unwrap_or_default();
                Json::object(vec![
                    ("uri", Json::string(uri)),
                    ("range", self.range(document, declared)),
                ])
            }
            // A bare imported variant (`use other.{Rgb}`). The import has no
            // parent edge; the choice is whatever owns the variant on the
            // other side.
            DefKind::Import => self
                .imported_type_definition(&checked, def)
                .unwrap_or(Json::Null),
            _ => Json::Null,
        }
    }

    /// The choice (or effect) that owns an imported variant, in the file that
    /// declares it.
    ///
    /// Only variants travel as their own import today. Effect operations stay
    /// behind the effect name (`Log.note`), which is the parent path above.
    pub(super) fn imported_type_definition(&self, from: &Checked, def: DefId) -> Option<Json> {
        let export = from.resolutions.import(def)?;
        if export.kind != ExportKind::Variant {
            return None;
        }
        let module = from.resolutions.import_module(def)?.to_string();
        let name = from.resolutions.def(def).name.clone();

        let (sources, entries) = self.check_workspace();
        let entry = entries.iter().find(|entry| {
            entry
                .checked
                .module
                .name
                .as_ref()
                .is_some_and(|path| path.to_string_path() == module)
        })?;

        let (variant, _) = entry.checked.resolutions.defs().find(|(_, data)| {
            data.name == name && data.kind == DefKind::Variant && !data.span.is_empty()
        })?;
        let parent = entry.checked.resolutions.def(variant).parent?;
        let declared = entry.checked.resolutions.def(parent).span;
        if declared.is_empty() {
            return None;
        }
        let uri = entry.uri.as_ref()?;
        let text = sources.file(entry.checked.file).text();
        Some(Json::object(vec![
            ("uri", Json::string(uri)),
            ("range", range_in(text, declared)),
        ]))
    }

    /// Handlers that implement the effect under the cursor.
    ///
    /// Go to definition on an effect lands on the effect. This lands on every
    /// handler that claims it, which is the question "where is this done".
    /// A handler is found by walking the parse tree of each workspace file and
    /// matching the name after `implements`; the resolver does not thread that
    /// edge the other way.
    ///
    /// Asked of a name that is not an effect, the answer is empty: no handler
    /// writes `implements f` for a function `f`. An empty array rather than
    /// `null`, because "none" is an honest answer and `null` looks like a
    /// protocol failure.
    pub(super) fn implementation(&self, message: &Json) -> Json {
        let Some((_, offset, checked)) = self.locate(message) else {
            return Json::Array(Vec::new());
        };
        let Some((_, def)) = narrowest_name(&checked, offset) else {
            return Json::Array(Vec::new());
        };
        // An effect is identified by the module that declared it and its name,
        // not by its spelling at the use site: two modules can each declare
        // `Tick`, and handlers for one are not implementations of the other.
        let Some(target) = effect_identity(&checked, def) else {
            return Json::Array(Vec::new());
        };

        let (sources, entries) = self.check_workspace();
        let mut locations = Vec::new();
        for entry in &entries {
            let Some(uri) = &entry.uri else {
                continue;
            };
            for item in &entry.checked.module.items {
                let Item::Handler(handler) = item else {
                    continue;
                };
                let Some(handler_effect) =
                    entry.checked.resolutions.resolution(handler.effect.span)
                else {
                    continue;
                };
                if effect_identity(&entry.checked, handler_effect).as_ref() != Some(&target) {
                    continue;
                }
                let text = sources.file(entry.checked.file).text();
                locations.push(Json::object(vec![
                    ("uri", Json::string(uri)),
                    ("range", range_in(text, handler.name.span)),
                ]));
            }
        }
        Json::Array(locations)
    }

    /// The file a `use` path names, when the cursor is on that path.
    ///
    /// `None` when the offset is not on a path, the module is not in the
    /// workspace, or the module ships inside the compiler (no URI). Matching
    /// [`Self::document_link`]: same target, same silence for shipped modules.
    pub(super) fn definition_of_use_path(&self, checked: &Checked, offset: u32) -> Option<Json> {
        let import = checked
            .module
            .uses
            .iter()
            .find(|import| import.path.span.contains(offset))?;
        let path = import.path.to_string_path();
        let (sources, entries) = self.check_workspace();
        let entry = entries.iter().find(|entry| {
            entry
                .checked
                .module
                .name
                .as_ref()
                .is_some_and(|name| name.to_string_path() == path)
        })?;
        let uri = entry.uri.as_ref()?;
        // Land on the module line when there is one, otherwise the top of the
        // file. Opening the file is the point; the exact range is a courtesy.
        let target = entry
            .checked
            .module
            .name
            .as_ref()
            .map(|name| name.span)
            .filter(|span| !span.is_empty())
            .unwrap_or_else(|| Span::at(0));
        let text = sources.file(entry.checked.file).text();
        Some(Json::object(vec![
            ("uri", Json::string(uri)),
            ("range", range_in(text, target)),
        ]))
    }

    /// Where a qualified member of an imported choice or effect was declared.
    ///
    /// `Color.Rgb` and `Log.note` get a per-module definition at their first
    /// mention in the importing file, whose parent is the import. That
    /// synthesized span is not the declaration: the declaration lives in the
    /// module the parent import names, under an owner of the right kind.
    pub(super) fn imported_member_definition(
        &self,
        from: &Checked,
        parent: DefId,
        name: &str,
        kind: DefKind,
    ) -> Option<Json> {
        let module = from.resolutions.import_module(parent)?.to_string();
        let owner_kind = match kind {
            DefKind::Variant => DefKind::Choice,
            DefKind::EffectOp => DefKind::Effect,
            _ => return None,
        };

        let (sources, entries) = self.check_workspace();
        let entry = entries.iter().find(|entry| {
            entry
                .checked
                .module
                .name
                .as_ref()
                .is_some_and(|path| path.to_string_path() == module)
        })?;
        let owner_name = from.resolutions.def(parent).name.as_str();
        let (_, declared) = entry.checked.resolutions.defs().find(|(_, data)| {
            data.name == name
                && data.kind == kind
                && !data.span.is_empty()
                && data.parent.is_some_and(|owner| {
                    let owner = entry.checked.resolutions.def(owner);
                    owner.kind == owner_kind && owner.name == owner_name
                })
        })?;

        let uri = entry.uri.as_ref()?;
        let text = sources.file(entry.checked.file).text();
        Some(Json::object(vec![
            ("uri", Json::string(uri)),
            ("range", range_in(text, declared.span)),
        ]))
    }

    /// Where an imported name was declared, in the file that declares it.
    ///
    /// `None` when the module is not in the workspace, or does not declare the
    /// name, both of which are already errors the editor is showing. Falling
    /// back to the `use` line is better than answering nothing: it is where a
    /// reader can see what was imported and what the other file is called.
    pub(super) fn imported_definition(&self, from: &Checked, def: DefId) -> Option<Json> {
        let module = from.resolutions.import_module(def)?.to_string();
        let name = from.resolutions.def(def).name.clone();

        let (sources, entries) = self.check_workspace();
        let entry = entries.iter().find(|entry| {
            entry
                .checked
                .module
                .name
                .as_ref()
                .is_some_and(|path| path.to_string_path() == module)
        })?;

        // Looked up by name in the other module's own table, which is the same
        // identity an export travels under. Only declarations: a `let` in some
        // function body may share the name and is not what was imported.
        let (_, declared) =
            entry.checked.resolutions.defs().find(|(_, data)| {
                data.name == name && declares(data.kind) && !data.span.is_empty()
            })?;

        // A module that ships inside the compiler is not a place to go. There
        // is no file to open, so the answer is the one for a module that is
        // not there at all: the `use` line, where a reader can at least see
        // what was imported and what it came from.
        let uri = entry.uri.as_ref()?;
        let text = sources.file(entry.checked.file).text();
        Some(Json::object(vec![
            ("uri", Json::string(uri)),
            ("range", range_in(text, declared.span)),
        ]))
    }

    /// Every place a name is used, across the workspace.
    ///
    /// The list rename edits, as a list. Sharing the walk rather than writing
    /// it twice is the point: two implementations of "everywhere this name is
    /// written" would agree today and stop agreeing on whichever file nobody
    /// tested.
    pub(super) fn references(&self, message: &Json) -> Json {
        let wanted = message
            .at(&["params", "context", "includeDeclaration"])
            .map(|value| value == &Json::Bool(true))
            .unwrap_or(true);

        let Some((sources, found)) = self.occurrences(message, wanted) else {
            return Json::Array(Vec::new());
        };

        Json::Array(
            found
                .iter()
                .flat_map(|file| {
                    let text = sources.file(file.file).text();
                    file.spans.iter().map(move |span| {
                        Json::object(vec![
                            ("uri", Json::string(&file.uri)),
                            ("range", range_in(text, *span)),
                        ])
                    })
                })
                .collect(),
        )
    }

    /// Every place the name under the cursor is written in this file.
    ///
    /// The one-file version of `references`: the same walk through `occurrences`,
    /// stopped at the document being painted. An editor asks this on every cursor
    /// move to highlight the other mentions of the name the cursor is on.
    ///
    /// Kind 1 (Text) for every occurrence. The resolver does not record which
    /// occurrences are assignments, so claiming 2 (Read) or 3 (Write) would
    /// invent a distinction the data does not support.
    ///
    /// An empty array when the cursor is on nothing. An editor handed `null`
    /// here logs a protocol failure on every keystroke.
    pub(super) fn document_highlight(&self, message: &Json) -> Json {
        let Some(uri) = text_document_uri(message) else {
            return Json::Array(Vec::new());
        };
        let Some(document) = self.documents.get(&uri) else {
            return Json::Array(Vec::new());
        };
        // Always include the declaration: a cursor on a use expects the
        // declaration lit up too, which is what `prepareRename` already treats
        // as one thing.
        if let Some((_, found)) = self.occurrences(message, true) {
            // Only the file the editor is painting, which is what separates this
            // from `references`.
            if let Some(here) = found.iter().find(|f| f.uri == uri) {
                return Json::Array(
                    here.spans
                        .iter()
                        .map(|span| {
                            Json::object(vec![
                                ("range", self.range(document, *span)),
                                // 1 is Text. The resolver does not record which
                                // occurrences are assignments, so 2 (Read) and 3
                                // (Write) would invent a distinction the data does
                                // not support.
                                ("kind", Json::number(1)),
                            ])
                        })
                        .collect(),
                );
            }
        }

        // A `use` path is not a resolved name. Hover and go to definition already
        // answer about it; without this the path goes dark under the cursor even
        // though it is the thing documentLink underlines. Every `use` of the
        // same module path in this file lights up together.
        if let Some(checked) = self.check_one(&uri)
            && let Some(position) = position_of(message)
        {
            let offset = document.lines.offset(&document.text, position);
            if let Some(import) = checked
                .module
                .uses
                .iter()
                .find(|import| import.path.span.contains(offset))
            {
                let wanted = import.path.to_string_path();
                let spans: Vec<Span> = checked
                    .module
                    .uses
                    .iter()
                    .filter(|other| other.path.to_string_path() == wanted)
                    .map(|other| other.path.span)
                    .collect();
                if !spans.is_empty() {
                    return Json::Array(
                        spans
                            .iter()
                            .map(|span| {
                                Json::object(vec![
                                    ("range", self.range(document, *span)),
                                    ("kind", Json::number(1)),
                                ])
                            })
                            .collect(),
                    );
                }
            }
        }

        Json::Array(Vec::new())
    }

    /// Every place the name under the cursor is written, across the workspace.
    ///
    /// Two questions wearing one name. A parameter or a `let` cannot leave the
    /// module that declared it, so the answer is every span in this file that
    /// resolves to that one definition, and it is exact. A declaration another
    /// module can import has no single definition to compare against, because
    /// a `DefId` is an index into one module's table, so the answer is
    /// assembled the same way go to definition crosses the boundary: by the
    /// module path and the name.
    ///
    /// `None` when the question has no answer at all, which is a different
    /// thing from an answer with nothing in it and is what lets rename refuse
    /// rather than quietly do nothing.
    pub(super) fn occurrences(
        &self,
        message: &Json,
        include_declaration: bool,
    ) -> Option<(SourceMap, Vec<Found>)> {
        let (_, offset, checked) = self.locate(message)?;
        let (_, def) = narrowest_name(&checked, offset)?;

        let data = checked.resolutions.def(def);
        // Declared nowhere and used everywhere. Listing every mention of
        // `length` in a workspace is not an answer to any question somebody
        // was asking, and renaming one is not a thing this workspace can do.
        if data.kind == DefKind::Builtin {
            return None;
        }

        let name = data.name.clone();
        let here = checked
            .module
            .name
            .as_ref()
            .map(|path| path.to_string_path());
        let home = match data.kind {
            DefKind::Import => checked.resolutions.import_module(def).map(str::to_string),
            // A declaration another module could import. A file with no
            // `module` line cannot be imported, so it has no name to be known
            // by and the question stays local.
            kind if declares(kind) => here,
            // A parameter, a `let`, a `state` field. It cannot be named
            // anywhere else, so nothing outside this module can be an answer.
            _ => None,
        };

        let (sources, entries) = self.check_workspace();
        let mut found = Vec::new();

        for entry in &entries {
            // A module that ships inside the compiler is not a place. Nothing
            // written in it is somewhere to jump to, and nothing written in it
            // is this workspace's to rewrite: renaming an export of
            // `std/list` here would edit the caller and leave the declaration
            // alone, in a file that is inside the binary.
            let Some(uri) = &entry.uri else {
                continue;
            };
            let here = entry
                .checked
                .module
                .name
                .as_ref()
                .map(|path| path.to_string_path());

            // Which definition in this file the question is about, if any.
            let local = match &home {
                // Not exportable, so only the file it was asked from can hold
                // an answer, and the definition is the one already in hand.
                None => (*uri == text_document_uri(message).unwrap_or_default()).then_some(def),
                Some(home) if here.as_deref() == Some(home.as_str()) => entry
                    .checked
                    .resolutions
                    .defs()
                    .find(|(_, data)| data.name == name && declares(data.kind))
                    .map(|(id, _)| id),
                // Somewhere else: the `use` that brought the name in, if it
                // brought this one in and not another module's name of the
                // same spelling.
                Some(home) => entry
                    .checked
                    .resolutions
                    .defs()
                    .find(|(id, data)| {
                        data.kind == DefKind::Import
                            && data.name == name
                            && entry.checked.resolutions.import_module(*id) == Some(home.as_str())
                    })
                    .map(|(id, _)| id),
            };
            let Some(local) = local else {
                continue;
            };

            let declared = entry.checked.resolutions.def(local).span;
            let mut spans: Vec<Span> = entry
                .checked
                .resolutions
                .names()
                .filter(|(span, id)| *id == local && *span != declared)
                .map(|(span, _)| span)
                .collect();
            if include_declaration && !declared.is_empty() {
                spans.push(declared);
            }
            // Source order, so an editor's list reads down the file rather
            // than in whatever order a hash map handed things back.
            spans.sort_by_key(|span| (span.start, span.end));

            if !spans.is_empty() {
                found.push(Found {
                    uri: uri.clone(),
                    file: entry.checked.file,
                    spans,
                });
            }
        }

        Some((sources, found))
    }
}

use super::util::*;
use super::*;

impl Server {
    /// What could be written where the cursor is.
    ///
    /// Every other question this server answers is about a name that already
    /// exists. This one is about one that does not yet, and the document does
    /// not parse while somebody is typing into it, so the honest thing is to
    /// answer a narrower question: what is in scope here.
    ///
    /// Three shapes, and between them they are most of the value:
    ///
    /// - after a `.`, the fields of whatever is to the left of it
    /// - inside `use a/b.{ }`, what that module exports
    /// - anywhere else, what this file declared, what it imported, and the
    ///   prelude
    ///
    /// Nothing here inserts anything but a name. No snippets, no argument
    /// placeholders, no auto-import. Each of those is a decision about what
    /// somebody meant, and this server has been getting by on answering only
    /// what it was asked.
    pub(super) fn completion(&self, message: &Json) -> Json {
        let Some(uri) = text_document_uri(message) else {
            return Json::Array(Vec::new());
        };
        let Some(document) = self.documents.get(&uri) else {
            return Json::Array(Vec::new());
        };
        let Some(position) = position_of(message) else {
            return Json::Array(Vec::new());
        };
        let offset = document.lines.offset(&document.text, position) as usize;
        let before = &document.text[..offset.min(document.text.len())];

        // A `use` line is answered from the exporting module rather than from
        // this one, so it takes the workspace path rather than the single file
        // one below. It needs no types, only the other module's names, but the
        // way to reach another module's names is the check that produced them.
        if let Some(module) = importing_from(before) {
            return self.exported_names(&module);
        }

        let Some(checked) = self.check_one(&uri) else {
            return Json::Array(Vec::new());
        };

        match receiver_of(before) {
            Some(receiver) => self.fields_of(&checked, receiver),
            None => self.names_in_scope(&checked, offset as u32),
        }
    }

    /// The fields of whatever ends at `receiver`.
    ///
    /// The receiver's type is what a hover already answers, so this is the
    /// hover machinery with a different question at the end.
    pub(super) fn fields_of(&self, checked: &Checked, receiver: u32) -> Json {
        let Some((_, ty)) = checked.types.at(receiver) else {
            return Json::Array(Vec::new());
        };

        let mut items = Vec::new();
        for (name, described) in checked.types.members_of(ty) {
            items.push(item(&name, FIELD, &described));
        }
        Json::Array(items)
    }

    /// What the module at `path` offers, for a `use` line.
    ///
    /// The one place a name has to match another file exactly, and so the one
    /// most likely to be wrong when it is typed by hand.
    ///
    /// This is the most expensive completion there is, because the names it
    /// wants belong to another file and the way to have them is to have checked
    /// it. Reading them out of that file's text instead is what this used to
    /// do, and it meant a second, worse answer to the question `check_all`
    /// already answers.
    pub(super) fn exported_names(&self, path: &str) -> Json {
        let (_, entries) = self.check_workspace();
        let Some(entry) = entries.iter().find(|entry| {
            entry
                .checked
                .module
                .name
                .as_ref()
                .is_some_and(|name| name.to_string_path() == path)
        }) else {
            return Json::Array(Vec::new());
        };

        let mut items = Vec::new();
        for (_, data) in entry.checked.resolutions.defs() {
            if !declares(data.kind) || data.span.is_empty() {
                continue;
            }
            items.push(item(&data.name, kind_of(data.kind), data.kind.describe()));
        }
        items.sort_by_key(label_of);
        items.dedup_by_key(|item| label_of(item));
        Json::Array(items)
    }

    /// Everything nameable at `offset`.
    ///
    /// Module level declarations and imports are in scope everywhere in the
    /// file. A local is offered when it was declared inside the item the
    /// cursor is in and before the cursor, which is an approximation of scope
    /// rather than the real thing: the resolver does not keep its scopes once
    /// it is done, and rebuilding them to rank a list would be a second
    /// resolver.
    pub(super) fn names_in_scope(&self, checked: &Checked, offset: u32) -> Json {
        let enclosing = enclosing_item(checked, offset);
        let mut items = Vec::new();

        for (_, data) in checked.resolutions.defs() {
            if data.name.is_empty() {
                continue;
            }
            let visible = match data.kind {
                DefKind::Builtin => true,
                kind if declares(kind) => true,
                DefKind::Import => true,
                // A `let`, a parameter, a type parameter, handler state.
                _ => match enclosing {
                    Some(item) => item.contains(data.span.start) && data.span.start <= offset,
                    None => false,
                },
            };
            if !visible {
                continue;
            }
            items.push(item(&data.name, kind_of(data.kind), data.kind.describe()));
        }

        items.sort_by_key(label_of);
        items.dedup_by_key(|item| label_of(item));
        Json::Array(items)
    }
}

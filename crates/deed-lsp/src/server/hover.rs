use super::names::*;
use super::util::*;
use super::*;

impl Server {
    /// What the cursor is on.
    ///
    /// The type of the narrowest expression covering it, and failing that, what
    /// the name under it refers to. Both, when the cursor is on a name that is
    /// also an expression, because "`total` is a function" and
    /// "`Fn(Int) -> Int`" answer different halves of the same question.
    ///
    /// Then the two halves of the contract, which is the part
    /// `design/02-syntax.md` promises is always visible and which used to be
    /// visible only in a terminal. On a function's name, what it requires,
    /// performs and guarantees, in the words it was written with:
    /// `crates/deed-ast/src/lib.rs` calls that the review surface. On anything
    /// an obligation covers, which tier that obligation landed in, including
    /// `proven`, because a reader shown nothing cannot tell a proof from a
    /// question nobody asked.
    ///
    /// The tiers are read off [`Checked::obligations`], which the check behind
    /// this hover has already built. Nothing here checks anything again.
    pub(super) fn hover(&self, message: &Json) -> Json {
        let Some((document, offset, checked)) = self.locate(message) else {
            return Json::Null;
        };

        let mut lines: Vec<String> = Vec::new();
        let mut range = None;

        if let Some((span, ty)) = checked.types.at(offset) {
            lines.push(checked.types.describe(ty));
            range = Some(span);
        }

        if let Some((span, def)) = narrowest_name(&checked, offset) {
            let data = checked.resolutions.def(def);
            lines.push(format!("`{}`, {}", data.name, with_article(data.kind)));
            range = range.or(Some(span));
            if let Some(contract) = contract_declared_at(&checked, &document.text, data.span) {
                lines.push(contract);
            }
        }

        // In source order, which for nested spans puts the outer one first: a
        // call's precondition before the refinement on the argument inside it.
        // Every one of them is true of this position, and which one a reader
        // meant is not a thing to guess.
        let covering: Vec<&ObligationReport> = checked
            .obligations
            .iter()
            .filter(|report| report.span.contains(offset))
            .collect();
        for report in &covering {
            match report.reason {
                Some(reason) => lines.push(format!(
                    "`{}`, {} ({})",
                    report.subject,
                    report.tier.name(),
                    reason.text()
                )),
                None => lines.push(format!("`{}`, {}", report.subject, report.tier.name())),
            }
        }
        // An `ensures` clause is not an expression and names nothing the
        // resolver kept, so a cursor on one has no range yet. The narrowest
        // obligation covering it is the thing being hovered.
        if range.is_none() {
            range = covering
                .iter()
                .map(|report| report.span)
                .min_by_key(|span| (span.end - span.start, span.start));
        }

        // A `use` path is not a resolved name and has no type. Go to definition
        // and documentLink already open the file; hover should still say what
        // module it is and whether this workspace can open it.
        if range.is_none()
            && let Some((path_span, about)) = self.hover_use_path(&checked, offset)
        {
            lines.push(about);
            range = Some(path_span);
        }

        let Some(range) = range else {
            // Nothing known about this position is not an error, and an editor
            // shows an empty tooltip rather than nothing when told so.
            return Json::Null;
        };

        Json::object(vec![
            (
                "contents",
                Json::object(vec![
                    ("kind", Json::string("markdown")),
                    ("value", Json::string(lines.join("\n\n"))),
                ]),
            ),
            ("range", self.range(document, range)),
        ])
    }

    /// What to say about a `use` path under the cursor.
    ///
    /// The path names a module, not a definition, so the ordinary name and type
    /// walks miss it. Three answers, matching go to definition and documentLink:
    /// a file in this workspace, a module that ships inside the compiler, or
    /// nothing known (already an error on the line).
    pub(super) fn hover_use_path(&self, checked: &Checked, offset: u32) -> Option<(Span, String)> {
        let import = checked
            .module
            .uses
            .iter()
            .find(|import| import.path.span.contains(offset))?;
        let path = import.path.to_string_path();
        let (_, entries) = self.check_workspace();
        let entry = entries.iter().find(|entry| {
            entry
                .checked
                .module
                .name
                .as_ref()
                .is_some_and(|name| name.to_string_path() == path)
        });
        let about = match entry {
            Some(entry) if entry.uri.is_some() => {
                format!("`{path}`, a module in this workspace")
            }
            Some(_) => format!("`{path}`, a module that ships with the compiler"),
            None => format!("`{path}`, a module"),
        };
        Some((import.path.span, about))
    }

    /// The tier of every obligation in view, written where it was settled.
    ///
    /// A tier is the thing this language has that others do not, and until now
    /// it was visible one at a time, under a cursor. Somebody reading a screen
    /// of code to find out which of it was proven had to hover every call on
    /// it, which is the sort of answer nobody asks for twice.
    ///
    /// `proven` is shown along with the rest, for the same reason `hover` says
    /// it: a reader shown nothing where a proof succeeded cannot tell a proof
    /// from a question nobody asked.
    ///
    /// Read off [`Checked::obligations`], which the check behind this has
    /// already built. Nothing here checks anything again.
    pub(super) fn inlay_hint(&self, message: &Json) -> Json {
        let Some(uri) = text_document_uri(message) else {
            return Json::Null;
        };
        let Some(document) = self.documents.get(&uri) else {
            return Json::Null;
        };
        let Some(checked) = self.check_one(&uri) else {
            return Json::Null;
        };

        let (start, end) = match range_of(message) {
            Some((start, end)) => (
                document.lines.offset(&document.text, start),
                document.lines.offset(&document.text, end),
            ),
            // The protocol says a range is required. An editor that sends none
            // is asking about the document rather than about nothing.
            None => (0, document.text.len() as u32),
        };

        // Grouped by where the hint goes, because two obligations can end at
        // the same place: a call whose precondition is proven and whose result
        // is a refinement leaves two, and two hints in one column would be
        // drawn as one word with no space in it.
        //
        // A trailing `?` says a reason is there without printing it: this hint
        // sits at the end of the line it is about, and the whole sentence
        // belongs to hover, which has room for it.
        let mut tiers: BTreeMap<u32, Vec<String>> = BTreeMap::new();
        for report in &checked.obligations {
            if !touches(report.span, start, end) {
                continue;
            }
            let label = match report.reason {
                Some(_) => format!("{}?", report.tier.name()),
                None => report.tier.name().to_string(),
            };
            let at = tiers.entry(report.span.end).or_default();
            // Two obligations that landed in the same tier at the same place
            // are one thing to say, not two.
            if !at.contains(&label) {
                at.push(label);
            }
        }

        Json::Array(
            tiers
                .into_iter()
                .map(|(offset, tiers)| {
                    Json::object(vec![
                        (
                            "position",
                            position(document.lines.position(&document.text, offset)),
                        ),
                        ("label", Json::string(tiers.join(" "))),
                        // `Type` rather than `Parameter`, which are the two the
                        // protocol has. A tier is something worked out about
                        // the code to its left, which is what a type hint is,
                        // rather than the name of a hole it goes into.
                        ("kind", Json::number(1)),
                        ("paddingLeft", Json::Bool(true)),
                    ])
                })
                .collect(),
        )
    }
}

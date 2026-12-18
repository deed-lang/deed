use super::util::*;
use super::*;

#[test]
fn receivers_can_end_in_names_parens_brackets_or_try() {
    for before in ["x.", "x_.", "make().", "xs[0].", "make()?."] {
        assert!(receiver_of(before).is_some(), "`{before}` is a receiver");
    }
    assert!(receiver_of(".").is_none());
    assert!(receiver_of("foo").is_none());
}

#[test]
fn effect_identity_rejects_imported_non_effects() {
    let mut sources = SourceMap::new();
    let dep = sources.add(
        "dep.deed".to_string(),
        "module dep\n\nfn f() -> Int { 1 }\n".to_string(),
    );
    let app = sources.add(
        "main.deed".to_string(),
        "module app\n\nuse dep.{f}\n\nfn g() -> Int { f() }\n".to_string(),
    );
    let checks = deed_driver::check_all(&sources, &[app, dep]);
    let checked = checks
        .iter()
        .find(|checked| checked.file == app)
        .expect("the app was checked");
    let (def, _) = checked
        .resolutions
        .defs()
        .find(|(_, data)| data.kind == DefKind::Import && data.name == "f")
        .expect("the imported function");
    assert!(effect_identity(checked, def).is_none());
}

const URI: &str = "file:///work/two.deed";
/// A file that reaches for a module living inside the compiler.
const IMPORTER: &str = "module two\n\nuse std/list.{map}\n\nfn f(xs: List<Int>) -> List<Int> {\n    map(xs, |n: Int| n + 1)\n}\n";

fn server_with(uri: &str, text: &str) -> Server {
    let mut server = Server::new();
    server
        .documents
        .insert(uri.to_string(), Document::new(text.to_string()));
    server
}

#[test]
fn a_module_that_ships_is_checked_alongside_the_document() {
    // The half that makes the `use` resolve. It is here, it went through
    // the same pipeline as everything else, and it is context: nobody
    // named it, so it is not a place.
    let server = server_with(URI, IMPORTER);
    let (_, entries) = server.check_workspace();

    let shipped: Vec<&Entry> = entries.iter().filter(|entry| entry.uri.is_none()).collect();
    assert_eq!(
        shipped.len(),
        1,
        "one module was imported, so one should have been taken"
    );
    assert_eq!(
        shipped[0]
            .checked
            .module
            .name
            .as_ref()
            .map(|path| path.to_string_path()),
        Some("std/list".to_string())
    );
}

#[test]
fn a_problem_in_a_module_that_ships_is_not_published_as_the_persons_own() {
    // The decision this records: a shipped module that fails to check says
    // nothing to the person at the keyboard. It is not their file, they
    // cannot open it and they cannot fix it.
    //
    // Nothing that ships fails to check today, so the failure is put here
    // by hand. The alternative is a test that passes because the thing it
    // guards against has not happened yet, which is the same as no test.
    let server = server_with(URI, IMPORTER);
    let (sources, mut entries) = server.check_workspace();

    let shipped = entries
        .iter()
        .position(|entry| entry.uri.is_none())
        .expect("std/list should have been checked alongside");
    let file = entries[shipped].checked.file;
    entries[shipped].checked.diagnostics.push(Diagnostic::error(
        "DEED0000",
        file,
        Span::new(0, 1),
        "a module that ships stopped checking",
    ));

    let sent = server.publish_all(&sources, &entries);
    assert_eq!(sent.len(), 1, "only the open document is published for");
    assert_eq!(
        sent[0].at(&["params", "uri"]).and_then(Json::as_str),
        Some(URI)
    );
    assert_eq!(
        sent[0]
            .at(&["params", "diagnostics"])
            .and_then(Json::as_array)
            .map(<[Json]>::len),
        Some(0),
        "the invented failure belongs to nobody's document"
    );
}

/// One call that can be proven and one that cannot, plus a value whose
/// type has something to say about it.
const TIERED: &str = "module t\n\n\
     type Positive = Int where value > 0\n\n\
     fn halve(n: Int) -> Int\n\
     \x20 where\n\
     \x20   n >= 0,\n\
     {\n\
     \x20 n\n\
     }\n\n\
     fn settled() -> Int {\n\
     \x20 halve(5)\n\
     }\n\n\
     fn unsettled(n: Int) -> Int {\n\
     \x20 halve(n)\n\
     }\n";

/// An inlay hint request over the whole of `text`.
fn hints_over(uri: &str, text: &str) -> Vec<Json> {
    let end = text.lines().count() as i64;
    hints_between(uri, text, (0, 0), (end, 0))
}

fn hints_between(uri: &str, text: &str, start: (i64, i64), end: (i64, i64)) -> Vec<Json> {
    let corner = |(line, character): (i64, i64)| {
        Json::object(vec![
            ("line", Json::number(line)),
            ("character", Json::number(character)),
        ])
    };
    let server = server_with(uri, text);
    let message = Json::object(vec![(
        "params",
        Json::object(vec![
            (
                "textDocument",
                Json::object(vec![("uri", Json::string(uri))]),
            ),
            (
                "range",
                Json::object(vec![("start", corner(start)), ("end", corner(end))]),
            ),
        ]),
    )]);
    match server.inlay_hint(&message) {
        Json::Array(hints) => hints,
        other => panic!("an inlay hint request answers with an array, got {other:?}"),
    }
}

/// The label of each hint, in the order they were sent.
fn labels(hints: &[Json]) -> Vec<&str> {
    hints
        .iter()
        .map(|hint| {
            hint.at(&["label"])
                .and_then(Json::as_str)
                .expect("a hint has a label")
        })
        .collect()
}

#[test]
fn every_obligation_in_view_gets_its_tier() {
    // Including the proven one. A reader shown only what went wrong cannot
    // tell a discharged contract from a question nobody asked, which is
    // the rule `hover` and `deed check --obligations` already follow.
    //
    // The guarded one carries a `?`: `n` in `unsettled` has nothing
    // narrowing it, so the precondition is Unknown rather than proven, and
    // the hint says a reason exists without printing the sentence, which
    // is hover's job.
    let hints = hints_over("file:///work/t.deed", TIERED);
    assert_eq!(labels(&hints), vec!["proven", "guarded?"]);
}

#[test]
fn a_hint_sits_at_the_end_of_what_it_is_about() {
    let uri = "file:///work/t.deed";
    let hints = hints_over(uri, TIERED);
    let lines = Lines::of(TIERED);

    let offset_of = |hint: &Json| {
        let line = hint
            .at(&["position", "line"])
            .and_then(Json::as_i64)
            .expect("a hint has a line") as u32;
        let character = hint
            .at(&["position", "character"])
            .and_then(Json::as_i64)
            .expect("a hint has a character") as u32;
        lines.offset(TIERED, Position::new(line, character))
    };

    // Each hint lands immediately after the call it is about, rather than
    // at the start of it or at the end of the line.
    assert_eq!(
        offset_of(&hints[0]) as usize,
        TIERED
            .find("halve(5)")
            .expect("the settled call is written")
            + "halve(5)".len()
    );
    assert_eq!(
        offset_of(&hints[1]) as usize,
        TIERED
            .find("halve(n)")
            .expect("the unsettled call is written")
            + "halve(n)".len()
    );
}

#[test]
fn a_hint_is_shaped_the_way_an_editor_reads_one() {
    let hints = hints_over("file:///work/t.deed", TIERED);
    // `Type`, which is what the protocol numbers 1. A tier is worked out
    // about the code to its left rather than being the name of a hole.
    assert_eq!(hints[0].at(&["kind"]).and_then(Json::as_i64), Some(1));
    // Without this the label is drawn against the last character of the
    // call, which reads as part of it.
    assert_eq!(hints[0].at(&["paddingLeft"]), Some(&Json::Bool(true)));
}

#[test]
fn a_range_covering_one_call_is_answered_about_that_call() {
    let uri = "file:///work/t.deed";
    // The line `halve(5)` is written on, and nothing else.
    let line = TIERED
        .lines()
        .position(|line| line.contains("halve(5)"))
        .expect("the settled call is written") as i64;
    let hints = hints_between(uri, TIERED, (line, 0), (line, 40));
    assert_eq!(labels(&hints), vec!["proven"]);
}

#[test]
fn a_range_with_no_obligation_in_it_gets_no_hints() {
    // Not an error and not a `null`. An editor handed anything other than
    // an array here logs a protocol failure at every keystroke.
    let uri = "file:///work/t.deed";
    assert!(hints_between(uri, TIERED, (0, 0), (1, 0)).is_empty());
}

#[test]
fn two_obligations_that_landed_alike_in_one_place_are_one_hint() {
    // A call whose precondition is proven and whose result is a refinement
    // leaves two obligations ending at the same offset. Two hints in one
    // column are drawn as one word, so they are joined instead, and two
    // that say the same word are one word.
    let text = "module t\n\n\
         type Positive = Int where value > 0\n\n\
         fn twice(n: Positive) -> Positive\n\
         \x20 where\n\
         \x20   n > 0,\n\
         {\n\
         \x20 n\n\
         }\n\n\
         fn f() -> Positive {\n\
         \x20 twice(2)\n\
         }\n";
    let hints = hints_over("file:///work/t.deed", text);
    for label in labels(&hints) {
        let words: Vec<&str> = label.split(' ').collect();
        let mut seen = words.clone();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(
            seen.len(),
            words.len(),
            "`{label}` says the same tier twice"
        );
    }
}

/// Two open documents, so a label about one can be filed against the other.
fn server_with_two() -> Server {
    let mut server = server_with(
        "file:///work/a.deed",
        "module a\n\nuse b.{g}\n\nfn f() -> Int {\n    g(1)\n}\n",
    );
    server.documents.insert(
        "file:///work/b.deed".to_string(),
        Document::new(
            "module b\n\n// a longer file, on purpose\n\nfn g(n: Int) -> Int {\n    n\n}\n"
                .to_string(),
        ),
    );
    server
}

#[test]
fn a_label_about_another_file_is_reported_against_that_file() {
    // Put here by hand for the same reason as the test above: nothing that
    // the server publishes carries a cross-file label today, because the
    // two producers that have one are the interpreter's and a run is not
    // something an editor asks for. Waiting for a check to grow one is the
    // same as no test, and the thing being guarded is that the location
    // this hands the editor is the label's own rather than the document
    // the diagnostic happened to be filed against.
    let server = server_with_two();
    let (sources, mut entries) = server.check_workspace();

    let a = entries
        .iter()
        .position(|entry| entry.uri.as_deref() == Some("file:///work/a.deed"))
        .expect("the document was opened");
    let b = entries
        .iter()
        .position(|entry| entry.uri.as_deref() == Some("file:///work/b.deed"))
        .expect("the document was opened");
    let (a_file, b_file) = (entries[a].checked.file, entries[b].checked.file);
    entries[a].checked.diagnostics.push(
        Diagnostic::error("DEED0000", a_file, Span::new(0, 1), "about the call")
            // `fn g` on line 5 of the other file.
            .with_secondary_in(b_file, Span::new(46, 50), "declared here"),
    );

    let sent = server.publish_all(&sources, &entries);
    let published = sent
        .iter()
        .find(|message| {
            message.at(&["params", "uri"]).and_then(Json::as_str) == Some("file:///work/a.deed")
        })
        .expect("the document with the problem is published for");
    let reported = published
        .at(&["params", "diagnostics"])
        .and_then(Json::as_array)
        .expect("a list of diagnostics");
    let mine = reported
        .iter()
        .find(|d| d.at(&["code"]).and_then(Json::as_str) == Some("DEED0000"))
        .unwrap_or_else(|| panic!("the invented diagnostic should be published: {reported:?}"));
    let related = mine
        .at(&["relatedInformation"])
        .and_then(Json::as_array)
        .expect("a list of labels");
    let [label] = related else {
        panic!("one label, got {related:?}");
    };

    assert_eq!(
        label.at(&["location", "uri"]).and_then(Json::as_str),
        Some("file:///work/b.deed"),
        "{label:?}"
    );
    // Line 4 zero based, which is where `fn g` is in `b.deed` and is not
    // where those byte offsets land in `a.deed`.
    assert_eq!(
        label
            .at(&["location", "range", "start", "line"])
            .and_then(Json::as_i64),
        Some(4),
        "{label:?}"
    );
}

#[test]
fn a_label_about_a_module_that_ships_is_left_off() {
    // The same answer go to definition, rename and workspace symbol give.
    // There is no file behind a shipped module, so a location pointing
    // into one is one nobody can open, and the label goes rather than the
    // diagnostic it is attached to.
    let server = server_with(URI, IMPORTER);
    let (sources, mut entries) = server.check_workspace();

    let shipped = entries
        .iter()
        .position(|entry| entry.uri.is_none())
        .expect("std/list should have been checked alongside");
    let shipped_file = entries[shipped].checked.file;
    let open = entries
        .iter()
        .position(|entry| entry.uri.as_deref() == Some(URI))
        .expect("the document was opened");
    let open_file = entries[open].checked.file;
    entries[open].checked.diagnostics.push(
        Diagnostic::error("DEED0000", open_file, Span::new(0, 1), "about the call")
            .with_secondary_in(shipped_file, Span::new(0, 1), "declared here"),
    );

    let sent = server.publish_all(&sources, &entries);
    let reported = sent[0]
        .at(&["params", "diagnostics"])
        .and_then(Json::as_array)
        .expect("a list of diagnostics");
    let mine = reported
        .iter()
        .find(|d| d.at(&["code"]).and_then(Json::as_str) == Some("DEED0000"))
        .unwrap_or_else(|| panic!("the invented diagnostic should be published: {reported:?}"));
    let related = mine
        .at(&["relatedInformation"])
        .and_then(Json::as_array)
        .expect("a list of labels");
    assert!(related.is_empty(), "{related:?}");
}

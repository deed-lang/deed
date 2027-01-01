use super::*;

#[test]
fn a_parameterized_system_is_not_a_system() {
    let mut sources = SourceMap::new();
    let checked = deed_driver::check_text(
        &mut sources,
        "test.deed",
        "module a\n\nfn main(sys: System<Int>) -> Int { 0 }\n",
    );
    let problem = deed_driver::main_signature_problem(&checked).expect("this is not System");
    assert!(
        problem.contains("only parameter must be `System`"),
        "{problem}"
    );
}

#[test]
fn an_alias_for_system_is_a_system() {
    for source in [
        "module a\n\ntype Root = System\n\nfn main(sys: Root) -> Int { 0 }\n",
        "module a\n\ntype Root = System\n\ntype Again = Root\n\nfn main(sys: Again) -> Int { 0 }\n",
    ] {
        let mut sources = SourceMap::new();
        let checked = deed_driver::check_text(&mut sources, "test.deed", source);
        assert_eq!(
            deed_driver::main_signature_problem(&checked),
            None,
            "{source}"
        );
    }
}

#[test]
fn a_user_type_named_system_is_not_the_system() {
    let mut sources = SourceMap::new();
    let checked = deed_driver::check_text(
        &mut sources,
        "test.deed",
        "module a\n\nrecord System {\n    x: Int,\n}\n\nfn main(sys: System) -> Int { 0 }\n",
    );
    let problem =
        deed_driver::main_signature_problem(&checked).expect("a user's System is not System");
    assert!(
        problem.contains("only parameter must be `System`"),
        "{problem}"
    );
}

#[test]
fn another_capability_is_not_a_system() {
    let mut sources = SourceMap::new();
    let checked = deed_driver::check_text(
        &mut sources,
        "test.deed",
        "module a\n\nfn main(sys: Console) -> Int { 0 }\n",
    );
    let problem = deed_driver::main_signature_problem(&checked).expect("Console is not System");
    assert!(
        problem.contains("only parameter must be `System`"),
        "{problem}"
    );
}

#[test]
fn an_imported_type_named_system_is_not_the_system() {
    let mut sources = SourceMap::new();
    let lib = sources.add(
        "lib.deed",
        "module lib\n\nrecord System {\n    x: Int,\n}\n",
    );
    let app = sources.add(
        "app.deed",
        "module app\n\nuse lib.{System}\n\nfn main(sys: System) -> Int { 0 }\n",
    );
    let checks = deed_driver::check_all(&sources, &[lib, app]);
    let checked = checks
        .iter()
        .find(|checked| checked.file == app)
        .expect("the app module was checked");
    let problem =
        deed_driver::main_signature_problem(checked).expect("lib's System is not the prelude's");
    assert!(
        problem.contains("only parameter must be `System`"),
        "{problem}"
    );
}

#[test]
fn an_alias_for_something_else_is_not_a_system() {
    let mut sources = SourceMap::new();
    let checked = deed_driver::check_text(
        &mut sources,
        "test.deed",
        "module a\n\ntype Root = Int\n\nfn main(sys: Root) -> Int { 0 }\n",
    );
    let problem = deed_driver::main_signature_problem(&checked).expect("Int is not System");
    assert!(
        problem.contains("only parameter must be `System`"),
        "{problem}"
    );
}

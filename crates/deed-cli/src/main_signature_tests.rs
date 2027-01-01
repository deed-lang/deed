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

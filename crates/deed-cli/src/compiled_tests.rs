use super::*;
use deed_codegen::wasm::{Func, FuncType, Ins, ValType};

#[test]
fn compiled_failure_codes_keep_their_diagnostic_labels() {
    let mut sources = SourceMap::new();
    let file = sources.add("test.deed", "0123456789");
    let span = deed_diagnostics::Span::new(2, 5);

    for (code, label) in [
        (deed_mir::codes::ASSERTION_FAILED, "evaluated to false"),
        (deed_mir::codes::PRECONDITION_FAILED, "precondition not met"),
        (
            deed_mir::codes::POSTCONDITION_FAILED,
            "postcondition not met",
        ),
        (deed_mir::codes::NOT_RUNNABLE, "not runnable"),
    ] {
        let trap = deed_codegen::Trap::Failed {
            code: code.to_string(),
            message: "stopped".to_string(),
            span: Some(span),
            blame_caller: false,
        };
        let diagnostic = compiled_diagnostic(file, &trap).expect("known code");
        assert_eq!(diagnostic.code, code);
        assert_eq!(diagnostic.primary.span, span);
        assert_eq!(diagnostic.primary.message, label);
    }
}

#[test]
fn compiled_arguments_use_the_named_exports_signature() {
    let mut module = deed_codegen::Module::new();
    let other_ty = module.intern_type(FuncType {
        params: vec![ValType::I32],
        results: vec![],
    });
    let other = module.add_func(Func {
        type_index: other_ty,
        locals: vec![],
        body: vec![Ins::I32Const(0)],
    });
    module.export("other", other);

    let main_ty = module.intern_type(FuncType {
        params: vec![ValType::I64, ValType::I32],
        results: vec![],
    });
    let main = module.add_func(Func {
        type_index: main_ty,
        locals: vec![],
        body: vec![Ins::I64Const(0)],
    });
    module.export("main", main);

    assert_eq!(
        compiled_args(&module, "main"),
        Some(vec![
            deed_codegen::Value::I64(0),
            deed_codegen::Value::I32(0)
        ])
    );
    assert!(compiled_args(&module, "missing").is_none());
}

#[test]
fn a_compiled_property_uses_the_compiled_answer() {
    let mut sources = SourceMap::new();
    let checked = deed_driver::check_text(
        &mut sources,
        "test.deed",
        "module a\n\n\
         fn same(n: Int) -> Int\n\
           ensures ok => result == n,\n\
         { n }\n",
    );
    let function = checked
        .module
        .items
        .iter()
        .find_map(|item| match item {
            deed_ast::Item::Function(function) => Some(function),
            _ => None,
        })
        .expect("the function should parse");

    let mut program = deed_interp::Program::new();
    program.add(
        checked.file,
        &checked.module,
        &checked.resolutions,
        checked.guards(),
        checked.rows(),
        checked.operators(),
    );
    let mut reference = PropertyInterpreter::new(&program, checked.file);

    let mut compiled = deed_codegen::Module::new();
    let ty = compiled.intern_type(FuncType {
        params: vec![ValType::I64],
        results: vec![ValType::I64],
    });
    let function_index = compiled.add_func(Func {
        type_index: ty,
        locals: vec![],
        body: vec![Ins::I64Const(0), Ins::Return],
    });
    compiled.export("same", function_index);

    let outcome = compiled_property_attempt(
        checked.file,
        &{
            let mut program = deed_mir::Program::new();
            program.add_function(deed_mir::Function::new(
                "same",
                vec![deed_mir::Ty::Int],
                deed_mir::Ty::Int,
            ));
            program
        },
        &compiled,
        &mut reference,
        function,
        &[deed_interp::Value::Int(7)],
    );
    let PropertyAttempt::Failed(diagnostic) = outcome else {
        panic!("the deliberately different compiled answer should fail");
    };
    assert_eq!(diagnostic.code, deed_mir::codes::ASSERTION_FAILED);
}

#[test]
fn a_compiled_property_reads_the_boxed_answer_from_memory() {
    let mut sources = SourceMap::new();
    let checked = deed_driver::check_text(
        &mut sources,
        "test.deed",
        "module a\n\n\
         fn maybe_one() -> Result<Int, String>\n\
           ensures ok => result == 1,\n\
         { ok(1) }\n",
    );
    let function = checked
        .module
        .items
        .iter()
        .find_map(|item| match item {
            deed_ast::Item::Function(function) => Some(function),
            _ => None,
        })
        .expect("the function should parse");

    let mut program = deed_interp::Program::new();
    program.add(
        checked.file,
        &checked.module,
        &checked.resolutions,
        checked.guards(),
        checked.rows(),
        checked.operators(),
    );
    let mut reference = PropertyInterpreter::new(&program, checked.file);

    let lowered = deed_mir::lower(&checked.module, &checked.resolutions, &checked.types)
        .expect("the function should lower");
    let mut compiled = deed_codegen::compile(&lowered).expect("the function should compile");
    let exported = compiled
        .exports
        .iter()
        .find(|(name, _)| name == "maybe_one")
        .map(|(_, index)| *index)
        .expect("the function should be exported");
    let function_index = exported as usize - compiled.imports.len();
    let answer = deed_codegen::layout::HEAP_START + 1024;
    compiled.funcs[function_index].body = vec![Ins::I64Const(answer as i64), Ins::Return];
    let mut aggregate = Vec::new();
    aggregate.extend_from_slice(&0i64.to_le_bytes());
    aggregate.extend_from_slice(&2i64.to_le_bytes());
    compiled.data.push((answer, aggregate));

    let outcome = compiled_property_attempt(
        checked.file,
        &lowered,
        &compiled,
        &mut reference,
        function,
        &[],
    );
    let PropertyAttempt::Failed(diagnostic) = outcome else {
        panic!("the deliberately different boxed answer should fail");
    };
    assert_eq!(diagnostic.code, deed_mir::codes::ASSERTION_FAILED);
}

#[test]
fn a_corrupt_compiled_list_length_is_not_allocated_by_the_runner() {
    let memory = i64::MAX.to_le_bytes();
    assert!(
        decode_property_word(
            &deed_mir::Program::new(),
            &deed_mir::Ty::List(Box::new(deed_mir::Ty::Int)),
            0,
            &memory,
            None,
            &[(); 65],
        )
        .is_none()
    );
}

#[test]
fn a_list_that_exactly_fills_the_remaining_memory_is_read() {
    let mut memory = Vec::new();
    memory.extend_from_slice(&1i64.to_le_bytes());
    memory.extend_from_slice(&7i64.to_le_bytes());
    assert_eq!(
        decode_property_word(
            &deed_mir::Program::new(),
            &deed_mir::Ty::List(Box::new(deed_mir::Ty::Int)),
            0,
            &memory,
            None,
            &[(); 65],
        ),
        Some(deed_interp::Value::List(std::rc::Rc::new(vec![
            deed_interp::Value::Int(7),
        ])))
    );
}

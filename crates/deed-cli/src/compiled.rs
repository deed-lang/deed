use super::*;

pub(super) fn compiled_diagnostic(file: FileId, trap: &deed_codegen::Trap) -> Option<Diagnostic> {
    let deed_codegen::Trap::Failed {
        code,
        message,
        span: Some(span),
        ..
    } = trap
    else {
        return None;
    };

    let (code, label) = match code.as_str() {
        deed_mir::codes::ASSERTION_FAILED => {
            (deed_mir::codes::ASSERTION_FAILED, "evaluated to false")
        }
        deed_mir::codes::PRECONDITION_FAILED => {
            (deed_mir::codes::PRECONDITION_FAILED, "precondition not met")
        }
        deed_mir::codes::POSTCONDITION_FAILED => (
            deed_mir::codes::POSTCONDITION_FAILED,
            "postcondition not met",
        ),
        deed_mir::codes::NOT_RUNNABLE => (deed_mir::codes::NOT_RUNNABLE, "not runnable"),
        _ => return None,
    };

    Some(Diagnostic::error(code, file, *span, message.clone()).with_primary_label(label))
}

pub(super) fn compiled_args(
    module: &deed_codegen::Module,
    name: &str,
) -> Option<Vec<deed_codegen::Value>> {
    let index = module
        .exports
        .iter()
        .find(|(exported, _)| exported == name)
        .map(|(_, index)| *index)?;
    let type_index = match (index as usize).checked_sub(module.imports.len()) {
        None => module.imports[index as usize].type_index,
        Some(at) => module.funcs.get(at)?.type_index,
    };
    let ty = module.types.get(type_index as usize)?;
    Some(
        ty.params
            .iter()
            .map(|param| match param {
                deed_codegen::wasm::ValType::I32 => deed_codegen::Value::I32(0),
                deed_codegen::wasm::ValType::I64 => deed_codegen::Value::I64(0),
            })
            .collect(),
    )
}

pub(super) fn encode_property_value(
    program: &deed_mir::Program,
    ty: &deed_mir::Ty,
    value: &deed_interp::Value,
    memory: &mut deed_codegen::HostCall<'_>,
) -> Option<deed_codegen::Value> {
    match (ty, value) {
        (deed_mir::Ty::Unit, deed_interp::Value::Unit) => Some(deed_codegen::Value::I64(0)),
        (deed_mir::Ty::Bool, deed_interp::Value::Bool(value)) => {
            Some(deed_codegen::Value::I32(i32::from(*value)))
        }
        (deed_mir::Ty::Int, deed_interp::Value::Int(value)) => {
            Some(deed_codegen::Value::I64(*value))
        }
        (deed_mir::Ty::Str, deed_interp::Value::Str(value)) => memory.write_text(value),
        (deed_mir::Ty::List(element), deed_interp::Value::List(values)) => {
            let values = values
                .iter()
                .map(|value| encode_property_value(program, element, value, memory))
                .collect::<Option<Vec<_>>>()?;
            memory.write_list(&values)
        }
        (deed_mir::Ty::Aggregate(id), value) => {
            let layout = program.layouts.get(id.0)?;
            let variant_name = match value {
                deed_interp::Value::Record(_) => layout.variants.first()?.name.as_str(),
                deed_interp::Value::Variant(value) => value.name.as_str(),
                deed_interp::Value::Result { ok, .. } => {
                    if *ok {
                        "ok"
                    } else {
                        "err"
                    }
                }
                _ => return None,
            };
            let variant_index = layout
                .variants
                .iter()
                .position(|variant| variant.name == variant_name)?;
            let variant = &layout.variants[variant_index];
            let mut fields = Vec::with_capacity(variant.fields.len());
            for field in &variant.fields {
                let value = match value {
                    deed_interp::Value::Record(values) => values.get(&field.name)?,
                    deed_interp::Value::Variant(value) => value.fields.get(&field.name)?,
                    deed_interp::Value::Result { value, .. } => value,
                    _ => return None,
                };
                fields.push(encode_property_value(program, &field.ty, value, memory)?);
            }
            memory.write_aggregate(layout.is_tagged().then_some(variant_index as i64), &fields)
        }
        _ => None,
    }
}

pub(super) fn encode_property_args(
    program: &deed_mir::Program,
    function: &str,
    values: &[deed_interp::Value],
    memory: &mut deed_codegen::HostCall<'_>,
) -> Option<Vec<deed_codegen::Value>> {
    let function = program.function(program.find(function)?);
    if function.params.len() != values.len() {
        return None;
    }

    let mut args = Vec::new();
    for (ty, value) in function.params.iter().zip(values) {
        if matches!(ty, deed_mir::Ty::Unit) {
            if !matches!(value, deed_interp::Value::Unit) {
                return None;
            }
            continue;
        }
        args.push(encode_property_value(program, ty, value, memory)?);
    }
    Some(args)
}

pub(super) fn property_word(memory: &[u8], at: usize) -> Option<i64> {
    let bytes = memory.get(at..at.checked_add(deed_codegen::layout::WORD as usize)?)?;
    Some(i64::from_le_bytes(bytes.try_into().ok()?))
}

pub(super) fn decode_property_word(
    program: &deed_mir::Program,
    ty: &deed_mir::Ty,
    word: i64,
    memory: &[u8],
    expected: Option<&deed_interp::Value>,
    remaining: &[()],
) -> Option<deed_interp::Value> {
    let (_, remaining) = remaining.split_first()?;
    match ty {
        deed_mir::Ty::Unit => Some(deed_interp::Value::Unit),
        deed_mir::Ty::Bool => Some(deed_interp::Value::Bool(word != 0)),
        deed_mir::Ty::Int => Some(deed_interp::Value::Int(word)),
        deed_mir::Ty::Str => {
            let at = usize::try_from(word).ok()?;
            let characters = usize::try_from(property_word(memory, at)?).ok()?;
            let bytes = usize::try_from(property_word(
                memory,
                at.checked_add(deed_codegen::layout::WORD as usize)?,
            )?)
            .ok()?;
            let start = at.checked_add(2 * deed_codegen::layout::WORD as usize)?;
            let text = std::str::from_utf8(memory.get(start..start.checked_add(bytes)?)?).ok()?;
            (text.chars().count() == characters).then(|| deed_interp::Value::str(text))
        }
        deed_mir::Ty::List(element) => {
            let at = usize::try_from(word).ok()?;
            let len = usize::try_from(property_word(memory, at)?).ok()?;
            let elements = at.checked_add(deed_codegen::layout::WORD as usize)?;
            let bytes = len.checked_mul(deed_codegen::layout::WORD as usize)?;
            memory.get(elements..elements.checked_add(bytes)?)?;
            let expected = match expected {
                Some(deed_interp::Value::List(values)) => Some(values.as_slice()),
                _ => None,
            };
            let mut values = Vec::with_capacity(len);
            for index in 0..len {
                let slot = at.checked_add(deed_codegen::layout::element_offset(index) as usize)?;
                values.push(decode_property_word(
                    program,
                    element,
                    property_word(memory, slot)?,
                    memory,
                    expected.and_then(|values| values.get(index)),
                    remaining,
                )?);
            }
            Some(deed_interp::Value::List(std::rc::Rc::new(values)))
        }
        deed_mir::Ty::Aggregate(id) => {
            let layout = program.layouts.get(id.0)?;
            let at = usize::try_from(word).ok()?;
            let variant_index = if layout.is_tagged() {
                usize::try_from(property_word(memory, at)?).ok()?
            } else {
                0
            };
            let variant = layout.variants.get(variant_index)?;
            let expected_fields = match expected {
                Some(deed_interp::Value::Record(fields)) => Some(fields.as_ref()),
                Some(deed_interp::Value::Variant(value)) => Some(&value.fields),
                _ => None,
            };
            let expected_result = match expected {
                Some(deed_interp::Value::Result { value, .. }) => Some(value.as_ref()),
                _ => None,
            };
            let mut fields = deed_interp::Fields::new();
            for (index, field) in variant.fields.iter().enumerate() {
                let slot = at
                    .checked_add(
                        deed_codegen::layout::field_offset(layout.is_tagged(), index) as usize,
                    )?;
                let expected = expected_fields
                    .and_then(|fields| fields.get(&field.name))
                    .or(expected_result);
                fields.insert(
                    field.name.clone(),
                    decode_property_word(
                        program,
                        &field.ty,
                        property_word(memory, slot)?,
                        memory,
                        expected,
                        remaining,
                    )?,
                );
            }

            if layout.name.starts_with("Result<") {
                let payload = fields.remove("value")?;
                return match variant.name.as_str() {
                    "ok" => Some(deed_interp::Value::ok(payload)),
                    "err" => Some(deed_interp::Value::err(payload)),
                    _ => None,
                };
            }
            if layout.choice {
                let origin = match expected? {
                    deed_interp::Value::Variant(value) => std::rc::Rc::clone(&value.origin),
                    _ => return None,
                };
                Some(deed_interp::Value::variant(
                    origin,
                    variant.name.clone(),
                    fields,
                ))
            } else {
                Some(deed_interp::Value::record(fields))
            }
        }
        deed_mir::Ty::Capability | deed_mir::Ty::Closure => None,
    }
}

pub(super) fn decode_property_result(
    program: &deed_mir::Program,
    function: &str,
    compiled: Option<deed_codegen::Value>,
    memory: &[u8],
    expected: &deed_interp::Value,
) -> Option<deed_interp::Value> {
    let ty = &program.function(program.find(function)?).ret;
    match (ty, compiled) {
        (deed_mir::Ty::Unit, None) => Some(deed_interp::Value::Unit),
        (deed_mir::Ty::Bool, Some(deed_codegen::Value::I32(value))) => {
            Some(deed_interp::Value::Bool(value != 0))
        }
        (ty, Some(deed_codegen::Value::I64(word))) => {
            decode_property_word(program, ty, word, memory, Some(expected), &[(); 65])
        }
        _ => None,
    }
}

pub(super) fn compiled_property_attempt<'a>(
    file: FileId,
    lowered: &deed_mir::Program,
    compiled: &deed_codegen::Module,
    reference: &mut PropertyInterpreter<'a>,
    function: &'a deed_ast::FnDecl,
    values: &[deed_interp::Value],
) -> PropertyAttempt {
    let interpreted = reference.attempt(function, values);
    if matches!(interpreted, PropertyAttempt::Rejected) {
        return PropertyAttempt::Rejected;
    }

    let compiled_outcome = deed_codegen::call_prepared(compiled, &function.sig.name.name, |call| {
        encode_property_args(lowered, &function.sig.name.name, values, call).ok_or_else(|| {
            deed_codegen::Trap::Unimplemented(format!(
                "the generated inputs to `{}` do not cross the compiled call boundary",
                function.sig.name.name
            ))
        })
    });
    match interpreted {
        PropertyAttempt::Failed(diagnostic) => PropertyAttempt::Failed(diagnostic),
        PropertyAttempt::Passed(value) => match compiled_outcome {
            Ok((answer, memory)) => match decode_property_result(
                lowered,
                &function.sig.name.name,
                answer,
                &memory,
                &value,
            ) {
                Some(decoded) if decoded == value => PropertyAttempt::Passed(value),
                Some(decoded) => PropertyAttempt::Failed(
                    Diagnostic::error(
                        deed_mir::codes::ASSERTION_FAILED,
                        file,
                        function.sig.name.span,
                        format!(
                            "the compiled `{}` answered {decoded:?}, while the interpreter answered {value:?}",
                            function.sig.name.name
                        ),
                    )
                    .with_primary_label("the two runtimes disagreed on this generated input"),
                ),
                None => PropertyAttempt::Failed(
                    Diagnostic::error(
                        deed_mir::codes::NOT_RUNNABLE,
                        file,
                        function.sig.name.span,
                        format!(
                            "the compiled property runner could not read `{}`'s answer",
                            function.sig.name.name
                        ),
                    )
                    .with_primary_label("this compiled answer could not be decoded"),
                ),
            },
            Err(trap) => PropertyAttempt::Failed(
                compiled_diagnostic(file, &trap).unwrap_or_else(|| {
                    Diagnostic::error(
                        deed_mir::codes::NOT_RUNNABLE,
                        file,
                        function.sig.name.span,
                        format!(
                            "the compiled `{}` stopped on a generated input: {trap}",
                            function.sig.name.name
                        ),
                    )
                    .with_primary_label("the compiled property run stopped here")
                }),
            ),
        },
        PropertyAttempt::Rejected => unreachable!("rejected inputs returned above"),
    }
}

pub(super) fn run_compiled_main(
    out: &mut impl Write,
    sources: &SourceMap,
    checks: &[Checked],
    subject: usize,
    grants: &Grants<'_>,
) -> io::Result<Option<bool>> {
    let mut runs = Vec::new();
    for (at, checked) in checks[..subject.min(checks.len())].iter().enumerate() {
        let has_main = checked.module.items.iter().any(|item| {
            matches!(
                item,
                Item::Function(function) if function.sig.name.name == "main"
            )
        });
        if !has_main {
            continue;
        }
        if let Some(problem) = deed_driver::main_signature_problem(checked) {
            eprintln!("error: {problem}");
            return Ok(None);
        }

        let lowered = match deed_mir::lower_alongside(
            &checked.module,
            &checked.resolutions,
            &checked.types,
            &alongside(checks, at),
        ) {
            Ok(lowered) => lowered,
            Err(why) => {
                writeln!(out, "{}: {why}", sources.file(checked.file).name())?;
                return Ok(Some(false));
            }
        };
        let module = match deed_codegen::compile(&lowered) {
            Ok(module) => module,
            Err(why) => {
                writeln!(out, "{}: {why}", sources.file(checked.file).name())?;
                return Ok(Some(false));
            }
        };
        let args = compiled_args(&module, "main").ok_or_else(|| {
            io::Error::other("compiled `main` should be exported with a known signature")
        })?;
        runs.push((
            checked.file,
            sources.file(checked.file).name().to_string(),
            module,
            args,
            reads_input(checked),
            lowered,
        ));
    }

    if runs.is_empty() {
        eprintln!("error: {}", deed_driver::NOTHING_TO_RUN);
        return Ok(None);
    }
    if runs.len() > 1 {
        let names: Vec<&str> = runs
            .iter()
            .map(|(_, name, _, _, _, _)| name.as_str())
            .collect();
        eprintln!("error: more than one `main`, in {}", names.join(" and "));
        return Ok(None);
    }

    let (file, _, module, args, reads, lowered) = runs.remove(0);

    // What this run grants, and the whole of what the program can do: a
    // compiled module reaches its host and nothing else. These are the same
    // grants `deed run` hands the interpreter, decided the same way -- the
    // directory `--dir` named, the hosts `--allow` named, the variables
    // `--env` named, and standard input only when `main`'s row says the
    // program reads it.
    //
    // What is not here is not answered, and a program whose row asks for it
    // is turned down before it runs rather than at the first call.
    let root = match grants.dir {
        Some(dir) => dir.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let input = if reads {
        read_standard_input()?
    } else {
        Vec::new()
    };
    let granted = deed_codegen::Grants::none()
        .console(|line| println!("{line}"))
        .input(input)
        .clock()
        .files(root)
        .network(deed_rt::Reach::granting(grants.allow))
        .arguments(grants.arguments.to_vec())
        .environment(granted_environment(grants.env))
        .into_host();

    // Every parameter of `main` is the root capability, the same as the
    // interpreter hands it.
    let args: Vec<deed_codegen::Value> = args.iter().map(|_| granted.system).collect();

    let linked = match granted.host.link(&module) {
        Ok(linked) => linked,
        Err(refused) => {
            writeln!(out, "{refused}")?;
            return Ok(Some(false));
        }
    };
    // No instruction budget: the runner's default is the size of a test, and
    // running somebody's program is not one.
    match linked.call_within_with_memory("main", &args, u64::MAX) {
        Ok((answer, memory)) => {
            if let Some(message) = compiled_main_error(&lowered, answer.as_ref(), &memory) {
                writeln!(out, "error: {message}")?;
                Ok(Some(false))
            } else {
                Ok(Some(true))
            }
        }
        Err(trap) => {
            if let Some(diagnostic) = compiled_diagnostic(file, &trap) {
                writeln!(out, "{}", render_human(sources, &diagnostic))?;
            } else {
                writeln!(out, "{trap}")?;
            }
            Ok(Some(false))
        }
    }
}

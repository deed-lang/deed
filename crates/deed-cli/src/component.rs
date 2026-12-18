use super::*;

/// The declared functions a component exports, in declaration order.
///
/// A generic declaration has no one signature to export and WIT has no
/// type parameters on a function export, so it is refused by name rather than
/// leaving its monomorphized copies to appear as nonsense exports.
pub(super) fn component_exports<'a>(
    checked: &Checked,
    program: &'a deed_mir::Program,
) -> Result<Vec<&'a deed_mir::Function>, String> {
    let mut exports = Vec::new();
    for item in &checked.module.items {
        let Item::Function(function) = item else {
            continue;
        };
        let name = function.sig.name.name.as_str();
        if name == "main" {
            continue;
        }
        if !function.sig.generics.is_empty() {
            return Err(format!(
                "`{name}` is generic, and a component export cannot be generic: a WIT \
                 function has no type parameters"
            ));
        }
        let lowered = program
            .functions
            .iter()
            .find(|candidate| candidate.name == name)
            .ok_or_else(|| format!("`{name}` was not lowered for the component"))?;
        exports.push(lowered);
    }
    Ok(exports)
}

pub(super) fn lift_all(
    program: &deed_mir::Program,
    functions: &[&deed_mir::Function],
) -> Result<Crossings, String> {
    let (_, layout_names) = layout_names(program, functions);
    let mut lifted = Vec::new();
    for function in functions {
        let mut params = Vec::new();
        for (at, param) in function.params.iter().enumerate() {
            if matches!(param, deed_mir::Ty::Unit) {
                continue;
            }
            params.push(crossing(param, program, &layout_names).ok_or_else(|| {
                format!(
                    "`{}` parameter {at} is a {} and cannot cross a component boundary",
                    function.name,
                    to_wit_type(param, program)
                )
            })?);
        }
        let result = match function.ret {
            deed_mir::Ty::Unit => None,
            ref ty => Some(crossing(ty, program, &layout_names).ok_or_else(|| {
                format!(
                    "`{}` returns a {} and cannot cross a component boundary",
                    function.name,
                    to_wit_type(ty, program)
                )
            })?),
        };
        lifted.push((function.name.to_string(), params, result));
    }
    Ok(lifted)
}

/// The component type this one crosses as, when it can cross at all.
///
/// Every type the language can put in a record, choice, list or signature
/// crosses through the canonical ABI, except the two that are not values at
/// this boundary: a capability is a handle scoped to its issuer and a closure
/// captures state with no boundary representation. A list or aggregate
/// containing either is refused the same way.
pub(super) fn crossing(
    ty: &deed_mir::Ty,
    program: &deed_mir::Program,
    layout_names: &HashMap<deed_mir::LayoutId, String>,
) -> Option<deed_codegen::adapter::Cross> {
    use deed_codegen::adapter::{CaseCross, Cross};
    match ty {
        deed_mir::Ty::Bool => Some(Cross::Bool),
        deed_mir::Ty::Int => Some(Cross::Signed64),
        deed_mir::Ty::Str => Some(Cross::Text),
        deed_mir::Ty::List(element) => Some(Cross::List(Box::new(crossing(
            element,
            program,
            layout_names,
        )?))),
        deed_mir::Ty::Aggregate(id) => {
            let layout = program.layout(*id);
            let name = layout_names
                .get(id)
                .cloned()
                .unwrap_or_else(|| to_kebab(&layout.name));
            if !layout.choice {
                let fields = layout.variants[0]
                    .fields
                    .iter()
                    .map(|field| {
                        Some((
                            to_kebab(&field.name),
                            crossing(&field.ty, program, layout_names)?,
                        ))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(Cross::Record { name, fields })
            } else {
                let cases = layout
                    .variants
                    .iter()
                    .map(|variant| {
                        let fields = variant
                            .fields
                            .iter()
                            .map(|field| {
                                Some((
                                    to_kebab(&field.name),
                                    crossing(&field.ty, program, layout_names)?,
                                ))
                            })
                            .collect::<Option<Vec<_>>>()?;
                        Some(CaseCross {
                            name: to_kebab(&variant.name),
                            fields,
                        })
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(Cross::Variant { name, cases })
            }
        }
        deed_mir::Ty::Unit | deed_mir::Ty::Capability | deed_mir::Ty::Closure => None,
    }
}

/// Returns a human-readable description of why this type has no WIT
/// world-level counterpart, or `None` if it maps cleanly.
///
/// Asked of the canonical ABI rather than answered here. This used to be a
/// hand-written list, `Capability`, `Closure`, and a list of either, and it
/// did not look inside a record or a choice: a `record Holder { dir: Dir }`
/// went past it and then hit the `unreachable!` in [`to_wit_type`], so the
/// compiler crashed on the one shape `design/04-capabilities.md` rests on not
/// being able to happen. `deed-codegen`'s `abi` module is the transcription of
/// the component model's own canonical ABI and it walks fields and variants,
/// so the answer comes from there and there is one rule rather than two.
pub(super) fn wit_incompatible(ty: &deed_mir::Ty, program: &deed_mir::Program) -> Option<String> {
    match deed_codegen::abi::flatten(ty, &program.layouts) {
        Ok(_) => None,
        Err(why) => Some(why.to_string()),
    }
}

/// Maps a MIR type to its WIT spelling.
///
/// Caller must have already checked [`wit_incompatible`] and knows the type
/// is representable; panics on `Capability` and `Closure`.
pub(super) fn to_wit_type(ty: &deed_mir::Ty, program: &deed_mir::Program) -> String {
    match ty {
        deed_mir::Ty::Unit => "unit".to_string(),
        deed_mir::Ty::Bool => "bool".to_string(),
        deed_mir::Ty::Int => "s64".to_string(),
        deed_mir::Ty::Str => "string".to_string(),
        deed_mir::Ty::List(elem) => format!("list<{}>", to_wit_type(elem, program)),
        deed_mir::Ty::Aggregate(id) => to_kebab(&program.layout(*id).name),
        deed_mir::Ty::Capability | deed_mir::Ty::Closure => {
            unreachable!("incompatible types are caught before this point")
        }
    }
}

/// The same spelling, using the one assigned to each instantiated layout.
///
/// A generic record's layout is named `Pair<Int, Str>` in MIR so two
/// instantiations are different shapes, which is not a WIT identifier. The
/// assigned table keeps sanitized names distinct as well as valid.
pub(super) fn to_wit_type_named(
    ty: &deed_mir::Ty,
    program: &deed_mir::Program,
    names: &HashMap<deed_mir::LayoutId, String>,
) -> String {
    match ty {
        deed_mir::Ty::List(elem) => format!("list<{}>", to_wit_type_named(elem, program, names)),
        deed_mir::Ty::Aggregate(id) => names
            .get(id)
            .cloned()
            .unwrap_or_else(|| to_kebab(&program.layout(*id).name)),
        _ => to_wit_type(ty, program),
    }
}

/// Converts a Deed name into a WIT kebab-case identifier.
///
/// Underscores and any other non-alphanumeric characters become single
/// hyphens, leading/trailing hyphens are dropped, ASCII letters are lowered,
/// and a leading digit gets a `t` so the result is always one valid WIT word.
pub(super) fn to_kebab(s: &str) -> String {
    let mut out = String::new();
    let mut separator = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            if separator && !out.is_empty() {
                out.push('-');
            }
            separator = false;
            out.push(ch.to_ascii_lowercase());
        } else {
            separator = true;
        }
    }
    if out.is_empty() {
        out.push_str("item");
    }
    if out.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        out.insert(0, 't');
    }
    out
}

/// The module declaration name, or a fallback derived from the first segment.
///
/// WIT package names use `namespace:name`, so `deed` is the namespace and the
/// module path becomes the name. Slashes separate segments in a module path
/// (`my/module`) and become hyphens in the WIT name (`deed:my-module`).
pub(super) fn component_name(module: &deed_ast::Module) -> String {
    match &module.name {
        Some(path) => to_kebab(&path.to_string_path()),
        None => "unnamed".to_string(),
    }
}

/// The layouts a module's exported signatures refer to, in dependency order,
/// and the unique WIT name each one gets.
///
/// Shared by the `.wit` writer and the component type encoder so a record or
/// choice uses the same name in both files even when two generic instances
/// would sanitize to the same kebab spelling.
pub(super) fn layout_names(
    program: &deed_mir::Program,
    functions: &[&deed_mir::Function],
) -> (Vec<deed_mir::LayoutId>, HashMap<deed_mir::LayoutId, String>) {
    let mut needed: Vec<deed_mir::LayoutId> = Vec::new();
    for function in functions {
        for ty in function.params.iter().chain(std::iter::once(&function.ret)) {
            collect_layouts(ty, program, &mut needed);
        }
    }
    let mut layout_names: HashMap<deed_mir::LayoutId, String> = HashMap::new();
    let mut used_names: HashSet<String> = HashSet::new();
    for id in &needed {
        let base = to_kebab(&program.layout(*id).name);
        let name = std::iter::once(base.clone())
            .chain((2..).map(|suffix| format!("{base}-{suffix}")))
            .find(|candidate| used_names.insert(candidate.clone()))
            .expect("some suffix is unused");
        layout_names.insert(*id, name);
    }
    (needed, layout_names)
}

/// Generates a WIT world file describing the module's exported interface.
///
/// Every function the module declares (excluding `main`, which was already
/// refused) becomes an export in the `component` world. Record and choice
/// types that appear in signatures are declared before the world.
pub(super) fn generate_wit(
    module_name: &str,
    program: &deed_mir::Program,
    functions: &[&deed_mir::Function],
) -> String {
    let mut out = String::new();

    // Package declaration.
    let _ = writeln!(out, "package deed:{module_name};");
    let _ = writeln!(out);

    // Collect layouts that appear in any function signature, in the order
    // they are first encountered, so the output is deterministic, and assign
    // each one a valid, unique WIT name.
    let (needed, layout_names) = layout_names(program, functions);

    // Emit type definitions before the world block that uses them.
    for id in &needed {
        let layout = program.layout(*id);
        let name = layout_names
            .get(id)
            .cloned()
            .unwrap_or_else(|| to_kebab(&layout.name));
        // `choice` is the declaration's own answer. A generic record has a
        // layout name with type arguments while its single variant keeps the
        // bare record name, so comparing the two would turn it into a variant.
        let is_record = !layout.choice;
        if is_record {
            let variant = &layout.variants[0];
            let _ = writeln!(out, "record {name} {{");
            for field in &variant.fields {
                let _ = writeln!(
                    out,
                    "    {}: {},",
                    to_kebab(&field.name),
                    to_wit_type_named(&field.ty, program, &layout_names)
                );
            }
            let _ = writeln!(out, "}}");
        } else {
            // Choice type: emit auxiliary records for variants with multiple
            // fields, then the variant itself.
            for variant in &layout.variants {
                if variant.fields.len() > 1 {
                    let aux = format!("{name}-{}", to_kebab(&variant.name));
                    let _ = writeln!(out, "record {aux} {{");
                    for field in &variant.fields {
                        let _ = writeln!(
                            out,
                            "    {}: {},",
                            to_kebab(&field.name),
                            to_wit_type_named(&field.ty, program, &layout_names)
                        );
                    }
                    let _ = writeln!(out, "}}");
                }
            }
            let _ = writeln!(out, "variant {name} {{");
            for variant in &layout.variants {
                match variant.fields.len() {
                    0 => {
                        let _ = writeln!(out, "    {},", to_kebab(&variant.name));
                    }
                    1 => {
                        let _ = writeln!(
                            out,
                            "    {}({}),",
                            to_kebab(&variant.name),
                            to_wit_type_named(&variant.fields[0].ty, program, &layout_names)
                        );
                    }
                    _ => {
                        let aux = format!("{name}-{}", to_kebab(&variant.name));
                        let _ = writeln!(out, "    {}({aux}),", to_kebab(&variant.name));
                    }
                }
            }
            let _ = writeln!(out, "}}");
        }
        let _ = writeln!(out);
    }

    // World block, with what the component needs before what it offers. A
    // reader deciding whether they can run this wants the first list, and a
    // world that only had the second said the component was self-contained
    // when it was not.
    let _ = writeln!(out, "world component {{");
    for (namespace, operation, _, _) in deed_codegen::escaping_operations(program) {
        let _ = writeln!(out, "    import {namespace}.{operation};");
    }
    for function in functions {
        // Synthetic parameter names: WIT requires names, but the MIR does not
        // preserve them. `p0`, `p1`, ... are unambiguous and stable.
        let params: Vec<String> = function
            .params
            .iter()
            .enumerate()
            .filter(|(_, ty)| !matches!(ty, deed_mir::Ty::Unit))
            .map(|(i, ty)| format!("p{i}: {}", to_wit_type_named(ty, program, &layout_names)))
            .collect();
        let params_str = params.join(", ");

        match &function.ret {
            deed_mir::Ty::Unit => {
                let _ = writeln!(
                    out,
                    "    export {}: func({params_str});",
                    to_kebab(&function.name)
                );
            }
            ret => {
                let ret_str = to_wit_type_named(ret, program, &layout_names);
                let _ = writeln!(
                    out,
                    "    export {}: func({params_str}) -> {ret_str};",
                    to_kebab(&function.name)
                );
            }
        }
    }
    let _ = writeln!(out, "}}");

    out
}

/// Collects [`deed_mir::LayoutId`]s that appear in a type, in encounter order,
/// without duplicates.
pub(super) fn collect_layouts(
    ty: &deed_mir::Ty,
    program: &deed_mir::Program,
    out: &mut Vec<deed_mir::LayoutId>,
) {
    match ty {
        deed_mir::Ty::Aggregate(id) => {
            if !out.contains(id) {
                // Recurse into field types before adding this layout, so
                // dependencies are declared before the type that uses them.
                let layout = program.layout(*id);
                for variant in &layout.variants {
                    for field in &variant.fields {
                        collect_layouts(&field.ty, program, out);
                    }
                }
                out.push(*id);
            }
        }
        deed_mir::Ty::List(elem) => collect_layouts(elem, program, out),
        _ => {}
    }
}

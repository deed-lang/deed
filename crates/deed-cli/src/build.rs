use super::*;

/// Compiles each named file to a WebAssembly module beside it, or to a
/// component (module plus WIT world) when `component` is true.
/// Only the files somebody named. A module that came in because an import
/// wanted it is context, and compiling it would write a file nobody asked
/// for next to somebody else's source.
///
/// What it cannot compile it says, by function and by what it found, and
/// answers with a failure. The interpreter still runs all of it, which is
/// what `design/05-backend.md` means by the interpreter staying.
pub(super) fn build(
    out: &mut impl Write,
    files: &[PathBuf],
    checks: &[Checked],
    subject: usize,
    component: bool,
    reuse: bool,
) -> io::Result<bool> {
    if component {
        return build_component(out, files, checks, subject);
    }

    let expected = files.iter().zip(checks).take(subject).count();
    let mut complete = 0usize;
    let mut wrote = false;

    for (at, (path, checked)) in files.iter().zip(checks).take(subject).enumerate() {
        let lowered = match deed_mir::lower_alongside(
            &checked.module,
            &checked.resolutions,
            &checked.types,
            &alongside(checks, at),
        ) {
            Ok(lowered) => lowered,
            Err(why) => {
                writeln!(out, "{}: {why}", path.display())?;
                continue;
            }
        };

        if reuse {
            write!(
                out,
                "{}",
                deed_mir::reuse::summarise(&lowered).print(&lowered)
            )?;
        }

        let module = match deed_codegen::compile(&lowered) {
            Ok(module) => module,
            Err(why) => {
                writeln!(out, "{}: {why}", path.display())?;
                continue;
            }
        };

        let target = path.with_extension("wasm");
        std::fs::write(&target, module.encode())?;
        writeln!(out, "{}", target.display())?;
        wrote = true;
        complete += 1;
    }

    if !wrote {
        writeln!(out, "nothing was compiled")?;
        return Ok(false);
    }
    Ok(complete == expected)
}

/// Compiles each named file to a WebAssembly module and a WIT world file.
///
/// A component has an interface rather than a `main`. Every function the
/// module declares is part of that interface; tests are not. A module that
/// declares `main` is a program, not a component, and is refused here with
/// a message pointing at `deed build` instead.
///
/// Functions whose signatures include a capability have no world-level type
/// in WIT and are refused too, with a per-function explanation. Anything the
/// regular backend cannot compile is refused on the same terms as `deed build`.
///
/// On success, two files are written beside the source: `<name>.wasm` holds
/// the module, `<name>.wit` holds the WIT world that describes its interface.
pub(super) fn build_component(
    out: &mut impl Write,
    files: &[PathBuf],
    checks: &[Checked],
    subject: usize,
) -> io::Result<bool> {
    let expected = files.iter().zip(checks).take(subject).count();
    let mut complete = 0usize;
    let mut wrote = false;

    for (at, (path, checked)) in files.iter().zip(checks).take(subject).enumerate() {
        // Step 1: Lower to MIR. The same pass `deed build` does; refusing here
        // rather than after avoids writing a WIT for a module that cannot compile.
        let lowered = match deed_mir::lower_alongside(
            &checked.module,
            &checked.resolutions,
            &checked.types,
            &alongside(checks, at),
        ) {
            Ok(lowered) => lowered,
            Err(why) => {
                writeln!(out, "{}: {why}", path.display())?;
                continue;
            }
        };

        // Step 2: A module with `main` is a program. Components have an
        // interface instead.
        let has_main = checked.module.items.iter().any(|item| {
            if let Item::Function(f) = item {
                f.sig.name.name.as_str() == "main"
            } else {
                false
            }
        });
        if has_main {
            writeln!(
                out,
                "{}: declares `main`, which is a program entry point; \
                 a component has an interface instead of a `main`; \
                 use `deed build` for programs",
                path.display()
            )?;
            continue;
        }

        // The module's own declared functions are the public interface. The
        // MIR also holds functions that were synthesized while lowering
        // (closures, handler operations, monomorphized copies), and those are
        // implementation details with names that are not valid WIT and are
        // not callable from a component at all.
        let exports = match component_exports(checked, &lowered) {
            Ok(exports) => exports,
            Err(why) => {
                writeln!(out, "{}: {why}", path.display())?;
                continue;
            }
        };

        // Step 3: Check every function signature for types that have no
        // world-level counterpart in WIT.
        let mut refused = false;
        for function in &exports {
            for (i, param_ty) in function.params.iter().enumerate() {
                if let Some(why) = wit_incompatible(param_ty, &lowered) {
                    writeln!(
                        out,
                        "{}: `{}` parameter {} is refused because {why}",
                        path.display(),
                        function.name,
                        i,
                    )?;
                    refused = true;
                }
            }
            if let Some(why) = wit_incompatible(&function.ret, &lowered) {
                writeln!(
                    out,
                    "{}: `{}` returns a value that is refused because {why}",
                    path.display(),
                    function.name,
                )?;
                refused = true;
            }
        }
        if refused {
            continue;
        }

        // Step 4: Compile to WebAssembly; the same step as `deed build`.
        let module = match deed_codegen::compile(&lowered) {
            Ok(module) => module,
            Err(why) => {
                writeln!(out, "{}: {why}", path.display())?;
                continue;
            }
        };

        // Step 5: Generate the WIT world.
        let module_name = component_name(&checked.module);
        let wit = generate_wit(&module_name, &lowered, &exports);

        // Step 6: Write both files.
        let wasm_target = path.with_extension("wasm");
        let wit_target = path.with_extension("wit");
        std::fs::write(&wasm_target, module.encode())?;
        std::fs::write(&wit_target, wit.as_bytes())?;
        writeln!(out, "{}", wasm_target.display())?;
        writeln!(out, "{}", wit_target.display())?;

        // Step 7: And the component binary, with the canonical ABI adapters
        // in front of whatever does not cross the boundary unchanged. The core
        // module above is written either way and is what `deed build` writes;
        // the one inside the component is that module with the adapters
        // appended, so every function it had is there under the name it had.
        match lift_all(&lowered, &exports) {
            Ok(crossings) => {
                let mut inside = module.clone();
                let named: Vec<deed_codegen::adapter::Crossing<'_>> = crossings
                    .iter()
                    .map(|(name, params, result)| deed_codegen::adapter::Crossing {
                        name,
                        params: params.as_slice(),
                        result: result.clone(),
                    })
                    .collect();
                let added = deed_codegen::adapter::adapt(&mut inside, &named);
                let lifted: Vec<deed_codegen::component::Lifted> = crossings
                    .iter()
                    .enumerate()
                    .map(
                        |(at, (name, params, result))| deed_codegen::component::Lifted {
                            name: to_kebab(name),
                            core: added
                                .as_ref()
                                .and_then(|added| added.wrappers[at].clone())
                                .unwrap_or_else(|| name.clone()),
                            params: params.clone(),
                            result: result.clone(),
                        },
                    )
                    .collect();
                let component_target = path.with_extension("component.wasm");
                std::fs::write(
                    &component_target,
                    deed_codegen::component::encode(&inside, &lifted),
                )?;
                writeln!(out, "{}", component_target.display())?;
                complete += 1;
            }
            Err(why) => {
                writeln!(
                    out,
                    "{}: no component binary, because {why}; \
                     the core module and the world are still here",
                    path.display()
                )?;
            }
        }
        wrote = true;
    }

    if !wrote {
        writeln!(out, "nothing was compiled")?;
        return Ok(false);
    }
    Ok(complete == expected)
}

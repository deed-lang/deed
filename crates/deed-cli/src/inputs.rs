use super::*;

/// Adds the files an import needs, working out where they are from what they
/// are called.
///
/// A module's name says where it lives: a module named `a/b` is at
/// `<root>/a/b.deed`. The root is not configured anywhere and there is no
/// search path. It comes from a file that was named on the command line: take
/// its own module path off the end of its own file path, and what is left is
/// the root. `examples/todo.deed` saying `module examples/todo` puts the root
/// at the directory holding `examples`.
///
/// That rule is not new. Every file in this repository has always been laid
/// out that way, and until now nothing said so out loud, so a program that
/// imported anything could not be run by naming its own file.
///
/// A `deed.manifest` file in a root adds component roots from other source
/// trees. Those roots are searched only after the roots derived from the named
/// files have been asked and have not answered. The manifest cannot change what
/// a module means; it can only say where to look.
///
/// One thing is not under a root: a module that ships inside the compiler.
/// Those are looked at only after every root has been asked. [`deed_driver::
/// resolve_inputs`] is the rule shared with the language server and future
/// dependency resolution: a file called `std/string.deed` sitting under
/// somebody's own root is the one that wins. Nobody should have to know which
/// is which, and the one that is right there is the one they can read.
pub(super) fn resolve_imports(
    files: &mut Vec<PathBuf>,
    shipped: &mut Vec<&'static str>,
    manifests: &mut Vec<(String, String, Vec<deed_diagnostics::Diagnostic>)>,
) -> io::Result<()> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut component_roots: Vec<PathBuf> = Vec::new();
    // Files whose bytes were fetched and verified, which are named by their
    // own `module` line rather than by where they sit, so they are handed to
    // the compiler directly instead of becoming a root to search.
    let mut fetched: Vec<PathBuf> = Vec::new();
    let mut known_roots: HashSet<PathBuf> = HashSet::new();
    let mut new_files: Vec<PathBuf> = Vec::new();
    let mut known_files: HashSet<PathBuf> = files.iter().cloned().collect();

    // Read the texts of the initially named files. Two things come from this:
    // the seed texts for resolve_inputs, and the roots that the find closure
    // will use to locate imports on disk.
    let mut seed_texts: Vec<String> = Vec::new();
    for path in files.iter() {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if let Some((module, _)) = deed_driver::imports_of(&text)
            && let Some(root) = root_of(path, &module)
            && known_roots.insert(root.clone())
        {
            read_manifest(&root, &mut component_roots, &mut fetched, manifests);
            roots.push(root);
        }
        seed_texts.push(text);
    }

    // A fetched module joins the seeds rather than becoming a root to search.
    // It is named by its own `module` line and its bytes live under a hash, so
    // there is no directory whose shape could say what it is called, and its
    // own imports have to be resolved the same way the named files' are.
    for path in std::mem::take(&mut fetched) {
        if !known_files.insert(path.clone()) {
            continue;
        }
        seed_texts.push(std::fs::read_to_string(&path).unwrap_or_default());
        files.push(path);
    }

    // The finder: look for each needed module on disk, under every root the
    // seeds have established. When a new file is found, its own root may extend
    // the search for its own imports in the next round.
    let (_, found_shipped) = deed_driver::resolve_inputs(
        seed_texts.iter().map(String::as_str),
        |module: &str| -> Option<(String, String)> {
            let search_roots: Vec<PathBuf> = roots
                .iter()
                .chain(component_roots.iter())
                .cloned()
                .collect();
            for root in search_roots {
                let mut candidate = root;
                for segment in module.split('/') {
                    candidate.push(segment);
                }
                candidate.set_extension("deed");

                if !candidate.is_file() {
                    continue;
                }

                // A file already in the named set or found this run counts as
                // resolved even if we do not add it again.
                if known_files.contains(&candidate) {
                    // Return a non-None to prevent the shipped-module table
                    // from being tried for a module that lives on disk.
                    let text = std::fs::read_to_string(&candidate).unwrap_or_default();
                    return Some((display_path(&candidate), text));
                }

                let Ok(text) = std::fs::read_to_string(&candidate) else {
                    continue;
                };
                if let Some((m, _)) = deed_driver::imports_of(&text)
                    && let Some(new_root) = root_of(&candidate, &m)
                    && known_roots.insert(new_root.clone())
                {
                    read_manifest(&new_root, &mut component_roots, &mut fetched, manifests);
                    roots.push(new_root);
                }
                known_files.insert(candidate.clone());
                new_files.push(candidate.clone());
                return Some((display_path(&candidate), text));
            }
            None
        },
    );

    files.extend(new_files);
    // A manifest a component root brought with it is read while the finder
    // runs, so anything it fetched arrives after the seeds were built. Those
    // are compiled, and their own imports are resolved on the next invocation
    // rather than this one, which is a limit worth having written down.
    for path in fetched {
        if known_files.insert(path.clone()) {
            files.push(path);
        }
    }
    *shipped = found_shipped;
    Ok(())
}

/// Reads a `deed.manifest` from `root`, if one exists, adding its component
/// roots to `component_roots` and collecting any parse diagnostics.
///
/// An absent manifest is silently ignored. An unreadable one is silently
/// ignored too; the error message for that is better coming from the OS than
/// from a detour through the diagnostic system.
pub(super) fn read_manifest(
    root: &Path,
    component_roots: &mut Vec<PathBuf>,
    fetched: &mut Vec<PathBuf>,
    manifests: &mut Vec<(String, String, Vec<deed_diagnostics::Diagnostic>)>,
) {
    let manifest_path = root.join("deed.manifest");
    let Ok(text) = std::fs::read_to_string(&manifest_path) else {
        return;
    };

    let name = display_path(&manifest_path);

    let mut sources = deed_diagnostics::SourceMap::new();
    let file = sources.add(name.clone(), text.clone());
    let mut parsed = deed_driver::parse_manifest(file, &text);

    for component in &parsed.components {
        let resolved = if component.path.is_absolute() {
            component.path.clone()
        } else {
            root.join(&component.path)
        };
        if component_roots.contains(&resolved) {
            continue;
        }
        component_roots.push(resolved);
    }

    for module in &parsed.modules {
        match retrieve(module) {
            Ok(path) => {
                if !fetched.contains(&path) {
                    fetched.push(path);
                }
            }
            Err(why) => parsed.diagnostics.push(
                deed_diagnostics::Diagnostic::error(
                    deed_driver::codes::MODULE_NOT_FETCHED,
                    file,
                    module.span,
                    why,
                )
                .with_primary_label("this module was not obtained")
                .with_note(
                    "the cache is keyed by the hash, so bytes that do not match are bytes \
                     for a different dependency and are never stored",
                ),
            ),
        }
    }

    if parsed.diagnostics.is_empty() {
        return;
    }
    manifests.push((name, text, parsed.diagnostics));
}

/// The path of a declared module's bytes, fetching them if the cache has none.
///
/// Offline first, and that is the whole shape: the cache is keyed by the hash
/// the manifest states, so a hit means the bytes are already known to be the
/// right ones and nothing goes over the network. A build that has run once
/// runs again on an aeroplane.
pub(super) fn retrieve(module: &deed_driver::FetchedModule) -> Result<PathBuf, String> {
    let cache = deed_fetch::Cache::platform_default()
        .map_err(|why| format!("the dependency cache could not be opened: {why}"))?;
    if cache.contains(&module.hash) {
        let path = cache.path(&module.hash);
        // A cache entry is only the expected bytes if its contents still hash
        // to the name. A corrupt or tampered entry is treated as a miss and
        // fetched again, rather than compiled under a digest it no longer has.
        if let Ok(cached) = std::fs::read(&path)
            && deed_fetch::verify::verify(&module.hash, &cached).is_ok()
        {
            return Ok(path);
        }
    }

    let bytes = read_location(&module.url)?;
    deed_fetch::verify_and_cache(&cache, &module.hash, &bytes).map_err(|why| match why {
        deed_fetch::FetchError::HashMismatch(mismatch) => format!(
            "`{}` answered with bytes that hash to {}, and the manifest says {}",
            module.url, mismatch.actual, module.hash
        ),
        other => format!("`{}` could not be cached: {other}", module.url),
    })
}

/// The bytes at a location, which is a URL or a path.
///
/// A path is here because a dependency being developed alongside its user is
/// the ordinary case, and asking somebody to publish before they can test is
/// the thing that makes people vendor instead. The hash is checked either way,
/// so a local file is not a way around the check.
pub(super) fn read_location(url: &str) -> Result<Vec<u8>, String> {
    if url.starts_with("file://") {
        // A file URL is a URI, not a path with a prefix cut off. Cutting it
        // left `/C:/...` on Windows, kept `%20` escapes literal, and treated
        // `file://host/path` as a relative path. Reuse the language server's
        // one file-URI decoder rather than write a second one.
        let path = deed_lsp::uri::to_path(url)
            .ok_or_else(|| format!("`{url}` is not a local file URL"))?;
        return std::fs::read(&path).map_err(|why| format!("`{url}` could not be read: {why}"));
    }
    if !url.contains("://") {
        return std::fs::read(url).map_err(|why| format!("`{url}` could not be read: {why}"));
    }

    let reach = deed_rt::Reach::granting([location_authority(url)]);
    let target = deed_rt::reach::resolve(&reach, url).map_err(|refused| refused.message(url))?;
    let answer = deed_rt::request(&target, "GET", None)?;
    if !(200..300).contains(&answer.status) {
        return Err(format!("`{url}` answered {}", answer.status));
    }
    Ok(answer.body.into_bytes())
}

/// The host a fetch is allowed to reach, which is the one its own URL names.
///
/// A `Reach` is granted rather than assumed even here, because the rule that
/// decides what a URL may reach should have one implementation and this is a
/// caller of it rather than an exception to it.
pub(super) fn location_authority(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#'])
        .next()
        .unwrap_or(rest)
        .to_string()
}

/// The directory a module path is relative to, when the file is where its name
/// says it should be.
///
/// `None` when it is not, which is a file that cannot say where anything else
/// lives and so is not asked.
pub(super) fn root_of(path: &Path, module: &str) -> Option<PathBuf> {
    let mut root = path.to_path_buf();
    root.set_extension("");

    for segment in module.split('/').rev() {
        if root.file_name()?.to_str()? != segment {
            return None;
        }
        root.pop();
    }
    Some(root)
}

/// Forward slashes everywhere, so output does not depend on the platform.
pub(super) fn display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Builds the list of lock entries for a completed compilation.
///
/// Local file entries are hashed from disk using the display path. Shipped
/// module entries are hashed from the embedded source text. The order is
/// local files first (sorted, as they were compiled), then shipped modules.
pub(super) fn build_lock_entries(files: &[PathBuf], shipped: &[&'static str]) -> Vec<lock::Entry> {
    let mut entries = Vec::new();

    for path in files {
        let display = display_path(path);
        match lock::entry_for_file(path, &display) {
            Ok(entry) => entries.push(entry),
            Err(_) => {
                // The file was readable during compilation, so this path is
                // only reached if it disappears in the window between. Skip
                // it: the lock will not list it, and a subsequent --locked
                // check will find it missing from the file system.
            }
        }
    }

    for module in shipped {
        if let Some(source) = deed_driver::shipped_source(module) {
            entries.push(lock::entry_for_shipped(module, source));
        }
    }

    entries
}

pub(super) fn collect(path: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let metadata = std::fs::metadata(path)?;

    if metadata.is_file() {
        out.push(path.to_path_buf());
        return Ok(());
    }

    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let entry_path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();

        // Nothing good has ever come out of walking into these.
        if name.starts_with('.') || name == "target" {
            continue;
        }

        if entry.file_type()?.is_dir() {
            collect(&entry_path, out)?;
        } else if entry_path.extension().is_some_and(|ext| ext == "deed") {
            out.push(entry_path);
        }
    }

    Ok(())
}

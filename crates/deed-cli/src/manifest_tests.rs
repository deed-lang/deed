use super::*;

fn temporary_root(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "deed-manifest-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ))
}

#[test]
fn repeated_component_roots_are_added_once() {
    let root = temporary_root("dedup");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("deed.manifest"),
        "component ../shared\ncomponent ../shared\n",
    )
    .unwrap();

    let mut component_roots = Vec::new();
    let mut fetched = Vec::new();
    let mut manifests = Vec::new();
    read_manifest(&root, &mut component_roots, &mut fetched, &mut manifests);

    assert_eq!(component_roots, [root.join("../shared")]);
    assert!(manifests.is_empty());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn invalid_manifest_diagnostics_are_retained() {
    let root = temporary_root("diagnostic");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("deed.manifest"), "component\n").unwrap();

    let mut component_roots = Vec::new();
    let mut fetched = Vec::new();
    let mut manifests = Vec::new();
    read_manifest(&root, &mut component_roots, &mut fetched, &mut manifests);

    assert!(component_roots.is_empty());
    assert_eq!(manifests.len(), 1);
    assert_eq!(
        manifests[0].2[0].code,
        deed_driver::codes::MISSING_COMPONENT_PATH
    );
    std::fs::remove_dir_all(root).ok();
}

/// A module whose bytes are somewhere else is fetched, checked and used.
///
/// Written against a local file rather than a server, because what is held
/// here is that the hash decides: the same path with the wrong hash is
/// refused, and neither answer depends on a network.
#[test]
fn a_module_is_taken_from_where_it_says_and_checked_against_its_hash() {
    let root = temporary_root("fetched");
    std::fs::create_dir_all(&root).unwrap();
    let source = "module far/away\n\nfn answer() -> Int { 42 }\n";
    let elsewhere = root.join("elsewhere.txt");
    std::fs::write(&elsewhere, source).unwrap();
    let digest = deed_fetch::sha256::hex(&deed_fetch::sha256::sha256(source.as_bytes()));

    std::fs::write(
        root.join("deed.manifest"),
        format!("module {} sha256:{digest}\n", elsewhere.display()),
    )
    .unwrap();

    let mut component_roots = Vec::new();
    let mut fetched = Vec::new();
    let mut manifests = Vec::new();
    read_manifest(&root, &mut component_roots, &mut fetched, &mut manifests);

    assert!(manifests.is_empty(), "{manifests:?}");
    assert_eq!(fetched.len(), 1);
    assert_eq!(std::fs::read_to_string(&fetched[0]).unwrap(), source);

    // The same bytes under a hash that is not theirs are refused, and
    // nothing is handed back to be compiled.
    std::fs::write(
        root.join("deed.manifest"),
        format!("module {} sha256:{}\n", elsewhere.display(), "0".repeat(64)),
    )
    .unwrap();
    let mut component_roots = Vec::new();
    let mut fetched = Vec::new();
    let mut manifests = Vec::new();
    read_manifest(&root, &mut component_roots, &mut fetched, &mut manifests);

    assert!(fetched.is_empty());
    assert_eq!(manifests.len(), 1);
    assert_eq!(
        manifests[0].2[0].code,
        deed_driver::codes::MODULE_NOT_FETCHED
    );
    std::fs::remove_dir_all(root).ok();
}

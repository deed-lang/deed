//! Resolving a name inside a directory capability, without letting it out.
//!
//! This is the part of the capability story that has to actually hold. A `Dir`
//! is only worth something if a function holding one rooted at `cache` has no
//! way to reach its parent, and "has no way" means every way, not the obvious
//! one.
//!
//! The rules are deliberately narrower than the filesystem allows:
//!
//! - a name is one component, so no separator of either flavour
//! - `.` and `..` are refused by name, and so is the empty string
//! - anything absolute, or carrying a drive prefix, is refused
//! - the result is canonicalized and checked to still be under the root
//!
//! The last rule is the one that matters and the one that is easy to leave
//! out. Refusing `..` textually says nothing about a symlink pointing at
//! `/etc`, and a check that can be walked around with `ln -s` is not a check.

use std::path::{Component, Path, PathBuf};

/// Why a name was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The empty string names nothing.
    Empty,
    /// More than one component, or a component that is not a plain name.
    NotOneComponent,
    /// `.` or `..`.
    Traversal,
    /// Absolute, or carrying a root or drive prefix.
    Absolute,
    /// The name resolves outside the directory. Symlinks land here.
    Outside,
    /// Nothing is there, which is not an attack, just an absence.
    Missing,
    /// A name Windows treats as a device rather than a file in the directory.
    Reserved,
    /// A name Windows silently rewrites or reads as an alternate data stream.
    Rewritten,
}

impl Refused {
    /// The message a program sees, which is the rule that was hit.
    pub fn message(&self, name: &str) -> String {
        match self {
            Refused::Empty => "the empty string names nothing".to_string(),
            Refused::NotOneComponent => {
                format!("`{name}` is not a single name, and a `Dir` only takes one at a time")
            }
            Refused::Traversal => {
                format!("`{name}` would leave the directory, and there is no way out of a `Dir`")
            }
            Refused::Absolute => {
                format!("`{name}` is an absolute path, and a `Dir` only names things inside itself")
            }
            Refused::Outside => {
                format!("`{name}` resolves outside the directory, so it is refused")
            }
            Refused::Missing => format!("`{name}` is not there"),
            Refused::Reserved => {
                format!("`{name}` is a device name, not a file inside the directory")
            }
            Refused::Rewritten => {
                format!("`{name}` is not the name of one file on Windows, so it is refused")
            }
        }
    }
}

/// Whether a name is one of the DOS device names Windows reserves.
///
/// Checked on every platform, like the separator rule above: two platforms
/// disagreeing about what a name means is how a directory sandbox holds on one
/// and not the other. A name before the first dot is what decides it, so
/// `NUL.txt` is the device too, and trailing spaces and dots are ignored the
/// way Windows ignores them.
fn reserved_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = upper.as_bytes();
    bytes.len() == 4 && matches!(&bytes[..3], b"COM" | b"LPT") && matches!(bytes[3], b'1'..=b'9')
}

/// Checks a name without touching the filesystem.
///
/// Split out from [`resolve`] because these rules are the ones a reader has to
/// be able to verify, and mixing them with io errors makes that harder.
fn check_name(name: &str) -> Result<(), Refused> {
    if name.is_empty() {
        return Err(Refused::Empty);
    }
    if name == "." || name == ".." {
        return Err(Refused::Traversal);
    }
    // Checked textually as well as structurally. On Unix a backslash is an
    // ordinary character in a filename, so `Path` would call `a\b` one
    // component, and a name that means two different things on two platforms
    // is not something to hand to a security check.
    if name.contains('/') || name.contains('\\') {
        return Err(Refused::NotOneComponent);
    }
    // A colon opens an alternate data stream on Windows, and trailing dots
    // and spaces are silently dropped there, so two different names reach the
    // same file or a hidden one. Refused everywhere for the same reason the
    // separator is: a name has to mean one thing on every platform.
    if name.contains(':') || name.ends_with('.') || name.ends_with(' ') {
        return Err(Refused::Rewritten);
    }
    if reserved_device(name) {
        return Err(Refused::Reserved);
    }

    let path = Path::new(name);
    let mut components = path.components();
    match components.next() {
        Some(Component::Normal(_)) => {}
        Some(Component::RootDir | Component::Prefix(_)) => return Err(Refused::Absolute),
        Some(Component::CurDir | Component::ParentDir) => return Err(Refused::Traversal),
        None => return Err(Refused::Empty),
    }
    if components.next().is_some() {
        return Err(Refused::NotOneComponent);
    }

    Ok(())
}

/// Resolves `name` inside `root`, or says which rule refused it.
///
/// `root` is expected to be canonical already, which it is, because the only
/// way to obtain a `Dir` is from this function or from the runtime, and both
/// canonicalize.
pub fn resolve(root: &Path, name: &str) -> Result<PathBuf, Refused> {
    check_name(name)?;

    let joined = root.join(name);
    let canonical = joined.canonicalize().map_err(|_| Refused::Missing)?;

    // The check that survives symlinks. Everything above is a fast refusal of
    // things that were never going to work; this is the one that decides.
    if !canonical.starts_with(root) {
        return Err(Refused::Outside);
    }

    Ok(canonical)
}

/// Resolves `name` inside `root` for something that may not be there yet.
///
/// Writing has to be able to name a file that does not exist, so this cannot
/// lean on `canonicalize` the way [`resolve`] does. It still leans on it when
/// there is something at the name already, which is what catches a symlink
/// pointing out of the directory, and falls back to joining when there is not.
///
/// Joining is safe only because of what has already happened: `check_name` has
/// established that the name is one ordinary component, and `root` is
/// canonical. There is no traversal left in the name and nothing to follow, so
/// the result is inside the root by construction rather than by inspection.
pub fn resolve_new(root: &Path, name: &str) -> Result<PathBuf, Refused> {
    check_name(name)?;

    let joined = root.join(name);
    match joined.canonicalize() {
        Ok(canonical) if canonical.starts_with(root) => Ok(canonical),
        // Something is there and it points out of the directory. A symlink is
        // the way this happens and it is the reason the check exists.
        Ok(_) => Err(Refused::Outside),
        // Canonicalize also fails for a dangling symlink, because its target
        // does not exist. Writing through such a symlink creates the target,
        // and if it points outside the root that is a write outside the
        // sandbox. Anything that is a symlink and cannot be resolved is
        // refused rather than trusted.
        Err(_) => match std::fs::symlink_metadata(&joined) {
            Ok(metadata) if metadata.file_type().is_symlink() => Err(Refused::Outside),
            // Nothing is there, which is the ordinary case for a new file.
            _ => Ok(joined),
        },
    }
}

/// Canonicalizes a path so it can be used as the root of a `Dir`.
pub fn root(path: &Path) -> Result<PathBuf, Refused> {
    path.canonicalize().map_err(|_| Refused::Missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_name_is_fine() {
        assert_eq!(check_name("config.toml"), Ok(()));
        assert_eq!(check_name("cache"), Ok(()));
        assert_eq!(check_name(".hidden"), Ok(()));
    }

    #[test]
    fn the_empty_string_names_nothing() {
        assert_eq!(check_name(""), Err(Refused::Empty));
    }

    #[test]
    fn dot_and_dotdot_are_refused_by_name() {
        assert_eq!(check_name("."), Err(Refused::Traversal));
        assert_eq!(check_name(".."), Err(Refused::Traversal));
    }

    #[test]
    fn separators_of_either_flavour_are_refused() {
        // Not because a slash is dangerous but because a `Dir` narrows one
        // step at a time, and `open("a/b")` is asking to skip the middle one.
        assert_eq!(check_name("a/b"), Err(Refused::NotOneComponent));
        assert_eq!(check_name("a\\b"), Err(Refused::NotOneComponent));
        assert_eq!(check_name("../etc/passwd"), Err(Refused::NotOneComponent));
        assert_eq!(check_name("..\\..\\windows"), Err(Refused::NotOneComponent));
    }

    #[test]
    fn names_windows_rewrites_or_turns_into_streams_are_refused() {
        for name in ["a:b", "file.txt:stream", "name.", "name ", ".. ", "COM1:x"] {
            assert_eq!(
                check_name(name),
                Err(Refused::Rewritten),
                "`{name}` is not one portable file name"
            );
        }
        for name in [".hidden", "a.b.c", "name_with_underscore"] {
            assert!(check_name(name).is_ok(), "`{name}` is an ordinary name");
        }
    }

    #[test]
    fn windows_device_names_are_refused_everywhere() {
        for name in [
            "NUL", "nul", "NUL.txt", "NUL .txt", "CON", "con.log", "PRN", "AUX", "COM1", "com9",
            "LPT1", "lpt9.txt",
        ] {
            assert_eq!(
                check_name(name),
                Err(Refused::Reserved),
                "`{name}` names a device on Windows, not a file"
            );
        }
        for name in ["COM0", "COM10", "LPT0", "console", "nulldevice"] {
            assert!(check_name(name).is_ok(), "`{name}` is an ordinary name");
        }
    }

    #[test]
    fn absolute_paths_are_refused() {
        assert_eq!(check_name("/etc/passwd"), Err(Refused::NotOneComponent));
        assert_eq!(check_name("C:\\Windows"), Err(Refused::NotOneComponent));
    }

    #[test]
    fn a_name_resolves_inside_the_root() {
        let dir = scratch("inside");
        std::fs::write(dir.join("note.txt"), "hello").unwrap();

        let root = root(&dir).unwrap();
        let resolved = resolve(&root, "note.txt").unwrap();
        assert!(resolved.starts_with(&root));
        assert_eq!(std::fs::read_to_string(resolved).unwrap(), "hello");

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn something_that_is_not_there_is_not_an_attack() {
        let dir = scratch("absent");
        let root = root(&dir).unwrap();
        assert_eq!(resolve(&root, "nope.txt"), Err(Refused::Missing));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_symlink_pointing_out_is_refused() {
        let Some((dir, outside)) = symlink_escape("symlink") else {
            // Creating a symlink needs a privilege this platform may not
            // grant. Skipping is honest; pretending it passed is not.
            return;
        };

        let root = root(&dir).unwrap();
        assert_eq!(
            resolve(&root, "escape"),
            Err(Refused::Outside),
            "a symlink walked out of the directory"
        );

        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(outside).ok();
    }

    #[test]
    fn a_name_that_is_not_there_yet_still_resolves_for_writing() {
        // The whole difference between this and `resolve`. A file that does
        // not exist is the ordinary case for writing one.
        let dir = scratch("new");
        let root = root(&dir).unwrap();

        let resolved = resolve_new(&root, "fresh.txt").unwrap();
        assert_eq!(resolved, root.join("fresh.txt"));
        assert!(!resolved.exists());

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn writing_obeys_the_same_rules_about_names() {
        // A second path into the filesystem is a second chance to get this
        // wrong, so it goes through the same check rather than its own.
        let dir = scratch("new-rules");
        let root = root(&dir).unwrap();

        assert_eq!(resolve_new(&root, ""), Err(Refused::Empty));
        assert_eq!(resolve_new(&root, ".."), Err(Refused::Traversal));
        assert_eq!(resolve_new(&root, "a/b"), Err(Refused::NotOneComponent));
        assert_eq!(
            resolve_new(&root, "../escape.txt"),
            Err(Refused::NotOneComponent)
        );

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn writing_through_a_symlink_pointing_out_is_refused() {
        // The one that would matter. A name that is already there is followed
        // before it is trusted, so a symlink cannot be used to write outside
        // the directory any more than to read outside it.
        let Some((dir, outside)) = symlink_escape("symlink-write") else {
            return;
        };

        let root = root(&dir).unwrap();
        assert_eq!(resolve_new(&root, "escape"), Err(Refused::Outside));

        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(outside).ok();
    }

    #[test]
    fn writing_through_a_dangling_symlink_is_refused() {
        // A symlink whose target does not exist yet used to fall through the
        // `canonicalize` error to `Ok(joined)`, and the write that followed
        // created the target wherever the link pointed. Symlink creation is
        // privileged on some Windows configurations, so skip honestly there.
        let Some((dir, outside)) = dangling_symlink_escape("dangling") else {
            return;
        };

        let root = root(&dir).unwrap();
        assert_eq!(resolve_new(&root, "escape"), Err(Refused::Outside));
        assert!(
            !outside.exists(),
            "resolution must not create or accept the outside target"
        );

        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(outside).ok();
    }

    fn scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("deed-sandbox-{tag}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A directory containing a symlink to a path that does not exist yet, if
    /// the platform allows making one.
    fn dangling_symlink_escape(tag: &str) -> Option<(PathBuf, PathBuf)> {
        let dir = scratch(tag);
        let outside = scratch(&format!("{tag}-outside")).join("not-yet.txt");
        let link = dir.join("escape");

        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&outside, &link).is_ok();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&outside, &link).is_ok();

        if made {
            Some((dir, outside))
        } else {
            std::fs::remove_dir_all(dir).ok();
            if let Some(parent) = outside.parent() {
                std::fs::remove_dir_all(parent).ok();
            }
            None
        }
    }

    /// A directory containing a symlink to somewhere outside it, if the
    /// platform allows making one.
    fn symlink_escape(tag: &str) -> Option<(PathBuf, PathBuf)> {
        let dir = scratch(tag);
        let outside = scratch(&format!("{tag}-outside"));
        std::fs::write(outside.join("secret.txt"), "not yours").unwrap();

        let link = dir.join("escape");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&outside, &link).is_ok();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(&outside, &link).is_ok();

        if made {
            Some((dir, outside))
        } else {
            std::fs::remove_dir_all(&dir).ok();
            std::fs::remove_dir_all(&outside).ok();
            None
        }
    }
}

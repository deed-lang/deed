//! Content-addressed on-disk cache.
//!
//! Each entry is a file whose name is the lowercase hex SHA-256 of its
//! contents. Two projects that declare the same dependency store it once,
//! because the key is derived from the bytes rather than from where they came
//! from.
//!
//! The cache root follows platform conventions:
//!
//! - Linux: `$XDG_CACHE_HOME/deed` when set, otherwise `$HOME/.cache/deed`.
//! - macOS: `$HOME/Library/Caches/deed`.
//! - Windows: `%LOCALAPPDATA%\deed\cache`.
//!
//! Nothing stored here is ever executed. The cache is a byte store that the
//! compiler reads as source; no post-store hook runs.

use std::io;
use std::path::{Path, PathBuf};

/// A content-addressed cache directory.
///
/// All writes go through a write-then-rename so a partial write never leaves
/// a corrupt entry under its final name.
pub struct Cache {
    root: PathBuf,
}

impl Cache {
    /// Opens (and creates if necessary) the platform-default cache directory.
    ///
    /// The directory is `deed` inside the OS cache root:
    ///
    /// - Linux: `$XDG_CACHE_HOME/deed` or `$HOME/.cache/deed`
    /// - macOS: `$HOME/Library/Caches/deed`
    /// - Windows: `%LOCALAPPDATA%\deed\cache`
    pub fn platform_default() -> Result<Cache, io::Error> {
        let root = platform_cache_root()?;
        Cache::at(root)
    }

    /// Opens (and creates if necessary) a cache at the given directory.
    ///
    /// Useful for tests and for build systems that supply their own cache
    /// location.
    pub fn at(root: PathBuf) -> Result<Cache, io::Error> {
        std::fs::create_dir_all(&root)?;
        Ok(Cache { root })
    }

    /// Returns `true` if the cache already holds an entry for `hash`.
    ///
    /// When this returns `true`, no network request is needed: [`Cache::path`]
    /// returns a valid path to the cached bytes.
    pub fn contains(&self, hash: &str) -> bool {
        self.root.join(hash).is_file()
    }

    /// Returns the path of the cached entry for `hash`.
    ///
    /// The path exists only when [`Cache::contains`] is `true`.
    pub fn path(&self, hash: &str) -> PathBuf {
        self.root.join(hash)
    }

    /// Writes `bytes` to the cache under `hash`.
    ///
    /// The write is atomic: bytes go to a temporary file first, then the file
    /// is renamed to its final content-addressed name. A concurrent call for
    /// the same hash is harmless because both are writing the same bytes.
    ///
    /// Nothing in this function executes or interprets `bytes`.
    pub fn insert(&self, hash: &str, bytes: &[u8]) -> Result<(), io::Error> {
        // Write to a temp file so a crash mid-write cannot leave a partial
        // entry under the hash name.
        let tmp = self.root.join(format!("{hash}.tmp"));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(tmp, self.root.join(hash))?;
        Ok(())
    }

    /// The directory this cache is rooted at.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// The platform-specific parent directory for the deed cache.
fn platform_cache_root() -> Result<PathBuf, io::Error> {
    #[cfg(target_os = "windows")]
    {
        let local = std::env::var("LOCALAPPDATA").ok();
        windows_cache_root(local.as_deref())
    }

    #[cfg(target_os = "macos")]
    {
        let home = home_dir()?;
        Ok(home.join("Library").join("Caches").join("deed"))
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        // XDG Base Directory Specification (Linux and compatible). An empty
        // XDG_CACHE_HOME means the same as an unset one, not a cache in the
        // current directory.
        let home = home_dir()?;
        let xdg = std::env::var("XDG_CACHE_HOME").ok();
        Ok(linux_cache_root(xdg.as_deref(), &home))
    }
}

/// The cache root the XDG base directory specification asks for.
#[cfg(any(not(any(target_os = "windows", target_os = "macos")), test))]
fn linux_cache_root(xdg_cache_home: Option<&str>, home: &Path) -> PathBuf {
    match xdg_cache_home {
        Some(xdg) if !xdg.trim().is_empty() => PathBuf::from(xdg).join("deed"),
        _ => home.join(".cache").join("deed"),
    }
}

/// The Windows cache root from `%LOCALAPPDATA%`.
///
/// An empty value names the current directory if turned into a `PathBuf`,
/// which would put the cache beside whatever the user was doing rather than
/// under their profile, and would make two shells in different directories
/// disagree about where the cache is. Treat empty or whitespace-only as
/// unset.
#[cfg(any(target_os = "windows", test))]
fn windows_cache_root(local: Option<&str>) -> Result<PathBuf, io::Error> {
    match local {
        Some(value) if !value.trim().is_empty() => {
            Ok(PathBuf::from(value).join("deed").join("cache"))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "%LOCALAPPDATA% is not set; cannot locate the deed cache",
        )),
    }
}

/// The user's home directory.
///
/// `std::env::home_dir` was deprecated for Windows edge cases that do not
/// apply on macOS or Linux, so the remaining platforms read `HOME` directly.
#[cfg(not(target_os = "windows"))]
fn home_dir() -> Result<PathBuf, io::Error> {
    std::env::var("HOME")
        .map(PathBuf::from)
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "$HOME is not set"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_xdg_cache_home_falls_back_to_home() {
        let home = Path::new("/home/tester");
        assert_eq!(
            linux_cache_root(None, home),
            PathBuf::from("/home/tester/.cache/deed")
        );
        assert_eq!(
            linux_cache_root(Some(""), home),
            PathBuf::from("/home/tester/.cache/deed"),
            "an empty XDG_CACHE_HOME is unset, not the current directory"
        );
        assert_eq!(
            linux_cache_root(Some("   "), home),
            PathBuf::from("/home/tester/.cache/deed"),
            "a whitespace-only XDG_CACHE_HOME is unset"
        );
        assert_eq!(
            linux_cache_root(Some("/tmp/cache"), home),
            PathBuf::from("/tmp/cache/deed")
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn home_directory_comes_from_home() {
        let expected = std::env::var("HOME").expect("the test runner should set HOME");
        assert!(!expected.is_empty());
        assert_eq!(home_dir().unwrap(), PathBuf::from(expected));
    }

    /// A freshly created cache does not contain anything.
    #[test]
    fn empty_cache_contains_nothing() {
        let dir = std::env::temp_dir().join(format!(
            "deed-fetch-empty-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let cache = Cache::at(dir.clone()).unwrap();
        assert!(!cache.contains("abc123"));
        std::fs::remove_dir_all(dir).ok();
    }

    /// After inserting bytes under a hash, `contains` returns true and the
    /// path can be read back.
    #[test]
    fn inserted_bytes_are_present_and_readable() {
        let dir = std::env::temp_dir().join(format!(
            "deed-fetch-insert-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let cache = Cache::at(dir.clone()).unwrap();
        let hash = "deadbeef";
        let content = b"hello world";

        cache.insert(hash, content).unwrap();

        assert!(cache.contains(hash));
        let stored = std::fs::read(cache.path(hash)).unwrap();
        assert_eq!(stored, content);

        std::fs::remove_dir_all(dir).ok();
    }

    /// Inserting the same bytes twice is safe: the second insert overwrites
    /// the temporary file and renames it over the existing entry.
    #[test]
    fn double_insert_is_safe() {
        let dir = std::env::temp_dir().join(format!(
            "deed-fetch-double-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let cache = Cache::at(dir.clone()).unwrap();
        let hash = "cafebabe";
        let content = b"idempotent";

        cache.insert(hash, content).unwrap();
        cache.insert(hash, content).unwrap();

        let stored = std::fs::read(cache.path(hash)).unwrap();
        assert_eq!(stored, content);

        std::fs::remove_dir_all(dir).ok();
    }
}

#[cfg(test)]
mod windows_root_tests {
    use super::*;

    #[test]
    fn an_empty_localappdata_is_refused_rather_than_becoming_relative() {
        assert!(windows_cache_root(None).is_err());
        assert!(windows_cache_root(Some("")).is_err());
        assert!(windows_cache_root(Some("   ")).is_err());
        assert_eq!(
            windows_cache_root(Some("C:\\Users\\tester\\AppData\\Local")).unwrap(),
            PathBuf::from("C:\\Users\\tester\\AppData\\Local")
                .join("deed")
                .join("cache")
        );
    }
}

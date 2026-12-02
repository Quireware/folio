//! Desktop directory listing. File bytes are not read.

use std::fs;
use std::path::{Component, Path};
use std::time::UNIX_EPOCH;

use crate::list::{ListedPath, PartialListing};
use crate::stage::PlatformError;

/// Walk `root` and return listing metadata for every file and directory under it.
///
/// Symlinks are skipped. The root itself is not an entry.
///
/// # Errors
///
/// Returns an error when a directory in the walk cannot be read.
pub fn list_directory(root: &Path) -> Result<Vec<ListedPath>, PlatformError> {
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    Ok(out)
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<ListedPath>) -> Result<(), PlatformError> {
    let entries = fs::read_dir(dir)?;
    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        let Some(relative) = relative_to(root, &path) else {
            continue;
        };
        let meta = entry.metadata()?;
        out.push(ListedPath {
            relative,
            size: Some(meta.len()),
            modified_ms: modified_ms(&meta),
            mime: None,
            is_dir: file_type.is_dir(),
        });
        if file_type.is_dir() {
            walk(root, &path, out)?;
        }
    }
    Ok(())
}

/// Walk `root` like [`list_directory`], but record each subdirectory that cannot be read and
/// carry on, so one restricted directory does not hide its siblings. `progress` sees each
/// entry as soon as it is listed, so a long walk can report how far it has gone.
///
/// # Errors
///
/// Returns an error only when `root` itself, or an entry directly inside it, cannot be read.
pub fn list_directory_partial(
    root: &Path,
    progress: &mut dyn FnMut(&ListedPath),
) -> Result<PartialListing, PlatformError> {
    let mut listing = PartialListing::default();
    walk_partial(root, root, &mut listing, progress)?;
    Ok(listing)
}

fn walk_partial(
    root: &Path,
    dir: &Path,
    listing: &mut PartialListing,
    progress: &mut dyn FnMut(&ListedPath),
) -> Result<(), PlatformError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        let Some(relative) = relative_to(root, &path) else {
            continue;
        };
        let meta = entry.metadata()?;
        let is_dir = file_type.is_dir();
        listing.entries.push(ListedPath {
            // clone: the listing keeps one copy and the unreadable list may need another
            relative: relative.clone(),
            size: Some(meta.len()),
            modified_ms: modified_ms(&meta),
            mime: None,
            is_dir,
        });
        if let Some(listed) = listing.entries.last() {
            progress(listed);
        }
        if is_dir {
            if let Err(error) = walk_partial(root, &path, listing, progress) {
                tracing::debug!(%error, %relative, "a library subdirectory could not be read");
                listing.unreadable.push(relative);
            }
        }
    }
    Ok(())
}

fn relative_to(root: &Path, path: &Path) -> Option<String> {
    let stripped = path.strip_prefix(root).ok()?;
    let mut relative = String::new();
    for (index, component) in stripped.components().enumerate() {
        let Component::Normal(part) = component else {
            return None;
        };
        let part = part.to_str()?;
        if part.is_empty() || part.contains('\0') {
            return None;
        }
        if index > 0 {
            relative.push('/');
        }
        relative.push_str(part);
    }
    if relative.is_empty() {
        None
    } else {
        Some(relative)
    }
}

fn modified_ms(meta: &fs::Metadata) -> Option<i64> {
    let modified = meta.modified().ok()?;
    let elapsed = modified.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(elapsed.as_millis()).ok()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{list_directory, list_directory_partial};

    #[test]
    fn directory_listing_does_not_need_file_contents() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("folio-list-{nanos}"));
        fs::create_dir(&root).expect("root");
        fs::write(root.join("note.txt"), b"hello").expect("file");
        let listed = list_directory(&root).expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].relative, "note.txt");
        assert_eq!(listed[0].size, Some(5));
        assert!(listed[0].modified_ms.is_some());
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn partial_listing_keeps_siblings_of_an_unreadable_directory() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().expect("root");
        fs::create_dir(root.path().join("open")).expect("open");
        fs::write(root.path().join("open/book.epub"), b"epub").expect("book");
        fs::create_dir(root.path().join("locked")).expect("locked");
        fs::write(root.path().join("locked/hidden.epub"), b"epub").expect("hidden");
        let locked = root.path().join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("lock");
        let readable_anyway = fs::read_dir(&locked).is_ok();
        let partial = list_directory_partial(root.path(), &mut |_| {});
        let whole = list_directory(root.path());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("unlock");

        let partial = partial.expect("partial listing");
        let names = partial
            .entries
            .iter()
            .map(|entry| entry.relative.as_str())
            .collect::<Vec<_>>();
        assert!(names.contains(&"open/book.epub"));
        assert!(names.contains(&"locked"));
        if readable_anyway {
            return;
        }
        assert!(!names.contains(&"locked/hidden.epub"));
        assert_eq!(partial.unreadable, ["locked"]);
        assert!(whole.is_err());
    }

    #[test]
    fn partial_listing_fails_only_for_the_root() {
        let root = tempfile::tempdir().expect("root");
        assert!(list_directory_partial(&root.path().join("missing"), &mut |_| {}).is_err());
        let empty = list_directory_partial(root.path(), &mut |_| {}).expect("empty");
        assert!(empty.entries.is_empty());
        assert!(empty.unreadable.is_empty());
    }

    #[test]
    fn partial_listing_reports_each_entry_as_it_goes() {
        let root = tempfile::tempdir().expect("root");
        fs::create_dir(root.path().join("a")).expect("a");
        fs::write(root.path().join("a/one.epub"), b"1").expect("one");
        fs::write(root.path().join("two.epub"), b"2").expect("two");
        let mut reported = Vec::new();
        let listing = list_directory_partial(root.path(), &mut |entry| {
            reported.push(entry.relative.clone());
        })
        .expect("listing");
        let listed = listing
            .entries
            .iter()
            .map(|entry| entry.relative.clone())
            .collect::<Vec<_>>();
        assert_eq!(reported, listed);
        assert_eq!(reported.len(), 3);
    }
}

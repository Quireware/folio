//! Library folders: the folders the user has chosen to scan, the checks a typed or browsed
//! path must pass, how a book id is found on disk, which saved state an edit carries, the
//! first-run migration from the five fixed folders, and the in-app folder browser.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use folio_library::{cover_cache_path, legacy_cover_cache_path};
use folio_storage::{save_library_paths, Database, IdMove, LIBRARY_PATHS_KEY};

use crate::session::{book_path, SessionError, LIBRARY_FOLDERS};

/// Parent of the five folders Folio scanned before folders were configurable.
pub const DEFAULT_PARENT: &str = "/storage/emulated/0";

/// Where Android mounts shared storage volumes, SD cards included.
pub const STORAGE_ROOT: &str = "/storage";

/// The mount table of this process. Android lists every mounted volume here, although it
/// does not let an app list `/storage` itself.
const MOUNT_TABLE: &str = "/proc/self/mounts";

/// One configured library folder: a canonical absolute directory path, stored as UTF-8.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct LibraryFolder(String);

impl LibraryFolder {
    /// The stored path.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The stored path as a [`Path`].
    pub fn path(&self) -> &Path {
        Path::new(&self.0)
    }

    /// The part of `id` beneath this folder: `Some("")` when `id` is the folder itself, the
    /// remainder for a book inside it, and `None` for any other id.
    ///
    /// ```
    /// let folders = folio_app::library_paths::parse_folders("/a/Books");
    /// assert_eq!(folders[0].relative("/a/Books"), Some(""));
    /// assert_eq!(folders[0].relative("/a/Books/x.epub"), Some("x.epub"));
    /// assert_eq!(folders[0].relative("/a/Books2/x.epub"), None);
    /// ```
    pub fn relative<'a>(&self, id: &'a str) -> Option<&'a str> {
        beneath(&self.0, id)
    }

    /// Whether `id` is this folder or lies beneath it.
    pub fn covers(&self, id: &str) -> bool {
        self.relative(id).is_some()
    }

    /// Whether the folder still canonicalises to the stored path, so that it has not been
    /// unmounted or replaced by a link to somewhere else since the user chose it.
    pub fn resolves(&self) -> bool {
        fs::canonicalize(self.path()).is_ok_and(|canonical| canonical.as_path() == self.path())
    }
}

/// The part of `id` beneath `prefix`: `Some("")` when they are equal and `None` when `id`
/// lies elsewhere. Matching is by whole path components, so `/a/Books2` is not beneath
/// `/a/Books`.
pub fn beneath<'a>(prefix: &str, id: &'a str) -> Option<&'a str> {
    let rest = id.strip_prefix(prefix)?;
    if rest.is_empty() {
        Some("")
    } else {
        rest.strip_prefix('/')
    }
}

/// Why a typed or browsed path cannot be a library folder. Each message is shown under the
/// folder field.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathRejected {
    /// Nothing was entered.
    #[error("Enter a folder path.")]
    Empty,
    /// The path contains a line break, which the stored list cannot hold.
    #[error("A folder path cannot contain a line break.")]
    LineBreak,
    /// The path does not start at `/`.
    #[error("Enter a full path that starts with /.")]
    Relative,
    /// Nothing exists at the path.
    #[error("{0} does not exist.")]
    Missing(String),
    /// The path names something other than a folder.
    #[error("{0} is not a folder.")]
    NotFolder(String),
    /// The folder exists but cannot be listed; the second field is the system's reason.
    #[error("Folio cannot read {0}: {1}.")]
    Unreadable(String, String),
    /// The folder's canonical path is not valid UTF-8.
    #[error("{0} has characters Folio cannot store.")]
    NotUtf8(String),
    /// The path is the filesystem root.
    #[error("Choose a folder inside /, not / itself.")]
    Root,
    /// The folder is already in the list.
    #[error("{0} is already a library folder.")]
    Listed(String),
    /// The folder lies inside a listed folder.
    #[error("This folder is inside {0}, which is already a library folder.")]
    Inside(String),
    /// The folder contains a listed folder.
    #[error("This folder contains {0}. Remove {0} first.")]
    Contains(String),
    /// The folder is, contains, or lies inside Folio's own files directory.
    #[error("Folio keeps its own files in {0}. Choose another folder.")]
    AppFiles(String),
}

/// Check a typed or browsed path and return the folder to store.
///
/// The input is trimmed and canonicalised. `editing` is left out of the overlap checks, so
/// a folder can be edited to itself or to a folder inside it. `app_dir` is Folio's own files
/// directory, which can never be scanned.
///
/// # Errors
///
/// Returns the [`PathRejected`] case to show the user.
pub fn check_library_path(
    input: &str,
    folders: &[LibraryFolder],
    editing: Option<&LibraryFolder>,
    app_dir: &Path,
) -> Result<LibraryFolder, PathRejected> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(PathRejected::Empty);
    }
    if trimmed.contains(['\n', '\r']) {
        return Err(PathRejected::LineBreak);
    }
    if !trimmed.starts_with('/') {
        return Err(PathRejected::Relative);
    }
    let canonical = match fs::canonicalize(trimmed) {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(PathRejected::Missing(trimmed.to_owned()));
        }
        Err(error) => {
            return Err(PathRejected::Unreadable(
                trimmed.to_owned(),
                error.to_string(),
            ));
        }
    };
    if canonical.parent().is_none() {
        return Err(PathRejected::Root);
    }
    if !canonical.is_dir() {
        return Err(PathRejected::NotFolder(trimmed.to_owned()));
    }
    if let Err(error) = fs::read_dir(&canonical) {
        return Err(PathRejected::Unreadable(
            trimmed.to_owned(),
            error.to_string(),
        ));
    }
    let Some(text) = canonical.to_str() else {
        return Err(PathRejected::NotUtf8(trimmed.to_owned()));
    };
    let folder = LibraryFolder(text.to_owned());
    for listed in folders.iter().filter(|listed| Some(*listed) != editing) {
        if *listed == folder {
            return Err(PathRejected::Listed(listed.as_str().to_owned()));
        }
        if listed.covers(folder.as_str()) {
            return Err(PathRejected::Inside(listed.as_str().to_owned()));
        }
        if folder.covers(listed.as_str()) {
            return Err(PathRejected::Contains(listed.as_str().to_owned()));
        }
    }
    // A files directory that does not exist yet cannot be canonicalised; compare it as given.
    let app = fs::canonicalize(app_dir).unwrap_or_else(|_| app_dir.to_path_buf());
    if canonical.starts_with(&app) || app.starts_with(&canonical) {
        return Err(PathRejected::AppFiles(app.display().to_string()));
    }
    Ok(folder)
}

/// Read the stored list: one folder per line, ignoring any line that is not an absolute path.
pub fn parse_folders(value: &str) -> Vec<LibraryFolder> {
    value
        .lines()
        .filter(|line| line.starts_with('/'))
        .map(|line| LibraryFolder(line.to_owned()))
        .collect()
}

/// The stored form of `folders`, one per line.
pub fn join_folders(folders: &[LibraryFolder]) -> String {
    folders
        .iter()
        .map(LibraryFolder::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The file or folder on disk for book `id`.
///
/// # Errors
///
/// Returns [`SessionError::Escape`] when no folder covers `id` or the rest of the id leaves
/// its folder, and [`SessionError::FolderUnavailable`] when the covering folder no longer
/// resolves to itself.
pub fn locate(folders: &[LibraryFolder], id: &str) -> Result<PathBuf, SessionError> {
    let (folder, relative) = folders
        .iter()
        .find_map(|folder| folder.relative(id).map(|relative| (folder, relative)))
        .ok_or(SessionError::Escape)?;
    if !folder.resolves() {
        return Err(SessionError::FolderUnavailable(folder.as_str().to_owned()));
    }
    if relative.is_empty() {
        return Ok(folder.path().to_path_buf());
    }
    book_path(folder.path(), relative)
}

/// One exact id move for each catalogued book that an edit from `old` to `new` carries.
///
/// A book that `new` already covers keeps its id, since ids are absolute and the file has
/// not moved. Any other book under `old` moves when the same relative path exists under
/// `new`, is not a symlink, and is not already a catalogue id. The rest keep their ids, so
/// their saved state returns if `old` is added again.
pub fn edit_moves(old: &LibraryFolder, new: &LibraryFolder, catalog_ids: &[String]) -> Vec<IdMove> {
    let known = catalog_ids
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    catalog_ids
        .iter()
        .filter(|id| !new.covers(id))
        .filter_map(|id| {
            let relative = old.relative(id)?;
            let target = if relative.is_empty() {
                new.as_str().to_owned()
            } else {
                format!("{}/{relative}", new.as_str())
            };
            let present = fs::symlink_metadata(&target)
                .is_ok_and(|metadata| !metadata.file_type().is_symlink());
            if present && !known.contains(target.as_str()) {
                Some(IdMove::Single {
                    // clone: the move owns its old id; the catalogue list stays with the caller
                    from: id.clone(),
                    to: target,
                })
            } else {
                None
            }
        })
        .collect()
}

/// Outcome of [`ensure_library_paths`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderList {
    /// The stored or newly adopted list.
    Ready(Vec<LibraryFolder>),
    /// The default parent exists but could not be read, so the first-run migration waits.
    Pending,
}

/// Return the folder list, adopting the default folders on the first run.
///
/// The presence of the stored key, even with an empty value, records that the migration has
/// run. When it is absent and `parent` does not exist, an empty list is stored. When
/// `parent`, or one of the default folders, exists but cannot be read, nothing is written
/// and [`FolderList::Pending`] is returned so that the next scan tries again. Otherwise the
/// default folders that are directories become the list, every saved id under a default
/// name becomes absolute, and cover files move to their digest names.
///
/// # Errors
///
/// Returns an error when the database cannot be read or written.
pub fn ensure_library_paths(
    db: &Database,
    parent: &Path,
    cover_dir: &Path,
) -> Result<FolderList, SessionError> {
    if let Some(stored) = stored_value(db)? {
        return Ok(FolderList::Ready(parse_folders(&stored)));
    }
    let adoption = match fs::read_dir(parent) {
        Ok(_) => match adopt_defaults(parent) {
            Some(adoption) => adoption,
            None => return Ok(FolderList::Pending),
        },
        Err(error) if error.kind() == ErrorKind::NotFound => Adoption {
            folders: Vec::new(),
            moves: Vec::new(),
        },
        Err(error) => {
            tracing::debug!(%error, parent = %parent.display(), "first-run migration waits for storage access");
            return Ok(FolderList::Pending);
        }
    };
    let moved = save_library_paths(db, &join_folders(&adoption.folders), adoption.moves)?;
    for (old, new) in &moved {
        rename_cover(
            &legacy_cover_cache_path(cover_dir, old),
            &cover_cache_path(cover_dir, new),
        );
    }
    Ok(FolderList::Ready(adoption.folders))
}

/// The committed folder list. It is empty before the first-run migration.
///
/// # Errors
///
/// Returns an error when the settings cannot be read.
pub fn library_folders(db: &Database) -> Result<Vec<LibraryFolder>, SessionError> {
    Ok(stored_value(db)?
        .map(|value| parse_folders(&value))
        .unwrap_or_default())
}

/// Whether the first-run migration has stored a list.
///
/// # Errors
///
/// Returns an error when the settings cannot be read.
pub fn migrated(db: &Database) -> Result<bool, SessionError> {
    Ok(stored_value(db)?.is_some())
}

/// Store `folders` and apply `moves` in one transaction, then rename the covers of the books
/// that moved.
///
/// # Errors
///
/// Returns an error when the database write fails; nothing is stored in that case.
pub fn save_folders(
    db: &Database,
    folders: &[LibraryFolder],
    moves: Vec<IdMove>,
    cover_dir: &Path,
) -> Result<(), SessionError> {
    let moved = save_library_paths(db, &join_folders(folders), moves)?;
    for (old, new) in &moved {
        rename_cover(
            &cover_cache_path(cover_dir, old),
            &cover_cache_path(cover_dir, new),
        );
    }
    Ok(())
}

fn stored_value(db: &Database) -> Result<Option<String>, SessionError> {
    Ok(db
        .settings()?
        .into_iter()
        .find(|(key, _)| key == LIBRARY_PATHS_KEY)
        .map(|(_, value)| value))
}

/// The default folders that exist under a readable parent, and the moves that make the old
/// relative ids absolute.
struct Adoption {
    folders: Vec<LibraryFolder>,
    moves: Vec<IdMove>,
}

/// `None` when a default folder exists but cannot be inspected.
fn adopt_defaults(parent: &Path) -> Option<Adoption> {
    let base = fs::canonicalize(parent).ok()?;
    let mut adoption = Adoption {
        folders: Vec::new(),
        moves: Vec::new(),
    };
    for name in LIBRARY_FOLDERS {
        let path = base.join(name);
        let target = match fs::metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {
                let folder = LibraryFolder(fs::canonicalize(&path).ok()?.to_str()?.to_owned());
                // clone: the list keeps the folder and the move needs its path as the new prefix
                let target = folder.as_str().to_owned();
                adoption.folders.push(folder);
                target
            }
            Ok(_) => path.to_str()?.to_owned(),
            Err(error) if error.kind() == ErrorKind::NotFound => path.to_str()?.to_owned(),
            Err(error) => {
                tracing::debug!(%error, folder = %path.display(), "first-run migration waits for storage access");
                return None;
            }
        };
        adoption.moves.push(IdMove::Subtree {
            from: name.to_owned(),
            to: target,
        });
    }
    Some(adoption)
}

/// Move a cover file to the name of the book's new id. A missing source needs nothing. When
/// the rename fails, the destination is removed so that a stale cover cannot win over a
/// fresh extraction.
fn rename_cover(from: &Path, to: &Path) {
    match fs::rename(from, to) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            tracing::debug!(%error, from = %from.display(), "cover was not renamed");
            if let Err(remove) = fs::remove_file(to) {
                if remove.kind() != ErrorKind::NotFound {
                    tracing::debug!(%remove, to = %to.display(), "stale cover stayed behind");
                }
            }
        }
    }
}

/// One folder the browser lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserEntry {
    /// Text on the button.
    pub label: String,
    /// Absolute path opened by a tap.
    pub path: String,
}

/// The in-app folder browser. It is at the top level when [`FolderBrowser::at`] is `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderBrowser {
    storage: PathBuf,
    mount_table: String,
    at: Option<String>,
    entries: Vec<BrowserEntry>,
    error: Option<String>,
}

impl FolderBrowser {
    /// A browser at the top level, built from the volumes under `storage`.
    pub fn new(storage: &Path) -> Self {
        let mount_table = fs::read_to_string(MOUNT_TABLE).unwrap_or_else(|error| {
            tracing::debug!(%error, "the mount table could not be read");
            String::new()
        });
        let mut browser = Self {
            storage: storage.to_path_buf(),
            mount_table,
            at: None,
            entries: Vec::new(),
            error: None,
        };
        browser.top();
        browser
    }

    /// Return to the top level.
    pub fn top(&mut self) {
        self.at = None;
        self.error = None;
        self.entries = top_folders(&self.storage, &self.mount_table)
            .into_iter()
            .map(|path| BrowserEntry {
                // clone: the top level shows each folder's full path as its label
                label: path.clone(),
                path,
            })
            .collect();
    }

    /// Open `path` and list its subfolders. When it cannot be listed, the browser stays where
    /// it was and records the error.
    pub fn open(&mut self, path: &str) {
        match subfolders(Path::new(path)) {
            Ok(names) => {
                self.entries = names
                    .into_iter()
                    .map(|name| BrowserEntry {
                        path: child(path, &name),
                        label: name,
                    })
                    .collect();
                self.at = Some(path.to_owned());
                self.error = None;
            }
            Err(error) => self.error = Some(format!("Folio cannot open {path}: {error}.")),
        }
    }

    /// Go to the parent folder, or to the top level from a top-level folder.
    pub fn up(&mut self) {
        let Some(at) = self.at.as_deref() else {
            return;
        };
        if top_folders(&self.storage, &self.mount_table)
            .iter()
            .any(|top| top == at)
        {
            self.top();
            return;
        }
        let parent = Path::new(at)
            .parent()
            .and_then(Path::to_str)
            .map(str::to_owned);
        match parent {
            Some(parent) => self.open(&parent),
            None => self.top(),
        }
    }

    /// The folder being shown, or `None` at the top level.
    pub fn at(&self) -> Option<&str> {
        self.at.as_deref()
    }

    /// Folders to show.
    pub fn entries(&self) -> &[BrowserEntry] {
        &self.entries
    }

    /// The last listing error, if the last tap failed.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

/// Folders the browser starts from: `emulated/0` under `storage`, then each other readable
/// volume directly under `storage` except `emulated`, `self` and dot-folders, sorted. `/` when
/// there is none.
///
/// Android lets an app pass through `/storage` but not list it, so volumes are also taken from
/// `mount_table`, the text of `/proc/self/mounts`, in which every mounted volume appears.
pub fn top_folders(storage: &Path, mount_table: &str) -> Vec<String> {
    let mut top = Vec::new();
    let primary = storage.join("emulated").join("0");
    if primary.is_dir() {
        if let Some(text) = primary.to_str() {
            top.push(text.to_owned());
        }
    }
    let mut candidates = match fs::read_dir(storage) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect::<Vec<_>>(),
        // Android refuses to list `/storage`, and the desktop host has none.
        Err(_) => Vec::new(),
    };
    candidates.extend(
        mount_table
            .lines()
            .filter_map(|line| line.split_whitespace().nth(1))
            .map(PathBuf::from)
            .filter(|point| point.parent() == Some(storage)),
    );
    let mut volumes = candidates
        .into_iter()
        .filter(|path| {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                return false;
            };
            !matches!(name, "emulated" | "self")
                && !name.starts_with('.')
                && path.is_dir()
                && fs::read_dir(path).is_ok()
        })
        .filter_map(|path| path.into_os_string().into_string().ok())
        .collect::<Vec<_>>();
    volumes.sort();
    volumes.dedup();
    top.extend(volumes);
    if top.is_empty() {
        top.push("/".to_owned());
    }
    top
}

/// Subfolders of `dir`, without dot-folders, sorted without regard to case.
///
/// # Errors
///
/// Returns the error from listing `dir`.
pub fn subfolders(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || !entry.path().is_dir() {
            continue;
        }
        names.push(name);
    }
    names.sort_by_cached_key(|name| name.to_lowercase());
    Ok(names)
}

fn child(parent: &str, name: &str) -> String {
    if parent.ends_with('/') {
        format!("{parent}{name}")
    } else {
        format!("{parent}/{name}")
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use folio_library::{cover_cache_path, legacy_cover_cache_path};
    use folio_storage::{CatalogItem, Database, IdMove};

    use super::{
        beneath, check_library_path, edit_moves, ensure_library_paths, join_folders,
        library_folders, locate, migrated, parse_folders, save_folders, top_folders, BrowserEntry,
        FolderBrowser, FolderList, LibraryFolder, PathRejected,
    };
    use crate::session::{cover_dir, open_database, SessionError};

    fn app() -> &'static Path {
        Path::new("/nonexistent/folio-app")
    }

    fn text(path: &Path) -> &str {
        path.to_str().expect("utf-8 path")
    }

    fn folder(path: &Path) -> LibraryFolder {
        check_library_path(text(path), &[], None, app()).expect("library folder")
    }

    fn item(id: &str) -> CatalogItem {
        CatalogItem {
            id: id.to_owned(),
            source: id.to_owned(),
            label: id.to_owned(),
            file_type: "epub".to_owned(),
            size: None,
            modified_ms: None,
            series_guess: String::new(),
            series: None,
            title: id.to_owned(),
            page_count: None,
            image_child_count: None,
            fingerprint: "test".to_owned(),
            enriched_fingerprint: None,
        }
    }

    fn ids(db: &Database) -> Vec<String> {
        db.catalog()
            .expect("catalog")
            .into_iter()
            .map(|row| row.id)
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn check_trims_and_stores_the_canonical_folder() {
        let root = tempfile::tempdir().expect("root");
        let real = root.path().join("Books");
        fs::create_dir(&real).expect("books");
        std::os::unix::fs::symlink(&real, root.path().join("link")).expect("link");
        let typed = format!("  {}  ", text(&root.path().join("link")));
        let checked = check_library_path(&typed, &[], None, app()).expect("checked");
        assert_eq!(checked.path(), real.canonicalize().expect("canonical"));
        assert!(checked.resolves());
    }

    #[test]
    fn check_rejects_each_bad_path_with_its_own_sentence() {
        let root = tempfile::tempdir().expect("root");
        let base = root.path().canonicalize().expect("base");
        let books = base.join("Books");
        fs::create_dir_all(books.join("Series")).expect("series");
        fs::write(base.join("note.txt"), b"x").expect("note");
        let app_dir = base.join("app");
        fs::create_dir(&app_dir).expect("app");
        let listed = vec![folder(&books)];
        let owned = |path: &Path| text(path).to_owned();
        let cases = [
            (String::new(), PathRejected::Empty),
            ("   ".to_owned(), PathRejected::Empty),
            (format!("{}\n/x", text(&base)), PathRejected::LineBreak),
            ("Books".to_owned(), PathRejected::Relative),
            (
                owned(&base.join("missing")),
                PathRejected::Missing(owned(&base.join("missing"))),
            ),
            ("/".to_owned(), PathRejected::Root),
            (
                owned(&base.join("note.txt")),
                PathRejected::NotFolder(owned(&base.join("note.txt"))),
            ),
            (owned(&books), PathRejected::Listed(owned(&books))),
            (
                owned(&books.join("Series")),
                PathRejected::Inside(owned(&books)),
            ),
            (owned(&base), PathRejected::Contains(owned(&books))),
            (owned(&app_dir), PathRejected::AppFiles(owned(&app_dir))),
        ];
        for (input, expected) in cases {
            assert_eq!(
                check_library_path(&input, &listed, None, &app_dir),
                Err(expected),
                "{input:?}"
            );
        }
        assert_eq!(
            PathRejected::Contains(owned(&books)).to_string(),
            format!("This folder contains {0}. Remove {0} first.", owned(&books))
        );
    }

    #[test]
    fn editing_a_folder_may_keep_it_or_narrow_it() {
        let root = tempfile::tempdir().expect("root");
        let books = root.path().canonicalize().expect("base").join("Books");
        fs::create_dir_all(books.join("Series")).expect("series");
        let current = folder(&books);
        let listed = vec![current.clone()];
        assert_eq!(
            check_library_path(text(&books), &listed, Some(&current), app()),
            Ok(current.clone())
        );
        assert!(
            check_library_path(text(&books.join("Series")), &listed, Some(&current), app()).is_ok()
        );
    }

    #[cfg(unix)]
    #[test]
    fn check_reports_a_folder_it_cannot_list() {
        let root = tempfile::tempdir().expect("root");
        let locked = root.path().canonicalize().expect("base").join("locked");
        fs::create_dir(&locked).expect("locked");
        fs::set_permissions(&locked, Permissions::from_mode(0o000)).expect("lock");
        let readable_anyway = fs::read_dir(&locked).is_ok();
        let checked = check_library_path(text(&locked), &[], None, app());
        fs::set_permissions(&locked, Permissions::from_mode(0o755)).expect("unlock");
        if readable_anyway {
            return;
        }
        assert!(matches!(
            checked,
            Err(PathRejected::Unreadable(path, _)) if path == text(&locked)
        ));
    }

    #[test]
    fn stored_list_round_trips_and_skips_stray_lines() {
        let folders = parse_folders("/a/Books\n\nrelative\n/b/Comics");
        let paths = folders
            .iter()
            .map(LibraryFolder::as_str)
            .collect::<Vec<_>>();
        assert_eq!(paths, ["/a/Books", "/b/Comics"]);
        assert_eq!(join_folders(&folders), "/a/Books\n/b/Comics");
        assert!(parse_folders("").is_empty());
    }

    #[test]
    fn a_folder_covers_itself_and_what_lies_beneath_it() {
        let books = LibraryFolder("/a/Books".to_owned());
        assert_eq!(books.relative("/a/Books"), Some(""));
        assert_eq!(books.relative("/a/Books/x/y.epub"), Some("x/y.epub"));
        assert_eq!(books.relative("/a/Books2/y.epub"), None);
        assert_eq!(books.relative("Books/y.epub"), None);
        assert!(books.covers("/a/Books"));
        assert_eq!(beneath("/a/Books", "/a/Books2"), None);
    }

    #[cfg(unix)]
    #[test]
    fn locate_finds_books_and_refuses_escapes() {
        let root = tempfile::tempdir().expect("root");
        let base = root.path().canonicalize().expect("base");
        let books = base.join("Books");
        fs::create_dir(&books).expect("books");
        fs::write(books.join("Hello.epub"), b"epub").expect("hello");
        fs::write(base.join("secret.epub"), b"no").expect("secret");
        std::os::unix::fs::symlink(base.join("secret.epub"), books.join("link.epub"))
            .expect("link");
        fs::create_dir(base.join("Books2")).expect("sibling");
        fs::write(base.join("Books2/Other.epub"), b"epub").expect("other");
        let folders = vec![folder(&books)];

        let hello = locate(&folders, text(&books.join("Hello.epub"))).expect("hello");
        assert_eq!(hello, books.join("Hello.epub"));
        assert_eq!(locate(&folders, text(&books)).expect("image folder"), books);
        assert!(locate(&folders, text(&base.join("secret.epub"))).is_err());
        assert!(locate(&folders, text(&base.join("Books2/Other.epub"))).is_err());
        assert!(locate(&folders, &format!("{}/../secret.epub", text(&books))).is_err());
        assert!(locate(&folders, text(&books.join("link.epub"))).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn locate_refuses_a_folder_that_now_points_elsewhere() {
        let root = tempfile::tempdir().expect("root");
        let base = root.path().canonicalize().expect("base");
        let books = base.join("Books");
        fs::create_dir(&books).expect("books");
        fs::write(books.join("Hello.epub"), b"epub").expect("hello");
        let folders = vec![folder(&books)];
        let elsewhere = base.join("Elsewhere");
        fs::rename(&books, &elsewhere).expect("move");
        std::os::unix::fs::symlink(&elsewhere, &books).expect("swap");
        assert!(!folders[0].resolves());
        assert!(matches!(
            locate(&folders, text(&books.join("Hello.epub"))),
            Err(SessionError::FolderUnavailable(_))
        ));
    }

    #[test]
    fn edit_moves_only_books_found_at_the_new_folder() {
        let root = tempfile::tempdir().expect("root");
        let base = root.path().canonicalize().expect("base");
        let (old, new) = (base.join("Old"), base.join("New"));
        fs::create_dir_all(&old).expect("old");
        fs::create_dir_all(&new).expect("new");
        fs::write(old.join("x.epub"), b"x").expect("x");
        fs::write(old.join("y.epub"), b"y").expect("y");
        fs::write(new.join("x.epub"), b"x").expect("new x");
        let catalog = vec![
            text(&old.join("x.epub")).to_owned(),
            text(&old.join("y.epub")).to_owned(),
        ];
        let moves = edit_moves(&folder(&old), &folder(&new), &catalog);
        assert_eq!(
            moves,
            [IdMove::Single {
                from: text(&old.join("x.epub")).to_owned(),
                to: text(&new.join("x.epub")).to_owned(),
            }]
        );
    }

    #[test]
    fn edit_into_a_subfolder_never_lands_on_another_book() {
        let root = tempfile::tempdir().expect("root");
        let a = root.path().canonicalize().expect("base").join("A");
        let sub = a.join("sub");
        fs::create_dir_all(&sub).expect("sub");
        for name in ["x.epub", "z.epub"] {
            fs::write(a.join(name), b"a").expect("in a");
            fs::write(sub.join(name), b"sub").expect("in sub");
        }
        let catalog = vec![
            text(&a.join("x.epub")).to_owned(),
            text(&sub.join("x.epub")).to_owned(),
            text(&a.join("z.epub")).to_owned(),
        ];
        let moves = edit_moves(&folder(&a), &folder(&sub), &catalog);
        assert_eq!(
            moves,
            [IdMove::Single {
                from: text(&a.join("z.epub")).to_owned(),
                to: text(&sub.join("z.epub")).to_owned(),
            }]
        );
    }

    #[test]
    fn saving_an_edit_carries_progress_and_covers_for_found_books_only() {
        let root = tempfile::tempdir().expect("root");
        let base = root.path().canonicalize().expect("base");
        let (old, new) = (base.join("Old"), base.join("New"));
        fs::create_dir_all(&old).expect("old");
        fs::create_dir_all(&new).expect("new");
        fs::write(new.join("x.epub"), b"x").expect("new x");
        let files = tempfile::tempdir().expect("files");
        let db = open_database(files.path()).expect("db");
        let covers = cover_dir(files.path());
        let (x_old_path, y_old_path) = (old.join("x.epub"), old.join("y.epub"));
        let x_new_path = new.join("x.epub");
        let (x_old, y_old, x_new) = (text(&x_old_path), text(&y_old_path), text(&x_new_path));
        for id in [x_old, y_old] {
            db.upsert_item(item(id)).expect("item");
        }
        db.set_progress(x_old, "page:1").expect("x progress");
        db.set_progress(y_old, "page:2").expect("y progress");
        fs::write(cover_cache_path(&covers, x_old), b"jpeg").expect("cover");

        let (old_folder, new_folder) = (folder(&old), folder(&new));
        let moves = edit_moves(&old_folder, &new_folder, &ids(&db));
        save_folders(&db, std::slice::from_ref(&new_folder), moves, &covers).expect("save");

        assert_eq!(db.progress(x_new).expect("x").as_deref(), Some("page:1"));
        assert_eq!(db.progress(x_old).expect("old x"), None);
        assert_eq!(db.progress(y_old).expect("y").as_deref(), Some("page:2"));
        assert_eq!(
            fs::read(cover_cache_path(&covers, x_new)).expect("moved"),
            b"jpeg"
        );
        assert!(!cover_cache_path(&covers, x_old).exists());
        assert_eq!(library_folders(&db).expect("folders"), [new_folder]);
    }

    #[test]
    fn first_run_adopts_existing_default_folders_and_converts_ids() {
        let parent = tempfile::tempdir().expect("parent");
        let base = parent.path().canonicalize().expect("base");
        fs::create_dir(base.join("Books")).expect("books");
        fs::create_dir(base.join("Kids")).expect("kids");
        let files = tempfile::tempdir().expect("files");
        let db = open_database(files.path()).expect("db");
        let covers = cover_dir(files.path());
        db.upsert_item(item("Books")).expect("image folder");
        db.upsert_item(item("Books/Hello.epub")).expect("epub");
        db.set_progress("Kids/Gone.epub", "page:3").expect("orphan");
        db.set_progress("Documents/Old.pdf", "page:4")
            .expect("vanished folder");
        fs::write(
            legacy_cover_cache_path(&covers, "Books/Hello.epub"),
            b"jpeg",
        )
        .expect("cover");
        fs::write(legacy_cover_cache_path(&covers, "Books"), b"").expect("no cover");

        let listed = ensure_library_paths(&db, &base, &covers).expect("ensure");
        let books = text(&base.join("Books")).to_owned();
        let kids = text(&base.join("Kids")).to_owned();
        assert_eq!(
            listed,
            FolderList::Ready(parse_folders(&format!("{books}\n{kids}")))
        );
        assert_eq!(ids(&db), [books.clone(), format!("{books}/Hello.epub")]);
        let gone = format!("{kids}/Gone.epub");
        assert_eq!(db.progress(&gone).expect("gone").as_deref(), Some("page:3"));
        let old = format!("{}/Documents/Old.pdf", text(&base));
        assert_eq!(db.progress(&old).expect("old").as_deref(), Some("page:4"));
        let hello = format!("{books}/Hello.epub");
        assert_eq!(
            fs::read(cover_cache_path(&covers, &hello)).expect("moved"),
            b"jpeg"
        );
        assert!(cover_cache_path(&covers, &books).is_file());
        assert!(!legacy_cover_cache_path(&covers, "Books/Hello.epub").exists());

        let again = ensure_library_paths(&db, &base, &covers).expect("again");
        assert_eq!(again, listed);
        assert_eq!(ids(&db), [books.clone(), hello]);
    }

    #[cfg(unix)]
    #[test]
    fn first_run_waits_while_the_parent_cannot_be_read() {
        let parent = tempfile::tempdir().expect("parent");
        let base = parent.path().canonicalize().expect("base");
        fs::create_dir(base.join("Books")).expect("books");
        let files = tempfile::tempdir().expect("files");
        let db = open_database(files.path()).expect("db");
        let covers = cover_dir(files.path());
        db.upsert_item(item("Books/Hello.epub")).expect("item");
        fs::set_permissions(&base, Permissions::from_mode(0o000)).expect("lock");
        let readable_anyway = fs::read_dir(&base).is_ok();
        let waiting = ensure_library_paths(&db, &base, &covers);
        fs::set_permissions(&base, Permissions::from_mode(0o755)).expect("unlock");
        if !readable_anyway {
            assert_eq!(waiting.expect("waiting"), FolderList::Pending);
            assert!(!migrated(&db).expect("migrated"));
            assert_eq!(ids(&db), ["Books/Hello.epub"]);
        }
        let adopted = ensure_library_paths(&db, &base, &covers).expect("adopted");
        assert_eq!(
            adopted,
            FolderList::Ready(parse_folders(text(&base.join("Books"))))
        );
        assert!(migrated(&db).expect("migrated"));
    }

    #[test]
    fn first_run_without_a_parent_stores_an_empty_list_that_stays_empty() {
        let files = tempfile::tempdir().expect("files");
        let missing = files.path().join("no-such-parent");
        let covers = cover_dir(files.path());
        {
            let db = open_database(files.path()).expect("db");
            let listed = ensure_library_paths(&db, &missing, &covers).expect("ensure");
            assert_eq!(listed, FolderList::Ready(Vec::new()));
            assert!(migrated(&db).expect("migrated"));
        }
        fs::create_dir_all(missing.join("Books")).expect("books appear later");
        let db = open_database(files.path()).expect("reopen");
        let listed = ensure_library_paths(&db, &missing, &covers).expect("again");
        assert_eq!(listed, FolderList::Ready(Vec::new()));
    }

    #[test]
    fn browser_walks_in_and_out_and_reports_unlistable_folders() {
        let storage = tempfile::tempdir().expect("storage");
        let base = storage.path().canonicalize().expect("base");
        let primary = base.join("emulated/0");
        fs::create_dir_all(primary.join("Books/Series")).expect("books");
        fs::create_dir_all(primary.join("comics")).expect("comics");
        fs::create_dir_all(primary.join(".hidden")).expect("hidden");
        fs::write(primary.join("note.txt"), b"x").expect("file");
        fs::create_dir(base.join("ABCD-1234")).expect("card");
        fs::create_dir(base.join("self")).expect("self");

        let mut browser = FolderBrowser::new(&base);
        let tops = browser
            .entries()
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(tops, [text(&primary), text(&base.join("ABCD-1234"))]);
        assert_eq!(browser.at(), None);

        browser.open(text(&primary));
        let labels = browser
            .entries()
            .iter()
            .map(|entry| entry.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(labels, ["Books", "comics"]);
        let books = browser.entries()[0].path.clone();
        browser.open(&books);
        assert_eq!(browser.at(), Some(text(&primary.join("Books"))));
        browser.up();
        assert_eq!(browser.at(), Some(text(&primary)));
        browser.up();
        assert_eq!(browser.at(), None);

        browser.open(text(&base.join("missing")));
        assert_eq!(browser.at(), None);
        assert!(browser
            .error()
            .is_some_and(|error| error.starts_with("Folio cannot open")));
    }

    #[test]
    fn browser_starts_at_the_root_without_storage() {
        let browser = FolderBrowser::new(Path::new("/nonexistent/storage"));
        assert_eq!(
            browser.entries(),
            [BrowserEntry {
                label: "/".to_owned(),
                path: "/".to_owned(),
            }]
        );
    }

    #[cfg(unix)]
    #[test]
    fn top_folders_finds_a_mounted_volume_when_storage_cannot_be_listed() {
        let storage = tempfile::tempdir().expect("storage");
        let base = storage.path().canonicalize().expect("base");
        fs::create_dir_all(base.join("emulated/0")).expect("primary");
        fs::create_dir(base.join("4A21-0000")).expect("card");
        let table = format!(
            "/dev/fuse {0}/4A21-0000 fuse rw 0 0\n/dev/fuse {0}/emulated fuse rw 0 0\nproc /proc proc rw 0 0\n",
            text(&base)
        );
        fs::set_permissions(&base, Permissions::from_mode(0o100)).expect("traverse only");
        let listable_anyway = fs::read_dir(&base).is_ok();
        let found = top_folders(&base, &table);
        let unlisted = top_folders(&base, "");
        fs::set_permissions(&base, Permissions::from_mode(0o755)).expect("unlock");
        let primary = text(&base.join("emulated/0")).to_owned();
        let card = text(&base.join("4A21-0000")).to_owned();
        assert_eq!(found, [primary.clone(), card]);
        if !listable_anyway {
            assert_eq!(unlisted, [primary]);
        }
    }
}

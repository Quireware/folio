//! Cover files for the shelf. One thumbnail is written beside the database.

use std::collections::HashSet;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use folio_formats::{
    file_extension, natural_cmp, open_cb7, open_cbr, open_cbt, open_cbz, open_epub,
    render_pdf_png_scaled,
};
use folio_library::{cover_cache_path, cover_file_name};

use crate::catalogue::Catalogue;
use crate::library_paths::{locate, LibraryFolder};
use crate::session::{FileSource, SessionError};

/// First path segment of a cover address; the UI registers its asset handler under this name.
pub(crate) const COVER_ROUTE: &str = "covers";

/// Largest cover file the handler serves. Stored thumbnails are a few tens of kilobytes.
const MAX_COVER_BYTES: u64 = 1024 * 1024;

/// What the cover directory holds for a book.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cover {
    /// A thumbnail is stored and can be served.
    Stored,
    /// The book has no cover; an empty file records that.
    Missing,
}

/// The state stored for `id`, or `None` when its cover has not been made yet.
///
/// # Errors
///
/// Returns an error when the cover file exists but cannot be inspected.
pub(crate) fn cached_cover(dir: &Path, id: &str) -> Result<Option<Cover>, SessionError> {
    match fs::metadata(cover_cache_path(dir, id)) {
        Ok(meta) if meta.is_file() => Ok(Some(if meta.len() == 0 {
            Cover::Missing
        } else {
            Cover::Stored
        })),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Read the cached state, or extract a cover from the book in `folders` and store it.
///
/// `Missing` means this book has no cover. The empty file is how the next check knows not to
/// open it again.
///
/// # Errors
///
/// Returns an error when no configured folder holds the book, the book cannot be read, or
/// the thumbnail cannot be stored. A parser rejection is returned so the caller can retry.
pub(crate) fn materialise(
    dir: &Path,
    id: &str,
    folders: &[LibraryFolder],
    kind: &str,
) -> Result<Cover, SessionError> {
    if let Some(cover) = cached_cover(dir, id)? {
        return Ok(cover);
    }
    let marker = pending_path(dir, id);
    if fs::symlink_metadata(&marker).is_ok() {
        // The last attempt never returned, so reading this book ended the process; trying
        // again would end it on every launch.
        tracing::warn!(%id, "cover extraction ended the app last time; stored as no cover");
        write_atomic(&cover_cache_path(dir, id), &[])?;
        remove_marker(&marker);
        return Ok(Cover::Missing);
    }
    fs::create_dir_all(dir)?;
    fs::write(&marker, b"")?;
    let made = make_cover(dir, id, folders, kind);
    remove_marker(&marker);
    made
}

/// Marker that exists while [`materialise`] reads a book: `<digest>.pending` beside the
/// cover files. [`cover_file`] serves only `.cover` names, so it is never served.
fn pending_path(dir: &Path, id: &str) -> PathBuf {
    cover_cache_path(dir, id).with_extension("pending")
}

fn remove_marker(marker: &Path) {
    if let Err(error) = fs::remove_file(marker) {
        if error.kind() != ErrorKind::NotFound {
            tracing::warn!(%error, "cover marker stayed behind");
        }
    }
}

fn make_cover(
    dir: &Path,
    id: &str,
    folders: &[LibraryFolder],
    kind: &str,
) -> Result<Cover, SessionError> {
    let path = locate(folders, id)?;
    let extracted = extract_cover(&path, kind)?;
    let Some(bytes) = extracted else {
        write_atomic(&cover_cache_path(dir, id), &[])?;
        return Ok(Cover::Missing);
    };
    let Some(stored) = thumbnail_jpeg(&bytes) else {
        return Err(SessionError::Unsupported);
    };
    write_atomic(&cover_cache_path(dir, id), &stored)?;
    Ok(Cover::Stored)
}

/// Address the WebView loads a stored cover from; the `covers` asset handler serves it.
pub(crate) fn cover_src(id: &str) -> String {
    format!("/{COVER_ROUTE}/{}", cover_file_name(id))
}

/// Bytes and media type of the stored cover that a `/covers/<name>` request asks for.
///
/// `None` for any other path, a name that is not a digest name, anything but a regular file
/// (a symbolic link included), an empty or oversized file, and bytes that are neither JPEG nor
/// PNG. The cover directory is private to the app and only [`materialise`] writes it.
pub(crate) fn cover_file(dir: &Path, request_path: &str) -> Option<(Vec<u8>, &'static str)> {
    let name = request_path
        .strip_prefix('/')?
        .strip_prefix(COVER_ROUTE)?
        .strip_prefix('/')?;
    if !is_cover_name(name) {
        return None;
    }
    let path = dir.join(name);
    let listed = fs::symlink_metadata(&path).ok()?;
    if !listed.file_type().is_file() || listed.len() == 0 || listed.len() > MAX_COVER_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .ok()?
        .take(MAX_COVER_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || u64::try_from(bytes.len()).ok()? > MAX_COVER_BYTES {
        return None;
    }
    let media = image_media_type(&bytes)?;
    Some((bytes, media))
}

/// Whether `name` is a cover cache name: 64 lowercase hexadecimal digits and `.cover`.
fn is_cover_name(name: &str) -> bool {
    name.len() == 70
        && name.strip_suffix(".cover").is_some_and(|digest| {
            digest
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

fn image_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else {
        None
    }
}

/// The cover worker's walk through the library for one cover revision: on every call the
/// visible books come first, then the rest in title order from a cursor that only moves
/// forward, so each position is visited once per revision.
#[derive(Debug, Default)]
pub(crate) struct CoverQueue {
    revision: u64,
    cursor: usize,
    settled: HashSet<String>,
    failed: HashSet<String>,
}

impl CoverQueue {
    /// An empty walk for `revision`.
    pub(crate) fn new(revision: u64) -> Self {
        Self {
            revision,
            ..Self::default()
        }
    }

    /// The cover revision this walk belongs to.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// The next book to check: the first visible book not yet settled or failed in this
    /// revision, otherwise the next such book in title order. `None` when none is left.
    pub(crate) fn next(&mut self, visible: &[String], catalogue: &Catalogue) -> Option<String> {
        if let Some(id) = visible.iter().find(|id| self.is_open(id.as_str())) {
            // clone: the caller owns the id it is handed
            return Some(id.clone());
        }
        while let Some(id) = catalogue.title_id(self.cursor) {
            self.cursor = self.cursor.saturating_add(1);
            if self.is_open(id) {
                return Some(id.to_owned());
            }
        }
        None
    }

    /// Record that `id` now has a known state in this revision.
    pub(crate) fn settled(&mut self, id: String) {
        self.settled.insert(id);
    }

    /// Record that checking `id` failed; it is offered again only in a later revision.
    pub(crate) fn failed(&mut self, id: String) {
        self.failed.insert(id);
    }

    fn is_open(&self, id: &str) -> bool {
        !self.settled.contains(id) && !self.failed.contains(id)
    }
}

fn extract_cover(path: &Path, kind: &str) -> Result<Option<Vec<u8>>, SessionError> {
    match kind {
        "epub" => {
            let mut source = FileSource::open(path)?;
            Ok(open_epub(&mut source)?.cover)
        }
        "pdf" => match render_pdf_png_scaled(&fs::read(path)?, 0, 0.5) {
            Ok(png) => Ok(Some(png)),
            Err(error) => Err(error.into()),
        },
        "cbz" | "cb7" | "cbt" | "cbr" => comic_cover(path, kind),
        "image-folder" => folder_cover(path),
        _ => Ok(None),
    }
}

fn comic_cover(path: &Path, kind: &str) -> Result<Option<Vec<u8>>, SessionError> {
    let mut source = FileSource::open(path)?;
    let comic = match kind {
        "cbz" => open_cbz(&mut source, None)?,
        "cb7" => open_cb7(&mut source, None)?,
        "cbt" => open_cbt(&mut source, None)?,
        "cbr" => open_cbr(&mut source, None)?,
        _ => return Ok(None),
    };
    Ok(comic.cover)
}

fn folder_cover(path: &Path) -> Result<Option<Vec<u8>>, SessionError> {
    let mut sidecar = None;
    let mut names = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() || !file_type.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.eq_ignore_ascii_case("cover.jpg") {
            sidecar = Some(name);
            continue;
        }
        if name.eq_ignore_ascii_case("cover.png") && sidecar.is_none() {
            sidecar = Some(name);
            continue;
        }
        if is_image_name(&name) {
            names.push(name);
        }
    }
    if let Some(name) = sidecar {
        return Ok(Some(fs::read(path.join(name))?));
    }
    names.sort_by(|left, right| natural_cmp(left, right));
    let Some(name) = names.first() else {
        return Ok(None);
    };
    Ok(Some(fs::read(path.join(name))?))
}

fn is_image_name(name: &str) -> bool {
    let Some(extension) = file_extension(name) else {
        return false;
    };
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "avif"
    )
}

fn thumbnail_jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory(bytes).ok()?;
    let fitted = image.thumbnail(360, 540);
    let rgb = image::DynamicImage::ImageRgb8(fitted.to_rgb8());
    let mut encoded = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 70);
    rgb.write_with_encoder(encoder).ok()?;
    if encoded.is_empty() {
        None
    } else {
        Some(encoded)
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), SessionError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = temporary_path(path);
    fs::write(&temporary, bytes)?;
    match fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            if let Err(remove_error) = fs::remove_file(&temporary) {
                if remove_error.kind() != ErrorKind::NotFound {
                    tracing::debug!(%remove_error, "cover temporary file stayed behind");
                }
            }
            Err(error.into())
        }
    }
}

fn temporary_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(".tmp");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use folio_library::{cover_cache_path, cover_file_name};
    use folio_storage::CatalogItem;

    use super::{
        cached_cover, cover_file, cover_src, materialise, thumbnail_jpeg, Cover, CoverQueue,
    };
    use crate::catalogue::Catalogue;
    use crate::library_paths::parse_folders;

    #[test]
    fn thumbnail_jpeg_fits_a_flat_png() {
        let mut image = image::RgbImage::new(800, 1200);
        for pixel in image.pixels_mut() {
            *pixel = image::Rgb([20, 40, 60]);
        }
        let dynamic = image::DynamicImage::ImageRgb8(image);
        let mut png = std::io::Cursor::new(Vec::new());
        dynamic
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("png");
        let thumb = thumbnail_jpeg(png.get_ref()).expect("jpeg");
        assert!(thumb.starts_with(&[0xFF, 0xD8]));
        let decoded = image::load_from_memory(&thumb).expect("decoded");
        assert!(decoded.width() <= 360);
        assert!(decoded.height() <= 540);
        assert!(thumbnail_jpeg(b"not an image").is_none());
    }

    fn page_png(dir: &std::path::Path) {
        std::fs::create_dir_all(dir).expect("book");
        let mut image = image::RgbImage::new(20, 30);
        for pixel in image.pixels_mut() {
            *pixel = image::Rgb([9, 8, 7]);
        }
        image::DynamicImage::ImageRgb8(image)
            .save(dir.join("page.png"))
            .expect("png");
    }

    #[test]
    fn materialise_stores_a_folder_cover_and_an_empty_file_when_there_is_none() {
        let root = tempfile::tempdir().expect("dir");
        let library = root.path().canonicalize().expect("root").join("library");
        page_png(&library.join("Scans"));
        let folders = parse_folders(library.to_str().expect("utf-8"));
        let covers = root.path().join("covers");
        let scans = format!("{}/Scans", library.display());
        assert_eq!(cached_cover(&covers, &scans).expect("unknown"), None);
        let cover = super::materialise(&covers, &scans, &folders, "image-folder").expect("cover");
        assert_eq!(cover, Cover::Stored);
        std::fs::remove_dir_all(library.join("Scans")).expect("book gone");
        let again = super::materialise(&covers, &scans, &folders, "image-folder").expect("cached");
        assert_eq!(
            again,
            Cover::Stored,
            "the second call must not read the book"
        );
        std::fs::write(library.join("note.txt"), b"x").expect("note");
        let note = format!("{}/note.txt", library.display());
        let none = super::materialise(&covers, &note, &folders, "mobi").expect("stored");
        assert_eq!(none, Cover::Missing);
        assert_eq!(
            cached_cover(&covers, &note).expect("cached"),
            Some(Cover::Missing)
        );
        assert!(super::materialise(&covers, "/etc/passwd", &folders, "pdf").is_err());
    }

    #[test]
    fn materialise_stores_a_cover_for_a_long_absolute_id() {
        let root = tempfile::tempdir().expect("dir");
        let library = root.path().canonicalize().expect("root").join("library");
        let mut book = library.clone();
        for _ in 0..6 {
            book.push("a-rather-long-series-folder-name");
        }
        book.push("Gallery");
        page_png(&book);
        let id = book.to_str().expect("utf-8").to_owned();
        assert!(id.len() > 200);
        let folders = parse_folders(library.to_str().expect("utf-8"));
        let covers = root.path().join("covers");
        let cover = super::materialise(&covers, &id, &folders, "image-folder").expect("cover");
        assert_eq!(cover, Cover::Stored);
        assert!(cover_cache_path(&covers, &id).is_file());
        assert_eq!(
            cached_cover(&covers, &id).expect("cached"),
            Some(Cover::Stored)
        );
    }

    #[test]
    fn cover_file_serves_only_stored_images_by_digest_name() {
        let dir = tempfile::tempdir().expect("dir");
        let covers = dir.path();
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];
        let png = *b"\x89PNG\r\n\x1a\nrest";
        std::fs::write(cover_cache_path(covers, "jpeg"), jpeg).expect("jpeg");
        std::fs::write(cover_cache_path(covers, "png"), png).expect("png");
        std::fs::write(cover_cache_path(covers, "empty"), b"").expect("empty");
        std::fs::write(cover_cache_path(covers, "text"), b"not an image").expect("text");
        std::fs::write(
            cover_cache_path(covers, "large"),
            vec![0xFF; 1024 * 1024 + 1],
        )
        .expect("large");
        std::fs::write(covers.join("folio.sqlite"), b"private").expect("db");
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            cover_cache_path(covers, "jpeg"),
            cover_cache_path(covers, "link"),
        )
        .expect("link");

        assert_eq!(
            cover_src("jpeg"),
            format!("/covers/{}", cover_file_name("jpeg"))
        );
        let served = |id: &str| cover_file(covers, &cover_src(id));
        assert_eq!(served("jpeg"), Some((jpeg.to_vec(), "image/jpeg")));
        assert_eq!(served("png"), Some((png.to_vec(), "image/png")));
        for refused in ["empty", "text", "large", "absent"] {
            assert_eq!(served(refused), None, "{refused}");
        }
        #[cfg(unix)]
        assert_eq!(served("link"), None);
        let name = cover_file_name("jpeg");
        for path in [
            "/covers/../folio.sqlite".to_owned(),
            format!("/covers/{}.cover", name[..64].to_ascii_uppercase()),
            format!("/covers/{}", &name[..69]),
            format!("/covers/{}", name.replace(".cover", ".jpeg")),
            format!("/covers/{name}/more"),
            format!("/other/{name}"),
            format!("covers/{name}"),
        ] {
            assert_eq!(cover_file(covers, &path), None, "{path}");
        }
    }

    #[test]
    fn materialise_records_no_cover_when_the_last_attempt_never_returned() {
        let root = tempfile::tempdir().expect("dir");
        let library = root.path().canonicalize().expect("root").join("library");
        page_png(&library.join("Scans"));
        let folders = parse_folders(library.to_str().expect("utf-8"));
        let covers = root.path().join("covers");
        let scans = format!("{}/Scans", library.display());
        std::fs::create_dir_all(&covers).expect("covers");
        let marker = super::pending_path(&covers, &scans);
        std::fs::write(&marker, b"").expect("marker");
        std::fs::remove_dir_all(library.join("Scans")).expect("book gone");

        let cover =
            super::materialise(&covers, &scans, &folders, "image-folder").expect("recorded");

        assert_eq!(cover, Cover::Missing, "the book must not be read again");
        assert_eq!(
            cached_cover(&covers, &scans).expect("cached"),
            Some(Cover::Missing)
        );
        assert!(!marker.exists());
        let name = marker
            .file_name()
            .and_then(|name| name.to_str())
            .expect("name");
        assert_eq!(cover_file(&covers, &format!("/covers/{name}")), None);
    }

    #[test]
    fn materialise_leaves_no_marker_after_any_ending() {
        let root = tempfile::tempdir().expect("dir");
        let library = root.path().canonicalize().expect("root").join("library");
        page_png(&library.join("Scans"));
        std::fs::write(library.join("note.txt"), b"x").expect("note");
        std::fs::write(library.join("bad.epub"), b"not an epub").expect("bad");
        let folders = parse_folders(library.to_str().expect("utf-8"));
        let covers = root.path().join("covers");
        let scans = format!("{}/Scans", library.display());
        let note = format!("{}/note.txt", library.display());
        let bad = format!("{}/bad.epub", library.display());

        let stored = super::materialise(&covers, &scans, &folders, "image-folder").expect("stored");
        let missing = super::materialise(&covers, &note, &folders, "mobi").expect("missing");
        let failed = super::materialise(&covers, &bad, &folders, "epub");

        assert_eq!(stored, Cover::Stored);
        assert_eq!(missing, Cover::Missing);
        assert!(failed.is_err());
        assert_eq!(
            cached_cover(&covers, &bad).expect("unknown"),
            None,
            "a parse error is offered again later"
        );
        let leftovers = std::fs::read_dir(&covers)
            .expect("listing")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".pending"))
            .count();
        assert_eq!(leftovers, 0);
    }

    fn row(id: &str, title: &str) -> CatalogItem {
        CatalogItem {
            id: id.to_owned(),
            source: id.to_owned(),
            label: id.to_owned(),
            file_type: "epub".to_owned(),
            size: None,
            modified_ms: None,
            series_guess: String::new(),
            series: None,
            title: title.to_owned(),
            page_count: None,
            image_child_count: None,
            fingerprint: String::new(),
            enriched_fingerprint: None,
        }
    }

    #[test]
    fn cover_queue_offers_visible_books_first_then_walks_the_title_order_once() {
        let catalogue = Catalogue::new(vec![
            row("c", "Cherry"),
            row("a", "Apple"),
            row("b", "Banana"),
            row("d", "Damson"),
        ]);
        let mut queue = CoverQueue::new(1);
        let visible = vec!["c".to_owned()];
        let mut offered = Vec::new();
        while let Some(id) = queue.next(&visible, &catalogue) {
            // clone: the test keeps the order the queue offered
            offered.push(id.clone());
            if id == "b" {
                queue.failed(id);
            } else {
                queue.settled(id);
            }
        }
        assert_eq!(offered, ["c", "a", "b", "d"]);
        assert_eq!(
            queue.cursor,
            catalogue.len(),
            "each position is visited once"
        );
        assert_eq!(queue.revision(), 1);
        assert_eq!(queue.next(&visible, &catalogue), None);

        let mut rescan = CoverQueue::new(2);
        for id in ["a", "c", "d"] {
            rescan.settled(id.to_owned());
        }
        assert_eq!(rescan.next(&[], &catalogue).as_deref(), Some("b"));
    }

    #[test]
    fn folder_cover_uses_natural_order_sidecar_and_decodes_webp() {
        let root = tempfile::tempdir().expect("root");
        let base = root.path().canonicalize().expect("base");
        let natural = base.join("Natural");
        fs::create_dir(&natural).expect("natural");
        let two = flat_png(2, 2, [255, 0, 0]);
        let ten = flat_png(2, 2, [0, 0, 255]);
        fs::write(natural.join("10.png"), &ten).expect("10");
        fs::write(natural.join("2.png"), &two).expect("2");
        assert_eq!(
            super::folder_cover(&natural).expect("natural cover"),
            Some(two.clone())
        );

        let with_sidecar = base.join("WithSidecar");
        fs::create_dir(&with_sidecar).expect("sidecar");
        fs::write(with_sidecar.join("01.png"), &ten).expect("01");
        fs::write(with_sidecar.join("cover.png"), &two).expect("cover");
        assert_eq!(
            super::folder_cover(&with_sidecar).expect("sidecar cover"),
            Some(two)
        );

        let webp_dir = base.join("Webp");
        fs::create_dir(&webp_dir).expect("webp");
        let mut webp_bytes = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(2, 2, image::Rgb([10, 20, 30])))
            .write_to(
                &mut std::io::Cursor::new(&mut webp_bytes),
                image::ImageFormat::WebP,
            )
            .expect("encode webp");
        fs::write(webp_dir.join("01.webp"), &webp_bytes).expect("write webp");
        let covers = tempfile::tempdir().expect("covers");
        let folders = parse_folders(base.to_str().expect("utf-8"));
        let webp_id = webp_dir.to_str().expect("utf-8");
        assert_eq!(
            materialise(covers.path(), webp_id, &folders, "image-folder").expect("webp cover"),
            Cover::Stored
        );

        let bad_dir = base.join("Unsupported");
        fs::create_dir(&bad_dir).expect("bad");
        fs::write(bad_dir.join("01.avif"), b"not-a-decodable-avif").expect("avif");
        let bad_id = bad_dir.to_str().expect("utf-8");
        assert!(materialise(covers.path(), bad_id, &folders, "image-folder").is_err());
        assert_eq!(cached_cover(covers.path(), bad_id).expect("cached"), None);
    }

    fn flat_png(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(width, height, image::Rgb(rgb)))
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("png");
        out
    }
}

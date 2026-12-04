//! Reader shell. Compiled only for desktop and mobile targets.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

#[cfg(feature = "desktop")]
use dioxus::desktop::{
    tao::event as window_event, use_asset_handler, use_wry_event_handler, wry::http,
};
#[cfg(all(feature = "mobile", not(feature = "desktop")))]
use dioxus::mobile::{
    tao::event as window_event, use_asset_handler, use_wry_event_handler, wry::http,
};
use dioxus::prelude::*;
use folio_platform::SecretStore;
use folio_reader::{reading_action, ReadDirection, Side, TapZones, ZoneAction};

use crate::paginate::{boox_window, paginate};
use folio_storage::{ReadingStats, StoredServer, LIBRARY_PATHS_KEY};

use crate::catalogue::Catalogue;
use crate::chrome::{theme_attr, CHROME_CSS};
use crate::covers::{cached_cover, cover_file, materialise, Cover, CoverQueue, COVER_ROUTE};
use crate::folder_tree::FolderTree;
use crate::kavita::{add_kavita, forget_server, list_page, turn_page, update_kavita, ListPage};
use crate::library_paths::{
    ensure_library_paths, library_folders, parse_folders, FolderBrowser, FolderList, LibraryFolder,
    DEFAULT_PARENT,
};
use crate::session::{
    add_server, app_files_dir, begin_session, browse_message, chapter_locator, counted, cover_dir,
    edit_server, end_session, grouped, load_snapshot, open_at, open_database, page_data_url,
    page_locator, place_index, record_page_count, save_bookmark, save_place, save_setting,
    scan_libraries, LibrarySnapshot, OpenedBook, ScanProgress, SessionError,
};
use crate::shell::{self, continue_reading, Route};

mod collections;
mod folder_view;
mod folders;
mod icons;
mod kavita;
mod library;
mod page_drawer;
mod places;
mod reading;
mod rsvp;

use library::library_screen;
use page_drawer::{Drawn, PageDrawer};
use places::{history_screen, servers_screen, settings_screen, statistics_screen};
use reading::reading_screen;

/// The writer thread inside `Database` runs one job at a time, so callers share it without a
/// lock; anything that must not interleave with another caller is a single storage job.
static DATABASE: OnceLock<folio_storage::Database> = OnceLock::new();

type ModelSignal = Signal<AppModel, SyncStorage>;

/// Status and shelf message when no library folder is configured.
const NO_FOLDERS: &str = "No library folders. Add one in Settings → Library.";

/// Shortest gap between two scan progress updates, so an e-ink screen is not redrawn for
/// every file.
const PROGRESS_EVERY: Duration = Duration::from_secs(1);

/// Cards on one page of the Library grid and of search results, as on the Kavita Series panel.
const SHELF_PAGE: usize = 40;

/// Most covers the worker extracts from books in one batch.
const COVER_EXTRACTIONS: usize = 8;

/// Most books the worker checks in one batch, counting those whose cover is already stored.
const COVER_PROBES: usize = 256;

/// What a scan runs besides the local identity scan.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanScope {
    /// Launch and Rescan: Kavita download recovery and the saved-server rehome come first.
    Full,
    /// A library folder change: the local scan alone, so running downloads are untouched.
    Local,
}

/// Which local view the Library screen shows while Kavita is off.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LocalView {
    /// The title-ordered grid of the whole library.
    Shelf,
    /// The folder browser.
    Folders,
    /// Device-local collections spanning Shelf and Kavita.
    Collections,
}

struct AppModel {
    route: Route,
    status: String,
    scanning: bool,
    opening: bool,
    query: String,
    /// The catalogue, shared with renders and the cover worker.
    catalogue: Arc<Catalogue>,
    /// Row positions in `catalogue` that the shelf shows for `query`, in shelf order.
    listing: Arc<Vec<usize>>,
    /// Shelf page, counted from zero; `list_page` clamps it to the listing when drawn.
    shelf_page: usize,
    /// The local view the Library screen shows while Kavita is off.
    local_view: LocalView,
    /// The library folders as a tree, always built for `catalogue` and published with it.
    folder_tree: Arc<FolderTree>,
    /// The folder Folders shows; empty for the top level that several library folders share.
    folder: String,
    /// Row positions in `catalogue` that Folders shows: the books in `folder`, or the search
    /// results beneath it.
    folder_listing: Arc<Vec<usize>>,
    /// Folders page, counted from zero; `list_page` clamps it to the listing when drawn.
    folder_page: usize,
    progress: Vec<crate::shell::ShelfProgress>,
    history: Vec<String>,
    servers: Vec<StoredServer>,
    stats: ReadingStats,
    appearance: String,
    paper: String,
    font_px: u32,
    menu: bool,
    server_name: String,
    server_url: String,
    server_kind: String,
    server_secret: String,
    /// Id of the saved server the Servers form is editing. Empty means the form adds one.
    server_editing: String,
    open: Option<OpenState>,
    /// What the cover directory holds for each book the cover worker has checked.
    covers: BTreeMap<String, Cover>,
    covering: bool,
    /// Incremented by every completed scan, so that the cover worker checks every book again.
    cover_revision: u64,
    kavita: kavita::KavitaView,
    remote: Option<kavita::RemoteRead>,
    remote_epoch: u64,
    /// Incremented at each book opening; a PDF's drawer delivers pages only while the open
    /// book carries the value it was started with.
    pdf_epoch: u64,
    align: String,
    indent: bool,
    hide_progress: bool,
    follow_font: bool,
    fit: String,
    reading_mode: String,
    zoom: u8,
    /// Committed library folders, as Settings → Library lists them.
    library_paths: Vec<LibraryFolder>,
    /// Text in the library folder field.
    path_input: String,
    /// The folder the field is editing. `None` means the field adds one.
    path_editing: Option<LibraryFolder>,
    /// Sentence shown under the library folder field.
    path_error: String,
    /// The folder browser, while it is open.
    browse: Option<FolderBrowser>,
    /// What the current or last scan reported, shown under Rescan.
    scan_status: String,
    /// Speed-reading speed in words per minute, saved as `reader.rsvp_wpm`.
    rsvp_wpm: u32,
    /// Incremented by every Play, Pause, sentence move and Exit, so that a ticker from an
    /// earlier Play stops without touching the screen.
    rsvp_epoch: u64,
    /// The speed-reading message the reader menu and the paused player show.
    rsvp_note: String,
    /// Manual cross-source collections view and picking state.
    collections: collections::CollectionsView,
}

struct OpenState {
    book_id: String,
    session_id: String,
    index: usize,
    /// Screen within the current text chapter. Pictures stay at 0.
    screen: usize,
    pages_turned: i64,
    book: OpenedBook,
    /// The page on screen, as a data URL. Only a PDF has one.
    picture: Option<Arc<str>>,
    /// Draws the pages beside the one on screen. Only a PDF has one.
    drawer: Option<PageDrawer>,
    /// `AppModel::pdf_epoch` at the opening that made this book open.
    epoch: u64,
    /// Speed reading over the current chapter, while the player is open.
    rsvp: Option<rsvp::Rsvp>,
}

struct Place {
    locator: String,
    page: u32,
    chapter: String,
    complete: bool,
}

#[derive(Clone, Copy)]
enum Direction {
    Previous,
    Next,
}

impl AppModel {
    fn new() -> Self {
        Self {
            route: Route::Library,
            status: String::new(),
            scanning: false,
            opening: false,
            query: String::new(),
            catalogue: Arc::default(),
            listing: Arc::default(),
            shelf_page: 0,
            local_view: LocalView::Shelf,
            folder_tree: Arc::default(),
            folder: String::new(),
            folder_listing: Arc::default(),
            folder_page: 0,
            progress: Vec::new(),
            history: Vec::new(),
            servers: Vec::new(),
            stats: ReadingStats {
                streak_days: 0,
                pages_last_30_days: 0,
                formats: Vec::new(),
            },
            appearance: "system".to_owned(),
            paper: "light".to_owned(),
            font_px: 20,
            menu: false,
            server_name: String::new(),
            server_url: String::new(),
            server_kind: "opds".to_owned(),
            server_secret: String::new(),
            server_editing: String::new(),
            open: None,
            covers: BTreeMap::new(),
            covering: false,
            cover_revision: 0,
            kavita: kavita::KavitaView::new(),
            remote: None,
            remote_epoch: 0,
            pdf_epoch: 0,
            align: "start".to_owned(),
            indent: false,
            hide_progress: false,
            follow_font: false,
            fit: "screen".to_owned(),
            reading_mode: "paginated".to_owned(),
            zoom: 1,
            library_paths: Vec::new(),
            path_input: String::new(),
            path_editing: None,
            path_error: String::new(),
            browse: None,
            scan_status: String::new(),
            rsvp_wpm: folio_reader::DEFAULT_WPM,
            rsvp_epoch: 0,
            rsvp_note: String::new(),
            collections: collections::CollectionsView::new(),
        }
    }
}

/// Open the reader.
pub fn launch() {
    dioxus::launch(app);
}

fn app() -> Element {
    let model = use_signal_sync(AppModel::new);
    use_hook(|| start_scan(model, ScanScope::Full));
    let covers = use_hook(|| cover_dir(&app_files_dir()));
    use_wry_event_handler(move |event, _| {
        if hides_the_reader(event) {
            rsvp::pause_rsvp(model);
        }
    });
    use_asset_handler(COVER_ROUTE, move |request, responder| {
        responder.respond(cover_response(&covers, request.uri().path()));
    });
    let remote = model.read().remote.is_some();
    let open = remote || model.read().open.is_some();
    let route = model.read().route;
    let theme = theme_attr(&model.read().appearance);
    let body = if remote {
        kavita::remote_reading(model)
    } else if open {
        reading_screen(model)
    } else {
        match route {
            Route::Library => library_screen(model),
            Route::Statistics => statistics_screen(model),
            Route::Settings => settings_screen(model),
            Route::History => history_screen(model),
            Route::Servers => servers_screen(model),
        }
    };
    rsx! {
        style { "{CHROME_CSS}" }
        div {
            class: "f-app",
            "data-theme": "{theme}",
            {body}
            if !open {
                {tab_bar(model)}
            }
        }
    }
}

/// Whether `event` means the reader can no longer be seen: Android suspending the app, or the
/// window losing focus.
fn hides_the_reader<T: 'static>(event: &window_event::Event<'_, T>) -> bool {
    matches!(
        event,
        window_event::Event::Suspended
            | window_event::Event::WindowEvent {
                event: window_event::WindowEvent::Focused(false),
                ..
            }
    )
}

/// The `covers` asset handler's answer: the stored image with its media type, or 404.
fn cover_response(dir: &Path, request_path: &str) -> http::Response<Vec<u8>> {
    match cover_file(dir, request_path) {
        Some((bytes, media)) => {
            let mut response = http::Response::new(bytes);
            response.headers_mut().insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static(media),
            );
            response
        }
        None => {
            let mut response = http::Response::new(Vec::new());
            *response.status_mut() = http::StatusCode::NOT_FOUND;
            response
        }
    }
}

fn tab_bar(model: ModelSignal) -> Element {
    let route = model.read().route;
    rsx! {
        nav {
            class: "f-nav",
            for (name, label) in shell::chrome_labels().iter().copied() {
                button {
                    key: "{name}",
                    class: "f-tab",
                    aria_current: current(route_name_is(route, name)),
                    onclick: move |_| set_route(model, route_from_name(name)),
                    span { class: "f-tab__icon", {icons::nav_icon(name)} }
                    span { class: "f-tab__label", "{label}" }
                }
            }
        }
    }
}

/// `aria-pressed` value for a segmented or chip control.
fn pressed(active: bool) -> &'static str {
    if active {
        "true"
    } else {
        "false"
    }
}

fn current(active: bool) -> &'static str {
    if active {
        "page"
    } else {
        "false"
    }
}

/// Previous and Next around a range label, for a grid shown a page at a time. Nothing for a
/// list that fits on one page.
fn pager(model: ModelSignal, page: ListPage, turn: fn(ModelSignal, i64)) -> Element {
    if page.pages < 2 {
        return rsx! {};
    }
    let label = format!(
        "{}–{} of {}",
        grouped(page.start.saturating_add(1)),
        grouped(page.end),
        grouped(page.total)
    );
    let last = page.index.saturating_add(1) >= page.pages;
    rsx! {
        div {
            class: "f-chips",
            button {
                class: "f-chip",
                disabled: page.index == 0,
                onclick: move |_| turn(model, -1),
                "Previous"
            }
            p { class: "f-meta", "{label}" }
            button {
                class: "f-chip",
                disabled: last,
                onclick: move |_| turn(model, 1),
                "Next"
            }
        }
    }
}

/// Store the search text with the listings it shows, Shelf and Folders, and return both to
/// their first page.
fn set_query(mut model: ModelSignal, query: String) {
    // clone: an Arc, so the search runs without holding the model
    let catalogue = model.read().catalogue.clone();
    let listing = Arc::new(catalogue.listing(&query));
    let mut guard = model.write();
    guard.listing = if Arc::ptr_eq(&guard.catalogue, &catalogue) {
        listing
    } else {
        // A snapshot replaced the catalogue during the search.
        Arc::new(guard.catalogue.listing(&query))
    };
    guard.query = query;
    guard.shelf_page = 0;
    guard.folder_page = 0;
    guard.collections.page = 0;
    refresh_folder_listing(&mut guard);
    let fetch_remote_covers = guard.kavita.on
        || (guard.local_view == LocalView::Collections && guard.collections.open_id.is_some());
    drop(guard);
    if fetch_remote_covers {
        kavita::fetch_covers(model);
    }
}

/// Recompute the Folders listing from the model's tree, catalogue, Shelf listing, search text
/// and folder. Every change to one of them calls this under the same write guard, so a
/// listing is never published for a catalogue, folder or search that is no longer current.
fn refresh_folder_listing(guard: &mut AppModel) {
    let search = (!guard.query.is_empty()).then_some(guard.listing.as_slice());
    let listing = guard
        .folder_tree
        .listing(&guard.catalogue, &guard.folder, search);
    guard.folder_listing = Arc::new(listing);
}

/// Show `path` in Folders, or its nearest folder that still holds books, from its first page.
fn open_folder(mut model: ModelSignal, path: String) {
    {
        let mut guard = model.write();
        guard.folder = guard.folder_tree.nearest(&path);
        guard.folder_page = 0;
        refresh_folder_listing(&mut guard);
    }
    dioxus::document::eval("window.scrollTo(0, 0);");
}

/// Show the Shelf or Folders, leaving Kavita if it is showing. Kavita sets only `kavita.on`,
/// so the local view, folder and search are as they were when the user returns.
fn show_local(mut model: ModelSignal, view: LocalView) {
    {
        let mut guard = model.write();
        guard.kavita.on = false;
        guard.local_view = view;
        guard.kavita.bump_detail_epoch();
    }
    if view == LocalView::Collections {
        collections::reload_collections(model);
    }
}

/// Turn the shelf `delta` pages from the page on screen, and start the new page at its top.
fn turn_shelf_page(mut model: ModelSignal, delta: i64) {
    {
        let mut guard = model.write();
        guard.shelf_page = turn_page(guard.listing.len(), guard.shelf_page, SHELF_PAGE, delta);
    }
    // Next may sit under the grid; the new page should start at its first card.
    dioxus::document::eval("window.scrollTo(0, 0);");
}

/// Turn Folders `delta` pages from the page on screen, and start the new page at its top.
fn turn_folder_page(mut model: ModelSignal, delta: i64) {
    {
        let mut guard = model.write();
        guard.folder_page = turn_page(
            guard.folder_listing.len(),
            guard.folder_page,
            SHELF_PAGE,
            delta,
        );
    }
    dioxus::document::eval("window.scrollTo(0, 0);");
}

/// The local listing's page on screen and the ids of its books: the Folders listing while
/// Folders is chosen, otherwise the Shelf listing. The render and the cover worker both take
/// the page from here.
fn shown_page(guard: &AppModel) -> (ListPage, Vec<String>) {
    let (listing, index) = match guard.local_view {
        LocalView::Shelf => (&guard.listing, guard.shelf_page),
        LocalView::Folders => (&guard.folder_listing, guard.folder_page),
        LocalView::Collections => return (list_page(0, 0, SHELF_PAGE), Vec::new()),
    };
    let page = list_page(listing.len(), index, SHELF_PAGE);
    (page, guard.catalogue.page_ids(listing, page))
}

fn start_scan(mut model: ModelSignal, scope: ScanScope) {
    {
        let mut guard = model.write();
        if guard.scanning {
            return;
        }
        guard.scanning = true;
        guard.status = "Scanning…".to_owned();
        guard.scan_status = "Scanning…".to_owned();
    }
    std::thread::spawn(move || {
        if let Err(error) = scan_worker(model, scope) {
            let mut guard = model.write();
            guard.scanning = false;
            guard.status = error.to_string();
            guard.scan_status = error.to_string();
        }
        fill_covers(model);
    });
}

fn scan_worker(model: ModelSignal, scope: ScanScope) -> Result<(), SessionError> {
    ensure_database()?;
    let (recover_note, moved, rehome_note) = match scope {
        ScanScope::Full => {
            let recover_note = match kavita::recover_kavita_downloads() {
                Ok(()) => None,
                Err(error) => Some(error.to_string()),
            };
            let (moved, rehome_note) = rehome_saved_server();
            (recover_note, moved, rehome_note)
        }
        ScanScope::Local => (None, None, None),
    };
    let covers = cover_dir(&app_files_dir());
    let listed = {
        let db = database()?;
        ensure_library_paths(db, Path::new(DEFAULT_PARENT), &covers)?
    };
    let folders = match listed {
        FolderList::Ready(folders) => folders,
        FolderList::Pending => {
            reload_quiet(model);
            finish_scan(
                model,
                moved,
                format!("Library folder is not available: {DEFAULT_PARENT}."),
                recover_note,
                rehome_note,
            );
            return Ok(());
        }
    };
    if scope == ScanScope::Full {
        // The saved shelf, with its covers, is usable while the folders are walked.
        reload_quiet(model);
        std::thread::spawn(move || fill_covers(model));
    }
    let mut shown = model;
    let mut last: Option<Instant> = None;
    let mut report = |step: ScanProgress<'_>| {
        if last.is_some_and(|at| at.elapsed() < PROGRESS_EVERY) {
            return;
        }
        last = Some(Instant::now());
        let line = step.status();
        let mut guard = shown.write();
        // clone: the shelf header and the Library section each show the line
        guard.status = line.clone();
        guard.scan_status = line;
    };
    let scan = {
        let db = database()?;
        scan_libraries(&folders, db, &covers, &mut report)?
    };
    let count = scan.outcome.rows.len();
    let unreadable = scan.unreadable;
    let snapshot = {
        let db = database()?;
        load_snapshot(db)?
    };
    apply_snapshot(model, snapshot);
    next_cover_revision(model);
    let status = if folders.is_empty() {
        NO_FOLDERS.to_owned()
    } else {
        ready_status(count, &unreadable)
    };
    finish_scan(model, moved, status, recover_note, rehome_note);
    Ok(())
}

/// Start a new cover revision after a scan: folder edits rename cover files and retired books
/// may return, so the worker checks every book again, visible ones first, and its states
/// replace the old ones. The states are not cleared, which would flash every visible cover to
/// its placeholder on an e-ink screen.
fn next_cover_revision(mut model: ModelSignal) {
    let mut guard = model.write();
    guard.cover_revision = guard.cover_revision.wrapping_add(1);
}

fn rehome_saved_server() -> (Option<String>, Option<String>) {
    let result = (|| {
        let db = database()?;
        let store = SecretStore::open(&app_files_dir())?;
        crate::kavita::rehome_raw_opds(db, &store)
    })();
    match result {
        Ok(id) => {
            let note = id
                .as_ref()
                .map(|_| "The saved server is Kavita.".to_owned());
            (id, note)
        }
        Err(error) => (None, Some(crate::kavita::connection_failure(&error))),
    }
}

fn finish_scan(
    mut model: ModelSignal,
    moved: Option<String>,
    status: String,
    recover_note: Option<String>,
    rehome_note: Option<String>,
) {
    let status = with_note(status, recover_note.as_deref());
    let status = with_note(status, rehome_note.as_deref());
    let start_sync = moved.is_some();
    {
        let mut guard = model.write();
        if let Some(id) = moved {
            guard.kavita.on = true;
            guard.kavita.server_id = id;
        }
        guard.scanning = false;
        // clone: the shelf header and the Library section each show the result
        guard.scan_status = status.clone();
        guard.status = status;
    }
    if start_sync {
        kavita::sync_accounts(model);
    }
}

fn reload_quiet(model: ModelSignal) {
    let Ok(db) = database() else {
        return;
    };
    let Ok(snapshot) = load_snapshot(db) else {
        return;
    };
    apply_snapshot(model, snapshot);
}

fn with_note(status: String, note: Option<&str>) -> String {
    match note {
        Some(note) => format!("{status} {note}"),
        None => status,
    }
}

/// Check and make covers in the background: the visible books first, then the whole library
/// in title order, a batch at a time. One worker runs at once. It follows the cover revision,
/// and it gives up ownership under the same guard that found nothing left, so a scan that
/// finishes meanwhile either sees it running or starts a new one.
fn fill_covers(mut model: ModelSignal) {
    {
        let mut guard = model.write();
        if guard.covering {
            return;
        }
        guard.covering = true;
    }
    let dir = cover_dir(&app_files_dir());
    let mut queue = CoverQueue::new(model.read().cover_revision);
    loop {
        // Read the list each batch, so a folder change made meanwhile is honoured.
        let folders = match database().and_then(library_folders) {
            Ok(folders) => folders,
            Err(error) => {
                tracing::debug!(%error, "covers stopped: the folder list could not be read");
                model.write().covering = false;
                return;
            }
        };
        let (first, visible, catalogue) = {
            let mut guard = model.write();
            if queue.revision() != guard.cover_revision {
                queue = CoverQueue::new(guard.cover_revision);
            }
            let visible = visible_cover_ids(&guard);
            // clone: an Arc, so the batch reads the catalogue without holding the guard
            let catalogue = Arc::clone(&guard.catalogue);
            let Some(first) = queue.next(&visible, &catalogue) else {
                guard.covering = false;
                return;
            };
            (first, visible, catalogue)
        };
        let revision = queue.revision();
        let mut made = Vec::new();
        let mut checked = 0usize;
        let mut extracted = 0usize;
        let mut next = Some(first);
        while let Some(id) = next {
            wait_for_reader(model);
            checked = checked.saturating_add(1);
            let outcome = match cached_cover(&dir, &id) {
                Ok(Some(cover)) => Ok(cover),
                Ok(None) => {
                    extracted = extracted.saturating_add(1);
                    let kind = catalogue
                        .get(&id)
                        .map(|item| item.file_type.as_str())
                        .unwrap_or_default();
                    materialise(&dir, &id, &folders, kind)
                }
                Err(error) => Err(error),
            };
            match outcome {
                Ok(cover) => {
                    // clone: the queue and the published batch each keep the id
                    queue.settled(id.clone());
                    made.push((id, cover));
                }
                Err(error) => {
                    tracing::debug!(%error, %id, "cover was not stored");
                    queue.failed(id);
                }
            }
            next = if extracted < COVER_EXTRACTIONS && checked < COVER_PROBES {
                queue.next(&visible, &catalogue)
            } else {
                None
            };
        }
        if !made.is_empty() {
            let mut guard = model.write();
            // A batch begun before a scan finished may describe files a folder edit has moved.
            if guard.cover_revision == revision {
                guard.covers.extend(made);
            }
        }
    }
}

/// Hold the cover worker while a book is opening or open, locally or from Kavita, so that
/// extraction does not compete with reading.
fn wait_for_reader(model: ModelSignal) {
    while {
        let guard = model.read();
        guard.opening || guard.open.is_some() || guard.remote.is_some()
    } {
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Books whose covers the Library screen shows now: the page on screen, then the Continue
/// reading row when the Shelf shows it (Shelf chosen and no search).
fn visible_cover_ids(guard: &AppModel) -> Vec<String> {
    if guard.local_view == LocalView::Collections {
        return guard.collections.visible_local_ids(&guard.query);
    }
    let (_, mut ids) = shown_page(guard);
    if guard.local_view == LocalView::Shelf && guard.query.is_empty() {
        ids.extend(
            continue_reading(&guard.progress)
                .into_iter()
                .map(|row| row.book_id),
        );
    }
    ids
}

fn open_book(mut model: ModelSignal, book_id: String) {
    let file_type = model
        .read()
        .catalogue
        .get(&book_id)
        .map(|item| item.file_type.clone());
    let Some(file_type) = file_type else {
        model.write().status = "That book is not in the library.".to_owned();
        return;
    };
    {
        let mut guard = model.write();
        if guard.opening {
            return;
        }
        guard.opening = true;
        guard.status = "Opening".to_owned();
    }
    std::thread::spawn(move || {
        if let Err(error) = ensure_database() {
            let mut guard = model.write();
            guard.opening = false;
            guard.status = error.to_string();
            return;
        }
        let opened = database()
            .and_then(library_folders)
            .and_then(|folders| open_at(&folders, &book_id, &file_type));
        apply_open(model, book_id, opened);
    });
}

fn apply_open(mut model: ModelSignal, book_id: String, opened: Result<OpenedBook, SessionError>) {
    let book = match opened {
        Ok(book) => book,
        Err(error) => {
            let mut guard = model.write();
            guard.opening = false;
            guard.status = error.to_string();
            return;
        }
    };
    let prepared = match database() {
        Ok(db) => prepare_open(db, &book_id, &book),
        Err(error) => Err(error),
    };
    if prepared.is_ok() {
        store_page_count(model, &book_id, book.len());
    }
    let index = prepared.as_ref().map_or(0, |(_, index)| *index);
    // Drawn before the write lock is taken, so that the screen can still read the model.
    let first = matches!(book, OpenedBook::Pdf { .. }).then(|| pdf_page(&book, index));
    let (picture, draw_error) = match &first {
        Some(Ok(url)) => (Some(Arc::clone(url)), None),
        // clone: the drawer keeps the error for this page, and the status shows it
        Some(Err(message)) => (None, Some(message.clone())),
        None => (None, None),
    };
    // Copied before the write lock borrows `model`, so that the drawer can deliver pages.
    let target = model;
    let mut guard = model.write();
    guard.opening = false;
    guard.pdf_epoch = guard.pdf_epoch.saturating_add(1);
    let epoch = guard.pdf_epoch;
    let drawer = first.and_then(|drawn| start_drawer(target, &book, index, epoch, drawn));
    let session_id = match prepared {
        Ok((session_id, _)) => {
            guard.status = draw_error.unwrap_or_default();
            session_id
        }
        Err(error) => {
            guard.status = draw_error.unwrap_or_else(|| error.to_string());
            String::new()
        }
    };
    guard.menu = false;
    guard.open = Some(OpenState {
        book_id,
        session_id,
        index,
        screen: 0,
        pages_turned: 0,
        book,
        picture,
        drawer,
        epoch,
        rsvp: None,
    });
}

/// Starts the page drawer for an opened PDF whose page `index` is drawn as `first`, or
/// `None` for any other book. Pages it draws for the page on screen reach the model
/// through `place_drawn`, for opening `epoch` only.
fn start_drawer(
    mut model: ModelSignal,
    book: &OpenedBook,
    index: usize,
    epoch: u64,
    first: Drawn,
) -> Option<PageDrawer> {
    if !matches!(book, OpenedBook::Pdf { .. }) {
        return None;
    }
    // clone: a PDF holds its file in an Arc, so the drawer shares the file with the book
    let pdf = book.clone();
    Some(PageDrawer::start(
        book.len(),
        index,
        first,
        move |page| pdf_page(&pdf, page),
        move |page, drawn| place_drawn(&mut model.write(), epoch, page, drawn),
    ))
}

/// The scan never opens books, so the count is learned here; `close_book` reloads it into the shelf.
fn store_page_count(model: ModelSignal, book_id: &str, count: usize) {
    let Some(item) = model.read().catalogue.get(book_id).cloned() else {
        return;
    };
    if let Err(error) = database().and_then(|db| record_page_count(db, &item, count)) {
        // A missing count only hides the Continue bar; it must not stop the book opening.
        tracing::warn!(%error, "page count was not stored");
    }
}

fn prepare_open(
    db: &folio_storage::Database,
    book_id: &str,
    book: &OpenedBook,
) -> Result<(String, usize), SessionError> {
    let saved = db.reading(book_id)?;
    let mut index = saved
        .as_ref()
        .and_then(|row| place_index(&row.locator))
        .unwrap_or(0);
    let len = book.len();
    if len == 0 {
        index = 0;
    } else if index >= len {
        index = len.saturating_sub(1);
    }
    let session_id = begin_session(db, book_id)?;
    let place = place_at(book, index)?;
    save_place(
        db,
        book_id,
        &place.locator,
        place.page,
        &place.chapter,
        place.complete,
    )?;
    Ok((session_id, index))
}

fn close_book(mut model: ModelSignal) {
    if model.read().remote.is_some() {
        kavita::close_remote(model);
        return;
    }
    rsvp::finish(&mut model.write());
    let (session_id, pages) = {
        let guard = model.read();
        match &guard.open {
            Some(open) => (open.session_id.clone(), open.pages_turned),
            None => return,
        }
    };
    {
        let mut guard = model.write();
        guard.open = None;
        guard.menu = false;
    }
    if session_id.is_empty() {
        return;
    }
    if let Ok(db) = database() {
        if let Err(error) = end_session(db, &session_id, pages) {
            model.write().status = error.to_string();
            return;
        }
    }
    reload(model);
}

fn zone_tapped(model: ModelSignal, side: Side) {
    if model.read().remote.is_some() {
        match reading_action(side, ReadDirection::Ltr, TapZones::EDGES) {
            ZoneAction::Previous => kavita::turn_remote(model, -1),
            ZoneAction::Next => kavita::turn_remote(model, 1),
            ZoneAction::Menu => toggle_menu(model),
            ZoneAction::Nothing => {}
        }
        return;
    }
    match reading_action(side, ReadDirection::Ltr, TapZones::EDGES) {
        ZoneAction::Previous => turn(model, Direction::Previous),
        ZoneAction::Next => turn(model, Direction::Next),
        ZoneAction::Menu => toggle_menu(model),
        ZoneAction::Nothing => {}
    }
}

fn toggle_menu(mut model: ModelSignal) {
    let menu = model.read().menu;
    let mut guard = model.write();
    guard.menu = !menu;
    if menu {
        guard.rsvp_note.clear();
    }
}

fn turn(model: ModelSignal, direction: Direction) {
    let decision = {
        let guard = model.read();
        let Some(open) = guard.open.as_ref() else {
            return;
        };
        match &open.book {
            OpenedBook::Text { .. } if guard.reading_mode == "scroll" => {
                chapter_decision(open, direction)
            }
            OpenedBook::Text { .. } => text_decision(open, direction, guard.font_px),
            OpenedBook::Pages { .. } | OpenedBook::Pdf { .. } => index_decision(open, direction),
        }
    };
    apply_decision(model, direction, decision);
}

enum Decision {
    Stay,
    Failed(String),
    Screen(usize),
    Jump {
        book_id: String,
        next: usize,
        screen: usize,
        place: Place,
    },
}

fn chapter_decision(open: &OpenState, direction: Direction) -> Decision {
    match direction {
        Direction::Next => jump_chapter(open, open.index.saturating_add(1), 0),
        Direction::Previous => {
            if open.index == 0 {
                Decision::Stay
            } else {
                jump_chapter(open, open.index.saturating_sub(1), 0)
            }
        }
    }
}

fn text_decision(open: &OpenState, direction: Direction, font_px: u32) -> Decision {
    let window = boox_window(font_px);
    let pages = paginate(open.book.blocks(open.index), window);
    let last = pages.len().saturating_sub(1);
    let screen = open.screen.min(last);
    match direction {
        Direction::Next => {
            if !pages.is_empty() && screen < last {
                return Decision::Screen(screen.saturating_add(1));
            }
            jump_chapter(open, open.index.saturating_add(1), 0)
        }
        Direction::Previous => {
            if screen > 0 {
                return Decision::Screen(screen.saturating_sub(1));
            }
            if open.index == 0 {
                return Decision::Stay;
            }
            let next = open.index.saturating_sub(1);
            let screen = paginate(open.book.blocks(next), window)
                .len()
                .saturating_sub(1);
            jump_chapter(open, next, screen)
        }
    }
}

fn jump_chapter(open: &OpenState, next: usize, screen: usize) -> Decision {
    if next >= open.book.len() || next == open.index {
        return Decision::Stay;
    }
    match place_at(&open.book, next) {
        Ok(place) => Decision::Jump {
            // clone: the chapter change is applied after this borrow ends
            book_id: open.book_id.clone(),
            next,
            screen,
            place,
        },
        Err(error) => Decision::Failed(error.to_string()),
    }
}

fn index_decision(open: &OpenState, direction: Direction) -> Decision {
    let len = open.book.len();
    if len == 0 {
        return Decision::Stay;
    }
    let next = match direction {
        Direction::Previous => open.index.saturating_sub(1),
        Direction::Next => open.index.saturating_add(1).min(len.saturating_sub(1)),
    };
    if next == open.index {
        return Decision::Stay;
    }
    match place_at(&open.book, next) {
        Ok(place) => Decision::Jump {
            // clone: the page change is applied after this borrow ends
            book_id: open.book_id.clone(),
            next,
            screen: 0,
            place,
        },
        Err(error) => Decision::Failed(error.to_string()),
    }
}

fn apply_decision(mut model: ModelSignal, direction: Direction, decision: Decision) {
    match decision {
        Decision::Stay => {}
        Decision::Failed(message) => model.write().status = message,
        Decision::Screen(screen) => {
            let mut guard = model.write();
            if let Some(open) = guard.open.as_mut() {
                open.screen = screen;
                if matches!(direction, Direction::Next) {
                    open.pages_turned = open.pages_turned.saturating_add(1);
                }
            }
        }
        Decision::Jump {
            book_id,
            next,
            screen,
            place,
        } => {
            if let Ok(db) = database() {
                if let Err(error) = save_place(
                    db,
                    &book_id,
                    &place.locator,
                    place.page,
                    &place.chapter,
                    place.complete,
                ) {
                    model.write().status = error.to_string();
                    return;
                }
            }
            land_on(&mut model.write(), &book_id, next, screen, direction);
        }
    }
}

/// Moves the open book `book_id` to page `next` and screen `screen` after a turn in
/// `direction`, and shows the page if its drawer has it drawn. A page still being drawn
/// leaves the old picture up until the drawer delivers it. Nothing changes when another
/// book is open.
fn land_on(guard: &mut AppModel, book_id: &str, next: usize, screen: usize, direction: Direction) {
    let Some(open) = guard.open.as_mut().filter(|open| open.book_id == book_id) else {
        return;
    };
    open.index = next;
    open.screen = screen;
    if matches!(direction, Direction::Next) {
        open.pages_turned = open.pages_turned.saturating_add(1);
    }
    let Some(drawer) = open.drawer.as_ref() else {
        return;
    };
    match drawer.show(next, direction) {
        Some(Ok(url)) => {
            open.picture = Some(url);
            guard.status.clear();
        }
        Some(Err(message)) => {
            open.picture = None;
            guard.status = message;
        }
        None => guard.status.clear(),
    }
}

/// Shows page `index`, drawn by the drawer of opening `epoch`, if the open book is still
/// that opening and still on that page. A drawn page leaves the status alone, since the
/// turn has already cleared it; an error replaces it.
fn place_drawn(guard: &mut AppModel, epoch: u64, index: usize, drawn: Drawn) {
    let Some(open) = guard
        .open
        .as_mut()
        .filter(|open| open.epoch == epoch && open.index == index)
    else {
        return;
    };
    match drawn {
        Ok(url) => open.picture = Some(url),
        Err(message) => {
            open.picture = None;
            guard.status = message;
        }
    }
}

/// Page `index` of a PDF as a data URL, or the message for a page that cannot be drawn.
fn pdf_page(book: &OpenedBook, index: usize) -> Drawn {
    book.pdf_png(index)
        .map(|png| Arc::from(page_data_url("page.png", &png)))
        .map_err(|error| error.to_string())
}

fn change_font(model: ModelSignal, larger: bool) {
    let current = model.read().font_px;
    let next = if larger {
        current.saturating_add(2)
    } else {
        current.saturating_sub(2)
    };
    set_font(model, next);
}

fn set_font(mut model: ModelSignal, font_px: u32) {
    let font_px = font_px.clamp(1, 96);
    if let Ok(db) = database() {
        if let Err(error) = save_setting(db, "reader.font_px", &font_px.to_string()) {
            model.write().status = error.to_string();
            return;
        }
    }
    model.write().font_px = font_px;
}

fn set_paper(mut model: ModelSignal, value: String) {
    if !known_paper(&value) {
        return;
    }
    if let Ok(db) = database() {
        if let Err(error) = save_setting(db, "reader.paper", &value) {
            model.write().status = error.to_string();
            return;
        }
    }
    model.write().paper = value;
}

fn set_appearance(mut model: ModelSignal, value: String) {
    if !known_appearance(&value) {
        return;
    }
    if let Ok(db) = database() {
        if let Err(error) = save_setting(db, "appearance", &value) {
            model.write().status = error.to_string();
            return;
        }
    }
    model.write().appearance = value;
}

fn bookmark(mut model: ModelSignal) {
    let (book_id, place) = {
        let guard = model.read();
        let Some(open) = guard.open.as_ref() else {
            return;
        };
        match place_at(&open.book, open.index) {
            Ok(place) => (open.book_id.clone(), place),
            Err(error) => {
                drop(guard);
                model.write().status = error.to_string();
                return;
            }
        }
    };
    if let Ok(db) = database() {
        match save_bookmark(db, &book_id, &place.locator, "Bookmark") {
            Ok(()) => model.write().status = "Bookmark saved.".to_owned(),
            Err(error) => model.write().status = error.to_string(),
        }
    }
}

fn sync_clicked(model: ModelSignal) {
    kavita::sync_accounts(model);
}

fn add_server_clicked(mut model: ModelSignal) {
    let (kind, url, name, secret) = {
        let guard = model.read();
        (
            guard.server_kind.clone(),
            guard.server_url.clone(),
            guard.server_name.clone(),
            guard.server_secret.clone(),
        )
    };
    if kind == "kavita" {
        if let Some(status) = kavita_form_problem(&url, &secret) {
            model.write().status = status;
            return;
        }
    }
    let saved = (|| -> Result<Option<String>, SessionError> {
        let db = database()?;
        if kind == "kavita" {
            let store = SecretStore::open(&app_files_dir())?;
            Ok(Some(add_kavita(db, &store, &name, &url, &secret)?))
        } else {
            add_server(db, &kind, &url, &name, &secret)?;
            Ok(None)
        }
    })();
    match saved {
        Ok(new_id) => {
            let open_kavita = new_id.is_some();
            {
                let mut guard = model.write();
                guard.server_name.clear();
                guard.server_url.clear();
                guard.server_secret.clear();
                if let Some(id) = new_id {
                    guard.kavita.on = true;
                    guard.kavita.switch_server(id);
                    guard.route = Route::Library;
                }
                guard.status = "Server saved.".to_owned();
            }
            reload(model);
            if open_kavita {
                kavita::sync_accounts(model);
            }
        }
        Err(error) => {
            model.write().status = if kind == "kavita" {
                crate::kavita::connection_failure(&error)
            } else {
                error.to_string()
            };
        }
    }
}

fn edit_server_clicked(mut model: ModelSignal, id: String) {
    let row = model
        .read()
        .servers
        .iter()
        .find(|server| server.id == id)
        .map(|server| {
            (
                server.kind.clone(),
                server.display_name.clone(),
                server.url.clone(),
            )
        });
    let Some((kind, name, url)) = row else {
        return;
    };
    {
        let mut guard = model.write();
        guard.server_editing = id;
        guard.server_kind = kind;
        guard.server_name = name;
        guard.server_url = url;
        guard.server_secret.clear();
        guard.status.clear();
    }
    // The form is at the top of the screen and the Edit buttons are below it.
    dioxus::document::eval("window.scrollTo(0, 0);");
}

fn cancel_edit_clicked(mut model: ModelSignal) {
    let mut guard = model.write();
    guard.server_editing.clear();
    guard.server_name.clear();
    guard.server_url.clear();
    guard.server_secret.clear();
}

fn save_edit_clicked(mut model: ModelSignal) {
    let (id, kind, name, url, secret) = {
        let guard = model.read();
        (
            guard.server_editing.clone(),
            guard.server_kind.clone(),
            guard.server_name.clone(),
            guard.server_url.clone(),
            guard.server_secret.clone(),
        )
    };
    let kavita = kind == "kavita";
    if kavita && !(url.starts_with("http://") || url.starts_with("https://")) {
        model.write().status = "Type a URL that starts with http:// or https://.".to_owned();
        return;
    }
    let saved = (|| {
        let db = database()?;
        if kavita {
            let store = SecretStore::open(&app_files_dir())?;
            update_kavita(db, &store, &id, &name, &url, &secret)
        } else {
            edit_server(db, &id, &name, &url, &secret)
        }
    })();
    match saved {
        Ok(()) => {
            cancel_edit_clicked(model);
            {
                let mut guard = model.write();
                guard.status = "Server saved.".to_owned();
                if kavita && guard.kavita.server_id == id {
                    guard.kavita.invalidate_covers();
                }
            }
            reload(model);
            if model.read().kavita.server_id == id {
                kavita::refresh_kavita(model);
            }
            collections::reload_collections(model);
        }
        Err(SessionError::NameTaken) => {
            model.write().status = "A server with that name is already saved.".to_owned();
        }
        Err(error) => {
            model.write().status = if kavita {
                crate::kavita::connection_failure(&error)
            } else {
                error.to_string()
            };
        }
    }
}

fn test_edit_clicked(mut model: ModelSignal) {
    let (id, url, secret, saved_url) = {
        let guard = model.read();
        let id = guard.server_editing.clone();
        let saved_url = guard
            .servers
            .iter()
            .find(|server| server.id == id)
            .map(|server| server.url.clone());
        (
            id,
            guard.server_url.clone(),
            guard.server_secret.clone(),
            saved_url,
        )
    };
    match crate::kavita::resolve_edit_probe(&url, &secret, &id, saved_url.as_deref()) {
        Ok((target, key)) => test_probe(model, target, key),
        Err(message) => model.write().status = message.to_owned(),
    }
}

fn test_connection_clicked(mut model: ModelSignal) {
    let (kind, url, secret, saved) = {
        let guard = model.read();
        let saved = guard
            .servers
            .iter()
            .find(|server| server.kind == "kavita")
            .map(|server| (server.id.clone(), server.url.clone()));
        (
            guard.server_kind.clone(),
            guard.server_url.clone(),
            guard.server_secret.clone(),
            saved,
        )
    };
    let saved_ref = saved
        .as_ref()
        .map(|(id, saved_url)| (id.as_str(), saved_url.as_str()));
    match crate::kavita::resolve_add_probe(&kind, &url, &secret, saved_ref) {
        Ok((target, key)) => test_probe(model, target, key),
        Err(message) => model.write().status = message.to_owned(),
    }
}

fn test_probe(mut model: ModelSignal, target: String, key: crate::kavita::ProbeKey) {
    model.write().status = "Contacting Kavita.".to_owned();
    std::thread::spawn(move || {
        let resolved = match key {
            crate::kavita::ProbeKey::Typed(secret) => Ok(secret),
            crate::kavita::ProbeKey::Saved(server_id) => saved_key(&server_id),
        };
        let message = match resolved {
            Ok(secret) => probe_message(&target, &secret),
            Err(error) => crate::kavita::connection_failure(&error),
        };
        model.write().status = message;
    });
}

fn test_address(mut model: ModelSignal, url: String, key: Option<String>, server_id: String) {
    let saved_url = {
        let guard = model.read();
        guard
            .servers
            .iter()
            .find(|server| server.id == server_id)
            .map(|server| server.url.clone())
    };
    let secret = key.unwrap_or_default();
    match crate::kavita::resolve_edit_probe(&url, &secret, &server_id, saved_url.as_deref()) {
        Ok((target, resolved)) => test_probe(model, target, resolved),
        Err(message) => model.write().status = message.to_owned(),
    }
}

fn test_saved_clicked(mut model: ModelSignal, id: String) {
    let url = {
        let guard = model.read();
        guard
            .servers
            .iter()
            .find(|server| server.id == id)
            .map(|server| server.url.clone())
    };
    let Some(url) = url else {
        model.write().status = "The Auth Key is missing.".to_owned();
        return;
    };
    model.write().status = "Contacting Kavita.".to_owned();
    std::thread::spawn(move || {
        let message = match saved_key(&id) {
            Ok(key) => probe_message(&url, &key),
            Err(error) => crate::kavita::connection_failure(&error),
        };
        model.write().status = message;
    });
}

fn saved_key(server_id: &str) -> Result<String, SessionError> {
    let store = SecretStore::open(&app_files_dir())?;
    crate::kavita::read_key(&store, server_id)
}

fn probe_message(url: &str, key: &str) -> String {
    match crate::kavita::probe_kavita(url, key) {
        Ok(count) => format!("Connected. {count} libraries."),
        Err(error) => crate::kavita::connection_failure(&error),
    }
}

fn delete_server_clicked(mut model: ModelSignal, id: String) {
    let removed = (|| {
        let db = database()?;
        let files = app_files_dir();
        let store = SecretStore::open(&files)?;
        forget_server(db, &store, &files, &id)
    })();
    match removed {
        Ok(()) => {
            let active = model.read().kavita.server_id == id;
            if model
                .read()
                .remote
                .as_ref()
                .is_some_and(|remote| remote.server_id == id)
            {
                let mut guard = model.write();
                guard.remote = None;
                guard.menu = false;
            }
            model.write().status = "Server removed.".to_owned();
            reload(model);
            if active {
                let (wifi_only, cover_revision, detail_epoch) = {
                    let guard = model.read();
                    (
                        guard.kavita.wifi_only,
                        guard.kavita.cover_revision.wrapping_add(1),
                        guard.kavita.detail_epoch.wrapping_add(1),
                    )
                };
                let mut cleared = kavita::KavitaView::new();
                cleared.wifi_only = wifi_only;
                cleared.cover_revision = cover_revision;
                cleared.detail_epoch = detail_epoch;
                model.write().kavita = cleared;
            }
            collections::reload_collections(model);
        }
        Err(error) => model.write().status = error.to_string(),
    }
}

fn use_as_kavita_clicked(mut model: ModelSignal, id: String) {
    let saved = (|| {
        let db = database()?;
        let store = SecretStore::open(&app_files_dir())?;
        crate::kavita::rehome_server(db, &store, &id)
    })();
    match saved {
        Ok(new_id) => {
            {
                let mut guard = model.write();
                guard.kavita.on = true;
                guard.kavita.switch_server(new_id);
                guard.route = Route::Library;
                guard.status = "The saved server is Kavita.".to_owned();
            }
            reload(model);
            kavita::sync_accounts(model);
        }
        Err(error) => model.write().status = crate::kavita::connection_failure(&error),
    }
}

fn kavita_form_problem(url: &str, secret: &str) -> Option<String> {
    if secret.is_empty() {
        return Some("The Auth Key is missing.".to_owned());
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Some("Type a URL that starts with http:// or https://.".to_owned());
    }
    None
}

fn browse_clicked(mut model: ModelSignal, id: String) {
    let row = model
        .read()
        .servers
        .iter()
        .find(|server| server.id == id)
        .map(|server| {
            (
                server.kind.clone(),
                server.url.clone(),
                server.display_name.clone(),
                server.secret_ref.clone(),
            )
        });
    let Some((kind, url, name, secret)) = row else {
        return;
    };
    if kind == "kavita" {
        {
            let mut guard = model.write();
            guard.kavita.switch_server(id);
            guard.route = Route::Library;
        }
        kavita::activate_kavita(model);
        return;
    }
    model.write().status = browse_message(&kind, &url, &name, secret.as_deref());
}

fn set_route(mut model: ModelSignal, route: Route) {
    close_book(model);
    // The Kavita Server panel fills the same form fields, so an edit does not outlive the tab.
    if !matches!(route, Route::Servers) && !model.read().server_editing.is_empty() {
        cancel_edit_clicked(model);
    }
    {
        let mut guard = model.write();
        if !matches!(route, Route::Library) {
            guard.collections.picking = None;
            guard.collections.picked_local.clear();
            guard.collections.picked_kavita.clear();
        }
        guard.route = route;
    }
}

fn reload(mut model: ModelSignal) {
    let snapshot = match database() {
        Ok(db) => match load_snapshot(db) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                model.write().status = error.to_string();
                return;
            }
        },
        Err(error) => {
            model.write().status = error.to_string();
            return;
        }
    };
    apply_snapshot(model, snapshot);
}

fn apply_snapshot(mut model: ModelSignal, mut snapshot: LibrarySnapshot) {
    // Built before the write guard and before `setting_value` borrows the snapshot: indexing
    // 24,000 rows must not hold up a render.
    let catalogue = Arc::new(Catalogue::new(std::mem::take(&mut snapshot.items)));
    let query = model.read().query.clone();
    let listing = Arc::new(catalogue.listing(&query));
    let appearance = setting_value(&snapshot, "appearance").unwrap_or("system");
    let paper = setting_value(&snapshot, "reader.paper").unwrap_or("light");
    let font_px = setting_value(&snapshot, "reader.font_px")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|size| (1..=96).contains(size))
        .unwrap_or(20);
    let appearance = if known_appearance(appearance) {
        appearance.to_owned()
    } else {
        "system".to_owned()
    };
    let paper = if known_paper(paper) {
        paper.to_owned()
    } else {
        "light".to_owned()
    };
    let align = match setting_value(&snapshot, "reader.align") {
        Some("center") => "center",
        Some("justify") => "justify",
        _ => "start",
    };
    let fit = match setting_value(&snapshot, "reader.fit") {
        Some("width") => "width",
        Some("height") => "height",
        Some("original") => "original",
        Some("smart") => "smart",
        _ => "screen",
    };
    let reading_mode = if setting_value(&snapshot, "reader.mode") == Some("scroll") {
        "scroll"
    } else {
        "paginated"
    };
    let indent = setting_value(&snapshot, "reader.indent") == Some("on");
    let hide_progress = setting_value(&snapshot, "reader.hide_progress") == Some("on");
    let rsvp_wpm = setting_value(&snapshot, "reader.rsvp_wpm")
        .and_then(|value| value.parse::<u32>().ok())
        .map_or(folio_reader::DEFAULT_WPM, folio_reader::clamp_wpm);
    let follow_font = setting_value(&snapshot, "reader.follow_font") == Some("on");
    let wifi_only = setting_value(&snapshot, "kavita.wifi_only") != Some("off");
    let library_paths = setting_value(&snapshot, LIBRARY_PATHS_KEY)
        .map(parse_folders)
        .unwrap_or_default();
    // The model's tree was built for the model's catalogue, and both are replaced together
    // below, so whichever snapshot lands first, the tree published here is built for
    // `catalogue`. It is reused when nothing changed, as when a closed book reloads.
    let (previous_catalogue, previous_tree) = {
        let guard = model.read();
        // clone: Arcs, so the tree is checked or built without holding the model
        (guard.catalogue.clone(), guard.folder_tree.clone())
    };
    let folder_tree = FolderTree::rebuilt(
        &previous_tree,
        &previous_catalogue,
        &catalogue,
        &library_paths,
    );
    let mut guard = model.write();
    guard.listing = if guard.query == query {
        listing
    } else {
        // The search text changed while the catalogue was being indexed.
        Arc::new(catalogue.listing(&guard.query))
    };
    guard.catalogue = catalogue;
    guard.folder_tree = folder_tree;
    guard.progress = snapshot.progress;
    guard.history = snapshot.history;
    guard.servers = snapshot.servers;
    guard.stats = snapshot.stats;
    guard.appearance = appearance;
    guard.paper = paper;
    guard.font_px = font_px;
    guard.align = align.to_owned();
    guard.indent = indent;
    guard.hide_progress = hide_progress;
    guard.rsvp_wpm = rsvp_wpm;
    guard.follow_font = follow_font;
    guard.fit = fit.to_owned();
    guard.reading_mode = reading_mode.to_owned();
    guard.kavita.wifi_only = wifi_only;
    guard.library_paths = library_paths;
    let folder = guard.folder_tree.nearest(&guard.folder);
    if folder != guard.folder {
        guard.folder = folder;
        guard.folder_page = 0;
    }
    refresh_folder_listing(&mut guard);
    drop(guard);
    collections::reload_collections(model);
}

fn setting_value<'a>(snapshot: &'a LibrarySnapshot, key: &str) -> Option<&'a str> {
    snapshot
        .settings
        .iter()
        .find(|(stored, _)| stored == key)
        .map(|(_, value)| value.as_str())
}

fn ensure_database() -> Result<(), SessionError> {
    if DATABASE.get().is_some() {
        return Ok(());
    }
    let db = open_database(&app_files_dir())?;
    if DATABASE.set(db).is_err() {
        return Ok(());
    }
    Ok(())
}

fn database() -> Result<&'static folio_storage::Database, SessionError> {
    DATABASE.get().ok_or(SessionError::Closed)
}

fn place_at(book: &OpenedBook, index: usize) -> Result<Place, SessionError> {
    let page = u32::try_from(index).map_err(|_| SessionError::Number)?;
    let complete = !book.is_empty() && index.saturating_add(1) == book.len();
    let locator = match book {
        OpenedBook::Pages { .. } | OpenedBook::Pdf { .. } => page_locator(index)?,
        OpenedBook::Text { .. } => chapter_locator(index)?,
    };
    Ok(Place {
        // clone: the chapter column is stored separately from the locator
        chapter: locator.clone(),
        locator,
        page,
        complete,
    })
}

fn ready_status(count: usize, unreadable: &[String]) -> String {
    let books = counted(count, "book", "books");
    if unreadable.is_empty() {
        books
    } else {
        format!("{books}. Could not read {}.", unreadable.join(", "))
    }
}

fn known_appearance(value: &str) -> bool {
    matches!(value, "system" | "light" | "sepia" | "dark" | "amoled")
}

fn known_paper(value: &str) -> bool {
    matches!(value, "light" | "sepia" | "dark" | "amoled")
}

fn route_from_name(name: &str) -> Route {
    match name {
        "statistics" => Route::Statistics,
        "settings" => Route::Settings,
        "history" => Route::History,
        "servers" => Route::Servers,
        _ => Route::Library,
    }
}

fn route_name_is(route: Route, name: &str) -> bool {
    shell::route_name(route) == name
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::sync::Arc;

    use folio_storage::CatalogItem;

    use super::page_drawer::{Drawn, PageDrawer};
    use super::{
        hides_the_reader, land_on, place_drawn, refresh_folder_listing, shown_page,
        visible_cover_ids, window_event, AppModel, Direction, LocalView, OpenState,
    };
    use crate::catalogue::Catalogue;
    use crate::folder_tree::FolderTree;
    use crate::library_paths::parse_folders;
    use crate::session::OpenedBook;
    use crate::shell::ShelfProgress;

    const READING: &str = "/lib/Books/Small/reading.epub";

    fn item(id: &str, title: &str) -> CatalogItem {
        CatalogItem {
            id: id.to_owned(),
            source: id.to_owned(),
            label: title.to_owned(),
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

    /// A model of 45 books in `/lib/Books/Big` and one unfinished book in `/lib/Books/Small`,
    /// showing the Shelf with no search.
    fn model() -> AppModel {
        let mut items = (0..45)
            .map(|n| {
                item(
                    &format!("/lib/Books/Big/{n:02}.epub"),
                    &format!("Big {n:02}"),
                )
            })
            .collect::<Vec<_>>();
        items.push(item(READING, "Reading"));
        let catalogue = Arc::new(Catalogue::new(items));
        let folders = parse_folders("/lib/Books");
        let mut model = AppModel::new();
        model.folder_tree = Arc::new(FolderTree::new(&catalogue, &folders));
        model.listing = Arc::new(catalogue.listing(""));
        model.catalogue = catalogue;
        model.library_paths = folders;
        model.progress = vec![ShelfProgress {
            book_id: READING.to_owned(),
            updated_at: 1,
            complete: false,
            page: Some(2),
        }];
        model
    }

    #[test]
    fn the_second_folders_page_is_the_page_the_cover_worker_sees() {
        let mut model = model();
        model.local_view = LocalView::Folders;
        model.folder = "/lib/Books/Big".to_owned();
        model.folder_page = 1;
        refresh_folder_listing(&mut model);
        let (page, ids) = shown_page(&model);
        assert_eq!((page.start, page.end, page.total), (40, 45, 45));
        assert_eq!(
            ids,
            (40..45)
                .map(|n| format!("/lib/Books/Big/{n:02}.epub"))
                .collect::<Vec<_>>()
        );
        assert_eq!(visible_cover_ids(&model), ids);
    }

    #[test]
    fn the_shelf_adds_continue_reading_and_a_folder_search_stays_beneath_the_folder() {
        let mut model = model();
        let (_, shelf) = shown_page(&model);
        assert_eq!(shelf.len(), 40);
        let visible = visible_cover_ids(&model);
        assert_eq!(visible.len(), 41);
        assert_eq!(visible.last().map(String::as_str), Some(READING));

        model.local_view = LocalView::Folders;
        model.query = "big".to_owned();
        model.listing = Arc::new(model.catalogue.listing("big"));
        model.folder = "/lib/Books/Small".to_owned();
        refresh_folder_listing(&mut model);
        assert!(model.folder_listing.is_empty());
        model.folder = "/lib/Books".to_owned();
        refresh_folder_listing(&mut model);
        assert_eq!(model.folder_listing.len(), 45);
        model.query.clear();
        refresh_folder_listing(&mut model);
        assert!(model.folder_listing.is_empty());
    }

    const PDF: &str = "/lib/a.pdf";

    /// A model with a five-page PDF open on page `index` from opening `epoch`, showing the
    /// picture "old", with the status "Opening".
    fn reading(epoch: u64, index: usize, drawer: Option<PageDrawer>) -> AppModel {
        let mut model = AppModel::new();
        model.status = "Opening".to_owned();
        model.open = Some(OpenState {
            book_id: PDF.to_owned(),
            session_id: String::new(),
            index,
            screen: 0,
            pages_turned: 0,
            book: OpenedBook::Pdf {
                title: "a".to_owned(),
                bytes: Arc::new(Vec::new()),
                page_count: 5,
            },
            picture: Some(Arc::from("old")),
            drawer,
            epoch,
            rsvp: None,
        });
        model
    }

    /// A drawer over five pages holding page `index` as `drawn`, whose other draws wait
    /// until the returned sender is dropped.
    fn held_drawer(index: usize, drawn: Drawn) -> (PageDrawer, mpsc::Sender<()>) {
        let (hold, wait) = mpsc::channel::<()>();
        let drawer = PageDrawer::start(
            5,
            index,
            drawn,
            move |_| {
                let _ = wait.recv();
                Err("not drawn".to_owned())
            },
            |_, _| {},
        );
        (drawer, hold)
    }

    fn picture(model: &AppModel) -> Option<&str> {
        model.open.as_ref().and_then(|open| open.picture.as_deref())
    }

    fn place(model: &AppModel) -> Option<(usize, i64)> {
        model
            .open
            .as_ref()
            .map(|open| (open.index, open.pages_turned))
    }

    fn url(text: &str) -> Drawn {
        Ok(Arc::from(text))
    }

    #[test]
    fn suspension_hides_the_reader() {
        assert!(hides_the_reader(&window_event::Event::<()>::Suspended));
        assert!(!hides_the_reader(&window_event::Event::<()>::Resumed));
    }

    #[test]
    fn a_turn_to_a_drawn_page_shows_it_and_clears_the_status() {
        let (drawer, _hold) = held_drawer(3, url("p3"));
        let mut model = reading(1, 2, Some(drawer));
        land_on(&mut model, PDF, 3, 0, Direction::Next);
        assert_eq!(picture(&model), Some("p3"));
        assert_eq!(model.status, "");
        assert_eq!(place(&model), Some((3, 1)));
    }

    #[test]
    fn a_turn_to_a_page_that_failed_shows_its_message() {
        let (drawer, _hold) = held_drawer(3, Err("bad page".to_owned()));
        let mut model = reading(1, 2, Some(drawer));
        land_on(&mut model, PDF, 3, 0, Direction::Next);
        assert_eq!(picture(&model), None);
        assert_eq!(model.status, "bad page");
    }

    #[test]
    fn a_turn_to_a_page_not_yet_drawn_keeps_the_old_picture() {
        let (drawer, _hold) = held_drawer(2, url("p2"));
        let mut model = reading(1, 2, Some(drawer));
        land_on(&mut model, PDF, 1, 0, Direction::Previous);
        assert_eq!(picture(&model), Some("old"));
        assert_eq!(model.status, "");
        assert_eq!(place(&model), Some((1, 0)));
    }

    #[test]
    fn a_turn_for_another_book_changes_nothing() {
        let mut model = reading(1, 2, None);
        land_on(&mut model, "/lib/b.pdf", 3, 0, Direction::Next);
        assert_eq!(place(&model), Some((2, 0)));
        assert_eq!(model.status, "Opening");
    }

    #[test]
    fn a_delivered_page_shows_only_on_its_own_opening_and_page() {
        let mut model = reading(7, 2, None);
        place_drawn(&mut model, 6, 2, url("stale"));
        place_drawn(&mut model, 7, 3, url("left"));
        assert_eq!(picture(&model), Some("old"));
        place_drawn(&mut model, 7, 2, url("p2"));
        assert_eq!(picture(&model), Some("p2"));
    }

    #[test]
    fn a_delivered_page_keeps_a_newer_status_and_an_error_replaces_it() {
        let mut model = reading(7, 2, None);
        model.status = "Bookmark saved.".to_owned();
        place_drawn(&mut model, 7, 2, url("p2"));
        assert_eq!(model.status, "Bookmark saved.");
        place_drawn(&mut model, 7, 2, Err("bad page".to_owned()));
        assert_eq!(picture(&model), None);
        assert_eq!(model.status, "bad page");
    }
}

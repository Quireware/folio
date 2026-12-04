//! Library home: the mark and the Shelf, Folders, Collections and Kavita switch, a search
//! field, then the Kavita panel, the Collections view, the Folders view, or the Shelf (the
//! Continue reading row and a paged grid of the catalogue or of the search results).

use std::collections::BTreeSet;

use dioxus::prelude::*;

use crate::catalogue::Catalogue;
use crate::covers::{cover_src, Cover};
use crate::shell::{continue_reading, progress_line, ShelfProgress};

use super::collections::{collections_screen, picking_bar, toggle_local_pick};
use super::folder_view::folder_screen;
use super::icons::{quire_mark, search_icon};
use super::kavita::{activate_kavita, kavita_screen};
use super::{
    open_book, pager, pressed, set_query, show_local, shown_page, turn_shelf_page, LocalView,
    ModelSignal, NO_FOLDERS,
};

pub(super) fn library_screen(model: ModelSignal) -> Element {
    let status = model.read().status.clone();
    let query = model.read().query.clone();
    let kavita_on = model.read().kavita.on;
    let view = model.read().local_view;
    let picking = model.read().collections.is_picking();
    let shelf = !kavita_on && view == LocalView::Shelf;
    let folders = !kavita_on && view == LocalView::Folders;
    let collections = !kavita_on && view == LocalView::Collections;
    // clone: an Arc, so the render shares the rows rather than copying them
    let catalogue = model.read().catalogue.clone();
    let (page, shown) = shown_page(&model.read());
    let continuing = if !picking && query.is_empty() && view == LocalView::Shelf {
        continue_reading(&model.read().progress)
    } else {
        Vec::new()
    };
    let scanning = model.read().scanning;
    let no_folders = model.read().library_paths.is_empty();
    let empty = if no_folders && !scanning {
        NO_FOLDERS
    } else {
        "No books in your library folders."
    };
    let stored = {
        let guard = model.read();
        if collections {
            guard
                .collections
                .visible_local_ids(&query)
                .into_iter()
                .filter(|id| guard.covers.get(id.as_str()) == Some(&Cover::Stored))
                .collect::<BTreeSet<_>>()
        } else {
            shown
                .iter()
                .chain(continuing.iter().map(|row| &row.book_id))
                .filter(|id| guard.covers.get(id.as_str()) == Some(&Cover::Stored))
                .cloned()
                .collect::<BTreeSet<_>>()
        }
    };
    rsx! {
        main {
            header {
                class: "f-header",
                div {
                    class: "f-header-row",
                    div {
                        class: "f-brand",
                        {quire_mark()}
                        span { class: "f-wordmark", "Folio" }
                    }
                    p { class: "f-status", "{status}" }
                }
                if picking {
                    {picking_bar(model)}
                }
                div {
                    class: "f-seg f-gap-top",
                    button {
                        class: "f-seg__item",
                        aria_pressed: pressed(shelf),
                        onclick: move |_| show_local(model, LocalView::Shelf),
                        "Shelf"
                    }
                    button {
                        class: "f-seg__item",
                        aria_pressed: pressed(folders),
                        onclick: move |_| show_local(model, LocalView::Folders),
                        "Folders"
                    }
                    button {
                        class: "f-seg__item",
                        aria_pressed: pressed(collections),
                        disabled: picking,
                        onclick: move |_| show_local(model, LocalView::Collections),
                        "Collections"
                    }
                    button {
                        class: "f-seg__item",
                        aria_pressed: pressed(kavita_on),
                        onclick: move |_| activate_kavita(model),
                        "Kavita"
                    }
                }
                div {
                    class: "f-search",
                    {search_icon()}
                    input {
                        class: "f-input",
                        value: "{query}",
                        placeholder: "Search",
                        oninput: move |event| set_query(model, event.value()),
                    }
                }
            }
            if kavita_on {
                {kavita_screen(model)}
            } else if collections {
                {collections_screen(model, &stored)}
            } else if folders {
                {folder_screen(model, &catalogue, page, shown, &stored)}
            } else if !query.is_empty() {
                if shown.is_empty() {
                    p { class: "f-empty", "No matches." }
                } else {
                    {pager(model, page, turn_shelf_page)}
                    {cover_grid(model, &catalogue, shown, &stored)}
                    {pager(model, page, turn_shelf_page)}
                }
            } else if catalogue.is_empty() {
                p { class: "f-empty", "{empty}" }
            } else {
                if !continuing.is_empty() {
                    {continue_row(model, &catalogue, continuing, &stored)}
                }
                section {
                    h2 { class: "f-h2", "Library" }
                    {pager(model, page, turn_shelf_page)}
                    {cover_grid(model, &catalogue, shown, &stored)}
                    {pager(model, page, turn_shelf_page)}
                }
            }
        }
    }
}

fn continue_row(
    model: ModelSignal,
    catalogue: &Catalogue,
    rows: Vec<ShelfProgress>,
    stored: &BTreeSet<String>,
) -> Element {
    let cards = rows
        .into_iter()
        .map(|row| continue_card(model, catalogue, row, stored))
        .collect::<Vec<_>>();
    rsx! {
        section {
            h2 { class: "f-h2", "Continue reading" }
            div {
                class: "f-row",
                for card in cards {
                    {card}
                }
            }
        }
    }
}

pub(super) fn cover_grid(
    model: ModelSignal,
    catalogue: &Catalogue,
    ids: Vec<String>,
    stored: &BTreeSet<String>,
) -> Element {
    let (picking, picked_local) = {
        let guard = model.read();
        (
            guard.collections.is_picking(),
            guard.collections.picked_local.clone(),
        )
    };
    let cards = ids
        .into_iter()
        .map(|id| {
            let selected = picking && picked_local.contains(&id);
            book_card(model, catalogue, id, stored, picking, selected)
        })
        .collect::<Vec<_>>();
    rsx! {
        div {
            class: "f-grid",
            for card in cards {
                {card}
            }
        }
    }
}

fn book_card(
    model: ModelSignal,
    catalogue: &Catalogue,
    id: String,
    stored: &BTreeSet<String>,
    picking: bool,
    selected: bool,
) -> Element {
    let title = catalogue.title(&id).to_owned();
    let kind = catalogue.kind_label(&id);
    let cover = stored.contains(&id).then(|| cover_src(&id));
    let key = id.clone();
    if picking {
        return rsx! {
            button {
                key: "{key}",
                class: "f-book",
                aria_pressed: pressed(selected),
                onclick: move |_| toggle_local_pick(model, id.clone()),
                {cover_box(cover, &title)}
                span { class: "f-book__title", "{title}" }
                span { class: "f-meta", "{kind}" }
            }
        };
    }
    rsx! {
        button {
            key: "{key}",
            class: "f-book",
            onclick: move |_| open_book(model, id.clone()),
            {cover_box(cover, &title)}
            span { class: "f-book__title", "{title}" }
            span { class: "f-meta", "{kind}" }
        }
    }
}

fn continue_card(
    model: ModelSignal,
    catalogue: &Catalogue,
    row: ShelfProgress,
    stored: &BTreeSet<String>,
) -> Element {
    let id = row.book_id;
    let title = catalogue.title(&id).to_owned();
    let kind = catalogue.kind_label(&id);
    let line = catalogue
        .get(&id)
        .and_then(|item| progress_line(&item.file_type, row.page, item.page_count));
    let cover = stored.contains(&id).then(|| cover_src(&id));
    let key = id.clone();
    rsx! {
        button {
            key: "{key}",
            class: "f-continue",
            onclick: move |_| open_book(model, id.clone()),
            {cover_box(cover, &title)}
            span {
                class: "f-continue__body",
                span { class: "f-book__title", "{title}" }
                span { class: "f-meta", "{kind}" }
                if let Some(line) = line {
                    span {
                        class: "f-progress",
                        span { class: "f-progress__fill", style: "width:{line.percent}%;" }
                    }
                    span { class: "f-meta", "{line.label}" }
                }
            }
        }
    }
}

pub(super) fn cover_box(cover: Option<String>, title: &str) -> Element {
    rsx! {
        span {
            class: "f-cover",
            if let Some(url) = cover {
                img { src: "{url}", alt: "" }
            } else {
                span { class: "f-cover__fallback", "{title}" }
            }
        }
    }
}

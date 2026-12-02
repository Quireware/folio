//! The Folders view of the Library screen: crumbs from the top to the folder on screen, its
//! subfolders with their book counts, then a paged grid of its books or of the search
//! results beneath it.

use std::collections::BTreeSet;

use dioxus::prelude::*;

use crate::catalogue::Catalogue;
use crate::folder_tree::Crumb;
use crate::kavita::ListPage;
use crate::session::grouped;

use super::library::cover_grid;
use super::{open_folder, pager, turn_folder_page, ModelSignal, NO_FOLDERS};

/// A subfolder row, owned so that its handler can keep the path.
struct Row {
    name: String,
    path: String,
    count: usize,
}

/// The Folders body. `page` and `shown` come from `shown_page`, and `stored` holds the
/// shown books whose covers are stored, as for the Shelf.
pub(super) fn folder_screen(
    model: ModelSignal,
    catalogue: &Catalogue,
    page: ListPage,
    shown: Vec<String>,
    stored: &BTreeSet<String>,
) -> Element {
    let (crumbs, rows, searching, no_folders) = {
        let guard = model.read();
        let searching = !guard.query.is_empty();
        // A search lists books beneath the folder; its subfolders return when it is cleared.
        let rows = if searching {
            Vec::new()
        } else {
            guard
                .folder_tree
                .subfolders(&guard.folder)
                .into_iter()
                .map(|row| Row {
                    name: row.name.to_owned(),
                    path: row.path.to_owned(),
                    count: row.count,
                })
                .collect::<Vec<_>>()
        };
        (
            guard.folder_tree.crumbs(&guard.folder),
            rows,
            searching,
            guard.library_paths.is_empty(),
        )
    };
    let last = crumbs.len().saturating_sub(1);
    let crumbs = crumbs
        .into_iter()
        .enumerate()
        .map(|(index, crumb)| crumb_button(model, crumb, index == last))
        .collect::<Vec<_>>();
    let rows = rows
        .into_iter()
        .map(|row| folder_row(model, row))
        .collect::<Vec<_>>();
    let has_rows = !rows.is_empty();
    let has_books = !shown.is_empty();
    let empty = if no_folders {
        NO_FOLDERS
    } else if searching {
        "No matches."
    } else {
        "No books in this folder."
    };
    rsx! {
        section {
            div {
                class: "f-chips f-chips--wrap",
                for crumb in crumbs {
                    {crumb}
                }
            }
            if has_rows {
                ul {
                    class: "f-list",
                    for row in rows {
                        {row}
                    }
                }
            }
            if has_books {
                {pager(model, page, turn_folder_page)}
                {cover_grid(model, catalogue, shown, stored)}
                {pager(model, page, turn_folder_page)}
            } else if !has_rows {
                p { class: "f-empty", "{empty}" }
            }
        }
    }
}

fn crumb_button(model: ModelSignal, crumb: Crumb, current: bool) -> Element {
    let Crumb { label, path } = crumb;
    if current {
        return rsx! {
            button {
                key: "{path}",
                class: "f-chip",
                aria_pressed: "true",
                "{label}"
            }
        };
    }
    // clone: the key and the handler each keep the path
    let key = path.clone();
    rsx! {
        button {
            key: "{key}",
            class: "f-chip",
            aria_pressed: "false",
            onclick: move |_| open_folder(model, path.clone()),
            "{label}"
        }
    }
}

fn folder_row(model: ModelSignal, row: Row) -> Element {
    let Row { name, path, count } = row;
    let count = if count == 1 {
        "1 book".to_owned()
    } else {
        format!("{} books", grouped(count))
    };
    // clone: the key and the handler each keep the path
    let key = path.clone();
    rsx! {
        li {
            key: "{key}",
            class: "f-list__item",
            button {
                class: "f-btn f-btn--block",
                onclick: move |_| open_folder(model, path.clone()),
                span { class: "f-list__text", "{name}" }
                span { class: "f-meta", "{count}" }
            }
        }
    }
}

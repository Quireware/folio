//! Manual cross-source collections screen, picking bar, and Kavita detail chips.

use std::collections::{BTreeMap, BTreeSet};

use dioxus::prelude::*;
use folio_storage::{
    create_manual_collection, delete_manual_collection, kavita_series_collection_ids,
    list_manual_collections, manual_collection_members, prune_missing_local_collection_items,
    rename_manual_collection, set_collection_item, set_collection_kavita_series,
    ManualCollectionRow, StorageError,
};

use crate::collections::{
    collection_error_message, filter_members, member_meta, merge_members, CollectionMember,
};
use crate::covers::cover_src;
use crate::kavita::{list_page, turn_page, ListPage};
use crate::session::grouped;

use super::kavita::{
    default_kavita_server, fetch_covers, open_series_from_collection, refresh_kavita,
};
use super::library::cover_box;
use super::{database, open_book, pager, pressed, show_local, LocalView, ModelSignal, SHELF_PAGE};

pub(super) struct CollectionsView {
    pub(super) rows: Vec<ManualCollectionRow>,
    pub(super) open_id: Option<String>,
    pub(super) members: Vec<CollectionMember>,
    pub(super) missing_local: usize,
    pub(super) page: usize,
    pub(super) removing: bool,
    pub(super) picking: Option<String>,
    pub(super) picked_local: BTreeSet<String>,
    pub(super) picked_kavita: BTreeSet<(String, i64)>,
    pub(super) detail_collection_ids: BTreeSet<String>,
    pub(super) new_name: String,
    pub(super) rename_input: Option<String>,
    pub(super) confirm_delete: bool,
    pub(super) error: String,
}

impl CollectionsView {
    pub(super) fn new() -> Self {
        Self {
            rows: Vec::new(),
            open_id: None,
            members: Vec::new(),
            missing_local: 0,
            page: 0,
            removing: false,
            picking: None,
            picked_local: BTreeSet::new(),
            picked_kavita: BTreeSet::new(),
            detail_collection_ids: BTreeSet::new(),
            new_name: String::new(),
            rename_input: None,
            confirm_delete: false,
            error: String::new(),
        }
    }

    pub(super) fn is_picking(&self) -> bool {
        self.picking.is_some()
    }

    pub(super) fn visible_page(&self, query: &str) -> (ListPage, Vec<usize>) {
        let filtered = filter_members(&self.members, query);
        let page = list_page(filtered.len(), self.page, SHELF_PAGE);
        let slice = filtered[page.start..page.end].to_vec();
        (page, slice)
    }

    pub(super) fn visible_local_ids(&self, query: &str) -> Vec<String> {
        if self.open_id.is_none() {
            return Vec::new();
        }
        let (_, indices) = self.visible_page(query);
        indices
            .into_iter()
            .filter_map(|index| match self.members.get(index) {
                Some(CollectionMember::Local { id, .. }) => Some(id.clone()),
                _ => None,
            })
            .collect()
    }

    pub(super) fn visible_kavita_ids(&self, query: &str, server_id: &str) -> Vec<i64> {
        if self.open_id.is_none() || server_id.is_empty() {
            return Vec::new();
        }
        let (_, indices) = self.visible_page(query);
        indices
            .into_iter()
            .filter_map(|index| match self.members.get(index) {
                Some(CollectionMember::Kavita {
                    server_id: member_server,
                    series_id,
                    ..
                }) if member_server == server_id => Some(*series_id),
                _ => None,
            })
            .collect()
    }

    fn open_name(&self) -> String {
        let Some(open_id) = self.open_id.as_deref() else {
            return String::new();
        };
        self.rows
            .iter()
            .find(|row| row.id == open_id)
            .map(|row| row.name.clone())
            .unwrap_or_default()
    }

    fn picking_name(&self) -> String {
        let Some(picking_id) = self.picking.as_deref() else {
            return String::new();
        };
        self.rows
            .iter()
            .find(|row| row.id == picking_id)
            .map(|row| row.name.clone())
            .unwrap_or_default()
    }
}

pub(super) fn reload_collections(mut model: ModelSignal) {
    let (active, open_id, picking_id, detail_target, catalogue) = {
        let guard = model.read();
        let detail_open =
            guard.kavita.on && guard.kavita.panel == "detail" && guard.kavita.detail != 0;
        let active = (!guard.kavita.on && guard.local_view == LocalView::Collections)
            || guard.collections.picking.is_some()
            || detail_open;
        let detail_target =
            detail_open.then(|| (guard.kavita.server_id.clone(), guard.kavita.detail));
        (
            active,
            guard.collections.open_id.clone(),
            guard.collections.picking.clone(),
            detail_target,
            // clone: Arc share so merge runs outside the write guard
            guard.catalogue.clone(),
        )
    };
    if !active {
        return;
    }
    let db = match database() {
        Ok(db) => db,
        Err(error) => {
            model.write().status = error.to_string();
            return;
        }
    };
    let rows = match list_manual_collections(db) {
        Ok(rows) => rows,
        Err(error) => {
            model.write().status = collection_error_message(&error);
            return;
        }
    };
    let loaded_open = match open_id.as_deref() {
        Some(id) => match manual_collection_members(db, id) {
            Ok(members) => Some((id.to_owned(), Ok(members))),
            Err(StorageError::Missing) => Some((id.to_owned(), Err(StorageError::Missing))),
            Err(error) => {
                model.write().status = collection_error_message(&error);
                return;
            }
        },
        None => None,
    };
    let loaded_picking = match picking_id.as_deref() {
        Some(id) if Some(id) == open_id.as_deref() => None,
        Some(id) => match manual_collection_members(db, id) {
            Ok(members) => Some((id.to_owned(), Ok(members))),
            Err(StorageError::Missing) => Some((id.to_owned(), Err(StorageError::Missing))),
            Err(error) => {
                model.write().status = collection_error_message(&error);
                return;
            }
        },
        None => None,
    };
    let detail_ids = match detail_target {
        Some((ref server_id, series_id)) if !server_id.is_empty() => {
            match kavita_series_collection_ids(db, server_id, series_id) {
                Ok(ids) => Some(ids.into_iter().collect::<BTreeSet<_>>()),
                Err(error) => {
                    model.write().status = collection_error_message(&error);
                    return;
                }
            }
        }
        _ => None,
    };

    let mut need_kavita_covers = false;
    {
        let mut guard = model.write();
        guard.collections.rows = rows;
        if let Some((target_id, result)) = loaded_open {
            if guard.collections.open_id.as_deref() == Some(target_id.as_str()) {
                match result {
                    Ok(stored) => {
                        let same_as_picking =
                            guard.collections.picking.as_deref() == Some(target_id.as_str());
                        if same_as_picking {
                            guard.collections.picked_local =
                                stored.local_item_ids.iter().cloned().collect();
                            guard.collections.picked_kavita = stored
                                .kavita_series
                                .iter()
                                .map(|row| (row.server_id.clone(), row.series_id))
                                .collect();
                        }
                        let (members, missing_local) = merge_members(stored, &catalogue);
                        let has_kavita = members
                            .iter()
                            .any(|member| matches!(member, CollectionMember::Kavita { .. }));
                        guard.collections.members = members;
                        guard.collections.missing_local = missing_local;
                        if has_kavita && guard.kavita.server_id.is_empty() {
                            let default_id = default_kavita_server(&guard);
                            if !default_id.is_empty() {
                                guard.kavita.server_id = default_id;
                            }
                        }
                        need_kavita_covers = has_kavita
                            && !guard.kavita.on
                            && guard.local_view == LocalView::Collections;
                    }
                    Err(_) => {
                        guard.collections.open_id = None;
                        guard.collections.members.clear();
                        guard.collections.missing_local = 0;
                        guard.collections.removing = false;
                        guard.collections.rename_input = None;
                        guard.collections.confirm_delete = false;
                        if guard.collections.picking.as_deref() == Some(target_id.as_str()) {
                            guard.collections.picking = None;
                            guard.collections.picked_local.clear();
                            guard.collections.picked_kavita.clear();
                        }
                    }
                }
            }
        }
        if let Some((target_id, result)) = loaded_picking {
            if guard.collections.picking.as_deref() == Some(target_id.as_str()) {
                match result {
                    Ok(stored) => {
                        guard.collections.picked_local =
                            stored.local_item_ids.into_iter().collect();
                        guard.collections.picked_kavita = stored
                            .kavita_series
                            .into_iter()
                            .map(|row| (row.server_id, row.series_id))
                            .collect();
                    }
                    Err(_) => {
                        guard.collections.picking = None;
                        guard.collections.picked_local.clear();
                        guard.collections.picked_kavita.clear();
                    }
                }
            }
        }
        if let Some(ids) = detail_ids {
            guard.collections.detail_collection_ids = ids;
        }
    }
    if need_kavita_covers {
        fetch_covers(model);
    }
}

pub(super) fn collections_screen(model: ModelSignal, stored_local: &BTreeSet<String>) -> Element {
    let open_id = model.read().collections.open_id.clone();
    if let Some(id) = open_id {
        collection_detail(model, id, stored_local)
    } else {
        collections_index(model)
    }
}

fn collections_index(mut model: ModelSignal) -> Element {
    let (rows, new_name, error) = {
        let guard = model.read();
        (
            guard.collections.rows.clone(),
            guard.collections.new_name.clone(),
            guard.collections.error.clone(),
        )
    };
    let row_items = rows
        .into_iter()
        .map(|row| {
            let id = row.id;
            let key = id.clone();
            let name = row.name;
            let count = book_count_label(row.book_count);
            rsx! {
                li {
                    key: "{key}",
                    class: "f-list__item",
                    button {
                        class: "f-btn f-btn--block",
                        onclick: move |_| open_collection(model, id.clone()),
                        span { class: "f-list__text", "{name}" }
                        span { class: "f-meta", "{count}" }
                    }
                }
            }
        })
        .collect::<Vec<_>>();
    let empty = row_items.is_empty();
    rsx! {
        section {
            div {
                class: "f-card",
                label {
                    class: "f-label",
                    "New collection"
                }
                input {
                    class: "f-input",
                    value: "{new_name}",
                    placeholder: "Collection name",
                    oninput: move |event| {
                        let mut guard = model.write();
                        guard.collections.new_name = event.value();
                        guard.collections.error.clear();
                    },
                }
                if !error.is_empty() {
                    p { class: "f-help", "{error}" }
                }
                div {
                    class: "f-actions",
                    button {
                        class: "f-btn f-btn--primary",
                        onclick: move |_| create_clicked(model),
                        "Create"
                    }
                }
            }
            if empty {
                p { class: "f-empty", "No collections. Type a name and press Create." }
            } else {
                ul {
                    class: "f-list",
                    for item in row_items {
                        {item}
                    }
                }
            }
        }
    }
}

fn collection_detail(
    mut model: ModelSignal,
    collection_id: String,
    stored_local: &BTreeSet<String>,
) -> Element {
    let (
        name,
        removing,
        rename_input,
        confirm_delete,
        missing_local,
        error,
        query,
        page,
        page_members,
        active_kavita_server,
        kavita_covers,
        kavita_server_count,
        total_members,
    ) = {
        let guard = model.read();
        let (page, indices) = guard.collections.visible_page(&guard.query);
        let page_members = indices
            .into_iter()
            .filter_map(|index| guard.collections.members.get(index).cloned())
            .collect::<Vec<_>>();
        let kavita_server_count = guard
            .servers
            .iter()
            .filter(|server| server.kind == "kavita")
            .count();
        (
            guard.collections.open_name(),
            guard.collections.removing,
            guard.collections.rename_input.clone(),
            guard.collections.confirm_delete,
            guard.collections.missing_local,
            guard.collections.error.clone(),
            guard.query.clone(),
            page,
            page_members,
            guard.kavita.server_id.clone(),
            guard.kavita.covers.clone(),
            kavita_server_count,
            guard.collections.members.len(),
        )
    };
    let remove_label = if removing {
        "Done removing"
    } else {
        "Remove books"
    };
    let missing_text = if missing_local == 1 {
        "1 book is not in the library now.".to_owned()
    } else {
        format!(
            "{} books are not in the library now.",
            grouped(missing_local)
        )
    };
    let id_for_add = collection_id.clone();
    let id_for_delete = collection_id.clone();
    let id_for_prune = collection_id.clone();
    let empty_text = if !query.is_empty() {
        "No matches."
    } else if total_members == 0 {
        "No books in this collection. Press Add books to choose from Shelf, Folders, or Kavita."
    } else {
        "No matches."
    };
    let body = if page_members.is_empty() {
        rsx! { p { class: "f-empty", "{empty_text}" } }
    } else if removing {
        remove_list(model, collection_id, page_members, kavita_server_count)
    } else {
        member_grid(
            model,
            collection_id,
            page_members,
            stored_local,
            &active_kavita_server,
            &kavita_covers,
            kavita_server_count,
        )
    };
    rsx! {
        section {
            div {
                class: "f-detail-head",
                button {
                    class: "f-btn",
                    onclick: move |_| close_collection(model),
                    "Back"
                }
                h2 { class: "f-h2 f-h2--flush", "{name}" }
            }
            div {
                class: "f-actions",
                button {
                    class: "f-btn f-btn--primary",
                    onclick: move |_| start_picking(model, id_for_add.clone()),
                    "Add books"
                }
                button {
                    class: "f-btn",
                    onclick: move |_| toggle_remove_mode(model),
                    "{remove_label}"
                }
                button {
                    class: "f-btn",
                    onclick: move |_| start_rename(model),
                    "Rename"
                }
                button {
                    class: "f-btn f-btn--danger",
                    onclick: move |_| delete_clicked(model),
                    "Delete"
                }
            }
            if let Some(draft) = rename_input {
                div {
                    class: "f-card",
                    label { class: "f-label", "Rename collection" }
                    input {
                        class: "f-input",
                        value: "{draft}",
                        oninput: move |event| {
                            let mut guard = model.write();
                            guard.collections.rename_input = Some(event.value());
                            guard.collections.error.clear();
                        },
                    }
                    if !error.is_empty() {
                        p { class: "f-help", "{error}" }
                    }
                    div {
                        class: "f-actions",
                        button {
                            class: "f-btn f-btn--primary",
                            onclick: move |_| save_rename(model),
                            "Save"
                        }
                        button {
                            class: "f-btn",
                            onclick: move |_| cancel_rename(model),
                            "Cancel"
                        }
                    }
                }
            }
            if confirm_delete {
                div {
                    class: "f-card",
                    p { class: "f-line", "Delete \"{name}\"? Books stay in your library." }
                    div {
                        class: "f-actions",
                        button {
                            class: "f-btn f-btn--danger",
                            onclick: move |_| confirm_delete_clicked(model, id_for_delete.clone()),
                            "Confirm delete"
                        }
                        button {
                            class: "f-btn",
                            onclick: move |_| cancel_delete(model),
                            "Cancel"
                        }
                    }
                }
            }
            if missing_local > 0 {
                div {
                    class: "f-card",
                    p { class: "f-line", "{missing_text}" }
                    div {
                        class: "f-actions",
                        button {
                            class: "f-btn",
                            onclick: move |_| prune_unavailable_clicked(model, id_for_prune.clone()),
                            "Remove unavailable"
                        }
                    }
                }
            }
            {pager(model, page, turn_collection_page)}
            {body}
            {pager(model, page, turn_collection_page)}
        }
    }
}

fn member_grid(
    model: ModelSignal,
    collection_id: String,
    members: Vec<CollectionMember>,
    stored_local: &BTreeSet<String>,
    active_kavita_server: &str,
    kavita_covers: &BTreeMap<i64, String>,
    kavita_server_count: usize,
) -> Element {
    let cards = members
        .into_iter()
        .map(|member| {
            let meta = member_meta(&member, kavita_server_count);
            match member {
                CollectionMember::Local { id, title, .. } => {
                    let cover = stored_local.contains(&id).then(|| cover_src(&id));
                    let key = format!("local:{id}");
                    rsx! {
                        button {
                            key: "{key}",
                            class: "f-book",
                            onclick: move |_| open_book(model, id.clone()),
                            {cover_box(cover, &title)}
                            span { class: "f-book__title", "{title}" }
                            span { class: "f-meta", "{meta}" }
                        }
                    }
                }
                CollectionMember::Kavita {
                    server_id,
                    series_id,
                    title,
                    ..
                } => {
                    let cover = if server_id == active_kavita_server {
                        kavita_covers
                            .get(&series_id)
                            .filter(|url| !url.is_empty())
                            .cloned()
                    } else {
                        None
                    };
                    let key = format!("kavita:{server_id}:{series_id}");
                    let return_id = collection_id.clone();
                    rsx! {
                        button {
                            key: "{key}",
                            class: "f-book",
                            onclick: move |_| {
                                open_series_from_collection(
                                    model,
                                    server_id.clone(),
                                    series_id,
                                    return_id.clone(),
                                )
                            },
                            {cover_box(cover, &title)}
                            span { class: "f-book__title", "{title}" }
                            span { class: "f-meta", "{meta}" }
                        }
                    }
                }
            }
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

fn remove_list(
    model: ModelSignal,
    collection_id: String,
    members: Vec<CollectionMember>,
    kavita_server_count: usize,
) -> Element {
    let rows = members
        .into_iter()
        .map(|member| {
            let meta = member_meta(&member, kavita_server_count);
            match member {
                CollectionMember::Local { id, title, .. } => {
                    let key = format!("rm-local:{id}");
                    let cid = collection_id.clone();
                    rsx! {
                        li {
                            key: "{key}",
                            class: "f-list__item f-list__item--actions",
                            span {
                                class: "f-list__text",
                                "{title}"
                                span { class: "f-meta", " · {meta}" }
                            }
                            span {
                                class: "f-list__buttons",
                                button {
                                    class: "f-btn",
                                    onclick: move |_| remove_local_member(model, cid.clone(), id.clone()),
                                    "Remove"
                                }
                            }
                        }
                    }
                }
                CollectionMember::Kavita {
                    server_id,
                    series_id,
                    title,
                    ..
                } => {
                    let key = format!("rm-kavita:{server_id}:{series_id}");
                    let cid = collection_id.clone();
                    rsx! {
                        li {
                            key: "{key}",
                            class: "f-list__item f-list__item--actions",
                            span {
                                class: "f-list__text",
                                "{title}"
                                span { class: "f-meta", " · {meta}" }
                            }
                            span {
                                class: "f-list__buttons",
                                button {
                                    class: "f-btn",
                                    onclick: move |_| {
                                        remove_kavita_member(model, cid.clone(), server_id.clone(), series_id)
                                    },
                                    "Remove"
                                }
                            }
                        }
                    }
                }
            }
        })
        .collect::<Vec<_>>();
    rsx! {
        ul {
            class: "f-list",
            for row in rows {
                {row}
            }
        }
    }
}

pub(super) fn picking_bar(model: ModelSignal) -> Element {
    let (picking_name, kavita_on, active_server, kavita_servers) = {
        let guard = model.read();
        if !guard.collections.is_picking() {
            return rsx! {};
        }
        let servers = guard
            .servers
            .iter()
            .filter(|server| server.kind == "kavita")
            .map(|server| (server.id.clone(), server.display_name.clone()))
            .collect::<Vec<_>>();
        (
            guard.collections.picking_name(),
            guard.kavita.on,
            guard.kavita.server_id.clone(),
            servers,
        )
    };
    let show_server_chips = kavita_on && kavita_servers.len() > 1;
    let server_chips = if show_server_chips {
        kavita_servers
            .into_iter()
            .map(|(id, name)| {
                let active = id == active_server;
                let key = id.clone();
                rsx! {
                    button {
                        key: "{key}",
                        class: "f-chip",
                        aria_pressed: pressed(active),
                        onclick: move |_| switch_picking_server(model, id.clone()),
                        "{name}"
                    }
                }
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    rsx! {
        div {
            class: "f-card",
            div {
                class: "f-card__head",
                p { class: "f-card__title", "Adding to {picking_name}" }
                button {
                    class: "f-btn f-btn--primary",
                    onclick: move |_| finish_picking(model),
                    "Done"
                }
            }
            if show_server_chips {
                div {
                    class: "f-chips",
                    for chip in server_chips {
                        {chip}
                    }
                }
            }
        }
    }
}

pub(super) fn detail_collection_chips(
    model: ModelSignal,
    server_id: String,
    series_id: i64,
) -> Element {
    let (rows, active_ids) = {
        let guard = model.read();
        (
            guard.collections.rows.clone(),
            guard.collections.detail_collection_ids.clone(),
        )
    };
    if rows.is_empty() || server_id.is_empty() || series_id == 0 {
        return rsx! {};
    }
    let chips = rows
        .into_iter()
        .map(|row| {
            let member = active_ids.contains(&row.id);
            let cid = row.id;
            let key = cid.clone();
            let name = row.name;
            let sid = server_id.clone();
            rsx! {
                button {
                    key: "{key}",
                    class: "f-chip",
                    aria_pressed: pressed(member),
                    onclick: move |_| toggle_detail_chip(model, cid.clone(), sid.clone(), series_id, !member),
                    "{name}"
                }
            }
        })
        .collect::<Vec<_>>();
    rsx! {
        div {
            class: "f-gap-top",
            p { class: "f-label", "Collections" }
            div {
                class: "f-chips f-chips--wrap",
                for chip in chips {
                    {chip}
                }
            }
        }
    }
}

pub(super) fn toggle_local_pick(mut model: ModelSignal, item_id: String) {
    let (collection_id, currently_member) = {
        let guard = model.read();
        let Some(cid) = guard.collections.picking.clone() else {
            return;
        };
        let member = guard.collections.picked_local.contains(&item_id);
        (cid, member)
    };
    let next = !currently_member;
    let outcome = database()
        .and_then(|db| set_collection_item(db, &collection_id, &item_id, next).map_err(Into::into));
    match outcome {
        Ok(()) => {
            {
                let mut guard = model.write();
                if guard.collections.picking.as_deref() == Some(collection_id.as_str()) {
                    if next {
                        guard.collections.picked_local.insert(item_id);
                    } else {
                        guard.collections.picked_local.remove(&item_id);
                    }
                }
            }
            reload_collections(model);
        }
        Err(error) => {
            model.write().status = error.to_string();
        }
    }
}

pub(super) fn toggle_kavita_pick(mut model: ModelSignal, server_id: String, series_id: i64) {
    let (collection_id, currently_member) = {
        let guard = model.read();
        let Some(cid) = guard.collections.picking.clone() else {
            return;
        };
        let key = (server_id.clone(), series_id);
        let member = guard.collections.picked_kavita.contains(&key);
        (cid, member)
    };
    let next = !currently_member;
    let outcome = database().and_then(|db| {
        set_collection_kavita_series(db, &collection_id, &server_id, series_id, next)
            .map_err(Into::into)
    });
    match outcome {
        Ok(()) => {
            {
                let mut guard = model.write();
                if guard.collections.picking.as_deref() == Some(collection_id.as_str()) {
                    let key = (server_id, series_id);
                    if next {
                        guard.collections.picked_kavita.insert(key);
                    } else {
                        guard.collections.picked_kavita.remove(&key);
                    }
                }
            }
            reload_collections(model);
        }
        Err(error) => {
            model.write().status = error.to_string();
        }
    }
}

fn toggle_detail_chip(
    mut model: ModelSignal,
    collection_id: String,
    server_id: String,
    series_id: i64,
    member: bool,
) {
    let outcome = database().and_then(|db| {
        set_collection_kavita_series(db, &collection_id, &server_id, series_id, member)
            .map_err(Into::into)
    });
    match outcome {
        Ok(()) => reload_collections(model),
        Err(error) => model.write().status = error.to_string(),
    }
}

fn create_clicked(mut model: ModelSignal) {
    let draft = model.read().collections.new_name.clone();
    let db = match database() {
        Ok(db) => db,
        Err(error) => {
            model.write().collections.error = error.to_string();
            return;
        }
    };
    match create_manual_collection(db, &draft) {
        Ok(_) => {
            {
                let mut guard = model.write();
                guard.collections.new_name.clear();
                guard.collections.error.clear();
                guard.status = "Collection created.".to_owned();
            }
            reload_collections(model);
        }
        Err(error) => {
            model.write().collections.error = collection_error_message(&error);
        }
    }
}

fn open_collection(mut model: ModelSignal, id: String) {
    {
        let mut guard = model.write();
        guard.collections.open_id = Some(id);
        guard.collections.page = 0;
        guard.collections.removing = false;
        guard.collections.rename_input = None;
        guard.collections.confirm_delete = false;
        guard.collections.error.clear();
    }
    reload_collections(model);
}

fn close_collection(mut model: ModelSignal) {
    {
        let mut guard = model.write();
        guard.collections.open_id = None;
        guard.collections.members.clear();
        guard.collections.missing_local = 0;
        guard.collections.page = 0;
        guard.collections.removing = false;
        guard.collections.rename_input = None;
        guard.collections.confirm_delete = false;
        guard.collections.error.clear();
    }
    reload_collections(model);
}

fn start_rename(mut model: ModelSignal) {
    let mut guard = model.write();
    let current = guard.collections.open_name();
    guard.collections.rename_input = Some(current);
    guard.collections.confirm_delete = false;
    guard.collections.error.clear();
}

fn cancel_rename(mut model: ModelSignal) {
    let mut guard = model.write();
    guard.collections.rename_input = None;
    guard.collections.error.clear();
}

fn save_rename(mut model: ModelSignal) {
    let (id, draft) = {
        let guard = model.read();
        let Some(id) = guard.collections.open_id.clone() else {
            return;
        };
        let Some(draft) = guard.collections.rename_input.clone() else {
            return;
        };
        (id, draft)
    };
    let db = match database() {
        Ok(db) => db,
        Err(error) => {
            model.write().collections.error = error.to_string();
            return;
        }
    };
    match rename_manual_collection(db, &id, &draft) {
        Ok(()) => {
            {
                let mut guard = model.write();
                guard.collections.rename_input = None;
                guard.collections.error.clear();
                guard.status = "Collection renamed.".to_owned();
            }
            reload_collections(model);
        }
        Err(error) => {
            model.write().collections.error = collection_error_message(&error);
        }
    }
}

fn delete_clicked(mut model: ModelSignal) {
    let mut guard = model.write();
    guard.collections.confirm_delete = true;
    guard.collections.rename_input = None;
    guard.collections.error.clear();
}

fn cancel_delete(mut model: ModelSignal) {
    model.write().collections.confirm_delete = false;
}

fn confirm_delete_clicked(mut model: ModelSignal, id: String) {
    let db = match database() {
        Ok(db) => db,
        Err(error) => {
            model.write().status = error.to_string();
            return;
        }
    };
    match delete_manual_collection(db, &id) {
        Ok(()) => {
            {
                let mut guard = model.write();
                guard.collections.open_id = None;
                guard.collections.members.clear();
                guard.collections.missing_local = 0;
                guard.collections.removing = false;
                guard.collections.rename_input = None;
                guard.collections.confirm_delete = false;
                if guard.collections.picking.as_deref() == Some(id.as_str()) {
                    guard.collections.picking = None;
                    guard.collections.picked_local.clear();
                    guard.collections.picked_kavita.clear();
                }
                guard.status = "Collection deleted.".to_owned();
            }
            reload_collections(model);
        }
        Err(error) => {
            model.write().status = collection_error_message(&error);
        }
    }
}

fn toggle_remove_mode(mut model: ModelSignal) {
    let mut guard = model.write();
    guard.collections.removing = !guard.collections.removing;
}

fn remove_local_member(mut model: ModelSignal, collection_id: String, item_id: String) {
    let db = match database() {
        Ok(db) => db,
        Err(error) => {
            model.write().status = error.to_string();
            return;
        }
    };
    match set_collection_item(db, &collection_id, &item_id, false) {
        Ok(()) => reload_collections(model),
        Err(error) => model.write().status = collection_error_message(&error),
    }
}

fn remove_kavita_member(
    mut model: ModelSignal,
    collection_id: String,
    server_id: String,
    series_id: i64,
) {
    let db = match database() {
        Ok(db) => db,
        Err(error) => {
            model.write().status = error.to_string();
            return;
        }
    };
    match set_collection_kavita_series(db, &collection_id, &server_id, series_id, false) {
        Ok(()) => reload_collections(model),
        Err(error) => model.write().status = collection_error_message(&error),
    }
}

fn prune_unavailable_clicked(mut model: ModelSignal, collection_id: String) {
    let db = match database() {
        Ok(db) => db,
        Err(error) => {
            model.write().status = error.to_string();
            return;
        }
    };
    match prune_missing_local_collection_items(db, &collection_id) {
        Ok(_) => {
            model.write().status = "Unavailable books removed.".to_owned();
            reload_collections(model);
        }
        Err(error) => model.write().status = collection_error_message(&error),
    }
}

fn start_picking(mut model: ModelSignal, collection_id: String) {
    {
        let mut guard = model.write();
        guard.collections.picking = Some(collection_id);
        guard.collections.removing = false;
        guard.collections.rename_input = None;
        guard.collections.confirm_delete = false;
    }
    reload_collections(model);
    show_local(model, LocalView::Shelf);
}

fn finish_picking(mut model: ModelSignal) {
    let target = {
        let mut guard = model.write();
        let target = guard.collections.picking.take();
        guard.collections.picked_local.clear();
        guard.collections.picked_kavita.clear();
        if let Some(id) = target.clone() {
            guard.collections.open_id = Some(id);
        }
        target
    };
    if target.is_some() {
        show_local(model, LocalView::Collections);
    }
}

fn switch_picking_server(mut model: ModelSignal, server_id: String) {
    {
        let mut guard = model.write();
        guard.kavita.switch_server(server_id);
    }
    refresh_kavita(model);
}

fn turn_collection_page(mut model: ModelSignal, delta: i64) {
    {
        let mut guard = model.write();
        let total = filter_members(&guard.collections.members, &guard.query).len();
        guard.collections.page = turn_page(total, guard.collections.page, SHELF_PAGE, delta);
    }
    fetch_covers(model);
    dioxus::document::eval("window.scrollTo(0, 0);");
}

fn book_count_label(count: usize) -> String {
    if count == 1 {
        "1 book".to_owned()
    } else {
        format!("{} books", grouped(count))
    }
}

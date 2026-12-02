//! Settings → Library: the configured folders, the folder field and browser, and Rescan.

use std::path::Path;

use dioxus::prelude::*;
use folio_storage::{Database, IdMove};

use crate::library_paths::{
    check_library_path, edit_moves, library_folders, migrated, save_folders, BrowserEntry,
    FolderBrowser, LibraryFolder, DEFAULT_PARENT, STORAGE_ROOT,
};
use crate::session::{app_files_dir, cover_dir};

use super::{database, reload, start_scan, ModelSignal, ScanScope};

/// Shown when a folder change is attempted while a scan is writing the catalogue.
const WAIT_FOR_SCAN: &str = "Wait for the scan to finish.";

/// A new folder list and the id moves that go with it, or a sentence for the user.
type Change = Result<(Vec<LibraryFolder>, Vec<IdMove>), String>;

pub(super) fn library_section(model: ModelSignal) -> Element {
    let folders = model.read().library_paths.clone();
    let input = model.read().path_input.clone();
    let editing = model.read().path_editing.is_some();
    let error = model.read().path_error.clone();
    let browser = model.read().browse.clone();
    let scanning = model.read().scanning;
    let scan_status = model.read().scan_status.clone();
    let empty = folders.is_empty();
    let editor = match browser {
        Some(browser) => browser_panel(model, browser),
        None => field_panel(model, input, editing),
    };
    rsx! {
        if empty {
            p { class: "f-empty", "No library folders." }
        } else {
            ul {
                class: "f-list",
                for folder in folders {
                    {folder_row(model, folder)}
                }
            }
        }
        {editor}
        if !error.is_empty() {
            p { class: "f-help", "{error}" }
        }
        div {
            class: "f-actions",
            button {
                class: "f-btn f-btn--action",
                disabled: scanning,
                onclick: move |_| start_scan(model, ScanScope::Full),
                "Rescan"
            }
        }
        if !scan_status.is_empty() {
            p { class: "f-status", "{scan_status}" }
        }
    }
}

fn folder_row(model: ModelSignal, folder: LibraryFolder) -> Element {
    // clone: each button's handler owns its own copy of the folder
    let edit = folder.clone();
    let remove = folder.clone();
    rsx! {
        li {
            key: "{folder.as_str()}",
            class: "f-list__item f-list__item--actions",
            span { class: "f-list__text", "{folder.as_str()}" }
            span {
                class: "f-list__buttons",
                button {
                    class: "f-btn",
                    onclick: move |_| edit_folder_clicked(model, edit.clone()),
                    "Edit"
                }
                button {
                    class: "f-btn f-btn--danger",
                    onclick: move |_| remove_folder_clicked(model, remove.clone()),
                    "Remove"
                }
            }
        }
    }
}

fn field_panel(mut model: ModelSignal, input: String, editing: bool) -> Element {
    rsx! {
        div {
            class: "f-field",
            label { class: "f-label", r#for: "library-path", "Folder path" }
            input {
                id: "library-path",
                class: "f-input",
                value: "{input}",
                placeholder: "/storage/emulated/0/Books",
                oninput: move |event| model.write().path_input = event.value(),
            }
        }
        div {
            class: "f-actions",
            if editing {
                button {
                    class: "f-btn f-btn--primary f-btn--action",
                    onclick: move |_| save_folder_clicked(model),
                    "Save"
                }
            } else {
                button {
                    class: "f-btn f-btn--primary f-btn--action",
                    onclick: move |_| add_folder_clicked(model),
                    "Add"
                }
            }
            button {
                class: "f-btn f-btn--action",
                onclick: move |_| browse_folders_clicked(model),
                "Browse"
            }
            if editing {
                button {
                    class: "f-btn f-btn--action",
                    onclick: move |_| cancel_folder_clicked(model),
                    "Cancel"
                }
            }
        }
    }
}

fn browser_panel(model: ModelSignal, browser: FolderBrowser) -> Element {
    let inside = browser.at().is_some();
    let heading = browser.at().unwrap_or("Choose where to start.").to_owned();
    let error = browser.error().unwrap_or_default().to_owned();
    let entries = browser.entries().to_vec();
    let empty = entries.is_empty();
    rsx! {
        p { class: "f-line", "{heading}" }
        if empty {
            p { class: "f-empty", "No folders here." }
        } else {
            ul {
                class: "f-list",
                for entry in entries {
                    {browser_row(model, entry)}
                }
            }
        }
        if !error.is_empty() {
            p { class: "f-help", "{error}" }
        }
        div {
            class: "f-actions",
            if inside {
                button {
                    class: "f-btn f-btn--action",
                    onclick: move |_| folder_up_clicked(model),
                    "Up"
                }
                button {
                    class: "f-btn f-btn--primary f-btn--action",
                    onclick: move |_| use_folder_clicked(model),
                    "Use this folder"
                }
            }
            button {
                class: "f-btn f-btn--action",
                onclick: move |_| close_browser_clicked(model),
                "Cancel"
            }
        }
    }
}

fn browser_row(model: ModelSignal, entry: BrowserEntry) -> Element {
    // clone: the handler owns its copy of the path; the row still shows the entry
    let path = entry.path.clone();
    rsx! {
        li {
            key: "{entry.path}",
            class: "f-list__item",
            button {
                class: "f-btn f-btn--block",
                onclick: move |_| open_folder_clicked(model, path.clone()),
                "{entry.label}"
            }
        }
    }
}

fn add_folder_clicked(model: ModelSignal) {
    commit(model, None);
}

fn save_folder_clicked(model: ModelSignal) {
    let editing = model.read().path_editing.clone();
    if let Some(editing) = editing {
        commit(model, Some(editing));
    }
}

fn cancel_folder_clicked(mut model: ModelSignal) {
    let mut guard = model.write();
    guard.path_editing = None;
    guard.path_input.clear();
    guard.path_error.clear();
}

fn edit_folder_clicked(mut model: ModelSignal, folder: LibraryFolder) {
    let mut guard = model.write();
    guard.path_input = folder.as_str().to_owned();
    guard.path_editing = Some(folder);
    guard.path_error.clear();
    guard.browse = None;
}

fn remove_folder_clicked(model: ModelSignal, folder: LibraryFolder) {
    apply_change(model, move |_, committed| {
        let kept = committed
            .into_iter()
            .filter(|listed| *listed != folder)
            .collect();
        Ok((kept, Vec::new()))
    });
}

/// Check the field and store it as a new folder, or in place of `editing`.
fn commit(model: ModelSignal, editing: Option<LibraryFolder>) {
    let input = model.read().path_input.clone();
    apply_change(model, move |db, committed| {
        let checked = check_library_path(&input, &committed, editing.as_ref(), &app_files_dir())
            .map_err(|rejected| rejected.to_string())?;
        let mut folders = committed;
        let Some(old) = editing else {
            folders.push(checked);
            return Ok((folders, Vec::new()));
        };
        let ids = db
            .catalog()
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|item| item.id)
            .collect::<Vec<_>>();
        let moves = edit_moves(&old, &checked, &ids);
        match folders.iter_mut().find(|listed| **listed == old) {
            Some(slot) => *slot = checked,
            None => return Err(format!("{} is no longer a library folder.", old.as_str())),
        }
        Ok((folders, moves))
    });
}

/// Refuse while a scan runs, store the list that `change` builds from the committed one,
/// then reload and start a local scan.
fn apply_change(
    mut model: ModelSignal,
    change: impl FnOnce(&Database, Vec<LibraryFolder>) -> Change,
) {
    let scanning = model.read().scanning;
    if scanning {
        model.write().path_error = WAIT_FOR_SCAN.to_owned();
        return;
    }
    match store_change(change) {
        Ok(()) => {
            {
                let mut guard = model.write();
                guard.path_input.clear();
                guard.path_editing = None;
                guard.path_error.clear();
                guard.browse = None;
            }
            reload(model);
            start_scan(model, ScanScope::Local);
        }
        Err(message) => model.write().path_error = message,
    }
}

fn store_change(
    change: impl FnOnce(&Database, Vec<LibraryFolder>) -> Change,
) -> Result<(), String> {
    let db = database().map_err(|error| error.to_string())?;
    if !migrated(db).map_err(|error| error.to_string())? {
        return Err(format!(
            "Folio cannot read {DEFAULT_PARENT} yet. Allow access to all files, then tap Rescan."
        ));
    }
    let committed = library_folders(db).map_err(|error| error.to_string())?;
    let (folders, moves) = change(db, committed)?;
    save_folders(db, &folders, moves, &cover_dir(&app_files_dir()))
        .map_err(|error| error.to_string())
}

fn browse_folders_clicked(mut model: ModelSignal) {
    let browser = FolderBrowser::new(Path::new(STORAGE_ROOT));
    let mut guard = model.write();
    guard.browse = Some(browser);
    guard.path_error.clear();
}

fn open_folder_clicked(model: ModelSignal, path: String) {
    steer(model, |browser| browser.open(&path));
}

fn folder_up_clicked(model: ModelSignal) {
    steer(model, FolderBrowser::up);
}

/// Put the shown folder in the field and add it, or save it in place of the folder being
/// edited, through the same check and commit as a typed path.
fn use_folder_clicked(mut model: ModelSignal) {
    let chosen = model
        .read()
        .browse
        .as_ref()
        .and_then(|browser| browser.at().map(str::to_owned));
    let Some(chosen) = chosen else {
        return;
    };
    {
        let mut guard = model.write();
        guard.path_input = chosen;
        guard.browse = None;
    }
    let editing = model.read().path_editing.clone();
    commit(model, editing);
}

fn close_browser_clicked(mut model: ModelSignal) {
    model.write().browse = None;
}

/// Move the open browser. The browser is taken out of the model first, so listing a folder
/// never happens while the model is locked.
fn steer(mut model: ModelSignal, step: impl FnOnce(&mut FolderBrowser)) {
    let taken = model.write().browse.take();
    let Some(mut browser) = taken else {
        return;
    };
    step(&mut browser);
    model.write().browse = Some(browser);
}

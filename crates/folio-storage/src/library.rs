use rusqlite::{params, Connection};

use crate::{Database, StorageError};

/// Settings key that holds the library folder list, one absolute path per line.
pub const LIBRARY_PATHS_KEY: &str = "library.paths";

/// Every column that holds a local book id.
const BOOK_ID_COLUMNS: [(&str, &str); 12] = [
    ("items", "id"),
    ("items", "source"),
    ("progress", "book_id"),
    ("sessions", "book_id"),
    ("bookmarks", "book_id"),
    ("annotations", "book_id"),
    ("sync_queue", "book_id"),
    ("search_index", "book_id"),
    ("collection_items", "item_id"),
    ("tags", "book_id"),
    ("ratings", "book_id"),
    ("history", "book_id"),
];

/// One rewrite of saved book ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdMove {
    /// Rewrite `from` itself and every id beneath `from/`, putting `to` in place of `from`.
    /// `to` must not lie beneath `from`. Only the first-run migration uses it.
    Subtree {
        /// Old prefix.
        from: String,
        /// New prefix.
        to: String,
    },
    /// Rewrite the one id `from` to `to`.
    Single {
        /// Old id.
        from: String,
        /// New id.
        to: String,
    },
}

impl IdMove {
    fn ends(&self) -> (&str, &str) {
        match self {
            Self::Subtree { from, to } | Self::Single { from, to } => (from, to),
        }
    }

    fn rewrite(&self, table: &str, column: &str) -> String {
        match self {
            Self::Subtree { .. } => format!(
                "UPDATE OR REPLACE {table} SET {column} = ?2 || substr({column}, length(?1) + 1) \
                 WHERE {column} = ?1 OR substr({column}, 1, length(?1) + 1) = ?1 || '/'"
            ),
            Self::Single { .. } => {
                format!("UPDATE OR REPLACE {table} SET {column} = ?2 WHERE {column} = ?1")
            }
        }
    }

    fn matching_items(&self) -> &'static str {
        match self {
            Self::Subtree { .. } => {
                "SELECT id FROM items
                 WHERE id = ?1 OR substr(id, 1, length(?1) + 1) = ?1 || '/'
                 ORDER BY id"
            }
            Self::Single { .. } => "SELECT id FROM items WHERE id = ?1",
        }
    }
}

pub(crate) fn item_ids(conn: &Connection) -> Result<Vec<String>, StorageError> {
    let mut statement = conn.prepare("SELECT id FROM items ORDER BY id")?;
    let rows = statement.query_map([], |row| row.get(0))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StorageError::from)
}

pub(crate) fn settings(conn: &Connection) -> Result<Vec<(String, String)>, StorageError> {
    let mut statement = conn.prepare("SELECT key, value FROM settings ORDER BY key")?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StorageError::from)
}

pub(crate) fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<(), StorageError> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

pub(crate) fn server_ids(conn: &Connection) -> Result<Vec<String>, StorageError> {
    let mut statement = conn.prepare("SELECT id FROM servers ORDER BY id")?;
    let rows = statement.query_map([], |row| row.get(0))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StorageError::from)
}

/// Store the library folder list and rewrite saved book ids, in one transaction.
///
/// Returns the catalogue ids that moved, as `(old, new)` pairs, so the caller can rename
/// their cover files once the transaction has committed. A move onto an id that already
/// holds a row replaces that row in `items`, `progress`, `history` and `ratings`, collapses
/// identical pairs in `tags`, `collection_items` and `search_index`, and keeps both rows in
/// the tables keyed by their own ids. Matching uses `substr` and equality, never `LIKE`.
///
/// # Errors
///
/// Returns [`StorageError::EmptyId`] when a move has an empty end, and a SQLite error when
/// a statement fails. Nothing is written in either case.
pub fn save_library_paths(
    db: &Database,
    value: &str,
    moves: Vec<IdMove>,
) -> Result<Vec<(String, String)>, StorageError> {
    let empty = moves.iter().any(|step| {
        let (from, to) = step.ends();
        from.is_empty() || to.is_empty()
    });
    if empty {
        return Err(StorageError::EmptyId);
    }
    let value = value.to_owned();
    db.work(move |conn| {
        let transaction = conn.transaction()?;
        let mut moved = Vec::new();
        for step in &moves {
            moved.extend(moved_items(&transaction, step)?);
            let (from, to) = step.ends();
            for (table, column) in BOOK_ID_COLUMNS {
                transaction.execute(&step.rewrite(table, column), params![from, to])?;
            }
        }
        set_setting(&transaction, LIBRARY_PATHS_KEY, &value)?;
        transaction.commit()?;
        Ok(moved)
    })
}

/// Catalogue ids `step` will rewrite, read before the rewrite runs.
fn moved_items(conn: &Connection, step: &IdMove) -> Result<Vec<(String, String)>, StorageError> {
    let (from, to) = step.ends();
    let mut statement = conn.prepare(step.matching_items())?;
    let ids = statement
        .query_map([from], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ids
        .into_iter()
        .filter_map(|old| {
            let new = format!("{to}{}", old.strip_prefix(from)?);
            Some((old, new))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{save_library_paths, IdMove, BOOK_ID_COLUMNS, LIBRARY_PATHS_KEY};
    use crate::{Database, StorageError};

    fn open() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().expect("dir");
        let db = Database::open(&dir.path().join("folio.sqlite")).expect("db");
        (dir, db)
    }

    fn seed(db: &Database, id: &str) {
        let id = id.to_owned();
        db.work(move |conn| {
            let id = id.as_str();
            conn.execute(
                "INSERT INTO items (id, title, source, file_type) VALUES (?1, 't', ?1, 'epub')",
                [id],
            )?;
            conn.execute(
                "INSERT INTO progress (book_id, locator, updated_at) VALUES (?1, 'page:1', 1)",
                [id],
            )?;
            conn.execute(
                "INSERT INTO sessions (id, book_id, started_at) VALUES ('s' || ?1, ?1, 1)",
                [id],
            )?;
            conn.execute(
                "INSERT INTO bookmarks (id, book_id, locator) VALUES ('b' || ?1, ?1, 'page:1')",
                [id],
            )?;
            conn.execute(
                "INSERT INTO annotations (id, book_id, locator, body)
                 VALUES ('a' || ?1, ?1, 'page:1', 'note')",
                [id],
            )?;
            conn.execute(
                "INSERT INTO sync_queue (id, book_id, payload) VALUES ('q' || ?1, ?1, '{}')",
                [id],
            )?;
            conn.execute(
                "INSERT INTO search_index (book_id, chapter, body) VALUES (?1, 'c1', 'text')",
                [id],
            )?;
            conn.execute(
                "INSERT INTO collection_items (collection_id, item_id) VALUES ('c', ?1)",
                [id],
            )?;
            conn.execute("INSERT INTO tags (book_id, tag) VALUES (?1, 'tag')", [id])?;
            conn.execute("INSERT INTO ratings (book_id, halves) VALUES (?1, 4)", [id])?;
            conn.execute(
                "INSERT INTO history (book_id, opened_at) VALUES (?1, 1)",
                [id],
            )?;
            Ok(())
        })
        .expect("seed");
    }

    fn ids_in(db: &Database, table: &'static str, column: &'static str) -> Vec<String> {
        db.work(move |conn| {
            let mut statement =
                conn.prepare(&format!("SELECT {column} FROM {table} ORDER BY {column}"))?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(StorageError::from)
        })
        .expect("ids")
    }

    fn pair(old: &str, new: &str) -> (String, String) {
        (old.to_owned(), new.to_owned())
    }

    fn stored_list(db: &Database) -> Option<String> {
        db.settings()
            .expect("settings")
            .into_iter()
            .find(|(key, _)| key == LIBRARY_PATHS_KEY)
            .map(|(_, value)| value)
    }

    #[test]
    fn subtree_move_rewrites_every_column_and_spares_a_sibling_prefix() {
        let (_dir, db) = open();
        for id in ["Books", "Books/Hello.epub", "Books2/y.epub", "Kids/x.epub"] {
            seed(&db, id);
        }
        let moves = vec![IdMove::Subtree {
            from: "Books".to_owned(),
            to: "/s/Books".to_owned(),
        }];
        let moved = save_library_paths(&db, "/s/Books", moves).expect("save");
        assert_eq!(
            moved,
            [
                pair("Books", "/s/Books"),
                pair("Books/Hello.epub", "/s/Books/Hello.epub")
            ]
        );
        for (table, column) in BOOK_ID_COLUMNS {
            assert_eq!(
                ids_in(&db, table, column),
                [
                    "/s/Books",
                    "/s/Books/Hello.epub",
                    "Books2/y.epub",
                    "Kids/x.epub"
                ],
                "{table}.{column}"
            );
        }
        assert_eq!(stored_list(&db).as_deref(), Some("/s/Books"));
    }

    #[test]
    fn single_move_rewrites_one_id_only() {
        let (_dir, db) = open();
        seed(&db, "/a/x.epub");
        seed(&db, "/a/y.epub");
        let moves = vec![IdMove::Single {
            from: "/a/x.epub".to_owned(),
            to: "/b/x.epub".to_owned(),
        }];
        let moved = save_library_paths(&db, "/b", moves).expect("save");
        assert_eq!(moved, [pair("/a/x.epub", "/b/x.epub")]);
        for (table, column) in BOOK_ID_COLUMNS {
            assert_eq!(
                ids_in(&db, table, column),
                ["/a/y.epub", "/b/x.epub"],
                "{table}.{column}"
            );
        }
    }

    #[test]
    fn moved_row_replaces_an_orphan_and_bookmarks_merge() {
        let (_dir, db) = open();
        seed(&db, "/a/x.epub");
        db.work(|conn| {
            conn.execute_batch(
                "INSERT INTO progress (book_id, locator, updated_at) VALUES ('/b/x.epub', 'page:9', 2);
                 INSERT INTO bookmarks (id, book_id, locator) VALUES ('orphan', '/b/x.epub', 'page:9');
                 INSERT INTO ratings (book_id, halves) VALUES ('/b/x.epub', 1);",
            )?;
            Ok(())
        })
        .expect("orphan");
        let moves = vec![IdMove::Single {
            from: "/a/x.epub".to_owned(),
            to: "/b/x.epub".to_owned(),
        }];
        save_library_paths(&db, "/b", moves).expect("save");
        assert_eq!(
            db.progress("/b/x.epub").expect("progress").as_deref(),
            Some("page:1")
        );
        assert_eq!(ids_in(&db, "progress", "book_id"), ["/b/x.epub"]);
        assert_eq!(
            ids_in(&db, "bookmarks", "book_id"),
            ["/b/x.epub", "/b/x.epub"]
        );
        let halves: i64 = db
            .work(|conn| {
                Ok(conn.query_row(
                    "SELECT halves FROM ratings WHERE book_id = '/b/x.epub'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .expect("rating");
        assert_eq!(halves, 4);
    }

    #[test]
    fn an_empty_list_is_stored() {
        let (_dir, db) = open();
        save_library_paths(&db, "", Vec::new()).expect("save");
        assert_eq!(stored_list(&db).as_deref(), Some(""));
    }

    #[test]
    fn a_failed_statement_writes_nothing() {
        let (_dir, db) = open();
        seed(&db, "Books/x.epub");
        db.work(|conn| {
            conn.execute_batch("DROP TABLE ratings")?;
            Ok(())
        })
        .expect("drop");
        let moves = vec![IdMove::Subtree {
            from: "Books".to_owned(),
            to: "/s/Books".to_owned(),
        }];
        assert!(save_library_paths(&db, "/s/Books", moves).is_err());
        assert_eq!(ids_in(&db, "items", "id"), ["Books/x.epub"]);
        assert_eq!(stored_list(&db), None);
    }

    #[test]
    fn an_empty_end_is_refused() {
        let (_dir, db) = open();
        let moves = vec![IdMove::Single {
            from: String::new(),
            to: "/b".to_owned(),
        }];
        assert!(matches!(
            save_library_paths(&db, "/b", moves),
            Err(StorageError::EmptyId)
        ));
        assert_eq!(stored_list(&db), None);
    }
}

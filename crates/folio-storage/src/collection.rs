//! Collections, tags, ratings, smart rules, and history.

use rusqlite::{params, Connection};

use crate::kavita::{published_generation, series_is_published};
use crate::{Database, StorageError};

/// Maximum length of a manual collection name in Unicode scalar values.
pub const MAX_COLLECTION_NAME_CHARS: usize = 120;

/// Summary row for one manual collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualCollectionRow {
    /// Opaque collection identifier.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Visible local + published Kavita books currently resolved in this collection.
    pub book_count: usize,
}

/// One published Kavita series belonging to a manual collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionKavitaMember {
    /// Owning Kavita server identifier.
    pub server_id: String,
    /// Display name of the owning server.
    pub server_name: String,
    /// Kavita series identifier.
    pub series_id: i64,
    /// Series title from the published mirror.
    pub title: String,
    /// Format label from the published mirror (`epub`, `pdf`, `archive`, `image`).
    pub format: String,
}

/// Resolved members of one manual collection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManualCollectionMembers {
    /// Local catalogue book ids present in `items`.
    pub local_item_ids: Vec<String>,
    /// Published Kavita series resolved against `servers` and `kavita_series`.
    pub kavita_series: Vec<CollectionKavitaMember>,
    /// Local `collection_items` rows whose `item_id` is currently absent from `items`.
    pub missing_local_count: usize,
}

/// Trim and validate a manual collection name.
///
/// Rejects blank input, control characters (including line breaks), and names longer than
/// [`MAX_COLLECTION_NAME_CHARS`] Unicode scalar values.
///
/// # Errors
///
/// Returns [`StorageError::InvalidName`] when the input fails validation.
pub fn validate_collection_name(input: &str) -> Result<String, StorageError> {
    let trimmed = input.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || trimmed.chars().count() > MAX_COLLECTION_NAME_CHARS
    {
        return Err(StorageError::InvalidName);
    }
    Ok(trimmed.to_owned())
}

/// List manual collections (excluding smart collections) ordered by ASCII case-folded name then id.
///
/// # Errors
///
/// Returns an error when the writer cannot read.
pub fn list_manual_collections(db: &Database) -> Result<Vec<ManualCollectionRow>, StorageError> {
    db.work(|conn| {
        let mut statement = conn.prepare(
            "SELECT c.id, c.name,
                (SELECT COUNT(*) FROM collection_items ci
                 JOIN items i ON i.id = ci.item_id
                 WHERE ci.collection_id = c.id)
                +
                (SELECT COUNT(*) FROM collection_kavita_series ck
                 JOIN servers s ON s.id = ck.server_id AND s.kind = 'kavita'
                 JOIN kavita_generation g ON g.server_id = ck.server_id
                 JOIN kavita_series ks
                   ON ks.server_id = ck.server_id
                  AND ks.series_id = ck.series_id
                  AND ks.generation = g.published
                 WHERE ck.collection_id = c.id)
             FROM collections c
             WHERE c.id NOT IN (SELECT collection_id FROM smart_rules)
             ORDER BY lower(c.name), c.id",
        )?;
        let rows = statement.query_map([], |row| {
            let count: i64 = row.get(2)?;
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, count))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, name, count) = row?;
            let book_count = usize::try_from(count).unwrap_or(0);
            out.push(ManualCollectionRow {
                id,
                name,
                book_count,
            });
        }
        Ok(out)
    })
}

/// Create a manual collection with an opaque 32-character lowercase hex id.
///
/// Duplicate detection uses SQLite's ASCII case-insensitive `lower()` across manual collections.
///
/// # Errors
///
/// Returns [`StorageError::InvalidName`] for invalid input, [`StorageError::Taken`] when another
/// manual collection has the same ASCII case-folded name, or a SQLite error.
pub fn create_manual_collection(db: &Database, name: &str) -> Result<String, StorageError> {
    let name = validate_collection_name(name)?;
    db.work(move |conn| {
        let tx = conn.transaction()?;
        if manual_name_taken(&tx, &name, None)? {
            return Err(StorageError::Taken);
        }
        let id: String = tx.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
        tx.execute(
            "INSERT INTO collections (id, name) VALUES (?1, ?2)",
            params![id, name],
        )?;
        tx.commit()?;
        Ok(id)
    })
}

/// Rename a manual collection.
///
/// # Errors
///
/// Returns [`StorageError::InvalidName`] for invalid input, [`StorageError::Missing`] when `id`
/// does not name a manual collection, or [`StorageError::Taken`] on an ASCII case-folded collision
/// with another manual collection.
pub fn rename_manual_collection(db: &Database, id: &str, name: &str) -> Result<(), StorageError> {
    let id = owned_id(id)?;
    let name = validate_collection_name(name)?;
    db.work(move |conn| {
        let tx = conn.transaction()?;
        if !is_manual_collection(&tx, &id)? {
            return Err(StorageError::Missing);
        }
        if manual_name_taken(&tx, &name, Some(&id))? {
            return Err(StorageError::Taken);
        }
        tx.execute(
            "UPDATE collections SET name = ?1 WHERE id = ?2",
            params![name, id],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// Delete a manual collection and all of its membership rows.
///
/// # Errors
///
/// Returns [`StorageError::Missing`] when `id` does not name a manual collection.
pub fn delete_manual_collection(db: &Database, id: &str) -> Result<(), StorageError> {
    let id = owned_id(id)?;
    db.work(move |conn| {
        let tx = conn.transaction()?;
        if !is_manual_collection(&tx, &id)? {
            return Err(StorageError::Missing);
        }
        tx.execute(
            "DELETE FROM collection_items WHERE collection_id = ?1",
            [&id],
        )?;
        tx.execute(
            "DELETE FROM collection_kavita_series WHERE collection_id = ?1",
            [&id],
        )?;
        tx.execute("DELETE FROM collections WHERE id = ?1", [&id])?;
        tx.commit()?;
        Ok(())
    })
}

/// Idempotently add or remove a local Shelf item in a manual collection.
///
/// # Errors
///
/// Returns [`StorageError::Missing`] when `collection_id` is not a manual collection or (on add)
/// when `item_id` is absent from `items`.
pub fn set_collection_item(
    db: &Database,
    collection_id: &str,
    item_id: &str,
    member: bool,
) -> Result<(), StorageError> {
    let collection_id = owned_id(collection_id)?;
    let item_id = owned_id(item_id)?;
    db.work(move |conn| {
        let tx = conn.transaction()?;
        if !is_manual_collection(&tx, &collection_id)? {
            return Err(StorageError::Missing);
        }
        if member {
            let exists = tx
                .prepare("SELECT 1 FROM items WHERE id = ?1")?
                .exists([&item_id])?;
            if !exists {
                return Err(StorageError::Missing);
            }
            tx.execute(
                "INSERT OR IGNORE INTO collection_items (collection_id, item_id) VALUES (?1, ?2)",
                params![collection_id, item_id],
            )?;
        } else {
            tx.execute(
                "DELETE FROM collection_items WHERE collection_id = ?1 AND item_id = ?2",
                params![collection_id, item_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    })
}

/// Idempotently add or remove a published Kavita series in a manual collection.
///
/// # Errors
///
/// Returns [`StorageError::Missing`] when `collection_id` is not a manual collection or (on add)
/// when `(server_id, series_id)` is not in the server's published generation.
pub fn set_collection_kavita_series(
    db: &Database,
    collection_id: &str,
    server_id: &str,
    series_id: i64,
    member: bool,
) -> Result<(), StorageError> {
    let collection_id = owned_id(collection_id)?;
    let server_id = owned_id(server_id)?;
    db.work(move |conn| {
        let tx = conn.transaction()?;
        if !is_manual_collection(&tx, &collection_id)? {
            return Err(StorageError::Missing);
        }
        if member {
            let published = published_generation(&tx, &server_id)?;
            if published <= 0 || !series_is_published(&tx, &server_id, series_id, published)? {
                return Err(StorageError::Missing);
            }
            tx.execute(
                "INSERT OR IGNORE INTO collection_kavita_series (collection_id, server_id, series_id)
                 VALUES (?1, ?2, ?3)",
                params![collection_id, server_id, series_id],
            )?;
        } else {
            tx.execute(
                "DELETE FROM collection_kavita_series
                 WHERE collection_id = ?1 AND server_id = ?2 AND series_id = ?3",
                params![collection_id, server_id, series_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    })
}

/// Read resolved local and Kavita members of one manual collection plus its retired local count.
///
/// # Errors
///
/// Returns [`StorageError::Missing`] when `collection_id` does not name a manual collection.
pub fn manual_collection_members(
    db: &Database,
    collection_id: &str,
) -> Result<ManualCollectionMembers, StorageError> {
    let collection_id = owned_id(collection_id)?;
    db.work(move |conn| {
        if !is_manual_collection(conn, &collection_id)? {
            return Err(StorageError::Missing);
        }
        let local_item_ids = {
            let mut stmt = conn.prepare(
                "SELECT ci.item_id FROM collection_items ci
                 JOIN items i ON i.id = ci.item_id
                 WHERE ci.collection_id = ?1
                 ORDER BY ci.item_id",
            )?;
            let rows = stmt.query_map([&collection_id], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let missing_raw: i64 = conn.query_row(
            "SELECT COUNT(*) FROM collection_items
             WHERE collection_id = ?1 AND item_id NOT IN (SELECT id FROM items)",
            [&collection_id],
            |row| row.get(0),
        )?;
        let missing_local_count = usize::try_from(missing_raw).unwrap_or(0);
        let kavita_series = {
            let mut stmt = conn.prepare(
                "SELECT ck.server_id, s.display_name, ck.series_id, ks.name, ks.format
                 FROM collection_kavita_series ck
                 JOIN servers s ON s.id = ck.server_id AND s.kind = 'kavita'
                 JOIN kavita_generation g ON g.server_id = ck.server_id
                 JOIN kavita_series ks
                   ON ks.server_id = ck.server_id
                  AND ks.series_id = ck.series_id
                  AND ks.generation = g.published
                 WHERE ck.collection_id = ?1
                 ORDER BY lower(ks.name), ck.server_id, ck.series_id",
            )?;
            let rows = stmt.query_map([&collection_id], |row| {
                Ok(CollectionKavitaMember {
                    server_id: row.get(0)?,
                    server_name: row.get(1)?,
                    series_id: row.get(2)?,
                    title: row.get(3)?,
                    format: row.get(4)?,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        Ok(ManualCollectionMembers {
            local_item_ids,
            kavita_series,
            missing_local_count,
        })
    })
}

/// Return manual collection ids containing `(server_id, series_id)`.
///
/// # Errors
///
/// Returns an error when `server_id` is empty or the writer cannot read.
pub fn kavita_series_collection_ids(
    db: &Database,
    server_id: &str,
    series_id: i64,
) -> Result<Vec<String>, StorageError> {
    let server_id = owned_id(server_id)?;
    db.work(move |conn| {
        let mut stmt = conn.prepare(
            "SELECT ck.collection_id
             FROM collection_kavita_series ck
             JOIN collections c ON c.id = ck.collection_id
             WHERE ck.server_id = ?1
               AND ck.series_id = ?2
               AND c.id NOT IN (SELECT collection_id FROM smart_rules)
             ORDER BY ck.collection_id",
        )?;
        let rows = stmt.query_map(params![server_id, series_id], |row| row.get(0))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    })
}

/// Delete local `collection_items` rows in `collection_id` that are no longer in `items`.
///
/// # Errors
///
/// Returns [`StorageError::Missing`] when `collection_id` does not name a manual collection.
pub fn prune_missing_local_collection_items(
    db: &Database,
    collection_id: &str,
) -> Result<usize, StorageError> {
    let collection_id = owned_id(collection_id)?;
    db.work(move |conn| {
        let tx = conn.transaction()?;
        if !is_manual_collection(&tx, &collection_id)? {
            return Err(StorageError::Missing);
        }
        let changed = tx.execute(
            "DELETE FROM collection_items
             WHERE collection_id = ?1 AND item_id NOT IN (SELECT id FROM items)",
            [&collection_id],
        )?;
        tx.commit()?;
        Ok(changed)
    })
}

fn is_manual_collection(conn: &Connection, id: &str) -> Result<bool, StorageError> {
    conn.prepare(
        "SELECT 1 FROM collections
         WHERE id = ?1 AND id NOT IN (SELECT collection_id FROM smart_rules)",
    )?
    .exists([id])
    .map_err(StorageError::from)
}

fn manual_name_taken(
    conn: &Connection,
    name: &str,
    exclude_id: Option<&str>,
) -> Result<bool, StorageError> {
    match exclude_id {
        Some(exclude) => conn
            .prepare(
                "SELECT 1 FROM collections
                 WHERE lower(name) = lower(?1)
                   AND id != ?2
                   AND id NOT IN (SELECT collection_id FROM smart_rules)",
            )?
            .exists(params![name, exclude])
            .map_err(StorageError::from),
        None => conn
            .prepare(
                "SELECT 1 FROM collections
                 WHERE lower(name) = lower(?1)
                   AND id NOT IN (SELECT collection_id FROM smart_rules)",
            )?
            .exists([name])
            .map_err(StorageError::from),
    }
}

/// Create a named collection.
///
/// # Errors
///
/// Returns an error when an id or the name is empty, or the writer cannot commit.
pub fn create_collection(db: &Database, id: &str, name: &str) -> Result<(), StorageError> {
    let id = owned_id(id)?;
    let name = owned_id(name)?;
    db.work(move |conn| {
        conn.execute(
            "INSERT INTO collections (id, name) VALUES (?1, ?2)",
            params![id, name],
        )?;
        Ok(())
    })
}

/// Add an item to a collection.
///
/// # Errors
///
/// Returns an error when an id is empty or the writer cannot commit.
pub fn add_collection_item(
    db: &Database,
    collection_id: &str,
    item_id: &str,
) -> Result<(), StorageError> {
    let collection_id = owned_id(collection_id)?;
    let item_id = owned_id(item_id)?;
    db.work(move |conn| {
        conn.execute(
            "INSERT INTO collection_items (collection_id, item_id) VALUES (?1, ?2)",
            params![collection_id, item_id],
        )?;
        Ok(())
    })
}

/// Remove an item from a collection.
///
/// # Errors
///
/// Returns an error when the row is missing or the writer cannot commit.
pub fn remove_collection_item(
    db: &Database,
    collection_id: &str,
    item_id: &str,
) -> Result<(), StorageError> {
    let collection_id = owned_id(collection_id)?;
    let item_id = owned_id(item_id)?;
    db.work(move |conn| {
        let changed = conn.execute(
            "DELETE FROM collection_items WHERE collection_id = ?1 AND item_id = ?2",
            params![collection_id, item_id],
        )?;
        if changed != 1 {
            return Err(StorageError::Missing);
        }
        Ok(())
    })
}

/// Item ids in a collection, in id order.
///
/// # Errors
///
/// Returns an error when the writer cannot read.
pub fn collection_items(db: &Database, collection_id: &str) -> Result<Vec<String>, StorageError> {
    let collection_id = collection_id.to_owned();
    db.work(move |conn| {
        let mut statement = conn.prepare(
            "SELECT item_id FROM collection_items WHERE collection_id = ?1 ORDER BY item_id",
        )?;
        let rows = statement.query_map([collection_id], |row| row.get(0))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    })
}

/// Attach a tag.
///
/// # Errors
///
/// Returns an error when the book id or tag is empty, or the writer cannot commit.
pub fn add_tag(db: &Database, book_id: &str, tag: &str) -> Result<(), StorageError> {
    let book_id = owned_id(book_id)?;
    let tag = owned_id(tag)?;
    db.work(move |conn| {
        conn.execute(
            "INSERT INTO tags (book_id, tag) VALUES (?1, ?2)",
            params![book_id, tag],
        )?;
        Ok(())
    })
}

/// Tags for one book, in tag order.
///
/// # Errors
///
/// Returns an error when the writer cannot read.
pub fn tags(db: &Database, book_id: &str) -> Result<Vec<String>, StorageError> {
    let book_id = book_id.to_owned();
    db.work(move |conn| {
        let mut statement = conn.prepare("SELECT tag FROM tags WHERE book_id = ?1 ORDER BY tag")?;
        let rows = statement.query_map([book_id], |row| row.get(0))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    })
}

/// Store a half-star rating. `halves` is 1..=10.
///
/// # Errors
///
/// Returns an error when `halves` is outside 1..=10 or the writer cannot commit.
pub fn set_rating(db: &Database, book_id: &str, halves: u8) -> Result<(), StorageError> {
    let book_id = owned_id(book_id)?;
    if !(1..=10).contains(&halves) {
        return Err(StorageError::Rating);
    }
    let halves = i64::from(halves);
    db.work(move |conn| {
        conn.execute(
            "INSERT INTO ratings (book_id, halves) VALUES (?1, ?2)
             ON CONFLICT(book_id) DO UPDATE SET halves = excluded.halves",
            params![book_id, halves],
        )?;
        Ok(())
    })
}

/// Half-star rating, when one is stored.
///
/// # Errors
///
/// Returns an error when the writer cannot read.
pub fn rating(db: &Database, book_id: &str) -> Result<Option<u8>, StorageError> {
    let book_id = book_id.to_owned();
    db.work(move |conn| {
        match conn.query_row(
            "SELECT halves FROM ratings WHERE book_id = ?1",
            [book_id],
            |row| row.get::<_, i64>(0),
        ) {
            Ok(halves) => u8::try_from(halves)
                .map(Some)
                .map_err(|_| StorageError::EmptyId),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(error) => Err(error.into()),
        }
    })
}

/// One smart-collection rule.
///
/// # Errors
///
/// Returns an error when a field is empty or the writer cannot commit.
pub fn set_smart_rule(
    db: &Database,
    collection_id: &str,
    field: &str,
    expected: &str,
) -> Result<(), StorageError> {
    let collection_id = owned_id(collection_id)?;
    let field = owned_id(field)?;
    let expected = owned_id(expected)?;
    db.work(move |conn| {
        conn.execute(
            "INSERT INTO collections (id, name) VALUES (?1, ?1)
             ON CONFLICT(id) DO NOTHING",
            [&collection_id],
        )?;
        conn.execute(
            "INSERT INTO smart_rules (collection_id, field, expected) VALUES (?1, ?2, ?3)
             ON CONFLICT(collection_id) DO UPDATE SET field = excluded.field, expected = excluded.expected",
            params![collection_id, field, expected],
        )?;
        Ok(())
    })
}

/// The smart rule for a collection.
///
/// # Errors
///
/// Returns an error when the writer cannot read.
pub fn smart_rule(
    db: &Database,
    collection_id: &str,
) -> Result<Option<(String, String)>, StorageError> {
    let collection_id = collection_id.to_owned();
    db.work(move |conn| {
        match conn.query_row(
            "SELECT field, expected FROM smart_rules WHERE collection_id = ?1",
            [collection_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ) {
            Ok(rule) => Ok(Some(rule)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(error) => Err(error.into()),
        }
    })
}

/// Record that a book was opened. This does not change Continue Reading.
///
/// # Errors
///
/// Returns an error when `book_id` is empty or the writer cannot commit.
pub fn open_history(db: &Database, book_id: &str, opened_at: i64) -> Result<(), StorageError> {
    let book_id = owned_id(book_id)?;
    db.work(move |conn| {
        conn.execute(
            "INSERT INTO history (book_id, opened_at) VALUES (?1, ?2)
             ON CONFLICT(book_id) DO UPDATE SET opened_at = excluded.opened_at",
            params![book_id, opened_at],
        )?;
        Ok(())
    })
}

/// History rows, newest first.
///
/// # Errors
///
/// Returns an error when the writer cannot read.
pub fn history(db: &Database) -> Result<Vec<(String, i64)>, StorageError> {
    db.work(|conn| {
        let mut statement = conn
            .prepare("SELECT book_id, opened_at FROM history ORDER BY opened_at DESC, book_id")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    })
}

/// Remove one history row.
///
/// # Errors
///
/// Returns an error when the row is missing or the writer cannot commit.
pub fn clear_history_one(db: &Database, book_id: &str) -> Result<(), StorageError> {
    let book_id = owned_id(book_id)?;
    db.work(move |conn| one_row(conn, "DELETE FROM history WHERE book_id = ?1", &book_id))
}

/// Remove every history row.
///
/// # Errors
///
/// Returns an error when the writer cannot commit.
pub fn clear_history(db: &Database) -> Result<(), StorageError> {
    db.work(|conn| {
        conn.execute("DELETE FROM history", [])?;
        Ok(())
    })
}

fn one_row(conn: &Connection, sql: &str, id: &str) -> Result<(), StorageError> {
    let changed = conn.execute(sql, [id])?;
    if changed != 1 {
        return Err(StorageError::Missing);
    }
    Ok(())
}

fn owned_id(value: &str) -> Result<String, StorageError> {
    if value.is_empty() {
        Err(StorageError::EmptyId)
    } else {
        Ok(value.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        create_manual_collection, delete_manual_collection, kavita_series_collection_ids,
        list_manual_collections, manual_collection_members, prune_missing_local_collection_items,
        rename_manual_collection, set_collection_item, set_collection_kavita_series,
        validate_collection_name, CollectionKavitaMember,
    };
    use crate::{
        publish_kavita_mirror, save_library_paths, set_smart_rule, upsert_server, CatalogItem,
        Database, IdMove, KavitaMirror, KavitaSeriesRow, StorageError, StoredServer,
    };

    fn open_db() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Database::open(&dir.path().join("folio.sqlite")).expect("db");
        (dir, db)
    }

    fn catalog_item(id: &str, title: &str) -> CatalogItem {
        CatalogItem {
            id: id.to_owned(),
            source: id.to_owned(),
            label: title.to_owned(),
            file_type: "epub".to_owned(),
            size: Some(10),
            modified_ms: Some(1),
            series_guess: String::new(),
            series: None,
            title: title.to_owned(),
            page_count: None,
            image_child_count: None,
            fingerprint: format!("fp-{id}"),
            enriched_fingerprint: None,
        }
    }

    fn seed_kavita(db: &Database, server_id: &str, name: &str, series: &[(i64, &str)]) {
        upsert_server(
            db,
            StoredServer {
                id: server_id.to_owned(),
                kind: "kavita".to_owned(),
                url: format!("https://{server_id}.example"),
                display_name: name.to_owned(),
                secret_ref: None,
            },
        )
        .expect("server");
        let mirror = KavitaMirror {
            series: series
                .iter()
                .map(|(series_id, title)| KavitaSeriesRow {
                    series_id: *series_id,
                    name: (*title).to_owned(),
                    format: "epub".to_owned(),
                    library_id: 1,
                })
                .collect(),
            ..KavitaMirror::default()
        };
        assert!(publish_kavita_mirror(db, server_id, mirror, 0, |_| true).expect("publish"));
    }

    #[test]
    fn name_validation_enforces_trim_controls_length_and_ascii_case() {
        assert_eq!(
            validate_collection_name("  Winter reading  ").expect("valid"),
            "Winter reading"
        );
        assert!(matches!(
            validate_collection_name("   "),
            Err(StorageError::InvalidName)
        ));
        assert!(matches!(
            validate_collection_name("Line\nBreak"),
            Err(StorageError::InvalidName)
        ));
        assert!(matches!(
            validate_collection_name("Tab\there"),
            Err(StorageError::InvalidName)
        ));
        let exact_120 = "a".repeat(120);
        assert_eq!(
            validate_collection_name(&exact_120).expect("120"),
            exact_120
        );
        let over_120 = "é".repeat(121);
        assert!(matches!(
            validate_collection_name(&over_120),
            Err(StorageError::InvalidName)
        ));
    }

    #[test]
    fn manual_collection_crud_smart_exclusion_and_ascii_uniqueness() {
        let (_dir, db) = open_db();
        set_smart_rule(&db, "smart-1", "file_type", "epub").expect("smart");

        let id = create_manual_collection(&db, "  Winter Reading ").expect("create");
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));

        assert!(matches!(
            create_manual_collection(&db, "winter reading"),
            Err(StorageError::Taken)
        ));

        let ete_upper = create_manual_collection(&db, "Été").expect("Été");
        let ete_lower = create_manual_collection(&db, "été").expect("été");
        assert_ne!(ete_upper, ete_lower);

        rename_manual_collection(&db, &id, "winter reading").expect("self rename");
        assert!(matches!(
            rename_manual_collection(&db, &id, "Été"),
            Err(StorageError::Taken)
        ));

        let listed = list_manual_collections(&db).expect("list");
        assert!(listed.iter().all(|row| row.id != "smart-1"));
        assert!(matches!(
            rename_manual_collection(&db, "smart-1", "Other"),
            Err(StorageError::Missing)
        ));
        assert!(matches!(
            delete_manual_collection(&db, "smart-1"),
            Err(StorageError::Missing)
        ));
        assert!(matches!(
            manual_collection_members(&db, "smart-1"),
            Err(StorageError::Missing)
        ));

        delete_manual_collection(&db, &ete_lower).expect("delete");
        assert!(matches!(
            delete_manual_collection(&db, &ete_lower),
            Err(StorageError::Missing)
        ));
    }

    #[test]
    fn mixed_members_idempotent_toggles_reverse_lookup_prune_and_folder_move() {
        let (_dir, db) = open_db();
        db.upsert_item(catalog_item("/books/dune.epub", "Dune"))
            .expect("item");
        db.upsert_item(catalog_item("/books/gone.epub", "Gone"))
            .expect("gone");
        seed_kavita(&db, "srv-a", "Home", &[(10, "Foundation")]);
        seed_kavita(&db, "srv-b", "Cabin", &[(10, "Hyperion")]);

        let c1 = create_manual_collection(&db, "Sci-Fi").expect("c1");
        let c2 = create_manual_collection(&db, "Favourites").expect("c2");
        let _c3 = create_manual_collection(&db, "Empty").expect("c3");

        set_collection_item(&db, &c1, "/books/dune.epub", true).expect("add local");
        set_collection_item(&db, &c1, "/books/dune.epub", true).expect("idempotent local");
        set_collection_item(&db, &c1, "/books/gone.epub", true).expect("add gone");
        assert!(matches!(
            set_collection_item(&db, &c1, "/books/nope.epub", true),
            Err(StorageError::Missing)
        ));

        set_collection_kavita_series(&db, &c1, "srv-a", 10, true).expect("add kavita a");
        set_collection_kavita_series(&db, &c1, "srv-a", 10, true).expect("idempotent kavita");
        set_collection_kavita_series(&db, &c2, "srv-a", 10, true).expect("add kavita c2");
        set_collection_kavita_series(&db, &c1, "srv-b", 10, true).expect("add kavita b");
        assert!(matches!(
            set_collection_kavita_series(&db, &c1, "srv-a", 999, true),
            Err(StorageError::Missing)
        ));

        let mut reverse = kavita_series_collection_ids(&db, "srv-a", 10).expect("reverse");
        reverse.sort();
        let mut expected_reverse = vec![c1.clone(), c2.clone()];
        expected_reverse.sort();
        assert_eq!(reverse, expected_reverse);

        db.delete_item("/books/gone.epub").expect("delete item");
        let members = manual_collection_members(&db, &c1).expect("members");
        assert_eq!(members.local_item_ids, vec!["/books/dune.epub".to_owned()]);
        assert_eq!(members.missing_local_count, 1);
        assert_eq!(
            members.kavita_series,
            vec![
                CollectionKavitaMember {
                    server_id: "srv-a".to_owned(),
                    server_name: "Home".to_owned(),
                    series_id: 10,
                    title: "Foundation".to_owned(),
                    format: "epub".to_owned(),
                },
                CollectionKavitaMember {
                    server_id: "srv-b".to_owned(),
                    server_name: "Cabin".to_owned(),
                    series_id: 10,
                    title: "Hyperion".to_owned(),
                    format: "epub".to_owned(),
                },
            ]
        );
        let listed = list_manual_collections(&db).expect("listed");
        let scifi = listed.iter().find(|row| row.id == c1).expect("scifi");
        assert_eq!(scifi.book_count, 3);

        save_library_paths(
            &db,
            "/shelf",
            vec![IdMove::Subtree {
                from: "/books".to_owned(),
                to: "/shelf".to_owned(),
            }],
        )
        .expect("move");
        let after_move = manual_collection_members(&db, &c1).expect("after move");
        assert_eq!(
            after_move.local_item_ids,
            vec!["/shelf/dune.epub".to_owned()]
        );
        assert_eq!(after_move.kavita_series.len(), 2);

        assert_eq!(
            prune_missing_local_collection_items(&db, &c1).expect("prune"),
            1
        );
        assert_eq!(
            manual_collection_members(&db, &c1)
                .expect("after prune")
                .missing_local_count,
            0
        );

        set_collection_kavita_series(&db, &c1, "srv-b", 10, false).expect("remove b");
        set_collection_kavita_series(&db, &c1, "srv-b", 10, false).expect("remove b again");
        assert_eq!(
            manual_collection_members(&db, &c1)
                .expect("after remove")
                .kavita_series
                .len(),
            1
        );
    }
}

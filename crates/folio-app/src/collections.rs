//! Pure collection projection, sorting, search filtering, and error copy.

use folio_storage::{ManualCollectionMembers, StorageError};

use crate::catalogue::Catalogue;

/// One visible book in a manual collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectionMember {
    /// Local Shelf catalogue item.
    Local {
        /// Book id.
        id: String,
        /// Display title.
        title: String,
        /// Filename label from pass 1.
        label: String,
        /// Whether pass 2 enrichment has populated `title`.
        enriched: bool,
        /// Short format badge such as `EPUB`.
        kind_label: &'static str,
    },
    /// Published Kavita series.
    Kavita {
        /// Owning Kavita server id.
        server_id: String,
        /// Owning server display name.
        server_name: String,
        /// Kavita series id.
        series_id: i64,
        /// Published series name.
        title: String,
        /// Short format badge such as `EPUB`.
        format_label: &'static str,
    },
}

impl CollectionMember {
    /// Display title of this member.
    pub fn title(&self) -> &str {
        match self {
            Self::Local { title, .. } | Self::Kavita { title, .. } => title.as_str(),
        }
    }

    fn sort_key(&self) -> (String, u8, &str, i64) {
        match self {
            Self::Local { id, title, .. } => (title.to_ascii_lowercase(), 0, id.as_str(), 0),
            Self::Kavita {
                server_id,
                series_id,
                title,
                ..
            } => (
                title.to_ascii_lowercase(),
                1,
                server_id.as_str(),
                *series_id,
            ),
        }
    }
}

/// Format label for a Kavita series format string.
pub fn kavita_format_label(format: &str) -> &'static str {
    match format {
        "epub" => "EPUB",
        "pdf" => "PDF",
        "archive" => "CBZ",
        "image" => "IMAGE",
        _ => "BOOK",
    }
}

/// Resolve stored collection members against `catalogue` and sort in ASCII case-folded title order.
///
/// Passes `stored.missing_local_count` through verbatim from SQL so the prune count always matches
/// `prune_missing_local_collection_items`.
pub fn merge_members(
    stored: ManualCollectionMembers,
    catalogue: &Catalogue,
) -> (Vec<CollectionMember>, usize) {
    let mut members = Vec::with_capacity(stored.local_item_ids.len() + stored.kavita_series.len());
    for id in stored.local_item_ids {
        if let Some(item) = catalogue.get(&id) {
            let kind_label = catalogue.kind_label(&id);
            members.push(CollectionMember::Local {
                id,
                title: item.title.clone(),
                label: item.label.clone(),
                enriched: item.enriched_fingerprint.is_some(),
                kind_label,
            });
        }
    }
    for row in stored.kavita_series {
        let format_label = kavita_format_label(&row.format);
        members.push(CollectionMember::Kavita {
            server_id: row.server_id,
            server_name: row.server_name,
            series_id: row.series_id,
            title: row.title,
            format_label,
        });
    }
    members.sort_by(|left, right| left.sort_key().cmp(&right.sort_key()));
    (members, stored.missing_local_count)
}

/// Indices into `members` matching `query` (empty returns all).
pub fn filter_members(members: &[CollectionMember], query: &str) -> Vec<usize> {
    let folded = query.to_ascii_lowercase();
    if folded.is_empty() {
        return (0..members.len()).collect();
    }
    members
        .iter()
        .enumerate()
        .filter(|(_, member)| match member {
            CollectionMember::Local {
                title,
                label,
                enriched,
                ..
            } => {
                let field = if *enriched { title } else { label };
                field.to_ascii_lowercase().contains(&folded)
            }
            CollectionMember::Kavita { title, .. } => title.to_ascii_lowercase().contains(&folded),
        })
        .map(|(index, _)| index)
        .collect()
}

/// Card subtitle for `member`, including server display name when multiple Kavita servers exist.
pub fn member_meta(member: &CollectionMember, kavita_server_count: usize) -> String {
    match member {
        CollectionMember::Local { kind_label, .. } => (*kind_label).to_owned(),
        CollectionMember::Kavita {
            server_name,
            format_label,
            ..
        } => {
            if kavita_server_count > 1 {
                format!("{server_name} · {format_label}")
            } else {
                format!("Kavita · {format_label}")
            }
        }
    }
}

/// User-facing sentence for a collection storage error.
pub fn collection_error_message(error: &StorageError) -> String {
    match error {
        StorageError::InvalidName | StorageError::EmptyId => {
            "Type a single-line name up to 120 characters.".to_owned()
        }
        StorageError::Taken => "A collection with that name already exists.".to_owned(),
        StorageError::Missing => "That collection or book is no longer available.".to_owned(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use folio_storage::{
        CatalogItem, CollectionKavitaMember, ManualCollectionMembers, StorageError,
    };

    use super::{
        collection_error_message, filter_members, member_meta, merge_members, CollectionMember,
    };
    use crate::catalogue::Catalogue;

    fn item(id: &str, label: &str, title: &str, enriched: bool, file_type: &str) -> CatalogItem {
        CatalogItem {
            id: id.to_owned(),
            source: id.to_owned(),
            label: label.to_owned(),
            file_type: file_type.to_owned(),
            size: Some(1),
            modified_ms: Some(1),
            series_guess: String::new(),
            series: None,
            title: title.to_owned(),
            page_count: None,
            image_child_count: None,
            fingerprint: format!("fp-{id}"),
            enriched_fingerprint: enriched.then(|| format!("fp-{id}")),
        }
    }

    #[test]
    fn merge_sorts_ascii_case_insensitively_and_preserves_sql_missing_count() {
        let catalogue = Catalogue::new(vec![item("/a.epub", "book.epub", "beta", true, "epub")]);
        let stored = ManualCollectionMembers {
            local_item_ids: vec!["/a.epub".to_owned(), "/stale.epub".to_owned()],
            kavita_series: vec![
                CollectionKavitaMember {
                    server_id: "srv-2".to_owned(),
                    server_name: "Cabin".to_owned(),
                    series_id: 5,
                    title: "Alpha".to_owned(),
                    format: "pdf".to_owned(),
                },
                CollectionKavitaMember {
                    server_id: "srv-1".to_owned(),
                    server_name: "Home".to_owned(),
                    series_id: 2,
                    title: "Beta".to_owned(),
                    format: "archive".to_owned(),
                },
            ],
            missing_local_count: 2,
        };

        let (members, missing) = merge_members(stored, &catalogue);
        assert_eq!(missing, 2);
        let titles: Vec<&str> = members.iter().map(CollectionMember::title).collect();
        assert_eq!(titles, vec!["Alpha", "beta", "Beta"]);
        assert!(matches!(members[1], CollectionMember::Local { .. }));
        assert!(matches!(members[2], CollectionMember::Kavita { .. }));
    }

    #[test]
    fn filter_respects_enriched_vs_label_for_local_and_title_for_kavita() {
        let catalogue = Catalogue::new(vec![
            item("/1.epub", "Dune.epub", "Dune.epub", false, "epub"),
            item("/2.cbz", "raw.cbz", "Arrakis", true, "cbz"),
        ]);
        let stored = ManualCollectionMembers {
            local_item_ids: vec!["/1.epub".to_owned(), "/2.cbz".to_owned()],
            kavita_series: vec![CollectionKavitaMember {
                server_id: "srv-1".to_owned(),
                server_name: "Home".to_owned(),
                series_id: 7,
                title: "Dune Messiah".to_owned(),
                format: "epub".to_owned(),
            }],
            missing_local_count: 0,
        };
        let (members, _) = merge_members(stored, &catalogue);

        assert_eq!(filter_members(&members, "").len(), 3);
        let dune: Vec<&str> = filter_members(&members, "dune")
            .into_iter()
            .map(|i| members[i].title())
            .collect();
        assert_eq!(dune, vec!["Dune Messiah", "Dune.epub"]);
        assert!(filter_members(&members, "raw.cbz").is_empty());
        assert_eq!(filter_members(&members, "ARRAKIS").len(), 1);
    }

    #[test]
    fn member_meta_and_error_messages_are_clear() {
        let local = CollectionMember::Local {
            id: "/a.epub".to_owned(),
            title: "A".to_owned(),
            label: "a.epub".to_owned(),
            enriched: false,
            kind_label: "EPUB",
        };
        let kavita = CollectionMember::Kavita {
            server_id: "srv-1".to_owned(),
            server_name: "Cabin".to_owned(),
            series_id: 1,
            title: "B".to_owned(),
            format_label: "CBZ",
        };
        assert_eq!(member_meta(&local, 1), "EPUB");
        assert_eq!(member_meta(&kavita, 1), "Kavita · CBZ");
        assert_eq!(member_meta(&kavita, 2), "Cabin · CBZ");
        assert_eq!(
            collection_error_message(&StorageError::InvalidName),
            "Type a single-line name up to 120 characters."
        );
        assert_eq!(
            collection_error_message(&StorageError::Taken),
            "A collection with that name already exists."
        );
    }
}

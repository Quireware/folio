//! The catalogue as the shelf reads it: storage rows indexed once by id and by title, so that
//! neither a render nor the cover worker searches or sorts the whole library.

use std::collections::HashMap;

use folio_storage::CatalogItem;

use crate::kavita::ListPage;
use crate::shell::{search_local, SearchRow};

/// Catalogue rows with the lookups the shelf needs, built once per snapshot.
#[derive(Debug, Default)]
pub struct Catalogue {
    items: Vec<CatalogItem>,
    by_id: HashMap<String, usize>,
    title_order: Vec<usize>,
    rows: Vec<SearchRow>,
}

impl Catalogue {
    /// Index `items`. The title order compares titles without regard to ASCII case and breaks
    /// ties by id.
    pub fn new(items: Vec<CatalogItem>) -> Self {
        let by_id = items
            .iter()
            .enumerate()
            .map(|(position, item)| {
                // clone: the map owns its keys apart from the rows
                (item.id.clone(), position)
            })
            .collect();
        let mut title_order = (0..items.len()).collect::<Vec<_>>();
        title_order.sort_by_cached_key(|&position| {
            items
                .get(position)
                .map(|item| (item.title.to_ascii_lowercase(), item.id.as_str()))
        });
        let rows = items
            .iter()
            .map(|item| SearchRow {
                // clone: search rows keep their own fields for `search_local`
                id: item.id.clone(),
                label: item.label.clone(),
                title: item.title.clone(),
                enriched: item.enriched_fingerprint.is_some(),
            })
            .collect();
        Self {
            items,
            by_id,
            title_order,
            rows,
        }
    }

    /// Number of books.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the catalogue holds no books.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The row for `id`.
    pub fn get(&self, id: &str) -> Option<&CatalogItem> {
        self.by_id
            .get(id)
            .and_then(|&position| self.items.get(position))
    }

    /// Display title for `id`, or the id itself for a book the catalogue does not hold.
    pub fn title<'a>(&'a self, id: &'a str) -> &'a str {
        self.get(id).map_or(id, |item| item.title.as_str())
    }

    /// Format label shown under a card, such as `EPUB` or `PDF`; `BOOK` when unknown.
    pub fn kind_label(&self, id: &str) -> &'static str {
        match self.get(id).map(|item| item.file_type.as_str()) {
            Some("epub") => "EPUB",
            Some("pdf") => "PDF",
            Some("mobi") => "MOBI",
            Some("cbr") => "CBR",
            Some("cbz") => "CBZ",
            Some("cb7") => "CB7",
            Some("cbt") => "CBT",
            Some("image-folder") => "FOLDER",
            _ => "BOOK",
        }
    }

    /// Id of the book at `rank` in title order.
    pub fn title_id(&self, rank: usize) -> Option<&str> {
        self.title_order
            .get(rank)
            .and_then(|&position| self.items.get(position))
            .map(|item| item.id.as_str())
    }

    /// Row positions of the books `query` shows: the title order when the query is empty,
    /// otherwise the rows that [`search_local`] matches, in storage order.
    pub fn listing(&self, query: &str) -> Vec<usize> {
        if query.is_empty() {
            // clone: the listing is stored apart from the catalogue
            return self.title_order.clone();
        }
        search_local(&self.rows, query)
            .into_iter()
            .filter_map(|id| self.by_id.get(id).copied())
            .collect()
    }

    /// Ids of the books at `positions`, in that order.
    pub fn ids<'a>(&'a self, positions: &'a [usize]) -> impl Iterator<Item = &'a str> + 'a {
        positions
            .iter()
            .filter_map(|&position| self.items.get(position))
            .map(|item| item.id.as_str())
    }

    /// Row positions in title order.
    pub fn title_order(&self) -> &[usize] {
        &self.title_order
    }

    /// Id of the book at row `position`.
    pub fn id(&self, position: usize) -> Option<&str> {
        self.items.get(position).map(|item| item.id.as_str())
    }

    /// Whether `other` holds the same ids at the same row positions and in the same title
    /// order, so that a listing taken from one names the same books, in the same order, in
    /// the other.
    pub fn same_layout(&self, other: &Catalogue) -> bool {
        self.title_order == other.title_order
            && self.items.len() == other.items.len()
            && self
                .items
                .iter()
                .zip(&other.items)
                .all(|(left, right)| left.id == right.id)
    }

    /// Ids of the books on `page` of `listing`, in listing order.
    pub fn page_ids(&self, listing: &[usize], page: ListPage) -> Vec<String> {
        listing
            .get(page.start..page.end)
            .map(|positions| self.ids(positions).map(str::to_owned).collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use folio_storage::CatalogItem;

    use super::Catalogue;
    use crate::shell::{search_local, SearchRow};

    fn item(id: &str, title: &str, file_type: &str, enriched: bool) -> CatalogItem {
        CatalogItem {
            id: id.to_owned(),
            source: id.to_owned(),
            label: format!("{id}.{file_type}"),
            file_type: file_type.to_owned(),
            size: None,
            modified_ms: None,
            series_guess: String::new(),
            series: None,
            title: title.to_owned(),
            page_count: None,
            image_child_count: None,
            fingerprint: String::new(),
            enriched_fingerprint: enriched.then(String::new),
        }
    }

    fn sample() -> Catalogue {
        Catalogue::new(vec![
            item("d", "Zebra", "pdf", false),
            item("b", "apple", "epub", false),
            item("c", "banana", "cbz", false),
            item("a", "Apple", "mobi", true),
        ])
    }

    #[test]
    fn title_order_ignores_case_and_breaks_ties_by_id() {
        let catalogue = sample();
        let order = catalogue.listing("");
        assert_eq!(
            catalogue.ids(&order).collect::<Vec<_>>(),
            ["a", "b", "c", "d"]
        );
        assert_eq!(catalogue.title_id(0), Some("a"));
        assert_eq!(catalogue.title_id(4), None);
        assert_eq!(catalogue.len(), 4);
        assert!(!catalogue.is_empty());
        assert!(Catalogue::default().is_empty());
    }

    #[test]
    fn lookups_answer_by_id_and_fall_back_for_a_missing_book() {
        let catalogue = sample();
        assert_eq!(
            catalogue.get("c").map(|row| row.title.as_str()),
            Some("banana")
        );
        assert_eq!(catalogue.title("d"), "Zebra");
        assert_eq!(catalogue.title("missing"), "missing");
        assert_eq!(catalogue.kind_label("a"), "MOBI");
        assert_eq!(catalogue.kind_label("d"), "PDF");
        assert_eq!(catalogue.kind_label("missing"), "BOOK");
    }

    #[test]
    fn listing_matches_search_local_over_the_same_rows() {
        let items = vec![
            item("x", "Dune", "epub", false),
            item("y", "Arrakis", "cbz", true),
            item("z", "Dune Messiah", "epub", true),
        ];
        let rows = items
            .iter()
            .map(|row| SearchRow {
                id: row.id.clone(),
                label: row.label.clone(),
                title: row.title.clone(),
                enriched: row.enriched_fingerprint.is_some(),
            })
            .collect::<Vec<_>>();
        let catalogue = Catalogue::new(items);
        for query in ["dune", "ARRAKIS", "y.cbz", "x.epub", "nothing"] {
            let listed = catalogue.listing(query);
            assert_eq!(
                catalogue.ids(&listed).collect::<Vec<_>>(),
                search_local(&rows, query),
                "{query}"
            );
        }
    }

    #[test]
    fn same_layout_follows_ids_by_position_and_the_title_order() {
        let base = || {
            vec![
                item("a", "Alpha", "epub", false),
                item("b", "Beta", "pdf", false),
            ]
        };
        let catalogue = Catalogue::new(base());
        assert!(catalogue.same_layout(&Catalogue::new(base())));

        let mut relabelled = base();
        relabelled[0].label = "renamed.epub".to_owned();
        assert!(catalogue.same_layout(&Catalogue::new(relabelled)));

        let mut retitled = base();
        retitled[0].title = "Zulu".to_owned();
        assert!(!catalogue.same_layout(&Catalogue::new(retitled)));

        let mut moved = base();
        moved[1].id = "c".to_owned();
        assert!(!catalogue.same_layout(&Catalogue::new(moved)));

        let mut grown = base();
        grown.push(item("c", "Gamma", "cbz", false));
        assert!(!catalogue.same_layout(&Catalogue::new(grown)));
    }

    #[test]
    fn page_ids_name_the_books_on_a_later_page() {
        let catalogue = sample();
        let order = catalogue.listing("");
        let first = crate::kavita::list_page(order.len(), 0, 3);
        let second = crate::kavita::list_page(order.len(), 1, 3);
        assert_eq!(catalogue.page_ids(&order, first), ["a", "b", "c"]);
        assert_eq!(catalogue.page_ids(&order, second), ["d"]);
        assert_eq!(catalogue.title_order(), order.as_slice());
        assert_eq!(catalogue.id(order[3]), Some("d"));
        assert_eq!(catalogue.id(99), None);
    }
}

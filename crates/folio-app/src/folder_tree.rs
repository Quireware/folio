//! The library folders as the Folders view browses them: a tree derived from the catalogue
//! rather than the file system, with a node for each library folder and for every directory
//! between it and a book.

use std::collections::HashMap;
use std::sync::Arc;

use crate::catalogue::Catalogue;
use crate::library_paths::{beneath, LibraryFolder};

/// Label of the first crumb when several library folders share the top level.
pub const TOP_LABEL: &str = "Folders";

/// One crumb on the way from the top to the folder on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crumb {
    /// Text on the crumb.
    pub label: String,
    /// Folder the crumb opens; empty for the top level.
    pub path: String,
}

/// A folder listed in the folder on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderRow<'a> {
    /// The folder's name, or its full path for a library folder listed at the top level.
    pub name: &'a str,
    /// The folder's path.
    pub path: &'a str,
    /// Books in the folder or beneath it, at any depth.
    pub count: usize,
}

#[derive(Debug, Default)]
struct Node {
    path: String,
    /// Last path component, or the whole path for a library folder.
    name: String,
    parent: Option<usize>,
    /// Subfolders, sorted by name without regard to ASCII case.
    children: Vec<usize>,
    /// Row positions of the books whose card folder this is, in title order.
    books: Vec<usize>,
    /// Books in this folder or beneath it.
    count: usize,
}

/// The folders that lead to books beneath the library folders.
///
/// A book's card sits in its parent folder, except that a book whose id is a library folder
/// (an image folder chosen as a library folder) sits in that folder. A directory can be a
/// book and a folder at once: an image-folder book with books beneath it is a card in its
/// parent and a folder of its own, and each book is counted once.
#[derive(Debug, Default)]
pub struct FolderTree {
    folders: Vec<LibraryFolder>,
    nodes: Vec<Node>,
    by_path: HashMap<String, usize>,
    /// Node of each library folder, in the configured order.
    roots: Vec<usize>,
}

impl FolderTree {
    /// Build the tree for the books of `catalogue` that lie beneath `folders`, in one pass in
    /// title order. Books beneath no folder are left out. Library folders never nest, since
    /// `check_library_path` refuses a folder inside another.
    pub fn new(catalogue: &Catalogue, folders: &[LibraryFolder]) -> Self {
        let mut tree = Self {
            folders: folders.to_vec(),
            ..Self::default()
        };
        for folder in folders {
            let root = tree.node(folder.as_str(), folder.as_str(), None);
            tree.roots.push(root);
        }
        for &position in catalogue.title_order() {
            let Some(id) = catalogue.id(position) else {
                continue;
            };
            let Some((root, folder, relative)) =
                folders.iter().zip(&tree.roots).find_map(|(folder, &root)| {
                    folder
                        .relative(id)
                        .map(|relative| (root, folder.as_str(), relative))
                })
            else {
                continue;
            };
            let home = match relative.rsplit_once('/') {
                Some((directories, _)) => tree.descend(root, folder, directories),
                None => root,
            };
            tree.place(home, position);
        }
        tree.sort_children();
        tree
    }

    /// The folder Folders opens at: the library folder when there is exactly one, otherwise
    /// the top level, written as an empty path.
    pub fn start(&self) -> String {
        match self.folders.as_slice() {
            [only] => only.as_str().to_owned(),
            _ => String::new(),
        }
    }

    /// `path` when it is still a folder of the tree, otherwise its nearest ancestor that is,
    /// or [`start`](Self::start) when none is.
    pub fn nearest(&self, path: &str) -> String {
        let mut at = path;
        while !at.is_empty() {
            if self.by_path.contains_key(at) {
                return at.to_owned();
            }
            at = at.rsplit_once('/').map_or("", |(parent, _)| parent);
        }
        self.start()
    }

    /// The crumbs from the top to `path`: `Folders` first when the library folders share a
    /// top level, then the library folder by its last path component, then each folder
    /// below it.
    pub fn crumbs(&self, path: &str) -> Vec<Crumb> {
        let mut crumbs = Vec::new();
        if self.folders.len() != 1 {
            crumbs.push(Crumb {
                label: TOP_LABEL.to_owned(),
                path: String::new(),
            });
        }
        let Some((folder, relative)) = self.folders.iter().find_map(|folder| {
            folder
                .relative(path)
                .map(|relative| (folder.as_str(), relative))
        }) else {
            return crumbs;
        };
        crumbs.push(Crumb {
            label: last_component(folder).to_owned(),
            path: folder.to_owned(),
        });
        let mut at = folder.to_owned();
        for name in relative.split('/').filter(|name| !name.is_empty()) {
            at.push('/');
            at.push_str(name);
            crumbs.push(Crumb {
                label: name.to_owned(),
                // clone: each crumb keeps the path as it stood at its own folder
                path: at.clone(),
            });
        }
        crumbs
    }

    /// The folders listed in `path`, with their book counts: at the top level (an empty
    /// `path`) the library folders in the configured order, otherwise the folder's
    /// subfolders sorted by name without regard to ASCII case.
    pub fn subfolders(&self, path: &str) -> Vec<FolderRow<'_>> {
        let indexes: &[usize] = if path.is_empty() {
            &self.roots
        } else {
            self.find(path)
                .map(|node| node.children.as_slice())
                .unwrap_or_default()
        };
        indexes
            .iter()
            .filter_map(|&index| self.nodes.get(index))
            .map(|node| FolderRow {
                name: &node.name,
                path: &node.path,
                count: node.count,
            })
            .collect()
    }

    /// Row positions of the books whose card folder is `path`, in title order; none for the
    /// top level or a path that is not a folder of the tree.
    pub fn books(&self, path: &str) -> &[usize] {
        self.find(path)
            .map(|node| node.books.as_slice())
            .unwrap_or_default()
    }

    /// Row positions the Folders grid shows at `path`. With no search they are the books
    /// whose card folder is `path`. With a search they are those of `search` (the Shelf's
    /// results for the same text) whose books lie in the folder or beneath it, in `search`'s
    /// order; at the top level, those beneath any library folder. Paths match by whole
    /// components, so `/a/Books2` is not beneath `/a/Books`.
    pub fn listing(
        &self,
        catalogue: &Catalogue,
        path: &str,
        search: Option<&[usize]>,
    ) -> Vec<usize> {
        let Some(search) = search else {
            return self.books(path).to_vec();
        };
        let at_top = path.is_empty();
        let known = self.by_path.contains_key(path);
        let library_folder = self.folders.iter().any(|folder| folder.as_str() == path);
        search
            .iter()
            .copied()
            .filter(|&position| {
                let Some(id) = catalogue.id(position) else {
                    return false;
                };
                if at_top {
                    return self.folders.iter().any(|folder| folder.covers(id));
                }
                match beneath(path, id) {
                    // The book is the folder itself; its card sits here only when the folder
                    // is a library folder, and otherwise in the parent.
                    Some("") => library_folder,
                    Some(_) => known,
                    None => false,
                }
            })
            .collect()
    }

    /// The tree for `catalogue` and `folders`: `previous` itself when it was built for the
    /// same folders and for `previous_catalogue`, which holds the same books at the same
    /// positions in the same title order as `catalogue`, and a new tree otherwise. Closing a
    /// book reloads the catalogue on the screen thread, so an unchanged library is not
    /// indexed again.
    pub fn rebuilt(
        previous: &Arc<Self>,
        previous_catalogue: &Catalogue,
        catalogue: &Catalogue,
        folders: &[LibraryFolder],
    ) -> Arc<Self> {
        if previous.folders.as_slice() == folders && previous_catalogue.same_layout(catalogue) {
            Arc::clone(previous)
        } else {
            Arc::new(Self::new(catalogue, folders))
        }
    }

    fn find(&self, path: &str) -> Option<&Node> {
        self.by_path
            .get(path)
            .and_then(|&index| self.nodes.get(index))
    }

    /// The node for `path`, added with `name` beneath `parent` when it does not exist yet.
    fn node(&mut self, path: &str, name: &str, parent: Option<usize>) -> usize {
        if let Some(&node) = self.by_path.get(path) {
            return node;
        }
        let node = self.nodes.len();
        self.by_path.insert(path.to_owned(), node);
        self.nodes.push(Node {
            path: path.to_owned(),
            name: name.to_owned(),
            parent,
            ..Node::default()
        });
        if let Some(parent) = parent.and_then(|parent| self.nodes.get_mut(parent)) {
            parent.children.push(node);
        }
        node
    }

    /// The node for `directories`, a `/`-separated path beneath the library folder `root`
    /// whose path is `folder`, adding every directory on the way that has no node yet.
    fn descend(&mut self, root: usize, folder: &str, directories: &str) -> usize {
        if let Some(&node) = self.by_path.get(&format!("{folder}/{directories}")) {
            return node;
        }
        let mut node = root;
        let mut path = folder.to_owned();
        for name in directories.split('/') {
            path.push('/');
            path.push_str(name);
            node = self.node(&path, name, Some(node));
        }
        node
    }

    /// Put the book at row `position` in `home`, and count it there and in every folder
    /// above.
    fn place(&mut self, home: usize, position: usize) {
        if let Some(node) = self.nodes.get_mut(home) {
            node.books.push(position);
        }
        let mut at = Some(home);
        while let Some(index) = at {
            at = self.nodes.get_mut(index).and_then(|node| {
                node.count = node.count.saturating_add(1);
                node.parent
            });
        }
    }

    fn sort_children(&mut self) {
        let keys = self
            .nodes
            .iter()
            .map(|node| {
                // clone: the keys outlive the borrow of the nodes whose children they sort
                (node.name.to_ascii_lowercase(), node.name.clone())
            })
            .collect::<Vec<_>>();
        for node in &mut self.nodes {
            node.children
                .sort_by(|&left, &right| keys.get(left).cmp(&keys.get(right)));
        }
    }
}

fn last_component(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use folio_storage::CatalogItem;

    use super::{Crumb, FolderTree};
    use crate::catalogue::Catalogue;
    use crate::library_paths::parse_folders;

    const ROOT: &str = "/lib/Books";
    const MARTIAL: &str = "/lib/Books/NON-FICTION/ENGLISH/SPORT & LEISURE/MARTIAL ARTS";

    fn item(id: &str, title: &str, file_type: &str) -> CatalogItem {
        CatalogItem {
            id: id.to_owned(),
            source: id.to_owned(),
            label: title.to_owned(),
            file_type: file_type.to_owned(),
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

    /// Nine books beneath `/lib/Books`, among them an image-folder book with a book beneath
    /// it, then a book in a sibling folder whose name extends the root's and a book in a
    /// folder that is no longer listed.
    fn books() -> Vec<CatalogItem> {
        vec![
            item(
                "/lib/Books/FICTION/ENGLISH/Fantasy/b-dragon.epub",
                "Dragon Song",
                "epub",
            ),
            item(
                "/lib/Books/FICTION/ENGLISH/Fantasy/a-elves.epub",
                "Elves",
                "epub",
            ),
            item(
                "/lib/Books/FICTION/ENGLISH/Fantasy/Tolkien/hobbit.epub",
                "The Hobbit",
                "epub",
            ),
            item(
                &format!("{MARTIAL}/Wrestling/grappling.pdf"),
                " (eBook) Wrestling",
                "pdf",
            ),
            item(&format!("{MARTIAL}/karate.pdf"), "Karate Basics", "pdf"),
            item("/lib/Books/Loose.epub", "Loose Leaves", "epub"),
            item("/lib/Books/apocrypha/judith.epub", "Judith", "epub"),
            item("/lib/Books/COMICS/Album", "Album", "image-folder"),
            item("/lib/Books/COMICS/Album/Extras/notes.pdf", "Notes", "pdf"),
            item("/lib/Books2/other.epub", "Other", "epub"),
            item("/old/Comics/gone.cbz", "Gone", "cbz"),
        ]
    }

    fn build(items: Vec<CatalogItem>, folders: &str) -> (Catalogue, FolderTree) {
        let catalogue = Catalogue::new(items);
        let tree = FolderTree::new(&catalogue, &parse_folders(folders));
        (catalogue, tree)
    }

    /// The tree for `books()` plus a second library folder, `/sd/Pictures`, that is itself
    /// an image-folder book and holds one more book beneath it.
    fn two_folders() -> (Catalogue, FolderTree) {
        let mut items = books();
        items.push(item("/sd/Pictures", "Holiday", "image-folder"));
        items.push(item("/sd/Pictures/Trips/rome.cbz", "Rome", "cbz"));
        build(items, "/lib/Books\n/sd/Pictures")
    }

    fn names(tree: &FolderTree, path: &str) -> Vec<(String, usize)> {
        tree.subfolders(path)
            .iter()
            .map(|row| (row.name.to_owned(), row.count))
            .collect()
    }

    fn book_ids<'a>(catalogue: &'a Catalogue, positions: &'a [usize]) -> Vec<&'a str> {
        catalogue.ids(positions).collect()
    }

    fn crumb(label: &str, path: &str) -> Crumb {
        Crumb {
            label: label.to_owned(),
            path: path.to_owned(),
        }
    }

    #[test]
    fn a_folder_exists_for_each_directory_on_the_way_to_a_book_and_nowhere_else() {
        let (_, tree) = build(books(), ROOT);
        let mut paths = tree.by_path.keys().map(String::as_str).collect::<Vec<_>>();
        paths.sort_unstable();
        assert_eq!(
            paths,
            [
                "/lib/Books",
                "/lib/Books/COMICS",
                "/lib/Books/COMICS/Album",
                "/lib/Books/COMICS/Album/Extras",
                "/lib/Books/FICTION",
                "/lib/Books/FICTION/ENGLISH",
                "/lib/Books/FICTION/ENGLISH/Fantasy",
                "/lib/Books/FICTION/ENGLISH/Fantasy/Tolkien",
                "/lib/Books/NON-FICTION",
                "/lib/Books/NON-FICTION/ENGLISH",
                "/lib/Books/NON-FICTION/ENGLISH/SPORT & LEISURE",
                "/lib/Books/NON-FICTION/ENGLISH/SPORT & LEISURE/MARTIAL ARTS",
                "/lib/Books/NON-FICTION/ENGLISH/SPORT & LEISURE/MARTIAL ARTS/Wrestling",
                "/lib/Books/apocrypha",
            ]
        );
        assert_eq!(tree.start(), ROOT);
    }

    #[test]
    fn subfolders_sort_without_regard_to_case_and_count_books_at_any_depth() {
        let (catalogue, tree) = build(books(), ROOT);
        assert_eq!(
            names(&tree, ROOT),
            [
                ("apocrypha".to_owned(), 1),
                ("COMICS".to_owned(), 2),
                ("FICTION".to_owned(), 3),
                ("NON-FICTION".to_owned(), 2),
            ]
        );
        assert_eq!(names(&tree, ""), [(ROOT.to_owned(), 9)]);
        assert_eq!(names(&tree, MARTIAL), [("Wrestling".to_owned(), 1)]);
        assert_eq!(
            book_ids(&catalogue, tree.books("/lib/Books/FICTION/ENGLISH/Fantasy")),
            [
                "/lib/Books/FICTION/ENGLISH/Fantasy/b-dragon.epub",
                "/lib/Books/FICTION/ENGLISH/Fantasy/a-elves.epub",
            ]
        );
        assert_eq!(
            book_ids(&catalogue, tree.books(ROOT)),
            ["/lib/Books/Loose.epub"]
        );
        assert!(tree.books("/lib/Books/FICTION").is_empty());
        assert!(tree.books("/lib/Books/missing").is_empty());
    }

    #[test]
    fn an_image_folder_book_with_books_beneath_it_is_both_a_card_and_a_folder() {
        let (catalogue, tree) = build(books(), ROOT);
        assert_eq!(
            book_ids(&catalogue, tree.books("/lib/Books/COMICS")),
            ["/lib/Books/COMICS/Album"]
        );
        assert_eq!(names(&tree, "/lib/Books/COMICS"), [("Album".to_owned(), 1)]);
        assert_eq!(
            names(&tree, "/lib/Books/COMICS/Album"),
            [("Extras".to_owned(), 1)]
        );
        assert_eq!(
            book_ids(&catalogue, tree.books("/lib/Books/COMICS/Album/Extras")),
            ["/lib/Books/COMICS/Album/Extras/notes.pdf"]
        );
        assert!(tree.books("/lib/Books/COMICS/Album").is_empty());
    }

    #[test]
    fn several_folders_share_a_top_level_and_a_book_that_is_a_folder_sits_in_it() {
        let (catalogue, tree) = two_folders();
        assert_eq!(tree.start(), "");
        assert_eq!(
            names(&tree, ""),
            [(ROOT.to_owned(), 9), ("/sd/Pictures".to_owned(), 2)]
        );
        assert_eq!(
            book_ids(&catalogue, tree.books("/sd/Pictures")),
            ["/sd/Pictures"]
        );
        assert_eq!(names(&tree, "/sd/Pictures"), [("Trips".to_owned(), 1)]);
        assert!(tree.books("").is_empty());
    }

    #[test]
    fn crumbs_lead_from_the_top_to_the_folder() {
        let (_, single) = build(books(), ROOT);
        assert_eq!(
            single.crumbs("/lib/Books/NON-FICTION/ENGLISH"),
            [
                crumb("Books", ROOT),
                crumb("NON-FICTION", "/lib/Books/NON-FICTION"),
                crumb("ENGLISH", "/lib/Books/NON-FICTION/ENGLISH"),
            ]
        );
        assert_eq!(single.crumbs(ROOT), [crumb("Books", ROOT)]);
        let (_, several) = two_folders();
        assert_eq!(several.crumbs(""), [crumb("Folders", "")]);
        assert_eq!(
            several.crumbs("/sd/Pictures/Trips"),
            [
                crumb("Folders", ""),
                crumb("Pictures", "/sd/Pictures"),
                crumb("Trips", "/sd/Pictures/Trips"),
            ]
        );
    }

    #[test]
    fn nearest_keeps_a_folder_that_still_holds_books_or_climbs_to_one_that_does() {
        let (_, tree) = build(books(), ROOT);
        let wrestling = format!("{MARTIAL}/Wrestling");
        assert_eq!(tree.nearest(&wrestling), wrestling);
        assert_eq!(tree.nearest(&format!("{MARTIAL}/Judo")), MARTIAL);
        assert_eq!(tree.nearest(""), ROOT);
        assert_eq!(tree.nearest("/lib/Books2"), ROOT);

        let rescanned_books = books()
            .into_iter()
            .filter(|row| !row.id.contains("Wrestling"))
            .collect();
        let (_, rescanned) = build(rescanned_books, ROOT);
        assert_eq!(rescanned.nearest(&wrestling), MARTIAL);

        let (_, several) = two_folders();
        assert_eq!(several.nearest("/sd/Pictures/Gone"), "/sd/Pictures");
        assert_eq!(several.nearest("/removed/folder"), "");
    }

    #[test]
    fn a_search_keeps_its_order_and_only_the_books_beneath_the_folder() {
        let (catalogue, tree) = build(books(), ROOT);
        let everything = catalogue.listing("").into_iter().rev().collect::<Vec<_>>();
        let fiction = tree.listing(&catalogue, "/lib/Books/FICTION", Some(&everything));
        assert_eq!(
            book_ids(&catalogue, &fiction),
            [
                "/lib/Books/FICTION/ENGLISH/Fantasy/Tolkien/hobbit.epub",
                "/lib/Books/FICTION/ENGLISH/Fantasy/a-elves.epub",
                "/lib/Books/FICTION/ENGLISH/Fantasy/b-dragon.epub",
            ]
        );
        let root = tree.listing(&catalogue, ROOT, Some(&everything));
        assert_eq!(root.len(), 9);
        assert!(book_ids(&catalogue, &root)
            .iter()
            .all(|id| id.starts_with("/lib/Books/")));
        let album = tree.listing(&catalogue, "/lib/Books/COMICS/Album", Some(&everything));
        assert_eq!(
            book_ids(&catalogue, &album),
            ["/lib/Books/COMICS/Album/Extras/notes.pdf"]
        );
        let karate = catalogue.listing("karate");
        assert_eq!(
            book_ids(
                &catalogue,
                &tree.listing(&catalogue, MARTIAL, Some(&karate))
            ),
            [format!("{MARTIAL}/karate.pdf")]
        );
        assert!(tree
            .listing(&catalogue, "/lib/Books/FICTION", Some(&karate))
            .is_empty());
        let fantasy = "/lib/Books/FICTION/ENGLISH/Fantasy";
        assert_eq!(tree.listing(&catalogue, fantasy, None), tree.books(fantasy));
    }

    #[test]
    fn the_top_level_offers_only_books_beneath_a_listed_folder() {
        // Settings has just removed `/sd/Pictures`, whose book stays in the catalogue until the
        // next scan retires it; `/sd/Comics` is listed although nothing is mounted there.
        let mut items = books();
        items.push(item("/sd/Pictures/Trips/rome.cbz", "Rome", "cbz"));
        items.push(item("/sd/Comics/Batman/001.cbz", "Batman 001", "cbz"));
        let (catalogue, tree) = build(items, "/lib/Books\n/sd/Comics");
        let everything = catalogue.listing("");
        let top = tree.listing(&catalogue, "", Some(&everything));
        let ids = book_ids(&catalogue, &top);
        assert_eq!(ids.len(), 10);
        assert!(ids.contains(&"/sd/Comics/Batman/001.cbz"));
        assert!(!ids.iter().any(|id| id.starts_with("/sd/Pictures")
            || id.starts_with("/lib/Books2")
            || id.starts_with("/old/")));
        assert_eq!(
            names(&tree, ""),
            [(ROOT.to_owned(), 9), ("/sd/Comics".to_owned(), 1)]
        );
    }

    #[test]
    fn an_unchanged_library_keeps_its_tree_and_any_change_builds_a_new_one() {
        let folders = parse_folders(ROOT);
        let catalogue = Catalogue::new(books());
        let previous = Arc::new(FolderTree::new(&catalogue, &folders));

        let same = FolderTree::rebuilt(&previous, &catalogue, &Catalogue::new(books()), &folders);
        assert!(Arc::ptr_eq(&same, &previous));

        let mut retitled = books();
        retitled[0].title = "Zebra".to_owned();
        let changed =
            FolderTree::rebuilt(&previous, &catalogue, &Catalogue::new(retitled), &folders);
        assert!(!Arc::ptr_eq(&changed, &previous));

        let mut grown = books();
        grown.push(item("/lib/Books/New.epub", "New", "epub"));
        let grown = FolderTree::rebuilt(&previous, &catalogue, &Catalogue::new(grown), &folders);
        assert!(!Arc::ptr_eq(&grown, &previous));
        assert_eq!(grown.books(ROOT).len(), 2);

        let more_folders = parse_folders("/lib/Books\n/sd/Comics");
        let refolded = FolderTree::rebuilt(
            &previous,
            &catalogue,
            &Catalogue::new(books()),
            &more_folders,
        );
        assert!(!Arc::ptr_eq(&refolded, &previous));
        assert_eq!(refolded.start(), "");
    }
}

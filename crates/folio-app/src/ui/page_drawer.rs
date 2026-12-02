//! Draws an open PDF's pages on a thread of its own, around the page on screen, so that a
//! turn can show a page drawn in advance instead of drawing it while the reader waits.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use super::Direction;

/// A page drawn as a data URL, or the message for a page that could not be drawn.
pub(super) type Drawn = Result<Arc<str>, String>;

/// The drawn pages beside the page on screen: at most the page before it, the page itself
/// and the page after it.
struct PageWindow {
    len: usize,
    centre: usize,
    direction: Direction,
    pages: BTreeMap<usize, Drawn>,
}

impl PageWindow {
    fn new(len: usize, centre: usize) -> Self {
        Self {
            len,
            centre,
            direction: Direction::Next,
            pages: BTreeMap::new(),
        }
    }

    /// Moves to page `centre`, reached by a turn in `direction`, and drops every page more
    /// than one away from it.
    fn move_to(&mut self, centre: usize, direction: Direction) {
        self.centre = centre;
        self.direction = direction;
        self.pages.retain(|index, _| index.abs_diff(centre) <= 1);
    }

    /// Whether `index` is a page of the book no more than one away from the centre.
    fn covers(&self, index: usize) -> bool {
        index < self.len && index.abs_diff(self.centre) <= 1
    }

    /// Stores `drawn` as page `index`, unless the window no longer covers that page.
    /// Returns whether it was stored.
    fn insert(&mut self, index: usize, drawn: Drawn) -> bool {
        if !self.covers(index) {
            return false;
        }
        self.pages.insert(index, drawn);
        true
    }

    fn get(&self, index: usize) -> Option<&Drawn> {
        self.pages.get(&index)
    }

    /// The next page to draw: the centre, then the page ahead in the reading direction,
    /// then the page behind it.
    fn next_missing(&self) -> Option<usize> {
        let after = self.centre.checked_add(1);
        let before = self.centre.checked_sub(1);
        let (ahead, behind) = match self.direction {
            Direction::Next => (after, before),
            Direction::Previous => (before, after),
        };
        [Some(self.centre), ahead, behind]
            .into_iter()
            .flatten()
            .find(|index| self.covers(*index) && !self.pages.contains_key(index))
    }
}

/// What the drawing thread shares with its handle.
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

struct State {
    window: PageWindow,
    stop: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // No code panics while holding the lock, and the window is whole between calls.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The drawing thread of one open PDF. Dropping the handle stops the thread without
/// waiting for it.
pub(super) struct PageDrawer {
    shared: Arc<Shared>,
}

impl PageDrawer {
    /// Starts a thread that draws the pages beside page `first` of a `len`-page book, whose
    /// page `first` is already drawn as `first_drawn`.
    ///
    /// `draw` draws one page. `deliver` receives a page the thread has drawn while it is the
    /// page on screen; the thread calls it without holding the drawer's lock, so it may wait
    /// for other locks, such as the model's.
    pub(super) fn start<D, F>(
        len: usize,
        first: usize,
        first_drawn: Drawn,
        draw: D,
        deliver: F,
    ) -> Self
    where
        D: FnMut(usize) -> Drawn + Send + 'static,
        F: FnMut(usize, Drawn) + Send + 'static,
    {
        let mut window = PageWindow::new(len, first);
        window.insert(first, first_drawn);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                window,
                stop: false,
            }),
            wake: Condvar::new(),
        });
        // clone: the thread holds its own handle to the state it shares with this one
        let worker = Arc::clone(&shared);
        thread::spawn(move || run(&worker, draw, deliver));
        Self { shared }
    }

    /// Moves to page `index`, reached by a turn in `direction`, and returns the page if it
    /// is already drawn. Otherwise the thread draws it next and delivers it.
    pub(super) fn show(&self, index: usize, direction: Direction) -> Option<Drawn> {
        let found = {
            let mut state = self.shared.lock();
            state.window.move_to(index, direction);
            state.window.get(index).cloned()
        };
        self.shared.wake.notify_one();
        found
    }
}

impl Drop for PageDrawer {
    fn drop(&mut self) {
        // Never joins the thread: the owner may hold the model's lock, which the thread may
        // be waiting for in order to deliver a page.
        self.shared.lock().stop = true;
        self.shared.wake.notify_one();
    }
}

/// The drawing thread: draws the window's missing pages one at a time, without holding the
/// lock while it draws or delivers, until the handle is dropped.
fn run<D, F>(shared: &Shared, mut draw: D, mut deliver: F)
where
    D: FnMut(usize) -> Drawn,
    F: FnMut(usize, Drawn),
{
    let mut state = shared.lock();
    loop {
        if state.stop {
            return;
        }
        let Some(index) = state.window.next_missing() else {
            state = shared
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        drop(state);
        let drawn = draw(index);
        state = shared.lock();
        if state.stop {
            return;
        }
        if index != state.window.centre {
            state.window.insert(index, drawn);
            continue;
        }
        // clone: the window keeps the page for a turn back to it, and the reader shows it now
        state.window.insert(index, drawn.clone());
        drop(state);
        deliver(index, drawn);
        state = shared.lock();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{Direction, Drawn, PageDrawer, PageWindow};

    const WAIT: Duration = Duration::from_secs(5);

    fn page(index: usize) -> Drawn {
        Ok(Arc::from(format!("p{index}")))
    }

    fn stored(window: &PageWindow) -> Vec<usize> {
        window.pages.keys().copied().collect()
    }

    #[test]
    fn window_keeps_only_the_pages_beside_the_one_on_screen() {
        let mut window = PageWindow::new(10, 5);
        assert!(window.insert(4, page(4)));
        assert!(window.insert(5, page(5)));
        assert!(window.insert(6, page(6)));
        assert!(!window.insert(3, page(3)));
        assert!(!window.insert(7, page(7)));
        assert_eq!(stored(&window), vec![4, 5, 6]);
        window.move_to(6, Direction::Next);
        assert_eq!(stored(&window), vec![5, 6]);
        assert!(window.insert(7, page(7)));
        assert_eq!(stored(&window), vec![5, 6, 7]);
        assert_eq!(window.get(7), Some(&page(7)));
    }

    #[test]
    fn draw_order_is_the_page_then_ahead_then_behind() {
        let mut forward = PageWindow::new(10, 5);
        assert_eq!(forward.next_missing(), Some(5));
        forward.insert(5, page(5));
        assert_eq!(forward.next_missing(), Some(6));
        forward.insert(6, page(6));
        assert_eq!(forward.next_missing(), Some(4));
        forward.insert(4, page(4));
        assert_eq!(forward.next_missing(), None);

        let mut backward = PageWindow::new(10, 5);
        backward.move_to(5, Direction::Previous);
        backward.insert(5, page(5));
        assert_eq!(backward.next_missing(), Some(4));
        backward.insert(4, page(4));
        assert_eq!(backward.next_missing(), Some(6));
    }

    #[test]
    fn draw_order_stays_inside_the_book() {
        let mut first = PageWindow::new(3, 0);
        first.insert(0, page(0));
        assert_eq!(first.next_missing(), Some(1));
        first.insert(1, page(1));
        assert_eq!(first.next_missing(), None);

        let mut last = PageWindow::new(3, 2);
        assert!(!last.insert(3, page(3)));
        last.insert(2, page(2));
        assert_eq!(last.next_missing(), Some(1));

        assert_eq!(PageWindow::new(0, 0).next_missing(), None);
    }

    #[test]
    fn a_page_that_failed_is_not_drawn_again() {
        let mut window = PageWindow::new(1, 0);
        window.insert(0, Err("bad page".to_owned()));
        assert_eq!(window.next_missing(), None);
        assert_eq!(window.get(0), Some(&Err("bad page".to_owned())));
    }

    /// A drawer over a `len`-page book with page `first` drawn, and the pages its thread
    /// draws and delivers, in order.
    fn watched(
        len: usize,
        first: usize,
    ) -> (
        PageDrawer,
        mpsc::Receiver<usize>,
        mpsc::Receiver<(usize, Drawn)>,
    ) {
        let (drew, drawn) = mpsc::channel();
        let (sent, delivered) = mpsc::channel();
        let drawer = PageDrawer::start(
            len,
            first,
            page(first),
            move |index| {
                // The test may have finished and dropped the receiver.
                let _ = drew.send(index);
                page(index)
            },
            move |index, drawn| {
                let _ = sent.send((index, drawn));
            },
        );
        (drawer, drawn, delivered)
    }

    #[test]
    fn drawer_stores_the_neighbours_without_delivering_them() {
        let (drawer, drawn, delivered) = watched(3, 1);
        assert_eq!(drawn.recv_timeout(WAIT), Ok(2));
        assert_eq!(drawn.recv_timeout(WAIT), Ok(0));
        // Page 2 was stored before the thread started on page 0.
        assert_eq!(drawer.show(2, Direction::Next), Some(page(2)));
        assert_eq!(
            drawn.recv_timeout(Duration::from_millis(300)),
            Err(RecvTimeoutError::Timeout)
        );
        assert_eq!(delivered.try_recv(), Err(TryRecvError::Empty));
    }

    #[test]
    fn drawer_delivers_a_page_drawn_while_on_screen() {
        let (drawer, drawn, delivered) = watched(5, 0);
        assert_eq!(drawn.recv_timeout(WAIT), Ok(1));
        assert_eq!(drawer.show(3, Direction::Next), None);
        assert_eq!(delivered.recv_timeout(WAIT), Ok((3, page(3))));
        assert_eq!(drawn.recv_timeout(WAIT), Ok(3));
        assert_eq!(drawn.recv_timeout(WAIT), Ok(4));
        assert_eq!(drawn.recv_timeout(WAIT), Ok(2));
        assert_eq!(
            delivered.recv_timeout(Duration::from_millis(300)),
            Err(RecvTimeoutError::Timeout)
        );
    }

    #[test]
    fn show_returns_a_page_that_could_not_be_drawn() {
        let drawer = PageDrawer::start(1, 0, Err("bad page".to_owned()), page, |_, _| {});
        assert_eq!(
            drawer.show(0, Direction::Next),
            Some(Err("bad page".to_owned()))
        );
    }

    #[test]
    fn dropping_the_drawer_does_not_wait_for_a_draw() {
        let (started, begun) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let (sent, delivered) = mpsc::channel::<(usize, Drawn)>();
        let drawer = PageDrawer::start(
            3,
            0,
            page(0),
            move |index| {
                let _ = started.send(index);
                let _ = gate.recv();
                page(index)
            },
            move |index, drawn| {
                let _ = sent.send((index, drawn));
            },
        );
        assert_eq!(begun.recv_timeout(WAIT), Ok(1));
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_secs(1));
            let _ = release.send(());
        });
        let dropped = Instant::now();
        drop(drawer);
        assert!(dropped.elapsed() < Duration::from_millis(500));
        // The thread drops its functions, and the senders in them, when it exits.
        assert_eq!(
            begun.recv_timeout(WAIT),
            Err(RecvTimeoutError::Disconnected)
        );
        assert_eq!(
            delivered.recv_timeout(WAIT),
            Err(RecvTimeoutError::Disconnected)
        );
        assert!(releaser.join().is_ok());
    }
}

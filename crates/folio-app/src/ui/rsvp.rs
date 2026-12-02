//! Speed reading: the open book's words shown one at a time at a fixed point.
//!
//! The state hangs off the open book, a thread started by each Play advances it, and the
//! view draws only the current word. Every handler and the view take one model guard at a
//! time and never read the model again while holding it: the ticker writes several times a
//! second, and a second read taken while one is held deadlocks once a writer is waiting.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dioxus::prelude::*;
use folio_reader::{
    hold_ms, remaining_ms, sentence_back, sentence_forward, step_wpm, tick_loop, Pace, Shown, Side,
    Word,
};

use crate::chrome::theme_attr;
use crate::paginate::{boox_window, paginate, ScreenPage};
use crate::rsvp::{
    chapter_words, context_parts, entry, exit_screen, next_text_chapter, word_font, word_parts,
    word_screen, WordParts,
};
use crate::session::{save_place, save_setting};

use super::reading::{paper_colors, ZONE};
use super::{database, place_at, AppModel, Direction, ModelSignal, OpenState, Place};

/// The note shown when the last chapter with words has been read.
const END_OF_TEXT: &str = "End of text.";
/// The note shown when a chapter holds more words than RSVP indexes.
const TOO_LONG: &str = "This chapter is too long to speed-read.";

/// Saves the place of book `book_id`. Production writes the shared database; tests record.
type SaveFn<'a> = dyn FnMut(&str, &Place) -> Result<(), String> + 'a;

/// RSVP over the open book's current chapter.
pub(super) struct Rsvp {
    /// The chapter's flashes.
    words: Vec<Word>,
    /// The word on screen.
    at: usize,
    /// The word the last render drew. Set through the read guard, so it marks nothing dirty.
    shown: AtomicUsize,
    playing: bool,
    /// `AppModel::rsvp_epoch` when the running ticker was started.
    epoch: u64,
    /// The screen up to which `pages_turned` already counts this chapter.
    credited: usize,
    /// `(word, screen)` when RSVP was entered on a screen that begins inside that word.
    entry: Option<(usize, usize)>,
}

/// Opens the player on the open book, from the reader menu.
pub(super) fn start_rsvp(mut model: ModelSignal) {
    begin(&mut model.write(), &mut store_place);
}

/// Pauses playback, if it is running. Called when the app is suspended or loses focus.
pub(super) fn pause_rsvp(mut model: ModelSignal) {
    if is_playing(&model.read()) {
        halt(&mut model.write());
    }
}

fn rsvp_tapped(mut model: ModelSignal, side: Side) {
    if is_playing(&model.read()) {
        halt(&mut model.write());
        return;
    }
    match side {
        Side::Left => seek(&mut model.write(), Direction::Previous),
        Side::Center => play_rsvp(model),
        Side::Right => seek(&mut model.write(), Direction::Next),
    }
}

fn play_rsvp(mut model: ModelSignal) {
    let started = play(&mut model.write());
    if let Some((epoch, first)) = started {
        spawn_ticker(model, epoch, first);
    }
}

fn spawn_ticker(model: ModelSignal, epoch: u64, first: Duration) {
    std::thread::spawn(move || {
        let mut writer = model;
        tick_loop(
            first,
            || advance(&mut writer.write(), epoch, &mut store_place),
            || shown(&model.read(), epoch),
            std::thread::sleep,
        );
    });
}

fn exit_rsvp(mut model: ModelSignal) {
    finish(&mut model.write());
}

fn change_wpm(mut model: ModelSignal, pace: Pace) {
    let next = step_wpm(model.read().rsvp_wpm, pace);
    let saved = match database() {
        Ok(db) => save_setting(db, "reader.rsvp_wpm", &next.to_string())
            .map_err(|error| error.to_string()),
        Err(_) => Ok(()),
    };
    let mut guard = model.write();
    match saved {
        Ok(()) => guard.rsvp_wpm = next,
        Err(message) => guard.rsvp_note = message,
    }
}

fn store_place(book_id: &str, place: &Place) -> Result<(), String> {
    let Ok(db) = database() else {
        return Ok(());
    };
    save_place(
        db,
        book_id,
        &place.locator,
        place.page,
        &place.chapter,
        place.complete,
    )
    .map_err(|error| error.to_string())
}

fn is_playing(guard: &AppModel) -> bool {
    guard
        .open
        .as_ref()
        .and_then(|open| open.rsvp.as_ref())
        .is_some_and(|rsvp| rsvp.playing)
}

fn word_hold(word: &Word, wpm: u32) -> Duration {
    Duration::from_millis(hold_ms(word.weight(), wpm))
}

fn chapter_pages(open: &OpenState, font_px: u32) -> Vec<ScreenPage> {
    paginate(open.book.blocks(open.index), boox_window(font_px))
}

fn add_turns(open: &mut OpenState, turns: usize) {
    let turns = i64::try_from(turns).unwrap_or(i64::MAX);
    open.pages_turned = open.pages_turned.saturating_add(turns);
}

/// Counts the screens after the last credited one up to `screen`, each once.
fn credit_to(open: &mut OpenState, screen: usize) {
    let Some(rsvp) = open.rsvp.as_mut() else {
        return;
    };
    let gained = screen.saturating_sub(rsvp.credited);
    rsvp.credited = rsvp.credited.max(screen);
    add_turns(open, gained);
}

/// Counts the screens up to the one holding the current word.
fn credit(open: &mut OpenState, pages: &[ScreenPage]) {
    let screen = open
        .rsvp
        .as_ref()
        .and_then(|rsvp| rsvp.words.get(rsvp.at))
        .map_or(0, |word| word_screen(pages, word));
    credit_to(open, screen);
}

fn stop(open: &mut OpenState) {
    if let Some(rsvp) = open.rsvp.as_mut() {
        rsvp.playing = false;
    }
}

/// Opens the player, paused, on the first chapter at or after the current one that has
/// words. A picture-only chapter on screen is left through a saved chapter change first.
fn begin(guard: &mut AppModel, save: &mut SaveFn<'_>) {
    let font_px = guard.font_px;
    let scroll = guard.reading_mode == "scroll";
    let Some(open) = guard.open.as_mut() else {
        return;
    };
    let from = open.index;
    let Some(target) = next_text_chapter(&open.book, from) else {
        return;
    };
    let Some(words) = chapter_words(open.book.blocks(target)) else {
        guard.rsvp_note = TOO_LONG.to_owned();
        return;
    };
    if target != from {
        let saved = place_at(&open.book, target)
            .map_err(|error| error.to_string())
            .and_then(|place| save(&open.book_id, &place));
        if let Err(message) = saved {
            guard.rsvp_note = message;
            return;
        }
        add_turns(open, target.saturating_sub(from));
        open.index = target;
        open.screen = 0;
    }
    let (at, entered, credited) = if target == from && !scroll {
        let pages = chapter_pages(open, font_px);
        let screen = open.screen.min(pages.len().saturating_sub(1));
        let (at, entered) = entry(&words, &pages, screen);
        (at, entered, screen)
    } else {
        (0, None, 0)
    };
    open.rsvp = Some(Rsvp {
        words,
        at,
        shown: AtomicUsize::new(usize::MAX),
        playing: false,
        epoch: 0,
        credited,
        entry: entered,
    });
    guard.menu = false;
    guard.rsvp_note.clear();
}

/// Starts playback under a new epoch. Returns the epoch and the current word's hold.
fn play(guard: &mut AppModel) -> Option<(u64, Duration)> {
    let epoch = guard.rsvp_epoch.saturating_add(1);
    let wpm = guard.rsvp_wpm;
    let rsvp = guard.open.as_mut()?.rsvp.as_mut()?;
    let first = word_hold(rsvp.words.get(rsvp.at)?, wpm);
    rsvp.playing = true;
    rsvp.epoch = epoch;
    guard.rsvp_epoch = epoch;
    guard.rsvp_note.clear();
    Some((epoch, first))
}

/// Pauses on the current word, stops any running ticker, and credits the screens read.
fn halt(guard: &mut AppModel) {
    let font_px = guard.font_px;
    guard.rsvp_epoch = guard.rsvp_epoch.saturating_add(1);
    let Some(open) = guard.open.as_mut() else {
        return;
    };
    if open.rsvp.is_none() {
        return;
    }
    stop(open);
    let pages = chapter_pages(open, font_px);
    credit(open, &pages);
}

/// Moves to the previous or next sentence start, within the chapter.
fn seek(guard: &mut AppModel, direction: Direction) {
    guard.rsvp_epoch = guard.rsvp_epoch.saturating_add(1);
    let Some(rsvp) = guard.open.as_mut().and_then(|open| open.rsvp.as_mut()) else {
        return;
    };
    rsvp.at = match direction {
        Direction::Previous => sentence_back(&rsvp.words, rsvp.at),
        Direction::Next => sentence_forward(&rsvp.words, rsvp.at),
    };
}

/// Leaves the player for the page holding the current word, crediting the screens read.
pub(super) fn finish(guard: &mut AppModel) {
    let font_px = guard.font_px;
    let scroll = guard.reading_mode == "scroll";
    guard.rsvp_epoch = guard.rsvp_epoch.saturating_add(1);
    guard.rsvp_note.clear();
    let Some(open) = guard.open.as_mut() else {
        return;
    };
    if open.rsvp.is_none() {
        return;
    }
    let pages = chapter_pages(open, font_px);
    credit(open, &pages);
    let Some(rsvp) = open.rsvp.take() else {
        return;
    };
    if !scroll {
        open.screen = exit_screen(&rsvp.words, &pages, rsvp.at, rsvp.entry);
    }
}

/// One tick of the ticker started under `epoch`: moves to the next word and returns its
/// hold, or crosses into the next chapter with words. Returns `None`, changing nothing,
/// when playback is no longer that ticker's.
///
/// A crossing saves the next chapter's place before it moves, all under the caller's write
/// guard, so a Pause, Exit or Close lands wholly before or wholly after it.
fn advance(guard: &mut AppModel, epoch: u64, save: &mut SaveFn<'_>) -> Option<Duration> {
    let wpm = guard.rsvp_wpm;
    let rsvp = guard.open.as_mut()?.rsvp.as_mut()?;
    if !rsvp.playing || rsvp.epoch != epoch {
        return None;
    }
    let next = rsvp.at.saturating_add(1);
    if let Some(word) = rsvp.words.get(next) {
        let hold = word_hold(word, wpm);
        rsvp.at = next;
        return Some(hold);
    }
    cross(guard, save)
}

fn cross(guard: &mut AppModel, save: &mut SaveFn<'_>) -> Option<Duration> {
    let font_px = guard.font_px;
    let wpm = guard.rsvp_wpm;
    let open = guard.open.as_mut()?;
    let from = open.index;
    let last_screen = chapter_pages(open, font_px).len().saturating_sub(1);
    let Some(next) = next_text_chapter(&open.book, from.saturating_add(1)) else {
        credit_to(open, last_screen);
        stop(open);
        guard.rsvp_note = END_OF_TEXT.to_owned();
        return None;
    };
    let ready = chapter_words(open.book.blocks(next))
        .ok_or_else(|| TOO_LONG.to_owned())
        .and_then(|words| {
            let place = place_at(&open.book, next).map_err(|error| error.to_string())?;
            save(&open.book_id, &place)?;
            Ok(words)
        });
    let words = match ready {
        Ok(words) => words,
        Err(message) => {
            stop(open);
            guard.rsvp_note = message;
            return None;
        }
    };
    let first = word_hold(words.first()?, wpm);
    credit_to(open, last_screen);
    add_turns(open, next.saturating_sub(from));
    open.index = next;
    open.screen = 0;
    let rsvp = open.rsvp.as_mut()?;
    rsvp.words = words;
    rsvp.at = 0;
    rsvp.credited = 0;
    rsvp.entry = None;
    rsvp.shown.store(usize::MAX, Ordering::Release);
    Some(first)
}

/// Whether the word the ticker under `epoch` moved to has been drawn.
fn shown(guard: &AppModel, epoch: u64) -> Shown {
    let Some(rsvp) = guard.open.as_ref().and_then(|open| open.rsvp.as_ref()) else {
        return Shown::Stale;
    };
    if !rsvp.playing || rsvp.epoch != epoch {
        return Shown::Stale;
    }
    if rsvp.shown.load(Ordering::Acquire) == rsvp.at {
        Shown::Yes
    } else {
        Shown::NotYet
    }
}

enum WordView {
    Split {
        before: String,
        pivot: String,
        after: String,
    },
    Whole(String),
}

#[derive(Default)]
struct ContextView {
    before: String,
    word: String,
    after: String,
}

struct RsvpView {
    at: usize,
    playing: bool,
    word: WordView,
    font: String,
    colors: String,
    theme: &'static str,
    wpm: u32,
    status: String,
    note: String,
    context: ContextView,
    percent: usize,
    show_progress: bool,
}

fn view_of(guard: &AppModel, open: &OpenState, rsvp: &Rsvp) -> RsvpView {
    let blocks = open.book.blocks(open.index);
    let parts = rsvp
        .words
        .get(rsvp.at)
        .map_or(WordParts::Whole(""), |word| word_parts(blocks, word));
    let font = word_font(guard.font_px, &parts);
    let word = match parts {
        WordParts::Split {
            before,
            pivot,
            after,
        } => WordView::Split {
            before: before.to_owned(),
            pivot: pivot.to_owned(),
            after: after.to_owned(),
        },
        WordParts::Whole(text) => WordView::Whole(text.to_owned()),
    };
    let (status, context) = if rsvp.playing {
        (String::new(), ContextView::default())
    } else {
        let minutes = remaining_ms(&rsvp.words, rsvp.at, guard.rsvp_wpm)
            .div_ceil(60_000)
            .max(1);
        let status = format!(
            "{} wpm · Chapter {} of {} · about {minutes} min left in chapter",
            guard.rsvp_wpm,
            open.index.saturating_add(1),
            open.book.len()
        );
        let parts = context_parts(blocks, &rsvp.words, rsvp.at);
        let before = if parts.cut_before {
            format!("… {}", parts.before)
        } else {
            parts.before.to_owned()
        };
        let after = if parts.cut_after {
            format!("{} …", parts.after)
        } else {
            parts.after.to_owned()
        };
        let context = ContextView {
            before,
            word: parts.word.to_owned(),
            after,
        };
        (status, context)
    };
    let percent = rsvp.at.saturating_add(1).saturating_mul(100) / rsvp.words.len().max(1);
    RsvpView {
        at: rsvp.at,
        playing: rsvp.playing,
        word,
        font,
        colors: paper_colors(&guard.paper),
        theme: theme_attr(&guard.paper),
        wpm: guard.rsvp_wpm,
        status,
        // clone: the note is drawn after the guard is dropped
        note: guard.rsvp_note.clone(),
        context,
        percent,
        show_progress: rsvp.playing && !guard.hide_progress,
    }
}

/// The player: the word at the centre, tap zones, and while paused the context and controls.
pub(super) fn rsvp_screen(model: ModelSignal) -> Element {
    let view = {
        let guard = model.read();
        guard.open.as_ref().and_then(|open| {
            let rsvp = open.rsvp.as_ref()?;
            rsvp.shown.store(rsvp.at, Ordering::Release);
            Some(view_of(&guard, open, rsvp))
        })
    };
    let Some(view) = view else {
        return rsx! {};
    };
    let word = word_element(&view.word);
    let (left, centre, right) = if view.playing {
        ("Pause", "Pause", "Pause")
    } else {
        ("Back one sentence", "Play", "Forward one sentence")
    };
    rsx! {
        div {
            class: "f-rsvp",
            "data-theme": "{view.theme}",
            "data-rsvp-word": "{view.at}",
            style: "{view.colors}",
            div {
                class: "f-rsvp__stage",
                div { class: "f-rsvp__guide" }
                div { class: "f-rsvp__word", style: "font-size:{view.font};", {word} }
                div { class: "f-rsvp__guide" }
            }
            div {
                style: "position:absolute;inset:0;display:flex;z-index:1;",
                button {
                    style: ZONE,
                    aria_label: "{left}",
                    onclick: move |_| rsvp_tapped(model, Side::Left),
                    " "
                }
                button {
                    style: ZONE,
                    aria_label: "{centre}",
                    onclick: move |_| rsvp_tapped(model, Side::Center),
                    " "
                }
                button {
                    style: ZONE,
                    aria_label: "{right}",
                    onclick: move |_| rsvp_tapped(model, Side::Right),
                    " "
                }
            }
            if view.playing {
                if view.show_progress {
                    div {
                        style: "position:absolute;left:0;right:0;bottom:0;height:4px;z-index:2;pointer-events:none;",
                        div { style: "height:100%;width:{view.percent}%;background:currentColor;" }
                    }
                }
            } else {
                div {
                    class: "f-menu f-menu--bottom",
                    "data-theme": "{view.theme}",
                    p { class: "f-menu__progress", "{view.status}" }
                    if !view.note.is_empty() {
                        p { class: "f-menu__note", "{view.note}" }
                    }
                    p {
                        class: "f-rsvp__context",
                        "{view.context.before} "
                        b { "{view.context.word}" }
                        " {view.context.after}"
                    }
                    div {
                        class: "f-menu__buttons",
                        div {
                            class: "f-stepper",
                            button { class: "f-btn", onclick: move |_| change_wpm(model, Pace::Slower), "Slower" }
                            span { class: "f-stepper__value", "{view.wpm} wpm" }
                            button { class: "f-btn", onclick: move |_| change_wpm(model, Pace::Faster), "Faster" }
                        }
                        button { class: "f-btn", onclick: move |_| exit_rsvp(model), "Exit" }
                    }
                }
            }
        }
    }
}

fn word_element(word: &WordView) -> Element {
    match word {
        WordView::Split {
            before,
            pivot,
            after,
        } => rsx! {
            span { class: "f-rsvp__before", "{before}" }
            span { class: "f-rsvp__pivot", "{pivot}" }
            span { class: "f-rsvp__after", "{after}" }
        },
        WordView::Whole(text) => rsx! {
            span { class: "f-rsvp__whole", "{text}" }
        },
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{advance, begin, finish, halt, play, seek, Rsvp, END_OF_TEXT, TOO_LONG};
    use crate::paginate::{boox_window, paginate};
    use crate::rsvp::{chapter_words, word_screen};
    use crate::session::{OpenedBook, PageBytes, TextBlock};
    use crate::ui::{AppModel, Direction, OpenState, Place};

    const BOOK: &str = "/lib/a.epub";
    const FONT: u32 = 60;

    fn para(text: &str) -> TextBlock {
        TextBlock::Paragraph {
            text: text.to_owned(),
        }
    }

    fn prose(count: usize, tag: &str) -> Vec<TextBlock> {
        let text = (0..count)
            .map(|n| format!("{tag}{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        vec![para(&text)]
    }

    fn reading(chapters: Vec<Vec<TextBlock>>, index: usize, screen: usize) -> AppModel {
        let mut model = AppModel::new();
        model.font_px = FONT;
        let pictures = chapters
            .iter()
            .map(|blocks| {
                blocks.is_empty().then(|| PageBytes {
                    name: "plate.png".to_owned(),
                    bytes: Vec::new(),
                })
            })
            .collect();
        model.open = Some(OpenState {
            book_id: BOOK.to_owned(),
            session_id: String::new(),
            index,
            screen,
            pages_turned: 0,
            book: OpenedBook::Text {
                title: "a".to_owned(),
                chapters,
                pictures,
            },
            picture: None,
            drawer: None,
            epoch: 0,
            rsvp: None,
        });
        model
    }

    fn open(model: &AppModel) -> &OpenState {
        model.open.as_ref().expect("open")
    }

    fn rsvp(model: &AppModel) -> &Rsvp {
        open(model).rsvp.as_ref().expect("rsvp")
    }

    fn rsvp_mut(model: &mut AppModel) -> &mut Rsvp {
        model
            .open
            .as_mut()
            .and_then(|open| open.rsvp.as_mut())
            .expect("rsvp")
    }

    fn never(_: &str, _: &Place) -> Result<(), String> {
        panic!("no save expected")
    }

    fn started(chapters: Vec<Vec<TextBlock>>) -> (AppModel, u64) {
        let mut model = reading(chapters, 0, 0);
        begin(&mut model, &mut never);
        let (epoch, _) = play(&mut model).expect("plays");
        (model, epoch)
    }

    fn to_last_word(model: &mut AppModel) {
        let rsvp = rsvp_mut(model);
        rsvp.at = rsvp.words.len() - 1;
    }

    #[test]
    fn advance_moves_one_word_and_returns_its_hold() {
        let mut model = reading(vec![prose(10, "w")], 0, 0);
        begin(&mut model, &mut never);
        let (epoch, first) = play(&mut model).expect("plays");
        assert_eq!(first, Duration::from_millis(200));
        let hold = advance(&mut model, epoch, &mut never);
        assert_eq!(hold, Some(Duration::from_millis(200)));
        assert_eq!(rsvp(&model).at, 1);
    }

    #[test]
    fn advance_from_a_stale_epoch_or_while_paused_changes_nothing() {
        let (mut model, epoch) = started(vec![prose(10, "w")]);
        assert_eq!(advance(&mut model, epoch + 1, &mut never), None);
        rsvp_mut(&mut model).playing = false;
        assert_eq!(advance(&mut model, epoch, &mut never), None);
        let (mut model, epoch) = started(vec![prose(10, "w")]);
        halt(&mut model);
        assert_eq!(advance(&mut model, epoch, &mut never), None);
        assert_eq!(rsvp(&model).at, 0);
    }

    #[test]
    fn a_ticker_from_a_closed_book_changes_nothing() {
        let (mut model, epoch) = started(vec![prose(10, "w")]);
        finish(&mut model);
        model.open = None;
        assert_eq!(advance(&mut model, epoch, &mut never), None);
    }

    #[test]
    fn a_crossing_saves_then_moves() {
        let (mut model, epoch) = started(vec![prose(3, "a"), Vec::new(), prose(3, "b")]);
        to_last_word(&mut model);
        let mut saved = Vec::new();
        let mut save = |_: &str, place: &Place| -> Result<(), String> {
            saved.push(place.locator.clone());
            Ok(())
        };
        let hold = advance(&mut model, epoch, &mut save);
        assert_eq!(hold, Some(Duration::from_millis(200)));
        assert_eq!(saved, ["chapter:2"]);
        assert_eq!((open(&model).index, open(&model).screen), (2, 0));
        assert_eq!(rsvp(&model).at, 0);
        assert_eq!(open(&model).pages_turned, 2);
    }

    #[test]
    fn a_pause_before_the_crossing_keeps_both_place_and_screen() {
        let (mut model, epoch) = started(vec![prose(3, "a"), prose(3, "b")]);
        to_last_word(&mut model);
        halt(&mut model);
        assert_eq!(advance(&mut model, epoch, &mut never), None);
        assert_eq!(open(&model).index, 0);
    }

    #[test]
    fn a_pause_after_the_crossing_keeps_the_new_chapter() {
        let (mut model, epoch) = started(vec![prose(3, "a"), prose(3, "b")]);
        to_last_word(&mut model);
        let mut saved = Vec::new();
        let mut save = |_: &str, place: &Place| -> Result<(), String> {
            saved.push(place.locator.clone());
            Ok(())
        };
        advance(&mut model, epoch, &mut save);
        halt(&mut model);
        assert_eq!(saved, ["chapter:1"]);
        assert_eq!(open(&model).index, 1);
        assert!(!rsvp(&model).playing);
    }

    #[test]
    fn a_failed_crossing_save_pauses_on_the_last_word_with_its_note() {
        let (mut model, epoch) = started(vec![prose(3, "a"), prose(3, "b")]);
        to_last_word(&mut model);
        let mut fail = |_: &str, _: &Place| -> Result<(), String> { Err("disk full".to_owned()) };
        assert_eq!(advance(&mut model, epoch, &mut fail), None);
        assert_eq!(open(&model).index, 0);
        assert_eq!(rsvp(&model).at, 2);
        assert!(!rsvp(&model).playing);
        assert_eq!(model.rsvp_note, "disk full");
    }

    #[test]
    fn the_end_of_text_pauses_with_its_note_and_leaves_completion_alone() {
        let (mut model, epoch) = started(vec![prose(3, "a"), Vec::new()]);
        to_last_word(&mut model);
        assert_eq!(advance(&mut model, epoch, &mut never), None);
        assert_eq!(model.rsvp_note, END_OF_TEXT);
        assert_eq!(open(&model).index, 0);
        assert!(!rsvp(&model).playing);
    }

    #[test]
    fn entering_on_a_word_tail_credits_from_the_entry_screen() {
        let text = format!("lead {} next more words", "z".repeat(600));
        let blocks = vec![para(&text)];
        let pages = paginate(&blocks, boox_window(FONT));
        let words = chapter_words(&blocks).expect("words");
        assert_eq!(pages.len(), 3);
        let next = words.len() - 3;
        assert_eq!(word_screen(&pages, &words[next]), 2);
        let mut model = reading(vec![blocks], 0, 2);
        begin(&mut model, &mut never);
        let at = rsvp(&model).at;
        assert!(word_screen(&pages, &words[at]) < 2);
        assert_eq!(rsvp(&model).entry, Some((at, 2)));
        rsvp_mut(&mut model).at = next;
        halt(&mut model);
        assert_eq!(open(&model).pages_turned, 0);
    }

    fn sentences() -> Vec<TextBlock> {
        let sentence = |tag: &str| {
            let words = (0..120).map(|n| format!("{tag}{n}")).collect::<Vec<_>>();
            format!("{}.", words.join(" "))
        };
        vec![para(&format!(
            "{} {} {}",
            sentence("a"),
            sentence("b"),
            sentence("c")
        ))]
    }

    #[test]
    fn a_forward_sentence_move_credits_the_screens_it_passes() {
        let blocks = sentences();
        let pages = paginate(&blocks, boox_window(FONT));
        let words = chapter_words(&blocks).expect("words");
        let second = word_screen(&pages, &words[120]);
        assert!(second > 0);
        let mut model = reading(vec![blocks], 0, 0);
        begin(&mut model, &mut never);
        seek(&mut model, Direction::Next);
        assert_eq!(rsvp(&model).at, 120);
        finish(&mut model);
        assert_eq!(
            open(&model).pages_turned,
            i64::try_from(second).expect("small")
        );
        assert_eq!(open(&model).screen, second);
    }

    #[test]
    fn going_back_and_replaying_does_not_credit_twice() {
        let blocks = sentences();
        let pages = paginate(&blocks, boox_window(FONT));
        let words = chapter_words(&blocks).expect("words");
        let second = i64::try_from(word_screen(&pages, &words[120])).expect("small");
        let mut model = reading(vec![blocks], 0, 0);
        begin(&mut model, &mut never);
        seek(&mut model, Direction::Next);
        halt(&mut model);
        seek(&mut model, Direction::Previous);
        halt(&mut model);
        seek(&mut model, Direction::Next);
        halt(&mut model);
        finish(&mut model);
        assert_eq!(open(&model).pages_turned, second);
    }

    #[test]
    fn a_crossing_credits_remaining_screens_and_one_turn_per_boundary() {
        let first = prose(400, "a");
        let last_screen = paginate(&first, boox_window(FONT)).len() - 1;
        assert!(last_screen > 1);
        let (mut model, epoch) = started(vec![first, Vec::new(), prose(3, "b")]);
        let mut save = |_: &str, _: &Place| -> Result<(), String> { Ok(()) };
        while open(&model).index == 0 {
            advance(&mut model, epoch, &mut save).expect("plays on");
        }
        let expected = i64::try_from(last_screen + 2).expect("small");
        assert_eq!(open(&model).pages_turned, expected);
    }

    #[test]
    fn start_on_a_picture_chapter_moves_to_the_next_text_chapter() {
        let mut model = reading(vec![Vec::new(), prose(3, "b")], 0, 0);
        let mut saved = Vec::new();
        let mut save = |_: &str, place: &Place| -> Result<(), String> {
            saved.push(place.locator.clone());
            Ok(())
        };
        begin(&mut model, &mut save);
        assert_eq!(saved, ["chapter:1"]);
        assert_eq!((open(&model).index, open(&model).pages_turned), (1, 1));
        assert_eq!(rsvp(&model).at, 0);
    }

    #[test]
    fn start_over_the_budget_sets_the_note_and_stays_on_the_page() {
        let huge = "a ".repeat(folio_reader::MAX_CHAPTER_WORDS + 1);
        let mut model = reading(vec![vec![para(&huge)]], 0, 0);
        model.menu = true;
        begin(&mut model, &mut never);
        assert!(open(&model).rsvp.is_none());
        assert_eq!(model.rsvp_note, TOO_LONG);
        assert!(model.menu);
    }

    #[test]
    fn exit_returns_to_the_screen_holding_the_word() {
        let blocks = prose(400, "a");
        let pages = paginate(&blocks, boox_window(FONT));
        let words = chapter_words(&blocks).expect("words");
        let mut model = reading(vec![blocks], 0, 0);
        begin(&mut model, &mut never);
        rsvp_mut(&mut model).at = 300;
        finish(&mut model);
        assert!(open(&model).rsvp.is_none());
        assert_eq!(open(&model).screen, word_screen(&pages, &words[300]));
    }

    #[test]
    fn start_in_scroll_mode_begins_the_chapter() {
        let mut model = reading(vec![prose(400, "a")], 0, 3);
        model.reading_mode = "scroll".to_owned();
        begin(&mut model, &mut never);
        assert_eq!(rsvp(&model).at, 0);
        finish(&mut model);
        assert_eq!(open(&model).screen, 3);
    }
}

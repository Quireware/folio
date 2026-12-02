//! Rapid serial visual presentation: a chapter's words, the letter each is centred on, how
//! long each stays on screen, and the clock that shows them one at a time.

use std::time::Duration;

use unicode_segmentation::UnicodeSegmentation;

/// Slowest speed, in words per minute.
pub const MIN_WPM: u32 = 100;
/// Fastest speed, in words per minute.
pub const MAX_WPM: u32 = 1000;
/// Speed used when none is saved.
pub const DEFAULT_WPM: u32 = 300;
/// Change made by one press of Slower or Faster.
pub const WPM_STEP: u32 = 25;
/// Most words one chapter may hold; past it `words` returns `None`.
pub const MAX_CHAPTER_WORDS: usize = 2_000_000;
/// Most grapheme clusters shown in one flash; a longer token is shown in pieces.
pub const MAX_FLASH: usize = 20;
/// How often the clock checks whether the word it moved to has been drawn.
pub const SHOWN_POLL: Duration = Duration::from_millis(5);

const PLAIN: u8 = 10;
const CLAUSE: u8 = 14;
const SENTENCE: u8 = 20;
const PARAGRAPH_END: u8 = 5;
const HEADING_END: u8 = 10;
const FREE_LETTERS: usize = 8;
const MAX_LENGTH_BONUS: usize = 10;
const MAX_WEIGHT: u8 = 40;
const CLOSERS: [char; 8] = ['"', '\'', '”', '’', '»', ')', ']', '}'];
const NARROW_FIFTHS: usize = 3;
const WIDE_FIFTHS: usize = 5;

/// Whether a block is a heading or body text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    /// A paragraph or list item.
    Paragraph,
    /// A heading.
    Heading,
}

/// One block of chapter text, borrowed from the reader's own blocks.
#[derive(Debug, Clone, Copy)]
pub struct RsvpBlock<'a> {
    /// Visible text.
    pub text: &'a str,
    /// Heading or body text.
    pub kind: BlockKind,
}

/// One flash: a word, or a piece of a word longer than `MAX_FLASH` clusters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Word {
    block: u32,
    start: u32,
    end: u32,
    weight: u8,
    sentence_start: bool,
}

impl Word {
    /// Index of the block that holds the word.
    pub fn block(&self) -> usize {
        widen(self.block)
    }

    /// Byte offset of the word in its block's text.
    pub fn start(&self) -> usize {
        widen(self.start)
    }

    /// Byte offset just past the word in its block's text.
    pub fn end(&self) -> usize {
        widen(self.end)
    }

    /// Hold time in tenths of the base interval, from 10 to 40.
    pub fn weight(&self) -> u8 {
        self.weight
    }

    /// Whether the word begins a sentence or a block.
    pub fn sentence_start(&self) -> bool {
        self.sentence_start
    }

    /// The word within `block_text`, the text of block `self.block()`; empty if the
    /// range does not fit that text.
    pub fn text<'a>(&self, block_text: &'a str) -> &'a str {
        block_text.get(self.start()..self.end()).unwrap_or("")
    }
}

/// Slower or faster by one step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// One step slower.
    Slower,
    /// One step faster.
    Faster,
}

/// What the clock learns when it asks whether the word it moved to has been drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// The word is on screen.
    Yes,
    /// The word has not been drawn yet.
    NotYet,
    /// Playback has been paused, left or replaced; the clock must stop.
    Stale,
}

/// Words of `text` with the byte offset of each, split as `str::split_whitespace` splits.
pub fn word_spans(text: &str) -> impl Iterator<Item = (usize, &str)> + '_ {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
        let (start, _) = chars.next()?;
        while chars.next_if(|(_, c)| !c.is_whitespace()).is_some() {}
        let end = chars.peek().map_or(text.len(), |(index, _)| *index);
        Some((start, &text[start..end]))
    })
}

/// The chapter's flashes in reading order, or `None` when it holds more than
/// `MAX_CHAPTER_WORDS` of them or a block is longer than `u32::MAX` bytes.
pub fn words(blocks: &[RsvpBlock<'_>]) -> Option<Vec<Word>> {
    words_within(blocks, MAX_CHAPTER_WORDS)
}

fn words_within(blocks: &[RsvpBlock<'_>], limit: usize) -> Option<Vec<Word>> {
    let mut out = Vec::new();
    let mut after_sentence = true;
    for (index, block) in blocks.iter().enumerate() {
        let block_index = u32::try_from(index).ok()?;
        u32::try_from(block.text.len()).ok()?;
        let mut spans = word_spans(block.text).peekable();
        let mut first = true;
        while let Some((start, token)) = spans.next() {
            let tier = punctuation(token);
            let end_bonus = match (spans.peek().is_none(), block.kind) {
                (false, _) => 0,
                (true, BlockKind::Paragraph) => PARAGRAPH_END,
                (true, BlockKind::Heading) => HEADING_END,
            };
            let pieces = pieces(token);
            let last = pieces.len().saturating_sub(1);
            for (number, (from, to)) in pieces.into_iter().enumerate() {
                if out.len() >= limit {
                    return None;
                }
                let piece = token.get(from..to).unwrap_or("");
                let base = if number == last {
                    tier.saturating_add(end_bonus)
                } else {
                    PLAIN
                };
                out.push(Word {
                    block: block_index,
                    start: u32::try_from(start.saturating_add(from)).ok()?,
                    end: u32::try_from(start.saturating_add(to)).ok()?,
                    weight: base.saturating_add(length_bonus(piece)).min(MAX_WEIGHT),
                    sentence_start: number == 0 && (first || after_sentence),
                });
            }
            after_sentence = tier == SENTENCE;
            first = false;
        }
    }
    Some(out)
}

/// Byte ranges of the flashes `token` is shown as: the whole token, or near-equal pieces
/// of at most `MAX_FLASH` grapheme clusters.
fn pieces(token: &str) -> Vec<(usize, usize)> {
    if token.len() <= MAX_FLASH {
        return vec![(0, token.len())];
    }
    let starts: Vec<usize> = token.grapheme_indices(true).map(|(at, _)| at).collect();
    let count = starts.len();
    if count <= MAX_FLASH {
        return vec![(0, token.len())];
    }
    let size = count.div_ceil(count.div_ceil(MAX_FLASH));
    let cuts: Vec<usize> = starts.into_iter().step_by(size).collect();
    cuts.iter()
        .enumerate()
        .map(|(number, from)| {
            let to = cuts
                .get(number.saturating_add(1))
                .copied()
                .unwrap_or(token.len());
            (*from, to)
        })
        .collect()
}

fn punctuation(token: &str) -> u8 {
    match token.trim_end_matches(CLOSERS).chars().last() {
        Some('.' | '!' | '?' | '…') => SENTENCE,
        Some(',' | ';' | ':' | '—' | '–') => CLAUSE,
        _ => PLAIN,
    }
}

fn length_bonus(text: &str) -> u8 {
    let letters = text.chars().filter(|c| c.is_alphanumeric()).count();
    let bonus = letters.saturating_sub(FREE_LETTERS).min(MAX_LENGTH_BONUS);
    u8::try_from(bonus).unwrap_or(PLAIN)
}

/// Byte range of the pivot within `token`: the grapheme cluster the eye fixes on, chosen by
/// Speeedy's rule. `None` means the token is drawn whole and centred, as a right-to-left
/// token is. A token with no letters or digits is its own pivot.
pub fn pivot(token: &str) -> Option<(usize, usize)> {
    if token.is_empty() || token.chars().any(right_to_left) {
        return None;
    }
    let lettered: Vec<(usize, &str)> = token
        .grapheme_indices(true)
        .filter(|(_, cluster)| cluster.chars().any(char::is_alphanumeric))
        .collect();
    let index = match lettered.len() {
        0 => return Some((0, token.len())),
        1 => 0,
        2..=5 => 1,
        6..=9 => 2,
        _ => 3,
    };
    lettered
        .get(index)
        .map(|(start, cluster)| (*start, start.saturating_add(cluster.len())))
}

fn right_to_left(c: char) -> bool {
    matches!(c, '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFF}')
}

/// Milliseconds a word of `weight` stays on screen at `wpm`, clamped to the speed range.
pub fn hold_ms(weight: u8, wpm: u32) -> u64 {
    let tenths = u64::from(clamp_wpm(wpm)).saturating_mul(10);
    60_000u64.saturating_mul(u64::from(weight)) / tenths
}

/// `wpm` within `MIN_WPM..=MAX_WPM`.
pub fn clamp_wpm(wpm: u32) -> u32 {
    wpm.clamp(MIN_WPM, MAX_WPM)
}

/// `wpm` moved one step in `pace`, within the speed range.
pub fn step_wpm(wpm: u32, pace: Pace) -> u32 {
    let next = match pace {
        Pace::Slower => wpm.saturating_sub(WPM_STEP),
        Pace::Faster => wpm.saturating_add(WPM_STEP),
    };
    clamp_wpm(next)
}

/// The start of the sentence holding word `at`, or of the previous sentence when `at`
/// already starts one. Never leaves the chapter.
pub fn sentence_back(words: &[Word], at: usize) -> usize {
    let starts = |index: &usize| words.get(*index).is_some_and(Word::sentence_start);
    let at = at.min(words.len().saturating_sub(1));
    let current = (0..=at).rev().find(starts).unwrap_or(0);
    if current < at {
        return current;
    }
    (0..current).rev().find(starts).unwrap_or(0)
}

/// The start of the next sentence after word `at`, or the last word when `at` is in the
/// last sentence. Never leaves the chapter.
pub fn sentence_forward(words: &[Word], at: usize) -> usize {
    let last = words.len().saturating_sub(1);
    (at.saturating_add(1)..words.len())
        .find(|index| words.get(*index).is_some_and(Word::sentence_start))
        .unwrap_or(last)
}

/// Milliseconds from word `at` to the end of the chapter at `wpm`, word `at` included.
pub fn remaining_ms(words: &[Word], at: usize, wpm: u32) -> u64 {
    words
        .iter()
        .skip(at)
        .map(|word| hold_ms(word.weight, wpm))
        .fold(0, u64::saturating_add)
}

/// Holds the word on screen for `first`, then repeatedly moves on with `step`, waits until
/// `shown` reports the new word drawn, and holds it for the time `step` returned.
///
/// Stops when `step` returns `None` or `shown` returns `Shown::Stale`. It moves at most one
/// word per drawn frame, so no word is skipped when drawing falls behind.
pub fn tick_loop(
    first: Duration,
    mut step: impl FnMut() -> Option<Duration>,
    mut shown: impl FnMut() -> Shown,
    mut sleep: impl FnMut(Duration),
) {
    let mut hold = first;
    loop {
        sleep(hold);
        let Some(next) = step() else {
            return;
        };
        loop {
            match shown() {
                Shown::Yes => break,
                Shown::NotYet => sleep(SHOWN_POLL),
                Shown::Stale => return,
            }
        }
        hold = next;
    }
}

/// Estimated width of `text` in fifths of an em: a grapheme cluster that starts with a
/// Hangul, CJK, kana or full-width character counts five, any other three. The estimate errs
/// wide, so a size computed from it never overflows.
pub fn em_fifths(text: &str) -> usize {
    text.graphemes(true)
        .map(|cluster| {
            let wide = cluster
                .chars()
                .next()
                .is_some_and(|c| matches!(c, '\u{1100}'..='\u{115F}') || c >= '\u{2E80}');
            if wide {
                WIDE_FIFTHS
            } else {
                NARROW_FIFTHS
            }
        })
        .fold(0, usize::saturating_add)
}

fn widen(value: u32) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::time::Duration;

    use super::{
        em_fifths, hold_ms, pivot, remaining_ms, sentence_back, sentence_forward, step_wpm,
        tick_loop, word_spans, words, words_within, BlockKind, Pace, RsvpBlock, Shown, Word,
        SHOWN_POLL,
    };

    fn para(text: &str) -> RsvpBlock<'_> {
        RsvpBlock {
            text,
            kind: BlockKind::Paragraph,
        }
    }

    fn heading(text: &str) -> RsvpBlock<'_> {
        RsvpBlock {
            text,
            kind: BlockKind::Heading,
        }
    }

    fn flashes(blocks: &[RsvpBlock<'_>]) -> Vec<Word> {
        words(blocks).expect("within the budget")
    }

    fn texts<'a>(blocks: &[RsvpBlock<'a>], list: &[Word]) -> Vec<&'a str> {
        list.iter()
            .map(|word| word.text(blocks[word.block()].text))
            .collect()
    }

    fn weight_of(text: &str) -> u8 {
        let block = format!("{text} tail");
        let blocks = [para(&block)];
        flashes(&blocks)[0].weight()
    }

    fn pivot_of(token: &str) -> Option<&str> {
        pivot(token).map(|(start, end)| &token[start..end])
    }

    #[test]
    fn word_spans_match_split_whitespace() {
        for text in [
            "",
            "   ",
            "one",
            "  lead and trail  ",
            "a\u{a0}b\u{3000}c\td\ne\r\nf",
            "naïve café — “quoted,” end.",
            "日本語の文章",
        ] {
            let spans: Vec<(usize, &str)> = word_spans(text).collect();
            let words: Vec<&str> = spans.iter().map(|(_, word)| *word).collect();
            assert_eq!(
                words,
                text.split_whitespace().collect::<Vec<_>>(),
                "{text:?}"
            );
            for (start, word) in spans {
                assert_eq!(&text[start..start + word.len()], word);
            }
        }
    }

    #[test]
    fn pivot_follows_speeedys_rule() {
        assert_eq!(pivot_of("a"), Some("a"));
        assert_eq!(pivot_of("word"), Some("o"));
        assert_eq!(pivot_of("reading"), Some("a"));
        assert_eq!(pivot_of("comprehension"), Some("p"));
        assert_eq!(pivot_of("“Hello,”"), Some("e"));
        assert_eq!(pivot_of("—"), Some("—"));
        assert_eq!(pivot_of("ce\u{301}"), Some("e\u{301}"));
        assert_eq!(pivot_of("क्षमा"), Some("मा"));
        assert_eq!(pivot("שלום"), None);
        assert_eq!(pivot(""), None);
    }

    #[test]
    fn weights_reflect_punctuation_length_and_block_end() {
        assert_eq!(weight_of("the"), 10);
        assert_eq!(weight_of("said,"), 14);
        assert_eq!(weight_of("end."), 20);
        assert_eq!(weight_of("end.”"), 20);
        assert_eq!(weight_of("extraordinarily"), 17);
        let blocks = [para("the end."), heading("Two")];
        let list = flashes(&blocks);
        assert_eq!(list[1].weight(), 25);
        assert_eq!(list[2].weight(), 20);
        let long = "Incomprehensibilities!";
        let blocks = [heading(long)];
        assert!(flashes(&blocks).iter().all(|word| word.weight() <= 40));
    }

    #[test]
    fn em_fifths_counts_wide_clusters_as_a_full_em() {
        assert_eq!(em_fifths(""), 0);
        assert_eq!(em_fifths("word"), 12);
        assert_eq!(em_fifths("ce\u{301}"), 6);
        assert_eq!(em_fifths("日本"), 10);
        assert_eq!(em_fifths("한글"), 10);
    }

    #[test]
    fn hold_ms_scales_with_speed() {
        assert_eq!(hold_ms(10, 300), 200);
        assert_eq!(hold_ms(10, 600), 100);
        assert_eq!(hold_ms(20, 300), 400);
        assert_eq!(hold_ms(10, 0), 600);
    }

    #[test]
    fn speed_is_clamped_and_stepped() {
        assert_eq!(super::clamp_wpm(50), 100);
        assert_eq!(super::clamp_wpm(5000), 1000);
        assert_eq!(step_wpm(300, Pace::Faster), 325);
        assert_eq!(step_wpm(1000, Pace::Faster), 1000);
        assert_eq!(step_wpm(100, Pace::Slower), 100);
    }

    #[test]
    fn words_keep_order_blocks_and_byte_ranges() {
        let blocks = [para("Hello there."), heading("Two")];
        let list = flashes(&blocks);
        assert_eq!(texts(&blocks, &list), ["Hello", "there.", "Two"]);
        assert_eq!(
            list.iter().map(Word::sentence_start).collect::<Vec<_>>(),
            [true, false, true]
        );
        assert_eq!(list[2].block(), 1);
        let blocks = [para("naïve café")];
        assert_eq!(texts(&blocks, &flashes(&blocks)), ["naïve", "café"]);
    }

    #[test]
    fn an_overlong_token_splits_into_near_equal_pieces() {
        let token = "abcdefghijklmnopqrst.";
        let blocks = [para(token)];
        let list = flashes(&blocks);
        assert_eq!(texts(&blocks, &list), ["abcdefghijk", "lmnopqrst."]);
        assert_eq!(list[0].weight(), 13);
        assert_eq!(list[1].weight(), 26);
        assert!(list[0].sentence_start());
        assert!(!list[1].sentence_start());
        let japanese = "日本語の文章".repeat(7) + "日本語";
        let blocks = [para(&japanese)];
        let list = flashes(&blocks);
        assert_eq!(list.len(), 3);
        assert!(texts(&blocks, &list)
            .iter()
            .all(|piece| piece.chars().count() == 15));
        assert_eq!(texts(&blocks, &list).concat(), japanese);
    }

    #[test]
    fn a_chapter_over_the_budget_returns_none() {
        let blocks = [para("a b c")];
        assert_eq!(words_within(&blocks, 3).map(|list| list.len()), Some(3));
        let blocks = [para("a b c d")];
        assert_eq!(words_within(&blocks, 3), None);
    }

    #[test]
    fn sentence_navigation_stays_in_the_chapter() {
        let blocks = [para("One two. Three four five. Six.")];
        let list = flashes(&blocks);
        assert_eq!(sentence_back(&list, 3), 2);
        assert_eq!(sentence_back(&list, 2), 0);
        assert_eq!(sentence_back(&list, 0), 0);
        assert_eq!(sentence_forward(&list, 0), 2);
        assert_eq!(sentence_forward(&list, 5), 5);
        assert_eq!(sentence_back(&[], 4), 0);
        assert_eq!(sentence_forward(&[], 4), 0);
    }

    #[test]
    fn remaining_time_sums_the_holds() {
        let blocks = [para("one two end.")];
        let list = flashes(&blocks);
        assert_eq!(remaining_ms(&list, 0, 300), 200 + 200 + 500);
        assert_eq!(remaining_ms(&list, 2, 300), 500);
        assert_eq!(remaining_ms(&list, 3, 300), 0);
    }

    #[derive(Debug, PartialEq)]
    enum Event {
        Sleep(Duration),
        Step,
    }

    #[test]
    fn tick_loop_holds_each_word_after_it_is_drawn() {
        let log = RefCell::new(Vec::new());
        let holds = RefCell::new(VecDeque::from([
            Duration::from_millis(300),
            Duration::from_millis(200),
        ]));
        let polls = RefCell::new(0u32);
        tick_loop(
            Duration::from_millis(100),
            || {
                log.borrow_mut().push(Event::Step);
                *polls.borrow_mut() = 0;
                holds.borrow_mut().pop_front()
            },
            || {
                let mut count = polls.borrow_mut();
                *count += 1;
                if *count > 2 {
                    Shown::Yes
                } else {
                    Shown::NotYet
                }
            },
            |duration| log.borrow_mut().push(Event::Sleep(duration)),
        );
        let ms = |value| Event::Sleep(Duration::from_millis(value));
        assert_eq!(
            log.into_inner(),
            vec![
                ms(100),
                Event::Step,
                Event::Sleep(SHOWN_POLL),
                Event::Sleep(SHOWN_POLL),
                ms(300),
                Event::Step,
                Event::Sleep(SHOWN_POLL),
                Event::Sleep(SHOWN_POLL),
                ms(200),
                Event::Step,
            ]
        );
    }

    #[test]
    fn tick_loop_stops_on_none_and_on_stale() {
        let steps = RefCell::new(0u32);
        tick_loop(
            Duration::ZERO,
            || {
                *steps.borrow_mut() += 1;
                Some(Duration::ZERO)
            },
            || Shown::Stale,
            |_| {},
        );
        assert_eq!(steps.into_inner(), 1);
    }
}

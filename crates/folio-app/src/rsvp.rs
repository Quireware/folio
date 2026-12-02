//! Glue between the reader's text blocks, its screens and the RSVP word list: where a screen's
//! words start, which screen holds a word, and how a word is drawn.

use folio_reader::{em_fifths, BlockKind, RsvpBlock, Word};

use crate::paginate::{screen_of, ScreenPage, SourceAnchor};
use crate::session::{OpenedBook, TextBlock};

/// Words of context kept on each side of the current word.
const CONTEXT_WORDS: usize = 40;
/// Largest word size, as a multiple of the reader font, and its bounds in CSS pixels.
const WORD_SCALE: u32 = 2;
const MIN_WORD_PX: u32 = 24;
const MAX_WORD_PX: u32 = 96;
/// `4600 / fifths` is the size, in tenths of `vw`, at which a run of `fifths` fills 46% of the
/// width on each side of the centre.
const SPAN_TENTHS_VW: usize = 4600;

/// A word split at its pivot, or a word drawn whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WordParts<'a> {
    /// Text before the pivot, the pivot, and the text after it.
    Split {
        /// Text before the pivot.
        before: &'a str,
        /// The cluster the eye fixes on.
        pivot: &'a str,
        /// Text after the pivot.
        after: &'a str,
    },
    /// A token drawn whole and centred.
    Whole(&'a str),
}

/// The current word in its paragraph, trimmed to `CONTEXT_WORDS` words on each side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Context<'a> {
    /// Text before the word.
    pub before: &'a str,
    /// The word.
    pub word: &'a str,
    /// Text after the word.
    pub after: &'a str,
    /// Whether text before `before` was left out.
    pub cut_before: bool,
    /// Whether text after `after` was left out.
    pub cut_after: bool,
}

/// The chapter's flashes, or `None` when it is over the word budget.
pub(crate) fn chapter_words(blocks: &[TextBlock]) -> Option<Vec<Word>> {
    let inputs: Vec<RsvpBlock<'_>> = blocks
        .iter()
        .map(|block| match block {
            TextBlock::Heading { text, .. } => RsvpBlock {
                text,
                kind: BlockKind::Heading,
            },
            TextBlock::Paragraph { text } => RsvpBlock {
                text,
                kind: BlockKind::Paragraph,
            },
        })
        .collect();
    folio_reader::words(&inputs)
}

/// Whether chapter `index` or any after it has words, so that Speed read has text to show.
pub(crate) fn text_ahead(book: &OpenedBook, index: usize) -> bool {
    next_text_chapter(book, index).is_some()
}

/// The first chapter at or after `index` that has words. A chapter has words exactly when it
/// has blocks, since the extractor never emits an empty block.
pub(crate) fn next_text_chapter(book: &OpenedBook, index: usize) -> Option<usize> {
    (index..book.len()).find(|chapter| !book.blocks(*chapter).is_empty())
}

/// The word holding `anchor`: the last word that starts at or before it.
pub(crate) fn word_at_anchor(words: &[Word], anchor: SourceAnchor) -> usize {
    words
        .partition_point(|word| (word.block(), word.start()) <= (anchor.block, anchor.byte))
        .saturating_sub(1)
}

/// The screen on which `word` starts.
pub(crate) fn word_screen(pages: &[ScreenPage], word: &Word) -> usize {
    screen_of(
        pages,
        SourceAnchor {
            block: word.block(),
            byte: word.start(),
        },
    )
}

/// Where RSVP starts on `screen`: the word holding the screen's first character, and that
/// screen again when the screen begins part-way through the word.
pub(crate) fn entry(
    words: &[Word],
    pages: &[ScreenPage],
    screen: usize,
) -> (usize, Option<(usize, usize)>) {
    let anchor = pages.get(screen).map(|page| page.start).unwrap_or_default();
    let at = word_at_anchor(words, anchor);
    let inside = words
        .get(at)
        .is_some_and(|word| (word.block(), word.start()) < (anchor.block, anchor.byte));
    (at, inside.then_some((at, screen)))
}

/// The screen to return to with word `at` current: the entry screen while still on the word
/// RSVP entered part-way through, otherwise the screen on which the word starts.
pub(crate) fn exit_screen(
    words: &[Word],
    pages: &[ScreenPage],
    at: usize,
    entry: Option<(usize, usize)>,
) -> usize {
    match entry {
        Some((word, screen)) if word == at => screen,
        _ => words.get(at).map_or(0, |word| word_screen(pages, word)),
    }
}

fn block_text(blocks: &[TextBlock], index: usize) -> &str {
    match blocks.get(index) {
        Some(TextBlock::Heading { text, .. } | TextBlock::Paragraph { text }) => text,
        None => "",
    }
}

/// `word` split at its pivot, or whole when it has none.
pub(crate) fn word_parts<'a>(blocks: &'a [TextBlock], word: &Word) -> WordParts<'a> {
    let text = word.text(block_text(blocks, word.block()));
    match folio_reader::pivot(text) {
        Some((start, end)) => WordParts::Split {
            before: text.get(..start).unwrap_or(""),
            pivot: text.get(start..end).unwrap_or(""),
            after: text.get(end..).unwrap_or(""),
        },
        None => WordParts::Whole(text),
    }
}

/// Word `at` in its block, with at most `CONTEXT_WORDS` words on each side.
pub(crate) fn context_parts<'a>(blocks: &'a [TextBlock], words: &[Word], at: usize) -> Context<'a> {
    let empty = Context {
        before: "",
        word: "",
        after: "",
        cut_before: false,
        cut_after: false,
    };
    let Some(current) = words.get(at) else {
        return empty;
    };
    let text = block_text(blocks, current.block());
    let same_block = |index: &usize| {
        words
            .get(*index)
            .is_some_and(|word| word.block() == current.block())
    };
    let first = (0..=at).rev().take_while(same_block).last().unwrap_or(at);
    let last = (at..words.len())
        .take_while(same_block)
        .last()
        .unwrap_or(at);
    let low = first.max(at.saturating_sub(CONTEXT_WORDS));
    let high = last.min(at.saturating_add(CONTEXT_WORDS));
    let from = words.get(low).map_or(0, Word::start);
    let to = words.get(high).map_or(text.len(), Word::end);
    Context {
        before: text.get(from..current.start()).unwrap_or("").trim_end(),
        word: current.text(text),
        after: text.get(current.end()..to).unwrap_or("").trim_start(),
        cut_before: low > first,
        cut_after: high < last,
    }
}

/// The CSS `font-size` for `parts`: twice the reader font within 24–96 px, capped in `vw` so
/// the longer side of the pivot fits half the screen, or the whole word fits all of it.
pub(crate) fn word_font(font_px: u32, parts: &WordParts<'_>) -> String {
    let px = font_px
        .saturating_mul(WORD_SCALE)
        .clamp(MIN_WORD_PX, MAX_WORD_PX);
    let span = match parts {
        WordParts::Split {
            before,
            pivot,
            after,
        } => em_fifths(before)
            .max(em_fifths(after))
            .saturating_mul(2)
            .saturating_add(em_fifths(pivot)),
        WordParts::Whole(text) => em_fifths(text),
    };
    let tenths = SPAN_TENTHS_VW / span.max(1);
    format!("min({px}px,{}.{}vw)", tenths / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        chapter_words, context_parts, entry, exit_screen, text_ahead, word_at_anchor, word_font,
        word_parts, word_screen, WordParts,
    };
    use crate::paginate::{paginate, PageWindow};
    use crate::session::{OpenedBook, PageBytes, TextBlock};

    fn paragraph(text: &str) -> TextBlock {
        TextBlock::Paragraph {
            text: text.to_owned(),
        }
    }

    fn window(font_px: u32) -> PageWindow {
        PageWindow {
            width_px: 160,
            height_px: 120,
            font_px,
        }
    }

    fn book(chapters: Vec<Vec<TextBlock>>) -> OpenedBook {
        let pictures = chapters
            .iter()
            .map(|blocks| {
                blocks.is_empty().then(|| PageBytes {
                    name: "plate.png".to_owned(),
                    bytes: Vec::new(),
                })
            })
            .collect();
        OpenedBook::Text {
            title: "t".to_owned(),
            chapters,
            pictures,
        }
    }

    fn sample() -> Vec<TextBlock> {
        vec![
            TextBlock::Heading {
                level: 1,
                text: "Chapter one".to_owned(),
            },
            paragraph(&"alpha beta gamma delta. ".repeat(12)),
            paragraph(&format!("lead {} tail", "y".repeat(70))),
            paragraph(&"alpha beta gamma delta. ".repeat(6)),
        ]
    }

    #[test]
    fn chapter_words_match_paginated_words() {
        let blocks = sample();
        let words = chapter_words(&blocks).expect("words");
        for font_px in [20, 32] {
            let pages = paginate(&blocks, window(font_px));
            for page in &pages {
                let word = &words[word_at_anchor(&words, page.start)];
                assert_eq!(word.block(), page.start.block);
                assert!(word.start() <= page.start.byte && page.start.byte < word.end());
            }
        }
    }

    #[test]
    fn entry_and_exit_round_trip_on_every_screen() {
        let blocks = sample();
        let words = chapter_words(&blocks).expect("words");
        for font_px in [20, 32] {
            let pages = paginate(&blocks, window(font_px));
            assert!(pages.len() > 4);
            for screen in 0..pages.len() {
                let (at, mid) = entry(&words, &pages, screen);
                assert_eq!(
                    exit_screen(&words, &pages, at, mid),
                    screen,
                    "screen {screen}"
                );
                if mid.is_none() {
                    assert_eq!(word_screen(&pages, &words[at]), screen);
                }
            }
        }
    }

    #[test]
    fn entering_mid_word_and_exiting_returns_to_the_entry_screen() {
        let blocks = vec![paragraph(&format!("lead {} tail", "z".repeat(70)))];
        let words = chapter_words(&blocks).expect("words");
        let pages = paginate(&blocks, window(20));
        let tail_screen = pages.len() - 2;
        let (at, mid) = entry(&words, &pages, tail_screen);
        assert_eq!(mid, Some((at, tail_screen)));
        assert!(word_screen(&pages, &words[at]) < tail_screen);
        assert_eq!(exit_screen(&words, &pages, at, mid), tail_screen);
        let next = at + 1;
        assert_eq!(
            exit_screen(&words, &pages, next, mid),
            word_screen(&pages, &words[next])
        );
    }

    #[test]
    fn a_single_chapter_mobi_fallback_tokenises() {
        let blocks = vec![paragraph("Line one\nline two\r\n\tline three")];
        let words = chapter_words(&blocks).expect("words");
        let texts: Vec<&str> = words
            .iter()
            .map(|word| word.text(super::block_text(&blocks, 0)))
            .collect();
        assert_eq!(texts, ["Line", "one", "line", "two", "line", "three"]);
    }

    #[test]
    fn word_parts_split_at_the_pivot() {
        let blocks = vec![paragraph("reading שלום")];
        let words = chapter_words(&blocks).expect("words");
        assert_eq!(
            word_parts(&blocks, &words[0]),
            WordParts::Split {
                before: "re",
                pivot: "a",
                after: "ding"
            }
        );
        assert_eq!(word_parts(&blocks, &words[1]), WordParts::Whole("שלום"));
    }

    #[test]
    fn context_is_trimmed_around_the_word() {
        let text = (0..100)
            .map(|n| format!("w{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        let blocks = vec![paragraph("before"), paragraph(&text), paragraph("after")];
        let words = chapter_words(&blocks).expect("words");
        let context = context_parts(&blocks, &words, 51);
        assert_eq!(context.word, "w50");
        assert!(context.before.starts_with("w10 "));
        assert!(context.after.ends_with(" w90"));
        assert!(context.cut_before && context.cut_after);
        let context = context_parts(&blocks, &words, 2);
        assert_eq!(context.before, "w0");
        assert!(!context.cut_before);
        assert_eq!(context_parts(&blocks, &words, 0).word, "before");
    }

    #[test]
    fn word_font_shrinks_for_long_words_and_counts_cjk_as_wide() {
        let short = WordParts::Split {
            before: "w",
            pivot: "o",
            after: "rd",
        };
        assert_eq!(word_font(20, &short), "min(40px,30.6vw)");
        let long = WordParts::Split {
            before: "com",
            pivot: "p",
            after: "rehension",
        };
        assert_eq!(word_font(20, &long), "min(40px,8.0vw)");
        assert_eq!(word_font(60, &short), "min(96px,30.6vw)");
        assert_eq!(word_font(1, &short), "min(24px,30.6vw)");
        assert_eq!(
            word_font(20, &WordParts::Whole("日本語の文")),
            "min(40px,18.4vw)"
        );
        assert_eq!(
            word_font(20, &WordParts::Whole("abcde")),
            "min(40px,30.6vw)"
        );
    }

    #[test]
    fn text_ahead_skips_pictures() {
        let text = || vec![paragraph("words")];
        let opened = book(vec![text(), Vec::new(), text(), Vec::new()]);
        assert!(text_ahead(&opened, 0));
        assert!(text_ahead(&opened, 1));
        assert!(!text_ahead(&opened, 3));
        assert_eq!(super::next_text_chapter(&opened, 1), Some(2));
        let pages = OpenedBook::Pages {
            title: "c".to_owned(),
            pages: Arc::new(Vec::new()),
        };
        assert!(!text_ahead(&pages, 0));
    }
}

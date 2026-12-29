//! (feature-70) Cuts a text too long for one chunk into pieces at its paragraphs.
//!
//! [`crate::parser::text_split::split_text`] looks for the coarsest cut that fits: paragraphs
//! (a line of nothing but blanks ends one), then the lines of a paragraph too long for a piece,
//! then a fixed width within a line too long for one. What it finds is packed into pieces from
//! the start of the text, and a piece so thin that search would leave it out joins its
//! neighbour. All a cut drops is the blanks around it.
//!
//! Lengths are characters (Unicode scalar values), and a blank is whatever
//! [`char::is_whitespace`] says, the ideographic space and `\r` included.
//!
//! The work is linear in the text: each position carries its character count along, so packing
//! never counts a range again. The memory follows the number of pieces: what the text is cut
//! into is packed as it is found, not collected first.

use std::ops::Range;

use super::code::MAX_CHUNKS_PER_FILE;
use crate::quality::{
    DEFAULT_QUALITY_THRESHOLD, QualityProfile, chunk_quality_score, passes_quality_filter,
};

/// The longest piece a text is cut into, in characters, unless the file needs wider ones to
/// stay within its bound on chunks ([`text_budget_for_at_most`]).
pub(crate) const TEXT_PIECE_MAX_CHARS: usize = 1500;

/// The byte ranges `text` is cut into, in order, for pieces of at most `budget` characters.
///
/// A text within the budget is one range over all of it, the blanks at both ends included, so
/// it is indexed exactly as it was before there was a splitter. The pieces of a longer text
/// start and end with a character that is not blank; if it is all blank, it has none.
///
/// A piece is longer than `budget` only where it took in a thin neighbour ([`absorb_thin`]).
pub(crate) fn split_text(text: &str, budget: usize) -> Vec<Range<usize>> {
    let budget = budget.max(1);
    if text.chars().nth(budget).is_none() {
        // Not `vec![0..text.len()]`: clippy::single_range_in_vec_init reads it as a mistake.
        return std::iter::once(0..text.len()).collect();
    }
    absorb_thin(text, greedy(Atoms::new(text, budget), budget))
}

/// A budget wide enough that splitting `weight_split` characters leaves a file with at most
/// `limit` chunks, or `None` where no budget can.
///
/// `chunks_before_split` counts every chunk the file has before anything is split, **the ones
/// about to be split included**. [`greedy`] closes a piece only when the next atom would overrun
/// the budget, so two neighbouring pieces and the blanks between them are longer than it, and a
/// chunk of `w` characters yields fewer than `2 * w / budget + 1` pieces. Summed over the file
/// that is fewer than `chunks_before_split + 2 * weight_split / budget`, which has to stay
/// within `limit`: hence the division by `limit - chunks_before_split`.
///
/// That is not the `limit - 1` of `budget_for_at_most` in [`crate::parser::code`] with the
/// chunks left alone taken off it. The two agree for a file that is one chunk before the split;
/// with several chunks to split, the other form lets the file past its bound. That one also
/// weighs non-blank characters, and does not round.
///
/// The answer is `base` doubled until it is wide enough. A text that grows by a line then keeps
/// its budget, and with it every piece before the line, until it has about doubled.
pub(crate) fn text_budget_for_at_most(
    weight_split: usize,
    base: usize,
    limit: usize,
    chunks_before_split: usize,
) -> Option<usize> {
    let room = limit
        .checked_sub(chunks_before_split)
        .filter(|&room| room > 0)?;
    let raw = base.max(weight_split.saturating_mul(2).div_ceil(room));
    let mut budget = base.max(1);
    while budget < raw {
        budget = budget.saturating_mul(2);
    }
    Some(budget)
}

/// About how many pieces a file whose chunks have these `sizes`, in characters, will be cut into
/// when the ones over `threshold` are split under the budget [`text_budget_for_at_most`] gives
/// them. A chunk that stays whole counts none.
///
/// Close to it, not equal: where the cuts fall depends on the text, which this does not read.
pub(crate) fn estimated_pieces(sizes: &[usize], threshold: usize) -> usize {
    let over = || sizes.iter().filter(|&&size| size > threshold);
    let weight = over().sum();
    let Some(budget) = text_budget_for_at_most(
        weight,
        TEXT_PIECE_MAX_CHARS,
        MAX_CHUNKS_PER_FILE,
        sizes.len(),
    ) else {
        return 0;
    };
    over()
        .filter(|&&size| size > budget)
        .map(|size| size.div_ceil(budget))
        .sum()
}

/// A place in the text, in bytes and in characters. The two advance together, so the length of
/// a range is a subtraction and nothing is ever counted again.
#[derive(Clone, Copy)]
struct Pos {
    byte: usize,
    ch: usize,
}

/// A stretch of the text that is not cut any further: a paragraph, a line, or a window of a line,
/// without the blanks at either end.
#[derive(Clone, Copy)]
struct Atom {
    start: Pos,
    end: Pos,
}

impl Atom {
    fn chars(self) -> usize {
        self.end.ch - self.start.ch
    }
}

/// Reads `text` from `from` up to and including the character `is_last` stops at, or to the end.
/// `is_last` is given each character and the place just past it.
///
/// Returns what was read without the blanks at either end, `None` if it was all blank, and the
/// place reading stopped.
fn read(text: &str, from: Pos, mut is_last: impl FnMut(char, Pos) -> bool) -> (Option<Atom>, Pos) {
    let mut at = from;
    let mut found: Option<Atom> = None;
    for c in text[from.byte..].chars() {
        let next = Pos {
            byte: at.byte + c.len_utf8(),
            ch: at.ch + 1,
        };
        if !c.is_whitespace() {
            found = Some(Atom {
                start: found.map_or(at, |atom| atom.start),
                end: next,
            });
        }
        at = next;
        if is_last(c, at) {
            break;
        }
    }
    (found, at)
}

/// [`read`] to the end of the line, its newline included.
fn read_line(text: &str, from: Pos) -> (Option<Atom>, Pos) {
    read(text, from, |c, _| c == '\n')
}

/// What [`Atoms`] is cutting at, and where that stops.
#[derive(Clone, Copy)]
enum Mode {
    /// At a paragraph, or the blank lines before one.
    Paragraph,
    /// At a line of a paragraph too long for one atom.
    Lines { para_end: Pos },
    /// Within a line too long for one atom. `line_end` leaves out the blanks after the line.
    Fixed { line_end: Pos, para_end: Pos },
}

/// The atoms of a text, in order, each at most `budget` characters.
struct Atoms<'a> {
    text: &'a str,
    budget: usize,
    at: Pos,
    mode: Mode,
}

impl<'a> Atoms<'a> {
    fn new(text: &'a str, budget: usize) -> Self {
        Self {
            text,
            budget,
            at: Pos { byte: 0, ch: 0 },
            mode: Mode::Paragraph,
        }
    }
}

impl Iterator for Atoms<'_> {
    type Item = Atom;

    // A loop rather than a recursion: a long run of blank windows must not grow the stack.
    fn next(&mut self) -> Option<Atom> {
        loop {
            match self.mode {
                Mode::Paragraph => {
                    if self.at.byte == self.text.len() {
                        return None;
                    }
                    let (first, mut para_end) = read_line(self.text, self.at);
                    let Some(mut para) = first else {
                        self.at = para_end;
                        continue;
                    };
                    while let (Some(line), next) = read_line(self.text, para_end) {
                        para.end = line.end;
                        para_end = next;
                    }
                    if para.chars() <= self.budget {
                        self.at = para_end;
                        return Some(para);
                    }
                    // Read it again from its first line, where `at` still is.
                    self.mode = Mode::Lines { para_end };
                }
                Mode::Lines { para_end } => {
                    if self.at.byte == para_end.byte {
                        self.mode = Mode::Paragraph;
                        continue;
                    }
                    let (line, next) = read_line(self.text, self.at);
                    // Windows stop before the blanks that end their line, so those are left.
                    let Some(line) = line else {
                        self.at = next;
                        continue;
                    };
                    if line.chars() <= self.budget {
                        self.at = next;
                        return Some(line);
                    }
                    self.at = line.start;
                    self.mode = Mode::Fixed {
                        line_end: line.end,
                        para_end,
                    };
                }
                Mode::Fixed { line_end, para_end } => {
                    if self.at.byte == line_end.byte {
                        self.mode = Mode::Lines { para_end };
                        continue;
                    }
                    let full = self.at.ch + self.budget;
                    let (window, next) =
                        read(&self.text[..line_end.byte], self.at, |_, at| at.ch >= full);
                    self.at = next;
                    if window.is_some() {
                        return window;
                    }
                }
            }
        }
    }
}

/// Packs atoms into pieces of at most `budget` characters, the blanks between them included.
/// A piece is closed only when the next atom does not fit, which is what
/// [`text_budget_for_at_most`] counts on.
fn greedy(atoms: Atoms<'_>, budget: usize) -> Vec<Range<usize>> {
    let mut pieces = Vec::new();
    let mut open: Option<Atom> = None;
    for atom in atoms {
        open = Some(match open {
            Some(piece) if atom.end.ch - piece.start.ch <= budget => Atom {
                start: piece.start,
                end: atom.end,
            },
            closed => {
                pieces.extend(closed.map(|piece| piece.start.byte..piece.end.byte));
                atom
            }
        });
    }
    pieces.extend(open.map(|piece| piece.start.byte..piece.end.byte));
    pieces
}

/// Whether search would leave a chunk of this text out by default.
fn is_thin(piece: &str) -> bool {
    let score = chunk_quality_score(None, piece, QualityProfile::Text);
    !passes_quality_filter(score, DEFAULT_QUALITY_THRESHOLD)
}

/// Joins each thin piece to the one before it, or to the one after it at the start of the text.
///
/// A word in a piece search leaves out is a word nobody finds, though it was found while it sat
/// in the middle of a larger chunk. Each piece is judged as [`greedy`] made it, once: two pieces
/// that are joined did not fit the budget together, so the result is longer than it, and at the
/// budgets a file is cut with nothing that long is thin. A thin piece with no neighbour stays as
/// it is, being all the text there is.
fn absorb_thin(text: &str, pieces: Vec<Range<usize>>) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::with_capacity(pieces.len());
    // The thin pieces at the start of the text, waiting for one to join.
    let mut held: Option<Range<usize>> = None;
    for piece in pieces {
        if !is_thin(&text[piece.clone()]) {
            let start = held.take().map_or(piece.start, |held| held.start);
            out.push(start..piece.end);
        } else if let Some(last) = out.last_mut() {
            last.end = piece.end;
        } else {
            held = Some(held.map_or(piece.start, |held| held.start)..piece.end);
        }
    }
    // Every piece was thin: they are one piece together.
    out.extend(held);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::peak_alloc_during;
    use proptest::prelude::*;
    use std::time::{Duration, Instant};

    /// The number of characters in each piece.
    fn sizes(text: &str, budget: usize) -> Vec<usize> {
        split_text(text, budget)
            .into_iter()
            .map(|r| text[r].chars().count())
            .collect()
    }

    /// The budget a caller of this module gets for `w` characters to split among `h` chunks.
    fn budget(w: usize, h: usize) -> usize {
        text_budget_for_at_most(w, TEXT_PIECE_MAX_CHARS, 512, h).unwrap()
    }

    /// A list of one range. Written out as a `vec!`, clippy reads it as a mistake.
    fn only(range: Range<usize>) -> Vec<Range<usize>> {
        std::iter::once(range).collect()
    }

    /// The score search compares with its threshold.
    fn score(piece: &str) -> f32 {
        chunk_quality_score(None, piece, QualityProfile::Text)
    }

    /// Whether search leaves the piece out by default.
    fn hidden(piece: &str) -> bool {
        !passes_quality_filter(score(piece), DEFAULT_QUALITY_THRESHOLD)
    }

    fn has_blank_edge(piece: &str) -> bool {
        piece.starts_with(char::is_whitespace) || piece.ends_with(char::is_whitespace)
    }

    #[test]
    fn a_text_within_the_budget_comes_back_whole() {
        for text in ["  a\n\n b  \n".to_string(), "字".repeat(1500)] {
            assert_eq!(split_text(&text, 1500), only(0..text.len()));
        }
    }

    #[test]
    fn paragraphs_are_packed_up_to_the_budget() {
        let p = "a".repeat(600);
        assert_eq!(sizes(&[p.as_str(); 3].join("\n\n"), 1500), [1202, 600]);
        // A line of one ideographic space is a paragraph boundary.
        let text = format!("{}\n\u{3000}\n{}", "あ".repeat(800), "い".repeat(800));
        assert_eq!(sizes(&text, 1500), [800, 800]);
    }

    #[test]
    fn a_paragraph_that_fits_keeps_its_lines_together() {
        // The first line of the second paragraph would fit beside the first paragraph: packed
        // line by line, or with the line of one ideographic space taken for text, this is
        // [1303, 400].
        let text = format!(
            "{}\n\u{3000}\n{}\n{}",
            "a".repeat(900),
            "b".repeat(400),
            "c".repeat(400)
        );
        assert_eq!(sizes(&text, 1500), [900, 801]);
    }

    #[test]
    fn a_long_paragraph_is_cut_at_lines_and_a_long_line_at_a_fixed_width() {
        let line = "b".repeat(1000);
        assert_eq!(
            sizes(&[line.as_str(); 3].join("\n"), 1500),
            [1000, 1000, 1000]
        );
        for unit in ["a", "字", "👍"] {
            assert_eq!(sizes(&unit.repeat(3600), 1500), [1500, 1500, 600], "{unit}");
        }
    }

    /// What a cut at a fixed width costs: a word it falls in is whole in no piece, so full-text
    /// search, which looks within one piece, misses that one occurrence. This records the price
    /// and does not ask for it: a better cut makes this fail on purpose. Then `docs/behavior.md`,
    /// which tells the reader about such words, changes with it, and a new ADR takes over from
    /// ADR-0033, which records the cost.
    #[test]
    fn a_word_that_a_fixed_width_cut_falls_in_is_whole_in_no_piece() {
        // 1495 + 9 + 1000 characters: the first window ends after "embed".
        let text = format!("{}embedding{}", "x".repeat(1495), "y".repeat(1000));
        assert_eq!(sizes(&text, 1500), [1500, 1004]);
        for range in split_text(&text, 1500) {
            assert!(!text[range.clone()].contains("embedding"), "{range:?}");
        }
    }

    #[test]
    fn no_piece_starts_or_ends_with_whitespace() {
        let mut text = String::new();
        for (indent, tail) in [
            ("  ", " "),
            ("\t", "\u{3000}"),
            ("\u{3000}", "\t "),
            (" \u{3000}", "  "),
        ] {
            text.push_str(&format!("{indent}{}{tail}\n\n", "p".repeat(900)));
        }
        // Characters 1500 and 1501 of this line are blank: the first window ends in one, the
        // second starts with the other.
        text.push_str(&format!("{}  {}", "x".repeat(1499), "y".repeat(1699)));
        assert_eq!(sizes(&text, 1500), [900, 900, 900, 900, 1499, 1499, 200]);
        for range in split_text(&text, 1500) {
            let piece = &text[range.clone()];
            assert!(!has_blank_edge(piece), "{range:?}: {piece:?}");
        }

        // A long line that ends in CRLF, with another line after it in the same paragraph.
        let text = format!("{}\r\n{}", "x".repeat(3200), "y".repeat(1400));
        assert_eq!(sizes(&text, 1500), [1500, 1500, 200, 1400]);
    }

    #[test]
    fn a_thin_piece_joins_its_neighbour() {
        let (a900, b1500) = ("あ".repeat(900), "い".repeat(1500));
        let blank = " ".repeat(2000);
        let cases: [(&str, String, &[usize], &[&str]); 4] = [
            (
                "the last piece",
                format!("{a900}\n\n{b1500}\n\n以上。"),
                &[900, 1505],
                &["以上。"],
            ),
            (
                "the first piece",
                format!("以上。\n\n{}", "あ".repeat(1500)),
                &[1505],
                &["以上。"],
            ),
            ("the rest of a line", "a".repeat(1520), &[1520], &[]),
            (
                "every piece",
                format!("以上。{blank}了解。{blank}済。"),
                &[4008],
                &["以上。", "了解。", "済。"],
            ),
        ];
        for (thin, text, expected, words) in cases {
            assert_eq!(sizes(&text, 1500), expected, "{thin} is thin");
            let pieces: Vec<&str> = split_text(&text, 1500)
                .into_iter()
                .map(|r| &text[r])
                .collect();
            assert!(!pieces.iter().any(|p| hidden(p)), "{thin} is thin");
            for word in words {
                assert!(
                    pieces.iter().any(|p| p.contains(word)),
                    "{thin} is thin: {word} is in no piece"
                );
            }
        }
    }

    #[test]
    fn a_lone_thin_piece_scores_like_the_whole_text() {
        let text = format!("以上。{}", " ".repeat(2000));
        assert_eq!(split_text(&text, 1500), only(0.."以上。".len()));
        assert_eq!(score("以上。"), score(&text));
    }

    #[test]
    fn the_budget_is_the_smallest_doubling_that_holds() {
        for (w, h, expected) in [
            (0, 1, 1500),
            (383_250, 1, 1500),
            (383_251, 1, 3000),
            (766_500, 1, 3000),
            (766_501, 1, 6000),
            (375_620, 13, 3000),
            (2_446_400, 120, 24_000),
            (52_428_800, 1, 384_000),
        ] {
            assert_eq!(budget(w, h), expected, "w={w} h={h}");
        }
        for w in [1, 999_983, 17_602_605] {
            for h in [1, 2, 120, 511] {
                let (b, raw) = (budget(w, h), (2 * w).div_ceil(512 - h).max(1500));
                assert!(
                    b % 1500 == 0 && (b / 1500).is_power_of_two(),
                    "w={w} h={h} b={b}"
                );
                assert!(
                    b >= raw && (b == 1500 || b / 2 < raw),
                    "w={w} h={h} b={b} raw={raw}"
                );
            }
        }
        // The base is the argument, not the constant.
        assert_eq!(text_budget_for_at_most(100, 3, 12, 2), Some(24));
        assert_eq!(text_budget_for_at_most(1, 1500, 512, 512), None);
        assert_eq!(text_budget_for_at_most(1, 1500, 512, 513), None);
    }

    #[test]
    fn the_widened_budget_keeps_a_body_within_the_bound() {
        // Lines of 40 and 1460 characters by turns: any two neighbours are 1501 characters
        // together with the newline between them, so no two share a piece at 1500.
        let text = (0..513)
            .map(|i| {
                if i % 2 == 0 {
                    "p".repeat(40)
                } else {
                    "q".repeat(1460)
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            split_text(&text, 1500).len(),
            513,
            "premise: 1500 breaks the bound"
        );
        assert_eq!(
            split_text(&text, budget(text.chars().count(), 1)).len(),
            171
        );
    }

    #[test]
    fn an_append_within_a_step_keeps_every_piece_but_the_last() {
        let before = "a".repeat(500_000);
        let after = "a".repeat(500_511);
        assert_eq!((budget(500_000, 1), budget(500_511, 1)), (3000, 3000));
        let (old, new) = (split_text(&before, 3000), split_text(&after, 3000));
        assert_eq!(old[..old.len() - 1], new[..old.len() - 1]);
    }

    /// Splits one paragraph of `lines` one-letter lines at the budget of a file that size.
    /// Returns the pieces, the most memory the splitter held and the time it took.
    ///
    /// No text of its size has more atoms, so none is worse for a splitter that collects them,
    /// or that counts the open piece again at each one.
    fn split_short_lines(lines: usize) -> (Vec<Range<usize>>, usize, Duration) {
        let text = "a\n".repeat(lines);
        let budget = budget(text.len(), 1);
        assert_eq!(
            Atoms::new(&text, budget).count(),
            lines,
            "premise: every line is an atom"
        );
        let start = Instant::now();
        let (pieces, peak) = peak_alloc_during(|| split_text(&text, budget));
        let took = start.elapsed();
        let letters: usize = pieces
            .iter()
            .map(|r| text[r.clone()].matches('a').count())
            .sum();
        assert_eq!(letters, lines, "a letter is in no piece");
        (pieces, peak, took)
    }

    #[test]
    fn short_lines_are_split_without_collecting_the_atoms() {
        let (pieces, peak, _) = split_short_lines(1 << 20); // 2 MiB, budget 12,000
        assert_eq!(pieces.len(), 175);
        assert!(peak <= 1 << 20, "{peak}");
    }

    #[test]
    #[ignore = "50 MiB of one-character lines; no model, minutes if the splitter recounts"]
    fn a_50_mib_text_of_short_lines_is_split_in_linear_time() {
        let (pieces, peak, took) = split_short_lines(26_214_400); // budget 384,000
        assert_eq!(pieces.len(), 137);
        assert!(peak <= 1 << 20, "{peak}");
        assert!(took < Duration::from_secs(120), "{took:?}");
        println!("split 50 MiB of short lines in {took:?}, peak {peak} bytes");
    }

    /// Texts put together from parts: words, a line search hides on its own, boilerplate with
    /// up to 90 full stops after it, runs of blanks, runs of one character, runs of short lines,
    /// and blank lines. A run repeats its unit up to `longest` times.
    fn text_of(parts: Range<usize>, longest: usize) -> impl Strategy<Value = String> {
        let run = move |units: &'static [&'static str]| {
            (proptest::sample::select(units), 1..=longest).prop_map(|(unit, n)| unit.repeat(n))
        };
        let part = prop_oneof![
            proptest::sample::select(&["a", "語句", "abc"][..]).prop_map(str::to_string),
            Just("以上。".to_string()),
            (0..=90usize).prop_map(|n| format!("TBD{}", "。".repeat(n))),
            run(&[" ", "\u{3000}", "\t", "\n", " \n"]),
            run(&["a", "字", "👍"]),
            (1..=40usize, 1..=longest.div_ceil(20)).prop_map(|(width, n)| format!(
                "{}\n",
                "x".repeat(width)
            )
            .repeat(n)),
            Just("\n\n".to_string()),
        ];
        proptest::collection::vec(part, parts).prop_map(|parts| parts.concat())
    }

    /// Paragraphs of one to four short lines, some indented, with every kind of blank line
    /// between them. The parts of [`text_of`] seldom come out as a paragraph of several lines
    /// that fits a small budget and sits across the end of a piece; these texts often hold one.
    fn short_paragraphs() -> impl Strategy<Value = String> {
        let line = (
            proptest::sample::select(&["", "", "  ", "\u{3000}"][..]),
            proptest::sample::select(&["a", "字", "👍"][..]),
            1..=12usize,
        )
            .prop_map(|(indent, unit, n)| format!("{indent}{}", unit.repeat(n)));
        let paragraph = proptest::collection::vec(line, 1..=4).prop_map(|lines| lines.join("\n"));
        let gap = proptest::sample::select(&["\n\n", "\n\u{3000}\n", " \n\t\n\n"][..]);
        proptest::collection::vec((paragraph, gap), 2..8)
            .prop_map(|parts| parts.into_iter().map(|(p, gap)| p + gap).collect())
    }

    fn without_blanks(text: &str) -> String {
        text.chars().filter(|c| !c.is_whitespace()).collect()
    }

    /// The paragraphs of `text` without the blanks at either end, found by splitting at newlines
    /// rather than through [`Atoms`].
    fn paragraphs(text: &str) -> Vec<Range<usize>> {
        let mut found: Vec<Range<usize>> = Vec::new();
        let mut within = false;
        let mut line_start = 0;
        for line in text.split('\n') {
            let start = line_start + line.len() - line.trim_start().len();
            let end = line_start + line.trim_end().len();
            line_start += line.len() + 1;
            if line.trim().is_empty() {
                within = false;
                continue;
            }
            match found.last_mut() {
                Some(paragraph) if within => paragraph.end = end,
                _ => found.push(start..end),
            }
            within = true;
        }
        found
    }

    proptest! {
        /// At budgets small enough that every way of cutting is reached: nothing but blanks is
        /// lost, the pieces are in order and apart, and there are few enough of them for
        /// [`text_budget_for_at_most`] to hold a bound. The steps in between are looked at too,
        /// because joining thin pieces hides what [`greedy`] did.
        #[test]
        fn prop_split_keeps_every_character_in_order(
            text in text_of(1..12, 60),
            budget in 1usize..=40,
        ) {
            let weight = text.chars().count();
            let pieces = split_text(&text, budget);
            prop_assert_eq!(&pieces, &split_text(&text, budget));
            let kept: String = pieces.iter().map(|r| without_blanks(&text[r.clone()])).collect();
            prop_assert_eq!(kept, without_blanks(&text));
            if weight <= budget {
                prop_assert_eq!(pieces, only(0..text.len()));
                return Ok(());
            }

            let mut previous_end = 0;
            for piece in &pieces {
                prop_assert!(previous_end <= piece.start && piece.start < piece.end);
                prop_assert!(!has_blank_edge(&text[piece.clone()]), "piece {piece:?}");
                previous_end = piece.end;
            }
            prop_assert!(pieces.len().saturating_sub(1) * budget < 2 * weight);

            for atom in Atoms::new(&text, budget) {
                prop_assert!(atom.start.byte < atom.end.byte, "an empty atom");
                for at in [atom.start, atom.end] {
                    prop_assert_eq!(at.ch, text[..at.byte].chars().count());
                }
            }

            let packed = greedy(Atoms::new(&text, budget), budget);
            for piece in &packed {
                prop_assert!(!has_blank_edge(&text[piece.clone()]), "packed {piece:?}");
                prop_assert!(text[piece.clone()].chars().count() <= budget);
            }
            for pair in packed.windows(2) {
                // The span of the two, blanks between them included: that is what did not fit.
                let span = text[pair[0].start..pair[1].end].chars().count();
                prop_assert!(span > budget, "{pair:?} fit in one piece");
            }

            let mut rest = packed.as_slice();
            for piece in &pieces {
                let covered = rest.iter().take_while(|p| p.end <= piece.end).count();
                let (run, after) = rest.split_at(covered);
                prop_assert_eq!(run.first().map(|p| p.start), Some(piece.start));
                prop_assert_eq!(run.last().map(|p| p.end), Some(piece.end));
                let shown = run.iter().filter(|p| !hidden(&text[(*p).clone()])).count();
                prop_assert!(shown <= 1, "{shown} pieces search shows were joined");
                rest = after;
            }
            prop_assert!(rest.is_empty(), "{rest:?} is in no piece");
        }

        /// A paragraph within the budget is never cut, whatever comes before it. None of what the
        /// property above asks for says so: packing a text line by line has all of it.
        #[test]
        fn prop_a_paragraph_that_fits_is_in_one_piece(
            text in short_paragraphs(),
            budget in 10usize..=60,
        ) {
            let packed = greedy(Atoms::new(&text, budget), budget);
            for paragraph in paragraphs(&text) {
                if text[paragraph.clone()].chars().count() <= budget {
                    prop_assert!(
                        packed.iter().any(|p| p.start <= paragraph.start && paragraph.end <= p.end),
                        "{paragraph:?} is cut by {packed:?}"
                    );
                }
            }
        }

        /// At the budgets a file is really cut with, no piece is one search leaves out -- unless
        /// it is all the text has, and then it scores what the whole text scores.
        #[test]
        fn prop_split_hides_no_piece_from_search(
            text in text_of(1..12, 2500),
            budget in proptest::sample::select(&[1500usize, 3000][..]),
        ) {
            prop_assume!(text.chars().count() > 1500);
            prop_assume!(!text.trim().is_empty());
            let pieces = split_text(&text, budget);
            if let [piece] = pieces.as_slice() {
                prop_assert_eq!(score(&text[piece.clone()]), score(&text));
            } else {
                prop_assert!(!pieces.is_empty());
                for piece in pieces {
                    prop_assert!(!hidden(&text[piece.clone()]), "piece {piece:?}");
                }
            }
        }
    }
}

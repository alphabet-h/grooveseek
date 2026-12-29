//! Plain-text (`.txt`) parser:
//! - No frontmatter concept — title is derived from the filename.
//! - A (CRLF-normalized, BOM-stripped) body of at most
//!   [`crate::parser::text_split::TEXT_PIECE_MAX_CHARS`] characters is one chunk, as it is.
//!   A longer one is split at its paragraphs ([`crate::parser::text_split`]), into at most
//!   [`crate::parser::code::MAX_CHUNKS_PER_FILE`] chunks.
//!
//! `exclude_headings` is accepted for trait conformance but ignored (`.txt`
//! has no heading concept).

use super::code::MAX_CHUNKS_PER_FILE;
use super::text_split::{TEXT_PIECE_MAX_CHARS, split_text, text_budget_for_at_most};
use super::{Chunk, Frontmatter, ParsedDocument, Parser};

pub struct TxtParser;

impl Parser for TxtParser {
    fn extension(&self) -> &'static str {
        "txt"
    }

    fn parse(&self, raw: &str, path_hint: &str, _exclude_headings: &[&str]) -> ParsedDocument {
        let body = normalize_text(raw);
        let title = derive_title(path_hint);

        let frontmatter = Frontmatter {
            title,
            ..Frontmatter::default()
        };

        let context = super::build_context(&[frontmatter.title.as_deref().unwrap_or("")]);
        let chunks = chunk_body(body, context);

        ParsedDocument {
            frontmatter,
            chunks,
            raw_content: raw.to_string(),
            frontmatter_error: None,
        }
    }
}

/// The chunks of a normalized body, all under the same `context`. An empty body has none (the
/// indexer skips files with no chunks).
///
/// Takes the body by value so that it does not outlive the chunks made of it: a body left whole
/// moves into its chunk, and one that was split is gone before the caller copies the raw text.
fn chunk_body(body: String, context: Option<String>) -> Vec<Chunk> {
    if body.trim().is_empty() {
        return Vec::new();
    }
    let chunk = |index, content, context| Chunk {
        index,
        heading: None,
        level: None,
        content,
        context,
        line_range: None,
        symbol_kind: None,
        table_rows: None,
    };
    let weight = body.chars().count();
    // Before the split the body is the file's one chunk, and one leaves room for a budget.
    let Some(budget) =
        text_budget_for_at_most(weight, TEXT_PIECE_MAX_CHARS, MAX_CHUNKS_PER_FILE, 1)
    else {
        return vec![chunk(0, body, context)];
    };
    let pieces = split_text(&body, budget);
    if pieces.first() == Some(&(0..body.len())) {
        return vec![chunk(0, body, context)];
    }
    pieces
        .into_iter()
        .enumerate()
        .map(|(index, piece)| chunk(index, body[piece].to_string(), context.clone()))
        .collect()
}

/// Strip BOM and normalize CRLF/CR → LF. Keeps trailing whitespace trimming
/// minimal so we don't lose meaningful blank lines inside the text.
fn normalize_text(raw: &str) -> String {
    let no_bom = raw.trim_start_matches('\u{feff}');
    no_bom.replace("\r\n", "\n").replace('\r', "\n")
}

/// Derive a title from the kb_path-relative path. Examples:
/// - `"notes/deep-dive-2026.txt"` → `"deep dive 2026"`
/// - `"log_file.txt"` → `"log file"`
/// - `"日本語ファイル.txt"` → `"日本語ファイル"`
///
/// Rules:
/// - take the file stem (strip extension, strip leading directories)
/// - replace `-` / `_` with space
/// - do **not** touch the case (keep the source's case)
/// - do **not** touch non-ASCII characters
fn derive_title(path_hint: &str) -> Option<String> {
    // Take the last path segment. `\` ends a directory only where it separates
    // components -- the indexer's own answer, so the title and the index key
    // read a name the same way. On Windows that keeps a hint that was never
    // folded working as before; on Unix `\` is a filename character, and a
    // file named `secret\pay.txt` is titled "secret\pay", not "pay".
    let separates = crate::indexer::backslash_separates_components();
    let last = path_hint
        .rsplit(|c: char| c == '/' || (c == '\\' && separates))
        .next()
        .unwrap_or(path_hint);

    // Strip extension.
    let stem = match last.rfind('.') {
        Some(dot) if dot > 0 => &last[..dot],
        _ => last,
    };

    if stem.is_empty() {
        return None;
    }

    let title: String = stem
        .chars()
        .map(|c| match c {
            '-' | '_' => ' ',
            other => other,
        })
        .collect();

    // Collapse runs of whitespace. (e.g. "foo--bar" → "foo  bar" → "foo bar")
    let collapsed: String = title.split_whitespace().collect::<Vec<_>>().join(" ");

    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed)
    }
}

/// [`derive_title`] の crate 内公開ラッパ (title を path から導く fallback として各 parser が使う)。
pub(crate) fn derive_title_pub(path_hint: &str) -> Option<String> {
    derive_title(path_hint)
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_derive_title_simple() {
        assert_eq!(
            derive_title("notes/deep-dive-2026.txt").as_deref(),
            Some("deep dive 2026")
        );
    }

    #[test]
    fn test_derive_title_underscore() {
        assert_eq!(derive_title("log_file.txt").as_deref(), Some("log file"));
    }

    #[test]
    fn test_derive_title_no_dir() {
        assert_eq!(derive_title("plain.txt").as_deref(), Some("plain"));
    }

    #[test]
    fn test_derive_title_no_ext() {
        assert_eq!(derive_title("README").as_deref(), Some("README"));
    }

    #[test]
    fn test_derive_title_cjk_preserved() {
        assert_eq!(
            derive_title("notes/日本語ファイル.txt").as_deref(),
            Some("日本語ファイル")
        );
    }

    #[test]
    fn test_derive_title_mixed_separators() {
        // `-` and `_` both become space; runs collapse to single space.
        assert_eq!(derive_title("a_b--c_d.txt").as_deref(), Some("a b c d"));
    }

    /// On Unix `\` is a filename character, so the index keys `secret\pay.txt`
    /// as one name and the title has to read it as one name too.
    #[cfg(unix)]
    #[test]
    fn test_derive_title_keeps_a_literal_backslash_on_unix() {
        assert_eq!(
            derive_title("notes/secret\\pay.txt").as_deref(),
            Some("secret\\pay")
        );
    }

    /// Where `\` separates components, a hint that was never folded still
    /// yields the file's own stem, as it did before.
    #[cfg(windows)]
    #[test]
    fn test_derive_title_splits_on_a_backslash_on_windows() {
        assert_eq!(derive_title("notes\\pay.txt").as_deref(), Some("pay"));
    }

    #[test]
    fn test_parse_simple() {
        let p = TxtParser;
        let doc = p.parse("Hello world.\nSecond line.\n", "notes/hello.txt", &[]);
        assert_eq!(doc.frontmatter.title.as_deref(), Some("hello"));
        assert_eq!(doc.chunks.len(), 1);
        assert_eq!(doc.chunks[0].heading, None);
        assert!(doc.chunks[0].content.contains("Hello world."));
        assert!(doc.chunks[0].content.contains("Second line."));
    }

    #[test]
    fn test_parse_crlf_normalized() {
        let p = TxtParser;
        let doc = p.parse("line1\r\nline2\r\n", "x.txt", &[]);
        assert_eq!(doc.chunks.len(), 1);
        assert!(!doc.chunks[0].content.contains('\r'));
    }

    #[test]
    fn test_parse_bom_stripped() {
        let p = TxtParser;
        let doc = p.parse("\u{feff}body", "x.txt", &[]);
        assert_eq!(doc.chunks.len(), 1);
        assert_eq!(doc.chunks[0].content, "body");
    }

    #[test]
    fn test_parse_empty_body_produces_no_chunks() {
        let p = TxtParser;
        let doc = p.parse("   \n\n   ", "x.txt", &[]);
        assert!(doc.chunks.is_empty());
    }

    #[test]
    fn test_parse_ignores_exclude_headings() {
        // .txt has no heading concept, so exclude_headings must be ignored.
        let p = TxtParser;
        let doc = p.parse("## 次の深堀り候補\n\nbody.", "x.txt", &["次の深堀り候補"]);
        assert_eq!(doc.chunks.len(), 1);
        // The literal `##` should stay in the content because .txt doesn't
        // interpret markdown headings.
        assert!(doc.chunks[0].content.contains("## 次の深堀り候補"));
    }

    #[test]
    fn test_extension_id_are_txt() {
        let p = TxtParser;
        assert_eq!(p.extension(), "txt");
        assert_eq!(p.id(), "txt");
    }

    #[test]
    fn test_txt_context_is_title_only() {
        let p = TxtParser;
        let doc = p.parse("Hello world.\nSecond line.\n", "notes/hello.txt", &[]);
        assert_eq!(doc.chunks[0].context.as_deref(), Some("hello"));
    }

    #[test]
    fn a_txt_of_1500_characters_is_one_chunk_as_it_is() {
        let body = format!("  {}\n", "あ".repeat(1497));
        assert_eq!(body.chars().count(), 1500);
        let doc = TxtParser.parse(&body, "notes/hello.txt", &[]);
        assert_eq!(doc.chunks.len(), 1);
        // The blanks at both ends included.
        assert_eq!(doc.chunks[0].content, body);
    }

    #[test]
    fn a_txt_of_1501_characters_is_two_chunks() {
        let body = format!("{}\n\n{}", "あ".repeat(700), "い".repeat(799));
        assert_eq!(body.chars().count(), 1501);
        let doc = TxtParser.parse(&body, "notes/hello.txt", &[]);
        let contents: Vec<&str> = doc.chunks.iter().map(|c| c.content.as_str()).collect();
        assert_eq!(contents, ["あ".repeat(700), "い".repeat(799)]);
        for (i, chunk) in doc.chunks.iter().enumerate() {
            assert_eq!(chunk.index, i);
            assert_eq!(chunk.context.as_deref(), Some("hello"), "chunk {i}");
            assert_eq!((&chunk.heading, chunk.level), (&None, None), "chunk {i}");
            assert_eq!(chunk.line_range, None, "chunk {i}");
            assert_eq!(chunk.symbol_kind, None, "chunk {i}");
            assert_eq!(chunk.table_rows, None, "chunk {i}");
        }
        assert_eq!(doc.raw_content, body);
    }

    #[test]
    fn a_txt_line_of_1501_characters_stays_one_chunk() {
        // The one character left over is not worth a chunk of its own.
        let body = "a".repeat(1501);
        let doc = TxtParser.parse(&body, "notes/hello.txt", &[]);
        assert_eq!(doc.chunks.len(), 1);
        assert_eq!(doc.chunks[0].content, body);
    }

    #[test]
    fn bom_crlf_and_ideographic_blank_lines_split_like_plain_lf() {
        let (first, second) = ("あ".repeat(900), "い".repeat(900));
        let chunks = |raw: &str| -> Vec<(usize, String, Option<String>)> {
            TxtParser
                .parse(raw, "notes/hello.txt", &[])
                .chunks
                .into_iter()
                .map(|c| (c.index, c.content, c.context))
                .collect()
        };
        let notepad = chunks(&format!("\u{feff}{first}\r\n\u{3000}\r\n{second}"));
        assert_eq!(notepad, chunks(&format!("{first}\n\u{3000}\n{second}")));
        assert_eq!(notepad.len(), 2);
    }

    #[test]
    fn a_txt_of_blanks_has_no_chunks() {
        let doc = TxtParser.parse(&" ".repeat(2000), "notes/hello.txt", &[]);
        assert!(doc.chunks.is_empty());
    }

    #[test]
    fn a_txt_too_long_for_512_chunks_is_cut_into_wider_ones() {
        // Pieces of 6000 characters. At 1500 there would be 667 of them.
        let doc = TxtParser.parse(&"a".repeat(1_000_000), "notes/hello.txt", &[]);
        assert_eq!(doc.chunks.len(), 167);
    }

    #[test]
    #[ignore = "one line of 50 MiB; no model, but several copies of it in memory"]
    fn a_50_mib_line_yields_at_most_512_chunks() {
        let doc = TxtParser.parse(&"a".repeat(52_428_800), "notes/hello.txt", &[]);
        assert_eq!(doc.chunks.len(), 137); // budget 384,000
        let kept: usize = doc.chunks.iter().map(|c| c.content.chars().count()).sum();
        assert_eq!(kept, 52_428_800);
    }
}

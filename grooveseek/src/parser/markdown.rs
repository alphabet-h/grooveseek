//! Markdown (`.md`) parser. Moved from the old `src/markdown.rs` and adapted
//! to the [`crate::parser::Parser`] trait. Behaviour is identical to legacy, except that text too
//! long for one chunk is cut into several
//! ([`crate::parser::markdown::MD_SECTION_SPLIT_CHARS`]).

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;

use serde::de::{self, EnumAccess, IgnoredAny, MapAccess, SeqAccess, VariantAccess, Visitor};
use serde::{Deserialize, Deserializer};

use super::code::MAX_CHUNKS_PER_FILE;
use super::text_split::{TEXT_PIECE_MAX_CHARS, split_text, text_budget_for_at_most};
use super::{Chunk, FieldValue, Frontmatter, ParsedDocument, Parser};

/// Markdown parser. Handles YAML frontmatter + heading-based chunking using
/// [`pulldown-cmark`](https://crates.io/crates/pulldown-cmark) rules informally
/// (we only split on `## ` / `### ` prefixes, we do not traverse the AST). A section over
/// [`MD_SECTION_SPLIT_CHARS`] is then cut at its paragraphs ([`crate::parser::text_split`]).
pub struct MarkdownParser;

impl Parser for MarkdownParser {
    fn extension(&self) -> &'static str {
        "md"
    }

    fn parse(&self, raw: &str, path_hint: &str, exclude_headings: &[&str]) -> ParsedDocument {
        let (frontmatter, body, frontmatter_error) = extract_frontmatter(raw);
        // context 用 title: frontmatter.title (非空) → filename stem fallback (E-1)。
        // documents.title は frontmatter.title のまま (ここでは context 生成にのみ使う)。
        let ctx_title = frontmatter
            .title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(str::to_string)
            .or_else(|| super::txt::derive_title_pub(path_hint));
        let chunks = chunk_body(&body, exclude_headings, ctx_title.as_deref());
        ParsedDocument {
            frontmatter,
            chunks,
            raw_content: raw.to_string(),
            frontmatter_error,
        }
    }

    /// The topic [`Self::parse`] reads, through the same UTF-8 check the default
    /// [`Parser::parse_bytes_inner`] runs before it and the same [`extract_frontmatter`]. Bytes
    /// that are not UTF-8 are bytes the index refuses, so they have no topic here either.
    fn frontmatter_topic_inner(&self, bytes: &[u8]) -> Option<String> {
        let raw = std::str::from_utf8(bytes).ok()?;
        extract_frontmatter(raw).0.topic
    }
}

/// Tag on a Markdown document whose YAML frontmatter could not be parsed (#251).
///
/// Such a document goes into the index with `title`, `date`, `topic` and
/// `depth` empty, so a filter on any of them silently drops it; this tag is
/// what makes it findable again (`tags_any: ["frontmatter:unparsed"]`). Like
/// every tag it is frontmatter, so a note with valid YAML can declare it by
/// hand; [`ParsedDocument::frontmatter_error`] is the parser's own word.
pub const TAG_FRONTMATTER_UNPARSED: &str = "frontmatter:unparsed";

// ---------------------------------------------------------------------------
// Internal: serde helper for flexible YAML deserialization
// ---------------------------------------------------------------------------

/// The YAML merge key. It arrives as a key like any other and is dropped here,
/// as it was before [`Frontmatter::extra`] existed: kept, it would show up as a literal `"<<"`
/// entry that every strict run reports as undeclared. Merge expansion runs only
/// on the fallback path a successful direct deserialize never takes, so the
/// value behind it is unexpanded and is not read either.
///
/// A *quoted* `"<<"` key (a literal string, not a merge) is not distinguished
/// from this and is dropped the same way: serde's map API hands the key over
/// as a plain `String` with no record of its YAML style, so there is no way
/// to tell the two apart here. 1.8.0 dropped a quoted `"<<"` too, so this is
/// an existing limitation rather than one this change introduces.
const MERGE_KEY: &str = "<<";

/// Intermediate representation for serde_yaml_bw deserialization.
/// `date` is captured as `serde_yaml_bw::Value` so it works regardless of whether
/// the YAML encodes it as a string (`"2026-04-10"`) or a native date value.
/// [`RawFrontmatter::extra`] (feature-57) receives every other top-level key.
///
/// `Deserialize` is written out below rather than derived with
/// `#[serde(flatten)]`: flatten routes the whole struct through serde's
/// buffering path, which materialises every unknown value into a `Content`
/// tree before anything decides it is opaque. That made a deep mapping or a
/// wide anchor graph under an unknown key cost what walking it costs, and a
/// document 1.8.0 indexed fine could be refused outright. The visitor reads
/// each unknown value for its shape only and skips the nesting with
/// `IgnoredAny`, so retaining a key costs what the YAML parser already paid.
struct RawFrontmatter {
    title: Option<String>,
    date: Option<serde_yaml_bw::Value>,
    topic: Option<String>,
    depth: Option<serde_yaml_bw::Value>,
    tags: Vec<String>,
    extra: BTreeMap<String, FieldValue>,
}

impl<'de> Deserialize<'de> for RawFrontmatter {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // `deserialize_map`, not `deserialize_struct` with a field list:
        // a struct's field list is what filters unknown keys out before the
        // visitor sees them, and every one of those is what `extra` is for.
        deserializer.deserialize_map(RawFrontmatterVisitor)
    }
}

struct RawFrontmatterVisitor;

impl<'de> Visitor<'de> for RawFrontmatterVisitor {
    type Value = RawFrontmatter;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a YAML mapping of frontmatter keys")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut title: Option<Option<String>> = None;
        let mut date: Option<Option<serde_yaml_bw::Value>> = None;
        let mut topic: Option<Option<String>> = None;
        let mut depth: Option<Option<serde_yaml_bw::Value>> = None;
        let mut tags: Option<Vec<String>> = None;
        let mut extra: BTreeMap<String, FieldValue> = BTreeMap::new();

        while let Some(key) = map.next_key::<String>()? {
            // The five named keys keep the types they always had, so a value
            // the wrong shape for one of them is refused exactly as before.
            match key.as_str() {
                "title" => {
                    if title.is_some() {
                        return Err(de::Error::duplicate_field("title"));
                    }
                    title = Some(map.next_value()?);
                }
                "date" => {
                    if date.is_some() {
                        return Err(de::Error::duplicate_field("date"));
                    }
                    date = Some(map.next_value()?);
                }
                "topic" => {
                    if topic.is_some() {
                        return Err(de::Error::duplicate_field("topic"));
                    }
                    topic = Some(map.next_value()?);
                }
                "depth" => {
                    if depth.is_some() {
                        return Err(de::Error::duplicate_field("depth"));
                    }
                    depth = Some(map.next_value()?);
                }
                "tags" => {
                    if tags.is_some() {
                        return Err(de::Error::duplicate_field("tags"));
                    }
                    tags = Some(map.next_value()?);
                }
                MERGE_KEY => {
                    map.next_value::<IgnoredAny>()?;
                }
                _ => {
                    let value = map.next_value::<FieldValue>()?;
                    // Mirrors the five named arms above: a repeated key is
                    // refused rather than silently overwritten by the second
                    // occurrence's value. `duplicate_field` itself wants a
                    // `&'static str`, which an owned `key` cannot provide, so
                    // `custom` carries the same "duplicate field `<name>`"
                    // wording by hand.
                    if let Some(_prev) = extra.insert(key.clone(), value) {
                        return Err(de::Error::custom(format!("duplicate field `{key}`")));
                    }
                }
            }
        }

        Ok(RawFrontmatter {
            title: title.flatten(),
            date: date.flatten(),
            topic: topic.flatten(),
            depth: depth.flatten(),
            tags: tags.unwrap_or_default(),
            extra,
        })
    }
}

/// The text a number is held as. It goes through `serde_yaml_bw::Number` so
/// that a float prints the way YAML writes one (`1.0`, not Rust's `1`), which
/// is what the `Value`-based classifier this replaced did.
fn number_text(n: impl Into<serde_yaml_bw::Number>) -> String {
    n.into().to_string()
}

/// A YAML scalar on its way to becoming the text [`FieldValue::Scalar`] and a
/// retained list element hold it as. [`ScalarValue::text`] is the one
/// function both [`FieldValueVisitor`]'s own scalar arms and
/// [`SeqElementVisitor`]'s route every primitive through, so a scalar is
/// turned into text in exactly one place whether it sits at a mapping's top
/// level or inside a list -- the two visitors' non-scalar arms still differ
/// on purpose (see [`SeqElementVisitor`]'s doc comment).
enum ScalarValue {
    Str(String),
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    I128(i128),
    U128(u128),
}

impl ScalarValue {
    fn text(self) -> String {
        match self {
            ScalarValue::Str(s) => s,
            ScalarValue::Bool(v) => v.to_string(),
            ScalarValue::I64(v) => number_text(v),
            ScalarValue::U64(v) => number_text(v),
            ScalarValue::F64(v) => number_text(v),
            ScalarValue::I128(v) => v.to_string(),
            ScalarValue::U128(v) => v.to_string(),
        }
    }
}

/// Reads a retained value for its **shape**, never its contents (feature-57).
///
/// Every nested thing is drained with `IgnoredAny`: a mapping's entries and
/// a non-scalar sequence element are skipped rather than built, so an unknown
/// key costs the same walk the YAML parser was already doing. Aliases and
/// standard tags are resolved by the deserializer before a visitor sees them,
/// so there is no alias or tagged shape here -- [`FieldValue::Other`] is exactly `"mapping"`,
/// `"nested sequence"`, `"binary"` or [`FieldValue::NULL`].
///
/// `visit_some` and `visit_newtype_struct` are deliberately not implemented:
/// `serde_yaml_bw`'s `deserialize_any` does not call either of them today, so
/// they are dead code here; were that to change, serde's default for a
/// `Visitor` without them is an error, which is a safe (loud, not silent)
/// failure mode to fall through to rather than a guess at the right shape.
struct FieldValueVisitor;

impl<'de> Deserialize<'de> for FieldValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(FieldValueVisitor)
    }
}

impl<'de> Visitor<'de> for FieldValueVisitor {
    type Value = FieldValue;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("any YAML value")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(FieldValue::Scalar(ScalarValue::Str(v.to_string()).text()))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        Ok(FieldValue::Scalar(ScalarValue::Str(v).text()))
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(FieldValue::Scalar(ScalarValue::Bool(v).text()))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(FieldValue::Scalar(ScalarValue::I64(v).text()))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(FieldValue::Scalar(ScalarValue::U64(v).text()))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        Ok(FieldValue::Scalar(ScalarValue::F64(v).text()))
    }

    /// An integer too wide for `i64` / `u64`. `serde_yaml_bw` hands those over
    /// as 128-bit rather than as text, and serde's default for these is an
    /// error -- which would refuse a whole block over a key nobody declared.
    fn visit_i128<E: de::Error>(self, v: i128) -> Result<Self::Value, E> {
        Ok(FieldValue::Scalar(ScalarValue::I128(v).text()))
    }

    fn visit_u128<E: de::Error>(self, v: u128) -> Result<Self::Value, E> {
        Ok(FieldValue::Scalar(ScalarValue::U128(v).text()))
    }

    /// A key written with no value (`status:`, `~`, `null`).
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(FieldValue::Other(FieldValue::NULL))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(FieldValue::Other(FieldValue::NULL))
    }

    /// An explicit `!!binary`, which `serde_yaml_bw` base64-decodes and hands
    /// over as bytes. It is opaque like a mapping: the decoded bytes are not a
    /// string and are not kept. Without this arm serde's default is an error,
    /// which would refuse a whole block over a key nobody declared -- 1.8.0
    /// dropped the key and indexed the document.
    fn visit_bytes<E: de::Error>(self, _v: &[u8]) -> Result<Self::Value, E> {
        Ok(FieldValue::Other("binary"))
    }

    fn visit_byte_buf<E: de::Error>(self, _v: Vec<u8>) -> Result<Self::Value, E> {
        Ok(FieldValue::Other("binary"))
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(FieldValue::Other("mapping"))
    }

    /// Each element is read as a [`SeqElement`], not recursively as a
    /// [`FieldValue`]: a non-scalar element (a nested mapping or sequence)
    /// must stay on the cheap `IgnoredAny`-draining path [`SeqElementVisitor`]
    /// gives it, the same way [`Self::visit_map`] drains a mapping's entries.
    /// Recursing through [`FieldValue`] here instead was tried and reverted --
    /// materialising a nested sequence as a value (rather than draining it)
    /// forces `serde_yaml_bw` to fully resolve any alias inside it, which
    /// spends the same repetition budget [`RawFrontmatter`]'s doc comment
    /// says retaining a key must not spend, and refuses the alias-graph
    /// fixture in this module's tests that 1.8.0 indexed fine. Draining
    /// continues past the first non-scalar: stopping mid-sequence would leave
    /// the deserializer's own position inside it.
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
        let mut items = Vec::new();
        let mut opaque = false;
        while let Some(SeqElement(text)) = seq.next_element::<SeqElement>()? {
            match text {
                Some(s) => items.push(s),
                None => opaque = true,
            }
        }
        if opaque {
            Ok(FieldValue::Other("nested sequence"))
        } else {
            Ok(FieldValue::List(items))
        }
    }

    /// A value carrying a custom tag (`!Kind value`) reaches `deserialize_any`
    /// as an enum. The tag is dropped and the value it wraps decides the shape,
    /// the way a standard tag (`!!str x`) is resolved before it gets here.
    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        let (_tag, variant) = data.variant::<IgnoredAny>()?;
        variant.newtype_variant::<FieldValue>()
    }
}

/// One element of a retained sequence: `Some(text)` for a scalar, `None` for a
/// shape that makes the whole sequence opaque. A non-scalar element is
/// drained with `IgnoredAny`, not read: that is what keeps a nested mapping
/// or sequence -- and any alias inside it -- from being walked or resolved,
/// exactly as [`FieldValueVisitor::visit_map`] does for a mapping. Every
/// scalar arm here routes through the same [`ScalarValue::text`] that
/// [`FieldValueVisitor`]'s own scalar arms use, so a scalar is classified in
/// one place regardless of which of the two visitors sees it.
struct SeqElement(Option<String>);

impl<'de> Deserialize<'de> for SeqElement {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(SeqElementVisitor)
    }
}

struct SeqElementVisitor;

impl<'de> Visitor<'de> for SeqElementVisitor {
    type Value = SeqElement;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("any YAML value")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(SeqElement(Some(ScalarValue::Str(v.to_string()).text())))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        Ok(SeqElement(Some(ScalarValue::Str(v).text())))
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(SeqElement(Some(ScalarValue::Bool(v).text())))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(SeqElement(Some(ScalarValue::I64(v).text())))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(SeqElement(Some(ScalarValue::U64(v).text())))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        Ok(SeqElement(Some(ScalarValue::F64(v).text())))
    }

    fn visit_i128<E: de::Error>(self, v: i128) -> Result<Self::Value, E> {
        Ok(SeqElement(Some(ScalarValue::I128(v).text())))
    }

    fn visit_u128<E: de::Error>(self, v: u128) -> Result<Self::Value, E> {
        Ok(SeqElement(Some(ScalarValue::U128(v).text())))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(SeqElement(None))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(SeqElement(None))
    }

    /// `!!binary` is not a scalar the list can hold, so it makes the whole
    /// sequence opaque the way a mapping element does.
    fn visit_bytes<E: de::Error>(self, _v: &[u8]) -> Result<Self::Value, E> {
        Ok(SeqElement(None))
    }

    fn visit_byte_buf<E: de::Error>(self, _v: Vec<u8>) -> Result<Self::Value, E> {
        Ok(SeqElement(None))
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(SeqElement(None))
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(SeqElement(None))
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        let (_tag, variant) = data.variant::<IgnoredAny>()?;
        variant.newtype_variant::<SeqElement>()
    }
}

impl From<RawFrontmatter> for Frontmatter {
    fn from(raw: RawFrontmatter) -> Self {
        // serde_yaml_bw::Value は (value, tag) の 2-field 。tag はここでは使わない
        // ので `_` で無視する。
        let date = raw.date.map(|v| match v {
            serde_yaml_bw::Value::String(s, _) => s,
            other => {
                let s = format!("{other:?}");
                s.trim_matches('"').to_string()
            }
        });

        let depth = raw.depth.map(|v| match v {
            serde_yaml_bw::Value::String(s, _) => s,
            serde_yaml_bw::Value::Number(n, _) => n.to_string(),
            other => format!("{other:?}"),
        });

        Frontmatter {
            title: raw.title,
            date,
            topic: raw.topic,
            depth,
            tags: raw.tags,
            extra: raw.extra,
        }
    }
}

// ---------------------------------------------------------------------------
// Frontmatter extraction
// ---------------------------------------------------------------------------

/// Split `raw` into frontmatter, body and, when a `---` block was found but
/// its YAML was refused, the parser's error text.
///
/// The three shapes a file can take are told apart by the caller only through
/// that third element: no block and an unterminated block both come back as
/// `(default, body, None)`, as before; a block that does not parse comes back
/// with the [`TAG_FRONTMATTER_UNPARSED`] tag and `Some(reason)`. Nothing is
/// printed here -- see [`ParsedDocument::frontmatter_error`] for why.
fn extract_frontmatter(raw: &str) -> (Frontmatter, String, Option<String>) {
    let trimmed = raw.trim_start_matches('\u{feff}'); // strip BOM if present

    if !trimmed.starts_with("---") {
        return (Frontmatter::default(), trimmed.to_string(), None);
    }

    let after_first = &trimmed[3..];
    let after_first = after_first.trim_start_matches('\r'); // handle \r\n
    let after_first = after_first.strip_prefix('\n').unwrap_or(after_first);

    if let Some(end) = after_first.find("\n---") {
        let yaml_raw = &after_first[..end];
        let body_start = end + 4; // skip the `\n---`
        let rest = &after_first[body_start..];
        let body = rest.trim_start_matches(['\r', '\n']).to_string();

        // Windows 生成の `.md` で `\r\n` 改行のとき、yaml_raw 各行末に `\r` が
        // 残って serde_yaml_bw のパース結果の文字列 value にリークするので
        // パース前に CRLF → LF へ正規化する。
        let yaml_normalized;
        let yaml_str: &str = if yaml_raw.contains('\r') {
            yaml_normalized = yaml_raw.replace("\r\n", "\n").replace('\r', "\n");
            &yaml_normalized
        } else {
            yaml_raw
        };

        match serde_yaml_bw::from_str::<RawFrontmatter>(yaml_str) {
            Ok(raw_fm) => (Frontmatter::from(raw_fm), body, None),
            Err(e) => {
                let fm = Frontmatter {
                    tags: vec![TAG_FRONTMATTER_UNPARSED.to_string()],
                    ..Frontmatter::default()
                };
                (fm, body, Some(e.to_string()))
            }
        }
    } else {
        (Frontmatter::default(), trimmed.to_string(), None)
    }
}

// ---------------------------------------------------------------------------
// Heading-based chunking
// ---------------------------------------------------------------------------

/// (heading (level, text), 祖先見出しスナップショット, content)。
/// clippy::type_complexity 回避のための alias。
type RawChunk = (Option<(u8, String)>, Vec<String>, String);

/// The longest section that is always one chunk, in characters. A longer one is cut into pieces
/// of at most [`TEXT_PIECE_MAX_CHARS`], wider if the file needs that to stay within
/// [`MAX_CHUNKS_PER_FILE`] ([`text_budget_for_at_most`]). Each piece keeps the heading, the level
/// and the context of its section.
///
/// Only a `##` or `###` line is a heading here; an h1 is a line of text. A body without either
/// has no sections and is cut like a `.txt` file, as soon as it is over [`TEXT_PIECE_MAX_CHARS`].
///
/// Left whole at any length are a section whose heading is over [`MD_SPLIT_HEADING_MAX_CHARS`],
/// and every section of a file that has [`MAX_CHUNKS_PER_FILE`] or more of them.
pub(crate) const MD_SECTION_SPLIT_CHARS: usize = 16_384;

/// The longest heading, in characters, of a section that may be cut.
///
/// Every piece holds a copy of the heading, so a heading of many megabytes would cost its length
/// once per piece.
///
/// The cap on a context is the same number, but this one is not derived from it: a change to that
/// cap must not change where files are cut. When this number does change, the value of
/// [`crate::indexer::MD_CHUNK_POLICY`] has to change with it. The number is not part of that
/// value, and an index that is not told would keep the old cuts.
pub(crate) const MD_SPLIT_HEADING_MAX_CHARS: usize = 200;

fn chunk_body(body: &str, excludes: &[&str], title: Option<&str>) -> Vec<Chunk> {
    // Asked of the body, because the sections do not tell: a lead that took in every section
    // after it, or that comes before excluded ones only, is one section without a heading too.
    let has_headings = body.lines().any(|line| strip_heading(line).is_some());
    let threshold = if has_headings {
        MD_SECTION_SPLIT_CHARS
    } else {
        TEXT_PIECE_MAX_CHARS
    };
    let merged = merge_short(split_at_headings(body, excludes));
    build_chunks(cut_large(merged, threshold), title)
}

/// The sections of the body at its `##` / `###` headings, each with the ancestry it had when it
/// opened (ancestors cut by [`super::context_ancestor`]), before the 50-char merge and the cut of
/// the long ones.
fn split_at_headings(body: &str, excludes: &[&str]) -> Vec<RawChunk> {
    // raw_chunks: (heading, 祖先見出しスナップショット, content)
    let mut raw_chunks: Vec<RawChunk> = Vec::new();
    let mut current_heading: Option<(u8, String)> = None;
    let mut current_ancestry: Vec<String> = Vec::new();
    let mut current_lines: Vec<&str> = Vec::new();
    let mut excluded = false;
    // ancestry stack: 現在位置より浅い見出しの列 (level ASC)。exclude 見出しも積む (E-6)。
    let mut stack: Vec<(u8, String)> = Vec::new();

    for line in body.lines() {
        if let Some((level, heading_text)) = strip_heading(line) {
            // 1) 直前 chunk を flush (heading/ancestry は「今開いている chunk」のもの)
            if !excluded {
                let content = current_lines.join("\n").trim().to_string();
                if !content.is_empty() || current_heading.is_some() {
                    raw_chunks.push((current_heading.clone(), current_ancestry.clone(), content));
                }
            }
            current_lines.clear();

            // 2) この level に対して stack を pop → 残りが自見出しの祖先
            while let Some((l, _)) = stack.last() {
                if *l >= level {
                    stack.pop();
                } else {
                    break;
                }
            }
            let ancestry: Vec<String> = stack.iter().map(|(_, h)| h.clone()).collect();
            // 3) この見出しを stack へ (exclude されても積む = E-6)。積む時点で context の
            //    上限に切る (audit AX-04: 全長を子 chunk の数だけ clone していた)
            stack.push((level, super::context_ancestor(&heading_text)));

            // 4) 次 chunk の state を確定
            if excludes.iter().any(|ex| heading_text.contains(ex)) {
                excluded = true;
                current_heading = None;
                current_ancestry = Vec::new();
            } else {
                excluded = false;
                current_heading = Some((level, heading_text));
                current_ancestry = ancestry;
            }
        } else if !excluded {
            current_lines.push(line);
        }
    }
    if !excluded {
        let content = current_lines.join("\n").trim().to_string();
        if !content.is_empty() || current_heading.is_some() {
            raw_chunks.push((current_heading, current_ancestry, content));
        }
    }
    raw_chunks
}

/// [`split_at_headings`]'s sections after the 50-char merge.
fn merge_short(raw_chunks: Vec<RawChunk>) -> Vec<RawChunk> {
    // 50-char 未満 chunk は直前 chunk に merge。heading / level / **ancestry** は
    // 最初に出現した heading のものを維持 (legacy 挙動 + E-9 の ancestry 引継ぎ)。
    let mut merged: Vec<RawChunk> = Vec::new();
    for (heading, ancestry, content) in raw_chunks {
        // A change to this 50 moves the cuts: give [`crate::indexer::MD_CHUNK_POLICY`] a new value.
        if content.len() < 50 && !merged.is_empty() {
            let prev = merged.last_mut().unwrap();
            if !prev.2.is_empty() {
                prev.2.push_str("\n\n");
            }
            if let Some((_lvl, ref h)) = heading {
                prev.2.push_str(&format!("## {h}\n\n"));
            }
            prev.2.push_str(&content);
        } else {
            merged.push((heading, ancestry, content));
        }
    }
    merged
}

/// A section and the ranges of its content that become chunks.
struct CutSection {
    heading: Option<(u8, String)>,
    ancestry: Vec<String>,
    content: String,
    /// In order. A section left whole has one, over all of the content.
    pieces: Vec<Range<usize>>,
}

/// Cuts the sections over `threshold` characters, all with the one budget that keeps the file
/// within [`MAX_CHUNKS_PER_FILE`]. Cuts none if no budget can. See [`MD_SECTION_SPLIT_CHARS`].
fn cut_large(merged: Vec<RawChunk>, threshold: usize) -> Vec<CutSection> {
    // The length of a section to cut, `None` for one to leave whole.
    let length_to_cut = |(heading, _, content): &RawChunk| {
        let may_cut = heading
            .as_ref()
            .is_none_or(|(_, text)| text.chars().count() <= MD_SPLIT_HEADING_MAX_CHARS);
        let length = content.chars().count();
        (may_cut && length > threshold).then_some(length)
    };
    let budget = text_budget_for_at_most(
        merged.iter().filter_map(length_to_cut).sum(),
        TEXT_PIECE_MAX_CHARS,
        MAX_CHUNKS_PER_FILE,
        merged.len(),
    );
    merged
        .into_iter()
        .map(|section| {
            let budget = budget.filter(|_| length_to_cut(&section).is_some());
            let (heading, ancestry, content) = section;
            let pieces = match budget {
                Some(budget) => split_text(&content, budget),
                // Not `vec![0..content.len()]`: clippy::single_range_in_vec_init.
                None => std::iter::once(0..content.len()).collect(),
            };
            CutSection {
                heading,
                ancestry,
                content,
                pieces,
            }
        })
        .collect()
}

/// The chunks of the sections, numbered through the file.
///
/// A section left whole moves into its chunk. The text of one that was cut is gone before the
/// next section is copied from.
fn build_chunks(sections: Vec<CutSection>, title: Option<&str>) -> Vec<Chunk> {
    let mut chunks = Vec::with_capacity(sections.iter().map(|s| s.pieces.len()).sum());
    for section in sections {
        let (level, heading) = section.heading.unzip();
        let content = section.content;
        // context parts: [title, ...ancestry, heading]
        let context = super::heading_context(title, &section.ancestry, heading.as_deref());
        let chunk = |index, heading, content, context| Chunk {
            index,
            heading,
            level,
            content,
            context,
            line_range: None,
            symbol_kind: None,
            table_rows: None,
        };
        if section.pieces.first() == Some(&(0..content.len())) {
            chunks.push(chunk(chunks.len(), heading, content, context));
            continue;
        }
        for piece in section.pieces {
            let text = content[piece].to_string();
            chunks.push(chunk(chunks.len(), heading.clone(), text, context.clone()));
        }
    }
    chunks
}

fn strip_heading(line: &str) -> Option<(u8, String)> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("### ") {
        Some((3, rest.trim().to_string()))
    } else {
        trimmed
            .strip_prefix("## ")
            .map(|rest| (2, rest.trim().to_string()))
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// (local Codex on PR #388) The topic a rename reads from the bytes is the one the parse
    /// puts in the frontmatter, including none for no block, a refused block and non-UTF-8.
    #[test]
    fn frontmatter_topic_is_the_parse_topic() {
        use crate::parser::ParserExt;
        for md in [
            "---\ntopic: x\n---\n\n## H\n\nbody\n",
            "---\r\ntitle: T\r\ntopic: x\r\n---\r\n\r\nbody\r\n",
            "---\ntitle: T\n---\n\nbody\n",
            "no frontmatter\n",
            "---\ntopic: [a]\n---\n\nbody\n",
        ] {
            assert_eq!(
                MarkdownParser.frontmatter_topic(md.as_bytes(), "a/x/n.md"),
                parse(md).frontmatter.topic,
                "{md:?}"
            );
        }
        assert_eq!(
            MarkdownParser.frontmatter_topic(&[0xff, 0xfe, b'-'], "a/x/n.md"),
            None
        );
        assert_eq!(
            crate::parser::txt::TxtParser.frontmatter_topic(b"---\ntopic: x\n---\n", "a/x/n.txt"),
            None,
            "a format that carries no topic answers none"
        );
    }

    fn parse(md: &str) -> ParsedDocument {
        MarkdownParser.parse(md, "test.md", &[])
    }

    // #251: a frontmatter block that does not parse is reported as data, not
    // printed, and the document carries the tag that makes it findable again.
    #[test]
    fn test_broken_frontmatter_is_tagged_and_reports_error() {
        let md = "---\ntitle: [unclosed\n---\n\n# Broken\n\nBody long enough to stand as one chunk on its own here.\n";
        let doc = parse(md);
        assert!(doc.frontmatter_error.is_some());
        assert_eq!(doc.frontmatter.tags, vec![TAG_FRONTMATTER_UNPARSED]);
        assert_eq!(doc.frontmatter.title, None);
        assert_eq!(doc.chunks.len(), 1);
        assert!(!doc.chunks[0].content.contains("title:"));
    }

    #[test]
    fn test_valid_and_absent_frontmatter_carry_no_error() {
        let valid = parse(
            "---\ntitle: Fine\ntags: [ok]\n---\n\nBody long enough to stand as one chunk on its own here.\n",
        );
        assert_eq!(valid.frontmatter_error, None);
        assert_eq!(valid.frontmatter.tags, vec!["ok"]);

        let absent =
            parse("# No frontmatter\n\nBody long enough to stand as one chunk on its own here.\n");
        assert_eq!(absent.frontmatter_error, None);
        assert!(absent.frontmatter.tags.is_empty());
    }

    #[test]
    fn test_unterminated_frontmatter_is_not_an_error() {
        let doc = parse("---\ntitle: x\nno closing fence, so this is body text as before.\n");
        assert_eq!(doc.frontmatter_error, None);
        assert!(doc.frontmatter.tags.is_empty());
    }

    // feature-57: every key the five named fields do not claim is retained by
    // shape, so a schema can name it later.
    #[test]
    fn test_unknown_keys_are_retained_by_shape() {
        use crate::parser::FieldValue;
        let md = "---\ntitle: T\nstatus: active\nenvironment: [dev, test]\nflag: false\nn: 10\nratio: 1.5\nwhole: 1.0\nmeta: {a: 1}\nempty:\nnested: [[a]]\nlong: |\n  two\n  lines\ntagged: !!str yes\ninlist: [!!str a, b]\n---\n\nBody long enough to stand as one chunk on its own here.\n";
        let doc = parse(md);
        assert_eq!(doc.frontmatter_error, None);
        assert_eq!(doc.frontmatter.title.as_deref(), Some("T"));
        let e = &doc.frontmatter.extra;
        assert_eq!(e["status"], FieldValue::Scalar("active".into()));
        assert_eq!(
            e["environment"],
            FieldValue::List(vec!["dev".into(), "test".into()])
        );
        assert_eq!(e["flag"], FieldValue::Scalar("false".into()));
        assert_eq!(e["n"], FieldValue::Scalar("10".into()));
        assert_eq!(e["ratio"], FieldValue::Scalar("1.5".into()));
        // A whole-number float prints with its `.0`, the YAML-writer shape
        // `number_text` exists for -- not Rust's own `1` a bare cast would give.
        assert_eq!(e["whole"], FieldValue::Scalar("1.0".into()));
        assert_eq!(e["meta"], FieldValue::Other("mapping"));
        assert_eq!(e["empty"], FieldValue::Other("null"));
        assert_eq!(e["nested"], FieldValue::Other("nested sequence"));
        assert_eq!(e["long"], FieldValue::Scalar("two\nlines\n".into()));
        assert_eq!(e["tagged"], FieldValue::Scalar("yes".into()));
        assert_eq!(e["inlist"], FieldValue::List(vec!["a".into(), "b".into()]));
        assert!(!e.contains_key("title"), "a named field is not an extra");
        assert_eq!(e.len(), 12, "every unknown key and nothing else: {e:?}");
    }

    /// A document with no unknown keys has an empty map; the five named
    /// fields behave exactly as before the map existed.
    #[test]
    fn test_named_fields_only_leaves_extra_empty() {
        let doc = parse(
            "---\ntitle: T\ndate: 2026-09-09\ntopic: x\ndepth: 2\ntags: [a]\n---\n\nBody long enough to stand as one chunk on its own here.\n",
        );
        assert_eq!(doc.frontmatter_error, None);
        assert!(doc.frontmatter.extra.is_empty());
        assert_eq!(doc.frontmatter.date.as_deref(), Some("2026-09-09"));
        assert_eq!(doc.frontmatter.depth.as_deref(), Some("2"));
        assert_eq!(doc.frontmatter.tags, vec!["a"]);
    }

    /// The YAML merge key is never surfaced: retained, it would arrive as a
    /// literal `"<<"` key and be an undeclared field in every strict run. The
    /// document itself still parses -- dropping the key is not refusing it.
    #[test]
    fn test_merge_key_is_not_an_extra() {
        let doc = parse(
            "---\nbase: &b\n  status: active\n<<: *b\ntitle: T\n---\n\nBody long enough to stand as one chunk on its own here.\n",
        );
        assert_eq!(doc.frontmatter_error, None, "a merge key is valid YAML");
        assert!(
            !doc.frontmatter.extra.contains_key("<<"),
            "merge key leaked: {:?}",
            doc.frontmatter.extra
        );
        assert_eq!(
            doc.frontmatter.extra["base"],
            crate::parser::FieldValue::Other("mapping")
        );
    }

    /// A repeated retained (unknown) key is refused the same way a repeated
    /// named key is. In practice both are already caught by
    /// `serde_yaml_bw`'s own mapping parser before either visitor arm runs
    /// (confirmed by comparing its "duplicate entry with key" wording against
    /// a duplicate `title` in an ad hoc probe), so this also exercises that
    /// upstream guarantee; the visitor's own check in the `_` arm is the
    /// belt to that suspenders, matching the five named arms.
    #[test]
    fn test_duplicate_retained_key_is_refused() {
        let md = "---\ntitle: T\nstatus: retired\nstatus: active\n---\n\nBody long enough to stand as one chunk on its own here.\n";
        let doc = parse(md);
        assert!(doc.frontmatter_error.is_some());
        assert_eq!(doc.frontmatter.tags, vec![TAG_FRONTMATTER_UNPARSED]);
    }

    /// Reading the block through a hand-written visitor is the mechanism most
    /// likely to change how a wrong-typed named field is refused. Pin that it
    /// still is. (A scalar number into a `String` field, e.g. `title: 123`, is
    /// coerced by `serde_yaml_bw` rather than refused, both before and after
    /// this change, so it is not a refusal case here -- see
    /// [`test_named_scalar_coercion_is_unchanged_with_extra`].)
    #[test]
    fn test_named_field_type_mismatch_is_still_refused_with_extra() {
        for yaml in ["topic: [a]", "tags: [[a]]", "tags: notalist"] {
            let doc = parse(&format!(
                "---\n{yaml}\nstatus: active\n---\n\nBody long enough to stand as one chunk on its own here.\n"
            ));
            assert!(
                doc.frontmatter_error.is_some(),
                "{yaml:?} must still be refused, got {:?}",
                doc.frontmatter
            );
            assert_eq!(doc.frontmatter.tags, vec![TAG_FRONTMATTER_UNPARSED]);
            assert!(
                doc.frontmatter.extra.is_empty(),
                "a refused block keeps nothing"
            );
        }
    }

    /// `title: 123` is not a refusal case (see the doc comment above): pin
    /// that the coercion itself, and [`Frontmatter::extra`] alongside it, are unaffected by
    /// retaining unknown keys.
    #[test]
    fn test_named_scalar_coercion_is_unchanged_with_extra() {
        use crate::parser::FieldValue;
        let doc = parse(
            "---\ntitle: 123\nstatus: active\n---\n\nBody long enough to stand as one chunk on its own here.\n",
        );
        assert_eq!(doc.frontmatter_error, None);
        assert_eq!(doc.frontmatter.title.as_deref(), Some("123"));
        assert_eq!(
            doc.frontmatter.extra["status"],
            FieldValue::Scalar("active".into())
        );
    }

    /// An anchor graph under an unknown key is the document 1.8.0 indexed: it
    /// parses, and the key is one opaque value. Retaining it must not cost
    /// more than the YAML parser already paid -- buffering the expansion is
    /// what would spend `serde_yaml_bw`'s repetition budget and refuse a
    /// document that used to be fine.
    #[test]
    fn test_alias_bomb_under_unknown_key_is_safe() {
        let bomb = "---\ntitle: bomb\nblob:\n  - &a x\n  - &b [*a, *a, *a, *a, *a, *a, *a, *a]\n  - &c [*b, *b, *b, *b, *b, *b, *b, *b]\n  - &d [*c, *c, *c, *c, *c, *c, *c, *c]\n  - &e [*d, *d, *d, *d, *d, *d, *d, *d]\n---\nbody\n";
        let doc = parse(bomb);
        assert_eq!(
            doc.frontmatter_error, None,
            "1.8.0 indexed this document; retaining a key must not refuse it"
        );
        assert_eq!(
            doc.frontmatter.extra["blob"],
            crate::parser::FieldValue::Other("nested sequence")
        );
    }

    /// A mapping nested far deeper than any schema would name is still one
    /// opaque value: the visitor skips what is under it, so the depth the
    /// parser tolerates is the depth it tolerated before [`Frontmatter::extra`] existed.
    #[test]
    fn test_deep_mapping_under_unknown_key_parses() {
        const DEPTH: usize = 130;
        let mut yaml = String::from("---\nblob:\n");
        for i in 1..=DEPTH {
            yaml.push_str(&"  ".repeat(i));
            yaml.push_str(&format!("k{i}:\n"));
        }
        yaml.push_str("---\nbody\n");
        let doc = parse(&yaml);
        assert_eq!(
            doc.frontmatter_error, None,
            "a {DEPTH}-deep mapping under an unknown key must still parse"
        );
        assert_eq!(
            doc.frontmatter.extra["blob"],
            crate::parser::FieldValue::Other("mapping")
        );

        // The same document with a title: the named field is read as usual.
        let with_title = yaml.replacen("---\nblob:\n", "---\ntitle: T\nblob:\n", 1);
        let doc = parse(&with_title);
        assert_eq!(doc.frontmatter_error, None);
        assert_eq!(doc.frontmatter.title.as_deref(), Some("T"));
        assert_eq!(
            doc.frontmatter.extra["blob"],
            crate::parser::FieldValue::Other("mapping")
        );
    }

    /// An explicit `!!binary` is base64-decoded into bytes, which no shape can
    /// hold as text. It is opaque rather than a refusal: 1.8.0 dropped the key
    /// and indexed the document, and retaining keys must not change that.
    #[test]
    fn test_binary_under_unknown_key_is_opaque() {
        use crate::parser::FieldValue;
        let doc = parse(
            "---\ntitle: T\nblob: !!binary \"aGVsbG8=\"\n---\n\nBody long enough to stand as one chunk on its own here.\n",
        );
        assert_eq!(doc.frontmatter_error, None);
        assert_eq!(doc.frontmatter.title.as_deref(), Some("T"));
        assert_eq!(doc.frontmatter.extra["blob"], FieldValue::Other("binary"));

        // In a sequence it is not a scalar, so the whole list goes opaque.
        let in_list = parse(
            "---\ntitle: T\nblob: [a, !!binary \"aGVsbG8=\"]\n---\n\nBody long enough to stand as one chunk on its own here.\n",
        );
        assert_eq!(in_list.frontmatter_error, None);
        assert_eq!(
            in_list.frontmatter.extra["blob"],
            FieldValue::Other("nested sequence")
        );
    }

    /// An alias under an unknown key arrives as the value it points at: the
    /// deserializer resolves it before any visitor sees it, so there is no
    /// alias shape to hold (feature-57, acceptance criterion 13).
    #[test]
    fn test_alias_under_unknown_key_is_resolved() {
        use crate::parser::FieldValue;
        let doc = parse(
            "---\nbase: &b active\nstatus: *b\ntitle: T\n---\n\nBody long enough to stand as one chunk on its own here.\n",
        );
        assert_eq!(doc.frontmatter_error, None);
        assert_eq!(
            doc.frontmatter.extra["status"],
            FieldValue::Scalar("active".into())
        );
    }

    #[test]
    fn test_strip_heading_returns_h2_level() {
        let result = strip_heading("## Foo");
        assert_eq!(result, Some((2, "Foo".to_string())));
    }

    #[test]
    fn test_strip_heading_returns_h3_level() {
        let result = strip_heading("### Bar");
        assert_eq!(result, Some((3, "Bar".to_string())));
    }

    #[test]
    fn test_strip_heading_no_heading_returns_none() {
        assert_eq!(strip_heading("plain text"), None);
        assert_eq!(strip_heading("# H1 ignored"), None);
        assert_eq!(strip_heading("#### too deep"), None);
    }

    #[test]
    fn test_chunk_with_h2_heading_has_level_2() {
        let md = "## Section\n\nbody enough body enough body enough body enough body";
        let doc = parse(md);
        assert_eq!(doc.chunks.len(), 1);
        assert_eq!(doc.chunks[0].heading.as_deref(), Some("Section"));
        assert_eq!(doc.chunks[0].level, Some(2));
    }

    #[test]
    fn test_chunk_with_h3_heading_has_level_3() {
        let md = "### Sub\n\nbody enough body enough body enough body enough body";
        let doc = parse(md);
        assert_eq!(doc.chunks.len(), 1);
        assert_eq!(doc.chunks[0].level, Some(3));
    }

    #[test]
    fn test_chunk_no_heading_has_level_none() {
        let md = "leading prose without heading enough body to avoid 50-char merge";
        let doc = parse(md);
        assert_eq!(doc.chunks.len(), 1);
        assert!(doc.chunks[0].heading.is_none());
        assert!(doc.chunks[0].level.is_none());
    }

    #[test]
    fn test_50char_merge_preserves_first_heading_level() {
        let md = "\
## Big

short.

### Sub

larger body enough enough enough enough enough enough enough.";
        let doc = parse(md);
        let merged = doc.chunks.first().expect("expected at least one chunk");
        assert_eq!(merged.heading.as_deref(), Some("Big"));
        assert_eq!(merged.level, Some(2));
    }

    // brief 提供時の fixture では excludes を渡す手段がなく E-6 が検証不能だったため
    // (team-lead 承認済み逸脱 1): excludes 引数を追加し全呼び出しをこちらに統一する。
    fn parse_ctx(md: &str, title: &str, excludes: &[&str]) -> ParsedDocument {
        MarkdownParser.parse(md, &format!("{title}.md"), excludes)
    }

    #[test]
    fn test_context_simple_hierarchy() {
        // title は path_hint (filename) 由来。h2 > h3 のパンくずが付く。
        // (team-lead 承認済み逸脱 2: brief 原文の body は 50 字未満で 50-char merge に
        // 飲まれ chunks[1] が存在しなくなるため、意図・期待 context 文字列は変えず
        // body の文字数のみ 50 字以上に伸ばしている)
        let md = "## 検索パイプライン\n\nintro body enough enough enough enough enough enough.\n\n### RRF の実装\n\nbody enough enough enough enough enough enough enough.";
        let doc = parse_ctx(md, "設計ノート", &[]);
        // preamble なし: chunk[0] = h2, chunk[1] = h3
        assert_eq!(doc.chunks[0].heading.as_deref(), Some("検索パイプライン"));
        assert_eq!(
            doc.chunks[0].context.as_deref(),
            Some("設計ノート > 検索パイプライン")
        );
        assert_eq!(doc.chunks[1].heading.as_deref(), Some("RRF の実装"));
        assert_eq!(
            doc.chunks[1].context.as_deref(),
            Some("設計ノート > 検索パイプライン > RRF の実装")
        );
    }

    #[test]
    fn test_context_preamble_is_title_only() {
        // E-3: heading なし preamble chunk は title のみ
        let md = "leading prose without heading enough body to avoid the 50-char merge here.";
        let doc = parse_ctx(md, "mydoc", &[]);
        assert!(doc.chunks[0].heading.is_none());
        assert_eq!(doc.chunks[0].context.as_deref(), Some("mydoc"));
    }

    #[test]
    fn test_context_level_skip_h2_to_h4() {
        // E-7: level 飛び (h2 → h3 相当の deeper) — groove は h2/h3 のみ認識。
        // h2 の直後に h3 が来た後、別 h2 が来ると h3 は pop され祖先から消える。
        // (team-lead 承認済み逸脱 2: A/B の body を 50 字以上に伸ばし、A1 に merge
        // されず A・B がそれぞれ独立 chunk として残るようにしている)
        let md = "## A\n\nbody enough enough enough enough enough enough enough.\n\n### A1\n\nbody enough enough enough enough enough.\n\n## B\n\nbody enough enough enough enough enough enough enough.";
        let doc = parse_ctx(md, "T", &[]);
        let b = doc
            .chunks
            .iter()
            .find(|c| c.heading.as_deref() == Some("B"))
            .unwrap();
        // B は h2 なので祖先は空、context = "T > B" (A/A1 は入らない)
        assert_eq!(b.context.as_deref(), Some("T > B"));
    }

    #[test]
    fn test_context_excluded_heading_still_on_stack() {
        // E-6: 除外見出し配下の非除外 subsection は、除外見出しを祖先に持つ。
        // (groove の exclude は「次見出しまで」= subtree 除外ではない)
        let md = "## Secret\n\nsecret intro enough enough enough enough.\n\n### Detail\n\ndetail body enough enough enough enough.";
        let doc = parse_ctx(md, "T", &["Secret"]);
        // Secret 自身の chunk は出ない (excluded)。Detail (h3) は出る。
        let detail = doc
            .chunks
            .iter()
            .find(|c| c.heading.as_deref() == Some("Detail"))
            .unwrap();
        // ancestry に "Secret" が乗る (= 除外されても stack には積まれる、E-6 の本質)
        assert_eq!(detail.context.as_deref(), Some("T > Secret > Detail"));
        assert!(
            !doc.chunks
                .iter()
                .any(|c| c.heading.as_deref() == Some("Secret"))
        );
    }

    #[test]
    fn test_context_50char_merge_keeps_first_ancestry() {
        // E-9: 50-char merge 後 chunk は最初に出現した heading の ancestry を維持
        // Sub の content は 50 字未満に保つ (merge 条件 `content.len() < 50` を
        // 実際に踏ませるため。50 字以上だと merge 自体が起きず本テストの意図が
        // 検証できない = レビュー指摘の Medium 修正)。
        let md = "## Big\n\nshort.\n\n### Sub\n\nlarger body enough enough enough enough.";
        let doc = parse_ctx(md, "T", &[]);
        // merge が実際に発生し、chunk が1個に collapse していることを確認
        assert_eq!(doc.chunks.len(), 1);
        let merged = doc.chunks.first().unwrap();
        assert_eq!(merged.heading.as_deref(), Some("Big"));
        // merge 後も Big の ancestry (= title のみ) を保持
        assert_eq!(merged.context.as_deref(), Some("T > Big"));
    }

    /// feature-69 (D9): inserting a section leaves every other chunk's text and context as
    /// they were, so a re-index has only that one chunk to embed. A section under 50
    /// characters merges into the one before it, which then becomes the changed chunk.
    #[test]
    fn test_inserting_a_section_changes_only_its_own_chunk() {
        const S1: (&str, &str) = (
            "Install",
            "Download the archive and unpack it into the tools folder before anything else.",
        );
        const S2: (&str, &str) = (
            "Configure",
            "Point the config file at the shared cache directory on the build machine.",
        );
        const S3: (&str, &str) = (
            "Verify",
            "Run the smoke check against the staging endpoint and compare the counts.",
        );
        const S4: (&str, &str) = (
            "Rollback",
            "Restore the previous release from the archive when the smoke check fails.",
        );
        const INS: (&str, &str) = (
            "Monitor",
            "Watch the queue depth dashboard during the first hour after rollout.",
        );
        fn doc(sections: &[(&str, &str)]) -> ParsedDocument {
            let mut md = String::from("---\ntitle: Runbook\n---\n\n");
            for (heading, body) in sections {
                md.push_str(&format!("## {heading}\n\n{body}\n\n"));
            }
            parse(&md)
        }
        fn changed<'a>(old: &ParsedDocument, new: &'a ParsedDocument) -> Vec<&'a Chunk> {
            let known: std::collections::HashSet<(&str, Option<&str>)> = old
                .chunks
                .iter()
                .map(|c| (c.content.as_str(), c.context.as_deref()))
                .collect();
            new.chunks
                .iter()
                .filter(|c| !known.contains(&(c.content.as_str(), c.context.as_deref())))
                .collect()
        }

        let old = doc(&[S1, S2, S3, S4]);

        let middle = doc(&[S1, INS, S2, S3, S4]);
        assert_eq!(middle.chunks.len(), 5);
        let diff = changed(&old, &middle);
        assert_eq!(diff.len(), 1);
        assert_eq!(diff[0].content, INS.1);

        let end = doc(&[S1, S2, S3, S4, INS]);
        let diff = changed(&old, &end);
        assert_eq!(diff.len(), 1);
        assert_eq!(diff[0].content, INS.1);

        let short = doc(&[S1, ("Note", "Short note here."), S2, S3, S4]);
        assert_eq!(short.chunks.len(), 4);
        let diff = changed(&old, &short);
        assert_eq!(diff.len(), 1);
        assert_eq!(diff[0].heading.as_deref(), Some("Install"));
    }

    const LONG_BODY: &str = "a body paragraph long enough to stay a chunk of its own here";

    /// (audit AX-04) A long heading is held on the stack cut to the context cap, so what the
    /// sections keep of it does not grow with its length times the number of children.
    #[test]
    fn ancestors_are_kept_cut_to_the_context_cap() {
        for (unit, len) in [("x", 100_000), ("あ", 50_000)] {
            let parent = unit.repeat(len);
            let mut body = format!("## {parent}\n\n{LONG_BODY}\n\n");
            for i in 0..200 {
                body.push_str(&format!("### child {i}\n\n{LONG_BODY}\n\n"));
            }
            let raw = split_at_headings(&body, &[]);
            assert_eq!(raw.len(), 201);
            // the section of the long heading itself keeps its heading whole
            assert_eq!(
                raw[0].0.as_ref().map(|(_, h)| h.as_str()),
                Some(parent.as_str())
            );
            for (_, ancestry, _) in &raw[1..] {
                assert_eq!(ancestry.len(), 1);
                assert_eq!(ancestry[0].chars().count(), 200);
                assert!(parent.starts_with(ancestry[0].as_str()));
            }
            let held: usize = raw.iter().flat_map(|r| &r.1).map(String::len).sum();
            assert!(
                held <= 200 * 200 * unit.len(),
                "ancestry held {held} bytes for 200 children"
            );
        }
    }

    /// (audit AX-04) Cutting the ancestors leaves every context as
    /// [`crate::parser::build_context`] makes it
    /// over the uncut headings, byte for byte: a cut that ends in whitespace, a CJK heading,
    /// a child equal to the cut parent and a child equal to the whole parent.
    #[test]
    fn the_cut_ancestry_gives_the_context_of_the_uncut_one() {
        // an ideographic space, not ' ': the separator " > " starts with ' ', so a re-trimmed
        // cut ending in ' ' would come out the same and hide the bug
        let ws_at_cut = format!("{}\u{3000}\u{3000}{}", "a".repeat(199), "b".repeat(50));
        let cases: Vec<(String, String)> = vec![
            (ws_at_cut.clone(), "Child".to_string()),
            ("あ".repeat(300), "子".to_string()),
            ("z".repeat(300), "z".repeat(200)),
            ("z".repeat(300), "z".repeat(300)),
            ("y".repeat(200), "y".repeat(200)),
            ("Parent".to_string(), "w".repeat(250)),
        ];
        for title in [None, Some("T"), Some("  ")] {
            for (parent, child) in &cases {
                let body = format!("## {parent}\n\n{LONG_BODY}\n\n### {child}\n\n{LONG_BODY}\n");
                let chunks = chunk_body(&body, &[], title);
                assert_eq!(chunks.len(), 2, "{parent:.20} / {child:.20}");
                let t = title.unwrap_or("");
                let want_parent = super::super::build_context(&[t, parent]);
                let want_child = super::super::build_context(&[t, parent, child]);
                assert_eq!(chunks[0].context, want_parent, "{parent:.20}");
                assert_eq!(chunks[1].context, want_child, "{parent:.20} / {child:.20}");
            }
        }
        // the whitespace case is the one a re-trim of the cut would break
        let chunks = chunk_body(
            &format!("## {ws_at_cut}\n\n{LONG_BODY}\n\n### Child\n\n{LONG_BODY}\n"),
            &[],
            None,
        );
        let ctx = chunks[1].context.as_deref().unwrap();
        assert_eq!(ctx.chars().count(), 200);
        assert!(ctx.ends_with('\u{3000}'));
    }

    // feature-70: sections too long for one chunk. The sizes are written out rather than read
    // from the constants, so that changing one of those shows here.

    /// `n` characters of three bytes each: a threshold that counted bytes would show.
    fn cjk(n: usize) -> String {
        "大".repeat(n)
    }

    /// Twelve paragraphs of 1498 characters, 17,998 in all. No two of them fit in one piece.
    fn big() -> String {
        vec![cjk(1498); 12].join("\n\n")
    }

    /// 60 characters: too short to be cut and too long to be merged.
    const SMALL: &str = "a section body of sixty characters which nothing merges here";

    fn chars(text: &str) -> usize {
        text.chars().count()
    }

    fn cut(body: &str) -> Vec<Chunk> {
        chunk_body(body, &[], Some("T"))
    }

    /// The number of chunks under a heading.
    fn count_under(chunks: &[Chunk], heading: &str) -> usize {
        let under = |c: &&Chunk| c.heading.as_deref() == Some(heading);
        chunks.iter().filter(under).count()
    }

    fn assert_numbered_from_zero(chunks: &[Chunk]) {
        for (i, chunk) in chunks.iter().enumerate() {
            assert_eq!(chunk.index, i);
        }
    }

    #[test]
    fn sections_within_the_threshold_are_left_as_the_merge_made_them() {
        // Exactly at the threshold, in paragraphs that a cut would fall between.
        let full = format!("{}\n\n{}", vec![cjk(1498); 10].join("\n\n"), cjk(1384));
        assert_eq!(chars(&full), 16_384);
        let body = format!(
            "lead: {SMALL}\n\n## 前\n\n{}\n\n## 短\n\nok\n\n### 節\n\n{full}\n\n## 後\n\n{SMALL}\n",
            cjk(200)
        );
        let merged = merge_short(split_at_headings(&body, &[]));
        assert_eq!(merged.len(), 4, "premise: the short section was merged");

        let chunks = cut(&body);
        assert_numbered_from_zero(&chunks);
        let got: Vec<_> = chunks
            .into_iter()
            .map(|c| (c.level.zip(c.heading), c.content, c.context))
            .collect();
        let want: Vec<_> = merged
            .into_iter()
            .map(|(heading, ancestry, content)| {
                let text = heading.as_ref().map(|(_, text)| text.as_str());
                let context = super::super::heading_context(Some("T"), &ancestry, text);
                (heading, content, context)
            })
            .collect();
        assert_eq!(got, want);
    }

    /// An empty section is merged as its heading line and the blank line after it, and nothing
    /// takes that blank line off the end of the chunk it went into.
    #[test]
    fn a_merged_empty_section_keeps_the_blank_line_after_its_heading() {
        let full = format!("{}\n\n{}", vec![cjk(1498); 10].join("\n\n"), cjk(1384));
        let body = format!(
            "lead: {SMALL}\n\n## 前\n\n{}\n\n## 短\n\nok\n\n## 空\n\n### 節\n\n{full}\n\n## 後\n\n{SMALL}\n",
            cjk(200)
        );
        let chunks = cut(&body);
        assert_eq!(chunks.len(), 4);
        assert_eq!(chunks[1].heading.as_deref(), Some("前"));
        let content = &chunks[1].content;
        assert!(content.ends_with("## 空\n\n"), "{content:?}");
        assert_eq!(chunks[2].content, full);
    }

    #[test]
    fn a_section_over_the_threshold_is_cut_under_its_own_heading() {
        use crate::quality::{
            DEFAULT_QUALITY_THRESHOLD, QualityProfile, chunk_quality_score, passes_quality_filter,
        };
        let (before, after) = (cjk(200), "b".repeat(200));
        let body = format!(
            "## 親\n\n{before}\n\n### 節\n\n{}\n\n以上。\n\n## 後\n\n{after}\n",
            big()
        );
        let chunks = cut(&body);
        assert_eq!(chunks.len(), 14);
        assert_numbered_from_zero(&chunks);

        for (chunk, heading, content) in [(&chunks[0], "親", before), (&chunks[13], "後", after)]
        {
            assert_eq!(chunk.heading.as_deref(), Some(heading));
            assert_eq!(chunk.level, Some(2));
            assert_eq!(chunk.content, content);
            assert_eq!(chunk.context, Some(format!("T > {heading}")));
        }

        let pieces = &chunks[1..13];
        let sizes: Vec<usize> = pieces.iter().map(|c| chars(&c.content)).collect();
        // Search would hide the last paragraph on its own, so the piece before it took it in.
        assert_eq!(sizes, [vec![1498; 11], vec![1503]].concat());
        assert!(pieces[11].content.ends_with("以上。"));
        for piece in pieces {
            assert_eq!(piece.heading.as_deref(), Some("節"));
            assert_eq!(piece.level, Some(3));
            assert_eq!(piece.context.as_deref(), Some("T > 親 > 節"));
            assert_eq!(piece.line_range, None);
            assert_eq!(piece.symbol_kind, None);
            assert!(piece.table_rows.is_none());
            let score = chunk_quality_score(None, &piece.content, QualityProfile::Text);
            assert!(passes_quality_filter(score, DEFAULT_QUALITY_THRESHOLD));
        }
    }

    #[test]
    fn a_section_the_merge_grew_past_the_threshold_is_cut() {
        let section = format!("{}\n\n{}", vec![cjk(1498); 10].join("\n\n"), cjk(1380));
        assert_eq!(chars(&section), 16_380, "premise: within the threshold");
        let chunks = cut(&format!("## 大\n\n{section}\n\n## 短\n\nok\n"));
        let sizes: Vec<usize> = chunks.iter().map(|c| chars(&c.content)).collect();
        assert_eq!(sizes, [vec![1498; 10], vec![1390]].concat());
        assert_eq!(count_under(&chunks, "大"), 11);
        assert!(chunks[10].content.ends_with("\n\n## 短\n\nok"));
    }

    #[test]
    fn markdown_without_section_headings_is_cut_like_txt() {
        let body = format!("\n# 題\n\n{}\n\n{}\n", cjk(700), cjk(799));
        let text = body.trim();
        assert_eq!(chars(text), 1506);
        let chunks = cut(&body);
        assert_eq!(chunks.len(), 2);
        assert_numbered_from_zero(&chunks);
        let pieces = crate::parser::text_split::split_text(text, 1500);
        let contents: Vec<&str> = chunks.iter().map(|c| c.content.as_str()).collect();
        assert_eq!(
            contents,
            pieces.into_iter().map(|p| &text[p]).collect::<Vec<_>>()
        );
        for chunk in &chunks {
            assert_eq!((chunk.heading.as_deref(), chunk.level), (None, None));
            assert_eq!(chunk.context.as_deref(), Some("T"));
        }

        let body = format!("# 題\n\n{}\n\n{}", cjk(700), cjk(793));
        assert_eq!(chars(&body), 1500);
        let chunks = cut(&body);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].content, body);
    }

    /// 2,000 characters in two paragraphs, which a body with no section heading is cut between.
    fn lead() -> String {
        format!("{}\n\n{}", cjk(1000), cjk(998))
    }

    #[test]
    fn a_lead_that_took_in_short_sections_keeps_the_section_threshold() {
        let chunks = cut(&format!("{}\n\n## 短\n\nok\n", lead()));
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].heading, None);
        assert_eq!(chunks[0].content, format!("{}\n\n## 短\n\nok", lead()));
    }

    #[test]
    fn a_lead_before_excluded_sections_keeps_the_section_threshold() {
        let body = format!("{}\n\n## 参考\n\n{SMALL}\n", lead());
        let chunks = chunk_body(&body, &["参考"], Some("T"));
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].heading, None);
        assert_eq!(chunks[0].content, lead());
    }

    /// `n` sections of [`SMALL`].
    fn small_sections(n: usize) -> String {
        (0..n).map(|i| format!("## s{i}\n\n{SMALL}\n\n")).collect()
    }

    #[test]
    fn markdown_with_512_sections_is_not_cut() {
        let large = format!("{}\n\n{}", vec![cjk(998); 19].join("\n\n"), cjk(1000));
        assert_eq!(chars(&large), 20_000);
        let chunks = cut(&format!("{}## 大\n\n{large}\n", small_sections(511)));
        assert_eq!(chunks.len(), 512);
        assert_eq!(chunks[511].content, large);
    }

    /// A section whose heading is too long to repeat is never cut, but it is one of the chunks
    /// the file has: with 511 of them there is no room to cut the last section.
    #[test]
    fn sections_with_an_overlong_heading_count_toward_512() {
        let overlong = format!("## {}\n\n{SMALL}\n\n", "見".repeat(201));
        let chunks = cut(&format!("{}## 大\n\n{}\n", overlong.repeat(511), big()));
        assert_eq!(chunks.len(), 512);
        assert_eq!(chunks[511].content, big());
    }

    #[test]
    fn many_large_sections_stay_within_512_chunks() {
        /// Lines of `short` and `long` characters by turns. Two neighbours are too long for one
        /// piece at the budget a wrong bound would give, and not at the right one.
        fn by_turns(lines: usize, short: usize, long: usize) -> String {
            let line = |i| match i % 2 {
                0 => "p".repeat(short),
                _ => "q".repeat(long),
            };
            (0..lines).map(line).collect::<Vec<_>>().join("\n")
        }
        fn chunks_of(large: &[String], small: usize) -> usize {
            let large: String = large
                .iter()
                .enumerate()
                .map(|(i, text)| format!("## large {i}\n\n{text}\n\n"))
                .collect();
            cut(&(large + &small_sections(small))).len()
        }

        let section = by_turns(5, 160, 11_990);
        assert_eq!(chars(&section), 24_464);
        let many = chunks_of(&vec![section; 100], 20);

        let sections = [167, 167, 169].map(|lines| by_turns(lines, 40, 1460));
        assert_eq!(chars(&sections.concat()), 375_620);
        let few = chunks_of(&sections, 10);
        assert_eq!((many, few), (220, 179));
    }

    #[test]
    fn a_section_with_an_overlong_heading_is_left_whole() {
        let (longest, overlong) = ("見".repeat(200), "見".repeat(201));
        let chunks = cut(&format!("## {longest}\n\n{}\n", big()));
        assert_eq!(chunks.len(), 12);
        assert_eq!(count_under(&chunks, &longest), 12);

        let chunks = cut(&format!("## {overlong}\n\n{}\n", big()));
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].heading.as_deref(), Some(overlong.as_str()));
        assert_eq!(chunks[0].content, big());

        // Nor does what is left whole widen the pieces of a section that is cut.
        let chunks = cut(&format!(
            "## {overlong}\n\n{}\n\n## 節\n\n{}\n",
            cjk(400_000),
            big()
        ));
        assert_eq!(chunks.len(), 13);
        assert_eq!(count_under(&chunks, "節"), 12);
    }
}

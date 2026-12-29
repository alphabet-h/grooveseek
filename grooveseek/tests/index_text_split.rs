//! feature-70: long text cut at its paragraphs through `groove index`, and the one-time re-read
//! that catches up an index written before the cut, under a key of its own per format
//! (`txt_chunk_policy`, `md_chunk_policy`), beside the `.docx` and `.pptx` ones (ADR-0029).
//!
//! Each test but the `#[ignore]` one at the end drives a knowledge base against the mock endpoint
//! of [`crate::common::embed_cli`], so nothing downloads a model. An index an older version wrote
//! is made by indexing with this one and then writing each document back as the single chunk that
//! version made of it. The small helpers that read the index are repeated from the tests of the
//! `.pptx` table policy, where they are private.

mod common;

use common::cli::{run_status_count, search_json};
use common::embed_cli::{
    DIM, Fixture, REJECT_MARKER, done_line, fixture, rejects_marker, stderr_of,
};
use common::embed_mock::{DOC_MODEL, assert_dir_empty, openai_config_toml};
use common::in_process::{open_in_process, run_in_hermetic_child};
use common::mcp::grooveseek_bin;
use common::temp::TempKbLayout;
use grooveseek::config::Config;
use grooveseek::db::{ContextMode, Database};
use grooveseek::indexer::progress::{
    CancelToken, ProgressCallback, ProgressEvent, ProgressMode, ProgressReporter,
};
use grooveseek::indexer::{IndexResult, load_declared_schema, rebuild_index};
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::process::Command;

/// The `[parsers]` section [`fixture`] is given.
const TXT: &str = "\n[parsers]\nenabled = [\"md\", \"txt\"]\n";
/// The same list for [`configure`].
const MD_AND_TXT: &str = r#"["md", "txt"]"#;
const TXT_KEY: &str = "txt_chunk_policy";
const TXT_POLICY: &str = "paragraphs-1500-widen-pow2";
const AWAITING: &str = "awaiting-reparse";
/// An `[index]` section under which [`long_txt`] is not read.
const SMALL_CAP: &str = "[index]\nmax_text_file_size = 1000\n";

/// `word` over and over, separated by blanks: exactly `chars` characters, the last not a blank.
fn para(word: &str, chars: usize) -> String {
    let mut text: String = format!("{word} ").chars().cycle().take(chars).collect();
    if text.ends_with(' ') {
        text.pop();
        text.push('.');
    }
    text
}

/// Three paragraphs that fill a piece each and a last one too short to stand alone: 4,509
/// characters, three pieces.
fn long_txt() -> String {
    [
        para("alpaca", 1498),
        para("bittern", 1498),
        para("cormorant", 1498),
        "zeppelin.".to_string(),
    ]
    .join("\n\n")
}

/// Point `fx`'s `groove.toml` at its mock with `parsers` enabled. `top` goes before the first
/// table (a top-level key such as `exclude_headings`), `tables` after `[parsers]`.
fn configure(fx: &Fixture, top: &str, parsers: &str, tables: &str) {
    let toml = format!(
        "{top}{}[parsers]\nenabled = {parsers}\n{tables}",
        openai_config_toml(&fx.mock.endpoint(), None, DIM)
    );
    std::fs::write(&fx.config, toml).expect("write groove.toml");
}

/// `groove index`, which must succeed; its stderr without colour.
fn index_stderr(fx: &Fixture) -> String {
    let out = fx.run_index();
    let stderr = stderr_of(&out);
    assert!(out.status.success(), "groove index failed:\n{stderr}");
    stderr
}

fn db(fx: &Fixture) -> Connection {
    Connection::open(fx.layout.root().join(".groove.db")).expect("open the index")
}

fn meta(fx: &Fixture, key: &str) -> Option<String> {
    db(fx)
        .query_row("SELECT value FROM index_meta WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()
        .expect("read index_meta")
}

fn delete_meta(fx: &Fixture, key: &str) {
    db(fx)
        .execute("DELETE FROM index_meta WHERE key = ?1", [key])
        .expect("delete an index_meta key");
}

fn content_hash(fx: &Fixture, rel: &str) -> Option<String> {
    db(fx)
        .query_row(
            "SELECT content_hash FROM documents WHERE path = ?1",
            [rel],
            |r| r.get(0),
        )
        .optional()
        .expect("read content_hash")
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// The `name` column of `rel`'s chunks, in chunk order.
fn column(fx: &Fixture, rel: &str, name: &str) -> Vec<Option<String>> {
    let conn = db(fx);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT c.{name} FROM chunks c JOIN documents d ON d.id = c.document_id WHERE d.path = ?1 ORDER BY c.chunk_index"
        ))
        .expect("prepare");
    stmt.query_map([rel], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// The ids of `rel`'s chunks, in chunk order: the same ids mean the rows were not written again.
fn chunk_ids(fx: &Fixture, rel: &str) -> Vec<i64> {
    let conn = db(fx);
    let mut stmt = conn
        .prepare(
            "SELECT c.id FROM chunks c JOIN documents d ON d.id = c.document_id WHERE d.path = ?1 ORDER BY c.chunk_index",
        )
        .expect("prepare");
    stmt.query_map([rel], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// Replace `rel`'s rows with `rows` (heading, level, content) under the hash of `bytes`, through
/// the public write API, so the unchanged fast path keeps them: the rows an older version wrote.
fn write_old_rows(
    fx: &Fixture,
    rel: &str,
    bytes: &[u8],
    rows: &[(Option<&str>, Option<u8>, &str)],
) {
    let path = fx.layout.root().join(".groove.db");
    let db = Database::open(&path.to_string_lossy()).expect("open the index");
    db.delete_document(rel)
        .expect("drop the rows this version wrote");
    let id = db
        .upsert_document(
            rel,
            None,
            None,
            None,
            None,
            &[],
            None,
            &sha256_hex(bytes),
            bytes.len() as u64,
        )
        .expect("an old row");
    for (index, (heading, level, content)) in rows.iter().enumerate() {
        db.insert_chunk(
            id,
            index as i32,
            *heading,
            *level,
            content,
            None,
            &[0.125_f32; DIM],
            1.0,
        )
        .expect("an old chunk");
    }
}

/// A knowledge base of the `.txt` files in `files`, indexed as the version before the splitter
/// left it: each file is one chunk under its own hash, and no key says how it was cut.
fn index_of_whole_files(prefix: &str, files: &[(&str, &str)]) -> Fixture {
    let fx = fixture(prefix, files, TXT);
    index_stderr(&fx);
    for (rel, text) in files {
        write_old_rows(&fx, rel, text.as_bytes(), &[(None, None, text)]);
        assert_eq!(chunk_ids(&fx, rel).len(), 1, "premise: {rel} is one chunk");
    }
    delete_meta(&fx, TXT_KEY);
    fx
}

/// The texts the mock was asked to embed as documents since request `before`.
fn embedded_since(fx: &Fixture, before: usize) -> Vec<String> {
    fx.requests_since(before)
        .iter()
        .filter(|r| r.model() == Some(DOC_MODEL))
        .flat_map(|r| r.inputs())
        .collect()
}

/// The contents `groove search` returns for `query` under its default filters, best first.
fn found(fx: &Fixture, query: &str) -> Vec<String> {
    let hits = common::cli::search_json(fx.cmd(), fx.kb(), query, &["--limit", "5"]);
    hits["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|hit| hit["content"].as_str().expect("content").to_string())
        .collect()
}

/// [`grooveseek::indexer::rebuild_index`] over `fx` under its `groove.toml`, wired the way
/// `groove index` wires it, reporting to the
/// [`grooveseek::indexer::progress::ProgressReporter`] it is given.
fn rebuild_in_process(fx: &Fixture, progress: ProgressReporter) -> IndexResult {
    let kb = fx.kb();
    let cfg = Config::load_from(&fx.config).expect("load groove.toml");
    let registry = cfg.build_parser_registry(kb).expect("parser registry");
    let schema = load_declared_schema(kb).expect("groove-schema.toml");
    let (db, mut embedder) = open_in_process(fx, &cfg);
    rebuild_index(
        &db,
        &mut embedder,
        kb,
        schema,
        false,
        cfg.exclude_headings.as_deref(),
        &cfg.resolve_exclude_dirs(),
        &registry,
        progress,
        ContextMode::Off,
    )
    .expect("rebuild_index")
}

/// feature-70 T2-6: a long `.txt` goes into the index in pieces, and a word from a later
/// paragraph finds the piece it is in, one word that ended up in a piece too short to stand alone
/// included.
#[test]
fn a_long_txt_is_indexed_in_pieces_and_found_by_a_later_paragraph() {
    let text = long_txt();
    let fx = fixture("groove-f70-t26", &[("long.txt", &text)], TXT);
    let stderr = index_stderr(&fx);
    assert!(!stderr.contains("Re-reading"), "{stderr}");
    assert_eq!(fx.chunks(), 3);
    assert_eq!(meta(&fx, TXT_KEY).as_deref(), Some(TXT_POLICY));

    let hits = found(&fx, "cormorant");
    let first = hits.first().expect("a hit for cormorant");
    assert!(first.contains("cormorant"), "{hits:?}");
    let chars = first.chars().count();
    assert!(chars <= 1509, "a piece of {chars} characters");
    let hits = found(&fx, "zeppelin");
    assert!(hits.iter().any(|c| c.contains("zeppelin")), "{hits:?}");
    assert_dir_empty(&fx.cache);
}

/// feature-70 T2-7: an index that holds whole `.txt` files re-reads them once, says so with what
/// it expects to embed, rewrites the long one and leaves the short one's rows as they are. The
/// run after it re-reads nothing.
#[test]
fn an_index_of_whole_txt_files_is_split_once() {
    let (long, short) = (long_txt(), para("dormouse", 200));
    let fx = index_of_whole_files(
        "groove-f70-once",
        &[("long.txt", &long), ("short.txt", &short)],
    );
    let short_ids = chunk_ids(&fx, "short.txt");

    let before = fx.mock.requests().len();
    let stderr = index_stderr(&fx);
    assert!(
        stderr.contains("Re-reading 2 unchanged .txt document(s) once: text over 1500 characters is now split at paragraphs; only documents whose chunks change are re-embedded (at least about 4 pieces in 1 document(s))"),
        "{stderr}"
    );
    assert!(stderr.contains("(1 updated, "), "{stderr}");
    assert_eq!(column(&fx, "long.txt", "content").len(), 3);
    assert_eq!(chunk_ids(&fx, "short.txt"), short_ids);
    assert_eq!(embedded_since(&fx, before).len(), 3);
    assert_eq!(meta(&fx, TXT_KEY).as_deref(), Some(TXT_POLICY));

    let before = fx.mock.requests().len();
    let stderr = index_stderr(&fx);
    assert!(!stderr.contains("Re-reading"), "{stderr}");
    assert_eq!(fx.requests_since(before).len(), 0);
    assert_dir_empty(&fx.cache);
}

/// feature-70 T2-7: a `.txt` the pass cannot read is marked, so the run that can read it again
/// splits it although the key is recorded by then.
#[test]
fn a_txt_the_pass_cannot_read_is_marked_and_split_later() {
    let text = long_txt();
    let fx = index_of_whole_files("groove-f70-unread", &[("long.txt", &text)]);
    configure(&fx, "", MD_AND_TXT, SMALL_CAP);
    index_stderr(&fx);
    assert_eq!(content_hash(&fx, "long.txt").as_deref(), Some(AWAITING));
    assert_eq!(meta(&fx, TXT_KEY).as_deref(), Some(TXT_POLICY));

    configure(&fx, "", MD_AND_TXT, "");
    let stderr = index_stderr(&fx);
    assert!(!stderr.contains("Re-reading"), "{stderr}");
    assert_eq!(column(&fx, "long.txt", "content").len(), 3);
    assert_eq!(
        content_hash(&fx, "long.txt"),
        Some(sha256_hex(text.as_bytes()))
    );
}

/// feature-70 T2-7: a `.txt` whose pieces the endpoint refuses keeps the row it had, marked, and
/// is split once the endpoint takes it. The one beside it is split at once.
#[test]
fn a_txt_the_endpoint_refuses_is_marked_and_split_later() {
    let taken = long_txt();
    let refused = taken.replace("zeppelin", REJECT_MARKER);
    let fx = index_of_whole_files(
        "groove-f70-refused",
        &[("refused.txt", &refused), ("taken.txt", &taken)],
    );
    fx.answer_with(rejects_marker(413));
    index_stderr(&fx);
    assert_eq!(column(&fx, "taken.txt", "content").len(), 3);
    assert_eq!(
        column(&fx, "refused.txt", "content"),
        [Some(refused.clone())]
    );
    assert_eq!(content_hash(&fx, "refused.txt").as_deref(), Some(AWAITING));
    assert_eq!(meta(&fx, TXT_KEY).as_deref(), Some(TXT_POLICY));

    fx.answer_normally();
    let stderr = index_stderr(&fx);
    assert!(!stderr.contains("Re-reading"), "{stderr}");
    assert_eq!(column(&fx, "refused.txt", "content").len(), 3);
    assert_eq!(
        content_hash(&fx, "refused.txt"),
        Some(sha256_hex(refused.as_bytes()))
    );
}

/// feature-70: the write of the key fails, so the run fails and leaves neither the key nor the
/// mark over the row it could not settle: they are one transaction. The next run writes both.
#[test]
fn a_run_whose_text_policy_fails_records_nothing() {
    let text = long_txt();
    let fx = index_of_whole_files("groove-f70-key-fails", &[("long.txt", &text)]);
    configure(&fx, "", MD_AND_TXT, SMALL_CAP);
    db(&fx)
        .execute_batch("CREATE TRIGGER inject_txt_policy_failure BEFORE INSERT ON index_meta WHEN NEW.key = 'txt_chunk_policy' BEGIN SELECT RAISE(ABORT, 'injected txt policy failure'); END;")
        .expect("create the trigger");

    let out = fx.run_index();
    let stderr = stderr_of(&out);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("injected txt policy failure"), "{stderr}");
    assert_eq!(meta(&fx, TXT_KEY), None);
    assert_eq!(
        content_hash(&fx, "long.txt"),
        Some(sha256_hex(text.as_bytes())),
        "the mark was written although the key was not"
    );

    db(&fx)
        .execute_batch("DROP TRIGGER inject_txt_policy_failure;")
        .expect("drop the trigger");
    index_stderr(&fx);
    assert_eq!(meta(&fx, TXT_KEY).as_deref(), Some(TXT_POLICY));
    assert_eq!(content_hash(&fx, "long.txt").as_deref(), Some(AWAITING));
}

/// feature-70 T2-7: a run cancelled after its first document leaves the key unrecorded, so the
/// next one re-reads what the first did not get to.
#[test]
fn a_cancelled_pass_records_no_text_policy() {
    if run_in_hermetic_child("a_cancelled_pass_records_no_text_policy") {
        return;
    }
    let text = long_txt();
    let fx = index_of_whole_files("groove-f70-cancel", &[("a.txt", &text), ("b.txt", &text)]);
    let pieces = || ["a.txt", "b.txt"].map(|rel| column(&fx, rel, "content").len());

    let token = CancelToken::new();
    let setter = token.clone();
    let on_event: ProgressCallback = Box::new(move |event| {
        if matches!(event, ProgressEvent::Indexed { .. }) {
            setter.cancel();
        }
    });
    let result = rebuild_in_process(
        &fx,
        ProgressReporter::with_callback(on_event).with_cancel(token),
    );
    assert!(result.cancelled, "{result:?}");
    assert_eq!(pieces(), [3, 1]);
    assert_eq!(meta(&fx, TXT_KEY), None);

    let result = rebuild_in_process(&fx, ProgressReporter::new(ProgressMode::Quiet));
    assert_eq!(result.updated, 1, "{result:?}");
    assert_eq!(pieces(), [3, 3]);
    assert_eq!(meta(&fx, TXT_KEY).as_deref(), Some(TXT_POLICY));
}

/// feature-70: the pass goes by the parser that reads a file, not by how its extension is spelled.
#[test]
fn an_upper_case_txt_is_split_by_the_pass() {
    let text = long_txt();
    let fx = index_of_whole_files("groove-f70-upper", &[("LOUD.TXT", &text)]);
    let stderr = index_stderr(&fx);
    assert!(
        stderr.contains("Re-reading 1 unchanged .txt document(s) once"),
        "{stderr}"
    );
    assert_eq!(column(&fx, "LOUD.TXT", "content").len(), 3);
}

/// feature-70: with the txt parser off, the run drops the `.txt` rows, so the key it records has
/// no old row behind it. With the parser back on, the file is indexed anew, in pieces.
#[test]
fn disabling_txt_drops_its_rows_and_settles_the_policy() {
    let text = long_txt();
    let fx = index_of_whole_files("groove-f70-disabled", &[("long.txt", &text)]);
    configure(&fx, "", r#"["md"]"#, "");
    index_stderr(&fx);
    assert_eq!(content_hash(&fx, "long.txt"), None);
    assert_eq!(meta(&fx, TXT_KEY).as_deref(), Some(TXT_POLICY));

    configure(&fx, "", MD_AND_TXT, "");
    index_stderr(&fx);
    assert_eq!(column(&fx, "long.txt", "content").len(), 3);
}

// feature-70, the Markdown pass. Markdown is the first format with a one-time pass that has a
// frontmatter, so its re-read also does what the run's other one-time checks owe the file.

const MD_KEY: &str = "md_chunk_policy";
const MD_POLICY: &str = "split-sections-over-16384-pieces-1500-widen-pow2";
const FRONTMATTER_KEY: &str = "frontmatter_policy";
const UNPARSED_TAG: &str = "frontmatter:unparsed";
/// A frontmatter whose one defect is the open bracket, which makes the whole block unparsable.
const BROKEN_FRONTMATTER: &str = "---\ntitle: [unclosed\n---\n\n";
const STATUS_SCHEMA: &str = "[fields.status]\n";

/// Twelve paragraphs that fill a piece each: 17,998 characters, over what one section may hold.
fn huge() -> String {
    vec![para("bittern", 1498); 12].join("\n\n")
}

/// Write `rel`'s rows back as the version before the cut left them: the pieces of a section in
/// one row, the other rows as they are. `text` is what the file holds.
fn undo_the_cut(fx: &Fixture, rel: &str, text: &str) {
    let mut sections: Vec<(Option<String>, String)> = Vec::new();
    let headings = column(fx, rel, "heading").into_iter();
    for (heading, content) in headings.zip(column(fx, rel, "content")) {
        let content = content.expect("chunks.content");
        match sections.last_mut() {
            Some((open, whole)) if *open == heading => {
                whole.push_str("\n\n");
                whole.push_str(&content);
            }
            _ => sections.push((heading, content)),
        }
    }
    let rows: Vec<(Option<&str>, Option<u8>, &str)> = sections
        .iter()
        .map(|(heading, content)| {
            assert!(
                text.contains(content.as_str()),
                "premise: the pieces make the section of {rel} again"
            );
            (
                heading.as_deref(),
                heading.as_ref().map(|_| 2),
                content.as_str(),
            )
        })
        .collect();
    write_old_rows(fx, rel, text.as_bytes(), &rows);
}

/// A knowledge base of the Markdown files in `files`, indexed as the version before the cut of
/// long sections left it, with no key that says how they were cut.
fn index_of_whole_sections(prefix: &str, files: &[(&str, &str)]) -> Fixture {
    let fx = fixture(prefix, files, TXT);
    index_stderr(&fx);
    for (rel, text) in files {
        undo_the_cut(&fx, rel, text);
    }
    delete_meta(&fx, MD_KEY);
    fx
}

/// Record `value` under `key`, as another version could have.
fn set_meta(fx: &Fixture, key: &str, value: &str) {
    db(fx)
        .execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES (?1, ?2)",
            [key, value],
        )
        .expect("write an index_meta key");
}

fn tags(fx: &Fixture, rel: &str) -> String {
    db(fx)
        .query_row("SELECT tags FROM documents WHERE path = ?1", [rel], |r| {
            r.get(0)
        })
        .expect("read tags")
}

/// Make `rel` the row of a version that did not look at a frontmatter it could not parse: no tag
/// on it, and no key that says it was looked at.
fn forget_the_frontmatter_check(fx: &Fixture, rel: &str) {
    db(fx)
        .execute("UPDATE documents SET tags = '[]' WHERE path = ?1", [rel])
        .expect("clear the tags");
    delete_meta(fx, FRONTMATTER_KEY);
}

/// The declared fields the index holds for `rel`.
fn fields_of(fx: &Fixture, rel: &str) -> Vec<(String, String)> {
    let conn = db(fx);
    let mut stmt = conn
        .prepare(
            "SELECT f.key, f.value FROM document_fields f JOIN documents d ON d.id = f.document_id WHERE d.path = ?1 ORDER BY f.key, f.value",
        )
        .expect("prepare");
    stmt.query_map([rel], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn active() -> Vec<(String, String)> {
    vec![("status".to_string(), "active".to_string())]
}

fn hash_of(text: &str) -> Option<String> {
    Some(sha256_hex(text.as_bytes()))
}

/// feature-70 T2-7: a Markdown file with one section too long for a chunk is announced with what
/// the pass expects to embed, and only the pieces of that section are embedded: the sections
/// around it keep their vectors. The run after it re-reads nothing.
#[test]
fn a_markdown_file_with_one_huge_section_re_embeds_only_its_pieces() {
    let text = format!(
        "## A\n\n{}\n\n## B\n\n{}\n\n## C\n\n{}\n",
        para("alpaca", 200),
        huge(),
        para("cormorant", 200)
    );
    let fx = index_of_whole_sections("groove-f70-md-huge", &[("big.md", &text)]);
    assert_eq!(chunk_ids(&fx, "big.md").len(), 3, "premise: one row each");

    let before = fx.mock.requests().len();
    let out = fx.run_index();
    let stderr = stderr_of(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stderr.contains("Re-reading 1 unchanged .md document(s) once: sections over 16384 characters, and bodies over 1500 characters without a heading, are now split at paragraphs; only documents whose chunks change are re-embedded (at least about 12 pieces in 1 document(s))"),
        "{stderr}"
    );
    let embedded = embedded_since(&fx, before);
    assert_eq!(embedded.len(), 12);
    assert!(
        embedded.iter().all(|t| t.starts_with("bittern ")),
        "{embedded:?}"
    );
    let done = done_line(&out);
    assert!(done.contains("(this run: 12 embedded, 2 reused)"), "{done}");
    assert_eq!(column(&fx, "big.md", "heading").len(), 14);
    assert_eq!(meta(&fx, MD_KEY).as_deref(), Some(MD_POLICY));

    let before = fx.mock.requests().len();
    let stderr = index_stderr(&fx);
    assert!(!stderr.contains("Re-reading"), "{stderr}");
    assert_eq!(fx.requests_since(before).len(), 0);
    assert_dir_empty(&fx.cache);
}

/// feature-70 T2-7: Markdown with nothing to cut is read once more, and that is all: no request,
/// no document counted as updated, and the rows are the ones that were there.
#[test]
fn small_markdown_is_re_read_without_a_request() {
    let text = format!(
        "## A\n\n{}\n\n## B\n\n{}\n",
        para("alpaca", 5000),
        para("bittern", 200)
    );
    let fx = fixture("groove-f70-md-small", &[("small.md", &text)], TXT);
    index_stderr(&fx);
    delete_meta(&fx, MD_KEY);
    let ids = chunk_ids(&fx, "small.md");
    assert_eq!(ids.len(), 2, "premise: one row each");

    let before = fx.mock.requests().len();
    let stderr = index_stderr(&fx);
    assert!(
        stderr.contains("Re-reading 1 unchanged .md document(s) once: "),
        "{stderr}"
    );
    assert!(
        stderr.contains("(at least about 0 pieces in 0 document(s))"),
        "{stderr}"
    );
    assert!(stderr.contains("(0 updated, "), "{stderr}");
    assert_eq!(fx.requests_since(before).len(), 0);
    assert_eq!(chunk_ids(&fx, "small.md"), ids);
    assert_eq!(content_hash(&fx, "small.md"), hash_of(&text));
    assert_eq!(meta(&fx, MD_KEY).as_deref(), Some(MD_POLICY));
}

/// feature-70 T2-7: a Markdown file whose pieces the endpoint refuses keeps the row it had,
/// marked, and is cut once the endpoint takes it. The one beside it is cut at once.
#[test]
fn a_markdown_file_the_endpoint_refuses_is_marked_and_split_later() {
    let taken = format!("## A\n\n{}\n", huge());
    let refused = format!("## A\n\n{}\n\n{REJECT_MARKER}\n", huge());
    let fx = index_of_whole_sections(
        "groove-f70-md-refused",
        &[("refused.md", &refused), ("taken.md", &taken)],
    );
    let old = column(&fx, "refused.md", "content");
    assert_eq!(old.len(), 1, "premise: one row");
    fx.answer_with(rejects_marker(413));
    index_stderr(&fx);
    assert_eq!(column(&fx, "taken.md", "content").len(), 12);
    assert_eq!(column(&fx, "refused.md", "content"), old);
    assert_eq!(content_hash(&fx, "refused.md").as_deref(), Some(AWAITING));
    assert_eq!(meta(&fx, MD_KEY).as_deref(), Some(MD_POLICY));

    fx.answer_normally();
    let stderr = index_stderr(&fx);
    assert!(!stderr.contains("Re-reading"), "{stderr}");
    assert_eq!(column(&fx, "refused.md", "content").len(), 12);
    assert_eq!(content_hash(&fx, "refused.md"), hash_of(&refused));
}

/// feature-70: a Markdown file the re-read finds nothing to index in, because `exclude_headings`
/// has come to cover all of it, loses its row, as under `--force`, and counts as skipped.
#[test]
fn a_markdown_file_left_with_no_chunks_is_dropped() {
    let text = format!("## Notes\n\n{}\n", para("alpaca", 200));
    let fx = fixture("groove-f70-md-dropped", &[("notes.md", &text)], TXT);
    index_stderr(&fx);
    assert_eq!(chunk_ids(&fx, "notes.md").len(), 1, "premise: indexed");
    configure(&fx, "exclude_headings = [\"Notes\"]\n", MD_AND_TXT, "");
    delete_meta(&fx, MD_KEY);

    let out = fx.run_index();
    assert!(out.status.success(), "{}", stderr_of(&out));
    let done = done_line(&out);
    assert!(done.contains(", 1 skipped, "), "{done}");
    assert_eq!(content_hash(&fx, "notes.md"), None);
    assert_eq!(meta(&fx, MD_KEY).as_deref(), Some(MD_POLICY));
}

/// feature-70 T2-8: the run that owes an index both the Markdown pass and the one-time look at
/// each frontmatter does both over a file whose chunks do not change: the tag is written, nothing
/// is embedded, and the row is settled, not marked for another read.
#[test]
fn the_pass_still_tags_a_broken_frontmatter() {
    let text = format!("{BROKEN_FRONTMATTER}## A\n\n{}\n", para("alpaca", 80));
    let fx = fixture("groove-f70-md-tag", &[("broken.md", &text)], TXT);
    index_stderr(&fx);
    forget_the_frontmatter_check(&fx, "broken.md");
    delete_meta(&fx, MD_KEY);

    let before = fx.mock.requests().len();
    let stderr = index_stderr(&fx);
    assert_eq!(meta(&fx, MD_KEY).as_deref(), Some(MD_POLICY));
    assert_eq!(
        meta(&fx, FRONTMATTER_KEY).as_deref(),
        Some("tag-unparsed"),
        "{stderr}"
    );
    let tags = tags(&fx, "broken.md");
    assert!(
        tags.contains(UNPARSED_TAG),
        "both checks are recorded as done, and the tags are {tags}:\n{stderr}"
    );
    assert!(stderr.contains(", 1 frontmatter unparsed), "), "{stderr}");
    assert_eq!(fx.requests_since(before).len(), 0);
    assert_eq!(content_hash(&fx, "broken.md"), hash_of(&text));

    let stderr = index_stderr(&fx);
    assert!(!stderr.contains("Re-reading"), "{stderr}");
    assert!(!stderr.contains("warning: broken.md"), "{stderr}");
}

/// feature-70 T2-8: likewise for the fields a schema has come to declare since the last run.
#[test]
fn the_pass_still_records_newly_declared_fields() {
    let text = format!(
        "---\nstatus: active\n---\n\n## A\n\n{}\n",
        para("alpaca", 80)
    );
    let fx = fixture("groove-f70-md-fields", &[("active.md", &text)], TXT);
    index_stderr(&fx);
    assert!(fields_of(&fx, "active.md").is_empty(), "premise: no schema");
    fx.layout.write("groove-schema.toml", STATUS_SCHEMA);
    delete_meta(&fx, MD_KEY);

    let before = fx.mock.requests().len();
    let stderr = index_stderr(&fx);
    assert_eq!(meta(&fx, MD_KEY).as_deref(), Some(MD_POLICY));
    assert_eq!(
        meta(&fx, "declared_fields").as_deref(),
        Some(r#"["status"]"#),
        "{stderr}"
    );
    assert_eq!(
        fields_of(&fx, "active.md"),
        active(),
        "both checks are recorded as done:\n{stderr}"
    );
    assert_eq!(fx.requests_since(before).len(), 0);
    assert_eq!(content_hash(&fx, "active.md"), hash_of(&text));
}

/// feature-70: a Markdown file the pass does cut gets its tag, or its fields, from the write of
/// its new chunks.
#[test]
fn a_split_markdown_file_also_gets_its_tag_and_fields() {
    let broken = format!("{BROKEN_FRONTMATTER}## A\n\n{}\n", huge());
    let fields = format!("---\nstatus: active\n---\n\n## A\n\n{}\n", huge());
    let fx = index_of_whole_sections(
        "groove-f70-md-both",
        &[("active.md", &fields), ("broken.md", &broken)],
    );
    forget_the_frontmatter_check(&fx, "broken.md");
    fx.layout.write("groove-schema.toml", STATUS_SCHEMA);

    let stderr = index_stderr(&fx);
    for rel in ["active.md", "broken.md"] {
        assert_eq!(column(&fx, rel, "content").len(), 12, "{rel}:\n{stderr}");
    }
    let tags = tags(&fx, "broken.md");
    assert!(tags.contains(UNPARSED_TAG), "{tags}");
    assert_eq!(fields_of(&fx, "active.md"), active());
    assert!(stderr.contains(", 1 frontmatter unparsed), "), "{stderr}");
}

/// feature-70: on an index whose frontmatters were looked at before, the pass reads a broken one
/// again and so names it, but does not count it: nothing about it is new to the index.
#[test]
fn the_pass_names_a_broken_frontmatter_without_counting_it() {
    let text = format!("{BROKEN_FRONTMATTER}## A\n\n{}\n", para("alpaca", 80));
    let fx = fixture("groove-f70-md-named", &[("broken.md", &text)], TXT);
    index_stderr(&fx);
    delete_meta(&fx, MD_KEY);

    let stderr = index_stderr(&fx);
    assert!(
        stderr.contains("warning: broken.md: failed to parse YAML frontmatter"),
        "{stderr}"
    );
    assert!(stderr.contains(", 0 frontmatter unparsed), "), "{stderr}");
    assert!(tags(&fx, "broken.md").contains(UNPARSED_TAG));
    assert_eq!(content_hash(&fx, "broken.md"), hash_of(&text));
}

/// feature-70: one whose section the pass does cut is counted, like any broken file a run writes,
/// although its frontmatter was looked at before.
#[test]
fn the_pass_counts_a_broken_frontmatter_in_a_file_it_cuts() {
    let text = format!("{BROKEN_FRONTMATTER}## A\n\n{}\n", huge());
    let fx = index_of_whole_sections("groove-f70-md-counted", &[("broken.md", &text)]);
    assert_eq!(
        meta(&fx, FRONTMATTER_KEY).as_deref(),
        Some("tag-unparsed"),
        "premise: looked at before"
    );

    let stderr = index_stderr(&fx);
    assert_eq!(column(&fx, "broken.md", "content").len(), 12);
    assert!(stderr.contains(", 1 frontmatter unparsed), "), "{stderr}");
}

/// feature-70: a Markdown file the endpoint refuses, in the run that also owes it the look at its
/// frontmatter, is still owed both afterwards. Its row is marked, since the Markdown key is
/// recorded by then, and the look is not recorded as done. Once the endpoint takes the file, one
/// run does both.
#[test]
fn a_refused_markdown_file_is_still_owed_its_frontmatter_check() {
    let taken = format!("## A\n\n{}\n", huge());
    let refused = format!(
        "{BROKEN_FRONTMATTER}## A\n\n{}\n\n{REJECT_MARKER}\n",
        huge()
    );
    let fx = index_of_whole_sections(
        "groove-f70-md-refused-owed",
        &[("refused.md", &refused), ("taken.md", &taken)],
    );
    forget_the_frontmatter_check(&fx, "refused.md");
    fx.answer_with(rejects_marker(413));
    let stderr = index_stderr(&fx);
    assert_eq!(meta(&fx, FRONTMATTER_KEY), None, "{stderr}");
    assert_eq!(meta(&fx, MD_KEY).as_deref(), Some(MD_POLICY));
    assert_eq!(content_hash(&fx, "refused.md").as_deref(), Some(AWAITING));
    assert_eq!(tags(&fx, "refused.md"), "[]");

    fx.answer_normally();
    index_stderr(&fx);
    let tags = tags(&fx, "refused.md");
    assert!(tags.contains(UNPARSED_TAG), "{tags}");
    assert_eq!(column(&fx, "refused.md", "content").len(), 12);
    assert_eq!(meta(&fx, FRONTMATTER_KEY).as_deref(), Some("tag-unparsed"));
    assert_eq!(meta(&fx, MD_KEY).as_deref(), Some(MD_POLICY));
}

/// feature-70: `.MD` is read by the same parser, so the pass, and the check it does along with
/// it, cover it too.
#[test]
fn an_upper_case_md_is_checked_by_the_pass() {
    let text = format!("{BROKEN_FRONTMATTER}## A\n\n{}\n", para("alpaca", 80));
    let fx = fixture("groove-f70-md-upper", &[("LOUD.MD", &text)], TXT);
    index_stderr(&fx);
    forget_the_frontmatter_check(&fx, "LOUD.MD");
    delete_meta(&fx, MD_KEY);

    let stderr = index_stderr(&fx);
    assert!(
        stderr.contains("Re-reading 1 unchanged .md document(s) once"),
        "{stderr}"
    );
    let tags = tags(&fx, "LOUD.MD");
    assert!(tags.contains(UNPARSED_TAG), "{tags}");
}

/// feature-70: a run that owes both passes announces them in the order it records their keys.
#[test]
fn both_text_passes_announce_txt_before_md() {
    let (txt, md) = (para("alpaca", 200), para("bittern", 200));
    let fx = fixture("groove-f70-order", &[("a.md", &md), ("b.txt", &txt)], TXT);
    index_stderr(&fx);
    delete_meta(&fx, TXT_KEY);
    delete_meta(&fx, MD_KEY);

    let stderr = index_stderr(&fx);
    let at = |format: &str| {
        stderr
            .find(&format!("Re-reading 1 unchanged {format} document(s) once"))
            .unwrap_or_else(|| panic!("no notice for {format}:\n{stderr}"))
    };
    assert!(at(".txt") < at(".md"), "{stderr}");
}

/// feature-70: a `.txt` renamed to `.md` between the versions is cut by the parser it has now,
/// and leaves no row under its old name.
#[test]
fn a_text_renamed_to_markdown_is_split_by_its_new_parser() {
    let text = long_txt();
    let fx = index_of_whole_files("groove-f70-crossed", &[("notes.txt", &text)]);
    delete_meta(&fx, MD_KEY);
    std::fs::rename(fx.kb().join("notes.txt"), fx.kb().join("notes.md")).expect("rename");

    index_stderr(&fx);
    assert_eq!(content_hash(&fx, "notes.txt"), None);
    assert_eq!(column(&fx, "notes.md", "content").len(), 3);
    assert_eq!(content_hash(&fx, "notes.md"), hash_of(&text));
    assert_eq!(meta(&fx, TXT_KEY).as_deref(), Some(TXT_POLICY));
    assert_eq!(meta(&fx, MD_KEY).as_deref(), Some(MD_POLICY));
}

/// feature-70: a `.txt` renamed under its own parser keeps its old row under the new name, where
/// the pass finds it.
#[test]
fn a_renamed_txt_is_split_under_its_new_name() {
    let text = long_txt();
    let fx = index_of_whole_files("groove-f70-renamed", &[("a.txt", &text)]);
    std::fs::rename(fx.kb().join("a.txt"), fx.kb().join("b.txt")).expect("rename");

    let stderr = index_stderr(&fx);
    assert!(
        stderr.contains("Re-reading 1 unchanged .txt document(s) once"),
        "{stderr}"
    );
    assert!(stderr.contains(", 1 renamed, "), "{stderr}");
    assert_eq!(content_hash(&fx, "a.txt"), None);
    assert_eq!(column(&fx, "b.txt", "content").len(), 3);
    assert_eq!(meta(&fx, TXT_KEY).as_deref(), Some(TXT_POLICY));
}

/// feature-70: a key that names another way to cut opens its pass as an absent one does.
#[test]
fn a_policy_key_of_another_value_opens_the_pass() {
    let (txt, md) = (long_txt(), format!("## A\n\n{}\n", huge()));
    let files = [("a.md", md.as_str()), ("b.txt", txt.as_str())];
    let fx = fixture("groove-f70-other-value", &files, TXT);
    index_stderr(&fx);
    undo_the_cut(&fx, "a.md", &md);
    write_old_rows(&fx, "b.txt", txt.as_bytes(), &[(None, None, &txt)]);
    set_meta(&fx, TXT_KEY, "paragraphs-1000-widen-pow2");
    set_meta(
        &fx,
        MD_KEY,
        "split-sections-over-16384-pieces-1000-widen-pow2",
    );

    let stderr = index_stderr(&fx);
    for format in [".txt", ".md"] {
        let notice = format!("Re-reading 1 unchanged {format} document(s) once");
        assert!(stderr.contains(&notice), "{format}:\n{stderr}");
    }
    assert_eq!(column(&fx, "b.txt", "content").len(), 3);
    assert_eq!(column(&fx, "a.md", "content").len(), 12);
    assert_eq!(meta(&fx, TXT_KEY).as_deref(), Some(TXT_POLICY));
    assert_eq!(meta(&fx, MD_KEY).as_deref(), Some(MD_POLICY));
}

/// feature-70: every piece of a section carries its heading, so a word only the heading has finds
/// each of them, with and without the context in front of the chunks. The sections on either side
/// have the same text, so nothing but the heading can put its pieces ahead of theirs, whichever
/// way a tie falls.
#[test]
fn every_piece_of_a_section_is_found_by_its_heading() {
    let text = ["Marsh birds", "Quasar log", "Reed birds"]
        .map(|heading| format!("## {heading}\n\n{}\n", huge()))
        .join("\n");
    for enabled in [false, true] {
        let fx = fixture(
            &format!("groove-f70-heading-{enabled}"),
            &[("log.md", &text)],
            &format!("\n[contextual]\nenabled = {enabled}\n"),
        );
        index_stderr(&fx);
        assert_eq!(fx.chunks(), 36, "premise: every section is cut");
        let hits = common::cli::search_json(fx.cmd(), fx.kb(), "quasar", &["--limit", "20"]);
        let headings: Vec<&str> = hits["results"]
            .as_array()
            .expect("results")
            .iter()
            .map(|hit| hit["heading"].as_str().unwrap_or("(no heading)"))
            .collect();
        assert_eq!(
            headings.get(..12),
            Some(["Quasar log"; 12].as_slice()),
            "enabled = {enabled}"
        );
    }
}

// feature-70: how long a pass says it will take. No test reads the time itself.

/// The start of the line that says how long the pieces of a pass will take, whatever their number.
const ESTIMATE: &str = "Re-embedding about ";

/// feature-70: once a pass has embedded enough to know its speed, it says how long the pieces it
/// announced will take: once, not under `--quiet`, and not in a run that ends before that. The
/// 150 pieces go to the endpoint in three requests.
#[test]
fn the_pass_estimates_its_time_once() {
    let text = vec![para("bittern", 1498); 150].join("\n\n");
    let files = [("long.txt", text.as_str())];
    let fx = index_of_whole_files("groove-f70-estimate", &files);
    let stderr = index_stderr(&fx);
    assert!(
        stderr.contains("(at least about 150 pieces in 1 document(s))"),
        "{stderr}"
    );
    let line = "Re-embedding about 150 pieces: estimated ";
    assert_eq!(stderr.matches(line).count(), 1, "{stderr}");
    assert_eq!(stderr.matches(ESTIMATE).count(), 1, "{stderr}");

    let fx = index_of_whole_files("groove-f70-estimate-quiet", &files);
    let out = fx
        .cmd()
        .args(["index", "--quiet", "--kb-path"])
        .arg(fx.kb())
        .output()
        .expect("spawn groove index --quiet");
    let stderr = stderr_of(&out);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(column(&fx, "long.txt", "content").len(), 150);
    assert!(!stderr.contains(ESTIMATE), "{stderr}");

    let short = long_txt();
    let fx = index_of_whole_files("groove-f70-estimate-short", &[("long.txt", &short)]);
    let stderr = index_stderr(&fx);
    assert_eq!(column(&fx, "long.txt", "content").len(), 3);
    assert!(!stderr.contains(ESTIMATE), "{stderr}");
}

/// feature-70: a run that owes both passes says one time for the pieces of both, and not after the
/// first request, which one document makes here: its time is not only that of its pieces.
#[test]
fn the_estimate_covers_the_pieces_of_both_passes() {
    let md = format!("## A\n\n{}\n", huge());
    let txt = vec![para("bittern", 1498); 20].join("\n\n");
    let fx = index_of_whole_sections(
        "groove-f70-estimate-both",
        &[("a.md", &md), ("b.txt", &txt), ("c.txt", &txt)],
    );
    delete_meta(&fx, TXT_KEY);

    let stderr = index_stderr(&fx);
    for announced in ["about 40 pieces in 2 ", "about 12 pieces in 1 "] {
        assert!(stderr.contains(announced), "{announced}:\n{stderr}");
    }
    let line = "Re-embedding about 52 pieces: estimated ";
    assert_eq!(stderr.matches(line).count(), 1, "{stderr}");
    assert_eq!(stderr.matches(ESTIMATE).count(), 1, "{stderr}");
    let first = stderr.find("  indexed: a.md (12 chunks)");
    assert!(
        first.is_some() && first < stderr.find(line),
        "said after the first request:\n{stderr}"
    );
}

/// feature-70: a document the pass embeds for another reason than the cut is not in the announced
/// number of pieces, so it does not use up the ones the estimate is about.
#[test]
fn documents_changed_for_another_reason_do_not_hide_the_estimate() {
    let sections = |word: &str| -> Vec<String> { vec![para(word, 100); 60] };
    let md: String = sections("alpaca")
        .iter()
        .map(|body| format!("## A\n\n{body}\n\n"))
        .collect();
    let txt = vec![para("bittern", 1498); 20].join("\n\n");
    let files = [
        ("a-old.md", md.as_str()),
        ("b.txt", txt.as_str()),
        ("c.txt", txt.as_str()),
        ("d.txt", txt.as_str()),
    ];
    let fx = fixture("groove-f70-estimate-other", &files, TXT);
    index_stderr(&fx);
    let old = sections("dormouse");
    let rows: Vec<(Option<&str>, Option<u8>, &str)> = old
        .iter()
        .map(|body| (Some("A"), Some(2), body.as_str()))
        .collect();
    write_old_rows(&fx, "a-old.md", md.as_bytes(), &rows);
    for rel in ["b.txt", "c.txt", "d.txt"] {
        write_old_rows(&fx, rel, txt.as_bytes(), &[(None, None, &txt)]);
    }
    delete_meta(&fx, TXT_KEY);
    delete_meta(&fx, MD_KEY);

    let stderr = index_stderr(&fx);
    let line = "Re-embedding about 60 pieces: estimated ";
    assert_eq!(stderr.matches(line).count(), 1, "{stderr}");
    let first = stderr.find("  indexed: a-old.md (60 chunks)");
    assert!(
        first.is_some() && first < stderr.find(line),
        "premise: the 60 chunks were embedded before the first piece of a pass:\n{stderr}"
    );
}

// feature-70 with a real model: the mock's vectors say nothing about what a text means.

/// The one paragraph of its file that is not about a harbour, and the only one with "propolis".
const BEES: &str = "Bees close every draught in the hive with propolis, a brown glue they make from the resin of poplar buds. By August the keeper needs a steel tool to prise the frames apart, because the lid, the bars and the walls have become one piece. She works with a smoker in one hand, lifts each comb to the light, and looks for eggs, for capped brood and for the queen among her workers. A good comb is heavy with nectar at the top and has pollen in a ring around the brood. A weak one is light, smells sour and has mites on the drones. What she scrapes off the bars goes into a jar, since a tincture of it sells for more than the wax does. Then the lid goes back on, and by the next morning the bees have sealed it again.";

/// The `n`th paragraph about a harbour, worded unlike its neighbours: 1,080 characters.
fn harbour(n: usize) -> String {
    const WHO: [&str; 7] = [
        "The night clerk",
        "A crane driver",
        "The customs officer",
        "The insurance agent",
        "A forklift mechanic",
        "The shift supervisor",
        "The freight broker",
    ];
    const DID: [&str; 5] = [
        "checked",
        "signed for",
        "argued about",
        "wrote off",
        "entered in the ledger",
    ];
    const WHAT: [&str; 11] = [
        "forty pallets of roof tiles",
        "a container of bicycle parts",
        "the overdue invoice for steel pipe",
        "two crates of printer paper",
        "the weight of a coal barge",
        "a shipment of office chairs",
        "the missing seal on a trailer",
        "nine drums of floor paint",
        "the fuel bill for the tugs",
        "a late train of timber",
        "the repair of the north crane",
    ];
    const WHEN: [&str; 13] = [
        "before the tide turned",
        "during the strike",
        "after the audit",
        "on the last day of the quarter",
        "while the gate was shut",
        "at the start of the shift",
        "in heavy rain",
        "with a pencil",
        "for the third time that week",
        "over the radio",
        "without asking the office",
        "as the ferry came in",
        "under the new tariff",
    ];
    let sentences: Vec<String> = (20 * n..20 * (n + 1))
        .map(|i| {
            let (who, did) = (WHO[i % 7], DID[i % 5]);
            format!("{who} {did} {} {}.", WHAT[i % 11], WHEN[i % 13])
        })
        .collect();
    para(&sentences.join(" "), 1080)
}

/// feature-70 T2-10: a paragraph in the middle of a `.txt` of about 2 MiB is found by a word only
/// it has, and by what it is about in words the file does not have, which only the vectors can
/// answer. As one chunk, the file had one vector, made of its first 512 tokens.
///
/// A text this long is cut into pieces of up to 12,000 characters, and the model reads the first
/// 512 tokens of each. So the paragraph has to begin a piece for its meaning to count: eleven of
/// the others fill one, and it comes after a multiple of eleven.
#[test]
#[ignore = "requires embedding model download"]
fn a_split_txt_is_found_by_a_paragraph_deep_inside_bge_small() {
    let mut paragraphs: Vec<String> = (0..1940).map(harbour).collect();
    paragraphs[11 * 88] = BEES.to_string();
    let text = paragraphs.join("\n\n");
    let layout = TempKbLayout::new("groove-f70-bge-small");
    layout.write("harbour.txt", &text);
    let config = layout.root().join("groove.toml");
    std::fs::write(&config, format!("model = \"bge-small-en-v1.5\"\n{TXT}"))
        .expect("write groove.toml");
    let groove = || {
        let mut cmd = Command::new(grooveseek_bin());
        cmd.arg("--config").arg(&config);
        cmd
    };

    let out = groove()
        .args(["index", "--kb-path"])
        .arg(layout.kb())
        .output()
        .expect("spawn groove index");
    assert!(out.status.success(), "{}", stderr_of(&out));
    let chunks = run_status_count(groove(), layout.kb(), "Chunks:");
    println!("{} bytes, {chunks} chunks: {}", text.len(), done_line(&out));
    assert!((2..=512).contains(&chunks), "{chunks} chunks");

    let search = |query| search_json(groove(), layout.kb(), query, &["--limit", "5"]);
    let hits = search("propolis");
    let first = hits["results"][0]["content"].as_str().expect("a hit");
    assert!(first.contains("propolis"), "{first}");
    assert!(first.len() < text.len(), "the hit is the whole file");
    assert!(
        first.starts_with(BEES),
        "premise: the paragraph begins its piece"
    );

    let meaning = "honeybee colony health";
    let lower = text.to_lowercase();
    assert!(
        !meaning.split(' ').any(|word| lower.contains(word)),
        "premise: full-text search has nothing to match"
    );
    let hits = search(meaning);
    let results = hits["results"].as_array().expect("results");
    let rank = results.iter().position(|hit| hit["content"] == first);
    println!("rank for its meaning, from 0: {rank:?}");
    let starts: Vec<String> = results
        .iter()
        .filter_map(|hit| hit["content"].as_str())
        .map(|content| content.chars().take(60).collect())
        .collect();
    assert!(
        rank.is_some(),
        "not among the hits for its meaning: {starts:#?}"
    );
}

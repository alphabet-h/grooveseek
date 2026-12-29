//! feature-70: long text cut at its paragraphs through `groove index`, and the one-time re-read
//! that catches up an index written before the cut, under a key of its own per format
//! (`txt_chunk_policy`), beside the `.docx` and `.pptx` ones (ADR-0029).
//!
//! Each test drives a knowledge base against the mock endpoint of [`crate::common::embed_cli`],
//! so nothing downloads a model. An index an older version wrote is made by indexing with this
//! one and then writing each document back as the single chunk that version made of it. The small
//! helpers that read the index are repeated from `tests/index_pptx_table_policy.rs`, where they
//! are private.

mod common;

use common::embed_cli::{DIM, Fixture, REJECT_MARKER, fixture, rejects_marker, stderr_of};
use common::embed_mock::{DOC_MODEL, assert_dir_empty, openai_config_toml};
use common::in_process::{open_in_process, run_in_hermetic_child};
use grooveseek::config::Config;
use grooveseek::db::{ContextMode, Database};
use grooveseek::indexer::progress::{
    CancelToken, ProgressCallback, ProgressEvent, ProgressMode, ProgressReporter,
};
use grooveseek::indexer::{IndexResult, load_declared_schema, rebuild_index};
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};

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

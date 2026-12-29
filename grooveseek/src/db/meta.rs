//! Index-level metadata, statistics, and whole-index maintenance for
//! [`Database`].
//!
//! Three things that are separate concerns but share one property: they are
//! about the index as a whole rather than about any one document. Reading and
//! writing `index_meta` (embedding model, dimension, context mode, the tags
//! parse-failure counter), counting what is stored, and the operations that
//! rewrite or relabel the whole index — `backfill_fts`, `backfill_quality`,
//! [`crate::db::Database::reset_for_model`], the renames.
//!
//! [`crate::db::Database::reset_for_model`] is the sharpest of these: six
//! writes (four DELETEs, the `vec_chunks` rebuild, the `index_meta` update)
//! that have to land as one transaction, because a partial failure leaves a
//! state no re-run repairs — documents present with no chunks, or
//! `vec_chunks` at a new dimension while `index_meta` still names the old
//! model.
//!
//! Split out of `db.rs` in AU-25 (PR-4), completing the item. The methods are
//! byte-identical and keep their visibility.

use super::*;
use std::collections::BTreeMap;

/// What makes an indexed document a source file, for everyone who has to agree about that.
///
/// A chunk whose line numbers a parser recorded. `documents.tags` cannot answer it — that
/// column is frontmatter, so a note can call itself `code` — while `chunks.start_line` comes
/// from a parser's own account of where a chunk sat in its file, which no document can ask
/// for. Today only the code parser fills it in; a prose parser leaves it NULL.
///
/// Held as one string because two callers need it in different shapes — the list and the
/// existence check — and a copy of a predicate is a copy of a decision. It is a literal from
/// this module, so composing it with `format!` carries no caller input.
const SOURCE_FILE_PREDICATE: &str =
    "EXISTS (SELECT 1 FROM chunks c WHERE c.document_id = d.id AND c.start_line IS NOT NULL)";

/// The query behind [`Database::source_files_with_blank_chunks`], held apart so a test can
/// read its plan.
///
/// Driven from the blank rows, so the partial index `idx_chunks_blank` answers it and a
/// clean index costs nothing to ask -- not from the documents, which would walk every one.
/// `content = ''` has to match the index's own predicate word for word for SQLite to use it.
pub(super) fn blank_source_chunks_sql() -> String {
    format!(
        "SELECT DISTINCT d.path FROM chunks b JOIN documents d ON d.id = b.document_id \
         WHERE b.content = '' AND {SOURCE_FILE_PREDICATE} \
         ORDER BY d.path"
    )
}

/// What one [`Database::backfill_quality`] pass did.
///
/// Two numbers rather than one because they answer different questions and only the first is
/// arithmetic. [`Self::updated`] is how many rows were written; [`Self::newly_visible`] is how many of those
/// crossed the default quality cutoff from below, which is the only part a person needs to be
/// told about, and the part that has to be checkable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QualityBackfill {
    /// Rows whose `quality_score` was rewritten.
    pub updated: u32,
    /// Rows that were below [`crate::quality::DEFAULT_QUALITY_THRESHOLD`] and are now at or
    /// above it — chunks a default search did not return before and does now.
    pub newly_visible: u32,
}

impl Database {
    /// List all indexed topics grouped by (category, topic).
    ///
    /// [`TopicInfo::children`] is built here rather than by a second query:
    /// the paths of a group's documents come back with the group, and
    /// [`segment_tree`] turns them into the tree.
    pub fn list_topics(&self) -> Result<Vec<TopicInfo>> {
        // タイトルは json_group_array で集めて JSON 配列として受ける。
        // 旧実装は GROUP_CONCAT(title, '||') + split を使っていたが、
        // タイトル中に "||" を含む doc が紛れると誤分割していた。
        let sql = "
            SELECT category, topic,
                   COUNT(*) AS file_count,
                   MAX(last_indexed) AS last_updated,
                   json_group_array(title) AS titles_json,
                   json_group_array(path) AS paths_json
            FROM documents
            GROUP BY category, topic
            ORDER BY category, topic
        ";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map([], |row| {
            let titles_json: Option<String> = row.get(4)?;
            let titles: Vec<String> = titles_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<Option<String>>>(s).ok())
                .map(|v| v.into_iter().flatten().collect())
                .unwrap_or_default();
            // `documents.path` is `TEXT UNIQUE NOT NULL`, so unlike the titles
            // above there is no NULL to flatten away. The parse cannot fail in
            // practice either -- `json_group_array` emits structurally valid
            // JSON and every element is a non-NULL string -- so the fallback to
            // an empty tree is unreachable, and is written the same way as the
            // titles line above rather than as an error path of its own.
            let paths_json: Option<String> = row.get(5)?;
            let paths: Vec<String> = paths_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                .unwrap_or_default();
            Ok(TopicInfo {
                category: row.get(0)?,
                topic: row.get(1)?,
                file_count: row.get(2)?,
                last_updated: row.get(3)?,
                titles,
                children: segment_tree(paths.iter().map(String::as_str)),
            })
        })?;
        rows.into_iter()
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// Total number of indexed documents.
    pub fn document_count(&self) -> Result<u32> {
        let count: u32 = self
            .conn
            .query_row("SELECT COUNT(*) FROM documents", [], |row| row.get(0))?;
        Ok(count)
    }

    /// Total number of chunks across all documents.
    pub fn chunk_count(&self) -> Result<u32> {
        let count: u32 = self
            .conn
            .query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))?;
        Ok(count)
    }

    /// context (contextual retrieval, feature-46) が実際に入っている chunk 数。
    ///
    /// `groove tune` が「`bm25_context_weight` 軸をこの KB で測定できるか」を
    /// 判定するために使う (feature-47)。`[contextual]` を有効化せずに index した
    /// KB では列が全て NULL / 空になり、context 重みを振っても bm25 スコアが
    /// 1 bit も動かない = 掃引結果が「効かない」ではなく「測れていない」。
    pub(crate) fn count_chunks_with_context(&self) -> Result<u32> {
        let count: u32 = self.conn.query_row(
            "SELECT COUNT(*) FROM chunks WHERE context_text IS NOT NULL AND context_text != ''",
            [],
            |row| row.get(0),
        )?;
        Ok(count)
    }

    /// Read `(model, dim)` from `index_meta`. Returns `None` if either key is
    /// missing or malformed (treated as "no meta recorded yet").
    pub fn read_embedding_meta(&self) -> Result<Option<(String, u32)>> {
        use rusqlite::OptionalExtension;
        let model: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'embedding_model'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let dim_raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'embedding_dim'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        match (model, dim_raw) {
            (Some(m), Some(d)) => match d.parse::<u32>() {
                Ok(dim) => Ok(Some((m, dim))),
                Err(_) => Ok(None),
            },
            _ => Ok(None),
        }
    }

    /// Insert or replace the `(embedding_model, embedding_dim)` entries in
    /// `index_meta`.
    pub fn write_embedding_meta(&self, model: &str, dim: u32) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('embedding_model', ?1)",
            params![model],
        )?;
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('embedding_dim', ?1)",
            params![dim.to_string()],
        )?;
        Ok(())
    }

    /// `index_meta.context_mode` を読む。key 不在 / 未知値は `None` (= grandfather 判定へ)。
    pub fn read_context_mode(&self) -> Result<Option<ContextMode>> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'context_mode'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw.as_deref().and_then(ContextMode::from_str_opt))
    }

    /// `index_meta.context_mode` を記録する (INSERT OR REPLACE)。
    pub fn write_context_mode(&self, mode: ContextMode) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('context_mode', ?1)",
            params![mode.as_str()],
        )?;
        Ok(())
    }

    /// (feature-56) `index_meta.code_max_chunk_chars` を読む。key 不在 / 非数値は `None`。
    ///
    /// Unlike the model and the context mode, this does not describe the embedding space —
    /// it describes where chunks were cut. Recording it is what lets an index notice that the
    /// setting has moved since the chunks in it were made.
    pub fn read_code_max_chunk_chars(&self) -> Result<Option<usize>> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'code_max_chunk_chars'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw.as_deref().and_then(|s| s.parse::<usize>().ok()))
    }

    /// (feature-56) `index_meta.code_max_chunk_chars` を記録する (INSERT OR REPLACE)。
    pub fn write_code_max_chunk_chars(&self, chars: usize) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('code_max_chunk_chars', ?1)",
            params![chars.to_string()],
        )?;
        Ok(())
    }

    /// `index_meta.code_chunk_policy` を読む。key 不在は `None`。
    ///
    /// 不在は「その索引が、chunk 数の上限に当たったファイルをどう扱ったか分からない」の意
    /// (ADR-0017)。v1.6.0 より前に書かれた索引は全部この状態から始まり、そこにあるコード
    /// 文書は**末尾を切り捨てられている可能性がある** — hash が一致するファイルは二度と
    /// parser に届かないので、`--force` 無しでは判別も修復もできない。
    pub fn read_code_chunk_policy(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'code_chunk_policy'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// `index_meta.code_chunk_policy` を記録する (INSERT OR REPLACE)。
    pub fn write_code_chunk_policy(&self, policy: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('code_chunk_policy', ?1)",
            params![policy],
        )?;
        Ok(())
    }

    /// `index_meta.frontmatter_policy` を読む (#251)。未記録なら `None` =
    /// この index の unchanged な Markdown は、frontmatter の parse 失敗を
    /// tag として書く版でまだ一度も見られていない。
    pub fn read_frontmatter_policy(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'frontmatter_policy'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// `index_meta.frontmatter_policy` を記録する (INSERT OR REPLACE、#251)。
    pub fn write_frontmatter_policy(&self, policy: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('frontmatter_policy', ?1)",
            params![policy],
        )?;
        Ok(())
    }

    /// `index_meta.docx_heading_policy` (feature-62): the docx heading rule every `.docx` row
    /// of this index was settled under ([`crate::indexer::rebuild_index`]). `None` = never
    /// recorded, which is every index written before `.docx` headings were read from
    /// `word/styles.xml`.
    pub fn read_docx_heading_policy(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'docx_heading_policy'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Records `index_meta.docx_heading_policy` (feature-62), replacing any value already
    /// there (INSERT OR REPLACE).
    pub fn write_docx_heading_policy(&self, policy: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('docx_heading_policy', ?1)",
            params![policy],
        )?;
        Ok(())
    }

    /// `index_meta.docx_section_policy` (feature-63): how the `.docx` sections of this index
    /// were assembled, recorded beside `docx_heading_policy` by
    /// [`crate::indexer::rebuild_index`]. `None` = never recorded, which is every index written
    /// before a `.docx` heading with no body text was folded into the next section.
    pub fn read_docx_section_policy(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'docx_section_policy'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Records `index_meta.docx_section_policy` (feature-63), replacing any value already
    /// there (INSERT OR REPLACE).
    pub fn write_docx_section_policy(&self, policy: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('docx_section_policy', ?1)",
            params![policy],
        )?;
        Ok(())
    }

    /// `index_meta.docx_table_policy` (feature-64): how the `.docx` tables of this index were
    /// written, recorded beside `docx_section_policy` by [`crate::indexer::rebuild_index`].
    /// `None` = never recorded, which is every index written before each table row became one
    /// line with its cells separated by tabs.
    pub fn read_docx_table_policy(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'docx_table_policy'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Records `index_meta.docx_table_policy` (feature-64), replacing any value already
    /// there (INSERT OR REPLACE).
    pub fn write_docx_table_policy(&self, policy: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('docx_table_policy', ?1)",
            params![policy],
        )?;
        Ok(())
    }

    /// `index_meta.pptx_table_break_policy` (feature-65): how the `.pptx` tables and line breaks
    /// of this index were written, recorded by [`crate::indexer::rebuild_index`] after the
    /// `.docx` keys. `None` = never recorded, which is every index written before each table
    /// row became one line and `<a:br>` a line break.
    pub fn read_pptx_table_break_policy(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'pptx_table_break_policy'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Records `index_meta.pptx_table_break_policy` (feature-65), replacing any value already
    /// there (INSERT OR REPLACE).
    pub fn write_pptx_table_break_policy(&self, policy: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('pptx_table_break_policy', ?1)",
            params![policy],
        )?;
        Ok(())
    }

    /// `index_meta.docx_table_rows_policy` (feature-66): whether the `.docx` chunks of this index
    /// carry their table rows (`chunks.table_rows`), recorded by
    /// [`crate::indexer::rebuild_index`] after the other `.docx` keys. `None` = never recorded,
    /// which is every index written before the column.
    pub fn read_docx_table_rows_policy(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'docx_table_rows_policy'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Records `index_meta.docx_table_rows_policy` (feature-66), replacing any value already
    /// there (INSERT OR REPLACE).
    pub fn write_docx_table_rows_policy(&self, policy: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('docx_table_rows_policy', ?1)",
            params![policy],
        )?;
        Ok(())
    }

    /// `index_meta.pptx_table_rows_policy` (feature-66): whether the `.pptx` chunks of this index
    /// carry their table rows (`chunks.table_rows`), recorded by
    /// [`crate::indexer::rebuild_index`] after `pptx_table_break_policy`. `None` = never
    /// recorded, which is every index written before the column.
    pub fn read_pptx_table_rows_policy(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'pptx_table_rows_policy'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Records `index_meta.pptx_table_rows_policy` (feature-66), replacing any value already
    /// there (INSERT OR REPLACE).
    pub fn write_pptx_table_rows_policy(&self, policy: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('pptx_table_rows_policy', ?1)",
            params![policy],
        )?;
        Ok(())
    }

    /// `index_meta.txt_chunk_policy` (feature-70): how the `.txt` files of this index were cut
    /// into chunks, recorded by [`crate::indexer::rebuild_index`] after the `.pptx` keys. `None` =
    /// never recorded, which is every index written while a `.txt` file was one chunk.
    pub fn read_txt_chunk_policy(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'txt_chunk_policy'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Records `index_meta.txt_chunk_policy` (feature-70), replacing any value already there
    /// (INSERT OR REPLACE).
    pub fn write_txt_chunk_policy(&self, policy: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('txt_chunk_policy', ?1)",
            params![policy],
        )?;
        Ok(())
    }

    /// `index_meta.md_chunk_policy` (feature-70): how the long sections of the Markdown files of
    /// this index were cut into chunks. `None` = never recorded, which is every index written
    /// while a section was one chunk at any length.
    pub fn read_md_chunk_policy(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'md_chunk_policy'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Records `index_meta.md_chunk_policy` (feature-70), replacing any value already there
    /// (INSERT OR REPLACE).
    pub fn write_md_chunk_policy(&self, policy: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('md_chunk_policy', ?1)",
            params![policy],
        )?;
        Ok(())
    }

    /// `index_meta.declared_fields` (feature-58): the sorted JSON array of key
    /// names `groove-schema.toml` declared when the index was last completed.
    /// `None` = never recorded, which is every index written before 1.9.0.
    /// [`crate::indexer::rebuild_index`] compares it with the schema it reads
    /// and, on a difference, reads every unchanged Markdown document's
    /// frontmatter again so `document_fields` follows the schema.
    pub fn read_declared_fields(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'declared_fields'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Record `index_meta.declared_fields` (INSERT OR REPLACE, feature-58).
    pub fn write_declared_fields(&self, json: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('declared_fields', ?1)",
            params![json],
        )?;
        Ok(())
    }

    /// Delete `index_meta.declared_fields`, leaving it absent (codex P2 round 3 on PR #291).
    ///
    /// [`crate::indexer::rebuild_index`] calls this right after it decides a declared-field
    /// refresh will run (or `force`, which rewrites every document anyway), before the loop
    /// that writes `document_fields` rows starts. An interrupted pass -- the process dies after
    /// committing some documents' rows but before the end-of-run [`Database::write_declared_fields`]
    /// -- must leave the generation key absent, not the value it had before the refresh began:
    /// restoring the *old* schema afterward would otherwise compare stored-old == declared-old,
    /// skip the refresh, and leave the newer rows in place indefinitely. Absent is safe in both
    /// directions once [`Database::document_fields_is_empty`] backs the empty-set shortcut
    /// (codex P2 round 2): a genuinely fresh index reads as "nothing to refresh", and an
    /// interrupted one reads as "refresh again".
    pub fn clear_declared_fields(&self) -> Result<()> {
        self.conn
            .execute("DELETE FROM index_meta WHERE key = 'declared_fields'", [])?;
        Ok(())
    }

    /// `index_meta.declared_fields_pass`: the token of the refresh pass that is
    /// currently running, written by [`crate::indexer::rebuild_index`] together with
    /// [`Database::clear_declared_fields`] and removed when the pass finishes (codex P2
    /// round 12 on PR #291). `None` = no pass has the generation cleared right now.
    ///
    /// Why a token and not a flag: a watcher in **another process** (the server's,
    /// while `groove index` runs) can write a document after this pass already
    /// processed it and before the pass records the generation. That document's
    /// `document_fields` rows are then whatever the *previous* generation left, under a
    /// hash the pass will consider current. The watcher cannot replace the rows (it
    /// does not know the set -- `indexer.rs`'s private `declared_fields_recorded`
    /// returns `None`), so it
    /// records instead that it wrote *during* this pass: [`Database::mark_declared_fields_dirty`]
    /// stores the token it read here, and the pass, on finishing, keeps the generation
    /// pending when the stored token is its own. A write that happened under an older,
    /// interrupted pass carries that pass's token and is ignored -- the refresh this pass
    /// just ran rewrote every document's rows anyway.
    pub fn read_declared_fields_pass(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'declared_fields_pass'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Record the token of the refresh pass that starts now (see
    /// [`Database::read_declared_fields_pass`]).
    pub fn write_declared_fields_pass(&self, token: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('declared_fields_pass', ?1)",
            params![token],
        )?;
        Ok(())
    }

    /// A watcher path wrote a document while the generation was pending: remember the
    /// pass token it saw, so that pass keeps the generation pending when it finishes
    /// (see [`Database::read_declared_fields_pass`]). Without a running pass there is
    /// no token to remember, and nothing to do -- the next refresh rewrites every row.
    pub fn mark_declared_fields_dirty(&self) -> Result<()> {
        if let Some(token) = self.read_declared_fields_pass()? {
            self.conn.execute(
                "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('declared_fields_dirty', ?1)",
                params![token],
            )?;
        }
        Ok(())
    }

    /// The pass token a watcher write recorded (see [`Database::mark_declared_fields_dirty`]).
    pub fn read_declared_fields_dirty(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'declared_fields_dirty'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The three values a diagnosis of the declared-field set needs, read in **one
    /// statement** so they describe one moment (D-19; local Codex on the doctor
    /// branch, round 1).
    ///
    /// Read as three separate statements, a `groove index` run in another process can
    /// finish between them: [`crate::doctor`] would pair the generation key it read *before*
    /// the run recorded (absent) with the pass token it read *after* the run cleared
    /// it (also absent) and report `declared-fields-pending` for an index that is
    /// recorded and clean -- exit 1 in a CI gate, over a state that never existed.
    /// A single `SELECT` is one implicit read transaction, so the key, the token and
    /// the row count come from the same snapshot whatever a writer does around it.
    /// [`Database::read_declared_fields`] and the other single-key readers stay for
    /// the indexer, which holds its own transaction where the pairing matters.
    pub fn declared_fields_snapshot(&self) -> Result<DeclaredFieldsSnapshot> {
        let (recorded, pass_open, rows): (Option<String>, bool, i64) = self.conn.query_row(
            "SELECT \
               (SELECT value FROM index_meta WHERE key = 'declared_fields'), \
               (SELECT value FROM index_meta WHERE key = 'declared_fields_pass') IS NOT NULL, \
               (SELECT count(*) FROM document_fields)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        Ok(DeclaredFieldsSnapshot {
            recorded,
            pass_open,
            rows: u64::try_from(rows).unwrap_or(0),
        })
    }

    /// Remove the pass token and the dirty mark together: a pass is over, whether it
    /// recorded the generation or left it pending.
    pub fn clear_declared_fields_pass(&self) -> Result<()> {
        self.conn.execute(
            "DELETE FROM index_meta WHERE key IN ('declared_fields_pass', 'declared_fields_dirty')",
            [],
        )?;
        Ok(())
    }

    /// 指定 path の documents.title を読む (E-8 の title 変更検知用)。
    /// 未 index / title NULL は `None`。Task 2.7 の frontmatter-only skip title gate で消費される。
    pub fn get_document_title(&self, path: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        let title: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT title FROM documents WHERE path = ?1",
                params![path],
                |row| row.get(0),
            )
            .optional()?;
        Ok(title.flatten())
    }

    /// `index_meta` から `tags_parse_failures` key を read する (F-63)。
    /// 値が無い / `u64::from_str` に失敗する malformed 値は `None` 扱い
    /// (= 起動時 restore で 0 にフォールバック)。
    fn read_tags_parse_failure_count(&self) -> Result<Option<u64>> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'tags_parse_failures'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw.and_then(|s| s.parse::<u64>().ok()))
    }

    /// `documents.tags` 列 (JSON 文字列) を `Vec<String>` に展開する。
    /// NULL / 空文字は空 Vec、不正 JSON は `Err` (中身は parse 失敗の理由)。
    ///
    /// **副作用が無いのがこの関数の役目。** どの caller も列の読み方をここに 1 本化する
    /// ため、「何を tags と認めるか」「壊れた値をどう畳むか」が経路ごとに分岐しない
    /// (codex P1 round 1)。カウンタと warning を足したい caller は
    /// [`Self::parse_tags_json_recording`] を、要らない caller (= 診断) は本関数を直接呼ぶ。
    pub(crate) fn decode_tags_json(json: Option<String>) -> serde_json::Result<Vec<String>> {
        match json {
            Some(s) if !s.is_empty() => serde_json::from_str(&s),
            _ => Ok(Vec::new()),
        }
    }

    /// [`Self::decode_tags_json`] に「失敗を数える」だけを足したもの。
    /// 不正 JSON 時は `tags_parse_failures` カウンタを atomic increment し、
    /// `tracing::warn!` も併発する (F-63: silent fail-open 可視化)。
    pub(crate) fn parse_tags_json_recording(&self, json: Option<String>) -> Vec<String> {
        match Self::decode_tags_json(json) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "malformed documents.tags JSON, treating as empty");
                self.tags_parse_failures.fetch_add(1, Ordering::Relaxed);
                Vec::new()
            }
        }
    }

    /// 現在の `tags_parse_failures` cumulative 値を返す (F-63、`groove status` 表示用)。
    ///
    /// `index_meta` の永続値 (= 過去 session までの累計) と本 session の AtomicU64
    /// delta (= 本 session 中に増えた失敗数) を合算する。codex P2 fix:
    /// **AtomicU64 は session-local delta** として持つ設計で、multi-instance で
    /// 同 SQLite file を開いた場合の last-writer-wins を回避する。
    ///
    /// DB read が失敗した場合 (= I/O エラー / schema 不整合等) は session delta だけを
    /// 返す best-effort 表示。`groove status` は人間向け診断なので panic より degrade。
    pub fn tags_parse_failure_count(&self) -> u64 {
        let persisted = self
            .read_tags_parse_failure_count()
            .ok()
            .flatten()
            .unwrap_or(0);
        let delta = self.tags_parse_failures.load(Ordering::Relaxed);
        persisted.saturating_add(delta)
    }

    /// Verify the runtime `(model, dim)` matches the values recorded in
    /// `index_meta`.
    ///
    /// * Empty meta + empty DB → record current values (fresh DB).
    /// * Empty meta + non-empty DB → migrate a legacy DB by recording
    ///   the current values, with a one-time log message.
    /// * Matching meta → no-op.
    /// * Mismatching meta → return an actionable error.
    pub fn verify_embedding_meta(&self, model: &str, dim: u32) -> Result<()> {
        match self.read_embedding_meta()? {
            None => {
                if self.chunk_count()? > 0 {
                    eprintln!(
                        "Migrating pre-meta index: recording ({model}, {dim}) into index_meta"
                    );
                }
                self.write_embedding_meta(model, dim)?;
                self.ensure_vec_chunks_table(dim)
            }
            Some((db_model, db_dim)) if db_model == model && db_dim == dim => {
                // init 時に meta が無くて vec_chunks を作れなかったケースをここで補う。
                self.ensure_vec_chunks_table(dim)
            }
            Some((db_model, db_dim)) => {
                let rebuild = if crate::embedder::ModelChoice::from_model_id(model).is_ok() {
                    format!(
                        "Run `groove index --kb-path <path> --force --model {model}` to rebuild the index"
                    )
                } else {
                    "Run `groove --config <cfg> index --kb-path <path> --force` with the current embedding configuration to rebuild the index".to_string()
                };
                anyhow::bail!(
                    "embedding model mismatch.\n  \
                     DB was indexed with: {db_model} ({db_dim} dim)\n  \
                     Current runtime:     {model} ({dim} dim)\n\n\
                     {rebuild}, or switch back to the previous provider/model."
                )
            }
        }
    }

    /// FTS に未登録の `chunks` を拾って `fts_chunks` に埋め直す。
    /// 主に legacy DB のマイグレーション経路で呼ばれる。
    /// 埋め込み再計算は行わないので高速 (既存 content を INSERT するだけ)。
    pub fn backfill_fts(&self) -> Result<u32> {
        let sql = "
            SELECT id, heading, context_text, content
            FROM chunks
            WHERE id NOT IN (SELECT rowid FROM fts_chunks)
        ";
        let mut stmt = self.conn.prepare(sql)?;
        let rows: Vec<(i64, Option<String>, Option<String>, String)> = stmt
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut count = 0u32;
        for (id, heading, context, content) in rows {
            self.conn.execute(
                "INSERT INTO fts_chunks (rowid, heading, context, content) VALUES (?1, ?2, ?3, ?4)",
                params![id, heading, context, content],
            )?;
            count += 1;
        }
        Ok(count)
    }

    /// 既存 `documents` 行の `size_bytes` を**上書き**する (feature-51)。
    ///
    /// 走査したパスについて **groove が最後に測った実サイズ**を書く。条件付きの
    /// 「NULL のときだけ埋める」版があったが、それでは *古い記録* を直せず、
    /// 「cap を超えて成長した」「元に戻って cap 内になった」の**どちらの向きにも**
    /// stale な行が残った (codex P2 round 4-5)。この列は「read がこのファイルを
    /// 返せるか」を答えるためにあるので、真は常に**最後の実測値**。
    ///
    /// **これが無いと新列は事実上埋まらない**点も引き継ぐ: `rebuild_index` は
    /// content hash が一致する文書を `SingleResult::Unchanged` で返し、
    /// `upsert_document` も `update_document_meta` も通らないので、既存 KB の
    /// 大多数は列が追加されたことに気付かないまま NULL で残る。
    ///
    /// 行が無い path は何も更新しない (未索引ファイル / 初回登録の前段)。
    pub fn record_document_sizes(&self, sizes: &[(&str, u64)]) -> Result<u32> {
        let mut stmt = self
            .conn
            .prepare("UPDATE documents SET size_bytes = ?2 WHERE path = ?1")?;
        let mut count = 0u32;
        for (path, size) in sizes {
            count += stmt.execute(params![path, *size as i64])? as u32;
        }
        Ok(count)
    }

    /// 記録済み `size_bytes` が `min_bytes` を **超える** document を
    /// `(path, size_bytes)` で返す (feature-51)。
    ///
    /// 呼び出し側は「read cap のうち最小のもの」を渡し、返ってきた短いリストに
    /// 拡張子ごとの cap を当てる。cap の分岐は SQL では表現できない一方、
    /// **cap を超え得る文書だけを Rust に上げれば済む**ので、全行を読む必要はない。
    /// 実測では参照 KB 666 件中 0 件が該当する。
    ///
    /// `size_bytes` が NULL の行は `>` が真にならないので**返らない** = 未記録の
    /// 文書は「大きすぎる」と判定されない。これは意図した fail open で、
    /// 移行直後に KB 全体が提示から消えるのを防ぐ。
    pub fn documents_larger_than(&self, min_bytes: u64) -> Result<Vec<(String, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT path, size_bytes FROM documents WHERE size_bytes > ?1 ORDER BY path",
        )?;
        let rows = stmt.query_map(params![min_bytes as i64], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64))
        })?;
        rows.into_iter()
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// `size_bytes` が未記録 (NULL) の document 数 (feature-51)。
    /// `groove doctor` が「1 回 index すれば埋まる」件数として報告する。
    pub fn documents_without_recorded_size(&self) -> Result<u32> {
        let count: u32 = self.conn.query_row(
            "SELECT COUNT(*) FROM documents WHERE size_bytes IS NULL",
            [],
            |row| row.get(0),
        )?;
        Ok(count)
    }

    // -- feature-51: `groove doctor` の整合性検査 -----------------------------
    //
    // 索引は 3 つのテーブルが 1 つの chunk について一致していることを前提に
    // 検索する: `chunks` が本文、`vec_chunks` が embedding、`fts_chunks` が
    // 全文検索行。**ずれても検索はエラーにならず、静かに取りこぼすだけ**なので、
    // 問える手段が要る。`backfill_fts` が存在すること自体が「fts 行の欠損は
    // 実際に起きる」の証拠で、これまでは full index を回すまで気付けなかった。

    /// 指定名のテーブル (仮想テーブルを含む) が存在するか。
    /// `vec_chunks` は embedding meta が書かれるまで作られないので、
    /// 検査の前に必ず確認する。
    fn has_table(&self, name: &str) -> Result<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )?;
        Ok(n > 0)
    }

    /// 1 本の検査 SQL を「全件数」と「先頭 `sample_limit` 件のラベル」で答える。
    ///
    /// `label_sql` は **本モジュール内のリテラルのみ**を渡す (呼び出し側の入力を
    /// 混ぜない) ので、`format!` による組み立てに injection の面は無い。
    fn scan(&self, label_sql: &str, sample_limit: usize) -> Result<IntegrityScan> {
        // rusqlite has no `FromSql for u64`; SQLite counts are i64 and never
        // negative, so the cast is the narrowing one it looks like.
        let count: i64 =
            self.conn
                .query_row(&format!("SELECT COUNT(*) FROM ({label_sql})"), [], |row| {
                    row.get(0)
                })?;
        let count = count as u64;
        if count == 0 {
            return Ok(IntegrityScan::default());
        }
        let mut stmt = self.conn.prepare(&format!("{label_sql} LIMIT ?1"))?;
        let samples = stmt
            .query_map(params![sample_limit as i64], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(IntegrityScan { count, samples })
    }

    /// `vec_chunks` テーブル自体が無いのに chunk が存在するか (feature-51)。
    ///
    /// この状態では**ベクトル検索が 1 件も返せない**が、下の 2 つの scan は
    /// 「走査対象が無い」= clean を返すしかない。テーブル欠損を独立した所見に
    /// しないと、FTS 行が揃っていれば `doctor` が "No issues found" と言って
    /// しまう (codex P1 round 1)。
    pub fn vector_table_missing_with_chunks(&self) -> Result<Option<u32>> {
        if self.has_table("vec_chunks")? {
            return Ok(None);
        }
        let chunks = self.chunk_count()?;
        Ok((chunks > 0).then_some(chunks))
    }

    /// 本文はあるが embedding が無い chunk。ベクトル検索から抜け落ちる。
    ///
    /// テーブルごと無い場合は 0 件を返す (走査できないため)。その状態は
    /// [`Self::vector_table_missing_with_chunks`] が別の所見として報告する。
    pub fn chunks_without_embedding(&self, sample_limit: usize) -> Result<IntegrityScan> {
        if !self.has_table("vec_chunks")? {
            return Ok(IntegrityScan::default());
        }
        self.scan(
            "SELECT d.path || ' #' || c.chunk_index
             FROM chunks c JOIN documents d ON d.id = c.document_id
             WHERE c.id NOT IN (SELECT chunk_id FROM vec_chunks)
             ORDER BY d.path, c.chunk_index",
            sample_limit,
        )
    }

    /// 対応する chunk が消えたのに残っている embedding。KNN が実体の無い
    /// chunk_id を返し、JOIN で落ちるので検索結果が黙って減る。
    pub fn embeddings_without_chunk(&self, sample_limit: usize) -> Result<IntegrityScan> {
        if !self.has_table("vec_chunks")? {
            return Ok(IntegrityScan::default());
        }
        self.scan(
            "SELECT 'vec_chunks chunk_id ' || chunk_id FROM vec_chunks
             WHERE chunk_id NOT IN (SELECT id FROM chunks)
             ORDER BY chunk_id",
            sample_limit,
        )
    }

    /// FTS 行が無い chunk。全文検索側からだけ見えなくなる
    /// (`backfill_fts` が次の index で補充する)。
    pub fn chunks_without_fts(&self, sample_limit: usize) -> Result<IntegrityScan> {
        self.scan(
            "SELECT d.path || ' #' || c.chunk_index
             FROM chunks c JOIN documents d ON d.id = c.document_id
             WHERE c.id NOT IN (SELECT rowid FROM fts_chunks)
             ORDER BY d.path, c.chunk_index",
            sample_limit,
        )
    }

    /// 対応する chunk が消えたのに残っている FTS 行。
    pub fn fts_without_chunk(&self, sample_limit: usize) -> Result<IntegrityScan> {
        self.scan(
            "SELECT 'fts_chunks rowid ' || rowid FROM fts_chunks
             WHERE rowid NOT IN (SELECT id FROM chunks)
             ORDER BY rowid",
            sample_limit,
        )
    }

    /// `document_id` に対応する `documents` 行が無い chunk (codex P2 round 6)。
    ///
    /// 外部キーは宣言してあるが、`PRAGMA foreign_keys` を切った別接続や破損で
    /// 実際に起き得る。**他のどの検査にも映らない**のが問題で、chunk 側の 2 つは
    /// `documents` を INNER JOIN するので、この chunk は走査対象から落ちる —
    /// vec / FTS 行が揃っていれば `doctor` は「異常なし」と言い、検索は
    /// document join で毎回この chunk を落とす。
    /// [`Self::documents_without_chunks`] のちょうど裏返し。
    pub fn chunks_without_document(&self, sample_limit: usize) -> Result<IntegrityScan> {
        self.scan(
            "SELECT 'chunk ' || c.id || ' (document_id ' || c.document_id || ')'
             FROM chunks c
             WHERE c.document_id NOT IN (SELECT id FROM documents)
             ORDER BY c.id",
            sample_limit,
        )
    }

    /// chunk を 1 つも持たない document。検索には決して出ない。
    pub fn documents_without_chunks(&self, sample_limit: usize) -> Result<IntegrityScan> {
        self.scan(
            "SELECT path FROM documents
             WHERE id NOT IN (SELECT DISTINCT document_id FROM chunks)
             ORDER BY path",
            sample_limit,
        )
    }

    /// Source files holding a chunk with no visible text, in path order (#326).
    ///
    /// A build before the fix could cut a piece of bare newlines off the end of a line-chunked
    /// file, and an unchanged file never reaches the parser again, so the row stays. The
    /// population is [`SOURCE_FILE_PREDICATE`], the one every source-file question uses.
    ///
    /// `content` is the column asked because it is the chunk's own text: the FTS `content`
    /// column is written from it and it is what a search returns. The embedded text is
    /// `context_text` plus this, so under [`crate::db::ContextMode::Static`] the vector of a blank chunk is
    /// the breadcrumb alone -- still a chunk that says nothing.
    ///
    /// `''` is exact, not an approximation: every code chunk, plugin grammars included, is
    /// built at one site in `parser/code/mod.rs` that `trim_end()`s it, and the one
    /// production INSERT stores it unchanged, so a whitespace-only piece is always stored
    /// empty.
    pub fn source_files_with_blank_chunks(&self, sample_limit: usize) -> Result<IntegrityScan> {
        self.scan(&blank_source_chunks_sql(), sample_limit)
    }

    /// legacy / 前回 index 済み DB のチャンクを [`crate::quality::chunk_quality_score`]
    /// で再計算して UPDATE する (冪等)。
    ///
    /// `binary_exts` = [`crate::parser::Parser::is_binary`] が true な parser の拡張子集合。document の path 拡張子が
    /// これに含まれれば [`crate::quality::QualityProfile::Binary`] で再計算し、
    /// length/structure penalty を免除する。これを怠ると初回 index で免除された
    /// binary chunk が 2 回目 backfill で penalty 転落する (§4.8 P0)。
    /// `symbol_kind` を持つ行は同じ理由で [`crate::quality::QualityProfile::Definition`]
    /// として扱う (AV-07)。
    ///
    /// 返すのが件数 1 つではなく [`QualityBackfill`] なのは、**警告が主張している数を
    /// テストから読めるようにするため**。この数は 2 度誤って数えた (短さだけで数えて
    /// 「隠れていた」と言った / force 実行中に force を勧めた) 場所で、tracing にしか
    /// 出ないと検査のしようがない。
    pub fn backfill_quality(&self, binary_exts: &[&str]) -> Result<QualityBackfill> {
        // 母集団は 2 つ:
        //
        // ① `quality_score = 1.0` の行 = 旧 DB の DEFAULT のまま。score != 1.0 の行は
        //    既に計算済みとみなす。
        // ② `symbol_kind IS NOT NULL` の行 = 定義単位チャンク。**score が入っていても
        //    拾う**: AV-07 より前の版が付けた 0.1 は当時の規則としては正しく、①だけでは
        //    永久に拾われない。`quality_score` 列を UPDATE するだけなので**再 embedding は
        //    不要**で、`--force` 再 index を案内するより安い。
        //
        // ★ ②を足したことで「拾う行は必ず 1.0」という前提が消えた。UPDATE の要否は
        //   **現在値との比較**で決めること — 「再計算結果が 1.0 なら不要」と書くと、
        //   0.1 から 1.0 へ戻る行 (= AV-07 が直したい行そのもの) だけが黙って落ちる。
        let sql = "SELECT c.id, c.heading, c.content, c.symbol_kind, c.quality_score, d.path
                   FROM chunks c JOIN documents d ON d.id = c.document_id
                   WHERE c.quality_score = 1.0 OR c.symbol_kind IS NOT NULL";
        let mut stmt = self.conn.prepare(sql)?;
        #[allow(clippy::type_complexity)]
        let rows: Vec<(i64, Option<String>, String, Option<String>, f32, String)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut updated = 0u32;
        let mut newly_visible = 0u32;
        for (id, heading, content, symbol_kind, current, path) in rows {
            let ext = std::path::Path::new(&path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            let is_binary = binary_exts.iter().any(|e| e.eq_ignore_ascii_case(ext));
            let is_definition = symbol_kind.is_some();
            let profile = crate::quality::QualityProfile::of(is_binary, is_definition);
            let score = crate::quality::chunk_quality_score(heading.as_deref(), &content, profile);
            if (score - current).abs() < f32::EPSILON {
                // 現在値と同じ → UPDATE 不要 (冪等性はここが担う)
                continue;
            }
            // 数えるのは「**実際に隠れていた**行が見えるようになった」場合だけ。短いだけ
            // では足りない: 改行を含む短い定義 (`fn f() {\n}` 等) は旧 Text profile でも
            // STRUCTURE 減点が立たず 0.4 で、既定 0.3 を**通っていた**。それを数えると、
            // 隠れていなかったものについて「隠れていた」と警告し、効かない `--force` を
            // 勧めることになる。
            //
            // 使えるのは既定しきい値だけ (設定はこの pass に届かない) なので、文言でも
            // 「既定の」と限定する。
            const HIDDEN: f32 = crate::quality::DEFAULT_QUALITY_THRESHOLD;
            if is_definition && current < HIDDEN && score >= HIDDEN {
                newly_visible += 1;
            }
            self.conn.execute(
                "UPDATE chunks SET quality_score = ?1 WHERE id = ?2",
                params![score, id],
            )?;
            updated += 1;
        }
        if newly_visible > 0 {
            // これらは検索に戻る側の変化なので黙って通さない。**このパスは既存チャンクを
            // 分類し直すだけで、chunker は通らない** — v1.4.0 より前に切られた index には、
            // 予算超過の定義を割った末尾片 (本文が閉じ括弧だけ) が残っていることがあり、
            // それも `symbol_kind` を持つので同じ免除に乗る。新しい chunker はそれを作らない
            // が、内容の変わっていないファイルは切り直されないので、消すには `--force` が要る。
            //
            // ASCII only: stderr goes to a console groove does not choose the code page of.
            tracing::warn!(
                "re-scored {newly_visible} definition chunk(s) from below the default quality \
                 cutoff to above it; if this index predates v1.4.0, some may be tails of a \
                 definition split across chunks - run `groove index --force` to re-chunk those \
                 files"
            );
        }
        Ok(QualityBackfill {
            updated,
            newly_visible,
        })
    }

    /// `threshold` 以上 / 未満のチャンク数を `(above, below)` で返す。
    /// `status` コマンドで「フィルタで N 件除外されている」を表示する用途。
    pub fn chunk_count_by_quality(&self, threshold: f32) -> Result<(u32, u32)> {
        let above: u32 = self.conn.query_row(
            "SELECT COUNT(*) FROM chunks WHERE quality_score >= ?1",
            params![threshold],
            |row| row.get(0),
        )?;
        let below: u32 = self.conn.query_row(
            "SELECT COUNT(*) FROM chunks WHERE quality_score < ?1",
            params![threshold],
            |row| row.get(0),
        )?;
        Ok((above, below))
    }

    /// `--force` 時の破壊的再初期化: `documents` / `chunks` / `vec_chunks`
    /// を全消ししてから新しい `(model, dim)` を記録する。`indexer::rebuild_index`
    /// が直後にすべての文書を再インデックスすることを前提とする。
    ///
    /// 6 つの書き込み (DELETE ×4 / vec_chunks 再生成 / index_meta 更新) は
    /// **1 つの transaction にまとめる**。途中で失敗ないし中断すると、
    /// 「documents は残っているのに chunks が空」「`vec_chunks` が新しい次元
    /// なのに `index_meta` は旧 model」といった、どの再実行経路でも自動修復
    /// されない状態が残るため。最悪なのは `recreate_vec_chunks` で DROP が
    /// 通って CREATE が落ちる場合で、`vec_chunks` が消えたまま何も代わりが
    /// 無くなる (dim が vec0 の上限 8192 を超えると実際に起きる)。
    ///
    /// 呼び出し側が既に transaction を張っている場合は自分では張らず、
    /// 親 transaction にそのまま参加する。SQLite は真のネスト transaction を
    /// 持たないため (`db-transaction-composition-pattern.md` 罠 1、
    /// `upsert_document` と同じ形)。
    ///
    /// (feature-58, local Codex on PR #291 after round 10) `index_meta.declared_fields`
    /// goes in the **same** transaction as the `document_fields` wipe. The key says
    /// "these rows were written under this declared set"; once the rows are gone that
    /// claim is false, and [`crate::indexer::rebuild_index`] only clears the key later, in
    /// its own commit. In the gap -- or for good, if the process dies between the two -- a
    /// search carrying `fields` / `fields_not` would read a recorded generation over
    /// an empty (then partially rebuilt) table and answer "no match" instead of the
    /// refusal the search legs exist to give (`refuse_field_filters_while_pending` in
    /// `db/search.rs`, the private check behind [`crate::db::FIELD_FILTERS_PENDING`]). Absent
    /// is the state [`crate::indexer::rebuild_index`] expects after `force` anyway (it clears the key on
    /// `force` itself), so this only moves the clear to where it is atomic with the
    /// wipe it belongs to.
    pub fn reset_for_model(&self, model: &str, dim: u32) -> Result<()> {
        let local_tx = self.begin_local_immediate()?;
        self.conn.execute_batch(
            "DELETE FROM fts_chunks; \
             DELETE FROM document_fields; \
             DELETE FROM index_meta WHERE key = 'declared_fields'; \
             DELETE FROM chunks; \
             DELETE FROM documents;",
        )?;
        self.recreate_vec_chunks(dim)?;
        self.write_embedding_meta(model, dim)?;
        // `?` で早期 return した場合は `local_tx` の Drop が ROLLBACK する。
        if let Some(tx) = local_tx {
            tx.commit()?;
        }
        Ok(())
    }

    /// Whether the index holds any source file at all.
    ///
    /// The same question [`Self::tags_of_documents_with_line_numbers`] answers, through the
    /// same predicate, but without building the list: `EXISTS` stops at the first document
    /// that qualifies. The caller that runs per indexed file needs that — on an index where
    /// the answer is yes, materialising and JSON-decoding every source document once per
    /// entry made the first run after an upgrade quadratic in the corpus (codex P1, round 6).
    pub fn has_documents_with_line_numbers(&self) -> Result<bool> {
        let found: i64 = self.conn.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM documents d WHERE {SOURCE_FILE_PREDICATE})"),
            [],
            |row| row.get(0),
        )?;
        Ok(found != 0)
    }

    /// The tags recorded beside every document that a parser gave line numbers to, in path
    /// order.
    ///
    /// The line numbers are the point of the restriction. `tags` is frontmatter — a Markdown
    /// note can declare `code` or `parse:too-deep` by hand, and a caller reading only tags
    /// would believe it — while `chunks.start_line` is written from a parser's own account of
    /// where in the file a chunk came from, which no document can ask for. Today the code
    /// parser is the only one that fills it in; a prose parser leaves it NULL.
    ///
    /// The column is decoded by [`Self::decode_tags_json`], the same reader search goes
    /// through, so the two cannot come to disagree about what counts as a tag. What it skips
    /// is the counting wrapper [`Self::parse_tags_json_recording`]: that one increments a
    /// number `groove status` reports and flushes to `index_meta` when the database closes,
    /// so a diagnostic calling it would move that number every time it ran.
    ///
    /// Which tags mean what is not decided here: this hands back the column and the caller
    /// applies its own rule to it, so the database layer does not have to learn what the code
    /// parser writes.
    pub fn tags_of_documents_with_line_numbers(&self) -> Result<Vec<(String, Vec<String>)>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT d.path, d.tags FROM documents d WHERE {SOURCE_FILE_PREDICATE} \
             ORDER BY d.path"
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (path, tags) = row?;
            out.push((path, Self::decode_tags_json(tags).unwrap_or_default()));
        }
        Ok(out)
    }

    /// Return every indexed document path.
    pub fn all_document_paths(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM documents ORDER BY path")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.into_iter()
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// `documents.path` と `content_hash` の全対応を取得する。
    /// File rename detection で、disk 側 hash と突き合わせて
    /// 「embedding 再利用 + path だけ UPDATE」判定に使う。
    pub fn all_path_hashes(&self) -> Result<HashMap<String, String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, content_hash FROM documents")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (p, h) = row?;
            out.insert(p, h);
        }
        Ok(out)
    }

    /// Every `documents.path` with its `id` and `content_hash`, read in one statement,
    /// so the three come from one snapshot. The `id` tells a row deleted and written
    /// again under the same path and hash apart from the row that was read.
    pub fn all_path_ids_hashes(&self) -> Result<PathIdHash> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, id, content_hash FROM documents")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut out = PathIdHash::new();
        for row in rows {
            let (p, id, h) = row?;
            out.insert(p, (id, h));
        }
        Ok(out)
    }

    /// index の状態を **1 回の読み取りとして** 取る (AU-71)。
    ///
    /// 返すのは `(documents, chunks, digest)`。
    ///
    /// ## なぜ 1 トランザクションなのか
    ///
    /// WAL では autocommit の文が**それぞれ別のスナップショット**を見る。
    /// `serve` の watcher が横で index している間に個別の COUNT を 3 回撃つと、
    /// documents は commit A、chunks は commit B の値を混ぜた
    /// **どの時点にも存在しなかった index** を記録し得る。
    /// DEFERRED tx で全部を同じスナップショットに揃える。
    ///
    /// ## なぜ chunk 本文を hash するのか
    ///
    /// `documents.content_hash` は**ファイルのバイト列**の hash なので、
    /// 「ソースは同じだが取り込まれ方が変わった」を捉えられない。
    /// 例: `exclude_headings` を別の見出しに変えて `--force` で貼り直すと、
    /// 索引される chunk は入れ替わるのに content_hash は全件不変で、
    /// chunk 数まで偶然一致すれば「変化なし」と報告してしまう。
    /// **検索されているのは source ではなく chunk** なので、chunk 側を測る。
    ///
    /// 完全ではない: frontmatter だけの変更は (off モードでは) chunk 本文に
    /// 出ないので digest が動かない。保証ではなく best-effort。
    ///
    /// **この digest の作り方を将来変えるなら、値に version を付けること。**
    /// 付けずに変えると、旧方式で記録された history と必ず食い違い、
    /// 実際には何も変わっていない run が 1 回だけ「corpus が変わった」と
    /// 報告される。今は初出なので比較対象が `None` しか無く問題にならない。
    pub fn corpus_snapshot(&self) -> Result<(u32, u32, String)> {
        use sha2::{Digest, Sha256};

        // 呼び出し側が既に read tx を開いているなら**それに乗る**。SQLite に
        // 真のネストトランザクションは無いので、ここで無条件に開くと
        // 「eval 全体を 1 スナップショットに固定する」呼び出し側の意図を壊す。
        // `storage.rs` の書き込み系と同じ `is_autocommit()` gate。
        let local_tx = if self.conn.is_autocommit() {
            Some(self.conn.unchecked_transaction()?)
        } else {
            None
        };
        let tx = &self.conn;
        let documents: u32 = tx.query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))?;
        let chunks: u32 = tx.query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))?;

        // ORDER BY を SQL 側に持たせる。ここで整列しないと行順が実行計画依存に
        // なり、同一 index に対して run ごとに違う digest が出る。
        let mut stmt = tx.prepare(
            "SELECT d.path, c.chunk_index, c.heading, c.content, c.context_text
             FROM chunks c
             JOIN documents d ON d.id = c.document_id
             ORDER BY d.path, c.chunk_index",
        )?;
        let mut rows = stmt.query([])?;
        // 逐次 update する。コーパス全体の本文を 1 本の String に積むと
        // 数十 MB を無駄に確保することになる。
        let mut hasher = Sha256::new();
        while let Some(row) = rows.next()? {
            let path: String = row.get(0)?;
            let index: i64 = row.get(1)?;
            let heading: Option<String> = row.get(2)?;
            let content: String = row.get(3)?;
            let context: Option<String> = row.get(4)?;
            // 各 field を **NULL 判別子 + 長さ前置**で流す。
            //
            // 区切り文字方式にしないのは、その文字がデータ側に現れた瞬間に
            // 境界が曖昧になるため。NUL も妥当な UTF-8 文字なので、
            // `(heading="a", content="\0b")` と `(heading="a\0", content="b")` が
            // 同じバイト列になってしまう (codex P3 round 2)。
            //
            // `None` を `""` に潰さないのは、それが**索引状態の実際の差**だから。
            // docx の空段落が Heading style と通常 style の間で変わると、
            // parser は `Some("")` と `None` を出し分ける。しかも
            // `eval::is_hit` は `(Some(_), None)` を false、
            // `(Some(""), Some(""))` を true にするので、**recall に出る差**
            // でありながら digest が動かない、という状態になっていた
            // (codex P3 round 3)。
            let index_str = index.to_string();
            for field in [
                Some(path.as_str()),
                Some(index_str.as_str()),
                heading.as_deref(),
                Some(content.as_str()),
                context.as_deref(),
            ] {
                match field {
                    None => hasher.update([0u8]),
                    Some(s) => {
                        hasher.update([1u8]);
                        hasher.update((s.len() as u64).to_le_bytes());
                        hasher.update(s.as_bytes());
                    }
                }
            }
        }
        let digest = format!("{:x}", hasher.finalize());
        drop(rows);
        drop(stmt);
        // 自分で開いた tx だけを畳む。呼び出し側の tx をここで閉じてはならない。
        // 読み取り専用なので commit も rollback も等価だが、明示して
        // 「書いていない」ことを読み手に示す。
        if let Some(tx) = local_tx {
            tx.rollback()?;
        }
        Ok((documents, chunks, digest))
    }

    /// 索引済みの検索対象テキストを `(path, text)` で 1 パス流す (feature-52)。
    ///
    /// `groove eval` の golden query 混入検出が、コーパス全体に対して逐語一致を
    /// 探すために使う。**照合規則そのものはここに持たない** — 何を「含む」と
    /// みなすか (正規化・最小長・件数の閾値) は `eval` 側の純粋関数が全部持ち、
    /// この関数は行を渡すだけにする。規則が db と eval に分かれると、query 側と
    /// 本文側で別々に育って静かに食い違う。
    ///
    /// **chunk ごとに 1 回ではなく、検索対象フィールドごとに 1 回呼ぶ。**
    /// 流すのは `fts_chunks` が索引している 3 列 (`heading` / `context` /
    /// `content`) と同じもので、**この一致が唯一の選定規則**である。
    /// 探しているのは「検索で正解を押しのけ得るテキスト」なので、
    /// 押しのける力を持つ列と走査する列がずれた時点で嘘になる。
    ///
    /// 3 列がそれぞれ別に要る理由は、どれも他の 2 つに現れないテキストを持つから:
    ///
    /// - `heading` — Markdown parser は見出し行を content から**取り除いて**
    ///   ここに入れる (`parser/markdown.rs`)。しかも FTS は heading を本文より
    ///   重く索引する。content だけを見ると、golden query を `##` 見出しに
    ///   並べたノート (テストを記録する最も自然な形) が丸ごと見えない
    /// - `context` — パンくずの先頭は **frontmatter の title、無ければ
    ///   ファイル名**である (`markdown.rs` の `[title, ...ancestry, heading]`)。
    ///   title は heading でも content でもないので、ここを飛ばすと
    ///   「title にだけ query が入っている文書」が見えない。contextual indexing
    ///   が off の索引では空なので、その場合は自動的に何も増えない
    ///
    /// 連結せずフィールドごとに渡すのは、見出しの末尾と本文の先頭が隣接した
    /// 1 つの文字列に見えるのを避けるため (chunk をまたがない理由と同じ)。
    ///
    /// 行順は `(path, chunk_index)` で固定する。呼び出し側は集約するので順序に
    /// 依存しないが、実行計画依存の順序で流すと**再現しないバグを作れる**ように
    /// なるだけで、得るものが無い。
    ///
    /// 呼び出し側が read transaction を開いていればその上で流れる
    /// (`eval::run` は run 全体を 1 スナップショットに固定している)。
    pub fn for_each_indexed_text<F>(&self, mut f: F) -> Result<()>
    where
        F: FnMut(&str, &str),
    {
        let mut stmt = self.conn.prepare(
            "SELECT d.path, c.heading, c.context_text, c.content
             FROM chunks c
             JOIN documents d ON d.id = c.document_id
             ORDER BY d.path, c.chunk_index",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let path: String = row.get(0)?;
            let heading: Option<String> = row.get(1)?;
            let context: Option<String> = row.get(2)?;
            let content: String = row.get(3)?;
            for text in [heading.as_deref(), context.as_deref()]
                .into_iter()
                .flatten()
                .filter(|t| !t.is_empty())
            {
                f(&path, text);
            }
            f(&path, &content);
        }
        Ok(())
    }

    /// 既存ドキュメントのパスを書き換える。
    /// `chunks` / `vec_chunks` / `fts_chunks` は `document_id` 経由で紐付いて
    /// いるため、`documents.path` のみを UPDATE すれば embedding の再計算は
    /// 不要。移動先 path が既に使われている場合は UNIQUE 制約違反でエラー。
    ///
    /// (AX-01) path から導出する列も同じ UPDATE で書き換える。同じ bytes の rename は
    /// content hash が一致するので、ここで直さないと次の incremental run も fast path を
    /// 通って旧 directory の値が `--force` か内容の編集まで残る。規則は
    /// [`crate::indexer::extract_category_topic`] の書き手 (index 時の merge) と同じ:
    /// - `category` は frontmatter に対応する key が無く常に path 由来なので、新 path から
    ///   無条件に導出し直す
    /// - `topic` は index 時と同じ `frontmatter.topic.or(新 path 由来)` で作り直す。
    ///   frontmatter の topic は呼び出し側が **rename の判定 (hash の一致) に使った bytes** から
    ///   読んで [`FrontmatterTopic::Read`] で渡す (local Codex on PR #388)。保存値だけでは
    ///   frontmatter の `topic: x` と旧 path 由来の `x` を区別できないため、保存値との比較はしない
    /// - [`FrontmatterTopic::Unread`] (bytes を読めなかった watcher の枝 = 上限超え・読み込みの
    ///   失敗・読み込みの拒否) は `category` だけを新 path から作り、topic は保存値のまま置く。
    ///   frontmatter を読めないので保存値が frontmatter 由来か旧 path 由来かを区別できず、新 path
    ///   由来で上書きすると frontmatter の topic を壊す側に倒れるため。chunk も旧 bytes のままの
    ///   行で、topic だけを推測で書き換えない。旧 path 由来の topic は、file が再び読めるように
    ///   なった後の `--force` か内容の編集 (= 再 parse) で新 path から作り直される。bytes が同じ
    ///   ままの通常の full run は hash が一致して行に触らないので直さない。ただし parser をまたぐ
    ///   移動で上限超えか読み込みの拒否なら、呼び出し側 ([`crate::indexer::rename_single_file`]) が
    ///   行ごと消すので保存値は残らない。読み込みの失敗は parser をまたいでも行を消さない
    ///   (番兵の hash で残る、#552)
    /// - 中身も変わった watcher の移動 (読めた bytes の hash が行と違う) も
    ///   [`FrontmatterTopic::Unread`] で渡す (codex P2 round 4 on PR #388)。行の topic は、その行の
    ///   chunk を作った bytes (か同じ hash の bytes) から作る。まだ index されていない bytes の
    ///   topic は、続く reindex が行を書き換えた時にだけ書かれ、書き換えなければ (同じ parser の間の
    ///   移動なら) 保存値が旧 chunk と対のまま残る。parser をまたぐ移動は、reindex が
    ///   [`crate::indexer::SingleResult::Updated`] で終わらなければ呼び出し側が行ごと消すので、
    ///   保存値は残らない。ただし reindex が `Err` で抜けた時と、読んでいる間に bytes が変わった
    ///   skip ([`crate::indexer`] の `SKIPPED_CHANGED_DURING_READ`) の時は、行を消さずに番兵の hash
    ///   ([`crate::indexer::HASH_AWAITING_REPARSE`]) で残し、次の event / run が読み直す (#544 D5、#552)
    ///
    /// watcher の [`crate::indexer::rename_single_file`] と full run の
    /// [`Self::rename_documents_checked`] がともにここを通る (1 実装)。
    pub fn rename_document(
        &self,
        old_path: &str,
        new_path: &str,
        frontmatter_topic: FrontmatterTopic<'_>,
    ) -> Result<()> {
        let (new_category, path_topic) = crate::indexer::extract_category_topic(new_path);
        let (rebuild_topic, topic) = match frontmatter_topic {
            FrontmatterTopic::Read(fm) => (true, fm.map(str::to_string).or(path_topic)),
            FrontmatterTopic::Unread => (false, None),
        };
        let updated = self
            .conn
            .execute(
                "UPDATE documents
                 SET path = ?1,
                     category = ?2,
                     topic = CASE WHEN ?3 THEN ?4 ELSE topic END
                 WHERE path = ?5",
                params![new_path, new_category, rebuild_topic, topic, old_path],
            )
            .with_context(|| {
                format!(
                    "rename_document: UPDATE documents SET path='{new_path}' WHERE path='{old_path}' (maybe new path already exists in documents)"
                )
            })?;
        if updated == 0 {
            anyhow::bail!("rename_document: no document with path '{old_path}' (rows updated: 0)");
        }
        Ok(())
    }

    /// 複数の rename を **単一 transaction** で適用する (evaluator
    /// 指摘 High #2)。途中失敗したらすべて rollback されるので「部分 rename
    /// 残留」が発生しない。`pairs` が空なら no-op。
    ///
    /// 内部実装は手動 `BEGIN/COMMIT/ROLLBACK` ではなく
    /// `Connection::unchecked_transaction()` を使用 (F-32)。Drop guard で
    /// rollback が担保されるので、`?` early-return パスでも DB が中途半端な
    /// state に置かれない。
    ///
    /// `frontmatter_topics` は **新 path** をキーに、rename の判定に使った bytes の
    /// frontmatter topic を持つ (local Codex on PR #388)。キーの無い pair は
    /// [`FrontmatterTopic::Unread`] として渡す。
    pub fn rename_documents_atomic(
        &self,
        pairs: &[(String, String)],
        frontmatter_topics: &std::collections::HashMap<String, Option<String>>,
    ) -> Result<()> {
        if pairs.is_empty() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        for (old, new) in pairs {
            let topic = match frontmatter_topics.get(new) {
                Some(fm) => FrontmatterTopic::Read(fm.as_deref()),
                None => FrontmatterTopic::Unread,
            };
            self.rename_document(old, new, topic)?; // Drop on tx rolls back on error
        }
        tx.commit()
            .context("rename_documents_atomic: COMMIT failed")?;
        Ok(())
    }

    /// Under one `BEGIN IMMEDIATE`: for each pair, applies it only if the old row's
    /// `(id, content_hash)` is the one the snapshot holds and no row is at the new path; an applied pair
    /// whose old path is in `crossed_old_paths` gets [`crate::indexer::HASH_AWAITING_REPARSE`]
    /// first. Others are skipped, never an error. Refuses inside a caller's transaction.
    ///
    /// The checks and the renames share the immediate transaction, so a row another writer
    /// changed, moved or created after the snapshot was read is left as that writer left it.
    /// Pairs are checked and applied in order; a later pair sees the rows the earlier ones moved.
    /// A pair whose old path is not in the snapshot is skipped. `frontmatter_topics` is keyed
    /// by the new path, as for [`Self::rename_documents_atomic`]. Empty `pairs` return at once
    /// without opening a transaction. Reads no file. On `Err` (a failed statement) nothing
    /// is written.
    pub fn rename_documents_checked(
        &self,
        pairs: &[(String, String)],
        snapshot: &PathIdHash,
        crossed_old_paths: &[&str],
        frontmatter_topics: &std::collections::HashMap<String, Option<String>>,
    ) -> Result<CheckedRenames> {
        if pairs.is_empty() {
            return Ok(CheckedRenames::default());
        }
        if !self.conn.is_autocommit() {
            anyhow::bail!("rename_documents_checked must not run inside a caller's transaction");
        }
        let tx = self.begin_immediate_transaction()?;
        let mut out = CheckedRenames::default();
        {
            let mut read_old = self
                .conn
                .prepare("SELECT id, content_hash FROM documents WHERE path = ?1")?;
            let mut read_new = self
                .conn
                .prepare("SELECT 1 FROM documents WHERE path = ?1")?;
            for (old, new) in pairs {
                let current: Option<(i64, String)> = read_old
                    .query_map(params![old], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .next()
                    .transpose()?;
                let new_taken = read_new.exists(params![new])?;
                let unchanged = match (snapshot.get(old), current) {
                    (Some(expected), Some(current)) => *expected == current,
                    _ => false,
                };
                if !unchanged || new_taken {
                    out.skipped.push((old.clone(), new.clone()));
                    continue;
                }
                if crossed_old_paths.contains(&old.as_str()) {
                    self.overwrite_content_hash(
                        &[old.as_str()],
                        crate::indexer::HASH_AWAITING_REPARSE,
                    )?;
                }
                let topic = match frontmatter_topics.get(new) {
                    Some(fm) => FrontmatterTopic::Read(fm.as_deref()),
                    None => FrontmatterTopic::Unread,
                };
                self.rename_document(old, new, topic)?;
                out.applied.push((old.clone(), new.clone()));
            }
        }
        tx.commit()
            .context("rename_documents_checked: COMMIT failed")?;
        Ok(out)
    }
}

/// What the bytes behind a rename say about the document's topic, for
/// [`Database::rename_document`] (local Codex on PR #388).
///
/// The stored `topic` is the merged value (`frontmatter.topic.or(path-derived)`), so it cannot
/// tell a frontmatter `topic: x` from the old directory's `x`. Only the bytes can, and the
/// caller hands over what they said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontmatterTopic<'a> {
    /// The bytes the rename was decided on were read: the topic their frontmatter declares, or
    /// `None` when it declares none (every format but Markdown). The stored topic is rebuilt as
    /// the index builds it, this one first and the new path's second.
    Read(Option<&'a str>),
    /// No bytes were read (the watcher's size-cap, refusal and missing-file exits), or the bytes
    /// read are not the ones the row was built from (a watcher move whose hash changed, codex P2
    /// round 4 on PR #388): the stored topic stays as it is, like the chunks beside it.
    Unread,
}

/// How many leading segments a `(category, topic)` group already accounts for.
///
/// The indexer keys a group by the first two segments of a path
/// (`extract_category_topic` in [`crate::indexer`]), so those two are not
/// repeated as nodes. The boundary is **positional**: a frontmatter `topic:`
/// changes which group a document is filed under, not which segment its
/// directories start at.
///
/// The count agrees with [`crate::resources::group_prefix`] for every path,
/// and with the indexer's own split for every path the indexer produces, which
/// is all of them -- those come from `walkdir` and so carry no empty segment.
/// Only a hand-written `a//b/c.md` would part company, because
/// the indexer's split ([`crate::indexer`]) counts the empty segment and the
/// two here do not.
const GROUP_KEY_SEGMENTS: usize = 2;

/// The directory tree beneath one `(category, topic)` group, from the paths of
/// the documents in it.
///
/// Paths are knowledge-base-relative and forward-slashed, the form
/// `documents.path` stores. For each one the last non-empty segment is the file
/// and is dropped; the first [`GROUP_KEY_SEGMENTS`] are the group key and are
/// dropped too; every prefix of what remains is a node, and a node's
/// `file_count` is the number of documents under that prefix -- so a parent
/// counts everything beneath it, not only the files directly in it.
///
/// Empty segments (`a//b`) are ignored, as [`crate::resources::group_prefix`]
/// ignores them, so a trailing slash behaves as if it were not there. A path
/// with no segment left after the two drops contributes no node. Siblings are
/// sorted by segment, so the result is a function of the *set* of paths and not
/// of the row order SQLite happened to return.
///
/// **Deliberately not shared with [`crate::resources::group_prefix`], because
/// the two answer different questions.** That one answers *which group a path
/// belongs to* -- it computes the partition `resources/list` is built from.
/// This one answers *what lies beneath a group the database has already
/// formed*, by `GROUP BY category, topic`. The two partitions are not even the
/// same partition: a frontmatter `topic:` moves a document into another
/// database group without moving the prefix it is listed under. All the two
/// could share is the `split('/')` filtered of empty segments -- a primitive,
/// not a rule -- which is not worth adding a dependency from [`crate::db`] to
/// [`crate::resources`] to reuse.
fn segment_tree<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<TopicNode> {
    /// The tree while it is being built: a map, so the same directory reached
    /// by two documents is one entry rather than two nodes.
    #[derive(Default)]
    struct Node {
        file_count: u32,
        children: BTreeMap<String, Node>,
    }

    fn into_nodes(children: BTreeMap<String, Node>) -> Vec<TopicNode> {
        children
            .into_iter()
            .map(|(segment, node)| TopicNode {
                segment,
                file_count: node.file_count,
                children: into_nodes(node.children),
            })
            .collect()
    }

    let mut root = Node::default();
    for path in paths {
        let mut segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        segments.pop(); // the file name
        let mut cursor = &mut root;
        for segment in segments.into_iter().skip(GROUP_KEY_SEGMENTS) {
            cursor = cursor.children.entry(segment.to_string()).or_default();
            cursor.file_count += 1;
        }
    }
    into_nodes(root.children)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spelled out rather than built by a helper that mirrors the production
    /// one: an expectation derived the same way as the code under test agrees
    /// with it by construction.
    fn node(segment: &str, file_count: u32, children: Vec<TopicNode>) -> TopicNode {
        TopicNode {
            segment: segment.to_string(),
            file_count,
            children,
        }
    }

    #[test]
    fn children_follow_the_directory_segments_after_the_topic() {
        assert_eq!(
            segment_tree(["deep-dive/mcp/a/b/leaf.md"]),
            vec![node("a", 1, vec![node("b", 1, vec![])])],
            "each directory below the topic nests inside the one above it"
        );
    }

    #[test]
    fn the_category_and_topic_segments_are_not_repeated() {
        let tree = segment_tree(["deep-dive/mcp/sub/leaf.md"]);
        assert_eq!(
            tree.iter().map(|n| n.segment.as_str()).collect::<Vec<_>>(),
            vec!["sub"],
            "the group already names its category and topic, so the tree \
             starts below them"
        );
    }

    #[test]
    fn the_file_name_is_not_a_node() {
        assert_eq!(
            segment_tree(["deep-dive/mcp/sub/leaf.md"]),
            vec![node("sub", 1, vec![])],
            "the last segment is the document, not a directory"
        );
    }

    #[test]
    fn a_parent_counts_every_document_beneath_it() {
        assert_eq!(
            segment_tree([
                "deep-dive/mcp/a/x.md",
                "deep-dive/mcp/a/b/y.md",
                "deep-dive/mcp/a/b/z.md",
            ]),
            vec![node("a", 3, vec![node("b", 2, vec![])])],
            "a directory counts what is under it at any depth, not only the \
             documents sitting directly in it"
        );
    }

    #[test]
    fn the_same_directory_reached_by_two_documents_is_one_node() {
        assert_eq!(
            segment_tree(["deep-dive/mcp/sub/a.md", "deep-dive/mcp/sub/b.md"]),
            vec![node("sub", 2, vec![])],
            "two documents in one directory are two counts on one node"
        );
    }

    #[test]
    fn a_document_directly_under_its_topic_adds_no_node() {
        assert_eq!(
            segment_tree(["deep-dive/mcp/overview.md"]),
            vec![],
            "there is no directory between the topic and the document"
        );
    }

    #[test]
    fn category_only_and_root_documents_add_no_node() {
        assert_eq!(
            segment_tree(["ai-news/2026-04-16.md", "index.md"]),
            vec![],
            "a path with fewer segments than the group key leaves nothing to \
             put in the tree"
        );
    }

    #[test]
    fn a_frontmatter_topic_does_not_move_the_segment_boundary() {
        // Filed under topic `mcp` by its frontmatter, while its own second
        // segment reads `x`. The boundary is positional, so `x` is consumed as
        // the topic segment and never becomes a node.
        assert_eq!(
            segment_tree(["deep-dive/x/sub/leaf.md"]),
            vec![node("sub", 1, vec![])],
            "the two segments dropped are the first two, whichever group the \
             document was filed under"
        );
    }

    #[test]
    fn siblings_are_sorted_by_segment() {
        let tree = segment_tree([
            "deep-dive/mcp/z/f.md",
            "deep-dive/mcp/a/f.md",
            "deep-dive/mcp/m/f.md",
        ]);
        assert_eq!(
            tree.iter().map(|n| n.segment.as_str()).collect::<Vec<_>>(),
            vec!["a", "m", "z"],
            "the tree is a function of the set of paths, not of the order \
             SQLite happened to return them in"
        );
    }

    #[test]
    fn empty_segments_and_a_trailing_slash_are_ignored() {
        assert_eq!(
            segment_tree(["deep-dive//mcp/sub//leaf.md"]),
            vec![node("sub", 1, vec![])],
            "an empty segment is not a directory"
        );
        assert_eq!(
            segment_tree(["deep-dive/mcp/sub/"]),
            vec![],
            "with the trailing slash gone the last segment is the file name, \
             so this path is a document directly under its topic"
        );
    }
}

//! Documents and chunks: the storage half of [`Database`].
//!
//! Writing a document is a multi-table operation — `documents`, `chunks`,
//! `fts_chunks`, `vec_chunks` all have to agree — and several of these methods
//! wrap their body in a transaction *only when the caller is not already inside
//! one*. SQLite has no true nested transaction, so composing with the indexer's
//! `begin_transaction()` means checking `is_autocommit()` rather than opening
//! unconditionally (`.dev/knowledge/db-transaction-composition-pattern.md`).
//!
//! Split out of `db.rs` in AU-25 (PR-3). The methods are byte-identical and
//! keep their visibility; an inherent method's `pub` does not depend on which
//! module its `impl` block sits in.

use super::*;

/// 1 チャンクを「BFS のシード」として扱う時の形: `(chunk_id, embedding, 中身)`。
/// `chunks_for_path*` の戻り値の要素型。
pub type SeedChunk = (i64, Vec<f32>, SearchResult);

/// (feature-56) What a chunk knows about the source file it came from.
///
/// Empty for every chunk a prose parser produces, which is why it defaults to nothing rather
/// than being required at the call site.
#[derive(Debug, Clone, Copy, Default)]
pub struct CodeMeta<'a> {
    /// 1-based inclusive line range of the chunk within its file.
    pub line_range: Option<(u32, u32)>,
    /// The grammar's own word for what kind of definition this is.
    pub symbol_kind: Option<&'a str>,
}

/// (feature-69) One chunk of an indexed document as it is stored: the text and context its
/// vector was embedded from, and the vector as the bytes `vec_chunks` holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredChunkVector {
    pub content: String,
    pub context_text: Option<String>,
    /// Little-endian f32s, `dim × 4` bytes.
    pub embedding: Vec<u8>,
}

/// (feature-70) How large one stored chunk is, as [`Database::chunk_sizes_for_path`] reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StoredChunkSize {
    /// The length of its heading in characters, `None` without one.
    pub(crate) heading_chars: Option<usize>,
    /// The length of its text in characters, 0 when the caller did not ask for one this small.
    pub(crate) chars: usize,
    /// Whether a chunk without a heading holds the line of one: the trace the Markdown parser
    /// leaves of a short section it merged into the text before the first heading. `false` when
    /// the caller did not ask for a chunk this small.
    pub(crate) heading_line: bool,
}

/// (feature-69) The vector a chunk is written with.
///
/// `Stored` holds bytes read back from `vec_chunks` and is written as that BLOB, not turned
/// back into JSON: the only way to get JSON out of vec0 is `vec_to_json`, which prints each
/// value with `%f` and so rounds it, while the BLOB is the f32s exactly as first written.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ChunkVector<'a> {
    /// A vector the embedder just produced.
    Computed(&'a [f32]),
    /// A vector carried over from the document's previous chunks, as stored.
    Stored(&'a [u8]),
}

impl Database {
    /// Insert or update a document row. On update the old chunks (and their
    /// vec_chunks entries) are deleted so the caller can re-insert fresh ones.
    ///
    /// The UPDATE branch performs four mutating statements (DELETE vec_chunks /
    /// DELETE fts_chunks / DELETE chunks / UPDATE documents) which must be
    /// applied atomically so that a partial failure does not leave dangling
    /// vec / FTS rows. We wrap the body in a tx — but only when the caller is
    /// not already inside one (autocommit-aware), so wrapping callers
    /// (`begin_transaction()` users such as the indexer) can compose without
    /// triggering "cannot start a transaction within a transaction".
    ///
    /// Returns the document `id`.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_document(
        &self,
        path: &str,
        title: Option<&str>,
        topic: Option<&str>,
        category: Option<&str>,
        depth: Option<&str>,
        tags: &[String],
        date: Option<&str>,
        content_hash: &str,
        size_bytes: u64,
    ) -> Result<i64> {
        let now = chrono::Utc::now().to_rfc3339();
        let tags_json = serde_json::to_string(tags)?;
        // SQLite has no unsigned integer type. A file large enough to overflow
        // i64 cannot exist, and both size caps refuse long before that, so the
        // cast is lossless for everything that reaches here.
        let size = size_bytes as i64;

        // Open a local tx only if we are in autocommit (no caller-managed tx).
        // Drop guard rolls back automatically; we commit at the end on success.
        let local_tx = self.begin_local_immediate()?;

        // Check if document already exists
        use rusqlite::OptionalExtension;
        let existing_id: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM documents WHERE path = ?1",
                params![path],
                |row| row.get(0),
            )
            .optional()?;

        let doc_id = if let Some(doc_id) = existing_id {
            // Delete old vector / FTS entries for chunks that belong to this document
            self.conn.execute(
                "DELETE FROM vec_chunks WHERE chunk_id IN \
                 (SELECT id FROM chunks WHERE document_id = ?1)",
                params![doc_id],
            )?;
            self.conn.execute(
                "DELETE FROM fts_chunks WHERE rowid IN \
                 (SELECT id FROM chunks WHERE document_id = ?1)",
                params![doc_id],
            )?;
            // Cascade will handle chunks when we update the document,
            // but we delete explicitly to be safe before the UPDATE
            self.conn
                .execute("DELETE FROM chunks WHERE document_id = ?1", params![doc_id])?;
            // Update the document row
            self.conn.execute(
                "UPDATE documents SET title = ?1, topic = ?2, category = ?3,
                 depth = ?4, tags = ?5, date = ?6, content_hash = ?7,
                 last_indexed = ?8, size_bytes = ?9 WHERE id = ?10",
                params![
                    title,
                    topic,
                    category,
                    depth,
                    tags_json,
                    date,
                    content_hash,
                    now,
                    size,
                    doc_id
                ],
            )?;
            doc_id
        } else {
            self.conn.execute(
                "INSERT INTO documents (path, title, topic, category, depth, tags, date, content_hash, last_indexed, size_bytes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![path, title, topic, category, depth, tags_json, date, content_hash, now, size],
            )?;
            self.conn.last_insert_rowid()
        };

        if let Some(tx) = local_tx {
            tx.commit()?;
        }
        Ok(doc_id)
    }

    /// Insert a chunk row **and** its corresponding vec_chunks embedding + FTS row.
    ///
    /// `embedding` の長さは現在の `vec_chunks` の宣言次元 (`ModelChoice` に連動、
    /// BGE-small-en-v1.5 で 384 / BGE-M3 で 1024) と一致する必要がある。
    /// `quality_score` は the quality filterで使われる (0.0-1.0、
    /// `crate::quality::chunk_quality_score` で算出)。
    /// Returns the chunk `id`.
    /// Insert a chunk row plus its `vec_chunks` embedding and `fts_chunks`
    /// row. The three statements must commit together: a partial write would
    /// leave a chunk visible to FTS but invisible to vector search, or vice
    /// versa. The body is wrapped in an autocommit-aware tx — same composition
    /// pattern as [`Self::upsert_document`] so a caller can group multiple
    /// `insert_chunk` calls under one outer tx via `begin_transaction()`.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_chunk(
        &self,
        document_id: i64,
        chunk_index: i32,
        heading: Option<&str>,
        level: Option<u8>,
        content: &str,
        context: Option<&str>,
        embedding: &[f32],
        quality_score: f32,
    ) -> Result<i64> {
        self.insert_chunk_with_code(
            document_id,
            chunk_index,
            heading,
            level,
            content,
            context,
            embedding,
            quality_score,
            CodeMeta::default(),
        )
    }

    /// (feature-56) Same, for a chunk that came from a source file and therefore knows where
    /// in that file it lives.
    ///
    /// A second constructor rather than three more parameters on [`Self::insert_chunk`]: that
    /// signature is called from over a hundred places, nearly all of them tests that have no
    /// opinion about source lines, and widening it would rewrite all of them to say `None`
    /// three times. The prose path keeps the call it already had.
    ///
    /// (feature-66) Writes `chunks.table_rows` NULL (not computed); the indexer writes through
    /// [`Self::insert_chunk_with_table_rows`].
    #[allow(clippy::too_many_arguments)]
    pub fn insert_chunk_with_code(
        &self,
        document_id: i64,
        chunk_index: i32,
        heading: Option<&str>,
        level: Option<u8>,
        content: &str,
        context: Option<&str>,
        embedding: &[f32],
        quality_score: f32,
        code: CodeMeta<'_>,
    ) -> Result<i64> {
        self.insert_chunk_with_table_rows(
            document_id,
            chunk_index,
            heading,
            level,
            content,
            context,
            embedding,
            quality_score,
            code,
            None,
        )
    }

    /// (feature-66) Same, also writing where each table row of the chunk sits
    /// (`chunks.table_rows`, the JSON of `table_rows`; `None` writes NULL, not computed).
    ///
    /// Another constructor rather than a field on [`CodeMeta`] or a parameter on
    /// [`Self::insert_chunk_with_code`], for the reason that one gives: tests build both with
    /// every field spelled out.
    ///
    /// (feature-69) The version that writes a freshly computed vector; it goes through the
    /// crate's single chunk writer, which can also write a stored one.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_chunk_with_table_rows(
        &self,
        document_id: i64,
        chunk_index: i32,
        heading: Option<&str>,
        level: Option<u8>,
        content: &str,
        context: Option<&str>,
        embedding: &[f32],
        quality_score: f32,
        code: CodeMeta<'_>,
        table_rows: Option<&[TableRowSpan]>,
    ) -> Result<i64> {
        self.insert_chunk_with_vector(
            document_id,
            chunk_index,
            heading,
            level,
            content,
            context,
            ChunkVector::Computed(embedding),
            quality_score,
            code,
            table_rows,
        )
    }

    /// (feature-69) Same, with the vector either computed or carried over as the bytes
    /// [`Self::stored_chunk_vectors_for_path`] read. A stored vector of the wrong length
    /// for the current `vec_chunks` is refused by vec0, and the whole chunk is rolled back
    /// with it (when this call opened the tx).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_chunk_with_vector(
        &self,
        document_id: i64,
        chunk_index: i32,
        heading: Option<&str>,
        level: Option<u8>,
        content: &str,
        context: Option<&str>,
        vector: ChunkVector<'_>,
        quality_score: f32,
        code: CodeMeta<'_>,
        table_rows: Option<&[TableRowSpan]>,
    ) -> Result<i64> {
        // Rough token estimate: 1 token ~= 4 chars (English average).
        // F-46: saturate at i32::MAX rather than wrap on the rare 8 GiB+
        // content path (chunker is hard-capped well below this in practice;
        // defense-in-depth for diagnosing oversize indexing failures).
        let token_count = i32::try_from(content.len() / 4).unwrap_or(i32::MAX);
        let table_rows_json = table_rows.map(serde_json::to_string).transpose()?;

        let local_tx = self.begin_local_immediate()?;

        // SQLite has no native u8; widen to i64 for the bind. NULL is stored
        // when `level` is None, matching the column's NULL-able definition
        // and the legacy-row migration path (chunks indexed before
        // feature-28 keep `level = NULL` until re-indexed).
        let level_bind = level.map(|l| l as i64);
        let (start_line, end_line) = match code.line_range {
            Some((s, e)) => (Some(i64::from(s)), Some(i64::from(e))),
            None => (None, None),
        };
        self.conn.execute(
            "INSERT INTO chunks (document_id, chunk_index, heading, level, content, context_text, token_count, quality_score, start_line, end_line, symbol_kind, table_rows)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![document_id, chunk_index, heading, level_bind, content, context, token_count, quality_score, start_line, end_line, code.symbol_kind, table_rows_json],
        )?;
        let chunk_id = self.conn.last_insert_rowid();

        match vector {
            // sqlite-vec accepts embeddings as a JSON array string
            ChunkVector::Computed(embedding) => {
                let embedding_json = serde_json::to_string(embedding)?;
                self.conn.execute(
                    "INSERT INTO vec_chunks (chunk_id, embedding) VALUES (?1, ?2)",
                    params![chunk_id, embedding_json],
                )?;
            }
            // ... and the little-endian f32 BLOB it stores them as.
            ChunkVector::Stored(bytes) => {
                self.conn.execute(
                    "INSERT INTO vec_chunks (chunk_id, embedding) VALUES (?1, ?2)",
                    params![chunk_id, bytes],
                )?;
            }
        }

        self.conn.execute(
            "INSERT INTO fts_chunks (rowid, heading, context, content) VALUES (?1, ?2, ?3, ?4)",
            params![chunk_id, heading, context, content],
        )?;

        if let Some(tx) = local_tx {
            tx.commit()?;
        }
        Ok(chunk_id)
    }

    /// Return the stored `content_hash` for a document path, or `None` if the
    /// path is not indexed yet.
    pub fn get_document_hash(&self, path: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        let result = self
            .conn
            .query_row(
                "SELECT content_hash FROM documents WHERE path = ?1",
                params![path],
                |row| row.get(0),
            )
            .optional()?;
        Ok(result)
    }

    /// 指定 path の chunk 本文 (heading, content) を
    /// chunk_index 順に返す。frontmatter のみ変更かどうかを判定するために
    /// 既存 chunks のテキストだけを読む。embedding は取得しない (軽量)。
    pub fn chunk_texts_for_path(&self, path: &str) -> Result<Vec<(Option<String>, String)>> {
        let sql = "
            SELECT c.heading, c.content
            FROM chunks c
            JOIN documents d ON d.id = c.document_id
            WHERE d.path = ?1
            ORDER BY c.chunk_index
        ";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params![path], |row| {
            Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// (feature-70) The size of each chunk of `path`, in chunk_index order, without its text
    /// leaving SQLite. Empty when the index holds no such document.
    ///
    /// A chunk of at most `floor` bytes, and so of at most `floor` characters, comes back as 0
    /// characters: its text is not counted. SQLite's `length` stops at a NUL, so a text that
    /// holds one comes back shorter than it is.
    ///
    /// [`StoredChunkSize::heading_line`] looks for the `## ` line the Markdown parser writes when
    /// it merges a short section into the chunk before it. That line always follows a blank one,
    /// so it is never the first of the chunk. It is not looked for in a chunk of at most `floor`
    /// bytes either, so that chunk's text is not read at all.
    pub(crate) fn chunk_sizes_for_path(
        &self,
        path: &str,
        floor: usize,
    ) -> Result<Vec<StoredChunkSize>> {
        let sql = "
            SELECT length(c.heading),
                   CASE WHEN octet_length(c.content) > ?2 THEN length(c.content) ELSE 0 END,
                   CASE WHEN c.heading IS NULL AND octet_length(c.content) > ?2
                        THEN instr(c.content, char(10) || '## ') > 0 ELSE 0 END
              FROM chunks c JOIN documents d ON d.id = c.document_id
             WHERE d.path = ?1 ORDER BY c.chunk_index
        ";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params![path, i64::try_from(floor)?], |row| {
            Ok((
                row.get::<_, Option<i64>>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (heading_chars, chars, heading_line) = r?;
            out.push(StoredChunkSize {
                heading_chars: heading_chars.map(usize::try_from).transpose()?,
                chars: usize::try_from(chars)?,
                heading_line,
            });
        }
        Ok(out)
    }

    /// [`Self::chunk_texts_for_path`] の `context_text` 込み版
    /// (heading, content, context_text)。
    ///
    /// codex P2 round 2 (finding B): Static context mode の frontmatter-only
    /// skip 判定は `context_text` (= ancestry breadcrumb) の変化も検知する
    /// 必要があるため、既存 `chunk_texts_for_path` (Off モード用、2-tuple) とは
    /// 別の専用メソッドとして追加した。既存の呼び出し元・テストに影響しない
    /// ようシグネチャを分けている。
    pub fn chunk_texts_with_context_for_path(
        &self,
        path: &str,
    ) -> Result<Vec<ChunkTextWithContext>> {
        let sql = "
            SELECT c.heading, c.content, c.context_text
            FROM chunks c
            JOIN documents d ON d.id = c.document_id
            WHERE d.path = ?1
            ORDER BY c.chunk_index
        ";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params![path], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// (feature-69) Each chunk of the given document with its stored vector, in chunk_index
    /// order: what a re-index may reuse instead of embedding again.
    ///
    /// An inner join on `vec_chunks`, so a chunk with no vector row (a broken index) is left
    /// out and gets embedded. Opens no transaction; it reads before the indexer's write tx.
    /// The caller uses the result only as candidates for reuse, matched against the new
    /// chunks' embed input; on `Err` it embeds everything.
    pub fn stored_chunk_vectors_for_path(&self, path: &str) -> Result<Vec<StoredChunkVector>> {
        let sql = "
            SELECT c.content, c.context_text, v.embedding
            FROM chunks c
            JOIN documents d ON d.id = c.document_id
            JOIN vec_chunks v ON v.chunk_id = c.id
            WHERE d.path = ?1
            ORDER BY c.chunk_index
        ";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params![path], |row| {
            Ok(StoredChunkVector {
                content: row.get(0)?,
                context_text: row.get(1)?,
                embedding: row.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// (feature-66) `chunks.table_rows` of the given document's chunks in chunk_index order, as
    /// stored: the JSON text, or `None` for NULL (not computed). Read beside
    /// [`Self::chunk_texts_for_path`], whose signature tests pin, to decide whether that column
    /// alone needs writing.
    pub fn chunk_table_rows_for_path(&self, path: &str) -> Result<Vec<Option<String>>> {
        let sql = "
            SELECT c.table_rows
            FROM chunks c
            JOIN documents d ON d.id = c.document_id
            WHERE d.path = ?1
            ORDER BY c.chunk_index
        ";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params![path], |row| row.get::<_, Option<String>>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// frontmatter-only change 用の document meta 更新。
    /// chunks は触らず、documents 行の title / date / topic / category /
    /// depth / tags / content_hash のみ UPDATE する。存在しなければ no-op で
    /// `Ok(false)`。
    #[allow(clippy::too_many_arguments)]
    pub fn update_document_meta(
        &self,
        path: &str,
        title: Option<&str>,
        topic: Option<&str>,
        category: Option<&str>,
        depth: Option<&str>,
        tags: &[String],
        date: Option<&str>,
        content_hash: &str,
        size_bytes: u64,
    ) -> Result<bool> {
        let tags_json = serde_json::to_string(tags)?;
        let updated_at = chrono::Utc::now().to_rfc3339();
        // This path is taken when the bytes changed but the chunks did not, so
        // the size can have changed too: writing everything else the new bytes
        // imply and leaving `size_bytes` behind would make the recorded size
        // disagree with the recorded hash.
        let size = size_bytes as i64;
        let n = self.conn.execute(
            "UPDATE documents
                SET title = ?1,
                    topic = ?2,
                    category = ?3,
                    depth = ?4,
                    tags = ?5,
                    date = ?6,
                    content_hash = ?7,
                    last_indexed = ?8,
                    size_bytes = ?9
              WHERE path = ?10",
            params![
                title,
                topic,
                category,
                depth,
                tags_json,
                date,
                content_hash,
                updated_at,
                size,
                path
            ],
        )?;
        Ok(n > 0)
    }

    /// 指定 `path` に属するチャンクを (chunk_id, embedding, [`crate::db::SearchResult`]) で返す。
    /// Connection Graph の起点シード取得用。存在しなければ empty Vec。
    ///
    /// 上限なし。**新規の呼び出しは [`Self::chunks_for_path_limited`] を使うこと**
    /// (BU-33: 1 文書のチャンク数に上限が無く、160 チャンクの文書が 160 個の
    /// シードになって BFS のコストを決めていた)。本メソッドは既存呼び出し互換の
    /// ために残した薄い委譲。
    pub fn chunks_for_path(&self, path: &str) -> Result<Vec<SeedChunk>> {
        self.chunks_for_path_limited(path, u32::MAX)
    }

    /// 起点チャンクを **最大 `cap` 件**返し、「まだ続きがあるか」を第 2 要素で返す
    /// (BU-33)。
    ///
    /// `cap + 1` 件を SQL に要求して 1 件多く返ってきたかで判定する。呼び出し側で
    /// `+1` を書かせないのは、そこが「上限を SQL に降ろす」唯一の接点だからで、
    /// 引数を素通しにすると *cap を無視した読み取り* が結果を変えずに書けてしまう
    /// (= テストで検出できない退行になる)。
    ///
    /// **代償はプローブ行 1 行**: 打ち切りが起きている時、`cap + 1` 行目は
    /// embedding を JSON 経由で `Vec<f32>` に復元し本文も複製してから捨てられる
    /// (1024 次元で約 4 KB)。「上限を超えた行は読まない」は**厳密には 1 行ぶん
    /// 嘘**なので、docs でもそう書いている。追加クエリ 1 本 (`COUNT(*)`) との
    /// 交換で、1 行の無駄読みの方が安いと判断した。
    pub fn chunks_for_path_capped(&self, path: &str, cap: u32) -> Result<(Vec<SeedChunk>, bool)> {
        let mut rows = self.chunks_for_path_limited(path, cap.saturating_add(1))?;
        let has_more = rows.len() > cap as usize;
        rows.truncate(cap as usize);
        Ok((rows, has_more))
    }

    /// [`Self::chunks_for_path`] に SQL 側の `LIMIT` を付けたもの。
    ///
    /// 打ち切りを **SQL に降ろす**のが要点で、Rust 側の `.take(n)` では意味が無い
    /// (行はすべて `vec_to_json` でテキスト化され、`Vec<f32>` に parse され、
    /// チャンク本文ごと materialize されてから捨てられる = BU-33 が名指しした
    /// 「上限の無い読み取り」がそのまま残る)。
    ///
    /// `embedding` は `vec_to_json` で JSON 文字列として取り出し、serde_json で
    /// `Vec<f32>` に復元する。`SearchResult.score` はシード node 用に 1.0 を入れる
    /// (BFS 結果のスコアと同じ意味 = cos sim 換算値の上限)。
    fn chunks_for_path_limited(&self, path: &str, limit: u32) -> Result<Vec<SeedChunk>> {
        let sql = "
            SELECT c.id, vec_to_json(v.embedding),
                   c.content, c.heading, c.document_id,
                   d.path, d.title, d.topic, d.date, d.tags
            FROM chunks c
            JOIN documents d ON d.id = c.document_id
            JOIN vec_chunks v ON v.chunk_id = c.id
            WHERE d.path = ?1
            ORDER BY c.chunk_index
            LIMIT ?2
        ";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params![path, limit as i64], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?, // document_id
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, Option<String>>(9)?,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (id, embedding_json, content, heading, doc_id, path, title, topic, date, tags_json) =
                r?;
            let embedding: Vec<f32> = serde_json::from_str(&embedding_json)
                .with_context(|| format!("failed to parse embedding json for chunk {id}"))?;
            out.push((
                id,
                embedding,
                SearchResult {
                    score: 1.0,
                    content,
                    heading,
                    document_id: doc_id,
                    path,
                    title,
                    topic,
                    date,
                    tags: self.parse_tags_json_recording(tags_json),
                    // graph seed は rerank しないので context 合成は不要。
                    context_text: None,
                    // (feature-56) The graph surface does not carry definition metadata —
                    // `GraphNode` has no place to put it — so it is not selected here either.
                    start_line: None,
                    end_line: None,
                    symbol_kind: None,
                    // (feature-66) Nor the table rows: a seed starts the walk, it is not an
                    // excerpt anyone reads.
                    table_rows: None,
                },
            ));
        }
        Ok(out)
    }

    /// (feature-56) Rewrite the code columns of a document's chunks, in chunk order.
    ///
    /// Exists for the path where a file changed but its chunk *text* did not: inserting a
    /// blank line above a function, or editing a comment short enough to be dropped as a thin
    /// gap, moves every definition below it without changing a single chunk body. That path
    /// deliberately skips re-embedding — the vectors are still correct — but the line numbers
    /// are not, and a stale line number is worse than none: it sends a reader to the wrong
    /// place with no sign that anything is off.
    ///
    /// Positional by `chunk_index`, which is sound precisely because the caller has just
    /// established that the chunk texts match one for one.
    pub fn update_chunk_code_meta(&self, path: &str, metas: &[CodeMeta<'_>]) -> Result<()> {
        let local_tx = self.begin_local_immediate()?;
        let mut stmt = self.conn.prepare(
            "UPDATE chunks SET start_line = ?1, end_line = ?2, symbol_kind = ?3
             WHERE chunk_index = ?4
               AND document_id = (SELECT id FROM documents WHERE path = ?5)",
        )?;
        for (index, meta) in metas.iter().enumerate() {
            let (start, end) = match meta.line_range {
                Some((s, e)) => (Some(i64::from(s)), Some(i64::from(e))),
                None => (None, None),
            };
            stmt.execute(params![start, end, meta.symbol_kind, index as i64, path])?;
        }
        drop(stmt);
        if let Some(tx) = local_tx {
            tx.commit()?;
        }
        Ok(())
    }

    /// (feature-66) Rewrite `chunks.table_rows` of a document's chunks, in chunk order: the JSON
    /// of each entry of `rows`, `None` writing NULL (not computed).
    ///
    /// For the paths that write the column without re-embedding: a re-read whose chunk text
    /// matches the row's, and a changed file whose chunk text did not change. Positional by
    /// `chunk_index`, which is sound because the caller has just established that the chunk
    /// texts match one for one ([`Self::update_chunk_code_meta`] reasons the same way).
    pub fn update_chunk_table_rows(
        &self,
        path: &str,
        rows: &[Option<&[TableRowSpan]>],
    ) -> Result<()> {
        let local_tx = self.begin_local_immediate()?;
        let mut stmt = self.conn.prepare(
            "UPDATE chunks SET table_rows = ?1
             WHERE chunk_index = ?2
               AND document_id = (SELECT id FROM documents WHERE path = ?3)",
        )?;
        for (index, spans) in rows.iter().enumerate() {
            let json = spans.map(serde_json::to_string).transpose()?;
            stmt.execute(params![json, index as i64, path])?;
        }
        drop(stmt);
        if let Some(tx) = local_tx {
            tx.commit()?;
        }
        Ok(())
    }

    /// 指定 `chunk_id` の embedding を取り出す。存在しなければ `None`。
    /// BFS の 2-hop 目以降で「親チャンクの embedding を起点に KNN を実行」する
    /// ために使う。
    pub fn get_chunk_embedding(&self, chunk_id: i64) -> Result<Option<Vec<f32>>> {
        use rusqlite::OptionalExtension;
        let sql = "SELECT vec_to_json(embedding) FROM vec_chunks WHERE chunk_id = ?1";
        let row: Option<String> = self
            .conn
            .query_row(sql, params![chunk_id], |row| row.get(0))
            .optional()?;
        match row {
            Some(json) => {
                let v: Vec<f32> = serde_json::from_str(&json).with_context(|| {
                    format!("failed to parse embedding json for chunk {chunk_id}")
                })?;
                Ok(Some(v))
            }
            None => Ok(None),
        }
    }

    /// 指定 `chunk_ids` 群の embedding を一括取得する。`get_chunk_embedding` の
    /// IN 句版で、MMR の候補プール (RRF で得た FTS 単独 hit + vec 単独 hit の
    /// merge 結果) に対して pairwise 類似度を計算するときに使う。
    ///
    /// SQL の IN 句は順序非保証なので、戻り値は `HashMap<i64, Vec<f32>>` で
    /// 返し、呼び出し側で reorder すること。
    ///
    /// 存在しない `chunk_id` は単に結果から除外される (エラーにしない)。index
    /// 中の race / 削除済 chunk_id を query に含む可能性があるので silently
    /// skip が望ましい。
    ///
    /// **SQLite host parameter limit**: `SQLITE_MAX_VARIABLE_NUMBER` は modern
    /// SQLite (3.32+) で 32766。bundled SQLite 3.47+ でもこの値が default。
    /// 高 limit MMR (例: `--limit 10000` で pool = 50000 chunk_ids) で IN 句が
    /// この上限を超えるため、内部で [`EMBEDDING_FETCH_BATCH`] (= 500) ごとに
    /// 分割して複数 query を発行する。500 は SQLite の上限に十分余裕を持た
    /// せつつ、典型的な MMR pool (≤ 500) では 1 round-trip で済む値。
    pub fn fetch_embeddings_by_chunk_ids(
        &self,
        chunk_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<f32>>> {
        if chunk_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut out = HashMap::with_capacity(chunk_ids.len());
        for batch in chunk_ids.chunks(EMBEDDING_FETCH_BATCH) {
            // IN 句のプレースホルダを動的生成 (?1, ?2, ...)
            let placeholders: String = (1..=batch.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT chunk_id, vec_to_json(embedding) \
                 FROM vec_chunks WHERE chunk_id IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let params_iter: Vec<&dyn rusqlite::ToSql> =
                batch.iter().map(|id| id as &dyn rusqlite::ToSql).collect();
            let rows = stmt.query_map(rusqlite::params_from_iter(params_iter), |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            for r in rows {
                let (id, json) = r?;
                let emb: Vec<f32> = serde_json::from_str(&json)
                    .with_context(|| format!("failed to parse embedding json for chunk {id}"))?;
                out.insert(id, emb);
            }
        }
        Ok(out)
    }

    // F-41 PR-2: lookup_document_id_by_path was the per-candidate N+1 lookup
    // used by the MMR pool builder. SearchResult.document_id is now carried by
    // the candidate SQLs (search_vec_candidates / search_fts_candidates /
    // chunks_for_path), so the helper is removed entirely. Side effect: the
    // `unwrap_or(0)` rename-race collision flagged as F-44 also disappears
    // (no fallback path = no collision).

    /// Parent retriever 用: `chunk_id` から `(document_id, chunk_index, token_count)`
    /// を引く軽量 lookup。`token_count` は legacy 行で NULL になり得るので
    /// `Option<i64>` として返す。
    pub fn get_chunk_meta(&self, chunk_id: i64) -> Result<(i64, i64, Option<i64>)> {
        Ok(self.conn.query_row(
            "SELECT document_id, chunk_index, token_count FROM chunks WHERE id = ?1",
            rusqlite::params![chunk_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?)
    }

    /// Parent retriever 用: 同一 doc 内の `chunk_index` 範囲 `[from, to]` (inclusive)
    /// に該当する chunk を `chunk_index` ASC で返す。
    ///
    /// `from` が負だったり `to` が doc 末尾を超える場合は単に該当行が無い扱いに
    /// なる (SQLite range filter で自然にトリム)。adjacent merge では
    /// `[hit_idx - 1, hit_idx + 1]` のような呼び出しを想定しており、左右の
    /// 端で自動的にバウンドされる前提。
    pub fn fetch_chunks_by_index_range(
        &self,
        doc_id: i64,
        from: i64,
        to: i64,
        max_rows: u32,
    ) -> Result<Vec<ChunkRow>> {
        // `max_rows` cap: defense-in-depth so a pathological document
        // (e.g. tens of thousands of chunks) cannot force whole-doc
        // expansion to materialize an unbounded `Vec<ChunkRow>` before
        // the caller's per-chunk token cap can kick in. Caller is
        // responsible for picking a reasonable bound (adjacent merge
        // can pass a small constant, whole-doc passes a heuristic
        // derived from `max_expanded_tokens`). `max_rows = 0` is
        // treated as "no rows", matching SQLite LIMIT 0 semantics.
        let mut stmt = self.conn.prepare(
            "SELECT chunk_index, content, token_count, level, start_line, end_line, symbol_kind
               FROM chunks
             WHERE document_id = ?1 AND chunk_index >= ?2 AND chunk_index <= ?3
             ORDER BY chunk_index ASC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(rusqlite::params![doc_id, from, to, max_rows], |row| {
            Ok(ChunkRow {
                chunk_index: row.get(0)?,
                content: row.get(1)?,
                token_count: row.get(2)?,
                level: row.get::<_, Option<i64>>(3)?.map(|v| v as u8),
                // (feature-56) NULL on every prose chunk, and on code chunks
                // written before these columns existed — same read as the
                // search path does at `db/search.rs`.
                start_line: row.get::<_, Option<u32>>(4)?,
                end_line: row.get::<_, Option<u32>>(5)?,
                symbol_kind: row.get::<_, Option<String>>(6)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// How many tokens the first `row_cap` chunks of one document add up to, without reading
    /// their text; 0 when there are none. Lets the parent retriever turn a large document away
    /// before [`Self::fetch_chunks_by_index_range`] brings its rows into memory.
    ///
    /// `row_cap` is the `max_rows` of that fetch. A document of more rows is not measured to its
    /// end: the caller turns it away by the number of rows, whatever they add up to.
    ///
    /// Equal to the total [`crate::parent::expand_parent`] takes over the same rows once it has
    /// read them. That goes by `token_count`, or by `content.len() / 4` where there is none, and
    /// [`Self::insert_chunk_with_vector`], the only writer, stores `content.len() / 4` as the
    /// `token_count`. So the division is made row by row, not on the sum.
    ///
    /// `token_count` is not summed itself because the column sits after `content`: to reach it
    /// SQLite walks the overflow pages of the text, which is the whole document again.
    /// `octet_length` is answered from the record header.
    pub(crate) fn estimated_tokens_of_document(&self, doc_id: i64, row_cap: u32) -> Result<u64> {
        // NULL, not 0, is what SUM gives over no rows.
        let total: Option<i64> = self.conn.query_row(
            "SELECT SUM(n) FROM (
                 SELECT octet_length(content) / 4 AS n FROM chunks
                 WHERE document_id = ?1
                 ORDER BY chunk_index
                 LIMIT ?2
             )",
            params![doc_id, row_cap],
            |row| row.get(0),
        )?;
        Ok(u64::try_from(total.unwrap_or(0))?)
    }

    /// Replace every `document_fields` row of `path` with `rows` (feature-58).
    ///
    /// The rows are the values of the keys `groove-schema.toml` declares, one
    /// row per scalar and one per list element; the indexer computes them from
    /// [`crate::parser::Frontmatter::extra`] and this method only stores them.
    /// A delete-then-insert, so a key the schema no longer declares disappears
    /// with the next write. `INSERT OR IGNORE` folds a duplicate element into
    /// one row. Nothing is written when `path` has no `documents` row.
    ///
    /// Autocommit-aware like [`Database::upsert_document`]: it joins the
    /// caller's transaction when one is open and opens its own otherwise.
    pub fn replace_document_fields(&self, path: &str, rows: &[(String, String)]) -> Result<()> {
        let local_tx = self.begin_local_immediate()?;
        self.conn.execute(
            "DELETE FROM document_fields WHERE document_id IN \
             (SELECT id FROM documents WHERE path = ?1)",
            params![path],
        )?;
        {
            let mut stmt = self.conn.prepare_cached(
                "INSERT OR IGNORE INTO document_fields (document_id, key, value) \
                 SELECT id, ?2, ?3 FROM documents WHERE path = ?1",
            )?;
            for (key, value) in rows {
                stmt.execute(params![path, key, value])?;
            }
        }
        if let Some(tx) = local_tx {
            tx.commit()?;
        }
        Ok(())
    }

    /// The `(key, value)` rows [`Database::replace_document_fields`] holds for
    /// `path`, ordered by key then value. Empty for a path with no row.
    pub fn document_fields_for_path(&self, path: &str) -> Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT f.key, f.value FROM document_fields f \
             JOIN documents d ON d.id = f.document_id \
             WHERE d.path = ?1 ORDER BY f.key, f.value",
        )?;
        let rows = stmt
            .query_map(params![path], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Whether `document_fields` holds no row at all, across every document.
    ///
    /// (codex P2 round 2 on PR #291) [`crate::indexer::rebuild_index`] uses this
    /// to tell "an index that has never declared a field" from "an index whose
    /// generation key was lost mid-run but whose per-document rows are still
    /// there" -- an absent `index_meta.declared_fields` key alone cannot, since
    /// [`Database::replace_document_fields`] writes those rows before
    /// [`Database::write_declared_fields`] records the set that produced them.
    pub fn document_fields_is_empty(&self) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT NOT EXISTS (SELECT 1 FROM document_fields)",
                [],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// Delete a document and all associated chunks / vectors / FTS rows.
    ///
    /// (#551) The five deletes commit together. Called outside a transaction it opens its
    /// own, so a statement that fails midway rolls back the ones before it (the store is
    /// never left with a document row whose chunks / vectors are gone). Called inside a
    /// caller's transaction ([`Database::begin_transaction`] /
    /// [`Database::begin_immediate_transaction`]) it joins that one; on `Err` the deletes
    /// that already ran stay in it and the caller must roll back, as for
    /// [`Database::delete_documents_under`].
    pub fn delete_document(&self, path: &str) -> Result<()> {
        let local_tx = self.begin_local_immediate()?;
        // Delete vector entries first (no FK from virtual table)
        self.conn.execute(
            "DELETE FROM vec_chunks WHERE chunk_id IN \
             (SELECT c.id FROM chunks c JOIN documents d ON c.document_id = d.id WHERE d.path = ?1)",
            params![path],
        )?;
        // FTS5 contentless: rowid ベースで削除
        self.conn.execute(
            "DELETE FROM fts_chunks WHERE rowid IN \
             (SELECT c.id FROM chunks c JOIN documents d ON c.document_id = d.id WHERE d.path = ?1)",
            params![path],
        )?;
        // Declared frontmatter fields (feature-58). The FK cascades, but every
        // dependent table is deleted explicitly here, so this one is too.
        self.conn.execute(
            "DELETE FROM document_fields WHERE document_id IN \
             (SELECT id FROM documents WHERE path = ?1)",
            params![path],
        )?;
        // Delete chunks (cascade would handle this, but be explicit)
        self.conn.execute(
            "DELETE FROM chunks WHERE document_id IN \
             (SELECT id FROM documents WHERE path = ?1)",
            params![path],
        )?;
        // Delete the document row
        self.conn
            .execute("DELETE FROM documents WHERE path = ?1", params![path])?;
        if let Some(tx) = local_tx {
            tx.commit()?;
        }
        Ok(())
    }

    /// One batch of the prune: under `BEGIN IMMEDIATE`, re-reads `path, id, content_hash`
    /// of `expected`'s paths (`WHERE path IN (..)`) and deletes (via
    /// [`Database::delete_document`], joining the transaction) only the rows whose
    /// `(id, hash)` equal `expected`'s. A path with no row is neither deleted nor counted.
    /// Paths compare as stored (BINARY): `note.md` does not match a `Note.md` row.
    ///
    /// The re-read and the deletes share the immediate transaction, so a row another
    /// writer changes or re-creates after `expected` was read is kept, and one it is still
    /// writing is waited for (busy timeout) and judged as committed.
    ///
    /// Refuses to run inside a caller's transaction (bail, nothing written): joining a
    /// deferred one would re-read on its snapshot and lose the guarantee. An empty
    /// `expected` returns at once without opening a transaction. Refuses more than
    /// 32766 entries (the SQLite host-parameter limit); keeping batches small is the
    /// caller's job. Reads no file and embeds nothing.
    ///
    /// With `mark_kept`, the `content_hash` of every kept row (one whose re-read did not match
    /// `expected`) is overwritten with [`crate::indexer::HASH_AWAITING_REPARSE`] in the same
    /// transaction, so the row is never kept without its mark: a forced run has recorded the
    /// code chunk policy as current before its walk, and a kept row is one it never read
    /// (ADR-0031). The returned `kept` and `kept_changed` are the same either way.
    pub fn delete_documents_if_unchanged(
        &self,
        expected: &[(&str, i64, &str)],
        mark_kept: bool,
    ) -> Result<CasDelete> {
        if expected.is_empty() {
            return Ok(CasDelete::default());
        }
        if !self.conn.is_autocommit() {
            anyhow::bail!(
                "delete_documents_if_unchanged must not run inside a caller's transaction"
            );
        }
        const SQLITE_MAX_VARIABLES: usize = 32766;
        if expected.len() > SQLITE_MAX_VARIABLES {
            anyhow::bail!(
                "delete_documents_if_unchanged got {} paths, more than the {SQLITE_MAX_VARIABLES} one statement can bind",
                expected.len()
            );
        }
        let tx = self.begin_immediate_transaction()?;
        let mut current: PathIdHash = {
            let placeholders: String = (1..=expected.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT path, id, content_hash FROM documents WHERE path IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let params_iter: Vec<&dyn rusqlite::ToSql> = expected
                .iter()
                .map(|(p, _, _)| p as &dyn rusqlite::ToSql)
                .collect();
            let rows = stmt.query_map(rusqlite::params_from_iter(params_iter), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get::<_, i64>(1)?, row.get::<_, String>(2)?),
                ))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        let mut out = CasDelete::default();
        // `remove`, so a path listed twice is judged once.
        for (path, id, hash) in expected {
            match current.remove(*path) {
                None => {}
                Some((cur_id, cur_hash)) if cur_id == *id && cur_hash == *hash => {
                    self.delete_document(path)?;
                    out.deleted.push((*path).to_string());
                }
                Some(_) => {
                    out.kept_changed += 1;
                    out.kept.push((*path).to_string());
                }
            }
        }
        if mark_kept && !out.kept.is_empty() {
            let kept: Vec<&str> = out.kept.iter().map(String::as_str).collect();
            self.overwrite_content_hash(&kept, crate::indexer::HASH_AWAITING_REPARSE)?;
        }
        tx.commit()?;
        Ok(out)
    }

    /// (feature-67) Delete every document strictly under `dir` (`dir/...`, any depth),
    /// with its chunks / vectors / FTS rows / fields. Returns the deleted paths, sorted.
    /// `dir` itself is not touched. Refuses an empty `dir` and one ending in `/`.
    ///
    /// The predicate is the byte range `[dir/, dir0)` (`'0'` is the byte after `'/'`),
    /// not `LIKE`: under the BINARY collation of `documents.path` exactly the strings
    /// starting with `dir/` fall in it, `_` / `%` need no escaping, and the implicit
    /// unique index on `documents.path` serves it. Keys are `/`-separated (the indexer folds
    /// Windows `\`), so `dir` never matches `dir-v0/...` or `dir0/...`.
    ///
    /// The read (which rows are under `dir`) and the deletes share one transaction.
    /// Called outside a transaction it opens its own `BEGIN IMMEDIATE`, so no other
    /// writer commits between the two. Called inside a caller's transaction
    /// ([`Database::begin_transaction`]) it joins that one, and the immediate
    /// guarantee is then the caller's: a deferred caller transaction reads on its
    /// snapshot. The watcher calls it with no transaction open.
    ///
    /// Outside a transaction the immediate transaction is taken on every call, also
    /// when nothing is under `dir`. An unlocked emptiness check could miss a row a
    /// concurrent writer commits after the check, so the read that decides the
    /// deletes has to be behind the write lock. The cost under the one-writer rule
    /// is a write lock on an idle database; under a competing writer the call waits
    /// up to the connection's busy timeout, exactly as a single-file delete already
    /// does.
    ///
    /// On `Err` inside a caller's transaction, the deletes that already ran stay in
    /// that transaction: the caller must roll back its own transaction, or the
    /// store is left torn (e.g. the vectors gone but the document rows left).
    pub fn delete_documents_under(&self, dir: &str) -> Result<Vec<String>> {
        let (lo, hi) = Self::prefix_range(dir, "delete_documents_under")?;
        // No unlocked pre-check: the read below must be behind the write
        // lock, or a row a concurrent writer commits after it is missed.
        let local_tx = self.begin_local_immediate()?;
        let paths = self.paths_in_range(&lo, &hi)?;
        if paths.is_empty() {
            // Nothing written: dropping `local_tx` rolls back an empty transaction.
            return Ok(paths);
        }
        // Same tables in the same order as `delete_document`, with `path = ?1`
        // replaced by the range.
        self.conn.execute(
            "DELETE FROM vec_chunks WHERE chunk_id IN \
             (SELECT c.id FROM chunks c JOIN documents d ON c.document_id = d.id \
              WHERE d.path >= ?1 AND d.path < ?2)",
            params![lo, hi],
        )?;
        self.conn.execute(
            "DELETE FROM fts_chunks WHERE rowid IN \
             (SELECT c.id FROM chunks c JOIN documents d ON c.document_id = d.id \
              WHERE d.path >= ?1 AND d.path < ?2)",
            params![lo, hi],
        )?;
        self.conn.execute(
            "DELETE FROM document_fields WHERE document_id IN \
             (SELECT id FROM documents WHERE path >= ?1 AND path < ?2)",
            params![lo, hi],
        )?;
        self.conn.execute(
            "DELETE FROM chunks WHERE document_id IN \
             (SELECT id FROM documents WHERE path >= ?1 AND path < ?2)",
            params![lo, hi],
        )?;
        self.conn.execute(
            "DELETE FROM documents WHERE path >= ?1 AND path < ?2",
            params![lo, hi],
        )?;
        if let Some(tx) = local_tx {
            tx.commit()?;
        }
        Ok(paths)
    }

    /// (feature-68) The paths of every document strictly under `dir` (`dir/...`, any depth), sorted.
    /// `dir` itself is not included. Refuses an empty `dir` and one ending in `/`.
    /// Same byte range as [`Database::delete_documents_under`]; reads only, opens no transaction.
    pub fn document_paths_under(&self, dir: &str) -> Result<Vec<String>> {
        let (lo, hi) = Self::prefix_range(dir, "document_paths_under")?;
        self.paths_in_range(&lo, &hi)
    }

    /// (feature-68) The byte range `[dir/, dir0)` that holds every path under `dir`, shared by
    /// [`Database::delete_documents_under`] and [`Database::document_paths_under`]. Refuses an
    /// empty `dir` (it would name the whole KB) and one ending in `/`; the message starts with
    /// `caller`, so each public fn keeps its own wording.
    fn prefix_range(dir: &str, caller: &str) -> Result<(String, String)> {
        if dir.is_empty() {
            anyhow::bail!(
                "{caller}: refusing an empty directory prefix (it would name the whole KB)"
            );
        }
        if dir.ends_with('/') {
            anyhow::bail!("{caller}: the directory prefix must not end in '/': {dir:?}");
        }
        Ok((format!("{dir}/"), format!("{dir}0")))
    }

    /// (feature-68) The document paths in `[lo, hi)`, sorted. Opens no transaction of its own:
    /// inside a caller's transaction it reads that transaction's view.
    fn paths_in_range(&self, lo: &str, hi: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM documents WHERE path >= ?1 AND path < ?2 ORDER BY path")?;
        let rows = stmt.query_map(params![lo, hi], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// (feature-62) Overwrite the `content_hash` of each document in `paths` with `hash`,
    /// leaving every other column and the chunks as they are; a path without a row is skipped.
    /// Returns how many rows changed. A caller's transaction ([`Database::begin_transaction`])
    /// is joined, so the overwrite commits with whatever the caller writes beside it.
    ///
    /// [`crate::indexer::rebuild_index`] writes a value no file hashes to over the `.docx`
    /// rows its one-time pass could not settle, so the unchanged fast path reads those files
    /// again on the next run.
    pub fn overwrite_content_hash(&self, paths: &[&str], hash: &str) -> Result<usize> {
        let mut stmt = self
            .conn
            .prepare("UPDATE documents SET content_hash = ?1 WHERE path = ?2")?;
        let mut changed = 0;
        for path in paths {
            changed += stmt.execute(params![hash, path])?;
        }
        Ok(changed)
    }
}

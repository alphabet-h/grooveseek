// AU-25. `impl Database` had grown to ~1670 lines across roughly fifty
// methods. Schema creation and the forward migrations are cut out first
// because they are the group that talks mostly to itself: every one of them is
// reached through `init`, and only six are called from anywhere else.
mod fts_query;
mod lease;
mod meta;
mod schema;
mod search;
mod storage;

// feature-48. The FTS half of the hybrid search compiles a user query into an
// FTS5 MATCH expression; that compilation is a self-contained string-to-string
// problem with no database access, so it lives in its own module with its own
// tests.
//
// feature-55 (F-4) turned that compilation into a parse: `parse_query` also
// decides what the query *excludes* and what text the embedder should see, and
// the entry points hand the resulting `ParsedQuery` around instead of the raw
// string. Re-exported `pub` rather than imported privately (unlike
// `parse_dim_from_create_sql` below) because those entry points name it from
// outside this module as `grooveseek::db::parse_query`; `search.rs` reaches it
// through `use super::*`.
pub use fts_query::{ParsedQuery, parse_query};
// (#259) A reader's one-time write that the writer lease stopped, and which one it was.
pub use lease::{OneTimeWrite, OneTimeWriteBusy};
pub use search::FIELD_FILTERS_PENDING;
// (feature-56) The indexer names this when it hands a code chunk's line range and definition
// kind to the storage layer; every other caller uses the constructor that defaults it away.
pub use storage::CodeMeta;
// (feature-69) The indexer reads a document's stored vectors to reuse the ones whose chunk
// did not change, and writes each chunk with either a computed or a carried-over vector.
pub(crate) use storage::ChunkVector;
// (local Codex on PR #388) What a rename's bytes say about the topic, handed in by both callers
// of `rename_document` (the full run's rename detection and the watcher).
pub use meta::FrontmatterTopic;
pub use storage::StoredChunkVector;
// `server::compute_match_spans` が citation の offset を求めるのに同じ分割規則を使う。
pub(crate) use fts_query::query_phrases;

// `parse_dim_from_create_sql` moved with the rest of the schema code, but its
// unit test did not: `mod tests` below is one module, and splitting it would
// mean editing tests to prove a refactor changed nothing. Re-imported here so
// the test's `use super::*` still reaches it. `#[cfg(test)]` because no
// production code in this module calls it any more.
#[cfg(test)]
use schema::parse_dim_from_create_sql;

use crate::parser::TableRowSpan;
use anyhow::{Context, Result};
use rusqlite::{Connection, TransactionBehavior, params};
use std::collections::{HashMap, HashSet};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};

/// sqlite-vec の KNN query が受理する `k` の固定上限。これを超えると
/// `k value in knn query too large, provided N and the limit is 4096` の
/// SQL error になるため、`fetch_k` は必ずこの値以下に clamp する。
/// (full-audit 2026-07-26: `FILTER_OVERFETCH_CAP` がこの上限を超えており、
/// 既定 quality filter 有効時に `--limit 82` 以上が全滅していた)
const VEC_KNN_MAX_K: u32 = 4096;

// Calls to `Database::search_fts_candidates` on the current thread.
//
// Thread-local rather than a process-wide atomic on purpose: `cargo test` runs
// tests on parallel threads and several of them search, so a shared counter
// would be polluted by whatever happens to run alongside. The sweep in
// `tune::build_metric_table` calls the function synchronously from the caller's
// thread, so a thread-local sees exactly its own round trips.
//
// Reset it before the call being measured; nothing clears it for you.
//
// (A doc comment cannot be used here — `thread_local!` is a macro, and rustc
// warns that the comment would document nothing.)
#[cfg(test)]
thread_local! {
    pub(crate) static FTS_CANDIDATE_CALLS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

// KNN queries issued by `Database::search_vec_candidates_excluding` and
// `Database::nearest_unvisited` on the current thread — *attempts*, not calls:
// an exclusion that empties the over-fetch makes the first one widen `k` and ask
// again, and so does a field filter without a scope. "Asked once" against "asked
// twice" is what tells the re-fetch loop from a single fetch, and a document
// filter that goes into the KNN from one that is worked around by widening. For
// a connection graph it is the count `stats.knn_queries` has to agree with.
//
// Thread-local and reset-before-use for the same reasons as
// `FTS_CANDIDATE_CALLS` above.
#[cfg(test)]
thread_local! {
    pub(crate) static VEC_KNN_ATTEMPTS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// Fusion (RRF + FTS5 bm25 column weight) の実行時パラメータ。
///
/// feature-47 以前はすべてコンパイル時定数だった。`[search.fusion]` から
/// 設定できるようにするため、`SearchFilters` (feature-26) と同じ
/// 「引数 1 個に集約して渡す」方式で db 層に注入する。`Database` の
/// フィールドにはしない — `Database` は drop 順序に依存する手動 `Drop`
/// impl を持っており (db.rs の struct 宣言コメント参照)、フィールド追加は
/// その制約と干渉するため。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FusionParams {
    /// RRF の定数項 k。小さいほど「片方の検索器が確信を持って 1 位に出した
    /// 文書」を上位へ救い、大きいほど両リスト掲載 (合意) を重視する。
    pub rrf_k: f32,
    /// FTS5 bm25 の heading 列重み。
    pub bm25_heading_weight: f32,
    /// 同 context 列重み。
    pub bm25_context_weight: f32,
    /// 同 content 列重み。
    pub bm25_content_weight: f32,
}

impl Default for FusionParams {
    /// k=60 は RRF 原論文および主要実装 (Elasticsearch `rank_constant` /
    /// Milvus / Vespa / LanceDB) の慣例値。bm25 の列順・既定重みは
    /// `fts_chunks` の CREATE 順 (heading, context, content) と一致させる。
    fn default() -> Self {
        Self {
            rrf_k: 60.0,
            bm25_heading_weight: 2.0,
            bm25_context_weight: 1.0,
            bm25_content_weight: 1.0,
        }
    }
}

/// `fetch_embeddings_by_chunk_ids` の IN 句 batch サイズ。
/// SQLite `SQLITE_MAX_VARIABLE_NUMBER` は modern SQLite で 32766 だが、
/// 余裕を持たせ + prepared statement の準備コストとのバランスで 500 を採用。
/// 典型的な MMR pool (≤ 500) では 1 round-trip で済み、高 limit (limit=10000
/// で pool=50000 等) でも 100 回程度の round-trip で完了する。
const EMBEDDING_FETCH_BATCH: usize = 500;

// ---------------------------------------------------------------------------
// Public result types
// ---------------------------------------------------------------------------

/// A single vector-search hit returned by [`Database::search_similar`].
#[derive(Debug, Clone)]
pub struct SearchResult {
    pub score: f32,
    pub content: String,
    pub heading: Option<String>,
    /// F-41 PR-2: `chunks.document_id` を SQL の `SELECT` で carry し、
    /// MMR pool 構築時の N+1 lookup (`lookup_document_id_by_path`) を回避。
    /// rename race の `unwrap_or(0)` collision (F-44) も同時に消える。
    pub document_id: i64,
    pub path: String,
    pub title: Option<String>,
    pub topic: Option<String>,
    pub date: Option<String>,
    pub tags: Vec<String>,
    /// feature-46: contextualized retrieval 用の context prefix (chunk 生成時に
    /// LLM が付与)。`None` = context 機能 off の DB / context なし chunk。
    /// reranker 入力合成にのみ使い、`SearchHit` へは carry しない (API 不変)。
    pub context_text: Option<String>,
    /// (feature-56) 1-based inclusive line range of the chunk in its source file.
    /// `None` for prose, and for code chunks indexed before this column existed.
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    /// (feature-56) The grammar's word for the kind of definition this chunk holds.
    /// `None` for prose and for chunks that are not a definition.
    pub symbol_kind: Option<String>,
    /// (feature-66) Where each table row of a `.docx` / `.pptx` chunk sits in `content`, in
    /// bytes. `None` = not computed: other formats, rows written before the column existed,
    /// and a stored value that does not fit `content`, so every span handed out can be sliced.
    /// Not carried into [`SearchHit`]: the MCP responses do not change.
    pub table_rows: Option<Vec<TableRowSpan>>,
}

/// (feature-66) The [`SearchResult::table_rows`] of a chunk, from its stored `chunks.table_rows`
/// text (the first argument) and its text `content`: the decoded spans, or `None` (not
/// computed) for NULL, for a value that is not a JSON array of spans, and for spans that do not
/// keep the span contract over `content` ([`crate::parser::table_rows_fit`]: in bounds, whole
/// lines, in order, tables numbered without a gap). Never an error: an unusable value must not stop a
/// search, and a reader given `None` falls back to its own reading.
pub(crate) fn table_rows_for(raw: Option<&str>, content: &str) -> Option<Vec<TableRowSpan>> {
    let spans: Vec<TableRowSpan> = serde_json::from_str(raw?).ok()?;
    crate::parser::table_rows_fit(content, &spans).then_some(spans)
}

/// `SearchHit.content` (UTF-8) 内の byte offset 範囲。
/// `start` / `end` は **必ず char (UTF-8 codepoint) 境界に一致**することを
/// 計算側が保証する。クライアントは `content.get(start..end).unwrap_or("")`
/// で安全に slice すべき。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MatchSpan {
    pub start: usize,
    pub end: usize,
}

/// Parent retriever が `SearchHit.content` を表示拡張した範囲のメタデータ。
/// `Option<ExpandedRange>` として `SearchHit` に持たせる。
///
/// - `None` (or 不在 — `skip_serializing_if`): Parent retriever off or 元 chunk のまま
/// - `Adjacent { from_index, to_index }`: 隣接 chunk と merge。`from_index` /
///   `to_index` は `chunks.chunk_index` (DB 列値、0-indexed)。inclusive range
/// - `WholeDocument { total_chunks }`: 同 doc 全 chunk を連結。`total_chunks`
///   は doc 内 chunk 数 (variant payload からは derive 不能なので保持)
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExpandedRange {
    Adjacent { from_index: usize, to_index: usize },
    WholeDocument { total_chunks: usize },
}

/// JSON-serializable view of [`SearchResult`]. DB 層 (rusqlite) は `serde` 非依存
/// のままにしておき、API / CLI への露出はこの型を経由する。
///
/// フィールドは `SearchResult` と同形。`From<SearchResult>` で移し替えるだけ。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SearchHit {
    pub score: f32,
    pub path: String,
    pub title: Option<String>,
    pub heading: Option<String>,
    pub topic: Option<String>,
    pub date: Option<String>,
    pub tags: Vec<String>,
    pub content: String,

    /// `null` (省略) = 未計算 (機能非対応 — non-ASCII term を含む query) /
    /// `[]` = 計算済みだが一致なし / `[{...}]` = 計算済みでマッチあり。
    /// **Serialize 時は `None` で key 不在になる** (`null` ではない)。
    /// Deserialize 側は `null` と key 不在を区別しない (どちらも None)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_spans: Option<Vec<MatchSpan>>,

    /// Parent retriever expansion metadata. None when expansion is off
    /// or the hit chunk was not expanded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded_from: Option<ExpandedRange>,

    /// (feature-56) Where in the source file this chunk is, 1-based and inclusive.
    ///
    /// Absent — the key itself, not a `null` — for anything that did not come from a source
    /// file, which is every hit in a prose knowledge base. Describes the chunk rather than
    /// the definition: a doc comment pulled in above a function is inside the range, and a
    /// long function split across chunks gives each piece its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,

    /// (feature-56) What kind of definition this chunk holds, in the grammar's own
    /// vocabulary (`function` / `class` / `method` / `constant` …). Absent for chunks that
    /// are not a definition, and for every non-code hit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_kind: Option<String>,
}

impl From<SearchResult> for SearchHit {
    fn from(r: SearchResult) -> Self {
        Self {
            score: r.score,
            path: r.path,
            title: r.title,
            heading: r.heading,
            topic: r.topic,
            date: r.date,
            tags: r.tags,
            content: r.content,
            match_spans: None,
            expanded_from: None,
            // (feature-56) Carried rather than defaulted: this is the one conversion every
            // hit passes through on its way out, so dropping them here would make the columns
            // unreachable from the API no matter what the parser wrote.
            start_line: r.start_line,
            end_line: r.end_line,
            symbol_kind: r.symbol_kind,
        }
    }
}

/// Parent retriever 用 chunk row 抜粋。`fetch_chunks_by_index_range` の戻り値要素。
///
/// Display-time content expansion で隣接 chunk を読み取るために必要な
/// 最小フィールドのみ。`level` は legacy DB (feature-28 以前) では NULL に
/// なる可能性があるため、`Option<u8>` として返す。
///
/// 行メタ 3 つも「最小」に入る: 展開後の [`SearchHit`] が主張する `start_line` /
/// `end_line` / `symbol_kind` は、**その content を実際に作った chunk 群**から
/// 作り直す必要があり (AV-08)、材料はここ以外から取れない。入力 hit の値を
/// 継承すると、返した本文とずれたまま残る。
#[derive(Debug, Clone)]
pub struct ChunkRow {
    pub chunk_index: i64,
    pub content: String,
    pub token_count: Option<i64>,
    pub level: Option<u8>,
    /// (feature-56) prose chunk と、この列が出来る前に書かれた code chunk では NULL。
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    pub symbol_kind: Option<String>,
}

/// index の context 適用状態 (feature-46)。`index_meta.context_mode` に永続化する。
/// - `Off`: context を embedding / FTS に使わない (legacy DB は grandfather でここ)
/// - `Static`: parser 生成の静的 context を embedding + FTS + reranker に注入
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMode {
    Off,
    Static,
}

impl ContextMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Static => "static",
        }
    }
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "static" => Some(Self::Static),
            _ => None,
        }
    }
}

/// A declared-field filter, normalised the one way both surfaces use
/// (feature-58): key → the values that count, in the order they were given,
/// without duplicates, and never empty. The command line builds it from
/// repeated `--field key=value`, the MCP tool from a `fields` object; both go
/// through [`normalize_field_filters`] so the two cannot disagree.
pub type FieldFilters = std::collections::BTreeMap<String, Vec<String>>;

/// Build a [`FieldFilters`] from raw `(key, values)` pairs. The same key
/// given twice is one entry with the lists joined; a duplicate value is kept
/// once, at its first occurrence; a key left with no value is dropped,
/// because it would narrow nothing and the echo reports what had an effect.
///
/// (codex P2 round 8 on PR #291) Dedup goes through a per-key `seen` set
/// rather than `Vec::contains`: a linear scan per value makes the whole
/// function O(n²) in the list's length, and [`crate::server::validate_raw_field_filters`]
/// exists precisely so the *raw* list is bounded before this function ever
/// runs -- a caller could still hand this function a large list directly, so
/// the O(n) shape belongs here, not only at the validation boundary.
pub fn normalize_field_filters<I>(raw: I) -> FieldFilters
where
    I: IntoIterator<Item = (String, Vec<String>)>,
{
    let mut out = FieldFilters::new();
    let mut seen: std::collections::HashMap<String, std::collections::HashSet<String>> =
        std::collections::HashMap::new();
    for (key, values) in raw {
        let entry = out.entry(key.clone()).or_default();
        let seen_values = seen.entry(key).or_default();
        for v in values {
            if seen_values.insert(v.clone()) {
                entry.push(v);
            }
        }
    }
    out.retain(|_, v| !v.is_empty());
    out
}

/// Search 系 API に渡す filter 引数の集約。
///
/// 既存の category / topic / min_quality に加え、feature-26 で path_globs /
/// tags_any / tags_all / date_from / date_to を追加した。引数が増えすぎて
/// `clippy::too_many_arguments` 連発と可読性悪化を招くため、構造体 1 個に統合。
///
/// `Default` 実装で「すべてフィルタ無効」を表現する。
#[derive(Debug, Default, Clone)]
pub struct SearchFilters<'a> {
    pub category: Option<&'a str>,
    pub topic: Option<&'a str>,
    pub min_quality: f32,
    pub path_globs: Option<&'a CompiledPathGlobs>,
    pub tags_any: &'a [String],
    pub tags_all: &'a [String],
    pub date_from: Option<&'a str>,
    pub date_to: Option<&'a str>,
    /// Declared-field filter (feature-58): every entry must match (AND), an
    /// entry matches when the document holds one of its values (OR). `None`
    /// and an empty map are the same: no filter.
    pub fields: Option<&'a FieldFilters>,
    /// The exclusion form: a document holding one of the values of any entry
    /// is dropped; a document without the key survives.
    pub fields_not: Option<&'a FieldFilters>,
}

impl<'a> SearchFilters<'a> {
    /// いずれかのフィルタが指定されているか。over-fetch 判定で使う。
    ///
    /// 注: `min_quality > 0.0` も含める。feature-25 以前は category/topic
    /// だけで判定していたが、feature-26 で新フィルタ (path_globs/tags/date)
    /// と一緒に扱う形に統合した。`min_quality` 単体指定でも over-fetch
    /// が発動する (`FILTER_OVERFETCH_CAP` で頭打ち、害は低い)。
    ///
    /// 「どの文書を検索するかを決めるフィルタがあるか」は別の問いで、
    /// [`Self::has_scope`] が答える。
    pub fn has_any(&self) -> bool {
        self.category.is_some()
            || self.topic.is_some()
            || self.min_quality > 0.0
            || self.path_globs.is_some()
            || !self.tags_any.is_empty()
            || !self.tags_all.is_empty()
            || self.date_from.is_some()
            || self.date_to.is_some()
            || self.fields.is_some_and(|f| !f.is_empty())
            || self.fields_not.is_some_and(|f| !f.is_empty())
    }

    /// Whether a filter decides **which documents** are searched: category, topic, path
    /// globs, tags or a date bound. A search then reads the ids of those documents first
    /// and takes its candidates from them only (kuriya 1327).
    ///
    /// Not `min_quality`: it is about a chunk, and it is on by default, so every ordinary
    /// search would read the documents table. Not `fields` / `fields_not` on their own:
    /// both legs already apply those in SQL. Beside one of the filters above they become
    /// part of the scope.
    pub(crate) fn has_scope(&self) -> bool {
        self.category.is_some()
            || self.topic.is_some()
            || self.path_globs.is_some()
            || !self.tags_any.is_empty()
            || !self.tags_all.is_empty()
            || self.date_from.is_some()
            || self.date_to.is_some()
    }
}

/// `path_globs` の include / exclude を 2 本の GlobSet に分けてコンパイル
/// したもの。Task 3 で実体化される。Task 1 では空のスタブ。
#[derive(Debug, Default, Clone)]
pub struct CompiledPathGlobs {
    pub include: Option<globset::GlobSet>,
    pub exclude: Option<globset::GlobSet>,
}

impl CompiledPathGlobs {
    pub fn matches(&self, path: &str) -> bool {
        let included = match &self.include {
            Some(set) => set.is_match(path),
            None => true,
        };
        let excluded = match &self.exclude {
            Some(set) => set.is_match(path),
            None => false,
        };
        included && !excluded
    }
}

impl Database {
    /// Run one statement directly, for tests that need to put the index into a
    /// state no code path produces on purpose.
    ///
    /// `doctor`'s whole job is noticing that `chunks`, `vec_chunks` and
    /// `fts_chunks` have stopped agreeing, and every write path in this module
    /// exists to keep them agreeing — so the only way to test the detection is
    /// to break the invariant deliberately. Test-only, like
    /// `KbServerShared::for_test`.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn execute_for_test(&self, sql: &str) -> Result<()> {
        self.conn.execute_batch(sql)?;
        Ok(())
    }
}

/// The answer to one of `groove doctor`'s integrity questions (feature-51).
///
/// `count` is every row that matched; `samples` is the first few, so a report
/// can name something concrete without printing an unbounded list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IntegrityScan {
    pub count: u64,
    pub samples: Vec<String>,
}

impl IntegrityScan {
    pub fn is_clean(&self) -> bool {
        self.count == 0
    }
}

/// The declared-field set as one moment of the index (D-19): what
/// `index_meta.declared_fields` holds (`None` = absent, the pending state),
/// whether a refresh pass token is stored, and how many `document_fields`
/// value rows exist. Produced only by [`Database::declared_fields_snapshot`],
/// which reads all three in a single statement -- see its doc for why the
/// three single-key readers must not be combined by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredFieldsSnapshot {
    pub recorded: Option<String>,
    pub pass_open: bool,
    pub rows: u64,
}

/// The one decoder for `index_meta.declared_fields` (GitHub Codex P1 on PR
/// #299): the indexer's watcher paths, `groove doctor` and `groove status` all
/// read the same stored JSON list, and a change to how it is validated or
/// normalised must reach all three at once. A value that is not a JSON list
/// is an error, not an empty set -- every caller treats it as "could not
/// read", never as a finding or a count.
pub fn decode_declared_fields(json: &str) -> Result<Vec<String>> {
    serde_json::from_str(json)
        .with_context(|| format!("index_meta.declared_fields is not a JSON list: {json}"))
}

/// One directory beneath a `(category, topic)` group, as
/// [`Database::list_topics`] reports it in [`TopicInfo::children`].
///
/// `Eq` so a test can compare a whole subtree at once: the tree is a value,
/// and asserting on it field by field is how a missing level goes unnoticed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicNode {
    /// The path segment, without slashes.
    pub segment: String,
    /// Documents whose path has this directory as a prefix, at any depth
    /// beneath it.
    pub file_count: u32,
    /// The directories directly beneath this one, sorted by segment.
    pub children: Vec<TopicNode>,
}

/// Topic/category grouping returned by [`Database::list_topics`].
#[derive(Debug, Clone)]
pub struct TopicInfo {
    pub category: Option<String>,
    pub topic: Option<String>,
    pub file_count: u32,
    pub last_updated: Option<String>,
    pub titles: Vec<String>,
    /// The directory tree beneath this group, sorted by segment at every
    /// level. Empty when every document in the group sits directly in the
    /// group's own directory.
    pub children: Vec<TopicNode>,
}

/// `documents.path` -> `(documents.id, documents.content_hash)`, read in one statement
/// by [`Database::all_path_ids_hashes`].
pub type PathIdHash = std::collections::HashMap<String, (i64, String)>;

/// What one batch of [`Database::delete_documents_if_unchanged`] did.
#[derive(Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CasDelete {
    /// Deleted, in the order of its `expected` argument.
    pub deleted: Vec<String>,
    /// Present but with another `(id, content_hash)`: kept.
    pub kept_changed: u32,
    /// The paths counted in `kept_changed`, in the order of its `expected` argument.
    pub kept: Vec<String>,
}

/// What [`Database::rename_documents_checked`] did with each `(old, new)` pair, in the
/// order of its `pairs` argument.
#[derive(Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CheckedRenames {
    /// Renamed: the old row still had the snapshot's `(id, content_hash)` and the new
    /// path was free.
    pub applied: Vec<(String, String)>,
    /// Left as they were: the old row was gone or changed, or a row was at the new path.
    pub skipped: Vec<(String, String)>,
}

// feature-48: `sanitize_fts_query` はここにあったが、クエリ全体を単一 phrase 化する
// その規則こそが「自然文クエリで FTS 候補が 0 件になる」原因だったので、
// `db/fts_query.rs` の `parse_query` に置き換えた。旧規則自体は
// `fallback_whole_query` として同モジュールに残っている (token 化で phrase が
// 1 つも作れなかったときの逃げ道)。

// ---------------------------------------------------------------------------
// Extension loading (once per process)
// ---------------------------------------------------------------------------

static INIT_VEC: Once = Once::new();

// sqlite-vec crate (0.1.x) は `lib.rs` で `fn sqlite3_vec_init()` を引数なし
// として宣言しているため、そのまま `sqlite3_auto_extension` に渡すには
// transmute が必要だった。ここでは SQLite 拡張エントリポイントの正しい ABI
// で同シンボルを再宣言することで、transmute を用いずに関数ポインタとして
// 渡せるようにする。
//
// `#[link(name = "sqlite_vec0")]` は sqlite-vec crate 側の build.rs で用意
// される静的ライブラリを引くためのもの。sqlite-vec crate 側の関数を直接
// 呼ばなくなると dead-code eliminate でリンクから落ちることがあるため、
// こちらでも同じ lib を link 指定する。
//
// `kind = "static"` は sqlite-vec 0.1.x の build.rs が `cc::Build::compile()`
// で静的 .lib を emit している前提に揃えている。将来 sqlite-vec が dylib に
// 切り替えたら rustc が link 種別衝突エラーを出すので、その時点でこちらも
// 追随する。
#[link(name = "sqlite_vec0", kind = "static")]
unsafe extern "C" {
    fn sqlite3_vec_init(
        db: *mut rusqlite::ffi::sqlite3,
        pz_err_msg: *mut *mut std::ffi::c_char,
        p_api: *const rusqlite::ffi::sqlite3_api_routines,
    ) -> std::ffi::c_int;
}

fn ensure_vec_extension() {
    INIT_VEC.call_once(|| unsafe {
        rusqlite::ffi::sqlite3_auto_extension(Some(sqlite3_vec_init));
    });
}

// ---------------------------------------------------------------------------
// Database
// ---------------------------------------------------------------------------

/// Thin wrapper around a rusqlite [`Connection`] that owns the SQLite schema
/// (documents, chunks, vec_chunks, index_meta) and exposes CRUD + vector-search
/// helpers.
pub struct Database {
    // F-63: field 宣言順は **`conn` を第 1、`tags_parse_failures` を第 2 に固定**。
    // Rust の drop 順序は宣言順の逆 = `tags_parse_failures` (AtomicU64) が先に
    // drop され、`conn` (rusqlite::Connection) は後で drop される。本 struct の
    // 手動 `Drop` impl は `self.conn.execute(...)` で counter を `index_meta` に
    // best-effort flush するため、`conn` が生存している必要がある。field 順序を
    // 逆転させると、`Connection::drop` が先に走って ROLLBACK が発火する罠が出る
    // (= 本 spec を必ず再 review すること)。
    conn: Connection,
    /// `parse_tags_json` 失敗カウンタ (F-63)。session 中は atomic increment、
    /// `Database::open` 起動時に `index_meta` から read、`Database::drop` で
    /// best-effort flush。silent fail-open の visibility 確保。
    tags_parse_failures: AtomicU64,
}

/// RRF score の HashMap と row HashMap を受け取り、score DESC + id ASC の
/// 順序で `Vec<(i64, SearchResult)>` を返す。`limit=Some(n)` で上位 n 件に
/// truncate、`None` なら全件返す (MMR-off bypass / `_unbounded` で利用)。
///
/// HashMap iteration の非決定性に依存しないよう、tie-break で id を使い
/// プラットフォーム / 入力順に依存しない出力を保証する (invariant #1)。
///
/// production 経路は feature-47 で [`fuse_rrf`] へ移行した。本関数は
/// `fuse_rrf` の等価性を照合する **oracle** としてテストからのみ参照される
/// (同ファイルの `dummy_search_result_for_id` と同じ扱い)。
#[cfg(test)]
fn rrf_topk(
    mut scores: HashMap<i64, f32>,
    mut rows: HashMap<i64, SearchResult>,
    limit: Option<u32>,
) -> Vec<(i64, SearchResult)> {
    let mut merged: Vec<(i64, f32)> = scores.drain().collect();
    merged.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    if let Some(n) = limit {
        merged.truncate(n as usize);
    }
    merged
        .into_iter()
        .filter_map(|(id, rrf)| {
            rows.remove(&id).map(|mut r| {
                r.score = rrf;
                (id, r)
            })
        })
        .collect()
}

/// RRF の中核演算。2 本の rank list (要素は `chunk_id`、先頭が rank 0) を
/// `1 / (k + rank + 1)` で加算融合し、**score DESC + chunk_id ASC** の順に
/// 並べた `(chunk_id, rrf_score)` を返す。`limit=Some(n)` で上位 n 件に
/// truncate、`None` なら全件。
///
/// `SearchResult` に触れないので、`groove tune` が同一の候補リストへ複数の
/// `rrf_k` を再適用するときに候補プールを clone せずに済む (feature-47 D-5 /
/// D-10)。スコア累算は production 挙動を変えないため **f32 のまま**。
pub(crate) fn fuse_rrf_ids(
    vec_ids: &[i64],
    fts_ids: &[i64],
    rrf_k: f32,
    limit: Option<u32>,
) -> Vec<(i64, f32)> {
    let mut scores: HashMap<i64, f32> = HashMap::new();
    for (rank, id) in vec_ids.iter().enumerate() {
        *scores.entry(*id).or_insert(0.0) += 1.0 / (rrf_k + (rank as f32) + 1.0);
    }
    for (rank, id) in fts_ids.iter().enumerate() {
        *scores.entry(*id).or_insert(0.0) += 1.0 / (rrf_k + (rank as f32) + 1.0);
    }
    let mut merged: Vec<(i64, f32)> = scores.into_iter().collect();
    // HashMap iteration の非決定性に依存しないよう id で tie-break する
    // (rrf_topk と同一の全順序、invariant #1)。
    merged.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    if let Some(n) = limit {
        merged.truncate(n as usize);
    }
    merged
}

/// [`fuse_rrf_ids`] の結果に `SearchResult` を貼り直すラッパ。
///
/// **truncate 後の勝者だけを clone する** ので、production 経路で増える
/// allocation は最大 `limit` 件 (既定 10) に収まる (feature-47 D-5)。
/// 同一 chunk が両リストに現れた場合の row は **vec 側を優先** する
/// (旧 inline 実装が vec → fts の順に `rows.entry(id).or_insert(row)` を
/// 回していた挙動と同一)。
fn fuse_rrf(
    vec_hits: &[(i64, SearchResult)],
    fts_hits: &[(i64, SearchResult)],
    rrf_k: f32,
    limit: Option<u32>,
) -> Vec<(i64, SearchResult)> {
    let vec_ids: Vec<i64> = vec_hits.iter().map(|(id, _)| *id).collect();
    let fts_ids: Vec<i64> = fts_hits.iter().map(|(id, _)| *id).collect();
    let ranked = fuse_rrf_ids(&vec_ids, &fts_ids, rrf_k, limit);

    let mut rows: HashMap<i64, &SearchResult> = HashMap::new();
    for (id, row) in vec_hits.iter().chain(fts_hits.iter()) {
        rows.entry(*id).or_insert(row);
    }

    ranked
        .into_iter()
        .filter_map(|(id, rrf)| {
            rows.get(&id).map(|row| {
                let mut r = (*row).clone();
                r.score = rrf;
                (id, r)
            })
        })
        .collect()
}

/// [`Database::chunk_texts_with_context_for_path`] の戻り値の要素型:
/// `(heading, content, context_text)`。
pub type ChunkTextWithContext = (Option<String>, String, Option<String>);

/// 融合前の候補リスト 1 本分 (`(chunk_id, SearchResult)` の列)。
/// `clippy::type_complexity` 回避のための alias
/// (`parser::markdown::RawChunk` と同じ扱い)。
pub(crate) type CandidateHits = Vec<(i64, SearchResult)>;

/// The file at `path` exists but SQLite cannot read it as a database
/// (`SQLITE_NOTADB` or `SQLITE_CORRUPT`).
///
/// A typed error rather than a message so that `groove index --force` can
/// tell this case apart from every other open failure and replace the file
/// (#253). The index is derived from the corpus, so replacing it loses
/// nothing -- but only this case is safe to act on; a directory in the way,
/// a permission problem or a failed migration must still stop the run.
#[derive(Debug)]
pub struct CorruptDatabase {
    path: String,
    detail: String,
}

impl CorruptDatabase {
    /// The file that could not be read.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// `Some` when `err` is SQLite reporting that the file is not a database.
    fn from_init_error(path: &str, err: &anyhow::Error) -> Option<Self> {
        use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
        match err.downcast_ref::<rusqlite::Error>()? {
            rusqlite::Error::SqliteFailure(ffi, msg)
                if matches!(ffi.code, NotADatabase | DatabaseCorrupt) =>
            {
                Some(Self {
                    path: path.to_string(),
                    detail: msg.clone().unwrap_or_else(|| ffi.to_string()),
                })
            }
            _ => None,
        }
    }
}

// One line on purpose: `groove doctor` prints it through `{:#}`, which joins
// the chain with `: `, and a message that names the file *and* the two ways
// out is the whole fix -- the file lives in the parent of `--kb-path`, which
// is the half a user cannot guess.
impl std::fmt::Display for CorruptDatabase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} is not a usable SQLite database ({}). The index is derived from the corpus \
             and can be rebuilt: delete that file (and any -wal / -shm beside it) and run \
             `groove index --kb-path <path>` again, or run \
             `groove index --kb-path <path> --force` to replace it",
            self.path, self.detail
        )
    }
}

impl std::error::Error for CorruptDatabase {}

/// The file `<db>.replace-lock`, held while [`Database::open_or_replace_corrupt`]
/// deletes and recreates a database. `create_new` is atomic on every
/// platform, so exactly one process gets past [`ReplaceLock::acquire`];
/// the other fails naming the lock rather than waiting, since the window is
/// milliseconds and a stale lock (a run killed inside it) needs a person to
/// look. Removed on drop, on the error paths too.
struct ReplaceLock(std::path::PathBuf);

impl ReplaceLock {
    fn acquire(db_path: &str) -> Result<Self> {
        let lock = format!("{db_path}.replace-lock");
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
        {
            Ok(_) => Ok(Self(lock.into())),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => anyhow::bail!(
                "{lock} exists: another `groove index --force` is replacing {db_path}. \
                 If none is running, that run was interrupted; delete the lock file and retry"
            ),
            Err(e) => Err(anyhow::Error::new(e).context(format!("failed to create {lock}"))),
        }
    }
}

impl Drop for ReplaceLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The suffixes [`remove_database_files`] appends to the database path, in
/// the order it removes them: `-shm`, `-wal`, then the database itself.
pub(crate) const DATABASE_FILE_SUFFIXES: [&str; 3] = ["-shm", "-wal", ""];

/// Delete the database at `path` and its `-wal` / `-shm` sidecars. Two
/// callers: [`Database::open_or_replace_corrupt`], so it can create the
/// database afresh, and `groove service uninstall --purge`, which must not
/// leave the WAL's committed pages behind (kuriya #645). A missing file is
/// fine; any other failure stops at that file and returns the error, naming
/// the file.
///
/// Least to most valuable (codex P2 on #284, twice): the `-shm` index is
/// rebuilt from the WAL, the WAL carries committed pages, the database is
/// the file itself. A removal that fails (locked, or owned by someone else)
/// then leaves everything more valuable still on disk instead of a
/// half-deleted set -- and a stale WAL beside a recreated database is the
/// one leftover that could poison the replacement.
///
/// Separate from the open so the order can be tested without SQLite in the
/// way: on unix, SQLite opens the WAL before it reads the header, so a
/// directory where `-wal` should be makes the open fail as "cannot open"
/// rather than "not a database", and the removal is never reached.
pub(crate) fn remove_database_files(path: impl AsRef<std::path::Path>) -> Result<()> {
    let path = path.as_ref();
    for suffix in DATABASE_FILE_SUFFIXES {
        let mut victim = path.as_os_str().to_os_string();
        victim.push(suffix);
        let victim = std::path::PathBuf::from(victim);
        match std::fs::remove_file(&victim) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(
                    anyhow::Error::new(e).context(format!("failed to remove {}", victim.display()))
                );
            }
        }
    }
    Ok(())
}

impl Database {
    /// Open (or create) a file-backed database at `path`.
    ///
    /// A file that SQLite cannot read as a database fails with
    /// [`CorruptDatabase`], which names the file and the remedy. Nothing is
    /// deleted here; [`Database::open_or_replace_corrupt`] is the call that
    /// replaces it, and only `index --force` makes that call.
    ///
    /// Keeping to one writer is the caller's job. The binary opens through
    /// [`Database::open_writer`] or [`Database::open_read_only`] instead (ADR-0031).
    pub fn open(path: &str) -> Result<Self> {
        ensure_vec_extension();
        let conn =
            Connection::open(path).with_context(|| format!("failed to open database at {path}"))?;
        // F-63: AtomicU64 は **session-local delta** として 0 で start。
        // 過去 session の永続値は `tags_parse_failure_count()` が DB read 時に
        // 直接合算するため、startup restore は不要 (= codex P2 fix、
        // multi-instance での last-writer-wins を防ぐ)。
        let db = Self {
            conn,
            tags_parse_failures: AtomicU64::new(0),
        };
        // `Connection::open` does not read the file header, so a file that is
        // not a database gets this far and fails on the first statement `init`
        // runs (#253). That is why the corruption check sits here, not above.
        if let Err(err) = db.init() {
            return Err(match CorruptDatabase::from_init_error(path, &err) {
                Some(corrupt) => anyhow::Error::new(corrupt),
                None => err.context(format!("failed to initialise database at {path}")),
            });
        }
        Ok(db)
    }

    /// [`Database::open`], except that a file SQLite cannot read as a database
    /// is deleted -- together with its `-wal` / `-shm` sidecars -- and
    /// created afresh. The flag says whether that happened, so the caller can
    /// say so on stderr.
    ///
    /// Only `groove index --force` calls this (#253): the index is derived
    /// from the corpus and `--force` already means "start over", so replacing
    /// a file that cannot be opened is what the flag promised. Every other
    /// failure to open is returned unchanged; in particular nothing is deleted
    /// over an error that is not corruption.
    ///
    /// Two `--force` runs on the same file are serialised by
    /// [`ReplaceLock`] (codex P2 on #284, rounds 3 and 4): the lock is taken
    /// before the first look, so a run never opens a file another run is in
    /// the middle of replacing -- on Windows that open would hold the file
    /// against the deletion -- and never opens a half-made replacement. The
    /// second run waits for nothing, it fails naming the lock. The lock
    /// covers the open, not the indexing that follows: two runs that both
    /// get a database to open then race exactly as two `--force` runs on a
    /// healthy file always have.
    pub fn open_or_replace_corrupt(path: &str) -> Result<(Self, bool)> {
        let _lock = ReplaceLock::acquire(path)?;
        match Self::open(path) {
            Ok(db) => return Ok((db, false)),
            Err(err) if err.downcast_ref::<CorruptDatabase>().is_none() => return Err(err),
            Err(_) => {}
        }
        // The failed `open` dropped its connection with the error, so the
        // file is closed here -- Windows refuses to delete an open one.
        remove_database_files(path)
            .with_context(|| format!("could not clear {path} so it could be replaced"))?;
        let db = Self::open(path)
            .with_context(|| format!("failed to create a replacement database at {path}"))?;
        Ok((db, true))
    }

    /// Open an in-memory database (useful for tests).
    pub fn open_in_memory() -> Result<Self> {
        ensure_vec_extension();
        let conn = Connection::open_in_memory().context("failed to open in-memory database")?;
        // F-63: AtomicU64 は session-local delta、startup restore 不要 (= codex P2 fix)
        let db = Self {
            conn,
            tags_parse_failures: AtomicU64::new(0),
        };
        db.init()?;
        Ok(db)
    }

    /// 上位レイヤ (indexer / watcher) が「複数の `upsert_document` /
    /// `insert_chunk` 呼び出しを 1 つの atomic 単位として扱いたい」時に
    /// 使う tx ハンドル。返り値の `Transaction` を保持している間、各 db API
    /// 呼び出しは同じ tx に participate する (autocommit-aware なので
    /// `upsert_document` / `insert_chunk` は内側でネスト tx を張らない)。
    ///
    /// 通常の Drop は **rollback**。成功時は `tx.commit()` を必ず呼ぶこと。
    pub fn begin_transaction(&self) -> Result<rusqlite::Transaction<'_>> {
        Ok(self.conn.unchecked_transaction()?)
    }

    /// [`Self::begin_transaction`], but `BEGIN IMMEDIATE`: the write lock is taken
    /// **before the first statement**, so what the transaction then reads is what
    /// it will write over -- no other connection (another process included) can
    /// commit in between (local Codex on PR #291 after round 12). For a
    /// read-then-decide-then-write sequence a deferred transaction is not enough:
    /// under WAL its reads run on a snapshot and the write only takes the lock
    /// afterwards, so a writer that committed in the gap is either invisible to
    /// the decision or turns the write into `SQLITE_BUSY_SNAPSHOT`. The connection's
    /// busy timeout ([`Self::init`]) makes this wait rather than fail when the
    /// lock is held.
    pub fn begin_immediate_transaction(&self) -> Result<rusqlite::Transaction<'_>> {
        Ok(rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?)
    }

    /// `Some(BEGIN IMMEDIATE)` when the connection is in autocommit, `None` inside a caller's transaction
    /// (which the caller's statements then join). For the self-wrapping writes whose first statement reads.
    ///
    /// A deferred transaction that has read cannot wait for the write lock: SQLite does not
    /// run the busy handler for a read transaction's upgrade to a write, so the write returns
    /// `SQLITE_BUSY` at once while another connection holds the lock (or
    /// `SQLITE_BUSY_SNAPSHOT` once it has committed). Taking the lock at `BEGIN` makes the
    /// call wait on the busy timeout instead, and its reads see what it writes over.
    pub(crate) fn begin_local_immediate(&self) -> Result<Option<rusqlite::Transaction<'_>>> {
        if self.conn.is_autocommit() {
            Ok(Some(self.begin_immediate_transaction()?))
        } else {
            Ok(None)
        }
    }

    /// 開いたまま残った transaction を巻き戻す (BU-18)。
    ///
    /// 通常、unwind は `Transaction` の Drop を走らせるので ROLLBACK は自動で
    /// 発行される。**残るのはそれが失敗した時**で、rusqlite は Drop 中の
    /// エラーを握り潰すため、呼び出し側からは成功と区別がつかない
    /// (`mem::forget` 等でハンドルごと落とした場合も同じ状態になる)。
    ///
    /// mutex 越しに共有された `Database` はスレッドが panic しても drop され
    /// ないので、開きっぱなしの transaction はプロセスが終わるまで残る。
    /// `&self` API は autocommit-aware で「開いていれば参加する」設計なので、
    /// 以後の書き込みは全部そこに吸い込まれ、誰も commit しないまま消える。
    ///
    /// `true` = 実際に巻き戻した。**poison から復帰した直後にだけ呼ぶ**想定
    /// (`crate::poison::recover_db`)。呼び出し側が保持中の transaction を
    /// 誤って潰さないよう、通常経路からは呼ばないこと。
    pub fn rollback_if_transaction_open(&self) -> Result<bool> {
        if self.conn.is_autocommit() {
            return Ok(false);
        }
        self.conn.execute_batch("ROLLBACK")?;
        Ok(true)
    }

    /// IMMEDIATE (RESERVED lock) トランザクションを開始する (feature-46)。
    /// FTS 3 列 migration の double-checked locking (§4.4) で書き手を単一化する
    /// ために使う (`ensure_fts_context_column` が消費)。`&self` で呼べるよう
    /// `unchecked_transaction` 系の `Transaction::new_unchecked` を behavior=Immediate
    /// で使う (`transaction_with_behavior` は `&mut Connection` 要求で不可)。
    /// 通常 Drop は rollback。成功時は `tx.commit()` を呼ぶこと。
    fn begin_immediate_tx(&self) -> Result<rusqlite::Transaction<'_>> {
        Ok(rusqlite::Transaction::new_unchecked(
            &self.conn,
            TransactionBehavior::Immediate,
        )?)
    }
}

impl Drop for Database {
    /// F-63: session shutdown 時に `tags_parse_failures` の最新値を
    /// `index_meta` に best-effort flush する。
    ///
    /// **設計上の注意**:
    /// - drop 中の panic は process abort になるため、`expect` / `unwrap` は禁止。
    ///   SQLite write が失敗しても `tracing::warn!` で log するだけで握り潰す。
    /// - `Database` struct の field 宣言順 (= `conn` 第 1、`tags_parse_failures`
    ///   第 2) に依存している。Rust の drop 順序は宣言順の逆なので、本 impl が
    ///   走るタイミングでは `conn` (= `rusqlite::Connection`) はまだ生存している。
    fn drop(&mut self) {
        let delta = self.tags_parse_failures.load(Ordering::Relaxed);
        if delta == 0 {
            // session 中に increment ゼロなら SQL roundtrip skip。
            return;
        }
        // codex P2 fix: last-writer-wins ではなく atomic SQL increment で flush。
        // INSERT 時 (= 既存 row なし) は delta を初期値、UPDATE 時 (= 既存 row あり) は
        // 既存 value に delta を加算。両 placeholder ともに本 session の delta を渡す。
        // multi-instance で同 SQLite file を開く運用 (= long-lived `serve` daemon +
        // 別 CLI 並行) でも、各 session の delta が漏れなく加算される。
        let delta_signed: i64 = delta.try_into().unwrap_or(i64::MAX);
        // A reader's connection runs with `query_only` on (ADR-0031), which
        // would refuse this write. The counter is the one write a reader
        // makes, so lift it for the flush and put it back after.
        let query_only = match self
            .conn
            .query_row("PRAGMA query_only", [], |row| row.get::<_, i64>(0))
        {
            Ok(v) => v == 1,
            Err(e) => {
                tracing::warn!(error = %e, "failed to read PRAGMA query_only on drop");
                false
            }
        };
        if query_only && let Err(e) = self.set_query_only(false) {
            tracing::warn!(error = %e, "failed to lift query_only to flush on drop");
        }
        let result = self.conn.execute(
            "INSERT INTO index_meta (key, value) VALUES ('tags_parse_failures', ?1) \
             ON CONFLICT(key) DO UPDATE SET value = CAST(value AS INTEGER) + ?2",
            params![delta.to_string(), delta_signed],
        );
        if let Err(e) = result {
            tracing::warn!(
                error = %e,
                "failed to flush tags_parse_failures delta to index_meta on drop"
            );
        }
        if query_only && let Err(e) = self.set_query_only(true) {
            tracing::warn!(error = %e, "failed to restore query_only after flush on drop");
        }
    }
}

// ===========================================================================
// Tests
// ===========================================================================

/// F-65 (feature-40): per-id dummy `SearchResult` for `rrf_topk` proptest.
/// proptest 内で score / id 以外を default 値にした row を生成するための
/// module-private helper。production code から呼べない。
#[cfg(test)]
fn dummy_search_result_for_id(id: i64) -> SearchResult {
    SearchResult {
        start_line: None,
        end_line: None,
        symbol_kind: None,
        score: 0.0, // overwritten by rrf_topk
        content: String::new(),
        heading: None,
        document_id: id,
        path: format!("dummy-{}.md", id),
        title: None,
        topic: None,
        date: None,
        tags: Vec::new(),
        context_text: None,
        table_rows: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// feature-46: db.rs 専用の一時ディレクトリ helper (tempfile crate 禁止)。
    /// `config.rs::DirGuard` / `tests/config_discovery.rs::TempDir` と同型。
    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            let p = crate::test_support::unique_temp_path(&format!("groove-dbtest-{prefix}"));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Helper: create a dummy 384-dim embedding filled with `val`.
    fn dummy_embedding(val: f32) -> Vec<f32> {
        vec![val; 384]
    }

    /// Helper: create an in-memory DB and initialize its vec_chunks table
    /// with the legacy 384-dim schema. Most tests below operate on this
    /// setup to mirror a normal runtime where `verify_embedding_meta` has
    /// already run.
    fn db_with_384() -> Database {
        let db = Database::open_in_memory().unwrap();
        db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();
        db
    }

    #[test]
    fn replace_document_fields_writes_the_rows_and_replaces_them_whole() {
        let db = db_with_384();
        db.upsert_document("a.md", Some("t"), None, None, None, &[], None, "h1", 0)
            .unwrap();
        db.replace_document_fields(
            "a.md",
            &[
                ("status".to_string(), "active".to_string()),
                ("environment".to_string(), "dev".to_string()),
                ("environment".to_string(), "prod".to_string()),
                ("environment".to_string(), "dev".to_string()), // duplicate: one row
            ],
        )
        .unwrap();
        assert_eq!(
            db.document_fields_for_path("a.md").unwrap(),
            vec![
                ("environment".to_string(), "dev".to_string()),
                ("environment".to_string(), "prod".to_string()),
                ("status".to_string(), "active".to_string()),
            ]
        );
        // A second call replaces, it does not merge.
        db.replace_document_fields("a.md", &[("team".to_string(), "core".to_string())])
            .unwrap();
        assert_eq!(
            db.document_fields_for_path("a.md").unwrap(),
            vec![("team".to_string(), "core".to_string())]
        );
        // Unknown path: nothing written, no error.
        db.replace_document_fields("missing.md", &[("k".to_string(), "v".to_string())])
            .unwrap();
        assert!(
            db.document_fields_for_path("missing.md")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn deleting_a_document_removes_its_fields_and_reset_empties_the_table() {
        let db = db_with_384();
        db.upsert_document("a.md", Some("t"), None, None, None, &[], None, "h1", 0)
            .unwrap();
        db.replace_document_fields("a.md", &[("status".to_string(), "active".to_string())])
            .unwrap();
        db.delete_document("a.md").unwrap();
        let n: i64 = db
            .conn
            .query_row("SELECT count(*) FROM document_fields", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            n, 0,
            "delete_document must clear document_fields explicitly"
        );

        db.upsert_document("b.md", Some("t"), None, None, None, &[], None, "h2", 0)
            .unwrap();
        db.replace_document_fields("b.md", &[("status".to_string(), "active".to_string())])
            .unwrap();
        db.reset_for_model("bge-small-en-v1.5", 384).unwrap();
        let n: i64 = db
            .conn
            .query_row("SELECT count(*) FROM document_fields", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "reset_for_model must empty document_fields");
    }

    /// (local Codex on PR #291 after round 10) The generation key goes with the
    /// rows it vouches for: after [`Database::reset_for_model`] wiped `document_fields`,
    /// the key must be absent (pending) in the same commit, not still naming a set no
    /// row was written under -- otherwise a field-filtered search in the gap before
    /// [`crate::indexer::rebuild_index`] clears it answers "no match" instead of refusing.
    #[test]
    fn reset_for_model_leaves_the_declared_set_pending_with_the_rows_it_wiped() {
        let db = db_with_384();
        db.upsert_document("a.md", Some("t"), None, None, None, &[], None, "h", 0)
            .unwrap();
        db.replace_document_fields("a.md", &[("status".to_string(), "active".to_string())])
            .unwrap();
        db.write_declared_fields(r#"["status"]"#).unwrap();

        db.reset_for_model("bge-small-en-v1.5", 384).unwrap();

        assert_eq!(
            db.read_declared_fields().unwrap(),
            None,
            "the key must fall with the rows, in the same transaction"
        );
        let active = field_map(&[("status", &["active"])]);
        let f = SearchFilters {
            fields: Some(&active),
            ..Default::default()
        };
        assert_eq!(
            db.search_similar(&dummy_embedding(0.1), 10, &f)
                .unwrap_err()
                .to_string(),
            FIELD_FILTERS_PENDING,
            "a search in the gap after the reset is refused, not answered as empty"
        );
    }

    #[test]
    fn declared_fields_meta_round_trips() {
        let db = db_with_384();
        assert_eq!(db.read_declared_fields().unwrap(), None);
        db.write_declared_fields("[\"status\",\"team\"]").unwrap();
        assert_eq!(
            db.read_declared_fields().unwrap().as_deref(),
            Some("[\"status\",\"team\"]")
        );
        db.write_declared_fields("[]").unwrap();
        assert_eq!(db.read_declared_fields().unwrap().as_deref(), Some("[]"));
    }

    /// (codex P2 round 3 on PR #291) [`Database::clear_declared_fields`] leaves the key
    /// absent, not merely unchanged -- the point is to undo a prior
    /// [`Database::write_declared_fields`], not to be a no-op beside it.
    #[test]
    fn clear_declared_fields_leaves_the_key_absent() {
        let db = db_with_384();
        db.write_declared_fields("[\"status\"]").unwrap();
        assert_eq!(
            db.read_declared_fields().unwrap().as_deref(),
            Some("[\"status\"]")
        );
        db.clear_declared_fields().unwrap();
        assert_eq!(db.read_declared_fields().unwrap(), None);
    }

    /// sqlite-vec's KNN (`embedding MATCH ?1 AND k = ?2`) with an `EXISTS`
    /// predicate on the joined `documents` row: the query is accepted, rows
    /// whose document lacks the field are not returned, and no more than `k`
    /// rows come back. Spec R4 of feature-58 rests on this; if it ever fails
    /// the vector leg falls back to a Rust-side filter (the spec's fallback).
    #[test]
    fn vec_knn_accepts_an_exists_predicate_on_the_joined_document() {
        let db = db_with_384();
        for (i, p) in ["a.md", "b.md", "c.md"].iter().enumerate() {
            let id = db
                .upsert_document(
                    p,
                    Some("t"),
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &format!("h{i}"),
                    0,
                )
                .unwrap();
            db.insert_chunk(
                id,
                0,
                None,
                None,
                "body",
                None,
                &dummy_embedding(0.1 + i as f32 * 0.01),
                1.0,
            )
            .unwrap();
        }
        db.replace_document_fields("a.md", &[("status".to_string(), "active".to_string())])
            .unwrap();
        db.replace_document_fields("b.md", &[("status".to_string(), "deprecated".to_string())])
            .unwrap();
        // c.md has no status at all.
        let embedding_json = serde_json::to_string(&dummy_embedding(0.1)).unwrap();
        let sql = "SELECT d.path FROM vec_chunks v \
                   JOIN chunks c ON c.id = v.chunk_id \
                   JOIN documents d ON d.id = c.document_id \
                   WHERE v.embedding MATCH ?1 AND k = ?2 \
                   AND EXISTS (SELECT 1 FROM document_fields df \
                               WHERE df.document_id = d.id AND df.key = ?3 AND df.value IN (?4)) \
                   ORDER BY v.distance";
        let mut stmt = db.conn.prepare(sql).unwrap();
        let paths: Vec<String> = stmt
            .query_map(
                rusqlite::params![embedding_json, 10, "status", "active"],
                |r| r.get(0),
            )
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(paths, vec!["a.md".to_string()]);

        let sql_not = sql.replace("AND EXISTS", "AND NOT EXISTS");
        let mut stmt = db.conn.prepare(&sql_not).unwrap();
        let mut paths: Vec<String> = stmt
            .query_map(
                rusqlite::params![embedding_json, 10, "status", "deprecated"],
                |r| r.get(0),
            )
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        paths.sort();
        assert_eq!(
            paths,
            vec!["a.md".to_string(), "c.md".to_string()],
            "a document without the key survives NOT EXISTS"
        );
    }

    thread_local! {
        /// SQL statements traced off a connection while a test has tracing on.
        /// Lets a test count what SQLite actually executed rather than how many
        /// times a Rust wrapper was called (BU-03).
        static TRACED_SQL: std::cell::RefCell<Vec<String>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// The sink is a thread-local that a plain `fn` writes into. rusqlite 0.41's
    /// `trace_v2` also accepts a `Send + 'static` closure, but a closure that
    /// captured a buffer would need `Arc<Mutex<_>>`; SQLite calls the trace
    /// callback on the thread that runs the statement, so a thread-local is enough.
    fn record_traced_sql(evt: rusqlite::trace::TraceEvent<'_>) {
        if let rusqlite::trace::TraceEvent::Stmt(_, sql) = evt {
            TRACED_SQL.with(|v| v.borrow_mut().push(sql.to_string()));
        }
    }

    #[test]
    fn test_schema_creation() {
        let db = Database::open_in_memory().expect("open_in_memory");
        assert_eq!(db.document_count().unwrap(), 0);
        assert_eq!(db.chunk_count().unwrap(), 0);
        println!("test_schema_creation: OK — 0 docs, 0 chunks after fresh init");
    }

    #[test]
    fn test_upsert_and_query_document() {
        let db = db_with_384();

        // First insert
        let id1 = db
            .upsert_document(
                "deep-dive/mcp/overview.md",
                Some("MCP Overview"),
                Some("mcp"),
                Some("deep-dive"),
                Some("1"),
                &["mcp".into(), "protocol".into()],
                Some("2026-04-16"),
                "hash_aaa",
                0,
            )
            .unwrap();
        println!("insert returned id={id1}");
        assert_eq!(db.document_count().unwrap(), 1);

        // Insert a chunk so we can verify cascade-on-upsert
        db.insert_chunk(
            id1,
            0,
            Some("Intro"),
            None,
            "Hello MCP",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        assert_eq!(db.chunk_count().unwrap(), 1);

        // Upsert same path with new hash — should still be 1 doc, 0 chunks
        let id2 = db
            .upsert_document(
                "deep-dive/mcp/overview.md",
                Some("MCP Overview v2"),
                Some("mcp"),
                Some("deep-dive"),
                Some("1"),
                &["mcp".into()],
                Some("2026-04-16"),
                "hash_bbb",
                0,
            )
            .unwrap();
        println!("upsert returned id={id2} (should equal {id1})");
        assert_eq!(id1, id2, "upsert must reuse the same row id");
        assert_eq!(db.document_count().unwrap(), 1, "still 1 document");
        assert_eq!(db.chunk_count().unwrap(), 0, "old chunks deleted on upsert");

        println!("test_upsert_and_query_document: OK");
    }

    #[test]
    fn test_content_hash_check() {
        let db = Database::open_in_memory().unwrap();

        // Non-existent path
        assert!(
            db.get_document_hash("does/not/exist.md").unwrap().is_none(),
            "non-existent path should return None"
        );

        // After insert
        db.upsert_document(
            "ai-news/2026-04-16.md",
            Some("AI News"),
            None,
            Some("ai-news"),
            None,
            &[],
            Some("2026-04-16"),
            "hash_xyz",
            0,
        )
        .unwrap();

        let hash = db
            .get_document_hash("ai-news/2026-04-16.md")
            .unwrap()
            .expect("should be Some");
        assert_eq!(hash, "hash_xyz");

        println!("test_content_hash_check: OK");
    }

    #[test]
    fn test_delete_document() {
        let db = db_with_384();

        let doc_id = db
            .upsert_document(
                "tech-watch/anthropic/2026-04-16.md",
                Some("Anthropic Watch"),
                Some("anthropic"),
                Some("tech-watch"),
                None,
                &["anthropic".into()],
                Some("2026-04-16"),
                "hash_del",
                0,
            )
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            None,
            None,
            "some content",
            None,
            &dummy_embedding(0.5),
            1.0,
        )
        .unwrap();
        assert_eq!(db.document_count().unwrap(), 1);
        assert_eq!(db.chunk_count().unwrap(), 1);

        db.delete_document("tech-watch/anthropic/2026-04-16.md")
            .unwrap();
        assert_eq!(db.document_count().unwrap(), 0, "document deleted");
        assert_eq!(db.chunk_count().unwrap(), 0, "chunks deleted");

        println!("test_delete_document: OK");
    }

    /// #551: a [`Database::delete_document`] whose statement fails midway leaves every table as it
    /// was. Red before the fix: the statements before the failing one were each their own
    /// autocommit transaction, so the document row stayed with its chunks, vectors, FTS
    /// rows and fields already gone (or, failing at `chunks`, with the vectors gone).
    #[test]
    fn a_delete_document_that_fails_midway_leaves_the_document_whole() {
        // The trigger fails the 5th statement (documents) and the 4th (chunks).
        for table in ["documents", "chunks"] {
            let db = db_with_384();
            let id = upsert_bare(&db, "a.md");
            db.insert_chunk(id, 0, None, None, "body", None, &dummy_embedding(0.4), 1.0)
                .unwrap();
            db.replace_document_fields("a.md", &[("status".into(), "active".into())])
                .unwrap();
            db.execute_for_test(&format!(
                "CREATE TRIGGER inject_delete_failure BEFORE DELETE ON {table} {}",
                "BEGIN SELECT RAISE(ABORT, 'injected delete failure'); END;"
            ))
            .unwrap();

            let err = db
                .delete_document("a.md")
                .expect_err("the trigger was meant to fail it");
            assert!(format!("{err:#}").contains("injected"), "{table}: {err:#}");
            assert!(db.conn.is_autocommit(), "{table}: no transaction left open");
            assert_eq!(
                db.document_count().unwrap(),
                1,
                "{table}: document row kept"
            );
            assert_eq!(table_count(&db, "chunks"), 1, "{table}: chunk kept");
            assert_eq!(table_count(&db, "vec_chunks"), 1, "{table}: vector kept");
            assert_eq!(fts_count(&db), 1, "{table}: fts row kept");
            assert_eq!(
                table_count(&db, "document_fields"),
                1,
                "{table}: field kept"
            );
        }
    }

    /// feature-67: insert a bare document row (no chunks) under the given path.
    fn upsert_bare(db: &Database, path: &str) -> i64 {
        db.upsert_document(path, None, None, None, None, &[], None, "h", 0)
            .unwrap()
    }

    /// feature-67: count the rows of `table` (a fixed test-only table name).
    fn table_count(db: &Database, table: &str) -> i64 {
        db.conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn test_delete_documents_under_is_anchored_at_slash() {
        let db = db_with_384();
        let all = [
            "a",
            "a.md",
            "a/x.md",
            "a/b/y.md",
            "a-b/x.md",
            "a0/x.md",
            "ab/x.md",
            "日本語/x.md",
            "日本語x/y.md",
        ];
        for p in all {
            upsert_bare(&db, p);
        }

        let deleted = db.delete_documents_under("a").unwrap();
        assert_eq!(deleted, vec!["a/b/y.md".to_string(), "a/x.md".to_string()]);
        let expected_left: Vec<String> = [
            "a",
            "a-b/x.md",
            "a.md",
            "a0/x.md",
            "ab/x.md",
            "日本語/x.md",
            "日本語x/y.md",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let mut left = db.all_document_paths().unwrap();
        left.sort();
        let mut expected_sorted = expected_left.clone();
        expected_sorted.sort();
        assert_eq!(left, expected_sorted);

        let deleted = db.delete_documents_under("日本語").unwrap();
        assert_eq!(deleted, vec!["日本語/x.md".to_string()]);
        let left = db.all_document_paths().unwrap();
        assert!(left.contains(&"日本語x/y.md".to_string()));
        assert!(!left.contains(&"日本語/x.md".to_string()));
        assert_eq!(left.len(), expected_left.len() - 1);
    }

    #[test]
    fn test_delete_documents_under_removes_dependent_rows() {
        let db = db_with_384();
        let in_id = upsert_bare(&db, "sub/a.md");
        let out_id = upsert_bare(&db, "keep.md");
        db.replace_document_fields("sub/a.md", &[("status".into(), "active".into())])
            .unwrap();
        db.replace_document_fields("keep.md", &[("status".into(), "active".into())])
            .unwrap();
        for (id, text) in [(in_id, "inside"), (out_id, "outside")] {
            db.insert_chunk(id, 0, None, None, text, None, &dummy_embedding(0.3), 1.0)
                .unwrap();
        }
        assert_eq!(table_count(&db, "chunks"), 2);

        let deleted = db.delete_documents_under("sub").unwrap();
        assert_eq!(deleted, vec!["sub/a.md".to_string()]);
        assert_eq!(db.document_count().unwrap(), 1);
        assert_eq!(table_count(&db, "chunks"), 1, "chunks of sub/ deleted");
        assert_eq!(table_count(&db, "vec_chunks"), 1, "vectors of sub/ deleted");
        assert_eq!(fts_count(&db), 1, "fts rows of sub/ deleted");
        assert_eq!(
            table_count(&db, "document_fields"),
            1,
            "fields of sub/ deleted"
        );
        assert!(db.document_fields_for_path("sub/a.md").unwrap().is_empty());
        assert_eq!(db.document_fields_for_path("keep.md").unwrap().len(), 1);
    }

    #[test]
    fn test_delete_documents_under_treats_like_metacharacters_literally() {
        let db = db_with_384();
        for p in ["a_b/x.md", "aXb/x.md", "100%/x.md", "1000/x.md"] {
            upsert_bare(&db, p);
        }
        assert_eq!(
            db.delete_documents_under("a_b").unwrap(),
            vec!["a_b/x.md".to_string()]
        );
        assert_eq!(
            db.delete_documents_under("100%").unwrap(),
            vec!["100%/x.md".to_string()]
        );
        let mut left = db.all_document_paths().unwrap();
        left.sort();
        assert_eq!(left, vec!["1000/x.md".to_string(), "aXb/x.md".to_string()]);
    }

    #[test]
    fn test_delete_documents_under_refuses_empty_and_trailing_slash() {
        let db = db_with_384();
        for p in ["a.md", "a/x.md"] {
            upsert_bare(&db, p);
        }
        assert!(db.delete_documents_under("").is_err());
        assert!(db.delete_documents_under("a/").is_err());
        assert_eq!(db.document_count().unwrap(), 2, "no row touched");
    }

    #[test]
    fn test_delete_documents_under_joins_the_callers_transaction() {
        let db = db_with_384();
        upsert_bare(&db, "sub/a.md");
        upsert_bare(&db, "sub/b.md");
        {
            let _tx = db.begin_transaction().unwrap();
            let deleted = db.delete_documents_under("sub").unwrap();
            assert_eq!(deleted.len(), 2);
            assert!(!db.conn.is_autocommit(), "the caller's tx stays open");
            assert_eq!(db.document_count().unwrap(), 0);
            // `_tx` is dropped here without commit: rollback.
        }
        assert!(db.conn.is_autocommit());
        assert_eq!(db.document_count().unwrap(), 2, "rows came back");
    }

    /// #551: inside a caller's transaction [`Database::delete_document`] opens none of its own (SQLite
    /// would refuse a nested BEGIN, which [`crate::indexer::sweep_legacy_folded_row`] relies
    /// on not happening): the deletes ride the caller's transaction and go with its rollback.
    /// On `Err` the caller's transaction stays open and the caller rolls it back.
    #[test]
    fn delete_document_joins_the_callers_transaction() {
        let db = db_with_384();
        let id = upsert_bare(&db, "a.md");
        db.insert_chunk(id, 0, None, None, "body", None, &dummy_embedding(0.4), 1.0)
            .unwrap();
        {
            let _tx = db.begin_immediate_transaction().unwrap();
            db.delete_document("a.md").unwrap();
            assert!(!db.conn.is_autocommit(), "the caller's tx stays open");
            assert_eq!(db.document_count().unwrap(), 0);
        }
        assert_eq!(
            db.document_count().unwrap(),
            1,
            "rolled back with the caller's tx"
        );
        assert_eq!(table_count(&db, "vec_chunks"), 1);

        db.execute_for_test(concat!(
            "CREATE TRIGGER inject_delete_failure BEFORE DELETE ON documents ",
            "BEGIN SELECT RAISE(ABORT, 'injected delete failure'); END;",
        ))
        .unwrap();
        {
            let _tx = db.begin_transaction().unwrap();
            assert!(db.delete_document("a.md").is_err());
            assert!(!db.conn.is_autocommit(), "left to the caller to roll back");
        }
        assert!(db.conn.is_autocommit());
        assert_eq!(
            table_count(&db, "chunks"),
            1,
            "the caller's rollback restored the chunk"
        );
        assert_eq!(table_count(&db, "vec_chunks"), 1);
        assert_eq!(fts_count(&db), 1);
    }

    /// feature-67 (local Codex round 2): a writer holding an uncommitted row under
    /// the removed directory must not be raced past. Connection A holds `sub/late.md`
    /// in an open immediate transaction; [`Database::delete_documents_under`] (`"sub"`) on
    /// connection B has to wait on `BEGIN IMMEDIATE` (busy timeout) and then delete
    /// the row A commits. An unlocked emptiness pre-check would have returned `[]`
    /// at once and left the row behind.
    #[test]
    fn test_delete_documents_under_waits_for_a_concurrent_writer_and_then_deletes_its_row() {
        let dir = TempDir::new("prefix-delete-waits");
        let db_path = dir.path().join(".groove.db");
        let db_path = db_path.to_str().unwrap();
        let a = Database::open(db_path).unwrap();
        a.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();
        let b = Database::open(db_path).unwrap();

        let tx = a.begin_immediate_transaction().unwrap();
        upsert_bare(&a, "sub/late.md");

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let t0 = std::time::Instant::now();
            let deleted = b.delete_documents_under("sub");
            (b, deleted, t0.elapsed())
        });
        started_rx.recv().unwrap();
        // Only makes the wait observable; correctness does not depend on it.
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            !handle.is_finished(),
            "the delete must wait for A's write lock, not return before A commits"
        );
        tx.commit().unwrap();

        let (b, deleted, waited) = handle.join().unwrap();
        assert_eq!(deleted.unwrap(), vec!["sub/late.md".to_string()]);
        assert!(
            waited >= std::time::Duration::from_millis(200),
            "the delete returned after {waited:?}, so it did not wait for A"
        );
        assert!(a.all_document_paths().unwrap().is_empty(), "gone on A");
        assert!(b.all_document_paths().unwrap().is_empty(), "gone on B");
        drop(a);
        drop(b);
    }

    /// While connection A holds an immediate transaction, an autocommit
    /// [`Database::upsert_document`] on connection B (which opens its own
    /// transaction) waits on the busy timeout and goes through once A commits.
    #[test]
    fn t_r1_an_autocommit_upsert_waits_for_an_immediate_writer() {
        let dir = TempDir::new("upsert-waits");
        let db_path = dir.path().join(".groove.db");
        let db_path = db_path.to_str().unwrap();
        let a = Database::open(db_path).unwrap();
        a.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();
        let b = Database::open(db_path).unwrap();

        let tx = a.begin_immediate_transaction().unwrap();

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let t0 = std::time::Instant::now();
            let upserted = b.upsert_document("note.md", None, None, None, None, &[], None, "h", 0);
            (b, upserted, t0.elapsed())
        });
        started_rx.recv().unwrap();
        // Only makes the wait observable; correctness does not depend on it.
        std::thread::sleep(std::time::Duration::from_millis(300));
        if handle.is_finished() {
            let (_, upserted, waited) = handle.join().unwrap();
            panic!(
                "the upsert must wait for A's write lock, not return before A commits: \
                 returned after {waited:?} with {upserted:?}"
            );
        }
        tx.commit().unwrap();

        let (b, upserted, waited) = handle.join().unwrap();
        upserted.unwrap();
        assert!(
            waited >= std::time::Duration::from_millis(200),
            "the upsert returned after {waited:?}, so it did not wait for A"
        );
        assert_eq!(a.all_document_paths().unwrap(), vec!["note.md".to_string()]);
        drop(a);
        drop(b);
    }

    /// feature-68: [`Database::document_paths_under`] reads the same `[dir/, dir0)`
    /// range the prefix delete uses, and leaves every row in place.
    #[test]
    fn test_document_paths_under_is_anchored_at_slash() {
        let db = db_with_384();
        let all = [
            "a",
            "a.md",
            "a/x.md",
            "a/b/y.md",
            "a-b/x.md",
            "a0/x.md",
            "ab/x.md",
            "日本語/x.md",
            "日本語x/y.md",
        ];
        for p in all {
            upsert_bare(&db, p);
        }

        assert_eq!(
            db.document_paths_under("a").unwrap(),
            vec!["a/b/y.md".to_string(), "a/x.md".to_string()]
        );
        assert_eq!(
            db.document_paths_under("日本語").unwrap(),
            vec!["日本語/x.md".to_string()]
        );
        assert_eq!(db.all_document_paths().unwrap().len(), 9, "rows untouched");
    }

    /// feature-68: `_` and `%` in the prefix are bytes, not LIKE wildcards.
    #[test]
    fn test_document_paths_under_treats_like_metacharacters_literally() {
        let db = db_with_384();
        for p in ["a_b/x.md", "aXb/x.md", "100%/x.md", "1000/x.md"] {
            upsert_bare(&db, p);
        }

        assert_eq!(
            db.document_paths_under("a_b").unwrap(),
            vec!["a_b/x.md".to_string()]
        );
        assert_eq!(
            db.document_paths_under("100%").unwrap(),
            vec!["100%/x.md".to_string()]
        );
    }

    /// feature-68: the refusals name the caller, so a failed listing is not
    /// reported as a failed delete.
    #[test]
    fn test_document_paths_under_refuses_empty_and_trailing_slash() {
        let db = db_with_384();
        for p in ["a.md", "a/x.md"] {
            upsert_bare(&db, p);
        }

        for dir in ["", "a/"] {
            let e = db.document_paths_under(dir).unwrap_err();
            assert!(
                e.to_string().starts_with("document_paths_under:"),
                "{dir:?}: {e}"
            );
        }
    }

    /// (AX-42) One path segment of one or two characters, drawn around the bytes that sit
    /// next to `/` (`.` 0x2E, `/` 0x2F, `0` 0x30), the LIKE metacharacters `_` and `%`, `-`,
    /// and a multibyte character.
    fn ax42_segment() -> impl Strategy<Value = String> {
        "[a.0_%あ-]{1,2}"
    }

    /// (AX-42) A `/`-separated KB path of one to three non-empty segments.
    fn ax42_path() -> impl Strategy<Value = String> {
        proptest::collection::vec(ax42_segment(), 1..=3).prop_map(|segments| segments.join("/"))
    }

    /// (AX-42) The paths of a small KB and a directory prefix: either the leading segments
    /// of one of those paths (so the prefix usually holds something) or one drawn on its own
    /// (so near misses such as `a.` against `a` are tried too). Never empty, never ending
    /// in `/`.
    ///
    /// Beside those, up to three paths are put right at the edges of the range `[dir/, dir0)`:
    /// `dir` followed by `.` (the byte just below `/`), `0` (the exclusive upper end), `-`,
    /// or `/`, alone or with one more segment (`a.`, `a0/x`, `a-/x`, `a/x` for `a`). Drawn
    /// paths alone reach those edges rarely.
    fn ax42_paths_and_dir() -> impl Strategy<Value = (Vec<String>, String)> {
        let edge = (
            proptest::sample::select(&['.', '0', '-', '/'][..]),
            proptest::option::of(ax42_segment()),
        );
        (
            proptest::collection::vec(ax42_path(), 0..=12),
            any::<bool>(),
            any::<proptest::sample::Index>(),
            1_usize..=3,
            proptest::collection::vec(ax42_segment(), 1..=2),
            proptest::collection::vec(edge, 0..=3),
        )
            .prop_map(|(mut paths, derive, pick, depth, own, edges)| {
                let dir = if derive && !paths.is_empty() {
                    let segments: Vec<&str> = pick.get(&paths).split('/').collect();
                    segments[..depth.min(segments.len())].join("/")
                } else {
                    own.join("/")
                };
                for (next, tail) in edges {
                    let path = match (next, tail) {
                        ('/', tail) => format!("{dir}/{}", tail.unwrap_or_else(|| "x".into())),
                        (next, None) => format!("{dir}{next}"),
                        (next, Some(tail)) => format!("{dir}{next}/{tail}"),
                    };
                    paths.push(path);
                }
                (paths, dir)
            })
    }

    /// (AX-42) The oracle for the prefix range: the distinct paths that start with `dir/`,
    /// sorted by bytes.
    fn ax42_paths_starting_with(paths: &[String], dir: &str) -> Vec<String> {
        let prefix = format!("{dir}/");
        let set: std::collections::BTreeSet<String> = paths
            .iter()
            .filter(|p| p.starts_with(&prefix))
            .cloned()
            .collect();
        set.into_iter().collect()
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config {
            cases: 64,
            ..proptest::test_runner::Config::default()
        })]

        /// (AX-42) [`Database::document_paths_under`] (`dir`) returns exactly the stored
        /// paths that start with `dir/`, sorted, and leaves every row in place.
        #[test]
        fn prop_document_paths_under_matches_the_starts_with_oracle(
            (paths, dir) in ax42_paths_and_dir(),
        ) {
            let db = db_with_384();
            for p in &paths {
                upsert_bare(&db, p);
            }
            let before = db.document_count().unwrap();
            let listed = db.document_paths_under(&dir).unwrap();
            prop_assert_eq!(listed, ax42_paths_starting_with(&paths, &dir), "dir {:?}", dir);
            prop_assert_eq!(db.document_count().unwrap(), before);
        }

        /// (AX-42) [`Database::delete_documents_under`] (`dir`) deletes and returns exactly
        /// the stored paths that start with `dir/`, and what is left is the complement.
        #[test]
        fn prop_delete_documents_under_leaves_the_complement(
            (paths, dir) in ax42_paths_and_dir(),
        ) {
            let db = db_with_384();
            for p in &paths {
                upsert_bare(&db, p);
            }
            let expected = ax42_paths_starting_with(&paths, &dir);
            let deleted = db.delete_documents_under(&dir).unwrap();
            prop_assert_eq!(&deleted, &expected, "dir {:?}", dir);
            let all: std::collections::BTreeSet<String> = paths.iter().cloned().collect();
            let complement: Vec<String> =
                all.into_iter().filter(|p| !expected.contains(p)).collect();
            let mut left = db.all_document_paths().unwrap();
            left.sort();
            prop_assert_eq!(left, complement, "dir {:?}", dir);
        }
    }

    /// feature-68: sharing the refusals with the listing must not change the
    /// prefix delete's messages by a single character.
    #[test]
    fn test_prefix_range_keeps_the_delete_refusal_text() {
        let db = db_with_384();

        assert_eq!(
            db.delete_documents_under("").unwrap_err().to_string(),
            "delete_documents_under: refusing an empty directory prefix (it would name the whole KB)"
        );
        assert_eq!(
            db.delete_documents_under("a/").unwrap_err().to_string(),
            "delete_documents_under: the directory prefix must not end in '/': \"a/\""
        );
    }

    #[test]
    fn test_search_similar_executes_knn_query() {
        // Regression: sqlite-vec requires `k = ?` (or literal LIMIT) on knn
        // queries. A bound `LIMIT ?` used to fail with "A LIMIT or 'k = ?'
        // constraint is required on vec0 knn queries".
        let db = db_with_384();

        let doc_id = db
            .upsert_document(
                "deep-dive/mcp/overview.md",
                Some("MCP Overview"),
                Some("mcp"),
                Some("deep-dive"),
                Some("1"),
                &[],
                Some("2026-04-16"),
                "h1",
                0,
            )
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            Some("Intro"),
            None,
            "hello",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        db.insert_chunk(
            doc_id,
            1,
            Some("Body"),
            None,
            "world",
            None,
            &dummy_embedding(0.2),
            1.0,
        )
        .unwrap();

        // No filter path
        let hits = db
            .search_similar(&dummy_embedding(0.1), 5, &SearchFilters::default())
            .unwrap();
        assert_eq!(hits.len(), 2, "both chunks should be returned");

        // Filter path (category match)
        let hits = db
            .search_similar(
                &dummy_embedding(0.1),
                5,
                &SearchFilters {
                    category: Some("deep-dive"),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(hits.len(), 2);

        // Filter path (non-matching topic → empty)
        let hits = db
            .search_similar(
                &dummy_embedding(0.1),
                5,
                &SearchFilters {
                    topic: Some("no-such-topic"),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(hits.is_empty());
    }

    #[test]
    fn test_quality_filter_excludes_low_scored_chunks() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("q.md", Some("Q"), None, None, None, &[], None, "h", 0)
            .unwrap();
        // 高品質チャンク (1.0) と低品質チャンク (0.1)
        db.insert_chunk(
            doc_id,
            0,
            Some("high"),
            None,
            "rich body with plenty of content",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        db.insert_chunk(
            doc_id,
            1,
            Some("low"),
            None,
            "stub",
            None,
            &dummy_embedding(0.11),
            0.1,
        )
        .unwrap();

        // threshold=0.0: 両方返る (既存挙動)
        let hits = db
            .search_similar(&dummy_embedding(0.1), 5, &SearchFilters::default())
            .unwrap();
        assert_eq!(hits.len(), 2);

        // threshold=0.5: 高品質のみ
        let hits = db
            .search_similar(
                &dummy_embedding(0.1),
                5,
                &SearchFilters {
                    min_quality: 0.5,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].heading.as_deref(), Some("high"));

        // hybrid でも同じ挙動
        let hits = db
            .search_hybrid(
                "rich",
                &dummy_embedding(0.1),
                5,
                &SearchFilters {
                    min_quality: 0.5,
                    ..Default::default()
                },
                FusionParams::default(),
            )
            .unwrap();
        assert!(hits.iter().all(|h| h.heading.as_deref() != Some("low")));
    }

    #[test]
    fn test_backfill_quality_is_idempotent() {
        // legacy DB を模倣: score=1.0 のまま低品質チャンクを挿入し、
        // backfill_quality が再評価するか、2 回目は no-op かを検証。
        let db = db_with_384();
        let doc_id = db
            .upsert_document("b.md", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        // 本当はスタブ (短い定型) だが quality_score=1.0 で insert
        db.insert_chunk(
            doc_id,
            0,
            None,
            None,
            "TBD",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        db.insert_chunk(
            doc_id,
            1,
            None,
            None,
            "plenty of informative content indeed, long enough to avoid penalties",
            None,
            &dummy_embedding(0.2),
            1.0,
        )
        .unwrap();

        let updated1 = db.backfill_quality(&[]).unwrap().updated;
        assert!(updated1 >= 1, "stub chunk must be updated, got {updated1}");
        let updated2 = db.backfill_quality(&[]).unwrap().updated;
        assert_eq!(updated2, 0, "second call must be a no-op");
    }

    #[test]
    fn test_backfill_quality_exempts_binary_extension_and_is_stable() {
        let db = Database::open_in_memory().unwrap();
        db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();
        // binary 由来を模した短い chunk (page/slide の表紙相当)。path 拡張子 = pdf。
        let doc_id = db
            .upsert_document(
                "docs/report.pdf",
                Some("R"),
                None,
                Some("docs"),
                None,
                &[],
                None,
                "h",
                0,
            )
            .unwrap();
        let emb = vec![0.0f32; 384];
        // quality_score は 1.0 で insert (免除された初回 index 相当)。
        db.insert_chunk(
            doc_id,
            0,
            Some("p.1"),
            None,
            "第3章 リスク管理",
            None,
            &emb,
            1.0,
        )
        .unwrap();

        // binary_exts に "pdf" を渡す → 免除で 1.0 維持。2 回連続でも安定。
        let u1 = db.backfill_quality(&["pdf"]).unwrap().updated;
        let u2 = db.backfill_quality(&["pdf"]).unwrap().updated;
        assert_eq!(u1, 0, "binary chunk must stay exempt (no update)");
        assert_eq!(u2, 0, "second backfill must be a no-op too");
        let (above, _below) = db.chunk_count_by_quality(0.3).unwrap();
        assert_eq!(above, 1, "exempt binary chunk must remain above threshold");
    }

    #[test]
    fn test_backfill_quality_penalizes_when_not_binary() {
        let db = Database::open_in_memory().unwrap();
        db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();
        let doc_id = db
            .upsert_document(
                "notes/short.md",
                Some("S"),
                None,
                Some("notes"),
                None,
                &[],
                None,
                "h",
                0,
            )
            .unwrap();
        let emb = vec![0.0f32; 384];
        db.insert_chunk(doc_id, 0, Some("p.1"), None, "短い本文。", None, &emb, 1.0)
            .unwrap();
        // md は binary_exts に無い → penalty 適用で 1.0 未満へ。
        let updated = db.backfill_quality(&[]).unwrap().updated;
        assert_eq!(updated, 1);
        let (_above, below) = db.chunk_count_by_quality(0.3).unwrap();
        assert_eq!(below, 1, "non-binary short chunk drops below threshold");
    }

    #[test]
    fn a_definition_scored_by_the_older_rules_is_lifted_by_the_next_backfill() {
        // AV-07: v1.4.0 より前の版は 1 行の定義に 0.1 を書いた。それは当時の規則と
        // しては正しい値なので `quality_score = 1.0` の母集団には入らず、SELECT を
        // `symbol_kind IS NOT NULL` へ広げないと永久に拾われない。
        //
        // ★ 広げるだけでは足りない。UPDATE の要否を「再計算結果が 1.0 なら不要」で
        //   判定していると、0.1 から 1.0 へ戻るこの行だけが黙って落ちる = 直したい
        //   行そのものが対象外になる。現在値と比較すること。
        let db = db_with_384();
        let doc_id = db
            .upsert_document("src/lib.rs", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk_with_code(
            doc_id,
            0,
            Some("MAXYEAR"),
            None,
            "MAXYEAR = 9999",
            None,
            &dummy_embedding(0.1),
            0.1, // 旧版が書いた値
            crate::db::CodeMeta {
                line_range: Some((3, 3)),
                symbol_kind: Some("constant"),
            },
        )
        .unwrap();

        let (above_before, below_before) = db.chunk_count_by_quality(0.3).unwrap();
        assert_eq!((above_before, below_before), (0, 1), "starts hidden");

        let report = db.backfill_quality(&[]).unwrap();
        assert_eq!(report.updated, 1, "the definition must be re-scored");
        assert_eq!(
            report.newly_visible, 1,
            "this one really was below the cutoff, so it counts toward the warning"
        );
        let (above, below) = db.chunk_count_by_quality(0.3).unwrap();
        assert_eq!(
            (above, below),
            (1, 0),
            "a definition is exempt from the shortness penalties"
        );

        let again = db.backfill_quality(&[]).unwrap().updated;
        assert_eq!(again, 0, "second call must be a no-op");
    }

    #[test]
    fn a_short_definition_that_was_never_hidden_is_not_counted_as_newly_visible() {
        // `fn f() {\n}` is under the short-content threshold but holds a newline, so the prose
        // rules took the length penalty alone: 0.4, which the default 0.3 cutoff already let
        // through. Raising it to 1.0 is a change, but not the change the warning is about, and
        // counting it would tell an operator that something was hidden and recommend a forced
        // re-chunk that cannot help.
        let db = db_with_384();
        let doc_id = db
            .upsert_document("src/lib.rs", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk_with_code(
            doc_id,
            0,
            Some("function f"),
            None,
            "fn f() {\n}",
            None,
            &dummy_embedding(0.1),
            0.4, // 旧 Text profile の値。既定しきい値は通っていた
            crate::db::CodeMeta {
                line_range: Some((1, 2)),
                symbol_kind: Some("function"),
            },
        )
        .unwrap();

        let (above_before, _) = db.chunk_count_by_quality(0.3).unwrap();
        assert_eq!(above_before, 1, "the fixture starts visible");

        let report = db.backfill_quality(&[]).unwrap();
        assert_eq!(report.updated, 1, "0.4 -> 1.0 is still a rewrite");
        assert_eq!(
            report.newly_visible, 0,
            "nothing crossed the cutoff, so nothing is worth warning about"
        );
    }

    #[test]
    fn widening_the_backfill_to_definitions_does_not_reach_prose() {
        // 広げた母集団は `symbol_kind IS NOT NULL` の行だけ。散文の低スコア行は
        // 既に計算済みなので、以前と同じく触らない。
        let db = db_with_384();
        let doc_id = db
            .upsert_document("notes/a.md", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        // 散文で、既にスコアが入っている (= 計算済み) 短い chunk。
        db.insert_chunk(
            doc_id,
            0,
            None,
            None,
            "短い本文。",
            None,
            &dummy_embedding(0.2),
            0.1,
        )
        .unwrap();
        // 定義で、既に正しいスコアが入っている chunk。
        db.insert_chunk_with_code(
            doc_id,
            1,
            None,
            None,
            "pub mod x;",
            None,
            &dummy_embedding(0.3),
            1.0,
            crate::db::CodeMeta {
                line_range: Some((1, 1)),
                symbol_kind: Some("module"),
            },
        )
        .unwrap();

        let updated = db.backfill_quality(&[]).unwrap().updated;
        assert_eq!(updated, 0, "neither row changes value");
        let (above, below) = db.chunk_count_by_quality(0.3).unwrap();
        assert_eq!(
            (above, below),
            (1, 1),
            "the prose chunk keeps the score it already had"
        );
    }

    #[test]
    fn test_rename_document_preserves_chunks() {
        // File rename: rename_document は path だけ変え、chunks/vec/fts は維持する
        let db = db_with_384();
        let doc_id = db
            .upsert_document(
                "old/path.md",
                Some("T"),
                None,
                None,
                None,
                &[],
                None,
                "hash_same",
                0,
            )
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            Some("H"),
            None,
            "content",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        assert_eq!(db.chunk_count().unwrap(), 1);

        // rename
        db.rename_document("old/path.md", "new/path.md", FrontmatterTopic::Read(None))
            .unwrap();

        // chunk 数は不変 (embedding 再計算されない)
        assert_eq!(db.chunk_count().unwrap(), 1);
        // hash は移動しても同じ
        assert_eq!(
            db.get_document_hash("new/path.md").unwrap().as_deref(),
            Some("hash_same")
        );
        assert!(db.get_document_hash("old/path.md").unwrap().is_none());
        // path -> hash map でも反映されている
        let map = db.all_path_hashes().unwrap();
        assert_eq!(map.get("new/path.md"), Some(&"hash_same".to_string()));
        assert!(!map.contains_key("old/path.md"));
    }

    #[test]
    fn test_rename_document_missing_source_errors() {
        let db = db_with_384();
        let err = db
            .rename_document("nope.md", "else.md", FrontmatterTopic::Read(None))
            .expect_err("must error");
        assert!(err.to_string().contains("no document"));
    }

    #[test]
    fn test_rename_documents_atomic_rolls_back_on_failure() {
        // File rename: 途中で失敗したら rollback し、先行の rename も戻ること
        let db = db_with_384();
        db.upsert_document("a.md", None, None, None, None, &[], None, "h_a", 0)
            .unwrap();
        db.upsert_document("b.md", None, None, None, None, &[], None, "h_b", 0)
            .unwrap();

        // 1 件目: a.md -> a2.md (成功するはず)
        // 2 件目: nope.md -> x.md (source が無いので bail)
        let pairs = vec![
            ("a.md".to_string(), "a2.md".to_string()),
            ("nope.md".to_string(), "x.md".to_string()),
        ];
        let err = db
            .rename_documents_atomic(&pairs, &HashMap::new())
            .expect_err("second pair must fail");
        assert!(err.to_string().contains("no document"));

        // a.md は元の path に戻っていること (rollback)
        let map = db.all_path_hashes().unwrap();
        assert_eq!(map.get("a.md"), Some(&"h_a".to_string()));
        assert!(!map.contains_key("a2.md"));
    }

    #[test]
    fn test_rename_documents_atomic_commits_on_success() {
        let db = db_with_384();
        db.upsert_document("a.md", None, None, None, None, &[], None, "h_a", 0)
            .unwrap();
        db.upsert_document("b.md", None, None, None, None, &[], None, "h_b", 0)
            .unwrap();
        let pairs = vec![
            ("a.md".to_string(), "a2.md".to_string()),
            ("b.md".to_string(), "b2.md".to_string()),
        ];
        db.rename_documents_atomic(&pairs, &HashMap::new()).unwrap();
        let map = db.all_path_hashes().unwrap();
        assert_eq!(map.get("a2.md"), Some(&"h_a".to_string()));
        assert_eq!(map.get("b2.md"), Some(&"h_b".to_string()));
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn test_rename_documents_atomic_empty_pairs_is_noop() {
        let db = db_with_384();
        db.rename_documents_atomic(&[], &HashMap::new()).unwrap();
    }

    /// The category and the topic stored for the row under the given path.
    fn category_topic_of(db: &Database, path: &str) -> (Option<String>, Option<String>) {
        db.conn
            .query_row(
                "SELECT category, topic FROM documents WHERE path = ?1",
                [path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// (AX-01) A rename moves the path-derived columns with the path: the category always comes
    /// from the path, and a topic that was the old path's is replaced by the new path's.
    #[test]
    fn rename_document_rederives_the_path_category_and_topic() {
        let db = db_with_384();
        db.upsert_document(
            "a/x/d.md",
            None,
            Some("x"),
            Some("a"),
            None,
            &[],
            None,
            "h",
            0,
        )
        .unwrap();
        db.upsert_document("a/e.md", None, None, Some("a"), None, &[], None, "h2", 0)
            .unwrap();

        db.rename_document("a/x/d.md", "b/y/d.md", FrontmatterTopic::Read(None))
            .unwrap();
        assert_eq!(
            category_topic_of(&db, "b/y/d.md"),
            (Some("b".to_string()), Some("y".to_string()))
        );

        // A topic the old path did not have is gained from the new one, and one the new path
        // does not have is dropped.
        db.rename_document("a/e.md", "c/z/e.md", FrontmatterTopic::Read(None))
            .unwrap();
        assert_eq!(
            category_topic_of(&db, "c/z/e.md"),
            (Some("c".to_string()), Some("z".to_string()))
        );
        db.rename_document("c/z/e.md", "root.md", FrontmatterTopic::Read(None))
            .unwrap();
        assert_eq!(category_topic_of(&db, "root.md"), (None, None));
    }

    /// (AX-01) A topic that is not the old path's came from the frontmatter, which a rename does
    /// not touch, so it stays; the category still follows the path.
    #[test]
    fn rename_document_keeps_a_frontmatter_topic() {
        let db = db_with_384();
        db.upsert_document(
            "a/x/d.md",
            None,
            Some("pinned"),
            Some("a"),
            None,
            &[],
            None,
            "h",
            0,
        )
        .unwrap();
        db.upsert_document(
            "a/e.md",
            None,
            Some("pinned"),
            Some("a"),
            None,
            &[],
            None,
            "h2",
            0,
        )
        .unwrap();
        db.rename_documents_atomic(
            &[
                ("a/x/d.md".to_string(), "b/y/d.md".to_string()),
                ("a/e.md".to_string(), "b/e.md".to_string()),
            ],
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(
            category_topic_of(&db, "b/y/d.md"),
            (Some("b".to_string()), Some("pinned".to_string()))
        );
        assert_eq!(
            category_topic_of(&db, "b/e.md"),
            (Some("b".to_string()), Some("pinned".to_string()))
        );
    }

    /// (local Codex on PR #388) The topic is rebuilt from what the rename's bytes declare, not
    /// from a comparison with the stored value: a frontmatter `topic: x` under `a/x/` stays `x`
    /// at `b/y/`, and bytes that declare none take the new path's topic even when the stored
    /// value was not the old path's.
    #[test]
    fn rename_document_rebuilds_the_topic_from_the_bytes() {
        let db = db_with_384();
        for (path, hash) in [("a/x/d.md", "h1"), ("a/x/e.md", "h2")] {
            db.upsert_document(path, None, Some("x"), Some("a"), None, &[], None, hash, 0)
                .unwrap();
        }
        db.upsert_document(
            "a/f.md",
            None,
            Some("stale"),
            Some("a"),
            None,
            &[],
            None,
            "h3",
            0,
        )
        .unwrap();
        let topics: HashMap<String, Option<String>> = [
            ("b/y/d.md".to_string(), Some("x".to_string())),
            ("b/y/e.md".to_string(), None),
            ("c/z/f.md".to_string(), None),
        ]
        .into_iter()
        .collect();
        db.rename_documents_atomic(
            &[
                ("a/x/d.md".to_string(), "b/y/d.md".to_string()),
                ("a/x/e.md".to_string(), "b/y/e.md".to_string()),
                ("a/f.md".to_string(), "c/z/f.md".to_string()),
            ],
            &topics,
        )
        .unwrap();
        assert_eq!(
            category_topic_of(&db, "b/y/d.md"),
            (Some("b".to_string()), Some("x".to_string())),
            "a frontmatter topic equal to the old directory stays"
        );
        assert_eq!(
            category_topic_of(&db, "b/y/e.md"),
            (Some("b".to_string()), Some("y".to_string())),
            "a path topic follows the path"
        );
        assert_eq!(
            category_topic_of(&db, "c/z/f.md"),
            (Some("c".to_string()), Some("z".to_string())),
            "bytes with no topic take the new path's, whatever was stored"
        );
    }

    /// (local Codex on PR #388) With no bytes read, the stored topic stays and the category still
    /// follows the path.
    #[test]
    fn rename_document_unread_keeps_the_stored_topic() {
        let db = db_with_384();
        db.upsert_document(
            "a/x/d.md",
            None,
            Some("x"),
            Some("a"),
            None,
            &[],
            None,
            "h",
            0,
        )
        .unwrap();
        db.rename_document("a/x/d.md", "b/y/d.md", FrontmatterTopic::Unread)
            .unwrap();
        assert_eq!(
            category_topic_of(&db, "b/y/d.md"),
            (Some("b".to_string()), Some("x".to_string()))
        );
    }

    /// F-32 regression: dropping a `begin_transaction()` handle without
    /// `commit()` must roll back every write performed under it (upsert +
    /// insert_chunk). This is the contract the indexer relies on for
    /// per-file atomicity — a partial failure mid-loop must restore the
    /// previous DB state instead of leaving a doc with M < N chunks.
    #[test]
    fn test_begin_transaction_rolls_back_partial_writes_on_drop() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document(
                "a.md",
                Some("a"),
                None,
                None,
                None,
                &[],
                None,
                "h_initial",
                0,
            )
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            Some("intro"),
            None,
            "initial body",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        let docs_before = db.document_count().unwrap();
        let chunks_before = db.chunk_count().unwrap();

        {
            let tx = db.begin_transaction().unwrap();
            // UPDATE branch on existing path "a.md" — wipes old chunks/vec/fts
            // and stages a new content_hash. Without commit, all of this must
            // disappear when the tx is dropped.
            db.upsert_document("a.md", Some("a"), None, None, None, &[], None, "h_NEW", 0)
                .unwrap();
            db.insert_chunk(
                doc_id,
                0,
                Some("new"),
                None,
                "new body",
                None,
                &dummy_embedding(0.2),
                1.0,
            )
            .unwrap();
            // tx dropped here without commit → rollback
            drop(tx);
        }

        let map = db.all_path_hashes().unwrap();
        assert_eq!(
            map.get("a.md"),
            Some(&"h_initial".to_string()),
            "rollback should restore original content_hash"
        );
        assert_eq!(db.document_count().unwrap(), docs_before);
        assert_eq!(db.chunk_count().unwrap(), chunks_before);
    }

    /// F-32: explicit `tx.commit()` persists writes — symmetric counterpart
    /// to the rollback-on-drop test above.
    #[test]
    fn test_begin_transaction_commits_on_explicit_commit() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document(
                "a.md",
                Some("a"),
                None,
                None,
                None,
                &[],
                None,
                "h_initial",
                0,
            )
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            Some("intro"),
            None,
            "initial body",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();

        {
            let tx = db.begin_transaction().unwrap();
            db.upsert_document("a.md", Some("a"), None, None, None, &[], None, "h_NEW", 0)
                .unwrap();
            db.insert_chunk(
                doc_id,
                0,
                Some("new"),
                None,
                "new body",
                None,
                &dummy_embedding(0.2),
                1.0,
            )
            .unwrap();
            tx.commit().unwrap();
        }

        let map = db.all_path_hashes().unwrap();
        assert_eq!(map.get("a.md"), Some(&"h_NEW".to_string()));
    }

    #[test]
    fn test_begin_immediate_tx_takes_reserved_lock() {
        // IMMEDIATE tx は開始時点で RESERVED lock を取得する。
        // 別 connection からの書き込みが lock 取得まで待たされることを 2-connection で検証。
        // (Deferred tx では出現時点でのみ lock 取得なので、BEGIN 直後は競合しない)。

        // TmpDir パターン: PID + nanos で unique な一時ディレクトリ
        struct TmpDir(std::path::PathBuf);
        impl Drop for TmpDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let tmp_dir = crate::test_support::unique_temp_path("groove-test-immediate-lock");
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let _guard = TmpDir(tmp_dir.clone());

        let db_path = tmp_dir.join("test.db").to_string_lossy().to_string();

        // conn A: Database wrapper で IMMEDIATE tx を開始 (未 commit)
        let db_a = Database::open(&db_path).unwrap();
        let _tx_a = db_a.begin_immediate_tx().unwrap();
        // _tx_a を保持したまま next block へ

        {
            // conn B: 同じ DB に raw rusqlite connection で接続、busy_timeout=0 (即失敗)
            let conn_b = rusqlite::Connection::open(&db_path).expect("failed to open db_path");
            conn_b
                .busy_timeout(std::time::Duration::ZERO)
                .expect("failed to set busy_timeout");

            // conn A が RESERVED lock を持っているため、conn B の BEGIN IMMEDIATE は
            // SQLITE_BUSY で失敗するはず
            let result = conn_b.execute("BEGIN IMMEDIATE", []);
            assert!(
                result.is_err(),
                "Expected SQLITE_BUSY when IMMEDIATE tx encounters held RESERVED lock, but succeeded"
            );
            let err_msg = result.unwrap_err().to_string();
            assert!(
                err_msg.contains("database is locked"),
                "Expected 'database is locked' error, got: {err_msg}"
            );
        }
        // conn_b は drop される (結果は無視)

        // _tx_a を drop (rollback) してから、新 connection が成功することを確認
        drop(_tx_a);

        {
            let conn_b =
                rusqlite::Connection::open(&db_path).expect("failed to open db_path for retry");
            conn_b
                .busy_timeout(std::time::Duration::ZERO)
                .expect("failed to set busy_timeout for retry");

            // lock が解放されたので BEGIN IMMEDIATE が成功するはず
            let result = conn_b.execute("BEGIN IMMEDIATE", []);
            assert!(
                result.is_ok(),
                "Expected BEGIN IMMEDIATE to succeed after IMMEDIATE tx rollback, but got: {:?}",
                result.unwrap_err()
            );
            // clean up: ROLLBACK を send
            let _ = conn_b.execute_batch("ROLLBACK");
        }
    }

    #[test]
    fn test_all_path_hashes_returns_all_rows() {
        let db = db_with_384();
        db.upsert_document("a.md", None, None, None, None, &[], None, "h_a", 0)
            .unwrap();
        db.upsert_document("b.md", None, None, None, None, &[], None, "h_b", 0)
            .unwrap();
        let map = db.all_path_hashes().unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("a.md"), Some(&"h_a".to_string()));
        assert_eq!(map.get("b.md"), Some(&"h_b".to_string()));
    }

    #[test]
    fn test_chunk_count_by_quality_splits_correctly() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("c.md", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(doc_id, 0, None, None, "x", None, &dummy_embedding(0.1), 0.9)
            .unwrap();
        db.insert_chunk(doc_id, 1, None, None, "y", None, &dummy_embedding(0.2), 0.1)
            .unwrap();
        let (above, below) = db.chunk_count_by_quality(0.5).unwrap();
        assert_eq!(above, 1);
        assert_eq!(below, 1);
    }

    #[test]
    fn test_chunks_for_path_returns_chunks_in_order() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document(
                "deep-dive/mcp/overview.md",
                Some("MCP Overview"),
                Some("mcp"),
                Some("deep-dive"),
                Some("1"),
                &[],
                Some("2026-04-16"),
                "h1",
                0,
            )
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            Some("Intro"),
            None,
            "hello",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        db.insert_chunk(
            doc_id,
            1,
            Some("Body"),
            None,
            "world",
            None,
            &dummy_embedding(0.2),
            1.0,
        )
        .unwrap();

        let out = db.chunks_for_path("deep-dive/mcp/overview.md").unwrap();
        assert_eq!(out.len(), 2);
        // chunk_index 順に返る
        assert_eq!(out[0].2.heading.as_deref(), Some("Intro"));
        assert_eq!(out[1].2.heading.as_deref(), Some("Body"));
        assert_eq!(out[0].1.len(), 384, "embedding dim must match");
        // 0.1 と 0.2 のはずだが、vec0 の f32 丸めがあるので許容誤差で比較。
        assert!((out[0].1[0] - 0.1).abs() < 1e-5);
        assert!((out[1].1[0] - 0.2).abs() < 1e-5);
        // seed node なので score は 1.0
        assert_eq!(out[0].2.score, 1.0);
        assert_eq!(out[0].2.path, "deep-dive/mcp/overview.md");
    }

    #[test]
    fn test_chunks_for_path_missing_returns_empty() {
        let db = db_with_384();
        let out = db.chunks_for_path("does/not/exist.md").unwrap();
        assert!(out.is_empty());
    }

    /// (BU-33) The seed read is bounded in SQL, and the caller learns whether
    /// anything was left behind without issuing a second query.
    #[test]
    fn the_capped_seed_read_reports_whether_more_chunks_exist() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("big.md", None, None, None, None, &[], None, "h1", 0)
            .unwrap();
        for i in 0..10 {
            db.insert_chunk(
                doc_id,
                i,
                Some(&format!("h{i}")),
                None,
                "body",
                None,
                &dummy_embedding(0.1 + 0.01 * i as f32),
                1.0,
            )
            .unwrap();
        }

        let (rows, more) = db.chunks_for_path_capped("big.md", 4).unwrap();
        assert_eq!(rows.len(), 4, "the cap must bound the rows that come back");
        assert!(more, "6 chunks were left behind");
        // The cap keeps chunk_index order, so it is the document's prefix.
        assert_eq!(rows[0].2.heading.as_deref(), Some("h0"));
        assert_eq!(rows[3].2.heading.as_deref(), Some("h3"));

        // cap == chunk count: everything fits, nothing is left behind.
        let (rows, more) = db.chunks_for_path_capped("big.md", 10).unwrap();
        assert_eq!(rows.len(), 10);
        assert!(
            !more,
            "a cap equal to the chunk count leaves nothing behind"
        );

        // cap above the chunk count behaves the same way.
        let (rows, more) = db.chunks_for_path_capped("big.md", 50).unwrap();
        assert_eq!(rows.len(), 10);
        assert!(!more);

        let (rows, more) = db.chunks_for_path_capped("does/not/exist.md", 4).unwrap();
        assert!(rows.is_empty());
        assert!(!more);
    }

    /// (BU-33) A `LIMIT` only bounds the *returned* rows. Without an index on
    /// `(document_id, chunk_index)` SQLite still scans every chunk and sorts
    /// the matches before taking the first `cap + 1`, so the seed read stays
    /// proportional to the whole knowledge base — measured at 8.00 ms vs
    /// 0.22 ms on 9,419 chunks. Assert the plan, not the clock: the clock is
    /// machine-dependent, the plan is the property that makes the bound real.
    #[test]
    fn the_capped_seed_read_is_index_backed_not_a_table_scan() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("d.md", None, None, None, None, &[], None, "h1", 0)
            .unwrap();
        for i in 0..5 {
            db.insert_chunk(
                doc_id,
                i,
                None,
                None,
                "body",
                None,
                &dummy_embedding(0.1),
                1.0,
            )
            .unwrap();
        }

        let plan: Vec<String> = db
            .conn
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT c.id, c.content, c.heading, c.document_id,
                        d.path, d.title, d.topic, d.date, d.tags
                 FROM chunks c
                 JOIN documents d ON d.id = c.document_id
                 WHERE d.path = ?1
                 ORDER BY c.chunk_index
                 LIMIT ?2",
            )
            .unwrap()
            .query_map(params!["d.md", 4i64], |row| row.get::<_, String>(3))
            .unwrap()
            .filter_map(std::result::Result::ok)
            .collect();
        let plan = plan.join(" | ");

        assert!(
            plan.contains("idx_chunks_doc_order"),
            "the seed read must be index-backed, got: {plan}"
        );
        assert!(
            !plan.contains("SCAN c"),
            "a full scan of chunks makes the cap cost-free only in appearance: {plan}"
        );
        assert!(
            !plan.contains("TEMP B-TREE"),
            "sorting every match before the LIMIT is the work the cap should avoid: {plan}"
        );
    }

    /// (#326) `groove doctor` asks for blank code chunks on every run, and a clean index has
    /// none. Walking every chunk to find that out cost ~5 s on 300k chunks; the partial
    /// index holds only the blank rows, so the answer costs what the leftovers cost. Assert
    /// the plan, not the clock, as the seed-read test above does.
    #[test]
    fn the_blank_chunk_query_reads_the_partial_index_not_the_chunks() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("src/a.rs", None, None, None, None, &[], None, "h1", 0)
            .unwrap();
        for i in 0..5 {
            db.insert_chunk_with_code(
                doc_id,
                i,
                None,
                None,
                if i == 4 { "" } else { "fn f() {}" },
                None,
                &dummy_embedding(0.1),
                1.0,
                CodeMeta {
                    line_range: Some((1, 2)),
                    symbol_kind: None,
                },
            )
            .unwrap();
        }

        let plan: Vec<String> = db
            .conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {}",
                meta::blank_source_chunks_sql()
            ))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .filter_map(std::result::Result::ok)
            .collect();
        let joined = plan.join(" | ");

        assert!(
            joined.contains("idx_chunks_blank"),
            "the blank rows must be found through the partial index, got: {joined}"
        );
        // `b` and `c` are the query's two aliases of `chunks`; `d` is `documents`.
        for line in &plan {
            let scans_chunks = ["SCAN b", "SCAN c", "SCAN chunks"]
                .iter()
                .any(|p| line.starts_with(p));
            assert!(
                !scans_chunks || line.contains("idx_chunks_blank"),
                "a scan of chunks outside the partial index walks every chunk: {joined}"
            );
        }
    }

    /// An index written before the partial index existed gains it on the next open, like
    /// every other `ensure_*` in `schema.rs` -- doctor must not fall back to a full walk on
    /// the indexes that most need the check.
    #[test]
    fn an_existing_index_gains_the_blank_chunk_index_on_open() {
        let dir = TempDir::new("blank-idx");
        let path = dir.path().join("groove.db");
        let path = path.to_str().unwrap();
        {
            let db = Database::open(path).unwrap();
            db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();
            // The shape a previous release left behind: no partial index.
            db.conn
                .execute_batch("DROP INDEX IF EXISTS idx_chunks_blank;")
                .unwrap();
        }
        let has_index = |db: &Database| -> bool {
            db.conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master \
                     WHERE type = 'index' AND name = 'idx_chunks_blank'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
                == 1
        };
        let db = Database::open(path).unwrap();
        assert!(has_index(&db), "reopening must create idx_chunks_blank");
        drop(db);
        // Idempotent: a second open is a no-op, not an error.
        let db = Database::open(path).unwrap();
        assert!(has_index(&db));
    }

    #[test]
    fn test_get_chunk_embedding_roundtrip() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("a.md", None, None, None, None, &[], None, "h1", 0)
            .unwrap();
        db.insert_chunk(doc_id, 0, None, None, "x", None, &dummy_embedding(0.3), 1.0)
            .unwrap();

        let chunk_id: i64 = db
            .conn
            .query_row(
                "SELECT id FROM chunks WHERE document_id = ?1",
                params![doc_id],
                |row| row.get(0),
            )
            .unwrap();

        let emb = db
            .get_chunk_embedding(chunk_id)
            .unwrap()
            .expect("must exist");
        assert_eq!(emb.len(), 384);
        assert!((emb[0] - 0.3).abs() < 1e-5);

        // 存在しない chunk_id は None
        assert!(db.get_chunk_embedding(99_999).unwrap().is_none());
    }

    #[test]
    fn test_fetch_embeddings_by_chunk_ids_returns_hashmap() {
        let db = db_with_384();
        let doc1 = db
            .upsert_document("a.md", None, None, None, None, &[], None, "h_a", 0)
            .unwrap();
        let c1 = db
            .insert_chunk(
                doc1,
                0,
                Some("h1"),
                None,
                "alpha",
                None,
                &dummy_embedding(0.1),
                1.0,
            )
            .unwrap();
        let c2 = db
            .insert_chunk(
                doc1,
                1,
                Some("h2"),
                None,
                "beta",
                None,
                &dummy_embedding(0.2),
                1.0,
            )
            .unwrap();
        let doc2 = db
            .upsert_document("b.md", None, None, None, None, &[], None, "h_b", 0)
            .unwrap();
        let c3 = db
            .insert_chunk(
                doc2,
                0,
                Some("h3"),
                None,
                "gamma",
                None,
                &dummy_embedding(0.3),
                1.0,
            )
            .unwrap();

        let ids = vec![c1, c2, c3];
        let result = db.fetch_embeddings_by_chunk_ids(&ids).expect("fetch");
        assert_eq!(result.len(), 3);
        assert!(result.contains_key(&c1));
        assert!(result.contains_key(&c2));
        assert!(result.contains_key(&c3));

        // 各 embedding が 384 次元
        for emb in result.values() {
            assert_eq!(emb.len(), 384);
        }

        // Sanity: 値が正しく往復していること (insert 時の dummy_embedding 値に一致)
        assert!((result[&c1][0] - 0.1).abs() < 1e-5);
        assert!((result[&c2][0] - 0.2).abs() < 1e-5);
        assert!((result[&c3][0] - 0.3).abs() < 1e-5);
    }

    #[test]
    fn test_fetch_embeddings_by_chunk_ids_skips_missing() {
        let db = db_with_384();
        let doc1 = db
            .upsert_document("a.md", None, None, None, None, &[], None, "h_a", 0)
            .unwrap();
        let c1 = db
            .insert_chunk(
                doc1,
                0,
                Some("h1"),
                None,
                "alpha",
                None,
                &dummy_embedding(0.1),
                1.0,
            )
            .unwrap();

        let ids = vec![c1, 9999, 10000];
        let result = db.fetch_embeddings_by_chunk_ids(&ids).expect("fetch");
        assert_eq!(result.len(), 1, "missing ids should be silently skipped");
        assert!(result.contains_key(&c1));
    }

    #[test]
    fn test_fetch_embeddings_by_chunk_ids_empty_input() {
        let db = db_with_384();
        let result = db.fetch_embeddings_by_chunk_ids(&[]).expect("fetch");
        assert!(result.is_empty());
    }

    #[test]
    fn test_fetch_embeddings_by_chunk_ids_batches_above_sqlite_limit() {
        // SQLITE_MAX_VARIABLE_NUMBER (32766) を超える chunk_ids でも batch
        // 分割で正常動作することを確認 (codex review #5 の regression guard)。
        // 600 chunks (= EMBEDDING_FETCH_BATCH=500 を 1 batch 超える) を作る。
        let db = db_with_384();
        let doc_id = db
            .upsert_document(
                "/big.md",
                Some("big"),
                Some("topic"),
                None,
                None,
                &[],
                None,
                "h",
                0,
            )
            .expect("upsert");
        let n = 600;
        let mut ids = Vec::with_capacity(n);
        for i in 0..n {
            let cid = db
                .insert_chunk(
                    doc_id,
                    i as i32,
                    Some("h"),
                    None,
                    "c",
                    None,
                    &dummy_embedding((i as f32) * 0.001),
                    1.0,
                )
                .expect("insert");
            ids.push(cid);
        }
        let result = db.fetch_embeddings_by_chunk_ids(&ids).expect("fetch");
        assert_eq!(
            result.len(),
            n,
            "all {n} embeddings should be returned across batches"
        );
        for &id in &ids {
            assert!(
                result.contains_key(&id),
                "chunk_id {id} missing from batched fetch"
            );
        }
    }

    #[test]
    fn test_fetch_embeddings_by_chunk_ids_boundary_table() {
        // codex 罠 5 (SQLite IN limit) cluster の 2 件目防御。
        // EMBEDDING_FETCH_BATCH を境界とする 5 値を直接 round-trip 検証。
        // 値を `EMBEDDING_FETCH_BATCH` 定数に bind することで、
        // 将来 batch サイズを変えた時に boundary 値が連動するよう保証する
        // (= マジックナンバー 499/500/501/1500 を直書きしない)。
        // 3 * batch (現在 1500) で batch 跨ぎ + 複数 batch 連結を検証
        // (`32766` SQLite default MAX_VARIABLE_NUMBER 直前は CI cost が見合わないため out-of-scope)。
        let efb = EMBEDDING_FETCH_BATCH;
        for &n in &[0_usize, efb - 1, efb, efb + 1, 3 * efb] {
            let db = db_with_384();
            let doc_id = db
                .upsert_document(
                    "/big.md",
                    Some("big"),
                    Some("topic"),
                    None,
                    None,
                    &[],
                    None,
                    "h",
                    0,
                )
                .expect("upsert");
            let mut ids = Vec::with_capacity(n);
            for i in 0..n {
                let cid = db
                    .insert_chunk(
                        doc_id,
                        i as i32,
                        Some("h"),
                        None,
                        "c",
                        None,
                        &dummy_embedding((i as f32) * 0.001),
                        1.0,
                    )
                    .expect("insert");
                ids.push(cid);
            }
            let result = db.fetch_embeddings_by_chunk_ids(&ids).expect("fetch");
            assert_eq!(result.len(), n, "round-trip count mismatch for n={n}");
            for &id in &ids {
                assert!(result.contains_key(&id), "chunk_id {id} missing for n={n}");
            }
        }
    }

    proptest::proptest! {
        // proptest で 0..=200 の任意 N を sweep、round-trip 完全一致を assert。
        // PROPTEST_CASES = 64 で IO-heavy test の cost を抑制。
        #![proptest_config(proptest::test_runner::Config {
            cases: 64,
            ..proptest::test_runner::Config::default()
        })]

        #[test]
        fn prop_fetch_embeddings_by_chunk_ids_round_trip(n in 0_usize..=200) {
            let db = db_with_384();
            let doc_id = db
                .upsert_document("/big.md", Some("big"), Some("topic"), None, None, &[], None, "h", 0)
                .expect("upsert");
            let mut ids = Vec::with_capacity(n);
            for i in 0..n {
                let cid = db
                    .insert_chunk(
                        doc_id,
                        i as i32,
                        Some("h"),
                        None,
                        "c", None,
                        &dummy_embedding((i as f32) * 0.001),
                        1.0,
                    )
                    .expect("insert");
                ids.push(cid);
            }
            let result = db.fetch_embeddings_by_chunk_ids(&ids).expect("fetch");
            proptest::prop_assert_eq!(result.len(), n);
            for &id in &ids {
                proptest::prop_assert!(result.contains_key(&id), "chunk_id {id} missing");
            }
        }
    }

    #[test]
    fn test_fts_table_created_on_init() {
        let db = Database::open_in_memory().unwrap();
        let name: String = db
            .conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE type='table' AND name='fts_chunks'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(name, "fts_chunks");
    }

    // feature-48: `test_sanitize_fts_query` はここにあった。旧 FTS クエリ加工契約
    // (クエリ全体を単一 phrase 化) を pin するテストであり、その契約の変更自体が
    // feature-48 の目的なので、同等以上の網羅を新契約で行う分割表テストを
    // `db/fts_query.rs` に置いた上で削除した。旧テストの 6 ケースのうち挙動が
    // 変わらない 3 つ (空 / 空白のみ / `エラー`) は
    // `old_contract_cases_that_must_not_change` が、残り 3 つ (`E0382` /
    // `foo "bar" AND` / `ab`) は分割表テストが引き継いでいる。

    // ---------------------------------------------------------------------
    // feature-48: クエリの token 化が DB 経路で効いていることの確認。
    // fts_query.rs の unit test は文字列しか見ないので、生成した式が実際に
    // SQLite に受理され、意図した chunk を引くことはここでしか確かめられない。
    // ---------------------------------------------------------------------

    /// feature-48 用の 1 doc 1 chunk ヘルパ (`tune.rs` の `add_doc` と同型)。
    fn add_fts_doc(db: &Database, path: &str, heading: &str, content: &str, e: f32) {
        let doc = db
            .upsert_document(path, Some(path), None, None, None, &[], None, path, 0)
            .unwrap();
        db.insert_chunk(
            doc,
            0,
            Some(heading),
            None,
            content,
            None,
            &vec![e; 384],
            1.0,
        )
        .unwrap();
    }

    #[test]
    fn a_japanese_natural_language_query_now_reaches_fts() {
        let db = db_with_384();
        add_fts_doc(
            &db,
            "a.md",
            "再ランキング",
            "再ランキングの評価をやり直す手順をここにまとめる。",
            0.1,
        );
        add_fts_doc(&db, "b.md", "無関係", "quokka husbandry notes", 0.2);

        // クエリ全体は 1 件にも逐語で出現しない。旧実装ではここが 0 件だった。
        let hits = db
            .search_fts_candidates(
                "再ランキングの評価について",
                10,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        assert_eq!(hits.len(), 1, "token 化した FTS が本文を引けること");
        assert_eq!(hits[0].1.path, "a.md");

        // 同じ fixture でも、全体を quote すれば旧挙動 (逐語) に戻る = 逃げ道が効く。
        let verbatim = db
            .search_fts_candidates(
                "\"再ランキングの評価について\"",
                10,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        assert!(
            verbatim.is_empty(),
            "quote で囲めば逐語検索のまま = 旧挙動を再現できる"
        );
    }

    #[test]
    fn fts_candidates_union_the_tokens_rather_than_intersecting_them() {
        let db = db_with_384();
        add_fts_doc(&db, "a.md", "A", "zebrafish larvae in assays", 0.1);
        add_fts_doc(&db, "b.md", "B", "completely unrelated prose here", 0.2);

        // どちらの chunk も両方の語は持たない。AND なら 0 件になる。
        let hits = db
            .search_fts_candidates(
                "zebrafish prose",
                10,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        assert_eq!(hits.len(), 2, "token は OR で結ばれる (AND なら 0 件)");
    }

    #[test]
    fn fts_call_is_counted_even_when_the_query_compiles_to_nothing() {
        // AU-22 の往復会計は「呼んだ回数」で数える。`ParsedQuery::match_expr` が
        // None を返すクエリも 1 往復として数える現行の並び順 — counter は
        // `search_fts_candidates_parsed` の早期 return より上にある — を pin する。
        let db = db_with_384();
        add_fts_doc(&db, "a.md", "A", "anything", 0.1);
        FTS_CANDIDATE_CALLS.with(|c| c.set(0));
        let _ = db
            .search_fts_candidates("ab", 10, &SearchFilters::default(), FusionParams::default())
            .unwrap();
        assert_eq!(FTS_CANDIDATE_CALLS.with(|c| c.get()), 1);
    }

    #[test]
    fn every_generated_expression_is_accepted_by_fts5() {
        // 文字列比較テストは「生成式が SQLite に受理されるか」を 1 度も見ていない。
        // escape 崩れ / NUL / 制御文字はここでしか捕まらない。
        let db = db_with_384();
        let inputs = [
            "再ランキングの評価について",
            "retry budget の設定",
            "\"Foundry Local\" の設定",
            "\"再ランキングの評価について\"",
            "E0382",
            "暗号化",
            "評価は",
            "システム化",
            "\"ab\" テスト",
            "ab",
            "",
            "   ",
            "エラー",
            "foo \"bar\" AND",
            "\"say \"\"hi\"\"\"",
            "\"ab\"\"cd\"",
            "\"\"\"\"",
            "abc \"def",
            "\"\" テスト",
            "abc abc def",
            "ランキング 再ランキング",
            "!!! ??? 、。",
            "sqlite-vec",
            "grooveseek",
            "ＡＢＣ検索",
            "한국어 Привет",
            "評価・分析",
            "クロス・エンコーダ",
            "再ランキング化",
            "の評価は",
            "abcｶﾀｶﾅ",
            "サーバー",
            "代々木",
            "あ亜ア",
            "再 ランキング",
            "AI と ML",
            "heading:foo",
            "foo OR bar",
            "再\"ランキング\"",
            "\"ランキング\"化",
            "sagashiro-embed-r4 の",
            "の再ランキング",
            "\"ランキング\"",
            "---",
            "評価\u{FF65}分析",
            "\"a\0bc\"",
            "NEAR(a b) * ^x",
            "emoji 🦀 query",
            // proptest が縮小して見つけた形。NUL を挟んだ 2 群 + `¹` (U+00B9、
            // Unicode カテゴリ No なので `is_alphanumeric()` が true = 語構成文字)。
            // 明示的な入力として残しておく。
            "A0\u{00B9}\0Aa\u{00B9}",
        ];
        for raw in inputs {
            let hits = db.search_fts_candidates(
                raw,
                10,
                &SearchFilters::default(),
                FusionParams::default(),
            );
            assert!(
                hits.is_ok(),
                "FTS5 rejected the expression built from {raw:?}: {:?}",
                hits.err()
            );
        }
    }

    /// full-audit 2026-08-12 テスト軸 C-1: 上の `every_generated_expression_is_accepted_by_fts5`
    /// は 50 件の固定入力で、その中の `A0¹\0Aa¹` は「proptest が縮小して見つけた形を
    /// 凍結したもの」= generator は開発中に使って捨てられていた。
    ///
    /// `fts_query.rs` の property 3 本は Rust 側の不変条件しか見ないので、
    /// **生成した式が SQLite に受理されるか**は誰も生成器で試していない。escape 規約や
    /// 文字クラスを将来いじった時、固定リストに無い形が syntax error を起こすと
    /// `search_fts_candidates` が `Err` になり、**検索全体が落ちる**。
    /// in-memory DB なのでモデル DL は不要 = 既定の `cargo test` に載る。
    #[test]
    fn generated_expressions_stay_valid_fts5_for_arbitrary_queries() {
        let db = db_with_384();
        add_fts_doc(&db, "a.md", "A", "anything at all", 0.1);

        let mut runner = proptest::test_runner::TestRunner::new(proptest::test_runner::Config {
            cases: 256,
            failure_persistence: None,
            ..proptest::test_runner::Config::default()
        });
        runner
            .run(
                &proptest::string::string_regex(".{0,120}").unwrap(),
                |raw| {
                    let hits = db.search_fts_candidates(
                        &raw,
                        10,
                        &SearchFilters::default(),
                        FusionParams::default(),
                    );
                    proptest::prop_assert!(
                        hits.is_ok(),
                        "FTS5 rejected the expression built from {raw:?}: {:?}",
                        hits.err()
                    );
                    Ok(())
                },
            )
            .unwrap();
    }

    // ---------------------------------------------------------------------
    // 除外構文 (F-4)。fts_query.rs の unit test は文字列しか見ないので、
    // 「生成した `(正) NOT (負)` 式が SQLite で意図した行を落とすか」「vector 半身が
    // 同じ集合で落ちるか」はここでしか確かめられない。in-memory なのでモデル不要。
    // ---------------------------------------------------------------------

    /// 括弧の検出器でもある。`(P) NOT (N)` の括弧を落とすと FTS5 は
    /// `"tokio" OR ("rayon" NOT "async")` と読み、async 入りの tokio 行が生き残る。
    #[test]
    fn a_chunk_holding_an_excluded_term_never_reaches_the_fts_leg() {
        let db = db_with_384();
        add_fts_doc(&db, "a.md", "A", "tokio async runtime", 0.1);
        add_fts_doc(&db, "b.md", "B", "tokio sync runtime", 0.2);
        add_fts_doc(&db, "c.md", "C", "rayon parallel", 0.3);

        let hits = db
            .search_fts_candidates(
                "tokio rayon -async",
                10,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        let mut paths: Vec<&str> = hits.iter().map(|(_, r)| r.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(
            paths,
            vec!["b.md", "c.md"],
            "the excluded term must not survive on either arm of the OR"
        );
    }

    /// 除外は FTS 半身だけの話ではない。vector 側の最近傍でも落ちる。
    #[test]
    fn an_excluded_term_drops_the_vector_nearest_chunk_too() {
        let db = db_with_384();
        // 最近傍 (クエリ埋め込みと同値) の側に除外語を置く。
        add_fts_doc(&db, "near.md", "N", "tokio async runtime", 0.5);
        add_fts_doc(&db, "far.md", "F", "tokio runtime basics", 0.1);

        let control = db
            .search_hybrid(
                "tokio",
                &dummy_embedding(0.5),
                10,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        assert_eq!(
            control[0].path, "near.md",
            "control: without an exclusion the vector-nearest chunk ranks first"
        );

        let hits = db
            .search_hybrid(
                "tokio -async",
                &dummy_embedding(0.5),
                10,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        let paths: Vec<&str> = hits.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["far.md"],
            "the vector half must drop the chunk the negative expression matches"
        );
    }

    /// 「含まれるか」は FTS5 の tokenizer が決める = `case_sensitive 0` と
    /// `remove_diacritics 1` がそのまま除外にも効く (Rust 側に 2 つ目の判定を持たない)。
    #[test]
    fn exclusion_is_judged_by_the_trigram_tokenizer_case_and_diacritics_included() {
        let db = db_with_384();
        add_fts_doc(&db, "upper.md", "U", "pipelines Async everywhere", 0.1);
        add_fts_doc(
            &db,
            "accent.md",
            "D",
            "pipelines \u{c1}sync everywhere",
            0.2,
        );
        add_fts_doc(&db, "plain.md", "P", "pipelines everywhere", 0.3);

        let hits = db
            .search_fts_candidates(
                "pipelines -async",
                10,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        let paths: Vec<&str> = hits.iter().map(|(_, r)| r.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["plain.md"],
            "`Async` and `\u{c1}sync` are the same trigrams as `async` to this tokenizer"
        );
    }

    #[test]
    fn the_excluded_id_set_is_the_rows_the_negative_expression_matches() {
        let db = db_with_384();
        // 除外語は **2 chunk** に置く。1 個だと `LIMIT 1` を足す mutation
        // (= 静かな除外漏れ) がこのテストを緑のまま通り抜ける。
        add_fts_doc(&db, "a.md", "A", "tokio async runtime", 0.1);
        add_fts_doc(&db, "b.md", "B", "tokio sync runtime", 0.2);
        add_fts_doc(&db, "c.md", "C", "rayon async pools", 0.3);

        assert!(
            db.excluded_chunk_ids(None).unwrap().is_empty(),
            "no negative expression means nothing is excluded"
        );

        let expected: std::collections::HashSet<i64> = db
            .conn
            .prepare("SELECT rowid FROM fts_chunks WHERE fts_chunks MATCH ?1")
            .unwrap()
            .query_map(params!["\"async\""], |row| row.get::<_, i64>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(
            expected.len(),
            2,
            "fixture: two chunks hold the excluded term"
        );
        assert_eq!(
            db.excluded_chunk_ids(Some("(\"async\")")).unwrap(),
            expected,
            "every matching row, not a capped prefix of them"
        );
    }

    /// 最近傍が除外語を持っていても `limit` は埋まる = KNN を広げてから落としている。
    #[test]
    fn exclusion_overfetches_the_vector_leg_so_the_limit_is_still_filled() {
        let db = db_with_384();
        add_fts_doc(&db, "near.md", "N", "tokio async runtime", 0.5);
        add_fts_doc(&db, "next.md", "X", "tokio runtime basics", 0.49);

        let excluded = db.excluded_chunk_ids(Some("(\"async\")")).unwrap();
        assert_eq!(
            excluded.len(),
            1,
            "fixture: the nearest chunk is the excluded one"
        );

        let hits = db
            .search_vec_candidates_excluding(
                &dummy_embedding(0.5),
                1,
                &SearchFilters::default(),
                &excluded,
            )
            .unwrap();
        assert_eq!(
            hits.len(),
            1,
            "with k=1 the KNN returns only the excluded chunk and the caller gets nothing"
        );
        assert_eq!(hits[0].1.path, "next.md");
    }

    /// (codex review round 1, P2) over-fetch の**枠そのもの**が除外で尽きる形。
    ///
    /// 倍率をかけた 1 回きりの KNN では、最初の 1 枠 (`limit` に over-fetch 倍率を
    /// かけた件数) が全部除外語を持っていれば、その 1 件後ろに適格な近傍がいても 0 件で返る
    /// (`-について` のように大半の chunk に当たる除外語で現実に起きる)。
    /// 埋まるまで `k` を倍にして取り直すこと、を固定する。
    #[test]
    fn exclusion_keeps_fetching_until_the_limit_is_filled() {
        let db = db_with_384();
        // 最初の枠 (limit=1 なので FILTER_OVERFETCH_FACTOR 件) を除外語だけで
        // 埋め尽くし、適格な chunk はその後ろに置く。件数は定数から導く —
        // 10 を書き写すと、倍率を変えた日にこのテストが黙って意味を失う。
        let planted = crate::db::search::FILTER_OVERFETCH_FACTOR + 2;
        for i in 0..planted {
            add_fts_doc(
                &db,
                &format!("drop{i:02}.md"),
                "D",
                "tokio async runtime",
                0.5 - (i as f32 + 1.0) * 0.001,
            );
        }
        add_fts_doc(
            &db,
            "keep.md",
            "K",
            "tokio runtime basics",
            0.5 - (planted as f32 + 1.0) * 0.001,
        );

        let excluded = db.excluded_chunk_ids(Some("(\"async\")")).unwrap();
        assert_eq!(
            excluded.len(),
            planted as usize,
            "fixture: every chunk nearer than keep.md holds the excluded term"
        );

        VEC_KNN_ATTEMPTS.with(|c| c.set(0));
        let hits = db
            .search_vec_candidates_excluding(
                &dummy_embedding(0.5),
                1,
                &SearchFilters::default(),
                &excluded,
            )
            .unwrap();
        assert_eq!(
            hits.len(),
            1,
            "the eligible neighbour sits just past the first over-fetch window"
        );
        assert_eq!(hits[0].1.path, "keep.md");
        assert_eq!(
            VEC_KNN_ATTEMPTS.with(|c| c.get()),
            2,
            "the first window was exhausted, so the KNN had to be widened once"
        );
    }

    /// 除外が無いクエリでは KNN は **1 回**。filter だけで枠が空になっても
    /// 取り直さない — それは feature-26 以来の既存挙動で、除外の再取得ループが
    /// 巻き込んで変えてよいものではない。
    #[test]
    fn a_query_without_exclusions_fetches_once() {
        let db = db_with_384();
        for i in 0..(crate::db::search::FILTER_OVERFETCH_FACTOR + 2) {
            add_fts_doc(
                &db,
                &format!("q{i:02}.md"),
                "Q",
                "tokio runtime",
                0.5 - (i as f32 + 1.0) * 0.001,
            );
        }
        // どの chunk も届かない quality 閾値 = over-fetch した枠が空になる形。
        let filters = SearchFilters {
            min_quality: 2.0,
            ..Default::default()
        };

        VEC_KNN_ATTEMPTS.with(|c| c.set(0));
        let hits = db
            .search_vec_candidates(&dummy_embedding(0.5), 1, &filters)
            .unwrap();
        assert!(hits.is_empty(), "the filter rejects every candidate");
        assert_eq!(
            VEC_KNN_ATTEMPTS.with(|c| c.get()),
            1,
            "without an exclusion the KNN runs exactly once, as it did before"
        );
    }

    /// (codex review round 2, P2) 足りない原因が filter なら、除外語が corpus の
    /// **どこかに**当たっているだけで枠を広げてはいけない。
    ///
    /// 広げると、取ってきた候補を 1 件も落としていない `-term` が、無関係な
    /// filter 付きクエリの候補リストを変え、KNN を 4096 まで引き延ばす。同じクエリを
    /// 除外なしで投げたときと**同じ挙動**でなければならない。
    #[test]
    fn a_filter_only_shortfall_does_not_widen_for_an_irrelevant_exclusion() {
        let db = db_with_384();
        // 最初の枠 (limit=1) をちょうど超える数の近傍。どれも除外語を持たない。
        let planted = crate::db::search::FILTER_OVERFETCH_FACTOR + 2;
        for i in 0..planted {
            add_fts_doc(
                &db,
                &format!("near{i:02}.md"),
                "N",
                "tokio runtime notes",
                0.5 - (i as f32 + 1.0) * 0.001,
            );
        }
        // 除外語を持つ chunk は **最初のページの外**に置く (クエリ埋め込みから遠い)。
        add_fts_doc(&db, "far.md", "F", "rayon parallel pools", 0.9);

        let excluded = db.excluded_chunk_ids(Some("(\"rayon\")")).unwrap();
        assert_eq!(
            excluded.len(),
            1,
            "fixture: the excluded chunk exists, but sits past the first window"
        );
        // 足りない原因はこちら: どの chunk も届かない quality 閾値。
        let filters = SearchFilters {
            min_quality: 2.0,
            ..Default::default()
        };

        VEC_KNN_ATTEMPTS.with(|c| c.set(0));
        let with_exclusion = db
            .search_vec_candidates_excluding(&dummy_embedding(0.5), 1, &filters, &excluded)
            .unwrap();
        let attempts = VEC_KNN_ATTEMPTS.with(|c| c.get());

        VEC_KNN_ATTEMPTS.with(|c| c.set(0));
        let without_exclusion = db
            .search_vec_candidates(&dummy_embedding(0.5), 1, &filters)
            .unwrap();

        let ids = |hits: &[(i64, SearchResult)]| hits.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        assert_eq!(
            ids(&with_exclusion),
            ids(&without_exclusion),
            "an exclusion that discarded nothing must leave the candidate list alone"
        );
        assert_eq!(
            attempts,
            VEC_KNN_ATTEMPTS.with(|c| c.get()),
            "and it must cost the same number of KNN queries as having no exclusion at all"
        );
        assert_eq!(attempts, 1, "which is one");
    }

    /// (codex review round 3, P2) filter が既に落としている行を、除外でも落ちたからと
    /// いって「除外のせいで足りない」に数えない。
    ///
    /// 数えると、広げた先で読み直すのは**同じ prefix** なので、その行がまた除外として
    /// 数えられ、上限まで倍々に伸び続ける。しかも伸ばした先で「filter を通る遠い行」を
    /// 拾ってしまう — 同じクエリを除外なしで投げたら決して取ってこない行が返る。
    ///
    /// (kuriya 1327) ここの filter は category で、今は KNN の前に効くので、落ちる行は除外の
    /// 判定まで来ない。KNN の後で落とす filter (`min_quality` だけの検索) の側は
    /// [`an_excluded_row_min_quality_also_rejects_does_not_widen`] が見る。
    #[test]
    fn an_excluded_row_a_filter_also_rejects_does_not_widen() {
        let db = db_with_384();
        let add = |path: &str, category: &str, content: &str, e: f32| {
            let doc = db
                .upsert_document(
                    path,
                    Some(path),
                    None,
                    Some(category),
                    None,
                    &[],
                    None,
                    path,
                    0,
                )
                .unwrap();
            db.insert_chunk(doc, 0, Some("H"), None, content, None, &vec![e; 384], 1.0)
                .unwrap();
        };

        // 最初の枠を埋める近傍は、除外語を持ち **かつ** category filter でも落ちる。
        let planted = crate::db::search::FILTER_OVERFETCH_FACTOR + 2;
        for i in 0..planted {
            add(
                &format!("near{i:02}.md"),
                "wrong",
                "rayon parallel pools",
                0.5 - (i as f32 + 1.0) * 0.001,
            );
        }
        // filter を通る唯一の行は遠い = 最初の枠には入らない。枠を広げれば届いてしまう。
        add("far.md", "right", "tokio runtime notes", 0.9);

        let excluded = db.excluded_chunk_ids(Some("(\"rayon\")")).unwrap();
        assert_eq!(
            excluded.len(),
            planted as usize,
            "fixture: every chunk in the first window holds the excluded term"
        );
        let filters = SearchFilters {
            category: Some("right"),
            ..Default::default()
        };

        VEC_KNN_ATTEMPTS.with(|c| c.set(0));
        let with_exclusion = db
            .search_vec_candidates_excluding(&dummy_embedding(0.5), 1, &filters, &excluded)
            .unwrap();
        let attempts = VEC_KNN_ATTEMPTS.with(|c| c.get());

        VEC_KNN_ATTEMPTS.with(|c| c.set(0));
        let without_exclusion = db
            .search_vec_candidates(&dummy_embedding(0.5), 1, &filters)
            .unwrap();

        let ids = |hits: &[(i64, SearchResult)]| hits.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        assert_eq!(
            ids(&with_exclusion),
            ids(&without_exclusion),
            "those rows were lost to the filter with or without the exclusion, so the \
             exclusion must not reach past the window for a row the plain query never sees"
        );
        assert_eq!(
            attempts,
            VEC_KNN_ATTEMPTS.with(|c| c.get()),
            "and it must cost the same number of KNN queries"
        );
        assert_eq!(attempts, 1, "which is one");
    }

    #[test]
    fn count_fts_matches_counts_positives_minus_negatives() {
        let db = db_with_384();
        add_fts_doc(&db, "a.md", "A", "tokio async runtime", 0.1);
        add_fts_doc(&db, "b.md", "B", "tokio sync runtime", 0.2);
        add_fts_doc(&db, "c.md", "C", "tokio async pools", 0.3);

        assert_eq!(db.count_fts_matches("tokio").unwrap(), 3);
        assert_eq!(
            db.count_fts_matches("tokio -async").unwrap(),
            1,
            "rows holding the excluded term are not counted"
        );
    }

    /// SQLite fts5 の公式 docs は NOT と LIMIT の相互作用を書いていないので、実機で固定する。
    /// `NOT` は MATCH 式の**中**にあるので `LIMIT` は除外後の行に効く — 逆なら
    /// 除外語を含む行が枠を食って、返る件数が静かに減る。
    #[test]
    fn the_limit_is_applied_after_the_exclusion_not_before() {
        let db = db_with_384();
        for i in 0..8 {
            add_fts_doc(&db, &format!("drop{i}.md"), "D", "alpha beta gamma", 0.1);
        }
        for i in 0..2 {
            add_fts_doc(&db, &format!("keep{i}.md"), "K", "alpha gamma only", 0.2);
        }

        let hits = db
            .search_fts_candidates(
                "alpha -beta",
                2,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        assert_eq!(
            hits.len(),
            2,
            "the limit must be filled from the rows that survive the NOT"
        );
        for (_, r) in &hits {
            assert!(!r.content.contains("beta"), "{:?}", r.path);
        }
    }

    /// [`every_generated_expression_is_accepted_by_fts5`] の兄弟。除外を含む形の式が
    /// SQLite に受理されること (escape 崩れ / NUL / 括弧の対応はここでしか捕まらない)。
    #[test]
    fn every_generated_expression_with_an_exclusion_is_accepted_by_fts5() {
        let db = db_with_384();
        add_fts_doc(&db, "a.md", "A", "anything at all", 0.1);

        // 除外側の上限 (32) を越える数。cap を跨いだ式も受理されること。
        let many_exclusions = (0..40)
            .map(|i| format!("-x{i:02}"))
            .collect::<Vec<_>>()
            .join(" ");
        let inputs = [
            "rust -async",
            "-async rust",
            "foo -\"bar baz\"",
            "-\"say \"\"hi\"\"\"",
            "-foo",
            "-\"ab\"",
            "--foo",
            "- foo",
            "a -b -c",
            "-日本語 テスト",
            "-x\"y\" z",
            "NEAR(a b) -x",
            "-\0ab cd",
            "-\"a\0b\" cd",
            many_exclusions.as_str(),
        ];
        for raw in inputs {
            let hits = db.search_fts_candidates(
                raw,
                10,
                &SearchFilters::default(),
                FusionParams::default(),
            );
            assert!(
                hits.is_ok(),
                "FTS5 rejected the expression built from {raw:?}: {:?}",
                hits.err()
            );
            // 負の式は `NOT` の中だけでなく、vector 半身を濾すための**単独の**
            // MATCH クエリとしても SQLite に渡る。そちらの受理も同じ入力で見る —
            // ここが赤くなると hybrid 検索そのものが Err で落ちる。
            let negative = parse_query(raw).negative_match();
            let ids = db.excluded_chunk_ids(negative.as_deref());
            assert!(
                ids.is_ok(),
                "FTS5 rejected the negative expression built from {raw:?}: {:?}",
                ids.err()
            );
        }
    }

    #[test]
    fn test_parse_dim_from_create_sql() {
        let sql = "CREATE VIRTUAL TABLE vec_chunks USING vec0(\
                   chunk_id INTEGER PRIMARY KEY, embedding float[1024])";
        assert_eq!(parse_dim_from_create_sql(sql), Some(1024));

        let sql2 = "CREATE VIRTUAL TABLE vec_chunks USING vec0(chunk_id, embedding float[384] )";
        assert_eq!(parse_dim_from_create_sql(sql2), Some(384));

        assert_eq!(parse_dim_from_create_sql("no float here"), None);
    }

    #[test]
    fn test_init_does_not_create_vec_chunks_without_meta() {
        let db = Database::open_in_memory().unwrap();
        assert_eq!(db.current_vec_dim().unwrap(), None);
    }

    #[test]
    fn test_verify_creates_vec_chunks_with_declared_dim() {
        let db = Database::open_in_memory().unwrap();
        db.verify_embedding_meta("bge-m3", 1024).unwrap();
        assert_eq!(db.current_vec_dim().unwrap(), Some(1024));

        // 1024-dim embedding を insert できることを確認
        let doc_id = db
            .upsert_document("x.md", Some("x"), None, None, None, &[], None, "h", 0)
            .unwrap();
        let emb: Vec<f32> = vec![0.1; 1024];
        db.insert_chunk(doc_id, 0, None, None, "hi", None, &emb, 1.0)
            .unwrap();
        assert_eq!(db.chunk_count().unwrap(), 1);
    }

    #[test]
    fn test_ensure_vec_chunks_rejects_mismatched_dim() {
        let db = Database::open_in_memory().unwrap();
        db.ensure_vec_chunks_table(384).unwrap();
        let err = db.ensure_vec_chunks_table(1024).expect_err("must reject");
        assert!(err.to_string().contains("float[384]"));
    }

    /// (BU-28) The reason `MIN_PHRASE_CHARS` is 3, asserted against the
    /// tokenizer rather than against the constant.
    ///
    /// `fts_query.rs` drops phrases shorter than three characters because the
    /// trigram tokenizer cannot match them — such a phrase is not an error, it
    /// simply returns nothing, forever. Every test in that module encodes that
    /// floor, and all of them would keep passing if the tokenizer were swapped
    /// for one with a different floor: they would agree with each other while
    /// silently disagreeing with SQLite.
    ///
    /// So this asks the tokenizer directly. If it ever starts matching a
    /// two-character phrase, this fails and `MIN_PHRASE_CHARS` is the thing to
    /// revisit — not this test.
    #[test]
    fn the_trigram_tokenizer_is_why_short_phrases_are_dropped() {
        let db = db_with_384();
        db.conn
            .execute(
                "INSERT INTO fts_chunks(rowid, heading, context, content) VALUES (1, '', '', ?1)",
                ["alpha beta gamma"],
            )
            .unwrap();

        let matches = |phrase: &str| -> u32 {
            db.conn
                .query_row(
                    "SELECT COUNT(*) FROM fts_chunks WHERE fts_chunks MATCH ?1",
                    [format!("\"{phrase}\"")],
                    |r| r.get(0),
                )
                .unwrap_or_else(|e| panic!("MATCH {phrase:?} failed: {e}"))
        };

        // Three characters and up: the tokenizer can see them.
        for phrase in ["alp", "alph", "alpha", "eta gam"] {
            assert_eq!(
                matches(phrase),
                1,
                "{phrase:?} is at least 3 characters and occurs in the content, \
                 so the trigram tokenizer must match it"
            );
        }

        // Below three: silently empty. Not an error — which is exactly why the
        // query compiler has to drop these itself.
        for phrase in ["a", "al", "ph"] {
            assert_eq!(
                matches(phrase),
                0,
                "{phrase:?} is below the trigram floor, so it must match nothing \
                 even though it is a substring of the content. If this now \
                 returns 1, the tokenizer changed and MIN_PHRASE_CHARS in \
                 fts_query.rs no longer has a reason to be 3"
            );
        }
    }

    /// Helper: FTS row count (contentless でも COUNT は通る)
    fn fts_count(db: &Database) -> u32 {
        db.conn
            .query_row("SELECT COUNT(*) FROM fts_chunks", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn test_insert_chunk_populates_fts() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("a.md", Some("a"), None, None, None, &[], None, "h", 0)
            .unwrap();
        let chunk_id = db
            .insert_chunk(
                doc_id,
                0,
                Some("Intro"),
                None,
                "hello world",
                None,
                &dummy_embedding(0.1),
                1.0,
            )
            .unwrap();
        assert_eq!(fts_count(&db), 1);

        // rowid が chunks.id と一致
        let fts_rowid: i64 = db
            .conn
            .query_row("SELECT rowid FROM fts_chunks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_rowid, chunk_id);
    }

    #[test]
    fn test_delete_document_cascades_to_fts() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("a.md", Some("a"), None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            None,
            None,
            "hi",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        assert_eq!(fts_count(&db), 1);

        db.delete_document("a.md").unwrap();
        assert_eq!(fts_count(&db), 0);
    }

    #[test]
    fn test_upsert_document_purges_old_fts() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("a.md", Some("a"), None, None, None, &[], None, "h1", 0)
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            None,
            None,
            "old content",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        assert_eq!(fts_count(&db), 1);

        // 同一 path を異なる content_hash で再 upsert → 旧 chunk/FTS は消える
        db.upsert_document("a.md", Some("a"), None, None, None, &[], None, "h2", 0)
            .unwrap();
        assert_eq!(fts_count(&db), 0);
    }

    #[test]
    fn test_search_hybrid_fts_exact_match_ranks_higher() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("doc.md", Some("doc"), None, None, None, &[], None, "h", 0)
            .unwrap();
        // chunk A: 完全一致語 E0382 を含む。埋め込みはクエリから等距離
        let a_id = db
            .insert_chunk(
                doc_id,
                0,
                Some("Errors"),
                None,
                "E0382 is a move error",
                None,
                &dummy_embedding(0.5),
                1.0,
            )
            .unwrap();
        // chunk B: 完全一致語を含まない。埋め込みはクエリから等距離
        let b_id = db
            .insert_chunk(
                doc_id,
                1,
                Some("Other"),
                None,
                "unrelated content here",
                None,
                &dummy_embedding(0.5),
                1.0,
            )
            .unwrap();

        let hits = db
            .search_hybrid(
                "E0382",
                &dummy_embedding(0.5),
                5,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        assert_eq!(hits.len(), 2);
        // FTS でヒットするのは A だけ → A が上位
        assert!(
            hits[0].content.contains("E0382"),
            "got: {:?}",
            hits[0].content
        );
        let _ = (a_id, b_id);
    }

    #[test]
    fn test_search_hybrid_falls_back_when_fts_query_empty() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("a.md", Some("a"), None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            None,
            None,
            "content",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();

        // 2 文字クエリ → sanitize が None → vec-only
        let hits = db
            .search_hybrid(
                "ab",
                &dummy_embedding(0.1),
                5,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].score > 0.0, "RRF スコアは正の有限値");
    }

    #[test]
    fn test_search_hybrid_candidates_returns_chunk_ids() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("a.md", Some("a"), None, None, None, &[], None, "h", 0)
            .unwrap();
        let c1 = db
            .insert_chunk(
                doc_id,
                0,
                None,
                None,
                "E0382 moved value",
                None,
                &dummy_embedding(0.1),
                1.0,
            )
            .unwrap();
        let c2 = db
            .insert_chunk(
                doc_id,
                1,
                None,
                None,
                "unrelated note",
                None,
                &dummy_embedding(0.9),
                1.0,
            )
            .unwrap();

        let hits = db
            .search_hybrid_candidates(
                "E0382",
                &dummy_embedding(0.1),
                5,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        assert!(!hits.is_empty());
        // 返ってきた chunk_id は insert 時の id と一致
        let ids: Vec<i64> = hits.iter().map(|(id, _)| *id).collect();
        assert!(ids.contains(&c1) || ids.contains(&c2));
    }

    #[test]
    fn test_search_hybrid_candidates_unbounded_returns_full_pool() {
        // 5+ docs / 多 chunks の小さな KB を作り、`_unbounded` が
        // bounded (limit=2) より多くの候補を返すことを確認する。
        // MMR の候補プール用 API なので truncate されないのが要件。
        let db = db_with_384();

        let mut chunk_ids: Vec<i64> = Vec::new();
        for i in 0..5 {
            let path = format!("doc_{i}.md");
            let doc_id = db
                .upsert_document(
                    &path,
                    Some("d"),
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &format!("h_{i}"),
                    0,
                )
                .unwrap();
            // chunk 1: keyword を含む (FTS hit)
            let c_a = db
                .insert_chunk(
                    doc_id,
                    0,
                    None,
                    None,
                    &format!("alpha keyword text doc {i}"),
                    None,
                    &dummy_embedding(0.1 + (i as f32) * 0.01),
                    1.0,
                )
                .unwrap();
            chunk_ids.push(c_a);
            // 2 doc 目以降にもう 1 chunk 追加 → 合計 7+ chunks
            if i >= 2 {
                let c_b = db
                    .insert_chunk(
                        doc_id,
                        1,
                        None,
                        None,
                        &format!("secondary chunk content {i}"),
                        None,
                        &dummy_embedding(0.5 + (i as f32) * 0.01),
                        1.0,
                    )
                    .unwrap();
                chunk_ids.push(c_b);
            }
        }
        assert!(chunk_ids.len() >= 7, "fixture should have 7+ chunks");

        let query_emb = dummy_embedding(0.1);
        let query_text = "keyword";
        let filters = SearchFilters::default();

        let bounded = db
            .search_hybrid_candidates(query_text, &query_emb, 2, &filters, FusionParams::default())
            .unwrap();
        let unbounded = db
            .search_hybrid_candidates_unbounded(
                query_text,
                &query_emb,
                50,
                &filters,
                FusionParams::default(),
            )
            .unwrap();

        assert!(
            bounded.len() <= 2,
            "bounded must respect limit=2 (got {})",
            bounded.len()
        );
        assert!(
            unbounded.len() >= bounded.len(),
            "unbounded should return >= bounded: bounded={} unbounded={}",
            bounded.len(),
            unbounded.len()
        );
        // 候補プール全件: 上記 fixture では vec_chunks が 7+ 件あるので
        // unbounded は 2 件超を返すはず (limit 解除の差分が出ること)。
        assert!(
            unbounded.len() > bounded.len(),
            "unbounded should strictly exceed bounded with this fixture: \
             bounded={} unbounded={}",
            bounded.len(),
            unbounded.len()
        );
    }

    #[test]
    fn test_fts_bm25_heading_weighted_higher() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("a.md", Some("a"), None, None, None, &[], None, "h", 0)
            .unwrap();
        // chunk A: content に keyword。heading には無し
        let a_id = db
            .insert_chunk(
                doc_id,
                0,
                Some("Introduction"),
                None,
                "This paragraph contains the kibarashi_unique_keyword only in content text",
                None,
                &dummy_embedding(0.5),
                1.0,
            )
            .unwrap();
        // chunk B: heading に keyword。content にも軽く含む
        let b_id = db
            .insert_chunk(
                doc_id,
                1,
                Some("About kibarashi_unique_keyword"),
                None,
                "short body here.",
                None,
                &dummy_embedding(0.5),
                1.0,
            )
            .unwrap();

        // 直接 FTS 候補を取り、B が A より上位 (低 bm25) になることを確認
        let hits = db
            .search_fts_candidates(
                "kibarashi_unique_keyword",
                10,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        assert_eq!(hits.len(), 2);
        let (top_id, _) = hits[0];
        assert_eq!(
            top_id, b_id,
            "heading hit (B) should rank higher than content-only hit (A). ids={a_id},{b_id}"
        );
    }

    /// (kuriya 1327) 本文のコメントは当時の説明。category は今は候補を取る前に効くので、
    /// この 1 件を拾うのに over-fetch は要らない。over-fetch は
    /// [`min_quality_alone_reads_past_the_low_quality_chunks_in_front`] が見る。
    #[test]
    fn test_search_hybrid_overfetches_when_filter_is_selective() {
        // filter で多数の候補が落ちるケース: BGE-small-en-v1.5 の 384 dim で
        // 20 ドキュメント挿入するが、category 一致は 1 件のみ。
        // limit=5 のとき、filter がなければ 5 件返るが、選択的な filter で
        // 1 件 しか残らない。over-fetch で target 側を 10 倍広げているため、
        // その 1 件を取りこぼさない。
        let db = db_with_384();
        for i in 0..20 {
            let path = format!("noise/doc_{i}.md");
            let cat = if i == 0 { "target" } else { "noise" };
            let doc_id = db
                .upsert_document(&path, Some("x"), None, Some(cat), None, &[], None, "h", 0)
                .unwrap();
            db.insert_chunk(
                doc_id,
                0,
                None,
                None,
                "content",
                None,
                &dummy_embedding(0.5),
                1.0,
            )
            .unwrap();
        }

        let hits = db
            .search_hybrid(
                "noexistent_query",
                &dummy_embedding(0.5),
                5,
                &SearchFilters {
                    category: Some("target"),
                    ..Default::default()
                },
                FusionParams::default(),
            )
            .unwrap();
        assert_eq!(hits.len(), 1, "target カテゴリの 1 件を取りこぼさない");
    }

    #[test]
    fn test_search_hybrid_japanese_trigram() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("ja.md", Some("ja"), None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            Some("見出し"),
            None,
            "E0382 は value moved エラーです",
            None,
            &dummy_embedding(0.7),
            1.0,
        )
        .unwrap();
        db.insert_chunk(
            doc_id,
            1,
            None,
            None,
            "unrelated",
            None,
            &dummy_embedding(0.9),
            1.0,
        )
        .unwrap();

        // 日本語 3 文字 "エラー" が trigram でヒットする
        let hits = db
            .search_hybrid(
                "エラー",
                &dummy_embedding(0.7),
                5,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        assert!(!hits.is_empty());
        assert!(
            hits.iter().any(|h| h.content.contains("エラー")),
            "Japanese trigram should hit"
        );
    }

    /// (BU-04) 融合後の順位で FTS 側の寄与を見る。
    ///
    /// 既存の hybrid テストは、FTS が当たる chunk に**クエリ埋め込みと同じ
    /// ベクトル**を持たせていた。つまり FTS が完全に死んでいてもベクトル
    /// だけで 1 位になり、緑のまま通る。feature-48 が直した「日本語自然文で
    /// FTS 候補が 0 件」という欠陥が 15 リリース生き延びたのはこれが理由。
    ///
    /// ここでは配置を逆にする: **FTS が当たる側をベクトル的に遠く**し、
    /// 当たらない decoy をクエリ埋め込みと完全一致させる。ベクトルだけなら
    /// decoy が 1 位 (RRF で 1/61)。FTS が生きていれば target は
    /// 1/62 + 1/61 で decoy を上回る。**FTS の寄与が消えた瞬間に順位が入れ替わる。**
    #[test]
    fn fts_decides_the_top_rank_when_the_vector_leg_prefers_another_chunk() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("ja.md", Some("ja"), None, None, None, &[], None, "h", 0)
            .unwrap();
        // FTS で当たる側。ベクトルはクエリから遠い。
        db.insert_chunk(
            doc_id,
            0,
            None,
            None,
            "再ランキングの評価について測定した記録",
            None,
            &dummy_embedding(0.9),
            1.0,
        )
        .unwrap();
        // FTS では当たらない側。ベクトルはクエリと完全一致 = 単独なら 1 位。
        // クエリが生む phrase (再ランキング / ランキング / の評価 / について)
        // と trigram を共有しない語を選んでいる。
        db.insert_chunk(
            doc_id,
            1,
            None,
            None,
            "犬と猫が公園を走った",
            None,
            &dummy_embedding(0.5),
            1.0,
        )
        .unwrap();

        let hits = db
            .search_hybrid(
                "再ランキングの評価について",
                &dummy_embedding(0.5),
                5,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();

        assert_eq!(hits.len(), 2, "both chunks should survive fusion");
        assert!(
            hits[0].content.contains("再ランキング"),
            "the FTS-matching chunk must outrank the vector-nearest decoy, \
             otherwise the full-text half is contributing nothing: got {:?}",
            hits.iter().map(|h| h.content.as_str()).collect::<Vec<_>>()
        );
    }

    /// 32 個の一般的な断片からなるクエリを組み立てる (BU-03 の想定攻撃形)。
    /// 空白区切りなので 1 語 = 1 群 = 1 phrase になり、`MAX_PHRASES` (32) 上限
    /// ちょうどの OR 式ができる。
    fn pathological_or_query() -> String {
        pathological_fragments().join(" ")
    }

    fn pathological_fragments() -> [&'static str; 32] {
        [
            "について",
            "における",
            "によって",
            "したがって",
            "ただし",
            "および",
            "または",
            "ならびに",
            "もしくは",
            "さらに",
            "しかし",
            "つまり",
            "すなわち",
            "たとえば",
            "ところで",
            "ちなみに",
            "おそらく",
            "たしかに",
            "とりわけ",
            "まったく",
            "ほとんど",
            "すべて",
            "いくつか",
            "それぞれ",
            "これら",
            "それら",
            "ただちに",
            "あるいは",
            "ゆえに",
            "むしろ",
            "とはいえ",
            "しかも",
        ]
    }

    /// (BU-03) OR 展開は候補集合の **和** であって積ではなく、phrase 数に
    /// 関わらず FTS への問い合わせは **1 文**である。
    ///
    /// 監査は「32 個の OR で照合母集団が爆発する」ことを懸念していた。実測
    /// (下の `#[ignore]` ガードのコメント参照) では母集団の上限は corpus 全体で、
    /// これは **feature-48 以前から 1 個の一般的な部分文字列で到達できた**。
    /// ここではその構造 — 和集合であること、1 クエリ 1 文であること — を固定する。
    /// これが崩れる (phrase ごとに 1 文発行する等) と初めて次数が変わる。
    #[test]
    fn fts_or_expansion_is_one_statement_over_the_union_of_its_phrases() {
        let mut db = db_with_384();
        let doc_id = db
            .upsert_document("u.md", Some("u"), None, None, None, &[], None, "h", 0)
            .unwrap();
        // 前半 10 行だけが「について」、後半 10 行だけが「における」を持つ =
        // 2 つの phrase の集合は交わらない。OR が和なら 20、積なら 0 になる。
        for i in 0..20 {
            let body = if i < 10 {
                format!("この文書について記した第 {i} 節")
            } else {
                format!("この文書における記述の第 {i} 節")
            };
            db.insert_chunk(
                doc_id,
                i,
                None,
                None,
                &body,
                None,
                &dummy_embedding(0.5),
                1.0,
            )
            .unwrap();
        }

        assert_eq!(db.count_fts_matches("について").unwrap(), 10);
        assert_eq!(db.count_fts_matches("における").unwrap(), 10);
        assert_eq!(
            db.count_fts_matches("について における").unwrap(),
            20,
            "OR must be a union of the per-phrase candidate sets, not an \
             intersection: the two halves share no row"
        );

        // 実際に発行された SQL を数える。`FTS_CANDIDATE_CALLS` は
        // `search_fts_candidates` の**入口**で 1 増えるだけなので、中で phrase ごとに
        // 1 文発行するようになっても 1 のままになる = この不変条件は測れない
        // (codex review P2、PR #136)。rusqlite の `trace` を dev-dependency 側だけで
        // 有効にして、MATCH を含む文の数を直接数える。
        TRACED_SQL.with(|v| v.borrow_mut().clear());
        db.conn
            .trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
                Some(record_traced_sql),
            )
            .unwrap();
        let _ = db
            .search_fts_candidates(
                &pathological_or_query(),
                10,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        db.conn
            .trace_v2(
                rusqlite::trace::TraceEventCodes::empty(),
                None::<fn(rusqlite::trace::TraceEvent<'_>)>,
            )
            .unwrap();
        // SQLite は FTS5 の内部副問い合わせも trace に出すが、それらは `--` 前置
        // (subprogram 表記) で MATCH を含まないので、MATCH を含む文を数えれば
        // 呼び出し側が発行した本数と一致する。診断出力も同じ絞り込みを使う
        // (絞らないと内部副問い合わせが数百行出て読めない)。
        let match_statements: Vec<String> = TRACED_SQL.with(|v| {
            v.borrow()
                .iter()
                .filter(|sql| sql.contains("MATCH"))
                .cloned()
                .collect()
        });
        assert_eq!(
            match_statements.len(),
            1,
            "32 phrases must be one MATCH statement, not one per phrase; traced: {match_statements:#?}"
        );
    }

    /// Expand chunk 0 of a document made of `bodies` the way the parent retriever does, and
    /// count the statements that read whole rows of `chunks` on the way. The document is written
    /// before the trace goes on, so only the expansion is counted.
    fn expand_first_chunk(bodies: &[&str], max_expanded_tokens: u32) -> (SearchHit, usize) {
        let mut db = db_with_384();
        let doc_id = db
            .upsert_document("doc.txt", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        let ids: Vec<i64> = (0i32..)
            .zip(bodies)
            .map(|(i, body)| {
                let embedding = dummy_embedding(0.5);
                db.insert_chunk(doc_id, i, None, None, body, None, &embedding, 1.0)
                    .unwrap()
            })
            .collect();
        let hit = SearchHit {
            start_line: None,
            end_line: None,
            symbol_kind: None,
            score: 1.0,
            path: "doc.txt".into(),
            title: None,
            heading: None,
            topic: None,
            date: None,
            tags: vec![],
            content: bodies[0].into(),
            match_spans: None,
            expanded_from: None,
        };
        let params = crate::parent::ParentRetrieverParams {
            whole_doc_threshold_tokens: 100,
            max_expanded_tokens,
        };

        TRACED_SQL.with(|v| v.borrow_mut().clear());
        db.conn
            .trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
                Some(record_traced_sql),
            )
            .unwrap();
        let expanded = crate::parent::expand_parent(hit, ids[0], &db, params).unwrap();
        db.conn
            .trace_v2(
                rusqlite::trace::TraceEventCodes::empty(),
                None::<fn(rusqlite::trace::TraceEvent<'_>)>,
            )
            .unwrap();
        let rows_read = TRACED_SQL.with(|v| {
            v.borrow()
                .iter()
                .filter(|sql| sql.contains("SELECT chunk_index, content, token_count"))
                .count()
        });
        (expanded, rows_read)
    }

    /// A short piece of a large document falls back to its neighbours without the rows of the
    /// whole document being read first: the one read left is the neighbours' own.
    #[test]
    fn a_document_over_the_expansion_cap_is_not_read_whole() {
        // 10 bytes = 2 tokens, then 1,000 tokens each: 5,002 for the document, 1,002 for the hit
        // and its one neighbour.
        let large = "x".repeat(4_000);
        let bodies = ["short lead", &large, &large, &large, &large, &large];
        let (expanded, rows_read) = expand_first_chunk(&bodies, 2_000);
        assert_eq!(rows_read, 1, "the neighbours are the only rows to read");
        assert!(
            matches!(
                expanded.expanded_from,
                Some(ExpandedRange::Adjacent {
                    from_index: 0,
                    to_index: 1
                })
            ),
            "got {:?}",
            expanded.expanded_from
        );
        assert_eq!(expanded.content, format!("short lead\n\n{large}"));
    }

    /// The other side of the cap, at the cap itself: sizing the document first must not turn
    /// away one that fits exactly.
    #[test]
    fn a_small_document_is_still_expanded_whole() {
        // 10 bytes = 2 tokens and 11 bytes = 2 tokens.
        let (expanded, rows_read) = expand_first_chunk(&["short lead", "short tail."], 4);
        assert_eq!(rows_read, 1, "the document is read once");
        assert!(
            matches!(
                expanded.expanded_from,
                Some(ExpandedRange::WholeDocument { total_chunks: 2 })
            ),
            "got {:?}",
            expanded.expanded_from
        );
        assert_eq!(expanded.content, "short lead\n\nshort tail.");
    }

    /// A document can pass the sizing and still be turned away once its rows are read: as many
    /// rows as the fetch may take can be the start of a longer document. The hit then comes with
    /// its neighbours, as over the token cap.
    ///
    /// 3 bytes count for 0 tokens, so the size never decides here. With a token cap of 0 the
    /// fetch takes 0 * 2 + 64 rows.
    #[test]
    fn a_document_of_as_many_rows_as_the_fetch_takes_falls_back_to_its_neighbours() {
        let (expanded, rows_read) = expand_first_chunk(&["abc"; 64], 0);
        assert_eq!(rows_read, 2, "the document, then the neighbours");
        assert!(
            matches!(
                expanded.expanded_from,
                Some(ExpandedRange::Adjacent {
                    from_index: 0,
                    to_index: 1
                })
            ),
            "got {:?}",
            expanded.expanded_from
        );
        assert_eq!(expanded.content, "abc\n\nabc");

        let (expanded, rows_read) = expand_first_chunk(&["abc"; 63], 0);
        assert_eq!(rows_read, 1, "one row fewer is the whole document");
        assert!(
            matches!(
                expanded.expanded_from,
                Some(ExpandedRange::WholeDocument { total_chunks: 63 })
            ),
            "got {:?}",
            expanded.expanded_from
        );
    }

    /// Prints how long it takes to size a document of 50 MiB and to read all of it, each on a
    /// connection of its own so that neither finds the pages the other left. Only the sizes are
    /// asserted.
    ///
    /// `cargo test -p grooveseek --lib sizing_a_50_mib_document -- --ignored --nocapture`
    #[test]
    #[ignore = "writes a 50 MiB document; no model, prints two times"]
    fn sizing_a_50_mib_document_is_timed_against_reading_it() {
        // What the splitter makes of 50 MiB of text: 137 pieces of 384,000 bytes.
        const ROWS: i32 = 137;
        const ROW_BYTES: usize = 384_000;
        let dir = TempDir::new("sizing");
        let db_path = dir.path().join(".groove.db");
        let db_path = db_path.to_str().unwrap();
        let doc_id = {
            let db = Database::open(db_path).unwrap();
            db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();
            let doc_id = db
                .upsert_document("big.txt", None, None, None, None, &[], None, "h", 0)
                .unwrap();
            let body = "x".repeat(ROW_BYTES);
            let tx = db.begin_transaction().unwrap();
            for i in 0..ROWS {
                let embedding = dummy_embedding(0.5);
                db.insert_chunk(doc_id, i, None, None, &body, None, &embedding, 1.0)
                    .unwrap();
            }
            tx.commit().unwrap();
            doc_id
        };

        let db = Database::open(db_path).unwrap();
        let t = std::time::Instant::now();
        let sized = db.estimated_tokens_of_document(doc_id, 4_064).unwrap();
        let sizing = t.elapsed();
        drop(db);

        let db = Database::open(db_path).unwrap();
        let t = std::time::Instant::now();
        let rows = db
            .fetch_chunks_by_index_range(doc_id, 0, i64::MAX, 4_064)
            .unwrap();
        let reading = t.elapsed();

        println!("sizing {sizing:?}, reading {reading:?}");
        assert_eq!(rows.len(), ROWS as usize);
        let read: u64 = rows.iter().map(|r| r.content.len() as u64 / 4).sum();
        assert_eq!(sized, read);
    }

    /// (BU-03 measurement + guard) 病的クエリの実コストを測り、上限で縛る。
    /// `cargo test --release --lib bu03 -- --ignored --nocapture`
    ///
    /// **2026-08-13 の実測** (release、この機械、`BU03_N` で corpus を振った。
    /// 全 32 断片が全行に載っている = すべての arm が満杯の posting list を持つ
    /// 真の最悪形):
    ///
    /// | corpus | 1 phrase / 全行マッチ | 32 phrase / 全行マッチ | 倍率 |
    /// |---|---|---|---|
    /// | 5,000 | 4.25 ms | 46.9 ms | 11.0x |
    /// | 20,000 | 16.0 ms | 171 ms | 10.7x |
    /// | 40,000 | 32.8 ms | 329 ms | 10.1x |
    ///
    /// arm 数に対する伸び (20,000 行、arm 1/2/4/8/16/32):
    /// 17.6 / 22.9 / 34.4 / 44.0 / 81.5 / 172 ms = **arm 数にほぼ線形**。
    ///
    /// 読み取れること:
    ///
    /// 1. コストは照合行数にも arm 数にも **線形**で、超線形ではない
    /// 2. 倍率 ~10x は corpus が増えても増えない (10.1-11.0x)
    /// 3. 母集団の上限 (= 全行) は **1 phrase でも到達できる**。feature-48 は
    ///    新しい上限を作ったのではなく、普通のクエリでそこに届きやすくした。
    ///    ただし**コストの上限は約 10 倍に上がった**
    /// 4. **`LIMIT` を下げてもコストは変わらない** (40,000 行で limit=1 が
    ///    339ms、limit=100 が 329ms)。`ORDER BY bm25(...)` が全マッチ行を
    ///    評価してから `LIMIT` を適用するため。監査が挙げた「`fetch_limit` の
    ///    10,000 を下げる」は**この支配項に効かない** — 効くのは返却行の
    ///    実体化だけ (limit=10,000 で +42ms)
    /// 5. 効く lever は **`MAX_PHRASES`** (arm 数に線形なので、半分にすれば
    ///    最悪コストもほぼ半分)。**が、下げない判断をした** (BU-31): dogfood の
    ///    golden 37 件で phrase 数の最大は 9 で、上限 32 は実クエリに当たって
    ///    いない。下げると最悪コストは半減するが、静かな切り詰めが始まる
    ///    クエリ長も半減する。上限に当たったときの**静かな recall 低下**の方を
    ///    嫌って、値ではなく可視性 (warn) を直した
    ///
    /// 最初の測定は corpus に 32 断片のうち 2 つしか入れておらず、残り 30 arm が
    /// 空の posting list で即棄却されていたため **~2x と 5 倍過小に出ていた**
    /// (codex review P2、PR #136)。「最悪形を測っているつもりで、実は安い形を
    /// 測っていた」典型なので、arm を増やす測定では**全 arm が実際に効いているか**
    /// を先に確認すること。
    ///
    /// ガードは絶対時間ではなく **倍率**で書く。絶対値は機械と SQLite 版で動くが、
    /// 「OR 展開が単一 phrase の何倍か」は次数が変わらない限り安定する。
    #[test]
    #[ignore = "timing-based; run on the nightly leg or by hand"]
    fn bu03_or_expansion_stays_within_a_small_multiple_of_a_single_phrase() {
        use std::time::Instant;
        let n: i32 = std::env::var("BU03_N")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(5000);
        println!("corpus = {n} chunks");
        let db = db_with_384();
        let doc_id = db
            .upsert_document("m.md", Some("m"), None, None, None, &[], None, "h", 0)
            .unwrap();
        // codex review P2 (PR #136): 本文が 32 断片のうち 2 つしか含まないと、
        // 残り 30 arm は posting list が空で即棄却され、測っているのは
        // 「32 arm のうち 2 本だけが広い式」になる。**全 32 断片を全行に**入れて、
        // すべての arm が全行分の posting list を持つ真の最悪形にする。
        let body_prefix = pathological_fragments().join("");
        for i in 0..n {
            db.insert_chunk(
                doc_id,
                i,
                None,
                None,
                &format!("{body_prefix} 評価を記録した第 {i} 節の本文"),
                None,
                &dummy_embedding(0.5),
                1.0,
            )
            .unwrap();
        }

        let pathological = pathological_or_query();
        let mut timing = std::collections::HashMap::new();

        // 対照 3 本:
        //  - selective  : ほぼ当たらない (= 通常のクエリの下限コスト)
        //  - one_common : **1 個**の共通 phrase で全行マッチ (= 母集団は同じ、式は最小)
        //  - pathological: 32 phrase で全行マッチ
        // one_common と pathological の差が「phrase 数そのもののコスト」、
        // selective と one_common の差が「母集団のコスト」。
        for (label, q) in [
            ("selective", "ゐゑをんヴヷ"),
            ("one_common", "について"),
            ("pathological", pathological.as_str()),
        ] {
            let phrases = crate::db::query_phrases(q).len();
            let matches = db.count_fts_matches(q).unwrap();
            let mut best = std::time::Duration::MAX;
            for _ in 0..5 {
                let t = Instant::now();
                let _ = db
                    .search_fts_candidates(
                        q,
                        10,
                        &SearchFilters::default(),
                        FusionParams::default(),
                    )
                    .unwrap();
                best = best.min(t.elapsed());
            }
            println!("{label:>13}: phrases={phrases:2} matches={matches:5} best_of_5={best:?}");
            timing.insert(label, best);
        }

        // LIMIT を変えてもコストが変わらない = ORDER BY bm25 が全マッチ行を
        // 評価している、という主張の直接確認。
        for limit in [1u32, 10, 100, 10_000] {
            let t = Instant::now();
            let hits = db
                .search_fts_candidates(
                    &pathological,
                    limit,
                    &SearchFilters::default(),
                    FusionParams::default(),
                )
                .unwrap();
            println!(
                "  limit={limit:6} returned={:5} elapsed={:?}",
                hits.len(),
                t.elapsed()
            );
        }

        // arm 数に対する伸び。`MAX_PHRASES` を下げることが有効な対策なのかは
        // ここでしか分からない (線形なら効く、頭打ちなら効かない)。
        for arms in [1usize, 2, 4, 8, 16, 32] {
            let q = pathological_fragments()[..arms].join(" ");
            let mut best = std::time::Duration::MAX;
            for _ in 0..3 {
                let t = Instant::now();
                let _ = db
                    .search_fts_candidates(
                        &q,
                        10,
                        &SearchFilters::default(),
                        FusionParams::default(),
                    )
                    .unwrap();
                best = best.min(t.elapsed());
            }
            println!("  arms={arms:3} best_of_3={best:?}");
        }

        // --- ガード ---
        // 同じ母集団に対する 32 phrase / 1 phrase の倍率。実測 10.1-11.0 倍
        // (arm 数に線形) なので 20 倍を上限にする。arm 数に線形である限り
        // 倍率は corpus に依らず一定なので、ここを超えるのは次数が変わった時
        // (例: arm 数に二次) で、機械差では届かない幅を取ってある。
        let one = timing["one_common"].as_secs_f64();
        let many = timing["pathological"].as_secs_f64();
        let ratio = many / one;
        println!("ratio pathological/one_common = {ratio:.2}x (bound: 20x)");
        assert!(
            ratio < 20.0,
            "the 32-phrase OR now costs {ratio:.2}x a single-phrase query over the \
             same {n}-row population; measured 10.1-11.0x when this guard was \
             written, growing linearly with arm count. A jump here means arm count \
             started costing more than linearly."
        );
    }

    /// (F-4) 除外が足す仕事の値段を、それが濾す検索そのものと比べて測る。
    ///
    /// [`Database::excluded_chunk_ids`] は bm25 も `ORDER BY` も `LIMIT` も持たない
    /// rowid 走査 1 回で、vector 半身から落とす id 集合を作る。BU-03 が測ったのは
    /// 「32 arm の OR が単一 phrase の何倍か」= 式の幅の値段で、こちらは「順位を
    /// 付けない走査が、同じ母集団に順位を付ける検索の何倍か」= 除外が 1 検索に
    /// 足す値段。
    ///
    /// 負の式は**ほぼ全行にマッチする**もの (`-について`) を選ぶ。除外語が稀なら
    /// doclist が短くて安いのは自明なので、測る値打ちがあるのは最悪形の方。
    ///
    /// ガードは絶対時間ではなく**倍率**で書く (BU-03 と同じ理由)。絶対値は機械と
    /// SQLite 版で動くが、「順位なしの走査が順位ありの検索の何倍か」は次数が変わらない
    /// 限り安定する。
    ///
    /// 測定値 (5,000 chunk / 全行マッチの負の式 / release、`cargo test -p grooveseek
    /// --release --lib the_exclusion_id_scan_stays_cheaper_than_the_ranked_fts_query --
    /// --ignored --nocapture`): id 走査 934.5µs、同じ母集団に順位を付ける FTS が
    /// 3.5855ms、除外込みの hybrid 1 回が 7.009ms — 比は **0.26x**。上限 2x は測定値の
    /// 7 倍以上の余裕があり、機械差では届かない。
    #[test]
    #[ignore = "timing-based; run on the nightly leg or by hand"]
    fn the_exclusion_id_scan_stays_cheaper_than_the_ranked_fts_query() {
        use std::time::Instant;
        let n: i32 = std::env::var("F4_N")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(5000);
        println!("corpus = {n} chunks");
        let db = db_with_384();
        let doc_id = db
            .upsert_document("m.md", Some("m"), None, None, None, &[], None, "h", 0)
            .unwrap();
        for i in 0..n {
            db.insert_chunk(
                doc_id,
                i,
                None,
                None,
                &format!("について 評価を記録した第 {i} 節の本文"),
                None,
                &dummy_embedding(0.5),
                1.0,
            )
            .unwrap();
        }

        let negative = crate::db::parse_query("-について")
            .negative_match()
            .expect("the fixture query must produce a negative expression");
        println!("negative expression = {negative}");

        let mut best_scan = std::time::Duration::MAX;
        for _ in 0..5 {
            let t = Instant::now();
            let ids = db.excluded_chunk_ids(Some(&negative)).unwrap();
            best_scan = best_scan.min(t.elapsed());
            assert_eq!(
                ids.len(),
                n as usize,
                "the fixture's negative expression must match every row"
            );
        }

        let mut best_ranked = std::time::Duration::MAX;
        for _ in 0..5 {
            let t = Instant::now();
            let hits = db
                .search_fts_candidates(
                    "について",
                    10,
                    &SearchFilters::default(),
                    FusionParams::default(),
                )
                .unwrap();
            best_ranked = best_ranked.min(t.elapsed());
            assert_eq!(hits.len(), 10);
        }

        // 参考: 除外込みの検索 1 回ぶん (走査 + `(正) NOT (負)` の評価)。
        let mut best_excluding = std::time::Duration::MAX;
        for _ in 0..5 {
            let t = Instant::now();
            let _ = db
                .search_hybrid(
                    "について -評価",
                    &dummy_embedding(0.5),
                    10,
                    &SearchFilters::default(),
                    FusionParams::default(),
                )
                .unwrap();
            best_excluding = best_excluding.min(t.elapsed());
        }

        println!("     id scan: best_of_5={best_scan:?}");
        println!("  ranked fts: best_of_5={best_ranked:?}");
        println!("hybrid+excl: best_of_5={best_excluding:?}");

        let ratio = best_scan.as_secs_f64() / best_ranked.as_secs_f64();
        println!("ratio id_scan/ranked_fts = {ratio:.2}x (bound: 2x)");
        assert!(
            ratio < 2.0,
            "the exclusion id scan now costs {ratio:.2}x the ranked query it filters, over the \
             same {n}-row population; measured 0.26x when this guard was written. It does \
             strictly less work (no bm25, no ORDER BY), so a ratio above 1 means the set build \
             itself started dominating."
        );
    }

    #[test]
    fn test_backfill_fts_hydrates_preexisting_db() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("a.md", Some("a"), None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            Some("H1"),
            None,
            "hello world",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        db.insert_chunk(
            doc_id,
            1,
            Some("H2"),
            None,
            "second chunk",
            None,
            &dummy_embedding(0.2),
            1.0,
        )
        .unwrap();
        assert_eq!(fts_count(&db), 2);

        // legacy DB を模擬: FTS だけ空にする
        db.conn.execute("DELETE FROM fts_chunks", []).unwrap();
        assert_eq!(fts_count(&db), 0);

        let n = db.backfill_fts().unwrap();
        assert_eq!(n, 2);
        assert_eq!(fts_count(&db), 2);

        // 冪等: 2 回目は 0 件
        let n2 = db.backfill_fts().unwrap();
        assert_eq!(n2, 0);
    }

    #[test]
    fn test_fts_context_column_is_searchable_via_insert_chunk() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("n/a.md", Some("T"), None, None, None, &[], None, "h", 0)
            .unwrap();
        let emb = dummy_embedding(0.1);
        // content には無いが context にだけある語彙 "パイプライン設計"
        db.insert_chunk(
            doc_id,
            0,
            Some("RRF"),
            Some(3),
            "本文テキスト",
            Some("設計ノート > パイプライン設計 > RRF"),
            &emb,
            1.0,
        )
        .unwrap();
        let hit: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM fts_chunks WHERE fts_chunks MATCH 'パイプライン設計'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        assert!(hit >= 1, "context-only vocabulary must be FTS-searchable");
    }

    #[test]
    fn test_backfill_fts_repopulates_context_column() {
        // FTS から 1 行消して backfill が context 込みで再 index することを確認
        let db = db_with_384();
        let doc_id = db
            .upsert_document("n/b.md", Some("T"), None, None, None, &[], None, "h", 0)
            .unwrap();
        let emb = dummy_embedding(0.1);
        db.insert_chunk(
            doc_id,
            0,
            Some("H"),
            Some(2),
            "body",
            Some("T > H"),
            &emb,
            1.0,
        )
        .unwrap();
        db.conn.execute("DELETE FROM fts_chunks", []).unwrap();
        let n = db.backfill_fts().unwrap();
        assert_eq!(n, 1);
        let hit: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM fts_chunks WHERE fts_chunks MATCH 'context : \"T > H\"'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        assert!(hit >= 1);
    }

    #[test]
    fn test_reset_for_model_switches_dim_and_wipes_data() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("a.md", Some("a"), None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            None,
            None,
            "hi",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        assert_eq!(db.chunk_count().unwrap(), 1);
        assert_eq!(db.document_count().unwrap(), 1);

        db.reset_for_model("bge-m3", 1024).unwrap();

        assert_eq!(db.chunk_count().unwrap(), 0);
        assert_eq!(db.document_count().unwrap(), 0);
        assert_eq!(db.current_vec_dim().unwrap(), Some(1024));
        assert_eq!(
            db.read_embedding_meta().unwrap(),
            Some(("bge-m3".to_string(), 1024))
        );

        // 1024-dim insert が通る
        let doc_id2 = db
            .upsert_document("b.md", Some("b"), None, None, None, &[], None, "h", 0)
            .unwrap();
        let emb: Vec<f32> = vec![0.2; 1024];
        db.insert_chunk(doc_id2, 0, None, None, "hi2", None, &emb, 1.0)
            .unwrap();
        assert_eq!(db.chunk_count().unwrap(), 1);

        // 自分で張った transaction は commit まで済んでいること (= 開いたまま
        // 残していない)。commit 忘れは Drop で黙って ROLLBACK される。
        assert!(db.conn.is_autocommit());
    }

    /// AU-11 の regression: 途中で落ちた `reset_for_model` が index を壊さないこと。
    ///
    /// `dim` が vec0 の上限 8192 を超えると `CREATE VIRTUAL TABLE` が
    /// "Dimension on vector column too large" で失敗する。transaction が
    /// 無いと、その手前の DELETE 3 文と `DROP TABLE vec_chunks` は既に
    /// 適用済みなので、documents も chunks も vec_chunks も消えた DB が残る。
    #[test]
    fn a_failed_reset_for_model_leaves_the_index_exactly_as_it_was() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("a.md", Some("a"), None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            None,
            None,
            "hi",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        let vec_rows_before: i64 = db
            .conn
            .query_row("SELECT count(*) FROM vec_chunks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(vec_rows_before, 1);

        let err = db
            .reset_for_model("impossible", 100_000)
            .expect_err("vec0 rejects dimensions above 8192");
        assert!(
            err.to_string().contains("too large"),
            "unexpected failure mode: {err}"
        );

        assert_eq!(db.document_count().unwrap(), 1);
        assert_eq!(db.chunk_count().unwrap(), 1);
        assert_eq!(db.current_vec_dim().unwrap(), Some(384));
        assert_eq!(
            db.conn
                .query_row::<i64, _, _>("SELECT count(*) FROM vec_chunks", [], |r| r.get(0))
                .unwrap(),
            1
        );
        assert_eq!(
            db.read_embedding_meta().unwrap(),
            Some(("bge-small-en-v1.5".to_string(), 384))
        );

        // 残骸ではなく使える index であること。
        let doc_id2 = db
            .upsert_document("b.md", Some("b"), None, None, None, &[], None, "h2", 0)
            .unwrap();
        db.insert_chunk(
            doc_id2,
            0,
            None,
            None,
            "hi2",
            None,
            &dummy_embedding(0.2),
            1.0,
        )
        .unwrap();
        assert_eq!(db.chunk_count().unwrap(), 2);
    }

    /// 呼び出し側が transaction を張っていれば、`reset_for_model` は自分では
    /// 張らずに親へ参加する (SQLite に真のネスト transaction が無いため)。
    /// 親を rollback すると reset ごと巻き戻ることで確かめる。
    #[test]
    fn reset_for_model_joins_the_callers_transaction() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("a.md", Some("a"), None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            None,
            None,
            "hi",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();

        {
            let tx = db.conn.unchecked_transaction().unwrap();
            db.reset_for_model("bge-m3", 1024).unwrap();
            // reset は成功しているので、この時点では新しい姿になっている。
            assert_eq!(db.document_count().unwrap(), 0);
            assert_eq!(db.current_vec_dim().unwrap(), Some(1024));
            drop(tx); // commit しない = ROLLBACK
        }

        assert_eq!(db.document_count().unwrap(), 1);
        assert_eq!(db.chunk_count().unwrap(), 1);
        assert_eq!(db.current_vec_dim().unwrap(), Some(384));
        assert_eq!(
            db.read_embedding_meta().unwrap(),
            Some(("bge-small-en-v1.5".to_string(), 384))
        );
    }

    #[test]
    fn test_verify_embedding_meta_fresh_db() {
        let db = Database::open_in_memory().unwrap();
        assert!(db.read_embedding_meta().unwrap().is_none());

        db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();

        let meta = db.read_embedding_meta().unwrap();
        assert_eq!(meta, Some(("bge-small-en-v1.5".to_string(), 384)));
    }

    #[test]
    fn test_verify_embedding_meta_migrates_preexisting_db() {
        // Simulate a legacy DB: chunks exist but meta is empty.
        // In legacy code `init()` always created vec_chunks with the
        // 384-dim literal. Reproduce that here by creating it manually.
        let db = Database::open_in_memory().unwrap();
        db.ensure_vec_chunks_table(384).unwrap();
        let doc_id = db
            .upsert_document(
                "deep-dive/mcp/overview.md",
                Some("MCP Overview"),
                Some("mcp"),
                Some("deep-dive"),
                None,
                &[],
                Some("2026-04-16"),
                "h",
                0,
            )
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            None,
            None,
            "hi",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        assert!(db.read_embedding_meta().unwrap().is_none());

        db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();

        assert_eq!(
            db.read_embedding_meta().unwrap(),
            Some(("bge-small-en-v1.5".to_string(), 384))
        );
    }

    #[test]
    fn test_verify_embedding_meta_idempotent_on_match() {
        let db = Database::open_in_memory().unwrap();
        db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();
        // Second call with same args must succeed.
        db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();
    }

    #[test]
    fn test_verify_embedding_meta_detects_mismatch() {
        let db = Database::open_in_memory().unwrap();
        db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();

        let err = db
            .verify_embedding_meta("bge-m3", 1024)
            .expect_err("mismatch must be rejected");
        let msg = err.to_string();
        assert!(msg.contains("bge-small-en-v1.5"), "msg: {msg}");
        assert!(msg.contains("bge-m3"), "msg: {msg}");
        assert!(msg.contains("--force"), "msg: {msg}");
        assert!(msg.contains("--model bge-m3"), "msg: {msg}");
    }

    #[test]
    fn test_verify_embedding_meta_external_provider_uses_config_hint() {
        let db = Database::open_in_memory().unwrap();
        db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();

        let err = db
            .verify_embedding_meta("openai-compatible:document|query:123456789abc", 768)
            .expect_err("mismatch must be rejected");
        let msg = err.to_string();
        assert!(msg.contains("--config <cfg>"), "msg: {msg}");
        assert!(!msg.contains("--model openai-compatible"), "msg: {msg}");
    }

    #[test]
    fn test_read_embedding_meta_returns_none_when_half_written() {
        let db = Database::open_in_memory().unwrap();
        db.conn
            .execute(
                "INSERT INTO index_meta (key, value) VALUES ('embedding_model', 'x')",
                [],
            )
            .unwrap();
        // dim missing → None (not an error, treated as unrecorded).
        assert!(db.read_embedding_meta().unwrap().is_none());
    }

    #[test]
    fn test_context_mode_round_trip() {
        let db = Database::open_in_memory().unwrap();
        assert!(db.read_context_mode().unwrap().is_none()); // key 不在
        db.write_context_mode(ContextMode::Static).unwrap();
        assert_eq!(db.read_context_mode().unwrap(), Some(ContextMode::Static));
        db.write_context_mode(ContextMode::Off).unwrap();
        assert_eq!(db.read_context_mode().unwrap(), Some(ContextMode::Off));
    }

    #[test]
    fn the_code_chunk_budget_round_trips_and_a_malformed_value_reads_as_unrecorded() {
        let db = Database::open_in_memory().unwrap();
        assert!(db.read_code_max_chunk_chars().unwrap().is_none());
        db.write_code_max_chunk_chars(3500).unwrap();
        assert_eq!(db.read_code_max_chunk_chars().unwrap(), Some(3500));
        db.write_code_max_chunk_chars(1200).unwrap();
        assert_eq!(db.read_code_max_chunk_chars().unwrap(), Some(1200));
        db.conn
            .execute(
                "INSERT OR REPLACE INTO index_meta (key, value) VALUES ('code_max_chunk_chars', 'wide')",
                [],
            )
            .unwrap();
        // Unreadable is treated as unrecorded rather than as an error: a value nobody can
        // parse says nothing about where the chunks were cut, and refusing to index over it
        // would strand the knowledge base.
        assert!(db.read_code_max_chunk_chars().unwrap().is_none());
    }

    #[test]
    fn a_changed_code_chunk_budget_keeps_warning_until_a_forced_reindex() {
        let db = Database::open_in_memory().unwrap();
        // First index: nothing recorded yet, so the setting is simply adopted.
        crate::indexer::resolve_code_chunk_budget(&db, 3500, false).unwrap();
        assert_eq!(db.read_code_max_chunk_chars().unwrap(), Some(3500));

        // The user lowers it. The chunks already in the index were cut at the old value and a
        // plain re-index will not touch unchanged files, so the recorded value must NOT move:
        // updating it would silence the warning while leaving the index just as mixed.
        crate::indexer::resolve_code_chunk_budget(&db, 1200, false).unwrap();
        assert_eq!(
            db.read_code_max_chunk_chars().unwrap(),
            Some(3500),
            "a mismatch must not be recorded away"
        );
        crate::indexer::resolve_code_chunk_budget(&db, 1200, false).unwrap();
        assert_eq!(db.read_code_max_chunk_chars().unwrap(), Some(3500));

        // A forced re-index re-chunks everything, so at that point the index does match.
        crate::indexer::resolve_code_chunk_budget(&db, 1200, true).unwrap();
        assert_eq!(db.read_code_max_chunk_chars().unwrap(), Some(1200));
    }

    /// The cheap answer and the listed one agree about who is a source file.
    ///
    /// They are two statements built from one predicate, because the indexer needs the
    /// question answered per file without a list being built (codex P1, round 6) while
    /// `groove doctor` needs the list. Two statements can drift; this says they have not.
    #[test]
    fn the_existence_check_and_the_listing_agree_about_source_files() {
        let db = Database::open_in_memory().unwrap();
        db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();
        assert!(!db.has_documents_with_line_numbers().unwrap());
        assert!(db.tags_of_documents_with_line_numbers().unwrap().is_empty());

        // A prose document: chunks, but no line numbers.
        let prose = db
            .upsert_document("a.md", None, None, None, None, &[], None, "h", 1)
            .unwrap();
        db.insert_chunk(prose, 0, None, None, "body", None, &vec![0.1; 384], 1.0)
            .unwrap();
        assert!(
            !db.has_documents_with_line_numbers().unwrap(),
            "prose is not a source file"
        );
        assert!(db.tags_of_documents_with_line_numbers().unwrap().is_empty());

        // A source document: two chunks, so the listing would repeat it if it joined naively.
        let code = db
            .upsert_document("a.rs", None, None, None, None, &[], None, "h2", 1)
            .unwrap();
        for i in 0..2 {
            db.insert_chunk_with_code(
                code,
                i,
                None,
                None,
                "body",
                None,
                &vec![0.1; 384],
                1.0,
                crate::db::CodeMeta {
                    line_range: Some((1, 2)),
                    symbol_kind: None,
                },
            )
            .unwrap();
        }
        assert!(db.has_documents_with_line_numbers().unwrap());
        let listed = db.tags_of_documents_with_line_numbers().unwrap();
        assert_eq!(
            listed.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
            vec!["a.rs"],
            "one row per document, whatever its chunk count"
        );
    }

    /// The policy generation is written only when the whole index matches this build.
    ///
    /// Deliberately unlike the budget beside it, which adopts an absent value on any run. An
    /// absent policy is the state of every index written before v1.6.0, and those may hold
    /// files the old truncation cut short; adopting it on a plain run would erase the only
    /// evidence that they might be there while repairing nothing (codex P1, round 2).
    #[test]
    fn the_chunk_policy_is_recorded_on_a_fresh_or_forced_index_and_not_otherwise() {
        let db = Database::open_in_memory().unwrap();
        // Nothing indexed yet: whatever this run produces is all there will be.
        crate::indexer::resolve_code_chunk_policy(&db, false).unwrap();
        assert_eq!(
            db.read_code_chunk_policy().unwrap().as_deref(),
            Some(crate::indexer::CODE_CHUNK_POLICY)
        );

        // Prose already indexed is not what the question is about: a Markdown-only knowledge
        // base switching code parsing on has documents, and none of them can have been cut by
        // the old rule (codex P2, round 3).
        let prose = Database::open_in_memory().unwrap();
        prose
            .upsert_document("a.md", None, None, None, None, &[], None, "h", 1)
            .unwrap();
        crate::indexer::resolve_code_chunk_policy(&prose, false).unwrap();
        assert_eq!(
            prose.read_code_chunk_policy().unwrap().as_deref(),
            Some(crate::indexer::CODE_CHUNK_POLICY),
            "prose in the index says nothing about how source files were chunked"
        );

        // A source file already in the index, with no policy recorded, is the legacy state.
        // A plain run must leave it that way.
        let legacy = Database::open_in_memory().unwrap();
        legacy
            .verify_embedding_meta("bge-small-en-v1.5", 384)
            .unwrap();
        let doc = legacy
            .upsert_document("a.rs", None, None, None, None, &[], None, "h", 1)
            .unwrap();
        legacy
            .insert_chunk_with_code(
                doc,
                0,
                None,
                None,
                "body",
                None,
                &vec![0.1; 384],
                1.0,
                crate::db::CodeMeta {
                    line_range: Some((1, 2)),
                    symbol_kind: None,
                },
            )
            .unwrap();
        crate::indexer::resolve_code_chunk_policy(&legacy, false).unwrap();
        assert_eq!(
            legacy.read_code_chunk_policy().unwrap().as_deref(),
            Some(crate::indexer::CODE_CHUNK_POLICY_LEGACY),
            "a plain run must record what it found rather than claim this build chunked it"
        );

        // And having recorded it, it does not look again -- which is the whole point: the
        // lookup that decides now short-circuits instead of scanning per indexed file.
        legacy
            .execute_for_test("DELETE FROM chunks")
            .expect("empty the index behind its back");
        crate::indexer::resolve_code_chunk_policy(&legacy, false).unwrap();
        assert_eq!(
            legacy.read_code_chunk_policy().unwrap().as_deref(),
            Some(crate::indexer::CODE_CHUNK_POLICY_LEGACY),
            "the answer was settled; a later run must not re-derive it"
        );

        // A forced run re-chunks everything, so at that point the index does match.
        crate::indexer::resolve_code_chunk_policy(&legacy, true).unwrap();
        assert_eq!(
            legacy.read_code_chunk_policy().unwrap().as_deref(),
            Some(crate::indexer::CODE_CHUNK_POLICY)
        );
    }

    #[test]
    fn test_context_mode_malformed_is_none() {
        let db = Database::open_in_memory().unwrap();
        db.conn
            .execute(
                "INSERT INTO index_meta (key, value) VALUES ('context_mode', 'garbage')",
                [],
            )
            .unwrap();
        assert!(db.read_context_mode().unwrap().is_none());
    }

    #[test]
    fn test_get_document_title() {
        let db = db_with_384();
        db.upsert_document(
            "n/a.md",
            Some("My Title"),
            None,
            None,
            None,
            &[],
            None,
            "h",
            0,
        )
        .unwrap();
        assert_eq!(
            db.get_document_title("n/a.md").unwrap().as_deref(),
            Some("My Title")
        );
        assert!(db.get_document_title("missing.md").unwrap().is_none());
    }

    #[test]
    fn test_list_topics() {
        let db = Database::open_in_memory().unwrap();

        // 3 docs across 2 topic groups
        db.upsert_document(
            "deep-dive/mcp/overview.md",
            Some("MCP Overview"),
            Some("mcp"),
            Some("deep-dive"),
            Some("1"),
            &[],
            Some("2026-04-15"),
            "h1",
            0,
        )
        .unwrap();
        db.upsert_document(
            "deep-dive/mcp/features.md",
            Some("MCP Features"),
            Some("mcp"),
            Some("deep-dive"),
            Some("3"),
            &[],
            Some("2026-04-16"),
            "h2",
            0,
        )
        .unwrap();
        db.upsert_document(
            "ai-news/2026-04-16.md",
            Some("AI News Today"),
            None,
            Some("ai-news"),
            None,
            &[],
            Some("2026-04-16"),
            "h3",
            0,
        )
        .unwrap();

        let topics = db.list_topics().unwrap();
        println!("topics: {topics:#?}");

        assert_eq!(topics.len(), 2, "2 distinct (category,topic) groups");

        // Find the ai-news group (topic = None)
        let ai = topics
            .iter()
            .find(|t| t.category.as_deref() == Some("ai-news"))
            .expect("should have ai-news group");
        assert_eq!(ai.file_count, 1);
        assert!(ai.titles.contains(&"AI News Today".to_string()));

        // Find the deep-dive/mcp group
        let mcp = topics
            .iter()
            .find(|t| t.topic.as_deref() == Some("mcp"))
            .expect("should have mcp group");
        assert_eq!(mcp.file_count, 2);
        assert!(mcp.titles.contains(&"MCP Overview".to_string()));
        assert!(mcp.titles.contains(&"MCP Features".to_string()));

        println!("test_list_topics: OK");
    }

    /// Regression for F-30: title that contains the legacy `||` separator
    /// must not be split. Prior implementation used GROUP_CONCAT(title, '||')
    /// + .split("||"), which silently fragmented such titles.
    #[test]
    fn test_list_topics_title_with_double_pipe_is_not_split() {
        let db = Database::open_in_memory().unwrap();
        db.upsert_document(
            "deep-dive/x/a.md",
            Some("foo || bar"),
            Some("x"),
            Some("deep-dive"),
            None,
            &[],
            Some("2026-04-29"),
            "h1",
            0,
        )
        .unwrap();
        db.upsert_document(
            "deep-dive/x/b.md",
            Some("plain title"),
            Some("x"),
            Some("deep-dive"),
            None,
            &[],
            Some("2026-04-29"),
            "h2",
            0,
        )
        .unwrap();

        let topics = db.list_topics().unwrap();
        let group = topics
            .iter()
            .find(|t| t.topic.as_deref() == Some("x"))
            .expect("group exists");
        assert_eq!(group.file_count, 2);
        assert_eq!(
            group.titles.len(),
            2,
            "expected 2 titles, got {:?}",
            group.titles
        );
        assert!(
            group.titles.contains(&"foo || bar".to_string()),
            "title with || was fragmented: {:?}",
            group.titles
        );
        assert!(group.titles.contains(&"plain title".to_string()));
    }

    /// The half of the tree that the tree builder's own unit tests in
    /// [`crate::db::meta`] cannot see: the paths have to travel out of SQLite
    /// and into the tree builder.
    /// Measured, a missing column makes the query fail outright and a column
    /// read at the wrong index builds the tree out of the titles instead --
    /// and all ten unit tests pass through both, because none of them go near
    /// the SQL.
    ///
    /// `deep-dive/other/notes/x.md` is filed under topic `mcp`, which is what a
    /// frontmatter `topic:` does to a document. It joins that group and
    /// contributes `notes` -- the directory after its second path segment --
    /// rather than moving where its directories start.
    ///
    /// The titles are deliberately not the paths. `json_group_array(title)` is
    /// the column next to `json_group_array(path)`, so a mapper reading the
    /// wrong index would build the tree out of titles -- and a fixture whose
    /// title *is* its path cannot tell the two apart.
    #[test]
    fn list_topics_reports_the_directories_beneath_each_group() {
        let db = Database::open_in_memory().unwrap();
        for (path, category, topic) in [
            ("index.md", None, None),
            ("ai-news/2026-04-16.md", Some("ai-news"), None),
            ("deep-dive/mcp/overview.md", Some("deep-dive"), Some("mcp")),
            (
                "deep-dive/mcp/transport/stdio.md",
                Some("deep-dive"),
                Some("mcp"),
            ),
            (
                "deep-dive/mcp/transport/http/streamable.md",
                Some("deep-dive"),
                Some("mcp"),
            ),
            ("deep-dive/other/notes/x.md", Some("deep-dive"), Some("mcp")),
        ] {
            db.upsert_document(path, Some("Doc"), topic, category, None, &[], None, "h", 0)
                .unwrap();
        }

        let topics = db.list_topics().unwrap();

        let mcp = topics
            .iter()
            .find(|t| t.topic.as_deref() == Some("mcp"))
            .expect("the mcp group exists");
        assert_eq!(mcp.file_count, 4, "four documents are filed under mcp");
        assert_eq!(
            mcp.children,
            vec![
                TopicNode {
                    segment: "notes".to_string(),
                    file_count: 1,
                    children: vec![],
                },
                TopicNode {
                    segment: "transport".to_string(),
                    file_count: 2,
                    children: vec![TopicNode {
                        segment: "http".to_string(),
                        file_count: 1,
                        children: vec![],
                    }],
                },
            ],
            "the whole tree, so a level lost between the query and the caller \
             cannot pass"
        );

        let news = topics
            .iter()
            .find(|t| t.category.as_deref() == Some("ai-news"))
            .expect("the ai-news group exists");
        assert!(
            news.children.is_empty(),
            "a category-only group is flat: {:?}",
            news.children
        );

        let root = topics
            .iter()
            .find(|t| t.category.is_none())
            .expect("the root group exists");
        assert!(
            root.children.is_empty(),
            "a document at the root has no directory beneath its group: {:?}",
            root.children
        );
    }

    #[test]
    fn test_search_result_includes_tags() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document(
                "tagged.md",
                Some("Tagged"),
                None,
                None,
                None,
                &["rust".into(), "async".into()],
                None,
                "h1",
                0,
            )
            .unwrap();
        db.insert_chunk(
            doc_id,
            0,
            None,
            None,
            "body",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();

        let hits = db
            .search_similar(&dummy_embedding(0.1), 5, &SearchFilters::default())
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].tags, vec!["rust".to_string(), "async".to_string()]);
    }

    #[test]
    fn test_filter_path_globs_include_only() {
        let db = db_with_384();
        for (i, p) in ["docs/a.md", "docs/b.md", "notes/c.md"].iter().enumerate() {
            let id = db
                .upsert_document(
                    p,
                    Some("t"),
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &format!("h{i}"),
                    0,
                )
                .unwrap();
            db.insert_chunk(
                id,
                0,
                None,
                None,
                "body",
                None,
                &dummy_embedding(0.1 + i as f32 * 0.01),
                1.0,
            )
            .unwrap();
        }

        let include = globset::GlobSetBuilder::new()
            .add(globset::Glob::new("docs/**").unwrap())
            .build()
            .unwrap();
        let cpg = CompiledPathGlobs {
            include: Some(include),
            exclude: None,
        };
        let filters = SearchFilters {
            path_globs: Some(&cpg),
            ..Default::default()
        };
        let hits = db
            .search_similar(&dummy_embedding(0.1), 10, &filters)
            .unwrap();
        let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        assert!(paths.iter().all(|p| p.starts_with("docs/")));
        assert_eq!(paths.len(), 2);
    }

    #[test]
    fn test_filter_path_globs_with_exclude() {
        let db = db_with_384();
        for (i, p) in ["docs/a.md", "docs/draft/b.md", "docs/c.md"]
            .iter()
            .enumerate()
        {
            let id = db
                .upsert_document(
                    p,
                    Some("t"),
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &format!("h{i}"),
                    0,
                )
                .unwrap();
            db.insert_chunk(
                id,
                0,
                None,
                None,
                "body",
                None,
                &dummy_embedding(0.1 + i as f32 * 0.01),
                1.0,
            )
            .unwrap();
        }

        let include = globset::GlobSetBuilder::new()
            .add(globset::Glob::new("docs/**").unwrap())
            .build()
            .unwrap();
        let exclude = globset::GlobSetBuilder::new()
            .add(globset::Glob::new("docs/draft/**").unwrap())
            .build()
            .unwrap();
        let cpg = CompiledPathGlobs {
            include: Some(include),
            exclude: Some(exclude),
        };
        let filters = SearchFilters {
            path_globs: Some(&cpg),
            ..Default::default()
        };
        let hits = db
            .search_similar(&dummy_embedding(0.1), 10, &filters)
            .unwrap();
        let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        assert!(!paths.iter().any(|p| p.starts_with("docs/draft/")));
        assert_eq!(paths.len(), 2);
    }

    #[test]
    fn test_filter_tags_all_and_tags_any_combined() {
        let db = db_with_384();
        let cases: &[(&str, &[&str])] = &[
            ("doc_a.md", &["x", "b"]), // tags_all=[x] OK, tags_any=[b,c] OK -> pass
            ("doc_b.md", &["x", "z"]), // tags_all=[x] OK, tags_any=[b,c] NG -> fail
            ("doc_c.md", &["b", "c"]), // tags_all=[x] NG -> fail
            ("doc_d.md", &["x", "c", "b"]), // both OK -> pass
        ];
        for (i, (p, tags)) in cases.iter().enumerate() {
            let tags_owned: Vec<String> = tags.iter().map(|s| s.to_string()).collect();
            let id = db
                .upsert_document(
                    p,
                    Some("t"),
                    None,
                    None,
                    None,
                    &tags_owned,
                    None,
                    &format!("h{i}"),
                    0,
                )
                .unwrap();
            db.insert_chunk(
                id,
                0,
                None,
                None,
                "body",
                None,
                &dummy_embedding(0.1 + i as f32 * 0.01),
                1.0,
            )
            .unwrap();
        }
        let any_pool: Vec<String> = vec!["b".into(), "c".into()];
        let all_pool: Vec<String> = vec!["x".into()];
        let filters = SearchFilters {
            tags_any: &any_pool,
            tags_all: &all_pool,
            ..Default::default()
        };
        let hits = db
            .search_similar(&dummy_embedding(0.1), 10, &filters)
            .unwrap();
        let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        assert!(paths.contains(&"doc_a.md"));
        assert!(paths.contains(&"doc_d.md"));
        assert!(!paths.contains(&"doc_b.md"));
        assert!(!paths.contains(&"doc_c.md"));
    }

    /// Three documents: a.md status=active team=core, b.md status=deprecated,
    /// c.md has no declared field. Every chunk body carries the same unique
    /// keyword so the FTS leg matches all three.
    fn db_with_declared_fields() -> Database {
        let db = db_with_384();
        for (i, p) in ["a.md", "b.md", "c.md"].iter().enumerate() {
            let id = db
                .upsert_document(
                    p,
                    Some("t"),
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &format!("h{i}"),
                    0,
                )
                .unwrap();
            db.insert_chunk(
                id,
                0,
                None,
                None,
                "fieldfilter_unique_keyword body",
                None,
                &dummy_embedding(0.1 + i as f32 * 0.01),
                1.0,
            )
            .unwrap();
        }
        db.replace_document_fields(
            "a.md",
            &[
                ("status".to_string(), "active".to_string()),
                ("team".to_string(), "core".to_string()),
            ],
        )
        .unwrap();
        db.replace_document_fields("b.md", &[("status".to_string(), "deprecated".to_string())])
            .unwrap();
        // The generation key a completed `rebuild_index` would have recorded for
        // these rows: without it every field-filtered search below is refused as
        // pending (`Database::refuse_field_filters_while_pending`).
        db.write_declared_fields(r#"["status","team"]"#).unwrap();
        db
    }

    fn field_map(pairs: &[(&str, &[&str])]) -> FieldFilters {
        pairs
            .iter()
            .map(|(k, vs)| (k.to_string(), vs.iter().map(|v| v.to_string()).collect()))
            .collect()
    }

    // NOTE: `search_similar` returns `Vec<SearchResult>` (not `(chunk_id,
    // SearchResult)` tuples like the `pub(crate)` candidate methods), so this
    // maps `.path` directly rather than destructuring a tuple.
    fn paths_vec(db: &Database, filters: &SearchFilters<'_>) -> Vec<String> {
        let mut v: Vec<String> = db
            .search_similar(&dummy_embedding(0.1), 10, filters)
            .unwrap()
            .into_iter()
            .map(|r| r.path)
            .collect();
        v.sort();
        v
    }

    fn paths_fts(db: &Database, filters: &SearchFilters<'_>) -> Vec<String> {
        let mut v: Vec<String> = db
            .search_fts_candidates(
                "fieldfilter_unique_keyword",
                10,
                filters,
                FusionParams::default(),
            )
            .unwrap()
            .into_iter()
            .map(|(_, r)| r.path)
            .collect();
        v.sort();
        v
    }

    /// (codex P2 round 10 on PR #291) Every search leg refuses a `fields` /
    /// `fields_not` filter while `index_meta.declared_fields` is absent, and only
    /// then: `[]` and a real list are recorded answers, and a request without a
    /// field filter is not gated at all. [`Database::refuse_field_filters_while_pending`]'s
    /// doc has why the absent state cannot be answered from. The hybrid path and
    /// (local Codex after round 10) the single-leg entry points [`Database::search_similar`] /
    /// [`Database::search_fts_candidates`] are all asserted, since the guard sits in the legs.
    #[test]
    fn a_field_filter_is_refused_until_the_index_records_its_declared_set() {
        let db = db_with_declared_fields();
        db.clear_declared_fields().unwrap();
        assert_eq!(db.read_declared_fields().unwrap(), None);
        let active = field_map(&[("status", &["active"])]);
        let with_filter = SearchFilters {
            fields: Some(&active),
            ..Default::default()
        };
        let hybrid = |f: &SearchFilters<'_>| {
            db.search_hybrid(
                "fieldfilter_unique_keyword",
                &dummy_embedding(0.1),
                10,
                f,
                FusionParams::default(),
            )
        };

        let err = hybrid(&with_filter).unwrap_err();
        assert_eq!(err.to_string(), FIELD_FILTERS_PENDING);
        let not_filter = SearchFilters {
            fields_not: Some(&active),
            ..Default::default()
        };
        assert_eq!(
            hybrid(&not_filter).unwrap_err().to_string(),
            FIELD_FILTERS_PENDING,
            "fields_not is gated the same way"
        );
        assert_eq!(
            db.search_similar(&dummy_embedding(0.1), 10, &with_filter)
                .unwrap_err()
                .to_string(),
            FIELD_FILTERS_PENDING,
            "the vector leg alone is gated too"
        );
        assert_eq!(
            db.search_fts_candidates(
                "fieldfilter_unique_keyword",
                10,
                &with_filter,
                FusionParams::default()
            )
            .unwrap_err()
            .to_string(),
            FIELD_FILTERS_PENDING,
            "the FTS leg alone is gated too"
        );

        // No field filter: the pending state is not the search's concern.
        assert_eq!(hybrid(&SearchFilters::default()).unwrap().len(), 3);
        let empty = FieldFilters::new();
        let empty_filter = SearchFilters {
            fields: Some(&empty),
            fields_not: Some(&empty),
            ..Default::default()
        };
        assert_eq!(
            hybrid(&empty_filter).unwrap().len(),
            3,
            "an empty map is not a filter and is not refused"
        );

        // `[]` is a completed answer ("declares nothing"), not the pending state:
        // the call is not refused once the key is recorded. (The fixture wrote
        // its rows by hand, so what the filter then returns is not asserted --
        // a `[]` generation beside rows is a state `rebuild_index` never leaves.)
        db.write_declared_fields("[]").unwrap();
        assert!(hybrid(&with_filter).is_ok());
        db.write_declared_fields(r#"["status","team"]"#).unwrap();
        let paths: Vec<String> = hybrid(&with_filter)
            .unwrap()
            .into_iter()
            .map(|r| r.path)
            .collect();
        assert_eq!(paths, vec!["a.md"]);
    }

    /// (local Codex on PR #291 after round 12, third pass) A field-filtered search reads
    /// one committed state from its pending check to its last statement. Two connections
    /// on one file: A opens the snapshot a field-filtered search opens
    /// ([`Database::field_filter_snapshot`]) and reads the generation; B -- the refresh in
    /// another process -- clears it and commits; A reads again and must still see the
    /// generation it checked, and only after its snapshot ends does it see the clear. No
    /// filter, no snapshot: the search has nothing to pin.
    #[test]
    fn a_field_filtered_search_reads_one_committed_state_across_a_concurrent_refresh() {
        let dir = crate::test_support::unique_temp_path("groove-search-snapshot");
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join(".groove.db");
        let a = Database::open(db_path.to_str().unwrap()).unwrap();
        let b = Database::open(db_path.to_str().unwrap()).unwrap();
        a.write_declared_fields(r#"["status"]"#).unwrap();

        let active = field_map(&[("status", &["active"])]);
        let filtered = SearchFilters {
            fields: Some(&active),
            ..Default::default()
        };
        assert!(
            a.field_filter_snapshot(&SearchFilters::default())
                .unwrap()
                .is_none(),
            "no field filter, no snapshot"
        );

        let snapshot = a
            .field_filter_snapshot(&filtered)
            .unwrap()
            .expect("a snapshot");
        assert!(
            a.refuse_field_filters_while_pending(Some(&active), None)
                .is_ok()
        );
        // B: a refresh begins and commits while A's request is still running.
        b.clear_declared_fields().unwrap();
        assert_eq!(b.read_declared_fields().unwrap(), None);
        assert_eq!(
            a.read_declared_fields().unwrap().as_deref(),
            Some(r#"["status"]"#),
            "inside its snapshot A still sees the generation it checked"
        );
        assert!(
            a.refuse_field_filters_while_pending(Some(&active), None)
                .is_ok(),
            "and a statement of the same request is not refused halfway through"
        );
        snapshot.commit().unwrap();
        assert_eq!(
            a.read_declared_fields().unwrap(),
            None,
            "after the snapshot ends the clear is visible, and the next request is refused"
        );
        assert_eq!(
            a.refuse_field_filters_while_pending(Some(&active), None)
                .unwrap_err()
                .to_string(),
            FIELD_FILTERS_PENDING
        );

        drop(b);
        drop(a);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (local Codex on PR #291 after round 12, third pass) The statements of one
    /// field-filtered hybrid search sit between a `BEGIN` and a `COMMIT` -- the snapshot
    /// the test above shows the effect of. Traced the way
    /// [`a_hybrid_search_issues_two_statements_whatever_it_is_asked`] traces an unfiltered
    /// search, which opens no transaction and keeps its two statements.
    #[test]
    fn a_field_filtered_hybrid_search_runs_inside_one_transaction() {
        let mut db = db_with_declared_fields();
        let active = field_map(&[("status", &["active"])]);
        let filtered = SearchFilters {
            fields: Some(&active),
            ..Default::default()
        };
        TRACED_SQL.with(|v| v.borrow_mut().clear());
        db.conn
            .trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
                Some(record_traced_sql),
            )
            .unwrap();
        let hits = db
            .search_hybrid(
                "fieldfilter_unique_keyword",
                &dummy_embedding(0.1),
                10,
                &filtered,
                FusionParams::default(),
            )
            .unwrap();
        db.conn
            .trace_v2(
                rusqlite::trace::TraceEventCodes::empty(),
                None::<fn(rusqlite::trace::TraceEvent<'_>)>,
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        let traced: Vec<String> = TRACED_SQL.with(|v| {
            v.borrow()
                .iter()
                .filter(|sql| !sql.trim_start().starts_with("--"))
                .cloned()
                .collect()
        });
        assert!(
            traced
                .first()
                .is_some_and(|s| s.trim_start().starts_with("BEGIN")),
            "the request must open its snapshot before its first read, got: {traced:?}"
        );
        assert!(
            traced
                .last()
                .is_some_and(|s| s.trim_start().starts_with("COMMIT")),
            "and close it after its last statement, got: {traced:?}"
        );
        assert!(
            traced
                .iter()
                .filter(|s| s.contains("declared_fields"))
                .count()
                >= 1,
            "the pending check runs inside the snapshot, got: {traced:?}"
        );
    }

    /// (local Codex on PR #291 after round 12, fourth pass) The front ends open the snapshot
    /// around the whole request -- pipeline, MMR pool, parent retriever -- and the legs,
    /// finding a transaction already open, must add none of their own (`BEGIN` inside an
    /// open transaction is an error). A hybrid search under a caller-held snapshot must
    /// therefore succeed and answer from that snapshot, and the caller commits it after.
    #[test]
    fn a_hybrid_search_under_a_caller_held_snapshot_opens_no_transaction_of_its_own() {
        let db = db_with_declared_fields();
        let active = field_map(&[("status", &["active"])]);
        let filtered = SearchFilters {
            fields: Some(&active),
            ..Default::default()
        };
        let snapshot = db
            .field_filter_snapshot(&filtered)
            .unwrap()
            .expect("a snapshot");
        assert!(!db.conn.is_autocommit());
        let hits = db
            .search_hybrid(
                "fieldfilter_unique_keyword",
                &dummy_embedding(0.1),
                10,
                &filtered,
                FusionParams::default(),
            )
            .expect("the legs join the caller's snapshot instead of opening a second one");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "a.md");
        assert!(
            !db.conn.is_autocommit(),
            "the caller's snapshot is still open after the search"
        );
        snapshot.commit().unwrap();
        assert!(db.conn.is_autocommit());
    }

    #[test]
    fn fields_filter_keeps_only_documents_holding_one_of_the_values() {
        let db = db_with_declared_fields();
        let one = field_map(&[("status", &["active"])]);
        let f = SearchFilters {
            fields: Some(&one),
            ..Default::default()
        };
        assert_eq!(paths_vec(&db, &f), vec!["a.md"]);
        assert_eq!(paths_fts(&db, &f), vec!["a.md"]);

        // Same key, two values: OR.
        let either = field_map(&[("status", &["active", "deprecated"])]);
        let f = SearchFilters {
            fields: Some(&either),
            ..Default::default()
        };
        assert_eq!(paths_vec(&db, &f), vec!["a.md", "b.md"]);
        assert_eq!(paths_fts(&db, &f), vec!["a.md", "b.md"]);

        // Two keys: AND. b.md has no team.
        let both = field_map(&[("status", &["active", "deprecated"]), ("team", &["core"])]);
        let f = SearchFilters {
            fields: Some(&both),
            ..Default::default()
        };
        assert_eq!(paths_vec(&db, &f), vec!["a.md"]);
        assert_eq!(paths_fts(&db, &f), vec!["a.md"]);

        // An undeclared key matches nothing rather than erroring.
        let nope = field_map(&[("nope", &["x"])]);
        let f = SearchFilters {
            fields: Some(&nope),
            ..Default::default()
        };
        assert!(paths_vec(&db, &f).is_empty());
        assert!(paths_fts(&db, &f).is_empty());
    }

    #[test]
    fn fields_not_drops_matching_documents_and_keeps_those_without_the_key() {
        let db = db_with_declared_fields();
        let dep = field_map(&[("status", &["deprecated"])]);
        let f = SearchFilters {
            fields_not: Some(&dep),
            ..Default::default()
        };
        assert_eq!(paths_vec(&db, &f), vec!["a.md", "c.md"]);
        assert_eq!(paths_fts(&db, &f), vec!["a.md", "c.md"]);

        // Two exclusions: a document matching either is dropped.
        let two = field_map(&[("status", &["deprecated"]), ("team", &["core"])]);
        let f = SearchFilters {
            fields_not: Some(&two),
            ..Default::default()
        };
        assert_eq!(paths_vec(&db, &f), vec!["c.md"]);
        assert_eq!(paths_fts(&db, &f), vec!["c.md"]);

        // Positive and negative together.
        let pos = field_map(&[("status", &["active", "deprecated"])]);
        let neg = field_map(&[("team", &["core"])]);
        let f = SearchFilters {
            fields: Some(&pos),
            fields_not: Some(&neg),
            ..Default::default()
        };
        assert_eq!(paths_vec(&db, &f), vec!["b.md"]);
        assert_eq!(paths_fts(&db, &f), vec!["b.md"]);
    }

    /// (codex P2 round 1 on PR #291) A field predicate sits inside the KNN SQL's
    /// `WHERE`, so `rows_seen` (`db/search.rs`'s private `VecPage`) only counts
    /// rows that already passed it. Before the fix, a page shorter than
    /// `fetch_k` was treated as "corpus exhausted" even when it was really the
    /// field predicate, not the corpus, that shrank the page -- so the retry
    /// loop stopped without ever reaching eligible rows sitting past the first
    /// window.
    ///
    /// Corpus (60 chunks, closest to farthest from the query embedding):
    /// - 25 "near" chunks: `status = active`, hold the word `banana`, all placed
    ///   in `excluded` by chunk id (they are the field filter's honest matches,
    ///   just not what this query wants back).
    /// - 30 "noise" chunks next: no declared `status` at all, so the field
    ///   predicate drops them in SQL -- this is what shrinks `rows_seen` below
    ///   `fetch_k` on the first page without the corpus being exhausted (60
    ///   chunks exist; the first page only asks for 50).
    /// - 5 "far" chunks: `status = active`, hold the word `cherry`, past the
    ///   first page entirely.
    ///
    /// With the bug, the first page returns `rows_seen = 25` (the 25 "near"
    /// chunks; SQL already dropped the 25 "noise" chunks sharing that window)
    /// and `dropped_by_exclusion = 25`, so `rows_seen < fetch_k` (25 < 50) stops
    /// the loop with zero hits -- the 5 "far" chunks that satisfy the query, the
    /// filter, and the exclusion are never reached. Fixed, the loop widens once
    /// more, the second page covers the whole 60-chunk corpus, and the 5 "far"
    /// chunks fill `limit`.
    /// (local Codex on PR #291 after round 13) The field predicate sits in the KNN SQL, so
    /// it can empty the first page on its own -- no exclusion involved, the page's
    /// exclusion count stays 0 -- while the one matching chunk sits just past that page. The old stop rule
    /// read "the exclusion dropped nothing" as "widening cannot help" and returned empty;
    /// under a field filter the leg must keep widening until `limit` is filled or the KNN
    /// cap is reached.
    #[test]
    fn a_field_filter_that_empties_the_first_page_still_widens_to_the_match_past_it() {
        let db = db_with_384();
        db.write_declared_fields(r#"["status"]"#).unwrap();
        let add = |path: &str, e: f32, active: bool| {
            let doc = db
                .upsert_document(path, Some(path), None, None, None, &[], None, path, 0)
                .unwrap();
            if active {
                db.replace_document_fields(path, &[("status".to_string(), "active".to_string())])
                    .unwrap();
            }
            db.insert_chunk(doc, 0, None, None, "body", None, &vec![e; 384], 1.0)
                .unwrap();
        };
        // With `limit == 1` and a filter, the first page is `1 * FILTER_OVERFETCH_FACTOR`
        // rows. Fill exactly that many with the nearest chunks that carry no field...
        for i in 0..search::FILTER_OVERFETCH_FACTOR {
            add(
                &format!("near{i:02}.md"),
                0.5 - (i as f32 + 1.0) * 0.001,
                false,
            );
        }
        // ...and put the only matching chunk one rank past the page.
        add("match.md", 0.5 - 0.05, true);

        let active = field_map(&[("status", &["active"])]);
        let filters = SearchFilters {
            fields: Some(&active),
            ..Default::default()
        };
        VEC_KNN_ATTEMPTS.with(|c| c.set(0));
        let hits = db
            .search_vec_candidates_excluding(&dummy_embedding(0.5), 1, &filters, &HashSet::new())
            .unwrap();
        let paths: Vec<&str> = hits.iter().map(|(_, r)| r.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["match.md"],
            "the matching chunk past the first page must be found, not dropped as \
             \"nothing to widen for\""
        );
        assert_eq!(
            VEC_KNN_ATTEMPTS.with(|c| c.get()),
            2,
            "the first page held no match, so the KNN had to be widened once"
        );
    }

    /// (local Codex on PR #291 after round 13, sixth pass) The counterpart of the test above:
    /// a field filter that matches nothing on a corpus smaller than the first page must not
    /// keep widening -- the page already spans the whole corpus, so one KNN is the answer.
    #[test]
    fn a_field_filter_matching_nothing_on_a_small_corpus_asks_the_knn_once() {
        let db = db_with_384();
        db.write_declared_fields(r#"["status"]"#).unwrap();
        for i in 0..3 {
            let doc = db
                .upsert_document(
                    &format!("d{i}.md"),
                    Some("t"),
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &format!("h{i}"),
                    0,
                )
                .unwrap();
            db.insert_chunk(doc, 0, None, None, "body", None, &vec![0.5; 384], 1.0)
                .unwrap();
        }
        let absent = field_map(&[("status", &["absent"])]);
        let filters = SearchFilters {
            fields: Some(&absent),
            ..Default::default()
        };
        VEC_KNN_ATTEMPTS.with(|c| c.set(0));
        let hits = db
            .search_vec_candidates_excluding(&dummy_embedding(0.5), 1, &filters, &HashSet::new())
            .unwrap();
        assert!(hits.is_empty());
        assert_eq!(
            VEC_KNN_ATTEMPTS.with(|c| c.get()),
            1,
            "the first page already covered the whole corpus; widening cannot help"
        );
    }

    #[test]
    fn a_field_filter_shortfall_still_widens_past_an_exclusion_heavy_window() {
        let db = db_with_384();
        // The vector leg refuses a field filter until the declared set is recorded
        // (round 10); this test is about the widening, so record it up front.
        db.write_declared_fields(r#"["status"]"#).unwrap();
        let add = |path: &str, content: &str, e: f32, active: bool| -> i64 {
            let doc = db
                .upsert_document(path, Some(path), None, None, None, &[], None, path, 0)
                .unwrap();
            if active {
                db.replace_document_fields(path, &[("status".to_string(), "active".to_string())])
                    .unwrap();
            }
            db.insert_chunk(doc, 0, None, None, content, None, &vec![e; 384], 1.0)
                .unwrap()
        };

        let mut excluded = HashSet::new();
        // Closest 25: status=active, hold "banana", excluded by chunk id.
        for i in 0..25 {
            let id = add(
                &format!("near{i:02}.md"),
                "banana body",
                0.5 - (i as f32 + 1.0) * 0.001,
                true,
            );
            excluded.insert(id);
        }
        // Next 30: no declared field at all -- the field predicate, not the
        // exclusion set, is what drops these.
        for i in 25..55 {
            add(
                &format!("noise{i:02}.md"),
                "noise body",
                0.5 - (i as f32 + 1.0) * 0.001,
                false,
            );
        }
        // Farthest 5: status=active, hold "cherry", past the first fetch_k window.
        for i in 55..60 {
            add(
                &format!("far{i:02}.md"),
                "cherry body",
                0.5 - (i as f32 + 1.0) * 0.001,
                true,
            );
        }

        let active = field_map(&[("status", &["active"])]);
        let filters = SearchFilters {
            fields: Some(&active),
            ..Default::default()
        };

        VEC_KNN_ATTEMPTS.with(|c| c.set(0));
        let hits = db
            .search_vec_candidates_excluding(&dummy_embedding(0.5), 5, &filters, &excluded)
            .unwrap();
        assert_eq!(
            hits.len(),
            5,
            "the 5 eligible chunks sit past a window the field predicate and the \
             exclusion both emptied; the loop must widen past it"
        );
        let paths: std::collections::BTreeSet<&str> =
            hits.iter().map(|(_, r)| r.path.as_str()).collect();
        assert!(
            paths.iter().all(|p| p.starts_with("far")),
            "only the far, non-excluded, status=active chunks should come back: {paths:?}"
        );
        assert_eq!(
            VEC_KNN_ATTEMPTS.with(|c| c.get()),
            2,
            "the first window (25 excluded + 30 field-dropped) was not the whole \
             corpus, so the KNN had to be widened once"
        );
    }

    #[test]
    fn field_filters_count_as_a_filter_for_over_fetch_and_normalise_one_way() {
        let m = field_map(&[("status", &["active"])]);
        assert!(
            SearchFilters {
                fields: Some(&m),
                ..Default::default()
            }
            .has_any()
        );
        assert!(
            SearchFilters {
                fields_not: Some(&m),
                ..Default::default()
            }
            .has_any()
        );
        let empty = FieldFilters::new();
        assert!(
            !SearchFilters {
                fields: Some(&empty),
                ..Default::default()
            }
            .has_any()
        );

        let n = normalize_field_filters(vec![
            (
                "status".to_string(),
                vec![
                    "draft".to_string(),
                    "active".to_string(),
                    "draft".to_string(),
                ],
            ),
            ("team".to_string(), vec![]),
            (
                "status".to_string(),
                vec!["active".to_string(), "archived".to_string()],
            ),
        ]);
        assert_eq!(
            n.get("status").unwrap(),
            &vec![
                "draft".to_string(),
                "active".to_string(),
                "archived".to_string()
            ]
        );
        assert!(
            !n.contains_key("team"),
            "a key whose list is empty narrows nothing and is dropped"
        );
    }

    /// (codex P2 round 8 on PR #291) [`normalize_field_filters`]'s dedup goes through a per-key
    /// seen-set (O(n) in the list length) rather than the old `Vec::contains` scan per value
    /// (O(n²)). No timing assert -- that would be its own kind of flaky -- but 10,000 distinct
    /// entries have to come back as 10,000, not hang or panic, which is what the O(n) path
    /// buys over the quadratic one; and the seen-set has to keep the same first-occurrence
    /// order the old scan gave, which the small interleaved-duplicates check below pins.
    #[test]
    fn normalize_field_filters_handles_a_large_distinct_list_and_keeps_first_occurrence_order() {
        let distinct: Vec<String> = (0..10_000usize).map(|i| format!("v{i:05}")).collect();
        let n = normalize_field_filters(vec![("status".to_string(), distinct.clone())]);
        assert_eq!(
            n.get("status").unwrap().len(),
            10_000,
            "10,000 already-distinct values must all survive"
        );
        assert_eq!(n.get("status").unwrap(), &distinct);

        let interleaved = vec![
            "a".to_string(),
            "b".to_string(),
            "a".to_string(),
            "c".to_string(),
            "b".to_string(),
            "d".to_string(),
        ];
        let n = normalize_field_filters(vec![("status".to_string(), interleaved)]);
        assert_eq!(
            n.get("status").unwrap(),
            &vec![
                "a".to_string(),
                "b".to_string(),
                "c".to_string(),
                "d".to_string()
            ],
            "duplicates interleaved throughout the list must not disturb first-occurrence order"
        );
    }

    #[test]
    fn test_filter_date_range_strict_excludes_missing() {
        let db = db_with_384();
        let dates = &[
            ("a.md", Some("2026-01-15")),
            ("b.md", Some("2026-04-01")),
            ("c.md", Some("2025-12-31")),
            ("d.md", None),
        ];
        for (i, (p, d)) in dates.iter().enumerate() {
            let id = db
                .upsert_document(p, Some("t"), None, None, None, &[], *d, &format!("h{i}"), 0)
                .unwrap();
            db.insert_chunk(
                id,
                0,
                None,
                None,
                "body",
                None,
                &dummy_embedding(0.1 + i as f32 * 0.01),
                1.0,
            )
            .unwrap();
        }
        let filters = SearchFilters {
            date_from: Some("2026-01-01"),
            date_to: Some("2026-12-31"),
            ..Default::default()
        };
        let hits = db
            .search_similar(&dummy_embedding(0.1), 10, &filters)
            .unwrap();
        let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        assert!(paths.contains(&"a.md"));
        assert!(paths.contains(&"b.md"));
        assert!(!paths.contains(&"c.md"));
        assert!(
            !paths.contains(&"d.md"),
            "missing date is excluded (strict)"
        );
    }

    /// (kuriya 1327) 本文のコメントは当時の説明。[`SearchFilters::path_globs`] は今は KNN の前に効くので、
    /// over-fetch が効かなくなっても 1 件返る。この test では over-fetch を確かめられない
    /// ([`min_quality_alone_reads_past_the_low_quality_chunks_in_front`] が見る)。
    #[test]
    fn test_filter_has_any_triggers_overfetch_for_path_globs() {
        let db = db_with_384();
        // 19 件は query embedding (0.5) と完全一致する位置に置き、KNN 距離 0 で
        // 上位を独占する。`docs/keep.md` だけ query から離れた embedding (0.99)
        // にする。`limit=5` の素朴な KNN では `docs/keep.md` は決して上位 5 件に
        // 入らない (距離が常に他より大きい)。over-fetch (10x = 50 件) が効いて
        // ようやく拾える。over-fetch が効かなくなれば 0 件返るので、確定的に
        // この機構の動作を検証できる。
        for i in 0..20 {
            let (path, emb_seed) = if i == 0 {
                ("docs/keep.md".to_string(), 0.99_f32)
            } else {
                (format!("other/{i}.md"), 0.5_f32)
            };
            let id = db
                .upsert_document(
                    &path,
                    Some("t"),
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &format!("h{i}"),
                    0,
                )
                .unwrap();
            db.insert_chunk(
                id,
                0,
                None,
                None,
                "body",
                None,
                &dummy_embedding(emb_seed),
                1.0,
            )
            .unwrap();
        }
        let include = globset::GlobSetBuilder::new()
            .add(globset::Glob::new("docs/**").unwrap())
            .build()
            .unwrap();
        let cpg = CompiledPathGlobs {
            include: Some(include),
            exclude: None,
        };
        let filters = SearchFilters {
            path_globs: Some(&cpg),
            ..Default::default()
        };
        // limit=5。素朴な KNN では `docs/keep.md` は他 19 件 (距離 0) より遠い
        // ので top-5 に入らず 0 件返るはず。over-fetch (50 件) で全件取り、
        // path_globs で他 19 件を弾いて `docs/keep.md` を 1 件返すのが正解。
        let hits = db
            .search_similar(&dummy_embedding(0.5), 5, &filters)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "docs/keep.md");
    }

    /// (kuriya 1327) 本文のコメントの「重複実装」は当時の話。2 つの脚は今は 1 つの述語を
    /// 呼ぶ ([`search`] の `document_passes`)。脚がそれを呼ばなくなっても、この test は通る:
    /// filter の外の文書は SQL の時点で候補に入らない。脚の側の確認は
    /// [`each_leg_checks_its_rows_even_when_the_scope_holds_every_document`] が見る。
    #[test]
    fn test_filter_path_globs_applies_to_fts_branch() {
        // search_vec_candidates と search_fts_candidates は同じフィルタブロックを
        // 重複実装している。`search_similar` 経由のテスト 4 つは vec branch しか
        // 通らない。string query を search_hybrid に通すと FTS branch が発火し、
        // FTS 側の path_globs 適用が確認できる。
        let db = db_with_384();
        for (i, p) in ["docs/a.md", "docs/b.md", "notes/c.md", "notes/d.md"]
            .iter()
            .enumerate()
        {
            let id = db
                .upsert_document(
                    p,
                    Some("t"),
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &format!("h{i}"),
                    0,
                )
                .unwrap();
            // FTS にヒットさせる固有のキーワードを各 chunk に含める
            db.insert_chunk(
                id,
                0,
                None,
                None,
                "kibarashi_unique_keyword body",
                None,
                &dummy_embedding(0.1 + i as f32 * 0.01),
                1.0,
            )
            .unwrap();
        }

        let include = globset::GlobSetBuilder::new()
            .add(globset::Glob::new("docs/**").unwrap())
            .build()
            .unwrap();
        let cpg = CompiledPathGlobs {
            include: Some(include),
            exclude: None,
        };
        let filters = SearchFilters {
            path_globs: Some(&cpg),
            ..Default::default()
        };

        // search_hybrid は FTS と vec を融合する。FTS 側にも path_globs フィルタが
        // 効いていれば notes/ は返らない。
        let hits = db
            .search_hybrid(
                "kibarashi_unique_keyword",
                &dummy_embedding(0.1),
                10,
                &filters,
                FusionParams::default(),
            )
            .unwrap();
        let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        assert!(paths.iter().all(|p| p.starts_with("docs/")));
        assert_eq!(paths.len(), 2, "docs/a.md と docs/b.md のみ通る");
    }

    #[test]
    fn test_filter_tags_applies_to_fts_branch() {
        // 同じく FTS branch の tags フィルタを直接検証。
        let db = db_with_384();
        let cases: &[(&str, &[&str])] = &[
            ("doc_with_rust.md", &["rust"]),
            ("doc_with_other.md", &["python"]),
        ];
        for (i, (p, tags)) in cases.iter().enumerate() {
            let tags_owned: Vec<String> = tags.iter().map(|s| s.to_string()).collect();
            let id = db
                .upsert_document(
                    p,
                    Some("t"),
                    None,
                    None,
                    None,
                    &tags_owned,
                    None,
                    &format!("h{i}"),
                    0,
                )
                .unwrap();
            db.insert_chunk(
                id,
                0,
                None,
                None,
                "kibarashi_unique_keyword body",
                None,
                &dummy_embedding(0.1 + i as f32 * 0.01),
                1.0,
            )
            .unwrap();
        }
        let any_pool: Vec<String> = vec!["rust".into()];
        let filters = SearchFilters {
            tags_any: &any_pool,
            ..Default::default()
        };
        let hits = db
            .search_hybrid(
                "kibarashi_unique_keyword",
                &dummy_embedding(0.1),
                10,
                &filters,
                FusionParams::default(),
            )
            .unwrap();
        let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths, vec!["doc_with_rust.md"]);
    }

    #[test]
    fn test_search_hit_has_match_spans_field_default_none() {
        // SearchResult から SearchHit に変換した直後は match_spans は None。
        // (具体的な計算は server レイヤで行う)
        let r = SearchResult {
            start_line: None,
            end_line: None,
            symbol_kind: None,
            score: 0.1,
            content: "abc".into(),
            heading: None,
            document_id: 0,
            path: "x.md".into(),
            title: None,
            topic: None,
            date: None,
            tags: vec![],
            context_text: None,
            table_rows: None,
        };
        let h: SearchHit = r.into();
        assert!(h.match_spans.is_none());
    }

    #[test]
    fn test_searchhit_does_not_serialize_context_text() {
        // context_text を持つ SearchResult を SearchHit に変換 → JSON に context が出ない
        let r = SearchResult {
            start_line: None,
            end_line: None,
            symbol_kind: None,
            score: 1.0,
            content: "body".to_string(),
            heading: Some("H".to_string()),
            document_id: 1,
            path: "a.md".to_string(),
            title: Some("T".to_string()),
            topic: None,
            date: None,
            tags: vec![],
            context_text: Some("T > H".to_string()),
            table_rows: None,
        };
        let hit: SearchHit = r.into();
        let json = serde_json::to_string(&hit).unwrap();
        assert!(
            !json.contains("context"),
            "context must not leak into SearchHit JSON: {json}"
        );
        assert!(!json.contains("T > H"));
    }

    /// Local helper: create a temp directory unique to this test process /
    /// invocation. Mirrors the pattern used in `tests/validate_cli.rs`
    /// (`tempfile` crate is intentionally avoided per project policy).
    struct TempPath {
        path: std::path::PathBuf,
    }

    impl Drop for TempPath {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn tempdir_for_test() -> TempPath {
        let p = crate::test_support::unique_temp_path("groove-test");
        std::fs::create_dir_all(&p).unwrap();
        TempPath { path: p }
    }

    #[test]
    fn test_ensure_chunk_level_column_idempotent() {
        let tmp = tempdir_for_test();
        let db_path = tmp.path.join("test.db");
        let db_path_str = db_path.to_str().expect("utf-8 path");
        // 新規作成 → ensure を 2 回呼ぶ (race / 重複呼びを模す)。
        // 1 回目は init で列が既に作られているので no-op、2 回目も no-op で成功。
        {
            let db = Database::open(db_path_str).expect("open");
            db.ensure_chunk_level_column().expect("first ensure");
            db.ensure_chunk_level_column().expect("idempotent ensure");
        }
        // 列が存在することを PRAGMA で確認 (db wrapper を経由せず直接 reopen)。
        let conn = rusqlite::Connection::open(&db_path).expect("re-open");
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(chunks)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert!(
            cols.iter().any(|c| c == "level"),
            "level column missing: {cols:?}"
        );
    }

    /// Roundtrip: a `level` value passed to `insert_chunk` lands in the
    /// `chunks.level` column verbatim. Guards against future refactors of the
    /// INSERT SQL silently dropping the bind. Re-opens the DB with a raw
    /// rusqlite connection so we exercise the on-disk row, not just the
    /// in-memory wrapper.
    #[test]
    fn test_insert_chunk_persists_level() {
        let tmp = tempdir_for_test();
        let db_path = tmp.path.join("test.db");
        let db_path_str = db_path.to_str().expect("utf-8 path");

        let chunk_id = {
            let db = Database::open(db_path_str).expect("open");
            // vec_chunks (sqlite-vec virtual table) is created lazily by
            // `verify_embedding_meta`. Without it the INSERT into vec_chunks
            // inside `insert_chunk` fails with "no such table".
            db.verify_embedding_meta("bge-small-en-v1.5", 384)
                .expect("verify_embedding_meta");
            let doc_id = db
                .upsert_document(
                    "notes/level.md",
                    Some("Level Test"),
                    None,
                    None,
                    None,
                    &[],
                    None,
                    "hash_level",
                    0,
                )
                .expect("upsert document");
            db.insert_chunk(
                doc_id,
                0,
                Some("Sec"),
                Some(2),
                "body",
                None,
                &dummy_embedding(0.1),
                1.0,
            )
            .expect("insert chunk")
        };

        // Re-open via raw rusqlite to confirm the value is on disk.
        let conn = rusqlite::Connection::open(&db_path).expect("re-open");
        let level: Option<i64> = conn
            .query_row(
                "SELECT level FROM chunks WHERE id = ?1",
                rusqlite::params![chunk_id],
                |row| row.get(0),
            )
            .expect("select level");
        assert_eq!(level, Some(2));
    }

    #[test]
    fn test_context_text_column_round_trip() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document(
                "notes/a.md",
                Some("T"),
                None,
                Some("notes"),
                None,
                &[],
                None,
                "h",
                0,
            )
            .unwrap();
        let emb = dummy_embedding(0.1);
        db.insert_chunk(
            doc_id,
            0,
            Some("H"),
            Some(2),
            "body",
            Some("T > H"),
            &emb,
            1.0,
        )
        .unwrap();
        let stored: Option<String> = db
            .conn
            .query_row(
                "SELECT context_text FROM chunks WHERE chunk_index = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored.as_deref(), Some("T > H"));
    }

    #[test]
    fn test_insert_chunk_context_none_stores_null() {
        let db = db_with_384();
        let doc_id = db
            .upsert_document("n/b.md", Some("T"), None, None, None, &[], None, "h", 0)
            .unwrap();
        let emb = dummy_embedding(0.2);
        db.insert_chunk(doc_id, 0, Some("H"), Some(2), "body", None, &emb, 1.0)
            .unwrap();
        let stored: Option<String> = db
            .conn
            .query_row(
                "SELECT context_text FROM chunks WHERE chunk_index = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(stored.is_none());
    }

    #[test]
    fn test_ensure_context_text_column_migrates_legacy_chunks() {
        // legacy DB (context_text 列なし) を模して、列を落としてから ensure を呼ぶ。
        let db = db_with_384();
        db.conn
            .execute_batch("DROP TABLE fts_chunks; DROP TABLE vec_chunks; DROP TABLE chunks;")
            .unwrap();
        // context_text 列を持たない古い chunks テーブルを再現
        db.conn
            .execute_batch(
                "CREATE TABLE chunks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    document_id INTEGER NOT NULL,
                    chunk_index INTEGER NOT NULL,
                    heading TEXT, level INTEGER, content TEXT NOT NULL,
                    token_count INTEGER, quality_score REAL NOT NULL DEFAULT 1.0
                );",
            )
            .unwrap();
        // 列が無いことを確認 → ensure 後は有る
        db.ensure_context_text_column().unwrap();
        let has: bool = db
            .conn
            .prepare("PRAGMA table_info(chunks)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .filter_map(Result::ok)
            .any(|n| n == "context_text");
        assert!(has, "context_text column must be added by migration");
        // 冪等: 2 回目は no-op
        db.ensure_context_text_column().unwrap();
    }

    // -- feature-51: documents.size_bytes ------------------------------------

    #[test]
    fn test_ensure_document_size_column_migrates_legacy_documents() {
        // legacy DB (size_bytes 列なし) を模して、列を落としてから ensure を呼ぶ。
        let db = db_with_384();
        db.conn
            .execute_batch(
                "DROP TABLE fts_chunks; DROP TABLE vec_chunks; DROP TABLE chunks; \
                 DROP TABLE documents;",
            )
            .unwrap();
        db.conn
            .execute_batch(
                "CREATE TABLE documents (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT UNIQUE NOT NULL,
                    title TEXT, topic TEXT, category TEXT, depth TEXT, tags TEXT,
                    date TEXT, content_hash TEXT NOT NULL, last_indexed TEXT NOT NULL
                );
                 INSERT INTO documents (path, content_hash, last_indexed)
                 VALUES ('legacy.md', 'h', '2026-01-01T00:00:00Z');",
            )
            .unwrap();

        db.ensure_document_size_column().unwrap();
        let has: bool = db
            .conn
            .prepare("PRAGMA table_info(documents)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .filter_map(Result::ok)
            .any(|n| n == "size_bytes");
        assert!(has, "size_bytes column must be added by migration");

        // The row that predates the column keeps NULL — "not recorded", which is
        // what the backfill and `doctor` both key off. Filling it with 0 here
        // would claim an empty file.
        let stored: Option<i64> = db
            .conn
            .query_row(
                "SELECT size_bytes FROM documents WHERE path = 'legacy.md'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(stored.is_none(), "a pre-existing row must stay unrecorded");

        // 冪等: 2 回目は no-op
        db.ensure_document_size_column().unwrap();
    }

    #[test]
    fn test_upsert_document_records_the_size_it_was_given() {
        let db = db_with_384();
        db.upsert_document("a.md", None, None, None, None, &[], None, "h1", 4096)
            .unwrap();
        let read = |db: &Database| -> Option<i64> {
            db.conn
                .query_row(
                    "SELECT size_bytes FROM documents WHERE path = 'a.md'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(read(&db), Some(4096));

        // The UPDATE branch has to carry it too, or an edit that shrinks a file
        // would leave the old size recorded next to the new hash.
        db.upsert_document("a.md", None, None, None, None, &[], None, "h2", 10)
            .unwrap();
        assert_eq!(read(&db), Some(10));

        // So does the frontmatter-only path, which is reached when the bytes
        // changed but the chunks did not.
        db.update_document_meta("a.md", None, None, None, None, &[], None, "h3", 77)
            .unwrap();
        assert_eq!(read(&db), Some(77));
    }

    /// `groove doctor` compares the three tables that must agree about a chunk,
    /// which needs an unconstrained scan of each. `fts_chunks` is already known
    /// to allow one (`backfill_fts` reads `SELECT rowid FROM fts_chunks`), but
    /// `vec_chunks` is a `vec0` virtual table, and some vector extensions only
    /// answer queries that carry a KNN or rowid constraint. Measured here
    /// rather than assumed, and kept so an upgrade that takes the capability
    /// away is a failing test rather than a broken subcommand.
    #[test]
    fn test_vec_chunks_answers_an_unconstrained_scan() {
        let db = db_with_384();
        let doc = db
            .upsert_document("a.md", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(doc, 0, None, None, "body", None, &vec![0.1; 384], 1.0)
            .unwrap();

        let count: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM vec_chunks", [], |r| r.get(0))
            .expect("vec_chunks must answer COUNT(*)");
        assert_eq!(count, 1);

        let ids: Vec<i64> = db
            .conn
            .prepare("SELECT chunk_id FROM vec_chunks")
            .expect("vec_chunks must answer an unconstrained SELECT")
            .query_map([], |r| r.get(0))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(
            ids.len(),
            1,
            "the scan must return the row, not just count it"
        );
    }

    /// codex P2 round 4: a file that grows past the index cap is *skipped*, and
    /// §4.2 keeps its row — so the recorded size stays the last one small
    /// enough to index while the file on disk is now one a read refuses. The
    /// backfill cannot fix that (the row is not NULL), so the size-cap path
    /// needs a write that overwrites.
    #[test]
    fn test_record_document_sizes_overwrites_a_stale_recorded_size() {
        let db = db_with_384();
        db.upsert_document("grown.md", None, None, None, None, &[], None, "h", 900)
            .unwrap();
        let size_of = |p: &str| -> Option<i64> {
            db.conn
                .query_row(
                    "SELECT size_bytes FROM documents WHERE path = ?1",
                    params![p],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(size_of("grown.md"), Some(900));

        // Overwriting is the whole point: a conditional write that only filled
        // unrecorded rows would skip exactly the row that is wrong.
        assert_eq!(
            db.record_document_sizes(&[("grown.md", 60_000_000)])
                .unwrap(),
            1
        );
        assert_eq!(size_of("grown.md"), Some(60_000_000));

        // And back the other way, which is the case round 5 found missing: a
        // file restored to what it was must stop being withheld.
        assert_eq!(db.record_document_sizes(&[("grown.md", 900)]).unwrap(), 1);
        assert_eq!(size_of("grown.md"), Some(900));

        // An unrecorded row is filled by the same call, so the migration needs
        // no separate conditional writer.
        db.upsert_document("legacy.md", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        db.conn
            .execute_batch("UPDATE documents SET size_bytes = NULL WHERE path = 'legacy.md'")
            .unwrap();
        assert_eq!(db.record_document_sizes(&[("legacy.md", 42)]).unwrap(), 1);
        assert_eq!(size_of("legacy.md"), Some(42));

        // A path with no row is not an error: the file may never have been
        // indexed at all.
        assert_eq!(db.record_document_sizes(&[("absent.md", 1)]).unwrap(), 0);
    }

    /// feature-52: the eval leakage scan matches each needle against **one
    /// indexed text field at a time**, so the reader hands out fields rather
    /// than any concatenation. Joining them here would let a needle straddle a
    /// seam — between two chunks, or between a heading and the body under it —
    /// and be reported as quoted when its halves sit nowhere near each other.
    ///
    /// The three fields are the three `fts_chunks` columns, and each carries
    /// text the other two do not: the Markdown parser strips the heading line
    /// out of `content` (and FTS weights headings *above* body text), while the
    /// breadcrumb in `context_text` begins with the document title, which is
    /// frontmatter or the filename — neither a heading nor body text.
    #[test]
    fn test_for_each_indexed_text_yields_heading_context_and_body_separately() {
        let db = db_with_384();
        // Inserted out of path order on purpose: the ordering below has to come
        // from the SQL, not from the insertion sequence.
        let second = db
            .upsert_document("b.md", None, None, None, None, &[], None, "hb", 0)
            .unwrap();
        let first = db
            .upsert_document("a.md", None, None, None, None, &[], None, "ha", 0)
            .unwrap();
        db.insert_chunk(
            second,
            0,
            None,
            None,
            "the tail of a quote",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();
        db.insert_chunk(
            first,
            1,
            None,
            None,
            "and its second half",
            None,
            &dummy_embedding(0.2),
            1.0,
        )
        .unwrap();
        db.insert_chunk(
            first,
            0,
            Some("A heading that is a question?"),
            Some(2),
            "the first half of a sentence",
            // The breadcrumb starts with the document title, which appears in
            // no other field.
            Some("A title that is also a question? > A heading that is a question?"),
            &dummy_embedding(0.3),
            1.0,
        )
        .unwrap();

        let mut seen: Vec<(String, String)> = Vec::new();
        db.for_each_indexed_text(|path, text| {
            seen.push((path.to_string(), text.to_string()));
        })
        .unwrap();

        assert_eq!(
            seen,
            vec![
                // Each field comes out on its own, never glued to another.
                (
                    "a.md".to_string(),
                    "A heading that is a question?".to_string()
                ),
                (
                    "a.md".to_string(),
                    "A title that is also a question? > A heading that is a question?".to_string()
                ),
                (
                    "a.md".to_string(),
                    "the first half of a sentence".to_string()
                ),
                ("a.md".to_string(), "and its second half".to_string()),
                ("b.md".to_string(), "the tail of a quote".to_string()),
            ]
        );
    }

    /// Companion to the above: passing `None` for `level` stores SQL NULL
    /// (this is the path used by .txt and frontmatter-only / pre-heading
    /// chunks, and also by every test fixture site that doesn't care).
    #[test]
    fn test_insert_chunk_persists_level_none_as_null() {
        let tmp = tempdir_for_test();
        let db_path = tmp.path.join("test.db");
        let db_path_str = db_path.to_str().expect("utf-8 path");

        let chunk_id = {
            let db = Database::open(db_path_str).expect("open");
            db.verify_embedding_meta("bge-small-en-v1.5", 384)
                .expect("verify_embedding_meta");
            let doc_id = db
                .upsert_document(
                    "notes/level-none.md",
                    None,
                    None,
                    None,
                    None,
                    &[],
                    None,
                    "hash_level_none",
                    0,
                )
                .expect("upsert document");
            db.insert_chunk(
                doc_id,
                0,
                None,
                None,
                "body",
                None,
                &dummy_embedding(0.2),
                1.0,
            )
            .expect("insert chunk")
        };

        let conn = rusqlite::Connection::open(&db_path).expect("re-open");
        let level: Option<i64> = conn
            .query_row(
                "SELECT level FROM chunks WHERE id = ?1",
                rusqlite::params![chunk_id],
                |row| row.get(0),
            )
            .expect("select level");
        assert_eq!(level, None);
    }

    #[test]
    fn test_rrf_topk_tie_break_score_desc_id_asc() {
        // 同じ score を持つ複数 chunk_id がある場合、id ASC で安定 sort される
        use std::collections::HashMap;
        let mut scores: HashMap<i64, f32> = HashMap::new();
        scores.insert(3, 0.5);
        scores.insert(1, 0.5);
        scores.insert(2, 0.7); // top
        scores.insert(5, 0.5);
        let mut rows: HashMap<i64, SearchResult> = HashMap::new();
        for &id in &[1, 2, 3, 5] {
            rows.insert(
                id,
                SearchResult {
                    start_line: None,
                    end_line: None,
                    symbol_kind: None,
                    score: 0.0,
                    content: format!("c{id}"),
                    heading: None,
                    document_id: 0,
                    path: format!("p{id}"),
                    title: None,
                    topic: None,
                    date: None,
                    tags: vec![],
                    context_text: None,
                    table_rows: None,
                },
            );
        }
        let result = rrf_topk(scores, rows, Some(10));
        let ids: Vec<i64> = result.iter().map(|(id, _)| *id).collect();
        // top: id=2 (0.7), 同 score 0.5 は id ASC = 1, 3, 5
        assert_eq!(ids, vec![2, 1, 3, 5]);
    }

    #[test]
    fn test_rrf_topk_no_truncation_when_limit_none() {
        use std::collections::HashMap;
        let mut scores: HashMap<i64, f32> = HashMap::new();
        for id in 1..=10 {
            scores.insert(id, 1.0 / id as f32);
        }
        let mut rows: HashMap<i64, SearchResult> = HashMap::new();
        for id in 1..=10 {
            rows.insert(
                id,
                SearchResult {
                    start_line: None,
                    end_line: None,
                    symbol_kind: None,
                    score: 0.0,
                    content: format!("c{id}"),
                    heading: None,
                    document_id: 0,
                    path: format!("p{id}"),
                    title: None,
                    topic: None,
                    date: None,
                    tags: vec![],
                    context_text: None,
                    table_rows: None,
                },
            );
        }
        let result = rrf_topk(scores, rows, None);
        assert_eq!(result.len(), 10, "limit=None should not truncate");
    }

    #[test]
    fn test_expanded_range_serializes_with_kind_tag() {
        let adj = ExpandedRange::Adjacent {
            from_index: 1,
            to_index: 3,
        };
        let json = serde_json::to_string(&adj).unwrap();
        assert!(
            json.contains(r#""kind":"adjacent""#),
            "kind tag missing: {json}"
        );
        assert!(json.contains(r#""from_index":1"#));
        assert!(json.contains(r#""to_index":3"#));
    }

    #[test]
    fn test_expanded_range_whole_document_serializes() {
        let wd = ExpandedRange::WholeDocument { total_chunks: 7 };
        let json = serde_json::to_string(&wd).unwrap();
        assert!(
            json.contains(r#""kind":"whole_document""#),
            "kind tag missing: {json}"
        );
        assert!(json.contains(r#""total_chunks":7"#));
    }

    #[test]
    fn test_search_hit_expanded_from_omitted_when_none() {
        let hit = SearchHit {
            start_line: None,
            end_line: None,
            symbol_kind: None,
            score: 1.0,
            path: "p".into(),
            title: None,
            heading: None,
            topic: None,
            date: None,
            tags: vec![],
            content: "c".into(),
            match_spans: None,
            expanded_from: None,
        };
        let json = serde_json::to_string(&hit).unwrap();
        assert!(
            !json.contains("expanded_from"),
            "None should omit field, got: {json}"
        );
    }

    #[test]
    fn test_token_count_saturates_at_i32_max() {
        // F-46 PR-2: 8 GiB+ content (現実には不発生だが defense-in-depth) で
        // 旧 (content.len() / 4) as i32 reinterpret cast は wrap、
        // 新 i32::try_from(...).unwrap_or(i32::MAX) は saturate。
        // production code は呼ばず、本 test は cast 挙動だけを直接 assert する
        // (F-29 / F-49 helper test と同じ pattern)。
        let huge_len: usize = i32::MAX as usize + 1;
        let result = i32::try_from(huge_len).unwrap_or(i32::MAX);
        assert_eq!(result, i32::MAX, "must saturate, not wrap");

        let normal_len: usize = 1024;
        let normal_result = i32::try_from(normal_len).unwrap_or(i32::MAX);
        assert_eq!(normal_result, 1024_i32);
    }

    proptest! {
        /// F-65: rrf_topk が任意 input に対して **score DESC + id ASC** の deterministic
        /// total order を返すことを fixation する。HashMap iteration の非決定性に依存
        /// しないことを保証 (invariant #1)。
        ///
        /// generator:
        /// - `entries`: `Vec<(i64, f32)>`、id は重複可だが HashMap で deduped、score は finite f32 のみ
        /// - `limit`: `Option<u32>`、None / Some(0..=200) を生成
        ///
        /// `partial_cmp` の NaN は `unwrap_or(Ordering::Equal)` で degraded されるが、本 test
        /// は finite f32 のみ generate するため NaN 道は踏まない (= 別 test corpus で扱う想定)。
        #[test]
        fn prop_rrf_topk_total_order_stable(
            entries in prop::collection::vec(
                (any::<i64>(), prop::num::f32::ANY.prop_filter("finite", |x| x.is_finite())),
                0..50,
            ),
            limit in prop::option::of(0u32..=200u32),
        ) {
            let scores: HashMap<i64, f32> = entries.iter().copied().collect();
            let rows: HashMap<i64, SearchResult> = scores.keys()
                .map(|&id| (id, dummy_search_result_for_id(id)))
                .collect();

            let result = rrf_topk(scores.clone(), rows, limit);

            // 1. score DESC + id ASC の total order を verify
            for window in result.windows(2) {
                let (a_id, a) = &window[0];
                let (b_id, b) = &window[1];
                let a_score = scores[a_id];
                let b_score = scores[b_id];
                prop_assert!(
                    a.score > b.score
                        || (a.score == b.score && a_id < b_id),
                    "ordering violated: ({}, {}) vs ({}, {}) scores=({}, {})",
                    a_id, a.score, b_id, b.score, a_score, b_score
                );
            }

            // 2. limit constraint
            if let Some(n) = limit {
                prop_assert!(result.len() <= n as usize);
            }

            // 3. result の score field が input score と一致 (rrf overwrite)
            for (id, r) in &result {
                prop_assert_eq!(r.score, scores[id]);
            }

            // 4. result の id 集合が input scores の **subset** (limit 適用後の任意の n 件)
            let result_ids: std::collections::HashSet<i64> = result.iter().map(|(id, _)| *id).collect();
            let scores_ids: std::collections::HashSet<i64> = scores.keys().copied().collect();
            prop_assert!(result_ids.is_subset(&scores_ids));
        }
    }

    // -----------------------------------------------------------------------
    // F-63: tags_parse_failures counter tests
    // -----------------------------------------------------------------------

    /// `tempfile` crate を避けるための file-internal temp dir helper
    /// (= CLAUDE.local.md 規約)。`std::env::temp_dir()` + PID + nanos で
    /// unique path を生成し、`Drop` で `remove_dir_all` cleanup する。
    struct F63TempDir {
        path: std::path::PathBuf,
    }

    impl F63TempDir {
        fn new(prefix: &str) -> Self {
            let path = crate::test_support::unique_temp_path(prefix);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for F63TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn test_parse_tags_failure_counter_increments_on_malformed_json() {
        let db = Database::open_in_memory().unwrap();
        // counter は初期 0
        assert_eq!(db.tags_parse_failure_count(), 0);

        // malformed JSON を直接 method に渡して increment を観測
        let _ = db.parse_tags_json_recording(Some("not-a-json".into()));
        assert_eq!(db.tags_parse_failure_count(), 1);

        // もう 1 件 malformed → 2
        let _ = db.parse_tags_json_recording(Some("{broken".into()));
        assert_eq!(db.tags_parse_failure_count(), 2);
    }

    #[test]
    fn test_parse_tags_failure_counter_zero_for_valid_json() {
        let db = Database::open_in_memory().unwrap();
        assert_eq!(db.tags_parse_failure_count(), 0);

        // valid JSON
        let v = db.parse_tags_json_recording(Some(r#"["mcp","rust"]"#.into()));
        assert_eq!(v, vec!["mcp".to_string(), "rust".to_string()]);
        assert_eq!(db.tags_parse_failure_count(), 0);

        // NULL (None) も failure ではない
        let v = db.parse_tags_json_recording(None);
        assert!(v.is_empty());
        assert_eq!(db.tags_parse_failure_count(), 0);

        // 空文字も failure ではない
        let v = db.parse_tags_json_recording(Some(String::new()));
        assert!(v.is_empty());
        assert_eq!(db.tags_parse_failure_count(), 0);
    }

    /// The counting wrapper adds counting and nothing else.
    ///
    /// Both readers of `documents.tags` -- search through the wrapper, `groove doctor`
    /// through the decoder alone -- have to agree about what the column says, or the two would
    /// classify different documents while looking at the same row (codex P1, round 1). Pinned
    /// by comparing the two on the shapes the column actually takes.
    #[test]
    fn the_counting_tag_reader_decodes_exactly_what_the_plain_one_does() {
        let db = Database::open_in_memory().unwrap();
        for raw in [
            None,
            Some(String::new()),
            Some(r#"["mcp","rust"]"#.to_string()),
            Some("[]".to_string()),
            Some("not-a-json".to_string()),
            Some("{broken".to_string()),
            // Valid JSON of the wrong shape: an object rather than an array of strings.
            Some(r#"{"a":1}"#.to_string()),
        ] {
            let plain = Database::decode_tags_json(raw.clone()).unwrap_or_default();
            let counted = db.parse_tags_json_recording(raw.clone());
            assert_eq!(counted, plain, "the two readers disagree about {raw:?}");
        }
    }

    #[test]
    fn test_parse_tags_failure_counter_persists_across_sessions() {
        let tmp = F63TempDir::new("groove-f63-persist");
        let db_path = tmp.path.join("kb.sqlite");
        let db_path_str = db_path.to_string_lossy().to_string();

        // session 1: counter を 5 に bump して drop (= flush)
        {
            let db = Database::open(&db_path_str).expect("open session 1");
            for _ in 0..5 {
                let _ = db.parse_tags_json_recording(Some("{malformed".into()));
            }
            assert_eq!(db.tags_parse_failure_count(), 5);
            // drop で index_meta に flush
        }

        // session 2: 再 open で前 session の値が復元される
        {
            let db = Database::open(&db_path_str).expect("open session 2");
            assert_eq!(
                db.tags_parse_failure_count(),
                5,
                "tags_parse_failures should be restored from index_meta after re-open"
            );

            // session 2 で +2 して合計 7
            let _ = db.parse_tags_json_recording(Some("[".into()));
            let _ = db.parse_tags_json_recording(Some("[".into()));
            assert_eq!(db.tags_parse_failure_count(), 7);
        }

        // session 3: 累計が伝播していること
        {
            let db = Database::open(&db_path_str).expect("open session 3");
            assert_eq!(db.tags_parse_failure_count(), 7);
        }
    }

    /// codex P2 regression catcher (PR #53): 同一 SQLite file を 2 つの `Database`
    /// instance が同時に open し、それぞれが独立に increment した場合、両 instance
    /// が drop された後の **再 open 値が両者の delta の和** であることを確認する。
    ///
    /// 旧設計 (= startup restore + `INSERT OR REPLACE` flush) では last-writer-wins で
    /// 後 drop した instance が前者の delta を上書きしていた。新設計 (= session-local
    /// delta + UPSERT atomic add) ではこれが起こらない。
    #[test]
    fn test_parse_tags_failure_counter_concurrent_instances_atomic_add() {
        let tmp = F63TempDir::new("groove-f63-concurrent");
        let db_path = tmp.path.join("kb.sqlite");
        let db_path_str = db_path.to_string_lossy().to_string();

        // pre-seed: index_meta に既存値 10 を持っている状態を simulate
        // (= 過去 session の累計が DB に残っている state を再現)
        {
            let db = Database::open(&db_path_str).expect("open seed");
            for _ in 0..10 {
                let _ = db.parse_tags_json_recording(Some("seed".into()));
            }
            assert_eq!(db.tags_parse_failure_count(), 10);
            // drop で 10 が `index_meta` に flush される
        }

        // 2 つの instance を同時に open し、独立に増分を持たせる
        let db_a = Database::open(&db_path_str).expect("open A");
        let db_b = Database::open(&db_path_str).expect("open B");

        // どちらも startup 値 10 を見ている
        assert_eq!(db_a.tags_parse_failure_count(), 10);
        assert_eq!(db_b.tags_parse_failure_count(), 10);

        // A: +3、B: +5 をそれぞれ独立に increment
        for _ in 0..3 {
            let _ = db_a.parse_tags_json_recording(Some("a".into()));
        }
        for _ in 0..5 {
            let _ = db_b.parse_tags_json_recording(Some("b".into()));
        }

        // それぞれ自セッションでは「永続 10 + 自 delta」を見る (= 他 instance の
        // delta は flush 前なので見えない、これは設計上の許容範囲)
        assert_eq!(db_a.tags_parse_failure_count(), 13);
        assert_eq!(db_b.tags_parse_failure_count(), 15);

        // 両者を drop (= 順序問わず両 delta が atomic add で flush される)
        drop(db_a);
        drop(db_b);

        // 再 open して累計を確認: 10 (seed) + 3 (A delta) + 5 (B delta) = 18
        // **これが旧設計では last-writer-wins で 13 or 15 にしかならなかった**
        let db_final = Database::open(&db_path_str).expect("open final");
        assert_eq!(
            db_final.tags_parse_failure_count(),
            18,
            "concurrent delta must be additively merged (no last-writer-wins)"
        );
    }

    // -- feature-46 PR-2 Task 2.2: FTS 3 列 migration ------------------------

    /// 旧 2 列 FTS schema の DB file を作る (v0.11.0 相当)。chunks に context_text
    /// 列はあり (PR-1 適用済み想定) だが FTS は 2 列 = PR-2 未適用状態を再現する。
    ///
    /// **brief からの逸脱 (main 承認済み)**: `PRAGMA journal_mode = WAL;` を明示的に
    /// 先行させる。groove が作成した DB は `Database::init()` が必ず最初に journal_mode
    /// を WAL へ切り替えて永続化するため、実運用では「一度でも groove が open した DB」
    /// は常に WAL 状態にある。ここで WAL を先に設定しないと `test_fts_migration_waits_out_concurrent_write_lock`
    /// が「migration の BEGIN IMMEDIATE 待機」ではなく「非 WAL→WAL の journal_mode 切替」
    /// で落ちてしまう (詳細は当該テストの NOTE を参照)。
    fn create_legacy_2col_fts_db(path: &str) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        conn.execute_batch(
            "CREATE TABLE index_meta (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE documents (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT UNIQUE NOT NULL,
                title TEXT, topic TEXT, category TEXT, depth TEXT, tags TEXT, date TEXT,
                content_hash TEXT NOT NULL, last_indexed TEXT NOT NULL);
             CREATE TABLE chunks (id INTEGER PRIMARY KEY AUTOINCREMENT, document_id INTEGER NOT NULL,
                chunk_index INTEGER NOT NULL, heading TEXT, level INTEGER, content TEXT NOT NULL,
                token_count INTEGER, quality_score REAL NOT NULL DEFAULT 1.0, context_text TEXT);
             CREATE VIRTUAL TABLE fts_chunks USING fts5(heading, content, content='',
                contentless_delete=1, tokenize=\"trigram remove_diacritics 1 case_sensitive 0\");
             INSERT INTO documents (path, title, content_hash, last_indexed)
                VALUES ('a.md', 'A', 'h', '2026-01-01T00:00:00Z');
             INSERT INTO chunks (document_id, chunk_index, heading, content, context_text)
                VALUES (1, 0, 'H', 'body text here', 'A > H');
             INSERT INTO fts_chunks (rowid, heading, content) VALUES (1, 'H', 'body text here');",
        )
        .unwrap();
    }

    /// db.conn (private field) から fts_chunks が context 列を持つか判定する test helper。
    fn fts_has_context_col(db: &Database) -> bool {
        db.conn
            .prepare("PRAGMA table_info(fts_chunks)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .filter_map(Result::ok)
            .any(|n| n == "context")
    }

    #[test]
    fn test_fts_migration_adds_context_column_and_repopulates() {
        let dir = TempDir::new("fts-migrate");
        let path = dir.path().join("k.db");
        let path_str = path.to_string_lossy().to_string();
        create_legacy_2col_fts_db(&path_str);
        // open → init が migration を走らせる
        let db = Database::open(&path_str).unwrap();
        assert!(
            fts_has_context_col(&db),
            "context column must exist after migration"
        );
        // repopulate: 既存 chunk が FTS に残っていること
        let cnt: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM fts_chunks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cnt, 1);
        // context 列に 'A > H' が index されていること (MATCH でヒット)
        let hit: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM fts_chunks WHERE fts_chunks MATCH 'context : \"A > H\"'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        assert!(hit >= 1, "context text must be searchable after repopulate");
    }

    #[test]
    fn test_fts_migration_idempotent_noop_second_open() {
        let dir = TempDir::new("fts-noop");
        let path = dir.path().join("k.db");
        let path_str = path.to_string_lossy().to_string();
        create_legacy_2col_fts_db(&path_str);
        let db1 = Database::open(&path_str).unwrap();
        assert!(fts_has_context_col(&db1));
        drop(db1);
        // 2 回目 open: table_info ガードで no-op (double-checked)
        let db2 = Database::open(&path_str).unwrap();
        assert!(fts_has_context_col(&db2));
    }

    #[test]
    fn test_fts_migration_waits_out_concurrent_write_lock() {
        // §10 確定 #4: mpsc 2 本で「holder が RESERVED lock 保持」→「opener が
        // open 試行」→「holder release」を決定的に順序付け。busy_timeout=30s 内の
        // 待機後に open が成功する (即 SQLITE_BUSY にならない) ことを検証。
        //
        // NOTE: holder は生 rusqlite::Connection + 手動 `BEGIN IMMEDIATE` で write
        // lock を握る (= migration の ensure_fts_context_column が実際に発行する
        // BEGIN IMMEDIATE との「同種ロック同士の競合」を厳密に再現するわけではない)。
        // 本テストが確かめているのは「busy_timeout を設定した接続が、他接続の write
        // lock 保持中でも待機して成功する」という busy_timeout 全般の待機動作であり、
        // migration の double-checked locking の正しさ自体は
        // test_fts_migration_idempotent_noop_second_open (再チェック no-op) で担保する。
        // 既知の隙間: 「lock 待機中に他プロセスが migration を完了し、lock 取得後の
        // 再チェックで no-op commit になる」真の競合 double-checked path は 3 テスト
        // (migrate / idempotent-noop / この lock-wait) のいずれも直接は再現していない。
        // 機能の正しさは逐次 no-op テスト + tx (DDL) の原子性で担保しており、この
        // 競合 path 専用の deterministic 再現は複雑さに見合わないと判断した。
        //
        // NOTE (fixture が WAL を事前設定する理由、実装中に発見): 非 WAL→WAL の
        // journal_mode 切替は SQLite 側で exclusive lock を要求し、busy_timeout /
        // busy handler を一切無視して即座に SQLITE_BUSY を返す。`create_legacy_2col_fts_db`
        // が journal_mode を明示せず rollback-journal のまま DB を作ると、opener の
        // `Database::open` が init() 冒頭の `PRAGMA journal_mode = WAL;` の時点で
        // (holder が RESERVED lock を保持している間) 即座に失敗し、本テストが本来
        // 検証したい `begin_immediate_tx` (BEGIN IMMEDIATE) の待機ロジックに到達すらしない。
        // groove が作成した DB は初回 open で WAL がファイルヘッダに永続化される
        // ("groove が一度でも open した DB は常に WAL" が実運用の不変条件) ため、
        // fixture 側で WAL を事前設定することが実運用条件に忠実な再現になる。次にこの
        // テストを触る人が同じ切り分けを繰り返さないための記録。
        let dir = TempDir::new("fts-lock");
        let path = dir.path().join("k.db");
        let path_str = path.to_string_lossy().to_string();
        create_legacy_2col_fts_db(&path_str);

        let (tx_locked, rx_locked) = std::sync::mpsc::channel::<()>();
        let (tx_release, rx_release) = std::sync::mpsc::channel::<()>();

        let holder_path = path_str.clone();
        let holder = std::thread::spawn(move || {
            let conn = rusqlite::Connection::open(&holder_path).unwrap();
            conn.busy_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            // RESERVED write lock を実際に取る (INSERT で write intent)
            conn.execute_batch(
                "BEGIN IMMEDIATE; INSERT INTO index_meta (key, value) VALUES ('lock_probe', '1');",
            )
            .unwrap();
            tx_locked.send(()).unwrap(); // ロック保持を通知
            rx_release.recv().unwrap(); // release 指示を待つ
            conn.execute_batch("COMMIT;").unwrap();
        });

        rx_locked.recv().unwrap(); // holder が write lock を取るまで待つ
        let opener_path = path_str.clone();
        let opener = std::thread::spawn(move || Database::open(&opener_path));
        // opener が migration の BEGIN IMMEDIATE で block するのを少し待ってから release。
        std::thread::sleep(std::time::Duration::from_millis(300));
        tx_release.send(()).unwrap();
        holder.join().unwrap();

        let db = opener
            .join()
            .unwrap()
            .expect("open must succeed after lock released within busy_timeout");
        assert!(
            fts_has_context_col(&db),
            "migration must complete after lock wait"
        );
    }

    #[test]
    fn test_fusion_params_default_matches_legacy_constants() {
        // feature-47: config 化前のコンパイル時定数 (RRF_K=60.0 /
        // FTS_BM25_HEADING=2.0 / CONTEXT=1.0 / CONTENT=1.0) と
        // FusionParams::default() が完全一致することを固定する。
        // この既定値がずれると PR-1 の behavior-invariant 前提が崩れる。
        let f = FusionParams::default();
        assert_eq!(f.rrf_k, 60.0);
        assert_eq!(f.bm25_heading_weight, 2.0);
        assert_eq!(f.bm25_context_weight, 1.0);
        assert_eq!(f.bm25_content_weight, 1.0);
        // Copy + PartialEq が derive されていること (db API で値渡しするため)
        let g = f;
        assert_eq!(f, g);
    }

    #[test]
    fn test_fuse_rrf_matches_legacy_rrf_topk() {
        // feature-47 D-5: 括り出した fuse_rrf が、旧 inline 実装
        // (RRF ループ + rrf_topk) と同一の (chunk_id, score) 列を返すこと。
        // rrf_topk は #[cfg(test)] の oracle として残してある。
        let vec_hits: Vec<(i64, SearchResult)> = [3_i64, 1, 7, 2]
            .iter()
            .map(|id| (*id, dummy_search_result_for_id(*id)))
            .collect();
        let fts_hits: Vec<(i64, SearchResult)> = [7_i64, 5, 1]
            .iter()
            .map(|id| (*id, dummy_search_result_for_id(*id)))
            .collect();

        for limit in [None, Some(1_u32), Some(3), Some(100)] {
            // 旧 inline 実装をその場で再現する (db.rs:1371-1383 と同形)。
            let mut scores: HashMap<i64, f32> = HashMap::new();
            let mut rows: HashMap<i64, SearchResult> = HashMap::new();
            for (rank, (chunk_id, row)) in vec_hits.clone().into_iter().enumerate() {
                *scores.entry(chunk_id).or_insert(0.0) += 1.0 / (60.0 + (rank as f32) + 1.0);
                rows.entry(chunk_id).or_insert(row);
            }
            for (rank, (chunk_id, row)) in fts_hits.clone().into_iter().enumerate() {
                *scores.entry(chunk_id).or_insert(0.0) += 1.0 / (60.0 + (rank as f32) + 1.0);
                rows.entry(chunk_id).or_insert(row);
            }
            let legacy = rrf_topk(scores, rows, limit);
            let fused = fuse_rrf(&vec_hits, &fts_hits, 60.0, limit);

            let legacy_pairs: Vec<(i64, f32)> =
                legacy.iter().map(|(id, r)| (*id, r.score)).collect();
            let fused_pairs: Vec<(i64, f32)> = fused.iter().map(|(id, r)| (*id, r.score)).collect();
            assert_eq!(
                legacy_pairs, fused_pairs,
                "fuse_rrf must match the legacy rrf_topk path for limit={limit:?}"
            );
            // row の対応も一致すること (両リスト掲載 id は vec 側の row を採る)
            let legacy_paths: Vec<String> = legacy.iter().map(|(_, r)| r.path.clone()).collect();
            let fused_paths: Vec<String> = fused.iter().map(|(_, r)| r.path.clone()).collect();
            assert_eq!(legacy_paths, fused_paths, "row selection must match");
        }
    }

    #[test]
    fn test_fuse_rrf_ids_is_rank_only() {
        // rrf_k を変えても vec/fts の rank list さえあれば融合できること
        // (= tune がメモリ内で rrf_k を掃ける前提)。
        let vec_ids = [10_i64, 20, 30];
        let fts_ids = [30_i64, 40];

        let k60 = fuse_rrf_ids(&vec_ids, &fts_ids, 60.0, None);
        let k5 = fuse_rrf_ids(&vec_ids, &fts_ids, 5.0, None);

        // 両リスト掲載の 30 (vec rank 2 / fts rank 0) は合意ボーナスで 1 位を取る。
        // k=60: 1/62 + 1/61 = 0.0325 vs vec 1 位 (10) の 1/61 = 0.0164
        // k=5:  1/8  + 1/6  = 0.2917 vs vec 1 位 (10) の 1/6  = 0.1667
        // どちらの k でも 30 が 1 位 = **順位は変わらないがスコアの絶対値は
        // 大きく変わる**。これが「rrf_k はメモリ内で掃ける」ことの根拠になる。
        assert_eq!(k60[0].0, 30, "consensus doc wins at k=60: {k60:?}");
        assert_eq!(k5[0].0, 30, "consensus doc still wins at k=5: {k5:?}");
        assert!(
            k5[0].1 > k60[0].1,
            "smaller k must produce larger reciprocal-rank scores: {k5:?} vs {k60:?}"
        );
        // limit truncate
        let truncated = fuse_rrf_ids(&vec_ids, &fts_ids, 60.0, Some(2));
        assert_eq!(truncated.len(), 2);
    }

    #[test]
    fn test_fts_bm25_weights_are_bound_and_effective() {
        // feature-47 D-4: bm25 重みを番号付き bind parameter (?3/?4/?5) で
        // 渡す経路が生きていること。heading にだけ語を置いた doc と content
        // にだけ置いた doc を作り、heading 重みを振ると順位が入れ替わる。
        let db = db_with_384();
        let doc_a = db
            .upsert_document("a.md", Some("A"), None, None, None, &[], None, "ha", 0)
            .unwrap();
        db.insert_chunk(
            doc_a,
            0,
            Some("zebrafish"),
            None,
            "filler body text about nothing in particular",
            None,
            &dummy_embedding(0.2),
            1.0,
        )
        .unwrap();
        let doc_b = db
            .upsert_document("b.md", Some("B"), None, None, None, &[], None, "hb", 0)
            .unwrap();
        db.insert_chunk(
            doc_b,
            0,
            Some("unrelated heading"),
            None,
            "zebrafish zebrafish zebrafish in the body",
            None,
            &dummy_embedding(0.8),
            1.0,
        )
        .unwrap();

        let heading_heavy = FusionParams {
            bm25_heading_weight: 8.0,
            bm25_content_weight: 0.5,
            ..FusionParams::default()
        };
        let content_heavy = FusionParams {
            bm25_heading_weight: 0.5,
            bm25_content_weight: 8.0,
            ..FusionParams::default()
        };

        let h = db
            .search_fts_candidates("zebrafish", 10, &SearchFilters::default(), heading_heavy)
            .unwrap();
        let c = db
            .search_fts_candidates("zebrafish", 10, &SearchFilters::default(), content_heavy)
            .unwrap();
        assert_eq!(h.len(), 2, "both docs must match the phrase");
        assert_eq!(c.len(), 2);
        assert_ne!(
            h[0].1.path, c[0].1.path,
            "heading-heavy and content-heavy weights must pick different top hits"
        );
    }

    /// Regression (full-audit 2026-07-26): over-fetch 後の `fetch_k` は
    /// sqlite-vec の KNN 上限 (4096) を超えてはならない。超えると
    /// "k value in knn query too large" の SQL error になる。
    /// 既定の `min_quality = 0.3` は `has_any()` を true にするため、
    /// released v0.13.0 では **`--limit 82` 以上の検索が全て失敗**していた
    /// (82 * FILTER_OVERFETCH_FACTOR(10) * 5 = 4100 > 4096)。
    #[test]
    fn test_vec_candidates_clamp_fetch_k_to_sqlite_vec_limit() {
        let db = db_with_384();
        let doc = db
            .upsert_document("a.md", Some("A"), None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(
            doc,
            0,
            None,
            None,
            "hello",
            None,
            &dummy_embedding(0.1),
            1.0,
        )
        .unwrap();

        // filter あり (min_quality > 0.0) で over-fetch を発動させ、
        // FILTER_OVERFETCH_CAP (10_000) まで膨らむ limit を渡す。
        let filters = SearchFilters {
            min_quality: 0.5,
            ..Default::default()
        };
        let hits = db
            .search_vec_candidates(&dummy_embedding(0.1), 100_000, &filters)
            .expect("fetch_k must be clamped below the sqlite-vec KNN limit");
        assert!(hits.len() <= VEC_KNN_MAX_K as usize);
    }

    #[test]
    fn test_fts_chunks_column_order_is_heading_context_content() {
        // feature-47 E-4: bm25(fts_chunks, ?3, ?4, ?5) の 3 引数は fts_chunks が
        // (heading, context, content) の 3 列であることに束縛されている。
        // FTS5 は重み個数のミスマッチを silent に処理する (不足は 1.0 補完 /
        // 過剰は無視) ので、init() の無条件 migration が保つこの不変条件を
        // 回帰テストで固定する。
        let db = db_with_384();
        let cols: Vec<String> = db
            .conn
            .prepare("PRAGMA table_info(fts_chunks)")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(
            cols,
            vec![
                "heading".to_string(),
                "context".to_string(),
                "content".to_string()
            ],
            "fts_chunks column order is load-bearing for the bm25 weight positions"
        );
    }

    // -----------------------------------------------------------------------
    // AU-71: corpus_snapshot
    // -----------------------------------------------------------------------

    /// Insert one document with one chunk. Returns the document id.
    fn doc_with_chunk(db: &Database, path: &str, content_hash: &str, chunk: &str) -> i64 {
        let id = db
            .upsert_document(
                path,
                Some("t"),
                None,
                None,
                None,
                &[],
                None,
                content_hash,
                0,
            )
            .unwrap();
        db.insert_chunk(id, 0, Some("H"), Some(1), chunk, None, &[0.0; 384], 1.0)
            .unwrap();
        id
    }

    /// The digest must be stable across repeated reads of one unchanged index.
    ///
    /// If it were not, every run would report "the corpus changed", which reads
    /// as noise and gets ignored — defeating the point of recording it. The
    /// row order therefore comes from SQL `ORDER BY`, not from whatever the
    /// query plan happens to produce.
    #[test]
    fn test_corpus_snapshot_is_stable_for_an_unchanged_index() {
        let db = db_with_384();
        doc_with_chunk(&db, "b.md", "hb", "beta text");
        doc_with_chunk(&db, "a.md", "ha", "alpha text");

        let first = db.corpus_snapshot().unwrap();
        let second = db.corpus_snapshot().unwrap();
        assert_eq!(first, second);
        assert_eq!(first.0, 2, "documents");
        assert_eq!(first.1, 2, "chunks");
    }

    /// The digest must follow the *indexed chunk*, not the source file hash.
    ///
    /// `documents.content_hash` hashes file bytes, so it cannot see a rebuild
    /// that parsed the same bytes differently (a changed `exclude_headings`,
    /// say). If the chunk count happens to match as well, a source-hash digest
    /// would call that "unchanged" while every chunk being searched had been
    /// replaced.
    #[test]
    fn test_corpus_snapshot_notices_chunk_text_changing_under_an_identical_source_hash() {
        let db = db_with_384();
        doc_with_chunk(&db, "a.md", "same-source-hash", "original chunk body");
        let before = db.corpus_snapshot().unwrap();

        // Same path, same content_hash, same chunk count — only the indexed
        // text differs, exactly as a re-parse under new settings would leave it.
        let db2 = db_with_384();
        doc_with_chunk(&db2, "a.md", "same-source-hash", "replaced chunk body");
        let after = db2.corpus_snapshot().unwrap();

        assert_eq!(
            (before.0, before.1),
            (after.0, after.1),
            "counts must match"
        );
        assert_ne!(before.2, after.2, "the digest must still notice");
    }

    /// Adjacent fields must not be able to trade characters across the join.
    #[test]
    fn test_corpus_snapshot_separates_adjacent_fields() {
        let a = db_with_384();
        doc_with_chunk(&a, "ab.md", "h", "cd");
        let b = db_with_384();
        doc_with_chunk(&b, "a.md", "h", "bcd");
        assert_ne!(
            a.corpus_snapshot().unwrap().2,
            b.corpus_snapshot().unwrap().2
        );
    }

    /// ...including when the indexed text itself contains the byte a
    /// separator-based framing would have used.
    ///
    /// NUL is a valid UTF-8 character, so a delimiter scheme stops being
    /// unambiguous the moment it appears in the data: with `\0` separators,
    /// `(heading "x", content "\0b")` and `(heading "x\0", content "b")` feed
    /// the hasher identical bytes, and two corpora holding different
    /// searchable text would report as unchanged. Length prefixes assume
    /// nothing about which bytes the data can hold.
    #[test]
    fn test_corpus_snapshot_frames_fields_even_when_text_contains_nul() {
        let nul = '\u{0}';
        let a = db_with_384();
        let id_a = a
            .upsert_document("a.md", Some("t"), None, None, None, &[], None, "h", 0)
            .unwrap();
        a.insert_chunk(
            id_a,
            0,
            Some("x"),
            Some(1),
            &format!("{nul}b"),
            None,
            &[0.0; 384],
            1.0,
        )
        .unwrap();

        let b = db_with_384();
        let id_b = b
            .upsert_document("a.md", Some("t"), None, None, None, &[], None, "h", 0)
            .unwrap();
        b.insert_chunk(
            id_b,
            0,
            Some(&format!("x{nul}")),
            Some(1),
            "b",
            None,
            &[0.0; 384],
            1.0,
        )
        .unwrap();

        // Guard the guard: if SQLite had truncated at the NUL, both rows would
        // be identical and the real assertion would pass for the wrong reason.
        let read = |db: &Database| -> String {
            db.conn
                .query_row("SELECT heading, content FROM chunks", [], |r| {
                    Ok(format!(
                        "{:?}|{:?}",
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, String>(1)?
                    ))
                })
                .unwrap()
        };
        assert_ne!(
            read(&a),
            read(&b),
            "the DB must have kept both NUL placements for this test to mean anything"
        );

        assert_ne!(
            a.corpus_snapshot().unwrap().2,
            b.corpus_snapshot().unwrap().2
        );
    }

    /// A missing heading and an empty heading are different indexed states, and
    /// the digest must not collapse them.
    ///
    /// They are also observably different downstream: `eval::is_hit` scores
    /// `(Some(_), None)` as a miss but `(Some(""), Some(""))` as a hit, so a
    /// golden entry with an empty heading changes recall across this edit while
    /// counts, content and context all hold. Collapsing the two with
    /// `unwrap_or("")` would leave `corpus_changed` false for a change that
    /// moved the numbers.
    #[test]
    fn test_corpus_snapshot_distinguishes_a_missing_heading_from_an_empty_one() {
        let a = db_with_384();
        let id_a = a
            .upsert_document("a.md", Some("t"), None, None, None, &[], None, "h", 0)
            .unwrap();
        a.insert_chunk(id_a, 0, None, Some(1), "body", None, &[0.0; 384], 1.0)
            .unwrap();

        let b = db_with_384();
        let id_b = b
            .upsert_document("a.md", Some("t"), None, None, None, &[], None, "h", 0)
            .unwrap();
        b.insert_chunk(id_b, 0, Some(""), Some(1), "body", None, &[0.0; 384], 1.0)
            .unwrap();

        let (sa, sb) = (a.corpus_snapshot().unwrap(), b.corpus_snapshot().unwrap());
        assert_eq!((sa.0, sa.1), (sb.0, sb.1), "counts are identical by design");
        assert_ne!(sa.2, sb.2, "the digest must still tell them apart");
    }

    /// `corpus_snapshot` must join a caller-held transaction rather than open
    /// its own.
    ///
    /// `eval::run` pins the whole evaluation — every search plus this read — to
    /// one snapshot, so that the numbers and the index they are recorded
    /// against cannot come from different commits while a watcher indexes
    /// alongside. SQLite has no true nested transaction, so a `corpus_snapshot`
    /// that always opened one would either error or silently end the caller's,
    /// releasing the very snapshot being held.
    /// (BU-18) The repair itself. `mem::forget` reproduces the state a failed
    /// `Drop`-time `ROLLBACK` leaves: the handle is gone, the transaction is
    /// not. Every `&self` write from here on would join it, and nobody would
    /// ever commit it.
    #[test]
    fn a_transaction_left_open_is_rolled_back_and_the_check_is_idempotent() {
        let db = db_with_384();
        assert!(
            !db.rollback_if_transaction_open().unwrap(),
            "a healthy connection has nothing to roll back"
        );

        std::mem::forget(db.begin_transaction().unwrap());
        assert!(
            !db.conn.is_autocommit(),
            "precondition: the transaction outlived its handle"
        );

        assert!(
            db.rollback_if_transaction_open().unwrap(),
            "the open transaction must be reported as rolled back"
        );
        assert!(
            db.conn.is_autocommit(),
            "the connection must be usable again"
        );
        assert!(
            !db.rollback_if_transaction_open().unwrap(),
            "calling it twice must not report a second rollback"
        );
    }

    /// (BU-18) The repair through the path production takes: a thread panics
    /// while holding the lock, and the next lock acquisition has to give back a
    /// connection that is not stuck inside someone else's transaction.
    #[test]
    fn recovering_a_poisoned_db_lock_also_closes_the_transaction() {
        let shared = std::sync::Arc::new(std::sync::Mutex::new(db_with_384()));

        let handle = {
            let shared = std::sync::Arc::clone(&shared);
            std::thread::spawn(move || {
                let db = shared.lock().unwrap();
                // The transaction survives the unwind here for the same reason
                // a failed Drop-time ROLLBACK would leave it open.
                std::mem::forget(db.begin_transaction().unwrap());
                panic!("panicking with a transaction open");
            })
        };
        assert!(handle.join().is_err(), "the thread was supposed to panic");
        assert!(shared.is_poisoned());

        let db = crate::poison::recover_db(shared.lock());
        assert!(
            db.conn.is_autocommit(),
            "recovering the lock must not hand back a connection whose next \
             write disappears into an abandoned transaction"
        );
    }

    #[test]
    fn test_corpus_snapshot_joins_a_caller_held_transaction() {
        let db = db_with_384();
        doc_with_chunk(&db, "a.md", "h", "body");

        let tx = db.begin_transaction().unwrap();
        assert!(!db.conn.is_autocommit(), "the caller's tx must be open");

        let snapshot = db.corpus_snapshot().unwrap();
        assert_eq!(snapshot.0, 1);

        // Still inside the caller's transaction: the snapshot the caller is
        // holding must survive the call.
        assert!(
            !db.conn.is_autocommit(),
            "corpus_snapshot must not end the caller's transaction"
        );
        tx.rollback().unwrap();
        assert!(db.conn.is_autocommit());

        // ...and it still works standalone, where it opens its own.
        assert_eq!(db.corpus_snapshot().unwrap(), snapshot);
    }

    /// Statements `search_hybrid` issues over `chunks` rows asking for `limit`
    /// results, **excluding SQLite's own**.
    ///
    /// The `--` filter is the one `bu03_or_expansion_issues_one_statement`
    /// already established: FTS5 writes its internal subqueries with that
    /// prefix, so what is left is what this codebase asked for. `TRACED_SQL`
    /// and `record_traced_sql` are that test's too — a second sink here would
    /// be a second implementation of the same measurement.
    ///
    /// Seeding happens before the hook goes on: what is counted is the search.
    fn groove_statements_for_search(chunks: i32, limit: u32) -> usize {
        let mut db = db_with_384();
        let doc_id = db
            .upsert_document("m.md", Some("m"), None, None, None, &[], None, "h", 0)
            .unwrap();
        for i in 0..chunks {
            db.insert_chunk(
                doc_id,
                i,
                Some("heading"),
                None,
                &format!("retrieval quality notes, section {i}, with enough words to index"),
                None,
                &dummy_embedding(0.5),
                1.0,
            )
            .unwrap();
        }

        TRACED_SQL.with(|v| v.borrow_mut().clear());
        db.conn
            .trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
                Some(record_traced_sql),
            )
            .unwrap();
        let hits = db
            .search_hybrid(
                "retrieval quality",
                &dummy_embedding(0.5),
                limit,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        db.conn
            .trace_v2(
                rusqlite::trace::TraceEventCodes::empty(),
                None::<fn(rusqlite::trace::TraceEvent<'_>)>,
            )
            .unwrap();

        assert!(
            !hits.is_empty(),
            "the corpus has to answer the query, or this counts the statements \
             of a search that found nothing"
        );
        TRACED_SQL.with(|v| {
            v.borrow()
                .iter()
                .filter(|sql| !sql.trim_start().starts_with("--"))
                .count()
        })
    }

    /// A hybrid search issues **two** statements, whatever it is asked and
    /// whatever it is asked of.
    ///
    /// One for the vector leg and one for the full-text leg; the fusion is
    /// arithmetic in Rust over what those two returned. Measured at every
    /// combination below: 2, every time.
    ///
    /// **This is the count-based gate the audit asked for, and it is the shape
    /// timing cannot have.** The suite's only other performance guard,
    /// `bu03_or_expansion_stays_within_a_small_multiple_of_a_single_phrase`,
    /// compares wall-clock as a ratio — right for what it guards, but
    /// `#[ignore]`d because timing on a shared runner is noise, so it runs
    /// once a night and its threshold has to be loose enough to survive that
    /// runner. This costs milliseconds, is identical on every machine, and
    /// runs on every pull request.
    ///
    /// What it catches is the failure timing notices last: a query issued per
    /// candidate, per result, or per document. Any of those reads as `2 + n`
    /// here on the first run, at a corpus small enough that a stopwatch would
    /// show nothing. Measured rather than assumed: one `query_row` per returned
    /// hit, added to the helper above between the two `trace_v2` calls, makes
    /// the first pair `(50, 1)` fail at 3.
    ///
    /// **Between** the two, because that is the mistake to make here — the same
    /// loop placed after the hook is turned off runs, costs the same, and is
    /// counted zero times.
    ///
    /// **Both axes are pinned, and the corpus one only counts because the
    /// filter is there.** Counting every traced statement instead gives 175 at
    /// 50 chunks and 769 at 500 — FTS5 reading `fts_chunks_docsize` once per
    /// row it scores for bm25, which SQLite issues and this project neither
    /// wrote nor wants to change. A gate over the unfiltered count would have
    /// been red the day it landed.
    ///
    /// An exact number rather than a bound: a third statement is a design
    /// change, and whoever makes it should say so here rather than find a
    /// threshold already wide enough to hide it.
    ///
    /// (kuriya 1327) **Two is the count of a search without a filter and without an
    /// excluded term**, which is what the loop below asks for. `min_quality` alone keeps
    /// it ([`a_min_quality_search_still_issues_two_statements`]). A filter that picks
    /// documents ([`SearchFilters::has_scope`]) adds three, whatever the corpus holds:
    /// `BEGIN`, one read of the documents and `COMMIT`, counted in
    /// [`a_scoped_hybrid_search_reads_one_snapshot`]. A field filter and an excluded term
    /// add statements of their own, which neither test counts.
    #[test]
    fn a_hybrid_search_issues_two_statements_whatever_it_is_asked() {
        /// One vector query, one full-text query.
        const LEGS: usize = 2;

        for (chunks, limit) in [(50, 1u32), (50, 10), (200, 1), (200, 10), (500, 10)] {
            let n = groove_statements_for_search(chunks, limit);
            assert_eq!(
                n, LEGS,
                "a search over {chunks} chunks for {limit} result(s) issued {n} \
                 statements, not {LEGS}; a hybrid search reads each leg once \
                 and fuses in Rust, so anything beyond that is work done per \
                 candidate, per result or per document"
            );
        }
    }

    // ---- issue #253: a database file that is not a database ----

    /// A directory that outlives one [`Database`], so the file can be closed,
    /// damaged and reopened; [`crate::doctor`] keeps the same shape.
    struct CorruptDir(std::path::PathBuf);
    impl CorruptDir {
        fn new(prefix: &str) -> Self {
            let p = crate::test_support::unique_temp_path(&format!("groove-corrupt-{prefix}"));
            std::fs::create_dir_all(&p).expect("create temp dir");
            Self(p)
        }
        fn db(&self) -> String {
            self.0.join(".groove.db").to_string_lossy().into_owned()
        }
    }
    impl Drop for CorruptDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `expect_err` needs the `Ok` type to be `Debug`, and [`Database`] is not.
    fn open_error(path: &str, why: &str) -> anyhow::Error {
        match Database::open(path) {
            Ok(_) => panic!("{why}"),
            Err(e) => e,
        }
    }

    /// The issue's own reproduction: a file whose first bytes are not the
    /// SQLite header. `Connection::open` does not read the header, so the
    /// failure only surfaces on the first statement [`Database::init`] runs.
    #[test]
    fn opening_a_file_that_is_not_a_database_names_the_file_and_the_remedy() {
        let dir = CorruptDir::new("notadb");
        std::fs::write(dir.db(), b"not a sqlite database").expect("write garbage");

        let err = open_error(&dir.db(), "garbage must not open");
        let corrupt = err.downcast_ref::<CorruptDatabase>().unwrap_or_else(|| {
            panic!("the error must be typed so `--force` can act on it: {err:#}")
        });
        let text = corrupt.to_string();
        assert!(
            text.contains(&dir.db()),
            "the path is the half a user cannot guess: {text}"
        );
        assert!(
            text.contains("groove index"),
            "the remedy names the command: {text}"
        );
        assert!(
            text.contains("--force"),
            "and the flag that replaces the file: {text}"
        );
        assert!(
            !text.contains('\n'),
            "doctor prints it with {{:#}} on one line: {text}"
        );
        assert!(text.is_ascii(), "diagnostics stay ASCII: {text}");
        // The failed attempt must not have replaced anything on its own.
        assert_eq!(
            std::fs::read(dir.db()).expect("read back"),
            b"not a sqlite database"
        );
    }

    #[test]
    fn open_or_replace_corrupt_leaves_a_healthy_database_alone() {
        let dir = CorruptDir::new("healthy");
        {
            let db = Database::open(&dir.db()).expect("create");
            db.verify_embedding_meta("bge-small-en-v1.5", 384)
                .expect("meta");
            db.upsert_document("a.md", Some("A"), None, None, None, &[], None, "h", 1)
                .expect("upsert");
        }
        let (db, replaced) = Database::open_or_replace_corrupt(&dir.db()).expect("reopen");
        assert!(!replaced, "a database that opens is never replaced");
        assert_eq!(db.document_count().expect("count"), 1, "its rows survive");
    }

    /// `-wal` / `-shm` go with the file: a stale WAL beside a fresh database
    /// is exactly the kind of leftover a killed process leaves behind.
    #[test]
    fn open_or_replace_corrupt_replaces_the_file_and_its_sidecars() {
        let dir = CorruptDir::new("replace");
        let db_path = dir.db();
        std::fs::write(&db_path, b"not a sqlite database").expect("write garbage");
        std::fs::write(format!("{db_path}-wal"), b"stale wal").expect("write wal");
        std::fs::write(format!("{db_path}-shm"), b"stale shm").expect("write shm");

        let (db, replaced) = Database::open_or_replace_corrupt(&db_path).expect("replace and open");
        assert!(
            replaced,
            "garbage is replaced, and the caller is told so it can warn"
        );
        assert_eq!(
            db.document_count().expect("count"),
            0,
            "the replacement starts empty"
        );
        drop(db);
        assert_ne!(
            std::fs::read(&db_path).expect("read back"),
            b"not a sqlite database",
            "the garbage is gone from disk"
        );
        for side in ["-wal", "-shm"] {
            let p = format!("{db_path}{side}");
            if let Ok(bytes) = std::fs::read(&p) {
                assert_ne!(bytes, b"stale wal", "{p} must not be the stale sidecar");
                assert_ne!(bytes, b"stale shm", "{p} must not be the stale sidecar");
            }
        }
    }

    /// A sidecar that cannot be removed stops the removal with the database
    /// still on disk (codex P2 on #284). A directory where `-wal` should be
    /// is the portable way to make `remove_file` fail: a locked file would
    /// need a second process on Windows and nothing at all on Linux. The
    /// helper is called directly because SQLite on unix trips over that
    /// directory before it ever reads the header (see [`remove_database_files`]
    /// in this module) -- the round-1 version of this test went through the
    /// open and was green only on Windows.
    #[test]
    fn a_sidecar_that_cannot_be_removed_leaves_the_database_on_disk() {
        let dir = CorruptDir::new("stuck-sidecar");
        let db_path = dir.db();
        std::fs::write(&db_path, b"not a sqlite database").expect("write garbage");
        std::fs::create_dir_all(format!("{db_path}-wal")).expect("mkdir where -wal goes");

        let err = remove_database_files(&db_path).expect_err("a sidecar that will not go");
        assert!(
            format!("{err:#}").contains("-wal"),
            "the file that stopped it is named: {err:#}"
        );
        assert_eq!(
            std::fs::read(&db_path).expect("read back"),
            b"not a sqlite database",
            "the database is not deleted before its sidecars are gone"
        );
    }

    /// The `-shm` goes before the `-wal` (codex P2 on #284, round 2): when
    /// it is the one that will not go, the WAL and the database are both
    /// still on disk.
    #[test]
    fn a_stuck_shm_leaves_the_wal_and_the_database_on_disk() {
        let dir = CorruptDir::new("stuck-shm");
        let db_path = dir.db();
        std::fs::write(&db_path, b"not a sqlite database").expect("write garbage");
        std::fs::write(format!("{db_path}-wal"), b"stale wal").expect("write wal");
        std::fs::create_dir_all(format!("{db_path}-shm")).expect("mkdir where -shm goes");

        let err = remove_database_files(&db_path).expect_err("a sidecar that will not go");
        assert!(
            format!("{err:#}").contains("-shm"),
            "the file that stopped it is named: {err:#}"
        );
        assert_eq!(
            std::fs::read(format!("{db_path}-wal")).expect("read wal back"),
            b"stale wal",
            "the WAL is not deleted before the shm is gone"
        );
        assert_eq!(
            std::fs::read(&db_path).expect("read back"),
            b"not a sqlite database",
            "nor is the database"
        );
    }

    /// Two `--force` runs on one corrupt file (codex P2 on #284, round 3):
    /// the second finds the first's lock and stops, naming it, with the file
    /// untouched. Simulated by holding the lock from the test.
    #[test]
    fn a_second_force_run_stops_at_the_lock_and_deletes_nothing() {
        let dir = CorruptDir::new("locked");
        let db_path = dir.db();
        std::fs::write(&db_path, b"not a sqlite database").expect("write garbage");
        let held = ReplaceLock::acquire(&db_path).expect("the first run takes the lock");

        let err = match Database::open_or_replace_corrupt(&db_path) {
            Ok(_) => panic!("a held lock must stop the second run"),
            Err(e) => e,
        };
        assert!(
            format!("{err:#}").contains(".replace-lock"),
            "the lock is named so a stale one can be found: {err:#}"
        );
        assert_eq!(
            std::fs::read(&db_path).expect("read back"),
            b"not a sqlite database",
            "the second run deleted nothing"
        );
        drop(held);
        assert!(
            !std::path::Path::new(&format!("{db_path}.replace-lock")).exists(),
            "the lock goes with its holder"
        );
    }

    /// A run that reaches the lock after another run has replaced the file
    /// opens the replacement rather than deleting it, and leaves no lock
    /// behind. Simulated by the healthy file itself: what the look under the
    /// lock sees is the same either way.
    #[test]
    fn a_replacement_that_appeared_before_the_lock_is_kept() {
        let dir = CorruptDir::new("relooked");
        {
            let db = Database::open(&dir.db()).expect("another run's replacement");
            db.verify_embedding_meta("bge-small-en-v1.5", 384)
                .expect("meta");
            db.upsert_document("a.md", Some("A"), None, None, None, &[], None, "h", 1)
                .expect("upsert");
        }
        let (db, replaced) = Database::open_or_replace_corrupt(&dir.db()).expect("open");
        assert!(!replaced, "nothing to replace");
        assert_eq!(db.document_count().expect("count"), 1, "its rows survive");
        assert!(
            !std::path::Path::new(&format!("{}.replace-lock", dir.db())).exists(),
            "no lock is left behind"
        );
    }

    /// The composed path, asserted only as far as every platform agrees: with
    /// a directory where `-wal` should be, Windows reads the header first and
    /// reports corruption, unix opens the WAL first and reports "cannot open".
    /// Either way [`Database::open_or_replace_corrupt`] must fail and the database must
    /// still be there -- which of the two errors it was is not the contract.
    #[test]
    fn a_directory_where_a_sidecar_goes_never_costs_the_database() {
        let dir = CorruptDir::new("stuck-composed");
        let db_path = dir.db();
        std::fs::write(&db_path, b"not a sqlite database").expect("write garbage");
        std::fs::create_dir_all(format!("{db_path}-wal")).expect("mkdir where -wal goes");

        assert!(
            Database::open_or_replace_corrupt(&db_path).is_err(),
            "a sidecar that will not go must stop the replacement"
        );
        assert_eq!(
            std::fs::read(&db_path).expect("read back"),
            b"not a sqlite database",
            "the database is not deleted"
        );
    }

    /// Any other failure inside [`Database::init`] is not corruption and must not be
    /// reported as such -- `--force` deleting a file over an unrelated error
    /// would be worse than the bug being fixed.
    #[test]
    fn a_directory_in_place_of_the_database_is_not_reported_as_corrupt() {
        let dir = CorruptDir::new("isdir");
        std::fs::create_dir_all(dir.db()).expect("mkdir where the db goes");

        let err = open_error(&dir.db(), "a directory cannot be opened");
        assert!(
            err.downcast_ref::<CorruptDatabase>().is_none(),
            "not corruption: {err:#}"
        );
        assert!(
            format!("{err:#}").contains(&dir.db()),
            "but the path is still named: {err:#}"
        );
        let err = match Database::open_or_replace_corrupt(&dir.db()) {
            Ok(_) => panic!("still refused"),
            Err(e) => e,
        };
        assert!(
            err.downcast_ref::<CorruptDatabase>().is_none(),
            "and never replaced: {err:#}"
        );
        assert!(
            dir.0.join(".groove.db").is_dir(),
            "the directory is untouched"
        );
    }

    /// feature-62: the docx heading generation is a key of its own beside the frontmatter
    /// one (J7), and writing one leaves the other alone.
    #[test]
    fn docx_heading_policy_round_trips_beside_the_frontmatter_policy() {
        let db = db_with_384();
        assert_eq!(db.read_docx_heading_policy().unwrap(), None);
        db.write_frontmatter_policy("tag-unparsed").unwrap();
        db.write_docx_heading_policy("styles-name-basedon").unwrap();
        assert_eq!(
            db.read_docx_heading_policy().unwrap().as_deref(),
            Some("styles-name-basedon")
        );
        assert_eq!(
            db.read_frontmatter_policy().unwrap().as_deref(),
            Some("tag-unparsed")
        );
        db.write_docx_heading_policy("next").unwrap();
        assert_eq!(
            db.read_docx_heading_policy().unwrap().as_deref(),
            Some("next")
        );
    }

    /// feature-63: the docx section generation is a key of its own beside the heading one,
    /// and writing either leaves the other alone.
    #[test]
    fn docx_section_policy_round_trips_beside_the_heading_policy() {
        let db = db_with_384();
        assert_eq!(db.read_docx_section_policy().unwrap(), None);
        db.write_docx_heading_policy("styles-name-basedon").unwrap();
        db.write_docx_section_policy("fold-empty-headings").unwrap();
        assert_eq!(
            db.read_docx_section_policy().unwrap().as_deref(),
            Some("fold-empty-headings")
        );
        assert_eq!(
            db.read_docx_heading_policy().unwrap().as_deref(),
            Some("styles-name-basedon")
        );
        db.write_docx_section_policy("next").unwrap();
        assert_eq!(
            db.read_docx_section_policy().unwrap().as_deref(),
            Some("next")
        );
        assert_eq!(
            db.read_docx_heading_policy().unwrap().as_deref(),
            Some("styles-name-basedon")
        );
    }

    /// feature-64 M1 (AC23): the docx table generation is a key of its own beside the heading,
    /// section and frontmatter ones, and writing it leaves them alone.
    #[test]
    fn docx_table_policy_round_trips_beside_the_other_docx_policies() {
        let db = db_with_384();
        assert_eq!(db.read_docx_table_policy().unwrap(), None);
        db.write_frontmatter_policy("tag-unparsed").unwrap();
        db.write_docx_heading_policy("styles-name-basedon").unwrap();
        db.write_docx_section_policy("fold-empty-headings").unwrap();
        db.write_docx_table_policy("tab-joined-rows").unwrap();
        assert_eq!(
            db.read_docx_table_policy().unwrap().as_deref(),
            Some("tab-joined-rows")
        );
        db.write_docx_table_policy("next").unwrap();
        assert_eq!(
            db.read_docx_table_policy().unwrap().as_deref(),
            Some("next")
        );
        assert_eq!(
            db.read_docx_section_policy().unwrap().as_deref(),
            Some("fold-empty-headings")
        );
        assert_eq!(
            db.read_docx_heading_policy().unwrap().as_deref(),
            Some("styles-name-basedon")
        );
        assert_eq!(
            db.read_frontmatter_policy().unwrap().as_deref(),
            Some("tag-unparsed")
        );
    }

    /// feature-65 M1 (AC24): the pptx generation is a key of its own beside the docx and
    /// frontmatter ones, and writing it leaves them alone.
    #[test]
    fn pptx_table_break_policy_round_trips_beside_the_docx_policies() {
        let db = db_with_384();
        assert_eq!(db.read_pptx_table_break_policy().unwrap(), None);
        db.write_frontmatter_policy("tag-unparsed").unwrap();
        db.write_docx_heading_policy("styles-name-basedon").unwrap();
        db.write_docx_section_policy("fold-empty-headings").unwrap();
        db.write_docx_table_policy("tab-joined-rows").unwrap();
        db.write_pptx_table_break_policy("tab-joined-rows-kept-breaks")
            .unwrap();
        assert_eq!(
            db.read_pptx_table_break_policy().unwrap().as_deref(),
            Some("tab-joined-rows-kept-breaks")
        );
        db.write_pptx_table_break_policy("next").unwrap();
        assert_eq!(
            db.read_pptx_table_break_policy().unwrap().as_deref(),
            Some("next")
        );
        assert_eq!(
            db.read_docx_table_policy().unwrap().as_deref(),
            Some("tab-joined-rows")
        );
        assert_eq!(
            db.read_docx_section_policy().unwrap().as_deref(),
            Some("fold-empty-headings")
        );
        assert_eq!(
            db.read_docx_heading_policy().unwrap().as_deref(),
            Some("styles-name-basedon")
        );
        assert_eq!(
            db.read_frontmatter_policy().unwrap().as_deref(),
            Some("tag-unparsed")
        );
    }

    /// feature-62: overwriting the content hash touches the named rows' hash and nothing
    /// else -- not the chunks, not another row -- and a path without a row is skipped.
    #[test]
    fn overwrite_content_hash_touches_only_the_named_rows_and_their_hash() {
        let db = db_with_384();
        let a = db
            .upsert_document(
                "a.docx",
                Some("A"),
                None,
                None,
                None,
                &[],
                None,
                "hash-a",
                10,
            )
            .unwrap();
        db.insert_chunk(
            a,
            0,
            Some("H"),
            Some(2),
            "alpha body",
            None,
            &[0.1_f32; 384],
            1.0,
        )
        .unwrap();
        db.upsert_document(
            "b.docx",
            Some("B"),
            None,
            None,
            None,
            &[],
            None,
            "hash-b",
            20,
        )
        .unwrap();

        let changed = db
            .overwrite_content_hash(&["a.docx", "missing.docx"], "marker")
            .unwrap();
        assert_eq!(changed, 1);
        assert_eq!(
            db.get_document_hash("a.docx").unwrap().as_deref(),
            Some("marker")
        );
        assert_eq!(
            db.get_document_hash("b.docx").unwrap().as_deref(),
            Some("hash-b")
        );
        assert_eq!(
            db.chunk_texts_for_path("a.docx").unwrap(),
            vec![(Some("H".to_string()), "alpha body".to_string())]
        );
        assert_eq!(db.overwrite_content_hash(&[], "marker").unwrap(), 0);
    }

    // -- feature-66: chunks.table_rows ---------------------------------------

    /// feature-66 D1 (AC13): an index written before the column gets it on open, its rows NULL
    /// (not computed); a second ensure does nothing.
    #[test]
    fn table_rows_column_is_added_to_an_old_index() {
        let db = db_with_384();
        db.conn
            .execute_batch("DROP TABLE fts_chunks; DROP TABLE vec_chunks; DROP TABLE chunks;")
            .unwrap();
        db.conn
            .execute_batch(concat!(
                "CREATE TABLE chunks (id INTEGER PRIMARY KEY AUTOINCREMENT, ",
                "document_id INTEGER NOT NULL, chunk_index INTEGER NOT NULL, heading TEXT, ",
                "level INTEGER, content TEXT NOT NULL, token_count INTEGER, ",
                "quality_score REAL NOT NULL DEFAULT 1.0, context_text TEXT, ",
                "start_line INTEGER, end_line INTEGER, symbol_kind TEXT);",
                "INSERT INTO chunks (document_id, chunk_index, content) VALUES (1, 0, 'an old row');",
            ))
            .unwrap();
        let columns = |db: &Database| -> Vec<String> {
            db.conn
                .prepare("PRAGMA table_info(chunks)")
                .unwrap()
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .filter_map(Result::ok)
                .collect()
        };
        assert!(!columns(&db).iter().any(|c| c == "table_rows"), "premise");
        db.ensure_table_rows_column().unwrap();
        assert!(columns(&db).iter().any(|c| c == "table_rows"));
        let stored: Option<String> = db
            .conn
            .query_row("SELECT table_rows FROM chunks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, None, "an old row is not computed");
        db.ensure_table_rows_column()
            .expect("a second ensure does nothing");
        assert_eq!(
            columns(&db).iter().filter(|c| *c == "table_rows").count(),
            1
        );
    }

    /// feature-66 D2 (AC14): what was written comes back on both halves of the search: spans as
    /// written, `[]` as `Some([])`, NULL as `None`.
    #[test]
    fn table_rows_round_trip_into_search_results() {
        use crate::parser::{TableRowSpan, row_span};
        let db = db_with_384();
        let spans = [row_span(0, 0, 11)];
        let none: &[TableRowSpan] = &[];
        let cases: [(&str, Option<&[TableRowSpan]>); 3] = [
            ("marked.docx", Some(&spans[..])),
            ("bare.pptx", Some(none)),
            ("prose.md", None),
        ];
        for (path, rows) in cases {
            let id = db
                .upsert_document(path, None, None, None, None, &[], None, "h", 0)
                .unwrap();
            db.insert_chunk_with_table_rows(
                id,
                0,
                None,
                None,
                "alder\tbirch",
                None,
                &dummy_embedding(0.1),
                1.0,
                CodeMeta::default(),
                rows,
            )
            .unwrap();
        }
        let expected = |path: &str| -> Option<Vec<TableRowSpan>> {
            match path {
                "marked.docx" => Some(spans.to_vec()),
                "bare.pptx" => Some(vec![]),
                _ => None,
            }
        };
        let vec_hits = db
            .search_similar(&dummy_embedding(0.1), 10, &SearchFilters::default())
            .unwrap();
        assert_eq!(vec_hits.len(), 3);
        for hit in &vec_hits {
            assert_eq!(hit.table_rows, expected(&hit.path), "vec: {}", hit.path);
        }
        let fts_hits = db
            .search_fts_candidates(
                "alder",
                10,
                &SearchFilters::default(),
                FusionParams::default(),
            )
            .unwrap();
        assert_eq!(fts_hits.len(), 3);
        for (_, hit) in &fts_hits {
            assert_eq!(hit.table_rows, expected(&hit.path), "fts: {}", hit.path);
        }
    }

    /// feature-66 D3 (AC15): a stored value that is not JSON, runs past the content, splits a
    /// character or overlaps reads as not computed, and the search still succeeds.
    #[test]
    fn an_unusable_table_rows_value_reads_as_not_computed() {
        let db = db_with_384();
        let rows = [
            ("garbled.docx", "alder\tbirch", "not json"),
            (
                "overlong.docx",
                "alder\tbirch",
                r#"[{"table":0,"start":0,"end":12}]"#,
            ),
            (
                "split.docx",
                "über\tbirch",
                r#"[{"table":0,"start":1,"end":11}]"#,
            ),
            (
                "overlap.docx",
                "alder\nbirch",
                r#"[{"table":0,"start":0,"end":5},{"table":0,"start":3,"end":11}]"#,
            ),
            (
                "kept.docx",
                "alder\tbirch",
                r#"[{"table":0,"start":0,"end":11}]"#,
            ),
        ];
        for (path, content, raw) in rows {
            let id = db
                .upsert_document(path, None, None, None, None, &[], None, "h", 0)
                .unwrap();
            db.insert_chunk(id, 0, None, None, content, None, &dummy_embedding(0.1), 1.0)
                .unwrap();
            db.conn
                .execute(
                    "UPDATE chunks SET table_rows = ?1 WHERE document_id = ?2",
                    params![raw, id],
                )
                .unwrap();
        }
        let hits = db
            .search_similar(&dummy_embedding(0.1), 10, &SearchFilters::default())
            .expect("an unusable value does not fail the search");
        assert_eq!(hits.len(), 5);
        for hit in &hits {
            let expected =
                (hit.path == "kept.docx").then(|| vec![crate::parser::row_span(0, 0, 11)]);
            assert_eq!(hit.table_rows, expected, "{}", hit.path);
        }
    }

    /// feature-66 D4 (AC16): a hit's JSON has no table rows, whatever the result carried.
    #[test]
    fn search_hits_do_not_carry_table_rows() {
        let r = SearchResult {
            start_line: None,
            end_line: None,
            symbol_kind: None,
            score: 1.0,
            content: "alder\tbirch".to_string(),
            heading: None,
            document_id: 1,
            path: "marked.docx".to_string(),
            title: None,
            topic: None,
            date: None,
            tags: vec![],
            context_text: None,
            table_rows: Some(vec![crate::parser::row_span(0, 0, 11)]),
        };
        let json = serde_json::to_string(&SearchHit::from(r)).unwrap();
        assert!(!json.contains("table_rows"), "{json}");
        assert!(!json.contains("\"table\""), "{json}");
    }

    /// feature-66 (R7.1): the two table-rows keys round-trip on their own, and writing them
    /// leaves the earlier keys alone.
    #[test]
    fn table_rows_policies_round_trip_beside_the_other_policies() {
        let db = db_with_384();
        assert_eq!(db.read_docx_table_rows_policy().unwrap(), None);
        assert_eq!(db.read_pptx_table_rows_policy().unwrap(), None);
        db.write_docx_table_policy("tab-joined-rows").unwrap();
        db.write_pptx_table_break_policy("tab-joined-rows-kept-breaks")
            .unwrap();
        db.write_docx_table_rows_policy("row-spans").unwrap();
        assert_eq!(
            db.read_docx_table_rows_policy().unwrap().as_deref(),
            Some("row-spans")
        );
        assert_eq!(
            db.read_pptx_table_rows_policy().unwrap(),
            None,
            "a key per format"
        );
        db.write_pptx_table_rows_policy("row-spans").unwrap();
        db.write_pptx_table_rows_policy("next").unwrap();
        assert_eq!(
            db.read_pptx_table_rows_policy().unwrap().as_deref(),
            Some("next")
        );
        assert_eq!(
            db.read_docx_table_policy().unwrap().as_deref(),
            Some("tab-joined-rows")
        );
        assert_eq!(
            db.read_pptx_table_break_policy().unwrap().as_deref(),
            Some("tab-joined-rows-kept-breaks")
        );
    }

    /// feature-70: the two chunk policies round-trip on their own, and writing them leaves an
    /// earlier key alone.
    #[test]
    fn text_chunk_policies_round_trip_beside_the_other_policies() {
        let db = db_with_384();
        assert_eq!(db.read_txt_chunk_policy().unwrap(), None);
        assert_eq!(db.read_md_chunk_policy().unwrap(), None);
        db.write_pptx_table_rows_policy("row-spans").unwrap();
        db.write_txt_chunk_policy("first").unwrap();
        assert_eq!(db.read_md_chunk_policy().unwrap(), None, "a key per format");
        db.write_md_chunk_policy("sections").unwrap();
        db.write_txt_chunk_policy("next").unwrap();
        assert_eq!(db.read_txt_chunk_policy().unwrap().as_deref(), Some("next"));
        assert_eq!(
            db.read_md_chunk_policy().unwrap().as_deref(),
            Some("sections")
        );
        assert_eq!(
            db.read_pptx_table_rows_policy().unwrap().as_deref(),
            Some("row-spans")
        );
    }

    /// feature-69: an f32 vector as the little-endian bytes vec0 stores it as.
    fn le(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    /// feature-69 (D8): chunk-level reuse copies a vector as its bytes. A vec0 embedding
    /// written through the JSON path reads back as exactly the f32 bytes it started from,
    /// inserts from a BLOB unchanged, and comes out of the join the reuse reads; only
    /// `vec_to_json` rounds it.
    #[test]
    fn test_vec_chunks_embedding_reads_and_writes_as_a_blob() {
        let db = db_with_384();
        // Values a 6-digit decimal cannot hold, so a rounding JSON hop would show.
        let v: Vec<f32> = (0..384).map(|i| (i as f32 + 1.0) / 3.0).collect();
        let doc = db
            .upsert_document("a.md", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        let id1 = db
            .insert_chunk(doc, 0, None, None, "alpha body", None, &v, 0.5)
            .unwrap();
        let id2 = db
            .insert_chunk(
                doc,
                1,
                None,
                None,
                "beta body",
                Some("T > B"),
                &vec![0.0; 384],
                0.5,
            )
            .unwrap();

        let read_blob = |id: i64| -> Vec<u8> {
            db.conn
                .query_row(
                    "SELECT embedding FROM vec_chunks WHERE chunk_id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .unwrap()
        };
        let blob = read_blob(id1);
        assert_eq!(blob.len(), 384 * 4);
        assert_eq!(blob, le(&v), "the JSON write keeps the f32 bytes");

        db.conn
            .execute("DELETE FROM vec_chunks WHERE chunk_id = ?1", params![id2])
            .unwrap();
        db.conn
            .execute(
                "INSERT INTO vec_chunks (chunk_id, embedding) VALUES (?1, ?2)",
                params![id2, blob.clone()],
            )
            .unwrap();
        assert_eq!(
            read_blob(id2),
            blob,
            "a BLOB insert stores the bytes as given"
        );

        let mut stmt = db
            .conn
            .prepare(
                "SELECT c.content, c.context_text, v.embedding FROM chunks c \
                 JOIN documents d ON d.id = c.document_id \
                 JOIN vec_chunks v ON v.chunk_id = c.id \
                 WHERE d.path = ?1 ORDER BY c.chunk_index",
            )
            .unwrap();
        let rows: Vec<(String, Option<String>, Vec<u8>)> = stmt
            .query_map(params!["a.md"], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                ("alpha body".to_string(), None, blob.clone()),
                (
                    "beta body".to_string(),
                    Some("T > B".to_string()),
                    blob.clone()
                ),
            ]
        );

        let json: String = db
            .conn
            .query_row(
                "SELECT vec_to_json(embedding) FROM vec_chunks WHERE chunk_id = ?1",
                params![id1],
                |row| row.get(0),
            )
            .unwrap();
        let through_json: Vec<f32> = serde_json::from_str(&json).unwrap();
        assert_ne!(le(&through_json), blob, "vec_to_json rounds the vector");

        let short = db.conn.execute(
            "INSERT INTO vec_chunks (chunk_id, embedding) VALUES (?1, ?2)",
            params![999_i64, blob[..8].to_vec()],
        );
        assert!(short.is_err(), "vec0 refuses a BLOB of the wrong length");
    }

    /// feature-69: the vector [`test_vec_chunks_embedding_reads_and_writes_as_a_blob`] uses.
    fn third_steps() -> Vec<f32> {
        (0..384).map(|i| (i as f32 + 1.0) / 3.0).collect()
    }

    /// feature-69: the stored vector of one chunk, as bytes.
    fn stored_blob(db: &Database, chunk_id: i64) -> Vec<u8> {
        db.conn
            .query_row(
                "SELECT embedding FROM vec_chunks WHERE chunk_id = ?1",
                params![chunk_id],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// feature-69 (R3): a document's chunks come back in chunk_index order, not insert
    /// order, with their text, context and vector bytes, and nothing from another document.
    #[test]
    fn test_stored_chunk_vectors_for_path_returns_text_context_and_bytes_in_chunk_order() {
        let db = db_with_384();
        let v = third_steps();
        let a = db
            .upsert_document("a.md", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(a, 1, None, None, "second", Some("T > S"), &v, 0.5)
            .unwrap();
        db.insert_chunk(a, 0, None, None, "first", None, &vec![0.5; 384], 0.5)
            .unwrap();
        let b = db
            .upsert_document("b.md", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(b, 0, None, None, "other", None, &vec![0.25; 384], 0.5)
            .unwrap();

        assert_eq!(
            db.stored_chunk_vectors_for_path("a.md").unwrap(),
            vec![
                StoredChunkVector {
                    content: "first".to_string(),
                    context_text: None,
                    embedding: le(&vec![0.5; 384]),
                },
                StoredChunkVector {
                    content: "second".to_string(),
                    context_text: Some("T > S".to_string()),
                    embedding: le(&v),
                },
            ]
        );
    }

    /// feature-69 (Review Focus 3): the read joins vec_chunks, so a chunk whose vector row
    /// is gone is not offered for reuse.
    #[test]
    fn test_stored_chunk_vectors_for_path_leaves_out_a_chunk_without_a_vector() {
        let db = db_with_384();
        let a = db
            .upsert_document("a.md", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        db.insert_chunk(a, 0, None, None, "kept", None, &vec![0.5; 384], 0.5)
            .unwrap();
        let gone = db
            .insert_chunk(a, 1, None, None, "gone", None, &vec![0.25; 384], 0.5)
            .unwrap();
        db.conn
            .execute("DELETE FROM vec_chunks WHERE chunk_id = ?1", params![gone])
            .unwrap();

        let got = db.stored_chunk_vectors_for_path("a.md").unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].content, "kept");
    }

    #[test]
    fn test_stored_chunk_vectors_for_path_is_empty_for_an_unknown_path() {
        let db = db_with_384();
        assert_eq!(db.stored_chunk_vectors_for_path("nope.md").unwrap(), vec![]);
    }

    /// feature-69 (D5): a stored vector goes back in as the bytes it was read as; a
    /// computed one goes in through JSON and lands as its f32 bytes, as before.
    #[test]
    fn test_insert_chunk_with_vector_writes_stored_bytes_as_given() {
        let db = db_with_384();
        let v = third_steps();
        let a = db
            .upsert_document("a.md", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        let first = db
            .insert_chunk(a, 0, None, None, "one", None, &v, 0.5)
            .unwrap();
        let blob = stored_blob(&db, first);

        let second = db
            .insert_chunk_with_vector(
                a,
                1,
                None,
                None,
                "two",
                None,
                ChunkVector::Stored(&blob),
                0.5,
                CodeMeta::default(),
                None,
            )
            .unwrap();
        assert_eq!(stored_blob(&db, second), blob);

        let third = db
            .insert_chunk_with_vector(
                a,
                2,
                None,
                None,
                "three",
                None,
                ChunkVector::Computed(&v),
                0.5,
                CodeMeta::default(),
                None,
            )
            .unwrap();
        assert_eq!(stored_blob(&db, third), le(&v));
    }

    #[test]
    fn test_insert_chunk_with_vector_refuses_a_stored_vector_of_the_wrong_length() {
        let db = db_with_384();
        let a = db
            .upsert_document("a.md", None, None, None, None, &[], None, "h", 0)
            .unwrap();
        let r = db.insert_chunk_with_vector(
            a,
            0,
            None,
            None,
            "short",
            None,
            ChunkVector::Stored(&[0u8; 8]),
            0.5,
            CodeMeta::default(),
            None,
        );
        assert!(r.is_err());
    }

    /// Open two connections on one file DB ([`Database::verify_embedding_meta`] run on the first).
    fn two_connections(prefix: &str) -> (TempDir, Database, Database) {
        let dir = TempDir::new(prefix);
        let db_path = dir.path().join(".groove.db");
        let db_path = db_path.to_str().unwrap();
        let a = Database::open(db_path).unwrap();
        a.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();
        let b = Database::open(db_path).unwrap();
        (dir, a, b)
    }

    fn upsert_with_hash(db: &Database, path: &str, hash: &str) -> i64 {
        db.upsert_document(path, None, None, None, None, &[], None, hash, 0)
            .unwrap()
    }

    #[test]
    fn all_path_ids_hashes_reads_id_and_hash_of_every_row() {
        let dir = TempDir::new("path-ids-hashes");
        let db_path = dir.path().join(".groove.db");
        let db = Database::open(db_path.to_str().unwrap()).unwrap();
        db.verify_embedding_meta("bge-small-en-v1.5", 384).unwrap();
        let a = upsert_with_hash(&db, "a.md", "ha");
        let b = upsert_with_hash(&db, "b.md", "hb");
        let map = db.all_path_ids_hashes().unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(map["a.md"], (a, "ha".to_string()));
        assert_eq!(map["b.md"], (b, "hb".to_string()));
    }

    #[test]
    fn cas_delete_removes_only_rows_that_still_match() {
        let (_dir, db, other) = two_connections("cas-delete-match");
        for (p, h) in [
            ("a.md", "ha"),
            ("b.md", "hb"),
            ("c.md", "hc"),
            ("d.md", "hd"),
        ] {
            upsert_with_hash(&db, p, h);
        }
        let snap = db.all_path_ids_hashes().unwrap();
        let old_c = snap["c.md"].0;

        // Another connection changes b's hash, re-creates c (new id, same hash), deletes d.
        assert_eq!(
            other.overwrite_content_hash(&["b.md"], "changed").unwrap(),
            1
        );
        other.delete_document("c.md").unwrap();
        // d still holds a larger id here, so the re-created c cannot reuse c's old one.
        let new_c = upsert_with_hash(&other, "c.md", "hc");
        assert_ne!(new_c, old_c);
        other.delete_document("d.md").unwrap();

        let expected: Vec<(&str, i64, &str)> = ["a.md", "b.md", "c.md", "d.md"]
            .iter()
            .map(|p| (*p, snap[*p].0, snap[*p].1.as_str()))
            .collect();
        let out = db.delete_documents_if_unchanged(&expected, false).unwrap();
        assert_eq!(out.deleted, vec!["a.md".to_string()]);
        assert_eq!(out.kept_changed, 2);

        let after = db.all_path_ids_hashes().unwrap();
        assert!(!after.contains_key("a.md"));
        assert!(!after.contains_key("d.md"));
        assert_eq!(after["b.md"].1, "changed");
        assert_eq!(after["c.md"].0, new_c);
    }

    #[test]
    fn cas_delete_with_nothing_expected_opens_no_transaction() {
        let (_dir, db, other) = two_connections("cas-delete-empty");
        let tx = other.begin_immediate_transaction().unwrap();
        let t0 = std::time::Instant::now();
        let out = db.delete_documents_if_unchanged(&[], false).unwrap();
        assert_eq!(out, CasDelete::default());
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(1000),
            "an empty batch waited {:?} for the other writer's lock",
            t0.elapsed()
        );
        drop(tx);
    }

    #[test]
    fn cas_delete_refuses_inside_a_callers_transaction() {
        let db = db_with_384();
        let a = upsert_with_hash(&db, "a.md", "ha");
        {
            let _tx = db.begin_transaction().unwrap();
            assert!(
                db.delete_documents_if_unchanged(&[("a.md", a, "ha")], false)
                    .is_err()
            );
        }
        assert!(db.all_path_ids_hashes().unwrap().contains_key("a.md"));
    }

    #[test]
    fn cas_delete_waits_for_a_concurrent_writer_and_judges_what_it_committed() {
        let (_dir, a, b) = two_connections("cas-delete-waits");
        let id = upsert_with_hash(&a, "a.md", "ha");

        let tx = a.begin_immediate_transaction().unwrap();
        a.overwrite_content_hash(&["a.md"], "changed").unwrap();

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let t0 = std::time::Instant::now();
            let out = b.delete_documents_if_unchanged(&[("a.md", id, "ha")], false);
            (b, out, t0.elapsed())
        });
        started_rx.recv().unwrap();
        // Only makes the wait observable; correctness does not depend on it.
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            !handle.is_finished(),
            "the delete must wait for A's write lock, not return before A commits"
        );
        tx.commit().unwrap();

        let (b, out, waited) = handle.join().unwrap();
        let out = out.unwrap();
        assert!(out.deleted.is_empty());
        assert_eq!(out.kept_changed, 1);
        assert!(
            waited >= std::time::Duration::from_millis(200),
            "the delete returned after {waited:?}, so it did not wait for A"
        );
        assert_eq!(a.all_path_ids_hashes().unwrap()["a.md"].1, "changed");
        drop(a);
        drop(b);
    }

    #[test]
    fn cas_delete_compares_the_stored_spelling_exactly() {
        let db = db_with_384();
        let id = upsert_with_hash(&db, "Note.md", "h");
        let out = db
            .delete_documents_if_unchanged(&[("note.md", id, "h")], false)
            .unwrap();
        assert!(out.deleted.is_empty());
        assert_eq!(out.kept_changed, 0);
        assert!(db.all_path_ids_hashes().unwrap().contains_key("Note.md"));
    }

    #[test]
    fn cas_delete_with_mark_kept_marks_the_kept_rows_and_deletes_the_matching_ones() {
        let (_dir, db, other) = two_connections("cas-delete-mark-kept");
        for (p, h) in [("a.md", "ha"), ("b.md", "hb"), ("c.md", "hc")] {
            upsert_with_hash(&db, p, h);
        }
        let snap = db.all_path_ids_hashes().unwrap();
        assert_eq!(
            other.overwrite_content_hash(&["b.md"], "changed").unwrap(),
            1
        );

        let expected: Vec<(&str, i64, &str)> = ["a.md", "b.md", "c.md"]
            .iter()
            .map(|p| (*p, snap[*p].0, snap[*p].1.as_str()))
            .collect();
        let out = db.delete_documents_if_unchanged(&expected, true).unwrap();
        assert_eq!(out.deleted, vec!["a.md".to_string(), "c.md".to_string()]);
        assert_eq!(out.kept, vec!["b.md".to_string()]);
        assert_eq!(out.kept_changed, 1);

        let after = db.all_path_ids_hashes().unwrap();
        assert!(!after.contains_key("a.md"));
        assert!(!after.contains_key("c.md"));
        assert_eq!(after["b.md"].0, snap["b.md"].0);
        assert_eq!(after["b.md"].1, crate::indexer::HASH_AWAITING_REPARSE);
    }

    fn pair(old: &str, new: &str) -> (String, String) {
        (old.to_string(), new.to_string())
    }

    #[test]
    fn checked_renames_apply_matching_pairs_and_skip_the_rest() {
        let (_dir, db, other) = two_connections("checked-renames-match");
        for (p, h) in [
            ("a.md", "ha"),
            ("b.md", "hb"),
            ("c.md", "hc"),
            ("d.md", "hd"),
        ] {
            upsert_with_hash(&db, p, h);
        }
        let snap = db.all_path_ids_hashes().unwrap();

        // Another connection changes b's hash, takes c's target path, and moves d first.
        assert_eq!(
            other.overwrite_content_hash(&["b.md"], "changed").unwrap(),
            1
        );
        let other_c2 = upsert_with_hash(&other, "c2.md", "hc2");
        other
            .rename_document("d.md", "d-moved.md", FrontmatterTopic::Unread)
            .unwrap();

        let pairs = vec![
            pair("a.md", "a2.md"),
            pair("b.md", "b2.md"),
            pair("c.md", "c2.md"),
            pair("d.md", "d2.md"),
        ];
        let out = db
            .rename_documents_checked(&pairs, &snap, &[], &HashMap::new())
            .unwrap();
        assert_eq!(out.applied, vec![pair("a.md", "a2.md")]);
        assert_eq!(
            out.skipped,
            vec![
                pair("b.md", "b2.md"),
                pair("c.md", "c2.md"),
                pair("d.md", "d2.md")
            ]
        );

        let after = db.all_path_ids_hashes().unwrap();
        assert_eq!(after["a2.md"], snap["a.md"]);
        assert!(!after.contains_key("a.md"));
        assert_eq!(after["b.md"], (snap["b.md"].0, "changed".to_string()));
        assert!(!after.contains_key("b2.md"));
        assert_eq!(after["c.md"], snap["c.md"]);
        assert_eq!(after["c2.md"], (other_c2, "hc2".to_string()));
        assert_eq!(after["d-moved.md"], snap["d.md"]);
        assert!(!after.contains_key("d2.md"));
    }

    #[test]
    fn checked_renames_mark_only_applied_crossed_pairs() {
        let (_dir, db, other) = two_connections("checked-renames-crossed");
        upsert_with_hash(&db, "x.txt", "hx");
        upsert_with_hash(&db, "y.txt", "hy");
        let snap = db.all_path_ids_hashes().unwrap();
        upsert_with_hash(&other, "y.md", "hy-md");

        let out = db
            .rename_documents_checked(
                &[pair("x.txt", "x.md"), pair("y.txt", "y.md")],
                &snap,
                &["x.txt", "y.txt"],
                &HashMap::new(),
            )
            .unwrap();
        assert_eq!(out.applied, vec![pair("x.txt", "x.md")]);
        assert_eq!(out.skipped, vec![pair("y.txt", "y.md")]);

        let after = db.all_path_ids_hashes().unwrap();
        assert_eq!(
            after["x.md"],
            (
                snap["x.txt"].0,
                crate::indexer::HASH_AWAITING_REPARSE.to_string()
            )
        );
        assert_eq!(after["y.txt"], snap["y.txt"]);
        assert_eq!(after["y.md"].1, "hy-md");
    }

    #[test]
    fn checked_renames_skip_a_pair_whose_old_row_was_recreated() {
        let (_dir, db, other) = two_connections("checked-renames-recreated");
        upsert_with_hash(&db, "a.md", "ha");
        // A later row, so the re-created a.md cannot reuse a's id.
        upsert_with_hash(&db, "z.md", "hz");
        let snap = db.all_path_ids_hashes().unwrap();

        other.delete_document("a.md").unwrap();
        let new_a = upsert_with_hash(&other, "a.md", "ha");
        assert_ne!(new_a, snap["a.md"].0);

        let out = db
            .rename_documents_checked(&[pair("a.md", "a2.md")], &snap, &[], &HashMap::new())
            .unwrap();
        assert!(out.applied.is_empty());
        assert_eq!(out.skipped, vec![pair("a.md", "a2.md")]);
        let after = db.all_path_ids_hashes().unwrap();
        assert_eq!(after["a.md"], (new_a, "ha".to_string()));
        assert!(!after.contains_key("a2.md"));
    }

    #[test]
    fn checked_renames_with_no_pairs_open_no_transaction() {
        let (_dir, db, other) = two_connections("checked-renames-empty");
        let snap = db.all_path_ids_hashes().unwrap();
        let tx = other.begin_immediate_transaction().unwrap();
        let t0 = std::time::Instant::now();
        let out = db
            .rename_documents_checked(&[], &snap, &[], &HashMap::new())
            .unwrap();
        assert_eq!(out, CheckedRenames::default());
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(1000),
            "no pairs waited {:?} for the other writer's lock",
            t0.elapsed()
        );
        drop(tx);
    }

    #[test]
    fn checked_renames_refuse_inside_a_callers_transaction() {
        let db = db_with_384();
        upsert_with_hash(&db, "a.md", "ha");
        let snap = db.all_path_ids_hashes().unwrap();
        {
            let _tx = db.begin_transaction().unwrap();
            assert!(
                db.rename_documents_checked(&[pair("a.md", "a2.md")], &snap, &[], &HashMap::new())
                    .is_err()
            );
        }
        let after = db.all_path_ids_hashes().unwrap();
        assert!(after.contains_key("a.md"));
        assert!(!after.contains_key("a2.md"));
    }

    #[test]
    fn checked_renames_carry_the_scanned_topic_like_the_atomic_one() {
        let db = db_with_384();
        db.upsert_document(
            "a/x/d.md",
            None,
            Some("x"),
            Some("a"),
            None,
            &[],
            None,
            "h",
            0,
        )
        .unwrap();
        db.upsert_document(
            "a/x/e.md",
            None,
            Some("x"),
            Some("a"),
            None,
            &[],
            None,
            "h2",
            0,
        )
        .unwrap();
        let snap = db.all_path_ids_hashes().unwrap();
        let topics: HashMap<String, Option<String>> =
            [("b/y/d.md".to_string(), Some("t".to_string()))]
                .into_iter()
                .collect();
        let out = db
            .rename_documents_checked(
                &[pair("a/x/d.md", "b/y/d.md"), pair("a/x/e.md", "b/y/e.md")],
                &snap,
                &[],
                &topics,
            )
            .unwrap();
        assert_eq!(out.applied.len(), 2);
        assert_eq!(
            category_topic_of(&db, "b/y/d.md"),
            (Some("b".to_string()), Some("t".to_string()))
        );
        // A pair with no scanned topic is unread: the stored topic stays.
        assert_eq!(
            category_topic_of(&db, "b/y/e.md"),
            (Some("b".to_string()), Some("x".to_string()))
        );
    }

    // ---------------------------------------------------------------------
    // The document filters: which documents a search is about (kuriya 1327).
    // ---------------------------------------------------------------------

    fn path_globs(include: &[&str], exclude: &[&str]) -> CompiledPathGlobs {
        let set = |patterns: &[&str]| {
            if patterns.is_empty() {
                return None;
            }
            let mut builder = globset::GlobSetBuilder::new();
            for p in patterns {
                builder.add(globset::Glob::new(p).unwrap());
            }
            Some(builder.build().unwrap())
        };
        CompiledPathGlobs {
            include: set(include),
            exclude: set(exclude),
        }
    }

    /// Adds a document that holds no chunk yet and returns its id.
    fn add_document(
        db: &Database,
        path: &str,
        category: Option<&str>,
        topic: Option<&str>,
        tags: &[&str],
        date: Option<&str>,
    ) -> i64 {
        let tags: Vec<String> = tags.iter().map(|t| t.to_string()).collect();
        db.upsert_document(
            path,
            Some(path),
            topic,
            category,
            None,
            &tags,
            date,
            path,
            0,
        )
        .unwrap()
    }

    /// The paths each leg on its own returns for `filters`, sorted: the vector leg, then
    /// the full-text leg asked for `zebrafish`.
    fn paths_of_both_legs(db: &Database, filters: &SearchFilters<'_>) -> [Vec<String>; 2] {
        let sorted = |hits: Vec<(i64, SearchResult)>| {
            let mut paths: Vec<String> = hits.into_iter().map(|(_, r)| r.path).collect();
            paths.sort();
            paths
        };
        [
            sorted(
                db.search_vec_candidates(&dummy_embedding(0.5), 50, filters)
                    .unwrap(),
            ),
            sorted(
                db.search_fts_candidates("zebrafish", 50, filters, FusionParams::default())
                    .unwrap(),
            ),
        ]
    }

    /// Every document filter, alone and together, keeps the same documents in both legs,
    /// and the documents it should.
    #[test]
    fn both_legs_apply_the_same_document_filter() {
        let db = db_with_384();
        for (path, category, topic, tags, date) in [
            ("a/one.md", "a", "x", &["red", "big"][..], "2026-01-10"),
            ("a/two.md", "a", "y", &["blue"][..], "2026-02-10"),
            ("b/three.md", "b", "x", &["red"][..], "2026-03-10"),
            ("b/four.md", "b", "y", &[][..], "2026-04-10"),
        ] {
            let id = add_document(&db, path, Some(category), Some(topic), tags, Some(date));
            db.insert_chunk(
                id,
                0,
                None,
                None,
                "zebrafish",
                None,
                &dummy_embedding(0.4),
                1.0,
            )
            .unwrap();
        }

        let only_a = path_globs(&["a/**"], &[]);
        let not_a = path_globs(&[], &["a/**"]);
        let a_without_two = path_globs(&["a/**"], &["**/two.md"]);
        let red_or_blue = ["red".to_string(), "blue".to_string()];
        let red_and_big = ["red".to_string(), "big".to_string()];
        let none = SearchFilters::default;
        let table: [(&str, SearchFilters<'_>, &[&str]); 11] = [
            (
                "no filter",
                none(),
                &["a/one.md", "a/two.md", "b/four.md", "b/three.md"],
            ),
            (
                "category",
                SearchFilters {
                    category: Some("a"),
                    ..none()
                },
                &["a/one.md", "a/two.md"],
            ),
            (
                "topic",
                SearchFilters {
                    topic: Some("x"),
                    ..none()
                },
                &["a/one.md", "b/three.md"],
            ),
            (
                "path include",
                SearchFilters {
                    path_globs: Some(&only_a),
                    ..none()
                },
                &["a/one.md", "a/two.md"],
            ),
            (
                "path exclude",
                SearchFilters {
                    path_globs: Some(&not_a),
                    ..none()
                },
                &["b/four.md", "b/three.md"],
            ),
            (
                "path include and exclude",
                SearchFilters {
                    path_globs: Some(&a_without_two),
                    ..none()
                },
                &["a/one.md"],
            ),
            (
                "tags_any",
                SearchFilters {
                    tags_any: &red_or_blue,
                    ..none()
                },
                &["a/one.md", "a/two.md", "b/three.md"],
            ),
            (
                "tags_all",
                SearchFilters {
                    tags_all: &red_and_big,
                    ..none()
                },
                &["a/one.md"],
            ),
            (
                "date_from, its own day included",
                SearchFilters {
                    date_from: Some("2026-03-10"),
                    ..none()
                },
                &["b/four.md", "b/three.md"],
            ),
            (
                "date_to, its own day included",
                SearchFilters {
                    date_to: Some("2026-02-10"),
                    ..none()
                },
                &["a/one.md", "a/two.md"],
            ),
            (
                "all together",
                SearchFilters {
                    topic: Some("x"),
                    tags_any: &red_or_blue,
                    date_from: Some("2026-02-01"),
                    ..none()
                },
                &["b/three.md"],
            ),
        ];
        for (name, filters, expected) in table {
            let [vec_paths, fts_paths] = paths_of_both_legs(&db, &filters);
            assert_eq!(vec_paths, expected, "vector leg: {name}");
            assert_eq!(fts_paths, expected, "full-text leg: {name}");
        }
    }

    /// One document filter, held by value so a table of them can be built and
    /// borrowed as [`SearchFilters`] one row at a time.
    #[derive(Default)]
    struct FilterCase {
        name: &'static str,
        /// The date of the document outside the filter: `date_from` needs an older
        /// one than the document it lets through, `date_to` a newer one.
        crowd_date: &'static str,
        category: Option<&'static str>,
        topic: Option<&'static str>,
        path_globs: Option<CompiledPathGlobs>,
        tags_any: Vec<String>,
        tags_all: Vec<String>,
        date_from: Option<&'static str>,
        date_to: Option<&'static str>,
    }

    impl FilterCase {
        fn filters(&self) -> SearchFilters<'_> {
            SearchFilters {
                category: self.category,
                topic: self.topic,
                path_globs: self.path_globs.as_ref(),
                tags_any: &self.tags_any,
                tags_all: &self.tags_all,
                date_from: self.date_from,
                date_to: self.date_to,
                ..Default::default()
            }
        }
    }

    /// Every document filter on its own. Each lets `notes/wanted.md` of
    /// [`db_with_a_crowd`] through and rejects `big/crowd.md`.
    fn each_document_filter() -> Vec<FilterCase> {
        let base = || FilterCase {
            crowd_date: "2025-06-01",
            ..Default::default()
        };
        vec![
            FilterCase {
                name: "category",
                category: Some("notes"),
                ..base()
            },
            FilterCase {
                name: "topic",
                topic: Some("wanted"),
                ..base()
            },
            FilterCase {
                name: "path include",
                path_globs: Some(path_globs(&["notes/**"], &[])),
                ..base()
            },
            FilterCase {
                name: "path exclude only",
                path_globs: Some(path_globs(&[], &["big/**"])),
                ..base()
            },
            FilterCase {
                name: "tags_any",
                tags_any: vec!["absent".into(), "keep".into()],
                ..base()
            },
            FilterCase {
                name: "tags_all",
                tags_all: vec!["keep".into(), "shared".into()],
                ..base()
            },
            FilterCase {
                name: "date_from",
                date_from: Some("2026-01-01"),
                ..base()
            },
            FilterCase {
                name: "date_to",
                crowd_date: "2027-06-01",
                date_to: Some("2026-12-31"),
                ..base()
            },
        ]
    }

    /// Adds `count` chunks to a document, the first one at chunk index `first`: each a
    /// little farther from the query embedding `0.5` than the one before, all of them
    /// nearer than anything at `0.1`, and with a better bm25 for `zebrafish` than
    /// [`LONG_NOTE`]. Returns their ids.
    fn add_crowd(db: &Database, doc: i64, first: i32, count: u32, quality: f32) -> Vec<i64> {
        (0..count as i32)
            .map(|i| {
                db.insert_chunk(
                    doc,
                    first + i,
                    None,
                    None,
                    "zebrafish",
                    None,
                    &dummy_embedding(0.5 - (i as f32 + 1.0) * 0.0001),
                    quality,
                )
                .unwrap()
            })
            .collect()
    }

    const LONG_NOTE: &str =
        "a long note that mentions the zebrafish once among many other words about a pond";

    /// Adds one chunk that every chunk of [`add_crowd`] ranks before, in both legs.
    fn add_far_chunk(db: &Database, doc: i64, index: i32, quality: f32) -> i64 {
        db.insert_chunk(
            doc,
            index,
            None,
            None,
            LONG_NOTE,
            None,
            &dummy_embedding(0.1),
            quality,
        )
        .unwrap()
    }

    /// `big/crowd.md` with `crowd` chunks that rank before the one chunk of
    /// `notes/wanted.md` in both legs.
    fn db_with_a_crowd(crowd: u32, crowd_date: &str) -> Database {
        let db = db_with_384();
        let big = add_document(
            &db,
            "big/crowd.md",
            Some("big"),
            Some("crowd"),
            &["shared"],
            Some(crowd_date),
        );
        add_crowd(&db, big, 0, crowd, 1.0);
        let wanted = add_document(
            &db,
            "notes/wanted.md",
            Some("notes"),
            Some("wanted"),
            &["keep", "shared"],
            Some("2026-06-01"),
        );
        add_far_chunk(&db, wanted, 0, 1.0);
        db
    }

    fn category_filter(category: &str) -> SearchFilters<'_> {
        SearchFilters {
            category: Some(category),
            ..Default::default()
        }
    }

    fn hit_paths(hits: &[(i64, SearchResult)]) -> Vec<&str> {
        hits.iter().map(|(_, r)| r.path.as_str()).collect()
    }

    fn hit_ids(hits: &[(i64, SearchResult)]) -> Vec<i64> {
        hits.iter().map(|(id, _)| *id).collect()
    }

    /// The full-text leg asked for `zebrafish`.
    fn fts_leg(db: &Database, limit: u32, filters: &SearchFilters<'_>) -> Vec<(i64, SearchResult)> {
        db.search_fts_candidates("zebrafish", limit, filters, FusionParams::default())
            .unwrap()
    }

    /// The vector leg asked for the embedding `0.5`, and how many KNN queries it took.
    fn vec_leg(
        db: &Database,
        limit: u32,
        filters: &SearchFilters<'_>,
        excluded: &HashSet<i64>,
    ) -> (Vec<(i64, SearchResult)>, usize) {
        VEC_KNN_ATTEMPTS.with(|c| c.set(0));
        let hits = db
            .search_vec_candidates_excluding(&dummy_embedding(0.5), limit, filters, excluded)
            .unwrap();
        (hits, VEC_KNN_ATTEMPTS.with(|c| c.get()))
    }

    /// More chunks than the first page of a `limit = 1` search with a filter holds.
    const CROWD: u32 = search::FILTER_OVERFETCH_FACTOR + 2;

    /// (kuriya 1327) A crowd of nearer chunks outside the filter filled the KNN page, and
    /// the one chunk inside it was never read. One KNN has to be enough: the filter goes
    /// into the query, it is not worked around by asking for more rows.
    #[test]
    fn a_document_filter_reaches_a_chunk_behind_a_crowd_in_the_vector_leg() {
        for case in each_document_filter() {
            let db = db_with_a_crowd(CROWD, case.crowd_date);
            let (hits, attempts) = vec_leg(&db, 1, &case.filters(), &HashSet::new());
            assert_eq!(hit_paths(&hits), ["notes/wanted.md"], "{}", case.name);
            assert_eq!(
                attempts, 1,
                "{}: found by filtering before the KNN, not by widening it",
                case.name
            );
        }
    }

    /// (kuriya 1327) The full-text half of the test above: the crowd ranks better by bm25
    /// and filled the rows under the `LIMIT`.
    #[test]
    fn a_document_filter_reaches_a_chunk_behind_a_crowd_in_the_full_text_leg() {
        for case in each_document_filter() {
            let db = db_with_a_crowd(CROWD, case.crowd_date);
            assert_eq!(
                hit_paths(&fts_leg(&db, 1, &SearchFilters::default())),
                ["big/crowd.md"],
                "fixture: the crowd has the better bm25"
            );
            assert_eq!(
                hit_paths(&fts_leg(&db, 1, &case.filters())),
                ["notes/wanted.md"],
                "{}",
                case.name
            );
        }
    }

    /// (kuriya 1327) The same through [`Database::search_hybrid`], which reaches both legs
    /// another way than the single-leg methods do. A search for 5 reads 500 rows of each
    /// leg, and one file can be split into more chunks than that.
    #[test]
    fn a_hybrid_search_reaches_a_document_behind_a_crowd() {
        let db = db_with_a_crowd(510, "2025-06-01");
        let hits = db
            .search_hybrid(
                "zebrafish",
                &dummy_embedding(0.5),
                5,
                &category_filter("notes"),
                FusionParams::default(),
            )
            .unwrap();
        let paths: Vec<&str> = hits.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, ["notes/wanted.md"]);
    }

    /// Chunks below `min_quality` inside a matching document take the places just as well as
    /// chunks of another document. The chunk to find sits exactly on the threshold, which
    /// the SQL condition and the Rust one must both read as passing: 0.7, because as an
    /// `f32` it is a little less than the decimal number.
    #[test]
    fn low_quality_chunks_in_scope_do_not_take_the_places() {
        let db = db_with_384();
        let doc = add_document(&db, "notes/a.md", Some("notes"), None, &[], None);
        add_crowd(&db, doc, 0, CROWD, 0.1);
        let good = add_far_chunk(&db, doc, CROWD as i32, 0.7);
        let filters = SearchFilters {
            min_quality: 0.7,
            ..category_filter("notes")
        };

        let (hits, attempts) = vec_leg(&db, 1, &filters, &HashSet::new());
        assert_eq!(hit_ids(&hits), [good], "vector leg");
        assert_eq!(attempts, 1);
        assert_eq!(hit_ids(&fts_leg(&db, 1, &filters)), [good], "full-text leg");
    }

    /// `min_quality` alone is applied to the rows each leg read, so both have to read more
    /// than `limit` of them. It is on by default: this is every search without another
    /// filter, and the main thing [`search::FILTER_OVERFETCH_FACTOR`] is left for.
    #[test]
    fn min_quality_alone_reads_past_the_low_quality_chunks_in_front() {
        let db = db_with_384();
        let doc = add_document(&db, "a.md", None, None, &[], None);
        let low = search::FILTER_OVERFETCH_FACTOR - 1;
        add_crowd(&db, doc, 0, low, 0.1);
        let good = add_far_chunk(&db, doc, low as i32, 1.0);
        let filters = SearchFilters {
            min_quality: 0.3,
            ..Default::default()
        };

        let (hits, attempts) = vec_leg(&db, 1, &filters, &HashSet::new());
        assert_eq!(hit_ids(&hits), [good], "vector leg");
        assert_eq!(attempts, 1, "read in one page, not by widening");
        assert_eq!(hit_ids(&fts_leg(&db, 1, &filters)), [good], "full-text leg");
    }

    /// The document filters are checked again on the rows a leg read, although its SQL is
    /// limited to the scope already. Nothing that asks for a search can tell whether that
    /// check is there, so the legs are given what no caller gives them: a scope of every
    /// document beside a filter that lets one of the two through.
    #[test]
    fn each_leg_checks_its_rows_even_when_the_scope_holds_every_document() {
        for case in each_document_filter() {
            let db = db_with_a_crowd(CROWD, case.crowd_date);
            let everything = db
                .read_scope(&SearchFilters::default(), &HashSet::new())
                .unwrap();
            for one_per_document in [false, true] {
                let hits = db
                    .nearest_unvisited(
                        &dummy_embedding(0.5),
                        50,
                        one_per_document,
                        &case.filters(),
                        &everything,
                        &HashSet::new(),
                    )
                    .unwrap();
                assert_eq!(
                    hit_paths(&hits),
                    ["notes/wanted.md"],
                    "KNN, one_per_document {one_per_document}: {}",
                    case.name
                );
            }
            let hits = db
                .search_fts_candidates_parsed_pinned(
                    &parse_query("zebrafish"),
                    50,
                    &case.filters(),
                    FusionParams::default(),
                    Some(&everything),
                )
                .unwrap();
            assert_eq!(
                hit_paths(&hits),
                ["notes/wanted.md"],
                "full-text: {}",
                case.name
            );
        }
    }

    /// `min_quality` is on by default, so counting it as a scope would make every ordinary
    /// search read the documents table; `fields` alone keeps the path it has.
    #[test]
    fn min_quality_and_fields_alone_are_not_a_scope() {
        let status = field_map(&[("status", &["active"])]);
        for filters in [
            SearchFilters::default(),
            SearchFilters {
                min_quality: 0.3,
                ..Default::default()
            },
            SearchFilters {
                fields: Some(&status),
                ..Default::default()
            },
            SearchFilters {
                fields_not: Some(&status),
                ..Default::default()
            },
        ] {
            assert!(!filters.has_scope(), "{filters:?}");
        }
        for case in each_document_filter() {
            assert!(case.filters().has_scope(), "{}", case.name);
        }
    }

    /// With a scope the field filter is part of it: the KNN is asked once although fewer
    /// than `limit` chunks match, because nothing is dropped after it. (Without a scope the
    /// leg widens instead, see
    /// [`a_field_filter_that_empties_the_first_page_still_widens_to_the_match_past_it`].)
    #[test]
    fn a_scope_with_a_field_filter_asks_once() {
        let db = db_with_384();
        db.write_declared_fields(r#"["status"]"#).unwrap();
        let status = |path: &str, value: &str| {
            db.replace_document_fields(path, &[("status".to_string(), value.to_string())])
                .unwrap();
        };
        let big = add_document(&db, "big/crowd.md", Some("big"), None, &[], None);
        status("big/crowd.md", "active");
        add_crowd(&db, big, 0, 2 * CROWD, 1.0);
        for (path, value) in [("notes/new.md", "active"), ("notes/old.md", "deprecated")] {
            let doc = add_document(&db, path, Some("notes"), None, &[], None);
            status(path, value);
            add_far_chunk(&db, doc, 0, 1.0);
        }

        let active = field_map(&[("status", &["active"])]);
        let deprecated = field_map(&[("status", &["deprecated"])]);
        for filters in [
            SearchFilters {
                fields: Some(&active),
                ..category_filter("notes")
            },
            SearchFilters {
                fields_not: Some(&deprecated),
                ..category_filter("notes")
            },
        ] {
            let (hits, attempts) = vec_leg(&db, 2, &filters, &HashSet::new());
            assert_eq!(hit_paths(&hits), ["notes/new.md"], "vector leg");
            assert_eq!(attempts, 1, "a short page has read the scope to its end");
            assert_eq!(
                hit_paths(&fts_leg(&db, 2, &filters)),
                ["notes/new.md"],
                "full-text leg"
            );
        }
    }

    /// An excluded term is still applied after the KNN, so a page it emptied has to be
    /// widened inside a scope as it is without one, and no further than the scope goes.
    #[test]
    fn an_exclusion_inside_a_scope_still_widens() {
        let db = db_with_384();
        let big = add_document(&db, "big/crowd.md", Some("big"), None, &[], None);
        add_crowd(&db, big, 0, 3 * CROWD, 1.0);
        let notes = add_document(&db, "notes/a.md", Some("notes"), None, &[], None);
        let mut excluded: HashSet<i64> = add_crowd(&db, notes, 0, CROWD, 1.0).into_iter().collect();
        let behind = add_far_chunk(&db, notes, CROWD as i32, 1.0);

        let (hits, attempts) = vec_leg(&db, 1, &category_filter("notes"), &excluded);
        assert_eq!(hit_ids(&hits), [behind]);
        assert_eq!(attempts, 2, "the first page held excluded chunks only");

        excluded.insert(behind);
        let (hits, attempts) = vec_leg(&db, 1, &category_filter("notes"), &excluded);
        assert!(hits.is_empty());
        assert_eq!(attempts, 2, "the second page has read the scope to its end");
    }

    /// `min_quality` alone is still applied after the KNN. A row it rejects is lost with or
    /// without the exclusion, so it must not count as one the exclusion dropped: the leg
    /// would widen, and return a row the same query without the exclusion never returns.
    #[test]
    fn an_excluded_row_min_quality_also_rejects_does_not_widen() {
        let db = db_with_384();
        let doc = add_document(&db, "a.md", None, None, &[], None);
        let excluded: HashSet<i64> = add_crowd(&db, doc, 0, CROWD, 0.1).into_iter().collect();
        add_far_chunk(&db, doc, CROWD as i32, 1.0);
        let filters = SearchFilters {
            min_quality: 0.3,
            ..Default::default()
        };

        let (with_exclusion, attempts) = vec_leg(&db, 1, &filters, &excluded);
        let (without, attempts_without) = vec_leg(&db, 1, &filters, &HashSet::new());
        assert_eq!(hit_ids(&with_exclusion), hit_ids(&without));
        assert_eq!((attempts, attempts_without), (1, 1));
    }

    /// No matching document is an answer: nothing, and not "no filter".
    #[test]
    fn an_empty_scope_is_an_empty_answer() {
        let db = db_with_a_crowd(CROWD, "2025-06-01");
        let nowhere = category_filter("nowhere");
        let excluded = db.excluded_chunk_ids(Some("\"pond\"")).unwrap();
        assert_eq!(excluded.len(), 1, "fixture: the exclusion matches a chunk");

        for excluded in [&HashSet::new(), &excluded] {
            let (hits, attempts) = vec_leg(&db, 5, &nowhere, excluded);
            assert!(hits.is_empty(), "vector leg");
            assert_eq!(attempts, 1);
        }
        assert!(fts_leg(&db, 5, &nowhere).is_empty(), "full-text leg");

        // Taken for "no scope", the field filter would be the leg's own again, and the leg
        // would widen past the crowd, which matches it, for a chunk that is not there.
        db.write_declared_fields(r#"["status"]"#).unwrap();
        db.replace_document_fields(
            "big/crowd.md",
            &[("status".to_string(), "active".to_string())],
        )
        .unwrap();
        let active = field_map(&[("status", &["active"])]);
        let nowhere_active = SearchFilters {
            fields: Some(&active),
            ..nowhere.clone()
        };
        let (hits, attempts) = vec_leg(&db, 1, &nowhere_active, &HashSet::new());
        assert!(hits.is_empty(), "vector leg beside a field filter");
        assert_eq!(attempts, 1, "an empty scope is a scope");

        for query in ["zebrafish", "zebrafish -pond"] {
            let hits = db
                .search_hybrid(
                    query,
                    &dummy_embedding(0.5),
                    5,
                    &nowhere,
                    FusionParams::default(),
                )
                .unwrap();
            assert!(hits.is_empty(), "{query}");
        }
    }

    /// A filter every document passes returns what no filter returns, in the same order,
    /// equal distances and equal bm25 scores included.
    #[test]
    fn a_scope_of_every_document_changes_nothing() {
        let db = db_with_384();
        for d in 0..4 {
            let doc = add_document(&db, &format!("d{d}.md"), None, None, &[], None);
            for i in 0..10 {
                db.insert_chunk(
                    doc,
                    i,
                    None,
                    None,
                    if i % 2 == 0 { "zebrafish" } else { LONG_NOTE },
                    None,
                    // Four distances, each shared by chunks of every document.
                    &dummy_embedding(0.5 - (i % 4) as f32 * 0.01),
                    1.0,
                )
                .unwrap();
            }
        }
        let everything = path_globs(&["**"], &[]);
        let all = SearchFilters {
            path_globs: Some(&everything),
            ..Default::default()
        };
        let none = SearchFilters::default();
        for limit in [1, 3, 7, 25, 40, 100] {
            assert_eq!(
                hit_ids(&vec_leg(&db, limit, &all, &HashSet::new()).0),
                hit_ids(&vec_leg(&db, limit, &none, &HashSet::new()).0),
                "vector leg, limit {limit}"
            );
            assert_eq!(
                hit_ids(&fts_leg(&db, limit, &all)),
                hit_ids(&fts_leg(&db, limit, &none)),
                "full-text leg, limit {limit}"
            );
            let hybrid = |filters: &SearchFilters<'_>| {
                db.search_hybrid_candidates(
                    "zebrafish",
                    &dummy_embedding(0.5),
                    limit,
                    filters,
                    FusionParams::default(),
                )
                .unwrap()
            };
            assert_eq!(
                hit_ids(&hybrid(&all)),
                hit_ids(&hybrid(&none)),
                "hybrid, limit {limit}"
            );
        }
    }

    /// A document without a category, topic, date or tags: outside a filter that asks for
    /// one, inside every other. The scope is built by the same check as before it existed,
    /// so a NULL is decided there and not by a comparison in SQL.
    #[test]
    fn documents_without_the_key_follow_the_same_rule_in_the_scope() {
        let db = db_with_384();
        let full = add_document(
            &db,
            "docs/full.md",
            Some("notes"),
            Some("wanted"),
            &["keep", "shared"],
            Some("2026-06-01"),
        );
        let bare = add_document(&db, "docs/bare.md", None, None, &[], None);
        add_far_chunk(&db, full, 0, 1.0);
        add_far_chunk(&db, bare, 0, 1.0);
        db.execute_for_test("UPDATE documents SET tags = NULL WHERE path = 'docs/bare.md'")
            .unwrap();

        const FULL: &str = "docs/full.md";
        const BARE: &str = "docs/bare.md";
        for case in each_document_filter() {
            let expected: &[&str] = match case.name {
                "path include" => &[],
                "path exclude only" => &[BARE, FULL],
                _ => &[FULL],
            };
            let [vec_paths, fts_paths] = paths_of_both_legs(&db, &case.filters());
            assert_eq!(vec_paths, expected, "vector leg: {}", case.name);
            assert_eq!(fts_paths, expected, "full-text leg: {}", case.name);
        }
    }

    /// Only the statement that reads the scope sees a document with malformed tags when a
    /// tag filter is on, so it has to be the one that counts it: once per search. Without a
    /// tag filter it decodes no tags, and the count is the legs' own, once per chunk read.
    #[test]
    fn malformed_tags_are_counted_once_per_search_under_a_tag_filter() {
        let db = db_with_384();
        let good = add_document(&db, "good.md", Some("notes"), None, &["keep"], None);
        add_far_chunk(&db, good, 0, 1.0);
        let broken = add_document(&db, "broken.md", Some("notes"), None, &["keep"], None);
        add_crowd(&db, broken, 0, 3, 1.0);
        db.execute_for_test("UPDATE documents SET tags = '[\"keep\"' WHERE path = 'broken.md'")
            .unwrap();

        let keep = ["keep".to_string()];
        let counted = |filters: &SearchFilters<'_>| {
            let before = db.tags_parse_failure_count();
            let hits = db
                .search_hybrid(
                    "zebrafish",
                    &dummy_embedding(0.5),
                    10,
                    filters,
                    FusionParams::default(),
                )
                .unwrap();
            (hits.len(), db.tags_parse_failure_count() - before)
        };
        assert_eq!(
            counted(&SearchFilters {
                tags_any: &keep,
                ..Default::default()
            }),
            (1, 1),
            "tags_any: the good document, and the broken one counted once"
        );
        assert_eq!(
            counted(&SearchFilters {
                tags_all: &keep,
                ..Default::default()
            }),
            (1, 1),
            "tags_all"
        );
        assert_eq!(
            counted(&SearchFilters {
                tags_any: &keep,
                ..category_filter("elsewhere")
            }),
            (0, 0),
            "a document another filter rejects has its tags left alone"
        );
        assert_eq!(
            counted(&category_filter("notes")),
            (4, 6),
            "no tag filter: three broken chunks read by each of the two legs, none by the scope"
        );
    }

    /// Turns the trace of [`record_traced_sql`] on and forgets what it held.
    fn start_tracing(db: &mut Database) {
        TRACED_SQL.with(|v| v.borrow_mut().clear());
        db.conn
            .trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
                Some(record_traced_sql),
            )
            .unwrap();
    }

    /// The traced statements since the last call, without the ones FTS5 issues itself
    /// (it marks those with a leading `--`).
    fn take_traced_statements() -> Vec<String> {
        TRACED_SQL.with(|v| {
            v.borrow_mut()
                .drain(..)
                .map(|sql| sql.trim_start().to_string())
                .filter(|sql| !sql.starts_with("--"))
                .collect()
        })
    }

    /// A search with a scope reads the documents once, for both legs, inside one snapshot.
    /// A leg that read its own could be given other documents than the first one.
    #[test]
    fn a_scoped_hybrid_search_reads_one_snapshot() {
        let mut db = db_with_a_crowd(CROWD, "2025-06-01");
        db.write_declared_fields(r#"["status"]"#).unwrap();
        db.replace_document_fields(
            "notes/wanted.md",
            &[("status".to_string(), "active".to_string())],
        )
        .unwrap();
        let active = field_map(&[("status", &["active"])]);
        start_tracing(&mut db);
        let search = |filters: &SearchFilters<'_>| {
            let hits = db
                .search_hybrid(
                    "zebrafish",
                    &dummy_embedding(0.5),
                    5,
                    filters,
                    FusionParams::default(),
                )
                .unwrap();
            assert_eq!(hits.len(), 1);
            take_traced_statements()
        };
        let resolves = |traced: &[String]| {
            traced
                .iter()
                .filter(|s| s.contains("FROM documents d"))
                .count()
        };

        let traced = search(&category_filter("notes"));
        assert_eq!(
            traced.len(),
            5,
            "BEGIN, the scope, two legs, COMMIT: {traced:?}"
        );
        assert!(traced[0].starts_with("BEGIN"), "{traced:?}");
        assert!(traced[4].starts_with("COMMIT"), "{traced:?}");
        assert_eq!(resolves(&traced), 1, "{traced:?}");

        // Beside a field filter as well, whose snapshot must not be opened inside this one.
        let traced = search(&SearchFilters {
            fields: Some(&active),
            ..category_filter("notes")
        });
        assert!(traced[0].starts_with("BEGIN"), "{traced:?}");
        assert!(traced[traced.len() - 1].starts_with("COMMIT"), "{traced:?}");
        assert_eq!(resolves(&traced), 1, "{traced:?}");

        // Inside a transaction of the caller there is nothing to open and nothing to end.
        let tx = db.begin_transaction().unwrap();
        take_traced_statements();
        let traced = search(&category_filter("notes"));
        assert_eq!(traced.len(), 3, "the scope and two legs: {traced:?}");
        assert_eq!(resolves(&traced), 1, "{traced:?}");
        assert!(!db.conn.is_autocommit(), "the caller's transaction is open");
        tx.commit().unwrap();
    }

    /// The default search has a `min_quality` and nothing else: the two statements of
    /// [`a_hybrid_search_issues_two_statements_whatever_it_is_asked`], with no scope read
    /// and no transaction opened for it.
    #[test]
    fn a_min_quality_search_still_issues_two_statements() {
        let mut db = db_with_a_crowd(CROWD, "2025-06-01");
        start_tracing(&mut db);
        db.search_hybrid(
            "zebrafish",
            &dummy_embedding(0.5),
            5,
            &SearchFilters {
                min_quality: 0.3,
                ..Default::default()
            },
            FusionParams::default(),
        )
        .unwrap();
        let traced = take_traced_statements();
        assert_eq!(traced.len(), 2, "{traced:?}");
    }

    /// The front ends hold [`Database::field_filter_snapshot`] until the answer is ready,
    /// reranker included. A category filter must not make them hold a read transaction that
    /// long; the snapshot of its scope is opened and closed around the legs.
    #[test]
    fn a_category_filter_opens_no_request_wide_snapshot() {
        let db = db_with_a_crowd(CROWD, "2025-06-01");
        let filters = category_filter("notes");
        assert!(db.field_filter_snapshot(&filters).unwrap().is_none());
        db.search_hybrid(
            "zebrafish",
            &dummy_embedding(0.5),
            5,
            &filters,
            FusionParams::default(),
        )
        .unwrap();
        assert!(
            db.conn.is_autocommit(),
            "the legs' snapshot ends with the legs"
        );
    }

    thread_local! {
        /// Rows the KNN statements returned while [`count_traced_knn_rows`] was the trace.
        static TRACED_KNN_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn count_traced_knn_rows(evt: rusqlite::trace::TraceEvent<'_>) {
        if let rusqlite::trace::TraceEvent::Row(stmt) = evt
            && stmt.sql().contains("FROM vec_chunks v")
        {
            TRACED_KNN_ROWS.with(|c| c.set(c.get() + 1));
        }
    }

    /// `one_per_document` lets the KNN pick thousands of chunks to find a few documents. The
    /// document is chosen on the ids, before the chunk text is read: a row that reached
    /// groove only to be skipped would have carried its text through the sort of the whole
    /// KNN.
    ///
    /// Not seen here: the reader stops at `limit` rows by itself, so a statement that had
    /// more to give counts the same. That is
    /// [`one_chunk_per_document_reads_the_text_of_limit_chunks_only`].
    #[test]
    fn one_chunk_per_document_reads_no_row_it_does_not_return() {
        let mut db = db_with_a_crowd(CROWD, "2025-06-01");
        db.conn
            .trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_ROW,
                Some(count_traced_knn_rows),
            )
            .unwrap();
        let filters = SearchFilters::default();
        let scope = db.read_scope(&filters, &HashSet::new()).unwrap();
        for (limit, expected) in [
            (1, vec!["big/crowd.md"]),
            (5, vec!["big/crowd.md", "notes/wanted.md"]),
        ] {
            TRACED_KNN_ROWS.with(|c| c.set(0));
            let hits = db
                .nearest_unvisited(
                    &dummy_embedding(0.5),
                    limit,
                    true,
                    &filters,
                    &scope,
                    &HashSet::new(),
                )
                .unwrap();
            assert_eq!(hit_paths(&hits), expected);
            assert_eq!(
                TRACED_KNN_ROWS.with(|c| c.get()),
                expected.len(),
                "limit {limit}"
            );
        }
    }

    /// The `LIMIT` of that statement is inside it, before the chunk text is joined. Without
    /// it the answer is the same, but one chunk of every document the KNN reached has its
    /// text read and sorted, on every expansion of a walk. To see past the reader, which
    /// stops at `limit` rows it has *kept*, the nearest document is one that a filter
    /// rejects after the read: the statement has then nothing left to give.
    #[test]
    fn one_chunk_per_document_reads_the_text_of_limit_chunks_only() {
        let mut db = db_with_a_crowd(CROWD, "2025-06-01");
        db.conn
            .trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_ROW,
                Some(count_traced_knn_rows),
            )
            .unwrap();
        let everything = db
            .read_scope(&SearchFilters::default(), &HashSet::new())
            .unwrap();
        for (limit, rows, expected) in [(1, 1, vec![]), (2, 2, vec!["notes/wanted.md"])] {
            TRACED_KNN_ROWS.with(|c| c.set(0));
            let hits = db
                .nearest_unvisited(
                    &dummy_embedding(0.5),
                    limit,
                    true,
                    &category_filter("notes"),
                    &everything,
                    &HashSet::new(),
                )
                .unwrap();
            assert_eq!(TRACED_KNN_ROWS.with(|c| c.get()), rows, "limit {limit}");
            assert_eq!(hit_paths(&hits), expected, "limit {limit}");
        }
    }

    /// The same nearest chunk whichever way it is asked for, and the distance that goes with
    /// it: the statement that keeps one chunk per document has its own text.
    #[test]
    fn one_chunk_per_document_is_the_nearest_one_with_its_own_distance() {
        let db = db_with_384();
        // The nearer document comes second, so its chunks have the higher ids.
        for (path, values) in [
            ("a.md", [0.20_f32, 0.10, 0.45]),
            ("b.md", [0.40, 0.49, 0.30]),
        ] {
            let id = add_document(&db, path, None, None, &[], None);
            for (i, value) in values.into_iter().enumerate() {
                db.insert_chunk(
                    id,
                    i as i32,
                    None,
                    None,
                    &format!("{path} at {value}"),
                    None,
                    &dummy_embedding(value),
                    1.0,
                )
                .unwrap();
            }
        }
        let filters = SearchFilters::default();
        let scope = db.read_scope(&filters, &HashSet::new()).unwrap();
        let ask = |limit: u32, one_per_document: bool, visited: &HashSet<i64>| {
            db.nearest_unvisited(
                &dummy_embedding(0.5),
                limit,
                one_per_document,
                &filters,
                &scope,
                visited,
            )
            .unwrap()
            .into_iter()
            .map(|(id, r)| (id, r.content, r.score))
            .collect::<Vec<_>>()
        };
        fn texts(hits: &[(i64, String, f32)]) -> Vec<&str> {
            hits.iter().map(|(_, text, _)| text.as_str()).collect()
        }
        let nothing = HashSet::new();

        let one_each = ask(2, true, &nothing);
        assert_eq!(texts(&one_each), ["b.md at 0.49", "a.md at 0.45"]);
        assert_eq!(
            one_each,
            ask(2, false, &nothing),
            "these two are the nearest chunks of all, so the other statement agrees"
        );
        assert_eq!(
            ask(1, true, &nothing),
            one_each[..1],
            "a smaller limit keeps the nearer document, not the older one"
        );

        // Without its nearest chunk, a document stands with the next one.
        let visited = HashSet::from([one_each[0].0]);
        assert_eq!(
            texts(&ask(2, true, &visited)),
            ["a.md at 0.45", "b.md at 0.4"]
        );
    }

    /// The documents a walk may reach are read once for the whole walk, not per expansion.
    #[test]
    fn a_connection_graph_reads_its_documents_once() {
        let mut db = db_with_a_crowd(CROWD, "2025-06-01");
        start_tracing(&mut db);
        for dedup_by_path in [false, true] {
            let g = crate::graph::build_connection_graph(
                &db,
                "big/crowd.md",
                &crate::graph::GraphOptions {
                    min_similarity: 0.0,
                    dedup_by_path,
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(g.stats.knn_queries > 1);
            let traced = take_traced_statements();
            assert_eq!(
                traced
                    .iter()
                    .filter(|s| s.contains("FROM documents d"))
                    .count(),
                1,
                "{traced:?}"
            );
        }
    }
}

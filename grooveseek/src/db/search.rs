//! Retrieval for [`Database`]: vector KNN, FTS5 candidates, and the RRF fusion
//! that merges them.
//!
//! This is the half of the module whose behaviour is observable as a *number* —
//! `groove eval` and `groove tune` measure exactly what these methods return —
//! so it is worth keeping apart from the storage code that feeds it.
//!
//! Split out of `db.rs` in AU-25 (PR-2). The methods are byte-identical to
//! their previous form and keep their existing visibility: an inherent method's
//! `pub` / `pub(crate)` does not depend on which module its `impl` block sits
//! in, so no call site outside this crate's `db` module changed.
//!
//! What stayed behind in `db.rs`, and why: `VEC_KNN_MAX_K` (also used by the
//! storage half) and `FTS_CANDIDATE_CALLS` — that one is named by path from
//! `tune.rs` (`crate::db::FTS_CANDIDATE_CALLS`), so moving it would break the
//! AU-22 round-trip guard that counts FTS calls during a sweep.
//!
//! Parsing a user query — the FTS5 MATCH expression it compiles to, the terms
//! it excludes, and the text an embedder should see — lives in the sibling
//! module [`super::fts_query`] (feature-48, v0.16.0; exclusions in feature-55).
//! `db.rs` re-exports [`crate::db::ParsedQuery`] and [`crate::db::parse_query`]
//! from it, and this module sees both through the `use super::*;` below.
//!
//! A hybrid search parses **once inside this layer**:
//! [`Database::search_split_candidates`] parses the raw string it was given and
//! hands the same [`ParsedQuery`] to both halves, so the phrases the full-text
//! half searched for and the ids the vector half dropped cannot come from two
//! different readings of it. The request as a whole is parsed at the entry
//! point as well — that parse is what the embedder, the reranker and the spans
//! see — and the two readings agree because [`crate::db::parse_query`] is pure,
//! not because there is only one of them. The single-leg entry points
//! ([`crate::db::Database::search_fts_candidates`],
//! [`crate::db::Database::count_fts_matches`]) parse for themselves — they are
//! [`crate::tune`]'s, and have no second half to agree with.

// The parent module is what this file was carved out of, so it keeps seeing
// exactly what it saw before. A hand-written list would be a second thing to
// maintain and, on a move this size, a place to silently drop a name.
use super::*;
/// filter か除外があるときに KNN / FTS から取る候補の倍率。SQL が返した行を Rust 側で
/// 落としても `limit` 件に届くよう、多めに取る。
///
/// 文書を選ぶ filter (category / topic / path_globs / tags / date) は [`DocumentScope`] として
/// SQL の中で先に効くので、この倍率に頼るのは `min_quality` だけの検索、`fields` /
/// `fields_not` だけの検索、除外である。scope があるときも倍率は外さない: `chunk_id IN` が
/// KNN の前に効くのは sqlite-vec の実装によるもので、それが失われたときの控えになる。
///
/// `pub(super)` なのは、除外の再取得テストが「最初の枠を埋め尽くす数」をこの値から
/// 導くため — 10 を書き写すと、倍率を変えた日にテストが黙って意味を失う。
pub(super) const FILTER_OVERFETCH_FACTOR: u32 = 10;
const FILTER_OVERFETCH_CAP: u32 = 10_000;

/// The one sentence a `fields` / `fields_not` filter is refused with while the
/// index has no recorded declared-field set (feature-58, codex P2 round 10 on
/// PR #291; see [`Database::refuse_field_filters_while_pending`]). `pub` so the
/// subprocess tests assert the CLI's stderr and the MCP tool's error envelope
/// against the same text rather than two copies of it.
pub const FIELD_FILTERS_PENDING: &str = "fields / fields_not cannot be applied: the index has \
    no recorded declared-field set (a `groove index` run is in progress, was interrupted, or \
    has not run since the index was created); let `groove index` complete and retry";

/// The `AND …` text and the values to bind for the declared-field filters
/// (feature-58), numbered from `first`. Three statements append this to their
/// `WHERE`: the one that reads a scope ([`Database::read_scope`], from `?1`) and, in a
/// search without a scope, the vector leg (from `?3`) and the FTS leg (from `?6`). The
/// parameters are **numbered** because a bare `?` would be counted
/// again where `bm25(...)` repeats in `ORDER BY` (the warning above the FTS
/// query). Every value goes through a bind, never into the SQL text.
fn field_predicates(
    first: usize,
    fields: Option<&FieldFilters>,
    fields_not: Option<&FieldFilters>,
) -> (String, Vec<rusqlite::types::Value>) {
    fn push(
        n: &mut usize,
        map: Option<&FieldFilters>,
        keyword: &str,
        sql: &mut String,
        binds: &mut Vec<rusqlite::types::Value>,
    ) {
        for (key, values) in map.into_iter().flatten() {
            if values.is_empty() {
                continue;
            }
            let key_slot = *n;
            *n += 1;
            let value_slots: Vec<String> = values
                .iter()
                .map(|_| {
                    let slot = *n;
                    *n += 1;
                    format!("?{slot}")
                })
                .collect();
            sql.push_str(&format!(
                " AND {keyword} (SELECT 1 FROM document_fields df \
                 WHERE df.document_id = d.id AND df.key = ?{key_slot} AND df.value IN ({}))",
                value_slots.join(", ")
            ));
            binds.push(rusqlite::types::Value::Text(key.clone()));
            binds.extend(
                values
                    .iter()
                    .map(|v| rusqlite::types::Value::Text(v.clone())),
            );
        }
    }
    let mut sql = String::new();
    let mut binds = Vec::new();
    let mut n = first;
    push(&mut n, fields, "EXISTS", &mut sql, &mut binds);
    push(&mut n, fields_not, "NOT EXISTS", &mut sql, &mut binds);
    (sql, binds)
}

/// `any_pool` が空なら常に pass (= フィルタ無効)。
fn matches_tags_any(hit_tags: &[String], any_pool: &[String]) -> bool {
    if any_pool.is_empty() {
        return true;
    }
    any_pool.iter().any(|t| hit_tags.contains(t))
}

/// `tags_all` フィルタ: `all_pool` に含まれるすべての tag を hit が持っていれば pass。
/// `all_pool` が空なら常に pass。
fn matches_tags_all(hit_tags: &[String], all_pool: &[String]) -> bool {
    if all_pool.is_empty() {
        return true;
    }
    all_pool.iter().all(|t| hit_tags.contains(t))
}

/// date filter: hit の date 文字列が `[from, to]` の範囲内 (lex 比較)。
/// from / to が両方 None なら常に pass。date 欠損 (None) は strict に reject。
fn matches_date_range(hit_date: Option<&str>, from: Option<&str>, to: Option<&str>) -> bool {
    if from.is_none() && to.is_none() {
        return true;
    }
    let Some(d) = hit_date else {
        return false; // 欠損は strict 排除
    };
    if let Some(f) = from
        && d < f
    {
        return false;
    }
    if let Some(t) = to
        && d > t
    {
        return false;
    }
    true
}

/// Whether a document is inside the filters that read its row as it is stored:
/// `category`, `topic`, `path_globs` and the date bounds. [`tags_pass`] is the other
/// half; it is separate because the tags have to be decoded first, and a document this
/// half rejects need not be.
///
/// The one place these filters are decided: for [`Database::resolve_scope`], which picks
/// the documents a search is about, and for the rows both legs return. The legs ask again
/// although their SQL is already limited to the scope, so that a document outside the
/// filters is never returned even if that limit is lost. A document without the value a
/// filter asks about (NULL) is outside that filter.
fn document_passes(
    filters: &SearchFilters<'_>,
    path: &str,
    category: Option<&str>,
    topic: Option<&str>,
    date: Option<&str>,
) -> bool {
    filters.category.is_none_or(|c| category == Some(c))
        && filters.topic.is_none_or(|t| topic == Some(t))
        && filters.path_globs.is_none_or(|g| g.matches(path))
        && matches_date_range(date, filters.date_from, filters.date_to)
}

/// Whether a document's decoded tags are inside `tags_any` and `tags_all`; the other half
/// of [`document_passes`].
fn tags_pass(filters: &SearchFilters<'_>, tags: &[String]) -> bool {
    matches_tags_any(tags, filters.tags_any) && matches_tags_all(tags, filters.tags_all)
}

/// The documents one search is about, as [`Database::read_scope`] read them: both legs
/// take their candidates from these documents only (kuriya 1327), so a large file outside
/// the filters cannot take the places of chunks inside them. A connection graph has one for
/// the whole walk (kuriya 1326): the documents it may still reach.
///
/// An empty list is a scope that holds nothing. The absence of a scope is `None` around
/// this type, and means every document.
pub(crate) struct DocumentScope {
    ids: Vec<i64>,
}

/// Ids as one JSON array, read in SQL through `json_each`: one parameter whatever their
/// number.
fn json_ids(ids: &impl serde::Serialize) -> Result<rusqlite::types::Value> {
    Ok(rusqlite::types::Value::Text(serde_json::to_string(ids)?))
}

impl DocumentScope {
    /// Takes one document out, for a walk that wants no more chunks of it.
    pub(crate) fn remove(&mut self, document_id: i64) {
        self.ids.retain(|id| *id != document_id);
    }

    /// The `AND ...` text that makes a KNN choose among the chunks of this scope, and the
    /// values to bind, numbered from `first` (see [`field_predicates`] for why numbered).
    /// `visited` are chunks of the scope the KNN must not choose; a search has none.
    ///
    /// **`v.chunk_id IN (SELECT ...)` has to be spelled exactly so.** It is the form
    /// sqlite-vec takes over and applies before it picks the `k` nearest. `c.id` is the
    /// same number through the join and `+v.chunk_id` the same expression, and either one
    /// runs without an error, but only on the `k` rows that have already been picked: the
    /// defect this exists to fix, back again. sqlite-vec takes one such list per query, so
    /// a further condition goes inside this sub-select, not beside it.
    ///
    /// `min_quality` is in it because low-quality chunks of a matching document would take
    /// the places too. A `NOT IN` over the low ones, not `quality_score >=` on `sc`: both
    /// sub-selects then read an index alone, and no chunk body.
    fn knn_predicate(
        &self,
        first: usize,
        min_quality: f32,
        visited: &HashSet<i64>,
    ) -> Result<(String, Vec<rusqlite::types::Value>)> {
        let mut binds = vec![json_ids(&self.ids)?];
        let mut left_out = String::new();
        if min_quality > 0.0 {
            left_out.push_str(&format!(
                "
                AND sc.id NOT IN (SELECT lq.id FROM chunks lq WHERE lq.quality_score < ?{})",
                first + binds.len()
            ));
            binds.push(rusqlite::types::Value::Real(f64::from(min_quality)));
        }
        if !visited.is_empty() {
            left_out.push_str(&format!(
                "
                AND sc.id NOT IN (SELECT value FROM json_each(?{}))",
                first + binds.len()
            ));
            binds.push(json_ids(visited)?);
        }
        let sql = format!(
            "
              AND v.chunk_id IN (
                SELECT sc.id FROM chunks sc
                WHERE sc.document_id IN (SELECT value FROM json_each(?{first})){left_out}
              )"
        );
        Ok((sql, binds))
    }

    /// The same for the full-text query, whose `LIMIT` counts the rows that are left after
    /// its `WHERE`. The `+` keeps SQLite from starting at the documents: the full-text
    /// index stays the table the query is driven by.
    fn fts_predicate(
        &self,
        first: usize,
        min_quality: f32,
    ) -> Result<(String, Vec<rusqlite::types::Value>)> {
        let mut binds = vec![json_ids(&self.ids)?];
        let mut sql = format!(" AND +c.document_id IN (SELECT value FROM json_each(?{first}))");
        if min_quality > 0.0 {
            sql.push_str(&format!(" AND c.quality_score >= ?{}", first + 1));
            binds.push(rusqlite::types::Value::Real(f64::from(min_quality)));
        }
        Ok((sql, binds))
    }
}

/// One KNN, as [`Database::fetch_vec_page`] is asked for it.
struct VecPageRequest<'a> {
    /// The `k` of the KNN: how many of the nearest chunks it picks. At most
    /// [`VEC_KNN_MAX_K`].
    fetch_k: u32,
    /// Reading stops once this many rows have been kept.
    limit: u32,
    filters: &'a SearchFilters<'a>,
    /// Chunks dropped from the rows of the KNN, and counted
    /// ([`VecPage::dropped_by_exclusion`]).
    excluded: &'a HashSet<i64>,
    /// The documents the KNN chooses among, when they are not all of them.
    scope: Option<&'a DocumentScope>,
    /// Chunks the KNN does not choose at all. A part of the condition a scope adds, so they
    /// need one.
    visited: &'a HashSet<i64>,
    /// Of the `fetch_k` nearest chunks, keep the nearest one of each document. It is done
    /// in SQL, on the ids alone (see [`Database::fetch_vec_page`]), and needs a scope too:
    /// the field filters of a search without one name a table that statement joins later.
    one_per_document: bool,
}

/// [`Database::fetch_vec_page`] が KNN 1 回から持ち帰るもの。
///
/// 3 要素の tuple にすると呼び出し側で `.0` / `.1` の意味が読めなくなる。どれも
/// 「もう一度引くべきか」を決める材料なので、名前を付けて 1 個で返す。
struct VecPage {
    /// クエリから読んだ行数。`fetch_k` に満たなければ、探す範囲 (scope、無ければ corpus) を
    /// 読み切っている。そう言えない場合が 2 つある: scope なしで field filter があるとき
    /// (KNN の後で SQL が落とした行を数えない) と、[`VecPageRequest::one_per_document`] のとき
    /// (SQL が返すのは文書ごとに 1 行、多くても `limit` 行)。
    rows_seen: usize,
    /// そのうち、**filter をすべて通ったうえで** `excluded` に載っていたので落とした
    /// 行数。filter が先に落とした行は数えない — その行は除外の有無に関わらず失われる。
    /// **0 なら、足りないのは除外のせいではない**。
    dropped_by_exclusion: usize,
    /// 行ごとの連言 (filter 群 → 除外) を通った候補。
    hits: Vec<(i64, SearchResult)>,
}

impl Database {
    /// ベクトル単体類似検索。最大 `limit` 件を距離昇順 (小さい = より類似) で返す。
    ///
    /// `search_hybrid` とのロジック統一のため、内部では [`Self::search_vec_candidates`]
    /// に委譲し、`chunk_id` を剥いだ `SearchResult` のみを返す。
    /// 主に単体ベクトル検索のテスト / ツール用途で残している。
    pub fn search_similar(
        &self,
        query_embedding: &[f32],
        limit: u32,
        filters: &SearchFilters<'_>,
    ) -> Result<Vec<SearchResult>> {
        let hits = self.search_vec_candidates(query_embedding, limit, filters)?;
        Ok(hits.into_iter().map(|(_, r)| r).collect())
    }

    /// FTS5 側の候補検索。最大 `limit` 件を bm25 昇順 (小さい = 関連度高) で返す。
    /// 返値は `(chunk_id, SearchResult の雛形)` のタプル列 (`score` は bm25)。
    ///
    /// [`Self::search_vec_candidates`] と同様に、文書を選ぶ filter は SQL の `LIMIT` より前に
    /// 効く ([`DocumentScope`])。filter があるときは [`FILTER_OVERFETCH_FACTOR`] 倍を
    /// 取りに行き、`min_quality` だけの検索は Rust 側で絞り込む。
    ///
    /// `fusion` の bm25 列重みが `bm25()` の第 2〜4 引数として渡る (feature-47)。
    ///
    /// **`fusion.rrf_k` はここでは読まない。** `tune::build_metric_table` はその
    /// 前提で、同じ重み組の 6 つの `rrf_k` 条件に対して 1 回しか本関数を呼ばず、
    /// 384 条件を 64 往復で埋める。読むようになれば掃引結果は静かに誤りになる
    /// ので、`tune` 側に不変条件そのものを述べる回帰テストがある (AU-22)。
    pub(crate) fn search_fts_candidates(
        &self,
        query_text: &str,
        limit: u32,
        filters: &SearchFilters<'_>,
        fusion: FusionParams,
    ) -> Result<Vec<(i64, SearchResult)>> {
        self.search_fts_candidates_parsed(&parse_query(query_text), limit, filters, fusion)
    }

    /// [`Self::search_fts_candidates`] の本体。解析済みのクエリを受ける形。
    ///
    /// [`Self::search_split_candidates`] は vector 半身と同じ [`ParsedQuery`] をここへ渡す。
    /// 文字列から作り直すと、除外に使う式と FTS が探す式が別々の解析結果になり得る。
    ///
    /// 除外がある場合の MATCH 式は `(正) NOT (負)` で、`NOT` は**式の中**にあるので
    /// SQL の `LIMIT` は除外**後**の行に効く (公式 docs に記述が無いので、`db.rs` の
    /// test module にある `the_limit_is_applied_after_the_exclusion_not_before` が
    /// 実 SQLite で固定している)。
    pub(crate) fn search_fts_candidates_parsed(
        &self,
        query: &ParsedQuery<'_>,
        limit: u32,
        filters: &SearchFilters<'_>,
        fusion: FusionParams,
    ) -> Result<Vec<(i64, SearchResult)>> {
        // Pin the snapshot for the pending check, the scope and the query (see `leg_snapshot`).
        let snapshot = self.leg_snapshot(filters)?;
        let scope = self.resolve_scope(filters)?;
        let hits = self.search_fts_candidates_parsed_pinned(
            query,
            limit,
            filters,
            fusion,
            scope.as_ref(),
        )?;
        if let Some(tx) = snapshot {
            tx.commit()?;
        }
        Ok(hits)
    }

    /// The body of [`Self::search_fts_candidates_parsed`], run inside whatever snapshot
    /// that wrapper (or the hybrid path) opened and on the scope it resolved there:
    /// `scope` is what [`Self::resolve_scope`] returned for the same `filters`.
    ///
    /// `pub(super)` for the tests of [`crate::db`] only: one of them hands it a scope wider
    /// than `filters`, which no caller does.
    pub(super) fn search_fts_candidates_parsed_pinned(
        &self,
        query: &ParsedQuery<'_>,
        limit: u32,
        filters: &SearchFilters<'_>,
        fusion: FusionParams,
        scope: Option<&DocumentScope>,
    ) -> Result<Vec<(i64, SearchResult)>> {
        #[cfg(test)]
        FTS_CANDIDATE_CALLS.with(|c| c.set(c.get() + 1));
        self.refuse_field_filters_while_pending(filters.fields, filters.fields_not)?;
        // 切り詰めの警告は 1 検索 1 回。ここが「クエリを FTS に投げる」唯一の経路。
        query.warn_if_truncated();
        let Some(fts_query) = query.match_expr() else {
            return Ok(Vec::new());
        };

        // filter 指定があれば over-fetch する (詳細は SearchFilters::has_any)。
        let fetch_limit = if filters.has_any() {
            limit
                .saturating_mul(FILTER_OVERFETCH_FACTOR)
                .min(FILTER_OVERFETCH_CAP)
        } else {
            limit
        };

        // bm25 に column weight を与え、見出し一致を優遇する。
        // 引数順は FTS5 の CREATE VIRTUAL TABLE の列宣言順 (heading, context, content)。
        //
        // feature-47 D-4: 重みは **番号付き** bind parameter で渡す。匿名 `?` は
        // SELECT と ORDER BY で別々に採番されて既存の `?1`/`?2` と衝突し
        // "statement uses 6, 5 supplied" になるため使ってはならない。`?6` 以降は
        // `DocumentScope::fts_predicate` か `field_predicates` が同じ理由で採番する。
        // NaN / inf は bind 経路を silent に通ってしまうので、値域の防波堤は
        // `Config::validate()` 唯一 (D-2 / E-2)。
        // A scope already holds the `fields` / `fields_not` filters.
        let (pred, pred_binds) = match scope {
            Some(scope) => scope.fts_predicate(6, filters.min_quality)?,
            None => field_predicates(6, filters.fields, filters.fields_not),
        };
        let sql = format!(
            "SELECT c.id, bm25(fts_chunks, ?3, ?4, ?5) AS score,
                   c.content, c.heading, c.quality_score, c.document_id,
                   d.path, d.title, d.topic, d.date, d.category, d.tags, c.context_text,
                   c.start_line, c.end_line, c.symbol_kind, c.table_rows
            FROM fts_chunks f
            JOIN chunks c ON c.id = f.rowid
            JOIN documents d ON d.id = c.document_id
            WHERE fts_chunks MATCH ?1{pred}
            ORDER BY bm25(fts_chunks, ?3, ?4, ?5)
            LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        // f64 へ拡幅してから bind する。sqlite3_value_double が受けるのは double
        // であり、f32 → f64 は値を変えない (2.0 / 1.0 / 0.5 / 4.0 いずれも厳密表現)。
        let mut binds: Vec<rusqlite::types::Value> = vec![
            rusqlite::types::Value::Text(fts_query),
            rusqlite::types::Value::Integer(i64::from(fetch_limit)),
            rusqlite::types::Value::Real(fusion.bm25_heading_weight as f64),
            rusqlite::types::Value::Real(fusion.bm25_context_weight as f64),
            rusqlite::types::Value::Real(fusion.bm25_content_weight as f64),
        ];
        binds.extend(pred_binds);
        let rows = stmt.query_map(rusqlite::params_from_iter(binds.iter()), |row| {
            let chunk_id: i64 = row.get(0)?;
            let score: f32 = row.get(1)?;
            Ok((
                chunk_id,
                score,
                row.get::<_, String>(2)?,          // content
                row.get::<_, Option<String>>(3)?,  // heading
                row.get::<_, f32>(4)?,             // quality_score
                row.get::<_, i64>(5)?,             // document_id (F-41)
                row.get::<_, String>(6)?,          // path
                row.get::<_, Option<String>>(7)?,  // title
                row.get::<_, Option<String>>(8)?,  // topic
                row.get::<_, Option<String>>(9)?,  // date
                row.get::<_, Option<String>>(10)?, // category
                row.get::<_, Option<String>>(11)?, // tags (JSON)
                row.get::<_, Option<String>>(12)?, // context_text
                // (feature-56) NULL on every prose chunk, and on code chunks written
                // before these columns existed.
                row.get::<_, Option<u32>>(13)?,    // start_line
                row.get::<_, Option<u32>>(14)?,    // end_line
                row.get::<_, Option<String>>(15)?, // symbol_kind
                row.get::<_, Option<String>>(16)?, // table_rows (JSON, feature-66)
            ))
        })?;

        let mut results = Vec::new();
        for row in rows {
            let (
                chunk_id,
                score,
                content,
                heading,
                quality_score,
                doc_id,
                path,
                title,
                r_topic,
                date,
                r_category,
                tags_json,
                context_text,
                start_line,
                end_line,
                symbol_kind,
                table_rows_raw,
            ) = row?;
            if filters.min_quality > 0.0 && quality_score < filters.min_quality {
                continue;
            }
            if !document_passes(
                filters,
                &path,
                r_category.as_deref(),
                r_topic.as_deref(),
                date.as_deref(),
            ) {
                continue;
            }
            let hit_tags = self.parse_tags_json_recording(tags_json);
            if !tags_pass(filters, &hit_tags) {
                continue;
            }
            // (feature-66) Checked against the content before it leaves the database.
            let table_rows = table_rows_for(table_rows_raw.as_deref(), &content);
            results.push((
                chunk_id,
                SearchResult {
                    score, // 一旦 bm25 を入れておく (呼び出し側で RRF に上書き)
                    content,
                    heading,
                    document_id: doc_id,
                    path,
                    title,
                    topic: r_topic,
                    date,
                    tags: hit_tags,
                    context_text,
                    start_line,
                    end_line,
                    symbol_kind,
                    table_rows,
                },
            ));
            if results.len() >= limit as usize {
                break;
            }
        }
        Ok(results)
    }

    /// ベクトル検索 + FTS5 を Reciprocal Rank Fusion で統合するハイブリッド
    /// 検索。各側の順位だけを使うため、距離や bm25 の正規化は不要。
    ///
    /// FTS 側でヒットが 0 件 (trigram 下限以下のクエリや予約語のみ等) の場合は
    /// vec-only の順位で結果を返す (スコアは RRF 公式で計算)。
    ///
    /// `fusion` は RRF の k と bm25 列重み (feature-47)。production 経路は
    /// `[search.fusion]` 由来の値を渡す。テストや単発利用では
    /// `FusionParams::default()` でよい。
    pub fn search_hybrid(
        &self,
        query_text: &str,
        query_embedding: &[f32],
        limit: u32,
        filters: &SearchFilters<'_>,
        fusion: FusionParams,
    ) -> Result<Vec<SearchResult>> {
        let hits =
            self.search_hybrid_candidates(query_text, query_embedding, limit, filters, fusion)?;
        Ok(hits.into_iter().map(|(_, r)| r).collect())
    }

    /// `search_hybrid` と同じ RRF 計算を行うが、呼び出し側で再ランク等に
    /// 使うため `(chunk_id, SearchResult)` のタプル列を返す。
    /// `SearchResult.score` には RRF スコア (大きいほど良い) が入る。
    pub fn search_hybrid_candidates(
        &self,
        query_text: &str,
        query_embedding: &[f32],
        limit: u32,
        filters: &SearchFilters<'_>,
        fusion: FusionParams,
    ) -> Result<Vec<(i64, SearchResult)>> {
        let candidates = limit.saturating_mul(5).max(50);
        let (vec_hits, fts_hits) =
            self.search_split_candidates(query_text, query_embedding, candidates, filters, fusion)?;
        Ok(fuse_rrf(&vec_hits, &fts_hits, fusion.rrf_k, Some(limit)))
    }

    /// `search_hybrid_candidates` と同じ RRF を計算するが、最終 truncate を
    /// せず候補プール全件を返す。MMR の候補プール用。
    ///
    /// 既存 `search_hybrid_candidates` の戻り値型 `Vec<(i64, SearchResult)>`
    /// と互換 (truncate しないだけの違い)。candidates 取得幅は呼び出し側が
    /// `desired_candidates` で指定する (典型: `limit.saturating_mul(5).max(50)`、
    /// = bounded 側の overfetch ロジックと同じ)。
    ///
    /// MMR の場合、`top-k` が大きい (e.g. user が limit=100 を要求した) ケースに
    /// 対応するため、固定 50 ハードキャップは置かない。呼び出し側が pool size を
    /// 決める責務を持つ。
    pub fn search_hybrid_candidates_unbounded(
        &self,
        query_text: &str,
        query_embedding: &[f32],
        desired_candidates: u32,
        filters: &SearchFilters<'_>,
        fusion: FusionParams,
    ) -> Result<Vec<(i64, SearchResult)>> {
        let candidates = desired_candidates.max(50);
        let (vec_hits, fts_hits) =
            self.search_split_candidates(query_text, query_embedding, candidates, filters, fusion)?;
        Ok(fuse_rrf(&vec_hits, &fts_hits, fusion.rrf_k, None))
    }

    /// vec 側と FTS 側の候補リストを **融合前に** 返す (feature-47 D-3)。
    ///
    /// `groove tune` が「vec 候補は query あたり 1 回・FTS 候補は bm25 条件
    /// ごと 1 回・rrf_k はメモリ内」で grid を掃くための分離 API であり、
    /// production 側の 2 メソッドもここを通ることで融合経路が 1 本化される。
    ///
    /// `candidates` (pool サイズ) は **呼び出し側が算出して渡す**。bounded 経路は
    /// `limit.saturating_mul(5).max(50)`、unbounded 経路は `desired.max(50)` と
    /// 算出式が異なるため、ここでは一切補正しない。
    pub(crate) fn search_split_candidates(
        &self,
        query_text: &str,
        query_embedding: &[f32],
        candidates: u32,
        filters: &SearchFilters<'_>,
        fusion: FusionParams,
    ) -> Result<(CandidateHits, CandidateHits)> {
        // (local Codex on PR #291 after round 12, third pass) One snapshot for both legs when
        // the search has a field filter or a scope: the scope, the pending checks, the
        // vector leg's pages and the full-text query all read the same committed state --
        // see `leg_snapshot`. The scope is read once here and both legs get the same one,
        // so the bodies are called and not the wrappers, which would each read their own.
        let snapshot = self.leg_snapshot(filters)?;
        let scope = self.resolve_scope(filters)?;
        let parsed = parse_query(query_text);
        let excluded = self.excluded_chunk_ids(parsed.negative_match().as_deref())?;
        let vec_hits = self.search_vec_candidates_excluding_pinned(
            query_embedding,
            candidates,
            filters,
            &excluded,
            scope.as_ref(),
        )?;
        let fts_hits = self.search_fts_candidates_parsed_pinned(
            &parsed,
            candidates,
            filters,
            fusion,
            scope.as_ref(),
        )?;
        if let Some(tx) = snapshot {
            tx.commit()?;
        }
        Ok((vec_hits, fts_hits))
    }

    /// Which documents `filters` lets through, or `None` when no filter decides that
    /// ([`SearchFilters::has_scope`]) and the search is about every document.
    ///
    /// Read once per search, inside [`Self::leg_snapshot`], and given to every leg.
    fn resolve_scope(&self, filters: &SearchFilters<'_>) -> Result<Option<DocumentScope>> {
        if !filters.has_scope() {
            return Ok(None);
        }
        Ok(Some(self.read_scope(filters, &HashSet::new())?))
    }

    /// The documents `filters` lets through, without those whose path is in `left_out`.
    ///
    /// Always a scope, also when no filter decides about documents: a connection graph
    /// ([`crate::graph`]) leaves out its start document whatever else it is asked, and reads
    /// this once per walk. A search goes through [`Self::resolve_scope`].
    ///
    /// [`document_passes`] and [`tags_pass`] decide here as they do for the rows of a leg.
    /// `fields` / `fields_not` are part of the statement, so a leg that has a scope does not
    /// apply them again.
    ///
    /// Tags are decoded only under a tag filter, and only for the documents the other
    /// filters let through. It is the counting reader
    /// ([`Self::parse_tags_json_recording`]) because a document whose tags are malformed is
    /// outside every tag filter: no leg reads it, so nothing else would count it.
    pub(crate) fn read_scope(
        &self,
        filters: &SearchFilters<'_>,
        left_out: &HashSet<String>,
    ) -> Result<DocumentScope> {
        self.refuse_field_filters_while_pending(filters.fields, filters.fields_not)?;
        let by_tags = !filters.tags_any.is_empty() || !filters.tags_all.is_empty();
        let (pred, binds) = field_predicates(1, filters.fields, filters.fields_not);
        let mut stmt = self.conn.prepare(&format!(
            "SELECT d.id, d.path, d.topic, d.category, d.tags, d.date
             FROM documents d
             WHERE 1 = 1{pred}"
        ))?;
        let mut rows = stmt.query(rusqlite::params_from_iter(binds.iter()))?;
        let mut ids: Vec<i64> = Vec::new();
        while let Some(row) = rows.next()? {
            let path = row.get_ref(1)?.as_str()?;
            let inside = !left_out.contains(path)
                && document_passes(
                    filters,
                    path,
                    row.get_ref(3)?.as_str_or_null()?, // category
                    row.get_ref(2)?.as_str_or_null()?, // topic
                    row.get_ref(5)?.as_str_or_null()?, // date
                )
                && (!by_tags || tags_pass(filters, &self.parse_tags_json_recording(row.get(4)?)));
            if inside {
                ids.push(row.get(0)?);
            }
        }
        Ok(DocumentScope { ids })
    }

    /// The read snapshot the statements of one search's legs run inside, or `None` when
    /// there is nothing to pin or the caller holds a transaction already.
    ///
    /// [`Self::field_filter_snapshot`], and one for a search with a scope: its document ids
    /// are read by one statement and used by the next ones, which must not see another
    /// committed state in between. For most filters the legs check each row again, but not
    /// for `fields` / `fields_not`, which are only in the statement that reads the scope.
    ///
    /// Not a wider condition in [`Self::field_filter_snapshot`]: the front ends hold that
    /// one until the answer is ready, reranker included, and a category filter would then
    /// keep a read transaction open for as long as the reranker runs. This one ends with
    /// the legs.
    fn leg_snapshot(
        &self,
        filters: &SearchFilters<'_>,
    ) -> Result<Option<rusqlite::Transaction<'_>>> {
        if filters.has_scope() && self.conn.is_autocommit() {
            return Ok(Some(self.conn.unchecked_transaction()?));
        }
        self.field_filter_snapshot(filters)
    }

    /// (local Codex on PR #291 after round 12, third pass) The read snapshot a
    /// field-filtered search runs inside, or `None` when there is nothing to pin.
    ///
    /// [`Database::refuse_field_filters_while_pending`] reads the generation key once;
    /// the candidate statements run afterwards, and under WAL each statement outside a
    /// transaction sees whatever is committed *then*. A refresh in another process can
    /// begin between the check and a leg's query -- or between two pages of the vector
    /// leg -- clear the key and commit per-document row replacements, and the search
    /// answers from a mix of generations after having passed the check. A deferred
    /// transaction pins the snapshot at its first read: the check and every statement
    /// until the commit see one committed state, so a refresh that begins in between is
    /// invisible to this request and the next request is refused. Opened only when a
    /// field filter is present (the only reader the generation protects) and only when
    /// no transaction is open already (the hybrid path opens one for both legs, a leg
    /// called on its own opens its own; both through [`Self::leg_snapshot`], which also
    /// opens one for a search with a scope). A deferred transaction takes no write lock,
    /// so it never blocks the writer whose commits it is shielded from.
    ///
    /// `pub`, because the front ends open it **around the whole request** (local Codex on
    /// PR #291 after round 12, fourth pass): the candidates are not the last thing a
    /// request reads -- the MMR pool fetches the candidates' embeddings and the parent
    /// retriever reads neighbouring chunks after the legs return -- so the command line and
    /// the MCP tool open the snapshot before [`crate::server::run_search_pipeline`] and commit it after the
    /// parent retriever, and the legs, finding a transaction open, add none of their own
    /// (`eval` runs its golden queries without filters and opens nothing). A chunk a concurrent reindex replaced is then still the chunk the
    /// request searched, not a hole in the answer. (Without a field filter there is no
    /// snapshot around the request: a search with a scope has one around its legs, and an
    /// unfiltered search has none, each statement on the state committed then.)
    pub fn field_filter_snapshot(
        &self,
        filters: &SearchFilters<'_>,
    ) -> Result<Option<rusqlite::Transaction<'_>>> {
        let field_filtered = filters.fields.is_some_and(|f| !f.is_empty())
            || filters.fields_not.is_some_and(|f| !f.is_empty());
        if field_filtered && self.conn.is_autocommit() {
            Ok(Some(self.conn.unchecked_transaction()?))
        } else {
            Ok(None)
        }
    }

    /// (feature-58, codex P2 round 10 on PR #291) A `fields` / `fields_not` filter
    /// is refused while `index_meta.declared_fields` is **absent**.
    ///
    /// [`crate::indexer::rebuild_index`] clears that key when a schema refresh starts
    /// and writes it back only when the pass completed
    /// ([`Database::clear_declared_fields`]'s doc has the state machine). In between --
    /// a refresh in progress, or one that was interrupted or stopped short on an
    /// unreadable document -- `document_fields` can hold rows from **both** the old
    /// and the new declared set, so a predicate that reads it would answer from a
    /// mixture and call it a result. The watcher paths already treat that state as
    /// "do not touch the rows" (`indexer.rs`'s private `declared_fields_recorded`
    /// returning `None`); this is the same rule on the read side.
    ///
    /// Here rather than in the CLI arm or the MCP tool body, and in **both legs**
    /// rather than only where the hybrid search joins them: the refusal has one
    /// implementation, called from the three places that build the field predicate
    /// ([`Database::read_scope`] and the bodies of
    /// [`Database::search_vec_candidates_excluding`] and
    /// [`Database::search_fts_candidates_parsed`]), so no entry point can reach the
    /// predicate around it -- `groove search`, the MCP `search` tool, `eval`, `tune`,
    /// and the single-leg `pub` / `pub(crate)` methods ([`Database::search_similar`],
    /// [`Database::search_fts_candidates`]) a library caller or a sweep uses directly
    /// (local Codex on PR #291 after round 10: gating only
    /// [`Database::search_split_candidates`] left [`Database::search_similar`] answering
    /// from the pending state). A hybrid search therefore asks once per leg, and once more when
    /// it has a scope, each time one tiny `index_meta` read, and only when a field filter is
    /// present. An empty map is not a filter
    /// and is not refused; `[]` (a completed pass that declared nothing) is a recorded
    /// answer, and a filter against it simply matches nothing, as documented.
    ///
    /// `pub`, and taking the two maps rather than a whole [`SearchFilters`], because the
    /// front ends ask it **early** as well (codex P2 round 11 on PR #291): the command
    /// line right after opening the database and before
    /// [`crate::embedder::Embedder::with_settings`] (a
    /// request this refuses must not first pay for a model download), the MCP tool
    /// before embedding the query. The legs keep asking too -- they are the check that
    /// cannot be bypassed; the early calls only move the answer forward.
    pub fn refuse_field_filters_while_pending(
        &self,
        fields: Option<&FieldFilters>,
        fields_not: Option<&FieldFilters>,
    ) -> Result<()> {
        let field_filtered =
            fields.is_some_and(|f| !f.is_empty()) || fields_not.is_some_and(|f| !f.is_empty());
        if field_filtered && self.read_declared_fields()?.is_none() {
            anyhow::bail!("{FIELD_FILTERS_PENDING}");
        }
        Ok(())
    }

    /// 負の式にマッチする chunk id。vector 半身から落とす集合 (F-4)。
    ///
    /// 「その chunk は除外語を含むか」の判定は FTS5 (trigram / case-insensitive /
    /// `remove_diacritics`) に任せ、FTS 半身の `NOT` と**同じ式文字列**を使う =
    /// 一つの問いに一つの実装。Rust 側で content を substring 検索すると、
    /// 大小・濁点・見出し列の扱いが 2 つに分かれる。
    ///
    /// 判定対象は FTS の行、すなわち `heading` / `context` / `content` の 3 列
    /// (正側が探すのと同じ text)。本文に無くても heading や生成された context に
    /// 除外語があれば、その chunk は落ちる。
    ///
    /// bm25 も `ORDER BY` も **`LIMIT` も無い**: 順位は要らず、`LIMIT` を付けると
    /// 除外漏れが静かに起きる。コストは負 phrase 群の rowid 走査 1 回で、cap は
    /// 置かない (phrase 数は [`ParsedQuery`] 側で 32 に bound されている)。
    pub(crate) fn excluded_chunk_ids(&self, negative: Option<&str>) -> Result<HashSet<i64>> {
        let Some(expr) = negative else {
            return Ok(HashSet::new());
        };
        let mut stmt = self
            .conn
            .prepare("SELECT rowid FROM fts_chunks WHERE fts_chunks MATCH ?1")?;
        let ids = stmt.query_map(params![expr], |row| row.get::<_, i64>(0))?;
        Ok(ids.collect::<std::result::Result<HashSet<_>, _>>()?)
    }

    /// クエリの phrase のいずれかにマッチする chunk 数 (LIMIT / filter なし)。
    /// `groove tune` の FTS 識別力診断専用 (feature-47 D-11-6 / feature-48)。
    ///
    /// **v0.16.0 で意味が変わった**: 旧実装はクエリ全体を 1 phrase にしていたので
    /// これは「その phrase の doc-freq」= FTS5 の IDF クランプ条件そのものだったが、
    /// 現在は [`parse_query`] が生む複数 phrase の**和集合**の大きさであり、
    /// 個々の phrase の doc-freq の**上界**でしかない
    /// ([`crate::tune::QueryDiagnostics::idf_clamped`] の注記を参照)。
    ///
    /// feature-55 以降、クエリが除外を含むなら数えるのは `(正) NOT (負)` の行数 =
    /// **除外語を含む行は数えない**。
    ///
    /// 有効な phrase が 1 つも作れないクエリは `Ok(0)`。**「3 文字未満なら」ではない** —
    /// `ab` は落ちるが `AI と ML` は全体 fallback で phrase になる。
    pub(crate) fn count_fts_matches(&self, query_text: &str) -> Result<i64> {
        let Some(fts_query) = parse_query(query_text).match_expr() else {
            return Ok(0);
        };
        let n: i64 = self.conn.query_row(
            "SELECT count(*) FROM fts_chunks WHERE fts_chunks MATCH ?1",
            params![fts_query],
            |row| row.get(0),
        )?;
        Ok(n)
    }

    /// RRF 用: ベクトル検索の候補を `(chunk_id, SearchResult)` で返す。
    /// 既存の `search_similar` とロジックは同じだが chunk_id を外に出す。
    /// ベクトル検索で最大 `limit` 件の候補を `(chunk_id, SearchResult)` で返す。
    /// `score` フィールドには距離 (小さいほど類似) が入る。
    ///
    /// 文書を選ぶ filter (category / topic / path_globs / tags / date) があれば、KNN は
    /// その文書の chunk の中だけで近い順を決める ([`DocumentScope`])。それ以外の filter が
    /// 行を落とす分は、[`FILTER_OVERFETCH_FACTOR`] 倍 ([`FILTER_OVERFETCH_CAP`] 上限) を
    /// 取って補う。Connection Graph ([`crate::graph`]) は [`Self::nearest_unvisited`] を使う。
    pub(crate) fn search_vec_candidates(
        &self,
        query_embedding: &[f32],
        limit: u32,
        filters: &SearchFilters<'_>,
    ) -> Result<Vec<(i64, SearchResult)>> {
        self.search_vec_candidates_excluding(query_embedding, limit, filters, &HashSet::new())
    }

    /// [`Self::search_vec_candidates`] の本体に、除外する chunk id 集合を足した形 (F-4)。
    ///
    /// `excluded` は [`Self::excluded_chunk_ids`] が返す「負の FTS 式にマッチした行」で、
    /// filter と同じく Rust 側で 1 行ずつ落とす。**空集合なら
    /// [`Self::search_vec_candidates`] と bit-exact** — over-fetch の条件にも入らず、
    /// KNN も下の再取得ループを 1 周しかしない (scope なしで field filter があるときは別。
    /// 下を参照)。
    ///
    /// # そのページが除外で行を落としたときだけ回す再取得ループ (codex review round 1・2、P2)
    ///
    /// 倍率をかけた枠は**除外だけで尽きうる**。`-について` のように大半の chunk に
    /// 当たる除外語なら、最も近い `limit` × [`FILTER_OVERFETCH_FACTOR`] 件が全部
    /// 除外語を持つことは普通に起きる。1 回きりの KNN だと、その 1 件後ろに適格な近傍がいても
    /// 0 件で返る。そこで [`Self::fetch_vec_page`] を呼び直し、次のどれかが成り立つまで
    /// `fetch_k` を倍にする:
    ///
    /// - `limit` 件埋まった
    /// - そのページが除外で 1 行も落としていない ([`VecPage::dropped_by_exclusion`] が 0 =
    ///   **filter をすべて通った行**を除外で落とした数が 0)
    /// - KNN が `fetch_k` に満たない行数を返した = 探す範囲 (scope があればその文書、
    ///   無ければ corpus) を読み切った
    /// - `fetch_k` が [`VEC_KNN_MAX_K`] に達した
    ///
    /// **scope なしで `fields` / `fields_not` があるときは、2 つ目と 3 つ目を使わない**
    /// (codex P2 round 1 on PR #291)。SQL の `WHERE` が KNN の後で落とした行は
    /// [`VecPage::rows_seen`] に数えられないため、`fetch_k` 未満は corpus の残りと無関係に
    /// 起きるからである。代わりに `fetch_k` が corpus の chunk 数に届いたかを見る。scope が
    /// あるときは field filter も scope に入っていて KNN の後では何も落ちないので、filter の
    /// 無い検索と同じ止め方でよい。
    ///
    /// 2 つ目が「`excluded` が空」ではないのが要点 (round 2)。`min_quality` だけの検索が
    /// `limit` に届かないのは feature-26 以来の既存挙動で、ここで
    /// 直す話ではない。「除外集合が空でなければ広げる」にすると、**取ってきた候補を 1 件も
    /// 落としていない** `-term` が、その filter 付きクエリの候補リストを変え、KNN を上限まで
    /// 引き延ばす — 同じクエリを除外なしで投げたときと挙動が違ってしまう。除外が原因で
    /// 足りないときだけ広げる。空集合はどの行も落とせないので、この条件が
    /// 「`excluded` が空なら 1 回」も兼ねる。
    ///
    /// 数えるのが **filter を通った行だけ**なのも同じ理由 (round 3)。filter が先に落とした
    /// 行は除外の有無に関わらず失われるので、それを「除外のせい」に数えると、広げた先で
    /// 読み直す同じ prefix でまた数えられ、上限まで伸びたうえで「filter を通る遠い行」を
    /// 拾う — 除外なしの同じクエリが決して返さない行が返る。
    ///
    /// KNN に cursor は無いので、各回は**最初から引き直して結果を作り直す** (追記すると
    /// 重複する)。最悪ケースは「除外語がほぼ全近傍に当たる」場合の、`k` に
    /// [`VEC_KNN_MAX_K`] を取った KNN 1 回ぶんで、そこで打ち切る。
    /// 2 回目以降の `fetch_k` は [`FILTER_OVERFETCH_CAP`] を超え得るが
    /// [`VEC_KNN_MAX_K`] 以下には収まる (AU-01 の事前確保の話は
    /// [`Self::fetch_vec_page`] 側の注記を参照)。
    pub(crate) fn search_vec_candidates_excluding(
        &self,
        query_embedding: &[f32],
        limit: u32,
        filters: &SearchFilters<'_>,
        excluded: &HashSet<i64>,
    ) -> Result<Vec<(i64, SearchResult)>> {
        // Pin the snapshot for the pending check, the scope and every page (see
        // `leg_snapshot`).
        let snapshot = self.leg_snapshot(filters)?;
        let scope = self.resolve_scope(filters)?;
        let hits = self.search_vec_candidates_excluding_pinned(
            query_embedding,
            limit,
            filters,
            excluded,
            scope.as_ref(),
        )?;
        if let Some(tx) = snapshot {
            tx.commit()?;
        }
        Ok(hits)
    }

    /// The body of [`Self::search_vec_candidates_excluding`], run inside whatever
    /// snapshot that wrapper (or the hybrid path) opened and on the scope it resolved
    /// there: `scope` is what [`Self::resolve_scope`] returned for the same `filters`.
    fn search_vec_candidates_excluding_pinned(
        &self,
        query_embedding: &[f32],
        limit: u32,
        filters: &SearchFilters<'_>,
        excluded: &HashSet<i64>,
        scope: Option<&DocumentScope>,
    ) -> Result<Vec<(i64, SearchResult)>> {
        self.refuse_field_filters_while_pending(filters.fields, filters.fields_not)?;
        // filter 指定があれば over-fetch する (詳細は SearchFilters::has_any)。
        // min_quality だけの検索は KNN の後に Rust 側で絞るので必要。
        // fields / fields_not だけの検索も SQL 側 (feature-58, field_predicates) とはいえ
        // KNN の k 件から絞る点は同じなので必要。
        // scope があるときは KNN の前に効くので本来は要らないが、控えとして残す
        // (FILTER_OVERFETCH_FACTOR の doc を参照)。
        // 除外も広げる — 最近傍が除外語を含むだけで limit が埋まらなくなる。
        let mut fetch_k = if filters.has_any() || !excluded.is_empty() {
            limit
                .saturating_mul(FILTER_OVERFETCH_FACTOR)
                .min(FILTER_OVERFETCH_CAP)
        } else {
            limit
        }
        // sqlite-vec の KNN は `k` に固定上限 (4096) を持ち、超えると
        // "k value in knn query too large" の SQL error になる。
        // full-audit 2026-07-26 で発覚: 既定の min_quality=0.3 は
        // `has_any()` を true にするので over-fetch が効き、`--limit 82` 以上の
        // 検索が released v0.13.0 でも常にこのエラーで失敗していた
        // (82*5*10 = 4100 > 4096)。候補が減るだけの degrade に倒す。
        .min(VEC_KNN_MAX_K);
        let embedding_json = serde_json::to_string(query_embedding)?;

        // (codex P2 round 1 on PR #291) A field predicate lives inside the KNN SQL's
        // `WHERE`, so `rows_seen` only counts rows that survived it -- a page shorter
        // than `fetch_k` no longer proves the corpus is exhausted when one is active.
        // Not so with a scope: the field filters are in the scope then, the KNN chooses
        // inside it, and a page shorter than `fetch_k` has read the scope to its end.
        let field_filtered = scope.is_none()
            && (filters.fields.is_some_and(|f| !f.is_empty())
                || filters.fields_not.is_some_and(|f| !f.is_empty()));
        // (local Codex on PR #291 after round 13, sixth pass) The one exhaustion signal that
        // survives a field predicate: the corpus size. Read once per request, inside the
        // request's snapshot; a page whose `fetch_k` already covers every chunk cannot be
        // widened into anything, whatever the predicate let through. Without it a filter
        // that matches nothing walked the KNN up to the cap on a corpus of a few chunks.
        let corpus_chunks = if field_filtered {
            Some(self.chunk_count()?)
        } else {
            None
        };

        loop {
            let page = self.fetch_vec_page(
                &embedding_json,
                &VecPageRequest {
                    fetch_k,
                    limit,
                    filters,
                    excluded,
                    scope,
                    visited: &HashSet::new(),
                    one_per_document: false,
                },
            )?;
            // (local Codex on PR #291 after round 13) Under a field filter without a scope
            // neither of the two "widening will not help" signals holds: `rows_seen` counts
            // rows the SQL predicate let through (round 1), and `dropped_by_exclusion == 0`
            // only says the *exclusion* dropped nothing -- the predicate may have emptied the
            // whole page by itself, with a matching chunk sitting just past it. Such a page
            // therefore keeps widening until `limit` is filled, the KNN cap is reached, or
            // the page already spans the whole corpus; every other one stops as before.
            let widening_cannot_help = if field_filtered {
                corpus_chunks.is_some_and(|total| fetch_k >= total)
            } else {
                page.dropped_by_exclusion == 0 || page.rows_seen < fetch_k as usize
            };
            if page.hits.len() >= limit as usize || widening_cannot_help || fetch_k >= VEC_KNN_MAX_K
            {
                return Ok(page.hits);
            }
            fetch_k = fetch_k.saturating_mul(2).min(VEC_KNN_MAX_K);
        }
    }

    /// The chunks a connection graph ([`crate::graph`]) may add next to one of its nodes:
    /// the `limit` nearest to `query_embedding` in `scope` that are not `visited`, nearest
    /// first. With `one_per_document`, at most one chunk of each document, its nearest.
    ///
    /// `scope` is what [`Self::read_scope`] returned for the same `filters`. Documents
    /// outside it, visited chunks and low-quality ones are left out before the KNN picks, so
    /// none of them takes a place (kuriya 1326), and `limit` rows are all there is to ask for.
    ///
    /// **Exactly one KNN per call**: the graph counts its calls against the node budget.
    /// Under `one_per_document` one document can own any number of the nearest chunks, and
    /// how many is not known beforehand. So the KNN picks as many as it can
    /// ([`VEC_KNN_MAX_K`]) instead of asking again. When a few documents own all of those,
    /// fewer than `limit` come back.
    pub(crate) fn nearest_unvisited(
        &self,
        query_embedding: &[f32],
        limit: u32,
        one_per_document: bool,
        filters: &SearchFilters<'_>,
        scope: &DocumentScope,
        visited: &HashSet<i64>,
    ) -> Result<Vec<(i64, SearchResult)>> {
        let page = self.fetch_vec_page(
            &serde_json::to_string(query_embedding)?,
            &VecPageRequest {
                fetch_k: if one_per_document {
                    VEC_KNN_MAX_K
                } else {
                    limit.min(VEC_KNN_MAX_K)
                },
                limit,
                filters,
                excluded: &HashSet::new(),
                scope: Some(scope),
                visited,
                one_per_document,
            },
        )?;
        Ok(page.hits)
    }

    /// KNN を 1 回だけ引き、行ごとの連言 (filter 群 → 除外) を通したものを返す。
    ///
    /// `scope` があれば KNN はその文書の chunk の中だけで行い、`min_quality` と `visited` も
    /// KNN の前に効く ([`DocumentScope::knn_predicate`])。`fields` / `fields_not` は scope に
    /// 入っているので、ここでは足さない。Rust 側の filter は控えとしてそのまま残す。
    ///
    /// **`one_per_document` を SQL の中で決めるのは、KNN の行がすべて並べ替えを通るため**:
    /// `vec0` は行が距離順であることを SQLite に伝えないので、`ORDER BY v.distance` は
    /// `fetch_k` 行ぶんの全列を並べ終えてから最初の 1 行を返す。Rust 側で同じ文書の行を
    /// 読み飛ばす形では早くやめても節約にならず、捨てる chunk の本文まで並べ替えに載る。
    /// 先に id と距離だけで文書ごとの 1 件を選び、本文は残った `limit` 行の分だけ読む。
    ///
    /// [`VecPage::rows_seen`] が `fetch_k` に満たなければ、探す範囲 (scope、無ければ corpus) を
    /// 読み切ったということなので、呼び出し側はそこで再取得をやめる — ただし scope なしで
    /// field filter があるときは除く (codex P2 round 1 on PR #291、理由は
    /// [`Database::search_vec_candidates_excluding`] の doc を参照)。`one_per_document` のときも
    /// 読み切ったとは言えない: SQL が返すのは多くても `limit` 行で、`fetch_k` には届かない。
    /// [`VecPage::dropped_by_exclusion`] が 0 なら足りない原因は除外では
    /// ない (= filter) ので、やはりやめる。
    ///
    /// `limit` 件埋まった時点で読むのをやめるため、その場合はどちらの数も**途中まで**の
    /// 値になる。ただしそのときは呼び出し側の「埋まった」条件が先に成立するので、
    /// 2 つとも参照されない。
    ///
    /// `rows_seen` は SQL が返した行数 (scope なしの `fields` / `fields_not` は feature-58 の
    /// `WHERE` 句の `EXISTS` / `NOT EXISTS` で SQLite 側が KNN の後に落とすため、その行は
    /// 数えない)。
    fn fetch_vec_page(
        &self,
        embedding_json: &str,
        request: &VecPageRequest<'_>,
    ) -> Result<VecPage> {
        let &VecPageRequest {
            fetch_k,
            limit,
            filters,
            excluded,
            scope,
            visited,
            one_per_document,
        } = request;
        debug_assert!(
            scope.is_some() || (visited.is_empty() && !one_per_document),
            "the walk's two conditions are only written for a scope"
        );
        let (pred, pred_binds) = match scope {
            Some(scope) => scope.knn_predicate(3, filters.min_quality, visited)?,
            None => field_predicates(3, filters.fields, filters.fields_not),
        };
        let mut binds: Vec<rusqlite::types::Value> = vec![
            rusqlite::types::Value::Text(embedding_json.to_string()),
            rusqlite::types::Value::Integer(i64::from(fetch_k)),
        ];
        binds.extend(pred_binds);
        let columns = "v.chunk_id, v.distance,
                   c.content, c.heading, c.quality_score, c.document_id,
                   d.path, d.title, d.topic, d.date, d.category, d.tags, c.context_text,
                   c.start_line, c.end_line, c.symbol_kind, c.table_rows";
        let sql = if one_per_document {
            binds.push(rusqlite::types::Value::Integer(i64::from(limit)));
            format!(
                "SELECT {columns}
            FROM (
              SELECT chunk_id, distance
              FROM (
                SELECT v.chunk_id, v.distance,
                       row_number() OVER (
                         PARTITION BY o.document_id ORDER BY v.distance, v.chunk_id
                       ) AS nth
                FROM vec_chunks v
                JOIN chunks o ON o.id = v.chunk_id
                WHERE v.embedding MATCH ?1 AND k = ?2{pred}
              )
              WHERE nth = 1
              ORDER BY distance, chunk_id
              LIMIT ?{}
            ) v
            JOIN chunks c ON c.id = v.chunk_id
            JOIN documents d ON d.id = c.document_id
            ORDER BY v.distance, v.chunk_id",
                binds.len()
            )
        } else {
            format!(
                "SELECT {columns}
            FROM vec_chunks v
            JOIN chunks c ON c.id = v.chunk_id
            JOIN documents d ON d.id = c.document_id
            WHERE v.embedding MATCH ?1 AND k = ?2{pred}
            ORDER BY v.distance"
            )
        };
        #[cfg(test)]
        VEC_KNN_ATTEMPTS.with(|c| c.set(c.get() + 1));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(binds.iter()), |row| {
            let chunk_id: i64 = row.get(0)?;
            let distance: f32 = row.get(1)?;
            Ok((
                chunk_id,
                distance,
                row.get::<_, String>(2)?,          // content
                row.get::<_, Option<String>>(3)?,  // heading
                row.get::<_, f32>(4)?,             // quality_score
                row.get::<_, i64>(5)?,             // document_id (F-41)
                row.get::<_, String>(6)?,          // path
                row.get::<_, Option<String>>(7)?,  // title
                row.get::<_, Option<String>>(8)?,  // topic
                row.get::<_, Option<String>>(9)?,  // date
                row.get::<_, Option<String>>(10)?, // category
                row.get::<_, Option<String>>(11)?, // tags (JSON)
                row.get::<_, Option<String>>(12)?, // context_text
                // (feature-56) NULL on every prose chunk, and on code chunks written
                // before these columns existed.
                row.get::<_, Option<u32>>(13)?,    // start_line
                row.get::<_, Option<u32>>(14)?,    // end_line
                row.get::<_, Option<String>>(15)?, // symbol_kind
                row.get::<_, Option<String>>(16)?, // table_rows (JSON, feature-66)
            ))
        })?;

        // 事前確保は **SQL に渡した `fetch_k`** で抑える。`limit` は
        // 呼び出し側で cap されない値が来うるため、これだけを使うと
        // `Vec::with_capacity(u32::MAX)` = allocation abort になる
        // (full-audit 2026-07-26 AU-01: 実機で 927 GB 確保を試みて即死)。
        // `fetch_k` は呼び出し側で `VEC_KNN_MAX_K` に clamp 済みなので、再取得で
        // 倍にしていってもここは 4096 要素で頭打ちになる。残すのは `limit` 件までなので、
        // `one_per_document` のように `fetch_k` だけが大きい時は `limit` の方が効く。
        let mut out = Vec::with_capacity(fetch_k.min(limit) as usize);
        let mut rows_seen = 0usize;
        let mut dropped_by_exclusion = 0usize;
        for row in rows {
            rows_seen += 1;
            let (
                chunk_id,
                distance,
                content,
                heading,
                quality_score,
                doc_id,
                path,
                title,
                r_topic,
                date,
                r_category,
                tags_json,
                context_text,
                start_line,
                end_line,
                symbol_kind,
                table_rows_raw,
            ) = row?;
            if filters.min_quality > 0.0 && quality_score < filters.min_quality {
                continue;
            }
            if !document_passes(
                filters,
                &path,
                r_category.as_deref(),
                r_topic.as_deref(),
                date.as_deref(),
            ) {
                continue;
            }
            let hit_tags = self.parse_tags_json_recording(tags_json);
            if !tags_pass(filters, &hit_tags) {
                continue;
            }
            // 除外 (F-4)。結果だけを見れば行ごとの連言なので順序は無関係だが、
            // **この判定は連言の最後**でなければならない (codex review round 3)。
            // ここで数えた数が「枠を広げ直すか」を決めるので、filter が既に落とした行を
            // 数えてはいけない — その行は除外があってもなくても失われており、
            // 足りない原因は除外ではない。数えると、広げた先で読み直すのは同じ prefix
            // なので同じ行がまた数えられ、上限まで伸び続けたうえで「filter を通る遠い行」を
            // 拾う = 除外なしの同じクエリが決して返さない行が返る。
            if excluded.contains(&chunk_id) {
                dropped_by_exclusion += 1;
                continue;
            }
            // (feature-66) Checked against the content before it leaves the database.
            let table_rows = table_rows_for(table_rows_raw.as_deref(), &content);
            out.push((
                chunk_id,
                SearchResult {
                    score: distance,
                    content,
                    heading,
                    document_id: doc_id,
                    path,
                    title,
                    topic: r_topic,
                    date,
                    tags: hit_tags,
                    context_text,
                    start_line,
                    end_line,
                    symbol_kind,
                    table_rows,
                },
            ));
            if out.len() >= limit as usize {
                break;
            }
        }
        Ok(VecPage {
            rows_seen,
            dropped_by_exclusion,
            hits: out,
        })
    }
}

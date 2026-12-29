---
name: codex-review
description: push 前に doc comment の名前を洗い、ローカルの Codex (adversarial-review) で前掃除してから、PR で `@codex review` を trigger し、3 endpoint (inline / reviews / issue) を `(id, updated_at)` set diff で同時 polling、state-base convergence + P0/P1 absence + sentinel text の 3 layer で判定、wall-clock timeout / error string detect / cost-aware retry cap で hardening したオーケストレータ
argument-hint: [--root <repo root>] [-R owner/repo] [--dry-run] <PR#> [max_rounds] [per_round_timeout_sec]
---

# /codex-review

GitHub PR で codex review (`chatgpt-codex-connector[bot]`) を **trigger + 3 layer convergence
detection + 結果 fetch + 整形** する。`/feature-flow` Phase 6 の sub-step、または手動の単独 cycle。

**1 round = `scripts/codex_review_round.sh` を 1 回実行する。** 実体はその script 1 本で、
踏んだ罠の回避はすべて script の中 — **守っているコードの横のコメント**にある。
一覧は数えずに引く: `grep -oE '罠 [0-9]+' "<この skill の base directory>/scripts/codex_review_round.sh" | sort -u`
(番号の由来: `.dev/knowledge/codex-review-loop-pitfalls.md` (KB の記録。DT には無い))。

引数: option `--root <repo root>` / `-R owner/repo` / `--dry-run` (どれも任意、**`<PR#>` より前に置く**) と、位置引数
`<PR#>` 必須 / `<max_rounds>` default **3** (罠 16: 25 credits × 3) / `<per_round_timeout_sec>` default 600 (罠 9)。
受けたものは option も位置引数も **そのまま、同じ順で script に渡す** (位置引数の 4 番目の body file は
controller が re-review round で足す、下記)。round 番号は script が PR の `@codex review` 投稿履歴から導くので、
上限は process を跨いで効く (controller が数えなくてよい、数えてはいけない)。
前提: `gh auth status` OK、repo に codex connector app install 済。destructive 操作なし (GitHub へ comment を post するだけ)。

**対象の repo の決め方** (script の `-R` / `--repo`、kuriya trap #409 / #238):

1. `-R owner/repo` を渡せばその repo
2. 無ければ環境変数 `GH_REPO`
3. どちらも無ければ **script が動く checkout の repo** — `--root <repo root>` を渡せばその checkout、無ければ cwd の
   checkout (`git rev-parse --show-toplevel`)。script の置き場からは決めない (skill を共有の checkout から読む session では、
   置き場は対象の repo の外にある)

決めた 1 つの repo を、投稿 (`gh pr comment -R`)・3 endpoint の読み取り・round の数え方 (trigger 履歴)・
head sha の全部が使う。`-R` と `GH_REPO` が両方あって別の repo を指すと **exit 2 で何も投稿しない**。
github.com 以外の host も exit 2。script は repo を決める前に `GH_HOST=github.com` を export するので、
呼び出し側の `GH_HOST` が別 host を指していても読み書きは github.com に行く。PR がその repo に無ければ exit 8 (投稿前)。stderr 1 行目の
`repo <owner/repo> / PR <url>` で、どこを見ているかを確かめる。
#409 (KB で起きた例) では `GH_REPO` を付けて打ったら投稿は別 repo の PR、読み取りは checkout の repo の同番号 PR になり、
「baseline none」と「600 秒無応答」が出た。引数なしの `gh repo view` は `GH_REPO` を見ないので、
script は repo を自分で解決してから `GH_REPO` に export し直している。

**`--dry-run`**: repo の解決・PR の確認・baseline・trigger 履歴・round 番号まで読み、stdout に
`DRY_RUN repo=… pr=… url=…` / `head=… prior_triggers=… round=N/M would_stop_at_limit=…` /
`baseline_inline=… baseline_reviews=… baseline_issues=…` を出して **投稿せずに exit 0**。round を消費しない。
別 repo の PR に初めて向ける時は、本番の round の前に
`bash "<この skill の base directory>/scripts/codex_review_round.sh" -R alphabet-h/grooveseek-desktop --dry-run 25`
を 1 回打って、repo と round 番号を確かめる。

**別 repo の PR では、下の 2 つの push 前の手順の扱いが変わる**:

- 次節の doc comment の sweep script は **KB 専用** — KB の Rust tree の item index と
  `AGENTS.md` の rule 5 が前提で、diff も KB の checkout で `main...HEAD` を取る。
  別 repo では打たない (その repo に同等の規則と道具があればそちら)
- ローカルの Codex の前掃除は、**`--cwd` をその repo の checkout の絶対パスに、`--base` をその repo の
  base branch に**変える。今の session の checkout のまま打つと、その checkout の diff を review する

## push する前に doc comment の名前を洗う

codex は `AGENTS.md` の rule 5 (「tree の中にあるものを名指しするならリンクにする」) を
**字義どおり**適用する。人間の review が認める例外 — private item は module link + 散文、
`tests/` は rustdoc の対象外 — を codex は認めず、**round を 1 つ使って P1 で返す**。
PR #222 / #234 / #236 / #237 で起きていて、#234 では 3 round 連続した
(台帳 `.dev/knowledge/repeat-offences-ledger.md` (KB の記録。DT には無い) の category 4)。round は `<max_rounds>` で
頭打ちなので、これは review に見つけさせるものではない。

**打つのは、この branch を push するたび。** PR を開く直前も、review の指摘を直した後も同じで、
P0/P1 だけでなく**収束した round の P2/P3 を取り込んだ push も含む** (codex P2 on #238: 「収束後の
取り込みは merge へ向かうので、そこで足した doc comment を誰も見ない」)。指摘された行だけ直して
push すると、同じ形が次の round で返ってくる (#234 / #236 はそれで round を溶かした):

```bash
python .dev/tools/doc_link_sweep.py
```

**push 前の呼び出しは引数なし。縮めない。** diff の範囲を変える引数は存在せず、受けるのは
計測専用の `--whole-tree` (下記。push 前には使わない) と、見る checkout を決める `--root <path>` だけ。
**root は cwd の git toplevel で決まる** — worktree (`.dev` を持たない) では cwd を worktree にして、main の
checkout の script を絶対 path で打つ (`python "<main の checkout>/.dev/tools/doc_link_sweep.py"`。path は空白を含み得るので引用符で囲む)。出力の 1 行目が
見ている root。`0 added lines` が出たら `git -C "<root>" diff --stat main...HEAD` と比べる (script の置き場所で
root を決めていた頃は、worktree から打つと main の checkout の空 diff を見て exit 0 になった。kuriya trap #528)。script が内部で
`git diff main...HEAD -- '*.rs'` を固定で打ち、
tree の item index (fn / struct / enum / field / variant / const / mod …) と突き合わせて
bucket に振り分ける。exit 1 なら直してから push。**exit 0 は sweep の終わりではない** —
下の表の advisory bucket (`PRIVATE_ELSEWHERE` / `COMPOSITE` / `FILE_NAME` / `TEST_FN_NAME` / `PROSE_TREE_NAME`) を
全部読んで初めて終わる。script が決めるのは **diff の範囲、tree にあるかどうか、複合項の中の名前の列挙**
の 3 つ (人が決めると、範囲を縮める / private だからと外す / 形で skip する — 台帳 #39 / #43 / #52)。
何を link にするかの判断は残る (だから bucket ごとに直し方が書いてある)。
main の checkout にも `.dev/` が無い環境 (worktree は該当しない、上記) では旧形を打つ:
`` git -C <abs> diff main...HEAD -- '*.rs' | grep -E '^\+\s*//[/!]' | grep -oE '\[?`[^`]+`\]?' | sort | uniq -c ``
(pathspec は `'*.rs'` — directory を並べると `grooveseek/benches` が落ちる、codex P2 on #238)。
**旧形は backtick の中しか抜き出さないので、`PROSE_TREE_NAME` の形 (backtick の外の散文での名指し) は
出ない。** 旧形のときは、追加行の `///` / `//!` を (公開・非公開を問わず全部。`PROSE_TREE_NAME` が読まない
`#[cfg(test)]` / `tests/` / `benches/` / `examples/` の doc も、旧形では人が読む)、散文に
tree の名前が無いかを人が読む (`git -C <abs> diff main...HEAD -- '*.rs' | grep -E '^\+\s*//[/!]'`
の出力をそのまま読む。rustdoc は link しか検査しないので、ここは拾わない)。

script の bucket と、それぞれの直し方 (角括弧を残して抽出しているので、**bare backtick と
`` [`..`] `` が同じ出力の中で区別できる** — sweep は両方向):

| bucket | 出力の項 | どうするか |
|---|---|---|
| `BARE_TREE_ITEM` | tree の中の item (fn / struct / enum / const / module、および `Type::field` / `Enum::Variant` の形の field / variant) が bare backtick で、この doc から張れる (同 file、または `pub` / `pub(crate)`)。**単独の `` `field` `` / `` `Variant` `` は script の対象外** (同名 field を持つ全 struct に当たるので、`doc_link_sweep.py` の identifier 分岐は field / variant を除外している。単独の field 名は人が読む)。**判定順は `TEST_FN_NAME` / `TEST_ITEM_UNLINKED` → `PRIVATE_ELSEWHERE` → ここ**: 当たりが test item だけなら同 file でも test の 2 行のどちらかに行く | `` [`path`] `` に直す。script が定義位置と候補 path を添える。当たりに test item と非 test item が混ざる (`, test` 印) なら、link するのは非 test の方 |
| `PRIVATE_ELSEWHERE` | tree にはあるが張れない: 他 file の private item、`tests/` / `benches/` から見た lib の `pub(crate)` | item は backtick のまま、**持ち主の module を link する** — lib の中からは `` [`crate::…`] ``、`tests/` / `benches/` からは別 crate なので `` [`grooveseek::…`] `` (`AGENTS.md` の「Link the module and leave the item in prose」。散文だけでは検査されない、codex P1 on #296 round 1 / 2)。持ち主の module 自体が **private で届かない** (`crate::parser::panic_guard` のような private な nested mod。privacy は module にも効く) なら、**到達できる一番近い祖先 module** (`` [`crate::parser`] ``) を link し、module 名と item は散文。module が rustdoc に無い (`#[cfg(test)] mod`、別の `tests/` crate) 時だけ散文のみ — 下の「リンクにできない item」と同じ。exit 1 にしない |
| `LINKED_NOT_IN_TREE` | tree の外 (std / 依存 crate / SQL 語 / attribute / CLI 名 / file path / MCP tool 名) が `` [`..`] `` | backtick に戻す。**リンクにするのも P1** (#236 round 3 の `` `serde_json::Value` ``) |
| `MODULE_DOC_RELATIVE_LINK` | `//!` の中の `` [`..`] `` が `crate::` / `std::` (`core::` / `alloc::`) / **他の** workspace crate 名で始まらない。**`Self::` も落とす** (module doc に `Self` は無い)。**lib 自身の `//!` で自分の crate 名 (`grooveseek::…`) も落とす** — `extern crate self as grooveseek` が無いので解決しない (`config.rs` の test が同じ理由で `crate::` を使う。codex P2 on #296 round 3) | 絶対 path に (台帳 #40。`cargo doc` は private import で通してしまう) |
| `COMPOSITE` | `::` / 演算子 / `{}` / `;` / 空白を含む項 — `` `use super::*;` `` や `` `limit * FILTER_OVERFETCH_FACTOR` `` や `` `Database: Debug` `` | **中の名前を 1 つずつほどいて**上の行を適用する。#237 round 1 と台帳 #52 の P1 はこの形 |
| `FILE_NAME` | `` `foo.rs` `` / `` `ADR-0013` `` で名指し | module link か markdown link か散文に。**file 名は書かない** (台帳 #41 / #42 / #46) |
| `TEST_FN_NAME` | index の当たりが test item だけで、下の `TEST_ITEM_UNLINKED` に当たらないもの: link 済み (`linked:` 印)、同じ doc block に持ち主の module の link がある、1 語の名前、引数名・自分の item 名と同綴り、`tests/` crate や別 package の item、非 test の doc から helper を名指す | 同じ test mod の中なら bare link、非 test の doc からは持ち主の module を link (届かなければ名前を外して散文)。script は決めない |
| `TEST_ITEM_UNLINKED` | test item を bare backtick で名指していて (名前らしい形: `_` 入り / こぶ 2 つ以上 / path)、同じ doc block に持ち主の module の link が無い。同じ module の test doc、別 module の `#[test]` fn か path、同じ package の src の test doc から別 module の helper | 同じ module なら `` [`name`] ``。別 module なら持ち主の module (`#[cfg(test)] mod` の親) を同じ doc block で link して名前は backtick。link できる持ち主が無ければ名前を外して散文で言い直す。exit 1 |
| `PROSE_TREE_NAME` | `#[cfg(test)]` / `tests/` / `benches/` / `examples/` 以外の全ての doc (`///` / `//!`。公開・非公開を問わない。除いた 4 つの散文は script が読まないので、追加行なら人が読む) が、backtick の外の散文で tree の item の名前 (snake_case の `_` 入り / SCREAMING_SNAKE / こぶが複数の CamelCase) を書いている。散文の名前は rustdoc にも他の bucket にも見えない (`PRIVATE_ELSEWHERE` も backtick の中だけ)。script が行ごとに直し方の候補を添える: `link:` / `module link:` / `test item only` / `[MCP arg field]` 印、cfg で消える item には cfg-gated の注記。英語の語や OS の用語、MCP tool 名と綴りが重なる誤検知が混ざる。**1 語の名前 (`run` / `Config` / `Database` / `search` のような、`_` もこぶも 1 つ以下の識別子) は英語の散文と区別できないので拾わない** — 追加行の doc の散文にそういう tree の名前が無いかは人が読む | **MCP の tool / prompt の引数 struct の field の `///` は例外で、tree の fn / 型 / const / module の名前を書かない** (`[MCP arg field]` 印。schemars が client の schema の `description` にそのまま出すので、link も backtick も不可。していることを言い直し、**引数の field 名そのもの (`path_globs` など、client が送る名前) は backtick のままでよい**。tool 名が要るなら `#[tool(description = "...")]` 側へ — `AGENTS.md` の同じ節の 2 つ目の例外)。それ以外は **link にする** — 張れるなら `` [`Self::name`] `` / `` [`name`] `` / `` [`crate::…`] `` (公開 doc から private item への link は workspace の `Cargo.toml` が `private_intra_doc_links = "allow"` で許している)。直し方は item の公開性ではなく **この doc から link が張れるか**で選ぶ: 他 module に private で張れないなら `PRIVATE_ELSEWHERE` と同じく持ち主の module を link して item は backtick。`test item only` は `TEST_FN_NAME` と同じく script は決めない。名前を出す必要が無ければ外して言い直してもよい。PR #386 の P1 (codex は `` [`Self::insert_chunk_with_vector`] `` を求めた)、PR #387 の P2 (非公開の doc の散文も同じ規則) |

exit 1 になるのは `BARE_TREE_ITEM` / `LINKED_NOT_IN_TREE` / `MODULE_DOC_RELATIVE_LINK` / `TEST_ITEM_UNLINKED`。
`PRIVATE_ELSEWHERE` / `COMPOSITE` / `FILE_NAME` / `TEST_FN_NAME` / `PROSE_TREE_NAME` は人が読む
(`PROSE_TREE_NAME` が拾わない 1 語の名前も、追加行の doc を人が読んで見る)
(誤検出もあるが、**形で skip すると #52 になる**)。script の「張れる」は近似 (同 file か
`pub` 系か) なので、迷ったら下の規則の最後の行 = link にして `cargo doc --no-deps` を 1 回回す。`--whole-tree` は diff ではなく tree 全体を
出す計測用で、push 前には使わない。

**identifier だけに絞らない。** 旧 grep の 2 つ目を `` '\[?`[A-Za-z_][A-Za-z0-9_:]*`\]?' `` にすると
項は減る (#237 の diff で 170 → 100。via: 旧コマンドの `grep -oE` をそれに差し替え、末尾を
`sort -u | wc -l` にして `fe7ac23...70dc178` で実行) が、落ちるのは `COMPOSITE`
= 実際に P1 を受けた形なので、絞ると意味が無くなる。script はこの理由で全 span を読む。

`` [`..`] `` の path の作り方 (実測は `.dev/knowledge/comments-the-compiler-cannot-see.md` (KB の記録。DT には無い)):

- **`//!` の中は bare 名も `self::` も解決しない。** 同じ file の item でも
  `` [`crate::db::search`] `` と絶対で書く
- `///` は同 scope なら bare でよい。`` [`Self::method`] `` も張れる
- `tests/` crate から lib の **`pub`** item は `` [`grooveseek::db::ParsedQuery::match_expr`] ``
  の形で書く。**`pub(crate)` は届かない**ので backtick + 散文。なお `tests/` の target は
  `doc = false`、`benches/` は `cargo doc` が document しないので、この 2 つの中の link を
  検査するのは `cargo doc` ではなく codex だけ
- 同じ `#[cfg(test)] mod tests` の中なら、隣の test fn 名は bare link
- **`#[cfg(test)]` の item へのリンクは `cargo doc` が検証しない。** 存在する名前でも
  存在しない名前でも `cargo doc --no-deps` は exit 0 (2026-09-04 に対照つきで確認)。
  rustdoc は test module を解決しないので、**リンクにすると「検証済みの参照」に見えて
  何も検証していない**状態になる。逆方向 = **非 test の doc から test item へは link を
  書けない**: `cargo doc --no-deps -p grooveseek --all-features --document-private-items` が
  `no item named 'tests' in module 'code'` で exit 101 (2026-09-10、`plugin.rs` の `pub(crate) fn`
  に probe を置いて確認。`--document-private-items` 無しだと `pub(crate)` の doc は生成されず
  exit 0 になる — probe は必ずこの flag で打つ)。非 test の doc から test 名を呼ぶときは、
  持ち主の module を link し (届くなら)、届かなければ名前を外して散文で言い直し、**stale 検出が要るなら test で書く** (`include_str!` して
  `fn <name>(` を探す形。PR #263 の
  `a_test_named_by_a_doc_comment_in_this_file_still_exists`)。codex はここをリンクにせよと
  P2 で言ってくるので、**対照 (名前を 1 文字変えて `cargo doc`) を添えて返す**
- **同じ module の doc から、その module の private item へは張れる。** `const LENGTH_PENALTY`
  のような非 `pub` の const でも、`quality.rs` の `//!` / `///` からなら rustdoc が解決する
  (2026-09-04 に確認: リンク化して `cargo doc --no-deps` が exit 0、対照として 1 語を存在しない
  名前に変えると `error: unresolved link` で exit 101 = lint は生きている)。**「private」の一語で
  下の行へ振らない** — 台帳 #43 はそれで P2 を受けた
- **リンクにできない item は backtick のまま残し、持ち主を名指す** — 持ち主の module が
  link できるなら **必ず link する**。path は書く側で決まる: lib の中からは `` [`crate::…`] ``、
  `tests/` / `benches/` からは別 crate なので `` [`grooveseek::…`] `` (表の `PRIVATE_ELSEWHERE` と同じ。
  `AGENTS.md`「Link the module and leave the item in prose」: **他** module に private な item、
  `tests/` crate から見た lib の `pub(crate)` item)。持ち主の module が private な nested mod で
  そこへも届かないなら、**到達できる一番近い祖先** を link する (privacy は module にも効く。
  `fallback_whole_query` が `no item named 'fts_query' in module 'db'` で落ちたのはこの形、
  `.dev/knowledge/comments-the-compiler-cannot-see.md` (KB の記録。DT には無い))。
  散文だけで済ませてよいのは、link できる持ち主が無い場合だけ: 非 test の doc から名指した
  `#[cfg(test)] mod tests` の中の item (module 自体が rustdoc に無い) / 別の `tests/` crate の
  test fn。**item だけが `#[cfg(test)]` で gate されている** (`db.rs` の `rrf_topk`、`config.rs` の
  `discover_at` のような形) なら持ち主 module は rustdoc にあるので、`` [`crate::db`] `` の
  module link は要る (codex P1 on #296 round 2)。
  **迷ったらリンクにして `cargo doc --no-deps` を 1 回回す** — 張れないなら
  `unresolved link` で落ちるので、推測する必要が無い

**見えるのは追加行だけ** (`^+` で絞っている)。既存行に残った古い名前はここには出ない —
そちらは `cargo doc` と review 側の仕事。分類の実例は
`.dev/knowledge/archive/prs/pr237-feature-55-pr2-sweep.md` の表、script の設計と tree 全体の
計測値は `.dev/knowledge/doc-link-sweep-script.md` (どちらも KB の記録。DT には無い)。

## push する前にローカルの Codex で前掃除する

GitHub の round は 1 回 25 credits と 10 分強を使い、fix を push するたびに P2 が返る連鎖に
なりやすい (feature-58 / PR #291 は 15 round、内訳は `.dev/knowledge/feature-58-summary.md` (KB の記録。DT には無い) の
「codex round」節)。**同じ目 (Codex CLI) に push 前の diff を見せて収束させ、GitHub は確認の
round に使う** — 2026-09-09 の user 判断。役割は **ローカル = 明白な違反の前掃除、GitHub = 最終確認**:
ローカルが approve でも GitHub は P2 を出す (同 summary の r7〜r9) し、focus を当てればローカルが
GitHub より先に本物を拾う (同 r4 / r5、round 10 後の 2 件)。どちらか一方で済ませない。

**plugin / CLI が無い環境では前掃除なしで GitHub round のみ**。無いときは push 前の実行が
黙って skip にはならず止まる (plugin 未 install は `Cannot find module` で exit 1、CLI 無しは
`codex: command not found` で `models:` が空になり exit 1)。**未 login だけは事前に検査されない** — review は
`ensureCodexAvailable` (CLI の有無だけ) しか通らず、認証は app-server が起動してから失敗する。
login 状態は自分で `/codex:setup` を打って確かめ、無ければ `codex login`。止まった時点で
入れるか諦めるかを決め、諦めたなら下の GitHub round を最初から回す。

**打つのは、この branch を push するたび** (上の sweep と同じ)。PR を開く前も、GitHub round の
指摘を直した後も同じ。

前提: plugin `codex@openai-codex` が install 済 (`~/.claude/plugins/installed_plugins.json` に載る)、
`codex --version` が 0.153.4 以上 (下の実行形を確かめた版)、`codex login` 済 (`/codex:setup` が状態を出す)、
`jq` が PATH にある。

### 実行形

下の `codex_review_round.sh` と同じ受け方 — controller (= main agent) が `run_in_background` で打ち、
stdout / stderr を scratchpad の file に分ける。**subagent `codex:codex-rescue` に打たせない**:
plugin の agent 定義は `task` だけを forward し、`adversarial-review` は呼ばないと決めている
(plugin の `agents/codex-rescue.md`「Forwarding rules」)。契約に反する prompt でたまたま動いても、
plugin の更新で壊れる:

```bash
S="<scratchpad>"; rm -f "$S/local-1.out" "$S/local-1.err" || exit 1
CODEX_PLUGIN=$(ls -d ~/.claude/plugins/cache/openai-codex/codex/*/ | sort -V | tail -1)
MODELS=$(codex debug models | jq -r '[.models[] | select(.visibility == "list")] | sort_by(.priority)[].slug' | tr -d '\r'); echo "models:" $MODELS
MODEL=${MODELS%%$'\n'*}
test -n "$MODEL" && node "${CODEX_PLUGIN}scripts/codex-companion.mjs" adversarial-review --wait --base main --model "$MODEL" --cwd "<abs repo>" "$(cat "$S/local-1-focus.txt")" > "$S/local-1.out" 2> "$S/local-1.err"; rc=$?; echo "exit=$rc"; (exit $rc)
```

- path は `ls | sort -V | tail -1` で解決する。`${CLAUDE_PLUGIN_ROOT}` は plugin 自身の command /
  agent の中でしか定義されず、version の directory を literal で書くと plugin の更新で外れる
- `--model` は明示し、**名前は直書きせず `codex debug models` の一覧から選ぶ** (`list` を `priority` 順に並べた先頭)。
  使える model は Codex CLI の版で変わり、一覧に無い名前は 400 (`model_not_in_accessible_catalog`) で
  review の前に止まる。直書きの名前は CLI を更新しなくても一覧から消えた (kuriya #1329)
- `~/.codex/config.toml` の既定に任せない。desktop app と共有の file なので、app の側の新しい model 名が入っていると
  CLI では 400 になる。`~/.codex/models_cache.json` も app と CLI が上書きし合うので、一覧として読まない
- 最後の `(exit $rc)` は、block の終了 code を review の結果に合わせるため。`echo` で終えると、失敗しても
  background の完了通知は exit 0 になる
- `models:` の後が空なら review は打たれず、`exit=1` で `local-1.*` も出来ない (先頭の `rm` は、この時に前の回の
  結果を今回のものと読まないため。消せなければそこで止まる)。block の stderr (`command not found` /
  `parse error`) を読み、何も無ければ `codex debug models` を単独で打つ
- 未 login だと、CLI に同梱の一覧が error なしで返る (使えない名前も混ざる)。一覧の名前が 400 なら login を確かめる
- `Selected model is at capacity` で落ちたら、`models:` の次の名前を `--model` に渡して打ち直す。
  model ごとの記録と runtime の罠は `.dev/knowledge/codex-plugin-review-model-pitfalls.md` (KB の記録。DT には無い)
  (ここに写さない)
- **focus は Write で file にして `"$(cat file)"` で渡す**。二重引用符の中に直接書くと backtick が
  command substitution される (`tune: command not found`、kuriya trap #159)
- npm で `@openai/codex` を更新した直後は、更新前に起動した shared runtime の `codex.exe` が残って
  同じ 400 を返す。`Get-Process codex` の StartTime が更新より前なら `taskkill` する (desktop app の
  `AppData\Local\OpenAI\Codex\bin\…\codex.exe` は別物、触らない)
- 対象を決めるのは **`--base main`** (= `main...HEAD` の diff。plugin の `scripts/lib/git.mjs` の
  `resolveReviewTarget` は `base` があれば `scope` を見ない)。`--scope branch` は `--base` 無しの時に
  default branch を検出する別経路なので、`--base main` と並べて書かない (ローカル r1 の medium)。
  **未 commit の変更は対象外** — commit してから打つ。`.md` だけの diff でも動く

### round を打ち終えたら、この checkout の broker の木を止める

local round は、終わっても plugin の broker (`app-server-broker.mjs serve`) とその下の木
(`codex.js app-server` → `codex.exe app-server` → review ごとに 1 組増える `node_repl` / `node`) を残す。
1 本でおよそ 300 MB で、plugin の SessionEnd の後始末もすり抜ける (kuriya issue #594、grooveseek)。
**round ごとに** — `Verdict` が `approve` でも `needs-attention` でも、exit ≠ 0 でも — 結果を file から
読み終えたら、次の round を打つ前に止める (次の round は plugin が broker を立て直す):

```bash
python "C:/Users/yabushita/.claude/hooks/codex_broker_reap.py" --cwd "<abs repo>" --apply
```

- 止めるのは、`--cwd` がこの checkout (`git rev-parse --show-toplevel`) かその下の broker の木だけ。
  checkout の下に置いた worktree (`.worktrees\…`) と入れ子の repo (`.dev`) の broker は止まる。
  隣の worktree や別 repo の broker、desktop app (`ChatGPT.exe`、`\WindowsApps\OpenAI.Codex_…`、
  `AppData\Local\OpenAI\Codex\bin\…`) の木は止めない。git の checkout でない dir を渡すと、その dir と
  完全に一致する broker だけになる
- `skip: companion alive` が出たら、どこかで `codex-companion.mjs` が動いている (別の review の途中かもしれない)。
  **打ち直さない** — 止めないのが正しい結果。SessionEnd / SessionStart の hook が後で拾う
- 出力の行: `stopped: broker <pid> tree=…` / `stopped leftover: <pid>` / `removed: <broker.json>` /
  `skip: companion alive (…)` / `skip: protected exe in tree (…)` / `skip: changed since plan (broker <pid>)` /
  `skip: target too broad (…)` (ドライブ root や home dir を渡した。何も止めない) / `no plugin broker for …` /
  `other-cwd brokers (not touched): …`。`--apply` を外すと `would stop: …` を出すだけ (dry-run)
- **`codex` / `node` を名前で止めない** (`taskkill /IM`、`Stop-Process -Name`)。desktop app の
  `codex.exe` と、別の session の review を巻き込む。木の選び方は script 冒頭の docstring

### focus の書き方

plugin の `prompts/adversarial-review.md` の `User focus:` に差し込まれ、「weight it heavily」で読まれる。
効いた形は 3 要素 (feature-58 の r4 / r5 と round 10 後、`.dev/knowledge/feature-58-summary.md` (KB の記録。DT には無い) の
「ローカル terra」の段落):

1. **判定基準の名指し**: `AGENTS.md` の Code Review Rules と同じ基準で、P1 (壊れる) / P2 (edge case) を
   分けて列挙させる
2. **過去指摘の一覧 + 「その先を探せ」**: GitHub / ローカルで既に受けた指摘を箇条書きにし、同じ軸 —
   中断の状態機械 / 再 parse を飛ばす経路 / 上限の合成 (transport との整合) / 別入口の漏れ — で
   まだ指摘されていないものを探させる
3. **対象 module / 概念の名指し**: 「`document_fields` の全 reader / writer を辿れ」の形。名指しの無い
   round は approve が浅く、GitHub が次の round で P2 を出した (r7〜r9)

`claim_guard` C1 は focus 文にも効く (`4096 rows` + `every` で止まった)。数を書くなら定数名で書く。

### ローカルの結果の読み方 (GitHub round の「結果の読み方」とは別の表)

stdout の並びは header (`# Codex Adversarial Review`) / `Target:` / **`Verdict: approve|needs-attention`** /
summary 1 段落 / `Findings:` か `No material findings.` (plugin の `scripts/lib/render.mjs` の
`renderReviewResult`)。finding は `- [<severity>] <title> (<file>:<line>)` + 本文 + `Recommendation:` で、
severity は **`critical` / `high` / `medium` / `low`** の 4 段 (同 file の `severityRank`、この順に並ぶ)。
`grep -n '^Verdict:'` と `grep -n '^- \['` で引く — 隣接に頼らない。

| Verdict | controller の手 |
|---|---|
| `approve` | sweep を済ませて push |
| `needs-attention` | **`[critical]` / `[high]` / `[medium]` は push を止める** — 取り込むか、反証できる指摘は **実測つきの反証**を次の focus に書いて再実行 (「一理ある」で従わない — 台帳 category 6 の 23 回目)。**取り込む指摘なら severity を問わず、形が「読んでから書くまでに何かが挟まり得る」ものは「指摘を fix に写す前に、不変条件の書き込み点を表にする」節を通してから取り込む** (`[low]` も同じ — 兄弟の書き込み点を残すと、残り round をそこで使う)。`[low]` だけなら内容を見て即決: **skip なら push してよい、取り込むなら diff が変わるので次の round を打つ** (その round も上限に数える) |
| exit ≠ 0 / `Verdict` 行が無い | `models:` が空なら review は打たれていない (「実行形」節)。それ以外は `local-N.err` を読む。model 拒否 (400 / 404) / capacity / runtime の残留を切り分ける。判定材料が無いだけで「指摘なし」ではない |

**上限は push 1 回につき 3 round** — 打った回数で数える (approve で終わる round も、`[low]` を取り込んで
打ち直した round も 1 つ)。上限の出所は 2026-09-09 の user 判断「ローカルで収束させてから GitHub round」
(`.dev/knowledge/feature-58-summary.md` (KB の記録。DT には無い) の「後続」節に記録。GitHub round の上限が 3 / 5 なのと同じ理由 =
cost と、収束しない loop は spec の問題という判定)。**3 round 目が `needs-attention` で終わったら**:
`[critical]` / `[high]` が残っているなら fix が次の指摘を生んでいる (台帳 category 6) = user に相談
(介入ポイント 3)。`[medium]` / `[low]` だけなら取り込んで **4 round 目は打たず push** し、取り込んだ内容を
PR 本文に書いて GitHub round に確認させる (GitHub が最終確認、の役割どおり)。自分で上限を上げない。
**ここで取り込む指摘も severity を問わず、形が「読んでから書くまでに何かが挟まり得る」ものは**
**「指摘を fix に写す前に、不変条件の書き込み点を表にする」節を通す** — 次のローカル round が
無いので、残した兄弟の書き込み点は GitHub round まで残る。
**fix を書いたら「その fix の最悪ケース」を自分で 1 つ書いてから出す** — r10 の fix (KNN の page が
空でも広げる) は r11 で「match 0 の corpus が cap まで広げ続ける」と返った。

ローカルは GitHub の代わりにならない。GitHub round (下の節) は残し、sentinel / P-badge の判定は
これまでどおり script が持つ。

## 1 round の回し方 (controller = main agent)

Phase A 最大 600 s + quiet window 180 s で **tool の 10 分上限を超え得る**ので、`run_in_background` で回し、
stdout / stderr を scratchpad の file に分けて受ける (stdout = review の中身、stderr = 進捗、ASCII のみ):

```bash
S=<scratchpad>
bash "<この skill の base directory>/scripts/codex_review_round.sh" <PR#> <max_rounds> 600 > "$S/r1.out" 2> "$S/r1.err"; echo exit=$?
```

re-review round (P0/P1 を fix して push した後) は **body file を 4 番目の位置引数に渡す** (`<PR#>` `<max_rounds>` `<per_round_timeout_sec>` の次。option は数えない)。本文は
`@codex review` で始め、続けて fix sketch。**`@codex` を本文中で bare word でも使わない、
verb は `review` のみ** (罠 15 / 18)。heredoc ではなく Write で file にしてから渡す。
`-` を渡すと stdin を本文にする (`gh pr comment --body-file -` と同じ)。script は本文を起動直後に
1 回だけ一時 dir の snapshot へ copy し、検査も投稿もその snapshot で行う (検査後に元 file が消えたり
書き換わったりしても、検査した本文がそのまま投稿される)。file が無い / 空 (stdin が空も) / 1 行目が
`@codex review` で始まらない時は、GitHub を読む前に exit 2 で止める (相対 path は呼び出し側の cwd 基準):

```bash
bash "<この skill の base directory>/scripts/codex_review_round.sh" <PR#> <max_rounds> 600 "$S/r2-body.md" > "$S/r2.out" 2> "$S/r2.err"; echo exit=$?
```

round ごとに別プロセスで、状態は持たない。初回かどうか (罠 51) も今が何 round 目か (罠 16 / 28) も
PR の `@codex review` 投稿履歴から導く。stderr の `round N/M` 行で確認できる。

別 repo の PR は、上の 2 つの形の `<PR#>` の前に `-R owner/repo` を足す (round ごとに毎回。状態を
持たないので、round 2 で付け忘れると checkout の repo の同番号 PR を読む。KB で起きた例)。

## 結果の読み方

| exit / stdout | 意味 | controller の手 |
|---|---|---|
| `CONVERGED=true` **かつ `first_invocation=true`** | PR を開いた直後の round。指摘は差分ではなく **baseline** 側にいる (罠 51) | stdout 冒頭の `=== Baseline ... ===` を読んでから収束を宣言する |
| `CONVERGED=true` | 収束 (P2 / P3 の note が付くことがある) | P2 / P3 は内容を見て取り込み or skip を即決。**取り込む指摘は P2 でも P3 でも、形が「読んでから書くまでに何かが挟まり得る」ものなら「指摘を fix に写す前に、不変条件の書き込み点を表にする」節を通してから**。merge へ |
| `WARN P0/P1 issues present` | blocking な指摘あり | `=== Inline P0/P1 ===` と `=== Top-level summary ===` を読んで fix → push → 次 round。**指摘が「読んでから書くまでに何かが挟まり得る」形なら、fix の前に「指摘を fix に写す前に、不変条件の書き込み点を表にする」節を通す**。上限は script が見張る (exit 7) |
| `INDETERMINATE (... produced nothing ...)` | 3 endpoint とも 0 件 = **答えが無かった** (罠 57)。`state_ok` は前 round の残り香 | quota (罠 56) / 未達 (罠 47) / 沈黙 (罠 9) を切り分けて user 報告 |
| `INDETERMINATE (no sentinel + no clean state)` | 判定材料不足 | `=== Inline, this round - ALL ===` を人が読む。必要なら再 trigger |
| exit 3 | reaction はあるが答えない (罠 9) | user に escalate ("suspect stale connector") |
| exit 4 | terminal error、**quota 切れを含む** (罠 10 / 56)。本文は stdout | retry しない。quota なら回復時刻を添えて user 報告 |
| exit 5 | trigger に reaction が 1 つも無い = 届いていない (罠 47、実測 8 回中 2 回) | 同じ commit に再 trigger (自動 1 回)。2 回目も届かなければ user 報告。届かなかった trigger も履歴上は 1 round と数える (安全側) |
| exit 6 | trigger の POST が 3 回失敗 (罠 50) | 待たずに abort。数分置いて再実行 |
| exit 7 | `max_rounds` に到達、**何も投稿していない** (罠 16 / 28) | user に報告 (続行 / 妥協 / scope 縮小の判断)。自分で上限を上げて再実行しない |
| exit 2 | 引数の誤り。何も投稿していない。stderr は原因で分かれる: ① option / 位置引数の誤り (未知の option、`-R` の値が無い / `-` で始まる、位置引数が数字でない / 多すぎる) → usage 行。② **`-R` と `GH_REPO` が別の repo を指している** → `ABORT: ...` 行 + `Action:` 行、github.com 以外の host → `ABORT: ...` 行のみ。③ **body file が存在しない / 通常 file でない / 読めない / 空 (`-` で stdin が空も) / 1 行目が `@codex review` で始まらない** → `ABORT: trigger_body_file ...` 行 + `Action:` 行 (GitHub を読む前、`--dry-run` でも検査する)。④ **`--root` の path が存在しない / dir でない / git の作業ツリーでない / 作業ツリーの top level でない (サブ dir。親の checkout へ付け替えない)** → `ABORT: --root <path>: <理由>. Nothing was posted.` 行 + `Action:` 行 (git の生の stderr は出さない。GitHub を読む前、`--dry-run` でも検査する) | usage を見て直して打ち直す — option は `<PR#>` より前に置く、`-R` と `GH_REPO` はどちらか一方にする、body file は Write で書き直して path を確かめる、`--root` は review する checkout の root の絶対 path にする (`git -C <path> rev-parse --show-toplevel` で確かめる) |
| exit 8 | **投稿前の判定材料が読めなかった。何も投稿していない** (round も消費していない)。GitHub の読み取り (repo 名 / PR の存在と URL / baseline / trigger 履歴 / dry-run の head) の失敗に加えて、それを元に jq で作る値 (trigger の数 = round 番号、baseline の件数と表示、head、URL) が失敗した、または数字・形が合わない場合も含む。dry-run も成功の行を出す前にここで止まる。stderr の `ABORT: could not read …` が何かを言う。もう 1 つの原因は **一時 dir の作成・解決の失敗** (GitHub を読む前): stderr は `ABORT: could not create a temporary directory.` または `ABORT: could not resolve the temporary directory <path>.` | `ABORT: could not read …` なら `gh auth status` / rate limit、`-R` の repo と PR 番号の組を確認して再実行。一時 dir の行なら `TMPDIR` が指す dir (存在するか) と書き込み権限を直して再実行。どちらも投稿していないので、再実行で round は増えない |
| exit 9 | **trigger は投稿済み**で、trigger 後の判定材料が読めなかった。判定 (`CONVERGED` / `WARN` / exit 3 / 4 / 5 / 10) は出していない。原因は stderr の `ABORT:` 行で分かれる: ① round の delta を計算できなかった (罠 59、`... could not be computed`) / ② trigger 後の GitHub の読み取りが失敗した、または空だった (`could not read ... after the trigger was posted`)。対象は timeout 時の trigger comment の reactions (= codex が受け取ったか不明)、Step 4 で読む reviews / issue comments / inline comments / head sha、およびそれらから数えた値。poll 中の一時失敗は次の poll で取り直すので、ここには来ない。reactions が読めて bot の `eyes` / `+1` が無ければ exit 5 で、こちらにはならない | どちらも **空欄を「指摘なし」と読まない** — 判定材料が無いだけ。① は再実行してよい (**再実行は新しい trigger を投稿し、1 round と数える**)。② は **自動で再 trigger しない** — 届いていた trigger に重ねて 1 round を捨てかねない。stderr に出る 3 endpoint と reactions を手で読み、codex が答えていればその内容で判断、答えも reaction も確かめられなければ user 報告 |
| exit 10 | `Provided git ref <sha> does not exist` — push 直後の trigger で codex 側にまだ ref が無い (罠 60、PR #258 / #265 / #293 で 3 回)。本文は exit 4 と同じ語彙だが transient | `gh api repos/<o>/<r>/commits/<sha>` で head の存在を確かめ、body file 付きで **1 回だけ** 再 trigger (1 round と数える)。**2 回目も exit 10 なら止めて user 報告** (stdout / stderr を残す。#293 は 5 分空けた再 trigger も同じ本文だった = 待ち時間の根拠が無い。次に打つなら新しい push の後か、user が時刻を決める)。避けるには push と `gh pr create` の間を空ける。同じ round に quota 等の terminal 本文が並ぶと exit 4 が勝つ (script が comment ごとに分類) |

`=== Inline, this round - ALL of them ===` は badge の有無を問わず全部出す (罠 23: 列挙の外に指摘が来る)。
P-badge の計数が 0 でもここを読む。

## 指摘を fix に写す前に、不変条件の書き込み点を表にする

**取り込むと決めた、コードに対する指摘なら、出どころも severity も badge の体系も問わず、
形が「読んでから書くまでに何かが挟まり得る」ものは、この節を通してから fix に写す。**
対象は**既にあるコード**への指摘 — 実装後の task review / 最終 review / ローカル前掃除 /
GitHub round。**spec や plan への指摘は書き込み点がまだ無いので表にしない**。その形の指摘を
spec / plan の段階で受けたら、不変条件の 1 行をそこに書いておき、表は実装後に作る。
GitHub round の P0/P1 / P2 / P3 でも、ローカル前掃除の `[critical]` / `[high]` / `[medium]` /
`[low]` でも同じ — **これは例であって条件ではない**。条件は「取り込む」「コードに対する」「形」の
3 つで、severity の列挙に読み替えない (列挙は必ず 1 つ足りなくなる)。形の見分けは badge ではなく
文面でする — 「X を読んでいる、その後 Y を書いている、その間に Z が挟まり得る」と読める指摘が
ここへ来る。
この形は**指摘された行だけ直すと、同じ不変条件の別の書き込み点が次の round で返る**。
grooveseek-gate PR #3 は 1 つの不変条件 (「Argon2 を待つ前に読んだ判断 — hash / disabled /
lock / session の有無 / 実行者自身の admin 権限と session — は、それが正当化する書き込みと
同じ SQL 文で読み直す。状態変更と session 削除は 1 transaction にする」) に round を使い切った。
台帳 `.dev/knowledge/repeat-offences-ledger.md` (KB の記録。DT には無い) の category「自分の修正が次の指摘を生む連鎖」
(**対策が効いていない**と印の付いた category) の最新 instance がこれで、経緯は
`grep -n 'CODEX round' .dev/archive/2026-09-16-plan3-web-gui-sdd/progress.md` で引ける。

**step 1 — 不変条件を書く (controller)。** 指摘ごとに 1 行、**fix ではなく不変条件**を:
「**X を読んでから Y を書くまでに Z が挟まり得る → X の再確認は Y と同じ atomic な境界の中**」。
**境界の名前は状態で変わる** (SQL なら同じ文 / 同じ transaction、in-memory なら lock を握った
1 区間か compare-and-swap、file なら**読みから公開までを覆う** lock / version 検査 (CAS) などの
直列化)。**`rename` 単体を境界と書かない** — atomic になるのは公開だけで、2 つの書き手が同じ X を
読んでから別々の版を rename すれば Z はやはり挟まる。rename を挙げてよいのは、読みを覆う
直列化がある protocol の**最後の一歩**としてだけ。
fix の文 (「reset で session を消す」) を先に書くと視野がその行に閉じる。そこが連鎖の入口だった。

**step 2 — 列挙は subagent に出す。** **dispatch するのは 1 つだけ。model は opus、仕事は表を
作ることだけ。** **Explore 型は使わない** — read-only な代わりに Write tool を持たないので、
表を file に落とせない。出すのは general-purpose で、**出力先の path は controller が brief の中で
名指しする** (scratchpad の下)。あわせて「**その file 以外は書かない、repo の中は読むだけ**」と
書き添える。brief には step 1 の行と、**引く語を名指しで**書く (名指しの無い brief は浅い —
ローカル前掃除の focus と同じ)。**語は step 1 が名指した状態と書き込み操作から引く**:
SQL なら column 名 / store の method 名 / handler 名と `UPDATE` / `INSERT` / `DELETE`
(`grep -rn "UPDATE users" <crate>/src/` のように column 側からも method 名側からも引かせる。
`<crate>` は review 対象の crate で、この repo なら `grooveseek/` — root 直下に `src/` は無い)、
file の状態なら
write / rename / remove の呼び出しと path の定数 (`grooveseek/src/eval.rs` の history 保存は tmp に
書いて `std::fs::rename` で置いている。**引く語の在りかであって、境界の例ではない**)、
in-memory の状態なら lock を取っている箇所と
その field を書き換えている箇所の**全部** (`grooveseek/src/server.rs` の `Arc<Mutex<_>>` 越しの
state)、API 側の変更なら endpoint の handler。**SQL はその一例であって定義ではない。**
返させるのは 4 列の表だけ。**1 行 = 1 つの呼び出し経路であって、1 つの書き込み位置ではない。**
同じ書き込み点が複数の経路から呼ばれるなら**経路ごとに行を分け**、`file:line` は重複してよい —
共有の mutation helper や 1 本の SQL 文が、X に依存する handler からも無条件の初期化 / import /
reset からも呼ばれる形がある。1 行に畳むと、その行に `n/a` も `no` も書けなくなる:

| 列 | 中身 |
|---|---|
| `file:line` | 書き込み点の位置。経路が違えば同じ値が何行あってもよい |
| 経路 | そこへ到達する入口 — handler / CLI subcommand / 初期化などを `file:line` か関数名で |
| 守られているか | `yes` / `no` / `n/a` + 1 句の理由 (「同じ文で読み直している」/「別 statement で reset している」)。**`n/a` はその経路が X を読んでいないとき** — 初期化、import、意図的に上書きする管理者 reset のような、X に依存しない書き手。理由には**なぜその経路が X を読まないのか**を書く。**判断を避けるための `n/a` は禁止** — 読まない理由を 1 句で書けないなら `no` にして controller に渡す |
| 直す先 | 移す先の atomic な境界 (同じ SQL 文 / transaction、lock を握った 1 区間、読みから公開までを覆う lock / version 検査 など、状態に合ったもの)。`rename` 単体は公開を atomic にするだけなので境界にならない。`yes` / `n/a` の行は空でよい |

**subagent は直さない。severity も付けない。列挙するだけ。** 判定を持たせると「これは重要でない」で
行が落ちる。**返させるのは表そのものではなく、その file の path** — inline text は truncate される。

**step 3 — 表で `no` になった経路は、指摘された行とまとめて同じ fix wave に入れる。**
fix の brief は**表をそのまま貼って始める**。指摘された行だけ直して push すると、
その push が次の round の指摘を作る。**`yes` と `n/a` の行は fix に入れず、表に残す** —
何を見て、なぜ触らないと決めたかの記録がそこにしか無い。

**step 4 — 表に無い書き込み点や経路が次の round で指摘されたら**、それは同じ category の新しい
instance = **台帳に記録する**。あわせて **brief の grep 語を広げ、何が漏れていたかを書く**
(column 名か、別入口の handler か、別 statement に分かれた reset か、同じ書き込み点へ届く別経路か、
そもそも grep していなかった状態の持ち方か)。

**なぜ controller ではなく subagent か。** controller は既に fix を頭に置いていて、grep の結果を
**確認**として読む — 当たっている行は見えるが、当たっていない行は目に入らない。gate PR #3 の
round 4 は台帳のこの層をそのとおり controller 自身が打った round で、それでも実行者自身の
session の有無 (round 5 で指摘) と、別 statement に分かれた期限切れ lock の reset (round 6 で指摘)
が漏れた。列挙を「fix を知らない者の唯一の仕事」にするのがこの節の全部。

## max_rounds の根拠

default 3 = cost-aware (25 credits × 3、Plus plan 月次 quota の 1-2%)。`/feature-flow` は
CLAUDE.local.md guardrail「5 round 経過で user 報告」と揃えて **明示的に 5 を渡す** (罠 28)。
上限は script が投稿履歴から判定して **投稿前に** 止める (exit 7) — 宣言だけでは効かない
(codex P2 on PR #222)。3 round で収束しない = spec / 設計の問題 = user 介入 (軌道修正)。

## 関連

- 罠の発見経緯: `.dev/knowledge/codex-review-loop-pitfalls.md` (KB の記録。DT には無い) (script が構造で防いでいないものも含む)
- caller: `/feature-flow` command の Phase 6 / CLAUDE.local.md の常時 guardrail 節
- ローカル前掃除の実体: plugin `codex@openai-codex` (`~/.claude/plugins/cache/openai-codex/codex/<version>/`) の
  `commands/adversarial-review.md` (公式の実行形) / `agents/codex-rescue.md` (`task` 専用、review には使わない) /
  `prompts/adversarial-review.md` (focus の差し込み先)。model / runtime の罠は
  `.dev/knowledge/codex-plugin-review-model-pitfalls.md`、効いた focus の実例は `.dev/knowledge/feature-58-summary.md` (どちらも KB の記録。DT には無い)
- 公式: [Codex GitHub integration](https://developers.openai.com/codex/integrations/github) /
  [Codex pricing](https://developers.openai.com/codex/pricing) /
  [GitHub REST: pull request reviews](https://docs.github.com/en/rest/pulls/reviews)
- 既知の制限: GraphQL 移行 (1 query で 3 endpoint) は未評価。bot login が変わったら script の `BOT` を更新。
  codex の「Codex Review Summary」issue comment (round ごとに Running → Completed と edit される) は
  script が除外している (判定は本文の 1 行目全体が `<!-- codex-pull-request-review-summary -->` のときだけ。前後の横の空白は許すが、先頭の改行は飛ばさない。同じ行に文が続く・2 行目以降で引用する指摘は落とさない) —
  marker の文言が変わると INDETERMINATE が再発するので
  `CODEX_SUMMARY_MARKER` を更新 (kuriya trap #410)

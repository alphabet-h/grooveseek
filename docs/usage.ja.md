# 使い方

`groove` コマンドのリファレンス — `index` / `status` / `serve` / `search` /
`graph` / `validate` / `doctor` / `eval` / `tune` / `service`。

> **English version**: [usage.md](./usage.md)

## 検索インデックスの構築 / 再構築

```bash
groove index --kb-path /path/to/knowledge-base
groove index --kb-path /path/to/knowledge-base --force   # 完全再インデックス
groove index --kb-path /path/to/knowledge-base --model bge-m3 --force  # BGE-M3 (1024 dim、多言語) に切替
groove index --kb-path /path/to/knowledge-base --wait 30   # 他の writer を最大 30 秒待つ (v1.22.0+)
```

指定ディレクトリ配下のソースファイルを走査し、既定の `exclude_dirs` セット (`.obsidian` / `.git` / `node_modules` / `target` / `.vscode` / `.idea` — [docs/behavior.ja.md](behavior.ja.md) の「ディレクトリ除外」参照) をスキップする。既定では `.md` のみ取り込み。`groove.toml` に `[parsers].enabled = ["md", "txt"]` を追加すると `.txt` もインデックス対象になる (タイトルはファイル名から派生: `deep-dive-2026.txt` → `"deep dive 2026"`)。`[parsers].enabled` は groove が**信頼する** `groove.toml` — `--config` で名指ししたもの、バイナリの隣にあるもの、`groove service install` が置いたもの — に書くこと。KB の隣で見つけただけの config は `[parsers]` が既定へ戻される ([信頼する置き場所 / しない置き場所](configuration.ja.md#信頼する置き場所--しない置き場所))。前回実行時と content hash が変わっていないファイルは `--force` を渡さない限りスキップされる。

`.txt` の本文は 1,500 字までなら 1 チャンク。それより長ければ、空行 → 行 → 固定の幅の順に切れ目を探し、1,500 字程度までのチャンクに分ける (v1.25.0+)。1 ファイルのチャンクは 512 までなので、約 380,000 字を超えるファイルではチャンクがもっと長くなる。意味での検索が届くのはチャンクの先頭だけのことがある。何で決まるかは [docs/behavior.ja.md](behavior.ja.md) の**テキストの分け方**を参照。

`[parsers].enabled = ["md", "rs"]` (v1.2.0+) を指定すると Rust のソースも index 対象になる。単位は見出しではなく**定義 1 つにつき 1 チャンク** — 詳細は [docs/behavior.ja.md](behavior.ja.md) のソースコードインデックスの補足を参照。他の言語は利用者が置く plugin として届き、`"py"` (v1.3.0+) は `groove-grammar-python` を、`"php"` (v1.5.0+) は `groove-grammar-php` を、先に grammar ディレクトリへ置く必要がある ([grammar plugin の置き方](clients.ja.md#grammar-plugin-の置き方-v130))。`[parsers.code].max_chunk_chars` を変えると既存ファイルの切れ目も変わるが、`index` は内容が変わっていないファイルとそれを区別できない — 警告を出して `--force` を名指しするので、再チャンクはそれで行う。

`--model` が受け付ける値:
- `bge-small-en-v1.5` (既定) — 384 次元、英語特化、初回 DL 約 130 MB
- `bge-m3` — 1024 次元、多言語 (100+ 言語、日本語含む)、初回 DL 約 2.3 GB。日本語主体の KB ではこちら推奨

既存インデックスでのモデル切替には `--force` が必須 (DB の `index_meta` テーブルにモデル / 次元が記録されており、不一致時は起動が拒否される)。

1 つの index に書く `groove index` は同時に 1 つだけで (v1.22.0+)、DB の隣の `.groove.db.writer-lock` に OS のロックを持つ。他の groove のプロセスが持っていれば、`groove index` は DB にも embedding モデルにも触れずに exit code 3 で止まり、stderr に持ち主 (pid は `.groove.db.writer.json` による値で、古いことがある) と次の手を出す。代わりに待つなら `--wait <SECONDS>`。書き手の `groove serve` (watcher が有効で、他の process がロックを持っていない時に起動したもの) は watcher が動いている間同じロックを持つので、その server の `rebuild_index` を呼ぶか、server を止めてから `groove index` を打つ。`--no-watch` の server が持つのは MCP `rebuild_index` の間だけで、reader として起動した server はロックを持たず `rebuild_index` を断る。reader と watcher が止まった場合は [behavior.ja.md](behavior.ja.md) を参照。exit code: `0` 成功、`1` 失敗、`2` 使い方の誤り (引数の parser による)、`3` 他の groove プロセスがロックを持っている、または `--wait` の期限が切れた。このロックが効くのはローカルディスク上の DB に限る: network file system 上では、OS のロックが効くかどうかがファイルシステム次第になる。[ADR-0031](decisions/0031-one-writer-per-index-by-an-os-lock.ja.md) を参照。

KB が git の repository の中の dir だと、DB とその隣のファイルはその repository の中にできる (どれも `kb_path` の親 dir に置かれるため)。`.groove.db` とその `-wal` / `-shm` のほかに、消されることのない writer lock の `.groove.db.writer-lock` と、持ち主のファイル `.groove.db.writer.json` / `.groove.db.writer.json.tmp-<pid>` がある。どれも commit するものではない。repository の `.gitignore` に 1 行書けば全部に当たる:

```gitignore
.groove.db*
```

SQLite だけを想定した `.groove.db-*` のような pattern は lock と持ち主のファイルに当たらない: 名前が `-` ではなく `.` で続くため。

### 外部の OpenAI 互換 embedding

既定は FastEmbed のままで、embedding の推論はプロセス内で行われる。代わりに HTTP の
embedding サービスを使うには、groove が信頼する `groove.toml` に `[embedding]`
セクションを書き、そのファイルがプロジェクトローカルなら `--config` で名指しする:

```toml
[embedding]
provider = "openai-compatible"
endpoint = "http://127.0.0.1:8001/v1/embeddings"
query_model = "query-model"
document_model = "document-model"
dimension = 768
request_dimensions = false
timeout_seconds = 60
max_input_chars = 8000
max_retries = 3
```

endpoint はインデックス時に document のチャンクを、検索時に検索テキストを受け取る。
groove がカレントディレクトリや Git の祖先で**見つけただけ**の config では、この
セクションは無視されて FastEmbed に戻る。[信頼する置き場所 / しない置き場所](configuration.ja.md#信頼する置き場所--しない置き場所)
を参照。

各リクエストは OpenAI 互換の `POST /v1/embeddings` の JSON 形 (`model` と `input`)
を使う。任意の `dimensions` 欄に対応した endpoint に限り、`request_dimensions = true`
にする。どの role にも model alias が要る: `query_model` と `document_model` は
それぞれ自分の role について共通の `model` より優先し、共通の `model` は書かれていない
role を埋める。したがって `model` 1 つだけ、上の例のように role 別 alias を両方、
`model` と role 別 alias 1 つ、のどれでもよい。`dimension` は必須: groove は HTTP provider を作る前に
この値でベクトル索引を開くか検証し、その後はベクトルの長さが異なるレスポンスを
すべて拒否する。1 つのリクエストが運ぶのは最大 64 入力で、endpoint がそれだけの数を受けなければ
もっと少なくなる (v1.25.0+、下の **endpoint が断った時・失敗した時** を参照)。groove は
索引を開く・検証する・配信するために endpoint を probe しない (次元を必須にし
probe しない理由は [ADR-0022](decisions/0022-embedding-provider-boundary.ja.md))。
例外は強制再構築だけで、`groove index --force` と MCP ツール `rebuild_index` の
`force: true` は、まず固定の文字列 `GrooveSeek endpoint probe` (知識ベースの中身は
含まない) を `document_model` で 1 件 embedding し、endpoint が断るか次元の違う
応答を返したら、索引から何も消していないと述べるエラーで止まる
([ADR-0024](decisions/0024-probe-the-endpoint-before-a-forced-rebuild.ja.md))。
`--force` が無ければ probe はしない。任意の `api_key` は
bearer token として送られる。`GROOVE_EMBEDDING_API_KEY` が設定されていればそちらが
優先され、token をファイルに書かずに済む。

provider、どちらかの model alias、または次元を変えると、実行時の設定が既存インデックスと
合わなくなり `groove index --force` が必要になる。`endpoint`、`api_key`、
`request_dimensions`、`timeout_seconds`、`max_input_chars`、`max_retries` を変えてもそうはならない。これらは記録される identity に含まれないので、alias の背後の
model が変わっても groove には分からない。endpoint が同じ alias で別の model を返すように
なったら、自分で `groove index --force` を実行すること。そうしないと、古い document の
ベクトルと新しいクエリのベクトルがエラーも出ずに一緒に検索される。`--model` は従来どおりの意味を保ち、
その 1 回の実行に限って FastEmbed を選び、`[embedding]` を上書きする。トップレベルの
`model` キーは FastEmbed 専用で、`provider = "openai-compatible"` と同時に書いた config は
groove が拒否する。provider を切り替える時はこのキーを消すこと。FastEmbed (既定の
provider) ではこのキーと `[embedding].model` が同じものを指すので、両方を書いた config も
拒否される。どちらか一方を残すこと。

**endpoint が断った時・失敗した時。** HTTP 400・413・422 は、endpoint がリクエストの中身を
断ったという意味である。入力が 2 つ以上なら、groove はリクエストを半分に切って分けて送り、また断られた
部分はさらに切る (v1.25.0+)。そのため、1 つのリクエストで 64 入力より少ない数しか受けないサーバにも、
設定は要らない。Hugging Face の Text Embeddings Inference は既定が 32 である。リクエストのすべての部分が
受け付けられたら、groove は stderr に (`--quiet` でも) 1 行を出す。例:
`The embedding endpoint refused a request of 64 inputs and accepted 32; sending at most 32 per request from now on`。
その後は、process が終わるまでその大きさを守る。大きさが上がることはないので、サーバの上限を上げた後は
`groove serve` を再起動すること。endpoint がまだ何も受け付けていない間は、断られたリクエストの次に先頭の
入力を 1 つだけで送り、それも断られたらそのファイルを諦める。理由は
[ADR-0034](decisions/0034-split-refused-embedding-requests.ja.md)。

ファイルが skip されるのは、1 つだけで送った入力を endpoint が断った時である (v1.25.0 より前は、
そのファイルのリクエストが 1 つでも断られた時)。`groove index` は
`warning: <file>: embedding endpoint rejected the input (HTTP <status>); skipped, the index keeps what it had for this file`
を出し、`skipped` に数え、そのファイルの既存の row を残して先へ進む。まだ row の無い
ファイルは代わりに `skipped, this file is not in the index` と名指しされる。
**`--force` のとき** (MCP `rebuild_index {force: true}` も) は、再構築が先に索引を空に
するので全ファイルがこの立場になる: 断られたファイルが 1 つでもあれば、他のファイルを
すべて索引し run を最後まで済ませたうえで exit 非 0 になる (MCP は counter の隣に `error`)。

endpoint がファイルを断り、その run ではどのファイルの入力も受け付けなかった場合は、run を最後まで
(削除も含めて) 済ませたうえで exit 非 0 で終わる: この形はファイルではなく `model` / `document_model` か
`endpoint` の誤りを指している。MCP `rebuild_index` は同じ run に `error` を返す。
入力は順に送る。そのため、変わったファイルが 1 本だけで、断られる入力がその中に 1 つある run は、
同じファイルの他の入力を先に送っていれば warning を出して exit 0 で終わり、それが最初の入力なら
exit 非 0 で終わる (v1.25.0+。それより前は、断られる入力が最初に送る 64 個の中にあれば exit 非 0 だった)。

HTTP 429・5xx は再試行し (`max_retries`)、401・403 とその他の 4xx はその場で run を
止める。入力が多すぎるリクエストにこれらの status で答えるサーバには、小さくしたリクエストを送らない。
サーバの上限を上げること。status 行が届く前の timeout・接続失敗は再試行し、その他の通信エラーは run を
止める。status 行が届いたらその status で決まり、body が止まっても途中で切れても変わら
ない (2xx で body が timeout したときは再試行する)。timeout したリクエストも切らない。入力が 2 つ以上の
リクエストの最後の試行が timeout だった時は、エラーが入力の数と `[embedding] timeout_seconds` を挙げる
(v1.25.0+)。サーバが遅いなら、この値を上げる。daemon は再試行の間 embedder を握ったままなので、検索も
その間待たされる。それが困る所では `max_retries = 0` にする。

入力は先に `max_input_chars` 文字で切られる。日本語は 1 文字が 1 token を超えることがあるので、
上限 8192 token のサーバでも 8000 文字を断る場合がある。warning が多くのファイルを挙げるなら
`max_input_chars` を下げる。断られたファイルは毎回の run で送り直す。断られる入力より前の入力は
そのたびに受け付けられ、課金のある endpoint ではその分が毎回課金される。`groove-schema.toml` の宣言キーが
変わった後は、断られた Markdown ファイルは「読めていない」ものとして数えられるので、endpoint が
断り続ける間は新しい宣言フィールドの集合が記録されず、そのファイルを直すか、`max_input_chars` を
下げるか、`groove index --force` を打つまで、検索は `fields` / `fields_not` の filter を断る。詳細は
[ADR-0025](decisions/0025-skip-rejected-inputs-and-retry-transient-embedding-failures.ja.md)。

`--force` は、SQLite として開けなくなった `.groove.db` の修復手段でもある (書き込み途中の切断や、migration 中に kill されたプロセスで起きる)。その状態では file を開くすべてのコマンドが、file の場所 (`--kb-path` の**親ディレクトリ**にある) と 2 通りの直し方を message で示して失敗する: file を消して `groove index` を実行するか、`groove index --force` を実行する。後者は file と `-wal` / `-shm` の付随 file を置き換えて最初から作り直す。索引は corpus から完全に導出できるので失うものは無い。`--force` 無しでは file に触らない。

### 進捗出力フラグ (v0.7.8+)

`groove index` の進捗表示を切り替える 2 フラグ。**相互排他** + フラグなしの既定動作は不変 (= 既存の per-file `  indexed: foo.md (N chunks)` 出力をそのまま維持)。

- `--quiet`: 各ファイルごとの出力を抑止し、開始 / `Found N source files` / `Done in ...` のサマリ 3 行のみ。harness (Claude Code Bash tool 等) では子 process の streaming 出力が exit まで集約 buffer されるため、`--quiet` で「無音 = 進行中」と認識可能。ハングと進行中の混同を防ぐ。warning は進捗ではないので抑止されない: `warning: <path>: failed to parse YAML frontmatter: ...` は `--quiet` でも出る。ロックを取らない書き手と重なった run が出す 2 つの `note:` の行 (v1.22.0+) も同じで、`--quiet` でも出る: `note: kept <N> row(s) another writer changed during this run; ...` と `note: skipped <N> rename(s) another writer changed during this run; ...`。
- `--progress`: 進捗 UI を表示。stderr の `IsTerminal` で自動分岐 — TTY なら `indicatif` バー (経過時間 / 件数 / % / ETA)、非 TTY (pipe / redirect) なら `Progress: N/M (P%)` 行を約 20 回 + 100% アンカー 1 回で flush。`tail -f indexing.log` で監視可能。

```bash
groove index --kb-path ./big-kb --quiet         # 完了まで silence
groove index --kb-path ./big-kb --progress      # TTY ではバー、pipe では定期行
```

`Done in` 行はその run が何をしたかを数える: `updated` (内容が変わって書き直したファイル)、`renamed`、`deleted`、`skipped` (disk にはあるが索引されなかった — read 不能 / size cap 超過 / 空 / hard link / 索引が持てない名前)、そして `frontmatter unparsed` (v1.7.0+)。最後のものは、その run で YAML frontmatter が parse できなかった Markdown の件数。各ファイルは上の `warning:` 行で名指しされ、`title` / `date` / `topic` 空で索引され、`frontmatter:unparsed` の tag が付くので `--tag-any frontmatter:unparsed` で一覧できる。frontmatter だけの stub は本文が無いので skip されるが、名指しはされたので数には入る。前回の索引から変わっていないファイルは再 parse されないので再カウントもされない。`--force` なら全件 parse し直す。例外は、v1.7.0 より前の版が書いた index に v1.7.0 以降を初めて当てる run で、変わっていない Markdown 全件の frontmatter を 1 回だけ読み直し、見つけたものに tag を付けて数え (再 embedding はしない)、`Tagged N unchanged Markdown document(s) ...` と報告する。次の run からは fast path に戻る。v1.25.0 で 1 回だけ走る Markdown の読み直し ([後述](#既存の索引を段落分割に更新する-v1250)) も、変わっていないファイルを parse する。frontmatter の点検が済んでいる索引では、壊れたものを `warning:` 行でもう一度名指しするが、数えるのはそのファイルの chunk が変わった時と、ファイルを skip した時だけ。`groove.toml` に `[index].fail_on_frontmatter_error = true` があると、run を完走して summary を出してから、この件数が 0 でなければ exit 1 で終わる。hard link と索引が持てない名前は v1.24.0 から `skipped` に数える。行の末尾が `, M not indexed (a name get_document cannot take, ...)` の時、その M は `skipped` の件数に含まれ、前のように足すものではない (行の文言は変わっていない)。名前のせいで外したディレクトリは、索引が読むはずのファイルを含むかによらず 1 つと数える。library の呼び手は skip したファイルを理由つきで `IndexResult::skipped_files` から受け取る ([ADR-0032](decisions/0032-report-why-each-file-was-not-indexed.ja.md))。その run で chunk を embed するか使い回した時は、chunk 数の後に `(this run: N embedded, M reused)` が付く (v1.21.0+)。先頭の数は索引全体、括弧はその run の数で、embedding model に送った chunk と、embed 入力 (chunk の本文。`[contextual]` ではパンくずを含む) が前と同じで保存済みの vector を使い回したもの。`--force` は全部計算し直す。endpoint がある file の最初に送った入力を断り、他の変わった文書が使い回しだけで済んだ run は何も embed していないので、全入力を断られた run と同じく exit 非 0 で終わる。

`.docx` の切り方を変えた版 (見出しを `word/styles.xml` から読む、本文を持たない見出しを次の節に畳む、表の行を 1 行に書く) で最初の `groove index` / `rebuild_index` は、変わっていない `.docx` を 1 回だけ読み直す。`.pptx` の読み方を変えた版 (v1.19.0: 表の行を 1 行に書き、改行を保つ) も、変わっていない `.pptx` を同じく 1 回だけ読み直し、専用の告知 (`Re-reading N unchanged .pptx document(s) once: table rows are now one line each, cells separated by tabs, and line breaks are kept; ...`) を、両方が走る時は `.docx` の告知の後に出す。どちらの読み直しも自分の形式のファイルしか読まない。`.docx` の告知行は、追いつく変更が表の変更だけの時は `table rows are now one line each, cells separated by tabs`、それ以外は `headings now come from word/styles.xml`。v1.20.0 は `.docx` / `.pptx` の chunk に表の行の位置も記録する: 追いつくのがその記録だけの形式では、告知は `table rows are now marked in each chunk` になり (`Re-reading N unchanged .docx document(s) once: table rows are now marked in each chunk; ...`、`.pptx` も同じ)、run は変わっていない `.docx` / `.pptx` を 1 回だけ読み直してその記録だけを書き、再 embedding はせず `updated` にも数えない。分かれ方が変わった文書は再 embedding して `updated` に数え、前と同じに分かれる文書はそのまま、新しい読み方で索引するものが無くなった文書 (例: `exclude_headings` が全セクションを覆うようになった `.docx` や Markdown) は索引から外して、空のファイルと同じく `skipped` に数える。`groove index` は文書を処理する前に `Re-reading N unchanged .docx document(s) once: ...` と知らせる (`--quiet` を付けた時は出さない)。MCP `rebuild_index` は quiet で走るので、そこでの手がかりは `updated` に数えられた再分割の文書だけ。そういう run で読めなかった `.docx` / `.pptx` (v1.25.0 からは `.txt` / Markdown も) は、サイズ上限超過でも parse 失敗でも、変更されたファイルの parse 失敗と同じく、読めるまで以降の run ごとに試され `Skipping ...` 行が繰り返し出る。それ以外は次の run から fast path に戻る。どの形式でも、再分割した文書を embedding endpoint が断った場合は同じく以降の run ごとに試され、その run で endpoint が入力を 1 つも受け付けなければ、変更されたファイルの時と同じく exit 非 0 で終わる ([外部の OpenAI 互換 embedding](#外部の-openai-互換-embedding) を参照)。**`groove serve` を使っているなら、止めてから、新しい版で `groove index` を 1 回打って終わるまで待ち、その後に新しい版の `groove serve` を起動して `rebuild_index` を 1 回呼ぶこと** ([下の手順](#既存の索引を段落分割に更新する-v1250)はどの形式でも同じ): file watcher は変わったファイルしか読み直さないので、その run まで変わっていない `.docx` / `.pptx` は前の版が切った chunk のまま。旧版の daemon が動いたままだと、読み直しの後に編集された `.docx` / `.pptx` を旧判定で書き、それは `--force` でしか戻らない。v1.19.0 以前の daemon が動いたままだと、v1.20.0 の読み直しの後に編集された `.docx` / `.pptx` は表の行の位置を持たずに書かれ、次の編集か `--force` までそのまま残る。

### 既存の索引を段落分割に更新する (v1.25.0+)

v1.25.0 は長いテキストを段落で分ける ([behavior.ja.md](behavior.ja.md) の**テキストの分け方**)。そのため、旧版が書いた索引に対する最初の `groove index` は、変わっていない `.txt` と `.md` をすべてもう 1 回読む。embed し直すのは変わる chunk だけで、1,500 字を超える `.txt` のすべての片、`##` / `###` の見出しが無く 1,500 字を超える Markdown の片、16,384 字を超える Markdown の節の片がそれに当たる。`##` の見出しがある普通の Markdown ばかりなら、embed し直すものはほとんど無い。時間がかかるのは長い `.txt` である。

それ以外は保存済みの vector を使い続ける。ただし、別の理由で今の版の作る chunk と食い違っているものも、この run で揃う。例えば `--force` なしで変えていた `exclude_headings` は、ここで効く。その結果 chunk が残らなくなった Markdown は索引から外れ、`skipped` に数えられる。

その run までは、索引にある chunk のまま検索できる。新しい版の server は変わったファイルだけを新しい分け方で書き、読み直しが残っていることは知らせない。`##` の見出しがある普通の Markdown だけの索引なら、下の手順の代わりに、すべての server を新しい版で起動し直して MCP の `rebuild_index` を 1 回呼べばよい。その間、検索は待たされる。新しい `groove` を前と違う場所に置いたなら、起動し直す前に、手順 3 に書いた変更をする。`groove.toml` を見つけられなくなった server は組み込みの既定値で動き、`rebuild_index` が文書を索引から消すことがある。stdio の server が複数あるなら、最初に起動した server の session で呼ぶ ([ほかの server は断る](clients.ja.md#1-つのナレッジベースを複数の-session-で使う))。

**手順。** 1 から 3 までの間、クライアントは検索できない。`groove service install` で入れた service のコマンドは、手順の下の表にある。

1. この索引を使う `groove serve` をすべて止める。service や常駐の daemon だけでなく、MCP クライアントが起動した stdio の server も止める (そのクライアントの session を閉じる)。編集 hook や定期実行のように `groove index` を自動で打つものも止めておく。そのままだと、次に動いた時にこの長い run が始まる。手順 3 までは、stdio の server を起動する MCP クライアントの session を開かない: 手順 2 の間に起動した server は読むだけになり、再起動するまでそのままになる。
2. 新しい版の `groove index` を、**server と同じ `groove.toml` を付けて**コマンドラインから打ち、終わるまで待つ: `groove --config /path/to/groove.toml index`。`groove service install` で入れた service は、自分で `--config` を打っていなくてもそういうファイルを読んでいて、`groove index` はそれを自分では見つけない。server に `--kb-path` や `--model` を渡しているなら、それも付ける。server に環境変数を渡しているなら (MCP クライアントの設定の `env` にある `FASTEMBED_CACHE_DIR`、`GROOVE_EMBEDDING_API_KEY`、`GROOVE_GRAMMAR_DIR` など)、打つ shell にも同じ値を設定する。server の引数に `--config` が無いなら (`groove service install` で入れた service には付いている、v0.20.0+)、先に下の**server が `groove.toml` を自分で見つけている場合**を読む。
3. 新しい版の `groove serve` を起動し、止めておいたものを戻す。新しい `groove` を前と違う場所に置いたなら、service を起動すると旧い方が動く。代わりに、install の時の `groove service install` のコマンドを、新しい `groove` で `--force` を足して打ち直す。MCP クライアントの設定の `command` や、`groove` を path で呼んでいる hook・定期実行も、新しい path に書き換える。server の `groove.toml` が旧い `groove` の隣にだけあるなら (server の作業ディレクトリか `.git` のある祖先にあれば、新しい `groove` も前と同じに見つける)、新しい `groove` はそこを探さない。起動する前に、server の引数と hook・定期実行に、そのファイルの path を付けた `--config` を足す。足さないと server は組み込みの既定値で動き、手順 4 が文書を索引から消すことがある: `.md` 以外の文書すべてと、組み込みの `exclude_dirs` の一覧だけにあるディレクトリの `.md`。
4. server が起動したら、MCP の `rebuild_index` を 1 回呼ぶ。今度は短い。手順 2 の間に足した・編集した・消したファイルを、これが拾う: server は起動時にそういう変更を探さない。

| OS | service を止める (手順 1) | service の `groove.toml` (手順 2) | service を起動する (手順 3) |
|---|---|---|---|
| Linux | `systemctl --user stop groove-<name>` | `~/.config/groove/<name>/groove.toml` | `systemctl --user start groove-<name>` |
| macOS | `launchctl bootout gui/<uid>/com.groove.<name>` | `~/Library/Application Support/groove/<name>/groove.toml` | `launchctl bootstrap gui/<uid> ~/Library/LaunchAgents/com.groove.<name>.plist` |
| Windows | [tray](#tray-monitor-windows-onlyv090) のメニューの **Stop**、または `taskkill /F /PID <pid>` | `%APPDATA%\groove\<name>\groove.toml` | tray のメニューの **Start**、または `schtasks /Run /TN groove-<name>` |

- `<name>` は install の時の `--service-name`。付けていなければ `groove` なので、Linux の unit は `groove-groove` になる。
- `<uid>` は `id -u` が出す数。
- `<pid>` は `serve` を動かしている `groove.exe` の pid で、タスク マネージャーで分かる。スケジュールされたタスクを終了しても、server は止まらない。ただし、`groove.exe` の隣に `groove-svc.exe` が無い状態で install したものは別で、その時はタスクを終了する。
- `groove.toml` の path は、`--config` に渡す時に二重引用符で囲む (macOS の path には空白がある)。PowerShell では `%APPDATA%` を `$env:APPDATA` と書く。install の時に `GROOVE_CONFIG_HOME` (Linux では `XDG_CONFIG_HOME` も) を設定していたら、ファイルは別の場所にある ([config home](#groove-を-os-サービスとして登録-v080) を参照)。

**server が `groove.toml` を自分で見つけている場合** (引数に `--config` が無く、ファイルが作業ディレクトリか、`.git` のある祖先にある場合。`groove service install` の config home にあるファイルは除く)、server はそのファイルの `[parsers]`・`[embedding]` などのキーを無視する ([どのキーか](configuration.ja.md#信頼する置き場所--しない置き場所))。`--config` を付けた手順 2 は無視しないので、両者が食い違う。

- 索引に `.md` 以外も入れるなら、手順 3 の前に、server の引数にも同じ `--config` を足す。足さないと、手順 4 が `.md` 以外の文書をすべて索引から消す。
- Markdown だけの索引なら、代わりに、手順 2 を server の作業ディレクトリから `--config` なしで打つ。server と同じ読み方になる。

**手順 2 に server の `groove.toml` を付け忘れると**、組み込みの既定の設定で走ることがある。

- 索引を既定の `bge-small-en-v1.5` 以外の model で作っていて、この run にその model が伝わっていなければ (`--model` でも、見つかった `groove.toml` でも)、`embedding model mismatch` で止まり、文書は変わらない。その message が勧める `--force` のコマンドは打たない: 索引全体が既定の model と既定の設定で作り直される。正しいファイルを付けて手順 2 を打ち直す。`--model` を足すだけでは足りない: 止まらずに走り、次の項のことが起きる。
- それ以外は走り続け、次のことが起きる:
  - `.md` 以外の文書がすべて索引から消える。正しいファイルを付けて打ち直せば、embed し直されて戻る。
  - Markdown が `exclude_headings` なしで切り直される。正しいファイルを付けて打ち直しても戻らず、そのファイルを付けた `groove index --force` で戻る。
  - 自分の `exclude_dirs` の代わりに組み込みの一覧が使われる。自分の一覧だけにあるディレクトリの `.md` が索引され、組み込みの一覧だけにあるディレクトリの `.md` は消える。正しいファイルを付けて打ち直せば、どちらも戻る。

**止め忘れた server を `groove index` が見つけるとは限らない。** exit code 3 で止まるのは、ほかの process が writer lock (v1.22.0+) を持っている間だけ。`--no-watch` の server と、reader として起動した server は持っていない。v1.22.0 より前の版の server はロックを取らず、編集されたファイルを旧い分け方で書き続ける。

途中で止まったら、もう一度打つ: 済んだ文書は embed し直さず、残りから進む。

MCP の `rebuild_index` でも同じ読み直しが走るが、告知が出ず、終わるまで検索が待たされるので、手順 2 はコマンドラインで打つこと。

**時間。** 英文の embedding にかかる時間 (測った機械での値。2026-12-29、Windows、CPU のみ):

| | BGE-small (既定のモデル) | BGE-M3 |
|---|---|---|
| 1,500 字までの 1 片 | 約 0.07 秒 | 約 0.95 秒 |
| 2 万字の `.txt` 1,000 本 (外挿) | 約 19 分 | 約 4.4 時間 |
| 50 MiB の `.txt` 1 本 | 約 35 秒 | 約 4 分半 |

1 片あたりの時間は、モデル・機械・endpoint で桁が変わる。テキストの言語でも変わる: BGE-small では、日本語の片は token が多いので、英文の片の 3 倍近くかかった。変わっていない `.txt` と `.md` をすべて読んで parse する時間 (`.md` なら、測った機械で 1 万本あたり最大約 15 秒、外挿) と、別の理由で変わる chunk の分は、これに加わる。

**run が出す行。** `groove index` は文書を処理する前に、読み直す形式ごとに 1 行を出す: `.txt` は `Re-reading N unchanged .txt document(s) once: ... (at least about P pieces in M document(s))`、`.md` も同じ形。片の数は、文に `at least` とあっても目安として読むこと。保存済みの長さから見積もった数で、段落の長さが片の半分を少し超える (750 字くらい) テキストでは実際の片が 2 倍くらいになることがあり、1,500 字を少し超えただけのファイルは 1 片多く数えることがある。最初の何回かの batch を embed した後に、時間の行がもう 1 つ出る。例: `Re-embedding about 1440 pieces: estimated 22 min at the current rate`。これは読み直し全体の時間で、もう済んだ片も含む。残り時間ではない。上の表の run では、実際の時間の約 0.8〜0.9 倍だった。段落が 750 字くらいのテキストでは、もとにする片の数が少なすぎるので短く出る: 実際の時間の、BGE-small で約 0.7 倍、BGE-M3 で約 0.4〜0.6 倍だった。片の少ない run では、この行は出ずに終わる。`--quiet`、MCP の `rebuild_index`、進捗の callback を渡した library の呼び出しでは、どの行も出ない。

**OpenAI 互換 endpoint での費用。** 片はすべて endpoint に送られる。1,500 字を超える `.txt` は、これまで `max_input_chars` で切った入力 1 つだったが、片の数だけの入力になる。そのため run が送る request が増え、課金のある endpoint では課金される token も増える。1 つの request は 1 ファイルの片を 64 まで運ぶ。

- **run の前に、server が 64 片にかける時間を確かめる。** `timeout_seconds` (既定 60) を超え得るなら、`timeout_seconds` を上げる。上げないと、再試行の後にそのファイルで run が止まり、打ち直しても同じ所で止まる。
- **1 つの request で 64 入力より少ない数しか受けない server にも、設定は要らない。** server が request を断ったら、groove はその後もっと小さい request を送る ([仕組み](#外部の-openai-互換-embedding))。Hugging Face の Text Embeddings Inference は既定が 32 で、`--max-client-batch-size 64` を付けて起動すれば、run ごとに最初に断られる request が無くなる。
- **server が 1 つだけで断る片のあるファイル** (例えば片が server の token 上限を超える時) は、索引に前の chunk を残す。server が受け付けるまで、ファイルの改名や移動をしない: groove は削除と新しいファイルとして扱うので、前の chunk が消える。

**前の版に戻して**、その版が索引に書いた時は、v1.25.0 以降に戻ったところで `groove index --force` を 1 回打つ。前の版はファイルを旧い分け方で書き、読み直しが済んだという記録は消さない。前の版の `--force` でも消えない。

読み直しを形式ごとに 1 回だけ行う理由は [ADR-0029](decisions/0029-reread-unchanged-documents-once-per-format.ja.md)、この分け方にした理由は [ADR-0033](decisions/0033-split-long-text-at-paragraphs.ja.md) を参照。

### モデル選択のトレードオフ

| 観点 | BGE-small-en-v1.5 | BGE-M3 |
|---|---|---|
| 初回 DL | 約 130 MB | 約 2.3 GB |
| 埋め込み次元 | 384 | 1024 (index ファイルが約 2.6 倍) |
| 実行時 RAM | 約 500 MB | 約 2 GB |
| index ビルド時間 | baseline | CPU 推論で約 3–10 倍遅い |
| 日本語精度 | 低い (英語中心語彙) | 強い (多言語 tokenizer + 訓練) |
| 英語精度 | 強い | 同等 |

モデル切替コスト (既存 index → 新モデル):

1. `groove index --kb-path ... --model <new> --force` で完全再 embedding (増分更新不可: `documents`/`chunks`/`vec_chunks` を全削除してやり直す)
2. 以降の `serve` / `index` はすべて同じ `--model` を渡す (または `groove.toml` に書く)。不一致は `index_meta` チェックで起動拒否

実務的な推奨: 最初に KB の**主要言語**に合うモデルを選び、具体的な精度問題が無い限りモデル間でブレない — 完全再 embedding が最も重いステップだから。

## MCP サーバの起動

```bash
groove serve --kb-path /path/to/knowledge-base
groove serve --kb-path /path/to/knowledge-base --model bge-m3   # index 時と一致必須
groove serve --kb-path ... --model bge-m3 --reranker bge-v2-m3  # + cross-encoder 再ランク
groove serve --kb-path ... --transport http --port 3100         # HTTP、複数クライアント
groove serve --kb-path ... --no-watch                           # ライブ同期無効
groove serve --kb-path ... --debounce-ms 2000                   # watcher の debounce (既定 500 ms)
```

既定では stdio トランスポート (1 クライアント / サーバ) で MCP サーバを起動する。複数クライアントを同時接続するには `--transport http --port <PORT>` (または `--bind <SOCKETADDR>`) を渡し Streamable HTTP に切り替える — 詳細は [HTTP トランスポート (複数クライアント同時接続)](clients.ja.md#http-トランスポート-複数クライアント同時接続) 参照。loopback 外の `--bind` は、groove が認証を持たないため追加で `--i-know` が必要。Linux で `LISTEN_FDS` を渡す service manager (systemd、または同じ protocol を話すもの) がある環境では、`--systemd-socket` でその service manager が既に bind した待ち受け socket をそのまま受け取れる。`--bind` / `--port` とは同時に指定できず、socket が渡されていない場合は TCP に落ちずに起動に失敗する。abstract socket — 名前が `@` で始まる `ListenStream=` — も拒否する。`SocketMode=` を効かせるファイルが無いためである。他の OS 向けビルドはこのフラグ自体を拒否する。trusted config の `[transport.http].systemd_socket` も同じ扱いで、実効 transport が socket を受け取れない stdio に解決されたときは、キーを無視せず起動を拒否する。ただし自分で `--transport stdio` を指定した場合は例外で、その 1 回に限りその config を stdio で動かせる。

サーバは 6 つの MCP ツール ([docs/mcp-tools.ja.md](mcp-tools.ja.md)) を公開し、インデックスをプロセス内に保持して低レイテンシでクエリに答える。`--model` が現在の index を作ったモデルと一致しない場合、実行可能なエラーメッセージで起動を拒否する。ファイルウォッチャ (既定有効) が `--kb-path` 配下のコンテンツ変更を検知して再インデックスする — [ライブ同期 (file watcher)](clients.ja.md#ライブ同期-file-watcher) 参照。

`--reranker` (任意、既定 `none`) はハイブリッド検索の上位候補に cross-encoder 再ランクをかける:

- `none` — 無効 (既定)
- `bge-v2-m3` — BAAI/bge-reranker-v2-m3 (多言語 100+、初回 DL 約 2.3 GB)。日本語 KB では推奨
- `jina-v2-ml` — jinaai/jina-reranker-v2-base-multilingual (多言語、約 1.2 GB)。軽量版。**Jina AI のライセンスは CC-BY-NC-4.0 で、研究・評価用途のみ、商用利用は不可** — 商用は Jina の API か marketplace 経由になる。商用の用途では `bge-v2-m3` (Apache-2.0) を選ぶこと
- `bge-base` — BAAI/bge-reranker-base (英語 / 中国語のみ、約 280 MB)。日本語では非推奨

再ランクは CPU では高い。しかも効いているのはモデルのロードではなく cross-encoder の推論そのものである。v1.0.0 に対して 1 台の Windows マシンで実測 (CPU のみ、埋め込み `bge-m3`、reranker `bge-v2-m3`、141 文書 / 1,855 chunk の KB、`limit = 5` なので候補プールは 50 ペア): 1 クエリが `groove search` で **74〜87 秒**、常駐 daemon の `/mcp` 経由で **74〜79 秒**。同じクエリを再ランク無しで投げると **3.1〜3.6 秒** と **約 0.1 秒**である。**常駐させても救われない**: reranker は `run_server` が起動時に構築するので、daemon の 2 本目以降にロードすべきモデルは残っていない。それでも 74〜79 秒かかる。効いているのは候補プールに対する cross-encoder の推論そのものである。有効にする前に自分のハードウェアで測ること: `groove search "<query>" --reranker bge-v2-m3` と `--reranker none` を同条件で繰り返し、プロセスの外側から時間を計る。`--rerank-by-default <BOOL>` (`--reranker` 指定時は既定 on) はすべての `search` 呼び出しで再ランクするかを制御する。**値を取るフラグ**なので、無効化は `--rerank-by-default=false` と書く。MCP ツール側は `rerank: Option<bool>` で per-query 上書き可能。reranker の切替に**再インデックスは不要** (index 非依存)。

v0.27.0 以降、`rerank_by_default` は `groove search` も読む。同じ `groove.toml` で「CLI は再ランクするがサーバはしない」という食い違いは起きない。コマンドライン側の per-query 上書きは `--reranker` そのもので、モデルを明示すればファイルが `false` でもそのクエリだけ再ランクし、`--reranker none` ならそのクエリだけ切れる (`groove eval` は意図的にこのキーを読まない — 測るのは `--reranker` が選んだパイプラインで、run fingerprint もそのモデルを記録するため、黙って別物を測ってはいけない)。

### 再ランクを有効にすべきケース

再ランクは精度とレイテンシのトレードオフ。使用パターン次第:

| シナリオ | 推奨 |
|---|---|
| 対話的エージェントフロー (LLM が 1 ターンで 2–5 回 `search` を呼ぶ) | **切っておく**。1 回 1 分超では「レイテンシ税」ではなく別の対話形式になる。BGE-M3 + 見出し加重 bm25 の検索品質で大抵十分 |
| 精度重視の単発クエリ (調査・定義的回答) | **1 クエリ 1 分を許容できるなら有効化**。支払いは 1 ターンに 1 回で、cross-encoder が意味的に関連する候補を明確に前に出す。ただし CPU ではその 1 分が回答時間そのものなので、既定 on より per-query の opt-in (`rerank: true`) を勧める |
| 混在 | `rerank_by_default = false` で始め、呼び出し側が個別に選べるようにする — MCP ツールの `rerank: true`、コマンドラインなら `--reranker <model>` |

再ランクを入れるべきサイン:

- トップ 5 が明白な正解チャンクを外すことが多い (クエリ言い換えをしても)
- インデックス側の表現と同義語 / 言い換え関係にあるクエリが失敗する (例: 日本語「バグ」 vs 英語 "error")
- エージェントが 1 ターンで何度も再クエリし、間違ったヒットを読むためにコンテキストを浪費している

再ランクは index 非依存なので、1 週間試して品質差を測り、見えなければ無効化してよい — 再インデックス不要。

## groove を OS サービスとして登録 (v0.8.0+)

`groove service install` で daemon を OS のユーザレベルサービスとして登録し、ログイン時の auto-start を設定できる (admin / sudo 不要)。

```bash
# デフォルト: service name 'groove'、bind 127.0.0.1:3100、auto-start ON
groove service install --kb-path /path/to/your-kb

# Multi-instance (= 複数 KB を別サービスとして実行)
groove service install --service-name work --kb-path /path/to/work-kb --bind 127.0.0.1:3100
groove service install --service-name personal --kb-path /path/to/personal-kb --bind 127.0.0.1:3101

# 確認 / 管理
groove service status                              # default 'groove'
groove service status --service-name personal      # 名前付き instance
groove service list                                # 全 instance
groove service uninstall --service-name personal               # unit のみ削除、config + DB 残す
groove service uninstall --service-name personal --purge --yes # config + .groove.db も削除
```

`uninstall --purge --yes` が消すのは、その instance の config home (`groove.toml` とサービスのファイル) と、`kb_path` が指す `.groove.db` とその隣の `.groove.db-wal` / `.groove.db-shm` (v1.24.0+)。`.groove.db` が symlink なら、その先の file とその隣の `-wal` / `-shm` を消してから link を消す。相対の `kb_path` は、サーバと同じく config home を基準に読む。`groove.toml` はあるが読めない (読めない、通常の file でない、1 MiB の config の上限を超える、UTF-8 でない、TOML として正しくない) とき、または使える `kb_path` が無いときは、DB の場所を決められないので、それ以上は何も消さない (v1.24.0+)。DB も config home も残し、理由と config home とその `groove.toml` を名指すエラーで終わる。この時点でサービスの unit は消えている。`groove.toml` を直して `groove service uninstall --service-name <name> --purge --yes` をもう一度打てば purge が終わる。または、KB の親 dir の `.groove.db` (とその `-wal` / `-shm`) を消してから、config home を手で消す。`groove.toml` がそもそも無いときは DB を名指すものが無いので、警告を出して config home だけを消す。隣の lock と持ち主のファイル (`.groove.db.writer-lock` と、プロセスが残していれば `.groove.db.writer.json`、`.groove.db.writer.json.tmp-<pid>` / `.groove.db.replace-lock`) は消さずに stderr に名前を出す。これらは索引の中身を持たない。消せなかったファイルは stderr に残したものとして出し、purge の残りは続ける。

purge は、DB を見る前から config home を消し終えるまで索引の writer lock (`.groove.db.writer-lock`) を握る (v1.24.0+)。その間に、lock の下で書く `groove index` やサーバが `-wal` を作り直すことはない。Linux / macOS では、サービスの停止はサーバの終了を待たない。Windows では scheduled task はサーバを止められない (task のプロセスは起動役の `groove-svc.exe` で、もう終わっている) ので、`uninstall` は `--purge` の有無にかかわらずサーバを自分で止める (v1.24.0+)。`groove-svc` は起動したサーバ (pid と、OS がそのプロセスに付けた作成時刻) を config home の `serve-pid.json` に記録し、`uninstall` はその pid がまだ `groove.exe` で作成時刻が記録と完全に一致するときだけ、そのプロセスを止め、終了を最大 10 秒待つ。同じ KB の別のサーバ (クライアントの stdio の `groove serve` など) には、それが writer lock を握っていても触らない。この記録ができる前に (古い `groove-svc` で) 起動したサーバは止めない。`uninstall` は警告を出し、lock を握るプロセスが分かればそれを手がかりとして名指し、`--purge` 無しなら成功で終わる。そのサーバは手で止める。記録したサーバが動いているのに止められなかったときは、pid と止め方を名指すエラーで終わる。`--purge` のときは何も消さない。`groove-svc` はサーバを起動する前に前回の記録を消し、新しい記録を書けなかったときは起動したサーバを止めて、起動を失敗にする (task の履歴に残る)。記録の外でサーバが動くことは無く、`uninstall` は古い記録のサーバを「終わっている」と取り違えずに、記録が無いと警告を出す。`uninstall` が記録を探す config home は、登録済みの task が名指すもの (Action の `--config <config home>\groove.toml`) で、task を消す前に読む。そのため `GROOVE_CONFIG_HOME` を付けて install したサービスのサーバも、付けない shell から止められる。両者が食い違うときは、どちらを使ったかを `uninstall` が出す。task が無い (または名指していない) ときは、これまでどおり `GROOVE_CONFIG_HOME` か既定の場所を使う。`--purge` が消す対象は task の値からは決めず、この shell が解決した config home (`GROOVE_CONFIG_HOME` か既定の場所) だけにする。task が別の config home を名指しているとき、またはこの shell が config home を解決できないときは、何も触らずに (task もサーバも file もそのまま) `--purge` を拒否し、両方の path と、打ち直す前に設定する `GROOVE_CONFIG_HOME` を出す。`install --force` も前のサーバの記録を同じ場所から読む。記録したサーバが動いている間に task がもう一度起動しても、何も起動せず記録もそのまま残す。この確認と起動、および記録を読んで止める処理は、config home の lock file `serve-pid.lock` で 1 つずつ順に行う。`groove service install --force` も (v1.24.0+)、task を登録し直す前に前回の install が起動したサーバを同じ方法で止める。動いているのに止められなかったときは、何も登録し直さずにエラーで終わる。そのうえで purge は lock を最大 10 秒待つので、2 つの待ちの合計は最大でおよそ 20 秒。それでも groove のプロセスが握っていれば、それ以上は消さない。DB も、それを名指す config home も残し、エラーで終わる。`.groove.db.writer.json` が読めれば、エラーは持ち主の pid と役割を名指す。その pid は `.groove.db.writer.json` に記録されたもので、古いことがある。後始末をせずに終わった持ち主や、lock を取ってまだ自分の記録を書いていない新しい持ち主の場合、そこには前の持ち主の pid が残り、OS がその pid を無関係なプロセスに使い回していることもある。この時点でサービスの unit は消えている。その pid が groove であることを確かめ (Windows: `tasklist /FI "PID eq <pid>"`、Linux / macOS: `ps -p <pid>`)、groove のときだけ止めてから (Windows: `taskkill /PID <pid>`。強制終了しかできないと返されたら `taskkill /F /PID <pid>` — scheduled task が起動したサーバはこれになる。Linux / macOS: `kill <pid>`)、`groove service uninstall --service-name <name> --purge --yes` をもう一度打てば purge が終わる。lock を取ると、`.groove.db.writer-lock` が無ければ作る。DB を置くはずの dir があれば、`.groove.db` が無くても作る。purge はそれを、他の lock のファイルと同じく残したもの (Kept) として出す。lock のファイルをそもそも作れない・開けないとき (権限、読み取り専用やネットワークのファイルシステム) は、握っているプロセスは分からない。purge は、索引に書いているプロセスがいないことを確かめられない旨を警告し、lock 無しで消す。writer lock を取らずに索引を読むプロセス (`groove search` のような読むだけのコマンドや、reader として動くサーバ) は締め出さない。Windows では、それが開いているファイルは残したものとして出る。

OS 別バックエンド:
- **Linux**: systemd-user (`~/.config/systemd/user/groove-<name>.service`)。ログアウト後も daemon を生かしたい場合は `sudo loginctl enable-linger $USER` を実行。
- **macOS**: launchd LaunchAgent (`~/Library/LaunchAgents/com.groove.<name>.plist`)。daemon の出力は launchd が config home の `groove.out` / `groove.err` に書く。plist は `Umask` に `0077` を指定するので、agent が作るもの (ログ、インデックス DB) はすべて自分のアカウントからしか読めない。
- **Windows**: Task Scheduler AT_LOGON (= admin 不要、`\groove-<name>` task)。

Installer は config home を `<dirs::config_dir()>/groove/<service-name>/` に作成し、`groove.toml` (`kb_path` / `bind` 含む) を配置。base directory は `GROOVE_CONFIG_HOME` env var で override 可能。登録される launch line はこのファイルを `--config` で名指しする (v0.20.0+) ので、daemon は working directory から探し当てたものではなく installer が書いた config を読む。詳細は [信頼する置き場所 / しない置き場所](configuration.ja.md#信頼する置き場所--しない置き場所) を参照。

非 loopback の bind (例: `0.0.0.0:3100`) は groove が認証機構を持たないため `--i-know` 明示が必要。

新規の install では、`--no-auto-start` はサービスを登録するが、その場でもログイン時にも起動しない: Linux では unit を書くが enable しない、macOS では plist の `RunAtLoad` と `KeepAlive` を false にして load しない、Windows では task のログオン trigger を無効のまま登録する。起動したい時は OS のサービス管理から手で起動する。既存の install に (`--force` で) 重ねた場合、Linux と macOS では既にある設定を外さない: Linux では unit を disable しないので、前に enable した unit はログイン時に起動し続け、動いている unit は新しい unit で再起動される。macOS では読み込み済みの agent には触れず、前の launch line のまま動き続け、変わるのはディスク上の plist だけ。Windows では新規の install と同じく、ログオン trigger を無効にした task に置き換える。

`service install` は、インストール済みの instance (config home に既にある `groove.toml`、または既にある unit / plist / task) を上書きせずに止まる。`--force` を付けると両方を上書きする。既存の `groove.toml` は置き換えではなく書き換えで、`kb_path` と `[transport.http].bind` だけを書き直し、他の設定とコメントは残す。このとき `--kb-path` を省けば、既にある `kb_path` をそのまま使う。その `groove.toml` が TOML として壊れている、または `transport` / `[transport.http]` が table でない場合、`--force` でも上書きしない: サービスを登録する前に止まり、ファイルを手で直すよう求める。アップグレード後に既存のサービスへ新しい launch line を拾わせるのも `service install --force` の打ち直しで行う。`--with-tray` と併せると、既存の tray の自動起動エントリの確認も飛ばす。

> **v0.7.x personal-http レシピからの移行**: `grooveseek/examples/deployments/personal-http/` のテンプレートは v0.8.0 で削除。手動 install 済の unit を `groove service install` 実行前に削除すること:
> - Linux: `systemctl --user disable groove.service && rm ~/.config/systemd/user/groove.service`
> - macOS: `launchctl bootout gui/<uid>/com.groove.groove && rm ~/Library/LaunchAgents/com.groove.groove.plist`
> - Windows: `schtasks /End /TN '\groove' ; schtasks /Delete /TN '\groove' /F` (= `\groove` は旧 task 名に置換)
>
> 旧 `groove.toml` の設定 (`model = "bge-m3"` / `exclude_dirs` / `best_practice` / `fastembed_cache_dir` 等) を持ち越したい場合は、install 後に **新 config** (`<dirs::config_dir()>/groove/<service-name>/groove.toml`) を編集。**`kb_path` は必ず絶対パスで記述すること** — 新 daemon の `WorkingDirectory` は `config_home` なので、相対パス `kb_path = "./knowledge-base"` は `<config_home>/knowledge-base` に解決され実 KB を見失う。Windows path の backslash escape を避けるには TOML literal 文字列 (single quote) が便利: `kb_path = 'C:\Users\you\your-kb'`。

## Tray monitor (Windows only、v0.9.0+)

`groove-tray.exe` は Windows system tray に常駐する daemon 監視 binary。v0.14.0 以降は専用 archive `groove-tray-x86_64-pc-windows-msvc.zip` として配布される (`groove` の archive の中ではない)。`groove.exe` と同じディレクトリに展開すること — `groove service install --with-tray` はそこを探す。(v0.14.0 より前のリリースには**そもそも含まれていなかった**: Windows 用の companion binary 2 本はビルドされていたが release に添付されていなかった。v0.14.0 以降を使うこと)

daemon と一緒に install:

```bash
groove service install --kb-path C:\path\to\kb --with-tray
```

次回 logon で tray icon が表示され、color dot で daemon 状態を示す:

- **緑** — daemon healthy (= 直近の `/api/admin/status` polling 成功)
- **黄** — daemon が indexing 中
- **赤** — daemon 1 分以上応答なし (= 5sec interval で 12 連続失敗)
- **灰** — 初回 polling 待ち (= 起動直後 5 秒)

right-click で 6 menu items: **Status** (read-only) / **Open Web UI** / **Start** / **Stop** / **Restart** / **Quit Tray**。**Start** は scheduled task を実行、**Stop** は `/api/admin/status` が報告する pid のプロセスを終了させ (v0.14.0+)、daemon の bind アドレスを bind できることで停止を確認する — `Stop-ScheduledTask` が止めていたのは即座に終了する launcher だけで、実質何もしていなかった。`groove-svc` がサーバの記録 (`serve-pid.json`、v1.24.0+) を残していれば、**Stop** はまずその記録のサーバを (image と作成時刻を確かめてから) 止める。startup の shortcut は tray に `--config-home <config home>` を渡すので (v1.24.0+)、`GROOVE_CONFIG_HOME` で install したサービスでも記録と `groove.toml` が見つかる (既存の shortcut は `tray-install --force` か `install --force --with-tray` を打ち直すまで既定の場所を見る。`--force` が無いと既存の shortcut は上書きされず拒まれる)。

Tray log は `%LOCALAPPDATA%\groove\logs\tray.YYYY-MM-DD` (= 日次 rotation)。verbose 出力には `GROOVE_TRAY_LOG=debug` を設定、`--debug` flag で console attach して stdout/stderr を直接見る。

daemon を uninstall すると tray shortcut も一緒に削除:

```bash
groove service uninstall --service-name groove
```

daemon と独立に tray shortcut だけ管理する subcommand:

```bash
groove service tray-install --service-name groove     # shortcut のみ追加
groove service tray-install --service-name groove --force   # 既存 shortcut を上書き
groove service tray-uninstall --service-name groove   # shortcut のみ削除
```

tray は `127.0.0.1:<port>/api/admin/status` を polling するので、daemon は loopback (`127.0.0.1`) または wildcard (`0.0.0.0`) で listen している必要あり。`192.168.1.5:3100` のような特定 NIC bind は loopback で listen しないため tray polling が fail (= 起動時に warning log)。

## インデックスの状態確認

```bash
groove status --kb-path /path/to/knowledge-base
```

既存 index の状態を **stdout に** 表示するので `groove status | …` が使える: document / chunk 数、`tags` frontmatter の parse に失敗した件数、index が構築された context mode (`static` / `off`)、そして index が記録している宣言 key の集合 (v1.11.0+) — `--field` で filter できる key と、`document_fields` が持つ値の行数。`pending` は「完走した `groove index` がまだ集合を記録していない」の意味で、いま `--field` 付きの検索を打つと拒否される ([docs/filters.ja.md](filters.ja.md))。品質フィルタを通過するチャンク数はもう 1 行で出るが、**実効閾値が 0 より大きいときだけ**なので、`[quality_filter] enabled = false` や `threshold = 0.0` では出力されない。

索引がまだ無い場合、"No index found" の案内は **stderr** に出て stdout は空のままになる — 答えられなかったので結果を出していない、ということ。上の各行の**文面は凍結していない** ([docs/stability.ja.md](stability.ja.md))。2 つの件数を機械可読に取りたい場合は `groove doctor --format json` を使う。

## コマンドラインからの一発検索

シェルスクリプトや skill bin が「KB をこの文字列で検索したい」だけの目的で使う用途 — MCP 接続を立ち上げずに:

```bash
groove search "RAG server comparison" --limit 3 --format text
groove search "E0382" --category deep-dive --format json | jq '.results[] | .path'
groove search "クエリ最適化" --reranker bge-v2-m3        # 呼び出し単位の再ランクも可
```

`--format` は `json` (既定、後述「検索フィルタと引用」の通り `{ results, low_confidence, filter_applied }` ラッパ) か `text` (`---` 区切りの LLM フレンドリなブロック)。他のフラグは `serve` と同じ: `--kb-path` / `--model` / `--reranker` / `--category` / `--topic` / `--limit`。品質フィルタは既定有効 — 単発クエリで フィルタ無効状態に戻すには `--include-low-quality` または `--min-quality 0` を渡す。`groove.toml` の既定値は `serve` / `index` と同じく適用される。

**クエリがどうマッチするか** (v0.16.0+): ハイブリッドの FTS 側はクエリを逐語で探すわけではない。クエリを Separator と文字種境界 (漢字 / ひらがな / カタカナ / それ以外の語構成文字) で割り、trigram 下限の 3 文字に満たない断片は隣接断片と連結し、そうしてできた phrase 群を `OR` で結んで検索する — つまり `再ランキングの評価について` は `再ランキング` / `ランキング` / `の評価` / `について` を探すので、自然文の質問がそのままの形で出現していなくてもマッチする。1 個の逐語 phrase として固めたい部分は `"..."` で囲む (`groove search '"Foundry Local" の設定'`)。クエリ全体を囲めば v0.16.0 以前の部分文字列検索がそのまま再現される。`search` MCP ツールも同じコードパスを通るので挙動は変わらない。この変更に再 index は不要。詳細は [docs/retrieval-pipeline.ja.md](retrieval-pipeline.ja.md) を参照。

**語を除外する** (v1.1.0+): whitespace 区切りの group の先頭に `-` を付けると、検索するのではなく両脚から除外する。例: `groove search 'rust -async'`。コマンドラインでは positive の語を先に置くこと — 先頭が `-` のクエリは引数パーサに flag と解釈される — 先頭の除外は `groove search -- '-async rust'` で escape する。先頭ハイフンを逐語検索したいなら quote する (`"-foo"`)。詳細: [ADR-0011](decisions/0011-exclude-a-term-from-both-halves-of-the-search.ja.md)。

典型的な skill-bin 用途: Claude Code の skill が `bin/` に `groove.exe` + `groove.toml` を同梱し、`groove search "<user_query>" --format text --limit 3` のようなコマンドで LLM が引用するための参照抜粋を返す。

## 検索フィルタと引用 (v0.3.0+)

v0.3.0 から `search` MCP ツールの戻り値が単なるヒット配列ではなくラッパオブジェクトになる。**これは破壊的変更**で、`Vec<SearchHit>` を直接 parse しているクライアントは更新が必要:

```jsonc
{
  "results":        [{ "score": 0.83, "path": "...", "match_spans": [...], "tags": [...], ... }],
  "low_confidence": false,
  "filter_applied": { /* echo 対象のフィルタのうち指定されたものだけ。1 つも無ければ `{}`。min_quality / include_low_quality は適用されるが echo されない */ }
}
```

`results[].match_spans` はクエリを分割した term がすべて ASCII の場合に `content` 内のバイトオフセットを返すため、MCP クライアント側で原文の正確な引用を作れる。span は昇順かつ**互いに重ならない**。100 span の予算は検索した term 間で分け合うので、ある term が数百回一致しても 1 回しか出ない term はハイライトされる。32 phrase 上限に当たらない限り、クエリの語順を入れ替えても同じ配列が返る (v0.18.0+、完全な契約とこの但し書きは [docs/citations.ja.md](citations.ja.md))。`low_confidence` は順位ベースの flag (`top1.score / mean(top-N.score) < min_confidence_ratio`) で、閾値の既定は `1.5`。`groove.toml` の `[search].min_confidence_ratio` で全体調整、`--min-confidence-ratio` で per-query 上書き可能。

入力境界 (防御的、v0.6.0+): `query` は 1 KiB 上限、超過時は `ErrorResponse` で reject。`match_spans` は 256 KiB 以下の chunk にのみ計算、上限 100 span/chunk。乱用防止が目的で正常用途には影響しない — 通常 chunk は十分上限以下。

v0.3.0 で `search` ツール / CLI に追加されたフィルタ:

```bash
groove search "tokio spawn" \
  --path-glob "docs/**" --path-glob "!docs/draft/**" \
  --tag-any rust,async \
  --field status=active --field-not environment=staging \
  --date-from 2026-01-01 \
  --min-confidence-ratio 1.5
```

- `--path-glob <PATTERN>` (繰り返し可) — パス glob によるフィルタ。`!` 始まりは exclude。**1 パターンにつき 1 回**渡す: glob の構文自体がカンマを使う (`docs/{a,b}/**` は 2 つではなく 1 つのパターン) ので、**カンマでは区切らない**。MCP param: `path_globs`
- `--tag-any <a,b,c>` — チャンクが**いずれか**のタグを持つときのみ通過。MCP param: `tags_any`
- `--tag-all <a,b,c>` — チャンクが**すべての**タグを持つときのみ通過。MCP param: `tags_all`
- `--date-from <YYYY-MM-DD>` / `--date-to <YYYY-MM-DD>` — 辞書順比較。どちらかが指定された場合、`date` 未設定のチャンクは厳密に除外される。MCP params: `date_from` / `date_to`
- `--field <KEY=VALUE>` (繰り返し可、v1.9.0+) — その key について frontmatter がその値を持つ文書だけ残す。key は index 構築時に `groove-schema.toml` が宣言していたものに限る。同じ key を 2 回指定すると OR、違う key は AND。最初の `=` で分けるので値に `=` やカンマを含められる。MCP param: `fields`
- `--field-not <KEY=VALUE>` (繰り返し可、v1.9.0+) — その値を持つ文書を除外する。key を持たない文書は残る。MCP param: `fields_not`
- `--min-confidence-ratio <N>` — `low_confidence` 閾値の per-query 上書き。**有限かつ `>= 0.0`** であること。判定を切るのは `0.0`。それ以外の値は CLI がモデル読み込みの前に弾く — 非有限値はどのスコアと比較しても false になり、**閾値をきつくしたつもりが判定そのものを黙って無効化する**ため。MCP の同名パラメータは会話の途中で値を拒めないので、**弾かずに置き換える**: 非有限値は warn してサーバ既定値に戻し、負値は `0.0` に clamp する (= 呼び出しを失敗させる代わりに判定を切る)

CLI `groove search --format json` のラッパ (`results` / `low_confidence` / `filter_applied`) は MCP と同じで、hit のフィールドも 1 点を除いて同じ: **MCP の hit はサーバが引き渡せる文書のとき `uri` を持つ**が、CLI の hit は持たない。`uri` が付く条件は [docs/mcp-tools.ja.md](mcp-tools.ja.md) 参照。`match_spans` / byte offset の詳細は [docs/citations.ja.md](citations.ja.md)、フィルタの完全リファレンスは [docs/filters.ja.md](filters.ja.md) 参照。

## 多様性 (MMR) と parent retriever (v0.7.0+)

retrieval 品質を上げるための任意の knob を 2 つ追加。両者は独立しており、片方だけ on / 両方 on / 両方 off いずれでも動く。**既定は両方 off** なので既存パイプラインの挙動は変わらない。

```bash
# MMR (多様性再ランク)
groove search "tokio runtime" --mmr true --mmr-lambda 0.7

# Parent retriever (短い chunk を隣接 sibling や全文に展開)
groove search "k=60 in RRF" --parent-retriever true

# 両方同時
groove search "context management" --mmr true --parent-retriever true
```

CLI フラグ (`groove eval` も同じものを受け付ける):

- `--mmr <bool>` — MMR 多様性再ランクを有効化。既定 `false`
- `--mmr-lambda <0..1>` — MMR の関連度と多様性のバランス。`1.0` で「多様性なし」(= MMR off と等価)、低くすると探索寄り (重複の少ない候補を優先)。既定 `0.7`
- `--mmr-same-doc-penalty <0..1>` — 既選択チャンクと同一 document に属する候補へ追加コストを乗せる係数。`0.0` で純 MMR、上げると同 doc chunk を積極的に除外。既定 `0.0`
- `--parent-retriever <bool>` — ヒットチャンクの token_count が `whole_doc_threshold_tokens` 未満のとき、`content` を隣接 sibling (前後) もしくはドキュメント全体 (極端に短いチャンクの fallback) に拡張する。score / rank / path / `match_spans` は変えず、`content` と新しい optional `expanded_from` のみ変化。既定 `false`

MCP `search` ツールも同名の per-call params (`mmr` / `mmr_lambda` / `mmr_same_doc_penalty` / `parent_retriever`) を受ける。toml 既定値は `[search.mmr]` / `[search.parent_retriever]` ([docs/configuration.ja.md](configuration.ja.md))。優先順位は per-call > toml > built-in defaults。

パイプライン順序は **`RRF → reranker → MMR → parent retriever → match_spans`**。MMR は reranker score を保ったまま並べ替え、parent retriever は最後に走るので展開 content が relevance signal を汚さない。完全な解説とチューニング指針は [docs/retrieval-pipeline.ja.md](retrieval-pipeline.ja.md) 参照。

## Contextual Retrieval (v0.12.0+、opt-in)

各チャンクの先頭に短い context breadcrumb ―― ドキュメントタイトルと見出しの祖先パンくず (`ドキュメントタイトル > セクション > サブセクション`、` > ` 区切り) ―― を**静的に**生成して付与し、それを embedding の入力、FTS5 index (専用の第 3 列、Contextual BM25 の重み付きでスコアリング)、reranker の入力に注入する機能。Anthropic 原典の Contextual Retrieval 手法と異なり、この context は index 時にドキュメント構造だけから決定論的に生成される ―― LLM 呼び出しも追加の実行時依存も無く、通常の再 index で対応できる範囲を超える staleness も生じない。

有効化するには:

```toml
[contextual]
enabled = true
```

**既定は off** で、これは慎重さのためではなく実測された悪化が根拠になっている: 574 doc の dogfood knowledge base (bge-m3 embedding) で A/B 評価したところ、groove の実際の default パイプライン (reranker なし) では static context 注入によって retrieval が**むしろ悪化**した ―― recall@5 は 0.707 から 0.627 に低下し (-0.080)、MRR も -0.041 悪化した。短いチャンク本文のベクトル信号が、前置された breadcrumb テキストによって希釈され、かつそれを補正する後段の再スコアリングが無いためと見られる。

**reranker を併用する場合** (`--reranker bge-v2-m3`) は様相が反転する: context 注入により recall@10 のわずかな低下を除く全指標が改善した ―― recall@5 は 0.760 から 0.807、MRR は 0.848 から 0.950、nDCG@10 は 0.814 から 0.858 へ向上。cross-encoder reranker は、生の embedding/BM25 段だけでは活かしきれない追加の構造的シグナルを利用できる。

**推奨**: reranker (`--reranker bge-v2-m3` 等 / `groove.toml` の `reranker = "bge-v2-m3"`) を併用する場合に限り `[contextual] enabled = true` を有効化すること。素の default パイプラインでは off のままにする。

補足:

- 返却される検索結果の schema は**不変**。context はランキング内部のシグナルに過ぎず、`search` / `get_document` の出力には一切現れない。
- **既存**の DB でこの機能を有効化するには `groove index --force` が必要 (embedding と FTS index を context 注入込みで再構築する)。`--force` なしで config と DB の mode が食い違うと stderr に警告が出るだけで DB は現在の mode を維持する (embedding 空間が意図せず混在した index を作らないための安全策)。
- `groove status` は DB の現在の mode を `Context mode: static` / `Context mode: off` として表示する。
- context breadcrumb の生成・格納の詳細は [docs/ARCHITECTURE.ja.md](ARCHITECTURE.ja.md) を参照。

## 起点ドキュメントからの Connection Graph

単一ドキュメントではなく「その近傍 (さらにその近傍)」を意味的に探索したいときは `graph` サブコマンド:

```bash
groove graph --start deep-dive/mcp/overview.md --depth 2 --fan-out 5
groove graph --start notes/rag.md --dedup-by-path --format text
groove graph --start a.md --exclude-paths junk1.md,junk2.md --min-similarity 0.5
```

フラグ:

- `--start PATH` — 必須、index 済みドキュメントの相対パス。MCP param: `start`
- `--depth` (既定 2、最大 3 にクランプ) — BFS のホップ数
- `--fan-out` (既定 5、最大 20 にクランプ) — ホップあたりのノード隣接数。`0` なら seed のみ返却
- `--min-similarity` (既定 0.3) — コサイン類似度カットオフ。`0.0..=1.0`
- `--seed-strategy` — `all-chunks` (既定) はシードになった各チャンクから展開、`centroid` は平均 (L2 再正規化) した 1 個の seed ノードにまとめ、`--max-nodes` のうちその 1 個を除く全部を connection に回す。**どちらも見えるのは `--max-seed-chunks` 個までの前半だけ** (MCP ツール側の綴りは `all_chunks`。**どちらの綴りも両側で通る** — [stability.ja.md](stability.ja.md#同じものを二つの面がどう名付けるか) 参照)
- `--max-nodes` (既定 100、最大 2000 にクランプ) — 総ノード数。KNN 実行回数もこれで縛られる
- `--max-seed-chunks` (既定 32、`1..=1000` にクランプ) — シードに使う起点文書のチャンク数
- `--exclude-paths` — 結果から除外するカンマ区切りパス。起点パス自身は常に除外される。MCP param: `exclude_paths`
- `--dedup-by-path` — 同一パスのヒットをまとめて各ドキュメント最大 1 回に
- `--category` / `--topic` — 各ホップにカテゴリ / トピックフィルタを適用
- `--format json|text|dot|svg` — `json` (既定) と `text` は機械 / 人間向けの一覧、`dot` と `svg` は探索を図にする (v0.25.0+、下記)

### 形を見る (`--format dot` / `--format svg`)

`json` も `text` も同じノードを並べるだけで、**どこで枝分かれしたか**を見せない。見る価値があるのはそこなので、図として出す形式を 2 つ用意した:

```bash
groove graph --start notes/rag.md --format dot > graph.dot   # dot -Tsvg graph.dot に渡す
groove graph --start notes/rag.md --format svg > graph.svg   # ブラウザでそのまま開ける
```

`dot` は [Graphviz](https://graphviz.org/) のプログラム。`dot -Tsvg` / `-Tpng` / `-Tpdf` に渡すも、DOT ビューアで開くも、web のビューアに貼るも自由。`svg` は**何も入れていない環境でそのまま開ける**完成品で、groove が自前でレイアウトしている — **描画用の依存を取っていない**のは、このグラフが木であり、木なら 1 パスで配置できるから。

どちらも BFS の深さで配色し、edge に類似度を書き、**上限で探索が打ち切られた場合はその旨を図に載せる** (図を全体像と誤解させないため)。横に広いグラフでは Graphviz 経由の方が紙面が締まる。組み込み SVG は葉 1 つにつき 1 行積むので、読める大きさに保つ調整は `--max-nodes` で行う。

出力は `parent_id` / `depth` / `score` 付きのノードのフラット配列で、消費側で木を再構築できる。典型ユース: 「この note の周りの関連コンテキストを 30 チャンク LLM に読ませたい」「この overview から 2 ホップ辿ってどのトピックに触れているか見たい」。

## TOML スキーマによる frontmatter 検証

ナレッジベースで frontmatter の規約を運用しているなら、`groove validate` がすべての `.md` を TOML スキーマに対して検証し違反を報告する。スキーマ書式は [Frontmatter スキーマ検証](clients.ja.md#frontmatter-スキーマ検証) 節参照。コマンド自体は:

```bash
groove validate --kb-path /path/to/knowledge-base
groove validate --kb-path ... --format json | jq '.files[]'
groove validate --kb-path ... --format github         # CI 用 ::error annotation
```

フラグ:

- `--schema <PATH>` — `<kb-path>/groove-schema.toml` 以外からスキーマを読む。
  **ナレッジベースの隣に置かないスキーマを使う唯一の手段** — 複数のベースで
  1 つのスキーマを共有する、CI 用に厳しめのものを別に置く、といった場合
- `--strict` (v1.9.0+) — スキーマが宣言していない frontmatter key を `undeclared_field`
  違反として key ごとに 1 件報告する。スキーマの `[options] allow_unknown_fields = false`
  と同じ効果で、flag は厳しくする方向にしか働かない。スキーマファイルが無ければ従来どおり exit 0
- `--fail-fast` — 最初の違反で exit 1 して残りを走査しない。
  「何が悪いか」ではなく「きれいかどうか」だけ知りたいときに使う
- `--no-color` — `--format text` の ANSI 色を落とす。stdout が TTY でなければ
  元から色は付かないので、TTY のときに落としたい場合のフラグ

終了コード: `0` (違反なし) / `1` (違反あり) / `2` (スキーマロードエラー)。frontmatter ブロックが YAML として不正なファイルは違反 1 件 (`frontmatter_unparsed`、v1.8.0+) として数えるので、他の違反と同じく exit 1 になる。`--kb-path` 直下に `groove-schema.toml` が無いときは短い "no schema found" メッセージと共に exit 0 となるため、既存ワークフローへの `groove validate` 追加は実際にスキーマを書くまで非破壊。

`groove index` も同じ `<kb-path>/groove-schema.toml` を読む (v1.9.0+): 宣言された key は文書ごとに保存され、`groove search --field` がそれを filter に使う。スキーマの読み込みに失敗すると `groove.toml` の読み込み失敗がバイナリを止めるのと同様に `groove index` が止まる。

スキーマファイルは `.grooveignore` と同じ検査を通して読む: hardlink・通常ファイルでないもの・1 MiB 超、そして Unix では symlink を拒否し、「存在しない」以外の理由で開けないファイルも拒否する。スキーマの場合、拒否は「スキーマ無し」ではなく**ロードエラー**になる — `validate` は exit `2`、`index`・`doctor`・MCP `rebuild_index` は止まる。スキーマは索引がどのフィールドを持つかを決めるため。`--schema` で渡したパスにも同じ検査がかかる。詳細は [補足 (挙動リファレンス)](behavior.ja.md)。

## 索引そのものを検査する (v0.23.0+)

`groove validate` が検査するのは**文書**。`groove doctor` が検査するのは**索引**:

```bash
groove doctor --kb-path /path/to/knowledge-base
groove doctor --kb-path ... --format json | jq '.findings[]'
```

検索は 1 つの chunk について 3 つのテーブルが一致していることを前提にしている — 本文・embedding・全文検索行。**ずれてもエラーにはならない**: embedding の無い chunk は単にベクトル検索に出ず、全文検索行の無い chunk はキーワード検索に出ないだけ。これまでは full index を回して修復されるのを見るまで気付けなかった。`doctor` は直接それを問う。あわせて、MCP の resource 面が**どの索引済み文書を提示していないか、なぜか**も報告する — 現在の `[parsers].enabled` に無い拡張子 / resource read が返せるサイズを超える文書 / `[index].max_decompressed_size` を組み込みの既定より上げている間のバイナリ文書 (`binary-uris-withheld`、warning。検索には残り、キーを既定に戻せば URI も戻る) / 以前のバージョンで索引されたため size が未記録の文書。

さらに、**定義単位ではなく行単位で chunk 化されたソースファイル**も名指しする — 定義が入れ子の上限より深かったか、ファイルが 1 ファイルあたりの chunk 数の上限を超える chunk を要求したか、のいずれか。これらのファイルは欠けなく索引されて検索にも出るが、chunk が定義の symbol kind / 見出し / スコープを持たないので、定義の形をしたクエリでは辿り着けない。直し方はコマンドではなく**ファイルの側**にある — index を回し直しても同じ上限に当たって同じ判断になる。

宣言 key の集合も見る (v1.11.0+): 索引に集合が記録されていない — 実行中の run がある / 中断された / 作成後または 1.8.0 からの更新後に `groove index` が一度も完走していない — 場合は `declared-fields-pending` として報告する。run が集合を記録するまで `--field` 付きの検索は拒否されるからで、`groove-schema.toml` の有無は問わず、document がまだ 1 つも無い索引でも同じ。記録済みの集合が schema の宣言と食い違っていれば `declared-fields-stale` — 次の run が行を書き直すまで `--field` は記録済みの集合で答える。どちらも warning で、`groove index` 1 回で (再 embedding なしに) 消える。読めない schema file は `groove index` / `groove validate` と同じ扱いで、DB を開く前にコマンドが止まる (終了コード `2`)。

Windows では、以前の版が「Windows が書いたとおりには開けない名前」— `CON.md` のような予約デバイス名、末尾がドットか空白の区間を含むパス、Windows が名前に使わせない文字を含むパス — で索引した文書も `name-not-spellable-on-windows` (warning) として名指しする。そういう名前は今は索引しないので、次の `groove index` で行が消える。残したいならファイル名を変える。[ADR-0023](decisions/0023-index-only-names-the-server-can-open.ja.md) を参照。

**v1.6.0 より前に作られた索引には、その前に別の答えが出る。** そのリリースまで、上限を超えたファイルは**切り捨てられて**いた。内容が変わらないファイルは再 chunk 化されないので、そういう索引は今も末尾の欠けたファイルを抱えている可能性があり、しかも**それを見つける手掛かりが document 側に無い**。`doctor` はそこで「異常なし」と答えるのではなく、**どの chunk 化ポリシーで作られた索引かが記録されているか**を見て、記録が無くソースファイルを含む索引については「まだ答えられない」と報告する。`groove index --force` で作り直せば消える。

v1.13.0 以前で作った索引には、**見える文字を 1 つも持たない chunk** を抱えたソースファイルが残っている可能性もある。行単位で chunk 化したファイルの末尾が空行だけの piece になることがあり、それが他の chunk と同じく embedding され索引されていた。内容が変わらないファイルは再 chunk 化されないという同じ理由で残り続けるので、`doctor` は保存済みの chunk を読んで、そういうファイルを `blank-code-chunks` (warning) として名指しする。`groove index --force` で作り直せば消える。

終了コード: `0` (報告なし) / `1` (検出あり) / `2` (実行できない — 大抵は索引が無いか、開けない。stderr の message が file と修復コマンドを示す)。**報告するだけで修復はしない**。各検出には直し方が併記される (構造的なものはすべて `groove index` か `groove index --force`、コマンドでは直せないものは文書そのものへの変更)。

> `search` / `eval` と同様、本コマンドは DB を開くので、**未適用の schema migration があれば走る**。検出結果については read-only だが、ファイルについてはそうではない。

## Golden query セットに対する retrieval 品質評価

**任意のパワーユーザ機能**。`groove eval` は「想定される正解がわかっている質問」の小さなファイルを、`search` ツールと同じハイブリッド検索にかけ、**recall@k / MRR / nDCG@k** + 前回実行との差分を出す。モデル比較や `[quality_filter]` / RRF パラメータのチューニング時に便利。

`groove index` + `groove serve` で普通に使う一般ユーザは触る必要なし — golden ファイルが無ければ `eval` は hint 付きエラーで終了するだけで他の挙動には影響しない。

```bash
# 1) Golden YAML を <kb_path>/.groove-eval.yml に配置
cat > knowledge-base/.groove-eval.yml <<'EOF'
queries:
  - query: "RRF の k パラメータの意味は？"
    expected:
      - { path: "docs/ARCHITECTURE.md", heading: "Data flow" }
      - { path: "src/db.rs" }   # heading 省略 = ファイル一致で正解
EOF

# 2) index 済み DB に対して実行
groove eval --kb-path knowledge-base

# 3) 設定やモデルを変えて再実行、diff で変化を見る
groove eval --kb-path knowledge-base --reranker bge-v2-m3
```

出力: 集計指標 + 劣化 / ミスのあるクエリ行のみ。`--format json` で全クエリの詳細を取得可能。履歴は `<kb_path>/.groove-eval-history.json` に保存され、直近 10 件を diff 表示用に保持する。

評価対象のナレッジベースの中に評価についてのノートを置いていると、そのノートが本来の正解と競合する。v0.24.0 からは各 run がコーパスを走査し、**2 件以上**の golden query を逐語で含む文書 (= golden セット *について* 書いたノートの形) を stderr に警告する (`--format json` では `findings`)。**報告のみで exit code は不変**。1 件では報告しない理由を含めた詳細は [docs/eval.ja.md](eval.ja.md)。

CI 用途には `--fail-on-regression` (v0.6.0+) を渡す。直前の **fingerprint-compatible** run から `recall@k` / `MRR` / `ndcg@k` のいずれかが `regression_threshold` (既定 0.05) を超えて退化していたら exit code 1 を返す。golden YAML を更新すると hash が変わるので次回 run は比較対象外 = false positive にならない。

Golden YAML のリファレンス、指標の詳細説明、diff 出力の読み方、トラブルシューティングは [docs/eval.ja.md](eval.ja.md) 参照。

## fusion パラメータを測る (`groove tune`、v0.13.0+)

`[search.fusion]` で RRF 定数と bm25 列重みを公開しているが、既定値は業界慣例値
であり、RRF は公式に「チューニング不要」とされている。自分の KB について当て推量
ではなく根拠が欲しい場合は:

```bash
groove tune --kb-path knowledge-base
```

golden query セットに対して固定グリッドを掃引し、leave-one-query-out 交差検証で
結果をガードした上で、貼り付け可能なスニペットか「既定値を維持すべき」という結論
を出力する。tune 自身は何も適用しない。なお、このパラメータが動かせるのは
**そもそも bm25 段に到達する** クエリだけなので、tune はまず pre-flight で実効 N
を報告し、0 なら exit 2 で終わる。詳細は [docs/eval.ja.md](eval.ja.md) を参照。

## ログを詳しく見る

詳細度を上げるフラグは無い。詳細度は環境変数 **`RUST_LOG`** で決まる。
全サブコマンドが読み、未設定なら `info` として振る舞う。

```bash
RUST_LOG=grooveseek=debug groove serve --kb-path ./knowledge-base
RUST_LOG=grooveseek=debug groove search "query" --kb-path ./knowledge-base
RUST_LOG=debug groove index --kb-path ./knowledge-base   # 依存クレートも含む。かなり煩い
```

実用上の設定は `grooveseek=debug`。本プロジェクト自身の target だけを上げ、
HTTP スタックと ONNX runtime は `info` のまま残す。これで増えるもの:

- **`get_best_practice` が "not found" を返したとき**、実際に探索したパスが出る。
  レスポンス側が「テンプレートを何本試したか」しか報告しないのは意図的で、
  パスは `[best_practice].path_templates` 由来 = **未認証の呼び出し元にサーバの
  ディレクトリ構成を渡すことになる**ため。operator はここで見るしかない。
- **検索が想定より当たらないとき**、全文検索側でクエリがどう組み立てられたかが
  出る。trigram の下限を割って捨てられた断片、破棄された引用句など。詳細は
  [docs/retrieval-pipeline.ja.md](retrieval-pipeline.ja.md)。

**`RUST_LOG` の管轄外**のものが 2 つある。**どの `groove.toml` が勝ったか**は
`info` で出るので、そもそも上げる必要がない (`loaded config source=… path=…
trust=…`。[docs/configuration.ja.md](configuration.ja.md) 参照)。`index` の進捗
(`Indexing …` / `  indexed: …` / `Done in …`) と各ファイルの `warning:` 行は logger を
通さず直接書いているので、**どのレベルでも出る** — 進捗を制御するのは `--quiet` /
`--progress` の方で、warning を止めるものは無い。

ログは全サブコマンドで stderr に出るので、レベルを上げても stdout から取っている
出力を乱さない。とくに `serve` で効く — 既定の stdio transport では stdout が
**MCP プロトコルそのもの**なので、ログの行き先は stderr しかない。なお**ログの
文面は安定面ではない** ([docs/stability.ja.md](stability.ja.md))。読むためのもので
あって parse するものではない。

`groove service install` で登録した daemon の場合、レベルはシェルではなく
**サービス定義側**で決まる。systemd unit は `Environment=RUST_LOG=info` を、
launchd plist は同等のエントリを持つので、編集して再起動する。**Windows の
スケジュールタスクは `RUST_LOG` を一切設定しない**ので同じ既定 `info` に落ちる。
上げたい場合はタスクが動く環境側に変数を設定する。

## Related

- `docs/configuration.ja.md` — 同じフラグに `groove.toml` で既定値を与える
- `docs/clients.ja.md` — 起動したサーバに MCP クライアントを繋ぐ
- `README.ja.md` — インストールとクイックスタート

# 34. 断られた embedding の request は半分に切って送り直し、通った大きさを覚えておく

- Status: accepted
- Date: 2026-12-30
- Deciders: プロジェクトオーナー
- Applies to: v1.25.0。`provider = "openai-compatible"` のとき

## 背景と課題

`provider = "openai-compatible"` ([ADR-0022](0022-embedding-provider-boundary.ja.md)) では、
groove はファイルの chunk を、1 つの request に 64 入力までまとめて送る。サーバは 1 つの request で
受ける入力の数に上限を持ち、それが 64 より小さいものがある。Hugging Face の Text Embeddings
Inference は、
[指定しなければ 32](https://github.com/huggingface/text-embeddings-inference/blob/main/router/src/main.rs#L81)
である。それより長いリストには、v1.8.3 までは HTTP 413、v1.9.0 からは 422 で答える
([PR 818](https://github.com/huggingface/text-embeddings-inference/pull/818))。

[ADR-0025](0025-skip-rejected-inputs-and-retry-transient-embedding-failures.ja.md) は 400・413・422 に
1 つの意味を与えた: endpoint はこのファイルのテキストを受け付けないので、ファイルを skip する。
そのため、サーバが一度に受ける数より chunk の多いファイルは、chunk を 1 つずつなら受けてもらえるのに、
毎回の run で丸ごと skip されていた。

v1.24.4 でこれが起きたのは、上限より節の多い Markdown だった。
[ADR-0033](0033-split-long-text-at-paragraphs.ja.md) で、これはずっと起きやすくなる: 長い `.txt` は
入力 1 つだったが、片ごとに 1 つの入力になる。32 入力まで受け、それより長いリストには 422 で答える
mock の endpoint を使い、v1.24.4 と v1.25.0 の開発中の版 (commit `aa4e4c9`) を 2026-12-30 に比べて
再現した:

| ファイル | v1.24.4 | `aa4e4c9` |
|---|---|---|
| 25,640 字の `.txt` | 索引された、1 入力 | 索引された、32 入力 |
| 26,465 字の `.txt` | 索引された、1 入力 | skip、33 入力を断られた |
| 41 chunk の Markdown | skip、41 入力を断られた | skip、41 入力を断られた |

`groove.toml` の設定では直らなかった。`max_input_chars` が変えるのは 1 入力の長さで、入力の数ではない。

問い: 断りの status が、テキスト 1 つを断る時と同じなら、groove は endpoint が受ける入力の数を
どうやって知るのか。

## 判断の軸

- もっと小さい request なら受けてもらえるファイルは索引する。運用者が何かを設定しなくてよい。
- endpoint がそのテキスト自体を断った時は、今までどおりそのファイルだけを skip する (ADR-0025)。
- 設定の誤り (model alias の誤りなど) では今までどおり run が失敗し、ファイルごとに多くの request を
  使わない。
- サーバの答えの文言に頼らない。
- 1.x が凍結する設定面を小さく保ち、index identity を動かさない。

## 検討した選択肢

1. **断られた request を半分に切って、半分ずつ送る。** 採用。設定が要らず、上限がいくつでも働く。
   上限が入力の数ではなく長さの合計にかかっている時も働く。代償は、先に断られる request が出ること。

2. **1 つの request に入れる入力の数の上限を、新しいキーにする。** 今は採らない。役に立つのは、
   運用者が拒否に当たってサーバの上限を調べた後なので、新しいサーバへの最初の run では今までどおり
   ファイルが skip される。1.x が凍結するキーも 1 つ増える。いつ考え直すかは「結果と代償」に書く。

3. **64 をやめて 32 に固定する。** 退けた。Text Embeddings Inference の既定には足りるが、
   10・20・25 までしか受けないサービス
   ([Alibaba Cloud Model Studio](https://help.aliyun.com/en/model-studio/embedding-interfaces-compatible-with-openai)、
   モデルによる) には足りない。64 を受けるサーバには、長いファイルで 2 倍の request を送ることになる。

4. **サーバに聞く。** Text Embeddings Inference は `GET /info` の答えに上限を載せている
   ([`max_client_batch_size`](https://github.com/huggingface/text-embeddings-inference/blob/main/router/src/lib.rs#L577))。
   退けた。この記録のために docs かソースを読んだ他のサーバに、そう聞けるものは見つからなかった。
   path は設定された `endpoint` ではないので groove が導くことになり、サーバの前の proxy が通すとも
   限らない。

5. **キーと半分に切る方法の両方。** 今は採らない。半分に切る方法があれば、キーで減るのは process の
   始めに断られる request だけになる。

## 決定

**入力が 2 つ以上の request を endpoint が断ったら、半分に切って分けて送り直し、通った大きさを process が
終わるまで守る。ファイルを skip するのは、1 つだけで送った入力が断られた時に限る。**

これで置き換わるのは、ADR-0025 の規則のうち「400・413・422 なら、request が何を運んでいてもファイルを
skip する」の 1 つである。ADR-0025 の残りはそのまま: 他の失敗の扱い、再試行とその待ち、
`max_input_chars`、skip が出す行と残すもの、run を失敗にする 2 つの規則。

- **切り方** (`grooveseek/src/embedder.rs` の `OpenAiCompatibleProvider::embed_or_split`)。400・413・422
  の後は、左の半分、右の半分の順に送り、断られた半分はさらに切る。入力はファイルの順に送り、ベクトルも
  その順のままになる。答えの文は見ない。理由を書かない答えがあるからである: 2,049 入力に対する OpenAI の
  答えは、
  [`'$.input' is invalid`](https://community.openai.com/t/embeddings-api-max-batch-size/655329)
  だけで数には触れていなかったと報告されている。query も同じ道を通る。これは golden の query を 1 回の
  呼び出しで全部 embedding する `groove tune` に効く。
- **1 つだけで送った入力が断られたら**、そのテキスト自体が断られている。ADR-0025 のとおり、その場で
  ファイルを skip する: そのファイルについては何も書かず、受け取り済みのベクトルは捨てる。
- **通った大きさを覚える。** 断られた request のすべての部分が受け付けられたら、その後の request は、
  受け付けられた部分のうち最大のものと同じ数までしか入力を持たない。同じファイルの残りにも、後の
  ファイルにも効く。始まりの値も上限も 64 (`OPENAI_COMPATIBLE_BATCH_SIZE`)。中の 1 入力のせいで
  失敗した request では、大きさは変わらない。大きさはメモリの中だけにあり、process が生きている間に
  上がることはない。
- **process の開始から endpoint がまだ何も受け付けていない間は**、断られた request の次に、その先頭の
  入力を 1 つだけで送る。それも断られたら、ファイルを諦める。model alias の誤りはこの形になり、
  ファイルごとの request は 2 つで済む。64 を 1 まで半分にしていくと 7 つになる。先頭の入力が
  受け付けられたら、そのベクトルを使い、左の半分の残りと右の半分を続けて送る。先頭の入力は左の半分から
  抜き、右の半分は変えないので、64 入力の request なら、覚える大きさはこの手順が無い時と同じになる。
  ほかの数では小さくも大きくもなり得るが、通った大きさであることは変わらない。

  | サーバが受ける数 | 100 入力を送る request (`x` = 断られた) | 覚える大きさ |
  |---|---|---|
  | 32 | `x64 1 31 32 32 4` | 32 |
  | 25 | `x64 1 x31 15 16 16 16 16 16 4` | 16 |
  | 1 | `x64 1 x31 x15 x7 x3 1 x2` の後、1 入力のものが 98 | 1 |

  <!-- via: the unit test openai_compatible_sends_the_rest_of_the_call_at_the_learnt_size in grooveseek/src/embedder.rs -->

- **分けた部分は、それぞれが 1 つの request になる。** 再試行も、待ちも、timeout も別々に持つ。timeout・
  429・5xx は request の中身を断る答えではないので、そういう request は切らない。ADR-0025 のとおり
  再試行し、だめなら失敗にする。
- **timeout のエラーは、上げる設定を名指しする。** 入力が 2 つ以上の request の最後の試行が timeout だった時は、
  エラーに
  `a request of <n> inputs timed out; if the endpoint is slow, raise [embedding] timeout_seconds (now <time>)`
  も入る。コマンドラインにも MCP の応答にも出る。OS が接続の確立を諦めた時は、この timeout に
  数えない: request は送られておらず、時間を延ばしても直らない。
- **大きさが下がった時は、stderr に 1 行出す。** 例:
  `The embedding endpoint refused a request of 64 inputs and accepted 32; sending at most 32 per request from now on`。
  載せるのは数だけで、endpoint の答えは載せない。provider のモデルを名指しする行と同じく、`--quiet` でも
  出る。
- **変わらないもの**: 新しいキーは無く、index identity は動かず、FastEmbed には関係しない。

## 結果と代償

- **exit 1 だった incremental の run が、exit 0 になることがある。** ADR-0025 は、endpoint がファイルを断り、
  何も受け付けなかった run を失敗にする。変わったファイルが 1 本だけで、その中の 1 chunk を endpoint が
  断る時、その前の chunk は受け付けられるようになったので、run は exit 0 で終わり、ファイルは warning で
  名指しされる。断られた chunk が最初に送ったものなら、今までどおり exit 1。変更したファイルが 1 本だけの
  run についての ADR-0025 の項は、この場合にだけ当てはまる。断られたファイルのある強制再構築は、
  今までどおり失敗する。
- **拒否には、余分な request とバイトがかかる。** 断られた request の入力は送り直しになる。上の表では、
  100 入力のために 164・195・222 入力を送る。64 入力の request 1 つなら、サーバが 32 まで受ける時に
  128 入力、1 つずつしか受けない時に 186 入力 (どれも規則から数えた値で、実測ではない)。request の頻度に上限の
  あるサーバでは、断られた request も数に入り得る。
  <!-- via: sums of the request sequences in the unit tests openai_compatible_sends_the_rest_of_the_call_at_the_learnt_size and openai_compatible_cuts_a_refused_request_and_keeps_the_size_that_worked -->
- **断られ続けるファイルは、今までどおり毎回の run で送り直され、費用は request 1 つより増える。**
  断られた chunk より前の部分は受け付けられ、課金のあるサービスなら課金され、捨てられる。64 chunk の
  最後の 1 つが断られるファイルでは、run ごとの request は、サーバが 1 つの request で 32 入力以上を
  受けるなら 14、10 までなら 18、1 つずつしか受けないなら 70 になる (規則から数えた値)。
- **覚える大きさは通った大きさで、サーバの上限ではない。** 上限が 25 なら 16 になる。最初に断られた
  request にもよる: 上限が 32 でも、最初のファイルが 40 chunk なら 20 になる。上限が長さの合計に
  かかっている時は、長い chunk で決まった大きさを短い chunk にも使う。endpoint が関係の無い理由で
  1 度だけ断り、その半分を受け付けた時も、下がった大きさのままになる。
- **大きさは下がるだけで、終了すると忘れる。** サーバの上限を上げた後、動いている `groove serve` に
  それを使わせるには再起動が要る。`groove index` は run のたびに大きさを見つけ直すので、サーバが受ける数を
  超えるファイルのある run では、少なくとも 1 つの request が断られる。
- **動いているサーバでは、`document_model` の誤りがファイルごとに最大 7 つの request になることがある。**
  受け付けられた query も「受け付けた」に数えるので、1 度検索した後は、先頭の入力を 1 つだけで試さない。
- **1 文書が embedder を握る時間は延び得る。** ADR-0025 が書いた最悪の時間は request 1 つのもの。request を
  切られた文書はもっと多くの request を要する。ただし、chunk の数の 2 倍には届かない。
- **遅いサーバは助からない。** 64 入力の request が時間切れになると、同じものを再試行し、それでも
  だめなら run が止まる。直し方は `[embedding] timeout_seconds` を上げることで、エラーがそれを名指しする
  ようになった。
- **上限を別の status で知らせるサーバも助からない。** 429 と 5xx は同じものを再試行し、その他の 4xx は
  その場で run を止める。サーバの側で上限を上げる必要がある。
- **選択肢 2 のキーを考え直す時**: 断られる request そのもの (課金や頻度の上限) に困る運用者が出た時、使われて
  いるサーバが上限を別の status で知らせる時、遅いサーバに時間ではなく小さい request が要る時、または
  下がり過ぎた大きさを再起動せずに直す必要が出た時。
- **本物の embedding サーバでは試していない。** test が使うのは、入力の数か、印を付けた 1 入力で断る mock の
  endpoint である。`grooveseek/src/embedder.rs` の unit test (request の並び、覚える大きさ、ファイルごとに
  2 つの request、timeout の文) と `grooveseek/tests/openai_compatible_request_split.rs` (`groove index` が
  ファイルを丸ごと索引すること、exit code、`--quiet`、`--force`、半分だけの再試行)。

## 参考

- [ADR-0025](0025-skip-rejected-inputs-and-retry-transient-embedding-failures.ja.md)。この記録はその
  400・413・422 の規則を狭める。その status に記した。
- provider と 64 入力までの request は [ADR-0022](0022-embedding-provider-boundary.ja.md)、1 ファイルの
  chunk が前より増えた理由は [ADR-0033](0033-split-long-text-at-paragraphs.ja.md)。
- 運用者に何が見えるかは [usage.ja.md](../usage.ja.md#外部の-openai-互換-embedding)。
- `grooveseek/src/embedder.rs` (`OpenAiCompatibleProvider`、`EmbedInputRejected`)、
  `grooveseek/src/indexer.rs` (`IndexResult::fails_all_inputs_rejected`、
  `IndexResult::fails_forced_rebuild_rejections`)。
- English version:
  [0034-split-refused-embedding-requests.md](0034-split-refused-embedding-requests.md)

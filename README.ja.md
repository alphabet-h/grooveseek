<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://github.com/alphabet-h/grooveseek/raw/main/assets/grooveseek-readme-hero-dark-v2.webp">
  <img src="https://github.com/alphabet-h/grooveseek/raw/main/assets/grooveseek-readme-hero-light-v2.webp" alt="Markdown ファイルがチャンク化を経て、意味の経路と字句の経路が 1 点に集まり、順位付けされた結果が MCP クライアントへ抜けていく図。" width="100%">
</picture>

# GrooveSeek

Markdown のナレッジベース — opt-in でプレーンテキスト / PDF / Office 文書 / ソースコードも — に対するハイブリッド (セマンティック + 全文) 検索を提供する MCP サーバ。コマンド名は `groove`。

置くだけで動くのは、設定ファイル無し・既定モデルで、YAML frontmatter 付きの英語 Markdown を索引する構成。日本語やその他の多言語の内容には `--model bge-m3` が要り、それ以外のファイル形式はすべて `groove.toml` での opt-in になる。

[![CI](https://img.shields.io/github/actions/workflow/status/alphabet-h/grooveseek/ci.yml?branch=main&label=CI)](https://github.com/alphabet-h/grooveseek/actions/workflows/ci.yml)
[![release](https://img.shields.io/github/v/release/alphabet-h/grooveseek?label=release)](https://github.com/alphabet-h/grooveseek/releases/latest)
[![docs](https://img.shields.io/static/v1?label=docs&message=alphabet-h.github.io%2Fgrooveseek&color=blue)](https://alphabet-h.github.io/grooveseek/)
[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#ライセンス)

YAML frontmatter 付きの Markdown (および任意で `.txt` / `.pdf` / `.docx` / `.xlsx` / `.pptx`、v1.2.0 以降は Rust のソース、grammar を自分で置けば v1.3.0 以降は Python、v1.5.0 以降は PHP も) をパースし、見出し単位で (v1.25.0 以降は、プレーンテキスト、`##` / `###` の無い Markdown、16,384 字を超える Markdown の節を段落で分ける) — ソースコードなら定義 1 つを 1 chunk として — チャンク化、既定では FastEmbed (BGE-small-en-v1.5、多言語 / 日本語向けには BGE-M3) でベクトルを生成して、sqlite-vec 搭載の SQLite に格納する。信頼された設定を書けば、代わりに [OpenAI 互換 embedding endpoint](docs/usage.ja.md#外部の-openai-互換-embedding) を opt-in できる。stdio (既定、1 クライアント) または Streamable HTTP (複数クライアント) トランスポート経由で Claude Code / Cursor など MCP 互換クライアントに接続する。

ライブ同期ファイルウォッチャにより、手動編集・`git pull`・外部スクリプトによる変更でもインデックスが最新に保たれる。`groove validate` で任意の TOML スキーマに基づく frontmatter 検証も可能。v1.9.0 以降はスキーマが宣言した追加の key (`title` / `date` / `topic` / `depth` / `tags` 以外) を `groove index` が保存し、`groove search --field` で絞り込める。

57 文書の合成 corpus で QMD と比較した第三者の benchmark — 同条件の数値、GrooveSeek が
負けたか同点だった class、決め手 — を帰属を明記して
[docs/eval.ja.md](./docs/eval.ja.md#第三者による計測) に転載している。

> **English version**: [README.md](./README.md)

**バージョニング**: 1.0.0 より前のリリースは beta であり、互換性の保証は無い。
1.0.0 以降、本プロジェクトが壊さないと約束するもの — および web 画面と Rust API を
含む、**意図的に約束しないもの** — は [docs/stability.ja.md](./docs/stability.ja.md)
に書き下してある。

## インストール

### ビルド済みバイナリ (非 Rust ユーザ向け推奨)

[最新リリース](https://github.com/alphabet-h/grooveseek/releases/latest) から自分の OS / アーキテクチャ用のアーカイブを DL → 展開 → `groove` (Windows では `groove.exe`) を `PATH` の通った場所に配置するだけ。対応ターゲット:

| プラットフォーム | アーカイブ |
| --- | --- |
| Linux x86_64 (glibc 2.38+ / Ubuntu 24.04+ / Debian 13+ / RHEL 9.5+) | `grooveseek-x86_64-unknown-linux-gnu.tar.xz` |
| Linux aarch64 (glibc 2.38+) | `grooveseek-aarch64-unknown-linux-gnu.tar.xz` |
| macOS Apple Silicon | `grooveseek-aarch64-apple-darwin.tar.xz` |
| Windows x86_64 (Windows 10+) | `grooveseek-x86_64-pc-windows-msvc.zip` |

> **Intel Mac (`x86_64-apple-darwin`)** はビルド済バイナリを配布していない: 上流 ONNX Runtime crate (`ort-sys`) がこのターゲット用 prebuilt を提供しないため。下記「ソースからビルド」を参照。

> **Windows で service として動かすなら、archive がもう 2 つ要る。** どちらも別ダウンロード (v0.14.0 以降) で、`groove.exe` と**同じディレクトリ**に展開する:
>
> | Archive | 理由 |
> | --- | --- |
> | `groove-svc-x86_64-pc-windows-msvc.zip` | `groove service install` は `groove-svc.exe` が `groove.exe` の隣にあればそれを logon task の起動対象にし、**無ければ console 可視の launcher に fallback する** — 毎回のログオンでコンソール窓が一瞬出る。fallback したことは warning で報告されるが、`service install` の**前に**展開しておけば入れ直さずに済む。 |
> | `groove-tray-x86_64-pc-windows-msvc.zip` | 任意。system tray 監視 binary で、`service install --with-tray` を使う場合のみ必要。 |

> **grammar が焼き込まれていない言語は archive がもう 1 つ要る。** Rust は `groove` 本体に入っているが、それ以外の言語はそれぞれ別ダウンロード — `groove-grammar-<言語>-<target>.tar.xz` (Windows は `.zip`) が上の表と同じターゲットぶんある。現在公開しているのは `groove-grammar-python` (v1.3.0 以降、`[parsers].enabled` には `"py"`) と `groove-grammar-php` (v1.5.0 以降、同じく `"php"`)。展開したライブラリを `grammar_dir` が指すディレクトリに置き、その id を `[parsers].enabled` に足す。自動 DL は一切行われず、そのキーが言語を名指さない限りライブラリは開かれない — [grammar plugin の置き方](docs/clients.ja.md#grammar-plugin-の置き方-v130) を参照。

各アーカイブにはバイナリの他に `CHANGELOG.md` / `LICENSE-MIT` / `LICENSE-APACHE` / `THIRD-PARTY-LICENSES.md` (リンクされている全 crate の notice) / `README.md` が同梱される。実行前にリリースに添付された `sha256.sum` または各アーカイブ用 `*.sha256` で SHA-256 チェックサムを照合すること。アーカイブには GitHub の artifact attestation も付いており、`gh attestation verify <archive> --repo alphabet-h/grooveseek` で「この repo の GitHub Actions が build した物か」を検証できる。

ONNX runtime と SQLite はバイナリに静的リンクされているので、追加 DLL は不要。既定の FastEmbed provider では、Embedding モデル (ONNX) は初回実行時に HuggingFace から DL される — ネットワークがそれをブロックする場合は [HuggingFace の TLS 失敗への対処](docs/clients.ja.md#huggingface-の-tls-失敗への対処-初回-dl-時) を参照。

### ソースからビルド

```bash
cargo build --release
```

ビルドには Rust 1.89 以上が要る (v1.22.0+。index の writer lock が Rust 1.89 で安定した `std::fs::File::try_lock` を使うため)。

バイナリは `target/release/groove` (Windows では `groove.exe`) に生成される。

## クイックスタート

ナレッジベースを索引し、MCP クライアントを向ける:

```bash
groove index --kb-path /path/to/knowledge-base
```

<!-- groove-pin: mcp-stdio-snippet -->
```json
{
  "mcpServers": {
    "ai-knowledge": {
      "command": "/path/to/groove",
      "args": ["serve", "--kb-path", "/path/to/knowledge-base"],
      "type": "stdio"
    }
  }
}
```

置き場所はプロジェクトルートの `.mcp.json` (またはクライアント対応の MCP 設定場所)。
クライアントを立てずに直接引くこともできる:

```bash
groove search "semantic chunking" --kb-path /path/to/knowledge-base --limit 3
```

日本語を含む多言語のナレッジベースなら `index` と `serve` の両方に `--model bge-m3`
を渡す。DL 量も索引も変わるので、索引を作る前に決めておく価値がある — トレードオフは
[docs/usage.ja.md](docs/usage.ja.md) にある。

`--transport http` を指定すると `/ui` も応答する。サーバが動いているマシンの
運用者向け画面で、検索は MCP クライアントと同じ `/mcp` を通す。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://github.com/alphabet-h/grooveseek/raw/main/assets/screenshot-dark.png">
  <img src="https://github.com/alphabet-h/grooveseek/raw/main/assets/screenshot-light.png" width="880" alt="運用者向け画面: バージョン / 文書数 / チャンク数 / 埋め込みモデル / watcher の状態 / 稼働時間 / pid を並べた状態帯の下に検索ボックスがあり、各結果には関連度スコア・ファイルパス・見出し・タグが付いている。">
</picture>

## ドキュメント

| ページ | 内容 |
| --- | --- |
| [docs/usage.ja.md](docs/usage.ja.md) | 全コマンド: `index` / `status` / `serve` / `search` / `graph` / `validate` / `doctor` / `eval` / `tune` / `service` |
| [docs/configuration.ja.md](docs/configuration.ja.md) | `groove.toml` の全キー、探索順、どの置き場所を信頼するか |
| [docs/clients.ja.md](docs/clients.ja.md) | `.mcp.json` のレシピ、HTTP トランスポート、PostToolUse hook、file watcher |
| [docs/mcp-tools.ja.md](docs/mcp-tools.ja.md) | MCP の面 — ツール / プロンプト / `kb://` リソース |
| [docs/behavior.ja.md](docs/behavior.ja.md) | 何が索引され、どこに保存され、どのファイルが拒否されるか |
| [docs/deployment-topologies.ja.md](docs/deployment-topologies.ja.md) | どのプロセスの形で配置するか、常駐が何を買うか、同一ホスト制約がどこから来るか |
| [docs/retrieval-pipeline.ja.md](docs/retrieval-pipeline.ja.md) | RRF / reranker / MMR / parent retriever を実行順に |
| [docs/filters.ja.md](docs/filters.ja.md) | 検索結果の絞り込み |
| [docs/citations.ja.md](docs/citations.ja.md) | `match_spans` とバイトオフセット (出典を正確に引用するため) |
| [docs/eval.ja.md](docs/eval.ja.md) | Golden query セットに対する retrieval 品質の測定 |
| [docs/ARCHITECTURE.ja.md](docs/ARCHITECTURE.ja.md) | ソース構成と、クエリがそこをどう流れるか |
| [docs/stability.ja.md](docs/stability.ja.md) | 1.0.0 が凍らせるもの、意図的に凍らせないもの |

上記すべてに英語版が同じディレクトリに並んでいる (`.ja` を外した名前)。
デプロイの完全なレシピ (個人 stdio / NAS 共有 / 社内 HTTP) は
[`grooveseek/examples/deployments/`](./grooveseek/examples/deployments/)。

これらはリポジトリ上のパス。**同じ内容をサイトとして
<https://alphabet-h.github.io/grooveseek/> に公開している**ので、リリース
アーカイブから読んでいる場合はこちらを見る (アーカイブにはこの README は入るが
`docs/` は入らない)。サイトは `main` を追うので、インストールした版を読みたい場合は
<https://github.com/alphabet-h/grooveseek/tree/main/docs> の `main` を
リリースの tag に差し替える。

## MCP の面

6 つのツール (`search` / `get_document` / `list_topics` / `get_connection_graph` /
`get_best_practice` / `rebuild_index`)、4 つのプロンプト、そしてナレッジベース自体を
`kb://` リソースとして公開する。パラメータと戻り値の形は
[docs/mcp-tools.ja.md](docs/mcp-tools.ja.md)。

## 設計判断の記録

アーキテクチャを形づくった決定 — 何を選び、どの選択肢を却下し、その代償は何だったか — は [Architecture Decision Record](docs/decisions/) として `docs/decisions/` に残している。まず [ADR-0000](docs/decisions/0000-record-decisions-as-adrs.ja.md) を読むと、何を ADR に書き、何は CHANGELOG で足りるのかが分かる。日本語版は同じディレクトリに `*.ja.md` で並べてある。

## セキュリティ

脆弱性は public な issue ではなく GitHub の非公開報告で — 手順、返信の目安、対象範囲は
[SECURITY.md](./SECURITY.md) (英語) にある。

## ライセンス

[MIT](./LICENSE-MIT) と [Apache-2.0](./LICENSE-APACHE) のデュアルライセンス。
どちらを選んでもよい。バイナリにリンクされている crate のライセンスは
[THIRD-PARTY-LICENSES.md](./THIRD-PARTY-LICENSES.md) にまとめてある。

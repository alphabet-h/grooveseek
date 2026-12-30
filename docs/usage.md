# Usage

Reference for the `groove` command line: `index`, `status`, `serve`, `search`,
`graph`, `validate`, `doctor`, `eval`, `tune`, and `service`.

> **日本語版**: [usage.ja.md](./usage.ja.md)

## Build / rebuild the search index

```bash
groove index --kb-path /path/to/knowledge-base
groove index --kb-path /path/to/knowledge-base --force   # full re-index
groove index --kb-path /path/to/knowledge-base --model bge-m3 --force  # switch to BGE-M3 (1024 dim, multilingual)
groove index --kb-path /path/to/knowledge-base --wait 30   # wait up to 30 s for another writer (v1.22.0+)
```

Scans source files under the given directory, skipping the default `exclude_dirs` set (`.obsidian`, `.git`, `node_modules`, `target`, `.vscode`, `.idea` — see "Directory exclusion" in [docs/behavior.md](behavior.md)). By default only `.md` is picked up. Add `[parsers].enabled = ["md", "txt"]` to `groove.toml` to also index `.txt` files. Their title is derived from the filename (`deep-dive-2026.txt` → `"deep dive 2026"`). Put `[parsers].enabled` in a `groove.toml` groove trusts — one named with `--config`, one beside the binary, or one `groove service install` placed; a config merely discovered next to a knowledge base has `[parsers]` reset to the default ([Trusted and untrusted config locations](configuration.md#trusted-and-untrusted-config-locations)). Files whose content hash has not changed since the last run are skipped unless `--force` is passed.

A `.txt` body of up to 1,500 characters is one chunk. A longer one is split into chunks of about 1,500 characters or less: at blank lines first, then between lines, then at a fixed width (v1.25.0+). A file gets at most 512 chunks, so one over about 380,000 characters gets longer ones. A search by meaning may cover only the start of a chunk; what that depends on is under **How text is split** in [docs/behavior.md](behavior.md).

`[parsers].enabled = ["md", "rs"]` (v1.2.0+) additionally indexes Rust source, one chunk per definition rather than per heading — see the source code indexing note in [docs/behavior.md](behavior.md). Every other language arrives as a plugin you place yourself: `"py"` (v1.3.0+) needs `groove-grammar-python`, `"php"` (v1.5.0+) needs `groove-grammar-php`, in the grammar directory first, described in [Placing a grammar plugin](clients.md#placing-a-grammar-plugin-v130). Changing `[parsers.code].max_chunk_chars` changes how existing files would be split, and `index` cannot tell that from an unchanged file — it warns and names `--force`, which is what re-chunks them.

`--model` accepts:
- `bge-small-en-v1.5` (default) — 384 dim, English-focused, ~130 MB first download.
- `bge-m3` — 1024 dim, multilingual (100+ languages incl. Japanese), ~2.3 GB first download. Recommended for Japanese-heavy knowledge bases.

Switching models on an existing index requires `--force` (the DB records the model/dim in `index_meta` and rejects mismatched runtimes).

One `groove index` at a time writes an index (v1.22.0+): it holds an operating-system lock on `.groove.db.writer-lock` beside the database. If another groove process holds it, `groove index` exits with code 3 without touching the database or the embedding model, and prints on stderr who holds it (the pid comes from `.groove.db.writer.json` and can be stale) and what to do next. `--wait <SECONDS>` waits for the holder instead. The writing `groove serve` (watcher on, started while no other process held the lock) holds the same lock while its watcher runs, so call its `rebuild_index` instead, or stop it before a `groove index`; a `--no-watch` server holds it only during an MCP `rebuild_index`, and a server that started as a reader holds none and refuses `rebuild_index`. See [behavior.md](behavior.md) for the reader and the stopped-watcher cases. Exit codes: `0` success, `1` failure, `2` usage error (from the argument parser), `3` another groove process holds the lock, or `--wait` ran out. The lock holds only for a database on a local disk: on a network file system, whether the operating-system lock works depends on the file system. See [ADR-0031](decisions/0031-one-writer-per-index-by-an-os-lock.md).

When the knowledge base is a directory inside a git repository, the database and the files beside it land in that repository, since they sit in the parent directory of `kb_path`. Besides `.groove.db` and its `-wal` / `-shm`, these are the writer lock `.groove.db.writer-lock`, which is never deleted, and the holder files `.groove.db.writer.json` / `.groove.db.writer.json.tmp-<pid>`. None of them is anything to commit. One line in the repository's `.gitignore` covers them all:

```gitignore
.groove.db*
```

A pattern written for SQLite alone, such as `.groove.db-*`, misses the lock and holder files: their names go on with `.`, not `-`.

### External OpenAI-compatible embeddings

FastEmbed remains the default and keeps embedding inference in-process. To use
an HTTP embedding service instead, put an `[embedding]` section in a
`groove.toml` that groove trusts and name it with `--config` when the file is
project-local:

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

The endpoint receives document chunks during indexing and search text during
queries. A config that groove merely discovers under the current directory or
a Git ancestor has this section ignored, restoring FastEmbed; see
[Trusted and untrusted config locations](configuration.md#trusted-and-untrusted-config-locations).

Each request uses the OpenAI-compatible `POST /v1/embeddings` JSON shape with
`model` and `input`. Set `request_dimensions = true` only for an endpoint that
supports the optional `dimensions` field. Every role needs a model alias:
`query_model` and `document_model` each override the shared `model` for their
role, and the shared `model` fills whichever role is left unset — so one
`model` alone, both role aliases as above, or `model` plus one role alias all
work. `dimension` is mandatory:
groove uses it to open or validate the vector index before constructing the
HTTP provider, then rejects any response whose vectors have a different size.
One request carries at most 64 inputs, or fewer if the endpoint does not take
that many (v1.25.0+, see **When the endpoint refuses or fails** below). Groove
does not probe the endpoint to open, validate or serve an index; the reasoning is in
[ADR-0022](decisions/0022-embedding-provider-boundary.md). The one exception
is a forced rebuild: `groove index --force` and the MCP tool `rebuild_index`
with `force: true` first embed one fixed text, `GrooveSeek endpoint probe`
(nothing from the knowledge base), under `document_model`, and if the endpoint
refuses it or answers with the wrong dimension they stop with an error saying
nothing was removed from the index
([ADR-0024](decisions/0024-probe-the-endpoint-before-a-forced-rebuild.md)).
Without `--force` nothing is probed. An optional
`api_key` is sent as a bearer token; `GROOVE_EMBEDDING_API_KEY` takes
precedence and avoids storing the token in the file.

Changing provider, either model alias, or dimension makes the runtime
incompatible with the existing index and requires `groove index --force`.
Changing `endpoint`, `api_key`, `request_dimensions`, `timeout_seconds`,
`max_input_chars` or `max_retries` does not, because they are not part of the recorded identity, so groove cannot tell
when the model behind an alias changes. If the endpoint starts serving a
different model under the same alias, run `groove index --force` yourself;
otherwise old document vectors and new query vectors are searched together
without an error.
`--model` keeps its historical meaning and selects FastEmbed for that one
invocation, overriding `[embedding]`. The top-level `model` key belongs to
FastEmbed alone: groove refuses a config that sets it together with
`provider = "openai-compatible"`, so remove it when switching providers. With
FastEmbed (the default provider) it and `[embedding].model` name the same
thing, so a config that sets both is refused as well: keep one.

**When the endpoint refuses or fails.** HTTP 400, 413 and 422 mean that the
endpoint refuses what a request holds. If that was two or more inputs, groove
cuts the request in half, sends the halves, and cuts again what is refused
again (v1.25.0+). So a server that takes fewer than 64 inputs per request needs
no setting; Hugging Face Text Embeddings Inference takes 32 by default. When
all parts of the request have been accepted, groove prints one line to stderr
(under `--quiet` too), for example
`The embedding endpoint refused a request of 64 inputs and accepted 32; sending at most 32 per request from now on`,
and keeps to that size until the process ends. The size never goes back up:
restart `groove serve` after you have raised the server's limit. While the
endpoint has accepted nothing at all, a refused request is followed by its first
input alone, and if that is refused too, groove gives up on the file. The
reasons are in [ADR-0034](decisions/0034-split-refused-embedding-requests.md).

A file is skipped when the endpoint refuses one of its inputs sent alone
(before v1.25.0: when it refused any request of the file). `groove index` prints
`warning: <file>: embedding endpoint rejected the input (HTTP <status>); skipped, the index keeps what it had for this file`,
counts it under `skipped`, keeps the row it already had, and goes on. A file
with no row yet is named with `skipped, this file is not in the index`
instead. **Under `--force`** (and MCP `rebuild_index {force: true}`) every
file is in that position, because the rebuild empties the index first: one
refused file makes the run exit non-zero (MCP: an `error` beside the counts)
after every other file was indexed and the run finished.

If the endpoint refused a file and accepted no input of any file in the run, the
run still finishes (deletions included) and then exits non-zero: that pattern
points at `model` / `document_model` or `endpoint`, not at the files. MCP
`rebuild_index` answers the same run with an `error`. Inputs are sent in order,
so a run whose only changed file has one refused input exits 0 with the warning
if other inputs of the file were sent before it, and non-zero if it was the
first one (v1.25.0+; before, it exited non-zero if the refused input was among
the first 64 sent).

HTTP 429 and 5xx are retried (`max_retries`); 401, 403 and other 4xx stop the
run at once. A server that answers a request of too many inputs with one of
these is not sent smaller requests; raise its limit. Before a status line
arrives, a timeout or a failed connection is retried and any other transport
error stops the run; once a status line has arrived it decides, and a body that
stalls or breaks off never changes that (a 2xx whose body times out is retried).
A request that times out is not cut either. If the last attempt at a request of
two or more inputs times out, the error says how many it held and names
`[embedding] timeout_seconds` (v1.25.0+): raise it if the server is slow. While
a daemon retries it holds the embedder, so searches wait with it; set
`max_retries = 0` where that matters.

Inputs are cut to `max_input_chars` characters first. Japanese text can take
more than one token per character, so a server with an 8192-token limit may
still refuse 8000 characters; lower `max_input_chars` if the warnings name many
files. A refused file is sent again on every run. The inputs before the refused
one are accepted again each time, and a paid endpoint charges for them. A refused
Markdown file also counts as not read when the keys `groove-schema.toml`
declares have changed, so while the endpoint keeps refusing it the new
declared-field set is not recorded, and search refuses `fields` / `fields_not`
filters until the file is fixed, `max_input_chars` is lowered, or
`groove index --force` is run. The details are in
[ADR-0025](decisions/0025-skip-rejected-inputs-and-retry-transient-embedding-failures.md).

`--force` is also the repair for a `.groove.db` that cannot be opened as a database — a truncated write or a process killed mid-migration is enough. Any command that opens the file then fails with a message naming the file (it lives in the **parent** of `--kb-path`) and the two ways out: delete it and run `groove index`, or run `groove index --force`, which replaces the file and its `-wal` / `-shm` sidecars and rebuilds from scratch. The index is entirely derived from the corpus, so nothing is lost. Without `--force` the file is never touched.

### Progress reporting flags (v0.7.8+)

Two flags control how `groove index` reports progress; they are mutually exclusive and default-off (the existing per-file `  indexed: foo.md (N chunks)` output is unchanged when neither flag is given).

- `--quiet`: suppress per-file output; only print start / `Found N source files` / `Done in ...` summary lines. Useful when running from harnesses (e.g. Claude Code Bash tool) that buffer streaming output until exit, so you can recognise "silence = still working" instead of confusing it with a hang. Warnings are not progress and are never suppressed: `warning: <path>: failed to parse YAML frontmatter: ...` prints under `--quiet` too, and so do the two `note:` lines (v1.22.0+) a run prints when it overlapped a writer that does not take the lock: `note: kept <N> row(s) another writer changed during this run; ...` and `note: skipped <N> rename(s) another writer changed during this run; ...`.
- `--progress`: show progress UI. Auto-detects via `IsTerminal` on stderr — TTY gets an `indicatif` bar with elapsed / position / percent / ETA, non-TTY gets periodic `Progress: N/M (P%)` lines (~20 emits per run plus a 100 % anchor) so `tail -f indexing.log` works.

```bash
groove index --kb-path ./big-kb --quiet         # silent except for start / done
groove index --kb-path ./big-kb --progress      # bar in TTY, periodic lines in pipe
```

The `Done in` line counts what the run did: `updated` (files whose content changed and were rewritten), `renamed`, `deleted`, `skipped` (present on disk but not indexed — unreadable, over the size cap, empty, a hard link, or a name the index cannot hold), and `frontmatter unparsed` (v1.7.0+). That last one counts Markdown files whose YAML frontmatter did not parse this run: each is named in a `warning:` line above, indexed with empty `title` / `date` / `topic`, and tagged `frontmatter:unparsed` so `--tag-any frontmatter:unparsed` lists them. A frontmatter-only stub is skipped for having no content and still counted, since it was still named. A file that has not changed since it was last indexed is not re-parsed and so is not re-counted; `--force` re-parses everything. The exception is the first run of v1.7.0 or later over an index written by a version before v1.7.0: it re-reads the frontmatter of every unchanged Markdown file once, tags and counts what it finds without re-embedding anything, and says so (`Tagged N unchanged Markdown document(s) ...`); later runs take the fast path again. The one-time Markdown re-read of v1.25.0 ([below](#updating-an-existing-index-to-paragraph-splitting-v1250)) parses unchanged files too. On an index whose frontmatter was already checked, it names a broken one in a `warning:` line again, but counts it only if the chunks of the file change or the file is skipped. With `[index].fail_on_frontmatter_error = true` in `groove.toml` the run finishes, prints the summary, and then exits 1 when that count is non-zero. Hard links and names the index cannot hold are counted under `skipped` from v1.24.0; when the line ends with `, M not indexed (a name get_document cannot take, ...)`, that M is part of the `skipped` count, not added to it as before (the wording of the line did not change). A directory left out for its name counts as one, whether or not it held a file the index would have read. A library caller gets each skipped file with its reason in `IndexResult::skipped_files` ([ADR-0032](decisions/0032-report-why-each-file-was-not-indexed.md)). When a run embeds or reuses any chunk, the line ends its chunk count with `(this run: N embedded, M reused)` (v1.21.0+). The leading count is the whole index; the parenthesis is this run: the chunks sent to the embedding model, and the ones whose embedding input (the chunk text, with its breadcrumb under `[contextual]`) was the same as before and kept their stored vector instead. `--force` recomputes every vector. A run in which the endpoint refused the first input it was sent of a file, while every other changed document was served from stored vectors, embedded nothing, so it exits non-zero like a run whose every input was refused.

The first `groove index` or `rebuild_index` of a version that changes how `.docx` files are split (reading headings from `word/styles.xml`, folding a heading with no body text into the next section, or writing each table row as one line) re-reads every unchanged `.docx` once. A version that changes how `.pptx` slides are read (v1.19.0: each table row as one line, line breaks kept) re-reads every unchanged `.pptx` once the same way, with a notice of its own (`Re-reading N unchanged .pptx document(s) once: table rows are now one line each, cells separated by tabs, and line breaks are kept; ...`), printed after the `.docx` one when both run; each format's re-read reads only its own files. The `.docx` notice reads `table rows are now one line each, cells separated by tabs` when the table change is the only one it catches up with, and `headings now come from word/styles.xml` otherwise. v1.20.0 also records where each table row sits in a `.docx` and `.pptx` chunk: when that record is the only thing a format catches up with, its notice reads `table rows are now marked in each chunk` instead (`Re-reading N unchanged .docx document(s) once: table rows are now marked in each chunk; ...`, and the same for `.pptx`), and the run re-reads every unchanged `.docx` and `.pptx` once and writes only that record, re-embedding nothing and counting nothing as `updated`. A document whose sections change is re-embedded and counted under `updated`; one that splits as before is left as it is; one the new reading leaves with nothing to index (for example a `.docx` or Markdown file, when `exclude_headings` now covers every section) is removed from the index and counted under `skipped`, the way an empty file is. `groove index` says so before the documents are processed (`Re-reading N unchanged .docx document(s) once: ...`) unless `--quiet` is given; MCP `rebuild_index` runs quietly, so there the re-split documents show only in `updated`. A `.docx`, `.pptx`, or (v1.25.0+) `.txt` or Markdown file that such a run cannot read, over a size cap or failing to parse, is tried again on every later run until it can be, the way a changed file that fails to parse already is, so its `Skipping ...` line repeats; later runs otherwise take the fast path again. A re-split document of any of these formats that the embedding endpoint refuses is retried the same way on later runs, and a run in which the endpoint accepts no input then exits non-zero, as it already does for a changed file (see [External OpenAI-compatible embeddings](#external-openai-compatible-embeddings)). **If you run `groove serve`, stop it, run `groove index` once with the new version and let it finish, then start `groove serve` on the new version and call its `rebuild_index` once** (the [steps below](#updating-an-existing-index-to-paragraph-splitting-v1250) are the same for every format): the file watcher re-reads only files that change, so until that run unchanged `.docx` and `.pptx` files keep the chunks the previous version cut, and a daemon still on the previous version would write edited `.docx` and `.pptx` files the old way after the re-read, which only `--force` undoes. A daemon still on v1.19.0 or earlier writes edited `.docx` and `.pptx` files without their table rows after the v1.20.0 re-read, and they stay without them until the next edit or `--force`.

### Updating an existing index to paragraph splitting (v1.25.0+)

v1.25.0 splits long text at paragraphs (**How text is split** in [behavior.md](behavior.md)). So the first `groove index` over an index an older version wrote reads every unchanged `.txt` and `.md` file once more. It embeds again only the chunks that change: all the pieces of a `.txt` over 1,500 characters, the pieces of a Markdown file over 1,500 characters without `##` / `###` headings, and the pieces of a Markdown section over 16,384 characters. A knowledge base of ordinary Markdown with `##` headings has little or nothing to embed again; long `.txt` files are what takes time.

Everything else keeps its stored vectors, unless its chunks differ from what this version makes for another reason: an `exclude_headings` changed without `--force`, for example, takes effect in this run too. A Markdown file left with no chunk is then removed from the index and counted under `skipped`.

Until that run, search keeps working on the chunks the index has: a server on the new version splits only the files that change, and does not say that the re-read is still due. If the index holds only ordinary Markdown with `##` headings, you can restart every server on the new version and call MCP `rebuild_index` once instead of the steps below; searches wait while it runs. If the new `groove` is not at the path of the old one, make the changes that step 3 names before you restart: a server that no longer finds its `groove.toml` runs on the built-in defaults, and `rebuild_index` can then remove documents from the index. With several stdio servers, call it in the session whose server started first: [the others refuse it](clients.md#several-sessions-on-one-knowledge-base).

**Steps.** Clients cannot search from step 1 to step 3. For a service that `groove service install` set up, the table below the steps has the commands.

1. Stop every `groove serve` that uses this index: the service or daemon, and also any stdio server an MCP client started (close that client's session). Pause whatever runs `groove index` by itself, such as an edit hook or a scheduled job: otherwise its next run starts this long one. Do not open an MCP client session that starts a stdio server until step 3: a server started while step 2 runs is read-only, and stays so until it is restarted.
2. Run `groove index` with the new version from the command line, **with the same `groove.toml` as your server**, and wait until it finishes: `groove --config /path/to/groove.toml index`. A service set up by `groove service install` has such a file even if you never typed `--config`, and `groove index` does not find it by itself. Add `--kb-path` and `--model` if your server is given them, and set the environment variables it is given (the `env` of an MCP client's config: `FASTEMBED_CACHE_DIR`, `GROOVE_EMBEDDING_API_KEY`, `GROOVE_GRAMMAR_DIR` and so on). If your server's arguments have no `--config` (a service that `groove service install` set up has it, v0.20.0+), first read **If your server finds its `groove.toml` by itself** below.
3. Start `groove serve` on the new version, and turn on again what you paused. If the new `groove` is not at the path of the old one, the service would start the old one: use the new `groove` to run your `groove service install` command again, with `--force` added, instead. Also change the path in the `command` of an MCP client's config, and in a hook or a scheduled job that names `groove` by its path. If your server's `groove.toml` lies only beside the old `groove` (not in the server's working directory or a `.git` ancestor, where the new one finds it as before), the new one does not look for it there: before you start them, add `--config` with the path of that file to the server's arguments, and to the hook or job. Otherwise the server runs on the built-in defaults, and step 4 can remove documents from the index: every one that is not `.md`, and the `.md` files in directories that only the built-in `exclude_dirs` list names.
4. Once the server runs, call MCP `rebuild_index` once. It is short now. It picks up the files that were added, edited or deleted while step 2 ran: the server does not look for such changes when it starts.

| OS | Stop the service (step 1) | Its `groove.toml` (step 2) | Start it again (step 3) |
|---|---|---|---|
| Linux | `systemctl --user stop groove-<name>` | `~/.config/groove/<name>/groove.toml` | `systemctl --user start groove-<name>` |
| macOS | `launchctl bootout gui/<uid>/com.groove.<name>` | `~/Library/Application Support/groove/<name>/groove.toml` | `launchctl bootstrap gui/<uid> ~/Library/LaunchAgents/com.groove.<name>.plist` |
| Windows | **Stop** in the [tray](#tray-monitor-windows-only-v090) menu, or `taskkill /F /PID <pid>` | `%APPDATA%\groove\<name>\groove.toml` | **Start** in the tray menu, or `schtasks /Run /TN groove-<name>` |

- `<name>` is the `--service-name` of the install. If you gave none it is `groove`, so the Linux unit is `groove-groove`.
- `<uid>` is what `id -u` prints.
- `<pid>` is that of the `groove.exe` that runs `serve`; Task Manager shows it. Ending the scheduled task does not stop the server, unless it was installed without `groove-svc.exe` beside `groove.exe`; in that case end the task.
- Put the path of the `groove.toml` in double quotes when you pass it to `--config` (the macOS one has a space). In PowerShell write `$env:APPDATA` for `%APPDATA%`. The file is in another place if `GROOVE_CONFIG_HOME` (or `XDG_CONFIG_HOME` on Linux) was set at the install (see [the config home](#registering-groove-as-an-os-service-v080)).

**If your server finds its `groove.toml` by itself** (no `--config` in its arguments, and the file is in its working directory or in a `.git` ancestor, not in the config home of `groove service install`), it ignores `[parsers]`, `[embedding]` and some other keys of that file ([which](configuration.md#trusted-and-untrusted-config-locations)). Step 2 with `--config` does not ignore them, so the two would not agree.

- If the index is to hold more than `.md`, add the same `--config` to the server's arguments before step 3. Otherwise step 4 removes every document that is not `.md` from the index.
- If it holds only Markdown, run step 2 from the server's working directory without `--config` instead: the run then reads the file the way the server does.

**If step 2 runs without your server's `groove.toml`**, it can fall back to the built-in defaults.

- If the index was built with another model than the default `bge-small-en-v1.5` and this run was not told that model (by `--model`, or by a `groove.toml` it found), the run stops with `embedding model mismatch` and changes no document. Do not run the `--force` command that message suggests: it rebuilds the whole index with the default model and the default settings. Run step 2 again with the right file. Adding only `--model` is not enough: the run then goes on, as below.
- Otherwise the run goes on, and these things go wrong:
  - Every document that is not `.md` is removed from the index. A run with the right file brings them back, embedded anew.
  - Markdown is split without your `exclude_headings`. A run with the right file does not repair that; `groove index --force` with that file does.
  - The built-in `exclude_dirs` list is used instead of yours: `.md` files in directories only your list names are indexed, and those in directories only the built-in list names are removed. A run with the right file undoes both.

**Do not count on `groove index` to notice a server you missed.** It stops with exit code 3 only while another process holds the writer lock (v1.22.0+). A `--no-watch` server and a server that started as a reader do not hold it. A server of a version before v1.22.0 takes no lock at all, and would go on splitting edited files the old way.

If the run is interrupted, run it again: documents it had finished are not embedded again, and it goes on with the rest.

MCP `rebuild_index` does the same re-read, but it prints no notice and searches wait until it is done, so use the command line for step 2.

**Time.** Embedding English text, on the machine this was measured on (2026-12-29, Windows, CPU only):

| | BGE-small (the default model) | BGE-M3 |
|---|---|---|
| one piece of up to 1,500 characters | about 0.07 s | about 0.95 s |
| 1,000 `.txt` files of 20,000 characters each (extrapolated) | about 19 minutes | about 4.4 hours |
| one `.txt` of 50 MiB | about 35 s | about 4 and a half minutes |

The time per piece varies by an order of magnitude with the model, the machine and the endpoint. It also depends on the language: with BGE-small a Japanese piece took almost three times as long as an English one, because it has more tokens. Reading and parsing every unchanged `.txt` and `.md` file comes on top (for `.md`, at most about 15 s for 10,000 files on that machine, extrapolated), and so do chunks that change for another reason.

**What the run prints.** Before it processes the documents, `groove index` prints one line for each format it re-reads: `Re-reading N unchanged .txt document(s) once: ... (at least about P pieces in M document(s))`, and one of the same form for `.md`. Take the number of pieces as a rough guide in spite of the words `at least`. It is worked out from the stored lengths: a text whose paragraphs are a little over half a piece long (about 750 characters) can make about twice as many pieces, and a file just over 1,500 characters may be counted one piece too high. Once the first few batches are embedded, one more line gives a time, for example `Re-embedding about 1440 pieces: estimated 22 min at the current rate`. It covers the whole re-read, the pieces already done included; it is not the time left. In the runs behind the table above it was about 0.8 to 0.9 times the real time. For text with paragraphs of about 750 characters it is too short, because the number of pieces it goes by is too low: about 0.7 times the real time with BGE-small, and about 0.4 to 0.6 times with BGE-M3. A run with few pieces ends without this line. Under `--quiet`, in MCP `rebuild_index`, and for a library caller with a progress callback, none of these lines appear.

**Cost with an OpenAI-compatible endpoint.** Every piece is sent to the endpoint. A `.txt` file over 1,500 characters used to be one input, cut to `max_input_chars`; now it is one input per piece. The run therefore sends more requests, and a paid endpoint charges for more tokens. One request carries up to 64 pieces of a file.

- **Before the run, check how long your server needs for 64 pieces.** If that can be more than `timeout_seconds` (60 by default), raise `timeout_seconds`. Otherwise, after the retries, the run stops at that file, and stops there again next time.
- **A server that takes fewer than 64 inputs in one request needs no setting.** groove sends smaller requests once the server has refused one ([how](#external-openai-compatible-embeddings)). Hugging Face Text Embeddings Inference takes 32 by default; starting it with `--max-client-batch-size 64` saves the request that is refused first in each run.
- **A file with a piece the server refuses on its own**, for example because the piece is over the server's token limit, keeps the chunk it had in the index. Do not rename or move the file until the server accepts it: groove would take it for a deleted file and a new one, and the old chunk would go.

**If you go back to an earlier version** and it writes to the index, run `groove index --force` once when you return to v1.25.0 or later. The earlier version splits files the old way, and it does not clear the record that the re-read is done, not even with its own `--force`.

Why the re-read happens once per format is in [ADR-0029](decisions/0029-reread-unchanged-documents-once-per-format.md), and why text is split this way in [ADR-0033](decisions/0033-split-long-text-at-paragraphs.md).

### Model selection trade-offs

| Aspect | BGE-small-en-v1.5 | BGE-M3 |
|---|---|---|
| First-time download | ~130 MB | ~2.3 GB |
| Embedding dim | 384 | 1024 (index file ~2.6× larger) |
| RAM when loaded | ~500 MB | ~2 GB |
| Index build time | baseline | ~3–10× slower (CPU inference) |
| Japanese precision | poor (English-centric vocab) | strong (multilingual tokenizer + training) |
| English precision | strong | comparable |

Switching cost (existing index → new model):

1. `groove index --kb-path ... --model <new> --force` runs a full re-embedding (no incremental update possible; `DELETE FROM documents/chunks/vec_chunks` and start over).
2. Every `serve` / `index` call afterwards must pass the same `--model` (or have it set in `groove.toml`). A mismatch is rejected at startup by the `index_meta` check.

Practical recommendation: pick the model that matches your knowledge base's **primary language** up front. Don't oscillate between models unless you have a concrete precision problem — the full re-embedding is the expensive step.

## Start the MCP server

```bash
groove serve --kb-path /path/to/knowledge-base
groove serve --kb-path /path/to/knowledge-base --model bge-m3   # must match the indexed model
groove serve --kb-path ... --model bge-m3 --reranker bge-v2-m3  # + cross-encoder reranking
groove serve --kb-path ... --transport http --port 3100         # HTTP, multi-client
groove serve --kb-path ... --no-watch                           # disable live-sync
groove serve --kb-path ... --debounce-ms 2000                   # watcher debounce (default 500 ms)
```

Starts the MCP server on stdio transport by default (one client at a time). Pass `--transport http --port <PORT>` (or `--bind <SOCKETADDR>`) to serve multiple clients simultaneously via Streamable HTTP — details in the [HTTP transport](clients.md#http-transport-for-multiple-simultaneous-clients) section. A `--bind` outside loopback additionally requires `--i-know`, because groove ships no authentication. On Linux, where a service manager passes `LISTEN_FDS` — systemd, or anything else speaking the same protocol — `--systemd-socket` takes the listening socket it already bound instead of binding one; it cannot be combined with `--bind` or `--port`, and `serve` refuses to start rather than falling back to TCP when no socket was passed. An abstract socket — a `ListenStream=` whose name starts with `@` — is refused as well, because it has no file for `SocketMode=` to apply to. A build for any other operating system refuses the flag outright. The same applies to `[transport.http].systemd_socket` in a trusted config: if the transport resolves to stdio, which accepts no socket, `serve` refuses to start instead of ignoring the key — unless you asked for stdio yourself with `--transport stdio`, which still runs that config on stdio for the one session.

The server exposes 6 tools (see [docs/mcp-tools.md](mcp-tools.md)) and keeps the index in-process for low-latency queries. `--model` must match the model that built the current index, otherwise the server refuses to start with an actionable error message. A file watcher (enabled by default) re-indexes affected files when the contents under `--kb-path` change — see [Live-sync via file watcher](clients.md#live-sync-via-file-watcher).

`--reranker` (optional, default `none`) enables a cross-encoder re-ranking pass over the top candidates of the hybrid search:

- `none` — disabled (default).
- `bge-v2-m3` — BAAI/bge-reranker-v2-m3 (multilingual 100+, ~2.3 GB first download). Recommended for Japanese knowledge bases.
- `jina-v2-ml` — jinaai/jina-reranker-v2-base-multilingual (multilingual, ~1.2 GB). Lighter alternative. **Licensed CC-BY-NC-4.0 by Jina AI: research and evaluation only, no commercial use** — commercial use goes through Jina's API or marketplace offerings. Prefer `bge-v2-m3` (Apache-2.0) for anything commercial.
- `bge-base` — BAAI/bge-reranker-base (English/Chinese only, ~280 MB). Not recommended for Japanese.

Rerank is expensive on CPU, and what costs is the cross-encoder pass rather than the model load. Measured against v1.0.0 on one Windows machine (CPU only, `bge-m3` embedder, `bge-v2-m3` reranker, a 141-document / 1,855-chunk knowledge base, `limit = 5` so the candidate pool is 50 pairs): one query took **74–87 s** through `groove search` and **74–79 s** through a resident daemon over `/mcp`, against **3.1–3.6 s** and **~0.1 s** for the same query with rerank off. Residency does not rescue it: `run_server` builds the reranker at startup, so a daemon's second and later reranked queries have no model left to load, and they still take 74–79 s. What costs is the cross-encoder pass over the candidate pool. Time it on your own hardware before turning it on: repeat `groove search "<query>" --reranker bge-v2-m3` against the same command with `--reranker none`, timing each process from outside it. `--rerank-by-default <BOOL>` (on by default when `--reranker` is set) controls whether every `search` call uses rerank. It takes a value rather than being a bare flag, so turning it off is `--rerank-by-default=false`; the MCP tool takes `rerank: Option<bool>` to override per query. Switching the reranker does **not** require re-indexing (it is index-independent).

As of v0.27.0 the `rerank_by_default` key is read by `groove search` as well, so one `groove.toml` no longer means rerank here and no rerank there. On the command line the per-query override is `--reranker` itself: naming a model opts that query in even when the file says `false`, and `--reranker none` opts it out. (`groove eval` deliberately ignores the key — it measures whatever `--reranker` selects, and its run fingerprint records that model, so a run must not silently measure something else.)

### When to enable reranking

Rerank trades latency for precision. The right choice depends on usage pattern:

| Scenario | Recommendation |
|---|---|
| Interactive agent flows (the LLM calls `search` 2–5 times per turn) | **Leave off.** At a minute or more per reranked call this is not a latency tax, it is a different interaction; retrieval quality from BGE-M3 + heading-weighted bm25 is usually sufficient. |
| One-shot, precision-critical queries (research, definitive answers) | **Enable only if a minute per query is acceptable.** It is paid once per turn and the cross-encoder meaningfully promotes semantically relevant candidates — but on CPU that minute *is* the answer time, so prefer a per-query opt-in (`rerank: true`) over a standing default. |
| Mixed usage | Start with `rerank_by_default = false` and let the caller opt in per query — `rerank: true` on the MCP tool, or `--reranker <model>` on the command line. |

Symptoms that suggest you should turn rerank on:

- Top-5 results often miss the obviously right chunk even after query rewording.
- Queries that use synonyms / paraphrases of the indexed wording are failing (e.g. Japanese 「バグ」 vs English "error").
- The agent re-queries multiple times per turn, wasting context by reading wrong hits.

Because rerank is index-independent, you can enable it for a week, measure the quality delta, and disable it if the benefit is not visible — no re-indexing needed.

## Registering groove as an OS service (v0.8.0+)

`groove service install` registers the daemon as an OS-level user service (no admin/sudo required) and configures auto-start at login.

```bash
# Default: service name 'groove', bind 127.0.0.1:3100, auto-start ON
groove service install --kb-path /path/to/your-kb

# Multi-instance (= run multiple KBs as separate services)
groove service install --service-name work --kb-path /path/to/work-kb --bind 127.0.0.1:3100
groove service install --service-name personal --kb-path /path/to/personal-kb --bind 127.0.0.1:3101

# Inspect / manage
groove service status                              # default 'groove'
groove service status --service-name personal      # a named instance
groove service list                                # all instances
groove service uninstall --service-name personal               # remove unit, keep config + DB
groove service uninstall --service-name personal --purge --yes # also remove config + .groove.db
```

`uninstall --purge --yes` deletes the instance's config home (`groove.toml` and the service files) and the `.groove.db` its `kb_path` names, together with the `.groove.db-wal` / `.groove.db-shm` files beside it (v1.24.0+). When `.groove.db` is a symlink, the file it points to and the `-wal` / `-shm` beside that file are removed, then the link. A `kb_path` that is relative is read against the config home, as the server reads it; when `groove.toml` is there but cannot be read (unreadable, not a regular file, over the 1 MiB config limit, not UTF-8 or not valid TOML) or names no usable `kb_path`, the purge cannot tell where the database is and removes nothing more (v1.24.0+): the database and the config home stay, and the command exits with an error that names the reason, the config home and its `groove.toml`. The service unit is already removed by then; either fix `groove.toml` and run `groove service uninstall --service-name <name> --purge --yes` again to finish, or delete the `.groove.db` in the parent directory of the KB (with its `-wal` / `-shm`) and then the config home by hand. When there is no `groove.toml` at all, nothing names a database: the purge warns and removes the config home alone. The lock and holder files beside it (`.groove.db.writer-lock` and, if a process left them, `.groove.db.writer.json`, `.groove.db.writer.json.tmp-<pid>` / `.groove.db.replace-lock`) are kept and listed on stderr; they hold no index content. A file that cannot be removed is reported on stderr as left in place, and the rest of the purge goes on.

The purge holds the index's writer lock (`.groove.db.writer-lock`) from before it looks at the database until the config home is gone (v1.24.0+), so no `groove index` or server writing under the lock can put a `-wal` back in the meantime. On Linux and macOS, stopping the service does not wait for the server to exit. On Windows the scheduled task cannot stop the server (its process is the `groove-svc.exe` launcher, which has already exited), so `uninstall`, with or without `--purge`, stops the server itself (v1.24.0+): `groove-svc` records the server it starts (its pid and the creation time the OS gave that process) in `serve-pid.json` in the config home, and `uninstall` stops that process only when the pid is still `groove.exe` with exactly that creation time, waiting up to 10 seconds for it to exit. Another server on the same knowledge base (a client's stdio `groove serve`, say) is not touched, even when it is the one holding the writer lock. A server started before groove kept this record (by an older `groove-svc`) is not stopped: `uninstall` warns, naming the lock's holder as a lead when there is one, and without `--purge` still succeeds; stop such a server by hand. A recorded server that is running but cannot be stopped makes the command fail, naming the pid and how to stop it; with `--purge`, nothing is deleted then. `groove-svc` removes the previous record before it starts the server, and stops the server again (the start fails, in the task history) when it cannot write the new record: no server runs out of the record, and `uninstall` warns about a missing record rather than taking an old record's server for one that has exited. To find the record, `uninstall` uses the config home the registered task names (`--config <config home>\groove.toml` in its Action), read before the task is removed, so the server of a service installed under `GROOVE_CONFIG_HOME` is stopped from a shell without it too; when the two differ, `uninstall` says which it used, and without a task (or one that names none) it uses `GROOVE_CONFIG_HOME` or the default as before. What `--purge` deletes is never taken from the task: only the config home this shell resolves (`GROOVE_CONFIG_HOME` or the default). When the task names a different config home, or the shell resolves none, `--purge` is refused before anything is touched (the task, its server and every file stay) and names both paths and the `GROOVE_CONFIG_HOME` to set before running it again. `install --force` reads the previous server's record from the same place. A start of the task while the recorded server runs starts nothing and keeps the record; the check and the start, and each read-then-stop of the record, are serialized by a lock file, `serve-pid.lock`, in the config home. `groove service install --force` (v1.24.0+) stops the server the previous install started in the same way before it re-registers the task; one that is running and cannot be stopped fails the install before anything is re-registered. The purge then waits up to 10 seconds for the lock, so the two waits add up to about 20 seconds at most. If a groove process still holds it after that, nothing more is deleted: the database and the config home that names it stay, and the command exits with an error that names the holder's pid and role when `.groove.db.writer.json` can be read. The pid is the one `.groove.db.writer.json` records, which can be stale: a holder that exited without cleaning up, or a new holder that has not written its own record yet, leaves an earlier holder's pid there, and the operating system may have reused it for an unrelated process. The service unit is already removed by then; confirm the pid is groove (Windows: `tasklist /FI "PID eq <pid>"`; Linux / macOS: `ps -p <pid>`), and only if it is, stop it (Windows: `taskkill /PID <pid>`, or `taskkill /F /PID <pid>` when that answers the process can only be terminated forcefully, as a server started by the scheduled task does; Linux / macOS: `kill <pid>`); then run `groove service uninstall --service-name <name> --purge --yes` again to finish. Taking the lock creates `.groove.db.writer-lock` when it is absent, even when there is no `.groove.db`, as long as the directory that would hold the database exists; the purge then lists it as kept like the other lock files. When the lock file cannot be created or opened at all (permissions, a read-only or network filesystem), no process is known to hold it: the purge warns that it cannot tell whether a process still writes the index and deletes without the lock. A process that reads the index without the writer lock (a read-only command such as `groove search`, or a server that runs as a reader) is not kept out: on Windows the files it has open are reported as left in place.

OS-specific backends:
- **Linux**: systemd-user (`~/.config/systemd/user/groove-<name>.service`). Run `sudo loginctl enable-linger $USER` to keep the daemon running after logout.
- **macOS**: launchd LaunchAgent (`~/Library/LaunchAgents/com.groove.<name>.plist`). launchd writes the daemon's output to `groove.out` / `groove.err` in the config home; the plist sets `Umask` to `0077`, so everything the agent creates — those logs, the index database — is readable only by your account.
- **Windows**: Task Scheduler AT_LOGON (= no admin required, `\groove-<name>` task).

The installer writes a config home at `<dirs::config_dir()>/groove/<service-name>/` containing `groove.toml` (with `kb_path` and `bind`). Override the base directory via `GROOVE_CONFIG_HOME` env var. The registered launch line names that file with `--config` (v0.20.0+), so the daemon reads the config the installer wrote rather than whatever it discovers from its working directory — see [Trusted and untrusted config locations](configuration.md#trusted-and-untrusted-config-locations).

Non-loopback bind addresses (e.g. `0.0.0.0:3100`) require `--i-know` since groove has no authentication.

On a new install, `--no-auto-start` registers the service without starting it, now or at login: on Linux the unit is written but not enabled, on macOS the plist sets `RunAtLoad` and `KeepAlive` to false and is not loaded, and on Windows the task's logon trigger is registered disabled. Start it by hand from the OS service manager when you want it. Over an existing install (with `--force`) it does not undo what is already set up on Linux or macOS: on Linux the unit is not disabled, so a unit enabled before still starts at login, and a running one is restarted on the new unit; on macOS an agent already loaded is left as it is, still running the previous launch line, and only the plist on disk changes. On Windows the task is replaced with its logon trigger disabled, as on a new install.

`service install` refuses to overwrite an instance that is already installed — an existing `groove.toml` in its config home, or an existing unit / plist / task. `--force` overwrites both instead. The existing `groove.toml` is edited rather than replaced: only `kb_path` and `[transport.http].bind` are rewritten, and every other setting and comment is kept; `--kb-path` may then be left out to keep the `kb_path` already there. If that `groove.toml` is not valid TOML, or its `transport` / `[transport.http]` is not a table, `--force` does not overwrite it: the install stops before the service is registered and asks you to repair the file by hand. Re-running `service install --force` is how an existing service picks up a new launch line after an upgrade. With `--with-tray`, `--force` also skips the check for an existing tray autostart entry.

> **Migration from v0.7.x personal-http recipe**: The `grooveseek/examples/deployments/personal-http/` templates were removed in v0.8.0. Disable / delete the manually installed unit before running `groove service install`:
> - Linux: `systemctl --user disable groove.service && rm ~/.config/systemd/user/groove.service`
> - macOS: `launchctl bootout gui/<uid>/com.groove.groove && rm ~/Library/LaunchAgents/com.groove.groove.plist`
> - Windows: `schtasks /End /TN '\groove' ; schtasks /Delete /TN '\groove' /F` (replace `\groove` with whatever name the old task used)
>
> If you're carrying settings over from the old `groove.toml` (e.g. `model = "bge-m3"`, `exclude_dirs`, `best_practice`, `fastembed_cache_dir`), edit the **new** config at `<dirs::config_dir()>/groove/<service-name>/groove.toml` after install. **`kb_path` must be an absolute path** — the new daemon's `WorkingDirectory` is `config_home`, so a relative `kb_path = "./knowledge-base"` will resolve to `<config_home>/knowledge-base` and miss the real KB. Use TOML literal strings (single quotes) to avoid Windows backslash escapes: `kb_path = 'C:\Users\you\your-kb'`.

## Tray monitor (Windows only, v0.9.0+)

`groove-tray.exe` is a Windows system tray binary that visualizes daemon state and provides Start / Stop / Restart controls. It ships from v0.14.0 in its own archive, `groove-tray-x86_64-pc-windows-msvc.zip` — not inside the `groove` archive. Extract it next to `groove.exe`; `groove service install --with-tray` looks for it there. (Releases before v0.14.0 did not contain it at all: the two Windows companion binaries were built but never attached, so use v0.14.0 or later.)

Install alongside the daemon:

```bash
groove service install --kb-path C:\path\to\kb --with-tray
```

On next logon the tray icon appears with a colored status dot:

- **green** — daemon healthy (last `/api/admin/status` poll succeeded)
- **yellow** — daemon is indexing
- **red** — daemon has been unreachable for >= 1 minute (= 12 consecutive failed polls at 5s interval)
- **gray** — pre-first-poll (= within the first 5 seconds of startup)

Right-click reveals six menu items: **Status** (read-only line) / **Open Web UI** / **Start** / **Stop** / **Restart** / **Quit Tray**. **Start** runs the scheduled task; **Stop** terminates the daemon process by the pid it reports at `/api/admin/status` (v0.14.0+), then confirms it is gone by binding the daemon's address — `Stop-ScheduledTask` only ever stopped the launcher, which exits immediately, so it silently did nothing. When `groove-svc` has recorded the server it started (`serve-pid.json`, v1.24.0+), **Stop** first stops that server, once its image and creation time check out. The startup shortcut passes the tray `--config-home <config home>` (v1.24.0+), so the record and `groove.toml` are found for a service installed under `GROOVE_CONFIG_HOME` too (an existing shortcut keeps looking in the default place until `tray-install --force` or `install --force --with-tray` is run again; without `--force` the existing shortcut is refused, not overwritten).

Tray logs live at `%LOCALAPPDATA%\groove\logs\tray.YYYY-MM-DD` (daily rotation). Set `GROOVE_TRAY_LOG=debug` for verbose output. Pass `--debug` to attach a console for live stdout/stderr.

Uninstalling the daemon also removes the tray shortcut:

```bash
groove service uninstall --service-name groove
```

To manage the tray shortcut independently of the daemon registration:

```bash
groove service tray-install --service-name groove     # add shortcut only
groove service tray-install --service-name groove --force   # overwrite an existing shortcut
groove service tray-uninstall --service-name groove   # remove shortcut only
```

The tray polls `127.0.0.1:<port>/api/admin/status`, so the daemon must be bound to either loopback (`127.0.0.1`) or a wildcard (`0.0.0.0`). A daemon bound to a specific NIC such as `192.168.1.5:3100` is not listening on loopback, and the tray logs a warning at startup so the misconfiguration is discoverable.

## Show index status

```bash
groove status --kb-path /path/to/knowledge-base
```

Reports on the existing index, **on stdout**, so `groove status | …` works: document and chunk counts, how many documents had unparseable `tags` frontmatter, the context mode the index was built in (`static` / `off`), and the declared-field set the index recorded (v1.11.0+) — the keys `--field` can filter on, with the number of value rows `document_fields` holds; `pending` means no completed `groove index` run has recorded a set yet, so a search carrying `--field` would be refused right now ([docs/filters.md](filters.md)). A further line reports how many chunks pass the quality filter — only when the effective threshold is above zero, so it is absent under `[quality_filter] enabled = false` or `threshold = 0.0`.

When there is no index yet, the "No index found" note goes to **stderr** and stdout stays empty — the command could not answer, so it produced no result. The wording of the lines above is not frozen ([docs/stability.md](stability.md)); for the two counts in a machine-readable form use `groove doctor --format json`.

## One-shot search from the command line

For shell scripts or skill bins that just need "search this string in the KB" without standing up an MCP connection:

```bash
groove search "RAG server comparison" --limit 3 --format text
groove search "E0382" --category deep-dive --format json | jq '.results[] | .path'
groove search "クエリ最適化" --reranker bge-v2-m3        # optional per-invocation rerank
```

`--format` is `json` (default, a `{ results, low_confidence, filter_applied }` wrapper as documented under "Search filters and citations" below) or `text` (LLM-friendly blocks separated by `---`). All other flags mirror `serve`: `--kb-path`, `--model`, `--reranker`, `--category`, `--topic`, `--limit`. The quality filter is on by default — pass `--include-low-quality` or `--min-quality 0` to restore the previous (filter-off) behavior for a single query. The `groove.toml` defaults apply exactly as in `serve`/`index`.

**How the query is matched** (v0.16.0+): the FTS half of the hybrid does not look for the query verbatim. It cuts the query at separators and at script boundaries (kanji / hiragana / katakana / other word characters), joins any fragment under the 3-character trigram floor to its neighbours, and searches for the resulting phrases joined with `OR` — so `再ランキングの評価について` looks for `再ランキング` / `ランキング` / `の評価` / `について`, and a natural-language question matches without appearing word-for-word. Wrap a substring in `"..."` to keep it together as one verbatim phrase (`groove search '"Foundry Local" の設定'`); quoting the whole query restores the pre-v0.16.0 substring search exactly. The same applies to the `search` MCP tool, which runs the same code path; none of this needs a re-index. Details: [docs/retrieval-pipeline.md](retrieval-pipeline.md).

**Excluding a term** (v1.1.0+): prefix a whitespace-delimited group with `-` to drop it from both halves of the search instead of searching for it, e.g. `groove search 'rust -async'`. Put the positive term first on the command line — a query that begins with `-` is read as a flag by the argument parser — and escape a leading exclusion with `groove search -- '-async rust'`. Quote a leading hyphen (`"-foo"`) to search for it literally. Details: [ADR-0011](decisions/0011-exclude-a-term-from-both-halves-of-the-search.md).

Typical skill-bin use: a Claude Code skill places `groove.exe` + `groove.toml` in its `bin/`, then a command like `groove search "<user_query>" --format text --limit 3` returns a focused reference excerpt for the LLM to cite.

## Search filters and citations (v0.3.0+)

Starting in v0.3.0 the `search` MCP tool returns a wrapper object instead of a raw array of hits. **This is a breaking change** for clients that parse the response as `Vec<SearchHit>` directly:

```jsonc
{
  "results":        [{ "score": 0.83, "path": "...", "match_spans": [...], "tags": [...], ... }],
  "low_confidence": false,
  "filter_applied": { /* the echoed filters that were given; `{}` when none of them was. `min_quality` / `include_low_quality` apply without being echoed */ }
}
```

`results[].match_spans` are byte offsets into `content`, returned when every term the query splits into is ASCII, so MCP clients can quote the source text accurately. They are sorted and **non-overlapping**, and the 100-span budget is shared across the terms you searched for, so a term matching once is still highlighted when another matches hundreds of times; reordering the words of a query returns the identical array as long as it stays under the 32-phrase cap (v0.18.0+ — see [docs/citations.md](citations.md) for the full contract and that one caveat). `low_confidence` is a rank-based flag (`top1.score / mean(top-N.score) < min_confidence_ratio`); the threshold defaults to `1.5` and can be tuned via `[search].min_confidence_ratio` in `groove.toml` or `--min-confidence-ratio` per query.

Input bounds (defensive, v0.6.0+): `query` is capped at 1 KiB; longer inputs are rejected with an `ErrorResponse`. `match_spans` is computed only for chunks under 256 KiB and capped at 100 spans per chunk. These exist to bound abuse, not legitimate use — typical chunks are well under the ceilings.

The `search` tool / CLI also gained these filters in v0.3.0:

```bash
groove search "tokio spawn" \
  --path-glob "docs/**" --path-glob "!docs/draft/**" \
  --tag-any rust,async \
  --field status=active --field-not environment=staging \
  --date-from 2026-01-01 \
  --min-confidence-ratio 1.5
```

- `--path-glob <PATTERN>` (repeatable) — include / exclude by path glob; `!`-prefix is an exclude. Give it once per pattern: it does **not** split on commas, because a glob's own syntax uses them (`docs/{a,b}/**` is one pattern, not two). MCP param: `path_globs`.
- `--tag-any <a,b,c>` — pass if the chunk has **any** of these tags. MCP param: `tags_any`.
- `--tag-all <a,b,c>` — pass only if the chunk has **all** of these tags. MCP param: `tags_all`.
- `--date-from <YYYY-MM-DD>` / `--date-to <YYYY-MM-DD>` — lex comparison; chunks with no `date` are excluded strictly when either bound is set. MCP params: `date_from` / `date_to`.
- `--field <KEY=VALUE>` (repeatable, v1.9.0+) — keep documents whose frontmatter holds that value for that key; the key must be one `groove-schema.toml` declared when the index was built. The same key twice is OR, two different keys are AND; split at the first `=`, so the value may contain `=` or a comma. MCP param: `fields`.
- `--field-not <KEY=VALUE>` (repeatable, v1.9.0+) — drop documents holding that value; a document without the key is kept. MCP param: `fields_not`.
- `--min-confidence-ratio <N>` — per-query override of the `low_confidence` threshold. Must be finite and `>= 0.0`; `0.0` is how the check is turned off. The CLI rejects anything else before it loads a model, because a non-finite ratio compares false against every score and would quietly disable the flag rather than tighten it. The MCP parameter of the same name cannot refuse a value mid-conversation, so it substitutes instead: a non-finite ratio is logged and replaced by the server's own value, and a negative one is clamped to `0.0` — which disables the check rather than failing the call.

CLI `groove search --format json` answers with the same wrapper — `results`, `low_confidence`, `filter_applied` — and the same hit fields, with one exception: an MCP hit also carries a `uri` when the document is one the server will hand over, and a CLI hit never does. [docs/mcp-tools.md](mcp-tools.md) describes when that field is present. See [docs/citations.md](citations.md) for `match_spans` / byte-offset details and [docs/filters.md](filters.md) for the full filter reference.

## Diversity (MMR) and parent retriever (v0.7.0+)

Two opt-in retrieval-quality knobs land in v0.7.0. They are independent — enable either, both, or neither. Both default to **off** so existing pipelines behave exactly as before.

```bash
# MMR diversity re-rank
groove search "tokio runtime" --mmr true --mmr-lambda 0.7

# Parent retriever (expand short chunks to adjacent siblings or whole doc)
groove search "k=60 in RRF" --parent-retriever true

# Both at once
groove search "context management" --mmr true --parent-retriever true
```

CLI flags (also accepted by `groove eval`):

- `--mmr <bool>` — enable MMR diversity re-rank. Default `false`.
- `--mmr-lambda <0..1>` — MMR balance: `1.0` is "no diversity" (= MMR off behavior), lower values lean toward exploration / less redundancy. Default `0.7`.
- `--mmr-same-doc-penalty <0..1>` — extra cost when an already-selected chunk lives in the same document. `0.0` is pure MMR; raise to actively deduplicate same-doc chunks. Default `0.0`.
- `--parent-retriever <bool>` — when a hit chunk's token count is below `whole_doc_threshold_tokens`, expand its `content` to adjacent siblings (before / after) or, for very short chunks, the whole document. The score, rank, path, and `match_spans` of the original hit are preserved; only `content` (and a new optional `expanded_from`) changes. Default `false`.

MCP `search` tool gains the matching per-call params `mmr` / `mmr_lambda` / `mmr_same_doc_penalty` / `parent_retriever`. Toml defaults live in `[search.mmr]` and `[search.parent_retriever]` (see [docs/configuration.md](configuration.md)). Per-call params override toml; toml overrides built-in defaults.

The pipeline order is **`RRF → reranker → MMR → parent retriever → match_spans`**. MMR re-orders candidates while the reranker score is still on the chunks; parent retriever runs last so the expanded content does not contaminate the relevance signal. See [docs/retrieval-pipeline.md](retrieval-pipeline.md) for the full pipeline narrative and tuning advice.

## Contextual Retrieval (v0.12.0+, opt-in)

Each chunk can be prefixed with a short, **statically generated** context breadcrumb — the document title plus its heading ancestry (`Doc Title > Section > Subsection`, ` > `-joined) — and that breadcrumb is injected into the embedding input, the FTS5 index (a dedicated third column, scored via a Contextual BM25 weight), and the reranker input. Unlike Anthropic's original Contextual Retrieval technique, this context is derived purely from document structure at index time — no LLM call, no extra runtime dependency, no staleness beyond what a normal re-index already handles.

Enable it via:

```toml
[contextual]
enabled = true
```

**This defaults to off**, and the reason is a measured regression, not caution for its own sake: an A/B evaluation on a 574-document dogfood knowledge base (bge-m3 embeddings) showed that with groove's actual default pipeline (no reranker), enabling static context injection made retrieval *worse* — recall@5 dropped from 0.707 to 0.627 (-0.080) and MRR dropped by -0.041. The short chunk-local vector signal gets diluted by the prefixed breadcrumb text when nothing downstream re-scores the result.

**With a reranker enabled** (`--reranker bge-v2-m3`), the picture flips: context injection improved every metric except a small recall@10 dip — recall@5 went from 0.760 to 0.807, MRR from 0.848 to 0.950, and nDCG@10 from 0.814 to 0.858. The cross-encoder reranker is able to use the extra structural signal that the raw embedding/BM25 stage cannot fully exploit on its own.

**Recommendation**: only turn `[contextual] enabled = true` on if you also run with a reranker (`--reranker bge-v2-m3` or similar / `reranker = "bge-v2-m3"` in `groove.toml`). Leave it off for the plain default pipeline.

Notes:

- The returned search result schema is **unchanged** — context is an internal signal for ranking only, never exposed in `search` / `get_document` output.
- Turning this on for an **existing** database requires `groove index --force` to rebuild the embeddings and FTS index with context injected; without `--force`, a config/DB mode mismatch just prints a warning on stderr and the database keeps its current mode (no silent mid-migration mixing of embedding spaces).
- `groove status` reports the DB's current mode as `Context mode: static` or `Context mode: off`.
- See [docs/ARCHITECTURE.md](ARCHITECTURE.md) for how the context breadcrumb is generated and stored.

## Connection graph from a starting document

When you want to find not just a single document but the semantic neighborhood around it (and neighbors of those neighbors), use the `graph` subcommand:

```bash
groove graph --start deep-dive/mcp/overview.md --depth 2 --fan-out 5
groove graph --start notes/rag.md --dedup-by-path --format text
groove graph --start a.md --exclude-paths junk1.md,junk2.md --min-similarity 0.5
```

Flags:

- `--start PATH` — required, relative path to an indexed document. MCP param: `start`.
- `--depth` (default 2, clamped to max 3) — BFS hops.
- `--fan-out` (default 5, clamped to max 20) — neighbors per node per hop. `0` returns only the seed.
- `--min-similarity` (default 0.3) — cosine similarity cut-off. `0.0..=1.0`.
- `--seed-strategy` — `all-chunks` (default) expands from each seeded chunk of the start doc; `centroid` averages them (L2-renormalized) into a single seed node, leaving all of `--max-nodes` except that one node for connections. Both see only the first `--max-seed-chunks` chunks. (The MCP tool spells this value `all_chunks`; **both spellings are accepted on both sides** — see [stability.md](stability.md#how-the-two-surfaces-name-the-same-thing).)
- `--max-nodes` (default 100, clamped to max 2000) — total nodes; also caps the number of KNN queries.
- `--max-seed-chunks` (default 32, clamped to `1..=1000`) — chunks of the start document used as seeds.
- `--exclude-paths` — comma-separated paths to drop from results. The start path itself is always excluded. MCP param: `exclude_paths`.
- `--dedup-by-path` — collapse same-path hits so each document appears at most once.
- `--category` / `--topic` — apply category / topic filters to every hop.
- `--format json|text|dot|svg` — `json` (default) and `text` are the machine- and human-readable listings; `dot` and `svg` draw the walk (v0.25.0+, see below).

### Seeing the shape (`--format dot` / `--format svg`)

`json` and `text` list the same nodes, but neither shows where the walk branched — which is the part worth looking at. Two drawing formats do:

```bash
groove graph --start notes/rag.md --format dot > graph.dot   # then: dot -Tsvg graph.dot
groove graph --start notes/rag.md --format svg > graph.svg   # opens in any browser
```

`dot` is a [Graphviz](https://graphviz.org/) program: pipe it to `dot -Tsvg` / `-Tpng` / `-Tpdf`, open it in a DOT viewer, or paste it into one of the web ones. `svg` is a finished picture that needs nothing installed — groove lays it out itself, taking no drawing dependency, because the graph is a tree and a tree lays out in one pass.

Both color nodes by BFS depth, label edges with the similarity score, and **say so when a limit cut the walk short**, so a picture is never mistaken for the whole neighbourhood. For a wide graph the Graphviz route gives the more compact page; the built-in SVG stacks one row per leaf, so `--max-nodes` is the knob that keeps it readable.

The output is a flat array of nodes with `parent_id` / `depth` / `score` so the consumer can reconstruct the tree if it wants. Good use cases: "give me 30 chunks of related context around this note for the LLM to read", or "walk two hops from this overview to see what topics it touches".

## Validate frontmatter against a TOML schema

If your knowledge base follows a frontmatter convention, `groove validate` checks every `.md` file against a TOML schema and reports violations. See the [Frontmatter schema validation](clients.md#frontmatter-schema-validation) section for the schema format; the command itself is:

```bash
groove validate --kb-path /path/to/knowledge-base
groove validate --kb-path ... --format json | jq '.files[]'
groove validate --kb-path ... --format github         # ::error annotations for CI
```

Flags:

- `--schema <PATH>` — read the schema from somewhere other than
  `<kb-path>/groove-schema.toml`. This is the only way to point `validate` at a
  schema that does not sit beside the knowledge base — one shared schema for
  several bases, or a stricter one kept in CI.
- `--strict` (v1.9.0+) — report a frontmatter key the schema does not declare
  as an `undeclared_field` violation, one per key. Same effect as
  `[options] allow_unknown_fields = false` in the schema; the flag only ever
  tightens, and with no schema file the command still exits 0.
- `--fail-fast` — exit 1 at the first violation instead of scanning the rest.
  Useful when the answer you want is "is it clean", not "what is wrong".
- `--no-color` — drop ANSI color from `--format text`. Color is already off
  when stdout is not a TTY, so this is for the case where it is one.

Exit codes: `0` (no violations), `1` (violations), `2` (schema load error). A file whose frontmatter block is not valid YAML counts as one violation (`frontmatter_unparsed`, v1.8.0+), so it exits 1 like any other. When `groove-schema.toml` is absent under `--kb-path`, the command exits 0 with a short "no schema found" note, so adding `groove validate` to an existing workflow is non-disruptive until you actually write a schema.

`groove index` reads the same `<kb-path>/groove-schema.toml` (v1.9.0+): the keys it declares are stored per document so `groove search --field` can filter on them. A schema that does not load stops `groove index`, the way a `groove.toml` that does not load stops the binary.

The schema file is read through the checks `.grooveignore` gets: a hard link, something that is not a regular file, a file over 1 MiB and, on Unix, a symlink are refused, and so is a file that cannot be opened for any reason other than not being there. For the schema a refusal is a load error — `validate` exits `2`, and `index`, `doctor` and the MCP `rebuild_index` tool stop — rather than a missing schema, because the schema decides which fields the index holds. A path given with `--schema` is held to the same checks. See [Behavior notes](behavior.md).

## Check the index itself (v0.23.0+)

`groove validate` checks your documents. `groove doctor` checks the **index**:

```bash
groove doctor --kb-path /path/to/knowledge-base
groove doctor --kb-path ... --format json | jq '.findings[]'
```

Search reads three tables that have to agree about a chunk — its text, its embedding, and its full-text row. When they stop agreeing nothing errors: a chunk with no embedding is simply never a vector hit, and one with no full-text row is never a keyword hit. Until now the only way to find out was to run a full index and watch it repair things. `doctor` asks directly, and also reports which indexed documents the MCP resource surface is holding back and why — an extension no longer in `[parsers].enabled`, a document larger than a resource read returns, a binary document while `[index].max_decompressed_size` is raised past the built-in default (`binary-uris-withheld`, a warning: they stay searchable, and lowering the key restores their URIs), or a size not recorded yet because it was indexed by an earlier version.

It also names the source files that were chunked by lines rather than at their definitions — because a definition sat past the nesting bound, or because the file wanted more chunks than one file may contribute. Those files are whole and searchable; what their chunks lack is the symbol kind, heading and scope a definition carries, so a query shaped like a definition cannot reach them. The remedy is the file rather than a command: an index run reaches the same bound and makes the same choice.

It also looks at the declared-field set (v1.11.0+): an index with no recorded set — a run in progress, one that was interrupted, or an index no `groove index` run has completed on since it was created or since it was upgraded from 1.8.0 — is reported as `declared-fields-pending`, because a search carrying `--field` is refused until a run records the set, whether or not a `groove-schema.toml` exists, and even when the index holds no documents yet; and a recorded set that no longer matches what the schema declares is reported as `declared-fields-stale`, because `--field` answers from the recorded set until the next run refreshes the rows. Both are warnings, and `groove index` clears both without re-embedding. A schema file that does not load is treated the way `groove index` and `groove validate` treat it: the command stops (exit `2`) before opening the database.

On Windows it also names documents that an earlier version indexed under a name Windows cannot open as written — a reserved device name such as `CON.md`, a path with a segment ending in a dot or a space, or one holding a character Windows refuses in a name — as `name-not-spellable-on-windows` (a warning). Such names are no longer indexed, so the next `groove index` removes the rows; rename the files to keep them. See [ADR-0023](decisions/0023-index-only-names-the-server-can-open.md).

An index built before v1.6.0 gets a different answer first. Up to that release a file over the chunk limit was **truncated**, and a file whose content has not changed is never re-chunked, so such an index may still hold files whose tails are missing — with nothing on the document to find them by. `doctor` says so rather than reporting a clean bill: it checks whether the index recorded which chunking policy built it, and where it did not and the index holds source files, it reports that the question cannot be answered yet. `groove index --force` re-chunks them and the note goes away.

An index built by v1.13.0 or earlier may also hold a source file with a chunk that has no visible text: a file chunked by lines could end in a piece of nothing but blank lines, which was embedded and indexed like any other chunk. The same rule keeps it — an unchanged file is not re-chunked — so `doctor` reads the stored chunks and names those files as `blank-code-chunks` (a warning). `groove index --force` re-chunks them and the finding goes away.

Exit codes: `0` (nothing to report), `1` (findings), `2` (could not run — usually no index, or one that cannot be opened; the message on stderr names the file and the command that repairs it). Findings are reported, never repaired: each one names what fixes it, which is `groove index` or `groove index --force` for everything structural, and a change to the document itself where no command can.

> Like `search` and `eval`, this opens the database, and opening it applies any pending schema migration. It is read-only about its findings, not about the file.

## Evaluate retrieval quality against a golden query set

**Optional power-user feature.** `groove eval` takes a small file of questions with known answers, runs them through the same hybrid search the `search` tool uses, and reports **recall@k / MRR / nDCG@k** with diffs against the previous run. Useful when comparing models or tuning `[quality_filter]` / RRF parameters.

Regular users running `groove index` + `groove serve` do not need this — without a golden file, `eval` just errors with a hint and exits.

```bash
# 1) Write a golden YAML at <kb_path>/.groove-eval.yml
cat > knowledge-base/.groove-eval.yml <<'EOF'
queries:
  - query: "What does the k parameter in RRF do?"
    expected:
      - { path: "docs/ARCHITECTURE.md", heading: "Data flow" }
      - { path: "src/db.rs" }   # heading omitted = file-level hit
EOF

# 2) Run against the indexed DB
groove eval --kb-path knowledge-base

# 3) Re-run after tweaking config / model to see the diff
groove eval --kb-path knowledge-base --reranker bge-v2-m3
```

Output: aggregate metrics + per-query rows for regressions / misses only. JSON (`--format json`) exposes the full per-query detail. History lives at `<kb_path>/.groove-eval-history.json` and keeps the last 10 runs for diff display.

If you keep notes about the evaluation inside the knowledge base being evaluated, those notes compete with the real answers. From v0.24.0 every run scans the corpus and warns on stderr when a document quotes **two or more** golden queries verbatim (`findings` in `--format json`) — the shape of a note written *about* the golden set. It reports only; the exit code is unchanged. Details, including why one match is not enough to report: [docs/eval.md](eval.md).

For CI: pass `--fail-on-regression` (v0.6.0+) to exit with code 1 when any aggregate metric (`recall@k` / `MRR` / `ndcg@k`) regressed from the previous **fingerprint-compatible** run by more than `regression_threshold` (default 0.05). Updating the golden YAML changes the hash, so the next run skips the comparison rather than triggering a false positive. Details: [docs/eval.md](eval.md).

See [docs/eval.md](eval.md) for the golden YAML reference, metric definitions, diff output guide, and troubleshooting.

## Measuring the fusion parameters (`groove tune`, v0.13.0+)

`[search.fusion]` exposes the RRF constant and the bm25 column weights, but the
defaults are the industry convention and RRF is documented as requiring no
tuning. If you want evidence rather than a guess for *your* KB, run:

```bash
groove tune --kb-path knowledge-base
```

It sweeps a fixed grid against your golden query set, guards the result with
leave-one-query-out cross-validation, and prints either a paste-ready snippet
or the conclusion that the defaults should stay. It applies nothing on its own.
Note that the parameters can only move queries that **reach the bm25 stage at
all**, so `tune` opens with a pre-flight that reports the effective N and exits
2 when it is 0. See [docs/eval.md](eval.md).

## Turning up the logging

There is no verbosity flag. Verbosity comes from the **`RUST_LOG`** environment
variable, which every subcommand reads; unset, it behaves as `info`.

```bash
RUST_LOG=grooveseek=debug groove serve --kb-path ./knowledge-base
RUST_LOG=grooveseek=debug groove search "query" --kb-path ./knowledge-base
RUST_LOG=debug groove index --kb-path ./knowledge-base   # dependencies too, very noisy
```

`grooveseek=debug` is the useful setting: it raises this project's own targets
and leaves the HTTP stack and the ONNX runtime at `info`. What it adds:

- **`get_best_practice` returning "not found"** logs the paths it actually
  probed. The response deliberately reports only how many templates were tried,
  because the paths come from `[best_practice].path_templates` and would hand an
  unauthenticated caller the server's directory layout — so the operator reads
  them here or not at all.
- **A search matching less than expected** logs how the query was compiled for
  the full-text half: which fragments were dropped below the trigram floor, and
  which quoted phrases were discarded. See
  [docs/retrieval-pipeline.md](retrieval-pipeline.md).

Two things you might go looking for are not behind `RUST_LOG` at all. **Which
`groove.toml` won** is logged at `info`, so it is already visible without
raising anything: `loaded config source=… path=… trust=…` (see
[docs/configuration.md](configuration.md)). And `index`'s progress — the
`Indexing …`, `  indexed: …` and `Done in …` lines, and its per-file
`warning:` lines — is written directly rather than through the logger, so it
appears at any level; the progress is controlled by `--quiet` / `--progress`
instead, and the warnings by nothing.

Logs go to stderr on every subcommand, so raising the level never disturbs
output being piped from stdout — which matters most for `serve`, where over the
default stdio transport stdout **is** the MCP protocol and stderr is the only
place logs can go. Log wording is explicitly *not* part of the stable surface
([docs/stability.md](stability.md)): read it, do not parse it.

For a daemon registered with `groove service install`, the level is set where
the service is defined rather than in your shell. The systemd unit carries
`Environment=RUST_LOG=info` and the launchd plist an equivalent entry; edit and
restart to change them. The Windows scheduled task sets no `RUST_LOG` at all, so
it falls back to the same `info` default — raising it there means setting the
variable in the environment the task runs under.

## Related

- `docs/configuration.md` — giving these flags defaults in `groove.toml`
- `docs/clients.md` — pointing an MCP client at a running server
- `README.md` — install and quick start

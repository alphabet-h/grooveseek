# Changelog

All notable changes to GrooveSeek are documented here. The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

**This project was named `kb-mcp` through v0.25.0.** Entries for those versions are left as they were written, and their release assets are still published under that name, so `kb-mcp`, `kb-mcp.toml` and `.kb-mcp.db` below all refer to this project before the rename. See [ADR-0007](docs/decisions/0007-rename-the-project-to-grooveseek.md).

Each heading's date is the date its `vX.Y.Z` tag was created, **in the timezone of whoever created it** — that offset is stored in the tag object, so no conversion is involved. Verify with:

```
git for-each-ref --format='%(taggerdate:short)' refs/tags/vX.Y.Z
```

Do not reach for `format-local` here: it renders in the *reader's* timezone, so it answers a different question and gives a different day for tags made near midnight. Writing the date before tagging is the other way the two drift apart.

## [Unreleased]

## [1.25.0] - 2026-12-30

### Changed

- **`.txt` files, and Markdown without `##`/`###` headings, are split at paragraphs into chunks of up to about 1,500 characters; a Markdown section over 16,384 characters is split the same way under its own heading.** Such a text used to be one chunk, and a built-in embedding model reads only the first 512 tokens of a chunk. A file yields at most 512 chunks unless it already had more sections: where pieces of 1,500 characters could come to more than that (without headings, from about 380,000 characters on), the pieces are made larger, never dropped, and only the start of a larger piece is found by meaning, the rest by full-text search ([ADR-0033](docs/decisions/0033-split-long-text-at-paragraphs.md)) (kuriya 797).
- **Upgrading an existing index takes one `groove index` run with every `groove serve` stopped.** It re-reads unchanged `.txt` and `.md` files once and re-embeds only the chunks that change: little or nothing for ordinary Markdown with `##` headings, minutes to hours for many long `.txt` files. Stop every `groove serve` (a daemon, or one an MCP client started), install the new version, run its `groove index` with the server's own `groove.toml` until it finishes, then start `groove serve` again; search is down in between ([steps](docs/usage.md#updating-an-existing-index-to-paragraph-splitting-v1250)). Then call MCP `rebuild_index` once, for the files that changed meanwhile. If you run a service from `groove service install`, pass its `groove.toml` with `--config`: `groove index` does not find that file by itself, and without it the run can remove every document that is not `.md`. If your server has no `--config` in its arguments and finds a `groove.toml` in its project directory, it ignores that file's `[parsers]`: when the index holds more than `.md`, add `--config` to the server's arguments first, or that `rebuild_index` removes the rest (kuriya 797).
- **Time and cost of that run.** On the machine this was measured on (CPU only), one piece of English text of up to 1,500 characters took about 0.07 s with BGE-small, the default model, and about 0.95 s with BGE-M3. For 1,000 `.txt` files of 20,000 characters that is about 19 minutes and about 4.4 hours (extrapolated); one 50 MiB `.txt` took about 35 s and about 4 and a half minutes. Reading unchanged `.md` files again adds at most about 15 s for 10,000 files on that machine (extrapolated). The time per piece varies by an order of magnitude with the model, the machine and the endpoint. `groove index` prints roughly how many pieces it expects to embed, and later an estimate of the time (not under `--quiet` or MCP `rebuild_index`). With an OpenAI-compatible endpoint, every piece of a `.txt` over 1,500 characters is sent to it, which adds requests and billed tokens. One request carries up to 64 pieces: if your server can need more than `timeout_seconds` (60 by default) for that many, raise it first ([what to check](docs/usage.md#updating-an-existing-index-to-paragraph-splitting-v1250)) (kuriya 797).
- **A reranked search over a very large `.txt` is slower**, because it now scores the pieces: over three `.txt` files of 50 MiB (411 pieces), with BGE-M3 and the `bge-v2-m3` reranker, a search with the default limit took about 110 s instead of about 18 s, with about the same 3.8 GB of committed memory, and one with `--limit 1000` took about 17 minutes and 4.4 GB (kuriya 797).

### Fixed

- **A search with `category`, `topic`, `path_globs`, `tags_any`, `tags_all`, `date_from` or `date_to` no longer loses matching results to chunks outside the filter.** These filters were applied after the search had taken a fixed number of the best-ranked chunks of the whole knowledge base: without a reranker, 500 for each half of the search with a `limit` of up to 10. When chunks outside the filter filled those places, for example the many `##` sections of long Markdown files, matching results were missing, or none came back, and the reply did not say so. The candidates now come from the documents that match. A search with one of these filters can return more results than before, and their order and scores can change. It can also take longer, most of all with a reranker, because more matching candidates reach it. `min_quality`, `fields` and `fields_not` without any of these filters work as before ([details](docs/filters.md)) (kuriya 1327).
- **`groove graph` and `get_connection_graph` no longer lose neighbours to the start document's own chunks**, to `exclude_paths`, to documents outside `category` / `topic`, to chunks the quality filter hides, or to chunks already in the graph. Each step took a fixed number of the nearest chunks first and left those out afterwards. With the default options, a Markdown file of 12 `##` sections close to each other came back with no connection at all and `truncated: false`. They are now left out before the nearest chunks are taken. A walk can return more nodes than before and run more KNN queries, still at most `max_nodes`, so it can take longer. With `dedup_by_path` each KNN takes longer too: about 425 ms instead of about 260 ms for the SQL statement alone, on 100,000 chunks of 384 dimensions ([details](docs/behavior.md)) (kuriya 1326).
- **An OpenAI-compatible endpoint that takes fewer than 64 inputs per request no longer has long files skipped.** groove sends up to 64 chunks of a file in one request. A server with a lower limit, such as Hugging Face Text Embeddings Inference with its default of 32, refused such a request, and every file with more chunks than the limit, for example a Markdown file with many `##` sections, was skipped. A request of two or more inputs that is refused with HTTP 400, 413 or 422 is now cut in half and sent again in parts, and groove keeps to the size that worked until the process ends; there is nothing to set. A file is skipped only when one of its inputs is refused on its own. Two things to know: a run whose only changed file has such an input now exits 0 with the warning unless it was the first input sent (before, it exited 1 if that input was among the first 64); and when a request of two or more inputs times out, the error says how many it held and names `[embedding] timeout_seconds` ([ADR-0034](docs/decisions/0034-split-refused-embedding-requests.md)) (kuriya 1325).
- **Parent expansion no longer reads a whole document into memory to find out that it is over `max_expanded_tokens`.** It now adds up the chunk lengths in SQL first. Results do not change (kuriya 797).

### Internal

- **Dev and test builds carry less debug info, which roughly halves `target/debug`.** `[profile.dev]` now sets `debug = "line-tables-only"` for this workspace's crates and `debug = false` for dependencies. On Windows, a clean target directory after `cargo build -p grooveseek --examples` and `cargo test -p grooveseek --lib --test http_transport --no-run` went from 7,434 MB to 3,943 MB. Backtraces still give file and line for this workspace's functions. A debugger no longer shows their variables unless you set `CARGO_PROFILE_DEV_DEBUG=full`. Release builds and the distributed binaries are unchanged (kuriya 1315).

## [1.24.4] - 2026-12-29

### Changed

- **Upgrading the `.xlsx` reader to calamine 0.41.0 can change which sheets a workbook yields, so a knowledge base with spreadsheets should be re-indexed with `groove index --force` to pick it up.** 0.41.0 reads some content 0.38.0 dropped (for example cells written as spreadsheet error values by tools other than Excel, and Excel 4.0 macro-sheet workbooks that 0.38.0 rejected whole) and, conversely, now skips a few edge-case inputs 0.38.0 read (a sheet whose cells point outside the grid, a part whose local ZIP header disagrees with the central directory). An unchanged `.xlsx` keeps the chunks it already has until it is re-indexed — on a `--force` run or because the file changed — since `.xlsx` has no content-independent re-read key (kuriya 1304).

### Fixed

- **Indexing a file of many long chunks with `bge-small-en-v1.5`, and reranking many candidates, no longer peaks at 10 GB or more of memory.** FastEmbed pads the texts of a batch to the longest one in it, so a single 512-token chunk made a whole 256-text batch 512 tokens long. groove now hands FastEmbed at most 32 texts per call, and the reranker runs its model on at most 16 pairs at a time. On Windows, indexing a file of 256 chunks of 512 tokens with `bge-small-en-v1.5` peaks at about 2.5 GB instead of about 10.2 GB, in about the same time; a reranked search over 160 candidates at about 2.8 GB instead of about 8.4 GB, and about 15% slower. Vectors are unchanged up to floating-point noise, so existing indexes do not need rebuilding (kuriya 921).

### Security

- **url 2.5.8 → 2.5.9 (form_urlencoded 1.2.2 → 1.2.3) for RUSTSEC-2026-0592** (a stack
  overflow in `Url::origin()` on nested `blob:` URLs). `Cargo.lock` only; url is reached through
  `reqwest`, `ureq` and `tao`, and groove's own code does not call `Url::origin()`.
  `THIRD-PARTY-LICENSES.md` was regenerated with cargo-about 0.9.2 for the new versions
  (kuriya 924).
- **calamine 0.38.0 → 0.41.0 for RUSTSEC-2026-0628** (crafted `.xls` / `.xlsb` / `.ods` files
  cause panics and unbounded allocations in calamine's legacy binary parsers; the advisory is
  scored per crate, though groove cannot reach `.xls` and does not enable `.xlsb` / `.ods`).
  0.41.0 is taken rather than the patched 0.39.0 because 0.39.0 and 0.40.0 regressed on real
  `.xlsx` files whose `_rels/.rels` timestamp does not match, fixed in 0.41.0 (tafia/calamine#844,
  #882). The bump adds cfb 0.17.0 and moves zip 9.0.5 → 9.1.2 (plus a few transitive crates).
  From 0.39.0 calamine opens compound files through the `cfb` crate, which bounds the FAT chain,
  so the `.xlsx` preflight's refusal of compound-file bytes is now defence-in-depth rather than
  the only guard; the preflight's copy of calamine's sheet / styles / workbook rules was re-read
  against 0.41.0 and holds (`src/parser/xlsx.rs`, kuriya 706).
- **serde_json 1.0.149 → 1.0.157 for RUSTSEC-2026-0650, RUSTSEC-2026-0649 and RUSTSEC-2026-0659**
  (a stack overflow parsing deeply nested `Value` past serde_json's depth-128 limit, a `RawValue`
  validation skip, and a non-UTF-8 error message — a denial of service from untrusted JSON).
  `Cargo.lock` only. serde_json's `Value` is reached from the Streamable-HTTP transport, which
  reads a request body with `serde_json::from_slice::<serde_json::Value>`
  (`src/transport/http.rs`), so a crafted POST body is the reachable path.
- `THIRD-PARTY-LICENSES.md` was regenerated with cargo-about 0.9.2 for calamine 0.41.0 and the
  crates it pulls in (cfb 0.17.0 is new) (kuriya 1304).

### Internal

- **The groove-tray end-to-end stop test finds `groove.exe` again under Rust 1.100.0, and the nightly ignored-tests step no longer stops at the first failing test binary.** From Rust 1.100.0 cargo places test binaries in `target/<profile>/build/<pkg>/<hash>/out/` instead of `target/<profile>/deps/`, so the test helper that walked three directories up from the test binary no longer reached `target/<profile>/groove.exe` and the test panicked. The helper now goes to the directory above the nearest `deps` or `build` directory, which is the profile directory in both layouts. The nightly step now passes `--no-fail-fast`, because that one failure had kept the ignored tests of every later test binary from running on the Windows leg. No shipped behaviour changed (kuriya 914).

## [1.24.3] - 2026-11-22

### Fixed

- **Indexing a very large `.txt` (or any huge chunk) within the default `max_text_file_size` no longer runs out of memory in the tokenizer.** FastEmbed tokenized a whole chunk before cutting it to the model's 512 tokens, so one 50 MiB text file took a working set of about 5 GB and a larger one could abort the process. Inputs to FastEmbed's embedding model and reranker are now cut to 262,144 characters before tokenizing, and one call to FastEmbed is given at most 2 Mi characters in all. Real text reaches 512 tokens long before that point, so it keeps the same vectors (up to floating-point noise where large inputs are now grouped into calls differently). A body can embed differently if it is made of long runs the tokenizer collapses into one unknown token (such as a hex dump with no spaces or punctuation), or if it is almost all whitespace or control characters. On Windows, indexing a 50 MiB text file with `bge-m3` now peaks at about 2.1 GB of committed memory instead of about 6.1 GB. Raising `max_text_file_size` still costs memory: a file being indexed is held as several copies of its text, and on Windows each extra byte of a text file cost about 9 more bytes of committed memory, so a 1 GiB text file would need about 9 GB more than a 50 MiB one (estimated from runs on 50 MiB and 128 MiB of English text; 1 GiB was not measured) (see the warning in `docs/configuration.md`) (kuriya 797).

### Security

- **rusqlite 0.39.0 → 0.41.1 so the bundled SQLite comes from libsqlite3-sys 0.37.0 → 0.39.1,
  for RUSTSEC-2026-0459** (a CVE in the C SQLite that libsqlite3-sys bundles). rusqlite 0.41
  changed `Connection::trace_v2` to take `&mut self` and a closure and to return a `Result`; only
  the tests that count the SQL statements a search issues call it, and they were updated to the
  new signature with their assertions unchanged.
- **openssl 0.10.77 → 0.10.82 (openssl-sys 0.9.113 → 0.9.118) for RUSTSEC-2026-0463,
  RUSTSEC-2026-0473, RUSTSEC-2026-0474, RUSTSEC-2026-0475, RUSTSEC-2026-0476, RUSTSEC-2026-0477,
  RUSTSEC-2026-0478 and RUSTSEC-2026-0479.** `Cargo.lock` only; openssl is reached on Linux
  through `native-tls`, which the model download's HTTP clients use.
- **rmcp and rmcp-macros 3.1.2 → 3.11.0 for RUSTSEC-2026-0457, RUSTSEC-2026-0461 and
  RUSTSEC-2026-0462.** `Cargo.lock` only. rmcp 3.11 deprecates the `ServerInfo` alias in favour
  of `ServerConfig` (the same type), so `get_info` now names `ServerConfig`.
- **quinn-udp 0.5.14 → 0.5.16 for RUSTSEC-2026-0538.** `Cargo.lock` only.
- `THIRD-PARTY-LICENSES.md` was regenerated with cargo-about 0.9.2 for the new versions
  (kuriya 913).

### Internal

- **The query loop in `groove tune`'s sweep walks `pre.queries` with `iter_mut().enumerate()` instead of an index.** Rust 1.100.0's clippy reports `clippy::needless_range_loop` on the old `for qi in 0..n_queries` loop, and CI installs `stable` unpinned, so the lint turned `-D warnings` into a failure on code nobody had touched. The loop still visits every query in order and writes the same diagnostics back to each one; no behaviour changed.

## [1.24.2] - 2026-11-09

### Fixed

- **Indexing with BGE-M3 uses about half the memory.** The FastEmbed batch for `bge-m3` is now 8 texts instead of 32, and groove hands FastEmbed one batch at a time instead of a document's whole chunk list, so the token-level outputs FastEmbed keeps until a call ends no longer pile up with the length of a document. Indexing a 100-chunk Markdown file with `groove index --model bge-m3 --force` peaked at about 2.4 GB of private bytes instead of about 5 GB on Windows, in about the same time. `bge-small-en-v1.5` keeps its batch of 256 (kuriya 671).
- **On Linux the watcher no longer drops real changes while it reads files.** The inotify backend reports every open, and every close after a write, as an access event, so the files the watcher itself read (for example, one per moved file while following a directory rename) came back as batches of nothing but access events. They filled the watcher's 64-batch queue while it was busy, and once it was full, batches carrying real writes were dropped with a `event channel full` warning. Access events change nothing in the index, so the watcher now drops them as they arrive and never queues a batch made only of them. Windows and macOS do not report reads, so they were not affected (kuriya 741).

### Internal

- The nightly `--include-ignored` run no longer picks up `a_second_name_would_drop_the_row_only_if_an_event_reached_the_watcher`, an `#[ignore]`d test of a known, by-design limit (no watcher event for a second name made outside the knowledge base) that had turned `ignored tests (ubuntu-latest)` red every night since 2026-10-28. A `KNOWN` skip list next to the big-model `SKIP` list applies on every leg (kuriya 569).

### Documentation

- **Keeping a knowledge base in git: ignore `.groove.db*`** ([usage.md](docs/usage.md)). The writer lock and holder files (`.groove.db.writer-lock`, `.groove.db.writer.json`) sit beside the database in the parent directory of `kb_path`, and a SQLite-only pattern such as `.groove.db-*` does not match them, so they showed up as untracked. The names stay as they are; they are fixed in [stability.md](docs/stability.md).

## [1.24.1] - 2026-11-06

### Changed

- **A rename that the indexer reads again reuses the stored vectors** (`groove index`, the MCP
  `rebuild_index` tool and the live watcher alike). Under the static context
  (`[contextual].enabled = true`), and for a rename into another parser in any mode, a file or
  directory renamed without changing its content is read again so that what the new path
  changes (the breadcrumb of a document with no title, which comes from the file name) is
  rewritten. That read used to embed every chunk again; it now matches each chunk's embedding
  input against the moved rows and embeds only the chunks whose input changed. A titled
  document keeps its breadcrumb, so renaming it, or the directory it is in, sends nothing to the
  embedding endpoint. `--force` still embeds every chunk. This replaces the feature-69 rule that
  a rename's forced re-read embeds every chunk (kuriya 608).
- **The watcher deletes a removed file's rows in one write transaction.** A remove event used
  to delete the path's own row, then the row an older version stored under its folded spelling,
  then everything under the path (`rel/`), each in a write transaction of its own, the last
  even for a plain file with nothing under it; while another process was writing the index, the
  event held the index's lock through the busy timeout once for each. When the path's own row is
  there and no directory is at the path, the three deletes now share one `BEGIN IMMEDIATE`, so
  such an event waits at most once, and rows under the name (left when the watcher missed a
  directory replaced by a file of the same name) still go with the file. A removed directory,
  which holds no row at its own path, and a file replaced by a directory are handled as before
  (kuriya 620).
- **The watcher reads a renamed directory's files once.** After following a directory rename
  file by file, the watcher scans the destination for files not indexed yet, and that scan used
  to read and hash every file there again, holding the embedder and the index for each, although
  the renames had just read them. A file whose rename settled its row is now left out of the
  scan's reads; one whose rename did not (a failure, a destination that could not be looked at),
  one that had no row at its old path (indexed as a new file, which may have been a skip) and
  any file the renames did not cover are read as before. The scan's line
  `a new directory arrived with N indexable files` counts only the files it reads, and is not
  printed when there are none (kuriya 609).

### Fixed

- **A rename into another parser no longer keeps columns only the old parser writes.** When a
  rename crossed parsers (`notes.rs` to `notes.txt`, say), a read of the moved row could find
  chunk text matching the old parser's rows and update only the document's metadata and hash,
  leaving, for example, a code chunk's line range on a plain-text chunk until `--force`. This
  happened on the watcher's read of a rename whose content also changed (a trailing newline
  dropped along with the rename), and on the further read of a rename whose file changed while
  the first read was reading it (`groove index` and the MCP `rebuild_index` tool before the run
  ends, and the watcher). Such a read now rewrites the row whole, as a same-content rename's
  read does, still reusing the stored vectors (kuriya 670).

### Security

- **calamine 0.37.0 → 0.38.0 for RUSTSEC-2026-0436.** calamine's compound file (CFB / OLE2)
  reader panicked on malformed input (a short directory entry) and allocated without bound on a
  crafted self-referential DIFAT chain, so a file of a few hundred bytes could drive it to
  multi-gigabyte allocations, and an allocation failure aborts the process. `.xlsx` reaches that
  reader: calamine checks every workbook for a password-protected compound file before it opens
  the zip, and the preflight lets bytes that are not a zip through. 0.38.0 still follows a
  sector chain with no length limit, so a 1,024-byte compound file whose FAT points a sector at
  itself grows one buffer until the allocation fails. A `.xlsx` that is not a zip, or that
  starts with the compound file magic, is now refused before calamine opens it, as encrypted
  when it holds an `EncryptedPackage` stream name and as damaged otherwise. For bytes that are not
  a zip this is the reason they got before; a file that starts with the magic but has a zip
  appended, which used to open as a workbook, is now refused too.
  The copy of calamine's sheet-to-part rules used to
  read a part shared by several sheets once follows 0.38.0, which names the workbook part after
  the package relationship instead of always `workbook.xml`. calamine 0.38.0 also reads cell
  styles while it opens a workbook and copies a format's font name and number format into every
  cell format that uses it, so a 2 KB workbook whose 4,096 cell formats share one 64 KiB font
  name made it allocate 256.7 MiB, and the same shape scales to an allocation failure. The
  decompression preflight now reads every entry whose name ends in `styles.xml` and skips the
  workbook, with the `zip-bomb guard` error, when the most that reading could allocate
  (the longest font name and number format times the number of cell formats, plus the tables
  themselves) exceeds `[index].max_decompressed_size`; a styles part that is not well-formed XML
  is skipped as damaged. Ordinary styles stay far below the default 50 MiB: 3,000 cell formats
  bound at about 1.5 MB. The same preflight bounds the other copy calamine makes while it opens
  a workbook, in 0.38.0 as in 0.37.0: every `<sheet>` gets a new string holding the path of the
  part its relationship names, so a workbook whose 4,096 sheets share one relationship with a
  64 KiB `Target` made it allocate about 256 MiB. Every entry is read for `<sheet>` and
  `<Relationship>` elements (the workbook part may have any name), and the workbook is skipped
  the same way when that bound exceeds `[index].max_decompressed_size`. calamine is pinned to
  0.38.0, since the bounds follow its internals. The rest of what calamine allocates while it
  opens a workbook (shared strings, defined names, the relationship table, the XML reader's
  stack of open element names) is not bounded by these checks: it grows with the input and can
  reach a constant multiple of `max_decompressed_size` (about 5 to 12 times by estimate) (kuriya
  706).

### Internal

- `indexer.rs` is split into submodules under `indexer/`: `reuse` (vector reuse, the table-row
  decision, the one-time re-read passes), `single_file` (one file's indexing and the watcher's
  entry points), `rename`, and the unit tests in `tests`. A move only: every path under
  `crate::indexer` stays as it was through re-exports (AX-40, kuriya 625).
- Nightly now measures the benches instead of only running each body once: a new `bench` job
  (ubuntu) runs every bench target with short criterion settings and writes the times and each
  bench's checked counts to the job summary, keeping `target/criterion` as an artifact. Three
  new bench targets: `ooxml_parse` (`docx_parse/1000_tables`, `pptx_parse/500_slides`),
  `reindex_large_doc` (`reindex_one_section_of_large_doc`, which checks one chunk embedded and
  the rest reused) and `watcher_dir_rename` (`5000_rows`, the running watcher following a
  directory rename, which checks nothing is sent to the embedder). `Embedder::stub_for_tests`
  and `Embedder::texts_embedded` are public under the `test-helpers` feature for them (AX-19,
  kuriya 615).
- The chunk counts of a document that a run updated (the `this run: N embedded, M reused` part
  of the `Done in` line, `chunks_embedded` / `chunks_reused` in the `rebuild_index` reply, and
  the watcher's `reindexed ... (N chunks, M reused)` line) come from that document's own reuse
  plan, handed back through a crate-internal path, instead of the difference of the embedder's
  run-wide input counter across the call. The public `SingleResult` and `Reindexed` are unchanged
  (kuriya 621).
- New tests in `tests/index_chunk_reuse_columns.rs`: a chunk whose stored vector is reused is
  written with the new parse's line range and `.docx` table rows (kuriya 613); and
  lowering `[embedding] max_input_chars` keeps the vectors computed from the longer inputs, on
  an edit and on a rename, pinned as the current, documented limitation rather than a rule
  (kuriya 614).
- New watcher tests: a directory renamed so that only the case of its name changes (`Docs/` to
  `docs/`) leaves every row under the new spelling, end to end in
  `tests/watcher_case_only_dir_rename.rs` and for the directory-rename steps in a unit test
  (kuriya 610); a control test pins that notify-debouncer-full drops a file's `Remove` when its
  parent directory's `Remove` follows in the same window, so an upgrade that changes it shows up
  (kuriya 611); and the two debouncer tests of the macOS stale-create filter get versions that
  drain until a sentinel event comes out under a generous deadline instead of for a fixed
  800 ms (kuriya 612).
- New property tests: the vector-reuse plan of a changed document (each chunk takes the first
  stored row with its input or a slot of its own to embed, and the counts add up); the
  directory-prefix listing and delete of the index against a `starts_with("dir/")` oracle, over
  paths built around the bytes next to `/` (`.`, `0`), `_`, `%`, `-` and a multibyte character;
  the `.docx` fold of headings with no body into the next section's body, with its table-row
  spans moved by the bytes put before it; and the steps of a watched directory rename, which
  match a single file's rename decision one by one. A watcher test pins that removing a
  directory named like a file (`notes.md/`), reported as `Folder` or, as Windows reports it,
  `Any`, drops the rows under it and keeps the file beside it. `CONTRIBUTING.md` says that a
  run narrowed with `--lib`, `--tests` or `--test` does not build the grammar fixtures the
  `grammar_plugin_cli` tests open, so a split run builds them first with
  `cargo build --examples -p grooveseek` (audit AX-42, kuriya 627).
- New integration tests: a full `groove index` after a directory is renamed and created again
  under its old name keeps the files under both names and drops every row the disk no longer
  backs, one by the rename and one by the prune (`tests/index_dir_rename_source_recreated.rs`);
  the MCP `rebuild_index` tool over a real `groove serve` is refused, plain or forced, while
  another process holds the writer lease, with nothing sent to the endpoint and no row changed,
  per call on a `--no-watch` server and for the life of a server that started as a reader
  (`tests/mcp_rebuild_index_refusal.rs`); and through the same tool a reordered document reuses
  all four stored vectors and sends nothing, while `force` embeds every chunk and reuses none
  (`tests/index_chunk_vector_reuse.rs`). The shared spawn helper gains a variant that does not
  wait for the watcher to arm, for a server that starts as a reader (audit AX-42, kuriya 627).
- The macOS watcher's known limit (a directory renamed and created again before the event
  arrives leaves the old rows until the next full index) is pinned from its far end: with a live
  watcher, on every platform, the next full `groove index` leaves exactly the rows the disk
  backs, whatever the watcher wrote (`tests/watcher_dir_rename_recreated_full_index.rs`). A new
  CI job, `tokio-floor`, pins tokio in the lock to the `1.52.1` floor the workspace declares
  and checks the workspace against it on Linux and Windows, so the floor stays true after the
  lock moves on; the
  command block in `AGENTS.md` / `CONTRIBUTING.md` lists it. A manual nightly run with the new
  `watcher_repeat` input (1 to 50) runs the watcher end-to-end tests that many times on macOS
  and tallies the failures per test, skipping the rest of the nightly; the scheduled run is
  unchanged (audit AX-42, kuriya 627).
- New property tests run generated `.docx` and `.pptx` files through their parsers, both the
  index and the read entry, and check every chunk's table-row spans: present on every chunk
  (`Some([])` where there is no row), each slicing the content on char boundaries to a text
  that does not end in a newline, read in order exactly the lines the rows were written as
  (line breaks and tabs in a cell written as the `<w:br/>` / `<w:tab/>` / `<a:br/>` elements
  the applications write, and as raw characters in the text; padded or empty paragraphs; rows
  that write nothing; blank or padded paragraphs and titles around tables, and tables at the
  start or end of a section or slide), tables numbered per chunk by first appearance from 0,
  and no span in a slide's notes, which are read. New `groove-tray` tests point the status
  poll's fetch at a stand-in daemon on loopback: a status answer is read, a partial one takes
  the defaults, a failure status fails with the status whatever the body, a body that is not
  a status fails to decode, a daemon that closes the connection without answering is a
  transport failure, and one that never answers fails on the client's timeout, no sooner than
  it and at most 2 seconds after; that timeout, now a named constant, is pinned shorter than
  the polling interval (audit AX-42, kuriya 627).
- A new retrieval check, `tests/eval_docx_japanese_rules.rs` (`#[ignore]`, `bge-m3`), indexes
  a Japanese `.docx` of work rules, chapters with no body of their own each followed directly
  by its articles, among unrelated Japanese Markdown notes. A query paraphrasing an article's
  body ranks that article first, including two that share no three-character run with the
  rules (so only the vector side can find them, kept so by a model-free test in the same file),
  and no empty chapter excerpt reaches the top five, neither for those queries nor for queries
  no article answers; with the fold of empty headings (1.17.0) undone, the chapters come back as
  empty excerpts at ranks two to five. The nightly runs it on the Linux leg only, like the other
  BGE-M3 tests. `tests/common/temp.rs`'s `TempKbLayout` gains `write_bytes` (audit AX-20,
  kuriya 616).
- `notify` and `notify-debouncer-full` are pinned to exactly `8.2.0` and `0.6.0`, and the event
  types they share, `notify-types`, to `2.1.0` (declared for the pin alone), the versions the
  lock already resolved, so no resolved version in `Cargo.lock` moves. The macOS stale-create
  filter in front of the debouncer relies on the order in which that notify turns an FSEvents
  record into events and on that debouncer dropping a path's queue on a `Remove`; a semver bump
  could change either without a manifest edit. Raising them is now a deliberate edit, after the filter's premise is
  checked again on macOS (audit AX-39, kuriya 624).

## [1.24.0] - 2026-11-02

### Added

- Library: `IndexResult::skipped_files` lists every file counted in `skipped`, one entry per path
  in path order, each a `SkippedFile { path, reason }`; its length always equals `skipped`, for a
  completed run and a cancelled one. The reason is a `SkipReason` (`kind()` gives a stable
  snake_case name, `limit_key()` the `[index]` key that would admit the file), with `LimitKey` and
  `ReadFailure` for its details; the three enums are `#[non_exhaustive]`, so a downstream `match`
  needs a wildcard arm. `reindex_single_file_explained` returns `Reindexed { result, reason }`,
  the single-file reindex with the same reason. `IndexResult` now derives `Clone`. See
  [ADR-0032](docs/decisions/0032-report-why-each-file-was-not-indexed.md) (kuriya #660).
- MCP: the `rebuild_index` reply carries `skipped_files`, the first 50 entries of that list in
  path order, each with `path`, `reason` (the `kind()` name) and the flat detail keys its reason
  has (`size` / `limit` / `limit_key` / `seconds` / `http_status` / `cause` / `directory`), and
  `skipped_files_omitted`, how many more there were. Both keys are present even when nothing was
  skipped, in a plain reply and in one that carries an `error`, but not in a `Rebuild failed`
  reply. New `reason` values may be added, and a file reported with a generic value
  (`corrupt_or_unsupported` / `no_text`) may move to a more specific one; treat an unknown value
  as a generic failure. See [docs/mcp-tools.md](docs/mcp-tools.md) and
  [ADR-0032](docs/decisions/0032-report-why-each-file-was-not-indexed.md) (kuriya #660).
  <!-- via: grooveseek/src/server.rs `const SKIPPED_FILES_IN_REPLY: usize = 50` -->

### Changed

- **Windows service: what changes when you upgrade** (kuriya #650; the full entry is under
  Fixed below). Linux and macOS are unchanged.
  - **`groove service uninstall` can now fail (exit 1) without `--purge`.** When the server the
    service recorded is running and cannot be stopped, the uninstall fails, naming its pid and
    how to stop it (`taskkill /PID <pid>`, or `taskkill /F /PID <pid>`); the service unit has
    already been removed by then. It used to exit 0 and leave the server running. A server
    started by an earlier release has no record: it is not stopped, a warning says so, and the
    uninstall still exits 0, so stop that server by hand.
  - **`groove service install --force` stops the server the previous install started** before it
    re-registers the task. When that server is running and cannot be stopped, the install fails
    and nothing is re-registered (`groove.toml` has already been rewritten); stop the pid it names
    and run the same command again. A server started by an earlier release has no record and is
    not stopped: unless `--no-auto-start` is given, the install warns that a server still
    running on the bind address leaves the new one unable to bind it.
  - **The tray's startup shortcut passes the service's config home (`--config-home`, a new
    `groove-tray` flag)**, so the tray finds `groove.toml` and the server record of a service
    installed under `GROOVE_CONFIG_HOME`. A shortcut made by an earlier release does not pass it
    and keeps looking in the default place until the shortcut is made again, with
    `groove service tray-install --force` or `groove service install --force --with-tray` (an
    existing shortcut is not overwritten without `--force`).
- **`skipped` counts hard links and names the index cannot hold** (the `groove index` `Done in`
  line and the MCP `rebuild_index` reply). Both were already "present on disk but not indexed" but
  only produced a warning
  ([ADR-0032](docs/decisions/0032-report-why-each-file-was-not-indexed.md)). In short:
  - A run in which an indexed document became a hard link counts it under both `deleted` and
    `skipped`: its row is removed, and the file was not read.
  - **The `not indexed` count at the end of the `Done in` line is now part of `skipped`
    (v1.24.0+)**, not added to it; the wording of the line is unchanged.
  - A directory left out for its name counts as one, whether or not it held a file the index
    would have read.
  - Separate files whose non-UTF-8 names have the same lossy spelling count once, as one path, in
    `skipped` and in the `not indexed` count (`IndexResult::unspellable`).

### Fixed

- **`groove service uninstall --purge --yes` deletes the `.groove.db-wal` / `.groove.db-shm`
  beside the index database.** It removed `.groove.db` alone, so the WAL, which holds committed
  pages not yet checkpointed into the database, stayed on disk with part of the index; and when
  `.groove.db` itself was already gone, the sidecars were not looked at. The three files are now
  removed `-shm` first and the database last, so a file that will not go leaves the database whole.
  Every file is named on stderr as removed or left in place, and the purge goes on to the config
  home as before. `.groove.db.writer-lock`, `.groove.db.writer.json` and `.groove.db.replace-lock`
  are kept and named when present: they hold no index content, and the writer lock is never
  deleted ([ADR-0031](docs/decisions/0031-one-writer-per-index-by-an-os-lock.md)) (kuriya #645).
  A leftover `.groove.db.writer.json.tmp-<pid>` is named too. When `.groove.db` is a symlink, the
  purge now removes the file it points to with the `-wal` / `-shm` beside it, then the link; it
  used to remove the link alone and say the database was removed. A relative `kb_path` is read
  against the config home, as the server reads it, not against the directory `uninstall` runs
  in. When the database cannot be located (a `kb_path` that is a filesystem root, or a
  `groove.toml` that is there but cannot be read), the purge used to skip the database without a
  word and then delete the config home, the only record of where the database was; it now
  deletes nothing more and fails, naming the reason, the config home and its `groove.toml`, and
  saying to fix `groove.toml` and run it again or delete the database and the config home by hand.
  A config home with no `groove.toml` at all names no database, so it is removed alone with a
  warning. `groove.toml` is read the
  way the server reads its `--config`: over the 1 MiB config limit, or not a regular file (a named
  pipe or a device in its place), it is not read and counts as a config that cannot be read.
  The purge now holds the index's writer lock from before it lists the files until the config
  home is gone, waiting up to 10 seconds for a server the backend has told to stop (Windows'
  `schtasks /End` does not wait for it to exit); a process still holding the lock after that
  leaves the database and the config home in place, and the command fails naming that process's
  pid and role as `.groove.db.writer.json` records them (when it can be read; the record can be
  stale, so the pid may be an earlier holder's, reused since) and saying to confirm the pid is
  groove first (`tasklist /FI "PID eq <pid>"` on Windows, `ps -p <pid>` on Linux / macOS),
  stop it only if it is (`taskkill /PID <pid>`, `kill <pid>`), and run it again. A lock file that cannot be created or opened at all (permissions, a
  read-only or network filesystem) has no holder to wait for: the purge warns and deletes without
  the lock, as before. It used to delete while such a server could still put a `-wal`
  back, then delete the config home that named it. The files removed are named from the database
  path resolved once, the directory symlinks and junctions above it included, so a directory link
  repointed during the purge no longer moves the removal to another database, and a `.groove.db`
  symlink repointed meanwhile is left in place with a warning.
- **`groove service uninstall` stops the running server on Windows.** The scheduled task's
  Action is `groove-svc.exe`, which starts `groove.exe serve` detached and exits, so the task
  is always `Ready` and `schtasks /End` stopped nothing: the server kept running after
  `uninstall`, and `uninstall --purge --yes` waited out its 10 seconds for the writer lock every
  time, then refused and kept the database and the config home. `groove-svc` now records the
  server it starts, its pid and the creation time the OS gave that process, in
  `serve-pid.json` in the service's config home (written to a temporary file and renamed), and
  uninstall, with or without `--purge`, stops that process: only when the pid is still
  `groove.exe` with exactly the recorded creation time, so a pid reused since, even by another
  groove, is left alone. It waits up to 10 seconds for the server to exit; with `--purge`, the
  wait of up to 10 seconds for the writer lock follows, so about 20 seconds at most. The
  index's writer lock is not used to find the server: when another server on the same knowledge
  base (such as a client's stdio server) took the lock first, the service's server holds none,
  and the holder is not the service's. A server that was started before this record existed
  (by an older `groove-svc`, or by an Action that runs `groove.exe` itself) is not stopped: the
  uninstall warns, names the lock's holder as a lead when there is one, and without `--purge`
  still exits 0; `--purge` then waits for the lock and refuses as before. A recorded server that
  is running but cannot be stopped makes the uninstall fail, with or without `--purge` (which
  then deletes nothing), naming its pid and how to stop it. `groove-svc` removes the previous
  record before it starts the server, and a server whose record it then cannot write is
  stopped again and the start fails (in the task history): no server is left running out of the
  record, and uninstall finds no record (a warning) rather than an old one read as "that server
  has exited". To find that record, uninstall, `install --force` and the service's stop use the
  config home the registered task names (the `--config <config home>\groove.toml` of its
  Action, read before the task is removed) rather than whatever `GROOVE_CONFIG_HOME` is now,
  say on stderr when the two differ, and fall back to `GROOVE_CONFIG_HOME` or the default when
  the task is gone or names none; a wrong value there stops nothing, since the stop checks the
  process. What `--purge` deletes is never taken from the task: only the config home this shell
  resolves (`GROOVE_CONFIG_HOME` or the default), and when the task names a different one (or
  the shell resolves none) the purge is refused before anything is touched — the task, its
  server and every file stay — with both paths and the `GROOVE_CONFIG_HOME` that makes them
  agree. A start of the task
  while the recorded server runs (a manual `/Run`, the next logon, the tray's Start) spawns
  nothing and keeps the record, instead of starting a second server that fails to bind and
  taking the running one out of the record; the check, the spawn and the record, and every
  read-then-stop of the record, are serialized per config home by a lock file,
  `serve-pid.lock`, beside it. `service install
  --force` stops the server the previous install started before it re-registers and starts
  the task, so the new server does not meet the old one on the port; one that is running and
  cannot be stopped fails the install before anything is re-registered. The refusals also give
  `taskkill /F /PID <pid>`: a server started without a console is refused by
  `taskkill /PID <pid>` alone ("can only be terminated forcefully").
  Removing a task that is already gone no longer prints schtasks'
  `ERROR: The system cannot find the file specified.` twice; a `/Delete` that fails while
  the task stays registered is now an error instead of "Removed service unit", and one whose
  task cannot be checked afterwards is a warning. The tray's Stop
  uses the same record first, with the same check, and falls back to the status endpoint's pid
  as before; the tray's startup shortcut now passes the service's config home
  (`--config-home`), so the tray finds `groove.toml` and the record for a service installed
  under `GROOVE_CONFIG_HOME` too (an existing shortcut keeps the default place until
  `tray-install --force` or `install --force --with-tray` is run again); its process handling moved to a new internal crate, `groove-winproc`, which
  `groove` and `groove-svc` share. Linux and macOS are unchanged (kuriya #650).

### Internal

- New workspace member `crates/groove-winproc` (`publish = false`, no binary and no release asset
  of its own), shared by `groove`, `groove-svc` and `groove-tray` for the server record and the
  checked process stop above (kuriya #650).
- Parsers carry a typed cause (`parser::Unindexable` / `ParseCause`) inside the errors they
  return, without changing the error text; the indexer reads it for the reasons in
  `skipped_files` (kuriya #660).

### Documentation

- **`groove service` flags explain themselves, and pages that had fallen behind the code are
  corrected.** `groove service install --help` (and `uninstall` / `tray-install`) now describes
  `--kb-path`, `--bind`, `--no-auto-start`, `--force`, `--i-know`, `--purge` and `--yes`, and
  `docs/usage.md` says what `--no-auto-start` and `service install --force` do. `docs/ARCHITECTURE.md`
  covers chunk-vector reuse, the once-per-format re-read, the embedder's counters and the
  `code_chunk_policy` key; `CONTRIBUTING.md` counts the binary's test modules and the nightly legs
  as they are and lists the source files it had missed. Smaller fixes: the docs badge names the real
  host, two Japanese ADR paragraphs no longer start with `#`, and some lines are rewrapped (kuriya
  #617, #618, #619, #622, #623, #628).

## [1.23.0] - 2026-10-31

### Changed

- **The release build for Apple Silicon (`aarch64-apple-darwin`) runs on `macos-26`.** It ran on
  cargo-dist's default `macos-14`, which GitHub retires on 2026-11-02
  ([actions/runner-images#13518](https://github.com/actions/runner-images/issues/13518)); its
  scheduled brownouts already cancelled the v1.22.0 release run. Set in
  `[dist.github-custom-runners]` of `dist-workspace.toml`; the other targets keep their runners.

### Fixed

- **An `.xlsx` whose sheets share one worksheet part is read once.** calamine re-inflates the
  part for every `<sheet>` that names it, through the same `r:id`, another `r:id` with the same
  `Target`, or another spelling of the path, so a 4 KB workbook listing one sheet 200 times was
  extracted 200 times over (200 chunks of the same text). Sheets with different names on one
  part now make one chunk whose heading lists their names in workbook order
  (`Sheet: Alpha, Beta`), so every name still finds the text. The names in a heading are capped
  at 200 bytes, a single sheet's name included: a longer name is cut on a character boundary
  and ends in `...`, and names that do not fit are counted as `, and N more`. A sheet that
  repeats an earlier sheet's name is skipped (calamine can only open the first of them). One
  warning line counts both.
- **The 1 MiB per-sheet cap of `.xlsx` is checked per cell, not per row.** One row whose cells
  all reference the same long shared string grew past the cap without bound, because the cap
  was only checked between rows. The cell that crosses the cap is kept whole, then the sheet
  stops.

### Security

- **`.xlsx` text extraction is bounded per document.** The text a workbook yields is not
  proportional to its size: shared strings can be referenced from any number of cells and
  sheets. A workbook now yields at most `[index].max_decompressed_size` of text when it is
  indexed (50 MiB by default), counted as the stored headings (`Sheet: ...`), the chunk bodies
  and the blank lines between bodies in the document's raw content, and stops after 120 s, the
  same bounds as PDF; past either it is skipped with a `decompression-bomb guard` error.
  `get_document` and `resources/read` apply the same bounds with the built-in 50 MiB, whatever
  the key says, as they already do for PDF. The clock is read while the decompression
  preflight inflates each entry, while the sheets are resolved to their parts, between the
  steps that open the workbook, at every cell and at every sheet boundary. Opening the zip archive, calamine
  opening the workbook, reading the title from `docProps/core.xml` and reading a single cell
  cannot be interrupted; that work is bounded by the decompression budget instead. With
  `max_decompressed_size = "unlimited"`, which lifts that budget, nothing bounds those steps:
  the 120 s does not reach inside them.
- **An `.xlsx` that declares more shared strings than it can hold no longer aborts the
  process.** calamine reserves the `uniqueCount` of `xl/sharedStrings.xml` before reading a
  string ([tafia/calamine#684](https://github.com/tafia/calamine/issues/684)), so a workbook of
  under 2 KB declaring 100,000,000,000 failed a multi-terabyte allocation. The decompression
  preflight now refuses any `uniqueCount` above a fifth of the inflated size of the zip entry
  it is written in (a shared string takes at least 5 bytes), before calamine opens the
  workbook. The limit follows the file, not `[index].max_decompressed_size`, so raising the
  key (or setting it to `"unlimited"`) does not raise it, and a form feed around the `=` does
  not hide the attribute.

## [1.22.0] - 2026-10-31

### Added

- `groove index --wait <SECONDS>`, and exit code 3 for `groove index`.
- **`writer_notice`** on MCP `search` (successful replies only) and on every `rebuild_index`
  reply, and a `writer` object in `/api/admin/status`, while the server is not keeping the index
  current: it is a reader, its watcher cannot register a watch, or its watcher stopped. The
  `search` and `rebuild_index` tool descriptions name the field. `groove search --format json`
  does not carry it. See [docs/mcp-tools.md](docs/mcp-tools.md).
- Library: a new public module `writer_lease` holds the lock: `WriterLease` (`try_acquire`,
  `acquire_with_wait`, `set_role`, `touch_heartbeat`, `read_holder`, the accessors `role`,
  `acquired_at`, `db_path` and `resolved_path`, and the path helpers `lock_path_for`,
  `info_path_for` and `resolved_db_path`), `Role` (`as_str`),
  `HolderInfo` (`heartbeat_fresh`, `keeps_current`), `LeaseError`, `HolderRelation`,
  `HEARTBEAT_FRESH`, and the functions `db_path_utf8`, `holder_relation`, `index_busy_message` and
  `index_waiting_line`. `Database` gains `open_read_only`, `open_writer`,
  `open_or_replace_corrupt_with`, `write_once_under_lease` and `verify_embedding_meta_or_record`,
  and `db` exports `OneTimeWrite` and `OneTimeWriteBusy` (the error a read-only command's one-time
  write returns while another process holds the lock). `LeaseError` is `#[non_exhaustive]`, so a
  downstream `match` on it needs a wildcard arm.
- Library: new public fields on existing public structs: `server::KbServerShared::writer`,
  `watcher::WatcherState::watch_status` / `watch_backoff` / `batch_probe`, and
  `transport::http::AdminStatus::writer`. None of these three structs implements `Default`, so
  code that builds one with a struct literal stops compiling, and there is no
  `..Default::default()` to fall back on; `run_watch_loop` keeps its signature. New public items:
  `server::{WriterSlot, WriterStatus, Claimant, ClaimGuard, ReaderReason, WatchErrorCause,
  WatchStatusFn}`, `KbServerShared::for_test_with_writer` (under the `test-helpers` feature),
  `watcher::{WatchBatchProbe, run_watch_loop_until}` and `WatcherState::DEFAULT_WATCH_BACKOFF`.
  `Claimant`, `ReaderReason`, `WatchErrorCause` and `WriterStatus` are `#[non_exhaustive]`.
- Library: `IndexResult` gains the fields `kept_changed` and `renames_skipped`. It derives
  `Default`, so a literal that ends in `..Default::default()` keeps compiling; one that names every
  field needs the two new ones. New public items: `db::{PathIdHash, CasDelete, CheckedRenames}` and
  `Database::{all_path_ids_hashes, delete_documents_if_unchanged, rename_documents_checked}`.
  `PathIdHash` is a type alias for the map `all_path_ids_hashes` returns. `CasDelete` and
  `CheckedRenames` are `#[non_exhaustive]`, so code outside the crate cannot build them with a
  struct literal.

### Changed

- **Only one groove process writes an index at a time** (kuriya #259,
  [ADR-0031](docs/decisions/0031-one-writer-per-index-by-an-os-lock.md)). A `groove serve` whose
  watcher is on, a `groove index` run and an MCP `rebuild_index` call each take an
  operating-system lock on `.groove.db.writer-lock` beside the database before they touch the
  database or the embedding model. A second `groove index` on the same index stops with exit
  code 3 and names the holder (from `.groove.db.writer.json`, which can be stale) instead of
  writing beside it; `--wait <SECONDS>` waits for the holder first. An MCP `rebuild_index` call
  that cannot take the lock does not wait: it is refused before it touches the embedder or the
  database, naming the holder ([docs/mcp-tools.md](docs/mcp-tools.md)). A database path that is
  not valid UTF-8 is refused with exit code 1 before the lock is taken, where earlier versions
  opened a differently spelled file; the read-only commands below and `groove serve` refuse it at
  start too.
- **`groove index` beside a watching `groove serve` now exits 3**, where it used to run alongside
  it. The server takes the lock before its model download, so this holds during a first download
  too. Call the server's `rebuild_index` instead, or stop the server first. A `--no-watch` server
  takes the lock only during a `rebuild_index` call, so a timer-driven `groove index` (the
  `nas-shared` recipe) keeps working and exits 3 only when it overlaps one.
- **A Claude Code PostToolUse hook that runs `groove index` on every edit**
  ([docs/clients.md](docs/clients.md#keeping-the-index-fresh-via-posttooluse-hook),
  `grooveseek/examples/hooks/`) exits 3 on every edit beside a watching server. The watcher
  already picks those edits up; drop the hook in that setup and use it only with `--no-watch`.
  The bundled `rebuild-on-edit.sh` waits up to `GROOVE_INDEX_WAIT` seconds (default 30) for
  another writer and returns 3 when the wait runs out, so beside a watching server it would stall
  every edit for that long.
- **A `groove serve` with its watcher on that starts while another process holds the lock is a
  reader** (a second server, or a first one started during a one-off `groove index`). It answers searches but does not
  update the index and refuses `rebuild_index`, and it stays a reader until it is restarted, even
  after the writer exits: changes made meanwhile are not reflected, a deleted file keeps showing
  up in search, and changes made before the restart wait for a rebuild after it. It warns once on
  stderr and says so in `writer_notice` and `writer.reader_notice` every time. This is the case
  for several Claude Code sessions on one knowledge base: only the first session's server writes
  ([docs/clients.md](docs/clients.md#several-sessions-on-one-knowledge-base)).
- **A writing server rewrites `heartbeat_at` and `watching` in `.groove.db.writer.json` every 5
  seconds**; a reader's notice treats a heartbeat older than 15 seconds as a holder that has
  probably exited (the tray's Stop and Restart and systemd's SIGTERM leave the file behind). These
  are for display only. At a clean shutdown (Ctrl-C on HTTP, stdin closing on stdio) a server no
  longer aborts its watcher: the running batch finishes, the connection goes back to read-only,
  then the lock is released; batches queued behind it are dropped as before. SIGTERM and the
  tray's Stop and Restart still end the process, mid-batch included.
- **Read-only commands open the index read-only.** `status`, `search`, `graph`, `doctor`, `eval`
  and `tune` open the database with `PRAGMA query_only`. When an index still needs a schema upgrade
  or its embedding model recorded, they take the lock for that one write; if another process holds
  it, they stop and name it instead of writing beside it.
- Building from source needs Rust 1.89 or later.

### Fixed

- **A `groove index` or MCP `rebuild_index` run that overlaps a writer that does not take the lock
  no longer deletes what that writer changed** (kuriya #259,
  [ADR-0031](docs/decisions/0031-one-writer-per-index-by-an-os-lock.md)). Such a writer is an
  older groove binary or a program that opens the database through the library's
  `Database::open`. The prune now keeps a row that writer changed during the run, where it used to
  delete it even though its file was still on disk; the next run judges the row again. Rename
  detection skips a pair whose old row that writer changed, or whose new path it wrote, and the
  run goes on, where the run used to fail; the new path is indexed as an ordinary file. The run
  prints the two numbers on stderr in `note: kept <N> row(s) ...` and
  `note: skipped <N> rename(s) ...` lines (also under `--quiet`), and `rebuild_index` returns them
  as `kept_changed` and `renames_skipped`. A write that reads before it writes is now opened as
  `BEGIN IMMEDIATE`, so it waits for another writer instead of failing at once with
  `database is locked`. The run's other look-then-write steps are still not protected against such
  a writer, and neither is a forced run (`groove index --force`, or `rebuild_index` with
  `force: true`): it clears the index first and rebuilds it from the files on disk, so a row that
  writer committed before the reset is replaced by what the run reads, not kept. A row the prune
  keeps is marked to be parsed again when the run is forced or a one-time migration is pending, and
  after a run that kept any row, the next run repeats the frontmatter and declared-field passes.
- **The live watcher no longer drops the row of a file that is back at the old name of a rename**
  (kuriya #259). When it handles a rename, the watcher now looks at the old name while it holds the
  index, as it does for a deletion, before it drops the row there: the old name of a file renamed
  to a name the index does not take (into an excluded directory, or to an extension no parser
  reads), the documents listed under a renamed directory that the rename did not move, and a row
  stored at the directory's own old name. A file the index takes back there by then (written again
  under the old name, or in a directory made again where the renamed one stood) keeps its row and
  is re-read in place, so its unchanged chunks keep their stored vectors. Where the rename
  has already moved the row to the new name there is no row to look at under the old path, and a
  file written there again is indexed by its own event. A look that cannot tell (access denied, an
  I/O error) keeps the row and says why on stderr, as for a deletion.

### Security

- **`pulldown-cmark` was updated 0.13.3 → 0.13.6 to clear RUSTSEC-2026-0414** (the number of
  events can grow exponentially with the input when `ENABLE_WIKILINKS` is set). It is a direct
  dependency of `grooveseek`, but the library and the `groove` binary do not call it: the Markdown
  parser splits on heading prefixes and does not run `pulldown-cmark`. Only the integration tests
  that check the docs parse with it, and none of them sets `ENABLE_WIKILINKS`. `Cargo.lock` and
  `THIRD-PARTY-LICENSES.md` changed; no other crate moved.

## [1.21.5] - 2026-10-28

### Fixed

- **The live watcher drops the row of a document whose path now holds a link**, as
  `groove index` does: a file removed and made again as a hard link, a write to a path that is
  now a hard link, a directory that arrives with a link where a file was, a link renamed over an
  indexed file, and a rename onto a file that became a hard link before it was handled. Before,
  the watcher refused to read the link but kept the old row, so `search` went on returning text
  the index would no longer read. Only the watcher's removal decides whether such a row goes, so
  every path agrees. This is tested on Linux and Windows; on macOS FSEvents can drop removals
  and renames, so run `groove index` if such a row lingers there. A file that only gains a second name elsewhere, and stays where it is,
  reaches the watcher as no event (seen on Windows and Linux); its row stays until the next
  `groove index` (kuriya #566, #569).
- **The watcher no longer reads a directory as a hard link.** On Linux and macOS every
  directory has a link count of two or more, so removing a document whose path was then a
  directory named like one (`notes.md/`) kept its row there and dropped it on Windows. The
  watcher now also reads a path once for both of its checks, so the two can no longer disagree
  about what is there (kuriya #550).
- **A document delete that fails partway no longer leaves the document half removed.** The
  five deletes behind it (vectors, full-text rows, fields, chunks, the document row) each
  committed on their own, so a failure at the chunks or the document row left a document that
  `search` could no longer find by its text or vectors. They now commit together, and inside a
  caller's transaction they join it as before (kuriya #551).

## [1.21.4] - 2026-10-28

### Fixed

- **Removing a directory and creating it again within one debounce window no longer drops the
  documents that are back on disk.** The live watcher deleted every document under a removed
  directory without looking at it; when the directory was there again by the time the removal
  was handled, its files were indexed from scratch, and when the new directory could not be
  scanned they stayed out of the index until the next `groove index`. The watcher now looks
  first: a directory that is gone (or is now a file, a link, or there only under another case)
  drops the documents under it as before; one that is there has each document under it checked
  as if its own deletion had been reported, so a file still there keeps its row and its
  vectors; one that cannot be looked at (access denied, an I/O error) keeps them and says why
  on stderr, so if it is in fact gone, its documents stay until the next event under it or a
  full `groove index`. A document whose stored name holds U+FFFD under a directory that is there
  again keeps its row as it is, also when its file is gone: a name that is not valid Unicode is
  stored with U+FFFD in its place, so the stored name cannot be told from a name that holds the
  character itself, and cannot be looked at; the next full `groove index` settles it. A file
  deleted and replaced by a symlink (a junction on Windows), on its own or under a directory
  that is there again, now has its row dropped, as `groove index` drops it, rather than keeping
  its old text searchable. (#401)

## [1.21.3] - 2026-10-27

### Fixed

- **The live watcher no longer drops a document when a deletion turns out to leave a file it
  cannot index or cannot look at.** When a file was deleted and written again (an editor that
  saves that way, a script that replaces the file), the watcher re-indexes it in place; if that
  re-index did not index the new file -- it was over a size cap, could not be read or parsed, the
  embedding endpoint refused it or was down -- the document was dropped, although `groove index`
  keeps it in the same case. And when the watcher could not tell whether a deleted path was still
  there (access denied, an I/O error), it dropped the document as well. Both now leave the
  document indexed with its previous text and say why on stderr, so the watcher and
  `groove index` agree; the file's next event or the next `groove index` run reads it again, and
  one that is in fact gone is removed once the watcher or `groove index` can see that. (#399)
- **A rename into another parser that fails partway is read again on the next run.** When
  `groove index`, MCP `rebuild_index` or the live watcher had moved a document to a name another
  parser reads (`.txt` to `.md`, say) and then failed after the move -- the embedding endpoint
  down or answering with a server error, a database error, or, in the watcher, a failed read at
  the new name -- the row stayed under the new name with the previous parser's chunks
  and the hash of the unchanged bytes, so every later `groove index` and watcher event took it
  as up to date and only `groove index --force` replaced it. Such a rename now marks the row to
  be read again before it moves it, so the next run or event reads it with the new parser, and
  the watcher tries once more while it still holds the index. (#398)

## [1.21.2] - 2026-10-26

### Fixed

- **The live watcher keeps a document's row only for what it finds on disk.** Several file
  operations left a row for a path that no longer held the document, searchable until the next
  full `groove index`: the old name of a file renamed on macOS (where the rename can arrive as two
  unpaired events), the old spelling after a case-only rename, both rows after renaming a file
  over another indexed file (the move ran into the destination's row and failed), and the row of
  a file replaced by a directory. Each created, modified or renamed-to path, and each directory
  that arrives, is now looked at again while the watcher holds the index: a path that is gone, is
  a directory, or is there only under another case of its name drops the row under the spelling
  the event named, and renaming a file over an indexed one replaces the destination's row. A look
  that fails with something other than "not found" (an access or I/O error) leaves the document
  indexed and says why on stderr, so a file that is still there is never dropped on a guess. For
  the same reason a rename whose destination cannot be checked no longer counts the destination
  as missing, which used to drop the moved document's row. (#395)
- **A document's stored hash is the hash of the bytes its chunks came from, and a file that
  changes while it is read is no longer dropped by a rename.** groove hashes a file when it scans
  it and reads it again to index it; the row took the scan's hash with the second read's chunks.
  A file that changed between the two reads and then went back to the bytes the scan saw kept the
  second read's chunks until a full `--force`, since the hashes matched. A rename into another
  parser (`.md` to `.txt`, say) whose second read caught the file mid-write dropped the document's
  row. In the live watcher, renaming an empty file over an indexed one kept the moved file's earlier
  content under the new path, and a rename whose destination could not be looked at moved the row
  into another parser without reading it, so the old parser's chunks stayed until `--force`. The
  row now takes the hash of the bytes it was indexed from; a cross-parser rename whose second read
  differs keeps the row and reads the file once more in the same watcher event or index run, as
  does a cross-parser rename whose destination cannot be looked at. When that read checks the bytes
  and the new parser cannot index them, the row is dropped, as a rename read at once drops it; only
  bytes that changed again, or a read that failed, leave the row marked to be read again on the
  next event or run. A watcher rename whose reindex wrote nothing
  reads the destination again, so moved content with nothing to index drops the row, as for a file
  emptied in place. The last point applies to renames the watcher handles only: the Rust
  library's `rename_single_file` still returns `RenamedButNotReindexed` and keeps the old content
  under the new path, as before, so this is not a change of that contract. (#396)

## [1.21.1] - 2026-10-25

### Fixed

- **A document an editor saves by deleting and rewriting it keeps its stored vectors in the live
  watcher.** Some editors (Claude Code's Edit tool among them) replace a file rather than write
  into it, which reaches the watcher as a removal followed by a creation of the same path. The
  watcher deindexed the document on the removal, so the reindex that followed had no stored vector
  to reuse and embedded every chunk again — on a large note, minutes of embedding for a one-section
  edit. A removal whose path holds an indexable file again by the time the watcher handles it now
  reindexes the document in place, so only the chunks whose embedding input changed are embedded;
  a file that is really gone is deindexed as before. The path is looked at again while the
  watcher holds the index, so a file that disappears in between is still deindexed, and a file
  that is there only under another case of the name (a case-only rename on Windows or macOS) is
  not kept under the old spelling. When the watcher cannot tell whether the file is there (the
  look fails with an access or I/O error), it deindexes the document as before, and likewise when
  the file written back is not indexed (an empty file or a frontmatter-only stub, a refused read,
  a failed reindex), so the deleted document's old chunks do not stay searchable. The watcher
  also drops a document that is written over in place with nothing to embed (an empty file or a
  frontmatter-only stub), which used to keep its old chunks searchable, and which is also what a
  delete-and-rewrite looks like on macOS, where the file system reports the two as one change.

## [1.21.0] - 2026-10-24

**Check these four changes before upgrading.** Each closes a security defect that could not be
fixed while keeping the old behaviour, so under the [stability policy](docs/stability.md#deprecation)
they land in a minor release and are called out here. Details are in the Security entries below.

- **A config that is not a regular file, or is over 1 MiB, is refused — wherever it comes from**
  (`--config`, the working directory, the git root or beside the binary). `groove --config <(...)`,
  or `--config /dev/stdin` fed from a pipe, now stops with
  `refusing to read the config: <path>: it is not a regular file` instead of reading it, because a
  pipe could hang startup. Write the config to a file and pass that path. A Windows service
  registered with `groove service install` starts `groove serve --config <its groove.toml>`, so
  that config is checked the same way when the service starts. The `groove service` subcommands
  (`install`, `status`, `uninstall`), which read that file themselves, and the tray, which reads
  its own settings, are unchanged.
- **A `groove.toml` found in the working directory or at the git root is refused when its
  directory cannot be resolved** (for example, a path component that can no longer be followed).
  Name the file with `--config` to use it.
- **Relative paths in a found `groove.toml` are resolved from the directory's real location.**
  `kb_path`, `fastembed_cache_dir`, `grammar_dir` and `[eval] golden` (and the database and files
  derived from `kb_path`) are taken from the directory with its links followed, not from the path
  groove found the file at, so `cd` through a symlink or junction into a project now finds the
  `kb_path` next to the project's real directory. On Windows those paths are now also spelled the
  way the filesystem stores them: a short (8.3) name such as `C:\PROGRA~1` appears as the long
  name (`C:\Program Files`), letter case follows the disk, and a directory the plain spelling would not name exactly (longer than
  `MAX_PATH`, or with a name ending in a dot or a space, or a reserved device name) keeps a `\\?\` prefix.
  This shows in the startup log and printed paths; the files themselves are the same. Relative
  paths in a config named with `--config` or placed beside the binary resolve as before (the
  first change above still applies to them).
- **The live watcher no longer indexes a path with a directory link anywhere below the knowledge
  base, and removes the rows it holds for such a path when it sees a change there.** This covers
  symlinks and, on Windows, junctions, and includes a link to another directory inside the
  knowledge base: a file there is now indexed only under its real path. This is the rule the full
  `groove index` already followed. The watcher does not sweep the index when it starts, so **run
  `groove index` once after upgrading** to drop rows an earlier version stored through such a link.

### Changed

- **Re-indexing a changed document re-embeds only the chunks whose text changed.** Chunks whose
  embedding input is unchanged keep their stored vectors, byte for byte; `groove index` reports
  `(this run: N embedded, M reused)` after its chunk count, MCP `rebuild_index` returns
  `chunks_embedded` / `chunks_reused`, and the watcher's reindex line names the reused chunks.
  `--force` still recomputes everything. A run in which the endpoint refused a file's input and
  every other changed document was served from stored vectors now exits 1 (MCP: an `error`), since
  the endpoint accepted nothing.

### Fixed

- **Moving a document without changing its bytes now moves its `category` and `topic` with it.**
  Under the default `context_mode = "off"` such a move — a file or a whole directory, seen by
  `groove index` or by the live watcher — rewrote only the path, so a search filtered on the new
  directory missed the document and one filtered on the old directory still found it, until
  `--force` or an edit. The category is now taken from the new path, and so is the topic unless the
  document's frontmatter sets one, which is kept. The frontmatter is read again from the bytes the
  move was recognised by, so a frontmatter topic that happens to equal the old directory's name is
  kept as well; nothing is re-embedded. When the watcher cannot read the moved file — it is over
  the size limit, the read fails, or the read is refused — only the category follows the new path:
  without the bytes a frontmatter topic cannot be told from the old directory's, so the topic is
  left as it was. Once the file can be read again, `--force` or an edit to it sets the topic from
  the new path; a plain `groove index` does not, since the bytes, and so the hash, are unchanged.
  A move to a different parser (`.md` to `.pdf`) is the exception when the file is over the size
  limit or the read is refused: the old chunks are not valid for the new parser, so the document is
  removed from the index instead (a failed read keeps it either way).
  When the watcher sees a move that also changed the file, the topic likewise stays as it was until
  the reindex that follows writes the new content. For a move within one parser (`.md` to `.md`),
  if that reindex writes nothing (the new content has nothing to index, or it cannot be read or
  parsed), the document keeps its previous content and the topic that went with it. A move to a
  different parser (`.md` to `.pdf`) cannot keep it, since the old chunks are not valid for the new
  parser: unless the reindex succeeds, the document is removed from the index.

### Security

- **`ctutils` was updated 0.4.2 → 0.4.5 to clear RUSTSEC-2026-0385** (non-constant-time mask
  generation and `u128` comparisons). It is transitive, reached through `digest` (via `hmac`,
  `sha1` and `sha2`) in `zip`, which reads `.docx` / `.xlsx` / `.pptx`. Only `Cargo.lock` changed.
- **A long heading over many sub-headings no longer multiplies the memory a Markdown or `.docx`
  parse takes.** Every chunk kept its own copy of each heading above it, at full length, and the
  breadcrumb `context` was cut to 200 characters only after that, so a single heading of a few
  megabytes over a thousand sub-headings took gigabytes to parse (a 2 MB heading over 1,000
  children peaked at 2,094 MB). Markdown is enabled by default. Headings above a chunk are now kept
  cut to the 200 characters the `context` can hold; chunks, headings and `context` are unchanged.
- **The live watcher no longer indexes files reached through a directory link inside the
  knowledge base.** On Linux the watcher asked notify to follow symlinks (notify's default), so a
  directory symlink in the knowledge base got watches on its target, and a file written there was
  indexed under the link's in-KB name and served back by `search`; a link to `/` could also use up
  `max_user_watches`. The full index never followed such links. The watcher now sets up its watches
  without following them, and before it reads a file for a create, a change or a rename it checks
  that no directory on the way to the file is a link, as the full index does, and that the file
  resolves inside the knowledge base, on every platform (on Windows a directory junction, which
  needs no privilege, reached the same read). A link to another directory inside the knowledge
  base is refused too, so a file is not indexed a second time under the link's name. A file
  reached through a link is skipped with a line on stderr. A document moved into such a link, or one whose directory was
  replaced by a link after it was indexed, is removed from the index, as the next full index
  would remove it.
- **The live watcher no longer walks into a directory that was replaced by a link.** When a new
  directory appears the watcher scans it once, and that scan followed the directory itself if it
  had become a symlink (or, on Windows, a directory junction, which needs no privilege) by the time
  the scan started, indexing files outside the knowledge base under in-KB names. Links below it
  were already skipped.
- **The `groove.toml` that commands load is read through a size limit, and an untrusted one
  through the checked read.** The config `groove` loads at startup (`--config`, the working
  directory, the git root or beside the binary) is now refused over 1 MiB instead of read whole,
  and refused when it is not a regular file (a named pipe would hang startup, `--config <(...)`
  included), wherever it is — including the config a Windows service passes to `groove serve
  --config`. The `groove service` subcommands (`install`, `status`, `uninstall`), which read that
  file themselves, and the tray, which reads its own settings, are unchanged. A `groove.toml` found in the working directory or at the git root outside every
  trusted config location is also refused when it is a hard link or, on Linux and macOS, a
  symlink, as the frontmatter schema and the golden file already were. Name a linked config with
  `--config` to use it. Whether a found config is trusted is decided once, before it
  is opened, and that one answer chooses how it is read, which file is opened (the one in the
  directory that was judged), whether the restrictions apply and what the startup log reports, so
  repointing a parent directory while the file is read can no longer make it count as trusted.
  Its relative paths (`kb_path`, `fastembed_cache_dir`, `grammar_dir`, `[eval] golden`) are
  resolved against that judged directory too, not against the path the file was found at, so a
  link repointed after the decision cannot move a trusted config's grammar plugins, model cache or
  knowledge base; the path as found only names the file in messages. A found config whose
  directory cannot be resolved is refused (name it with `--config` to use it). See
  [Config file discovery](docs/configuration.md#config-file-discovery).
- **CI runs with a read-only `GITHUB_TOKEN`.** `ci.yml` now declares `permissions: contents: read`
  at the top level instead of inheriting the repository default.

### Documentation

- **Pages and doc comments that had fallen behind the code are corrected.** The 1.20.4 heading
  carries the date its tag was created, 2026-10-22 rather than 2026-10-21. `docs/behavior.md` and
  `docs/clients.md` now say that a changed document is re-embedded chunk by chunk and that the
  watcher handles a deleted or renamed directory; `groove.toml.example` counts eight settings an
  untrusted config cannot set (the `[index]` size caps were missing from its list); and
  `max_text_file_size` is described as covering source code as well as `.md` / `.txt`. The
  `groove eval` descriptions in `docs/ARCHITECTURE.md` and `eval.rs` name `run_search_pipeline`
  (reranker, MMR, then the parent retriever), which is what it runs, not `search_hybrid`. The
  `search` tool has nineteen parameters, not seventeen, since v1.9.0: `docs/deployment-topologies.md`
  says so, and the places that quote seventeen for the `/api/search` removal now say it was
  seventeen then. 26 names that doc comments wrote as plain prose now link to the item (or were
  reworded or removed), and three orphaned lines above `GET_DOCUMENT_MAX_BYTES` are gone. No
  behaviour changes.

## [1.20.4] - 2026-10-22

### Fixed

- **On macOS the live watcher now drops the documents of a removed file or directory, and follows a
  directory rename.** FSEvents reports every flag a path has collected, so a deletion arrived as a
  stale "created" followed by "removed", and the debouncer discarded the pair as a file created and
  deleted within its window; a rename was lost the same way. Removed or renamed documents stayed
  searchable under their old paths until the next full index (the limitation noted in 1.20.3). The
  watcher now drops such stale events before the debouncer sees them. One case remains: a directory
  renamed and then created again under its old name before the watcher handles the event keeps its
  old rows until the next full index, because FSEvents does not say which end of a rename a path is.

### Security

- **`anyhow` was updated 1.0.102 → 1.0.103 to clear RUSTSEC-2026-0190 (informational, unsound:
  `Error::downcast_mut` on an error that had context added through `Error::context` violated borrow
  rules, which is undefined behavior).** `anyhow` is a direct dependency of `grooveseek` and
  `groove-tray`; neither calls `downcast_mut` (they use `downcast_ref` and `downcast` only). No other
  crate moved.

## [1.20.3] - 2026-10-21

### Fixed

- **The live watcher now follows a directory rename.** Renaming a directory left its documents
  searchable only under the old path, which could no longer be opened, and skipped files written
  into it just before the rename, until the next full index. On macOS the watcher's removal path
  currently leaves the rows of a removed or renamed directory in place until the next full index
  (the same holds for the directory removal fixed in 1.20.2); tracked separately.

### Security

- **`rustls-webpki` was updated 0.103.15 → 0.103.16, `webpki-roots` 1.0.7 → 1.0.10 and
  `webpki-root-certs` 1.0.7 → 1.0.10 to clear RUSTSEC-2026-0382 (`rustls-webpki`: certificate
  verification may accept distrusted intermediates), RUSTSEC-2026-0381 (`webpki-roots`) and
  RUSTSEC-2026-0383 (`webpki-root-certs`) (bundled roots allowed trust in distrusted emSign
  intermediates).** All three are transitive. `rustls-webpki` is reached through `rustls`, used by
  `reqwest` (the `openai-compatible` embedding client and `groove-tray`'s HTTP client) and by
  `ureq`, which `hf-hub` uses to fetch embedding models; `webpki-roots` is reached through that
  `ureq` — outbound HTTP clients only. `webpki-root-certs` is only a build dependency (the `ureq`
  that `ort-sys`'s build script uses to download ONNX Runtime) and a wasm32 / dev dependency of
  `rustls-platform-verifier`, so no shipped binary links it. No other crate moved.

### Internal

- **The embedder's in-crate HTTP mock no longer panics when the client closes (end of stream, or a
  reset or aborted connection) before the headers.** `a_transport_error_names_its_cause_without_the_url`
  failed in nightly run 38541146112 (windows-latest) and in local full runs while the product
  behaved correctly: under load, the test's 10 ms client timeout can fire after the connection is
  made but before the request is written, the mock's first read sees the close as end of stream,
  and its assertion panicked the mock thread. The mock thread now returns how its connection ended
  (answered, or closed by the client before the headers); any other read error still panics. New
  tests close a connection on purpose, and feed the reader a reset, an aborted connection and
  another error.

## [1.20.2] - 2026-10-20

### Fixed

- **The live watcher now deindexes the documents under a deleted directory.** When a directory's files were removed within one debounce window (`git rm -r`, a branch switch), only the directory's own removal reached groove, and its documents stayed searchable until the next full index.

## [1.20.1] - 2026-10-20

### Security

- **`zip` was updated 8.6.0 → 9.0.5 and `calamine` 0.36.0 → 0.37.0 to clear RUSTSEC-2026-0367,
  RUSTSEC-2026-0368 and RUSTSEC-2026-0369.** All three are about writing an archive out to disk
  with `ZipArchive::extract()` or `ZipStreamReader::extract()`: SUID / SGID bits kept from the
  archive, symbolic links whose targets lie outside the destination, and Unix permissions applied
  through such a link. GrooveSeek never extracts. It opens a `.docx`, `.xlsx` or `.pptx` with
  `ZipArchive::new` over the file's bytes in memory and reads its parts from that archive (by
  name, and every entry by index in the `.xlsx` preflight), and `calamine` reads an `.xlsx` the
  same way, so no GrooveSeek code path calls the affected functions. `zip`
  is a direct dependency and is also reached through `calamine`, which asks for `zip` 8.6 in 0.36
  and 9.0 in 0.37; the two therefore move together and still share one `zip`, so the `.xlsx`
  zip-bomb check inflates each part with the same code `calamine` reads it with. Also moved:
  `constant_time_eq` 0.4.2 → 0.6.1, `libc` 0.2.185 → 0.2.191, `lzma-rust2` 0.16.5 → 0.22.0 (the
  copy `zip` uses), `ppmd-rust` 1.4.0 → 1.5.1, `zstd` 0.13.3 → 0.14.3, `zstd-safe` 7.2.4 → 8.2.0
  and `zstd-sys` 2.0.16 → 2.1.2; `nix` 0.31.3 is new, and `calamine` 0.37 brings `quick-xml`
  0.42.0 beside the 0.41.0 that GrooveSeek and `oxidize-pdf` use (see Internal).
- **An `.xlsx` with an entry that holds more than it declares is now refused whatever
  `[index].max_decompressed_size` is, and a `.docx` or `.pptx` part like that is skipped with a
  warning that names it.** Since `zip` 9.0.1 (zip-rs/zip2#1022), `zip` itself fails a read that
  goes past an entry's declared uncompressed size, where 8.6 read a deflated entry on to its real
  end. The second layer of the `.xlsx` zip-bomb preflight, which inflates every entry and counts
  what comes out, now reports that refusal as the zip-bomb guard's error, `<file>: entry "<part>"
  cannot be read as declared (zip-bomb guard; it declares N bytes but holds more, or is corrupt;
  the archive is rejected whatever [index].max_decompressed_size is)`, and the run continues with
  the other files. With 8.6 such a workbook was indexed when it fitted the cap and refused with an
  offer to raise the key when it did not. Now the preflight refuses it at any cap before `calamine`
  opens it, so the message offers none. That includes an entry `calamine` never reads, such as an
  image, and a worksheet, which `calamine` would have failed on its own while still reading the
  other sheets. An entry whose CRC does not match is not what this is about: the preflight reads
  with the CRC check off, so such an entry passes it as it did before and is left to `calamine`.
  `.docx` and `.pptx` read their parts through the same `zip`. Such a part, which 8.6 read as far
  as the cap allowed, is now skipped with `warning: <file>: <part> cannot be read as declared (it
  declares N bytes); it holds more than it declares, or is corrupt; skipping this part` on stderr,
  and a part that `zip` opens but cannot read through (a broken stream, or a CRC that does not
  match), which used to be dropped without a word, gets the same line; one `zip` cannot open at
  all, such as an encrypted part, is still dropped without one. The document is read without that
  part (a slide, its notes, `word/styles.xml`), except that a `.docx` cannot do without
  `word/document.xml` and fails as it does when that part is missing.

### Internal

- **The stalled-body tests of the OpenAI-compatible embedder now ask the mock how its hold ended
  instead of timing the whole `groove index` run.**
  `index_gives_up_on_a_long_retry_after_without_reading_a_stalled_body` failed in CI runs
  36934827898 and 38962986917 (windows-latest) while the product behaved correctly: its bound
  covered process start-up, database creation and scanning, which a loaded runner stretches, and
  it could not be raised past the mock's connection budget without also passing a client that
  reads the stalled body. The mock (`grooveseek/tests/common/embed_mock.rs`) now records, for
  every reply whose body stalls, whether the client let go of the connection, the connection
  budget ran out, or the mock was stopped, and the tests that timed the run (that one,
  `index_stops_without_reading_a_2xx_whose_content_length_exceeds_the_cap` and
  `index_retries_a_503_without_waiting_for_the_rest_of_a_long_stalled_body`) assert the first.
  The deciding window starts at the mock's accept, so runner load before the request no longer
  counts, while a client that reads the stalled body is still attached when the budget runs out.
  The default request timeout in the mock's `groove.toml` stays above that budget, checked at
  compile time, and the 429 test sets a longer one of its own.
- **`quick-xml` stays at 0.41, and `grooveseek/Cargo.toml` now asks for its `encoding` feature
  itself.** The feature was on only because `calamine` 0.36 asked for it on the same 0.41
  (feature unification). `calamine` 0.37 moved to `quick-xml` 0.42, and without the feature 0.41
  decodes every `.docx` / `.pptx` part, and the `docProps/core.xml` of an `.xlsx`, as UTF-8
  whatever its XML declaration says, where it used to decode the part in the encoding the
  declaration names; asking for the feature keeps that.
  `oxidize-pdf` (pinned at `=4.3.0`) asks for 0.41 as well, so 0.41.0 and 0.42.0 build side by
  side while it does.

## [1.20.0] - 2026-10-17

### Added

- **Each `.docx` and `.pptx` chunk now records where its table rows are**, and the Rust library
  returns it as `SearchResult::table_rows` (`Option<Vec<TableRowSpan>>`: byte ranges into
  `content`, one per table row, each with its table's number in the chunk). `None` means not
  computed: other formats, and rows written before this version. The index keeps it in a new
  nullable column, `chunks.table_rows`. The MCP `search` / `get_connection_graph` responses,
  `get_document` and `resources/read` are unchanged. **`SearchResult` has a new field, so Rust
  code that builds one with a struct literal needs `table_rows: None`**; the same goes for
  `Chunk`, which gained the public field `table_rows` too. See
  [ADR-0030](docs/decisions/0030-mark-table-rows-per-chunk.md).

### Changed

- **The first `groove index` or `rebuild_index` of this version re-reads every unchanged `.docx`
  and `.pptx` once** to record their table rows. On an index last written by v1.19.0 it is
  announced as `Re-reading N unchanged .docx document(s) once: table rows are now marked in each
  chunk; ...` (and the same for `.pptx`), and since the chunk text does not change, nothing is
  re-embedded and nothing is counted as updated; an older index also has older keys stale, so it
  gets those passes' notices and re-embeds the documents whose sections or slides change.
  **If you run `groove serve`, restart it on the new version first**: a daemon still on the
  previous version writes edited `.docx` and `.pptx` files without their table rows after the
  re-read, and they stay that way until the next edit or `--force`.

### Security

- **`rustls` was updated 0.23.45 → 0.23.46 and `quinn-proto` 0.11.16 → 0.11.19 to clear
  RUSTSEC-2026-0338 through RUSTSEC-2026-0342 (`quinn-proto`) and RUSTSEC-2026-0346 through
  RUSTSEC-2026-0349 (`rustls`).** Both are transitive. `rustls` is reached through `reqwest`
  (the `openai-compatible` embedding client and `groove-tray`'s HTTP client) and through `ureq`,
  which `hf-hub` uses to fetch embedding models — outbound HTTP clients only; no GrooveSeek code
  terminates TLS as a server. `quinn-proto` is listed in `Cargo.lock` but `cargo tree` finds no
  path to it on any target, so no shipped binary builds it. No other crate moved.

## [1.19.0] - 2026-10-14

### Changed

- **`.pptx` tables are indexed one row per line, with the cells of a row separated by tabs**, the
  way `.docx` and `.xlsx` rows already are, and **a line break inside a `.pptx` paragraph is kept
  as a newline** instead of gluing the words around it together. An empty cell keeps its place as
  an empty field, a row of empty cells is left out, the paragraphs and line breaks inside a cell
  are joined with a space, and a merged cell is written once. A slide title with a line break
  keeps it as a space. Slides without a table or a line break, speaker notes and the other formats
  are unchanged.
- **The first `groove index` or `rebuild_index` of this version re-reads every unchanged `.pptx`
  once**, announced as `Re-reading N unchanged .pptx document(s) once: ...`. Only decks whose
  slides change are re-embedded, and this change re-reads no `.docx`. **If you run
  `groove serve`, restart it on this version first, then call `rebuild_index` or run
  `groove index` once.** See [ADR-0029](docs/decisions/0029-reread-unchanged-documents-once-per-format.md).

## [1.18.0] - 2026-10-09

### Changed

- **`.docx` tables are indexed one row per line, with the cells of a row separated by tabs**, the way
  `.xlsx` rows already are. Each cell used to become a line of its own, so a row could not be told
  from the next one in a search result or in `get_document`. An empty cell keeps its place as an
  empty field, a row of empty cells is left out, and the paragraphs and line breaks inside a cell are
  joined with a space. Text outside tables, `.pptx` tables and the other formats are unchanged.
- **The first `groove index` or `rebuild_index` of this version re-reads every unchanged `.docx`
  once**, as the first runs of 1.16.0 and 1.17.0 did. Coming from 1.17.x, the notice says
  `table rows are now one line each, cells separated by tabs`; from an older version it keeps the
  1.16.0 wording. Only documents whose sections change are re-embedded. **If you run
  `groove serve`, restart it on this version first, then call `rebuild_index` or run `groove index`
  once.** See [ADR-0028](docs/decisions/0028-reread-unchanged-docx-once-per-index.md).

## [1.17.1] - 2026-10-07

### Fixed

- **Tokio is now required at 1.52.1 or later.** Tokio 1.52.0 has a regression in its blocking
  pool ([tokio-rs/tokio#8056](https://github.com/tokio-rs/tokio/issues/8056), reverted in 1.52.1)
  that can leave a `spawn_blocking` task queued until another one is submitted. groove runs its MCP
  tool bodies on that pool, so a search on an otherwise idle `groove serve` could go unanswered.
  The workspace now asks for `tokio = "1.52.1"` and the lock file pins 1.52.1. (thanks @alexvanolst)

## [1.17.0] - 2026-10-07

### Changed

- **MCP tool descriptions no longer name a `knowledge-base/` directory.** `get_document`, its `path`
  argument, `get_connection_graph`'s `start` argument and the "File not found" error now say a path
  is relative to the knowledge base root, which is whatever `kb_path` names. `get_connection_graph`
  says when to reach for it after `search`, `list_topics` says it is where the `category` / `topic`
  filter values come from, and `search`'s `category` / `topic` arguments no longer give example
  values taken from one particular knowledge base. Argument descriptions also drop their
  `(v0.7.0+)` / `(v1.9.0+)` markers; the docs keep them.

- **A `.docx` heading with no body text of its own is no longer a chunk of its own; its text moves
  to the start of the next section's body.** A chapter heading followed directly by a section
  heading (the usual shape of Japanese rules and policies: chapter, then article) used to become a
  chunk with an empty body, which was embedded as an empty string, passed the quality filter, and
  could rank among the top results for unrelated queries. The heading's text now opens the body of
  the next section that has one, one line per heading, so full-text search still finds it in every
  context mode, and `get_document` shows it where it stood in the document. A heading with no body
  after it at the end of a document is left out. A document made of headings alone keeps one chunk
  per heading, as before. Markdown, `.pptx` and the other formats are unchanged.

- **The first `groove index` or `rebuild_index` of this version re-reads every unchanged `.docx`
  once**, as the first run of 1.16.0 did, and says so with the same line: only the documents that had
  such an empty heading are re-embedded, and the others take the fast path again from the next run.
  **If you run `groove serve`, restart it on this version first, then call `rebuild_index` or run
  `groove index` once.** See [ADR-0028](docs/decisions/0028-reread-unchanged-docx-once-per-index.md).

## [1.16.0] - 2026-10-03

### Changed

- **`.docx` headings are read from the document's styles, not from the spelling of the style ID.**
  A paragraph's `<w:pStyle>` names a style by an ID the writing application chooses, and Word in
  Japanese (and other languages) writes IDs such as `1`, so every heading in such a document was
  read as body text and the whole document became one chunk. groove now looks the ID up in
  `word/styles.xml` and treats a paragraph as a heading when its style is named `heading N`, or is
  based on such a style, unless a derived style resets its outline level to body text (as Word's
  "TOC Heading" does); a custom style based on a heading style is therefore a heading too, so some
  documents written in English Word split where they did not before. When `word/styles.xml` is
  missing, malformed (the whole part is then ignored, not the part of it that parsed), larger than
  `[index].max_decompressed_size` on its own, or would take the document past that limit together
  with the parts already read, every paragraph of the document is read as before, as is a paragraph
  whose style ID that file does not define. Each of those four states of the file but the first is
  named in a warning. In the other direction, a document whose paragraph style IDs are spelled
  `Heading1` .. but whose styles are not headings (not named `heading N`, nor based on such a style)
  is now read as body text where it used to split. A heading's text now sits in the chunk's heading rather than its body, so it no longer appears in
  `get_document`'s content for these documents, as was already the case for documents with
  `Heading1`-style IDs. See [ADR-0027](docs/decisions/0027-detect-docx-headings-from-style-names.md).

- **The first `groove index` or `rebuild_index` of this version re-reads every unchanged `.docx` once.**
  `groove index` says so on stderr unless `--quiet` is given; `rebuild_index` counts the re-split
  documents under `updated`. Only the documents whose sections changed are re-embedded, and a document
  the new reading leaves with nothing to index (for example when `exclude_headings` now covers every
  section) is dropped and counted as skipped, the way an empty file is. A `.docx` that run cannot read
  is tried again on every later run until it can be, the way a changed file that fails to parse already
  is, so its `Skipping ...` line repeats. Every other document takes the fast path again. **If you run
  `groove serve`, restart it on this version first, then call the `rebuild_index` tool or run
  `groove index` once:** the file watcher re-reads only files that change, and a daemon still running
  the previous version would write edited `.docx` files the old way after the re-read, which only
  `--force` undoes. See [ADR-0028](docs/decisions/0028-reread-unchanged-docx-once-per-index.md).

## [1.15.0] - 2026-10-02

### Added

- **The size caps on indexed files are configurable.** `[index].max_binary_file_size` and
  `[index].max_text_file_size` set the largest file `groove index`, `rebuild_index` and the
  watcher read, and `[index].max_decompressed_size` sets how far an `.xlsx` / `.docx` / `.pptx`
  may inflate and how much text a PDF may yield. Each takes a byte count, a size with a unit
  (`"300 MiB"`, `"2 GB"`) or `"unlimited"`, and each defaults to the previous fixed 50 MiB, so a
  configuration that does not name them indexes exactly what it did before. The decompression
  cap is deliberately not tied to the file cap: a 300 MB workbook inflates to several times its
  size, so admitting it takes both keys, and lifting the file cap alone never switches off the
  zip-bomb check. `0` is an error that points at `"unlimited"`, because other tools read `0` as
  "no limit", "default" or "reject everything" depending on the product. A value above the
  default is announced once with a warning: the file is held in memory whole while it is
  indexed, and an allocation failure aborts the process rather than skipping the file. What a
  read returns is unchanged — `get_document` and `resources/read` still stop at 50 MiB for
  binary formats and 1 MiB for text, so a document indexed past that is searchable but carries
  no `uri` ([ADR-0005](docs/decisions/0005-record-document-size-in-the-index.md)), and
  `groove doctor` lists it the way it already lists text over 1 MiB. Reads keep the built-in
  50 MiB decompression budget too, whatever `max_decompressed_size` says, so while that key is
  above the default no binary document carries a `uri` or is offered as a resource; they stay
  searchable, and `groove doctor` names them as `binary-uris-withheld`. A config found beside a
  knowledge base cannot set any of the three, raised or lowered: they fall back to the
  defaults with a warning. Pass `--config` to accept one that sets them.
  See [ADR-0026](docs/decisions/0026-configurable-index-size-caps.md).

## [1.14.0] - 2026-10-01

### Security

- **A loopback embedding endpoint is no longer reached through a proxy.** With
  `provider = "openai-compatible"`, the HTTP client took `HTTP_PROXY` /
  `HTTPS_PROXY` / `ALL_PROXY` (and, on Windows and macOS, the OS proxy
  settings) even for an endpoint such as
  `http://127.0.0.1:8001/v1/embeddings`, so document text, queries and the API
  key meant for a server on this machine could pass through a proxy set for
  the outside world. An endpoint on 127.0.0.0/8, `::1` or `localhost` is now
  always contacted directly; any other endpoint still follows the proxy
  variables and, on Windows and macOS, the OS proxy settings. The same applies
  to `groove-tray`: its status polling and the stop / restart probe of
  `/api/admin/status` always target the local daemon and now never go through
  a proxy either.
- **MCP `search` no longer passes an embedding endpoint's response body to the
  client.** With `provider = "openai-compatible"`, a query the endpoint
  answered with a status that is not retried (401, 403, 404, 400 / 413 / 422,
  ...) came back as `Failed to embed query: embedding endpoint returned HTTP
  <status>: <body>`, and the body can hold whatever the endpoint chose to echo.
  The MCP reply now names the status only; `groove search` on the command line
  still prints the body to the operator. MCP `rebuild_index` errors go through
  the same wording. See
  [ADR-0025](docs/decisions/0025-skip-rejected-inputs-and-retry-transient-embedding-failures.md).
- **`get_document` and `get_best_practice` no longer look at a path outside the
  knowledge base before refusing it.** The path check joined the request onto
  the knowledge base, and joining an absolute path replaces what it is joined
  to, so an absolute request — and on Windows a drive or a UNC share — was
  stat'ed and resolved wherever it pointed, and only then refused, with a reply
  that differed by whether something was there ("path is outside the knowledge
  base" against "File not found"). Any client that can reach the server could
  use that to learn which files exist outside the knowledge base, and on
  Windows a UNC path made the server reach out to the host it named. A request
  that cannot name anything inside the knowledge base — absolute, empty,
  holding a `..` segment, and on Windows a drive, a UNC share, a backslash, a
  colon anywhere (an alternate data stream such as `note.md:secret`) or a
  reserved device name such as `NUL`, `CON` or `COM1` in any segment —
  is now refused before anything on disk is looked at, with the answer a
  misspelled path already gets. It is the rule `kb://doc/` URIs were already
  held to. `get_best_practice` skips such a template like a missing one and
  tries the next. Another spelling of a path inside the knowledge base —
  `./a.md`, `a//b.md`, and on Windows trailing dots and spaces — is refused
  the same way before the disk is looked at (see Changed); a case variant, an
  8.3 short name or a route through a directory symlink is looked at first,
  inside the knowledge base only, and refused by the spelling check that
  follows. One route
  keeps the two replies apart: a directory symlink
  (or on Windows a junction) placed inside the knowledge base that leads out
  of it still gets "outside the knowledge base" when something is at the far
  end and "File not found" when nothing is — but that route needs write access
  to the knowledge base.
- **`groove-schema.toml` is read through the same checks as `.grooveignore`.**
  It was the one file in the knowledge base read without them: no size limit,
  a symlink followed, a named pipe waited on. The MCP `rebuild_index` tool
  reads it while holding the embedder and the database, so a pipe or a very
  large file left under that name stalled every tool. It is now read from the
  handle its checks were made on, up to 1 MiB, and a hard link, something that
  is not a regular file and, on Unix, a symlink are refused.

### Added

- **An application that embeds the library can stop an indexing run, and sees
  the scan that precedes it.** `indexer::progress::CancelToken` is a cloneable
  flag; hand it to `ProgressReporter::with_cancel` and call `cancel()` from any
  thread. `rebuild_index` looks at it after each scanned file, before applying
  renames, before each document, and before the deletion sweep; when it is set
  the run stops there, emits `ProgressEvent::Cancelled { done, total }` in
  place of `Finished`, and returns `Ok` with `IndexResult::cancelled` set.
  `done` counts documents reported, never scanned files, so a stop during the
  scan reports 0. What it stops is consistent per document: every document
  committed before the stop is complete, a later run skips it by its hash, a
  document whose move requires it to be re-parsed is re-parsed before the run
  stops, rows of files deleted from disk stay until a run completes, and the
  bookkeeping a completed run records is left for the next one. A cancel that
  arrives after the deletion sweep has begun is too late and the run
  completes. The scan that hashes every file now reports
  `ProgressEvent::Scanning { done, total }` once per file, counting the files
  it declines too, so `done` reaches `total` when the scan ends; `groove index
  --progress` on a terminal shows it as `scanning N/M` beside the bar.
  Documents whose move forces a re-parse are now indexed before the others.
  Nothing else about `groove index` or the MCP `rebuild_index` tool changes:
  neither sets a token. The Rust API remains outside the compatibility promise
  ([docs/stability.md](docs/stability.md)).

- **`[embedding] max_input_chars` and `max_retries`** (openai-compatible only).
  Inputs are cut to `max_input_chars` characters before they are sent (default
  8000; 0 is refused). A batch is sent again up to `max_retries` times after
  HTTP 429, a 5xx, a timeout or a failed connection (default 3; 0 sends once;
  at most 10), honouring `Retry-After` up to 60 s. Neither key is part of the
  index identity. FastEmbed refuses both, like the other endpoint keys. See
  [ADR-0025](docs/decisions/0025-skip-rejected-inputs-and-retry-transient-embedding-failures.md).
- Library: `embedder::EmbedInputRejected`, `embedder::MAX_EMBEDDING_RETRIES`,
  `OpenAiCompatibleConfig::with_limits`, `IndexResult::embed_rejected` /
  `embedded` / `fails_all_inputs_rejected` / `all_inputs_rejected_message`,
  `IndexResult::forced_rejected` / `fails_forced_rebuild_rejections` /
  `forced_rebuild_rejections_message`,
  `indexer::REJECTIONS_NAMED_ABOVE` / `REJECTIONS_NAMED_ON_SERVER_STDERR`.
  `rebuild_index` still returns `Ok` for a run whose every embed was refused,
  and for a forced run with a refused file; a library caller reads
  `fails_all_inputs_rejected` and `fails_forced_rebuild_rejections` to treat
  them as the CLI does. The three new public fields break code that builds an `IndexResult`
  with a struct literal naming every field; `..Default::default()` keeps
  compiling.

### Changed

- **An openai-compatible endpoint's refusal no longer stops `groove index` or
  MCP `rebuild_index`.** A file whose input is refused with HTTP 400, 413 or
  422 is skipped with a warning, keeps its previous row, and the run goes on to
  its deletions and exits 0, unless the run had a file refused before any
  batch of it was accepted and the endpoint accepted no batch at all:
  that run exits non-zero (MCP: an `error` beside the counts) after it has
  finished. Under `groove index --force` (MCP `rebuild_index {force: true}`)
  one refused file is enough to fail the run the same way, since the rebuild
  emptied the index first and the file is not in it; its warning says so
  instead of claiming the index kept anything. 429, 5xx, timeouts and failed
  connections are retried before the run stops; a connection the server drops
  before answering, 401, 403 and other 4xx are not. Once a status line has
  arrived it decides, even when the body then stalls or is cut short: a 429 or
  5xx is still retried, a 401 still stops the run. **An existing index keeps the vectors of chunks longer
  than 8000 characters** until they change or you run `groove index --force`.
  A retry waits while holding the MCP server's embedder, so searches wait with
  it; set `max_retries = 0` on a daemon that must answer quickly.

- **On Windows, a document whose name Windows cannot open as written is no
  longer indexed** ([ADR-0023](docs/decisions/0023-index-only-names-the-server-can-open.md)).
  A reserved device name such as `CON.md` or `nul.md`, and anything under a
  directory whose name ends in a dot or a space, can exist through the `\\?\`
  prefix; the index took them in, `search` found them, and `get_document`
  refused them while no `kb://doc/` URI named them. The index walk and the
  watcher now ask the predicate `get_document` and the URI side use: such a
  file is left out with one warning naming it, and `groove index` adds
  `, N not indexed (...)` to its `Done in` line when there were any (the MCP
  `rebuild_index` reply does not carry that count). A row an earlier version
  stored for such a name is removed by the next `groove index` or
  `rebuild_index`, or by the watcher when the file is deleted or renamed to a
  name the index can hold; until then `groove doctor` reports it
  as `name-not-spellable-on-windows` (a warning, so exit `1`). On every
  platform `get_document` now refuses a `.` or empty segment (`./a.md`,
  `a//b.md`, a trailing `/`) before anything on disk is looked at, and on
  Windows a segment ending in a dot or a space and `< > " | ? *` or a control
  character too; the reply is the one those spellings already got, except
  that `a?b.md` used to be answered as unavailable. On Unix a file whose name
  holds `..` between backslashes (`a\..\b.md`), which `get_document` already
  refused, is left out of the index the same way.
- **A `groove-schema.toml` that exists but is refused stops the command.**
  `groove index`, `groove validate` (exit `2`), `groove doctor` (exit `2`) and
  the `rebuild_index` tool report it as a schema load error instead of running
  without it, since the schema decides which fields the index holds. That
  includes a hard-linked schema and, on Unix, a symlinked one, both of which
  were read through until now: replace the link with a copy. A schema path
  that cannot even be looked at — a directory on the way that cannot be
  entered, a symlink loop and, on Unix, a path component that is a file or a
  dangling symlink — stops the command too, where it used to be taken for no
  schema at all; only a path where nothing exists counts as no schema now. A file whose own permissions
  refuse the read was already an error. `groove validate --schema <path>` is
  held to the same checks.
- **`groove eval` words a refused golden or history file as a refusal.** The
  message used to end in a line written for files that are skipped ("was
  skipped"), though `eval` stops; it now ends in the reason alone, the way the
  schema's refusal does. Which files `eval` refuses is unchanged.
- **On Windows, a path with a reserved device name in it is no longer
  served**, even where the file can exist: a `CON.md` or a directory named
  `aux` is refused by `get_document` and gets no `kb://doc/` URI. Windows
  documents these names as reserved, and depending on the version reads them
  as devices rather than files. A colon anywhere in the path is refused there
  too, which loses no document — no Windows file name can hold one — but
  closes the alternate data streams of a document (`note.md:secret`,
  `note.md::$DATA`) to `get_document`. Such a file is now left out of the
  index as well; see the ADR-0023 entry above.
- **On Linux and macOS, `get_document` no longer opens a file whose name holds
  `..` between backslashes**, such as one literally named `a\..\b.md`. Its
  `kb://doc/` URI was already refused for the same reason: nothing that reads
  `\` as a separator is ever handed a `..`. Such a file is now left out of the
  index as well; see the ADR-0023 entry above.
- **A `groove.toml` that sets both the top-level `model` and `[embedding].model`
  with the FastEmbed provider no longer loads.** With `provider = "fastembed"`,
  written out or left to its default, both keys choose the FastEmbed model, and
  `[embedding].model` used to win without a word, so the index could be built
  with a model other than the one the file seemed to name. Config loading now
  fails with a message naming both keys, the way a top-level `model` next to
  `provider = "openai-compatible"` already did. Remove one of the two keys.
  Each key alone, and `query_model` / `document_model` alongside the shared
  `[embedding].model` for openai-compatible, are unaffected; `--model` still
  overrides for one invocation but does not rescue a file that sets both.
  A configuration file that loaded before is refused now, which
  [docs/stability.md](docs/stability.md#configuration) records.

### Fixed

- **`groove index --force` and MCP `rebuild_index {force: true}` no longer
  empty the index when the embedding endpoint refuses.** With
  `provider = "openai-compatible"` both reset the index before the endpoint was
  first contacted, so a wrong `api_key`, an endpoint that was down, a 429, or a
  server answering with vectors of another dimension left an empty index
  behind. A forced rebuild now first embeds one fixed text
  (`GrooveSeek endpoint probe`, nothing from the knowledge base) under
  `document_model`, through the checks indexing applies, and stops with an
  error saying nothing was removed from the index when that fails
  ([ADR-0024](docs/decisions/0024-probe-the-endpoint-before-a-forced-rebuild.md)).
  That is one extra request per forced rebuild; runs without `--force`,
  `serve` startup and `validate` send nothing new, and FastEmbed is unaffected.
  An endpoint that fails after the probe, partway through the rebuild, still
  leaves a partial index.
- **`groove tune` embeds its golden queries the way a search embeds a query.**
  It embedded them as documents, so with `provider = "openai-compatible"` and a
  `query_model` that differs from `document_model` the queries went to
  `document_model`, and every condition in the sweep was measured with query
  vectors no search uses — without a word about it. They now go to
  `query_model`, in batches of at most 64 as documents already did. FastEmbed,
  and an endpoint configured with one `model` for both roles, get exactly the
  vectors they got before. The library gains `Embedder::embed_queries` for
  embedding several queries at once; `embed_texts` stays the document side.
- **`--help` is in English throughout, and says what the flags do now.** The
  descriptions of `search`'s filter flags and of the `--model` and
  `--reranker` values were in Japanese, so the `jina-v2-ml` reranker's
  CC-BY-NC-4.0 terms (research and evaluation only, no commercial use) never
  reached a reader of the help in English. `--model` now says that it selects
  FastEmbed and overrides `[embedding]`; `index --force` names every change it
  is required for (the `[embedding]` provider, model or dimension, not only
  `--model`); `doctor` lists the questions it asks today, including the
  declared-field set and line-chunked source files.
- **A source file no longer produces a chunk of nothing but blank lines.** When
  a line had already used up the chunk budget on its own, a blank line after
  it still started a new piece, so the tail of a line-chunked file could come
  out as a whitespace-only chunk that was embedded and indexed. A line with no
  visible characters now never starts a piece. `groove doctor` now reports
  indexes that still hold such chunks (`blank-code-chunks`), and
  `groove index --force` removes them. The check reads a partial index
  (`idx_chunks_blank`) that is created on open, idempotently, for new and
  existing databases alike: on a synthetic 300,000-chunk index the first open
  spent about 6 s building it, once, and the check then takes about 1 ms
  instead of about 5 s. (#326)
- **An embedding endpoint's answer is read only up to a limit, and a value
  that is not a number stops the run.** With `provider = "openai-compatible"`
  every response body was read whole, however large, before anything looked
  at it. A 2xx is now read up to `inputs × (dimension × 64 + 512) + 64 KiB`
  (about 4.1 MiB for a full batch of 64 at dimension 1024); a
  `Content-Length` over that is refused before anything is read, and a longer
  answer stops the run with a message that points at `[embedding].dimension`,
  since a server returning far more dimensions than configured is the likely
  cause. It is not retried: the same inputs would bring the same answer. Any
  other status is read only as far as the 512 bytes its error message shows.
  The request timeout now bounds the body as a whole, not each read of it, so
  a server sending a few bytes at a time can no longer hold a single attempt
  beyond about twice the timeout; a body that times out is still retried. A vector
  holding a value too large for a 32-bit float (which reads as infinity) or
  holding only zeros now stops the run instead of reaching the index. (#331)
- **Vectors from an OpenAI-compatible endpoint are stored at unit length.**
  They were stored as the endpoint sent them, while the index's L2 distances,
  `groove graph`'s `1 - d²/2` similarity and its default `min_similarity` of
  0.3 all assume unit vectors, as FastEmbed's are. Against an endpoint that
  does not normalise, `groove graph` could find no neighbours at all and
  search ranked by vector length as much as by meaning. Document vectors,
  query vectors and the `--force` probe are now scaled to unit length as they
  arrive; FastEmbed's vectors are untouched. The index identity is unchanged,
  so an existing index is not rebuilt for you: **if your endpoint returned
  vectors that were not unit length, rebuild with `groove index --force`, and
  if you are not sure, rebuild.** An endpoint that already normalises gets the
  same vectors to within rounding and needs no rebuild. (#331)
- **The watcher says why an embedding failed, and MCP names more causes.**
  When the endpoint failed while the watcher was indexing a file, its log
  line said only `failed to embed chunks for <path>`, so a wrong `api_key`, a
  timeout and an answer that was not valid JSON all looked the same. It now
  carries the cause below that line: the HTTP status, `malformed JSON
  (<kind>)`, a timeout or a failed connection. MCP `rebuild_index` and
  `search` already named an HTTP status; they now name those other causes
  too. The endpoint's response body is still left out of both, including the
  value a malformed answer would have quoted; the CLI prints the whole error,
  body snippet included, as before. A request that got no answer at all now
  also names its cause (for example a timeout or a refused connection) after
  `error sending request`, in ASCII: an operating-system error appears as its
  kind and code (`ConnectionRefused (os error 10061)`), not as the message
  the OS words in its own language. The URL's path and query still never
  appear, but such a cause may name the endpoint's host (a TLS certificate
  that does not match the name, for one). (#332)

## [1.13.0] - 2026-09-23

### Added

- **An application that embeds the library can receive indexing progress as
  values instead of stderr lines.**
  `indexer::progress::ProgressReporter::with_callback` takes a boxed
  `Fn(ProgressEvent<'_>) + Send` (`ProgressCallback`) and hands it
  `Started { total }` once, then `Indexed { rel, chunks, done, total }` or
  `Unchanged { rel, done, total }` per file — `done` counts both, so it tracks
  the same anchor the non-TTY `Progress: N/M` lines report — plus `Renamed` and
  `Deleted` as they happen and `Finished` from `finish`. What that silences is
  the *reporter*: `rebuild_index` writes its own diagnostics — the scan-time
  `Skipping ...` warnings, the `Found N source files` line, the backfill line
  and the summary lines — to stderr whatever reporter it was handed, so an
  embedding application whose stderr must stay quiet has to capture or redirect
  it. Nothing about `groove index`, its `--quiet` / `--progress`
  flags or the MCP `rebuild_index` tool changes: no command line and no tool
  selects it. `Started` is emitted even for an empty knowledge base, where the
  other modes return early and build nothing, because "there is nothing to
  index" is an answer a consumer has to be given. A reporter dropped without
  `finish` — an interrupted or failed run — emits no `Finished`; the error the
  call returns reports the end there, and that is the price of never delivering
  two. Two counts that already differed keep differing: `done` stops short of
  `total` when the scan declined a file (over the size cap, unreadable, a hard
  link), and `Renamed` / `Deleted` do not advance it. `ProgressReporter` is now
  `Send` but not `Sync` in every mode, including one built by `new`: a reporter
  can be moved to a worker thread but not shared behind an `Arc` without a
  `Mutex`. The Rust API remains outside the compatibility promise
  ([docs/stability.md](docs/stability.md)).
- **Embeddings can come from an OpenAI-compatible HTTP endpoint instead of
  FastEmbed, opted into with `[embedding]` in a trusted `groove.toml`.**
  `provider = "openai-compatible"` selects it; `endpoint` is the full
  embeddings URL (including `/v1/embeddings`); one `model` serves both roles,
  or `query_model` and `document_model` name them separately. `dimension` is
  required and every response is checked against it; `request_dimensions`
  (default `false`) sends the optional `dimensions` field; `api_key` is sent
  as a bearer token, and `GROOVE_EMBEDDING_API_KEY` takes precedence so the
  token need not be stored in the file; `timeout_seconds` defaults to 60.
  Requests carry at most 64 inputs, and groove never probes the endpoint to
  discover a model or dimension. The endpoint receives every chunk that is
  indexed and every search query, which is why only a trusted config may turn
  it on (see Security below). Nothing changes for a config without the
  section: FastEmbed remains the default, and `--model` keeps selecting
  FastEmbed for the invocation it is given to, overriding `[embedding]`. A
  top-level `model` key is FastEmbed's alone: a config that also selects
  `provider = "openai-compatible"` is refused until that key is removed. The
  embedder now sits behind an internal provider boundary (#314), and the Rust
  API remains outside the compatibility promise. Reasoning:
  [ADR-0022](docs/decisions/0022-embedding-provider-boundary.md).
  See [docs/usage.md](docs/usage.md#external-openai-compatible-embeddings).
  (#316)

### Security

- **An `[embedding]` section in a config groove merely discovered is ignored.**
  A `groove.toml` found under the current directory or a Git ancestor, outside
  a trusted location, has the section dropped with a warning, restoring
  FastEmbed, because an external endpoint would receive the knowledge base's
  chunks and the queries made against it. Only a config named with
  `--config`, or another
  [trusted location](docs/configuration.md#trusted-and-untrusted-config-locations),
  may opt into that outbound traffic. The fields an untrusted config cannot
  set go from six to seven. (#316)

### Fixed

- **On Linux and macOS, a file whose name contains a backslash is indexed
  under its own name.** `\` separates path components only on Windows, but the
  index folded it into `/` on every platform. So a file named `secret\pay.md`
  in the knowledge base root was stored as `secret/pay.md`: `search` returned a
  path `get_document` could not open (1.12.0 opens a document only under its
  real spelling), and the real name opened while matching no rule a gateway had
  written against the paths the index shows. A real `secret/pay.md` beside it
  was given the same key. The index, the live watcher, `.grooveignore`
  matching, `groove validate` and the `get_document` check now take the
  spelling from one function, which folds `\` only on Windows. The `kb://doc/`
  URI of such a document now opens with `resources/read` as well: the URI
  parser refused any `\`, and refuses it only on Windows now. A `..` segment is
  still refused whether it sits between `/` or `\`, on every platform, and a
  path whose URI would not read back is not given a `uri` on its `search` hit.
  The title derived from a file name reads it the same way: `secret\pay.txt`
  is titled "secret\pay", where it used to be "pay". **Windows is unchanged.**

### Changed

- **What moves on Linux and macOS, for such a file only.** The next
  `groove index` (or the `rebuild_index` tool) re-keys its row from the folded
  spelling to the real name (as a rename when the content is unchanged,
  otherwise as one deletion and one addition), so nothing is left behind. A
  resident `groove serve` does not walk the knowledge base when it starts. Its
  watcher tidies one file at a time instead: the next time such a file is
  modified, renamed or deleted, the row an older version wrote under the folded
  spelling is removed along with the change, unless a regular file sits at that
  folded path inside the knowledge base, reached through real directories only,
  and so owns the row. Nothing outside the knowledge base, and nothing behind a
  symlink, has a say. A file that sees no event keeps its old row in
  `search` results, under a spelling that no longer opens, until one of the
  two full runs. Exclusion and filtering now see it
  as what it is, a single file in the directory that holds it. A `.grooveignore`
  line `secret/` or a `path_globs` entry `secret/**` no longer covers
  `secret\pay.md`, and `exclude_dirs = ["secret"]`, which only ever compares
  directory names, no longer drops it either. To name the file in
  `.grooveignore` or `path_globs`, remember that `\` in a pattern is an escape
  there: write `secret\\pay.md`, or use a wildcard such as `secret*`.
- **Changing the embedding provider, either model alias or the dimension
  requires `groove index --force`.** Each of them is part of the identity
  recorded in the index, so a runtime that differs in any of them is
  refused as incompatible, the way switching `--model` always was. The hint
  that refusal prints now names `--config`, since an external provider is
  configured there rather than on the command line. An index built with the
  default FastEmbed model is unaffected. `endpoint`, `api_key`,
  `request_dimensions` and `timeout_seconds` are outside the identity, so the
  operator owns the guarantee that an alias keeps meaning the same model:
  groove cannot detect a redeployed endpoint or another one serving a
  different model under the same alias, and needs `groove index --force` run
  by hand in that case. (#316)
- **`GROOVE_EMBEDDING_API_KEY` joins the frozen environment variables** in
  [docs/stability.md](docs/stability.md). Changing the default provider is a
  major change for the same reason changing the default model is. (#316)
- **`groove` now links reqwest 0.13's blocking client and the aws-lc-rs crypto
  backend of rustls, even when no external provider is configured.** Before
  this release those crates were reached only through the Windows-only tray
  binary, so on Linux and macOS they are new to the release assets:
  `cargo tree --workspace -e normal -i aws-lc-sys --target <triple>` prints
  nothing for the Linux and macOS targets at v1.12.0, and only a path through
  `groove-tray` for Windows. (#316)
- **A `groove.toml` that carries `[embedding]` stops v1.12.0 and earlier from
  starting.** Unknown keys are rejected, so share such a config only with
  binaries from this release on. (#316)

## [1.12.0] - 2026-09-20

### Security

- **`get_document` opens a document by one spelling only.** The path check
  resolved the request and asked whether the result was inside `kb_path`; it
  never asked whether the request *was* that path. So `./a.md`, `a//b.md`,
  `a/../a.md`, an absolute path into the knowledge base, a route through a
  symlinked directory, a different case on Windows and macOS, and on Windows a
  backslash or an 8.3 short name all opened the same file. A gateway in front
  of groove that filters on the requested string (`!rules/secret/**`) was
  walked around by any of them; `rules/SECRET/pay.md` was enough. The resolved
  path is now turned back into the form the index stores — relative to the
  knowledge base, `/`-separated — and the request has to match it byte for
  byte. Anything else is "not found", and the message does not carry the
  accepted spelling, so a guessed name does not reveal the real one.
  `resources/read` already required an exact match against the index and is
  unchanged.

### Changed

- **Paths that used to work by accident no longer do.** Pass `get_document`
  the `path` exactly as `search` returned it; the tool's MCP description and
  the `path` parameter's schema now say so, since that is where a model client
  reads the contract. For `get_best_practice`, write
  `[best_practice].path_templates` relative to the knowledge base,
  `/`-separated, without a leading `./`, and in the case the files have on
  disk, and pass `target` in that case too: a template that reaches its file by
  another spelling is now skipped like a missing one and the next template is
  tried. On Linux only the `./`, `//`, `..`, absolute and symlinked-directory forms
  are affected —
  case never matched there.

## [1.11.0] - 2026-09-18

### Added

- **`groove serve` can take the listening socket from systemd (Linux).**
  `--systemd-socket`, or `[transport.http].systemd_socket = true`, makes
  `serve` accept on the descriptor a `.socket` unit already bound instead of
  binding an address of its own; the unit decides the path or address, its
  owner and its mode, so reachability becomes a file permission the kernel
  checks — one the unit has to set, since `SocketMode=` defaults to `0666` and
  groove does not read it. It is an explicit opt-in — groove does not look at
  `LISTEN_FDS`
  unless told to — and it never falls back to TCP: a `LISTEN_PID` that names
  another process, a `LISTEN_FDS` that is not exactly one, a descriptor
  that is not a listening stream socket, or an abstract socket — a
  `ListenStream=` whose name starts with `@`, which has no file for
  `SocketMode=` to apply to — all stop startup, as does asking for it while
  the transport resolves to stdio, which accepts no socket (an explicit
  `--transport stdio` still runs such a config on stdio for that session).
  It is exclusive
  with `--bind` / `--port` / `[transport.http].bind`, and a build for any
  operating system other than Linux refuses it outright: Windows has no
  `LISTEN_FDS` protocol, and macOS does not implement
  `getsockopt(SO_ACCEPTCONN)`, so the check that separates a listening socket
  from a connected one cannot run there. Over a Unix socket the admin routes
  (`/ui`,
  `/api/admin/status`) treat the connection as local, because the socket's
  owner and mode already decided who could open it; over TCP the loopback
  peer check is unchanged. A `systemd_socket` key in a config found in an
  untrusted location is dropped with a warning, like `max_sessions` before
  it, and for a heavier reason: honoured, it would not degrade the server but
  stop it — with no `LISTEN_FDS` in the environment `serve` refuses to start,
  so a file left in a working directory would keep the daemon down. Pass
  `--config` to accept it. See
  [ADR-0021](docs/decisions/0021-take-the-socket-you-were-given.md).

- **`groove doctor` looks at the declared-field set, and `groove status`
  counts it.** Since v1.9.0 the index records which `groove-schema.toml` keys
  its `document_fields` rows follow, and a search carrying `--field` /
  `fields` is refused while that set is not recorded — but nothing said so
  until the search. `doctor` now reports `declared-fields-pending` (no
  recorded set — a refresh pass is open or was interrupted, or no `groove
  index` run has completed since the index was created or upgraded from
  1.8.0 — an index with no documents yet included) and
  `declared-fields-stale` (the recorded
  set differs from what the schema on disk declares, so `--field` answers
  from the old set until the next run), both warnings that one `groove index`
  clears without re-embedding. **This can turn a previously clean `groove
  doctor` into exit 1**, with or without a `groove-schema.toml`: an index
  that no `groove index` run has completed on since before 1.9.0 has no
  recorded set, and `doctor` exits 1 on any finding. `status` prints a `Declared fields:` line with
  the recorded keys (`pending` / `none`) and the number of value rows. A
  `groove-schema.toml` that does not load stops `doctor` before it opens the
  database (exit 2), the way it already stops `index` and `validate`.
  Retires the "does not yet look at the table" consequence of
  [ADR-0020](docs/decisions/0020-let-the-index-hold-what-the-schema-declares.md).

### Documentation

- **The codex-review skill tables an invariant's write sites before a finding
  is applied.** Whenever the controller adopts a finding against existing code
  of the read-then-write shape ("X is read, Y is written, and Z can land
  between") -- any such finding, whatever its severity and wherever it came
  from -- it states the invariant in one line and dispatches a subagent whose
  only job is to enumerate every caller path that reaches a write of that
  state. The table holds one row per path rather than per write location, so a
  shared helper reached from several callers repeats across rows, and each
  path is marked `yes`, `no` or `n/a` on its own. That subagent writes the
  table to a scratch file the controller names in the brief and returns the
  path, not the table. Only the rows marked `no` go into the same fix wave as
  the line that was pointed at; the rows marked `yes`, and those marked `n/a`
  because that path does not read the state at all, stay in the table as the
  record of what was checked and why it was left alone. The same finding
  against a spec or a plan has nothing to enumerate yet, so the invariant is
  recorded there and the table waits for the implementation.
  Fixing only the line that was pointed at
  is what made grooveseek-gate PR #3 spend six codex rounds on a single
  invariant, and a sweep run by the controller itself still missed two of the
  sites. `feature-flow` Phase 6 refers to the section rather than repeating it.

- **The third-party benchmark in `docs/eval.md` now carries QMD's
  *deprecated-trap* figure.** The author corrected the per-class results in
  issue #252 (QMD won three classes on P@1, not one); the class this project
  tracks as a to-do read `0.000` with no opponent figure, and now reads
  `0.000 against QMD's 0.250`. The correction is linked from the citation.

### Security

- **`rustls` was updated 0.23.38 → 0.23.45 to clear RUSTSEC-2026-0285**
  ("TLS 1.3 handshake messages incorrectly accepted across encryption level
  boundaries"). It is a transitive dependency, reached through `reqwest`
  (`groove-tray`'s HTTP client) and through `ureq`, which `hf-hub` uses to
  fetch embedding models on behalf of `fastembed` — both outbound HTTP
  clients; no GrooveSeek code terminates TLS as a server. The bump carries
  `aws-lc-rs` 1.17.0 → 1.18.1, `aws-lc-sys` 0.41.0 → 0.45.0 and
  `rustls-webpki` 0.103.13 → 0.103.15 with it. (#306)

## [1.10.0] - 2026-09-10

### Added

- **Every release archive now carries `THIRD-PARTY-LICENSES.md`.** The notice
  is generated from `Cargo.lock` by cargo-about (`about.toml` / `about.hbs`),
  committed, and copied into each archive through cargo-dist's `include`; the
  nightly workflow regenerates it and fails when the committed copy has
  drifted. Until now an archive shipped only GrooveSeek's own two license
  files, which does not satisfy the notice clause of the MIT / ISC / BSD crates
  linked into the binaries.
- **Release archives are signed with GitHub artifact attestations**
  (`github-attestations` in cargo-dist). `gh attestation verify <archive>
  --repo alphabet-h/grooveseek` checks that a download was built by GitHub Actions in this
  repository.
- **`SECURITY.md`.** Vulnerabilities go through GitHub's private reporting,
  not public issues; the file states the response target, which versions are
  fixed, and what is a documented limit rather than a defect. README links to
  it from a new Security section.

### Changed

- **`[parsers.code].max_chunk_chars` must be at least 30.** A smaller value
  now fails when the config loads, naming the key, the floor and the value it
  got. Until now any number was accepted, including `0`, and at such a budget
  no definition fits, so every one was split by lines; a file whose pieces then
  exceeded the per-file cap fell back to plain line chunks, and `groove doctor`
  reported it as `chunked-without-definitions` with a remedy that pointed at
  the file rather than the setting. The floor is the smallest piece the chunker
  keeps on its own (ADR-0017's consequences note the change). An index already
  cut at a smaller budget keeps the existing `--force` warning once the setting
  is raised.

### Documentation

- **`--reranker jina-v2-ml` is now marked non-commercial.** The model is
  licensed CC-BY-NC-4.0 by Jina AI (research and evaluation only); `--help`,
  `docs/usage.md` and `groove.toml.example` say so and point commercial users
  at `bge-v2-m3` (Apache-2.0). The option itself is unchanged.
- **README's first line matches what the binary does.** It names hybrid
  search over Markdown plus the opt-in formats, and is followed by a plain
  statement of what works with no configuration: English Markdown with the
  default model. Japanese needs `--model bge-m3`; other formats are opt-ins.

## [1.9.0] - 2026-09-10

### Added

- **Search filters on the keys the schema declares.** `groove search --field
  status=active` / `--field-not status=deprecated`, and `fields` / `fields_not`
  on the MCP `search` tool, keep or drop documents by the exact value of a
  frontmatter key `groove-schema.toml` declares — the same key twice is OR,
  two keys are AND, and a document without the key survives an exclusion.
  `groove index` stores those values per document and rewrites them, without
  re-embedding, when the declared set changes; while that rewrite is pending
  (in progress, interrupted, or not yet run on an older index) a search
  carrying either filter is refused rather than answered from mixed rows.
  `filter_applied` echoes both as `key → list`. (#289)
- **A schema can name any frontmatter key.** `[fields.<name>]` in
  `groove-schema.toml` accepts any name; an empty table declares the key
  without checking it, and the existing rules (`required` / `type` /
  `pattern` / `enum` / `min_length` / `max_length` / `allow_empty`) apply to
  it. A string, a boolean or a number is checked as the string it prints as
  (`enum = ["true", "false"]` is the check for a boolean; there is no
  `type = "bool"`), a list of those element by element, and a mapping — a list
  holding one, or an explicit `!!binary`, likewise — satisfies `required`
  alone, reporting one `type_mismatch` naming its shape (`mapping`,
  `nested sequence`, `binary`) against any rule that would read it. A key written with no
  value (`status:`) counts as absent for every rule, so `required` catches a
  blank `status:` the way it catches a blank `title:`. A schema a 1.8.0 binary
  refused with `unsupported field` now loads. (#252)
- **`[options] allow_unknown_fields = false`, and `groove validate --strict`.**
  Either reports every frontmatter key the schema does not name as one
  `undeclared_field` violation, in key order — a key with no value included,
  since the key is still there; `title`, `date`, `topic`,
  `depth` and `tags` are always declared. The flag is the one ADR-0010 removed
  in 1.0.0 and priced as a minor release to bring back with this meaning.
  `undeclared_field` is an addition to `validate`'s JSON `kind` vocabulary;
  a consumer switching on `kind` should let unknown kinds through.
  [ADR-0019](docs/decisions/0019-hold-every-frontmatter-key-and-let-the-schema-name-it.md).

### Changed

- **The Markdown parser keeps every top-level frontmatter key**, not only the
  five it has fields for. `groove validate` checks the extra keys against the
  schema, and `groove index` stores the additional ones the schema declares —
  beyond `title` / `date` / `topic` / `depth` / `tags`, which keep their own
  columns and filters — so `search` can filter on them (see Added above); a
  key the schema does not declare is neither stored nor searchable. `get_document` and every other parser are
  unchanged, and the YAML merge key `<<` is still dropped. A retained value is
  read for its shape only and the nesting under it is skipped rather than
  buffered, so the parser's recursion and repetition budgets apply exactly as
  they did before — a document 1.8.0 indexed still indexes.
- **`groove index` reads `groove-schema.toml`.** The file `groove validate`
  reads is now also read at index time, from the knowledge base root, to
  learn which keys to store; a schema that does not load stops the index
  with its load error instead of indexing without it. (#289)

### Documentation

- `docs/eval.md` reproduces a third-party benchmark against QMD on this
  corpus, with attribution, and records the gap `--field-not
  status=deprecated` is meant to close once `status` is a declared key. (#288)

## [1.8.0] - 2026-09-08

### Added

- **`pattern` on an array field checks every element.** A `groove-schema.toml`
  rule such as `[fields.tags] type = "array" pattern = '^[a-z0-9-]+$'` now
  applies the regex to each element the way `enum` already did, and reports
  one `pattern_mismatch` per element that does not match, with the element as
  `actual`. The schema used to refuse to compile with `pattern is only valid
  for string-typed fields`; and with the `type` key left out it compiled and
  the pattern was silently ignored, so a schema that relied on that shape will
  start reporting. Anchor the regex with `^` and `$`: it matches anywhere in
  the value. (#252)

### Changed

- **`groove validate` reports a file whose YAML frontmatter does not parse as
  one violation.** The violation has `kind: "frontmatter_unparsed"`,
  `field: "frontmatter"` and the parser's `reason`; the schema is not applied
  to that file. This corrects an interaction the 1.7.0 notes did not spell
  out: since 1.7.0 such a file is indexed with the tag `frontmatter:unparsed`,
  so a schema that constrains `tags` with `enum` or `pattern` reported that
  placeholder as an offending value, alongside `missing_required` on `title`,
  blaming what the parser had left rather than the YAML; 1.8.0 stops that by
  not applying the schema to the file at all. The new `kind` is an addition to
  the documented JSON, which `docs/stability.md` allows in a minor release;
  a consumer that switches on `kind` should let unknown kinds through. A note
  whose valid YAML lists `frontmatter:unparsed` by hand is not a parse
  failure and is checked like any other. (#251, #252)

## [1.7.0] - 2026-09-08

### Added

- **A Markdown file with broken YAML frontmatter is now named, counted and
  tagged.** `groove index` used to print `warning: failed to parse YAML
  frontmatter: ...` with no path, index the file with empty metadata, and say
  nothing in its summary — so the document appeared in an unfiltered search and
  vanished from every `--tag-all` / `topic` filter with nothing to grep for. The
  warning now reads `warning: <path>: failed to parse YAML frontmatter: ...` and
  prints under `--quiet` too; the `Done in` summary and the MCP `rebuild_index`
  stats carry a `frontmatter unparsed` count; and the document is tagged
  `frontmatter:unparsed` so `tags_any` can list them. A new
  `[index] fail_on_frontmatter_error = true` makes `groove index` exit 1 after
  such a run — after, not during: every file is still indexed and every broken
  one is named, so one failure covers the corpus. The watcher ignores the key.
  An index an older version wrote is checked once: the first `groove index` of
  this version re-reads the frontmatter of every unchanged Markdown file, tags
  the broken ones without re-embedding anything, and records that it has
  looked, so a document that was already broken before the upgrade does not
  stay invisible until it happens to change. A frontmatter-only stub is skipped
  for having no content and still named and counted. One visible consequence: a `groove validate` schema that constrains `tags`
  with `enum` or `pattern` now reports `frontmatter:unparsed` as an offending
  value on such a file, where before it saw an empty list. (#251)

### Fixed

- **A `.groove.db` that cannot be opened now names itself and its remedy, and
  `groove index --force` repairs it.** When the file was not a SQLite database
  (a truncated write, a process killed mid-migration), every command failed
  with `Error: file is not a database` — no path, although the file lives in
  the parent of `--kb-path`, and no hint that deleting it is the fix. `groove
  index --force`, the one repair verb the command line has, failed the same
  way because it only ever emptied a database it could open. The error now
  reads `<path> is not a usable SQLite database (...)` followed by the two ways
  out, on one line so `groove doctor` (which still exits 2) carries it whole;
  and `groove index --force` deletes the file and its `-wal` / `-shm` sidecars
  and rebuilds from scratch, saying so with the path in a warning. Only that
  case is replaced: a directory in the way, a permission problem or a failed
  migration still stops the run with the file untouched, and without `--force`
  nothing is ever deleted. Two `--force` runs on the same file are serialised
  by a `.groove.db.replace-lock` beside it: the second stops naming the lock,
  and a run that saw the file as corrupt before another run replaced it opens
  the replacement instead of deleting it. Other failures inside the open now
  name the file too. (#253)

## [1.6.0] - 2026-09-07

### Added

- **`groove doctor` reports the source files it chunked by lines.** A new
  `chunked-without-definitions` finding names the indexed files carrying
  `parse:too-deep` or `parse:too-many-chunks` — whole and searchable, but with
  chunks that carry no symbol kind, heading or scope, so a query shaped like a
  definition cannot reach them. `parse:too-deep` has been written on documents
  since v1.3.0 and nothing read it back. The remedy it names is the file rather
  than a command, because an index run reaches the same bound and makes the same
  choice. **This can turn a previously clean `groove doctor` into exit 1** on an
  index that already holds such files.
- **`groove doctor` says when it cannot answer that yet.** A file whose content
  has not changed is never re-chunked, so an index built before this release may
  still hold files the old truncation cut short — and they carry no tag to find
  them by, which would let the finding above report a clean bill over exactly
  the damage it exists to expose. An index now records which chunking policy
  built it — this one when it is built from empty or with `--force`, and
  otherwise a marker saying it was built by something else — and a second
  finding, `chunk-policy-not-recorded`, reports an index holding source files
  under anything but the current policy. `groove index --force` re-chunks them
  and the finding goes away.

### Changed

- **The example MCP config names the server `ai-knowledge`.** `.mcp.json.example`
  called it `groove` while every other shipped config and `docs/clients.md` used
  `ai-knowledge`. The key is the tool namespace the client shows
  (`mcp__ai-knowledge__search`), so a config copied from the old example gave
  its tools a different prefix from the one the documentation shows; renaming
  the key in an existing `.mcp.json` changes those names and nothing else, as
  the server never reads it. The same editorial pass rewrote the `--help` text
  and the crate descriptions to mention source code alongside documents, spelled
  the IPv6 loopback `[::1]` throughout the intranet recipe (both spellings were
  and are accepted), and made `groove.toml.example` say in its comments which
  config locations are trusted — the rule itself is unchanged.

### Fixed

- **A PHP file declaring many properties in one statement no longer ends the
  run.** A tags query may report one definition per name over the same bytes,
  and the PHP grammar this project publishes does exactly that for
  `public $a, $b, $c;`. The chunker nests definitions by byte range, and a range
  never ends before itself, so those repeats were recorded as each containing
  the one before it. The chain that produced was as long as the declaration was
  wide, and the recursion that walks it followed. A class declaring three
  thousand properties in one statement — a 22,923 byte file, against a 1 MiB cap
  meant to be the defence — ended `groove index` with a stack overflow, which is
  not a panic and so was never caught and skipped the way an unreadable file is.
  Over the MCP transport the server went down with it. Definitions covering
  bytes an earlier one already covers are now collapsed into one, headed by the
  first of their names; the rest of the names stay in the chunk's text. Where
  such a declaration was small enough to chunk whole, nothing changes. Where it
  had to be split, its pieces were headed by the *last* name and are now headed
  by the first, which `groove index --force` refreshes. See
  [ADR-0018](docs/decisions/0018-one-range-is-one-definition.md).
- **A wide source file no longer loses its tail to the chunk bound.** One file
  may contribute at most 512 chunks, and that bound used to be applied by
  keeping the first 512 and dropping the rest. Since the pieces are sorted by
  position, what it dropped was always the end of the file: everything past the
  512th chunk stopped being searchable while `get_document` went on returning
  the whole file, and nothing but a log line said so. That contradicts
  [ADR-0012](docs/decisions/0012-chunk-code-at-its-definitions-and-fill-the-gaps-by-line.md),
  which promises a file contributes every byte it has whether or not it parses.
  A file over the bound is now chunked by lines instead — the same fallback a
  file nested past the scope bound already took — and tagged
  `parse:too-many-chunks`. The line budget is widened where it has to be so the
  result fits the bound, so both promises hold at once: the file keeps every
  byte, and the index gets a bounded number of chunks out of it. What such a
  file loses is its definition metadata, not its content. The same truncation
  applied to files stopped by the scope bound, and is gone for them too. See
  [ADR-0017](docs/decisions/0017-bound-the-chunk-count-without-dropping-bytes.md).

### Security

- **A grammar plugin can no longer be read from inside the knowledge base.**
  Loading a plugin is executing it, while the knowledge base is — by documented
  design — not a security boundary, so a `grammar_dir` pointing inside it let
  anyone who could write there decide what this process runs. When the resolved
  directory is inside `kb_path`, or is `kb_path` itself, a run that needs a
  plugin now stops and names the input to change (`GROOVE_GRAMMAR_DIR`, the
  config file, or the OS default) rather than loading the library. The rule
  applies whatever the trust of the config, for the reason a relative
  `GROOVE_GRAMMAR_DIR` was already refused outright. Symlinks are judged by
  their target, a directory that does not exist yet is not refused, and a
  knowledge base whose `[parsers].enabled` needs no plugin is unaffected. See
  [ADR-0016](docs/decisions/0016-keep-the-plugin-directory-outside-the-knowledge-base.md).
- **A config found rather than named can no longer choose the golden file.**
  `[eval].golden` names the file `groove eval` and `groove tune` read, and as
  an absolute path it could name any file on the machine; the trust rules left
  it alone. From an untrusted config it is now dropped with a warning, and the
  commands fall back to `<kb_path>/.groove-eval.yml` as they do when the key is
  absent. What a planted path could have exposed was a bounded read (1 MiB)
  surfaced through a YAML parse error, not code execution. `--golden`, and a
  config named with `--config`, still choose the file. The `[eval]` key's
  documentation also said the path was resolved against `kb_path`; it is
  resolved against the config file's directory, as `kb_path` itself is.

### Internal

- **A bare local `cargo clippy` now refuses the clippy lints CI refuses** (AV-26). The workspace manifest sets `clippy::all` to deny, so a clippy warning is an error locally without `-- -D warnings` (rustc warnings such as `unused_variables` still print and pass locally; only CI's `-D warnings` denies those); a toolchain update can therefore stop a local clippy run the same day it stops CI. rustc's `warnings` is deliberately not denied there: cargo forwards `[lints.rust]` to rustdoc, where it would turn every future warn-by-default rustdoc lint into an error, so a plain `cargo build` still reports rustc warnings as warnings.
- **CI adds a second feature-off check that covers every target** (AV-27). `cargo check --no-default-features -p grooveseek` stays as it was, and a second step runs the same check with `--all-targets`, so the tests and grammar fixtures that carry `cfg(feature = "grammar-rust")` are compiled on that path too. The two are kept separate on purpose: building test targets unifies dev-dependency features into the normal targets, so the all-targets step cannot stand in for the production-only one.

## [1.5.0] - 2026-09-04

### Added

- **PHP arrives as a grammar you place.** `groove-grammar-php` is a new release
  asset — one archive per platform, each with its `.sha256`, built from the same
  four targets as groove itself. Download it, check the hash, unpack the library
  into the grammar directory, and add `"php"` to `[parsers].enabled`; a `.php`
  file is then indexed one definition at a time, the way a Rust or Python file
  already was, with `class` / `function` / `interface` / `module` / `field` in
  `symbol_kind` and `lang:php` among the tags. Nothing is downloaded
  automatically and no library is opened unless that key names the language it
  belongs to, exactly as for the grammar published before it.

  **A `const` is not a definition here.** PHP's tags query — the grammar's own,
  travelling with the parse table it was written for — captures namespaces,
  classes, interfaces, traits (as `interface`), functions, methods and
  properties, and nothing else, so `const MAX_NODES = 64;` is filled in by line
  along with the rest of what no definition covers. That is the same shape
  Rust's query has and the opposite of Python's, whose module-level assignments
  are captured; which one-liners are definitions at all has always been the
  grammar's decision rather than groove's. A `.php` file that opens in HTML and
  switches at `<?php` parses, because the grammar taken here is the one upstream
  declares for the `.php` extension rather than its code-only sibling.

## [1.4.0] - 2026-09-04

### Changed

- **A one-line definition is no longer hidden by the quality filter.** The
  filter reads shortness as a proxy for a thin section, and two of its three
  signals fire together on any chunk under 30 characters with no newline in it.
  Chunks from a binary format were already exempt, because a short page or
  slide is the shape of the format; a source-code definition was not, because
  the exemption rode on "is this a binary parser". So `MAXYEAR = 9999` was
  indexed and then filtered out of every default search — and the value is the
  information, indexed nowhere else. A definition is now exempt from the same
  two signals, and the boilerplate signal still applies to it.

  Re-measuring the limitation this retracts is what decided it: across the Rust
  sources of this repository the original finding held, with **no** definition
  under the cutoff carrying anything but a name, while CPython's `Lib/*.py` had
  **721** that did — pickle opcodes, token ids, `stat` flags. v1.3.0 was the
  release that made that reachable, by shipping the first grammar for a second
  language.

  **Name-only declarations (`pub mod x;`, unit structs) come back too**, and
  the documented limitation that said otherwise is gone. They cannot be
  separated: at the default cutoff a chunk falls only when both length-based
  signals fire, so exempting either one lifts both kinds. **Nor can a threshold
  take them back**: an exempt definition scores exactly `1.0`, `min_quality` is
  clamped to `1.0`, and a chunk is dropped only when its score is *below* the
  threshold, so there is no value that removes `pub mod x;` and keeps anything
  else. Exclude them by path instead — a `path_globs` entry beginning with `!`,
  or `tags_any: ["code"]` to ask for the other half — or leave the language out
  of `[parsers].enabled` for that tree. Which one-liners
  are definitions at all is the grammar's decision — Python's tags query
  captures module-level assignments, Rust's captures no constants — so the
  effect differs by language. **An existing index catches up on its next
  `groove index`**: the backfill now revisits chunks carrying a `symbol_kind`
  as well as chunks still holding the column default, and it rewrites only
  `quality_score`, so nothing is re-embedded and `--force` is not needed. See
  [ADR-0015](docs/decisions/0015-let-a-definition-be-short.md).

- **A definition split across chunks no longer ends in a chunk holding only its
  closing brace.** A definition over `[parsers.code].max_chunk_chars` is split
  by lines, each piece keeping the definition's heading and kind, and a split
  whose last cut landed just before the closing brace left a chunk whose text
  was `}` and whose heading was the function's name — which bm25 weights. The
  quality filter hid it, and the exemption above would have started returning
  it. A final piece under the short-content threshold is now folded back onto
  the piece before it. Gap and fallback pieces are unchanged: they carry no
  `symbol_kind`, so they keep taking the length penalties, and a thin tail there
  is deliberately kept rather than merged.

  **An index built before this release still holds any such chunk**, because the
  backfill re-scores what is stored and an unchanged file is not re-chunked. The
  backfill now says so whenever it promotes a short definition chunk, and points
  at `groove index --force` for re-cutting those files.

### Fixed

- **A hit the parent retriever expanded now reports the line range of what
  it returned.** `start_line` / `end_line` / `symbol_kind` were left holding
  whatever the hit chunk arrived with while `content` was rewritten to span
  several chunks, or a whole document — so opening the file at that line
  showed one definition out of the several that came back, breaking the one
  thing the range is documented to guarantee. The range is now derived from
  the chunks the content was actually built from, and all three keys are
  **omitted** when those chunks do not all carry a range; `symbol_kind` is
  omitted once more than one chunk went into the answer, since the text no
  longer describes a single definition. The response schema is unchanged: no key is added or
  removed, no type changes, and omission already meant "this did not come
  from a source file". `parent_retriever` is off by default, so an index
  needs no rebuild and only configurations that turned it on were affected.
  The cap-degraded path is untouched — it hands back the hit chunk's own
  content, so its range was never wrong.

## [1.3.0] - 2026-09-03

### Added

- **groove can load a grammar it was not built with.** A language that is not
  compiled in — everything except Rust — arrives as a small library you
  download and put in a directory, named by the new `grammar_dir` key or by
  `GROOVE_GRAMMAR_DIR`. Nothing is downloaded automatically, and no library is
  opened unless `[parsers].enabled` names the language it belongs to: opening
  one runs its initialisers before a single symbol can be inspected, so groove
  looks up the file by name from a fixed table rather than reading whatever is
  in the directory. A plugin is checked for the ABI version it declares —
  first, and on its own, since every other export is read through the signature
  that version defines — then for the exports it must have, a tree-sitter
  version this build speaks, a tags query that compiles against its own
  grammar, a language name a `lang:` filter can be written against, and exactly
  one valid file extension, which must be the one the enabled id stands for. A
  library found under one language's name that declares another is refused
  rather than registered, so a mispackaged download cannot quietly take a file
  type out of the index and put a different one in. See
  "Placing a grammar plugin" in
  [docs/clients.md](docs/clients.md).
- **Python is the first grammar published this way.** `groove-grammar-python`
  is a new release asset — one archive per platform, each with its `.sha256`,
  built from the same four targets as groove itself. Download it, check the
  hash, unpack the library into the grammar directory, and add `"py"` to
  `[parsers].enabled`; a Python file is then indexed one definition at a time,
  the way a Rust file already was, with `class` / `function` / `constant` in
  `symbol_kind` and `lang:python` among the tags. It is a separate download
  rather than a second compiled-in grammar because every language that is
  compiled in is paid for by everyone, whether or not they index it — see
  [ADR-0013](docs/decisions/0013-compile-in-one-grammar-and-load-the-rest.md).
- **An id that needs a plugin says so, instead of reading as a typo.** Writing
  `"py"` in `[parsers].enabled` used to be answered with the list of supported
  ids, as if it were misspelled. It now names the file to place and the
  directory to place it in — or, on a machine where no such directory can be
  determined, names `GROOVE_GRAMMAR_DIR` instead of a path that does not exist.
  A plugin that is present but unusable is refused with its path and the reason.

### Changed

- **A run that cannot succeed still stops before it creates anything.** Every
  one of the failures above is decided while the parser registry is built,
  which happens before the database is opened and before any model is
  downloaded — so a missing or broken plugin costs you a message, not a
  half-built index.
- **A `groove.toml` that groove merely found cannot choose the grammar
  directory.** `grammar_dir` joins `fastembed_cache_dir`,
  `[transport.http].bind` and `kb_path` as a key that an untrusted config does
  not get to set, because a grammar plugin is native code loaded into the
  process. As with the cache directory, the safe value is applied whether or
  not the key is present: omitting it would otherwise be a way to influence the
  choice by saying nothing. Naming the config with `--config` accepts it as
  written, as before. Refusing a missing grammar is **not** affected by trust —
  the same failure happens either way.
- **A `groove.toml` that groove merely found cannot choose which parsers run
  either.** Guarding only `grammar_dir` guarded the wrong half: naming a
  language in `[parsers].enabled` is what causes a plugin to be looked for at
  all, and the same key can switch on the formats with the widest input surface
  — `pdf`, `xlsx`, `pptx`, `docx` — that an operator had deliberately left off.
  A discovered config now has `[parsers]` ignored with a warning naming what it
  asked for, and the default set, Markdown alone, is used. Unlike the cache and
  grammar directories, an absent key needs no substitute: omitting `[parsers]`
  already means Markdown alone, so there is nothing quieter to fall back to.
  `[parsers.code]` goes with it, having no parser left to configure.
  **If you keep a `groove.toml` beside a project and rely on it to index
  anything but Markdown, name it — everywhere `groove` runs, not only when
  serving:** `groove --config ./groove.toml index --kb-path <kb>`. This matters
  most on `index`, and not because the new index would merely be incomplete:
  `groove index` deletes the documents it did not visit, so a rebuild that
  collects only `.md` **removes every `.txt`, PDF, Office document and source
  file already indexed**. A `PostToolUse` hook fires on the next edit, so for
  anyone using one that is the first thing that happens after upgrading. The
  `rebuild-on-edit.sh` recipe now takes `GROOVE_CONFIG` for this, and the
  `personal` deployment recipe names the config on both `index` and `serve`;
  `intranet-http` already did. A config next to the binary, or one
  `groove service install` placed, is trusted as before and needs no change —
  and `--config` naming a file that is not there is an error rather than a
  fallback to discovery, so do not add it to a setup that relies on the
  binary-side location.

### Fixed

- **One deeply nested source file no longer stalls indexing.** Working out the
  scope a definition sits in means walking to the root of the syntax tree, and
  that walk costs more the deeper the definition is, so the total grows with
  the cube of the nesting: a single 10 KB file of `mod a{` repeated a thousand
  times took 64 seconds to index, and the byte ceiling that was supposed to
  bound this never fired because the file was nowhere near 1 MiB. Since
  `rebuild_index` holds the embedder and the database for its whole run, one
  such file in a knowledge base stopped every request the server had. A file
  holding a definition nested under more than 64 syntax-tree ancestors is now
  chunked by lines rather than by definition, and tagged `parse:too-deep` so
  the choice is visible to a search. The file still contributes every byte it
  has, as [ADR-0012](docs/decisions/0012-chunk-code-at-its-definitions-and-fill-the-gaps-by-line.md)
  promises; what it loses is the definition metadata. The bound counts
  ancestors rather than seconds on purpose — a wall-clock budget would let the
  same file produce different chunks on different machines, and those chunks
  are the index. Definitions in groove's own sources sit under at most 8
  ancestors, so real code has eight times the room it uses. An index built
  before this release keeps its old chunks for files whose content has not
  changed; `groove index --force` rebuilds them. See
  [ADR-0014](docs/decisions/0014-bound-the-chunker-by-the-shape-of-its-input.md).

## [1.2.0] - 2026-08-27

### Added

- **Source code is indexed one definition at a time.** Enable it with
  `[parsers].enabled = ["md", "rs"]`. A function, a struct, a method each
  become their own chunk, carrying the doc comment written above them and the
  scope they sit in, so a hit is something you can act on rather than a window
  that starts mid-body. Everything no definition covers — imports, top-level
  statements, the frame of an `impl` block, and any region the parser could not
  understand — is filled in by line, so a file with a syntax error still
  contributes the definitions around the break instead of collapsing into one
  chunk. Rust is compiled in behind the default-on `grammar-rust` feature,
  measured at just over a megabyte of binary; other languages arrive as
  separate libraries you place, in a later release. See
  [ADR-0012](docs/decisions/0012-chunk-code-at-its-definitions-and-fill-the-gaps-by-line.md)
  and [ADR-0013](docs/decisions/0013-compile-in-one-grammar-and-load-the-rest.md).
- **Search results from source files carry `start_line`, `end_line` and
  `symbol_kind`.** The line range describes the chunk rather than the
  definition it came from — a doc comment pulled in above a function is inside
  it, and a long function split across chunks gives each piece its own — so
  opening the file at that line always shows what was returned. `symbol_kind`
  is the grammar's own word (`function`, `class`, `method`, `constant`, …), not
  the language's keyword, and the set grows as languages are added. All three
  keys are **absent** rather than `null` on anything that did not come from a
  source file, so no prose response changes shape.
- **`[parsers.code].max_chunk_chars`** (default 3500, counted in
  non-whitespace characters) sets the budget for one chunk. A definition that
  fits stays whole; one that does not is split into its nested definitions, or
  by lines when it has none — the usual case for a long function. Changing it
  does not re-chunk files whose content has not changed, since those never
  reach the parser again; `groove index` says so and names `--force`, and keeps
  saying so until the index actually matches the setting.

## [1.1.0] - 2026-08-26

### Added

- **`list_topics` now returns the directory tree beneath each topic.** Every
  entry carries a `children` array: one node per path segment below the
  category and topic, each with `segment`, `file_count` (the documents under
  that prefix, so a parent counts everything beneath it) and its own
  `children`. Root and category-only entries, and topics whose documents sit
  directly in the topic directory, carry `[]`. The tree is built from
  `documents.path`, so a document whose frontmatter `topic:` overrides the
  path-derived topic still contributes the directories after its second path
  segment to the group it was filed under, and siblings are sorted by name so
  the output does not depend on the order SQLite returns rows. This is a field
  addition under the 1.0 freeze ([docs/stability.md](docs/stability.md#mcp-surface)):
  nothing existing changes shape, and the tool still takes no parameters.

  `list_topics_returns_the_directory_tree_beneath_each_group_over_http` in
  `grooveseek/tests/mcp_protocol_surface.rs` reads it back through the
  Streamable HTTP transport from a seeded index, and `segment_tree`'s unit
  tests in `grooveseek/src/db/meta.rs` pin the rules one at a time — the file
  name is not a node, the first two segments are not repeated, a parent counts
  every document beneath it, siblings are sorted. `docs/filters.md` also stops
  saying that `category` can come from a `category:` frontmatter field; there
  is no such field, only `topic:`.

- **A group that starts with `-` is excluded from the search.** `rust -async`
  drops every chunk containing `async` from both halves of the hybrid: the
  full-text half compiles to `("rust") NOT ("async")`, and the vector half
  drops the candidates whose chunk matches the same negative expression, so
  one FTS5 judgement (trigram, case-insensitive, diacritics removed) decides
  the question for both legs. The judgment is made against the same FTS row a
  positive match sees — `heading`, the contextual prefix, and `content`
  together — not the body alone, so an excluded term in a heading also drops
  the chunk. `-"exact phrase"` excludes a verbatim phrase; an unquoted
  `-word` is tokenized with the same rules as the rest of the query, so
  `-再ランキング` also excludes `ランキング` — quote it to exclude only the
  compound. The embedder, the reranker and `match_spans` see the query with
  its exclusions cut out, so a query without one is embedded exactly as
  before. The response echoes what was excluded in
  `filter_applied.excluded_terms`, and a query made only of exclusions is
  refused (`{"error": …}` over MCP, stderr and a non-zero exit on the command
  line, a load error for a golden file). An excluded phrase under the
  three-character trigram floor excludes nothing; the parent retriever may
  expand a hit into text that contains the excluded term, since exclusion is
  judged on the hit chunk, not on content a later expansion adds.
  `a_chunk_holding_an_excluded_term_never_reaches_the_fts_leg` and
  `an_excluded_term_drops_the_vector_nearest_chunk_too` pin the two halves
  against a real FTS5 table. Rationale in
  [ADR-0011](docs/decisions/0011-exclude-a-term-from-both-halves-of-the-search.md).

### Changed

- **What concurrent HTTP clients pay for the search locks is now measured, and
  the docs say so.** [docs/clients.md](docs/clients.md) claimed "~10 qps
  expected for `search`" with nothing behind it. Eight clients at once now have
  a table in [docs/deployment-topologies.md](docs/deployment-topologies.md#concurrent-clients-measured),
  taken with `cargo test -p grooveseek --release --test http_lock_contention -- --ignored --nocapture`:
  `search` throughput moves from ~7 to ~9 qps on a 9,813-chunk corpus and from
  ~12–16 to ~13–20 qps on a 794-chunk one, latency grows about 4.5× at eight
  clients, and a second daemon on a copy of the same corpus adds only 12–32% —
  one query embedding already runs across every core, so the lock is not
  holding idle hardware back. The database side is where cores wait (the graph
  tool keeps one busy), and its share overtakes the embedding at roughly five
  thousand chunks; below that no lock refactor can raise `search` throughput.

  `grooveseek/tests/http_lock_contention.rs` is the instrument: an ignored
  integration test that starts a real `groove serve --transport http`, releases
  N threads from one barrier against `/mcp`, and prints the table with the
  three discriminators the decision needed (one embedding versus one hybrid
  fetch timed in-process, two daemons versus one, CPU per request). It asserts
  only that it measured something — non-empty hits, no failed requests, the
  latencies of a round summing to more than the round took — and runs on the
  three-file fixture in the nightly `--include-ignored` job.

- **A `-` that begins a whitespace-delimited group changed meaning.** Until
  now `-foo` was searched for as the literal token `-foo` (a hyphen is a word
  character, so `sqlite-vec` stays one token — that is unchanged). It is now
  an exclusion. To search for a leading hyphen literally, quote it:
  `"-foo"`. `---`, a lone `-`, and `- foo` are not exclusions. Evaluation
  history is fingerprinted with `fts_query_version` 3 for this release, so
  `groove eval --fail-on-regression` will not compare across the change.

### Fixed

- **The `groove eval` transcript in the quick start now shows what the binary
  prints, on both pages.** [docs/eval.ja.md](docs/eval.ja.md) had translated the
  example without its `Per-query` section, so a Japanese reader was never shown
  the one line that names a query that missed. The English example was not what
  the binary prints either: it lacked the `corpus:` line every run has carried
  since 0.15.0, ended its per-query row with an `expected ... missing` phrase
  the formatter has no code for, gave the row a placeholder id where the real
  one is the first 32 characters of the query, wrote the timestamp with a
  `+09:00` offset where the binary writes UTC, and its aggregate could not have
  come from its own row — one of two queries at `recall@10: 0.00` does not
  average to `recall@10 1.000`. Both examples are now derived from the golden
  file above them: two hits at ranks 1 and 3 for the first query, a miss for the
  second, `recall@10 0.500`, `MRR 0.500`, `nDCG@10 0.460`. The Japanese page
  also gains the sentence on heading-less expected hits and the expansion of
  `nDCG` that its English twin already had.

  `grooveseek/tests/docs_eval_transcript.rs` keeps it that way. It parses the
  golden fence on each page, runs the metric and formatting code the binary
  runs over the hits the example assumes, and requires the transcript fence to
  equal the output character for character. The ranks are the example's
  premise, not a measurement — what the test pins is that the numbers, the
  layout and the row id follow from them. `eval::query_id` is public for it,
  so the row id rule lives in one place.

- **The MCP tool descriptions, and twenty-three sentences that still credited
  rmcp with checks it had stopped performing.** [ADR-0009](docs/decisions/0009-one-dns-rebinding-gate.md)
  moved Host and Origin validation into `groove`, which hands rmcp empty
  allow-lists so it matches nothing; the doc comments around that code, the
  `anyhow::bail!` an operator sees for an `allowed_origins` entry that will not
  parse, and `CONTRIBUTING.md`'s clippy step had not all been told. The two
  that reach a caller are the `description=` strings, which are all an LLM
  client is given: `rebuild_index` refuses a call that arrives during a rebuild
  and did not say so, and `get_connection_graph` returns `snippet` on every
  node plus `truncated` and `truncation[]` on the envelope and named neither.
  Both facts were already on [docs/mcp-tools.md](docs/mcp-tools.md) and missing
  from the only string a client reads.

  `tools/list` now carries an assertion about description content in
  `grooveseek/tests/mcp_protocol_surface.rs`, honest about being a substring
  check: it catches a fact being deleted, not a description drifting from the
  page.

### Removed

- **The `.kb-mcpignore` migration check, and the module behind it.** v1.0.0
  added two `groove doctor` findings about an ignore file left under the name
  the project used before
  [ADR-0007](docs/decisions/0007-rename-the-project-to-grooveseek.md) — and
  said in the same breath that they were for the migration and would go in
  1.1.0. The module doc, the `docs/ARCHITECTURE.md` row and
  [docs/usage.md](docs/usage.md) all carried that date. This is that removal:
  `grooveseek/src/legacy.rs`, the findings it fed
  (`indexed-despite-legacy-ignore` and `legacy-ignore-not-examined`), and
  `ExclusionRules::ignore_only_from_bytes`, which had no other caller, are all
  gone. A `.kb-mcpignore` still keeps nothing out — that is ADR-0007's
  decision and has not changed — but `doctor` no longer opens one to say so.

  `doctor` therefore asks two groups of question rather than three, and
  `doctor::run` takes `(db, registry)` rather than also a `kb_path` and an
  `exclude_dirs`. That signature is internal: `groove doctor` still requires
  `--kb-path` to find the index, and every remaining check, exit code and JSON
  field keeps its name, type and meaning. The tests that covered the removed
  findings went with them — the unit tests in `src/doctor.rs`, two in
  `tests/doctor_cli.rs` (one of them the `#[ignore]` end-to-end run that
  proved the remedy) and the four helpers only those two called.

### Internal

- **Four comments named something other than what the code does.** feature-55
  demoted `build_fts_query` to a `#[cfg(test)]` helper, and two comments
  outside its file still described it as the entry point production calls: the
  whole-query fallback is assembled by `parse_query` into a field
  `query_phrases` does not return, and the round-trip counter a `db.rs` test
  pins sits above the early return where `ParsedQuery::match_expr` gives
  `None`. Two more wrote `QueryDiagnostics::idf_clamped` in plain backticks
  where the paragraph beside them already linked it.

  Which of those names could become intra-doc links was settled by running
  rustdoc rather than by reading, because whether a link resolves depends on
  the module doing the linking and not on the item alone:
  `crate::server::search::MATCH_SPAN_MAX_TERMS` resolves from `server.rs`,
  whose own private `mod search` it is, and not from `db/search.rs`.
  `fallback_whole_query` resolves from nowhere outside `db`, so it stays a
  backtick with its file named in prose. Checking for a generated rustdoc page
  instead answers a different question and gets both of those backwards.

- **The CI command block is now compared with the workflow it copies.**
  `AGENTS.md` and `CONTRIBUTING.md` each carry the commands that reproduce
  CI, and #229 pinned the two copies to each other -- which left the thing
  they are copies *of*, `.github/workflows/ci.yml`, outside the comparison:
  both could drift from the workflow together and agree with each other the
  whole way down. `grooveseek/tests/docs_commands_pinned.rs` now reads the
  workflow's `run:` steps through the same reader as the fenced block and
  requires the two sets of commands to be equal, naming the command and the
  side -- `jobs.clippy.steps[3]`, or the block -- that has it alone. Order
  between jobs is not compared: the block is written cheapest-first for
  someone reproducing CI by hand, and the workflow's jobs run in parallel, so
  neither order is the other's. Order within a job is: `cargo test --test
  index_progress_cli` runs before `cargo test` so that one process warms the
  model cache, and a block that lists them the other way round sends a
  reader into the race that order avoids. A step the reader cannot classify, a `run:` that reads as no
  command, and a line inside a `run:` the reader cannot place are each
  reported rather than skipped, since any of them is a command CI may run
  that is being compared with nothing. Only `run:` steps are read: every
  `uses:` in the workflow today is setup, and the module doc names a check
  written as an action as the thing this cannot see.

  The workflow reader lives in `grooveseek/tests/common/workflow.rs`, and
  `grooveseek/tests/bench_targets_run_in_ci.rs` now reads `nightly.yml`
  through it instead of scanning the file as text -- so a `--bench` name that
  survives only in a comment no longer counts as run, while a line the reader
  cannot place is still scanned as text rather than dropped. Two private
  copies of the repository-root helper, in that test and in
  `diagnostics_stay_ascii.rs`, are folded into the shared one.

- **Every line of a shell block in the documentation is now accounted for.**
  The reader behind the command-copy guards (#229) was checked one block at a
  time: a fenced shell block that yielded no command failed the suite, but a
  block that yielded one command and dropped the rest passed, and because both
  translations dropped the same lines, the guards comparing them compared
  nothing there and stayed quiet. `common::docs::read_block` now returns every
  raw line of a block with what the reader made of it -- an instruction, a
  continuation, a heredoc payload, a blank, a comment, grammar, or unread with
  the reason -- and `command_lines` is a filter over it, so the function that
  decides a line is not a command is the one that says why. A new guard in
  `docs_commands_subset.rs` fails on any line left unread, naming the page,
  the line and the reason.

  Written against today's tree, the guard named thirteen lines in three
  shapes, and the reader learned each: a quoted argument that closes lines
  later (`python -c "` in the Windows quirks skill, `jq '` in the full-audit
  command -- the payload is now part of the instruction, and the `&& mv`
  chained after `jq`'s closing quote is compared for the first time), the arms
  of a `case` (the pattern is a branch condition and `;;` is grammar; what
  stands between them is read), and a PowerShell assignment (`$action =
  New-ScheduledTaskAction ...` keeps the cmdlet, as `NEXT_ID=$(jq ...)` keeps
  `jq`). Before this, a payload line of that `python -c` block was being read
  as a shell assignment.

  What never closes is reported rather than swallowed: a quote open at the end
  of a block, a heredoc without its terminator, a `\` on the last line -- each
  of which used to take every line under it into silence. Four things the old
  reader did are gone, none of which any page relied on: a `\` at the end of a
  comment continued the line, a `<<` inside a comment opened a heredoc, a `\`
  inside an open quote was a continuation, and that last-line `\` vanished.
  The block-against-block count the subset guard's header quotes moved from
  fifteen to sixteen: the `jq` block now names `mv`, and the block above it,
  which runs `jq` alone, is a subset of it.

- **The source layout table in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
  is now compared with the tree.** The table went unrepaired across #195,
  #196 and #197, which each split a module out of `server.rs`, and #212,
  which added `legacy.rs`; a docs-only #214 repaired it by hand, because
  nothing read it. `grooveseek/tests/docs_source_layout.rs` now walks every
  file under each workspace member's `src` and requires both tables to
  describe it: a row of its own, or its directory's row naming it in
  backticks inside that row — the rule #214 worked out by hand, since a match
  by file name hides `server/search.rs` behind `db/search.rs` — or, for a
  member the table describes with a single crate-level row such as
  `crates/groove-svc/`, that row alone. The other
  direction too, compared as written so a wrong case fails on Windows as it
  does on Linux; the English and Japanese tables in the same order; and a row
  the reader cannot classify, or one with a `|` the parser would swallow, is
  reported rather than skipped. The pages as they stood before #214 are
  frozen under `grooveseek/tests/fixtures/docs-history/`, and the test
  requires exactly those four modules to be what it reports there.

  The `main.rs` row no longer copies the subcommand list. README and
  `docs/index` carry it under a sentence the binary's `documented_flags`
  module already compares with `Cli::command()`, and a second copy in a table
  row is what the table just spent four pull requests demonstrating. It
  points at [docs/usage.md](docs/usage.md) instead.

- **A sentence that says it lists every command is now compared with the
  binary.** `README.md`, `README.ja.md` and the two `docs/index` pages each
  open their reference table with "Every command: `index`, `serve`, …", and
  the README once shipped that sentence with `status` missing — nine names
  under a heading that promises ten. The flag guards could not see it: they
  read tokens that begin with `--`, and a subcommand name has no such shape.
  A test in the binary's `documented_flags` module now reads every such
  sentence and requires the enumerated set to equal `Cli::command()`'s
  subcommands, nothing missing and nothing extra; the same test pins
  `groove service <verb>` in both directions against
  [docs/usage.md](docs/usage.md).

- **A command list copied into a second place now fails the test suite when the
  copies disagree.** Three guards under `grooveseek/tests/` read every Markdown
  page the repository publishes. `docs_commands_subset.rs` reports a page that
  tells a reader to run a shortened copy of a command block it already carries;
  `docs_commands_pinned.rs` holds the snippets published in more than one place
  on purpose — the CI commands in [AGENTS.md](AGENTS.md) and
  [CONTRIBUTING.md](CONTRIBUTING.md), the minimal `.mcp.json` in the README and
  [docs/clients.md](docs/clients.md), the hook recipe in
  [grooveseek/examples/hooks/](grooveseek/examples/hooks/) — each marked with an
  invisible `<!-- groove-pin: id -->` and compared as a value rather than as
  characters; and `docs_commands_twins.rs` requires an English page and its
  Japanese counterpart to name the same commands.

  The last of those found what it was built for.
  [CONTRIBUTING.ja.md](CONTRIBUTING.ja.md) still gave Japanese readers a
  four-command line to run before opening a pull request — the shortened copy
  the English page deleted in #228, naming one clippy leg where CI runs two.
  The block it was copied from is on the same page and says so outright, in a
  different section eighty lines up, which is exactly how a copy drifts without
  either half looking wrong. It now points at that block, as the English page
  does.

  Commands compare by identity — program plus subcommand — and not by their
  flags, because a copy drifts in its flags first. The subset rule is
  one-directional for a measured reason: two fenced blocks on one page stand in
  a subset relation fifteen times here today, in `AGENTS.md`, `docs/usage.md`
  and two deployment READMEs, and every one is deliberate, so a symmetric rule
  would report fifteen false alarms on a clean tree.

## [1.0.1] - 2026-08-24

### Added

- **A page about which shape to deploy in.** [docs/deployment-topologies.md](docs/deployment-topologies.md)
  answers three questions the reference pages each answer a piece of: whether to
  let a client spawn `groove` or to leave one running, what residency actually
  buys, and where the same-host boundary comes from.

  It began as an internal note measured against v0.26.0 and was re-measured
  against v1.0.0 before publishing, because the two releases in between changed
  exactly what it was about. `/api/search` — which its benchmark named and its
  fourth open question argued about — no longer exists. Origin validation, which
  it listed as unresolved, ships on by default. All four of its open questions
  were settled before 1.0.0, so they appear as outcomes with the ADR that
  records each one, rather than as questions.

  The measurements are new: a resident daemon answers a search in about 200 ms
  where the CLI takes about 3.1 seconds. The page splits that three seconds into
  three terms and says which two were measured — process and database setup at
  about 35 ms, the search itself at about 200 ms — leaving the model load, about
  2.9 seconds, as the one derived by subtraction. It also says the thing the
  internal note did not: residency is not the same as speed. A first query after hours
  idle took 4.6 seconds, and a CLI search running alongside the daemon dragged it
  from 200 ms to 2 seconds, which is the page's own "one process, one model"
  warning arriving as latency.

  Nothing in it cites a line number. The version it replaced cited eleven, and
  all eleven were wrong within five days.

### Fixed

- **The reranker's documented latency was wrong by two orders of magnitude.**
  `--help` and [docs/usage.md](docs/usage.md) said rerank adds "300–700 ms per
  query on CPU with `bge-v2-m3` over 50 candidates". Measured against 1.0.0 on
  one Windows machine, the same query takes 3.1–3.6 s without it and 74–87 s
  with it through `groove search`, and 0.1 s against 74–79 s through a resident
  daemon. Residency does not help: the daemon builds the reranker at startup, so
  its second and later reranked queries have no model left to load and still take
  74–79 s. The cost is the cross-encoder pass over the candidate pool.

  The number, the `--help` line, and the recommendation table built on the
  number are replaced by the measurement and the conditions it was taken under.
  Nothing about reranking changed — only what the tool says it costs, and
  therefore the advice about when to switch it on.

- **`docs/mcp-tools.md` dated the `rebuild_index` bound to a version that never
  existed.** It said the one-at-a-time refusal arrived in `v0.28.0`; 0.27.0 was
  followed by 1.0.0, so there is no such release. The bound shipped in 1.0.0 and
  the page now says so.

### Internal

- **A Markdown link that no longer resolves now fails the test suite.**
  `grooveseek/tests/docs_links_resolve.rs` walks every `.md` file in the
  repository and checks two things about each relative destination: that the file
  is there, and that an `#anchor` matches a heading GitHub would generate in it.
  It found one, in [docs/stability.ja.md](docs/stability.ja.md), which had
  carried the English page's `#stable` since it was translated — a link that
  opened the right page at the wrong place for anyone who followed it. The
  Japanese anchor is `#コマンドライン`.

  A throwaway script checked this once by hand during the README split and then
  lived in a scratch directory. This is that check in the tree: 70 pages, 489
  relative destinations, 35 of them anchored, 17 of those with Japanese
  fragments.

  The anchor half follows `github-slugger`, the implementation the remark and
  MDX toolchains use to reproduce GitHub's anchors: downcase, delete everything
  outside `[\p{Word}\- ]`, then turn spaces into hyphens. The order is what
  implementations get wrong — `信頼する置き場所 / しない置き場所` loses the slash
  first and keeps *two* spaces, so its anchor carries two hyphens, and a slugger
  that mapped spaces before stripping punctuation would reject a link this
  repository contains. Counted twice, with a second implementation built on a
  different principle (Unicode general categories and a line matcher, against
  this one's `char::is_alphanumeric` and a parser): identical on all 792 anchors.

  Repeats retry their suffix until it is free, so `# Foo`, `# Foo`, `# Foo-1`
  ends `foo`, `foo-1`, `foo-1-1` rather than handing `foo-1` out twice. Which of
  the two GitHub itself does is not documented and cannot be measured (`POST
  /markdown` renders headings without ids); the retry is the side that can only
  ever accept a missing anchor, where the counter can reject a working link and
  stop CI.

  Pages are parsed rather than matched line by line, which is what makes a `#`
  inside a fenced TOML block not a heading and a reference-style link still a
  link, and destinations are read as the URLs they are before they are read as
  paths: the query and the fragment are cut off first (`docs/usage.md?plain=1`
  is a link GitHub's own interface hands out), percent escapes are decoded the
  way GitHub decodes them, and a rooted path — `/x`, `\x`, or the `%2F` that
  decodes into one — is answered as the site-root path it is rather than by
  asking a filesystem that differs between CI and a laptop. A fragment is read
  in the language of the file it lands on: on a page a heading slug or an anchor
  the page names outright with `<a name="…">`, on anything GitHub renders as
  source a line range (`#L10` is checked against the file's length), and on a
  directory the README GitHub shows underneath its file list. Destinations are
  resolved lexically, counting depth from the
  repository root, so a `..` that would climb above it is out of bounds wherever
  the checkout happens to sit — `exists()` cannot ask that, and neither can
  folding the path absolutely, which merely walks up one directory and back down
  into whatever sits beside the checkout. On Actions that is the checkout
  itself, since the path is `work/<repo>/<repo>`. External
  URLs are skipped entirely, on the URI grammar rather than a list of the
  schemes seen so far, so `tel:` and `MAILTO:` are not looked for on disk — a
  guard that can fail because
  someone else's server is down stops being read — and what it cannot catch is
  written down in the test: a link that resolves while the sentence around it
  lies, which is the failure the same README split shipped seven of.

- **A doc comment that names something this tree no longer has now fails CI.**
  `cargo doc --no-deps --workspace --all-features --document-private-items` runs
  as the last step of the `test` job, and `[workspace.lints.rustdoc]` in the root
  `Cargo.toml` denies every warn-by-default rustdoc lint except one. Until now CI
  ran fmt, clippy, check and test, none of which read a doc comment:
  `transport/http.rs` named `admin_host_check` for two days after
  [ADR-0009](docs/decisions/0009-one-dns-rebinding-gate.md) deleted it, and
  PR #219 converted references like it into links that nothing was yet checking.

  Twenty-four references were already broken when the check was switched on, and
  the interesting ones were not typos. `binary_size_exceeded` was the old name of
  `size_cap_exceeded`, cited twice. `Refusal::message` had become
  `Refusal::response`. Six more — `GraphNode`, `inspect`, `is_multiply_linked`
  twice, `read_checked` twice, `recover_db` — sat in module `//!` headers, where
  a bare name does not resolve even to an item defined in the same file; they
  are absolute paths now. The rest were prose that rustdoc was reading as a link:
  a TOML section `[eval]`, an interval `[30,100]`, an `array<string>` that parsed
  as an unclosed HTML tag.

  `private_intra_doc_links` is the one lint left at `allow`. It fires when a
  public item's documentation links to a private one **and that link resolves** —
  the item is there, it is simply not in the published set. This crate's Rust API
  is Unstable by [docs/stability.md](docs/stability.md) and its rustdoc is
  published nowhere, so pointing at the private helper that answers the question
  is the useful thing to write. A name that no longer exists is a different lint,
  and that one is denied: renaming `size_cap_exceeded` while leaving its four
  doc references alone fails the build with four errors.

  `--all-features` is there for the reason clippy runs twice: `test-helpers` is
  default-off and gates documented items, and rustdoc removes a gated item's doc
  comment along with the item. Unlike clippy this needs only one run, because the
  workspace's only `#[cfg(not(feature = ...))]` is in `benches/`, which `cargo
  doc` does not document either way.

  It is a step in an existing job rather than a fourth job. `cargo doc --no-deps`
  wants exactly the dependency metadata `cargo check --all-targets` already
  produced, so it costs one rustdoc pass — 15.8 s over the whole workspace,
  measured — instead of a second dependency build, and it adds no cache entry to
  a repository whose Actions caches already total 13.6 GB against a 10 GB limit.
  Being in that job is also what puts it on all three operating systems, which is
  the point: `service/{linux,macos,windows}.rs` are whole modules behind
  `#[cfg(target_os = ...)]`, so a single-OS doc check would never read two of
  them.

## [1.0.0] - 2026-08-22

### Added

- **`groove doctor` says what an old `.kb-mcpignore` left in the index.**
  [ADR-0007](docs/decisions/0007-rename-the-project-to-grooveseek.md) renamed the
  project with no aliases and no automatic migration, so an ignore file under the
  old name is not read and stops excluding anything at all. What comes back into
  the index is whatever the two gates that still apply admit — the current
  exclusion rules, and whether `[parsers].enabled` opens that extension. Nothing
  said so.

  Two findings, both warnings. `indexed-despite-legacy-ignore` names the indexed
  documents the old file matches that the current rules do not exclude — real
  paths, up to five of them, not a count. `legacy-ignore-not-examined` is what
  comes out when the check could not be completed — the file is there and cannot
  be read, or the filesystem will not say whether it is there at all: **a check
  that could not run is not a check that found nothing**, and reporting the two
  the same way is how a clean bill of health stops meaning anything. Its wording
  claims only that, with what was actually observed carried alongside, because
  one of those two cases never established that the file exists.

  The remedy has three branches, because the destination has three states. With
  the name `.grooveignore` **free**, the fix is a rename. With a working ignore
  file there, it is copying over the lines you still want — never an overwrite.
  And when the name is not free but nothing is being applied from it — a
  directory, a refused link, a file over the cap, or a name the filesystem would
  not answer for — the remedy says that and sends you to the destination first,
  because neither renaming nor copying into it produces an ignore file and the
  documents just reported would stay indexed either way. No branch asks for a
  deletion: a knowledge base whose new file is broken looks identical from here,
  and the old file may be the only copy of the patterns.

  "Free" throughout means the filesystem said so, not that it failed to say
  otherwise. Whether a name is free, taken, or unanswerable is one three-valued
  question with one implementation, asked by both the check and the remedy.

  The old file goes through the same `ExclusionRules` the index walk asks, so
  this is not a second implementation of the exclusion rule; and it is asked
  about documents that are **in the database**, which is what lets the finding
  carry paths instead of the observation that a filename exists. **The check is
  for the migration and is due to be removed in 1.1.0**, in one file.

- **All four front pages open with a banner** — `README.md`, `README.ja.md`,
  and the two `docs/index` pages. It draws what separates this from a plain
  vector store: a semantic path and a lexical path converging on one node, and
  ranked results leaving it for an MCP client — the RRF fusion of the
  sqlite-vec and FTS5 legs.

  **It carries no words.** A wordmark would repeat the `# GrooveSeek` heading
  directly beneath it, a caption strip at this width is illegible on a phone,
  and text drawn into an image is text no screen reader and no translation can
  reach. The `alt` attribute carries the meaning instead, and it is written per
  language.

  Light and dark, chosen by `prefers-color-scheme`, like the logo and the
  screenshot before it. WebP rather than PNG — 33 KB against roughly 1 MB, for
  an image every visitor loads. The PNGs are committed as a fallback, and
  `assets/README.md` says what to swap.

  **That file also stops repeating a claim it could never check.** It recorded
  a report that `raw.githubusercontent.com` serves `.svg` as `text/plain`,
  which is why nothing here references an SVG; the report could not be measured
  when it was written because the host answered 429 all session. Measured now
  against this repository's own files, the host answers `image/svg+xml` — and
  `image/webp` for the banner. Whether GitHub's Markdown renderer would then
  display an SVG is a second question, about its `camo` proxy, and is still
  untested; the PNGs stay for that reason rather than the old one.

  The 56-pixel logo those four pages used to open with is gone, since the
  banner carries the mark at its centre. **No page embeds `assets/logo-*` any
  more** — `/ui` never did, drawing the diamond as a character and its favicon
  as an inline `data:` URI. The files stay: the SVGs are where the mark is
  defined, which is what the banner's colours were measured against.

### Changed

- **`groove status`, `groove service status` and `groove service list` print
  their results on stdout.** All three used to write everything to stderr, so
  `groove status | grep Documents` received nothing — the pipe looked like it
  would work and silently did not.
  [ADR-0008](docs/decisions/0008-declare-what-1-0-freezes.md) declared the
  stdout/stderr split frozen but left these three explicitly unsettled;
  [ADR-0010](docs/decisions/0010-settle-what-the-1-0-command-line-freezes.md)
  settles them, because after 1.0.0 moving them would be a major release.

  A caller redirecting with `2>&1` is unaffected. A caller capturing stderr
  alone now reads nothing where it used to read the counts.

  What stays on stderr is everything that is not an answer: `index`'s progress,
  the confirmations from `service install` / `uninstall` / `tray-install` /
  `tray-uninstall`, and `status`'s "No index found" — which reports an
  inability to answer and leaves stdout empty. The **wording** of these lines is
  still not stable; only the channel is. `groove doctor --format json` remains
  the machine-readable route to `documents` and `chunks`.

- **One implementation now answers `Host` and `Origin` wherever they are
  asked, `/mcp` included.** The two questions had four implementations —
  rmcp's for `/mcp`, and GrooveSeek's own for `/healthz` and for the admin
  routes — fed one list and expected to agree. Measured, they did not: with
  the identical allow-list,
  `Host: user:pw@127.0.0.1:PORT`, `@127.0.0.1:PORT`, `127.0.0.1@localhost`,
  `127.0.0.1:65536` and `localhost:abc` were accepted on `/mcp` and refused
  next door, and the admin refusal bodies were missing the `Forbidden: `
  prefix the others carried.

  **`/mcp` therefore refuses those five spellings now**, where it used to
  answer 200. All are malformed Hosts that no browser or MCP client
  constructs, and the change can only refuse more, never less: no spelling was
  found that rmcp refused and GrooveSeek accepted. Its refusal wording is
  unchanged. See [ADR-0009](docs/decisions/0009-one-dns-rebinding-gate.md).

  **What each route is compared against has not changed**: `allowed_origins`
  still reaches `/mcp` and the admin routes only, the admin routes still match
  `Host` against a loopback-only list of their own, and `/healthz` still
  validates `Host` alone and only when `healthz_public = false`.

  Two consequences worth having on their own: a refused request no longer
  reserves a session seat before being turned away (measured with
  `max_sessions = 1`, a foreign `Host` used to get `429` and now gets `403`),
  and refusal logging on `/mcp` is bounded — rmcp wrote one line per refusal
  with no limit, and the gate carries the same one-line-a-minute budget the
  session limit has used since v0.27.0.

- **An admin refusal no longer repeats the header it refused.** The 403 body
  read `Host 'kb.example.lan' not in admin allow-list`, echoing caller-supplied
  bytes back; `/healthz` next door and rmcp on `/mcp` both say only that the
  header was not allowed. This surface now says the same, and the rejected
  value goes to the log instead, where the operator who can act on it will see
  it.

- **`rebuild_index` refuses a second call while one is running.** A rebuild
  re-embeds the whole corpus while holding the embedder and the database, so a
  second call never ran beside the first — it queued behind it, with `search`,
  `get_document` and `/ui` unavailable for the sum of the two. Nothing bounded
  how many could queue: the session gate lets every non-`initialize` request
  past without taking a seat, so `max_sessions` did not apply, and
  `spawn_blocking` cannot be aborted, so closing the connection did not stop one
  either. A few dozen bytes of request bought a full re-vectorisation, as many
  times over as the caller liked.

  The second caller now gets an error naming how long the running rebuild has
  been going, instead of a wait with no upper bound. **The bound is on the MCP
  tool**: `groove index` runs in its own process and still overlaps a served
  rebuild.

### Security

- **`/ui` and `/api/admin/status` validate `Origin`.** The admin routes are
  served by GrooveSeek rather than by rmcp, so the check that guards `/mcp`
  never reached them: any page open in the operator's browser could call them
  cross-origin. Nothing leaked — they are `GET`s, and a foreign page cannot read
  a response that carries no CORS headers — but nothing kept that true either,
  and the first admin route with a side effect would have inherited the gap.
  They now compare against the same effective `[transport.http].allowed_origins`
  rmcp gets, with a test that asks both surfaces about one origin and requires
  the same answer. As on `/mcp`, a request carrying no `Origin` still passes,
  so the tray, `curl` and the page's own status poll are unaffected.

- **Admin refusals no longer write a log line each.** Bound to a non-loopback
  address, the peer check refuses before anything else looks at the request, so
  a stream of cheap requests wrote an unbounded stream of lines to the daemon's
  log file. The session gate on `/mcp` already thinned its refusals to one line
  a minute, carrying the count of what it stood for; the admin gates now share
  one such budget between them.

- **`/ui` is served with a Content Security Policy and `nosniff`.** The policy
  is `default-src 'none'` plus exactly what the page uses — its inline
  `<script>` and `<style>`, its `data:` favicon, same-origin `fetch`,
  `frame-ancestors 'none'` — so an external script or stylesheet added to the
  page fails there rather than loading. Both headers are attached outside the
  two gates, so refusals carry them too.

- **`h2` was updated 0.4.13 → 0.4.18 to clear RUSTSEC-2026-0258.** It is a
  transitive dependency, reached through `hyper` — and so through `axum`, which
  the HTTP transport is built on — and through `reqwest`, which the model
  downloader uses. No GrooveSeek code calls it directly.

### Removed

- **`groove validate --strict` is gone.** It was accepted and discarded — the
  documentation said so, which made it a promise the binary did not keep: a CI
  job that passed `--strict` believed it had asked for stricter checking and
  had not. Giving it meaning after 1.0.0 would change what an accepted flag
  does, which is a major release; removing it now costs nothing and adding it
  back when `[options].allow_unknown_fields` exists is a minor one. Scripts
  passing it will now fail to parse, which is the visible version of what was
  already happening silently. See
  [ADR-0010](docs/decisions/0010-settle-what-the-1-0-command-line-freezes.md).

- **`kb.path` is gone from `/api/admin/status`, and from `/ui`'s status band.**
  It held the knowledge base's absolute path, which on Windows reads
  `C:\Users\<name>\...` — the operator's account name, in a JSON body and in
  every screenshot of the page most likely to end up in a bug report. Nothing
  consumed it: the Windows tray reads `daemon.pid` and `indexing.active`, and
  the page's own comment claiming the tray needed the field was wrong. What
  identifies a knowledge base to the person looking at it — `kb.documents`,
  `kb.chunks`, `kb.model` — is unchanged. [ADR-0008](docs/decisions/0008-declare-what-1-0-freezes.md)
  puts this surface outside the 1.0 freeze, which is why the removal happens
  now rather than during 1.x.

### Fixed

- **`groove service install` on macOS reports an error instead of panicking.**
  Two `unwrap()` calls in the LaunchAgent backend. Neither is reachable on a
  normal system — `plist_path` always returns a path under
  `~/Library/LaunchAgents`, and a home directory is normally UTF-8 — but
  `install()` returns a `Result` and its caller already handles one, so a panic
  was the wrong way to say either had gone wrong.

- **Every word GrooveSeek writes to stderr is ASCII, and a test now says so.**
  A Japanese Windows console is CP932, where an em dash or a kana arrives as
  mojibake, so [AGENTS.md](AGENTS.md) has required diagnostics to be ASCII since
  v0.25.0. Nothing checked it, and review kept finding the same defect one
  instance at a time.

  **43 messages** contributed characters that console cannot render: the whole
  of `groove service install` / `uninstall` / `status` on all three platforms,
  which spoke Japanese and now speaks English; em dashes in `groove tune`'s two
  notes and two warnings, in three `groove index` PDF refusals, in the two
  `[parsers].enabled` refusals, in a watcher diagnostic, in the poisoned-mutex
  warning and in both PowerShell decoding errors; and the `groove eval` note
  this began with. Only the wording changed — an error that named a file still
  names the same file.

  The rule is about **the words a message chooses, not the data it names**, so a
  note called `日本語のノート.md` still comes out of `groove index` as itself.

  **`groove index --progress` draws its bar with `=>-`** instead of eighth-block
  characters. The bar is drawn to stderr by indicatif, which made it the one
  place the rule was broken by a library's rendering rather than by a message —
  and the one that would have looked worst on the console the rule is about.

  `tests/diagnostics_stay_ascii.rs` walks the workspace source at run time
  instead of naming files, so a new file is covered by existing rather than by
  being remembered.

- **The golden query file and the eval history are read with a bound.** Both
  default to living inside the knowledge base and both were read whole with no
  cap — a stray binary on one of those names was parsed as-is. They now go
  through the same route `.grooveignore` takes, so a hard link, a FIFO, or
  something that is not a regular file is a refusal rather than an unbounded
  read. Symlinks are refused **on Unix only**, which is that route's existing
  and deliberate scope: making one on Windows needs a privilege this threat
  model's attacker does not have, and refusing reparse points there would
  refuse every OneDrive and Dropbox placeholder.

  The **size** caps differ, because the two files differ. The golden is written
  by a person, and 1 MiB is far past what it is for. The history is written by
  `groove eval` and carries every golden query with its hits, once per retained
  run: measured, this repository's own 25-query golden produces **0.598 MiB**
  after ten runs, and the same golden at `limit = 20` produces **1.049 MiB**. A
  megabyte is inside its ordinary range, so the history's cap is 64 MiB.

  **A history that cannot be read now stops `groove eval` instead of reading as
  empty.** An empty history is not inert — the new run is pushed onto it and
  saved back over the same path — so answering "empty" for a file that is
  intact and merely unread would replace every baseline with one run, and
  `--fail-on-regression` would then pass without having compared anything.
  Content that was read and does not parse still starts fresh, unchanged: those
  bytes held no baseline to lose. `--no-history` skips the file entirely.

  A **dangling symlink** counts as a file that is there, for the same reason.
  `Path::exists` follows the link and answers about the target, so a history
  kept on a volume that is not mounted read as absent — and absent is the
  answer that leads to the new file being renamed over the link.

  **And what `eval` writes is now bounded by what it will read.** `history_size`
  bounds the number of runs kept and bounded nothing about the size, so a large
  golden or a high `--limit` could write a history the next run refused —
  `groove eval` producing a file only it could no longer read. Saving now drops
  the **oldest** runs until the result fits, warning when it does; the run the
  next diff compares against is the last to go. If a single run does not fit,
  the save reports that instead of writing it, and says to reduce the golden or
  the limit, or to pass `--no-history`.

  `groove tune` reached the golden through a different function than `groove
  eval` did, so the two are now one: `eval` no longer keeps its own copy of the
  read-and-parse, and a bound added to either is a bound on both.

- **A refusal printed to stderr carried an em dash.** `AGENTS.md` keeps stderr
  ASCII so a CP932 console does not render it as mojibake, and
  `Refused::log_line`'s "not a regular file" message had two — printed from
  `groove index`, from the `.grooveignore` reader, and from `get_document`,
  since each was written. A fourth caller in `eval` is what got it noticed.

  The path in that line is still interpolated as-is: a note named in Japanese
  makes the message non-ASCII whatever the wording is, and escaping it would
  hand the reader `\u{65e5}\u{672c}` where they expected a filename. That
  trade-off is left where it is, and the test that pins the wording says so.

- **The documentation told you to type a prompt command no shipped recipe
  produces.** `docs/mcp-tools.md`, its Japanese counterpart and `prompts.rs`
  all rendered the prompt path as `/mcp__groove__<name>`, but a client builds
  that path from the key **you** wrote in your `.mcp.json`, and all four
  bundled recipes call the server `ai-knowledge`. Anyone who copied a recipe
  was given the wrong command; anyone who chose their own name was given a
  different wrong one. The path is now written `/mcp__<server>__<name>` with
  the note that `<server>` is yours, and a test rejects any concrete name
  spelled into that position.

- **`docs/index.md` had no Japanese counterpart**, though the language policy
  and `Corpus`'s own documentation both said every page under `docs/` has one.
  The landing page's navigation text — the row describing each page — was
  English-only. [docs/index.ja.md](docs/index.ja.md) now exists and the two
  link to each other, and a test walks `docs/` in both directions so a page
  published in one language cannot go missing from the other again.

- **An `allowed_origins` entry without a scheme refused every browser, in
  silence.** `[transport.http].allowed_hosts` takes a bare `host:port` — its
  parser falls back to reading the whole string as a host — and the key beside
  it looks identical but requires a scheme. `allowed_origins =
  ["127.0.0.1:3100"]` was therefore dropped by rmcp before any comparison,
  which left Origin validation switched **on** with nothing to match: every
  request carrying an `Origin` header got 403, including `/ui`'s own search.
  Nothing warned. The "this list names no loopback origin" check strips the
  scheme optionally, so it read the host as `127.0.0.1` and concluded the list
  was fine.

  Such a config is now refused at startup, with a message quoting the entry and
  naming the key that does accept that spelling. **A config that used to start
  will now stop** — with an error you can act on, rather than a server that
  answers 403 to everything. An empty list is still accepted: that one is the
  documented off switch.

  The check runs where the list is consumed — resolving an HTTP transport —
  and nowhere earlier, so it cannot refuse a value that was never going to be
  read. Two earlier placements could. Checking during config loading meant a
  `groove.toml` in a cloned repository could stop every command, because a
  discovered config's `allowed_origins` is discarded as untrusted before it is
  ever used. Checking after that, but still during loading, meant a typo in an
  HTTP-only setting stopped `index`, `search`, `validate` and a stdio server —
  none of which read the key.

  The same list carries a second cost, which cannot be removed. rmcp matches an
  entry with no port against *every* port on that host — wider than RFC 6454,
  where an omitted port means the scheme's default. Writing the port in does
  not fix it: the browser omits the port too, so `http://127.0.0.1:80` would be
  compared against a request that carries none and would refuse the very page
  it exists for. At port 80 the derived default therefore has to include the
  port-less spelling, and a page served from any other local port can reach
  `/mcp`; the server now says so at startup. An entry you write yourself is
  left alone, because `https://kb.example.com` is the shipped proxy recipe and
  means 443.

- **`--path-glob` split its value on commas, which no glob survives.** A glob's
  own syntax uses commas — `docs/{a,b}/**` is one pattern — and the flag cut it
  in half, leaving `docs/{a` to be rejected as an unclosed alternate group. The
  MCP `path_globs` parameter takes an array and never had the problem, so the
  same value worked over one surface and failed over the other: exactly what
  aligning the two was meant to prevent.

  `docs/usage.md` had always described this flag as **(repeatable)** and never
  as comma-separated, so the code was the side that disagreed. `--tag-any`,
  `--tag-all` and `--exclude-paths` keep their commas, which is their documented
  contract — none of those values can contain one meaningfully.

  If you were passing several patterns in one `--path-glob` separated by commas
  — undocumented, and it would have broken on any pattern containing braces —
  pass the flag once per pattern instead.

- **`groove-schema.toml.example` offered two field types the schema refuses.**
  The comment listed `"integer"` and `"date"` among its `type` values;
  `schema.rs` rejects both at compile time, because frontmatter is held as
  strings throughout and neither is implemented. Anyone following the template's
  own documentation met a schema that would not load. The body was always
  right — it already expresses a date as a string with a pattern — so it was the
  comment above it that was wrong. The file is also now in English, matching
  `groove.toml.example`; it was the last shipped example still in Japanese.

### Internal

- **`server.rs` became four files.** The search half is `server/search.rs`,
  document reading is `server/documents.rs`, and the corpus side of the `kb://`
  resource surface is `server/kb_uri.rs`. What stayed behind is the tool surface
  itself — the `#[tool_router]` / `#[tool_handler]` impls, the parameter and
  response types, and `mod tests`.

  No behaviour change: the bodies moved byte-identical and in the order they
  were already in. The only thing that changed was visibility, and only where
  the parent still calls or names something — each `pub(super)` was named by
  `cargo check` after a move that widened nothing, rather than chosen in
  advance.

- **The eval golden has five questions with two right answers, and the quality
  gate stopped averaging them together with the other twenty-five.** No
  behaviour change; the last of the 2026-08-18 audit's test-coverage rows.

  Every golden query named exactly one document, so nothing measured whether a
  search returns several relevant documents when several are relevant. The five
  new ones are built on pairs the fixture corpus already had — the two release
  documents, the two database ones, the two authentication ones, the pair that
  both say when to act before you know why, and the pair an incident write-up is
  assembled from. No documents were added: the golden is never copied into the
  corpus, so a new query cannot change the candidate set the other queries are
  scored against, and the twenty-five re-measure identically.

  **The two groups are averaged separately**, because a query with two right
  answers caps recall@1 at 0.5 and blending them moves the headline number by an
  amount that depends on how many such queries the golden holds rather than on
  whether retrieval got worse — measured, adding five drags the blend from 0.92
  to 0.85 on BGE-small with nothing changed. The four existing floors keep their
  values and are now compared against the group they were measured over.

  On the new group recall@1 is 0.50 on both models — its ceiling — and MRR is
  1.000 on both, because every one of the five puts one of its two documents at
  rank 1. That is exactly the blindness the queries were added for. recall@5 is
  the one that separates the models, 0.80 against 1.00, where on the
  single-answer group the same metric separates them 0.96 against 1.00 and was
  rejected as a gate for that reason.

- **A hybrid search is now held to a fixed number of SQL statements, and the
  two bounds a graph walk is built on are property-tested.** No behaviour
  change; two more of the gaps the 2026-08-18 audit named.

  The performance guard this project had compared wall-clock as a ratio. That
  is right for what it guards and wrong as the only one: timing on a shared
  runner is noise, so it is `#[ignore]`d, runs once a night, and its threshold
  has to be loose enough to survive that runner. Counting statements instead
  costs milliseconds, gives the same answer on every machine, and runs on every
  pull request — and it catches the regression a stopwatch notices last, a
  query issued per candidate, per result or per document.

  `search_hybrid` issues **two** statements: one for the vector leg, one for
  the full-text leg, with the fusion done in Rust over what they returned. Two
  at 50 chunks and at 500, asking for one result and for ten. Counting every
  statement SQLite traces instead gives 175 and 769 — FTS5 reading
  `fts_chunks_docsize` once per row it scores for bm25, which this project
  neither wrote nor wants to change, and a gate over that number would have
  been red the day it landed.

  The graph walk's node budget and seed cap take whatever an MCP client sends,
  including `0` and `u32::MAX`. Both are now generated rather than sampled, and
  the asymmetry at zero is stated as the rule rather than as two examples:
  `max_nodes = 0` is a coherent request and is honoured, while
  `max_seed_chunks = 0` would make an answer indistinguishable from "no such
  document" and becomes 1.

  `.grooveignore`'s `!` is generated too, across nine spellings, every
  hardcoded name, and three depths. Breaking the rule three ways showed what
  that adds: two of the three breakages are caught by the example tests as
  well, and the third — giving `!` gitignore's own precedence, so it wins
  where an earlier line ignored something — passes every example and fails
  both properties, because each example spells its negation `!name` in a file
  with no ignore line at all. The shrunk counterexample is `*` followed by
  `!.git`.

- **The two Origin startup warnings are now checked for what they say and when
  they fire.** They are the only thing an operator gets in two configurations
  that otherwise look like they are working — one where Origin validation is
  off, and one where `/ui` is served but its search is refused with nothing on
  screen to say why. Both are inline conditions rather than predicates, so
  nothing could reach them: neither the wording nor the trigger was tested.

  A third test asserts they stay **quiet** on an ordinary configuration. A
  warning that fires always would satisfy the other two and teach an operator
  to ignore the line.

  The shared stderr drain in `tests/common` keeps its lines now rather than
  discarding them. It has to be that one: a second reader on the same pipe
  would take lines away from the first, and the first is where the bound
  address comes from.

- **Nightly gained a macOS leg, and the launchd backend gained end-to-end
  tests.** `install`, `status` and `uninstall` are reached only from `#[ignore]`
  territory, and nightly ran Linux and Windows — so on macOS none of them had
  ever been executed by anything. That is the same gap AU-09 closed for
  Windows, left open for the third platform.

  Measured on a GitHub-hosted runner before writing any of it: `launchctl
  managername` answers `Aqua`, so the `gui/<uid>` domain the backend bootstraps
  into exists there — which is not a given, since `launchctl(1)` says a GUI
  domain is created at GUI login and other CI fleets report
  `Bootstrap failed: 125` for exactly this. `bootstrap` exits 0, `RunAtLoad`
  really starts the program, and `bootout` cleans up.

  The skip list for the big-model tests moved out of the matrix and into the
  step that uses it, now that two legs share it: a long string written once per
  leg is a string that gets updated once.

- **Four gaps the 2026-08-18 audit named now have tests.** No behaviour change.

  `groove service uninstall` and `status` take `--service-name`; the instance
  name used to be positional on both, and nothing checked that the old spelling
  was **refused** rather than quietly ignored — which would have left
  `groove service uninstall work` removing the instance called `groove`.

  `groove search` reads `rerank_by_default` from `groove.toml`. The decision
  was a pure function with its own tests, none of which could see whether the
  command line handed it the key at all. The new test tells the two apart by
  the shape of `score`: an RRF sum is bounded by `2 / (rrf_k + 1)`, and a
  cross-encoder logit is not on that scale.

  Three boundary inputs: an empty knowledge base, a query far past the 1 KiB
  the MCP surface refuses, and a query made only of characters outside the BMP.
  The long-query test also records where the real ceiling is on that surface —
  Windows caps a whole command line at 32,767 characters, so a 64 KiB query
  fails before the process starts.

- **`docs/stability.md` writes out what a search answers with.** It had
  promised since v0.27.0 that "every field documented today keeps its name,
  type, and meaning" while documenting none of them — a promise with no subject,
  in the document that says what 1.0 freezes. All 28 fields of the `search`
  response are now listed with their type and presence rule, for the MCP tool
  and for `groove search --format json`, taken from the types rather than the
  prose. Three tests hold the table to the response in both directions and hold
  the Japanese table to the English one.

  The tests found the hole on their first run: the table stopped at
  `match_spans` and `expanded_from` without describing what is inside them, so
  five fields sat outside the freeze while looking covered.

  **`low_confidence` is frozen as a field, not as a judgement.** The key is
  present and boolean; the formula, the default threshold, and which queries
  trip it are explicitly outside the freeze. Measured, it tracks how much the
  fused scores are distributed rather than whether the answer is right — on a
  corpus where all 25 golden queries were answered correctly at rank 1 it still
  fired on 14 of them, and reranking can switch it off outright — cross-encoder
  logits often make the mean negative, and the sign check then answers `false`
  whatever the spread was (measured: `false` for all 25 with `bge-v2-m3`). A
  `false` therefore tells a caller nothing when a reranker ran.
  `docs/filters.md` records both limits. No behaviour changed: no corpus-independent threshold exists, so
  moving the default would have swapped one arbitrary number for another.

- **Two `chunks_exact(2)` calls in the PDF parser became `as_chunks::<2>()`.**
  Rust 1.98.0 stabilised `clippy::chunks_exact_to_as_chunks`, and CI installs
  `stable` unpinned, so the lint arrived on its own and turned `-D warnings`
  into a failure on code nobody had touched. `as_chunks::<2>().0` splits
  identically — the trailing odd element goes to `.1` the way `chunks_exact`
  left it in `.remainder()` — and states the pair width in the type, which is
  what both call sites meant.

- **`docs/usage.md` now documents `RUST_LOG`.** Raising the log level is the
  first step in diagnosing a wrong `groove.toml`, a `get_best_practice` that
  reports "not found", or a query that matches less than expected — and the
  variable appeared nowhere a user would look. The new section says which
  target to raise, what each level adds, and what is *not* behind it: the
  chosen config file is logged at `info` already, and `index`'s progress does
  not go through the logger at all.

- **The flag-coverage check no longer reads `docs/decisions/`.** An ADR
  explaining why a flag was removed has to name it, which failed the reverse
  direction of the check — and ADRs are immutable once merged, so the failure
  could not have been repaired, only worked around. `CHANGELOG.md` was already
  excluded for the same reason. This tightens the forward direction rather than
  loosening it: a flag named only in a decision record no longer counts as
  documented, and `every_long_flag_the_binary_accepts_is_documented` still
  passes, so none was relying on one.

- **Three holes in the tests that guard the frozen surface.** The flag-coverage
  check pooled the English and Japanese documentation into one buffer, so a flag
  described in only one language satisfied it — while `docs/stability.md`, the
  page that gives "documented" its meaning, is the English one. Each language is
  now checked separately; both pass, which is the cheapest moment to make sure
  they keep doing so.

  The pairing tables covered two of the six MCP tools. `rebuild_index` now pairs
  with `groove index`, and the tools that have no command behind them —
  `get_document`, `get_best_practice` — declare their parameters and the reason
  they have no second surface, so a parameter cannot appear on any of the six
  unnoticed. `list_topics` is recorded as the one that takes none at all.

  And the pairing rule now checks values, not only names: a flag documented as
  repeatable must not carry a delimiter, and one documented as a comma list
  must.

- **Origin validation is now tested through a running server.** The check
  shipped in 0.27.0 with twenty-five tests, every one of them against the
  function that assembles the allow-list rather than against the server that
  applies it — deleting the call that hands that list to rmcp left the whole
  suite passing. Four tests now bind a server, send real requests, and assert
  what comes back: a foreign origin is refused, a request with no `Origin` is
  not, the server accepts its own bound address, and an empty list really does
  turn the check off.

  They bind with `--bind 127.0.0.1:0` and read the port back, because the
  allow-list is derived from the address the listener *received*; a test that
  supplies the port cannot tell that apart from one that echoes it. And they run
  in ordinary `cargo test`, without `--ignore` and without a feature flag, so a
  regression fails the pull request that causes it rather than the next nightly.

- **`/ui` and the request it sends are now exercised through a running
  server.** The page started searching through `/mcp` in v0.27.0 and nothing
  asserted since that the request it sends is one the server accepts — the
  existing web UI tests are feature-gated and ignored, which is right for the
  ones that build an index and wrong for a check PR CI therefore never runs.
  Five tests, none ignored or gated: the page is served, the handshake-free
  `tools/call` it sends is accepted, dropping the protocol header is refused
  (which is what gives the previous one meaning), `/api/search` is absent from a
  shipped server, and `/ui` refuses a foreign `Host`.

  The request is **read out of the page**, not transcribed: the `fetch` target,
  the method, the headers, and the stringified body with its envelope and
  nesting all come from `callTool`. Anything the reader cannot model stops the
  test rather than being skipped — a computed target, an unrecognised value, an
  option the replay does not implement, a body that is no longer
  JSON-stringified — because a shape it cannot read must never be reported as a
  shape that matches. A transcribed request passes happily while the page it
  claims to describe has changed.

  A separate assertion pins the page to rmcp's `STANDARD_HEADERS`. Both are
  needed: measured, a page pinned to `LATEST` still gets a result, because rmcp
  accepts a handshake-free call on known older versions — so the live test
  alone would not have caught the mistake most likely to be made.

- **The tests no longer choose the port they tell the server to bind.** They
  bound `127.0.0.1:0`, read the number, dropped the listener, and passed that
  number on the command line — leaving a window in which anything else starting
  a server could take it, with a dozen of them running in parallel inside one
  test binary. The helper's own comment called the window theoretical.
  `tests/mcp_protocol_surface.rs` flaked twice in three days.

  They also captured the server's stderr and never read it, and a pipe nobody
  empties eventually blocks the process writing to it — which fits the symptom
  seen: a server that answered `/healthz` and then returned an empty body. The
  watcher spawner already drained, with a comment saying why, but only after
  `/healthz` answered, so the startup window went unread. Reading the assigned
  address requires draining from the moment the child starts, so one change
  closes both.

  Three spawners did it, not one: the shared helper, its watcher variant, and
  `tests/http_transport.rs`, which carried its own copy. `--port` and
  `pick_free_port` now appear nowhere under `tests/`, and the reader that finds
  the address is shared rather than copied — one parser, so a change to the
  server's wording cannot be fixed in one spawner and left in another. The
  flake is intermittent, so this is not shown to have fixed it; what is shown
  is that two known ways for these tests to interfere with each other are gone.

- **No test mutates the process environment any more.** One was left: it set
  `GROOVE_CONFIG_HOME`, asserted, and put it back, with a note saying nothing
  else mutated the environment beside it. True, and beside the point — the
  hazard is not another writer, it is every concurrent reader.
  `TrustRoots::from_env` reads that same variable to decide which directories
  are trusted, so a test calling `Config::discover()` while this one held it
  would have seen `/tmp/groove-test-override` as a trust root, and failed
  somewhere else for a reason invisible from where it failed.

  The judgement now takes its input as an argument — `resolve_config_home_in`,
  matching `Config::discover_in`, which already had this shape. The same move
  applies to `env_dir`'s rule that an empty value counts as *unset*: that rule
  had no test at all, because reaching it meant setting a variable. It is
  `dir_from_env_value` now, and deleting the filter fails a test instead of
  none.

## [0.27.0] - 2026-08-18

### Added

- **The documentation is published as a site.** `docs/` is the GitHub Pages
  publishing source, so the twenty-two reference pages and nine ADRs are
  readable at <https://alphabet-h.github.io/grooveseek/> without cloning
  anything. Both languages are published; every page already linked to its
  counterpart, and `jekyll-relative-links` — on by default — resolves those
  links, so the language switch is the one that was already in the text.

  The repository root was the other possible source and was not chosen: it
  would have published ninety-four Markdown files, thirty-two of them synthetic
  test fixtures, plus the source tree as static files, and would have needed an
  exclusion list maintained against a repository that is mostly not
  documentation.

  Six links inside `docs/` pointed outside it — at
  `grooveseek/examples/` and `groove.toml.example` — and would have resolved to
  nothing on a site whose root is `docs/`. They are absolute now, for the same
  reason the README's images are.

- **The README has a face: a mark, a screenshot of `/ui`, and three badges.**
  [ADR-0007](docs/decisions/0007-rename-the-project-to-grooveseek.md) accepted,
  knowingly, that "GrooveSeek" says nothing about what the product does and that
  searching for "groove" lands in music software — and concluded that this "makes
  the first line of the README load-bearing". The mark is lines of a document
  with the shipped `◆` marking the passage a search found, in the same accent
  the web interface uses; light and dark variants are selected with `<picture>`.

  The badges are CI, latest release, and the licence. There is deliberately no
  crates.io or downloads badge: every crate here is `publish = false`, so both
  would be false.

  Images are referenced by absolute URL rather than repository-relative path,
  because a release archive ships this README without `assets/` — the same
  reason the documentation links were made absolute in the previous change.
  They point at PNG renders rather than the SVG sources: an absolute URL
  resolves to `raw.githubusercontent.com`, which is reported to serve `.svg` as
  `text/plain` so an `<img>` will not render it, and the screenshots are PNG in
  any case. `assets/README.md` records the reasoning and how to regenerate.

- **`[transport.http].allowed_origins`.** Names the browser origins the server
  accepts. Needed when a browser reaches groove through a reverse proxy, because
  the browser then sends the *public* origin and the loopback default will not
  match it. Entries carry a scheme and bracket IPv6, since they are compared as
  RFC 6454 `(scheme, host, port)` triples.

  Setting it **replaces** the default list rather than extending it, matching
  `allowed_hosts`. Keep the loopback entries alongside your public origin if
  browser-based clients also reach you over loopback.

  An empty list disables validation entirely and now warns at startup. Like
  `allowed_hosts`, `healthz_public` and `max_sessions`, the key is **ignored when
  it comes from a config file groove discovered rather than one you passed with
  `--config`** — otherwise whoever can write a `groove.toml` beside the binary
  could name their own origin, or blank the list, and turn the check off.

- **A stability policy: [docs/stability.md](docs/stability.md).** It states what
  1.0.0 will freeze and — more usefully — what it deliberately will not. Without
  it, tagging 1.0.0 would promise that everything observable stays fixed until
  2.0.0: 408 public Rust items across 24 modules, 138 command-line flags, 6 MCP
  tools, 11 configuration sections, and a SQLite schema.

  Stable from 1.0.0: subcommand names and documented flags, exit codes, the
  stdout/stderr split, the JSON from `search` and `graph` (fields may be added, so
  ignore ones you do not recognise), MCP tool and prompt names with their schemas,
  the `kb://` resource scheme, `/mcp` and `/healthz`, configuration keys and
  defaults, the default embedding model, and the names written into your
  filesystem.

  Explicitly **not** stable: `/ui` and `/api/*` (loopback-only admin surface, due
  to be rebuilt), all human-readable text output, the internal database schema, log
  wording, and the Rust API. Reasoning: [ADR-0008](docs/decisions/0008-declare-what-1-0-freezes.md).

### Changed

- **`groove service uninstall` and `service status` take `--service-name`
  instead of a positional.** `install`, `tray-install` and `tray-uninstall`
  already named the instance with a flag, so the same thing had two spellings —
  `install --service-name work` against `uninstall work`.
  [docs/stability.md](docs/stability.md) freezes subcommand positionals as well
  as long flags, which would have kept both forever, and a positional cannot be
  taken away afterwards at all.

  The two also gained the name validation the other three already had. A name
  `install` refuses can never have been installed, so nothing that used to work
  stops working.

- **`docs/stability.md` now says what it freezes, rather than leaving it to be
  inferred.**

  *Which flags.* The promise is scoped to the `groove` binary and to flags this
  documentation describes — and "documented" is now checked by a test rather
  than assumed. Two flags were undocumented and would have been left unfrozen by
  accident: `groove validate --schema`, the only way to point validation at a
  schema that does not sit beside the knowledge base, and `--fail-fast`. Both
  are written up in [docs/usage.md](docs/usage.md) now.

  *Which output.* Every subcommand that takes `--format` is listed in one of two
  groups, because nine of them were in neither and silence reads as a promise.
  The JSON of `search`, `graph`, `doctor` and `validate` is stable, as is
  `validate --format github`. Text output is not, from any subcommand; neither
  are `graph --format dot` and `--format svg`, which are drawings; neither is
  the JSON of `eval` and `tune`, whose numbers are expected to improve — `eval`
  already stamps its history with a `metric_version` for that reason.

  *Which channel.* The stdout/stderr split is stated as it actually is. Six
  subcommands produce a result on stdout; `index`, `status` and `service` write
  everything to stderr, so `groove status | …` receives nothing. That was true
  before and the document said otherwise.

- **The command line and the MCP tools now use the same noun for the same
  thing, and [docs/stability.md](docs/stability.md) says which parts of the two
  surfaces correspond.** Both are frozen at 1.0.0, so this is the last release
  that can move either one.

  Two names were one concept called two things. `groove graph --exclude` is now
  `--exclude-paths`, matching the tool's `exclude_paths`; and the tool's `path`
  is now `start`, matching `groove graph --start`. The tool took the flag's word
  rather than the other way round, because `--path` beside `--kb-path` reads as
  the corpus, and `get_document` keeps `path` for the document it fetches.

  What remains different is deliberate, and is now written down instead of being
  inferred: a repeatable flag is singular where the array it fills is plural
  (`--path-glob` / `path_globs`, `--tag-any` / `tags_any`), tool names and
  subcommand names do not correspond at all (`get_connection_graph` is
  `groove graph`), and `rerank` is a per-call boolean while `--reranker` picks a
  model. Neither shape is unusual — `gh --label` fills the REST API's `labels`,
  and `docker --publish` fills Compose's `ports` — so the rule is that the
  mapping is predictable, not that the strings are equal.

  *Values* are held to a stricter rule, because a name that differs costs a
  lookup while a value that differs fails the call outright: `seed_strategy` now
  takes `all_chunks` and `all-chunks` on both sides. Copying either spelling
  from one surface to the other used to be rejected — by clap on one side and by
  `unknown seed_strategy` on the other. There is one table of accepted
  spellings and both parsers read it, so a strategy cannot become reachable on
  one surface only; `--help` still advertises the one spelling the command
  line's own conventions produce.

  A test pins the pairing itself. Adding a parameter to either surface fails
  until the table names its counterpart or records why it has none, which puts
  the question in front of whoever adds it while the answer is still free.

- **`docs/ARCHITECTURE.md` stopped calling `/ui` a disposable placeholder.** It
  still described the file as "a disposable placeholder — a proper redesign is
  expected in Phase 3+" after that redesign had shipped.

- **`/ui` shows the knowledge-base path the way it was typed.** Windows
  canonicalisation returns an extended-length path, so the status band read
  `\\?\C:\notes` where the operator had passed `C:\notes`. The prefix is now
  stripped for display only; `/api/admin/status` still returns what it returned,
  because the tray reads that field too.

- **The README is an entry point again, and the reference it used to carry now
  lives under `docs/`.** It had grown to 1,057 lines, of which 1,004 — 95% —
  were configuration, CLI and client reference that a first-time reader has to
  scroll past to reach "what is this and how do I install it". Those five
  sections moved verbatim into `docs/configuration.md`, `docs/usage.md`,
  `docs/clients.md`, `docs/mcp-tools.md` and `docs/behavior.md` (each with its
  `.ja.md` pair), and the README is now 112 lines: what it is, how to install
  it, a quick start, and an index of the rest.

  **Links into the old sections change.** Anchors that pointed at, say,
  `README.md#config-file-discovery` now live at
  `docs/configuration.md#config-file-discovery`; the section names and their
  anchors are unchanged, only the file is. Everything inside the repository
  that referenced them was updated in the same commit.

  Two things are read outside the repository and were handled separately: a
  release archive ships the binary and this README but no `docs/`, so the
  Documentation section says so and gives an absolute URL, and `groove --help`
  now names that URL rather than a path the reader may not have.

- **`/ui` is the operator's view of their own server, and it searches through
  `/mcp`.** It shows a status band — version, documents, chunks, model, watcher,
  uptime, pid, indexing progress — over a search box, replacing a placeholder
  that said "MVP" and "to be redesigned" in its own markup while the project was
  preparing to call itself stable. Still one file, no external requests, and
  every string out of the knowledge base placed with `textContent`.

  Routing its search through `/mcp` rather than a private endpoint means the
  page exercises the same surface an external client would, and **puts `/ui`
  under `Origin` validation for the first time**. With the default list it
  works; an `allowed_origins` that names only a public origin leaves the page
  served but unable to query, and the server now warns about that at startup
  rather than leaving a silent 403 on screen.

- **`grooveseek` is marked `publish = false`.** The Rust API is not part of the 1.0
  promise, and `cargo package` cannot succeed anyway while the workspace uses
  unversioned path dependencies. `cargo publish` now refuses rather than relying on
  a documentation note. `[package.metadata.dist] dist = true` was added in the same
  change, without which cargo-dist would silently stop shipping the main binary.
- **Configuration files are declared not forward compatible.** Unknown keys stay an
  error, so a 1.0.x binary will refuse a configuration written for 1.1. The
  alternative would let `modle = "bge-m3"` index a knowledge base with the wrong
  model behind a single warning on a daemon's stderr.
- The README titles now name the product (**GrooveSeek**) rather than the command
  (`groove`).
- **[docs/stability.md](docs/stability.md) now says where GrooveSeek is meant to
  run.** Having no authentication is a design position, not a gap awaiting work,
  and saying so is what makes the rest of the policy coherent: the HTTP transport
  expects to be reached from the same host, with the network boundary owned by a
  container, a reverse proxy, or the application that puts a face on the knowledge
  base. Non-loopback binds stay allowed — a container has to bind one or published
  ports never reach it — but they mean you have taken that boundary on yourself.
- **"Is this address loopback?" now has one answer instead of three.** The admin
  router unwraps IPv4-mapped IPv6 (`::ffff:127.0.0.1`) and treats it as local;
  `groove serve` asked `IpAddr::is_loopback`, which says no; and
  `groove service install` matched on string prefixes. So binding to a mapped
  loopback address was refused as "network exposure" without `--i-know`, while
  a peer arriving from that same address was being let into `/ui`. All three
  now call one predicate, and **`--bind [::ffff:127.0.0.1]:PORT` no longer
  demands `--i-know`** — it is a loopback address, and the rest of the server
  already behaved as though it were. Nothing else changes: every other address
  the old predicates already agreed on.
- **The refusal printed for a non-loopback `--bind` now states the consequence.**
  It used to say groove "has no auth" and that exposure "is dangerous", which
  leaves the reader to work out what is actually at stake. It now says that
  anything able to reach the port can read the entire knowledge base, and that
  `Host` validation and the session cap are not authentication. Same text in
  `groove serve` and `groove service install`.
- **The admin web surface is now documented as scheduled to go away.**
  `docs/stability.md` records the intent to retire `/ui` during 1.x, once a
  client that speaks `/mcp` exists — browsing belongs there, where every tool
  and every search parameter is reachable and the surface is already stable.
  `/api/admin/status` stays: it reports operational state (version, pid,
  indexing progress) that does not belong in a tool surface built for language
  models. Both remain unstable, so this is notice rather than a promise.

### Fixed

- **The intranet-HTTP recipe never mentioned `allowed_origins`.** That release
  adds Origin validation and turns it on by default, and the recipe it matters
  most for — a reverse proxy terminating TLS in front of the server — explained
  only the `Host` half. Following it as written left every browser-based client
  refused with no indication why. The config template, the threat table and the
  nginx step now name the key and say that a browser behind a proxy sends the
  *public* origin.

- **`docs/behavior.md` said groove has no authentication "yet".** That reads as a
  promise; [docs/stability.md](docs/stability.md) states the opposite — no
  authentication, by design, with the boundary belonging to whatever runs in
  front. A page describing behaviour and a page defining the 1.0 surface must not
  disagree about a security posture.

- **`docs/stability.md` froze an environment variable the binary does not read.**
  `GROOVE_BIN` is a variable of the shipped example hook. The three the binary
  actually reads are `GROOVE_CONFIG_HOME`, `GROOVE_TRAY_LOG`, and fastembed's own
  `FASTEMBED_CACHE_DIR`, which is not ours to freeze. Same shape as the
  `--verbose` entry below, found the same way — by checking the list against the
  code rather than reading it.

- **`groove search` ignored `rerank_by_default`.** The key decided whether
  `serve` reranked every call; the command line did not read it at all. One
  `groove.toml` carrying `reranker = "bge-v2-m3"` beside
  `rerank_by_default = false` therefore reranked from the CLI and did not rerank
  from the server — and three of the shipped deployment recipes are that exact
  pair. The difference is not subtle: measured here on a warm cache, the same
  query took 7 seconds without the cross-encoder and 72 with it.

  **This changes behaviour.** With `rerank_by_default = false` next to a
  `reranker`, `groove search` no longer reranks. Naming a model on the command
  line opts a single query back in — `--reranker bge-v2-m3` — and
  `--reranker none` opts a single query out, which is how a CLI argument has
  always related to the file. No `--rerank` flag was added for it:
  [docs/stability.md](docs/stability.md) freezes the MCP `rerank` parameter as
  the per-call boolean and `--reranker` as the model picker, and a `--rerank`
  one letter away from it, taking a different type, would be frozen beside it
  at 1.0.0.

  The decision now lives in one function both surfaces call. Each still spells
  its own per-call override — a parameter on one side, naming a model on the
  other — but what an override *means*, and what happens without one, is a
  single expression. Writing that twice is how the two came apart to begin with.

  `groove eval` keeps reading only `--reranker`, deliberately: its run
  fingerprint records the model and not this key, so honouring it would let two
  runs carry the same fingerprint while measuring different pipelines — and
  `--fail-on-regression` picks its baseline by fingerprint equality.

- **`--min-confidence-ratio` accepted `nan` and `inf`.** A non-finite ratio
  compares false against every score, so a value passed in order to *tighten*
  the low-confidence check switched it off instead. The JSON echo could not
  report that either: serde writes a non-finite float as `null`, and the
  null-stripping pass then drops the key, leaving output with no trace of the
  override. The flag now requires a finite value `>= 0.0` — `0.0` is still how
  the check is disabled — and rejects before any model is loaded.
  `[search].min_confidence_ratio` in `groove.toml` is held to the same rule by
  the same predicate, which matters because that is the path `serve` reads. The
  MCP parameter is unchanged: it cannot refuse a value mid-conversation, so it
  substitutes — a non-finite ratio is logged and replaced by the server's own,
  and a negative one is clamped to `0.0`.

- **`docs/usage.md` said the CLI and the MCP tool answer with the same JSON.**
  The wrapper is the same — `results`, `low_confidence`, `filter_applied` — but
  the hits are not: an MCP hit also carries a `uri` when the document is one the
  server will hand over, and a CLI hit never does. The sentence now says which
  part is shared and links to where the `uri` rule is written down.

- **`docs/stability.md` described a flag that does not exist.** It offered
  `--verbose` as the way to get more detail; `groove` has never had one.
  Verbosity comes from `RUST_LOG`, which appeared nowhere in the documentation.
  The paragraph names the real mechanism now.

### Removed

- **`/api/search`.** It accepted `query` and `limit` — 2 of the 17 parameters
  the MCP `search` tool takes — so `/mcp` was already the better endpoint for
  anything outside the process, and `/ui` uses `/mcp` now. The endpoint was
  declared unstable in [docs/stability.md](docs/stability.md), and this removes
  it before 1.0.0 rather than during it.

  If you were calling it directly, `/mcp` answers the same query with the whole
  parameter set and no session handshake — see the request shape in the
  `/ui` source (`grooveseek/src/transport/webui_index.html`), which is now the
  smallest working example of an MCP client over Streamable HTTP.

### Security

- **The HTTP transport now validates the `Origin` header, which it never did.**
  The MCP specification's Streamable HTTP section states that a server *"**MUST**
  validate the `Origin` header on all incoming connections to prevent DNS
  rebinding attacks"*. rmcp implements the check but defaults it to an empty
  list, which means *do not validate*, and groove never set it — so every release
  up to and including v0.26.0 accepted any `Origin`. Measured against a running
  v0.26.0 daemon: `Origin: http://evil.example` was answered normally.

  The default is now the loopback origins for whichever port is bound
  (`http://localhost:PORT`, `http://127.0.0.1:PORT`, `http://[::1]:PORT`).

  **This does not break existing clients.** Per RFC 6454 a request that carries
  no `Origin` header passes, and ordinary MCP clients, the tray and `curl` send
  none. What it stops is a web page open in the operator's own browser reaching
  `/mcp` cross-origin. It is not authentication, and groove still has none.

  **It covers `/mcp`, and `/ui` searches through `/mcp`** (see below), so this
  list decides whether the built-in page can query. `/api/admin/status` has no
  `Origin` check of its own; it is restricted by requiring a loopback peer,
  which is not configurable.


## [0.26.0] - 2026-08-17

### Changed

- **BREAKING — the project is now GrooveSeek, and the command is `groove`.**
  The old name collided inside its own category (`github.com/moikas-code/kb-mcp`
  is also a knowledge-base MCP server) and bound the product to one of the two
  ways it is read — a browser opening `/ui` is the other. The rename lands now
  because the name is written into your filesystem, and after 1.0.0 changing it
  would mean carrying a "look for the old name too" layer for all of 1.x.
  Reasoning and the candidates that were measured and rejected:
  [ADR-0007](docs/decisions/0007-rename-the-project-to-grooveseek.md).

  **There is no automatic migration, and no aliases.** A 0.26.0 binary does not
  see anything left by 0.25.0. To carry an install over:

  | Old | New |
  |---|---|
  | `kb-mcp` (command) | `groove` |
  | `kb-mcp.toml` | `groove.toml` |
  | `.kb-mcp.db` | `.groove.db` |
  | `.kb-mcpignore` | `.grooveignore` |
  | `.kb-mcp-eval-history.json` | `.groove-eval-history.json` |
  | `.kb-mcp-eval.yml` | `.groove-eval.yml` |
  | `KB_MCP_CONFIG_HOME` | `GROOVE_CONFIG_HOME` |
  | `KB_MCP_TRAY_LOG` | `GROOVE_TRAY_LOG` |
  | `KB_MCP_BIN` | `GROOVE_BIN` |
  | `KBMCP_BENCH_KB` | `GROOVE_BENCH_KB` |
  | `kb-mcp-svc` / `kb-mcp-tray` | `groove-svc` / `groove-tray` |
  | `<config_dir>/kb-mcp/<service>/` | `<config_dir>/groove/<service>/` |

  Renaming the files is enough — the formats did not change, so the index does
  not need rebuilding. A service registered by `kb-mcp service install` must be
  uninstalled with the **old** binary before `groove service install` is run;
  the new binary does not know the old registration exists.

  `.mcp.json` entries need their `"command"` updated to `groove`. The MCP server
  now identifies itself as `grooveseek` in `serverInfo.name`.

### Fixed

- **The watcher missed every file inside a directory that was newly created
  under the knowledge base — on Linux.** Copy a folder of notes into a watched
  KB and its contents stayed unindexed until the next full `groove index`; the
  directory event arrived, the files' did not.

  This is not a debounce or a deadline: the events are **unobservable**. inotify
  watches are per-directory, so a file written into a directory that was created
  microseconds earlier is reported by no watch at all — not the parent's, which
  only names the directory, and not the new directory's, which is registered too
  late. Measured on Ubuntu 22.04 with raw inotify: the file was on disk 0.79 ms
  after `mkdir`, and the earliest a watcher could register the new watch was
  2.41 ms. Nothing inside `notify` recovers it, so the watcher now looks inside
  a directory once when it appears.

  Windows was never affected — `ReadDirectoryChangesW` watches the subtree from
  a single handle — which is why this survived unnoticed until a Linux-only CI
  failure.

  What gets indexed is decided by the **full index walk's** filter, now reachable
  for a subtree, so a directory drop and a later `groove index` agree. The count
  is logged: a directory drop is never a silent bulk index.

## [0.25.0] - 2026-08-16

### Added

- **`kb-mcp graph --format dot` and `--format svg`** (E-3). The walk's value is
  its shape, and neither existing format showed it: `json` and `text` list the
  same nodes without saying where the search branched.

  `dot` emits a Graphviz program to pipe at `dot -Tsvg`, open in a DOT viewer,
  or paste into a web one. `svg` is a finished drawing that needs **nothing
  installed** — which is the point of having it. Nodes are coloured by BFS
  depth, edges carry the similarity score, and both formats **state when a limit
  cut the walk short**, so a picture is never read as the whole neighbourhood.

  **No drawing dependency was added.** A general graph would need a layout
  engine, but this one is a tree — each node carries a single `parent_id` and
  the walk never reaches a node twice — so depth becomes the column and sibling
  order the row, in one pass. The candidate crate was also last published 16
  months ago; not needing it at all is the better answer.

  The formats live on a `graph`-only enum. Sharing `search`'s would have grown a
  `search --format dot` with no graph to draw.

  Escaping is worth a note for anyone extending this: the DOT grammar says the
  only escape inside a quoted string is `\"`, so a backslash is **not** an escape
  character to the lexer — while the label renderer does read `\n` and `\l` as
  directives. On the reference corpus 74 of 8773 headings contain a double quote
  and 4 contain a backslash, so both paths run on the first real graph rather
  than in theory.

## [0.24.0] - 2026-08-15

### Added

- **`kb-mcp eval` reports a corpus that quotes its own golden set** (D-12).

  If you keep notes about the evaluation inside the knowledge base being
  evaluated, a note that quotes a golden query verbatim becomes the strongest
  match for that query — it takes the top slot and pushes the labelled answer
  down. **The more you write about the evaluation, the harder it is to pass**,
  and until now nothing said so; the one case found on the reference corpus was
  noticed only because someone happened to read the per-query rows.

  Each run now scans the indexed corpus once and reports documents that quote
  **two or more distinct golden queries** verbatim, on stderr and in
  `--format json` under `findings`. **The exit code is unchanged** — a quote is
  either a note that leaked in or the source the query was written from, in
  which case the document belongs in that query's `expected`, and only the
  author of the golden set can tell which.

  Requiring two quotes rather than one is the whole design, and it is measured:
  golden queries are often topic names (`cross-encoder`, `torch.compile`), which
  appear verbatim in the documents explaining them, so reporting single matches
  produced **8 findings, all false positives**, on a healthy 662-document
  corpus — where the rule as shipped produced exactly one, and it was the note
  that was in fact documenting the golden set. Reasoning:
  [ADR-0006](docs/decisions/0006-report-a-corpus-that-quotes-the-golden-set.md).

## [0.23.0] - 2026-08-15

### Added

- **`kb-mcp doctor`** (D-8). Asks the index whether it is in the state it should
  be, and reports; it never repairs.

  Search reads three tables that have to agree about a chunk — its text, its
  embedding, its full-text row. **When they stop agreeing nothing errors.** A
  chunk with no embedding is simply never a vector hit; one with no full-text
  row is never a keyword hit. That this happens is not hypothetical —
  `backfill_fts` exists precisely to repair it — but until now the only way to
  discover it was to run a full index and watch the repair go by.

  It also explains what the MCP resource surface is holding back: an extension
  no longer in `[parsers].enabled`, a document larger than a resource read
  returns, or a size not recorded yet because the document was indexed by an
  earlier version. Those answers come from calling the server's own
  `paths_with_unregistered_extension` and `ServableRules` rather than
  recomputing something equivalent — a doctor that answers a slightly different
  question than the server is worse than no doctor.

  Report on stdout, `--format text|json`, exit `0` (nothing to report), `1`
  (findings), `2` (could not run — usually no index). Each finding carries the
  command that fixes it. **Not implemented on purpose**: a `--fix` flag. The
  narrower version of this contract already exists and already says report,
  suggest `kb-mcp index`, never delete.

  Like `search` and `eval`, it opens the database, and opening one applies any
  pending schema migration — read-only about its findings, not about the file.

### Fixed

- **A document the resource surface offered could be one a read refuses.**
  Indexing accepts 50 MiB of text; `resources/read` returns at most 1 MiB. A
  Markdown or plain-text document in between was indexed, listed under its topic
  group, given a `uri` on its `search` hits — and refused when a client followed
  that link. v0.22.0 recorded this as a known limitation because the only way to
  know a file's size was to stat every indexed file on every listing, which
  would have made an offer a live filesystem probe rather than a property of the
  index.

  The index now knows the size. `documents` gains a nullable `size_bytes`,
  written wherever a document row is written, and the predicate that decides
  what is offered applies the **same** per-extension cap a read applies —
  `max_bytes_for`, the chooser `load_document_blocking` already passes to
  `read_checked` — so the listing and the read cannot enforce different limits.
  A binary document over the text cap is still offered, because a read truncates
  its extracted text rather than refusing it. Reasoning:
  [ADR-0005](docs/decisions/0005-record-document-size-in-the-index.md); the
  principle it preserves is
  [ADR-0004](docs/decisions/0004-resource-reads-are-bounded-by-the-index.md)'s.

  `resources/list` and the `uri` on a `search` hit are now one predicate rather
  than two calls that happened to agree. They each tested the parser registry
  separately, which was harmless only while that was the whole rule; adding the
  size condition to one of them is exactly what would have produced the defect
  being fixed. The hit itself is unaffected either way — an unservable document
  stays findable and simply carries no link.

  A file that **grows past the index cap** after being indexed is refused and
  its new size recorded, by the full run and the watcher alike. A refusal
  preserves the row, so otherwise the recorded size would stay the last one
  small enough to index while the file became one no read can return. This is
  knowable — kb-mcp stat'd the file in order to refuse it — unlike a file
  deleted or replaced after indexing, which a listing still cannot answer for.

  **Existing indexes**: the column is added on open with every row NULL, which
  means "not recorded" and is treated as servable, so nothing disappears from a
  listing after an upgrade. One `kb-mcp index` fills it in **without
  re-embedding**: the sizes come from the disk scan, so documents whose content
  hash is unchanged — which is all of them, on a knowledge base that was just
  upgraded — are backfilled even though that path writes no document row.

## [0.22.0] - 2026-08-15

### Added

- **MCP resources** (B-2), under the `kb://` scheme.

  `resources/list` returns one entry per **topic group** — the first one or two
  path segments, the same derivation the indexer uses for `category` and
  `topic` — not one per document. A knowledge base has hundreds of documents but
  tens of groups, and a listing is what a client fetches on every connect.
  Individual documents stay reachable through the `kb://doc/{path}` template and
  through the **`uri` field now on every `search` hit**; the specification
  permits handing back links to documents a listing never enumerated.

  **A read is bounded by the index.** A document is served only if it is
  indexed, and then only through the same checks `get_document` applies. That is
  *narrower* than `get_document`, which serves anything under `kb_path` with a
  registered extension — a resource is something the server offered, so serving
  a URI that was never on offer is a different operation. `.kb-mcpignore`d
  documents are therefore absent from resources while remaining readable through
  `get_document`, which leaves ADR-0003's contract exactly as it was. Reasoning
  in [ADR-0004](docs/decisions/0004-resource-reads-are-bounded-by-the-index.md).

  The guard sequence now lives in one function that both `get_document` and
  `resources/read` call, rather than being written twice.

  Content comes back as text with the media type of what is served —
  `text/markdown` for Markdown, `text/plain` for anything delivered as extracted
  text. A PDF is served as the text kb-mcp extracted from it, so it is not
  described as a PDF. Extraction above 1 MiB is truncated, as it already was for
  `get_document`; since a resource read has no envelope to put a `truncated`
  field in, it appends a marked notice rather than presenting a prefix as the
  whole document.

  `search`'s result gains one field and changes shape in no other way: the MCP
  result is still a single text content block carrying the same JSON, so
  existing clients are unaffected. The field is omitted for a hit whose
  extension the active parser registry no longer covers — such a row stays
  indexed and stays in the results, but no read would open it, so the honest
  answer is no link rather than a broken one. The same filter decides what
  `resources/list` offers.

  Not implemented: `resources/subscribe` and
  `notifications/resources/list_changed`.

- **MCP prompts** (B-3). Four of them, surfaced by clients as commands the user
  picks — Claude Code renders them as `/mcp__kb-mcp__<name>`:

  | Prompt | Arguments |
  |---|---|
  | `summarize_topic` | `topic` (required) |
  | `deep_dive` | `question` (required) |
  | `whats_new` | `since` (optional ISO date) |
  | `find_gaps` | `topic` (optional) |

  Each exists because the tools alone do not say how to combine them: `search`
  never tells a caller to expand its best hits with `get_connection_graph`, or
  that a `low_confidence` flag means the answer should say so. All four are
  plain text and share one set of citation rules — cite the `path` of every
  document used, surface `low_confidence` rather than answering through it, and
  say when the knowledge base is silent instead of filling the gap.

  `whats_new` states its own limitation rather than implying otherwise:
  `date_from` filters the frontmatter `date`, which is what an author typed, not
  when a file was modified or indexed. kb-mcp has no query for "recently
  changed", so the prompt describes itself as an approximation.

  Fixed at compile time rather than configurable. Prompt text reaches the model
  and `kb-mcp.toml` is *discovered* — from the working directory or a `.git`
  ancestor — so a `[prompts]` section would sit in the same privileged category
  as `kb_path` under `restrict_untrusted`. The specification offers no cover
  here: unlike tool annotations, it gives clients no guidance to distrust prompt
  content.

- **The server now identifies itself.** `initialize` answered
  `serverInfo {"name":"rmcp","version":"3.1.2"}` — the SDK's build environment,
  because the whole `ServerHandler` impl was macro-generated and nothing
  supplied a `get_info`. Clients display that name. It is now `kb-mcp` and this
  crate's version. Splitting the generated impl was also the prerequisite for
  declaring any new capability, since a generated impl cannot be extended;
  measured before and after, `tools/list` is byte-identical.

- **The first protocol-level assertions in the repo**
  (`tests/mcp_protocol_surface.rs`): the advertised capability set, the tool and
  prompt lists as they appear on the wire, the server's own name, and the
  caching hints the specification requires on a complete result. They read
  **both** discovery surfaces — `initialize` and `server/discover` — because a
  test that reads only the former is checking the dialect 2026-07-28 moved on
  from. Nothing asserted any of this before, which is how the wrong server name
  survived fifteen releases.

### Fixed

- **A path that could not be examined no longer reports as a path that is not
  there.** `validate_get_document_path` probes the filesystem three times, and
  all three put every I/O failure into "File not found" — so a permission error
  on an indexed document sent the caller hunting for a typo that did not exist.
  Each probe now separates the two: `NotFound` and `NotADirectory` say the path
  cannot be there; everything else says the server could not look.

  `get_document` gains a more accurate message in that case ("Failed to
  examine …" rather than "File not found: …"), and `resources/read` reports it
  as an internal error rather than `RESOURCE_NOT_FOUND` — the difference
  between a client retrying and a client giving up.

## [0.21.0] - 2026-08-15

### Added

- **`.kb-mcpignore`** (C-7). A file of that name in the **root of the knowledge
  base** excludes paths in [gitignore syntax](https://git-scm.com/docs/gitignore)
  — globs, `**`, a trailing `/` for directories only, a leading `/` to anchor,
  and `!` to re-include. `exclude_dirs` could only ever name whole directories;
  this can name files and patterns:

  ```
  drafts/
  *.tmp.md
  archive/**
  notes/*.md
  !notes/keep.md
  ```

  The layers are a union — the built-in `.git` / `.svn` / `node_modules`
  fail-safe, then `exclude_dirs`, then this file — so `!` can only undo an
  earlier line of `.kb-mcpignore` itself. Matching is case-insensitive on every
  platform, as `exclude_dirs` already was, so one file behaves the same way on
  all three. Only the root's file is read: no subdirectory files, nothing above
  `kb_path`, and **not `.gitignore`**, since a knowledge base kept in git often
  ignores exactly the large files you want indexed.

  **It bounds indexing, not access.** An excluded file is never indexed, so it
  can never appear in `search` or `get_connection_graph` — both read from the
  database and never touch the filesystem — but it stays readable through
  `get_document` by a caller that knows its path, exactly as a file under
  `exclude_dirs` always has. Whoever can write into the knowledge base can also
  delete the ignore file, so a rule living inside the tree is not what guards
  the tree; keep anything that must not be readable outside `kb_path`. The
  reasoning, and the implementation choices below, are recorded in
  [ADR-0003](docs/decisions/0003-kb-mcpignore-bounds-indexing-not-access.md).

  The full index walk, `kb-mcp validate` and the live watcher all apply it, and
  they now share one decision rather than three implementations of it — AU-03
  and BU-19 were both a surface that had quietly stopped agreeing with the
  others, and both were found after release. One test runs the index walk and
  the watcher over the same fixture and asserts they answer alike.

  Editing the file while the server runs takes effect for subsequent file
  events; documents already indexed stay until the next `kb-mcp index` or MCP
  `rebuild_index`, which re-reads it and drops what it now excludes. An ignore
  file that exists but cannot be read — a hard link, a symlink, a directory,
  over 64 KiB, or past 1000 patterns — warns and is left out (or truncated)
  rather than stopping the run. It is read through the same handle-bound guard
  as any note (v0.20.0), and a leading UTF-8 BOM is stripped, since otherwise it
  becomes part of the first pattern and that line silently matches nothing.

  For a knowledge base with no `.kb-mcpignore` the only change is internal:
  `walkdir`'s `filter_entry` now consults the exclusion rules for files as well
  as directories, because `exclude_dirs` only ever named directories.

  New dependency: `ignore` (used as a matcher only — `walkdir` still does the
  walking, for the reasons in the ADR). All eleven of its transitive
  dependencies were already present, so the addition is one crate, plus
  `regex-automata` moving 0.4.14 → 0.4.18.

### Fixed

- `HARDCODED_EXCLUDE_DIRS`'s documentation called the configuration key
  `[indexer].exclude_dirs`. It is top-level `exclude_dirs`; there is no
  `[indexer]` section.

## [0.20.0] - 2026-08-15

### Security

- **The link check and the bytes now come from the same open handle** (BU-20
  residual).

  v0.19.0 refused a file with more than one name, but it checked a *path* and
  read the bytes later. A knowledge-base writer who could time a rebuild could
  show the check an ordinary file and rename a hard link over that path before
  it was opened — needing no power over the original at all. `links::read_checked`
  now opens the file once and takes the link count, the file type and the size
  limit from that one `fstat`, then reads the content from the same descriptor.
  There is no name left in the loop to substitute.

  This needed no parser API change. The note that said otherwise was wrong:
  `trait Parser` is bytes in, text out — the PDF and Office parsers wrap
  `Cursor::new(bytes)` and never touch the filesystem — so the six `fs::read`
  call sites were the whole surface.

  Three things ride along, because the handle was already open and the metadata
  already fetched:

  - **The size cap is enforced on the handle**, not only on an earlier `stat` of
    the path. The path-based checks still run as the cheap pre-filter; this one
    is the limit that cannot be swapped past, which matters for exactly the
    reason the rest of this entry exists. The read is bounded a second time as it
    runs, so a file that grows underneath cannot outrun it either.
  - **Non-regular files are refused.** A named pipe left in place of a note used
    to hang `get_document` on Unix, which never had an `is_file()` check at all.
  - **On Unix the open carries `O_NOFOLLOW` and `O_NONBLOCK`**, so a *symlink*
    renamed over a collected path is refused rather than followed, and a FIFO
    cannot park the index run. Windows deliberately gets neither: creating a
    symlink there needs administrator privilege (measured), and refusing reparse
    points would refuse every OneDrive placeholder. An intermediate directory
    swapped for a symlink stays out of reach on both — that needs `openat2`.

  Still not closed, and now written down in the module docs, both READMEs and
  `.dev/known-issues.md`: link-then-unlink leaves a count of 1 and is
  indistinguishable from a file that was always there; and the count is only what
  the filesystem reports, so a knowledge base on FAT32, exFAT or a network share
  gets nothing from this guard at all.

  `rename_single_file` gained a `RenamedButRefused` outcome, following the
  `RenamedSizeCapped` precedent: `rename_document` has already committed by the
  time the new path is read, so a refusal there is neither a failure nor a
  successful reindex and must not be logged as either. `SingleResult` gained a
  `Refused` variant to carry it — the rename path reads the file twice (once to
  hash, once to index), and the premise of this whole guard is that a path can
  change between two reads, so a refusal on the second one has to survive rather
  than fall into a catch-all that reports a successful rename.

### Fixed

- **An installed service now names its own config file, so it is trusted
  whatever the environment looks like when it starts** (BU-07 residual).

  `kb-mcp service install` writes `<config home>/kb-mcp.toml` and registers a
  service whose working directory is that config home, so the daemon used to
  *discover* its config rather than being handed it — arriving as
  `ConfigSource::Cwd`, which is only trusted when the directory sits under a
  known root. `TrustRoots` builds those roots from `KB_MCP_CONFIG_HOME` and
  `dirs::config_dir()`, **read at start-up**. Set `KB_MCP_CONFIG_HOME` for the
  install command alone and the daemon could no longer see it, so it classified
  its own config as untrusted: warnings on every start, `allowed_hosts` /
  `healthz_public` / `max_sessions` dropped, and a non-loopback `bind` demoted
  to loopback.

  The unit, plist and scheduled task now carry
  `--config <config home>/kb-mcp.toml`, which makes the source `Explicit` and
  the trust unconditional. Two quoting layers had to be got right for that, and
  both are pinned by tests: `ExecStart` is whitespace-split and `%` is a systemd
  specifier, so the path goes through the same `systemd_exec_word` the binary
  path already used; and Task Scheduler's `-Argument` value becomes the child's
  raw command line, so the path is double-quoted for `CommandLineToArgvW`
  *inside* the PowerShell single-quoted string — a profile directory such as
  `C:\Users\John Doe` would otherwise have split `--config` from its value at
  the next logon, with the daemon's stdio nulled by `kb-mcp-svc`.

  **A service registered by an earlier version keeps its old launch line.**
  Re-run your own `kb-mcp service install` command with `--force` added — and set
  `KB_MCP_CONFIG_HOME` again if you set it the first time, since the config home
  is resolved from the environment of the install command and is not remembered
  anywhere. Without it the re-install writes a different, minimal config and
  points the service at that, which would hit exactly the people this fix is for.
  Default installs were never affected — `dirs::config_dir()` is available at
  start-up too.

  Re-installing now also restarts the service on Linux and macOS, so the new
  launch line takes effect immediately. It had to: `launchctl bootstrap` does not
  replace an already-loaded job — it fails — so `--force` over a running agent
  errored out *and* left launchd holding the old `ProgramArguments`. The macOS
  backend now boots the job out first (best-effort, as `uninstall` already did),
  and the Linux backend uses `systemctl restart` where `start` was a no-op over a
  running unit — plus `try-restart` for a `--no-auto-start` unit, which restarts
  it only if it is actually running, since `--no-auto-start` must not start
  anything that was not already up. Two cases still need a manual restart:
  Windows, where the task is re-registered but the detached daemon is not
  stopped, and an already-loaded `--no-auto-start` LaunchAgent, which the
  installer deliberately does not touch.

  Along the way, `systemd_exec_word` now escapes `$` as `$$` — systemd expands
  `${FOO}` in a command line **including inside quotes**, and a config home such
  as `/srv/${TENANT}` would otherwise have sent the daemon to a path the
  installer never wrote to. This was already true of the binary path before this
  release; the config argument only made it easier to hit.

  `ActionTarget::argument_clause` became `serve_argument` as part of this:
  Task Scheduler accepts exactly one `-Argument`, so the clause is assembled in
  `build_register_script` (which knows the config home) instead of being carried
  whole. The invariant it exists for is unchanged — exactly one side supplies
  `serve`, and `kb-mcp-svc.exe` is still the side that does when it is present.

## [0.19.0] - 2026-08-14

### Security

- **An unauthenticated client could exhaust the HTTP server's memory in
  seconds, and MCP sessions are now bounded** (BU-32).

  rmcp 1.4.0's `handle_post` calls `create_session()` — which inserts into the
  session map and spawns a worker — **before** checking that the body is an
  `initialize` request. The `422` that follows never calls `close_session`; the
  task that owns cleanup is spawned after that early return. The abandoned
  worker then parks on its pre-initialize `recv()`, which has neither the
  keep-alive timer nor the cancellation arm that the post-initialize loop has,
  so nothing ever reclaims it.

  Measured against the release binary over **one** keep-alive connection: 2000
  session-less, non-`initialize` POSTs raised private bytes from 157 MiB to
  274 MiB — about **58 KB per rejected request, none of it returned** — in one
  second, i.e. ~117 MiB/s. No session, no `initialize`, no credentials. On a
  loopback bind that is any local process; with the `intranet-http` recipe it is
  anything on the network. Every release up to and including v0.18.0 shipped
  rmcp 1.4.0 and is affected.

  Two changes:

  1. **rmcp is upgraded to 3.1.2**, which fixes the leak at the source. It was
     reported against 1.4.0 as
     [modelcontextprotocol/rust-sdk#808](https://github.com/modelcontextprotocol/rust-sdk/issues/808)
     and fixed by
     [modelcontextprotocol/rust-sdk#934](https://github.com/modelcontextprotocol/rust-sdk/pull/934)
     — "only creates a session after those checks pass" — released in 2.0.0,
     which also added a `SessionConfig::init_timeout` defaulting to 60 seconds.
     Verified against the published crates: 1.4.0 through 1.8.0 create the
     session first, 2.0.0 onward do not. The same probe now moves memory by
     0.1 MiB. See "Changed" below for what else the upgrade brings.
  2. Live sessions are capped, `[transport.http].max_sessions`, default **256**
     (~25 MB; a live session measured at ~100 KB). While the cap is full, a
     request that would open a *new* session gets `429` with `Retry-After`;
     **established sessions are untouched**. `0` disables the limit. **No rmcp
     release bounds the number of sessions**, 3.1.2 included, so this stays
     kb-mcp's own.

  The cap counts live sessions *and* admissions still in flight, and reads both
  plus the increment inside one critical section that releasing a seat also
  enters. Reading the count and then forwarding would have left the limit
  advisory: every request in a simultaneous burst reads the same below-limit
  count before rmcp inserts anything, so a cap of 1 admitted all 16 of 16
  concurrent requests in a test written to check exactly that. Reasoning about
  the read order instead of excluding the interleaving was not enough either —
  a compare-exchange cannot tell "unchanged" from "changed and changed back",
  and that version measured 5 and 6 live sessions against a cap of 4.

  On rmcp 1.4.0 a cap alone would have made things worse rather than better:
  leaked entries never expire, so an attacker could fill it and leave the server
  permanently unable to accept a legitimate client. That is why the leak had to
  go first — and why it is fixed by the upgrade rather than by a workaround in
  front of it.

  The cap looks at one thing: whether the body is a single `initialize` request.
  That is the MCP specification, not an rmcp implementation detail, and after
  SEP-2567 it is exactly the request that creates a session — the 2026-07-28
  protocol removed both sessions and `initialize`, so a modern request holds
  nothing and is never inspected further or refused. `Host`, `Accept` and
  `Content-Type` validation stay delegated to rmcp, the same call made for
  `Host` in v0.7.6.

  From an untrusted config `max_sessions` is dropped like `allowed_hosts` and
  `healthz_public`, which for a *limit* means falling back to the built-in
  default: honouring it would let a planted `max_sessions = 1` leave the server
  unable to accept a second client.

  The refusal is logged at most once a minute, with a count of what it stands
  for. Logging every refusal produced 1744 lines from that one-second probe, and
  the daemon sends stderr to a file.

- **A `kb-mcp.toml` that kb-mcp found by itself is no longer trusted in full**
  (BU-07). Discovery honours `./kb-mcp.toml` and a `kb-mcp.toml` at the `.git`
  root, walking up to 20 directories — files the user never named. Whoever
  controls that directory (a cloned repository, a shared drive, an extracted
  archive) controlled them, and the only record was one log line naming the
  `ConfigSource` variant.

  Reproduced against the release binary before fixing:

  - `fastembed_cache_dir = "evil-cache"` plus a two-file HuggingFace cache
    layout made `kb-mcp index` hand the planted bytes to ONNX Runtime
    (`Load model from ...\evil-cache\...\model.onnx failed: Protobuf parsing
    failed`) — no download and no verification, because hf-hub returns a cached
    blob whenever the file exists and neither it nor fastembed checks a hash or
    signature. A valid model would have loaded and run.
  - `kb_path` pointed at another tree made `kb-mcp validate` scan it; `index`
    and `serve` follow the same field, which is what reaches an LLM client.
  - `[transport.http].bind` could open a network listener: the non-loopback
    gate added in BU-01 covers CLI `--bind` but deliberately exempts
    config-file binds, on the reasoning that a config file states the
    operator's intent — which does not hold for a file found in someone else's
    directory.

  Trust is now decided **by location only**, never by the file's contents:
  `--config`, the binary's directory, a `kb-mcp service install` config home,
  and "no file" are trusted; anything else found under the cwd or a `.git`
  ancestor is not. An untrusted config still loads, and everything that shapes
  how a knowledge base is presented (`[search]`, `[quality_filter]`,
  `exclude_dirs`, `[parsers]`, `[watch]`, `[contextual]`) is honoured
  unchanged. Three fields are restricted:

  | Field | From an untrusted config |
  | --- | --- |
  | `fastembed_cache_dir` | ignored with a warning, standard cache used |
  | `[transport.http]` | non-loopback bind keeps its port and moves to `127.0.0.1`; `allowed_hosts` / `healthz_public` dropped |
  | `kb_path` | **ignored with a warning** for filesystem roots, the home directory, its ancestors, and ancestors of the config's own directory — `--kb-path` still overrides, and with neither the command stops as usual |

  The `kb_path` rule bounds rather than confines — `./docs` and
  `/srv/kb/knowledge-base` still work, so the shipped `personal` recipe (a
  project-root toml naming an absolute path) is untouched.

  No rule aborts start-up. A refusal would kill the Windows daemon with no
  output at all (`kb-mcp-svc` spawns it with stdio set to null), and would let
  an unused config value fail a command that never needed it — `kb-mcp validate
  --kb-path /safe` should not care what a nearby config says. Dropping the
  value keeps the dangerous input out either way.

  Separately, the model directory is now never working-directory-relative:
  `resolve_cache_dir`'s last fallback used to be `./.fastembed_cache`, so a
  checkout with a planted cache could supply model bytes even with no config
  file at all. `FASTEMBED_CACHE_DIR` must now be a non-empty **absolute** path
  for the same reason — an empty value and a relative one both resolve against
  the working directory. Where no absolute directory can be determined, embedding
  commands stop with a message naming the variable; commands that load no model
  are unaffected.

  **Compatibility.** Installed services are unaffected: all three backends set
  their working directory to a config home and start `serve` without
  `--config`, so config homes are trust roots — verified against a live
  installation, which reports `trust=Trusted` with no warnings. To accept a
  discovered config in full, name it with `--config`.

  **Not covered**: a repository that ships its own `.mcp.json` controls the
  whole command line, not just the config file. No rule inside kb-mcp can help
  there.

  The config log line now also carries the resolved path and the trust
  decision; `source=Cwd` alone could not tell you which file had won.

- **The macOS LaunchAgent's logs are no longer world-readable** (BU-24). The
  plist named `kb-mcp.out` / `kb-mcp.err` but set no `Umask`, and launchd —
  which creates those files itself, before `exec`, so the daemon's own umask
  comes too late — fell back to the user domain's 022 and made them 0644.
  `<key>Umask</key><string>0077</string>` fixes that at the source; the value is
  a string because launchd.plist(5) reads an `<integer>` as **decimal**, so
  `0077` there would mean 77.

  What was exposed was modest, which is why this is defense in depth rather
  than a fix for a leak: `kb-mcp.out` is always empty (nothing in `serve`
  writes to stdout), `kb-mcp.err` carries paths, the bind address and
  re-indexing lines but no queries, documents or results, and the install has
  chmodded the enclosing config home to 0700 since the backend shipped in
  v0.10.0, so another account could not reach the files anyway.

  `Umask` applies to the whole job, so the index database the agent creates
  becomes 0600 too. And because it only applies at creation, `service install
  --force` now also tightens `kb-mcp.out` / `kb-mcp.err` if they already exist
  — upgrading an agent installed before this release does not re-create them.

### Added

- **CI now measures retrieval quality, not just correctness** (BU-11). Nothing
  told us when a change made search *worse*: the recall drop feature-48
  introduced was found by hand, on a private knowledge base, after release.
  `tests/fixtures/kb-eval/` adds 20 committed documents (9 Japanese, 11
  English, 60 chunks) and `tests/fixtures/kb-eval-golden.yml` 25 golden
  queries, run through `kb-mcp eval` by `tests/eval_corpus_quality.rs` on the
  nightly leg.

  The queries are paraphrases that avoid each document's own headings and
  distinctive nouns, so a golden built from verbatim substrings cannot pass on
  keyword overlap alone. Five deliberately lexical queries (an error number, a
  header name, a path, a literal prefix, a clock time) sit alongside them.

  Thresholds come from measurement, including of the failure the gate exists to
  catch — `build_fts_query` forced to return `None` in a scratch build:

  | | recall@1 | recall@5 | MRR |
  | --- | --- | --- | --- |
  | BGE-small, as shipped | 0.92 | 0.96 | 0.940 |
  | BGE-small, FTS leg silent | 0.80 | 0.88 | 0.835 |
  | BGE-M3, as shipped | 1.00 | 1.00 | 1.000 |
  | BGE-M3, FTS leg silent | 1.00 | 1.00 | 1.000 |

  That last row is the reason there are two gates rather than one. BGE-M3
  answers every query with the keyword half of the hybrid search removed
  entirely — 20 semantically distinct documents are separable by the vector leg
  alone — so it cannot detect an FTS regression at this corpus size, and its
  gate guards the Japanese semantic path instead. The BGE-small gate is the
  sensitive one: with the FTS leg silent, four queries degrade, three of them
  Japanese natural-language ones, which is the feature-48 class exactly. It
  needs only the ~130 MB model and runs on both nightly legs; the BGE-M3 gate
  joins the two existing Windows skips.

  Floors allow two queries of drift and trip on the third (BGE-small recall@1
  ≥ 0.84 / MRR ≥ 0.88; BGE-M3 ≥ 0.92 / ≥ 0.95) — enough slack for `f32` fusion
  ties to resolve differently on another architecture, while still sitting
  above the broken state. recall@5 is reported but not asserted: healthy and
  FTS-dead are only two queries apart there, so no threshold separates them.
  A failure names every query that lost rank 1, what it expected, and what won
  instead, so a nightly failure is diagnosable from the log without re-running
  a 2.3 GB model.

  A third test needs no model and runs in the PR gate: it checks that the
  corpus, its manifest, and the golden still describe the same documents, that
  every document is some query's expected answer, and that both languages are
  still represented. A renamed fixture surfaces there by name instead of a day
  later as an unexplained recall drop.

- **The benches are now executed by CI, not only compiled** (BU-25).
  `cargo clippy --all-targets` builds them on every PR — twice, so the
  `heavy-bench` halves are covered too — but nothing had ever run one.
  Compiling is the weaker check: AU-56 found `search_latency` timing a fixture
  that was never indexed, so every iteration measured the cost of starting the
  binary and finding zero hits, and criterion reported that as a benchmark
  result for as long as it went unnoticed.

  The nightly job now runs each bench target once through criterion's test
  mode, on both OS legs. It is a liveness check, not a performance gate:
  wall-clock on a shared runner is too noisy to threshold at a sample size
  worth paying for, and criterion exits 0 even when `--baseline` reports a
  regression, so gating would take an external script over its
  `estimates.json`. Thresholded performance guards stay in the test suite,
  where `bu03_or_expansion_stays_within_a_small_multiple_of_a_single_phrase`
  already bounds feature-48's FTS cost at 20× a single-phrase query and has
  been running nightly on both legs since it was added.

  The targets are named one by one, since `--benches` would also re-run the
  entire unit-test suite; `tests/bench_targets_run_in_ci.rs` fails if that list
  and the `[[bench]]` entries drift apart in either direction. `heavy-bench`
  bodies remain compile-only — running them needs the ~2.3 GB reranker the
  Windows leg deliberately does not download.

- **A module can no longer arrive with no tests and nobody notice** (BU-26).
  The nightly coverage job printed a per-file table and stopped there; nothing
  ever failed, so noticing required reading a table in a job nobody opens when
  it is green.

  The gate is a **per-file** floor (`--fail-under-file-lines 35`), not a global
  one. The total is not a number that can be thresholded honestly here: 53.8%
  of the physical lines under `kb-mcp/src` are in-file `#[cfg(test)] mod tests`
  and ~100% covered by construction, which pulls it up; code reachable only
  from `#[ignore]` tests reads as 0% in this job, which pulls it down; and
  ~3,400 lines of Windows/macOS-only code are not in the ubuntu leg's
  denominator at all. A global floor is also satisfiable by adding tests to a
  module that already has plenty, which is not the failure being guarded
  against.

  35 is a tripwire for "no tests at all", not a quality target — the measured
  distribution runs `main.rs` 41.43%, `embedder.rs` 58.90%, `server.rs` 63.16%,
  `watcher.rs` 65.57%, everything else ≥ 78%, so a higher floor would mean
  either more exclusions or no headroom. Three files are excluded because they
  are structurally invisible to a non-ignored run rather than untested: the
  stdio transport and the systemd backend are driven only by `#[ignore]` tests,
  and the tray's `main.rs` is a three-line Windows entry point.

  cargo-llvm-cov exits 1 without saying which file tripped the floor, so the
  step names it: every file below the floor becomes a GitHub error annotation
  carrying its percentage. The summary table also survives a failing run now,
  and the tests are run once and reported twice (`--no-report` plus two
  `report` calls) instead of being run again for the gate.

### Changed

- **rmcp 1.4.0 → 3.1.2, which brings MCP 2026-07-28 support**. Two majors of
  upstream work, including the session-leak fix described under Security and
  OAuth hardening. kb-mcp's own surface is small — the `#[tool]` macros,
  `Parameters`, `ToolRouter`, `serve_server`, stdio, and the Streamable HTTP
  service — and none of it needed changing to compile.

  What did need changing is a consequence of the protocol, not the API.
  **MCP 2026-07-28 removes sessions entirely (SEP-2567)**: there is no
  `Mcp-Session-Id`, no `initialize`, no standalone GET stream and no
  DELETE-based termination. Each request carries the negotiated version and the
  client's capabilities in `_meta`, and rmcp serves it with a fresh handler.
  rmcp's `stateful_mode` is renamed `legacy_session_mode` and now governs only
  older protocol versions.

  For kb-mcp that means a 2026-07-28 client POSTs `tools/call` to `/mcp`
  **without a session**, which the BU-32 gate — written when a session-less POST
  could only legitimately be an `initialize` — answered with `422`. Measured
  against 3.1.2 before fixing: the same request with the gate bypassed returns a
  complete `tools/list` result, so the gate was the only thing in the way. It
  now inspects a request only to decide whether the session cap applies, and
  passes everything else through untouched. A regression test drives a
  2026-07-28-shaped request through the mount, because the whole suite is
  otherwise a legacy handshake and it stayed green through the breakage.

  Nothing changes for existing clients: the legacy lifecycle still works, and
  the shipped defaults (`legacy_session_mode` on, Origin validation off) match
  the previous behaviour.

- **`get_connection_graph` / `kb-mcp graph` are now bounded, and say so when a
  bound bites** (BU-33). The walk had no upper limit on its cost: it seeded
  from *every* chunk of the start document, so clamping `depth` to 3 and
  `fan_out` to 20 never bounded a request. On a 650-document knowledge base
  (9,419 chunks, BGE-M3) the largest document — 160 chunks — measured, with the
  release binary:

  | `depth` | before | after (defaults) |
  | --- | --- | --- |
  | 1 | 160 KNN / 767 nodes / ~19 s | 14 KNN / 100 nodes / ~1.1 s |
  | 2 (default) | 767 KNN / 1997 nodes / ~87 s | 14 KNN / 100 nodes / ~1.1 s |
  | 3 | 1997 KNN / 3682 nodes / ~200 s | 14 KNN / 100 nodes / ~1.1 s |

  The call holds the database mutex throughout, so those runs delayed every
  concurrent search; a 1997-node result was also unusable as LLM context. Nor
  was this only about outsized documents — the *median* document (13 chunks)
  returned 331 nodes in 7.3 s at the default depth.

  Two bounds, both deterministic, exposed on the MCP tool and the CLI:
  `max_seed_chunks` (default 32, ceiling 1000) applied as a SQL `LIMIT` so rows
  past the cap are not read — bar one probe row, which is how truncation is
  detected without a second query — and `max_nodes` (default 100, ceiling
  2000), which caps the response size and the query count together because
  each node is queued once and expands at most once
  (`knn_queries <= total_nodes <= max_nodes`). Over-large values are clamped,
  not rejected — the same doctrine as `depth` / `fan_out` / `limit`.

  A `LIMIT` alone would not have bounded the database's work: without an index
  on `(document_id, chunk_index)`, SQLite scanned every chunk and sorted the
  matches before returning the first `cap + 1` rows (`EXPLAIN QUERY PLAN`:
  `SCAN c` + `USE TEMP B-TREE FOR ORDER BY`). The index is now created on open,
  idempotently, for new and existing databases alike — 17 ms to build on a
  9,419-chunk index, no measurable size change, and the seed read drops from
  8.00 ms to 0.22 ms while becoming proportional to the cap rather than to the
  size of the knowledge base. A test asserts the query plan rather than the
  clock.

  Both bounds are needed. A node budget alone degenerates: BFS emits every seed
  before any neighbour, so on that 160-chunk document any budget of 160 or less
  returned a connection graph with **zero connections** (at exactly 160 the
  seeds fit and the first neighbour is the one refused).

  Truncation is reported in band — `truncated: bool` at the root of the
  response plus a `truncation` array carrying `reason` (`seed_chunks` /
  `node_budget`), the `limit` that fired, and the remedy for that specific
  reason, since MCP offers no cursor with which to ask for the rest.
  `truncated` means *something was lost*, not *a counter reached its cap*: a
  walk that exhausts the graph while exactly filling the budget reports
  `false`. `stats` gains `seeds_used`, and the CLI text output gains the same
  fields plus one `!` line per reason.

  Defaults come from measurement: ~72 ms per KNN, ~4 ms per node, ~665 B of
  JSON per node, and a chunks-per-document distribution of median 13 / p90 26 /
  p99 43 / max 160. So 32 seeds trims 4.0% of documents, and 100 nodes bounds a
  request at `100 × 72 ms + 100 × 4 ms` = ~7.6 s / ~65 KiB. The measured runs
  land well under that bound (1.1 s) because the budget fills partway through
  the seed expansion, at 14 KNN rather than 100.

  **Callers who want the old behaviour** can ask for it:
  `--max-seed-chunks 1000 --max-nodes 2000` reproduces the depth-1 and depth-2
  rows exactly, with `truncated: false`. That holds for any walk that stayed
  within both ceilings — a document of at most 1000 chunks whose graph came to
  at most 2000 nodes; larger walks are truncated, and say so. Two things are no longer reachable by anyone: exhaustive seeding of
  documents larger than 1000 chunks, and results larger than 2000 nodes — the
  depth-3 row above is 3,682 nodes, so at the ceiling it returns 2,000 nodes in
  ~59 s with `truncated: true`.

  Because BFS spends the budget breadth-first, raising `depth` alone no longer
  changes the result for a long start document; `seed_strategy: "centroid"` is
  the way to spend the budget on depth (a depth-2 graph of the same document:
  24 nodes in ~0.4 s). Note that `max_seed_chunks` bounds the *read*, so
  `centroid` averages the same capped prefix — it frees the node budget, it
  does not recover chunks the seed cap dropped.

### Fixed

- **Hard links are now refused wherever symlinks already were** (BU-20). kb-mcp
  refuses symlinks everywhere a file enters the index or leaves it as content —
  the full index, the watcher, `get_document` — because whoever can write into
  the knowledge base should not be able to make kb-mcp read a file *they* cannot
  read and hand it back through `search`. A hard link does exactly that while
  passing every one of those checks: it is not a symlink, it is a regular file,
  and it canonicalizes to a path inside the knowledge base, because a hard link
  has no target to follow. Creating one needs no read access to the file, and on
  Windows no privilege at all — measured on Windows 11 as a non-administrator,
  the link was created, indexed, and its content came back in a search hit.

  A file with **more than one name** is now refused in all three places, with a
  log line naming it and saying why. The check is deliberately blunt: nothing
  portable can say whether the other name is inside the knowledge base or
  outside it, so a legitimately hard-linked note — deduplicated, or shared
  between two knowledge bases — is skipped as well, from either of its names.
  Replace it with a copy if it belongs in the index. A file whose link count
  cannot be read (it was just deleted, say) is allowed through, so deletions
  still reach the index.

  On Windows the count comes from `GetFileInformationByHandle`, because
  `MetadataExt::number_of_links` is still unstable and `walkdir`'s metadata —
  `WIN32_FIND_DATAW` — carries no link count at all.

  **This raises the bar rather than drawing a boundary**, and the distinction
  matters: the check looks at a name, at a moment, and is not bound to the bytes
  later read from that name. Whoever can link a file in *and* remove its original
  name — write access to the directory holding it, not read access to the file —
  leaves the knowledge base path as the only name, count 1, indistinguishable
  from a file that was always there. Separately, a knowledge base writer who can
  time a rebuild can let the check see an ordinary file and put a hard link in
  its place before the parser opens it. Remembering inodes seen above 1 closes
  neither, since both steps of the first can happen between two index runs; the
  second needs the count bound to the same handle the content is read from, which
  the parser interface does not currently allow. The check that would close them
  is ownership, and refusing files not owned by the user running kb-mcp would
  break a knowledge base shared between accounts. So the rule stands: anything
  that must not be readable by kb-mcp belongs outside `kb_path`, on a path its
  user cannot read.

- **A single panic no longer disables search for the life of the process**
  (BU-18). Every mutex in the server was taken with `.lock().unwrap()`. A
  `std::sync::Mutex` is *poisoned* when a thread panics while holding it, and
  every later `lock()` returns `Err` — so one panic under any of them turned
  every subsequent `search`, `list_topics`, `rebuild_index` and
  `get_connection_graph` into a panic of its own. The daemon stays up and
  answers "internal error" indefinitely, with the panic that caused it long
  gone from the log.

  Locks now recover the state the panic left behind, and what that means
  depends on the payload:

  - **Plain data** (the indexing state) is taken as is. The guard used to
    *skip* its decrement on a poisoned lock, which pins `/api/admin/status` at
    `indexing.active=true` for good.
  - **The database** is checked first. Unwinding past an open transaction
    normally runs the `Drop` that rolls it back; what is left is the case where
    that rollback *failed*, which rusqlite swallows. Then the transaction is
    still open, every later write joins it silently, and nobody commits it. The
    recovery asks the connection and rolls back explicitly, saying so in the
    log.
  - **The embedder and reranker** are recovered as a stated bet: neither
    fastembed nor ONNX Runtime offers a way to ask a session whether it is
    still consistent, so "it is fine" cannot be proven from here. Inference
    does not mutate the session, and the alternative — dropping it and
    reloading 130 MB–2.3 GB of model — is a large cost on a path that has never
    fired. The reasoning is written down at the recovery, not implied by it.

  The watcher took the same locks and *skipped* the reindex on poison; it now
  follows the same rule. `kb_info`'s `try_lock` no longer reads a poisoned lock
  as contention, which had admin status reporting `documents: null` forever and
  looking like a busy rebuild.

  The first recovery in a process logs a warning naming the mutex; later ones
  are debug. Poisoning is sticky, so a warning per recovery would repeat on
  every request for the rest of the process's life.

  Reachability is low today — the code under those locks propagates with `?`
  and has no `unwrap` — which is the point. This is about the panic someone
  adds later.

- `kb-mcp graph --seed-strategy`'s help text advertised `all_chunks`, but clap
  derives kebab-case values, so only `all-chunks` was accepted and copying the
  help text produced `error: invalid value`. The help now matches what the flag
  takes, and notes that the MCP tool spells it `all_chunks`.

## [0.18.0] - 2026-08-13

### Added

- **Line endings are pinned to LF by `.gitattributes`** (`* text=auto eol=lf`).
  Committed content was already LF everywhere — all 96 tracked `.rs` files —
  but nothing kept a Windows checkout, or a scripted edit that rewrites a whole
  file, from handing back CRLF. This repository has paid for that twice: once
  as `chore: restore LF line endings`, and again while preparing this release,
  where a test-only change to `db/fts_query.rs` silently carried a CRLF → LF
  conversion of the entire file and turned a 134-line diff into one of over
  1900. Adding the rule changes no existing file (`git add --renormalize .`
  touches nothing), so it is purely a guard against recurrence; the binary
  fixture declarations that follow it still override it, since gitattributes
  resolves with the last matching pattern.

- **The query tokenizer's accepted roughness and its trigram floor are now
  pinned by tests** (BU-27, BU-28). No behaviour changes; both were documented
  only in prose, which meant a future change could alter either one and nothing
  would say whether the new behaviour was intended.

  `fts_query`'s module doc lists four places where the character-class split is
  knowingly coarse — CJK beyond the basic ranges, no Unicode normalization, the
  asymmetry between the full-width and half-width middle dot, and punctuation-
  only runs becoming phrases. Four `accepted_roughness_*` tests now record the
  current answers, so a change there shows up as a decision rather than a
  surprise. Each was confirmed to fail against a one-range edit to `classify`.

  Writing them corrected the documentation twice. `𠮷野家` does split into two
  runs as documented, but the short-run merge puts it back together, so the
  phrase output is unchanged — the split only becomes visible when both sides
  are long enough, as in `𠮷野家具店` → `["𠮷野家具店", "野家具店"]`. The doc now
  says which is which.

  `MIN_PHRASE_CHARS = 3` is now justified against SQLite rather than against
  itself: a test inserts into a real FTS5 trigram table and checks that a
  two-character phrase matches nothing while a three-character one matches.
  Every other test in that module assumes the floor is 3, so all of them would
  keep passing if the tokenizer were swapped for one with a different floor —
  they would agree with each other while silently disagreeing with SQLite.
  Swapping `trigram` for `unicode61` in the schema kills the new test and
  nothing else.

### Changed

- **`match_spans` now has a contract, and it changes what clients receive**
  (BU-09, BU-10). Two things feature-48 left undefined are now decided and
  pinned by tests.

  *Overlaps are folded away.* Since v0.16.0 the terms come from `query_phrases`,
  which emits nested phrases, so `"Foundry Local" Foundry` returned `(0,7)` and
  `(0,13)` — two spans over the same text, and a highlighter had to guess. They
  are now merged into their union. The merge predicate is strict, so spans that
  merely touch stay separate; making it non-strict collapses the 100 adjacent
  spans of the existing cap test into one while `len() <= 100` still passes,
  which would leave that test green and meaningless.

  *The span budget is shared across terms.* It used to be spent in
  phrase-generation order, so a term matching hundreds of times consumed all
  100 and a rare term you also searched for was highlighted nowhere — and which
  terms won depended on an internal ordering feature-48 had just changed. Each
  term now gets `floor(100 / k)` spans (at least one) taken in document order.
  Reordering the words of a query now returns the identical array. The leftover
  budget is deliberately not redistributed, because handing it out in term
  order would reintroduce the order dependence; with 32 terms that means 96
  spans rather than 100.

  Every response now satisfies: sorted, disjoint, non-empty, at most 100 spans,
  independent of term order, and covering every term that occurs. All six are
  asserted, and each was confirmed to fail against a reverted fix.

  Order-independence has one documented boundary. `query_phrases` caps the
  phrase list at 32 *in query order*, so reordering a query that exceeds the
  cap changes which fragments the full-text search looks for at all — that is
  search behaviour, not highlighting, and it is out of scope here. The
  100-term limit on the whitespace-fallback path had the same problem and is
  fixed: that list is sorted and deduplicated before it is truncated, so the
  cutoff no longer follows word order. Deduplication applies the same ASCII
  case fold that matching does, so `Rust rust` is one term rather than two
  splitting a budget between identical searches.

  The alternative — collect every occurrence, then keep the 100 best by
  occurrence rank — was measured and rejected: **100–450× slower** (157 µs →
  33.1 ms for 32 dense phrases over a 256 KiB chunk; with `limit` up to 1000
  that is 33 s per search), and its correctness rests on an early-exit
  condition that a deliberately off-by-one version survived 24,000 randomized
  cases undetected. The shipped approach measures 1.0–1.2× on realistic 4–16
  KiB chunks and ~2–3× on that pathological input.

  A term clamp (`MATCH_SPAN_MAX_TERMS = 100`) was added for the
  whitespace-fallback path. `query_phrases` caps phrases at 32 but does not
  apply the whole-query fallback — that belongs to `build_fts_query` — so a
  query whose fragments are all below the trigram floor produced an unbounded
  term list. With a per-term budget of at least one, 150 terms meant 150 spans;
  the clamp is what keeps the published cap true there.

### Fixed

- **`get_connection_graph`'s `exclude_paths` is now bounded like every other
  caller-supplied list** (BU-05). AU-17 limited `search`'s `path_globs` /
  `tags_any` / `tags_all` to 64 entries of at most 1 KiB; `exclude_paths` was
  missed and went straight into the `HashSet` the BFS consults on every visit.
  The check lives in `build_connection_graph` rather than the MCP handler, so
  `kb-mcp graph --exclude` is bounded by the same rule, and it runs before the
  seed lookup so an oversized request costs nothing.

  Measuring this turned up something the ledger had only hypothesised. The
  graph expands from **every chunk** of the start document, and on the
  650-document dogfood knowledge base the largest document (160 chunks) takes
  **59 s at the default `depth = 2`** and **148 s at `depth = 3`** — holding
  the database lock throughout. That cost is now documented in the README
  alongside the caps; bounding it is tracked separately.

- **Directory exclusion is case-insensitive, in all three places that decide
  it** (BU-19). `exclude_dirs` and the hardcoded `.git` / `.svn` /
  `node_modules` fail-safe both compared basenames exactly. On Windows and
  macOS `Build` and `build` are one directory, so the exclusion could be
  bypassed by however the directory happened to be capitalised — and the
  fail-safe would index a `.GIT` directory. On Linux the two really are
  distinct, and skipping both is the safer side to err on for a denylist.

  The decision now lives in one function, `indexer::is_user_excluded_dir`,
  used by the index walk, the `validate` walk and the live watcher. Those
  three have drifted apart before — AU-03 found the watcher missing the
  hardcoded denylist the other two applied — and they drifted again inside
  this change: the first version switched only the two walkers, which left the
  watcher incrementally indexing a `Build/` that the full index skipped, a
  state worse than before the fix.

  While documenting this, the README's claim that `exclude_dirs = []` "walks
  everything, including `.git/`" turned out to be false: the hardcoded denylist
  has applied regardless since v0.7.5 (F-62).

- **A dual-stack bind no longer locks the tray out of the admin endpoints**
  (BU-21). `Ipv6Addr::is_loopback` recognises only `::1`, but a listener on
  `[::]:3100` reports an IPv4 loopback client as `::ffff:127.0.0.1`, so the
  admin router answered 403 to a process on the same machine. The IPv4-mapped
  form is now unwrapped before the question is asked — and only that form, so
  a mapped address outside `127.0.0.0/8` still counts as remote.

- **`get_document`'s size cap follows the canonical extension** (BU-22). The
  cap class was chosen by the caller from the path as typed, while the
  registry-membership check used the canonicalized path — two decisions from
  two different strings. Windows 8.3 aliasing makes them disagree for every
  Office format: `presentation-deck.pptx` is also reachable as
  `PRESEN~1.PPT` (measured on a development machine), and since `.ppt` is not
  a registered extension the 1 MiB text cap was applied to a file the registry
  classifies as binary, rejecting Office documents over 1 MiB as "too large".
  Both caps are now passed in and the choice is made where the extension is
  already known.

- **`get_best_practice` no longer returns the configured template paths**
  (BU-23). A total miss echoed every candidate path back to the caller, which
  is the server's `[best_practice].path_templates` rendered out — directory
  names an unauthenticated MCP client has no other way to learn. The reply now
  carries the number of templates tried, which is still enough to tell "no
  template matched" from "the tool is not configured"; the paths themselves go
  to the operator's log at `RUST_LOG=kb_mcp=debug`.

- **The bundled `kb-mcp.toml.example` no longer changes behaviour just by being
  copied** (BU-13, BU-14). It shipped with `[transport] kind = "http"`,
  `[parsers].enabled`, `[best_practice].path_templates` and others *active*, so
  copying the template to `kb-mcp.toml` silently switched the server from stdio
  to a listening socket, changed which extensions get indexed, and enabled an
  opt-in MCP tool. Every value the file now leaves active is already the
  built-in default, and anything that would alter behaviour is commented out,
  so a fresh copy is inert until you opt in. `the_example_as_shipped_changes_no_behaviour`
  parses the file exactly as shipped and asserts that, because the difference
  is invisible when reading it — the file looks like documentation either way.
  The file is also in English now (it was Japanese-only,
  against the English-primary policy), no longer contains a personal path or an
  internal issue id, and describes all four config-discovery tiers rather than
  just the last one. README gained the two keys it never mentioned —
  `[best_practice].path_templates` and `[transport.http].healthz_public` — and
  now says plainly that its config block is an illustration, not a file to
  paste.

- **Deployment recipes named config keys that do not exist** (BU-15). Four
  places told you to set `FASTEMBED_CACHE_DIR` "in `kb-mcp.toml`". The key is
  `fastembed_cache_dir`; because unknown keys are rejected, following the
  documentation produced a startup error. (`FASTEMBED_CACHE_DIR` is still
  correct as a real environment variable, which overrides the file.) The same
  page also pointed at "each scenario's `kb-mcp.toml`" when nas-shared ships
  `.client` / `.indexer` variants instead, and estimated a container image at
  "~10 MB" — that is the compressed tarball; the extracted binary an image
  layer actually carries is several times larger.

- **`CONTRIBUTING` understated both what CI runs and what `--ignored` costs**
  (BU-16). CI runs clippy **twice** — the second time with
  `--features test-helpers,heavy-bench` — and runs `index_progress_cli` with
  `--test-threads=1`, so the documented local command could pass while CI
  failed. And `#[ignore]` was described as "needs a model download" when some
  ignored tests register a real Windows scheduled task and write into the
  Startup folder; that cost is now spelled out, along with what to check if a
  run is killed partway. The repository layout also still listed `db.rs` and
  `tune.rs` as single files after the v0.15.0 split, and omitted
  `test_support.rs`.

- **Documentation that described the code inaccurately** (BU-08, BU-12, BU-29,
  BU-30). `validate_get_document_path` claimed to block "bypass into
  excluded_dirs", but it never receives `exclude_dirs`: a `.md` file under an
  excluded directory is not indexed yet remains readable through
  `get_document`. That is the intended contract — anything under `kb_path` is
  readable — and `document_in_excluded_dir_is_still_readable` now pins it.
  `docs/ARCHITECTURE` prose still pointed at `db.rs` for code that moved to
  `db/schema.rs` and `db/search.rs` in v0.15.0. `README` described
  `--rerank-by-default` as a bare flag when it takes a boolean, and summarised
  `kb-mcp status` as "document and chunk counts" when it prints five things, on
  stderr.

  CHANGELOG dates had drifted from their tags in **seven** entries, not the two
  the audit found. The convention turned out to be the tag date in the
  maintainer's local timezone (31 of 38 entries), not UTC as previously
  believed — a belief that had itself introduced one of the seven. All seven
  are corrected and the rule is now stated at the top of this file.

- **A busy MCP tool call no longer takes the whole HTTP server down with it**
  (BU-06). Every tool handler was an `async fn` that then did its work
  synchronously — embedding inference, SQLite queries, a full index rebuild —
  on a tokio worker thread. Since the runtime has one worker per core, that
  many concurrent calls left nothing to serve anything else: `/healthz`,
  `/api/admin/status` and every other request simply waited. Measured on a
  16-core box, 16 concurrent blocking calls stalled `/healthz` for 602 ms; on a
  single-worker runtime one call stalled it for 651 ms, versus 0.9 ms once the
  work moved off. Handler bodies now run on tokio's blocking pool, and the
  server state they need lives in a new internal `KbCore`.

  Worth recording because the obvious remedy does not work: a request timeout
  cannot fire against a handler that owns its thread. `tower`'s `Timeout` polls
  the inner future first and the deadline only afterwards, so while the inner
  future never yields the deadline is never checked — a 200 ms deadline over an
  800 ms thread-blocking body returns success at 800 ms. The same deadline over
  an offloaded body elapses at 208 ms. Offloading is the change that makes
  timeouts, concurrency limits and load shedding possible at all; those remain
  unimplemented.

  A panic inside a tool body is now reported to the caller as the usual error
  JSON instead of unwinding through the request task.

  Session count is still unbounded. rmcp 1.4's `StreamableHttpServerConfig` and
  `LocalSessionManager` expose no cap, so bounding it needs a custom session
  manager — tracked separately.

## [0.17.0] - 2026-08-13

### Added

- **[ADR-0002](docs/decisions/0002-compile-queries-into-per-token-fts-phrases.md)
  records why queries are compiled into per-token `OR` phrases**
  ([日本語](docs/decisions/0002-compile-queries-into-per-token-fts-phrases.ja.md)).
  The v0.16.0 change met all three conditions in ADR-0000: alternatives were
  compared (a morphological analyser was weighed and deferred), reversing it is
  expensive (`fts_query_version` makes evaluation history incomparable across
  the boundary), and it altered an interface — `"..."` in a query now means
  something. The rationale it absorbs has been trimmed from the CHANGELOG entry
  and the `fts_query` module documentation, which now summarise and link.

- **The cost of the full-text half is now measured, documented and guarded**
  (BU-03). `ORDER BY bm25(...)` scores every matching row before `LIMIT`
  applies, so the cost tracks how many rows the expression matches, not how
  many you asked for. Measured in the worst case (every phrase matching every
  row): a single-phrase query costs 4.3 / 16.0 / 32.8 ms at 5k / 20k / 40k
  rows, the 32-phrase `OR` costs 46.9 / 171 / 329 ms. Both are linear in the
  matching population; the **~10×** multiple between them is flat across corpus
  sizes, and cost grows roughly linearly with phrase count.

  Three things follow, all now in `docs/retrieval-pipeline`. Lowering a limit
  does **not** reduce this cost (339 ms at `LIMIT 1` vs 329 ms at `LIMIT 100`
  on 40k rows), so the over-fetch cap is left alone. Matching every row was
  always one common substring away (`"について"` does it with a single phrase),
  so per-token compilation did not raise the ceiling on rows touched — but it
  did raise the ceiling on cost by roughly 10×. And the knob that would bound
  the worst case is the phrase cap, not any limit; it stays where feature-48's
  retrieval evaluation measured it until the recall cost of lowering it has
  been measured too.

  The regression guard pins the *multiple* rather than an absolute timing,
  alongside an always-on test that the `OR` stays a union executed as one
  statement — that one counts statements traced out of SQLite, not calls into
  the Rust method that issues them.

### Changed (breaking)

- **`kb-mcp serve --bind <non-loopback>` now requires `--i-know`** (BU-01).
  `kb-mcp service install` has always refused a non-loopback bind without that
  flag, but `serve` accepted one with a single warning line — so the same
  exposure was one typo away on the command line. kb-mcp ships no
  authentication, which makes the bind address the only access control, so the
  two commands now agree.

  The gate covers the `--bind` flag only. A non-loopback address coming from
  `[transport.http].bind` in `kb-mcp.toml` still starts, because the published
  `intranet-http` recipe runs `kb-mcp serve` with no arguments. Note that such
  a bind is not universally warned about either: the startup warning fires only
  when the Host allow-list is missing or empty, so the documented intranet
  shape — a non-loopback bind plus an explicit `allowed_hosts` — remains silent
  by design, on the grounds that writing that list states the intent.

### Fixed

- **A query that exceeds the phrase cap now says so** (BU-31). Past 32 distinct
  phrases the trailing ones are dropped, so the search still succeeds and
  simply looks for less than was asked — a silent recall loss, logged at
  `debug` where nobody would see it. It is a `warn` now, naming how many
  phrases were dropped.

  The cap itself stays at 32. Measured across 37 golden queries, the largest
  produced 9 phrases, so the cap does not bind on real queries; halving it
  would halve the worst-case full-text cost (BU-03) and equally halve the query
  length at which genuine truncation begins. Given the choice between a visible
  bounded cost and a silent quality loss, the cost was kept. A test pins that
  realistic queries retain at least 2× headroom, so a future change that makes
  ordinary queries approach the cap fails rather than quietly truncating.

- **The hybrid search now has a test that fails when the full-text half stops
  contributing** (BU-04). Every existing fusion test gave the FTS-matching
  chunk the same embedding as the query, so the vector half alone put it first
  and the assertion held whether or not FTS returned anything. Measured: with
  `build_fts_query` stubbed to return `None` for *every* query,
  `test_search_hybrid_japanese_trigram` still passes. That is why the defect
  fixed in 0.16.0 survived fifteen releases.

  The new test inverts the layout — the FTS-matching chunk is the *farther* one
  and a decoy sits exactly on the query vector — so the top rank flips the
  moment the full-text half goes quiet.

- **Text files are now size-capped at index time** (BU-02). The 50 MiB raw-byte
  guard applied only to binary formats; `binary_size_exceeded` returned "fine"
  for anything else without even calling `stat`. A single oversized `.md` under
  `--kb-path` was therefore read into memory in full — and `rebuild_index` is
  an MCP tool, so any client could trigger that read on demand. Text now has
  its own cap (`MAX_RAW_TEXT_BYTES`, same 50 MiB, since the constraint is
  identical: one whole file in memory), enforced on all three paths that used
  the binary guard (full rebuild, watcher re-index, watcher rename). The skip
  message names which limit applied.

- **The most exposed HTTP configuration no longer starts silently** (BU-01).
  The startup warning for a non-loopback bind fired only when
  `[transport.http].allowed_hosts` was absent. Setting `allowed_hosts = []`
  suppressed it — yet an empty list makes rmcp accept *every* `Host` header
  (`host_is_allowed` returns early on an empty list), so `0.0.0.0` plus an
  empty list was both the widest-open shape and the only silent one. It now
  warns, with a message naming what is actually disabled.

  The warning also no longer implies that Host validation is a form of access
  control: any peer that can reach the port can send `Host: localhost`. It is a
  DNS-rebinding defence for browsers, not authentication. `README` says the
  same in both languages.

## [0.16.0] - 2026-08-12

### Changed

- **The FTS half of the hybrid search now works on natural-language queries**
  (feature-48). The whole query used to be wrapped in one quoted phrase, which
  over a trigram tokenizer is a verbatim substring search, so a sentence-shaped
  Japanese query matched nothing and the hybrid ran on vectors alone. Queries
  are now compiled into per-token phrases joined by `OR`, cut at script
  boundaries: `再ランキングの評価について` becomes
  `"再ランキング" OR "ランキング" OR "の評価" OR "について"`. Why this design and not
  a morphological analyser is recorded in
  [ADR-0002](docs/decisions/0002-compile-queries-into-per-token-fts-phrases.md).

  **This changes search results for every user, which is why it is a minor
  release.** What that means in practice:

  - A `"quoted section"` is kept verbatim, so quoting the whole query
    reproduces the old behaviour on demand. The flip side is that quotes now
    mean what they say: `"a""b"` looks for `a"b` where it used to look for the
    literal `"a""b"`.
  - A fragment shorter than three characters (the trigram floor) is joined to a
    neighbour **within the same separator-free group**; one with no neighbour
    is dropped, so `AI について` searches only for `について`. Quoting a wide
    enough region rescues it; quoting the short word alone does not.
  - A query whose fragments are *all* too short, such as `AI と ML`, falls back
    to the old whole-query phrase, so no query class regresses.
  - **No re-indexing is required.** The index, schema and tokenizer are
    untouched.

  Measured on a 650-document / 9,419-chunk knowledge base (bge-m3, no reranker,
  same index before and after): the golden set went from 16 of 26 queries where
  fusion can act to 26 of 26. MRR 0.955 → 0.962 (main golden) and 0.939 → 0.955
  (binary); recall@10 0.954 → 0.965. recall@5 fell 0.926 → 0.906 and nDCG@5
  0.894 → 0.876, from two queries where a second expected document slid from
  rank five to rank eight; the first hit was as good or better in both.

- **`kb-mcp eval` records `fts_query_version` in its config fingerprint.**
  Query compilation decides what search returns, so a change to it makes older
  runs incomparable in the same way a model or reranker change does. Runs
  recorded before this release read as version 1 and are dropped from the
  comparison instead of being reported as a retrieval regression by
  `--fail-on-regression`. Existing history files stay readable.

- **`match_spans` follows the same splitting as the search itself.** The
  citation offsets returned with each hit used to come from splitting the raw
  query on whitespace. That disagreed with the new quoting syntax — for
  `"Foundry Local"` it looked for the literal terms `"Foundry` and `Local"`,
  found neither, and returned an empty span list while the search itself
  matched correctly. Both sides now use one splitting rule. Two consequences:
  a quoted region highlights as a single span rather than word by word, and
  fragments below the trigram floor no longer highlight on their own, because
  they are not what the full-text half searched for either.

- **`kb-mcp tune` diagnostics changed meaning, not thresholds.** The `docfreq`
  column now counts chunks matching *any* of the query's phrases, so it is an
  upper bound on the document frequency of each individual phrase rather than
  the frequency of one phrase. `CLMP` therefore flags a query worth inspecting
  rather than proving that FTS5 has clamped every phrase's IDF. The report
  legend and the `exit 2` guidance were rewritten to say so.

## [0.15.2] - 2026-08-12

### Changed

- **Japanese CID-keyed PDFs now extract correctly** (AU-70, final act). The
  `oxidize-pdf` pin moves from `=4.1.1` to `=4.3.0`, which carries the fix this
  project reported and authored upstream
  ([bzsanti/oxidizePdf#469](https://github.com/bzsanti/oxidizePdf/issues/469),
  merged as PR #470): `/DescendantFonts` is now read in all four legal
  spellings, so a CID-keyed font with a predefined CMap and no `/ToUnicode` —
  what ReportLab emits — decodes to real text instead of byte-wise mojibake.
  Verified end-to-end: the fixture that v0.15.1 could only *refuse to index*
  now indexes as correct Japanese and is found by search. No kb-mcp test
  changed — the v0.15.1 fixture tests were written as dual-regime assertions
  ("if it is rejected, the rejection must name the decode failure; if it
  indexes, it must be the real text") and moved to the second regime on their
  own. The mojibake gates stay in place as defense-in-depth against decode
  failures from other causes. 4.3.0 also brings upstream extraction
  improvements (Tc/Tw/Ts applied to extraction, a space at TJ-operator
  boundaries, opt-in reading-order reordering — all off by default or
  non-breaking for kb-mcp's extraction path).

## [0.15.1] - 2026-08-10

### Fixed

- **A PDF that decoded to mojibake was indexed silently** (AU-70). A Japanese
  PDF whose CID-keyed font uses a predefined CMap with no `/ToUnicode` came out
  of extraction as its UTF-16BE bytes read one at a time — `第1章 概要` became
  `{, 1zà i…`. Nothing warned: the document was indexed, matched no query it
  should have matched, and consumed embedding time and corpus statistics
  regardless. Worse, mis-decoding turns one character into two, so the garbage
  *cleared* the 50 chars/page density gate (measured 1052 chars/page) while a
  correctly extracted Japanese slide deck (29 chars/page) was dropped — the
  gate was admitting the unusable and rejecting the usable.

  Such text is now detected and the document is skipped with a diagnosis that
  names the decode failure instead of blaming page density. Two complementary
  signals: C1 control codes (U+0080–U+009F) reaching 1% of the extracted
  characters — correctly decoded text never contains them, measured 0.00%
  across six correctly-extracted samples against 3.61–15.59% across four
  mis-decoded ones — and, for the one shape that emits no C1 at all, the
  alternating byte-pair signature of UTF-16BE read one byte at a time.
  Unvoiced-kana-only text has 0x30 for every high byte and low bytes under
  0x80, so it mis-decodes to pure ASCII (`あいうえお…` → `0B0D0F…`, 0.00% C1
  at 407 chars/page, measured on the pinned oxidize-pdf 4.1.1) and would sail
  through the C1 gate; its runs alternate a near-constant **leading** character with
  varied ones — natural words never do, and the mirror orientation
  (alternating identifiers like `1A2A3A`) is not flagged because bytewise
  decoding cannot produce it, and ≥30% of such characters
  rejects the document. Runs too short to judge alone — a label sheet or
  word list splits into 4-char tokens (measured 148 chars/page) — are
  aggregated document-wide and judged as a pool, so fragmentation does not
  reopen the hole. Recovery is not attempted — the crate has already
  collapsed NUL bytes to spaces by then, so the original bytes cannot be
  reconstructed. The gates now live in one function with the ordering as its
  documented contract, since running them the other way round is what produced
  both failures.

  The root cause is upstream in `oxidize-pdf` (4.1.1 through 4.2.2, and `main`):
  `/DescendantFonts` is read only when the CIDFont is written as an indirect
  reference, so a producer that writes it as a direct dictionary — ReportLab
  does, and ISO 32000-1 permits it — leaves `descendant_font` empty, which skips
  the `cid_encoding` branch that already resolves `UniJIS-UCS2-H` correctly.
  Verified by A/B: two PDFs differing only in that one respect decode to
  mojibake and to correct Japanese respectively.

### Changed

- **The PDF limitation notes were corrected against measurement.** README and
  ARCHITECTURE (both languages) said Japanese and other CJK PDFs "largely do not
  work", and that a TrueType-subset Japanese PDF "extracts so little" it trips
  the density threshold. Re-measured 2026-08-10: that form — what Word,
  LibreOffice and Google Docs export — extracts **correctly**, 569 chars/page on
  a dense Japanese report. The earlier figure of 45 chars/page came from a
  two-line test page and was the correct count for it, not evidence of loss.
  The density threshold stays at 50: a scan carrying only digitally-added page
  numbers and a "CONFIDENTIAL" stamp measures 39 chars/page, so lowering it
  would admit exactly what it exists to reject.

## [0.15.0] - 2026-08-10

### Fixed

- **A growing knowledge base was reported as a retrieval regression** (AU-71).
  `kb-mcp eval` decides whether two runs may be compared by comparing
  `ConfigFingerprint`, which describes configuration and nothing else —
  `golden_hash` is a hash of the golden YAML bytes alone. Adding documents to
  the knowledge base therefore left the fingerprint identical: the runs were
  judged compatible, the diff stayed on, and `--fail-on-regression` compared
  them. Rankings shift when the competition grows, and that arrived as a
  retrieval regression with nothing in the output mentioning the corpus at all.
  AU-61 closed the same hole for `[contextual].enabled`; the corpus was the
  remaining uncovered input.

  Each run now records the index it measured — document count, chunk count, and
  a digest over the indexed chunks themselves — and the header reports it,
  naming the change when there is one. A document rewritten in place moves
  neither count, so the digest is what keeps "unchanged" honest. The digest
  covers the chunks rather than the source files deliberately: chunks are what
  the search actually reads, so a rebuild that parses unchanged files
  differently — a changed `exclude_headings`, say — is caught even though every
  file hash held. The three reads share one transaction, because in WAL mode
  separate statements see separate snapshots and a `serve` watcher indexing
  alongside could otherwise produce a record of an index that never existed.

  **This deliberately does not disable the diff.** Putting the corpus into the
  compatibility test would have been the tidier fix and the wrong one: a
  knowledge base normally grows, so every added document would stop the
  comparison, leaving `--fail-on-regression` inert exactly when it is wanted.
  The runs stay comparable and the output says what moved, so a drop can be
  read correctly. When a regression is reported and the corpus also changed,
  the failure message says so, because that is the first thing to suspect.

  `--format json` gains `corpus` and `corpus_changed`; the latter is `null`
  when there is nothing to compare against, kept distinct from `false`. History
  written before this release carries no corpus and is never reported as
  changed. The `--fail-on-regression` help text, which had listed compatibility
  as "model / reranker / k_values / golden_hash" since before `metric_version`,
  `mmr`, `parent_retriever`, `fusion` and `contextual` joined it, is corrected.

- **A PDF that could not be decoded was reported as a scanned image, sending
  users after OCR they do not need.** The under-50-chars-per-page check
  announced "PDF appears to have no text layer (scanned image PDF) — skipping
  (OCR not supported)", asserting a cause it had not established. Measured
  2026-07-28 against oxidize-pdf 4.1.1: a Japanese PDF embedding a TrueType
  subset — what Word, LibreOffice and Google Docs export — extracts about 45
  chars/page and lands in exactly that branch, while `pdfminer.six` reads the
  same file perfectly. The text layer is present and conformant; what is
  missing is the decoding. Anyone following the message would have gone
  looking for OCR when the problem is a CMap.

  The diagnostic now reports what it measured and offers common causes as an
  open list — a PDF that decodes correctly but genuinely carries little text
  per page, such as a cover sheet or a label, reaches this branch too, so any
  closed enumeration would be wrong in the same way the original assertion
  was. **The underlying CJK extraction gap is not fixed** and
  is now stated plainly in both READMEs and both architecture documents: a
  CID-keyed Japanese PDF indexes as mojibake and can never be matched, and a
  TrueType-embedding one is dropped. Japanese PDFs should be considered
  unusable for now.

- **The tray no longer flashes a console window** on every Start / Stop /
  Restart and on `--with-tray` autostart install (AU-66). `kb-mcp-tray.exe` is
  a GUI-subsystem binary and so owns no console; `powershell.exe` is a
  console-subsystem program, so Windows was **allocating a fresh console for
  it** on each call. Redirecting stdout and stderr does not prevent that —
  only the `CREATE_NO_WINDOW` creation flag does. Measured from a
  GUI-subsystem parent with every handle piped, the child's own
  `GetConsoleWindow()` returns non-zero by default and `0` with the flag.

  The same fix already existed on the logon path, where v0.9.1 introduced the
  GUI-subsystem `kb-mcp-svc.exe` to detach-spawn the daemon; the tray's own
  PowerShell calls were never given it.

- **`kb-mcp service install` now says when it could not use the svc launcher**
  (AU-67). It prefers `kb-mcp-svc.exe` for the logon task and falls back to a
  console-visible Action when the sibling is missing — previously without a
  word. `kb-mcp-svc.exe` was not attached to a release at all until v0.14.0,
  so **every** installation from a release archive between v0.9.0 and v0.13.1
  took the fallback: users saw a console window at each logon while the v0.9.1
  fix meant to prevent it appeared to be in place, and nothing pointed at the
  cause. The warning now names the archive to extract and how to redo the
  install.

### Added

- **Architecture Decision Records under [`docs/decisions/`](docs/decisions/).**
  Decisions that compared real alternatives, are expensive to reverse, and
  affect structure, dependencies, interfaces, or non-functional
  characteristics now get one canonical record —
  [MADR](https://adr.github.io/madr/) format, English and Japanese pairs,
  superseded rather than edited.
  [ADR-0000](docs/decisions/0000-record-decisions-as-adrs.md) states the
  process and the threshold; [ADR-0001](docs/decisions/0001-withdraw-xls-legacy-biff-support.md)
  covers the v0.14.0 `.xls` withdrawal.

  This is a consolidation, not an addition: the reasoning behind the `.xls`
  withdrawal had been duplicated across this changelog, both READMEs, and a
  source comment, none of which recorded the options that were rejected. Those
  three now carry a summary and a link.

### Changed

- **`kb-mcp tune` recommends a change less readily: criterion 3 now requires
  the held-out mean gain to exceed 3 x the paired SE, not 2 x** (AU-68). The
  criterion was written to be a one-sided 2 sigma test, which would fire on
  about 2.3% of golden sets that contain nothing to find. It did not: AU-16
  measured `SD({d_j}) / sqrt(N)` at 0.53-0.60 of the true standard error,
  because the leave-one-out folds share training rows, and the resulting gate
  produced an "adopt" verdict on **12.7%** of null golden sets — roughly one
  run in eight, on data with no real winner at all.

  The replacement was picked by sweeping the multiplier against that rate
  rather than by argument. At 3 the null adoption rate falls to 3.4% (N=26)
  and 3.1% (N=12), while the power to detect an edge that is genuinely there
  goes from 99.0% to 95.2% — a 3.7x cut in false adoptions for 3.8 points of
  power. Raising criterion 2 instead was measured and rejected: taking the
  mean-delta floor from 0.02 to 0.04 moves the null rate only to 12.1% while
  halving that same power to 51.9%.

  In practice a `tune` run that previously ended in "adopt" may now end in
  "keep the built-in defaults". That outcome was always the expected one — the
  RRF paper measured ~0.4% relative MAP movement across k in [30, 100] — and
  the verdict now carries closer to the confidence it claims. The sweep is
  `au68_adoption_rate_across_the_two_thresholds` in `tune.rs`; both the
  English and Japanese `docs/eval` pages carry the numbers.

### Internal

- **Retrieval quality of the binary formats is now measured** (AU-24).
  `.pdf` (v0.10.0) and `.docx` / `.xlsx` / `.pptx` (v0.11.0) had parser tests
  and an indexing end-to-end test, but nothing asked whether a query about a
  binary document's contents actually retrieves it — the golden set the
  project tracks is 26 queries over 49 documents, every one of them `.md`, so
  every recall / MRR / nDCG figure ever reported was blind to those four
  formats. `tests/eval_binary_formats.rs` runs `kb-mcp eval` over a corpus
  mixing all five, one query per format.

  The assertion is that each format's document ranks **first** for its own
  query. `recall@5` would have been vacuous: a five-document corpus returns
  everything within the first five hits no matter how badly extraction
  behaves. Eight Markdown distractors plus a rank-1 assertion make the claim
  falsifiable, which was verified by mutation — replacing the `.docx` body
  with off-topic text drops it to rank 8, still inside `top_k` and still
  scoring `recall@10 = 1.0`.

  Topical vocabulary appears only in document bodies; filenames and headings
  are deliberately generic, because a chunk heading carries an FTS weight of
  2.0 and these formats fall back to a filename-derived title, so either would
  let a document rank first with its body extraction broken — the shape AU-13
  had.

## [0.14.0] - 2026-07-27

### Added

- **`kb-mcp-tray.exe` and `kb-mcp-svc.exe` are attached to the release.** They
  never had been. Both crates set `publish = false`, and cargo-dist skips a
  `publish = false` package unless `[package.metadata.dist] dist = true` says
  otherwise — so from v0.9.0 onward the release workflow built and announced
  `kb-mcp` alone, while the READMEs told Windows users to take the tray out of
  a release archive that did not contain it. Two changes were needed, and
  either one alone changes nothing: `dist = true` on both packages, and their
  versions moved to 0.14.0, because an unqualified `vX.Y.Z` tag announces only
  the dist-able packages carrying that exact version. Verified with
  `dist plan --tag=v0.14.0` against the pinned cargo-dist 0.31.0, and by
  building both with the release `dist` profile for `x86_64-pc-windows-msvc`.

  Each is its own archive — `kb-mcp-tray-x86_64-pc-windows-msvc.zip` and
  `kb-mcp-svc-x86_64-pc-windows-msvc.zip` — not extra files inside the `kb-mcp`
  archive, which is what the READMEs had claimed. Extract the tray next to
  `kb-mcp.exe`, where `kb-mcp service install --with-tray` looks for it.

  Practical consequence beyond the tray: `kb-mcp service install` prefers
  `kb-mcp-svc.exe` for the logon Action and silently falls back to a
  console-visible one when the sibling is missing. Since the launcher was
  never shipped, every installation from a release archive took the fallback,
  and the v0.9.1 "no console flash at logon" fix has not reached anyone until
  now.

### Removed

- **`.xls` (legacy BIFF) is no longer indexed** (AU-06). Listing `"xls"` in
  `[parsers].enabled` now fails at startup with an explanation instead of
  registering the parser. calamine materialises every sheet of a workbook
  densely while opening it, before kb-mcp regains control, and BIFF bounds a
  *sheet* but places no bound on a *workbook* — so a small crafted file can
  exhaust memory, and an allocation failure aborts the process rather than
  skipping the file. Convert affected workbooks to `.xlsx`, which is read as a
  stream. The measurements, the options that were rejected, and the conditions
  under which `.xls` could return are recorded in
  [ADR-0001](docs/decisions/0001-withdraw-xls-legacy-biff-support.md)
  ([日本語](docs/decisions/0001-withdraw-xls-legacy-biff-support.ja.md)).

  `kb-mcp index` now validates `[parsers].enabled` before it touches anything
  at all. The check used to run after the database was opened, after the
  embedding model was loaded, and — with `--force` — after the reset, so a
  config carrying an id this build rejects (which `"xls"` now is, and which an
  upgraded installation may still hold) emptied the database and then exited
  with an error, leaving no index. Even without `--force` it created the
  database and ran schema migrations for a run that could not succeed.
  Deciding whether an id is valid needs only the config string, so it now
  happens first: a rejected config leaves no database behind and downloads
  no model.

  `kb-mcp serve` now says so when the index still holds documents whose
  extension `[parsers].enabled` no longer covers. Those rows are pruned by
  the next `kb-mcp index`, but `serve` does not index, so an installation
  that only ever runs the server keeps them — and they surface as hits that
  search returns and `get_document` then refuses, the same "findable but not
  openable" shape as AU-02. The warning names the count and an example and
  points at `kb-mcp index`; it does not delete anything, because a narrowed
  `enabled` list is often temporary and silently dropping rows at every
  startup would be worse than the confusion it prevents.

### Fixed

- **A Windows shortcut path or service error came back garbled on a
  non-English system** (AU-04). A redirected `powershell.exe` writes in the
  active code page, not UTF-8, and every call site decoded it with
  `String::from_utf8_lossy` — so on a Japanese host CP932 became a run of
  U+FFFD. For `kb-mcp service install` and the tray's Start / Stop / Restart
  that lost the text of the failure being reported. For the tray's autostart
  installer it was not a display problem at all: the helper returns the path
  of the `.lnk` it created and the caller turns that string into a `PathBuf`,
  so an account whose profile directory contains non-ASCII characters had the
  wrong shortcut path stored. PowerShell is now asked for UTF-8 rather than
  guessed at, at the single point where each backend spawns it, and output
  that becomes a value is decoded strictly — a lossy decode returns success
  with a corrupted path, which nothing downstream can detect. Output that
  only feeds a diagnostic message still decodes leniently, since an error
  path must not lose the error it was reporting, but now says when characters
  were replaced. The two `schtasks` calls are unaffected: `schtasks` is not
  PowerShell, and only ASCII fields are read from its output.

- **PDF text extraction had no ceiling on how much it would produce**
  (AU-05). The audit filed this as "no decompression budget", but the crate
  turned out to have several: reading its source at the pinned 4.1.1 shows a
  256 MB cap per decompressed stream, enforced incrementally, a compression
  ratio guard, and a 100,000-page limit. Two real gaps sat above those. The
  per-page text limit the crate offers — `ExtractionOptions::max_extracted_bytes`,
  which bounds accumulation rather than truncating a finished string — defaults
  to `None`, and kb-mcp never set it. And every one of the crate's guards is
  per stream or per page; nothing watches the total, so pages could be summed
  without limit. That is the same shape as the per-entry-but-not-cumulative
  hole closed for OOXML in v0.11.0. Extraction now runs page by page with the
  per-page limit set and a running total capped at the same 50 MB used for
  binary input, and a page that hits the per-page limit says so instead of
  quietly losing text. Output for well-formed PDFs is unchanged — a test
  asserts the new path returns exactly what the crate's own `extract_text`
  does, and the extractor is reused across pages so its cross-page font cache
  still applies. A text budget bounds memory but not decompression: a file
  whose streams expand into operators emitting almost no text would keep that
  counter near zero while still being fully decompressed, so extraction also
  stops after 120 seconds — the crate exposes no cumulative decompression
  accounting, and the timeout it does define is not wired into the extraction
  path. That residual was bounded to begin with, since input is capped at
  50 MB and DEFLATE tops out near 1032:1, but the ceiling was measured in
  minutes rather than seconds.

- **A damaged docx or pptx was indexed silently, with part of its text
  missing** (AU-13). Every OOXML reader ended its event loop with
  `Err(_) => break`, so a file whose XML stops partway — a truncated copy, a
  bad transfer — returned whatever had been read so far as a complete,
  successful parse. It then sat in the index with content missing and nothing
  said about it. All six XML loops (`word/document.xml`, four in the pptx
  reader, and `docProps/core.xml`) now name the file and the part they were
  reading and say the text is truncated there. The partial text is still
  kept: for a damaged file, some of it beats none of it, and per-file skipping
  on hard errors already exists from AU-21.

  In the same pass, docx now treats `<w:br/>`, `<w:cr/>` and `<w:tab/>` as the
  separators they are. They appear as siblings of `<w:t>`, so ignoring them
  ran the surrounding words together — a paragraph reading "line one" then
  "line two" was indexed as `line oneline two`, which matches neither phrase.

- **One `search` request could occupy the server for minutes** (AU-17). The
  `query` string has been capped at 1 KiB since v0.7, but the list filters
  travelling in the same request — `path_globs`, `tags_any`, `tags_all` — had
  no limit on how many entries they carried or how long each one was, and the
  HTTP transport sets no body-size limit either. `tags_any` is the sharp edge:
  it is not a SQL predicate but a linear scan run against every candidate, so
  its cost grows with entries × candidates. Measured on a debug build, a
  request carrying 1,000,000 tags against 1,000 candidates spent 85 seconds;
  100,000 spent 8.2. Patterns behave similarly through glob compilation —
  100,000 of them take 1.65 s, and a single 100,000-character glob takes 0.5 s
  (globset only rejects one on its own at around a million characters, after
  2.8 s). Each list is now limited to 64 entries of at most 1 KiB, checked at
  the MCP boundary and again inside `compile_path_globs` so the CLI is covered
  by the same rule. Because those checks can only run once the request has been
  deserialized, the HTTP transport also caps request bodies at 1 MiB, which it
  had not done at all — otherwise a body carrying a million tags would still be
  buffered and parsed in full before anything could reject it. The stdio
  transport is deliberately left unbounded: its client is a local process with
  the user's own privileges, so there is nothing there to protect.

- **A `bind` value in `kb-mcp.toml` could run a command when the tray opened
  the web UI** (AU-12). The tray split `bind` at its last colon and carried
  both halves into its URLs as strings, so anything written there ended up in
  `ui_url` — which was handed to `cmd /c start`, and `cmd.exe` parses what
  follows `/c` as a command line. Rust's `Command` only quotes arguments that
  contain whitespace, so an `&` passed straight through: measured, `cmd /c echo
  <url>&ver` ran `ver`. A `bind` of `127.0.0.1:3100&ver&` was enough. The same
  string-splicing let `127.0.0.1:3100@evil.example` through, where the part
  before the `@` becomes *userinfo* and the real host is `evil.example` — the
  tray's status polling would have gone there on its own, without anyone
  clicking anything.

  `bind` is now parsed as `<ipv4>:<port>`, `[<ipv6>]:<port>` or
  `localhost:<port>`, and the tray rebuilds its authority from the host class
  and the numeric port, so no byte of the config string reaches a URL. An
  unparseable `bind` stops the tray at startup with an error naming the
  setting. Opening the UI now goes through `ShellExecuteW`, which treats its
  argument as a shell object rather than a command line; since that API will
  also launch an executable it is given, the URL is checked to be `http://` or
  `https://` first.

- **A path containing `&` or `<` produced a plist that launchd cannot read**
  (AU-10). `render_plist` interpolated the binary path, the config directory
  and the service name straight into `<string>` elements. All three of `&`,
  `<` and `>` are legal in a macOS filename, so installing from
  `/Users/a&b/bin/kb-mcp` wrote a plist that is not well-formed XML — and the
  failure surfaces at `launchctl load`, after `kb-mcp service install` has
  already reported success. Every interpolated value is now XML-escaped.
  On the systemd side, a path containing a newline is refused with a message
  naming the offending field instead of being written into a unit file, where
  everything after the newline would be read as a further directive; and the
  binary path in `ExecStart=` is quoted when it contains spaces, which
  previously turned `/home/john doe/bin/kb-mcp` into the command
  `/home/john` with `doe/bin/kb-mcp` as its first argument. A literal `%` in
  that path is doubled, since specifiers are expanded before unquoting.
  `WorkingDirectory=` is deliberately left verbatim: systemd.syntax(7)
  describes quoting only "for settings where quoting is allowed" without
  enumerating them, and emitting quotes a setting does not interpret would
  break paths that work today.

- **A `--force` reindex that failed partway through destroyed the index it was
  replacing** (AU-11). `reset_for_model` performed five writes with no
  transaction around them: three `DELETE`s, a drop-and-recreate of the
  `vec_chunks` vector table, and the `index_meta` update recording the new
  model. Anything that stopped it in the middle left a state no later run
  repairs on its own — documents present but chunks gone, or a `vec_chunks`
  built for the new dimension while `index_meta` still named the old model.
  The worst case is not hypothetical: `recreate_vec_chunks` drops the table
  before creating its replacement, and `CREATE VIRTUAL TABLE ... USING vec0`
  rejects a dimension above 8192, so a request for a larger one left the
  database with no `vec_chunks` at all. The five writes are now one
  transaction, and it steps aside when a caller has already opened one, since
  SQLite has no nested transactions. Verified that virtual-table DDL does take
  part in a rollback — the documentation does not promise it, so it was
  measured: dropping and recreating `vec_chunks` at a different dimension
  inside a transaction, then rolling back, restores the original table and its
  rows.


- **`kb-mcp eval` compared runs from either side of a `[contextual]` switch as
  if they were the same experiment** (AU-61). Turning contextual retrieval on or
  off changes every chunk's embedding and FTS text and requires a `--force`
  re-index, but the run fingerprint recorded only the model, reranker, limit,
  k values, golden hash, metric version and the MMR / parent-retriever / fusion
  settings — so `--fail-on-regression` happily diffed a context-on run against a
  context-off baseline and could fail the build over a difference that is not a
  regression. The fingerprint now carries the index's context mode, read from
  `index_meta.context_mode` rather than from the config, since it is the index
  that determines what was measured. Context-off runs record nothing and stay
  comparable with every baseline taken before this existed; a baseline recorded
  with context on becomes incomparable once, the same way the metric-version
  bump worked.


- **A crafted `.xlsx` could make indexing decompress far more than the 50 MiB
  cap by lying about its size** (AU-20). The preflight that runs before
  calamine summed each entry's *declared* uncompressed size, and the ZIP
  format does not enforce that number — the CRC is only checked after the
  whole entry has been decompressed, and zip 8.6 does not bound deflate output
  by the declaration either. Measured: a 101 KB workbook declaring 10 bytes
  for its worksheet expanded to 100 MB, sailed through the preflight, and kept
  calamine busy for 13 seconds; the ratio scales linearly, so a file still
  under the 50 MiB input cap could demand tens of gigabytes. The preflight now
  decompresses each entry for real, discarding the output and stopping one byte
  past the remaining budget, so both the memory and the work it can be made to
  do stay bounded regardless of what the archive claims. The same file is now
  rejected in 0.7 s with a `zip-bomb guard` error, and the run continues with
  the other files. Legitimate workbooks pay one extra decompression pass:
  measured at ~5 ms for 11.8 MB of XML, against embedding costs in the hundreds
  of milliseconds.

  It also no longer picks which entries to check by filename suffix. calamine
  resolves a worksheet through its relationship `Target` and never looks at the
  suffix, so a part named `xl/worksheets/payload` is read normally while a
  suffix-based check skips it — the third bypass of the same kind, after fixed
  paths and missing `.rels` in v0.11.0. Every entry now counts, which makes the
  guarantee statable without reference to naming: **an archive may decompress
  to at most the cap, in total**. The cost is that images under `xl/media/`
  count too, so a workbook whose entire decompressed content exceeds 50 MiB is
  skipped — with the raw input already capped at 50 MiB and images inflating
  about 1:1, that means a file near the cap that is mostly pictures.

- **One malformed Office document could abort an entire `kb-mcp index` run**
  (AU-21). The indexer already skips a file whose parser returns `Err`, but a
  **panic** unwinds straight past that `match`, and indexing is sequential, so
  the run dies at the offending file — files after it are never indexed. Only
  the PDF parser was protected; `docx` / `xlsx` / `pptx` were not. This is not
  hypothetical: a spreadsheet declaring `<dimension ref="B2:A1"/>` makes
  calamine compute `end - start` on unsigned values, which panics in any build
  with debug assertions. On a two-file knowledge base the old binary exited
  101 without indexing anything; it now logs `Skipping evil.xlsx: parse
  failed: … xlsx parser panicked: attempt to subtract with overflow` and
  finishes normally.

  Rather than repeat a `catch_unwind` in three parsers, the entry point
  `parse_bytes` now wraps `parse_bytes_inner` (the new override point) for
  **every** parser, present and future — the isolation belongs to the boundary
  where untrusted files meet third-party crates (calamine, zip, quick-xml,
  oxidize-pdf), not to individual formats, since we cannot enumerate the panic
  sites inside them. It sits on a `ParserExt` extension trait with a blanket
  impl rather than being a default method on `Parser`, so no parser can
  override it and quietly opt out of the guard. The panic payload is carried
  into the error message, so suppressing the backtrace does not cost the
  diagnosis. The PDF-only guard is gone, replaced by the shared one.

- **The tray's Stop and Restart could not stop the daemon, and said they
  had** (AU-65, a v0.9.1 regression). Both called `Stop-ScheduledTask`, which
  terminates only the process the scheduler itself launched. Since v0.9.1 that
  process is `kb-mcp-svc.exe`, the console-hiding launcher, which detach-spawns
  the daemon and exits immediately — so the task reads as finished and the
  cmdlet has nothing left to stop. It still returns success, so the tray
  reported the stop as done while the daemon kept serving. Measured on a probe
  task: stopping a task whose own process was still running killed that process
  and left its child alive, so the scheduler's reach does not extend to
  descendants and keeping the launcher alive would not have helped either.
  `/api/admin/status` now reports the daemon's `pid`, and the tray terminates
  that process through the Win32 API — one `OpenProcess`, then the image-name
  check and the termination both on that handle, so the pid is resolved exactly
  once and a recycled pid cannot be hit. This also covers pre-v0.9.1 installs,
  where the daemon is the task's own process; `Stop-ScheduledTask` is kept only
  as a fallback. Most importantly the stop no longer trusts the mechanism: it
  confirms the daemon is gone by **binding its configured address**, and only
  then reports success. That is what makes `restart` safe, and it makes the
  whole family of silent failures impossible to reproduce rather than fixed
  case by case. Binding is what settles it because probing does not: an HTTP
  client never classified a refusal as one, a raw TCP connect times out instead
  of being refused wherever the firewall drops packets to closed ports, and
  probing loopback misses a daemon holding the wildcard address entirely —
  Windows lets a specific address bind alongside a wildcard listener.

  Known limitation: a daemon from v0.9.1 up to this release does not report a
  pid, so the first stop after upgrading the tray still cannot reach it and
  says so instead of claiming success. Stop that daemon once by hand; every
  later one reports its pid.

  The first implementation generated a PowerShell `Stop-Process` script, and
  five review rounds found five defects in it — none in the logic, all in
  PowerShell's error and exit-code semantics (`-ErrorAction SilentlyContinue`
  still exits 1, `try`/`catch` does not change that, both `Stop-Process -Id`
  and `-InputObject` re-resolve the pid because `Process.Kill()` reopens by
  number, and a denied handle was indistinguishable from a missing process).
  Each fix opened the next hole, so the approach was replaced rather than
  patched further. The behaviour is now covered by tests that spawn real
  processes and assert they do or do not get terminated, plus an end-to-end
  test against an actual daemon — which caught one more defect the unit tests
  could not have.

- **Tool schemas advertised constructs that break strict tool-calling
  runtimes** ([#75](https://github.com/alphabet-h/kb-mcp/issues/75)). Every
  optional parameter was published as a union type — `{"type": ["string",
  "null"]}`, 26 of them — alongside Rust-width `format` values such as
  `uint32` and `float`. All of it is valid JSON Schema 2020-12 and clients
  built on the official SDKs handle it, but OpenAI-style function calling
  rejects `null` inside a union, and runtimes that compile the schema into a
  decoding grammar (llama.cpp, Ollama, vLLM) have long-standing bugs with
  union types; the workaround published for them is exactly to strip `null`
  out of the type array. When a runtime cannot build a call, the model tends
  to emit its raw tool-call template as plain text, which never reaches the
  server. kb-mcp now advertises plain single types, and replaces each width
  `format` with the explicit `minimum` / `maximum` it stood for. Nothing the
  server accepts changes: optionality was already carried by the field's
  absence from `required`, and an explicit `null` still deserialises to
  `None`. Writing the integer bounds out matters because `schemars` emits
  `minimum: 0` for unsigned types but never a `maximum`, so removing the
  format alone would have advertised a domain *wider* than the server
  accepts — a client would be told `4294967296` is a valid `u32`, and serde
  would reject it before any handler saw it.

- **The nightly `--include-ignored` run raced itself whenever the model
  cache was cold.** Several integration-test binaries each spawn `kb-mcp`
  as a subprocess, so on a cold cache they all reach for the same
  HuggingFace blob lock at once and every one but the winner dies with
  "Lock acquisition failed". `ci.yml` gained a serial pre-warm step for
  this in #71, but `nightly.yml` never did — and the nightly model cache
  is precisely what the 10 GB per-repository cache limit evicts first, so
  the failure was waiting for the first night after an eviction. The
  nightly job now pre-warms the cache single-threaded before running the
  full suite.
- **The nightly Linux leg re-downloaded 4.6 GB of models every run.** The
  job stayed green, so the only visible symptom was its saved cache
  shrinking from 2.6 GB to 74 MB. Setting `FASTEMBED_CACHE_DIR` does not
  put every model in one place: a unit test tears down by calling
  `remove_var("FASTEMBED_CACHE_DIR")`, which clears the variable for the
  whole process — `cargo test` runs its tests as threads, not as separate
  processes — so any model initialised after that point resolves to the OS
  default directory instead. BGE-M3 and the reranker load late enough to
  land outside the cached directory. The job now caches both locations, and
  the root cause is gone too: the decision that test covers is now a plain
  function taking the environment state as an argument, so the test asserts
  on it without touching process-wide state at all.
- **A failed model download left the nightly run permanently broken.** A
  transient 503 from the HuggingFace CDN — observed while repeatedly
  exercising a cold cache — failed the run, and because a cache is only
  saved when the job succeeds, the next night started cold as well and had
  the same chance of failing. The pre-warm step now retries up to three
  times with a growing backoff. Retrying is safe here specifically because
  the step exists to populate the cache, not to report on the code: the
  suite that carries the actual signal runs afterwards, unretried.
- **The nightly coverage job failed intermittently on the same download
  race.** It had neither a model cache nor a pre-warm step, so every run
  downloaded BGE-small from cold with several test binaries competing for
  the lock. It now restores the cache the `ignored-tests` job saves — read
  only, so it cannot win the key and lock that job's much larger archive
  out of storage — and pre-warms serially for the days the cache misses.
- **The PR CI's model cache could never be replaced once it had been
  written** (AU-18, AU-53). Its key was `fastembed-bge-small-<os>`, with
  nothing in it derived from the dependency graph, and `actions/cache`
  refuses to overwrite an existing key — it logs `Cache hit occurred on the
  primary key ..., not saving cache.` The first archive ever saved for an OS
  was therefore the one every later run restored, no matter what happened to
  `fastembed` or `ort` afterwards, and the job stayed green while checking
  the code against a stale model tree. The key now carries
  `hashFiles('Cargo.lock')` plus a hand-turnable version segment, which is
  what `nightly.yml` has done since its own archives went stale. It
  deliberately has no `restore-keys`: a prefix fallback lets a partially-hit
  run re-save the old contents under the new key, which is the same freeze
  reached by a different route, and the archive here holds only BGE-small
  (~130 MB), so a genuine miss costs one download.

### Internal

- **The unit and plist templates now live in one always-compiled module**
  (`src/service/render.rs`, part of AU-10). They previously sat inside
  `service::linux` and `service::macos`, which are gated on `target_os`, so the
  plist template was compiled only on macOS runners and the unit template only
  on Linux ones — a typo in either was invisible everywhere else, including
  locally. Both are pure functions over `InstallContext`, so they and their
  escaping helpers now build and are tested on all three CI legs;
  `service::linux::render_unit` and `service::macos::render_plist` remain as
  re-exports, so nothing that called them had to change. This is the same move
  AU-07/08 made for `child_args`.

- **`kb-mcp service status` / `list` had no tests at all** (AU-14). Everything
  the two subcommands print goes through three functions in
  `src/service/status.rs`, and not one of them was covered: the toml fallback
  that fills in `bind` and `kb_path` when the OS cannot report them, and the
  two formatters. The fallback is now split so its decision — which field wins
  when both the OS and `kb-mcp.toml` have an answer — is a plain function over
  an already-read config string, following the same shape as
  `build_register_script` and the AU-63 fix. That matters here because the
  alternative, driving it through `KB_MCP_CONFIG_HOME`, would have put a second
  process-wide environment mutation into a suite that runs its tests as threads
  — exactly what AU-63 removed. Seventeen tests now cover all three
  `ServiceState` arms, each field falling back independently, an absent,
  malformed, or irrelevant config, and both output formats. One of them pins
  something no eye-check reliably catches: that the columns `format_row` emits
  line up with the header `run_list` prints above them. Behaviour is unchanged.

### Documentation

- **`docs/` subpages that described behaviour the code does not have** (AU-46,
  AU-47, AU-48, AU-49). `eval.md` listed graded relevance as "parsed tolerantly
  but ignored"; every golden struct is `deny_unknown_fields`, so a `relevance:`
  key aborts the run — `unknown field 'relevance', expected 'path' or
  'heading'`, exit 1, before anything is evaluated. Its troubleshooting table
  listed an error string (`expected path not in index`) that appears nowhere in
  the source; the real symptom is a per-query `✗ <id>  recall@N: 0.00` line. It
  also claimed runs at default fusion settings stay comparable with
  pre-v0.13.0 baselines, but `metric_version` went 1 → 2 and the fingerprint is
  compared whole, so those runs are skipped — as the same file said two
  paragraphs earlier. `filters.md` was missing `min_quality` /
  `include_low_quality`, and gave the `low_confidence` formula as
  `top1.score / mean` when the implementation uses `max(scores) / mean` — they
  differ exactly when MMR has re-ordered the results. `citations.md` gave one
  condition for a null `match_spans` (there are three: non-ASCII query, empty
  query, content over 256 KiB) and promised "all match positions" where 100 per
  chunk is the cap. `retrieval-pipeline.md` still described a 2-column FTS
  index. The `tune` section now also documents the context-axis warning, which fires
  on default-configured KBs that reach the grid (a golden set with no effective
  FTS queries exits earlier).

- **The web UI and admin API were absent from the README** (AU-60). `/ui` and
  `/api/admin/status` have shipped since v0.8.0, but the only mentions were in
  the architecture doc and the Windows tray section — so anyone not running the
  tray had no way to learn they exist. Documented with the response shape, the
  loopback-peer restriction, the SSH-forward recipe for remote hosts, and why a
  reverse proxy must not map those routes. Also fixed the dead TLS-section
  anchor in both READMEs (AU-62), refreshed the hybrid-search description
  (three FTS columns, configurable `k` and weights), corrected the tray
  Start/Stop description to match v0.14.0, and brought `CLAUDE.md`'s format and
  subcommand lists up to date.

- **Deployment recipes that could not work as written** (AU-34, AU-35,
  AU-37, AU-38, AU-39, AU-45). The NAS recipe put `.kb-mcp.db` on the share
  and had every machine open it, which SQLite documents as unsupported:
  "All processes using a database must be on the same host computer; WAL does
  not work over a network filesystem." That is not a writer-only restriction —
  readers take part in the same shared-memory protocol — so no mount flag or
  single-writer rule could make it safe. The recipe now keeps the KB files on
  the NAS and gives **each machine its own index on local disk**, which falls
  out of mounting the share at a path whose parent is local (`.kb-mcp.db` is
  created beside `kb_path`). If you want one shared index, that is what the
  intranet-http recipe is for. The old advice to mount read-only was doubly
  wrong: kb-mcp opens the database read-write, and a WAL database cannot even
  be read without creating its `-shm` / `-wal` sidecars — measured with the
  directory made non-writable, `kb-mcp status` fails with `Error code 14:
  unable to open database file`. The intranet recipe
  never mentioned `[transport.http].allowed_hosts`, whose default is loopback
  only, so every LAN client following it was answered with 403 no matter what
  `bind` said; the config and both READMEs now cover it, including behind a
  reverse proxy. The personal recipe told you to `cargo install --path .`,
  which fails on the workspace root (`--path kb-mcp`), linked one directory
  too high after the workspace split, and described the reranker as loaded
  when the key is commented out — in that state `rerank: true` is a silent
  no-op, which is now stated where the claim used to be. The hook sample only
  rebuilt for `.md`, so a KB with Office or PDF files silently went stale; it
  now takes a `KB_EXTENSIONS` list defaulting to every supported format, with
  case-insensitive matching. Also documented: the intranet recipe uses a
  system unit deliberately rather than `kb-mcp service install` (user-level),
  and `/ui` plus `/api/admin/*` refuse non-loopback peers, so they cannot be
  reached from the LAN directly — but a reverse proxy on the same host
  presents a loopback peer and an allow-listed Host, so it has to map `/mcp`
  and `/healthz` only.

### Changed

- **AU-07 / AU-08**: The Windows service installer's PowerShell script is now
  built by a pure function, so the two hot-fixes baked into it have regression
  tests. `register_via_powershell` previously assembled the script and spawned
  the process in one body, which left both untested: the v0.8.3 fix (use
  `Register-ScheduledTask`'s Action/Trigger/Settings parameter set — `-Xml`
  fails user-level registration with HRESULT 0x80070005) and the v0.9.1 fix
  (an Action pointing at `kb-mcp-svc.exe` must pass no `-Argument`, because
  that launcher prepends `serve` itself). The second was an invariant split
  across two crates, documented with a comment on each side and asserted by
  neither, and both failure modes appear only at the *next logon* — well after
  `kb-mcp service install` reports success. The filesystem probe now lives in
  `resolve_action_target` and the rendering in `build_register_script`,
  matching how the Linux and macOS backends already expose `render_unit` /
  `render_plist`. `kb-mcp-svc` gained the corresponding `child_args`, compiled
  on every platform so its half of the invariant is checked on the Linux and
  macOS CI legs too. The rendered script is byte-identical; no behaviour
  changes.

- **AU-09**: The nightly `ignored-tests` job now runs on `windows-latest`
  in addition to `ubuntu-latest`. The Windows-only `#[ignore]` tests —
  Task Scheduler registration (`tests/service_install_integration.rs`) and
  tray `.lnk` install/uninstall
  (`crates/kb-mcp-tray/tests/install_integration.rs`) — had no CI coverage
  at all, because the only job passing `--include-ignored` ran on Linux.
  The two tests that each pull a ~2.3 GB model (BGE-M3 and the
  cross-encoder reranker) are skipped on the Windows leg: both assert
  OS-independent properties that the Linux leg already covers,
  `windows-latest` ships only 14 GB of free disk, and the Actions cache is
  capped at 10 GB per repository. The job caches both directories models
  can land in — the workspace-relative one that `FASTEMBED_CACHE_DIR`
  selects, and the OS default that `resolve_cache_dir` falls back to — and
  the cache key prefix moved to `fastembed-v4-` so that none of the earlier
  archives — which carry a different directory layout — is restored in place
  of the current one. The prefix has to move whenever the layout does:
  `actions/cache` refuses to overwrite an existing key, so a stale archive
  would otherwise stay frozen until `Cargo.lock` changed. Source code
  unchanged.

- **AU-53**: Every `ci.yml` job now sets `timeout-minutes`. None of them did,
  so each fell back to the documented default of 360 minutes and a job that
  hung — on a download, a lock, a test that never returns — would hold a
  runner for six hours before anyone saw a result. The caps are 30 minutes
  for `test`, 20 for `clippy` and 10 for `rustfmt`, against measured worst
  cases across the last 40 runs of 6.5, 3.3 and 0.2 minutes, leaving room for
  a cold `rust-cache` and a fresh model download. `nightly.yml` already
  bounded all three of its jobs; `release.yml` is generated by `dist` and is
  left alone. The same step also moves `ci.yml` to `actions/cache@v5`,
  finishing the Node.js 24 migration of 0.6.1 — that release bumped
  `nightly.yml` because it was the one emitting the deprecation annotation,
  and the `@v4` step here was added afterwards, so it had quietly
  reintroduced a Node.js 20 pin past the 2026-06-02 cutover. Source code
  unchanged.

## [0.13.1] - 2026-07-26

### Fixed

- **`search` accepted an unbounded `limit`, which could abort the process.**
  The value flowed through the candidate-pool calculation into
  `Vec::with_capacity`, so a single request — `kb-mcp search --limit
  4294967295`, or the equivalent MCP call — attempted a ~927 GB allocation
  and died. Allocation failure aborts rather than panics, so it could not
  be caught; over the HTTP transport the whole daemon went down with every
  open connection. `limit` is now clamped to 1000 at both the MCP and CLI
  boundaries, and the pre-allocation is derived from the already-capped
  fetch size.
- **Filtered searches with `limit >= 82` failed outright.** The filter
  over-fetch cap (10,000) exceeded sqlite-vec's fixed KNN ceiling of 4096,
  so any search that engaged a filter — including the default
  `min_quality = 0.3` — errored with "k value in knn query too large". The
  fetch size is now clamped to the sqlite-vec limit, degrading to fewer
  candidates instead of failing.
- **`get_document` rejected files with uppercase extensions.**
  `Registry::has_extension` matched case-sensitively while the indexer's
  walker did not, so `Report.PDF` was indexed and returned by search but
  could not be opened.
- **The file watcher ignored the built-in exclude list.** `.git`,
  `.svn`, and `node_modules` are skipped regardless of configuration
  during a full index, but the watcher only consulted the user's
  `exclude_dirs`; a narrowed configuration let live edits under those
  directories reach the index.
- **`kb-mcp --version` now works.** It previously failed with
  `error: unexpected argument '--version' found`, despite CONTRIBUTING
  asking bug reporters to run it first.

### Changed

- Updated `crossbeam-epoch` (0.9.18 → 0.9.20) and `quinn-proto`
  (0.11.14 → 0.11.16) to clear RUSTSEC-2026-0204 and RUSTSEC-2026-0185.
- CHANGELOG: added the compare links for every release from 0.7.5 to
  0.13.0, which had been missing since 0.7.4.

## [0.13.0] - 2026-07-26

### Added

- **`[search.fusion]` config section** — the RRF constant (`rrf_k`, default
  `60.0`) and the three FTS5 bm25 column weights (`bm25_heading_weight` /
  `bm25_context_weight` / `bm25_content_weight`, defaults `2.0 / 1.0 / 1.0`)
  are now configurable instead of compile-time constants. **Defaults are
  unchanged and the section is optional**, so existing installs behave
  bit-for-bit identically. Values are range-checked at config load
  (`rrf_k >= 1.0`, weights finite and `>= 0.0`, not all three zero); a
  non-default section is recorded in the eval `ConfigFingerprint` so tuned
  runs are never compared against untuned baselines.
- **`kb-mcp tune` subcommand** — measures how much the fusion parameters move
  retrieval quality on your own KB and prints a statistically guarded
  recommendation. It **applies nothing**: the output is either a paste-ready
  `[search.fusion]` snippet or the conclusion that the built-in defaults should
  be kept. A pre-flight pass reports the effective query count (queries with at
  least 2 FTS candidates) and exits 2 without sweeping when none is effective,
  because kb-mcp's single-phrase trigram FTS only engages for verbatim matches.
  The recommendation is gated on nested leave-one-query-out CV: held-out mean
  ΔnDCG@5 above both 0.02 and 2× the paired standard error, selection stability
  over half the folds, and no regression in recall@k or MRR. Always runs
  without a reranker; the docs describe how to confirm a candidate through the
  full pipeline with `kb-mcp eval`.

### Fixed

- **`ndcg_at_k` could exceed 1.0 when multiple expected entries matched the
  same hit** — e.g. a golden query listing the same path twice, or a
  path-only expected alongside a heading-specific expected for the same
  path. The metric now walks hits in rank order and greedily consumes
  expected entries one-to-one (preferring heading-specific entries over
  path-only ones on the same hit), which mathematically bounds DCG ≤ IDCG
  for arbitrary input. Well-formed golden sets with distinct expected paths
  are unaffected — existing eval baselines remain valid. Also fixes the
  flaky `prop_ndcg_at_k_in_unit_range` property test, which tripped over
  this exact case when its narrow path space generated duplicates.
  - `ConfigFingerprint` now carries a `metric_version` field (current: 2;
    histories recorded before this release deserialize as 1). Runs recorded
    with the old formula are automatically excluded from
    `--fail-on-regression` comparison, so this intentional metric
    correction can never be misreported as a retrieval regression. The
    first `kb-mcp eval` after upgrading starts a fresh comparison baseline.
  - Displayed comparisons (`--format text` arrows / `--format json` `diff`)
    now also require full fingerprint compatibility instead of only a
    matching golden hash, so cross-metric-version (or cross-model) deltas
    are no longer rendered; a dedicated "config or metric version changed"
    notice is shown instead.

## [0.12.0] - 2026-07-21

### Added

- **Static Contextual Retrieval (opt-in, `[contextual].enabled = true`)**:
  each chunk can be prefixed, at index time, with a deterministic context
  breadcrumb — the document title plus its heading ancestry (` > `-joined,
  200-char cap) — that gets injected into the embedding input, a new FTS5
  third column (`context`, scored via a dedicated Contextual BM25 weight),
  and the reranker input. Generated purely from document structure (two
  ancestry families: Markdown's level-keyed heading stack, and a
  single-level `[title]` for PDF/Office/`.txt` chunks) — no LLM call, no
  extra runtime dependency, no drift beyond what a normal re-index already
  handles. The returned `search` / `get_document` schema is entirely
  unchanged; context is an internal ranking signal only.
  - `index_meta.context_mode` (`ContextMode::{Off, Static}`) versions each
    DB's actually-built mode independently of the config's desired mode:
    a config/DB mismatch without `--force` prints a stderr warning and
    keeps the DB's existing mode rather than silently mixing embedding
    spaces mid-index; `kb-mcp index --force` migrates explicitly.
    `kb-mcp status` reports `Context mode: static` / `Context mode: off`.
  - **Judgment-gate result: defaults to off.** An A/B evaluation on a
    574-document dogfood KB (bge-m3) showed that with kb-mcp's actual
    default pipeline (no reranker), enabling context injection made
    retrieval measurably worse (recall@5 -0.080, MRR -0.041). With a
    reranker configured (`bge-v2-m3`), it improved every metric except a
    small recall@10 dip (recall@5 +0.047, MRR +0.102, nDCG@10 +0.044). See
    the README's "Contextual Retrieval" section for the full numbers and
    the reranker-only recommendation.

### Changed

- **FTS5 schema: `fts_chunks` gains a third column (`heading`, `context`,
  `content`)**, migrated automatically and once on first open of a
  pre-v0.12.0 database (drop + recreate the virtual table, then
  repopulate from `chunks`, inside a `BEGIN IMMEDIATE` transaction to
  serialize against concurrent openers). `chunks.context_text` is added
  the same way via an idempotent `ALTER TABLE`. No CLI action is required
  — this runs transparently the next time any `kb-mcp` command opens the
  database.
- **`busy_timeout` raised from 10s to 30s** (`Database::init`): the FTS
  migration above holds a write lock for its full repopulate, which was
  measured at 9.7–12.3s under concurrent embedding/reranker model load on
  a 10,002-chunk KB — exceeding the previous 10s budget in some trials.
  30s keeps a comfortable margin over the worst observed case.

## [0.11.0] - 2026-07-20

### Added

- **Office document indexing (opt-in `[parsers].enabled = [..., "docx",
  "xlsx", "xls", "pptx"]`)**: four new binary-format parsers, all
  implemented in-tree (no LibreOffice / MS Office dependency):
  - **`.docx`**: [zip](https://crates.io/crates/zip) +
    [quick-xml](https://crates.io/crates/quick-xml) read `word/document.xml`
    and chunk it by heading hierarchy — a `<w:pStyle w:val="HeadingN">`
    paragraph style acts as a section boundary, the same rule Markdown
    headings use, including `exclude_headings` support. Table cell text
    flows through the same paragraph handling with no special-casing
    needed (OOXML nests `w:tbl > w:tr > w:tc > w:p > w:r > w:t`).
  - **`.xlsx` / `.xls`** (legacy BIFF): [calamine](https://crates.io/crates/calamine)
    (pure Rust, auto-detects OOXML vs. BIFF) produces one chunk per
    non-empty sheet (heading `Sheet: <name>`, tab-joined cell text per
    row), truncated at 1 MiB per sheet with row-aligned truncation — the
    row that pushes the running total past the cap is kept whole, then
    extraction for that sheet stops (never cuts mid-row).
  - **`.pptx`**: zip + quick-xml collect `ppt/slides/slideN.xml` parts in
    numeric slide order (not zip iteration order), one chunk per slide
    (heading `Slide N: <title>` picked up from a `ctrTitle`/`title`
    placeholder shape, including in-slide table text in the body). Speaker
    notes are appended as a trailing `[notes]` section, resolved through
    the slide's `.rels` `notesSlide` relationship instead of a
    same-numbered-file guess — a dry-run found the same-number heuristic
    misattributes notes to the wrong slide once slide/notes numbering
    diverges after edits.
  - **Frontmatter**: `.docx` / `.xlsx` / `.pptx` all map `docProps/core.xml`
    (Dublin Core `title` / `created`-or-`modified` date / `keywords` →
    tags) to frontmatter, falling back to a filename-derived title when
    the part is missing or `title` is empty. `.xls` predates
    `docProps/core.xml` and always uses the filename-derived title.
  - Password-protected or corrupt Office files fail to open as a zip (or
    BIFF container) and are skipped with a warning instead of failing the
    whole `index` run, matching the PDF behavior. All four formats share
    the 50 MiB raw-byte size cap (`MAX_RAW_BINARY_BYTES`) with the
    indexer's size-skip guard and `get_document`. Office lock files
    (`~$*.docx`-style and `.~lock.*#`) are excluded from the directory
    walk (landed in this cycle's PR-1, alongside the byte-based read
    layer).
  - Known limitations: no legacy `.doc`/`.ppt` (pre-2007 binary Office
    formats), no OpenDocument (`.odt`/`.ods`/`.odp`), and table structure
    is flattened to plain text — no row/column grid is preserved in the
    chunk. See the README "Office document indexing" note for details.

## [0.10.0] - 2026-07-19

### Added

- **PDF indexing (opt-in `[parsers].enabled = [..., "pdf"]`)**: text is
  extracted page-by-page via [oxidize-pdf](https://crates.io/crates/oxidize-pdf)
  (pure Rust), and each non-empty page becomes one chunk with heading `p.N`.
  `Title` / `CreationDate` PDF metadata become frontmatter when present,
  falling back to a filename-derived title when the PDF has no `Title`.
  Scanned / image-only PDFs (no text layer, detected via an average
  chars-per-page heuristic **over non-empty pages only** — averaging over
  every page, including blank/separator pages, wrongly rejected real-world
  PDFs with a dense content page and many blank pages; found by codex
  review on PR #69) and encrypted PDFs are skipped with a warning
  instead of failing the whole `index` run. Like other binary formats,
  `.pdf` files share the 50 MiB raw-byte size cap (`MAX_RAW_BINARY_BYTES`)
  with the indexer's size-skip guard and `get_document`. The
  `PdfDocument::extract_text` / `metadata` call sequence is wrapped in
  `catch_unwind` so a malformed PDF that panics inside the parser's
  dependencies degrades to a per-file skip-and-warn instead of aborting
  the run. The panic-report-suppressing hook is installed once (`Once`)
  instead of being swapped per extraction, gated by a thread-local flag
  around the `catch_unwind` call, so concurrent PDF extractions (e.g.
  multiple `get_document` HTTP requests) can't race and permanently
  disable panic reporting process-wide or hide unrelated threads' panics
  (found by codex review on PR #69). Post-processing applies a
  conservative line-end hyphenation join (only when both neighbors of
  `-\n` are ASCII lowercase, to avoid corrupting hyphenated model
  numbers, dates, or CJK-adjacent hyphens) and normalizes common
  ligatures (ﬁ/ﬂ/ﬀ/ﬃ/ﬄ). Also recovers UTF-16BE PDF Info-dict `Title`
  strings (common for non-ASCII titles) that `oxidize-pdf` mis-decodes
  one byte at a time when it doesn't detect the byte-order-mark — found
  while dogfooding a real Japanese PDF; falls back to the
  filename-derived title when recovery isn't possible instead of
  surfacing mojibake. `CreationDate` parsing no longer panics on a
  multibyte-contaminated ISO date string (found by codex review on
  PR #69) — an invalid date is now silently ignored (`date: null`)
  instead of taking down the whole document's extraction. See the
  README "PDF indexing" note for remaining known limitations (no OCR,
  multi-column reading order, unfiltered garbage `Title` metadata that
  doesn't match the UTF-16BE pattern).

### Changed

- **Index read layer is now byte-based.** All file read paths (`kb-mcp index`,
  the watcher, and `get_document`) read raw bytes and hash them with SHA-256
  instead of reading to a UTF-8 string. For existing Markdown/text knowledge
  bases this is a no-op — the byte hash of a UTF-8 file equals the previous
  string hash, so no re-index is triggered. This was the groundwork that
  landed in this release for the byte-based PDF parser above.

### Fixed

- **`kb-mcp index` no longer aborts when a file cannot be read or parsed.**
  Previously a single unreadable / non-UTF-8 file in the tree failed the whole
  run. Now such files are skipped with a warning and reported in the summary
  (`... N skipped ...`), and — critically — a transiently unreadable file (AV
  scan / editor lock) is **retained** in the index rather than silently pruned.

## [0.9.2] - 2026-05-18

### Fixed

- (v0.9.2 hot-fix) **`kb-mcp service install --force` config-preservation
  regression** (carried over since v0.8.0): the install path used to
  rewrite `kb-mcp.toml` from scratch with only `kb_path` + `[transport.http]
  .bind`, obliterating every user-customized field (`model`,
  `fastembed_cache_dir`, `exclude_dirs`, `[best_practice]`, etc.). On
  a daemon whose index DB was built with `bge-m3` (1024-dim), this made
  `kb-mcp serve` crash at startup with `embedding model mismatch`
  because the regenerated toml fell back to the default `bge-small`
  (384-dim). Discovered during the feature-44 / v0.9.0 dogfood and
  documented as 罠 10 in `.dev/knowledge/feature-44-summary.md`.

  v0.9.2 switches the install path to `toml_edit` for the merge step.
  When `kb-mcp.toml` already exists, it is parsed in place and only
  `kb_path` and `[transport.http].bind` are overwritten — every other
  key, inline comment, and the original field ordering are preserved
  verbatim. If the existing toml is unparseable, the install fails with
  a descriptive error pointing at the path so the user can fix it by
  hand rather than silently lose their config.

  Behaviour delta:
  - `install` over a fresh / absent toml: unchanged (= minimal toml).
  - `install --force` over an existing toml: now merges. The user
    custom fields survive intact.
  - Invalid pre-existing toml: now errors out instead of overwriting.

  4 new unit tests under `src/service/install.rs::tests` cover the
  fresh-write, merge, comment-preservation, and invalid-TOML paths.

## [0.9.1] - 2026-05-17

### Fixed

- (v0.9.1 hot-fix) **Windows `kb-mcp service install`**: the Task Scheduler
  Action launched `kb-mcp.exe serve` directly, which surfaced a visible
  console window on every login because Windows allocates `conhost.exe`
  before a console-subsystem process starts (`-WindowStyle Hidden` /
  `FreeConsole()` only hide it *after* a ~1-second flash; tracked upstream
  as microsoft/terminal#249 and PowerShell/PowerShell#3028 since 2018).
  v0.9.1 introduces a new tiny `kb-mcp-svc.exe` helper crate
  (`crates/kb-mcp-svc/`, ~230 KB, `#![windows_subsystem = "windows"]`) that
  the install path uses as the Action when the sibling binary is present.
  The helper spawns `kb-mcp.exe serve` with `CREATE_NO_WINDOW` so the
  child inherits no console — true 0-flash hidden launch. The bare
  `kb-mcp.exe` Action remains as a fallback for `cargo install --path
  kb-mcp` users who do not have the svc helper installed.

### Migration (existing v0.9.0 users)

Existing v0.9.0 installs continue to work but still show the console
window. To pick up the hidden-launcher Action, drop in the new
`kb-mcp-svc.exe` from the v0.9.1 zip alongside your existing
`kb-mcp.exe` / `kb-mcp-tray.exe`, then either:

- Re-run `kb-mcp service install --kb-path <path> --with-tray --force`
  (= regenerates the Action via the v0.9.1 install path), **or**
- Swap the Action manually without re-creating the rest of the task:

  ```powershell
  schtasks /End /TN '\kb-mcp-<service-name>'
  $action = New-ScheduledTaskAction -Execute 'C:\Users\<you>\.cargo\bin\kb-mcp-svc.exe' -WorkingDirectory '<config_home>'
  Set-ScheduledTask -TaskName 'kb-mcp-<service-name>' -Action $action
  schtasks /Run /TN '\kb-mcp-<service-name>'
  ```

## [0.9.0] - 2026-05-17

### Added

- (feature-44 PR-1) **Workspace split**: main `kb-mcp` crate moved to `kb-mcp/`
  subdirectory, root `Cargo.toml` becomes a workspace manifest, `[profile.dist]`
  relocated to workspace root.
- (feature-44 PR-1) New `crates/kb-mcp-tray/` member crate — Windows-only
  skeleton binary (`kb-mcp-tray.exe`, GUI subsystem in release). PR-1 ships
  just a gray tray icon; polling, menu, and daemon control land in PR-2.
- (feature-44 PR-1) Panic hook + daily-rotating file logger at
  `%LOCALAPPDATA%\kb-mcp\logs\tray.YYYY-MM-DD` (override level via
  `KB_MCP_TRAY_LOG=debug`). Required because GUI-subsystem binaries discard
  stdout/stderr in release builds.
- (feature-44 PR-1) `cargo-dist` per-crate target gating: `kb-mcp-tray.exe`
  is published only for `x86_64-pc-windows-msvc`; the main `kb-mcp` binary
  inherits the workspace-wide 4-target matrix (Linux x86_64/aarch64, macOS
  aarch64, Windows x86_64).
- (feature-44 PR-2) `kb-mcp-tray.exe` polls `/api/admin/status` every 5
  seconds (3 second timeout) and renders a 4-state status dot:
  - **green** = daemon healthy (last poll succeeded, not indexing)
  - **yellow** = daemon indexing (`indexing.active == true`)
  - **red** = daemon down for >= 1 minute (= 12 consecutive failed polls)
  - **gray** = polling pending (pre-first-poll)
- (feature-44 PR-2) Tray menu with 6 actionable items + 3 separators:
  Status (read-only) / Open Web UI / Start / Stop / Restart / Quit Tray.
  Start enabled only when Red/Gray; Stop and Restart enabled only when
  Green/Yellow.
- (feature-44 PR-2) Daemon control via async PowerShell
  `Start-ScheduledTask` / `Stop-ScheduledTask` cmdlets (= reuses the
  feature-43 PowerShell path, runs on a dedicated tokio runtime so the
  main event loop never blocks).
- (feature-44 PR-2) Open Web UI menu item launches the default browser
  at `<bind>/ui`.
- (feature-44 PR-3) `kb-mcp service install --with-tray` flag
  (Windows-only) installs a shell:startup `.lnk` shortcut launching
  `kb-mcp-tray.exe --service-name <name>` at the next logon. `--force`
  doubles as the duplicate-check override (= overwrite existing
  shortcut / HKCU Run value / Task Scheduler entry).
- (feature-44 PR-3) `kb-mcp service uninstall` now performs a
  best-effort cleanup of the tray autostart shortcut. Idempotent and
  warning-only on failure so the daemon uninstall always runs.
- (feature-44 PR-3) New `kb-mcp service tray-install` /
  `kb-mcp service tray-uninstall` standalone subcommands for managing
  the tray shortcut independently of the daemon registration.
- (feature-44 PR-3) `kb-mcp-tray` library API:
  `install::install_autostart` and `install::uninstall_autostart`
  generate PowerShell scripts (`WScript.Shell` COM) to create / remove
  the `.lnk` shortcut. 4 unit tests cover script generation + apostrophe
  escaping; 2 `#[ignore]` integration tests exercise the actual
  PowerShell round-trip (run with `cargo test -- --ignored` on Windows).

### Changed

- (feature-44 PR-3) `README.md` / `README.ja.md` updated: links to
  `examples/deployments/` and `examples/hooks/` now point at the new
  `kb-mcp/examples/` location (= workspace-split fallout). New
  "Tray monitor (Windows only)" section documents `--with-tray`, the
  4-state dot, the 6-item right-click menu, log paths, and the
  loopback-bind requirement.
- (feature-44 PR-3) `docs/ARCHITECTURE.md` / `.ja.md` source layout
  table gains a `crates/kb-mcp-tray/` row plus a dep section
  enumerating the Windows-only crates (`tray-icon` 0.24 / `tao` 0.35 /
  `image` 0.25 / `tracing-appender` 0.2 / `winresource` 0.1).

## [0.8.3] - 2026-05-13

### Fixed

- **Windows `kb-mcp service install`**: third (and final) attempt at user-
  level root-path registration. v0.8.2 switched from `schtasks /Create /XML`
  to `Register-ScheduledTask -Xml`, which fixed the elevation error but
  immediately hit a new "Access is denied" (HRESULT 0x80070005) — the
  `-Xml` parameter set doesn't auto-populate `<UserId>` in the task's
  Principal, so Task Scheduler falls back to a user-ambiguous principal
  that needs admin. v0.8.3 abandons the `-Xml` parameter set entirely and
  uses `Register-ScheduledTask -Action $a -Trigger $t -Settings $s
  -RunLevel Limited`, the parameter set that auto-builds the Principal
  from the current logon identity (= the exact pattern users had been
  using as a manual fallback). XML rendering (`render_task_xml`) and
  UTF-16 LE BOM encoding (`encode_utf16_le_bom`) helpers — historical
  workarounds from v0.8.0 → v0.8.2 — were removed along with their
  regression tests; the production install path no longer touches XML.

## [0.8.2] - 2026-05-13

### Fixed

- **Windows `kb-mcp service install`**: even after the v0.8.1 UTF-16 LE BOM
  fix, `schtasks /Create /XML` returned "Access is denied" when registering
  a task at the root path (`\<name>`) from a non-elevated shell — violating
  the spec § Q4 promise of "Phase 1 = no admin required". Switched the
  install path from `schtasks /Create /XML` to PowerShell's
  `Register-ScheduledTask -Xml` cmdlet (= scheduledtasks PowerShell module,
  COM-backed) which accepts user-level root-path registration. XML rendering
  + UTF-16 LE BOM encoding from v0.8.1 are preserved; PowerShell reads the
  file via `[System.IO.File]::ReadAllText` (= auto-detects the BOM). New
  `#[ignore]` smoke test `windows_register_scheduledtask_smoke_test` mirrors
  the production path and is opt-in for manual verification from an
  interactive logon session (= network / service logon sessions hit Access
  Denied at the Task Scheduler boundary even without elevation).

## [0.8.1] - 2026-05-13

### Fixed

- **Windows `kb-mcp service install`**: schtasks XML rejected on
  Japanese-locale Windows with "エンコードを切り替えることができません".
  v0.8.0 wrote `<?xml encoding="UTF-8"?>` + UTF-8 bytes (= valid XML
  but empirically broken on Japanese-locale schtasks). v0.8.1 emits
  `<?xml encoding="UTF-16"?>` declaration + UTF-16 LE bytes prefixed by
  a `0xFF 0xFE` BOM, which is the broadest-compatible form across
  Windows locales. New regression test `windows_task_xml_is_utf16_le_with_bom`
  pins the exact byte sequence so a future "encoding cleanup" can't
  silently revert. (= dogfood discovery during local v0.8.0 install on
  日本語 Windows)

## [0.8.0] - 2026-05-13

### Added

- **F-6 + H-9 Phase 1 (PR-1)**: `kb-mcp service install/uninstall/status/list`
  subcommand for cross-platform user-level service registration. Linux =
  systemd-user (`~/.config/systemd/user/kb-mcp-<name>.service`), macOS =
  LaunchAgent (`~/Library/LaunchAgents/com.kb-mcp.<name>.plist`), Windows =
  Task Scheduler AT_LOGON (`\kb-mcp-<name>`). No admin/sudo required, no
  NSSM / WiX / 3rd-party tooling — only Rust crates. Multi-instance via
  `--service-name` (default `"kb-mcp"`). Config home at
  `<dirs::config_dir()>/kb-mcp/<service-name>/` with `kb-mcp.toml` written
  at install time; `KB_MCP_CONFIG_HOME` env var overrides the base. Defaults:
  `--bind 127.0.0.1:3100`, auto-start ON (`--no-auto-start` to opt out);
  `--bind 0.0.0.0` and other non-loopback addresses require `--i-know` since
  kb-mcp has no authentication. `--purge --yes` deletes both config and
  index DB. `--no-auto-start` is honored at the OS layer (Linux: skip
  `systemctl enable`; macOS: `RunAtLoad=false` + `KeepAlive=false`; Windows:
  `<LogonTrigger><Enabled>false</Enabled></LogonTrigger>`).
- **F-6 + H-9 Phase 1 (PR-2)**: WebUI MVP + admin API on the HTTP transport.
  New admin sub-router with `/ui` (XSS-safe placeholder HTML — `textContent`
  + `createElement` only, no `innerHTML`), `/api/admin/status` (daemon /
  indexing / watcher / kb info JSON), and `/api/search` (POST JSON-in /
  JSON-out wrapper around the existing MCP `search` tool). All three routes
  are gated by `admin_host_check` middleware (exact-match Host header
  against loopback aliases + bind addr; substring match rejected to block
  bypass via `10.0.127.0.1.evil.com`). `/mcp` + `/healthz` remain on the
  public path with no behavior change. `KbServerShared` gained
  `started_at` / `started_instant` / `indexing_state` / `watcher_active` /
  `watcher_debounce_ms` / `config_source_label` / `allowed_admin_hosts`
  fields to drive the admin status response; watcher start/stop flips
  `watcher_active` via a Drop guard.

### Changed

- **F-6 + H-9 Phase 1 (PR-1)**: Removed `examples/deployments/personal-http/`
  recipe — superseded by `kb-mcp service install`. README migration note
  guides users on disabling any pre-existing manually installed units before
  re-installing via the new subcommand.

## [0.7.8] - 2026-05-06

### Added

- **D-10**: `kb-mcp index --quiet` flag to suppress per-file progress output
  (only `Indexing` / `Found N source files` / `Done in ...` summary lines remain).
  Useful when running from harnesses (e.g. Claude Code Bash tool) where streaming
  output is buffered until exit. Mutually exclusive with `--progress`.
- **D-10**: `kb-mcp index --progress` flag to show progress UI. On TTY: an
  `indicatif` progress bar with elapsed / position / percent / ETA. On non-TTY
  (pipe / redirect): periodic `Progress: N/M (P%)` lines (~20 emits per run +
  100% anchor). Auto-detected via `std::io::IsTerminal` on stderr.
  Incremental runs (`force=false`) tick the bar on unchanged/skipped files too,
  so the bar always reaches 100%.

### Changed

- **D-10**: MCP server `rebuild_index` tool now suppresses per-file progress
  output (= `ProgressMode::Quiet` fixed). The `IndexStats` JSON response
  returned to the client is unchanged; this only affects what the server
  process prints to its own stderr.

## [0.7.7] - 2026-05-05

### Added

- **F-63**: `parse_tags_json` の silent fail-open を可視化する `tags_parse_failures`
  counter を `Database` に追加。`index_meta` table に永続化 (= session shutdown
  時の best-effort flush + 起動時 read で前 session の値を復元)。`kb-mcp status`
  出力に新規 `Tags parse failures: N` 行を追加 (= 既存 `Documents:` / `Chunks:`
  の直後)。malformed `documents.tags` JSON の発火を operator が確認できる。

## [0.7.6] - 2026-05-05

### Changed

- **D-11 (= F-64 follow-up)**: `[transport.http].healthz_public = false`
  設定時の `/healthz` Host header validation を `http::uri::Authority::try_from`
  委譲に refactor し、rmcp 1.4 と semantic parity を達成 (詳細は
  `.dev/feature-ideas.md` D-11)。挙動変更:
  - malformed Host header → status code が **403 → 400** Bad Request
    (response body は `Bad Request: Invalid Host header` /
    `Bad Request: Invalid Host header encoding` /
    `Bad Request: missing Host header` のいずれか、Content-Type は
    `text/plain; charset=utf-8`)
  - DNS rebinding (= parse OK + allow-list 不一致) は **403 のまま**、
    response body 文言を `Forbidden: Host header is not allowed` に変更
    (= rmcp と byte-identical)
  - 既存 v0.7.5 で `healthz_public = false` を opt-in 設定した user のみ影響、
    default `true` の user は完全に無影響
- kb-mcp 拡張として **`:authority` URI fallback は維持** (= HTTP/2 /
  proxy-forwarded health check 互換性)。これは rmcp と意図的に外す superset

### Internal

- 自前 `split_host_port` / `extract_host_part` / 旧 4-way matching を全削除し、
  `http::uri::Authority::try_from` 委譲 + `NormalizedAuthority` struct
  (= rmcp `parse_allowed_authority` mirror) に置換。
- 新規 helper / struct: `validate_host_header` pure helper / `HostRejection` enum
  (3 variant) / `NormalizedAuthority` / `has_explicit_port_suffix` /
  `bad_request_typed` / `forbidden_plain`。
- test: 新規 36 件 (= 5 NormalizedAuthority + 8 has_explicit_port_suffix
  + 28 validate_host_header helper + middleware integration #29) 追加、
  既存 6 件 modify (= status/body assertion を rmcp parity 化)、
  旧 6 件 delete (= 旧 `extract_host_part_*`、新 helper test に 1-1 mapping
  で意味的統合)。最終 transport::http::tests 計 62 件。
- `http` crate を Cargo.toml に direct dependency として追加
  (= axum 0.8 transitive と同 v1.4.0、resolution 操作のみ、新規 download なし)。

## [0.7.5] - 2026-05-05

### Added

- **F-64**: `[transport.http].healthz_public` opt-in flag (default `true`,
  current behavior). Setting it to `false` places `/healthz` under the same
  `allowed_hosts` Host-header validation as `/mcp`, preventing kb-mcp
  fingerprinting from non-allowlisted hosts. `None` falls back to the rmcp
  default loopback list (`localhost` / `127.0.0.1` / `::1`); `Some([])`
  matches rmcp's `disable_allowed_hosts` (= allow any host, opt-out).

### Security

- **F-62**: `collect_source_files` (`kb-mcp index`) and `validate_collect_md_files`
  (`kb-mcp validate`) now always skip `.git`, `.svn`, and `node_modules`
  directories regardless of the user's `[indexer].exclude_dirs` config
  (union semantics). `DEFAULT_EXCLUDE_DIRS` already contains these entries
  for the section-absent case, but a user who overrides `exclude_dirs =
  ["custom"]` without re-listing VCS metadata would previously have
  `.git/HEAD` / `.git/config` indexed — leading to `.kb-mcp.db` bloat and
  retrieval noise. Watcher path (`is_under_excluded_dir`) is unaffected by
  design (extension filter rejects non-`.md` files).

### Documentation

- Document the implicit "stdout = data output, stderr = progress / status /
  diagnostics" CLI convention in `CLAUDE.md` and `docs/ARCHITECTURE.{md,ja.md}`.
  Surfaced by feature-36 / F-67 where a subprocess test failed because it
  grepped `Documents: 6` from stdout while `Commands::Status` emits to stderr.

### Internal

- **F-55**: Extracted 9 MCP / kb-mcp binary helpers (kb_mcp_bin /
  pick_free_port / wait_http_200 / spawn_mcp_server / ServerGuard /
  mcp_initialize / mcp_search_call / build_index /
  extract_path_heading_order) from `tests/search_mmr_integration.rs` and
  `tests/search_parent_integration.rs` into a shared
  `tests/common/mcp.rs` module. Each test file now imports them via
  `use common::mcp::...;`. Existing test bodies and `#[ignore]` attributes
  are byte-identical.
- **F-56**: Added `tests/fixtures/kb-small/` shared KB fixture (6 docs:
  ASCII + CJK + frontmatter rich / empty / none variants). New
  `tests/kb_small_smoke.rs` exercises the fixture end-to-end via
  `kb-mcp index` + `kb-mcp serve` (MCP HTTP transport), including a
  Japanese-CJK query smoke test.
- **F-58 / F-59**: CI infra — clippy 3-OS matrix in
  `.github/workflows/ci.yml` (replaces the single ubuntu-latest job
  with a `[ubuntu-latest, macos-latest, windows-latest]` matrix,
  `fail-fast: false`) and a nightly `cargo-llvm-cov` line-coverage
  job in `.github/workflows/nightly.yml` (uses
  `taiki-e/install-action@v2` for pre-built install,
  `--summary-only` output redirected to `$GITHUB_STEP_SUMMARY`).
  Source code unchanged.
- **F-67**: Fix `tests/kb_small_smoke.rs::test_kb_small_indexes_six_documents`
  to read from stderr instead of stdout when grepping `Documents: 6`
  in `kb-mcp status` output. The CLI uses `eprintln!` for all
  status/progress reporting (= consistent with `Commands::Index` and the
  rest of `Commands::Status`), reserving stdout for data output such
  as `kb-mcp search` JSON results. Surfaced by feature-35's first live
  nightly run; production behavior is unchanged.
- **F-57 / F-60残**: Watcher real-disk e2e test (`tests/watcher_e2e.rs`,
  `#[ignore]`-gated, Linux primary) and an index_throughput criterion
  bench (`benches/index_throughput.rs`). The test exercises
  notify-debouncer-full -> run_watch_loop -> indexer end-to-end via a
  new `spawn_mcp_server_with_watch` helper appended to
  `tests/common/mcp.rs`. The bench measures chunker throughput by
  default and chunker+embedder throughput under the `heavy-bench`
  feature gate (mirrors the existing `search_latency` reranker
  pattern). Source code unchanged.
- Add `tower 0.5` to `[dev-dependencies]` (with `util` feature) for the
  F-64 `/healthz` middleware unit tests (`ServiceExt::oneshot`). Release
  binary unaffected.

## [0.7.4] - 2026-05-04

### Fixed

- **`expand_adjacent` cap-exceeded invariant breach (F-51, #45)**:
  the cap-exceeded branch in `parent.rs::expand_adjacent` previously
  guarded `match_spans = None` clear and `expanded_from = Some(Adjacent
  {chunk_idx, chunk_idx})` set inside an `if let Some(c) = ...find(...)`
  block, so when the lookup failed (= rare DB inconsistency where the
  hit chunk's `chunk_index` is excluded from the fetched range) the
  hit was returned unchanged. Callers (`run_search_pipeline`) inspect
  `expanded_from` to decide whether to recompute `match_spans`, so the
  miss could leak stale offsets. Fix: keep `hit.content` overwrite
  inside the `if let Some` guard (defensive against undefined content),
  but apply `match_spans` clear and `expanded_from` set unconditionally
  to always notify callers of the cap-degrade event.

### Tests / Internal

- F-52: extracted `is_small_chunk(Option<i64>, u32) -> bool` helper from
  `expand_parent` and added proptest coverage for the strict-less-than
  boundary (`token == threshold` yields `is_small = false`) and the
  `None` arm.
- F-53: added `test_apply_parent_retriever_disabled_pass_through` to
  guard the `enabled=false` path's invariant that `content` /
  `expanded_from` / `match_spans` are unchanged.
- F-54: added `#[cfg(not(debug_assertions))]`-gated test
  `test_cosine_similarity_dim_mismatch_returns_zero_release_only` to
  document the release-build fail-safe (`debug_assert_eq!` is no-op,
  followed by an explicit length-mismatch / empty-input early-return to
  `0.0`). Exercised via `cargo test --release` (CI integration deferred
  to F-58 / F-59 CI infra bundle).

## [0.7.3] - 2026-05-03

### Security

- **`get_best_practice` hardening to `validate_get_document_path` parity (F-45, #44)**:
  the path resolver `resolve_best_practice_path` now applies the full
  4-stage defence (symlink reject / canonicalize+starts_with / extension
  membership / size cap) for each candidate template. Symlink hits
  return `Access denied: symlinks are not allowed.` immediately
  (security event, no template fallback); other rejections (file not
  found / outside-kb / extension denied / size exceeded) try the next
  template. `validate_get_document_path`'s return type is lifted to
  `ValidatePathOutcome { Found / NotFound(ErrorResponse) / Denied(ErrorResponse) }`
  with each fail variant carrying the original error wording verbatim,
  so existing `get_document` callers and 5 unit tests are
  byte-identical in behaviour. closes the audit-todos mid-term section.

## [0.7.2] - 2026-05-03

### Performance
- **MMR `cosine_similarity` SIMD kernel (F-42 reattempt, #43)**: replaced
  the scalar dot/norm with `wide::f32x8` (8-lane SIMD, pure-rust
  ~50 KB). On Coffee Lake (AVX2 + FMA) the criterion microbench
  shows **-53% on `pool=500/limit=50` (penalty=0.0/0.5)**, **-55%
  on `pool=100`**, **-76% on `pool=50`** vs the `pre-f42-reattempt`
  baseline. profile-first methodology revisited: partial profile
  (function symbols unresolvable in MSVC PDB) + structure analysis
  (cosine inner loop ops dominate HashMap by 50x) + bench AC gate.
  See `.dev/knowledge/bench-and-perf-investigation-pitfalls.md`
  trap 6 for the PDB-resolution fallback recipe. proptest 3 (incl.
  `prop_mmr_tie_break_stable` regression catcher) green; new unit
  tests guard NaN/Inf panic-only invariant and SIMD scalar-tail
  fallback for non-8-aligned dims.

## [0.7.1] - 2026-05-03

### Performance
- **Eliminate N+1 lookup in MMR pool builder (F-41)**: `SearchResult`
  now carries `document_id: i64` from the candidate SQLs
  (`search_vec_candidates` / `search_fts_candidates` /
  `chunks_for_path`), so the MMR pool builder no longer calls
  `lookup_document_id_by_path` per candidate. Side effect: the
  `unwrap_or(0)` rename-race collision (F-44) disappears with the
  helper. Internal API change only (`SearchResult` is not exposed
  by the MCP tool).
- **`mmr_select` API simplified (F-43)**: dropped the unused
  `_query_emb: &[f32]` argument carried for historical symmetry.
  Internal API change only; relevance source has been the hybrid
  RRF + reranker score since feature-28.
- **`token_count` saturate (F-46)**: replaced
  `(content.len() / 4) as i32` with
  `i32::try_from(...).unwrap_or(i32::MAX)`. Defense-in-depth for
  the hypothetical 8 GiB+ chunk path; behaviour unchanged in
  practice.

### Changed
- `kb-mcp search` / `kb-mcp eval`: `--mmr-lambda` and
  `--mmr-same-doc-penalty` values outside `[0.0, 1.0]` (and
  NaN / ±Inf) are now rejected at parse time (clap layer)
  instead of after embedding model load. This avoids a
  ~130MB / ~2.3GB model DL just to get an "out of range"
  error. Exit code becomes 2 (clap convention) instead of 1
  (anyhow). No effect on valid inputs. The existing
  helper-level guards (`run_search_pipeline` and the MCP
  tool boundary) continue to enforce the same range for
  non-CLI callers, so the runtime contract is unchanged.

### Internal
- **criterion bench infrastructure (F-60 partial)**: introduced
  `src/lib.rs` to expose internal modules (`kb_mcp::*`) to
  benches and integration tests. Added `benches/mmr_perf.rs`
  (MMR microbench, drives `kb_mcp::mmr::mmr_select` directly)
  and `benches/search_latency.rs` (subprocess wall-clock bench).
  Reranker-on bench is gated behind a `heavy-bench` Cargo
  feature to avoid a ~2.3 GB download on default
  `cargo bench` runs. Side effect: 4 functions in `src/server.rs`
  promoted from `pub(crate)` to `pub`
  (`compile_path_globs` / `run_search_pipeline` /
  `compute_match_spans` / `compute_low_confidence`), and
  `resolve_db_path` moved from `src/main.rs` to `src/lib.rs`
  (lib API is intentionally unstable).
- **MMR tie-break stability proptest** (`prop_mmr_tie_break_stable`):
  regression catcher for any future refactor to the greedy loop
  data structure. The Vec-bool variant of F-42 was investigated
  in this cycle but reverted (bench showed +5-8% regression on
  pool=500; cosine-similarity inner loop dominates). F-42 is
  deferred to a future cycle.
- Test coverage for the codex-review trap cluster surfaced
  during feature-28: added a proptest for
  `compute_low_confidence` order invariance (F-47), a
  boundary table + proptest for
  `Database::fetch_embeddings_by_chunk_ids` covering
  `EMBEDDING_FETCH_BATCH = 500` cycles (F-48), 4 unit tests
  for the new pure helper `compute_reranker_input_limit`
  including `usize::MAX → u32::MAX` saturate (F-49), and 3
  subprocess wire tests proving the new clap-level reject
  path (F-50). Test count: 393 → 400 unit + 3 new
  integration. No behavior change beyond the CLI early
  reject above. (Originally landed in PR #40 without a tag;
  this release ships it.)

## [0.7.0] - 2026-05-03

### Added
- MMR (Maximal Marginal Relevance) diversity re-rank stage
  (feature-28 PR-2). Greedy post-rerank picker that balances
  relevance against novelty:
  ```
  score = λ · rel(c) − (1 − λ) · max_sim(c, picked)
                     − same_doc_penalty · 1[doc(c) ∈ picked_docs]
  ```
  Configured via `[search.mmr]` in `kb-mcp.toml`
  (`enabled = false` default, `lambda = 0.7`,
  `same_doc_penalty = 0.0`) and per-call `mmr` /
  `mmr_lambda` / `mmr_same_doc_penalty` params on the `search`
  MCP tool. CLI: `kb-mcp search --mmr` /
  `--mmr-lambda` / `--mmr-same-doc-penalty`. Relevance scores
  (RRF or reranker) are min-max normalized to `[0, 1]` before
  combining with the cosine-similarity diversity term, so
  `lambda` is invariant to which prior stage produced the
  score. Kicks in only when the candidate pool is larger than
  `limit`; pulls extra candidates through stages 1–2 when
  enabled. Off by default: pre-v0.7.0 pipelines behave
  identically.
- Parent retriever display-time content expansion
  (feature-28 PR-3). For each hit chunk, optionally rewrites
  the returned `content` so the LLM gets enough surrounding
  context:
  - **Whole-document fallback** when
    `token_count < whole_doc_threshold_tokens` (default 100):
    return the entire document, capped at
    `max_expanded_tokens`.
  - **Adjacent-sibling merge** otherwise: merge the chunk
    immediately before / after the hit at the same heading
    level, until the merged block hits `max_expanded_tokens`
    (default 2000; BGE-M3 max is 8192).
  Score, rank, path, and `match_spans` of the original hit
  are preserved — only `content` and the new `expanded_from:
  Option<ExpandedRange>` field change. Configured via
  `[search.parent_retriever]` (`enabled = false` default) and
  per-call `parent_retriever` MCP param. CLI:
  `kb-mcp search --parent-retriever`. Legacy rows where
  `chunks.token_count IS NULL` use a `len(content) / 4` token
  estimate (matches the indexer's own estimator) so the cap
  is enforced even on databases predating `token_count`.
- `chunks.level` schema column (feature-28 PR-1) distinguishing
  h2 / h3 headings, with idempotent migration. Used by parent
  retriever's adjacent-sibling merge to avoid jumping across
  heading levels. Old rows have `level = NULL` (no upgrade
  required); the chunker populates the column for newly
  indexed content.
- `kb-mcp eval` accepts the same `--mmr` / `--mmr-lambda` /
  `--mmr-same-doc-penalty` / `--parent-retriever` flags as
  `kb-mcp search`, so retrieval-quality experiments can pin
  the full pipeline. `ConfigFingerprint` gains optional
  `mmr` / `parent_retriever` sub-fingerprints (additive —
  the JSON layout is forward-compatible with pre-v0.7.0
  history files; old runs deserialize without these
  fields).
- New narrative doc `docs/retrieval-pipeline.{md,ja.md}`
  describing the full
  `RRF → reranker → MMR → parent retriever → match_spans`
  pipeline with tuning advice for each stage.

### Changed (additive, MCP minor-compatible)
- `SearchHit` JSON schema gains an optional `expanded_from`
  field (`null` when parent retriever did not fire). Strict
  clients that use `deny_unknown_fields` need to know this
  field exists; default-tolerant clients are unaffected.
- `Reranker::rerank_candidates` is now a thin wrapper over
  the new chunk_id-preserving `rerank_candidates_with_ids`.
  Behavior of the public `rerank_candidates` entry-point is
  unchanged. `search_hybrid_candidates` body is refactored
  to share an `rrf_topk` helper with the unbounded variant
  used by the MMR pipeline; return shape is preserved and
  every existing caller keeps compiling without changes.

### Security
- Bounded the row count for parent retriever's whole-document
  fallback (`expand_whole_document` in `src/parent.rs`). Pre-fix,
  `Database::fetch_chunks_by_index_range` had no `LIMIT` and
  loaded every chunk of the target document into a `Vec<ChunkRow>`
  before the `max_expanded_tokens` cap was checked. A pathological
  document (e.g. a single very large `.md` file) could therefore
  spike memory before the cap engaged. Fix: `fetch_chunks_by_index_range`
  now requires a `max_rows` parameter (`LIMIT` clause), and the
  whole-doc path derives `row_cap = max_expanded_tokens × 2 + 64`
  before fetching; if the cap is reached, the call falls back to
  adjacent merge. Closes the 2026-05-03 audit Sec H-1+H-3 finding.

### Fixed
- `parent.rs::expand_adjacent` / `expand_whole_document`: the
  `max_expanded_tokens` cap accumulator is now `u64` instead of
  `u32`, eliminating a theoretical wrap-around path where
  successive very large chunks could sum past `u32::MAX` and
  silently bypass the cap. Realistic KBs do not hit this; this is
  defense-in-depth so the cap remains correct under adversarial
  content sizes. Closes the 2026-05-03 audit Code C2 finding.
- `docs/retrieval-pipeline.{md,ja.md}`: corrected Stage 2 (reranker)
  candidate-pool description. Pre-fix said the pool grows when
  "MMR or parent retriever" is enabled; in fact only MMR enlarges
  the pool. Parent retriever is a content-only stage that runs on
  already-selected hits and never changes reranker workload.
  Caught by codex review on PR #38.
- `docs/eval.{md,ja.md}`: CLI flag list now includes the v0.7.0
  pipeline flags (`--mmr` / `--mmr-lambda` /
  `--mmr-same-doc-penalty` / `--parent-retriever`) and `--limit`
  (which was always supported but undocumented). The
  `--fail-on-regression` fingerprint description now lists the
  v0.7.0 additions (`mmr` / `parent_retriever`); toggling either
  intentionally breaks fingerprint compatibility.
- `docs/citations.{md,ja.md}`: added a v0.7.0+ note that when
  parent retriever fires, `match_spans` are byte offsets into the
  expanded `content`, not the original chunk. The `expanded_from`
  field on the same hit indicates the merged range.
- `CONTRIBUTING.{md,ja.md}`: repository layout list now includes
  `src/mmr.rs`, `src/parent.rs`, `src/eval.rs`, and `src/config.rs`.
- `kb-mcp.toml.example`: `[search.mmr]` / `[search.parent_retriever]`
  section comments rewritten to make the "header present, all keys
  commented = built-in defaults" semantics explicit. The behavior
  is unchanged from the v0.6.x layout; this is a clarification only.
- `src/server.rs` MCP `search` tool docstrings for the new MMR /
  parent retriever per-call params (`mmr` / `mmr_lambda` /
  `mmr_same_doc_penalty` / `parent_retriever`) are now in English,
  matching the rest of the schema. The Japanese-only docstrings
  were leaking into MCP client schema output for non-Japanese
  consumers.
- `examples/deployments/personal-http/kb-mcp-task.xml`:
  `RestartOnFailure.Interval` was set to `PT5S` (5 seconds), but
  Windows Task Scheduler rejects anything below `PT1M` at registration
  time with "value not allowed or out of range". Bumped to `PT1M`
  with an inline comment explaining the constraint. Found while
  walking through the recipe on a real Windows install.
- `examples/deployments/personal-http/README.{md,ja.md}`:
  added a `Register-ScheduledTask` (PowerShell) flow as the
  **recommended** Windows install path. The legacy
  `schtasks /Create /XML` flow is kept as the alternative because
  it can fail with a misleading "Access denied" even on AT_LOGON
  tasks in the user's own namespace (Principal-resolution quirk
  in the legacy implementation). Same end result, no admin needed
  in either path.

### Documentation
- Doc-sync sweep (post-v0.6.1, found while auditing the doc tree
  against recent feature merges):
  - `CLAUDE.md`: the subcommand listing was missing `eval`
    (added in v0.2.0). Restored to `index / status / serve /
    search / graph / validate / eval`. ARCHITECTURE.md and
    README already had it.
  - `README.md`: input-bounds note in the search section had
    `(defensive, v0.5.1+)` (a forward-looking marker that
    pre-dated the actual landing in v0.6.0). Pinned to
    `(defensive, v0.6.0+)` to match what shipped. The Japanese
    side was correct already.
  - `README.{md,ja.md}`: the eval section now mentions
    `--fail-on-regression` (v0.6.0+) with the
    fingerprint-compatibility one-liner. Detail still lives in
    `docs/eval.{md,ja.md}` — just one extra line each in the
    README so users grepping for "fail-on-regression" land
    somewhere informative.
- New `examples/deployments/personal-http/` recipe (closes
  feature-ideas.md H-8). Targets the case where a single user
  opens multiple Claude Code / Cursor sessions in parallel on
  one machine — the stdio recipe spawns one kb-mcp child per
  session (peak RAM = N × ~2.3 GB on BGE-M3, plus N file
  watchers on the same dir, plus DB writer contention if one
  session does `index --force`). The new recipe runs **one**
  daemon as a loopback HTTP service on `127.0.0.1:3100`; every
  session connects via Streamable HTTP, so one embedder + one
  DB + one watcher regardless of session count. Ships with a
  loopback-only `kb-mcp.toml`, a client-side `.mcp.json`
  template, and OS launcher units for all three platforms
  (Linux systemd **user** unit, macOS launchd LaunchAgent,
  Windows Task Scheduler XML). Selection guide at
  `examples/deployments/README{,.ja}.md` updated 3 patterns →
  4 patterns; main README en+ja updated to match.

## [0.6.1] - 2026-05-02

### Internal
- Bumped GitHub Actions to Node.js 24-runtime versions ahead
  of the 2026-06-02 default cutover (where the runner forces
  Node.js 24 on actions still pinned to Node.js 20):
  - `actions/checkout@v5` → `@v6` in `ci.yml` and
    `nightly.yml` (`release.yml` was already on `@v6`).
  - `actions/cache@v4` → `@v5` in `nightly.yml` — this is
    the action that was actively emitting the deprecation
    annotation on every nightly run.
  - `Swatinem/rust-cache@v2` (floating) needs no change —
    upstream landed `node24` in v2.9.0 and the major-tag
    pin auto-tracks it.
  - `dtolnay/rust-toolchain@stable` is a composite action
    (no JS runtime), so the Node.js deprecation does not
    apply.
  Cuts the deprecation warn surface to zero while staying
  on standard major-tag pins for everything that still
  supports the convention.
- Added criterion benchmark infrastructure under `benches/`
  (F-39 part 2). `criterion = "0.5"` with `default-features =
  false` (skips the rayon-driven HTML report machinery to
  shave first-build compile time). The first bench file,
  `benches/string_ops.rs`, measures `to_ascii_lowercase` on
  a 4 KiB ASCII chunk and on an empty string — representative
  of `compute_match_spans`'s inner loop and a stable baseline
  for spotting hot-path regressions in the stdlib / compiler.
  Real index-throughput and search-latency benches are
  deferred to a follow-up because kb-mcp is a binary crate
  with no `[lib]` target; bridging that requires either
  promoting a sliver of the crate to `[lib]` or driving the
  released binary as a subprocess. Both are out of scope for
  this PR — the goal here is to prove the harness wires up and
  give future benches a copy-paste pattern.
- Added `tests/common/` shared module (F-39 part 1). New
  integration tests can `mod common;` and reuse
  `common::temp::TempRoot` (flat scratch dir) and
  `common::temp::TempKbLayout` (`root/kb/` two-level layout
  for tests where the kb-mcp DB sibling needs to be reaped on
  Drop). Replaces seven hand-rolled `TempKb` / `TempDir`
  structs scattered across the existing integration tests —
  per the audit note, those existing tests are intentionally
  *not* rewritten in this PR (additive only). `tests/common_helpers.rs`
  is the entry-point test crate that fires the 5 inline unit
  tests of the helpers themselves.

## [0.6.0] - 2026-04-30

### Security
- Hardened MCP `search` tool input boundaries (F-35):
  - `query` is now capped at 1 KiB. Larger queries are rejected with
    a clear `ErrorResponse` instead of being silently truncated by
    the embedder / FTS5 layer downstream. This makes response shape
    predictable and removes a `query × content` O(N×M) cost vector
    from `compute_match_spans`.
  - `compute_match_spans` skips content larger than 256 KiB
    (`None` return) — typical chunks are heading-sized (a few KiB),
    but a malformed indexer state could expose pathological chunks.
  - `compute_match_spans` caps the returned span count at 100 per
    chunk. A query like `"a"` against a long string used to return
    one span per occurrence; now the count saturates so the JSON
    response stays bounded.

  These limits are constants (`SEARCH_QUERY_MAX_BYTES`,
  `MATCH_SPAN_CONTENT_MAX_BYTES`, `MATCH_SPAN_MAX_COUNT` in
  `src/server.rs`) and are not configurable today — they exist to
  bound *abuse*, not legitimate use. The 1 KiB query cap matches
  the typical MCP client embedding budget; chunks that legitimately
  hit the 256 KiB ceiling are already over the FTS / embedding
  practical horizon.

### Added
- `kb-mcp eval --fail-on-regression` (F-40). Exit with code 1 if
  any aggregate metric (`recall@k` for any k, `MRR`, or `ndcg@k`
  for any k) regressed from the previous **compatible** run by
  more than `regression_threshold` (default 0.05, set via
  `[eval].regression_threshold` in `kb-mcp.toml`). "Compatible"
  means the previous run shares the same fingerprint (model /
  reranker / limit / k_values / golden_hash), so updating the
  golden YAML does *not* spuriously trigger a regression — the
  comparison is just skipped on the next run. History is still
  written before the process exits, so the new run is recorded
  for the *next* comparison. The flag is a no-op when there is
  no previous run, when `--no-history` / `--no-diff` is set, or
  when fingerprints differ. Closes the F-38 follow-up scope split
  out for "eval regression detection in CI".

### Internal
- Watcher backpressure (F-36): replaced
  `tokio::sync::mpsc::unbounded_channel` with
  `mpsc::channel(64)` for the bridge between
  `notify-debouncer-full` (std thread) and the tokio
  consumer task. The debouncer callback now uses
  `try_send`; on `Full` it logs a warn and drops the
  batch instead of growing the queue without bound. This
  caps watcher RAM usage at "64 batches" regardless of
  how fast the filesystem fires events, and turns "watcher
  is silently lagging" into a visible log line. Closes the
  audit-flagged "unbounded watcher channel" cross-cutting
  issue. Adaptive debounce / path-level coalescing remain
  out of scope for this PR (notify-debouncer-full does not
  expose a runtime debounce-window setter, and per-path
  coalescing is already done by the debouncer itself).
- Added `.github/workflows/nightly.yml` (F-38). Runs daily at UTC
  04:00 (and on `workflow_dispatch`) with two jobs:
  - `ignored-tests`: `cargo test -- --include-ignored` on
    `ubuntu-latest` with `~/.cache/fastembed` cached via
    `actions/cache@v4` so the BGE-small / BGE-M3 / BGE-reranker-v2-m3
    downloads are paid once. Catches regressions in the model-DL
    test path (`embedder` / `reranker` / `tests/eval_cli.rs` /
    `tests/http_transport.rs` / `tests/search_cli.rs`) that the
    fast `cargo test` lane on PRs cannot exercise.
  - `cargo-audit`: installs `cargo-audit` and runs it against the
    dep tree, so a fresh RustSec advisory becomes a job failure
    (notification surface). Distinct lane so a temporarily-flaky
    advisory does not block the ignored-tests run.
  - `eval` regression detection (`kb-mcp eval --fail-on-regression`)
    is split out — that flag does not exist yet and is tracked
    separately from F-38's CI scope.

## [0.5.0] - 2026-04-29

### Security
- HTTP transport: surfaced `[transport.http].allowed_hosts` in
  `kb-mcp.toml` so operators can extend the inbound `Host` header
  allow-list past rmcp's default loopback-only set
  (`["localhost", "127.0.0.1", "::1"]`) without dropping to
  `disable_allowed_hosts`. Use this for LAN / intranet exposure
  (`allowed_hosts = ["kb.example.lan", "192.168.1.10"]`); a `[]`
  empty array still disables the check entirely (operator-acknowledged
  opt-out). Additionally, kb-mcp now emits a `tracing::warn` at
  startup when the bind address is non-loopback **and**
  `allowed_hosts` is unset — a near-certain misconfiguration where
  external requests would otherwise be silently 403'd by Host
  validation. Closes F-33 from the 2026-04-29 audit.

### Internal
- Hardened DB transaction protection across the three write paths flagged
  by the 2026-04-29 audit (F-32):
  - `Database::upsert_document` now wraps the UPDATE branch's four
    statements (DELETE vec_chunks / DELETE fts_chunks / DELETE chunks /
    UPDATE documents) in an autocommit-aware tx via
    `Connection::unchecked_transaction()`. A failure on any of the four
    statements no longer leaves dangling vec / FTS rows whose `chunks`
    parent has already been removed.
  - `Database::insert_chunk` likewise wraps its three INSERTs (chunks +
    vec_chunks + fts_chunks) so a partial failure (e.g. embedding-dim
    mismatch on the `vec_chunks` insert) cannot leave a chunk visible to
    one search backend but invisible to the other.
  - `Database::rename_documents_atomic` replaces the manual
    `BEGIN`/`COMMIT`/`ROLLBACK` pair with `unchecked_transaction()` so
    that any `?` early-return path is rolled back by the `Transaction`
    Drop guard rather than relying on an explicit `ROLLBACK` call.
  - `indexer::index_single_disk_entry` now wraps `upsert_document`
    plus the per-chunk `insert_chunk` loop in a single tx via the new
    `Database::begin_transaction()` handle — embedding inference still
    runs *outside* the tx so a long-lived write tx does not block
    concurrent WAL readers. A partial failure mid-loop now rolls the
    whole file back instead of leaving a documents row paired with
    M < N chunks. Two regression tests
    (`test_begin_transaction_rolls_back_partial_writes_on_drop`,
    `test_begin_transaction_commits_on_explicit_commit`) lock down the
    Drop-rollback / commit symmetry.
- Added `proptest` 1 as a dev-dependency and locked the f64 value-range
  invariants of the retrieval-quality metrics: `recall_at_k`,
  `ndcg_at_k`, `reciprocal_rank`, and `chunk_quality_score` are now
  property-tested over randomized inputs to ensure each result is
  finite and in `[0.0, 1.0]`. This is a permanent guard against the
  v0.4.2 nDCG > 1.0 class of regression — any future change that lets
  one of these metrics escape the unit range will fail `cargo test`
  before it can ship.
- Migrated YAML parsing from `serde_yaml` 0.9 (deprecated and
  unmaintained — alias-bomb guards rely on the upstream limits in
  `unsafe-libyaml`) to `serde_yaml_bw` 2 ("YAML support for Serde
  with an emphasis on panic-free parsing"). Frontmatter (`Markdown`
  parser) and golden-YAML loading (`kb-mcp eval`) both move to the
  new crate. The `Value` enum gains a tag field so the only API
  delta is the pattern in the `RawFrontmatter` -> `Frontmatter`
  conversion (`Value::String(s, _)`, `Value::Number(n, _)`).
  Adds a smoke regression test that a YAML alias bomb does not
  panic the parser.

## [0.4.3] - 2026-04-29

### Security
- `get_document` MCP tool now rejects symlinks, restricts the file
  extension to the registered parser set, and caps file size at 1 MiB.
  Closes a pre-existing read primitive whereby a connected MCP client
  could call `get_document {path: ".git/config"}` (or any other
  non-indexed file under `kb_path`, including paths under
  `exclude_dirs`) and have the server return its contents — the prior
  defense was only a `kb_path`-prefix check on the canonicalized path,
  which is necessary but not sufficient because `canonicalize` resolves
  symlinks and the prefix check does not enforce the indexer's own
  scoping (extension whitelist, dir exclusions). The size cap mitigates
  a trivial RAM-OOM where one request reads a multi-GB file into a
  string buffer.

### Fixed
- `kb-mcp eval` becomes more robust against non-finite f64 values:
  - `reciprocal_rank` guards rank==0 → returns `0.0` (was `1.0/0.0
    = inf`, poisoning aggregate MRR; warn-logged when triggered).
  - `format_json` no longer panics on a previous `EvalRun` whose
    serialization fails (e.g. NaN/Inf survived from older history).
- `min_quality` and `min_confidence_ratio` MCP search params now
  reject NaN / ±Inf and fall back to the configured server defaults.
  Previously NaN flowed through `clamp(0.0, 1.0)` unchanged (NaN
  comparisons are all false), silently disabling the quality filter
  or low-confidence judgment depending on the path.
- `list_topics` MCP tool no longer fragments titles that contain the
  substring `||`. The aggregator now uses `json_group_array(title)`
  instead of `GROUP_CONCAT(title, '||') + .split("||")`.

### Documentation
- `examples/deployments/{personal,nas-shared,intranet-http}/.mcp.json`
  now set `"alwaysLoad": true` on the kb-mcp server entry. This is a
  Claude Code v2.1.121+ option that forces kb-mcp's tools to be present
  at initial load instead of going through the tool-search shortlist —
  appropriate for the "search anytime" RAG use case. Other MCP clients
  (Cursor, etc.) ignore the field. Each recipe README (en+ja) gains a
  note covering when to keep it on vs drop it (initial-startup latency
  trade-off, especially relevant for NAS-mounted KBs).
- Audit-driven docs cleanup (en+ja):
  - Fixed broken `serve` example code block in both READMEs
    (line continuation collapsed onto one line, fence didn't close).
  - `kb-mcp search --format json` examples now use `jq '.results[]'`
    against the v0.3.0+ wrapper shape instead of the obsolete `jq '.[]'`
    pattern; section description aligned with the wrapper documentation.
  - Removed six dead anchor links (`#...feature-NN`) left over from the
    v0.1.0 internal-marker stripping campaign.
  - Removed remaining internal feature markers (`F18-11`, `feature 26`,
    `Pre-feature-17`, `feature-26`) from `kb-mcp.toml.example`,
    `README.md`, `docs/ARCHITECTURE.md` (en+ja).
  - `examples/deployments/intranet-http/`: cache directory comment in
    `kb-mcp.toml` corrected (the systemd unit does not create or chown
    `/var/cache/fastembed`); README setup adds an explicit step to
    `install -d -o kbmcp -g kbmcp /var/cache/fastembed` before first run.
  - `kb-mcp index` description now lists the full default `exclude_dirs`
    set instead of just `.obsidian/`.
  - `kb-mcp validate --strict` documented as a no-op accepted for
    forward compatibility.
  - Fixed redundant "by default ... (the default behavior)" stutter in
    en+ja `index` description.

## [0.4.2] - 2026-04-27

### Fixed
- `kb-mcp eval` no longer reports `nDCG@k > 1.0`. The previous DCG loop
  iterated `top` and counted any hit that matched at least one expected
  entry, which over-counted gains when several chunks of the same doc
  (e.g. different headings under one path-only `expected`) appeared in
  top-k. The fix iterates `expected` and uses each entry's first matching
  rank exactly once, restoring the standard `[0, 1]` value range. Recall
  and MRR were not affected. Existing `.kb-mcp-eval-history.json` files
  still load, but historic `nDCG@k` values are not comparable across the
  fix boundary — re-run `kb-mcp eval` to establish a fresh baseline.

## [0.4.1] - 2026-04-26

### Internal
- Added `cargo-dist` 0.31 setup for cross-platform binary releases. From
  this release onwards, GitHub Releases include prebuilt archives for
  Linux x86_64 / aarch64, macOS aarch64 (Apple Silicon), and Windows
  x86_64, plus per-archive SHA-256 sums and a global `sha256.sum`.
  ONNX Runtime and SQLite are statically linked, so the archives ship a
  single binary with no extra DLLs. Intel Mac (`x86_64-apple-darwin`)
  is **not** shipped because `ort-sys` has no prebuilt for that target —
  build from source if needed.
- Linux binaries require **glibc 2.38+** (Ubuntu 24.04+ / Debian 13+ /
  RHEL 9.5+). The `ort-sys` prebuilt references `__isoc23_*` symbols
  introduced in that release.
- Windows binaries link against the dynamic UCRT (ucrtbase.dll /
  vcruntime140.dll, shipped with Windows 10+); cargo-dist's default
  `msvc-crt-static = true` is overridden because `libcmt` conflicts
  with `ort-sys`'s prebuilt.
- README en+ja gain an `Install` section describing the prebuilt
  archives; the existing `cargo build --release` instructions are
  demoted to a `Build from source` subsection.

## [0.4.0] - 2026-04-26

### Added
- `--config <PATH>` global CLI flag for selecting an arbitrary `kb-mcp.toml`.
  `~` is expanded on all platforms. Missing path errors fast (no fallback).
- Discovery now checks `./kb-mcp.toml` (CWD) first, then walks up to 19
  `.git` ancestor levels for a project-root `kb-mcp.toml`, before falling
  back to the legacy binary-side location.

### Changed
- `kb_mcp::config: loaded config source=...` is logged to stderr at startup
  so the active config file is observable. `tracing-subscriber` now uses
  the `env-filter` feature so `RUST_LOG` is honored (default = `info`).

### Compatibility
- Fully back-compat: the binary-side `kb-mcp.toml` (`<exe-dir>/kb-mcp.toml`)
  is still picked up when no higher-priority source is present.

### Internal
- `.githooks/pre-push` enforces `cargo fmt --check` before push so a
  forgotten `cargo fmt` cannot reach CI. Opt-in once via
  `git config core.hooksPath .githooks` (see CONTRIBUTING.md).

## [0.3.0] - 2026-04-26

### Added

- `search` tool now returns `match_spans` (byte offsets) for ASCII queries,
  helping clients quote source text accurately. See `docs/citations.md`.
- `search` tool gained new filters: `path_globs` (glob with `!`-prefixed
  excludes), `tags_any` (OR), `tags_all` (AND), `date_from` / `date_to`
  (lex comparison; date-missing chunks excluded strictly). See `docs/filters.md`.
- `search` response includes a `low_confidence` flag based on a rank-based
  ratio (`top1.score / mean(top-N.score) < min_confidence_ratio`). The threshold
  defaults to `1.5` and can be configured via `[search].min_confidence_ratio`
  in `kb-mcp.toml` or via `--min-confidence-ratio` / `min_confidence_ratio` per
  query.
- `tags` field is now included in each `SearchHit`.
- CLI `kb-mcp search` accepts `--path-glob`, `--tag-any`, `--tag-all`,
  `--date-from`, `--date-to`, `--min-confidence-ratio`.
- `[search]` section in `kb-mcp.toml`.

### Changed (BREAKING)

- The `search` MCP tool now returns a wrapper object
  `{ results, low_confidence, filter_applied }` instead of a raw array of hits.
  Clients that parse the response as `Vec<SearchHit>` directly must be updated.
  CLI `kb-mcp search --format json` follows the same wrapper format.
- Internal `db::search_hybrid` / `db::search_hybrid_candidates` /
  `db::search_vec_candidates` / `db::search_fts_candidates` /
  `db::search_similar` now take a `&SearchFilters<'_>` instead of separate
  `category` / `topic` / `min_quality` arguments. Library consumers (rare
  outside this repo) must migrate.

## [0.2.0] - 2026-04-24

### Added

- `kb-mcp eval` subcommand for retrieval quality evaluation (opt-in power-user feature).
  Runs a golden query set through `search_hybrid` and reports recall@k / MRR / nDCG@k.
  Shows diffs against the previous run. Details: `docs/eval.md` / `docs/eval.ja.md`.

### Internal

- CI (GitHub Actions) upgraded to `actions/checkout@v5` to clear Node.js 20 deprecation warnings

## [0.1.0] - 2026-04-20

First public release. An MCP server providing semantic hybrid search (sqlite-vec + FTS5 via Reciprocal Rank Fusion, with optional cross-encoder reranking) over a Markdown / plain-text knowledge base. Supports stdio and Streamable HTTP transports, includes a live-sync file watcher, and ships with optional frontmatter schema validation via the `kb-mcp validate` CLI.

### Added

- Dual-licensed under **MIT OR Apache-2.0** ([`LICENSE-MIT`](./LICENSE-MIT), [`LICENSE-APACHE`](./LICENSE-APACHE))
- `docs/ARCHITECTURE.md` / `docs/ARCHITECTURE.ja.md` describing source layout, data flow, embedding cache resolution, and key dependencies
- `CONTRIBUTING.md` / `CONTRIBUTING.ja.md` with build / test / code-style instructions
- Bilingual `README.md` (English primary) and `README.ja.md` (Japanese) with cross-links
- `.mcp.json.example` template alongside `.gitignore`'d user-local `.mcp.json`
- `exclude_dirs` config key for directory-level exclusion during indexing (defaults to `.obsidian`, `.git`, `node_modules`, `target`, `.vscode`, `.idea`)
- `Cargo.toml` metadata (description / license / repository / keywords / categories) for crates.io publishing

### Changed

- `exclude_headings` default neutralized from `["次の深堀り候補"]` to `[]` (opt-in by populating the key in `kb-mcp.toml`)
- `get_best_practice` MCP tool is now **opt-in**: requires `[best_practice].path_templates` in `kb-mcp.toml`; otherwise returns a `not configured` error
- `.obsidian/` skip is no longer hardcoded — it is now part of the configurable `exclude_dirs` default list

### Documentation

- Stripped internal feature tracking markers (`[feature N]`, `pre-feature-N`, `F12-N`, etc.) from all public docs and source comments
- Split `CLAUDE.md` into a slim public version and a private `CLAUDE.local.md` (gitignored) for harness-kit / project-history notes
- `README` feature-number references removed in favor of behavior-based descriptions

### Internal

- 207 unit / integration tests + 5 validate-CLI tests pass
- `cargo fmt` / `cargo clippy --all-targets` clean
- Personal dev artifacts moved to `.dev/` (excluded via `.git/info/exclude`)

[Unreleased]: https://github.com/alphabet-h/grooveseek/compare/v1.25.0...HEAD
[1.25.0]: https://github.com/alphabet-h/grooveseek/compare/v1.24.4...v1.25.0
[1.24.4]: https://github.com/alphabet-h/grooveseek/compare/v1.24.3...v1.24.4
[1.24.3]: https://github.com/alphabet-h/grooveseek/compare/v1.24.2...v1.24.3
[1.24.2]: https://github.com/alphabet-h/grooveseek/compare/v1.24.1...v1.24.2
[1.24.1]: https://github.com/alphabet-h/grooveseek/compare/v1.24.0...v1.24.1
[1.24.0]: https://github.com/alphabet-h/grooveseek/compare/v1.23.0...v1.24.0
[1.23.0]: https://github.com/alphabet-h/grooveseek/compare/v1.22.0...v1.23.0
[1.22.0]: https://github.com/alphabet-h/grooveseek/compare/v1.21.5...v1.22.0
[1.21.5]: https://github.com/alphabet-h/grooveseek/compare/v1.21.4...v1.21.5
[1.21.4]: https://github.com/alphabet-h/grooveseek/compare/v1.21.3...v1.21.4
[1.21.3]: https://github.com/alphabet-h/grooveseek/compare/v1.21.2...v1.21.3
[1.21.2]: https://github.com/alphabet-h/grooveseek/compare/v1.21.1...v1.21.2
[1.21.1]: https://github.com/alphabet-h/grooveseek/compare/v1.21.0...v1.21.1
[1.21.0]: https://github.com/alphabet-h/grooveseek/compare/v1.20.4...v1.21.0
[1.20.4]: https://github.com/alphabet-h/grooveseek/compare/v1.20.3...v1.20.4
[1.20.3]: https://github.com/alphabet-h/grooveseek/compare/v1.20.2...v1.20.3
[1.20.2]: https://github.com/alphabet-h/grooveseek/compare/v1.20.1...v1.20.2
[1.20.1]: https://github.com/alphabet-h/grooveseek/compare/v1.20.0...v1.20.1
[1.20.0]: https://github.com/alphabet-h/grooveseek/compare/v1.19.0...v1.20.0
[1.19.0]: https://github.com/alphabet-h/grooveseek/compare/v1.18.0...v1.19.0
[1.18.0]: https://github.com/alphabet-h/grooveseek/compare/v1.17.1...v1.18.0
[1.17.1]: https://github.com/alphabet-h/grooveseek/compare/v1.17.0...v1.17.1
[1.17.0]: https://github.com/alphabet-h/grooveseek/compare/v1.16.0...v1.17.0
[1.16.0]: https://github.com/alphabet-h/grooveseek/compare/v1.15.0...v1.16.0
[1.15.0]: https://github.com/alphabet-h/grooveseek/compare/v1.14.0...v1.15.0
[1.14.0]: https://github.com/alphabet-h/grooveseek/compare/v1.13.0...v1.14.0
[1.13.0]: https://github.com/alphabet-h/grooveseek/compare/v1.12.0...v1.13.0
[1.12.0]: https://github.com/alphabet-h/grooveseek/compare/v1.11.0...v1.12.0
[1.11.0]: https://github.com/alphabet-h/grooveseek/compare/v1.10.0...v1.11.0
[1.10.0]: https://github.com/alphabet-h/grooveseek/compare/v1.9.0...v1.10.0
[1.9.0]: https://github.com/alphabet-h/grooveseek/compare/v1.8.0...v1.9.0
[1.8.0]: https://github.com/alphabet-h/grooveseek/compare/v1.7.0...v1.8.0
[1.7.0]: https://github.com/alphabet-h/grooveseek/compare/v1.6.0...v1.7.0
[1.6.0]: https://github.com/alphabet-h/grooveseek/compare/v1.5.0...v1.6.0
[1.5.0]: https://github.com/alphabet-h/grooveseek/compare/v1.4.0...v1.5.0
[1.4.0]: https://github.com/alphabet-h/grooveseek/compare/v1.3.0...v1.4.0
[1.3.0]: https://github.com/alphabet-h/grooveseek/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/alphabet-h/grooveseek/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/alphabet-h/grooveseek/compare/v1.0.1...v1.1.0
[1.0.1]: https://github.com/alphabet-h/grooveseek/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/alphabet-h/grooveseek/compare/v0.27.0...v1.0.0
[0.27.0]: https://github.com/alphabet-h/grooveseek/compare/v0.26.0...v0.27.0
[0.26.0]: https://github.com/alphabet-h/grooveseek/compare/v0.25.0...v0.26.0
[0.25.0]: https://github.com/alphabet-h/grooveseek/compare/v0.24.0...v0.25.0
[0.24.0]: https://github.com/alphabet-h/grooveseek/compare/v0.23.0...v0.24.0
[0.23.0]: https://github.com/alphabet-h/grooveseek/compare/v0.22.0...v0.23.0
[0.22.0]: https://github.com/alphabet-h/grooveseek/compare/v0.21.0...v0.22.0
[0.21.0]: https://github.com/alphabet-h/grooveseek/compare/v0.20.0...v0.21.0
[0.20.0]: https://github.com/alphabet-h/grooveseek/compare/v0.19.0...v0.20.0
[0.19.0]: https://github.com/alphabet-h/grooveseek/compare/v0.18.0...v0.19.0
[0.18.0]: https://github.com/alphabet-h/grooveseek/compare/v0.17.0...v0.18.0
[0.17.0]: https://github.com/alphabet-h/grooveseek/compare/v0.16.0...v0.17.0
[0.16.0]: https://github.com/alphabet-h/grooveseek/compare/v0.15.2...v0.16.0
[0.15.2]: https://github.com/alphabet-h/grooveseek/compare/v0.15.1...v0.15.2
[0.15.1]: https://github.com/alphabet-h/grooveseek/compare/v0.15.0...v0.15.1
[0.15.0]: https://github.com/alphabet-h/grooveseek/compare/v0.14.0...v0.15.0
[0.14.0]: https://github.com/alphabet-h/grooveseek/compare/v0.13.1...v0.14.0
[0.13.1]: https://github.com/alphabet-h/grooveseek/compare/v0.13.0...v0.13.1
[0.13.0]: https://github.com/alphabet-h/grooveseek/compare/v0.12.0...v0.13.0
[0.12.0]: https://github.com/alphabet-h/grooveseek/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/alphabet-h/grooveseek/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/alphabet-h/grooveseek/compare/v0.9.2...v0.10.0
[0.9.2]: https://github.com/alphabet-h/grooveseek/compare/v0.9.1...v0.9.2
[0.9.1]: https://github.com/alphabet-h/grooveseek/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/alphabet-h/grooveseek/compare/v0.8.3...v0.9.0
[0.8.3]: https://github.com/alphabet-h/grooveseek/compare/v0.8.2...v0.8.3
[0.8.2]: https://github.com/alphabet-h/grooveseek/compare/v0.8.1...v0.8.2
[0.8.1]: https://github.com/alphabet-h/grooveseek/compare/v0.8.0...v0.8.1
[0.8.0]: https://github.com/alphabet-h/grooveseek/compare/v0.7.8...v0.8.0
[0.7.8]: https://github.com/alphabet-h/grooveseek/compare/v0.7.7...v0.7.8
[0.7.7]: https://github.com/alphabet-h/grooveseek/compare/v0.7.6...v0.7.7
[0.7.6]: https://github.com/alphabet-h/grooveseek/compare/v0.7.5...v0.7.6
[0.7.5]: https://github.com/alphabet-h/grooveseek/compare/v0.7.4...v0.7.5
[0.7.4]: https://github.com/alphabet-h/grooveseek/compare/v0.7.3...v0.7.4
[0.7.3]: https://github.com/alphabet-h/grooveseek/compare/v0.7.2...v0.7.3
[0.7.2]: https://github.com/alphabet-h/grooveseek/compare/v0.7.1...v0.7.2
[0.7.1]: https://github.com/alphabet-h/grooveseek/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/alphabet-h/grooveseek/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/alphabet-h/grooveseek/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/alphabet-h/grooveseek/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/alphabet-h/grooveseek/compare/v0.4.3...v0.5.0
[0.4.3]: https://github.com/alphabet-h/grooveseek/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/alphabet-h/grooveseek/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/alphabet-h/grooveseek/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/alphabet-h/grooveseek/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/alphabet-h/grooveseek/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/alphabet-h/grooveseek/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/alphabet-h/grooveseek/releases/tag/v0.1.0

# 33. Split long text and huge Markdown sections at paragraphs; widen pieces to keep the chunk bound

- Status: accepted
- Date: 2026-12-29
- Deciders: project owner
- Applies to: v1.25.0, for `.txt` and Markdown (`.md`) files

## Context and problem

A `.txt` file was one chunk, however long it was. So was a Markdown section,
and so was the whole body of a Markdown file without a `##` or `###` heading.
The built-in embedding models read the first 512 tokens of a chunk, so the
vector of a long text stood for its opening and nothing else. Full-text search
reached the rest, but a hit on it returned the whole text.

[ADR-0017](0017-bound-the-chunk-count-without-dropping-bytes.md) lets one file
contribute at most 512 chunks and drops none of its text to get there. That
bound existed for source code only.
[ADR-0012](0012-chunk-code-at-its-definitions-and-fill-the-gaps-by-line.md)
says in passing that `TxtParser` turns a whole file into a single chunk; this
decision replaces that sentence, and what ADR-0012 decides about code stands.

The question: where is a long text cut, and what gives way when that makes more
pieces than a file may have?

## Decision drivers

- A text short enough for one chunk keeps exactly the chunk it had, so that an
  ordinary Markdown knowledge base is not re-embedded.
- No text is lost. Text in a piece so short that the quality filter hides it from
  a default search counts as lost.
- The number of chunks per file has a bound. Each chunk is embedded, and an index
  run holds the embedder and the database until it ends
  ([ADR-0014](0014-bound-the-chunker-by-the-shape-of-its-input.md)).
- The same file gives the same chunks on any machine (ADR-0017), and with any
  model.
- One ordinary run catches an existing index up
  ([ADR-0028](0028-reread-unchanged-docx-once-per-index.md),
  [ADR-0029](0029-reread-unchanged-documents-once-per-format.md)).

## Options considered

1. **Where the cut is made.** (a) One splitter below the parsers, called by the
   `.txt` and the Markdown parser. (b) The line splitter of the code parser, made
   general. It counts non-blank characters and never cuts inside a line, so a
   text without line breaks would stay whole, and changing it puts the chunks of
   every code index at risk. (c) A step after parsing that cuts a long chunk of
   any format. It would have to move the table rows recorded for `.docx` and
   `.pptx` chunks ([ADR-0030](0030-mark-table-rows-per-chunk.md)) and change
   those formats' policy keys, and a step after the merge of short Markdown
   sections cannot tell whether the file had headings. **(a) taken**; from (b) it
   borrows the arithmetic of the bound, not the code.
2. **What length is counted in.** Bytes: a CJK character is three of them, so one
   limit would hold a third as much Japanese as English. Tokens: the same file
   would be cut differently for each model. Non-blank characters, as for code:
   made for indentation, and a text laid out with spaces would give pieces several
   times the limit. **Characters (Unicode scalar values) taken.**
3. **How long a Markdown section may be.** 1,500 characters, as for a text without
   headings, or a limit only a huge section meets. The sections between `##` /
   `###` lines of two sets of files, counted in November 2026 without the
   frontmatter and before the merge of short sections (in brackets, how many files
   have one):

   | Files | Sections | Over 1,500 | Over 8,000 | Over 16,384 | Over 32,768 | Longest |
   |---|---|---|---|---|---|---|
   | 92, this repository's `docs/` | 782 | 199 (67) | 11 (10) | 5 (5) | 4 (4) | 67,856 |
   | 280, a private set of notes | 2,901 | 386 (167) | 7 (4) | 3 (1) | 2 (1) | 49,469 |

   <!-- via: a script over every `.md` under `docs/` at `bbed6dc`, subdirectories included (`git show bbed6dc:<path>`): the text between lines that start with "## " or "### ", trimmed, in code points; the same script over the notes -->
   At 1,500, 234 of these 372 files would be cut anew and embedded again; at
   16,384, six. **16,384 taken.** It was picked from this table as a number that
   leaves ordinary files alone; nothing else singles it out.
4. **Whether an h1 is a heading.** The parser never cut at a `# ` line, so a file
   with nothing but an h1 was one chunk, like a file without headings. Counting the
   h1 would leave such a file whole up to 16,384 characters. **Not counted**
   (decided by the project owner). Few files are concerned: of 1,149 in three
   knowledge bases, two had only an h1, and neither was over 1,500 characters.
5. **What gives way past 512 chunks.** Dropping the rest is what ADR-0017 ended.
   Making the pieces exactly as wide as the bound needs moves every cut a little
   when the file grows, so most saves would embed the whole file again.
   **Doubling the width until the file fits, taken**: the width then stays the same
   until the text has about doubled.
6. **A piece too short to stand alone.** The quality filter hides a single line of
   under 30 characters, so a last line such as "That is all." would drop out of a
   default search that found it inside the larger chunk. Moving the cut to
   lengthen the short piece breaks the property the bound is computed from.
   Exempting pieces from the filter needs a new column, because the pass that
   re-scores stored chunks cannot tell a piece from another chunk. Accepting it
   makes search worse than it was. **Joining the piece to its neighbour, taken.**
   It is rare: a prototype cut the bodies of 1,156 Markdown files into 8,387
   pieces, and one was that short (2026-11-22).
7. **A section with a very long heading.** Every piece carries the heading of its
   section, so a heading line of nearly 50 MiB, which the default size cap lets in,
   could be copied 512 times, about 25 GiB. Shortening the heading on the pieces
   changes what search returns. **Leaving a section whose heading is over 200
   characters whole, taken** (decided by the project owner).
8. **How an existing index catches up.** A column on each document row naming the
   rules that wrote it, or one more policy key per format on the predicate of
   ADR-0029. **The keys taken**, for the reasons under Decision.

## Decision

- **One splitter**, `grooveseek/src/parser/text_split.rs`, for `.txt` and
  Markdown. It cuts between paragraphs (blank lines), then between the lines of a
  paragraph longer than a piece, then at a fixed width within a line longer than
  a piece, never inside a character. It fills each piece from the start of the
  text with as much as fits. A cut drops only the blanks around it. The chunks of
  code, `.docx`, `.pptx`, `.xlsx` and `.pdf` do not change.
- **When a text is cut**, in characters. At or under its limit it is one chunk,
  the same as before, byte for byte.

  | Text | Cut when over | Longest piece |
  |---|---|---|
  | A `.txt` file | 1,500 | 1,500 |
  | A Markdown file without `##` / `###` headings, with or without an h1 | 1,500 | 1,500 |
  | A section of any other Markdown file | 16,384 | 1,500 |

  1,500 is the upper end of the 800 to 1,500 characters that had been planned for a
  chunk of a `.txt` file, a range the project owner kept. It was not measured
  against other lengths.

- **The merge of short sections comes first.** A Markdown section of under 50
  bytes still joins the one before it, and only the result is cut. Each piece has
  the heading, the level and the context of its section.
- **The bound is 512 chunks per file**, the number code has. Let `W` be the
  characters in the texts to cut and `H` the chunks the file has before the cut,
  those texts included. A piece ends only where the next paragraph, line or
  fixed-width part does not fit, so two neighbours, with the blanks between them,
  are longer than the width, and the file gets fewer than `H + 2 * W / width`
  chunks. The width is therefore the smallest `1500 * 2^k` that is at least
  `max(1500, ceil(2 * W / (512 - H)))`. For a `.txt` file `H` is 1, and the pieces
  are wider than 1,500 once the file is over 383,250 characters.
- **What stays whole at any length.** No width is enough when `H` is 512 or more,
  so a Markdown file with that many sections is not cut and keeps the chunks it
  had. Nor is a section whose heading is over 200 characters.
- **A piece the quality filter would hide joins the piece before it**, or the one
  after it at the start of the text. The filter's own score and default threshold
  decide. The joined piece can be longer than the width, by at most what it took in
  and the blanks between.
- **Pieces carry no line range.** `start_line` and `end_line` mark a hit from
  source code, and still do.
- **Two policy keys** join the predicate of ADR-0029, written after the `.pptx`
  keys: `txt_chunk_policy` (`paragraphs-1500-widen-pow2`), then `md_chunk_policy`
  (`split-sections-over-16384-pieces-1500-widen-pow2`). The values hold 1,500 and
  16,384, and tests tie them to the constants. Whatever else decides the cuts is not
  in the values, so a change to it needs new values as well: the bound of 512, the
  merge of sections under 50 bytes, the 200-character heading limit and the quality
  threshold are examples.
- **The Markdown re-read also does the run's other one-time checks.** Markdown is
  the first format with such a pass that has a frontmatter. The pass reads a file
  once, so that read also does the frontmatter check and records the newly declared
  fields ([ADR-0020](0020-let-the-index-hold-what-the-schema-declares.md)) that the
  same run owes the file.
- **The keys stay per format**, although ADR-0029 and ADR-0030 say to revisit that
  when a third format needs a catch-up. A column on each row would need a schema
  change and every write path to fill it. With keys the predicate is unchanged, and
  the run asks it for each format in a loop, so another format adds a key, a pass
  and a notice.
- **A row the prune keeps for another writer**
  ([ADR-0031](0031-one-writer-per-index-by-an-os-lock.md)) is left as it is when
  it is a `.txt` or a Markdown row: the mark of ADR-0029 would replace the hash that
  writer stored. The run then does not record that format's key, and the next run
  makes the pass again. A `.docx` or `.pptx` row is still marked and its key
  recorded. A run with `--force` records the keys of all four formats whatever was
  kept, so it marks a kept row of any format.
- **The parent retriever sizes a document before reading it.** Expansion to the
  whole document first adds up the chunk lengths in SQL, and uses the adjacent
  chunks if the sum is over `max_expanded_tokens`. Otherwise a hit on one short
  piece would read all of a large text. The checks after the read stay, because the
  file can be indexed again in between.

## Consequences

- **The first run embeds every `.txt` file over 1,500 characters again**, and the
  pieces of the Markdown texts over their limit; the other sections of such a file
  keep their vectors. It also rewrites a Markdown file whose chunks differ from
  what the parser makes today for another reason, such as an `exclude_headings`
  changed without `--force`.
- **The server is down while it runs.** Stop every running `groove serve`, let
  the new version's `groove index` finish, then start `groove serve` on the new
  version and call its `rebuild_index` once: a server that starts does not look
  for files edited while `groove index` ran. Restarting the daemon first,
  as ADR-0029 has it, would leave the pass to that daemon's `rebuild_index`, and the
  server answers nothing until it is done (ADR-0014).
- **One file costs up to 512 embeddings**, as a source file does, where a `.txt`
  file cost one. Only a Markdown file that already had more sections costs more.
- **An OpenAI-compatible endpoint is sent one input per piece**, where a `.txt`
  file was one input. If the endpoint bills, it bills all of them.
- **Time of the first run**, measured on 2026-12-29 on the CPU of one Windows
  machine: the `Done in` of the run that re-reads what groove 1.24.4 had indexed,
  less that of the run after it, which has nothing to do. The texts are English.
  Another model, machine or endpoint can change the time by an order of magnitude.
  - One piece of up to 1,500 characters: 0.07 s with BGE-small, the default model
    (227.5 s for 200 texts of 20,000 characters, 3,339 pieces), and 0.95 s with
    BGE-M3 (633.6 s for 40 of them, 666 pieces).
  - A thousand such texts: about 17,000 pieces, about 19 minutes with BGE-small and
    about 4.4 hours with BGE-M3 (extrapolated).
  - One text of 50 MiB: 137 pieces, 35 s with BGE-small and 262 s with BGE-M3. Each
    of these wide pieces takes longer, 1.9 s with BGE-M3, because it fills the 512
    tokens the model reads.
- **A vector covers a whole piece of 1,500 characters in English, but not always in
  Japanese.** The built-in models read 512 tokens. An English piece of that length
  is about 350 to 400; a Japanese one is about 1,500 with BGE-small and can be over
  512 with BGE-M3 (all estimated). The part past the 512 is reached by full-text
  search only. The limit does not change with the language.
- **Past 512 chunks the vectors cover less.** The pieces of a 50 MiB ASCII text are
  384,000 characters long, and the 512 tokens a vector sees are about 0.5% of that
  in English (estimated). Full-text search reaches all of it, except a word that a
  cut inside a line falls in.
- **A cut inside a line can fall inside a word**, and full-text search does not find
  that one occurrence. Only a line longer than a piece is cut that way, so line
  breaks in very long lines avoid it.
- **Nothing marks a file whose pieces were widened.** `parse:too-many-chunks` says
  that a source file lost its definitions, and `groove doctor` reports it as that.
  A widened text has lost no metadata, and the length of a piece shows in the hit.
- **An edit can change every piece after it**, and those are embedded again. A line
  added at the end changes the last one or two pieces, or all of them when the
  width doubles.
- **The heading of a cut section is in the full-text index once per piece**, so a
  query that matches it matches all of them.
- **A reranked search over a large `.txt` file is slower.** Its candidates are now
  the pieces, up to 512 tokens each, where the file used to be one candidate.
- **`get_connection_graph` started from a long `.txt` has one seed per piece**
  instead of one. Past `max_seed_chunks` (default 32) it reports a truncation. When
  those pieces are close to each other they can take the places of the document's
  neighbours, so fewer connections come back, or none, and `truncated` does not say
  so; a larger `fan_out` looks at more candidates.
  *(2026-12-30, v1.25.0)* Retired for the neighbours: the walk leaves out the start
  document before it takes the nearest chunks, so its pieces no longer take their
  places. It still has one seed per piece.
- **Going back to an earlier version needs a `--force` on the return.** The earlier
  version does not know the two keys. It writes files the old way, and its own
  `--force` leaves the keys in place, so the pass does not run again. Run
  `groove index --force` with the new version. ADR-0028 has the same limit ("A
  downgrade does the same").
- **Revisit when** a format needs one more key for how it is cut, when someone has
  to find the documents whose pieces were widened, or when embedding again after
  each edit becomes a problem.
- **Tests hold it**: `grooveseek/src/parser/text_split.rs` (the cuts, the bound,
  the widths, short pieces, and the time and memory of a 50 MiB text),
  `grooveseek/src/parser/txt.rs` and `grooveseek/src/parser/markdown.rs` (the
  limits, the merge, the headings), `grooveseek/src/indexer/tests.rs` (the key
  values, the rows kept for another writer), `grooveseek/tests/index_text_split.rs`
  (the runs), and `grooveseek/src/parent.rs` with `grooveseek/src/db.rs` (the size
  taken before the read).

## References

- ADR-0017, the bound this extends to text; ADR-0029, the predicate the new keys
  join.
- [behavior.md](../behavior.md) for the quality filter and incremental indexing;
  [usage.md](../usage.md) for `groove index` and its notices.
- Japanese version:
  [0033-split-long-text-at-paragraphs.ja.md](0033-split-long-text-at-paragraphs.ja.md)

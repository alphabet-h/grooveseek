# 34. Cut a refused embedding request in half, and keep the size that worked

- Status: accepted
- Date: 2026-12-30
- Deciders: project owner
- Applies to: v1.25.0, for `provider = "openai-compatible"`

## Context and problem

With `provider = "openai-compatible"`
([ADR-0022](0022-embedding-provider-boundary.md)), groove sends the chunks of a
file in requests of up to 64 inputs. Servers limit how many inputs one request
may hold, and some limits are lower than that. Hugging Face Text Embeddings
Inference takes
[32 unless told otherwise](https://github.com/huggingface/text-embeddings-inference/blob/main/router/src/main.rs#L81).
It answers a longer list with HTTP 413 up to v1.8.3, and with 422 from v1.9.0
([PR 818](https://github.com/huggingface/text-embeddings-inference/pull/818)).

[ADR-0025](0025-skip-rejected-inputs-and-retry-transient-embedding-failures.md)
gave 400, 413 and 422 one meaning: the endpoint will not take the text of this
file, so the file is skipped. A file with more chunks than the server takes at
once was therefore skipped whole, on every run, although the server would have
taken each of its chunks.

In v1.24.4 this happened to a Markdown file with more sections than the limit.
[ADR-0033](0033-split-long-text-at-paragraphs.md) makes it much more common: a
long `.txt` was one input, and is now one input per piece. It was reproduced on
2026-12-30 with a mock endpoint that takes 32 inputs and answers a longer list
with 422, comparing v1.24.4 with the development version of v1.25.0 (commit
`aa4e4c9`):

| File | v1.24.4 | `aa4e4c9` |
|---|---|---|
| `.txt` of 25,640 characters | indexed, 1 input | indexed, 32 inputs |
| `.txt` of 26,465 characters | indexed, 1 input | skipped, 33 inputs refused |
| Markdown file of 41 chunks | skipped, 41 inputs refused | skipped, 41 inputs refused |

No setting in `groove.toml` helped. `max_input_chars` changes how long an input
is, not how many there are.

The question: how does groove find out how many inputs an endpoint takes, when
the refusal carries the same status as the refusal of a single text?

## Decision drivers

- A file that the server can take in smaller requests is indexed, and the
  operator does not have to set anything for it.
- A text that the endpoint refuses on its own account still skips its file, and
  only that file (ADR-0025).
- A configuration error, such as a wrong model alias, still fails the run, and
  does not cost many requests per file.
- The behaviour does not depend on how a server words its answer.
- The configuration surface that 1.x freezes stays small, and the index identity
  does not move.

## Options considered

1. **Cut a refused request in half and send the halves.** Taken. It needs no
   setting and works for any limit. It also works when the limit is not on the
   number of inputs but on their total length. The price is requests that are
   refused first.

2. **A new key for the most inputs per request.** Not taken now. It helps only
   once the operator has met the refusal and looked up the server's limit, so
   the first run against a new server would still skip files. And it is one more
   key that 1.x freezes. When to come back to it is under Consequences.

3. **A fixed 32 instead of 64.** Rejected. It is enough for the default of Text
   Embeddings Inference, but not for a service that takes 10, 20 or 25
   ([Alibaba Cloud Model Studio](https://help.aliyun.com/en/model-studio/embedding-interfaces-compatible-with-openai),
   depending on the model). A server that does take 64 would get twice as many
   requests for a long file.

4. **Ask the server.** Text Embeddings Inference states its limit in the answer
   to `GET /info`
   ([`max_client_batch_size`](https://github.com/huggingface/text-embeddings-inference/blob/main/router/src/lib.rs#L577)).
   Rejected. No other server whose documentation or source was read for this
   record was found to answer such a question. The path is not the configured
   `endpoint`, so groove would have to derive it, and a proxy in front of the
   server may not pass it on.

5. **The key and the halving together.** Not taken now. With the halving in
   place, the key would only save the requests that are refused at the start of
   each process.

## Decision

**A request of two or more inputs that the endpoint refuses is cut in half and
sent again in parts, and the size that worked is kept until the process ends. A
file is skipped only when one input, sent alone, is refused.**

This replaces one rule of ADR-0025: that a 400, 413 or 422 skips the file
whatever the request held. The rest of ADR-0025 stands: how the other failures
are treated, the retries and their waits, `max_input_chars`, what a skip prints
and keeps, and the two rules by which a run fails.

- **Cutting** (`OpenAiCompatibleProvider::embed_or_split` in
  `grooveseek/src/embedder.rs`). After a 400, 413 or 422 the left half is sent,
  then the right half, and a half that is refused is cut again. Inputs are sent
  in the order of the file, and the vectors keep it. The text of the answer is
  not looked at, because it does not always name the reason: OpenAI's answer to
  2,049 inputs was reported as
  [`'$.input' is invalid`](https://community.openai.com/t/embeddings-api-max-batch-size/655329)
  and nothing about their number. Queries go the same way, which matters for
  `groove tune`: it embeds its whole golden set in one call.
- **One input refused alone** is a refusal of that text. The file is skipped at
  once, as ADR-0025 has it: nothing of it is written, and the vectors already
  received for it are thrown away.
- **The size that worked is kept.** When every part of a refused request was
  accepted, later requests hold at most as many inputs as the largest part that
  was accepted, in the same file and in the files after it. 64
  (`OPENAI_COMPATIBLE_BATCH_SIZE`) is where it starts and the most it can be. A
  request that failed because of one input in it does not change the size. The
  size is held in memory only, and never goes back up while the process lives.
- **While the endpoint has accepted nothing since the process started**, a
  refused request is followed by its first input alone. If that is refused too,
  the file is given up. This is what a wrong model alias looks like, and it
  costs two requests per file instead of the seven that halving 64 down to 1
  takes. If the first input is accepted, its vector is kept, and the rest of the
  left half and the right half follow. The input is taken out of the left half
  and the right half stays as it was, so for a request of 64 the size kept is
  the same as without this step. For another number of inputs it can come out
  lower or higher; it is still a size that worked.

  | The server takes | Requests for 100 inputs (`x` = refused) | Size kept |
  |---|---|---|
  | 32 | `x64 1 31 32 32 4` | 32 |
  | 25 | `x64 1 x31 15 16 16 16 16 16 4` | 16 |
  | 1 | `x64 1 x31 x15 x7 x3 1 x2`, then 98 of one input | 1 |

  <!-- via: the unit test openai_compatible_sends_the_rest_of_the_call_at_the_learnt_size in grooveseek/src/embedder.rs -->

- **Each part is a request of its own**, with its own retries, waits and
  timeout. A timeout, a 429 or a 5xx is not a refusal of what the request holds,
  so such a request is never cut. It is retried and then fails as ADR-0025 has
  it.
- **A timeout names the setting to raise.** When the last attempt at a request
  of two or more inputs timed out, the error also says
  `a request of <n> inputs timed out; if the endpoint is slow, raise [embedding] timeout_seconds (now <time>)`,
  on the command line and in MCP replies. When the operating system gives up on
  making the connection, that is not such a timeout: no request was sent, and
  more time would not help.
- **One line on stderr** says when the size goes down, for example
  `The embedding endpoint refused a request of 64 inputs and accepted 32; sending at most 32 per request from now on`.
  It holds numbers only, nothing of the endpoint's answer. Like the line that
  names the provider's models, it is printed under `--quiet` too.
- **Unchanged**: there is no new key, the index identity does not move, and
  FastEmbed is not concerned.

## Consequences

- **An incremental run can now exit 0 where it exited 1.** ADR-0025 fails a run
  in which the endpoint refused a file and accepted nothing. If the only changed
  file has one chunk that the endpoint refuses, the chunks before it are now
  accepted, so the run exits 0 and the file is named in the warning. It still
  exits 1 when the refused chunk is the first one sent. ADR-0025's entry about a
  run that changed one file now holds for that case only. A forced rebuild with
  a refused file fails as before.
- **A refusal costs extra requests and bytes.** The inputs of a refused request
  are sent again. In the table above that makes 164, 195 and 222 inputs sent for
  100. For a single request of 64 it is 128 when the server takes 32, and 186
  when it takes 1 (counted from the rule, not measured). A server that limits
  the rate of requests may count the refused ones too.
  <!-- via: sums of the request sequences in the unit tests openai_compatible_sends_the_rest_of_the_call_at_the_learnt_size and openai_compatible_cuts_a_refused_request_and_keeps_the_size_that_worked -->
- **A file that stays refused is sent again on every run**, as before, but it
  now costs more than one request. The parts before the refused chunk are
  accepted, billed if the service bills, and thrown away. With 64 chunks and the
  last one refused that is 14 requests per run if the server takes 32 or more
  inputs per request, 18 if it takes 10, and 70 if it takes one at a time
  (counted from the rule).
- **The size kept is one that worked, not the server's limit.** It is 16 for a
  limit of 25, and it depends on the request that was refused first: with a
  limit of 32, a first file of 40 chunks leaves it at 20. If the limit is on the
  total length, a size found on long chunks is used for short ones too. If the
  endpoint refuses a request once for an unrelated reason and then accepts its
  halves, the lower size stays.
- **The size only goes down, and is forgotten at exit.** After the server's
  limit was raised, a running `groove serve` has to be restarted to use it. Each
  run of `groove index` finds the size anew, so each run in which a file needs
  more than the server takes has at least one refused request.
- **A wrong `document_model` can cost up to seven requests per file in a running
  server.** An accepted query counts as accepted, so after one search the first
  input is no longer tried alone.
- **A document can hold the embedder for longer.** ADR-0025 gives the worst case
  for one request. A document whose requests are cut needs more of them, though
  fewer than two per chunk.
- **A slow server is not helped.** A request of 64 inputs that runs out of time
  is retried whole and then stops the run. The remedy is a higher
  `[embedding] timeout_seconds`, which the error now names.
- **A server that signals its limit with another status is not helped.** A 429
  or a 5xx is retried unchanged, and any other 4xx stops the run at once. The
  limit has to be raised on the server.
- **Reconsider the key of option 2** when an operator is hurt by the refused
  requests themselves (a price or a rate limit), when a server in use signals
  its limit with another status, when a slow server needs smaller requests
  rather than more time, or when a size that went too low has to be corrected
  without a restart.
- **No real embedding server was tried.** Tests use mock endpoints that refuse
  by the number of inputs or by one marked input. They are the unit tests of
  `grooveseek/src/embedder.rs` (the request sequences, the size kept, the two
  requests per file, the text of the timeout) and
  `grooveseek/tests/openai_compatible_request_split.rs` (whole files indexed by
  `groove index`, the exit codes, `--quiet`, `--force`, a retry of one half).

## References

- [ADR-0025](0025-skip-rejected-inputs-and-retry-transient-embedding-failures.md),
  whose rule for 400, 413 and 422 this narrows. Its status says so.
- [ADR-0022](0022-embedding-provider-boundary.md) for the provider and its
  requests of up to 64 inputs, and
  [ADR-0033](0033-split-long-text-at-paragraphs.md) for why a file has more
  chunks than it used to.
- [usage.md](../usage.md#external-openai-compatible-embeddings) for what an
  operator sees.
- `grooveseek/src/embedder.rs` (`OpenAiCompatibleProvider`,
  `EmbedInputRejected`), `grooveseek/src/indexer.rs`
  (`IndexResult::fails_all_inputs_rejected`,
  `IndexResult::fails_forced_rebuild_rejections`).
- Japanese version:
  [0034-split-refused-embedding-requests.ja.md](0034-split-refused-embedding-requests.ja.md)

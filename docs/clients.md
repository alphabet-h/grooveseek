# Connecting to Claude Code / Cursor

How to point an MCP client at GrooveSeek — `.mcp.json` over stdio, the
HTTP transport for several clients at once, and the pieces around them.

> **日本語版**: [clients.ja.md](./clients.ja.md)

> **Looking for full deployment recipes?** See [`grooveseek/examples/deployments/`](https://github.com/alphabet-h/grooveseek/tree/main/grooveseek/examples/deployments) for ready-to-adapt configs covering three patterns: personal stdio, NAS-shared (one writer + many read-only clients), and intranet HTTP server (one server + many clients). For a single-machine loopback daemon shared by several parallel Claude Code sessions, use `groove service install` — it replaced the former `personal-http` recipe in v0.8.0. The snippets below are the canonical stdio entry point you'll find in those recipes.

Add the following to `.mcp.json` in your project root (or the equivalent MCP config for your client):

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

> **Using a `groove.toml` that sits in the project?** Add `"--config", "/abs/path/to/groove.toml"` to `args`, before `serve`. groove decides from a config's *location* how far to trust it, and a file it merely found has its privileged keys reset — `[parsers]` among them, so a knowledge base of anything but Markdown would be served as if it were Markdown only. The same applies to every other `groove` invocation against that config, `index` most of all. See [Trusted and untrusted config locations](configuration.md#trusted-and-untrusted-config-locations). A config beside the binary, or one `groove service install` placed, is trusted as it is; `groove index` does not find the second one by itself, though, so name it with `--config` there.

With a multilingual model and reranker enabled:

```json
{
  "mcpServers": {
    "ai-knowledge": {
      "command": "/path/to/groove",
      "args": [
        "serve",
        "--kb-path", "/path/to/knowledge-base",
        "--model", "bge-m3",
        "--reranker", "bge-v2-m3"
      ],
      "env": {
        "FASTEMBED_CACHE_DIR": "/path/to/.cache/huggingface/hub"
      },
      "type": "stdio"
    }
  }
}
```

For agent workflows, a more conservative alternative: load the reranker but leave it off by default, letting the caller opt in with `rerank: true` on individual `search` calls.

```json
{
  "mcpServers": {
    "ai-knowledge": {
      "command": "/path/to/groove",
      "args": [
        "serve",
        "--kb-path", "/path/to/knowledge-base",
        "--model", "bge-m3",
        "--reranker", "bge-v2-m3",
        "--rerank-by-default=false"
      ],
      "env": { "FASTEMBED_CACHE_DIR": "/path/to/.cache/huggingface/hub" },
      "type": "stdio"
    }
  }
}
```

Or, if you placed a `groove.toml` somewhere on the [discovery path](configuration.md#config-file-discovery) with those options set, the `.mcp.json` can shrink to:

```json
{
  "mcpServers": {
    "ai-knowledge": {
      "command": "/path/to/groove",
      "args": ["serve"],
      "type": "stdio"
    }
  }
}
```

The server will be started automatically when the client connects.

## Several sessions on one knowledge base

(v1.22.0+) Each Claude Code session starts its own stdio `groove serve`. When several sessions point at the same knowledge base, only the server that started first writes the index and runs the file watcher; the others are readers that answer searches only ([ADR-0031](decisions/0031-one-writer-per-index-by-an-os-lock.md)). Closing the first session does not hand the index over: a reader keeps not updating it until it is restarted, so files added, edited or deleted meanwhile are not reflected, and a deleted file keeps showing up in search. A reader also refuses `rebuild_index`. To restart a reader's server in Claude Code, run `/mcp` in that session, select the server and choose Reconnect (or close the session and open it again); the new server writes the index if no other server holds it by then. Changes made before the restart still stay out of the index, so once it writes the index, run `rebuild_index` once.

A reader says so in the `writer_notice` field of its `search` and `rebuild_index` replies ([MCP tools](mcp-tools.md)), where the agent reads it. It also warns on stderr once at start, but Claude Code does not usually show a server's stderr (estimate). If the first session's server was killed rather than closed, its `.groove.db.writer.json` stays behind: the readers' notice goes on saying that server keeps the index current until its heartbeat in that file is more than 15 seconds old, then says it has probably exited and changes are not reflected until restart.

To use one knowledge base from several sessions and keep it current, let one server write it: run a resident daemon over HTTP (`groove service install`, or [HTTP transport for multiple simultaneous clients](#http-transport-for-multiple-simultaneous-clients)) and point every session at its `/mcp`.

## Keeping the index fresh via PostToolUse hook
If you edit the knowledge base from inside a Claude Code session (or run a skill that writes Markdown files), the running MCP server will keep returning stale results until the index is rebuilt. A `PostToolUse` hook in `.claude/settings.json` can re-index automatically after every write.

**Use the hook only when the server runs without its file watcher** (`groove serve --no-watch`, or `[watch].enabled = false`). A server whose watcher is on — the default — already picks up every edit (see [Live-sync via file watcher](#live-sync-via-file-watcher)), and the writing server holds the index's writer lease while its watcher runs (v1.22.0+): only one groove process writes an index at a time (a server that started as a reader holds none and refuses `rebuild_index`; see [behavior.md](behavior.md)). Paired with that server, the hook's `groove index` exits 3 on every edit. Drop the hook in that setup. Minimal form:

<!-- groove-pin: posttooluse-hook-snippet -->
```json
{
  "hooks": {
    "PostToolUse": [
      {
        "matcher": "Write|Edit|MultiEdit|Skill",
        "hooks": [
          { "type": "command", "command": "groove index" }
        ]
      }
    ]
  }
}
```

> **If your `groove.toml` sits beside the project rather than beside the binary, name it here too**: `groove --config /abs/path/groove.toml index`. A discovered config has `[parsers]` reset to Markdown alone ([Trusted and untrusted config locations](configuration.md#trusted-and-untrusted-config-locations)), and `groove index` deletes the documents it did not visit — so a hook that rebuilds with the default parser set removes every `.txt`, PDF, Office document and source file already in the index, on the first edit after you upgrade. A config next to the binary needs nothing added. One `groove service install` placed is trusted too, but `groove index` does not find it by itself, so name it with `--config`.

SHA-256 diffing in `groove index` makes the second-and-later invocations fast (usually sub-second on small KBs). A richer shell script that inspects the tool payload and only rebuilds when the edited file is under `$KB_PATH` ships with the repo: see [`grooveseek/examples/hooks/`](https://github.com/alphabet-h/grooveseek/blob/main/grooveseek/examples/hooks/README.md) — it takes `GROOVE_CONFIG` for exactly this.

Exit code 3 from the hook (v1.22.0+) is not noise to ignore. It means another writer — the server's MCP `rebuild_index`, or an overlapping run of the hook — had the index, and **this edit may not be indexed yet**; run `groove index` again or call `rebuild_index`. To have the hook wait for that writer instead, write the command as `groove index --wait 30`. The bundled script does this through `GROOVE_INDEX_WAIT` (default 30 seconds) and still returns 3 when the wait runs out.

## Frontmatter schema validation
If your knowledge base follows a frontmatter convention (e.g. `title` required, `date` is YYYY-MM-DD, `topic` limited to an enum), you can check every `.md` file for violations with:

```bash
groove validate --kb-path /path/to/knowledge-base
```

Put a `groove-schema.toml` at the root of `--kb-path` (template: `groove-schema.toml.example`):

```toml
[fields.title]
required = true
type = "string"
min_length = 1

[fields.date]
required = true
type = "string"
pattern = '^\d{4}-\d{2}-\d{2}$'

[fields.topic]
required = true
type = "string"
enum = ["mcp", "rag", "ai", "tooling", "ops"]

[fields.tags]
required = true
type = "array"
min_length = 1

# Any other key (v1.9.0+): an empty table declares it, rules are optional
[fields.status]
enum = ["active", "deprecated"]

[fields.environment]
enum = ["dev", "test", "prod"]   # a list is checked element by element

[fields.team]

[options]
allow_unknown_fields = true      # false: a key with no [fields.*] table is a violation
```

- **No schema file → exit 0** with a short "no schema found" note. Backward compatible: existing pipelines that don't yet have a schema file continue to pass.
- `--format text` (default, color when TTY) / `json` / `github` for CI annotations.
- Exit codes: `0` (no violations), `1` (violations), `2` (schema load error).
- `.txt` files are skipped (no frontmatter concept).
- `pattern` checks the whole value of a string field, or every element of an array field (v1.8.0+), one violation per element that does not match. Like `enum`, so `[fields.tags] pattern = '^[a-z0-9-]+$'` keeps a tag list to one spelling. The regex matches anywhere in the value; anchor it with `^` and `$`.
- **Any key can be named** (v1.9.0+). `[fields.<name>]` accepts any name, and
  an empty table declares the key without checking it — declared is not
  required; `required = true` stays an explicit key. The parser keeps every
  top-level key of the block: a string, a boolean or a number is held as the
  string it prints as (so `environment_declared: false` is checked with
  `enum = ["true", "false"]`; there is no `type = "bool"`), and a list of
  those is held as a list of strings and takes `enum` / `pattern` element by
  element. A mapping, a list holding one, or an explicit `!!binary` satisfies
  `required` and nothing else — any rule that would read the value reports one
  `type_mismatch` naming the shape (`mapping`, `nested sequence`, `binary`).
  A key written with no
  value (`status:`, `~`, `null`) counts as absent for every rule, so
  `required` catches a blank `status:` the way it catches a blank `title:`.
  Only `groove validate` sees these keys; the index, its filters and
  `get_document` are unchanged.
- **`[options] allow_unknown_fields = false`**, or `groove validate --strict`
  (v1.9.0+), reports every key the schema does not name as one
  `undeclared_field` violation — a key with no value included, since the key
  is still there. `title`, `date`, `topic`, `depth` and `tags` are always
  declared. A `frontmatter_unparsed` block has no keys to report.
  See [ADR-0019](decisions/0019-hold-every-frontmatter-key-and-let-the-schema-name-it.md).
- A `.md` whose `---` block does not parse as YAML is reported as a single `frontmatter_unparsed` violation carrying the parser's reason, and the schema is not applied to it (v1.8.0+). A note whose valid YAML lists the tag `frontmatter:unparsed` by hand is checked like any other.
- The `index` and `serve` commands are not affected — validation is opt-in only.

## HTTP transport for multiple simultaneous clients
By default `groove serve` speaks MCP over stdio — one client per server process. To serve multiple clients simultaneously (e.g. several Claude Code sessions or an external script hitting the same index), switch to Streamable HTTP:

```bash
groove serve --kb-path /path/to/knowledge-base --transport http --port 3100
# or, to accept connections from outside this machine: --bind 0.0.0.0:3100 --i-know
```

The server mounts the MCP endpoint at `/mcp` and exposes `/healthz` for probes. `.mcp.json` for an HTTP-capable client:

```json
{
  "mcpServers": {
    "ai-knowledge": {
      "type": "http",
      "url": "http://127.0.0.1:3100/mcp"
    }
  }
}
```

Security notes:
- Default bind is `127.0.0.1:3100` (loopback). **groove has no built-in authentication**, so the bind address is the only access control — use `--bind 0.0.0.0:3100` on trusted networks only. Since v0.17.0 a non-loopback `--bind` is refused unless you add `--i-know`, matching `groove service install`. A non-loopback address coming from `[transport.http].bind` in `groove.toml` is **not** gated — existing service deployments keep working — and it warns at startup only when the Host allow-list is missing or empty (see the next two bullets). Writing an explicit `allowed_hosts` list is taken as a statement of intent, so that combination is silent by design. A socket unit's address is in the same position as `[transport.http].bind`: with `systemd_socket`, the unit owns the address, so a `ListenStream=` naming a non-loopback one is **not** gated either — the acknowledgement covers the CLI flag alone.
- **GrooveSeek validates the `Host` header itself**, loopback-only by default, to prevent DNS rebinding attacks; rmcp's own check is switched off so that one gate answers wherever the check runs ([ADR-0009](decisions/0009-one-dns-rebinding-gate.md)). **Host validation is not authentication** — any peer that can reach the port may send `Host: localhost`. Treat it as a browser-side defence, and restrict reachability at the network layer.
- For LAN / intranet exposure, set `[transport.http].allowed_hosts` in `groove.toml` to your public hostnames / IPs (e.g. `["kb.example.lan", "192.168.1.10"]`). Binding to a non-loopback address with the default loopback-only allow-list means external requests are 403'd by Host validation; groove emits a `tracing::warn` at startup when this misconfiguration is detected. An empty `allowed_hosts = []` disables the check entirely, which combined with a non-loopback bind leaves `/mcp` open to every peer that can reach the port — that combination now warns at startup too.

- **`Origin` validation is on by default**, unlike `allowed_hosts`. The MCP specification states that a Streamable HTTP server *"MUST validate the `Origin` header on all incoming connections to prevent DNS rebinding attacks"*, so omitting `[transport.http].allowed_origins` accepts the loopback origins for the bind port (`http://localhost:PORT`, `http://127.0.0.1:PORT`, `http://[::1]:PORT`) rather than accepting everything. Requests that carry no `Origin` header — every ordinary MCP client, the tray, `curl` — pass regardless, per RFC 6454; the check exists to stop a web page open in your own browser from reaching the port, and it is **not** a second access control. Behind a reverse proxy a browser-based client sends your public origin, so name it explicitly. **Setting the key replaces the default list rather than extending it**, so keep the loopback entries too if browser clients also reach you over loopback: `allowed_origins = ["https://kb.example.com", "http://127.0.0.1:3100", "http://localhost:3100"]`. An empty list disables validation and warns at startup.

- **`Origin` validation covers `/mcp`, and `/ui` searches through `/mcp`.** So this list decides whether the built-in page can search: replace the default with only a public origin and `/ui` is still served but every query it makes is refused. `allowed_hosts` does the same one step earlier — Host validation runs first, so the documented LAN recipe (`allowed_hosts = ["kb.example.lan"]`) refuses the `Host: localhost` a locally opened `/ui` sends. Either key **replaces** its default rather than extending it, so list the exact names and origins you browse with — `allowed_hosts = ["127.0.0.1"]` still refuses a page opened through `localhost`. The server warns at startup when a list has no loopback entry at all, but not when it has one that does not match the address you use; `/ui` reports the host and origin it needs when a search is refused. **One check answers this wherever it runs** — GrooveSeek performs it itself rather than leaving `/mcp` to rmcp, so two surfaces can no longer read the same value two different ways; [ADR-0009](decisions/0009-one-dns-rebinding-gate.md) records the five `Host` spellings on which they used to, and why `/mcp` now refuses them. **What each route compares against still differs**: this key reaches `/mcp` and the admin routes, the admin routes match `Host` against a loopback-only list of their own, and `/healthz` validates `Host` only, and only when `healthz_public = false`. Requests carrying no `Origin` pass wherever the check runs, which is what the page's own status poll and the tray send.
- Concurrent requests queue on the server's locks: every `search` takes the embedder, reranker and database mutexes, and holds the last two for the rest of the pipeline. Measured with eight clients at once (`cargo test -p grooveseek --release --test http_lock_contention -- --ignored`), `search` throughput goes from ~7 to ~9 qps on a 9,800-chunk corpus and from ~12–16 to ~13–20 qps on an 800-chunk one, while latency grows about linearly with the number of clients. The table, and why a lock refactor would buy little while one embedding already uses every core, are in [deployment-topologies.md](deployment-topologies.md#concurrent-clients-measured).

## Web UI and admin API (HTTP transport only)

Running `serve` with `--transport http` mounts two more routes beside `/mcp`
and `/healthz`. Nothing enables them — they exist whenever the HTTP transport
does — and both are **loopback-only**: the middleware rejects any request
whose peer address is not loopback, then checks the `Host` header against the
loopback aliases (`127.0.0.1`, `[::1]`, `localhost`) — plus the bind address, but
only when that is itself loopback. Bind to `0.0.0.0` and `Host: 0.0.0.0` is
rejected too, deliberately: a LAN browser must not reach these routes through
the bind address. A machine elsewhere on the network gets 403 even if you
allow-listed its Host for `/mcp`. `Origin` is checked after the `Host`, against
`[transport.http].allowed_origins`.

Both routes answer with `X-Content-Type-Options: nosniff` and a
`Content-Security-Policy` of `default-src 'none'` plus exactly what the page
uses: its own inline `<script>` and `<style>`, its `data:` favicon, and
same-origin `fetch`. Nothing external loads from `/ui`, and the policy is what
keeps that true.

| Route | What it is |
| --- | --- |
| `/ui` | The operator's view: a status band (version, documents, chunks, model, watcher, uptime, pid) over a search box. It searches by calling **`/mcp`**, which makes the page the smallest working example of an MCP client over Streamable HTTP. |
| `/api/admin/status` | Daemon / indexing / watcher / KB status as JSON. This is what the Windows tray polls every 5 seconds, and what the band above reads. |

> **`/api/search` was removed in v0.27.0.** It accepted 2 of the `search` tool's parameters (17 then, 19 since v1.9.0), so `/mcp` was already the better endpoint for anything outside the process; `/ui` uses `/mcp` now. See [docs/stability.md](stability.md).

```bash
curl http://127.0.0.1:3100/api/admin/status
```

```json
{
  "daemon":   { "version": "0.13.1", "pid": 36400, "uptime_secs": 4210, "started_at": "2026-07-26T09:12:03Z" },
  "indexing": { "active": false, "started_at": null, "progress": null },
  "watcher":  { "active": true, "debounce_ms": 500 },
  "kb":       { "documents": 596, "chunks": 8878, "model": "bge-m3" },
  "config_source": "Cwd",
  "writer":   { "held": true, "role": "serve", "held_since": "2026-07-26T09:12:04+00:00", "reader": false, "reader_notice": null, "watch_error": null, "watcher_stopped": null }
}
```

`writer` (v1.22.0+) is the index's writer lock as this server sees it ([ADR-0031](decisions/0031-one-writer-per-index-by-an-os-lock.md)). A server that writes the index holds it (`held: true`). A server that started while another process held it, or while the lock could not be taken (an I/O error on the lock file), is a reader until it is restarted: `held: false`, `reader: true`, and `reader_notice` carries the same text as the `writer_notice` of its MCP replies. `watch_error` is set while the watcher cannot register a watch, and is kept as it was if the watcher then stops; `watcher_stopped` is set once the watcher has stopped outside shutdown, and that server releases the lock.

> **`kb.path` was removed.** It carried the knowledge base's absolute path, so
> on Windows the payload — and the status band that printed it — read
> `C:\Users\<name>\...`. Nothing consumed it: the tray reads `daemon.pid` and
> `indexing.active`. See [docs/stability.md](stability.md).

`/ui` is what the Windows tray's **Open Web UI** menu item opens, but it is not
Windows-specific. On Linux or macOS, browse to it on the machine running the
daemon, or forward the port:

```bash
ssh -L 3100:127.0.0.1:3100 kb-server.lan   # then open http://127.0.0.1:3100/ui
```

Do **not** map these routes in a reverse proxy: the proxy is itself a loopback
peer and its default `Host` is allow-listed, so proxying `/ui` hands the page to
whoever can reach the proxy. Forward `/mcp` and `/healthz` only.

## Live-sync via file watcher
`groove serve` runs a `notify`-based file watcher by default. Any change under `--kb-path` (create / modify / delete / rename) is detected, debounced, and only the affected file is re-indexed (for a deleted or renamed directory, the documents under it; within a changed document, only the chunks whose embedding input changed are re-embedded — see [behavior.md](behavior.md)). This covers manual editor saves, `git pull`, and external scripts — cases the PostToolUse hook cannot intercept.

- **Default on**. `[watch].enabled = false` in `groove.toml` or `--no-watch` on the command line disables it.
- **Debounce** is 500 ms by default. Tune with `[watch].debounce_ms` or `--debounce-ms`.
- **Not paired with the PostToolUse hook**. The hook's `groove index` is another process, and while this server watches it holds the index's writer lease (v1.22.0+), so the hook exits 3 on every edit. The watcher already covers those edits; drop the hook (see [Keeping the index fresh via PostToolUse hook](#keeping-the-index-fresh-via-posttooluse-hook)). Inside this server, the watcher and MCP `rebuild_index` lock the same `Mutex<Database>` / `Mutex<Embedder>`, so they are serialized at the Rust layer.
- **Extension-aware**. The watcher shares the Parser registry with `rebuild_index`, so only files whose extension is enabled in `[parsers].enabled` are re-indexed; other events are dropped.
- **Resilience**. Errors inside the watcher task are logged to stderr (not silently dropped) and the MCP server keeps running. Local disk is assumed — inotify on WSL / SMB / network shares is not guaranteed.
- **Backpressure (v0.6.0+)**. The bridge from the debouncer to the indexer task uses a bounded 64-batch channel; if the consumer cannot keep up (e.g. embedder is paused), excess batches are dropped with a warn log instead of growing the queue indefinitely. Run `rebuild_index` manually after the burst to recover any missed events.

## Placing a grammar plugin (v1.3.0+)

groove parses source code one definition at a time, but only Rust is compiled into the binary. Every other language is a small library you download and place — that asymmetry, and why it is not a feature flag, is [ADR-0013](decisions/0013-compile-in-one-grammar-and-load-the-rest.md).

1. Find the archive named `groove-grammar-<language>-<target>` for **your groove version** on the [releases page](https://github.com/alphabet-h/grooveseek/releases). The plugin and the binary share an ABI version, so a plugin from a different release may be refused.
2. **Verify its checksum before unpacking.** Every archive is published with a `.sha256` beside it. Loading a library runs its own initialisation before groove can inspect a single symbol, so a substituted or corrupted archive is native code running as you — and no check groove performs afterwards changes that. This step is the one that has to happen before the file is ever opened.

   Run these in the directory you downloaded both files into: a `.sha256` names the archive it belongs to, and the check looks for it by that name. Substitute the target you actually downloaded — the published ones are `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin` and `x86_64-pc-windows-msvc`.

   ```bash
   # Linux
   sha256sum -c groove-grammar-python-x86_64-unknown-linux-gnu.tar.xz.sha256
   ```

   ```bash
   # macOS — no sha256sum in the base system, and Apple Silicon is the only Mac target published
   shasum -a 256 -c groove-grammar-python-aarch64-apple-darwin.tar.xz.sha256
   ```

   ```powershell
   # Windows
   (Get-FileHash groove-grammar-python-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash -eq `
       (Get-Content groove-grammar-python-x86_64-pc-windows-msvc.zip.sha256).Split()[0].ToUpper()
   ```
3. Unpack it and put the library in the grammar directory. The default is `%LOCALAPPDATA%\groove\grammars` on Windows, `~/.local/share/groove/grammars` on Linux, and `~/Library/Application Support/groove/grammars` on macOS. To use a different one, set `grammar_dir` in `groove.toml`, or the `GROOVE_GRAMMAR_DIR` environment variable — which must be an absolute path, because a relative one would resolve against whatever directory the client happened to launch groove from. **Whichever directory you choose, it must sit outside your knowledge base** (v1.6.0+): loading a plugin is executing it, and the knowledge base is not a security boundary, so a directory inside it would hand the choice of what groove runs to anyone who can write a file there. A run that needs a plugin refuses such a directory instead of loading from it — see [ADR-0016](decisions/0016-keep-the-plugin-directory-outside-the-knowledge-base.md).
4. Add the language to `[parsers].enabled`, e.g. `enabled = ["md", "py"]` — in a config groove **trusts**. A `groove.toml` groove merely found beside your project has its `[parsers]` ignored, so the language would never be enabled and the plugin never opened; name the file with `--config` (or keep it next to the binary, or let `groove service install` place it). See [Trusted and untrusted config locations](configuration.md#trusted-and-untrusted-config-locations).
5. **Run `groove index` once by hand before letting a service do it — with the same `--config` you gave in step 4 if the file is one groove would otherwise merely discover.** A registered Windows service discards stdio, so if the plugin is missing or refused, the message saying so goes nowhere and the daemon simply does not work. `groove index` resolves every enabled language before it opens the database or loads a model, so a bad plugin stops it immediately, on your screen, having created nothing. Leaving `--config` off here does not fail loudly — the language is simply not enabled, nothing looks for a plugin, and the run succeeds without ever having checked the one you placed. (`groove doctor` checks an index that already exists; on a fresh setup it answers "No index found" without ever reaching the plugin, so it is not the command for this step.)

Nothing is downloaded automatically and nothing but the enabled languages is opened — a file in that directory belonging to a language you did not enable is never touched. If an enabled language has no usable plugin, the command stops and says which file it wanted and where; it does not fall back to indexing the source as plain text.

**When you replace a plugin, re-index with `groove index --force`.** A rebuilt grammar can cut the same file into different chunks, but indexing skips files whose content has not changed — so a plain re-index leaves those files with chunks the old grammar made and applies the new one only to files you edit afterwards, and the index comes to hold two generations at once. Nothing detects this for you yet: **groove does not currently warn that the plugin has changed**, so the `--force` is on you. The same is true after upgrading groove itself. Changing `[parsers.code].max_chunk_chars` is the one case groove does report: the index records the budget its code chunks were cut at, so a later run configured with a different one prints a warning naming `--force`.

> **A grammar plugin is native code that groove loads into its own process.** Treat one like any other binary you install: take it from the release page for the version you are running, and not from anywhere else. This is also why a `groove.toml` that groove merely *found* — rather than one you named with `--config` — can choose neither the directory nor the language, which is what would open a library from it at all; see [Trusted and untrusted config locations](configuration.md#trusted-and-untrusted-config-locations).

## Working around HuggingFace TLS failures on first download

Some environments (corporate proxies, firewalls with TLS inspection) reject fastembed's native TLS connection to `huggingface.co` with `os error 10054` / "Connection was reset". In that case, pre-download the model via the Python HuggingFace CLI and point `FASTEMBED_CACHE_DIR` at the HF Hub cache:

```bash
# Install once
pip install --user huggingface_hub

# Pre-download BGE-M3 (required ONNX files only)
hf download BAAI/bge-m3 \
    --include 'onnx/*' 'tokenizer*' 'config.json' 'special_tokens_map.json'

# Pre-download BGE-reranker-v2-m3 (for `--reranker bge-v2-m3`)
hf download BAAI/bge-reranker-v2-m3

# Run groove pointing at the HF cache (HF Hub cache layout is compatible with fastembed)
FASTEMBED_CACHE_DIR=~/.cache/huggingface/hub \
    groove index --kb-path ./knowledge-base --model bge-m3 --force
```

## Related

- `docs/mcp-tools.md` — what a connected client can call
- `docs/configuration.md` — the same options as `groove.toml` keys
- `README.md` — install and quick start

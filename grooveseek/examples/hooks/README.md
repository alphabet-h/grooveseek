# groove: Claude Code PostToolUse hook samples

Claude Code's [PostToolUse hook](https://docs.claude.com/en/docs/claude-code/hooks) can
invoke `groove index` after the agent writes, edits, or runs a skill, so the
search index stays in sync with the knowledge base without the user having to
re-run indexing manually.

> **日本語版**: [README.ja.md](./README.ja.md)

## Files

| File | Purpose |
|---|---|
| `settings.snippet.json` | Minimal `hooks` block to copy into your project's `.claude/settings.json` — it is **not** a complete settings file. Rebuilds the index unconditionally after any `Write` / `Edit` / `MultiEdit` / `Skill`. **Its `groove index` names no config; read the note under Tier A before using it with a `groove.toml` that is not beside the binary.** |
| `rebuild-on-edit.sh` | Richer shell hook that inspects the tool payload and only rebuilds when the edited file is under `$KB_PATH`. Recommended when the Claude Code project touches files outside the knowledge base. Requires a Unix-like shell (bash + jq); Windows users should run it from Git Bash or WSL. |

**Notes on the `Skill` matcher**: Claude Code exposes skills via a `Skill` tool at the time of writing (v1.x). If your installed Claude Code version renames or splits this tool, adjust the matcher accordingly — no other part of groove depends on the tool name.

## Tier A — unconditional rebuild (simplest)

Place this in `.claude/settings.json` alongside your other settings:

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

`groove index` uses SHA-256 content-hash diffing, so unchanged files are
skipped. In practice the second and subsequent invocations finish in well
under a second on small KBs. If the binary is not on `PATH`, replace
`groove` with an absolute path.

The `kb_path` is read from `groove.toml` (see [*Config file discovery*](../../../docs/configuration.md#config-file-discovery)
for the full lookup order — typically the project
root or alongside the binary). You can also hard-code it with
`groove index --kb-path /abs/path/to/knowledge-base`.

> **If that `groove.toml` sits in the project rather than beside the binary,
> name it here**: `groove --config /abs/path/to/groove.toml index`. groove
> honours a config it merely discovered only in part, and `[parsers]` is one of
> the keys it resets to the default — Markdown alone
> ([Trusted and untrusted config locations](../../../docs/configuration.md#trusted-and-untrusted-config-locations)).
> That is not just an incomplete rebuild: **`groove index` deletes the documents
> it did not visit**, so a run that collects only `.md` removes every `.txt`,
> PDF, Office document and source file already in the index — and this hook
> fires on the next edit, so it happens without anyone deciding to re-index.
> `settings.snippet.json` is the same minimal form and needs the same change.
> Nothing to add when the config lives beside the binary: groove finds it there
> and trusts it. One that `groove service install` placed is trusted too, but
> `groove index` does not find it by itself, so name that file the same way. Do
> not add `--config` pointing at a file that is not there — that is an error,
> not a fallback.

## Tier B — path-filtered rebuild (script)

Use `rebuild-on-edit.sh` when the project edits files outside the knowledge
base, so the hook stays silent for unrelated edits.

1. Copy `rebuild-on-edit.sh` somewhere on disk (e.g. `~/.local/bin/`) and make
   it executable: `chmod +x rebuild-on-edit.sh`.
2. Set `KB_PATH` to the absolute path of your `knowledge-base/` directory
   (the script aborts early if this is empty).
3. Wire it up via `.claude/settings.json`:

```json
{
  "hooks": {
    "PostToolUse": [
      {
        "matcher": "Write|Edit|MultiEdit|Skill",
        "hooks": [
          {
            "type": "command",
            "command": "KB_PATH=/abs/path/to/knowledge-base /abs/path/to/rebuild-on-edit.sh"
          }
        ]
      }
    ]
  }
}
```

The script reads the hook payload from stdin, extracts the edited file path
(via `jq` if available), and only invokes `groove index` when the edit
targets an indexable file under `$KB_PATH`. `Skill` invocations have no file
path in the payload, so they fall through to an unconditional rebuild (cheap
thanks to diffing).

Which extensions count is `KB_EXTENSIONS`, defaulting to every format a default
build can parse (`md txt pdf docx xlsx pptx rs`, matched case-insensitively so
`Report.PDF` counts too — `py` is left out because it needs a grammar plugin
placed first). **Keep it in line with `[parsers].enabled` in your
`groove.toml`**: naming more formats than you index only costs a no-op
rebuild, but naming fewer means edits to those files never trigger one.

```json
"command": "KB_PATH=/abs/path/to/knowledge-base KB_EXTENSIONS='md txt' /abs/path/to/rebuild-on-edit.sh"
```

### `GROOVE_CONFIG` — set it if `groove.toml` is not beside the binary

`groove index` discovers its config like any other command, and a discovered
config is honoured only in part: `[parsers]` is reset to Markdown alone
([Trusted and untrusted config locations](../../../docs/configuration.md#trusted-and-untrusted-config-locations)).
Here that is not merely incomplete. **`groove index` deletes the documents it
did not visit**, so a rebuild that collects only `.md` removes every `.txt`,
PDF, Office document and source file already in the index — and a hook fires on
the next edit, without anyone deciding to run it.

So name the file when it lives beside the project:

```json
"command": "KB_PATH=/abs/path/to/knowledge-base GROOVE_CONFIG=/abs/path/to/groove.toml /abs/path/to/rebuild-on-edit.sh"
```

Set it for a `groove.toml` that `groove service install` placed, too. That file
is trusted, but `groove index` does not find it by itself: the rebuild would run
with the built-in defaults, and can remove the same documents. Give an absolute
path, not `~`, and quote it if it has a space (the macOS one does). (The server of
such a service picks up every edit itself while its watcher is on, which is the
default. Then drop this hook; see [Notes](#notes).)

Leave it unset when `groove.toml` sits next to the `groove` binary: groove finds
it there and trusts it, so nothing is reset.

The script checks that the file exists and skips the rebuild with a message if
it does not, rather than letting `--config path not found` fail the hook on
every edit.

## Notes

- **Concurrency**: only one groove process writes an index at a time
  (v1.22.0+). A
  `groove serve` whose watcher is on (the default) holds that writer lease
  while its watcher runs, and it already picks up every edit, so **do not pair
  this hook with it**: each `groove index` the hook starts would wait out
  `GROOVE_INDEX_WAIT` seconds on every edit and then exit 3. Drop the hook in
  that setup. Use it beside a server started with `--no-watch`, or with no
  server at all. There, the hook's `groove index` waits up to
  `GROOVE_INDEX_WAIT` seconds (default 30) for another writer -- the server's
  MCP `rebuild_index`, or an overlapping run of this hook. If that writer
  still has the index when the wait runs out, the script exits 3, not 0: the
  edit may not be indexed yet. Its first stderr line says so (Claude Code's
  hook notice shows that line), and groove's own output follows. Run
  `groove index` again or call `rebuild_index` to pick the edit up. If you set
  a `timeout` on the hook, keep `GROOVE_INDEX_WAIT` at half of it or less
  (Claude Code's default for command hooks is 600 s). The hook blocks the tool
  use until the rebuild finishes; for small KBs this is imperceptible.
- **Quality filter**: rebuild respects `[quality_filter]` in
  `groove.toml`. Backfill runs at the start of every `groove index` but is
  idempotent.
- **Skipping rebuilds**: to disable temporarily without removing the hook,
  set `KB_PATH=` (empty) in Tier B, or comment out the entry in Tier A.

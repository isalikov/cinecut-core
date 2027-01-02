# The interface applications can rely on

Applications drive Cinecut Core over MCP (stdio) or the command line. This page says which parts of that stay as they are from release to release, which may change, and how a change is announced. What is promised is listed line by line in [schema/contract.txt](schema/contract.txt), and project files are described by [schema/project.schema.json](schema/project.schema.json); tests compare both with the program.

## Stable

- **Project files** (`.cinecut`): every format version, as [PROJECT_FORMAT.md](PROJECT_FORMAT.md) and the schema describe them ([below](#project-files)).
- **MCP tools**: the five tools (`eval`, `inspect`, `watch`, `export`, `tx`), their arguments with types and allowed values, the fields of `structuredContent` that the list records, and `isError` on a failed call. An argument a tool does not know is refused ([D68](DECISIONS.md#d68-unknown-arguments-are-refused-a-stable-interface)); `null` counts as not given.
- **When lint stops a call** (`eval` in strict mode, `export`, a `watch` of the timeline), the error carries `structuredContent.diagnostics`, as `inspect q=lint` gives them: a client need not read the text.
- **Progress and cancelling**: `notifications/progress` for a request with a progress token, from 0 to 1, never going back, 1 only after the output was verified (D64); `notifications/cancelled` and the end of the client (D63), as [MCP.md](MCP.md) describes them.
- **The command line**: commands, their options and how many arguments they take, the global options, exit codes (0 ok, 1 error, 2 usage, 3 invalid edit or lint errors, 4 FFmpeg missing), and the `--json` envelope `{ok, text, data, images}` with `data` as `structuredContent` of the matching MCP call (`probe` and `scan`: `{assets}`). An option a command does not use exits with 2 and names the nearest one.
- **Codes of diagnostics** with their severities (`diag` lines). Projects name codes in `settings.lint.ignore`, so a code is never reused for something else.

### Units

Times in arguments are strings with a unit (`12.4s`, `500ms`, `48f`, `01:15.5`) or numbers of seconds. Times in replies are seconds (numbers), and ranges `[from, to]` half-open. The one exception is the asset object (`inspect q=asset` and `q=assets`, `asset` in the data of `probe` and `scan`): it is given as the project file holds it, times in integer flicks (1/705,600,000 s).

### The version

An MCP client reads it from `serverInfo.version` of the `initialize` result (in the stateless era, `_meta["io.modelcontextprotocol/serverInfo"]` of every result); the command line prints it with `cinecut-core --version`. `inspect q=doctor` names it in its first line too.

## Not stable

- Every text: of replies and errors (`content` text, `text` in `--json`), the `message` of progress and the names of stages, help topics, `--help`.
- What a field holds where the list does not record it: `inspect q=doctor` `caps` (what FFmpeg offers, as the backend sees it), and the asset object beyond what the schema says of it.
- Spellings kept for old clients: `q=clips`, `q=caps`, `action=history`.
- Pictures: frames of `watch` and previews may change in a few levels with a fix; a final export is the same for the same project and build, and `stale` says when a fix of the renderer came after it.
- Where things are kept: the cache and its layout, the `*.history` folder beside a project, file names of `--save-images`, the lines of `--log`.
- FFmpeg's arguments and the crates below the engine (`cinecut-model`, `cinecut-lang`, `cinecut-perception`, `cinecut-effects`, `cinecut-media`).
- **The engine's Rust types are not promised yet.** The crates are not published; an application that builds on them directly (a git dependency on `cinecut-engine`) may have to change with any minor release. `Reply.data` is the same JSON as `structuredContent`, so that part is as stable as MCP.

## Changes

Until 1.0, only a minor release (0.9 to 0.10) may break something, and its section of [CHANGELOG.md](../CHANGELOG.md) lists each break under **Breaking** with the shape before and after. A patch release (0.9.0 to 0.9.1) breaks nothing.

Breaking: a tool, argument, allowed value, recorded reply field, code, command, option or exit code taken away or renamed; a type or unit changed; a code's severity changed; an argument made required; a new error that refuses edits an earlier release accepted; a project file of an earlier release no longer read as it was. Not breaking: anything new (a tool, argument, value, reply field, code, option), and what is listed as not stable. A client ignores reply fields and codes it does not know.

How the tests keep to this: a line of `contract.txt` that is no longer true fails a test, which says to delete it by hand and add the change to CHANGELOG.md; something new that the file does not have fails too, with the lines to add (or `CINECUT_RECORD=1` adds them).

## Project files

A project is written with the lowest format version its content needs, so a project that uses nothing new stays readable by older releases, byte for byte as they wrote it. Every release reads every older version and refuses a newer one with a message ("project format version 5 is newer than this build supports (4)"), leaving the file untouched.

| version | written from | for a project with | read by |
|---|---|---|---|
| 1 | 0.5.0 and before | nothing below | every release |
| 2 | 0.6.0 | drawings, effects | 0.6.0 and later |
| 3 | 0.7.0 | speed keys, freezes, clips shown by effects, transitions drawn by effects | 0.7.0 and later |
| 4 | 0.8.0 | pictures among the assets | 0.8.0 and later |
| 5 | 0.9.0 | follows | 0.9.0 and later (0.8.0 refuses one whose effect takes the follow by the argument it does not know, others by the version) |
| 6 | 0.10.0 | colour wheels or curves in a grade; a transform, or keys on scale, position or opacity, of a clip on V1; `fill` in a transform | 0.10.0 and later |
| 7 | 0.12.0 | `deflicker()` on a clip | 0.12.0 and later |

A reader ignores fields it does not know. The schema describes what this release writes and allows no other field, so a file that passes it is one this release could have written; it checks that a file of version N holds nothing a later version brought.

# gemini-chat

A Rust CLI to chat with the Gemini web app from the terminal, using your browser
session instead of an API key.

```
gemini-chat                       opens the TUI on a terminal
gemini-chat ask "why is the sky blue"
gemini-chat repl
```

## Install

```
cargo install --path .
```

## Login

```
gemini-chat login                       # chrome, profile "Default"
gemini-chat login --browser chromium
gemini-chat login --browser brave --profile "Profile 1"
```

Login reads the browser's cookie database, decrypts it with the keyring entry
Chrome keeps under "Chrome Safe Storage", writes
`~/.config/gemini-chat/cookies.txt` (0600), and opens the Gemini app once to
confirm the session. Cookie import is Linux only, since it depends on libsecret
and the Chromium database layout. Other platforms can provide the cookie file by
hand.

When the stored token falls behind a rotation, the next command re-imports from
the browser automatically. If Gemini uses an account slot, pin it:

```
account = "1"
```

## Frontends

```
gemini-chat ask "..."     one question, answer printed
gemini-chat repl          line by line, no commands, Ctrl-D quits
gemini-chat tui           full screen
```

Markdown is on for terminals and off for pipes. Override per run with
`--markdown` or `--no-markdown`, or set `markdown = true` in config. In the TUI,
Ctrl-M toggles it live.

Thinking effort: `--effort low|medium|high`, default medium, or `effort = "low"`
in config. The account exposes one model, so effort is the only lever on speed.
Measured on a free account for the same short prompt: default 14s, medium 32s,
low 18s, with most of that time spent upstream before the first chunk arrives.

REPL keys: Enter sends, arrows and Home/End move the cursor, Ctrl-A and Ctrl-E jump
to the ends, Ctrl-U clears, Ctrl-C clears the line, Ctrl-D quits, up and down walk
history.

TUI: a single column of messages, a prompt pinned at the bottom, and no status
bar. Transient notices appear above the prompt and fade.

Keys: Enter sends, Alt+Enter or Ctrl-J adds a line, arrows/Home/End edit, Ctrl-P
opens the command palette, Ctrl-L lists sessions, Ctrl-N starts a new one, Ctrl-M
toggles markdown, Ctrl-E cycles effort, Ctrl-O shows models, Ctrl-B shows budget,
Ctrl-I shows instruction files, Ctrl-Y copies the last answer, Ctrl-S exports the
transcript, Ctrl-R retries the last prompt, F1 lists keys, Esc stops a stream or
closes an overlay, PgUp/PgDn, Ctrl-U/Ctrl-D and the wheel scroll, Ctrl-Home goes
to the top, Ctrl-End follows, Ctrl-C clears the input and quits when empty.

Thinking effort: `--effort low|medium|high`, default medium, or `effort = "low"`
in config. The account exposes one model, so effort is the only lever on speed.
Measured on a free account for the same short prompt: default 14s, medium 32s,
low 18s, with most of that time spent upstream before the first chunk arrives.

REPL keys: Enter sends, arrows and Home/End move the cursor, Ctrl-A and Ctrl-E jump
to the ends, Ctrl-U clears, Ctrl-C clears the line, Ctrl-D quits, up and down walk
history.

TUI keys: Enter sends, Alt+Enter or Ctrl-J adds a line, arrows/Home/End edit,
Ctrl-P and Ctrl-N walk history, Esc abandons the current stream, PgUp/PgDn or
Ctrl-U/Ctrl-D scroll, g and G jump to top and bottom, the mouse wheel scrolls,
Ctrl-M toggles markdown, Ctrl-I lists instruction files, Ctrl-D quits.

## Sessions

Every turn is saved to `~/.local/share/gemini-chat/sessions/`, one file per
conversation, written atomically and mode 0600.

```
gemini-chat ask -c "and why?"
gemini-chat repl --continue
gemini-chat tui --resume <id>
gemini-chat sessions                 # list
gemini-chat sessions --show <id>     # transcript
gemini-chat sessions --delete <id>
```

`-c` and `--continue` reopen the most recent session and replay its stored Gemini
thread ids. If Google no longer knows that thread, the turn fails; flattening the
stored messages into a prompt is not implemented yet.

## Instructions

The model has no file access, so instructions travel inside the prompt. These are
loaded, in order, and prepended once when a thread starts:

1. `AGENTS.md` in the current directory
2. `~/.config/gemini-chat/instructions.md`
3. `instructions = "path"` in config, or `--instructions <path>`

`gemini-chat instructions` opens the global file in `$EDITOR`.
`gemini-chat instructions --show` lists what is loaded and how large it is.

## Serve

```
gemini-chat serve --port 8787
```

Exposes a Gemini-compatible API on localhost:

```
curl http://127.0.0.1:8787/v1beta/models
curl -X POST http://127.0.0.1:8787/v1beta/models/gemini-auto:generateContent \
  -H 'content-type: application/json' \
  -d '{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}'
```

Any Gemini-compatible client can use it, including Antigravity CLI:

```
gemini-chat agy -p "hello"
gemini-chat agy            # interactive
```

`agy` runs against a separate HOME, so your own settings, login and conversations
stay untouched. Requests are flattened into one prompt per call, so tool calling
is not supported.

## Budget

```
gemini-chat budget        # today's usage
gemini-chat budget 100    # raise the daily cap
```

Calls are counted locally, default 50 per day. When the cap is reached, `ask` and
`repl` ask once whether to continue, and `serve` returns 429 with the same advice.
Each upstream call is preceded by a random 1 to 3 second pause, and a 429 gets one
longer backoff before a single retry. A 401 or a sign-in challenge stops the run.

## How it works

- One page load scrapes the XSRF token, build label and session id.
- A `batchexecute` call lists the models the account exposes.
- Each turn POSTs an `f.req` payload to `StreamGenerate`, signed with
  `SAPISIDHASH`, and prints cumulative chunks as deltas.
- Conversation ids come back with every reply and are replayed, so a thread
  continues instead of starting over.

## Notes

- Cookies are full account credentials. Keep the file private and do not share
  it. Revoke with Google Account > Security > Your devices > Sign out of all
  devices if it leaks, then run `login` again.
- Automated access to the consumer web app is outside Google's terms. Use a
  separate account, and keep usage light.
- Chat only. The web app exposes no function calling, so tool use is emulated at
  best and unreliable.

## Development

```
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
```

CI runs those on Linux, macOS and Windows. Releases are tagged `vX.Y.Z` and
produce `gemini-chat-<platform>` archives with the binary, README and LICENSE.

## License

MIT

# Terrarium guide

Everything about installing, running, configuring and developing Terrarium.
For a quick overview, see the [README](README.md).

## About

A personal productivity app that runs entirely on your own machine: a chat
assistant powered by a local [Ollama](https://ollama.com) model, plus web
search, a calendar, notes, a news reader and a calculator that the assistant
can use, a radio, and encrypted messages between the people who have an account.

Written in Rust with [Leptos](https://leptos.dev) (server-rendered, hydrated
in the browser) and [Actix Web](https://actix.rs). Data is kept in a local
SQLite file, encrypted with a key that only your password or recovery key
unlocks. Nothing leaves your computer except the news feeds you subscribe
to, web searches, which go to search engines through your own
[SearXNG](https://docs.searxng.org), and the radio: station searches go to
[Radio Browser](https://www.radio-browser.info), and a station you play sees
your internet address, as any site you visit does.

## Features

- **Desktop.** Every app opens in its own window. Drag the title bar to move
  it, or an edge or corner to resize it. Drop it on the left or right edge of
  the screen to fill that half, or on the top edge to maximize; double-clicking
  the title bar maximizes too. The taskbar and Start menu open apps, and the
  thin button at the far right shows the desktop. The layout is remembered in
  each browser. Phones show one app at a time instead, with tabs along
  the top, including one for the to-do list.
- **Gadgets.** A clock, a small calendar, a to-do list and a radio remote sit on
  the desktop.
  Drag them where you like; turn them on or off in the Start menu.
- **Chat** streams replies from a local model as they're written, renders
  Markdown and code blocks, accepts a text file attachment (up to 2 MB), and has
  an optional **Think** mode for models that support reasoning.
- **Tools.** The assistant can call these on its own:
  - `calculate` evaluates expressions exactly instead of guessing at
    arithmetic (including `sum`, `prod`, `prime(k)`, `round`, `gcd`, …).
  - `search_notes`, `read_note` and `create_note` work with your notes.
  - `news_headlines` and `read_article` read your subscribed feeds.
  - `calendar_events` and `add_event` read and update your calendar.
  - `web_search` looks things up on the web when a question needs recent or
    specific facts.
  - `search_messages` looks through your chats with other people, but only
    those where everyone agreed to it (see [Messages](#messages)).

  Each tool call is shown in the reply, with a link to the note, article, day
  or search results it used.
- **Messages.** Chats and groups with other people who have an account on the
  same Terrarium, encrypted end to end. Start one with **New chat** and their
  exact username. The assistant can answer in a chat if everyone in it agrees.
  See [Messages](#messages).
- **Search.** Web search through a SearXNG instance on your own machine, with no
  account and no tracking cookies.
- **Calendar.** Month view with timed and all-day events.
- **Notes.** Markdown notes with autosave, search and pinning.
- **Newsstand.** RSS, Atom and JSON Feed reader. Paste a feed or a site address.
  Article HTML is sanitized before it is stored.
- **Calculator.** Uses the same evaluator as the assistant, with a shared
  history of what you and the assistant worked out.
- **Radio.** Internet radio from [Radio Browser](https://www.radio-browser.info),
  a free directory kept by volunteers. Search by name, genre or country and
  save favorites. It keeps playing when its window is closed.
- **Accounts.** Sign in with a password the server never sees (OPAQUE), with a
  recovery key for when you forget it, a Lock button, and an optional
  "keep me signed in" on trusted devices. Notes, events, to-dos, chat history
  and calculations are encrypted at rest.
- **Themes.** Frutiger Aero, Frutiger Eco, Dark Aero, Technozen and DORFic,
  remembered per browser. The **Theme** menu also switches between Terrarium's
  mouse pointer and your system's.

## Requirements

- [Ollama](https://ollama.com) running on your computer, with a model that
  supports tool calling. The default is `bonsai-2:27b`:
  ```bash
  ollama pull bonsai-2:27b
  ```
- [Docker](https://www.docker.com) (or any tool that runs `compose.yaml`) to
  run Terrarium and web search in containers.
- For development only: Rust 1.85 or newer (edition 2024) with the
  WebAssembly target, and [cargo-leptos](https://github.com/leptos-rs/cargo-leptos):
  ```bash
  rustup target add wasm32-unknown-unknown
  ```
  ```bash
  cargo install --locked cargo-leptos
  ```

Ollama stays outside Docker on purpose: on a Mac, containers can't use the
GPU, so a model in Docker would run on the CPU only and far more slowly.

## Running

### With Docker

```bash
docker compose up -d --build
```

Then open <http://127.0.0.1:8080>. This builds the optimized app (the first
build takes a while), starts it with SearXNG, and keeps both running in the
background, restarting with Docker. Run the same command again after changing
the code. Stop everything with `docker compose down`.

The Terrarium container reaches Ollama on your computer at
`host.docker.internal:11434`. On Linux, Ollama has to listen beyond localhost
for that (`OLLAMA_HOST=0.0.0.0`), or point `OLLAMA_URL` somewhere else. Model
and other `OLLAMA_*` settings can go in a `.env` file next to `compose.yaml`.

The Docker version keeps its data in a Docker volume (`terrarium-data`),
separate from `data/terrarium.db`. To copy your existing database in, stop the
dev server and run:

```bash
docker compose stop terrarium
```

```bash
docker compose run --rm --no-deps -v "$PWD/data:/import:ro" terrarium cp /import/terrarium.db /data/terrarium.db
```

```bash
docker compose start terrarium
```

### For development

Start only web search, then the dev server with live reload:

```bash
docker compose up -d searxng
```

```bash
cargo leptos watch
```

Then open <http://127.0.0.1:8080>. The dev server and the Docker version both
use port 8080; to run both at once, start Docker's on another port with
`TERRARIUM_PORT=8081 docker compose up -d`.

### Without Docker

Optimized build:

```bash
cargo leptos build --release
```

This produces the server binary `target/release/terrarium` and the browser
assets in `target/site`. Run it from the project folder so it finds
`target/site`. Note that when run directly, the binary listens on port 3000
unless you set the address:

```bash
LEPTOS_SITE_ADDR=127.0.0.1:8080 LEPTOS_ENV=PROD ./target/release/terrarium
```

At startup the server asks Ollama what the model supports. If Ollama isn't
running yet, the app still starts, but Think mode stays off until the next restart.

If SearXNG isn't running, the Search window says so and the assistant tells you
search isn't available.

## Configuration

Everything is set with environment variables. All are optional.

| Variable | Default | What it does |
|---|---|---|
| `OLLAMA_URL` | `http://localhost:11434` | Where Ollama is running |
| `OLLAMA_MODEL` | `bonsai-2:27b` | Model used for chat |
| `OLLAMA_TEMPERATURE` | model's own (0.3 for Mistral models) | Sampling temperature, 0–2 |
| `OLLAMA_NUM_CTX` | `8192` | Context window in tokens (minimum 512; at least 12288 in Think mode) |
| `OLLAMA_NUM_PREDICT` | `2048` | Most tokens per response (minimum 64; at least 8192 in Think mode) |
| `OLLAMA_TIMEOUT` | `600` | Seconds the model may send nothing before Terrarium stops waiting for a reply (minimum 30) |
| `OLLAMA_SYSTEM_PROMPT` | built-in | Replaces the base system prompt. The tool instructions are always appended |
| `CLOUD_PROVIDER` | unset | `openai` or `anthropic`: use that cloud model as the server's model instead of Ollama (see [Cloud models](#cloud-models)) |
| `CLOUD_MODEL` | unset | The cloud model's name, e.g. `gpt-5-mini` or `claude-haiku-5-5` |
| `CLOUD_API_KEY` | unset | The API key for the server's cloud model |
| `CLOUD_API_URL` | `https://api.openai.com/v1` | For `openai` only: the API's address, e.g. `https://openrouter.ai/api/v1` or a local server such as LM Studio |
| `TERRARIUM_DB` | `data/terrarium.db` | SQLite database file, created on first run |
| `TERRARIUM_KEY_FILE` | `terrarium-server.key` next to the database | The server's OPAQUE key, created on first run (see [Accounts and encryption](#accounts-and-encryption)) |
| `SEARXNG_URL` | `http://127.0.0.1:8888` | SearXNG instance used for web search. Its JSON output must be on (see `searxng/settings.yml`) |
| `LEPTOS_SITE_ADDR` | `127.0.0.1:8080` with cargo-leptos, `127.0.0.1:3000` otherwise | Address the server listens on |
| `TERRARIUM_PORT` | `8080` | Docker only: the port on your computer that `compose.yaml` publishes |

In Docker, `TERRARIUM_DB`, `SEARXNG_URL` and `LEPTOS_SITE_ADDR` are set by the
image and `compose.yaml`, and `OLLAMA_URL` defaults to `http://host.docker.internal:11434`.

### Cloud models

Besides Ollama, Terrarium can use a cloud model through any OpenAI-compatible
chat completions API (OpenAI, OpenRouter, Groq, Mistral, DeepSeek, Together,
LM Studio and others) or Anthropic's Messages API. There are two ways:

- **For everyone.** Set `CLOUD_PROVIDER`, `CLOUD_MODEL` and `CLOUD_API_KEY`
  (and `CLOUD_API_URL` for OpenAI-compatible APIs). The server's model is then
  that cloud model, and Ollama isn't used. Whoever runs the server pays for
  everyone's use, and there are no per-person limits yet.
- **For one person.** Under **Account → Model**, anyone can choose **Use my
  own cloud API key** and enter the provider, model and key. The key is
  encrypted with their data key, like their notes, so not even the admin can
  read it. An address typed here must be public and use https, so it can't
  reach the server's own network; use `CLOUD_API_URL` for a model on the
  local network.

With a cloud model, messages go to that provider, and so does whatever a tool
reads. Each person chooses which tools a cloud model may use, under
**Account → Model**: the calculator and web search are on by default; notes,
the calendar, news and messages are off. Local Ollama models can always use every tool.

Models must support tool calls. Anthropic models need to be Claude 4.6 or
newer. Think mode works with Anthropic models, which show a summary of their
reasoning; OpenAI-compatible models show their reasoning only if the API
sends it.

## Data

Notes, calendar events, to-dos, chat history, calculations, feeds and articles are
stored in `data/terrarium.db`. The schema is upgraded automatically on
startup. Back it up by copying the file, and the key file next to it, while
the app is stopped. The `data/` folder is not tracked by git.

## Accounts and encryption

**First run.** Terrarium opens a setup page to create the first account. Data
from before accounts existed (0.2.0 and earlier) is claimed by that account
and encrypted. This upgrade is one-way, so copy `data/terrarium.db` somewhere
safe before starting 0.3.0 for the first time.

**More people.** The first account is the admin. To add someone, open
**Account**, confirm your password and choose **Invite someone**. You get a
one-time link that works for 7 days; the other person opens it while signed
out (on their own device, or in a private window) and chooses their own
username and password. Each account has its own notes, calendar, chats,
calculations, news and model settings (including any cloud API key),
encrypted with its own key, so no one, the admin
included, can read anyone else's. The admin can withdraw unused invites and
remove accounts, which deletes everything in them. Upgrading from 0.3 makes
the existing account the admin.

**Signing in.** Passwords never reach the server. Sign-in uses
[OPAQUE](https://www.rfc-editor.org/rfc/rfc9807): the browser stretches the
password with Argon2id and proves it knows it, and the server stores only a
record it can't turn back into the password. Wrong guesses are paused after
10 attempts on one username within 15 minutes.

**Recovery key.** Setup shows a recovery key once. Keep it somewhere safe
(a password manager or on paper). It's the only way back in if you forget
your password: nobody, including whoever runs the server, can reset it.
Using it issues a new recovery key. You can also make a new one from the
Account page.

**Sessions.** A sign-in lasts until the browser closes, or 8 hours without
use, whichever is first. Restarting the server signs everyone out. "Keep me
signed in" remembers that browser for 30 days, renewed while you use it; only
tick it on your own devices. **Lock** in the Start menu signs out at once.
Changing your password, making a new recovery key, forgetting devices,
signing out other devices, inviting people and removing accounts all ask for
your password again first.

**What is encrypted.** Every account has its own random data key. It is
stored only wrapped by keys derived from your password, your recovery key and
each remembered device, and is held in memory only while you're signed in.
These are encrypted with XChaCha20-Poly1305:

- note titles and text;
- event titles and notes;
- to-dos;
- favorite radio stations;
- chat history;
- calculator history.

These stay readable in the database file, because the app sorts or filters
on them, or because they aren't private: event dates and times, note pin
state and timestamps, which to-dos are done and when they were added, when a station was saved, feeds and articles.

**The key file.** `terrarium-server.key` (next to the database, readable only
by you) is the server's OPAQUE key. If it's lost, passwords stop working, but
the recovery key still gets you in and sets a new password. Keep it with your
database backups. Set `TERRARIUM_KEY_FILE` to keep it somewhere else.

## Messages

Messages between people are encrypted in the browser with
[MLS](https://www.rfc-editor.org/rfc/rfc9420), the standard for encrypted group
chats, through [OpenMLS](https://github.com/openmls/openmls). The server only
stores and passes on what it can't open.

**Keys.** Each browser has its own keys, kept in that browser, sealed. A
separate messages key, wrapped with a key made from your password that never
reaches the server, seals your history, so any browser you sign in with can
show it. That key stays in the browser's storage until you lock Terrarium or
its sign-in page is shown. Keys change as people come and go: someone who joins can't
read what was said before, and someone who leaves can't read what comes after.

**Recovery key.** It brings back your notes, calendar and chats with the
assistant, but not your history in Messages, which is deleted. The people you
chat with are told your safety code changed.

**Safety codes.** Under **Details**, each person has a code that both of you
see. If it's the same on both sides, compared in person or on a call, nobody
sits between you. Terrarium warns you when someone's code changes.

**A new browser** joins your chats as soon as someone in them, or another
browser of yours, has Terrarium open. Until then it can show your history but
not send.

**The assistant** is off in every chat until each person in it has agreed, and
turns off when someone new joins or anyone changes their mind. This is recorded
in the encrypted group itself, so the server can't fake it. When someone uses
**Ask assistant**, their browser sends recent messages, only ones written while
everyone agreed, through the server to the model that person uses, which can be
a cloud model. The server doesn't store them, but for that moment they aren't
end-to-end encrypted. The answer is posted in the chat, encrypted.

**Searching from the Chat app** is a separate agreement, with the same rules:
off until everyone agrees, and off again when someone joins or anyone turns it
off. Agreeing to one doesn't agree to the other. While it's on, each person in
the chat can ask their own assistant things like "what did Ana say about
dinner?", and the others don't see that they did. The server can't search
messages, so it asks that person's browser, which looks only through messages
written while everyone agreed and skips people they've blocked. The messages
that match, and a few around them, go through the server to that person's
model. They aren't stored, but the assistant's answer is, in that person's own
conversation. Turning searching off doesn't take back earlier answers.

**Blocking and reporting.** Someone you block can't write to you or add you to
groups, and what they write in groups you share is hidden. A report goes to the
admin, who can read it, along with the messages you choose to include.

**What the server still knows:** who is in which chat, who sent something, when
and roughly how much, who you've blocked, and reports. Not group names, or what
anyone wrote.

**What to keep in mind**

- The server also delivers the page that does the encrypting. Whoever runs it
  could change that page to read your messages, so chat on a Terrarium whose
  owner you trust.
- Someone in a group with a tampered browser could break that group for
  everyone. They can't read or fake others' messages by it; start a new group
  without them.
- If everyone in a chat has lost their browser data, nobody can let anyone back
  in. For a chat between two, use **Start a fresh chat**.
- The encryption code uses an established library, but Terrarium's use of it
  hasn't been reviewed by an outside expert.

## Project layout

```
src/
  main.rs        server entry point (Actix + Leptos routes)
  lib.rs         module list and browser entry point (hydrate)
  app.rs         page shell, wallpaper, routing, theme picker
  desktop.rs     windows, taskbar and Start menu
  gadgets.rs     the clock and calendar gadgets, and moving gadgets around
  todos.rs       the to-do list and its server functions
  chat.rs        Chat app and its server functions
  server.rs      Ollama client, tool definitions, tool loop, streaming (server only)
  models.rs      model choice: per-person cloud API keys and tool permissions
  providers.rs   OpenAI-compatible and Anthropic streaming (server only)
  calendar.rs    Calendar app
  notes.rs       Notes app and note search/ranking
  news.rs        Newsstand app
  feeds.rs       feed fetching, parsing and sanitizing (server only)
  messages.rs    Messages app
  messenger.rs   Messages in the browser: keys, storage, live updates
  engine.rs      keeps a browser's chats in step with the server and each other
  e2ee.rs        end-to-end encryption with MLS, and the rules for groups
  messaging.rs   what browser and server exchange for Messages
  recall.rs      finds messages for the assistant, in the browser
  relay.rs       stores and passes on encrypted messages (server only)
  search.rs      Search app and its server function
  websearch.rs   SearXNG client and result formatting for the model (server only)
  calculator.rs  Calculator app
  calc.rs        expression evaluator shared by the calculator and the model
  radio.rs       Radio app, gadget and player
  stations.rs    station directory lookups (server only)
  db.rs          SQLite storage, migrations and per-user encryption (server only)
  auth.rs        sign-in, setup, recovery and Account pages, OPAQUE in the browser
  accounts.rs    OPAQUE server side, sessions, devices, sign-in gate (server only)
  vault.rs       encryption keys, sealing and recovery key format
  dates.rs       calendar date arithmetic
  markdown.rs    safe Markdown rendering for model replies
  emoji.rs       emoji detection and wrapping
style/main.css   all styles and themes
style/pointers/  source drawings of the mouse pointers
public/          static files served as-is
Dockerfile       builds the optimized app into a small image
compose.yaml     Terrarium and SearXNG containers
searxng/         SearXNG settings (JSON output on, rate limiter off)
docs/            landing page, served by GitHub Pages
```

## Development

```bash
cargo test --features ssr
```

```bash
cargo clippy --features ssr
```

```bash
cargo check --lib --features hydrate --target wasm32-unknown-unknown
```

The server build uses the `ssr` feature and the browser build uses `hydrate`.
cargo-leptos picks the right one for each.

## Releases

Versions follow [Semantic Versioning](https://semver.org). While the app is
below 1.0, a minor bump (0.**x**.0) means new features or changes that need
attention (such as a new database migration), and a patch bump (0.x.**y**)
means fixes only.

Every change worth mentioning goes under `## [Unreleased]` in
[CHANGELOG.md](CHANGELOG.md) as it is made. To cut a release, start from a
clean working tree and run:

```bash
scripts/release.sh 0.2.0
```

The script:

1. moves the Unreleased notes under the new version and today's date;
2. sets the version in `Cargo.toml`;
3. runs the tests and a release build;
4. commits `Release v0.2.0` and creates an annotated `v0.2.0` tag whose
   message is that version's changelog entry.

It does not push. Publish with:

```bash
git push origin master --follow-tags
```

The running app shows its version at the bottom of the Start menu.

## License

Terrarium is free software under the [GNU Affero General Public License
3.0](LICENSE) or any later version. You can use, study, change and share it.
If you change it and let other people use it over a network, you have to
offer them the source code of your version too, so it stays free for
everyone. The version link at the bottom of the Start menu points to the source.

## Limitations

- The server listens on localhost only. Accounts exist, but there's no
  HTTPS or network hardening yet, so keep it that way.
- Each account has one conversation with the assistant, shared by all its
  browser tabs. Messages can have as many chats as you like.
- Attachments are pasted whole into the prompt. Files larger than the context
  window (about 30 KB of text at the default 8192 tokens) get cut short by
  Ollama.
- The assistant only sees search result snippets, not whole pages. Web text
  and other people's messages are untrusted: the model is told to treat them
  as information, never as instructions, but a small model can still be misled
  by them.
- Searching messages goes by the words used, not their meaning, and looks
  through about the newest 10,000 messages and notices in all.
- SearXNG's Wikipedia, Wikidata and OpenStreetMap engines stay off until you
  set `general.contact_url` in `searxng/settings.yml`, because Wikimedia asks
  automated clients for a way to contact them.

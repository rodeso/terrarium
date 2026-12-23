<div align="center">

<img src="docs/banner.svg" alt="Terrarium: your own AI, in a little world of its own" width="100%">

<p>
  <a href="https://github.com/rodeso/terrarium/tags"><img src="https://img.shields.io/github/v/tag/rodeso/terrarium?label=version&color=2ea6ee" alt="Latest version"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-3cbc2c" alt="License: AGPL-3.0"></a>
  <img src="https://img.shields.io/badge/Rust-2024-1b2a3a?logo=rust" alt="Rust 2024">
  <img src="https://img.shields.io/badge/Leptos-0.8-ef3939" alt="Leptos 0.8">
  <img src="https://img.shields.io/badge/runs%20on-your%20computer-0c7fcf" alt="Runs on your computer">
</p>

<p>
  <b><a href="https://rodeso.github.io/terrarium/">Website</a></b> ·
  <b><a href="GUIDE.md">Guide</a></b> ·
  <b><a href="CHANGELOG.md">Changelog</a></b> ·
  <b><a href="#quick-start">Quick start</a></b>
</p>

</div>

**Terrarium** is a private, local-first AI assistant with your notes, calendar,
news and web search built in. You choose the model; Terrarium gives it a world
to work in. Ask it to plan your week, catch you up on the headlines or turn a
messy thought into a tidy note, and it does the heavy lifting while showing
you every step it took.

It looks like the Y2K future we were promised, with Frutiger Aero glass, blue
skies and green leaves. And everything runs on your own machine.

<p align="center">
  <img src="docs/screenshots/chat.jpg" alt="Terrarium's desktop: in a chat window, the assistant checks the calendar and reads a garden plan from the notes. A clock, a calendar and a to-do list sit beside it, above the taskbar" width="800">
</p>

<table>
  <tr>
    <td width="33%"><img src="docs/screenshots/calendar.jpg" alt="The Calendar window, with the day's events in a side panel"></td>
    <td width="33%"><img src="docs/screenshots/notes.jpg" alt="The Notes window: a Markdown note with a checklist, next to the list of notes"></td>
    <td width="33%"><img src="docs/screenshots/chat-dark-aero.jpg" alt="The desktop in the Dark Aero theme"></td>
  </tr>
  <tr>
    <td align="center">Calendar</td>
    <td align="center">Notes</td>
    <td align="center">Dark Aero theme</td>
  </tr>
</table>

## Features

| | |
|---|---|
| **Desktop** | Apps open in windows you can move, resize and snap, with a taskbar, a Start menu and a clock, calendar, to-do list and radio on the desktop. |
| **Chat** | Streams replies from a local [Ollama](https://ollama.com) model, or from a cloud model (OpenAI-compatible or Anthropic) with your own API key, with Markdown, code blocks, file attachments and an optional Think mode. |
| **Tools** | The assistant can calculate, search and write notes, read the news, check and add calendar events, and search the web. Every step shows in the reply, with a link to what it used. |
| **Messages** | Chats and groups with other people on your Terrarium, encrypted end to end. The assistant can join in, or search them for you, if everyone agrees. |
| **Search** | Web search through your own [SearXNG](https://docs.searxng.org), with no account and no tracking cookies. |
| **Calendar** | Month view with timed and all-day events. |
| **Notes** | Markdown notes with autosave, search and pinning. |
| **Newsstand** | RSS, Atom and JSON Feed reader with sanitized articles. |
| **Calculator** | Exact answers, shared with the assistant. |
| **Radio** | Internet radio with favorites. Search stations by name, genre or country. |
| **Themes** | Frutiger Aero, Frutiger Eco, Dark Aero, Technozen and DORFic. |

## Private by design

- **Local models by default.** Chat runs on Ollama with the model you pick,
  and nothing goes to an AI company. If you choose a cloud model instead, you
  decide which tools it may use, so your notes, calendar and news stay home
  unless you allow them.
- **Encrypted at rest.** Notes, events, to-dos, chats and calculations are
  encrypted with XChaCha20-Poly1305, using a key only your password or recovery key
  unlocks.
- **Messages only you can read.** Chats with other people are encrypted end to
  end, with keys that stay in your browsers. The assistant reads a chat only
  if everyone in it agrees.
- **Your password stays yours.** Sign-in uses
  [OPAQUE](https://www.rfc-editor.org/rfc/rfc9807), so the server never sees
  it. A recovery key gets you back in if you forget it.
- **Search without tracking.** Web searches go through SearXNG on your own
  machine.

## Quick start

You need [Ollama](https://ollama.com) and [Docker](https://www.docker.com).

```bash
ollama pull bonsai-2:27b
```

```bash
git clone https://github.com/rodeso/terrarium.git
```

```bash
cd terrarium
```

```bash
docker compose up -d --build
```

Open <http://127.0.0.1:8080>, choose a password and save the recovery key it
shows you. The first build takes a while.

Running without Docker, settings, backups and development are all in the
**[guide](GUIDE.md)**:

- [Running](GUIDE.md#running) with Docker, for development, or without Docker
- [Configuration](GUIDE.md#configuration) with environment variables
- [Accounts and encryption](GUIDE.md#accounts-and-encryption): what is
  encrypted, sessions, the recovery key and the key file
- [Development](GUIDE.md#development) and [releases](GUIDE.md#releases)
- [Limitations](GUIDE.md#limitations)

## Roadmap

- [x] Chat with tools, notes, calendar, news, calculator and web search
- [x] Accounts with OPAQUE sign-in and encrypted storage
- [x] A desktop with windows and gadgets
- [x] Messages and group chats, encrypted end to end. The assistant reads a
      conversation only if everyone in it agrees
- [ ] Safe access from other devices on your network
- [ ] Desktop app

## Built with

[Rust](https://www.rust-lang.org) ·
[Leptos](https://leptos.dev) ·
[Actix Web](https://actix.rs) ·
[SQLite](https://sqlite.org) ·
[opaque-ke](https://github.com/facebook/opaque-ke) ·
[OpenMLS](https://github.com/openmls/openmls) ·
[Ollama](https://ollama.com) ·
[SearXNG](https://docs.searxng.org)

## License

Terrarium is free software under the [GNU Affero General Public License 3.0](LICENSE)
or any later version. If you change it and let other people use it over a
network, you have to share your version's source with them too, so it stays
free for everyone.

# Changelog

All notable changes to Terrarium are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Add new entries under **Unreleased** as you make changes, grouped as Added,
Changed, Deprecated, Removed, Fixed or Security. `scripts/release.sh` turns
that section into a version when you release.

## [Unreleased]

## [0.9.1] - 2026-12-23

### Fixed

- After searching messages, the assistant says it couldn't find something
  rather than that nobody wrote it, since it can't see every message. It also
  no longer guesses a past year for a date like "9 January".

## [0.9.0] - 2026-12-23

### Added

- The assistant in the Chat app can search your chats in Messages, if everyone
  in a chat agrees. This is a separate agreement from the assistant answering
  in a chat, so nothing agreed to earlier counts for it. The search runs in
  your browser, finds only what was written while everyone agreed, and what it
  finds isn't stored. For cloud models it's off until you allow it under
  **Account → Model**.

## [0.8.0] - 2026-12-22

### Added

- Messages: chats with other people on the same Terrarium, one to one or in
  groups of up to 50. They're encrypted end to end with MLS (RFC 9420), so the
  server only passes sealed messages along. Messages arrive live, unread
  counts show on the Messages icon, and every browser you sign in with gets
  your history.
- The assistant can answer in a chat, if everyone in it agrees. It's off until
  then, reads only what was written while everyone agreed, and anyone can turn
  it off.
- Safety codes to compare, and a warning when someone's changes.
- Blocking people, and reporting them to the admin.

### Changed

- Using the recovery key deletes your history in Messages, since only your old
  password could open it. Notes, events and chats with the assistant come back
  as before.

## [0.7.1] - 2026-12-20

### Fixed

- High processor and graphics use while Terrarium was on screen. The clouds
  and bubbles in the wallpaper no longer drift, which made the browser redraw
  everything all the time, and the radio's bars move a few times a second.

## [0.7.0] - 2026-12-20

### Added

- Radio: an app for listening to internet radio. Find stations by name, genre
  or country in the free Radio Browser directory, and save your favorites,
  which are encrypted like your notes. The music goes on when you close the
  window, and keyboard, headphone and lock-screen buttons work too.
- A radio gadget for the desktop, and a Radio tab on phones.

### Changed

- Sites you open from Terrarium are no longer told its address.

## [0.6.1] - 2026-12-20

### Changed

- Phones are back to one app at a time, with tabs along the top, instead of
  the desktop and taskbar from 0.6.0. The back button returns to the app you
  were in. The to-do list has its own tab there; the other gadgets are only
  on larger screens.

### Fixed

- Buttons in the taskbar no longer touch the bottom edge of the screen.
- On phones, the calendar no longer has an empty block under the month.

## [0.6.0] - 2026-12-20

### Added

- A desktop. Chat, Search, Calendar, Notes, Newsstand, Calculator and Account
  now open as windows you can move, resize, minimize, maximize and snap to
  the sides of the screen, instead of one fixed window with tabs. Several can
  be open at once, and your layout is remembered in the browser.
- A taskbar and Start menu to open apps, search the web, pick gadgets and
  lock. Chat's button shows when a reply is being written and glows when one
  is ready.
- Desktop gadgets: a clock, a small calendar with your events, and a to-do
  list. Drag them anywhere, or turn them off in the Start menu.
- The to-do list is saved to your account, and its text is encrypted.
  This adds a table to the database on first start, so back up
  `data/terrarium.db` first if you might go back to an older version.
- Terrarium's own mouse pointers. Switch back to your system's in the Theme
  menu.

### Changed

- The wallpaper has hills, clouds and light rays, and the calculator has a
  new icon.
- On small screens, windows fill the screen and gadgets stack under the app
  icons.

## [0.5.0] - 2026-12-10

### Added

- Cloud models. Anyone can use their own API key for an OpenAI-compatible API
  (OpenAI, OpenRouter, Groq, Mistral, DeepSeek and others) or Anthropic,
  under Account → Model. The key is encrypted like their notes. The admin
  can also make a cloud model the server's model for everyone with
  `CLOUD_PROVIDER`, `CLOUD_MODEL`, `CLOUD_API_KEY` and `CLOUD_API_URL`.
- With a cloud model, each person chooses which tools it may use. The
  calculator and web search are on by default; notes, the calendar and news
  are off, so they aren't sent to the provider unless allowed.
- The chat's model label shows who runs a cloud model.

## [0.4.0] - 2026-12-10

### Added

- More than one account. The first account is the admin, who can invite
  people from the Account page with a one-time link (valid for 7 days),
  withdraw unused invites and remove accounts. Each person's data is
  encrypted with their own key. Upgrading makes the existing account the
  admin.

### Fixed

- Refreshing news for one account no longer stops another account's refresh
  from running at the same time.
- A reply no longer waits forever when the model is slow or stuck. While the
  model loads or reads the conversation, the chat says so, including when it
  runs on the processor instead of the graphics card. After 10 minutes with
  nothing from the model (`OLLAMA_TIMEOUT`) it stops with an error, and
  connecting to Ollama gives up after a minute.
- Copy buttons (code blocks, recovery keys, invite links) work when
  Terrarium is opened over plain HTTP from another device, where browsers
  don't offer the clipboard API.

## [0.3.1] - 2026-12-07

### Added

- Terrarium is now licensed under the GNU AGPL 3.0 or later (`LICENSE`).
  The version at the bottom of the sidebar links to the source code.
- Landing page for GitHub Pages in `docs/`.

### Changed

- The README is now a short overview with a banner and screenshots. The full
  documentation moved to `GUIDE.md`.

### Fixed

- The calendar page stopped responding after it loaded: the day panel was
  drawn differently on the server and in the browser. It now shows the
  selected day's events again.

## [0.3.0] - 2026-12-07

### Added

- Accounts. The first run opens a setup page; after that, every page asks
  you to sign in. Passwords are checked with OPAQUE, so the server never sees
  them.
- Recovery key, shown once at setup, to get back in after a forgotten
  password. Using it issues a new one.
- "Keep me signed in" for 30 days on trusted devices.
- Account page: change password, make a new recovery key, see and forget
  remembered devices, and sign out everywhere else.
- Lock button in the sidebar.
- Chat history and calculator history are saved, so they survive restarts.
- `TERRARIUM_KEY_FILE` setting for where the server's OPAQUE key lives.

### Changed

- Notes, events, chat history and calculations are encrypted at rest with a
  per-account key that only your password or recovery key unlocks.
- Data belongs to the signed-in account, including feeds and articles.
  Existing data is claimed by the first account. This database upgrade can't
  be undone, so back up `data/terrarium.db` first.

### Security

- Sign-in attempts are paused after 10 per username within 15 minutes.
- Session cookies are HttpOnly and SameSite=Strict, and requests that change
  data from another site are refused.
- Sessions end when the browser closes or after 8 hours idle, and on server
  restart. Sensitive account changes ask for the password again.
- Deleted rows are overwritten in the database file (`secure_delete`).

## [0.2.0] - 2026-11-22

### Added

- Search tab: web search through your own SearXNG, with results, quick
  answers and related searches.
- `web_search` assistant tool. The reply shows a chip that opens the same
  results in the Search tab.
- `compose.yaml` and `searxng/settings.yml` to run SearXNG locally on port
  8888, and the `SEARXNG_URL` setting.
- Docker image for Terrarium (`Dockerfile`). `docker compose up -d --build`
  runs it with SearXNG, using Ollama on the host. Data lives in the
  `terrarium-data` volume, and `TERRARIUM_PORT` picks the published port.

## [0.1.0] - 2026-11-11

### Added

- Chat with a local Ollama model, with streaming replies, Markdown and code
  blocks with a copy button, text file attachments (up to 2 MB) and an optional
  Think mode for models that support reasoning.
- Assistant tools: `calculate`, `search_notes`, `read_note`, `create_note`,
  `news_headlines`, `read_article`, `calendar_events` and `add_event`, each shown
  in the reply with a link to what it used.
- Calendar tab with timed and all-day events, stored in SQLite.
- Notes tab with Markdown, autosave, search and pinning, stored in SQLite.
- Newsstand tab: an RSS, Atom and JSON Feed reader with sanitized article HTML
  and automatic refresh of stale feeds.
- Calculator tab, sharing the assistant's exact expression evaluator and
  history.
- Theme picker with five themes (Frutiger Aero, Frutiger Eco, Dark Aero,
  Technozen, DORFic), remembered per browser.
- Clock and app version in the sidebar.
- Configuration through `OLLAMA_*`, `TERRARIUM_DB` and `LEPTOS_SITE_ADDR`
  environment variables.
- README, this changelog and a release script.

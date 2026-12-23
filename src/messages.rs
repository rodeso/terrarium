//! The Messages app: chats with other people on this Terrarium, encrypted
//! end to end. This is only what's on screen; `messenger.rs` does the work.

use crate::calculator::format_time;
use crate::chat::{ChatInfo, error_text, get_chat, text_with_emoji};
use crate::desktop::{AppId, Desktop, Win};
use crate::e2ee::{Body, ChatKind, Content, Item, MAX_MESSAGE_CHARS, Notice, safety_code};
use crate::emoji;
use crate::engine::{ChatView, PersonView, Standing};
use crate::markdown;
use crate::messaging::*;
use crate::messenger::{self, Messenger, Outgoing, Status};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;

/// The address of the form that starts a chat.
const NEW: &str = "new";

#[component]
pub fn MessagesPage() -> impl IntoView {
    let m = expect_context::<Messenger>();
    let win = expect_context::<Win>();
    let desktop = expect_context::<Desktop>();
    let item = Memo::new(move |_| win.item());
    let chat = move || item.get().filter(|i| i != NEW);

    Effect::new(move |_| {
        let id = chat();
        untrack(|| m.show(id));
    });
    on_cleanup(move || m.show(None));
    Effect::new(move |_| {
        win.caption.set(chat().and_then(|id| m.chat(&id)).map(|c| c.title));
    });
    // What's on screen counts as read, but only while someone's looking.
    let back = RwSignal::new(0u32);
    Effect::new(move |_| {
        let focus = window_event_listener(leptos::ev::focus, move |_| back.update(|n| *n += 1));
        on_cleanup(move || focus.remove());
    });
    Effect::new(move |_| {
        back.track();
        m.items.track();
        m.overview.track();
        if desktop.is_focused(AppId::Messages) && document().has_focus().unwrap_or(false) {
            untrack(|| m.seen());
        }
    });

    view! {
        <section class="pane">
            {move || match m.status.get() {
                Status::Starting => view! { <p class="messages-note">"Opening your messages…"</p> }.into_any(),
                Status::Locked => view! { <Unlock /> }.into_any(),
                Status::Failed(why) => view! {
                    <div class="messages-note">
                        <p class="auth-error">{why}</p>
                        <button class="aero-btn" on:click=move |_| {
                            m.status.set(Status::Starting);
                            spawn_local(m.begin());
                        }>"Try again"</button>
                    </div>
                }
                .into_any(),
                Status::Ready => view! {
                    <div class="notes-layout" class:has-selection=move || item.with(Option::is_some)>
                        <ChatList item />
                        <div class="notes-editor-area">
                            {move || match item.get() {
                                None => view! { <NoChat /> }.into_any(),
                                Some(i) if i == NEW => view! { <NewChat /> }.into_any(),
                                Some(id) => view! { <Conversation id /> }.into_any(),
                            }}
                        </div>
                    </div>
                }
                .into_any(),
            }}
        </section>
    }
}

/// Asks for the password, which opens the messages key.
#[component]
fn Unlock() -> impl IntoView {
    let m = expect_context::<Messenger>();
    let password = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // The key can't be opened with this password; offered: starting over.
    let hopeless = RwSignal::new(false);

    let run = move |over: bool| {
        let (name, pw) = (m.me.get_untracked().1, password.get_untracked());
        if pw.is_empty() {
            error.set(Some("Enter your password.".into()));
            return;
        }
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = async {
                let (_, _, _, key) = crate::auth::opaque_login(&name, &pw).await?;
                if over {
                    messenger::start_over(&key).await?;
                    return Ok(true);
                }
                messenger::unlock(&key).await
            }
            .await;
            busy.set(false);
            match result {
                Ok(true) => {
                    m.status.set(Status::Starting);
                    m.begin().await;
                }
                Ok(false) => hopeless.set(true),
                Err(e) => error.set(Some(e)),
            }
        });
    };

    view! {
        <div class="messages-unlock">
            <span class="messages-hero" aria-hidden="true"></span>
            <h2>"Enter your password"</h2>
            <p class="auth-note">
                "Messages are encrypted with a key that only your password opens, and this browser doesn't have it yet."
            </p>
            <form class="auth-form" on:submit=move |ev| {
                ev.prevent_default();
                run(false);
            }>
                <input type="text" name="username" autocomplete="username" prop:value=move || m.me.get().1 hidden />
                <crate::auth::TextField label="Password" value=password kind="password" name="password" autocomplete="current-password" />
                <crate::auth::FormError error />
                <button class="aero-btn auth-submit" type="submit" disabled=move || busy.get()>
                    {move || if busy.get() { "Opening…" } else { "Open Messages" }}
                </button>
            </form>
            <Show when=move || hopeless.get()>
                <p class="auth-error">
                    "Your password is right, but your messages were locked with an earlier one, so they can't be opened any more. \
                     You can start over: your old history is deleted, and people you chat with are told your safety code changed."
                </p>
                <button class="aero-btn danger" disabled=move || busy.get() on:click=move |_| run(true)>"Start over"</button>
            </Show>
        </div>
    }
}

#[component]
fn NoChat() -> impl IntoView {
    view! {
        <div class="notes-placeholder">
            <span class="messages-hero" aria-hidden="true"></span>
            <p>"Choose a chat, or start a new one."</p>
            <p class="auth-note">"Only the people in a chat can read it. This server just passes sealed messages along."</p>
        </div>
    }
}

// ======================================================================
// The list
// ======================================================================

/// A line of a chat as short plain text.
fn summary(item: &Item, me: i64, group: bool) -> String {
    match &item.body {
        Body::Message(Content::Text(t)) if item.user_id == me => format!("You: {t}"),
        Body::Message(Content::Text(t)) => t.clone(),
        Body::Message(Content::Assistant { text, .. }) => format!("Assistant: {}", text.replace(['*', '`', '#'], "")),
        Body::Notices(n) => n.iter().map(|n| notice_text(n, item, me, group)).collect::<Vec<_>>().join(" "),
        Body::Lost => "A message that couldn't be opened".into(),
    }
}

#[component]
fn ChatList(item: Memo<Option<String>>) -> impl IntoView {
    let m = expect_context::<Messenger>();
    let row = move |c: ChatView| {
        let me = m.me.get_untracked().0;
        let id = c.id.clone();
        let blocked = is_blocked(m, &c);
        let last = c.last.as_ref().map(|l| if blocked { "Blocked".to_string() } else { summary(l, me, c.kind == ChatKind::Group) }).unwrap_or_default();
        let time = c.last.as_ref().map(|l| format_time(l.at_ms as u64)).unwrap_or_default();
        view! {
            <li>
                <a class="note-item chat-item" class:active=move || item.get().as_ref() == Some(&id) href=format!("/messages/{}", c.id)>
                    <Avatar name=c.title.clone() group=c.kind == ChatKind::Group />
                    <span class="chat-item-text">
                        <span class="note-item-title">
                            <span class="chat-item-name">{c.title}</span>
                            <span class="note-item-time">{time}</span>
                        </span>
                        <span class="note-item-snippet">{last}</span>
                    </span>
                    {(c.unread > 0 && !blocked).then(|| view! { <Count n=c.unread /> })}
                </a>
            </li>
        }
    };
    view! {
        <aside class="notes-list">
            <div class="notes-search chat-new">
                <a class="aero-btn" href="/messages/new"><span class="btn-icon icon-new" aria-hidden="true"></span>"New chat"</a>
                <span class="spacer"></span>
                <Show when=move || !m.live.get()>
                    <span class="save-status" title="Messages arrive when the connection is back, or within a minute">"Connecting…"</span>
                </Show>
            </div>
            <ul class="notes-items">
                {move || m.overview.with(|o| o.chats.clone()).into_iter().map(row).collect_view()}
            </ul>
            <Show when=move || m.overview.with(|o| o.chats.is_empty())>
                <p class="notes-empty chat-none">"No chats yet. Start one with someone who has an account here."</p>
            </Show>
        </aside>
    }
}

fn is_blocked(m: Messenger, c: &ChatView) -> bool {
    let me = m.me.get_untracked().0;
    c.kind == ChatKind::Direct && c.people.iter().any(|p| p.user_id != me && m.overview.with_untracked(|o| o.blocked.iter().any(|b| b.user_id == p.user_id)))
}

/// How many unread, as a small red mark.
#[component]
pub fn Count(n: i64) -> impl IntoView {
    let text = if n > 99 { "99+".to_string() } else { n.to_string() };
    view! { <span class="count-badge" aria-label=format!("{n} unread")>{text}</span> }
}

#[component]
fn Avatar(name: String, #[prop(optional)] group: bool) -> impl IntoView {
    // The same person always gets the same color.
    let hue = name.to_lowercase().bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    let hue = (hue.wrapping_mul(2_654_435_769) >> 16) % 360;
    let letter = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
    view! {
        <span class="person-avatar" class:group=group style=format!("--hue: {hue}") aria-hidden="true">{letter}</span>
    }
}

// ======================================================================
// A new chat
// ======================================================================

/// Finds people by name and collects them.
#[component]
fn PeoplePicker(chosen: RwSignal<Vec<Someone>>, #[prop(optional)] skip: Vec<i64>) -> impl IntoView {
    let m = expect_context::<Messenger>();
    let name = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let add = move |p: Someone| {
        if chosen.with_untracked(|c| !c.contains(&p)) {
            chosen.update(|c| c.push(p));
        }
    };
    let find = move || {
        let text = name.get_untracked();
        if text.trim().is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            match find_person(text).await {
                Ok(p) => {
                    add(p);
                    name.set(String::new());
                }
                Err(e) => error.set(Some(error_text(e))),
            }
            busy.set(false);
        });
    };
    // People already met, to pick with one click.
    let known = move || {
        let blocked = m.overview.with(|o| o.blocked.clone());
        m.overview
            .with(|o| o.directory.people.iter().map(|(id, c)| Someone { user_id: *id, username: c.name.clone() }).collect::<Vec<_>>())
            .into_iter()
            .filter(|p| !skip.contains(&p.user_id) && !blocked.contains(p) && chosen.with(|c| !c.contains(p)))
            .collect::<Vec<_>>()
    };
    let known = Signal::derive(known);
    view! {
        <div class="people-picker">
            <div class="people-chosen" hidden=move || chosen.with(Vec::is_empty)>
                {move || chosen.get().into_iter().map(|p| {
                    let id = p.user_id;
                    view! {
                        <button type="button" class="person-chip" title="Take out" on:click=move |_| chosen.update(|c| c.retain(|x| x.user_id != id))>
                            {p.username}<span aria-hidden="true">" ×"</span>
                        </button>
                    }
                }).collect_view()}
            </div>
            <div class="feed-add">
                <input
                    type="text"
                    class="text-input"
                    placeholder="Their username"
                    aria-label="Username"
                    autocapitalize="none"
                    autocomplete="off"
                    spellcheck="false"
                    prop:value=move || name.get()
                    on:input=move |ev| name.set(event_target_value(&ev))
                    on:keydown=move |ev| if ev.key() == "Enter" && !ev.is_composing() {
                        ev.prevent_default();
                        find();
                    }
                />
                <button type="button" class="aero-btn" disabled=move || busy.get() on:click=move |_| find()>"Add"</button>
            </div>
            <crate::auth::FormError error />
            <div class="people-known" hidden=move || known.with(Vec::is_empty)>
                <span class="auth-note">"People you know:"</span>
                {move || known.get().into_iter().map(|p| {
                    let person = p.clone();
                    view! { <button type="button" class="person-chip known" on:click=move |_| add(person.clone())>{p.username}</button> }
                }).collect_view()}
            </div>
        </div>
    }
}

#[component]
fn NewChat() -> impl IntoView {
    let m = expect_context::<Messenger>();
    let win = expect_context::<Win>();
    let chosen = RwSignal::new(Vec::<Someone>::new());
    let title = RwSignal::new(String::new());
    let as_group = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let group = Memo::new(move |_| as_group.get() || chosen.with(|c| c.len() > 1));

    let start = move |_| {
        let people: Vec<i64> = chosen.with_untracked(|c| c.iter().map(|p| p.user_id).collect());
        if people.is_empty() {
            error.set(Some("Add someone first: type their username and press Add.".into()));
            return;
        }
        let (kind, name) = if group.get_untracked() { (ChatKind::Group, title.get_untracked()) } else { (ChatKind::Direct, String::new()) };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let made = m.act(async |e| e.start(kind, &name, people.clone(), false).await).await;
            busy.try_set(false);
            match made {
                Ok(id) => win.go(&format!("/messages/{id}")),
                Err(e) => drop(error.try_set(Some(e))),
            }
        });
    };

    view! {
        <div class="chat-bar">
            <a class="aero-btn back-link" href="/messages">"‹ Chats"</a>
            <h2>"New chat"</h2>
        </div>
        <div class="chat-form">
            <h3>"Who with?"</h3>
            <PeoplePicker chosen />
            <label class="auth-check">
                <input
                    type="checkbox"
                    prop:checked=move || group.get()
                    disabled=move || chosen.with(|c| c.len() > 1)
                    on:change=move |ev| as_group.set(event_target_checked(&ev))
                />
                <span>"Make it a group. You can name it, and add more people later."</span>
            </label>
            <Show when=move || group.get()>
                <crate::auth::TextField label="Group name" value=title autocomplete="off" />
            </Show>
            <crate::auth::FormError error />
            <button class="aero-btn auth-submit" disabled=move || busy.get() on:click=start>
                {move || if busy.get() { "Starting…" } else { "Start chat" }}
            </button>
        </div>
    }
}

// ======================================================================
// One chat
// ======================================================================

fn notice_text(notice: &Notice, item: &Item, me: i64, group: bool) -> String {
    let who = if item.user_id == me { "You".to_string() } else { item.name.clone() };
    let is_me = item.user_id == me;
    match notice {
        Notice::Added { .. } if !group => format!("{who} started this chat."),
        Notice::YouJoined if !group => "This is the start of your chat.".into(),
        Notice::YouJoined => "You joined. Earlier messages aren't shown to people who join later.".into(),
        Notice::Added { name } => format!("{who} added {name}."),
        Notice::Removed { name } => format!("{who} removed {name}."),
        Notice::Left { name } => format!("{name} left."),
        Notice::Renamed { name } => format!("{who} named the group “{name}”."),
        Notice::Admin { name, now: true } => format!("{who} made {name} an admin."),
        Notice::Admin { name, now: false } => format!("{who} took admin rights from {name}."),
        Notice::Assistant { agreed: true, on: true } => format!("{who} agreed to the assistant. Everyone has now, so it can read messages from here on."),
        Notice::Assistant { agreed: true, on: false } => format!("{who} agreed to the assistant. It stays off until everyone has."),
        Notice::Assistant { agreed: false, .. } => format!("{who} turned the assistant off for this chat."),
        Notice::AssistantOff => "The assistant is off until everyone here has agreed.".into(),
        Notice::AssistantOn => "Everyone still here has agreed to the assistant, so it can read messages from here on.".into(),
        Notice::Search { agreed: true, on: true } => format!("{who} agreed to searching. Everyone has now, so each person's own assistant can search messages from here on."),
        Notice::Search { agreed: true, on: false } => format!("{who} agreed to searching by each person's own assistant. It stays off until everyone has."),
        Notice::Search { agreed: false, .. } => format!("{who} turned off searching for this chat."),
        Notice::SearchOff => "Assistants can't search this chat until everyone here has agreed.".into(),
        Notice::SearchOn => "Everyone still here has agreed to searching, so each person's own assistant can search messages from here on.".into(),
        Notice::KeyChanged { name } => {
            let whose = if is_me && name.is_empty() { "Your".to_string() } else { format!("{name}'s") };
            format!("{whose} safety code changed. That happens after starting over, but compare the new one if you want to be sure.")
        }
    }
}

/// What a chat looks like apart from its messages.
#[derive(Clone, PartialEq)]
struct Shape {
    chat: ChatView,
    /// Who's blocked, and how far each person is trusted.
    people: Vec<(bool, bool, bool)>,
}

impl Shape {
    fn of(m: Messenger, chat: ChatView) -> Self {
        let people = m.overview.with(|o| {
            let about = |p: &PersonView| {
                let known = o.directory.people.get(&p.user_id);
                (o.blocked.iter().any(|b| b.user_id == p.user_id), known.is_some_and(|c| c.verified), known.is_some_and(|c| c.changed))
            };
            chat.people.iter().map(about).collect()
        });
        Self { chat: ChatView { last: None, last_seq: 0, read_seq: 0, unread: 0, ..chat }, people }
    }
}

#[component]
fn Conversation(id: String) -> impl IntoView {
    let m = expect_context::<Messenger>();
    let chat = Memo::new({
        let id = id.clone();
        move |_| m.chat(&id)
    });
    // The same without what changes with every message, so the message box
    // and the details stay as they are while messages come in.
    let shape = Memo::new(move |_| chat.get().map(|c| Shape::of(m, c)));
    let details = RwSignal::new(false);
    let scroller: NodeRef<html::Div> = NodeRef::new();
    let me = move || m.me.get().0;

    // Stay at the bottom as messages come, unless reading further up.
    let last_seen = StoredValue::new(None::<i64>);
    Effect::new(move |_| {
        let last = m.items.with(|i| i.keys().next_back().copied());
        let sending = m.outgoing.with(Vec::len);
        let _ = sending;
        details.track();
        let first_time = last_seen.get_value().is_none() && last.is_some();
        last_seen.set_value(last);
        crate::chat::scroll_to_bottom(scroller, first_time);
    });

    // Bubbles group by sender; a line in between says who and when.
    let lines = move || {
        let me = me();
        let blocked: Vec<i64> = m.overview.with(|o| o.blocked.iter().map(|b| b.user_id).collect());
        let group = chat.with(|c| c.as_ref().is_some_and(|c| c.kind == ChatKind::Group));
        let mut before: Option<(i64, i64, bool)> = None;
        m.items.with(|items| {
            items
                .values()
                .map(|item| {
                    let assistant = matches!(item.body, Body::Message(Content::Assistant { .. }));
                    let talk = matches!(item.body, Body::Message(_) | Body::Lost);
                    let head = talk && before.is_none_or(|(who, at, a)| who != item.user_id || a != assistant || item.at_ms - at > 10 * 60 * 1000);
                    before = talk.then_some((item.user_id, item.at_ms, assistant));
                    line_view(item, me, group, head, blocked.contains(&item.user_id))
                })
                .collect_view()
        })
    };
    let waiting = {
        let id = id.clone();
        move || m.outgoing.get().into_iter().filter(|o| o.chat == id).map(|o| view! { <Sending message=o /> }).collect_view()
    };
    let asking = {
        let id = id.clone();
        move || m.asking.get().as_ref() == Some(&id)
    };

    view! {
        {move || match shape.get().map(|s| s.chat) {
            None => view! {
                <div class="chat-bar"><a class="aero-btn back-link" href="/messages">"‹ Chats"</a></div>
                <p class="messages-note">"This chat isn't here any more."</p>
            }
            .into_any(),
            Some(c) => view! { <ChatBar chat=c details /> }.into_any(),
        }}
        <Show when=move || details.get() fallback=|| ()>
            {move || shape.get().map(|s| view! { <Details chat=s.chat details /> })}
        </Show>
        <div class="scroller" node_ref=scroller hidden=move || details.get()>
            <div class="thread people-thread" on:click=crate::chat::on_thread_click>
                <Show when=move || m.earlier.get()>
                    <button class="link-btn earlier" on:click=move |_| spawn_local(m.load_earlier())>"Show earlier messages"</button>
                </Show>
                {lines}
                {waiting}
                <Show when=asking>
                    <p class="chat-notice" role="status">"The assistant is answering…"</p>
                </Show>
            </div>
        </div>
        <div hidden=move || details.get()>
            {move || shape.get().map(|s| view! { <Footer chat=s.chat /> })}
        </div>
    }
}

fn line_view(item: &Item, me: i64, group: bool, head: bool, blocked: bool) -> AnyView {
    let time = format_time(item.at_ms as u64);
    let mine = item.user_id == me;
    match &item.body {
        Body::Notices(notices) => {
            let text: Vec<String> = notices.iter().map(|n| notice_text(n, item, me, group)).collect();
            view! { <p class="chat-notice" title=time>{text.join(" ")}</p> }.into_any()
        }
        Body::Message(_) if blocked => view! { <p class="chat-notice">{format!("Hidden: a message from {}, whom you've blocked.", item.name)}</p> }.into_any(),
        Body::Message(Content::Text(text)) => {
            let jumbo = emoji::is_emoji_only(text, 3);
            view! {
                <div class="msg" class:user=mine class:them=!mine class:head=head class:jumbo=jumbo>
                    {head.then(|| view! {
                        <span class="msg-who">
                            {(group && !mine).then(|| view! { <b>{item.name.clone()}</b> " " })}
                            {time.clone()}
                        </span>
                    })}
                    <div class="bubble" title=time>{linked(text)}</div>
                </div>
            }
            .into_any()
        }
        Body::Message(Content::Assistant { text, model }) => view! {
            <div class="msg assistant head">
                <span class="avatar" aria-hidden="true"></span>
                <div class="msg-body">
                    <div class="role"><span>{format!("Assistant, asked by {}", if mine { "you" } else { &item.name })}</span><span class="msg-who">{model.clone()}</span></div>
                    <div class="card"><div class="md" inner_html=markdown::render_from_others(text)></div></div>
                </div>
            </div>
        }
        .into_any(),
        Body::Lost => view! {
            <p class="chat-notice">{format!("A message from {} couldn't be opened in this browser.", if item.name.is_empty() { "someone" } else { &item.name })}</p>
        }
        .into_any(),
    }
}

/// Text with its web addresses as links, and emoji in the emoji font.
fn linked(text: &str) -> impl IntoView + use<> {
    links(text)
        .into_iter()
        .map(|(part, is_link)| {
            if is_link {
                view! { <a href=part.to_string() target="_blank" rel="noopener noreferrer">{part.to_string()}</a> }.into_any()
            } else {
                text_with_emoji(part).into_any()
            }
        })
        .collect_view()
}

/// Splits text into (part, is it a web address).
fn links(text: &str) -> Vec<(&str, bool)> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(at) = ["https://", "http://"].iter().filter_map(|s| rest.find(s)).min() {
        let end = rest[at..].find(|c: char| c.is_whitespace() || "<>\"“”".contains(c)).map_or(rest.len(), |e| at + e);
        // Punctuation after an address isn't part of it.
        let link = rest[at..end].trim_end_matches(|c: char| ".,;:!?')]".contains(c));
        let has_host = link.split_once("://").is_some_and(|(_, host)| !host.is_empty());
        let stop = at + link.len();
        if at > 0 {
            parts.push((&rest[..at], false));
        }
        parts.push((&rest[at..stop], has_host));
        rest = &rest[stop..];
    }
    if !rest.is_empty() {
        parts.push((rest, false));
    }
    parts
}

#[component]
fn Sending(message: Outgoing) -> impl IntoView {
    let m = expect_context::<Messenger>();
    let Outgoing { uid, text, failed, .. } = message;
    let again = uid.clone();
    // The assistant's failures have no message to send again.
    let assistant = failed.as_ref().is_some_and(|f| f.starts_with('\0'));
    let why = failed.as_ref().map(|f| f.trim_start_matches('\0').to_string());
    if assistant {
        return view! {
            <div class="msg error" role="alert">
                <span class="error-icon" aria-hidden="true">"!"</span>
                <div class="bubble">{text} " " {why} " " <button class="link-btn" on:click=move |_| m.discard(&uid)>"Dismiss"</button></div>
            </div>
        }
        .into_any();
    }
    view! {
        <div class="msg user head">
            <div class="bubble sending" class:failed=why.is_some()>{linked(&text)}</div>
            {match why {
                None => view! { <span class="msg-who" role="status">"Sending…"</span> }.into_any(),
                Some(why) => view! {
                    <span class="msg-who failed" role="alert">
                        "Not sent. " {why} " "
                        <button class="link-btn" on:click=move |_| m.retry(again.clone())>"Try again"</button> " · "
                        <button class="link-btn" on:click=move |_| m.discard(&uid)>"Discard"</button>
                    </span>
                }
                .into_any(),
            }}
        </div>
    }
    .into_any()
}

#[component]
fn ChatBar(chat: ChatView, details: RwSignal<bool>) -> impl IntoView {
    let m = expect_context::<Messenger>();
    let me = m.me.get_untracked().0;
    let group = chat.kind == ChatKind::Group;
    let other = chat.people.iter().find(|p| p.user_id != me).map(|p| p.user_id).filter(|_| !group);
    let verified = other.is_some_and(|o| m.overview.with(|d| d.directory.people.get(&o).is_some_and(|c| c.verified)));
    let under = if group { format!("{} people", chat.people.len()) } else if verified { "Encrypted, safety code compared".into() } else { "Encrypted end to end".into() };
    let changed: Vec<(i64, String)> = chat
        .people
        .iter()
        .filter_map(|p| m.overview.with(|o| o.directory.people.get(&p.user_id).filter(|c| c.changed).map(|c| (p.user_id, c.name.clone()))))
        .collect();
    view! {
        <div class="chat-bar">
            <a class="aero-btn back-link" href="/messages">"‹ Chats"</a>
            <Avatar name=chat.title.clone() group />
            <div class="chat-bar-text"><h2>{chat.title.clone()}</h2>
                <span>{chat.assistant_on.then(|| view! { <span class="assistant-narrow">"Assistant on · "</span> })}{chat.search_on.then(|| view! { <span class="assistant-narrow">"Searchable · "</span> })}{under}</span>
            </div>
            <span class="spacer"></span>
            {chat.assistant_on.then(|| view! { <span class="assistant-on" title="Everyone agreed that the assistant may read this chat">"Assistant on"</span> })}
            {chat.search_on.then(|| view! { <span class="assistant-on" title="Everyone agreed that each person's own assistant may search this chat">"Searchable"</span> })}
            <button class="aero-btn" aria-expanded=move || details.get().to_string() on:click=move |_| details.update(|d| *d = !*d)>
                {move || if details.get() { "Close" } else { "Details" }}
            </button>
        </div>
        {changed.into_iter().map(|(id, name)| view! {
            <div class="chat-warning" role="alert">
                <span>{format!("{name}'s safety code changed. It happens when someone starts over, but it could also be someone else. To be sure, compare it under Details.")}</span>
                <button class="aero-btn small" on:click=move |_| spawn_local(async move {
                    let _ = m.act(async |e| e.trust(id, false).await).await;
                })>"OK"</button>
            </div>
        }).collect_view()}
    }
}

/// The message box, or why there is none.
#[component]
fn Footer(chat: ChatView) -> impl IntoView {
    let m = expect_context::<Messenger>();
    let win = expect_context::<Win>();
    let me = m.me.get_untracked().0;
    let other = chat.people.iter().find(|p| p.user_id != me).map(|p| p.user_id);
    let direct = chat.kind == ChatKind::Direct;
    if let (Some(other), true) = (other, is_blocked(m, &chat)) {
        let title = chat.title.clone();
        return view! {
            <div class="chat-stopped">
                <span>{format!("You've blocked {title}.")}</span>
                <button class="aero-btn" on:click=move |_| spawn_local(async move {
                    let _ = block_person(other, false).await;
                    m.refresh().await;
                })>"Unblock"</button>
            </div>
        }
        .into_any();
    }
    let fresh = move |_| {
        let Some(other) = other else { return };
        spawn_local(async move {
            if let Ok(id) = m.act(async |e| e.start(ChatKind::Direct, "", vec![other], true).await).await {
                win.go(&format!("/messages/{id}"));
            }
        });
    };
    match chat.standing {
        Standing::Ended => view! { <div class="chat-stopped"><span>"This chat has ended. You can still read it, or delete it under Details."</span></div> }.into_any(),
        Standing::Waiting => view! {
            <div class="chat-stopped">
                <span>
                    "This browser is waiting to be let in, which happens by itself as soon as someone in the chat, \
                     or another browser of yours, has Terrarium open."
                </span>
                {direct.then(|| view! { <button class="aero-btn" on:click=fresh title="If nobody can let you in, for example after clearing browser data">"Start a fresh chat"</button> })}
            </div>
        }
        .into_any(),
        Standing::In if chat.people.len() < 2 => view! { <div class="chat-stopped"><span>"There's nobody else in this chat any more."</span></div> }.into_any(),
        Standing::In => view! { <Composer id=chat.id assistant=chat.assistant_on /> }.into_any(),
    }
}

#[component]
fn Composer(id: String, assistant: bool) -> impl IntoView {
    let m = expect_context::<Messenger>();
    let area: NodeRef<html::Textarea> = NodeRef::new();
    let id = StoredValue::new(id);
    let draft = Memo::new(move |_| m.drafts.with(|d| d.get(&id.get_value()).cloned().unwrap_or_default()));
    let ask = RwSignal::new(false);
    Effect::new(move |_| crate::chat::autosize(area));
    let length = move || draft.with(|d| d.trim().chars().count());
    let send = move || {
        let text = draft.get_untracked().trim().to_string();
        if text.is_empty() || text.chars().count() > MAX_MESSAGE_CHARS || ask.get_untracked() && m.asking.get_untracked().is_some() {
            return;
        }
        m.drafts.update(|d| drop(d.remove(&id.get_value())));
        m.send(id.get_value(), text, assistant && ask.get_untracked());
        ask.set(false);
        crate::chat::autosize(area);
    };
    view! {
        <div class="composer-wrap">
            <div class="composer">
                <div class="row">
                    {assistant.then(|| view! {
                        <button
                            type="button"
                            class="think-toggle"
                            class:on=move || ask.get()
                            aria-pressed=move || ask.get().to_string()
                            title="The assistant answers this message in the chat, for everyone to see"
                            on:click=move |_| ask.update(|a| *a = !*a)
                        >
                            "Ask assistant"
                        </button>
                    })}
                    <textarea
                        rows="1"
                        placeholder=move || if ask.get() { "Your question…" } else if assistant { "Message…" } else { "Write a message…" }
                        aria-label="Message"
                        node_ref=area
                        prop:value=move || draft.get()
                        on:input=move |ev| {
                            m.drafts.update(|d| drop(d.insert(id.get_value(), event_target_value(&ev))));
                            crate::chat::autosize(area);
                        }
                        on:keydown=move |ev| if ev.key() == "Enter" && !ev.shift_key() && !ev.is_composing() {
                            ev.prevent_default();
                            send();
                        }
                    ></textarea>
                    <button
                        type="button"
                        class="send-orb"
                        title="Send"
                        aria-label="Send"
                        disabled=move || { !(1..=MAX_MESSAGE_CHARS).contains(&length()) || ask.get() && m.asking.get().is_some() }
                        on:click=move |_| send()
                    >
                        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round">
                            <path d="M5 12h13M12 5l7 7-7 7" />
                        </svg>
                    </button>
                </div>
            </div>
            <div class="hint" hidden=move || { length() <= MAX_MESSAGE_CHARS }>
                {move || format!("Too long by {} characters.", length().saturating_sub(MAX_MESSAGE_CHARS))}
            </div>
        </div>
    }
}

// ======================================================================
// Details
// ======================================================================

fn confirm(question: &str) -> bool {
    window().confirm_with_message(question).unwrap_or(false)
}

#[component]
fn Details(chat: ChatView, details: RwSignal<bool>) -> impl IntoView {
    let m = expect_context::<Messenger>();
    let win = expect_context::<Win>();
    let (me, _) = m.me.get_untracked();
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let id = StoredValue::new(chat.id.clone());
    let group = chat.kind == ChatKind::Group;
    let inside = chat.standing == Standing::In;
    let admin = chat.admin && inside;
    let ended = chat.standing == Standing::Ended;

    let run = move |action: std::pin::Pin<Box<dyn Future<Output = Result<(), String>>>>| {
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = action.await;
            busy.try_set(false);
            if let Err(e) = result {
                error.try_set(Some(e));
            }
        });
    };

    let name = RwSignal::new(chat.title.clone());
    let adding = RwSignal::new(Vec::<Someone>::new());
    let here: Vec<i64> = chat.people.iter().map(|p| p.user_id).collect();

    let leave = move |delete: bool| {
        let question = if delete {
            "Delete this chat? Your copy of the messages is deleted for good, and you leave it. The others keep theirs."
        } else {
            "Leave this group? You keep what's been said so far, but nothing new. An admin would have to add you again."
        };
        if !confirm(question) {
            return;
        }
        run(Box::pin(async move {
            leave_chat(id.get_value(), delete).await.map_err(error_text)?;
            if delete {
                win.go("/messages");
            } else {
                details.try_set(false);
            }
            m.refresh().await;
            Ok(())
        }));
    };

    view! {
        <div class="scroller">
            <div class="chat-form">
                <crate::auth::FormError error />
                {(group && admin).then(|| view! {
                    <h3>"Name"</h3>
                    <div class="feed-add">
                        <input type="text" class="text-input" aria-label="Group name" prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev)) />
                        <button class="aero-btn" disabled=move || busy.get() on:click=move |_| {
                            let new = name.get_untracked();
                            run(Box::pin(async move { m.act(async |e| e.rename(&id.get_value(), &new).await).await }));
                        }>"Rename"</button>
                    </div>
                })}

                <h3>"People"</h3>
                <ul class="device-list">
                    {chat.people.iter().cloned().map(|p| view! { <PersonRow person=p me group admin run busy id /> }).collect_view()}
                </ul>
                {(group && admin).then(|| view! {
                    <h3>"Add people"</h3>
                    <PeoplePicker chosen=adding skip=here />
                    <p class="auth-note">"They won't see what was said before they joined."</p>
                    <button class="aero-btn" disabled=move || busy.get() || adding.with(Vec::is_empty) on:click=move |_| {
                        let people: Vec<i64> = adding.with_untracked(|a| a.iter().map(|p| p.user_id).collect());
                        run(Box::pin(async move { m.act(async |e| e.add_people(&id.get_value(), people.clone()).await).await }));
                    }>"Add to group"</button>
                })}

                {inside.then(|| view! {
                    <h3>"Assistant"</h3>
                    <Consent search=false people=chat.people.clone() on=chat.assistant_on busy change=Callback::new(move |yes| {
                        run(Box::pin(async move { m.act(async |e| e.agree(&id.get_value(), yes).await).await }));
                    }) />
                    <Consent search=true people=chat.people.clone() on=chat.search_on busy change=Callback::new(move |yes| {
                        run(Box::pin(async move { m.act(async |e| e.agree_search(&id.get_value(), yes).await).await }));
                    }) />
                })}

                <h3>"This chat"</h3>
                <div class="form-buttons">
                    {(group && !ended).then(|| view! { <button class="aero-btn" disabled=move || busy.get() on:click=move |_| leave(false)>"Leave group"</button> })}
                    <button class="aero-btn danger" disabled=move || busy.get() on:click=move |_| leave(true)>"Delete chat"</button>
                </div>
            </div>
        </div>
    }
}

/// What agreeing to one of the assistant's two uses means, and the choice:
/// answering here in front of everyone, or `search`, looking through this
/// chat for one of its people in the Chat app.
#[component]
fn Consent(search: bool, people: Vec<PersonView>, on: bool, busy: RwSignal<bool>, change: Callback<bool>) -> impl IntoView {
    let me = expect_context::<Messenger>().me.get_untracked().0;
    let info = LocalResource::new(|| async { get_chat().await.ok() });
    let agreed = move |p: &PersonView| if search { p.agreed_search } else { p.agreed };
    let i_agreed = people.iter().any(|p| p.user_id == me && agreed(p));
    let missing: Vec<String> = people.iter().filter(|p| !agreed(p) && p.user_id != me).map(|p| p.name.clone()).collect();
    let state = if on {
        "On. Everyone agreed.".to_string()
    } else if i_agreed {
        format!("Off. You agreed; still waiting for {}.", missing.join(", "))
    } else {
        "Off. It turns on only if everyone here agrees.".to_string()
    };
    let model = move || {
        info.get().flatten().map(|i: ChatInfo| match i.provider {
            Some(p) => format!("When you ask, they go to {p}, which runs your model ({}), under its own privacy terms. ", i.model),
            None => format!("When you ask, that's {}, running on this Terrarium's own Ollama. ", i.model),
        })
    };
    view! {
        <div class="consent">
            <h4>{if search { "Searching from the Chat app" } else { "Answering in this chat" }}</h4>
            <p class="consent-state"><b>{state}</b></p>
            {if search {
                view! {
                    <p class="auth-note">
                        "If everyone agrees, each person here can ask their own assistant, in the Chat app, about this chat. \
                         The others don't see that. The search happens in that person's browser, only over messages written while \
                         everyone agreed. Those that match are sent through this Terrarium server to the model that person uses, so for \
                         that moment they aren't end-to-end encrypted. "
                        {model}
                        "Others may use a cloud model of their own. The messages found aren't stored, but what the assistant \
                         answers is, in that person's own conversation with it. Anyone can turn this off at any time, and it turns \
                         off by itself when someone joins, but that doesn't take back earlier answers."
                    </p>
                }.into_any()
            } else {
                view! {
                    <p class="auth-note">
                        "If everyone agrees, anyone here can ask the assistant about the chat, and it answers here for all to see. \
                         Recent messages, only ones written while everyone agreed, \
                         are then decrypted in that person's browser and sent through this Terrarium server to the model that person uses. \
                         The server doesn't store them, but for that moment they aren't end-to-end encrypted. "
                        {model}
                        "Others may use a cloud model of their own. Anyone can turn it off at any time, and it turns off by itself when someone joins."
                    </p>
                }.into_any()
            }}
            <button class="aero-btn" disabled=move || busy.get() on:click=move |_| change.run(!i_agreed)>
                {match (on, i_agreed, search) {
                    (true, _, false) => "Turn the assistant off",
                    (true, _, true) => "Turn searching off",
                    (_, true, _) => "Take back my agreement",
                    (_, _, false) => "I agree to answering",
                    (_, _, true) => "I agree to searching",
                }}
            </button>
        </div>
    }
}

#[component]
fn PersonRow<R>(person: PersonView, me: i64, group: bool, admin: bool, run: R, busy: RwSignal<bool>, id: StoredValue<String>) -> impl IntoView
where
    R: Fn(std::pin::Pin<Box<dyn Future<Output = Result<(), String>>>>) + Copy + Send + Sync + 'static,
{
    let m = expect_context::<Messenger>();
    let PersonView { user_id, name, admin: is_admin, agreed, agreed_search, account } = person;
    let you = user_id == me;
    let more = RwSignal::new(false);
    let reporting = RwSignal::new(false);
    let blocked = m.overview.with(|o| o.blocked.iter().any(|b| b.user_id == user_id));
    let verified = m.overview.with(|o| o.directory.people.get(&user_id).is_some_and(|c| c.verified));
    let code = account.and_then(|theirs| {
        let mine = m.overview.with(|o| o.chats.iter().flat_map(|c| &c.people).find(|p| p.user_id == me).and_then(|p| p.account.clone()))?;
        Some(safety_code((me, &mine), (user_id, &theirs)))
    });
    let shown = StoredValue::new(name.clone());
    view! {
        <li class="device person-row">
            <Avatar name=name.clone() />
            <span class="device-name">
                {name}
                {you.then(|| view! { <span class="device-tag">"You"</span> })}
                {(is_admin && group).then(|| view! { <span class="device-tag">"Admin"</span> })}
                {verified.then(|| view! { <span class="device-tag">"Code compared"</span> })}
                {agreed.then(|| view! { <span class="device-tag">"Agreed to assistant"</span> })}
                {agreed_search.then(|| view! { <span class="device-tag">"Agreed to searching"</span> })}
                {blocked.then(|| view! { <span class="device-tag">"Blocked"</span> })}
            </span>
            {(!you).then(|| view! {
                <button class="aero-btn small" aria-expanded=move || more.get().to_string() on:click=move |_| more.update(|v| *v = !*v)>
                    {move || if more.get() { "Less" } else { "More" }}
                </button>
            })}
            <Show when=move || more.get()>
                <div class="person-more">
                    {code.clone().map(|code| view! {
                        <p class="auth-note">
                            {format!("Safety code with {}. If they see the same one, in person or on a call, nobody is between you.", shown.get_value())}
                        </p>
                        <code class="safety-code">{code}</code>
                        <button class="aero-btn small" disabled=move || busy.get() on:click=move |_| run(Box::pin(async move {
                            m.act(async |e| e.trust(user_id, !verified).await).await
                        }))>{if verified { "Undo “compared”" } else { "We compared, it matches" }}</button>
                    })}
                    <div class="form-buttons">
                        {(group && admin).then(|| view! {
                            <button class="aero-btn small" disabled=move || busy.get() on:click=move |_| run(Box::pin(async move {
                                m.act(async |e| e.set_admin(&id.get_value(), user_id, !is_admin).await).await
                            }))>{if is_admin { "Take admin rights" } else { "Make admin" }}</button>
                            <button class="aero-btn small" disabled=move || busy.get() on:click=move |_| {
                                if confirm(&format!("Remove {} from the group?", shown.get_value())) {
                                    run(Box::pin(async move { m.act(async |e| e.remove_person(&id.get_value(), user_id).await).await }));
                                }
                            }>"Remove"</button>
                        })}
                        <button class="aero-btn small" disabled=move || busy.get() title="They can't write to you or add you to groups, and you don't see what they write in shared ones" on:click=move |_| run(Box::pin(async move {
                            block_person(user_id, !blocked).await.map_err(error_text)?;
                            m.refresh().await;
                            Ok(())
                        }))>{if blocked { "Unblock" } else { "Block" }}</button>
                        <button class="aero-btn small" on:click=move |_| reporting.update(|r| *r = !*r)>"Report…"</button>
                    </div>
                    <Show when=move || reporting.get()>
                        <ReportForm user_id name=shown.get_value() run busy />
                    </Show>
                </div>
            </Show>
        </li>
    }
}

/// Most of someone's messages sent along with a report.
const REPORT_LINES: usize = 20;

#[component]
fn ReportForm<R>(user_id: i64, name: String, run: R, busy: RwSignal<bool>) -> impl IntoView
where
    R: Fn(std::pin::Pin<Box<dyn Future<Output = Result<(), String>>>>) + Copy + Send + Sync + 'static,
{
    let m = expect_context::<Messenger>();
    let reason = RwSignal::new(String::new());
    let include = RwSignal::new(true);
    let sent = RwSignal::new(false);
    let theirs = move || {
        let mut lines: Vec<ReportLine> = m.items.with(|items| {
            items
                .values()
                .rev()
                .filter(|i| i.user_id == user_id)
                .filter_map(|i| match &i.body {
                    Body::Message(Content::Text(t)) => Some(ReportLine { at_ms: i.at_ms, name: i.name.clone(), text: t.clone() }),
                    _ => None,
                })
                .take(REPORT_LINES)
                .collect()
        });
        lines.reverse();
        lines
    };
    view! {
        {move || if sent.get() {
            view! { <p class="auth-success">"Sent to the admin of this Terrarium. You can also block them."</p> }.into_any()
        } else {
            view! {
                <div class="report-form">
                    <textarea class="text-input" rows="3" placeholder="What's wrong?" aria-label="What's wrong?" maxlength=MAX_REASON_CHARS.to_string()
                        prop:value=move || reason.get() on:input=move |ev| reason.set(event_target_value(&ev))></textarea>
                    <label class="auth-check">
                        <input type="checkbox" prop:checked=move || include.get() on:change=move |ev| include.set(event_target_checked(&ev)) />
                        <span>{format!("Include {name}'s last {} messages from this chat", theirs().len())}</span>
                    </label>
                    <p class="auth-note">
                        "A report isn't encrypted end to end: whoever runs this Terrarium can read it, with your name and the messages you include. "
                        {format!("{name} isn't told.")}
                    </p>
                    <button class="aero-btn small" disabled=move || busy.get() || reason.with(|r| r.trim().is_empty()) on:click=move |_| {
                        let lines = if include.get_untracked() { theirs() } else { Vec::new() };
                        let why = reason.get_untracked();
                        run(Box::pin(async move {
                            report_person(user_id, why, lines).await.map_err(error_text)?;
                            sent.try_set(true);
                            Ok(())
                        }));
                    }>"Send report"</button>
                </div>
            }
            .into_any()
        }}
    }
}

// ======================================================================
// On the Account page
// ======================================================================

/// The browsers that receive this account's messages, and for the admin,
/// reports.
#[component]
pub fn MessagesSection(admin: bool) -> impl IntoView {
    let m = expect_context::<Messenger>();
    let devices = LocalResource::new(message_devices);
    let reports = LocalResource::new(move || async move { if admin { message_reports().await } else { Ok(Vec::new()) } });
    view! {
        <h2>"Browsers with Messages"</h2>
        <p class="auth-note">
            "Each browser you sign in with has its own keys, and receives your messages even while Terrarium is locked. \
             Remove ones you no longer use. One that's still signed in comes back by itself, so use “Sign out everywhere else” for a lost device first."
        </p>
        {move || devices.get().map(|list| match list {
            Err(e) => view! { <p class="auth-error">{error_text(e)}</p> }.into_any(),
            Ok(list) if list.is_empty() => view! { <p class="auth-note">"None yet. Open Messages to start."</p> }.into_any(),
            Ok(list) => view! {
                <ul class="device-list">
                    {list.into_iter().map(|d| {
                        let remove = move |_| {
                            let id = d.id.clone();
                            if confirm("Remove this browser from Messages? It can't read anything new, unless you sign in there again.") {
                                spawn_local(async move {
                                    let _ = remove_message_device(id).await;
                                    devices.refetch();
                                    m.refresh().await;
                                });
                            }
                        };
                        view! {
                            <li class="device">
                                <span class="device-name">{d.label}</span>
                                <span class="device-time">{format!("Last used {}", format_time(d.seen_ms as u64))}</span>
                                <button class="aero-btn small" on:click=remove>"Remove"</button>
                            </li>
                        }
                    }).collect_view()}
                </ul>
            }.into_any(),
        })}
        {admin.then(|| view! {
            <h3>"Reports"</h3>
            {move || reports.get().map(|list| match list {
                Err(e) => view! { <p class="auth-error">{error_text(e)}</p> }.into_any(),
                Ok(list) if list.is_empty() => view! { <p class="auth-note">"No reports. When someone reports another person, you see it here."</p> }.into_any(),
                Ok(list) => list.into_iter().map(|r| {
                    let id = r.id;
                    view! {
                        <div class="recovery report">
                            <p><b>{r.from}</b> " reported " <b>{r.about}</b> <span class="device-time">{format!(" {}", format_time(r.at_ms as u64))}</span></p>
                            <p>{r.reason}</p>
                            {r.lines.into_iter().map(|l| view! { <p class="report-line"><b>{l.name}</b> ": " {l.text}</p> }).collect_view()}
                            <button class="aero-btn small" on:click=move |_| spawn_local(async move {
                                let _ = close_report(id).await;
                                reports.refetch();
                            })>"Done, delete report"</button>
                        </div>
                    }
                }).collect_view().into_any(),
            })}
        })}
    }
}

#[cfg(test)]
mod tests {
    use super::links;

    #[test]
    fn web_addresses_become_links() {
        assert_eq!(links("no links"), [("no links", false)]);
        assert_eq!(links("see https://a.b/c?d=1, ok"), [("see ", false), ("https://a.b/c?d=1", true), (", ok", false)]);
        assert_eq!(links("(http://a.b)"), [("(", false), ("http://a.b", true), (")", false)]);
        assert_eq!(links("https://"), [("https://", false)]);
        assert_eq!(links("javascript:alert(1)"), [("javascript:alert(1)", false)]);
    }
}

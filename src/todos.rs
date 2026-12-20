//! The to-do list: a short checklist kept in the app database and shown as
//! a gadget on the desktop.

use crate::chat::error_text;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::{Deserialize, Serialize};

// ======================================================================
// Types shared by server and browser
// ======================================================================

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Todo {
    pub id: i64,
    pub text: String,
    pub done: bool,
}

/// Longest to-do accepted.
const MAX_CHARS: usize = 300;

/// Trims a to-do and checks its length. Used by the gadget and the server.
pub fn validate(text: &str) -> Result<String, String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return Err("Type something to do".into());
    }
    if text.chars().count() > MAX_CHARS {
        return Err(format!("That's too long ({MAX_CHARS} characters at most)"));
    }
    Ok(text)
}

// ======================================================================
// Server functions
// ======================================================================

#[server]
pub async fn list_todos() -> Result<Vec<Todo>, ServerFnError> {
    let user = crate::accounts::current_user().await?;
    crate::server::state().await?.db.todos(user.owner()).await.map_err(ServerFnError::new)
}

#[server]
pub async fn add_todo(text: String) -> Result<Todo, ServerFnError> {
    let text = validate(&text).map_err(ServerFnError::new)?;
    let user = crate::accounts::current_user().await?;
    crate::server::state().await?.db.add_todo(user.owner(), text).await.map_err(ServerFnError::new)
}

#[server]
pub async fn set_todo_done(id: i64, done: bool) -> Result<(), ServerFnError> {
    let user = crate::accounts::current_user().await?;
    crate::server::state().await?.db.set_todo_done(user.owner(), id, done).await.map_err(ServerFnError::new)
}

#[server]
pub async fn delete_todo(id: i64) -> Result<(), ServerFnError> {
    let user = crate::accounts::current_user().await?;
    crate::server::state().await?.db.delete_todo(user.owner(), id).await.map_err(ServerFnError::new)
}

#[server]
pub async fn clear_done_todos() -> Result<(), ServerFnError> {
    let user = crate::accounts::current_user().await?;
    crate::server::state().await?.db.clear_done_todos(user.owner()).await.map_err(ServerFnError::new)
}

// ======================================================================
// Gadget
// ======================================================================

/// The checklist itself; `gadgets.rs` gives it a frame on the desktop.
/// Changes show at once and are undone if the server refuses them.
/// The list on screen, shared so the gadget and the app show the same thing.
#[derive(Clone, Copy)]
pub struct Todos {
    list: RwSignal<Vec<Todo>>,
    loaded: RwSignal<bool>,
    error: RwSignal<Option<String>>,
}

impl Todos {
    pub fn new() -> Self {
        Self { list: RwSignal::new(Vec::new()), loaded: RwSignal::new(false), error: RwSignal::new(None) }
    }
}

impl Default for Todos {
    fn default() -> Self {
        Self::new()
    }
}

/// The list as an app of its own, for phones.
#[component]
pub fn TodoPage() -> impl IntoView {
    view! {
        <section class="pane todo-pane">
            <TodoList />
        </section>
    }
}

#[component]
pub fn TodoList() -> impl IntoView {
    let Todos { list: todos, loaded, error } = expect_context::<Todos>();
    let text = RwSignal::new(String::new());
    let busy = RwSignal::new(false);

    let load = move || {
        spawn_local(async move {
            match list_todos().await {
                Ok(list) => {
                    todos.try_set(list);
                    loaded.try_set(true);
                }
                Err(e) => {
                    error.try_set(Some(error_text(e)));
                }
            }
        });
    };
    load();

    // Runs a change the list already shows; if it fails, says so and goes
    // back to what the server has.
    let save = move |result: Result<(), ServerFnError>| {
        if let Err(e) = result {
            error.try_set(Some(error_text(e)));
            load();
        }
    };

    let add = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() || text.with_untracked(|t| t.trim().is_empty()) {
            return;
        }
        let checked = match validate(&text.get_untracked()) {
            Ok(t) => t,
            Err(e) => return error.set(Some(e)),
        };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            match add_todo(checked).await {
                Ok(todo) => {
                    text.try_set(String::new());
                    todos.try_update(|l| {
                        let at = l.iter().position(|t| t.done).unwrap_or(l.len());
                        l.insert(at, todo);
                    });
                }
                Err(e) => {
                    error.try_set(Some(error_text(e)));
                }
            }
            busy.try_set(false);
        });
    };

    let tick = move |id: i64, done: bool| {
        error.set(None);
        todos.update(|l| l.iter_mut().filter(|t| t.id == id).for_each(|t| t.done = done));
        spawn_local(async move { save(set_todo_done(id, done).await) });
    };
    let remove = move |id: i64| {
        error.set(None);
        todos.update(|l| l.retain(|t| t.id != id));
        spawn_local(async move { save(delete_todo(id).await) });
    };
    let clear_done = move |_| {
        error.set(None);
        todos.update(|l| l.retain(|t| !t.done));
        spawn_local(async move { save(clear_done_todos().await) });
    };

    let left = move || todos.with(|l| l.iter().filter(|t| !t.done).count());
    let any_done = move || todos.with(|l| l.iter().any(|t| t.done));

    view! {
        <div class="todo">
            <div class="todo-head">
                <h2>"To-do"</h2>
                <span class="todo-count">
                    {move || (loaded.get() && left() > 0).then(|| format!("{} left", left()))}
                </span>
            </div>
            <form class="todo-add" on:submit=add>
                <input
                    type="text"
                    placeholder="Add something to do"
                    aria-label="Add something to do"
                    autocomplete="off"
                    prop:value=move || text.get()
                    on:input=move |ev| text.set(event_target_value(&ev))
                />
                <button type="submit" aria-label="Add" title="Add" disabled=move || busy.get()>"+"</button>
            </form>
            {move || error.get().map(|e| view! { <p class="todo-error" role="alert">{e}</p> })}
            <ul class="todo-items">
                <For
                    each=move || todos.get()
                    key=|t| (t.id, t.done)
                    children=move |t| {
                        let id = t.id;
                        let label = format!("Delete “{}”", t.text);
                        view! {
                            <li class:done=t.done>
                                <label>
                                    <input type="checkbox" prop:checked=t.done on:change=move |ev| tick(id, event_target_checked(&ev)) />
                                    <span>{t.text.clone()}</span>
                                </label>
                                <button type="button" class="todo-remove" title="Delete" aria-label=label on:click=move |_| remove(id)>"×"</button>
                            </li>
                        }
                    }
                />
            </ul>
            <Show when=move || loaded.get() && todos.with(Vec::is_empty)>
                <p class="todo-empty">"Nothing to do. Enjoy the view."</p>
            </Show>
            <Show when=any_done>
                <button type="button" class="link-btn todo-clear" on:click=clear_done>"Clear finished"</button>
            </Show>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::validate;

    #[test]
    fn todos_are_tidied_and_bounded() {
        assert_eq!(validate("  water \n the  fern ").unwrap(), "water the fern");
        assert!(validate(" \t ").is_err());
        assert!(validate(&"é".repeat(300)).is_ok());
        assert!(validate(&"é".repeat(301)).is_err());
    }
}

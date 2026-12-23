//! Finds messages for the assistant in the Chat app. This runs in the
//! browser, the only place where they can be read, and only over chats where
//! everyone agreed to it. What it finds goes to the reader's model.

use crate::e2ee::{Body, Content, Item};
use crate::messaging::{FindMessages, Found, FoundLine};
use crate::notes::search_terms;
use std::collections::BTreeSet;

/// Most messages that match, and how many around each come along.
const HITS: usize = 12;
const AROUND: usize = 2;
/// Most messages when only a person or a time was asked for.
const RECENT: usize = 30;
/// Most text handed over, in characters, in all and for one message.
const MAX_CHARS: usize = 5000;
const MAX_LINE_CHARS: usize = 600;

/// One chat to look through: its id, title and lines, oldest first.
pub struct Source {
    pub id: String,
    pub title: String,
    pub items: Vec<Item>,
}

fn text_of(item: &Item) -> Option<(&str, bool)> {
    match &item.body {
        Body::Message(Content::Text(t)) => Some((t, false)),
        Body::Message(Content::Assistant { text, .. }) => Some((text, true)),
        _ => None,
    }
}

pub fn search(sources: &[Source], find: &FindMessages, blocked: &[i64]) -> Found {
    let words = find.words.trim().to_lowercase();
    let mut terms = search_terms(&words);
    if terms.is_empty() && !words.is_empty() {
        terms.push(words); // Only short or common words: look for them as they are.
    }
    let person = find.person.trim().to_lowercase();

    // Nothing is even looked at unless everyone had agreed when it was sent.
    let usable: Vec<Vec<&Item>> = sources
        .iter()
        .map(|s| s.items.iter().filter(|i| i.searchable && !blocked.contains(&i.user_id) && text_of(i).is_some()).collect())
        .collect();

    let mut hits: Vec<(usize, i64, usize, usize)> = Vec::new(); // score, time, chat, line
    for (c, lines) in usable.iter().enumerate() {
        let whole_chat = person.is_empty() || sources[c].title.to_lowercase().contains(&person);
        for (l, item) in lines.iter().enumerate() {
            let text = text_of(item).map(|(t, _)| t.to_lowercase()).unwrap_or_default();
            let score = terms.iter().filter(|t| text.contains(t.as_str())).count();
            let theirs = whole_chat || item.name.to_lowercase().contains(&person);
            if theirs && (terms.is_empty() || score > 0) && find.since_ms.is_none_or(|s| item.at_ms >= s) {
                hits.push((score, item.at_ms, c, l));
            }
        }
    }
    hits.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
    let (most, around) = if terms.is_empty() { (RECENT, 0) } else { (HITS, AROUND) };
    let mut more = hits.len() > most;
    hits.truncate(most);

    // The best ones first, each with what was said around it, while there's room.
    let mut room = MAX_CHARS;
    let mut taken = BTreeSet::new();
    let mut found = 0;
    'hits: for &(_, _, c, l) in &hits {
        let from = l.saturating_sub(around);
        let to = (l + around).min(usable[c].len() - 1);
        for n in std::iter::once(l).chain(from..=to) {
            if taken.contains(&(c, n)) {
                continue;
            }
            let size = text_of(usable[c][n]).map_or(0, |(t, _)| t.chars().count().min(MAX_LINE_CHARS));
            if size > room {
                more = true;
                break 'hits;
            }
            room -= size;
            taken.insert((c, n));
        }
        found += 1;
    }
    let lines = taken
        .into_iter()
        .map(|(c, n)| {
            let item = usable[c][n];
            let (text, assistant) = text_of(item).unwrap_or_default();
            FoundLine {
                chat_id: sources[c].id.clone(),
                chat: sources[c].title.clone(),
                name: item.name.clone(),
                at_ms: item.at_ms,
                text: text.chars().take(MAX_LINE_CHARS).collect(),
                assistant,
            }
        })
        .collect();
    Found { chats: sources.len(), found, lines, more }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(seq: i64, user_id: i64, text: &str) -> Item {
        let name = ["", "ana", "ben", "cat"][user_id as usize].to_string();
        Item { seq, at_ms: seq * 1000, user_id, name, body: Body::Message(Content::Text(text.into())), open: true, searchable: true }
    }
    fn chat(title: &str, items: Vec<Item>) -> Source {
        Source { id: title.into(), title: title.into(), items }
    }
    fn find(words: &str, person: &str) -> FindMessages {
        FindMessages { words: words.into(), person: person.into(), since_ms: None }
    }
    fn texts(f: &Found) -> Vec<&str> {
        f.lines.iter().map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn only_what_everyone_opened_is_found() {
        let closed = Item { searchable: false, ..item(2, 1, "dinner secret") };
        let sources = [chat("Trip", vec![item(1, 1, "dinner at eight"), closed, item(3, 2, "dinner is fine"), item(4, 3, "dinner, no")])];
        // The one in between isn't there as context either.
        assert_eq!(texts(&search(&sources, &find("dinner", ""), &[3])), ["dinner at eight", "dinner is fine"]);
        assert_eq!(texts(&search(&sources, &find("", ""), &[3])), ["dinner at eight", "dinner is fine"]);
        assert_eq!(search(&sources, &find("secret", ""), &[]).found, 0);
    }

    #[test]
    fn matches_come_with_what_was_said_around_them() {
        let lines = (1..=9).map(|n| item(n, 1 + n % 2, if n == 5 { "Where shall we have Dinner?" } else { "…" })).collect();
        let f = search(&[chat("Trip", lines)], &find("dinner plans", ""), &[]);
        assert_eq!((f.found, f.lines.len()), (1, 5));
        assert_eq!(f.lines[2].text, "Where shall we have Dinner?");
    }

    #[test]
    fn a_person_is_someone_or_their_chat() {
        let sources = [chat("ana", vec![item(1, 1, "hi"), item(2, 2, "hello")]), chat("Trip", vec![item(3, 1, "bags?"), item(4, 3, "packed")])];
        assert_eq!(texts(&search(&sources, &find("", "Ana"), &[])), ["hi", "hello", "bags?"]);
        assert_eq!(texts(&search(&sources, &FindMessages { since_ms: Some(3000), ..find("", "ana") }, &[])), ["bags?"]);
        assert_eq!(texts(&search(&sources, &find("ok", ""), &[])), Vec::<&str>::new());
        assert_eq!(texts(&search(&sources, &find("hi", "cat"), &[])), Vec::<&str>::new());
    }

    #[test]
    fn long_results_are_cut() {
        let lines = (1..=100).map(|n| item(n, 1, &"dinner ".repeat(300))).collect();
        let f = search(&[chat("Trip", lines)], &find("dinner", ""), &[]);
        assert!(f.more && !f.lines.is_empty());
        assert!(f.lines.iter().map(|l| l.text.chars().count()).sum::<usize>() <= MAX_CHARS);
        // The newest of equally good ones.
        assert_eq!(f.lines.last().unwrap().at_ms, 100_000);
    }
}

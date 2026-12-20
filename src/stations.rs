//! Server-only: looks up internet radio stations in Radio Browser, a free
//! directory kept by volunteers (https://www.radio-browser.info). The
//! browser plays the stations itself; the server never fetches them.

use crate::radio::Station;
use ammonia::Url;
use reqwest::header::USER_AGENT;
use serde::Deserialize;
use std::collections::HashSet;

/// Copies of the directory, tried in order. The first name picks any copy
/// that's up; the others are for when it picks badly.
const HOSTS: [&str; 3] = ["all.api.radio-browser.info", "de1.api.radio-browser.info", "fi1.api.radio-browser.info"];
/// The directory asks apps to say which they are.
const AGENT: &str = concat!("Terrarium/", env!("CARGO_PKG_VERSION"));
/// Most stations kept from one search.
const MAX_RESULTS: usize = 60;
const MAX_QUERY_CHARS: usize = 100;
const MAX_NAME_CHARS: usize = 80;
const MAX_URL_CHARS: usize = 2000;
const MAX_TAGS: usize = 3;

/// What to look for.
pub enum Find {
    Popular,
    Genre(String),
    /// Matches names, genres and countries.
    Text(String),
}

/// A station as the directory describes it (the fields used here).
#[derive(Deserialize)]
#[serde(default)]
#[derive(Default)]
struct Listed {
    stationuuid: String,
    name: String,
    url_resolved: String,
    homepage: String,
    tags: String,
    country: String,
    codec: String,
    bitrate: u32,
    hls: u8,
    clickcount: i64,
}

/// Finds stations, most listened to first. Errors are written for the user
/// to read.
pub async fn find(client: &reqwest::Client, what: Find) -> Result<Vec<Station>, String> {
    let lists = match what {
        Find::Popular => vec![ask(client, None).await?],
        Find::Genre(genre) => vec![ask(client, Some(("tag", &clip(&genre, MAX_QUERY_CHARS)))).await?],
        Find::Text(text) => {
            let text = clip(&text, MAX_QUERY_CHARS);
            let (names, genres, countries) = futures::join!(
                ask(client, Some(("name", &text))),
                ask(client, Some(("tag", &text))),
                ask(client, Some(("country", &text))),
            );
            // One failing is no reason to hide what the others found.
            let (found, failed): (Vec<_>, Vec<_>) = [names, genres, countries].into_iter().partition(Result::is_ok);
            if found.is_empty() {
                return Err(failed.into_iter().find_map(Result::err).unwrap_or_default());
            }
            found.into_iter().flatten().collect()
        }
    };
    Ok(merge(lists.into_iter().flatten().collect()))
}

async fn ask(client: &reqwest::Client, by: Option<(&str, &str)>) -> Result<Vec<Listed>, String> {
    let mut error = String::new();
    for host in HOSTS {
        let limit = (MAX_RESULTS * 2).to_string();
        let mut params = vec![("hidebroken", "true"), ("order", "clickcount"), ("reverse", "true"), ("limit", limit.as_str())];
        params.extend(by);
        let url = Url::parse_with_params(&format!("https://{host}/json/stations/search"), &params).map_err(|e| e.to_string())?;
        error = match client.get(url).header(USER_AGENT, AGENT).send().await {
            Ok(r) if r.status().is_success() => match r.json::<Vec<Listed>>().await {
                Ok(list) => return Ok(list),
                Err(_) => "The station directory sent an unexpected answer. Try again.".into(),
            },
            Ok(r) => format!("The station directory answered {}. Try again in a moment.", r.status()),
            Err(e) if e.is_timeout() => "The station directory took too long to answer. Try again.".into(),
            Err(_) => "Couldn't reach the station directory. Check your internet connection.".into(),
        };
    }
    Err(error)
}

/// Most listened to first, without repeats or stations browsers can't play.
fn merge(mut listed: Vec<Listed>) -> Vec<Station> {
    listed.sort_by_key(|s| std::cmp::Reverse(s.clickcount));
    let (mut ids, mut urls) = (HashSet::new(), HashSet::new());
    listed
        .into_iter()
        // HLS plays only in Safari.
        .filter(|s| s.hls == 0)
        .filter_map(|s| {
            tidy(Station {
                id: s.stationuuid,
                name: s.name,
                url: s.url_resolved,
                homepage: Some(s.homepage),
                tags: s.tags.split(',').map(str::to_string).collect(),
                country: s.country,
                codec: s.codec,
                bitrate: s.bitrate,
            })
        })
        .filter(|s| ids.insert(s.id.clone()) && urls.insert(s.url.clone()))
        .take(MAX_RESULTS)
        .collect()
}

/// Cleans up a station from the directory or from a browser. None if it
/// can't be played: no name, or an address that isn't a web stream.
pub fn tidy(s: Station) -> Option<Station> {
    let url = web_url(&s.url)?;
    let path = url.path().to_lowercase();
    if [".m3u", ".m3u8", ".pls", ".asx"].iter().any(|end| path.ends_with(end)) {
        return None;
    }
    // Many names are padded with symbols to sort first.
    let name = clip(s.name.trim_start_matches(|c: char| !c.is_alphanumeric()), MAX_NAME_CHARS);
    let id = clip(&s.id, 64);
    if name.is_empty() || id.is_empty() {
        return None;
    }
    let country = clip(&s.country, 60);
    Some(Station {
        id,
        name,
        url: url.to_string(),
        homepage: s.homepage.as_deref().and_then(web_url).map(|u| u.to_string()),
        tags: s.tags.iter().map(|t| clip(t, 24)).filter(|t| !t.is_empty()).take(MAX_TAGS).collect(),
        country: country.strip_prefix("The ").map(str::to_string).unwrap_or(country),
        codec: clip(&s.codec, 12).to_uppercase().replace("UNKNOWN", ""),
        bitrate: s.bitrate,
    })
}

fn web_url(text: &str) -> Option<Url> {
    let url = Url::parse(text.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.host_str().is_some() && url.as_str().len() <= MAX_URL_CHARS).then_some(url)
}

/// One line, at most `max` characters.
fn clip(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        return text;
    }
    let mut short: String = text.chars().take(max - 1).collect();
    short.truncate(short.trim_end().len());
    short + "…"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(id: &str, name: &str, url: &str, clicks: i64) -> Listed {
        Listed { stationuuid: id.into(), name: name.into(), url_resolved: url.into(), clickcount: clicks, ..Default::default() }
    }

    #[test]
    fn results_are_ranked_and_playable() {
        let found = merge(vec![
            listed("a", "Quiet", "https://a.example/live", 1),
            listed("b", "Loud", "http://b.example/live", 9),
            listed("b", "Loud", "http://b.example/live", 9),
            listed("c", "Same stream", "https://a.example/live", 0),
            listed("d", "List", "https://d.example/live.m3u?x=1", 50),
            listed("e", "Script", "javascript:alert(1)", 50),
            listed("f", " -- # ", "https://f.example/live", 50),
            Listed { hls: 1, ..listed("g", "Segments", "https://g.example/live", 50) },
        ]);
        assert_eq!(found.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Loud", "Quiet"]);
    }

    #[test]
    fn stations_are_tidied() {
        let s = tidy(Station {
            id: "x".into(),
            name: "-- # TOP\n 100 ".into(),
            url: "https://x.example/live".into(),
            homepage: Some("javascript:alert(1)".into()),
            tags: ["jazz", " ", "soul", "funk", "pop"].map(String::from).to_vec(),
            country: "The Netherlands".into(),
            codec: "unknown".into(),
            bitrate: 128,
        })
        .unwrap();
        assert_eq!((s.name.as_str(), s.country.as_str(), s.codec.as_str()), ("TOP 100", "Netherlands", ""));
        assert_eq!(s.tags, ["jazz", "soul", "funk"]);
        assert_eq!(s.homepage, None);
        assert_eq!(clip(&"é".repeat(100), 80).chars().count(), 80);
    }
}

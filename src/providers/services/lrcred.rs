use crate::{
    config::{PluginConfig, ProviderParams},
    ext::TrackInfoExt,
    providers::{LyricsProvider, ProviderLyrics, ProviderResult, http::Http},
    types::{Lyrics, LyricsKind},
};
use nd_pdk::lyrics::TrackInfo;
use serde::Deserialize;
use std::time::Duration;

const BASE_URL: &str = "https://lrc.red";

const APOSTROPHES: [char; 6] = ['\'', '\u{2018}', '\u{2019}', '\u{02BC}', '`', '\u{00B4}'];

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    hits: Vec<Hit>,
}

#[derive(Debug, Deserialize)]
struct Hit {
    isrc: String,
    #[serde(default)]
    artist: String,
    #[serde(default)]
    album: Option<String>,
    duration: Option<f32>,
}

pub struct LrcRed;

impl LrcRed {
    pub fn create(_: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Self)
    }

    fn search(&self, query: &str) -> ProviderResult<Vec<Hit>> {
        let response = Http::get(format!("{BASE_URL}/search.json"))
            .param("q", query)
            .send()?;

        match response.status {
            200 => response.json::<SearchResponse>("search").map(|r| r.hits),
            404 => Ok(Vec::new()),
            429 => Err(response.rate_limited()),
            _ => Err(response.unexpected_status("the search endpoint")),
        }
    }

    fn fetch_file(&self, isrc: &str, cfg: &PluginConfig) -> ProviderResult<Option<Lyrics>> {
        for kind in &cfg.lyrics_type_priority {
            let (extension, wrap): (&str, fn(String) -> Lyrics) = match kind {
                LyricsKind::Ttml => ("ttml", Lyrics::Ttml),
                LyricsKind::Lyricsfile => ("lyricsfile.yaml", Lyrics::Lyricsfile),
                LyricsKind::Lrc => ("lrc", Lyrics::Lrc),
                _ => continue,
            };

            let response = Http::get(format!("{BASE_URL}/s/{isrc}.{extension}")).send()?;

            match response.status {
                200 => {
                    let text = response.text();
                    if !text.trim().is_empty() {
                        return Ok(Some(wrap(text.into_owned())));
                    }
                }
                404 => {}
                429 => return Err(response.rate_limited()),
                _ => return Err(response.unexpected_status("the lyrics file")),
            }
        }

        Ok(None)
    }
}

/// Candidate search queries for a track, most specific first.
///
/// Providers may index a release under a different artist name than the local
/// tags (a stage name instead of the credited name, for example), so a single
/// `artist title` query can miss even when the exact recording is present. The
/// ladder keeps the specific query first and only widens it when that query
/// returns no matching hit.
fn queries(track: &TrackInfo) -> Vec<String> {
    let title = track.clean_title();
    let mut queries = Vec::new();

    if let Some(artist) = track.first_artist() {
        push_query(&mut queries, format!("{artist} {title}"));
    }

    push_query(&mut queries, title.clone());

    if !track.album.trim().is_empty() {
        push_query(&mut queries, format!("{title} {}", track.album.trim()));
    }

    queries
}

fn push_query(queries: &mut Vec<String>, query: String) {
    // Search misses words with an apostrophe inside, like "don't".
    let query = query.replace(APOSTROPHES, "");
    let query = query.split_whitespace().collect::<Vec<_>>().join(" ");

    if !query.is_empty() && !queries.contains(&query) {
        queries.push(query);
    }
}

#[cfg(test)]
mod alias_tests {
    use super::*;
    use nd_pdk::types::ArtistRef;

    fn track(artists: &[&str], title: &str, album: &str) -> TrackInfo {
        TrackInfo {
            title: title.to_string(),
            album: album.to_string(),
            artists: artists
                .iter()
                .map(|name| ArtistRef {
                    name: name.to_string(),
                    ..ArtistRef::default()
                })
                .collect(),
            ..TrackInfo::default()
        }
    }

    #[track_caller]
    fn check_queries(track: TrackInfo, expected: &[&str]) {
        assert_eq!(queries(&track), expected, "title {:?}", track.title);
    }

    #[test]
    fn the_most_specific_query_comes_first() {
        check_queries(
            track(&["Ye"], "FATHER (feat. Travis Scott)", "BULLY"),
            &["Ye FATHER", "FATHER", "FATHER BULLY"],
        );
    }

    #[test]
    fn a_missing_artist_still_yields_a_title_query() {
        check_queries(
            track(&[], "Off the Grid", "Donda"),
            &["Off the Grid", "Off the Grid Donda"],
        );
    }

    #[test]
    fn an_album_query_is_skipped_without_an_album() {
        check_queries(track(&["Ye"], "FATHER", "  "), &["Ye FATHER", "FATHER"]);
    }

    #[test]
    fn apostrophes_are_stripped_from_every_query() {
        check_queries(
            track(&["Guns N' Roses"], "Don't Cry", ""),
            &["Guns N Roses Dont Cry", "Dont Cry"],
        );
    }

    #[test]
    fn duplicate_queries_are_dropped() {
        check_queries(track(&[], "FATHER", ""), &["FATHER"]);
    }
}

impl LyricsProvider for LrcRed {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[LyricsKind::Ttml, LyricsKind::Lyricsfile, LyricsKind::Lrc]
    }

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>> {
        for query in queries(track) {
            let hit = self
                .search(&query)?
                .into_iter()
                .find(|hit| matches(track, cfg, hit));

            if let Some(hit) = hit {
                return Ok(self.fetch_file(&hit.isrc, cfg)?.map(Into::into));
            }
        }

        Ok(None)
    }
}

fn matches(track: &TrackInfo, cfg: &PluginConfig, hit: &Hit) -> bool {
    hit.duration.is_some_and(|d| {
        Duration::try_from_secs_f32(d)
            .is_ok_and(|d| track.matches_duration(d, cfg.duration_tolerance))
    }) && artist_matches(track, &hit.artist)
        && (!cfg.require_album_match || track.matches_album(hit.album.as_deref().unwrap_or("")))
}

fn artist_matches(track: &TrackInfo, artist: &str) -> bool {
    if !track.has_artist() {
        return true;
    }

    let artist = artist.to_lowercase();
    track.artists.iter().any(|a| {
        let name = a.name.trim().to_lowercase();
        !name.is_empty() && (artist.contains(&name) || name.contains(&artist))
    })
}

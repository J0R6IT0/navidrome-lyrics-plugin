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
    #[serde(default)]
    title: Option<String>,
    duration: Option<f32>,
}

pub struct LrcRed;

impl LrcRed {
    pub fn create(_: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Self)
    }

    fn search(&self, track: &TrackInfo) -> ProviderResult<Vec<Hit>> {
        let query = match track.first_artist() {
            Some(artist) => format!("{} {}", artist, track.clean_title()),
            None => track.clean_title(),
        }
        // Search misses words with an apostrophe inside, like "don't".
        .replace(APOSTROPHES, "");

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

impl LyricsProvider for LrcRed {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[LyricsKind::Ttml, LyricsKind::Lyricsfile, LyricsKind::Lrc]
    }

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>> {
        match self
            .search(track)?
            .into_iter()
            .find(|hit| matches(track, cfg, hit))
        {
            Some(hit) => Ok(self.fetch_file(&hit.isrc, cfg)?.map(Into::into)),
            None => Ok(None),
        }
    }
}

fn matches(track: &TrackInfo, cfg: &PluginConfig, hit: &Hit) -> bool {
    hit.duration.is_some_and(|d| {
        Duration::try_from_secs_f32(d)
            .is_ok_and(|d| track.matches_duration(d, cfg.duration_tolerance))
    }) && hit
        .title
        .as_deref()
        .is_none_or(|title| titles_match(&track.title, title))
        && artist_matches(track, &hit.artist)
        && (!cfg.require_album_match || track.matches_album(hit.album.as_deref().unwrap_or("")))
}

/// Compares the result title with the track title, ignoring the noise around
/// them: bracketed annotations such as "(feat. ...)" or "[Remastered]", a dash
/// suffix, case and punctuation.
///
/// Without this a result is accepted on duration and artist alone, so a search
/// that returns a different song by the same artist (or a cover with a similar
/// length) still wins.
fn titles_match(track_title: &str, hit_title: &str) -> bool {
    let mine = normalize_title(track_title);
    let theirs = normalize_title(hit_title);

    // A result without a usable title cannot be rejected, or providers that
    // omit the field would stop matching altogether.
    mine.is_empty()
        || theirs.is_empty()
        || mine == theirs
        || mine.contains(&theirs)
        || theirs.contains(&mine)
}

fn normalize_title(title: &str) -> String {
    let mut without_brackets = String::with_capacity(title.len());
    let mut depth = 0u32;

    for c in title.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => without_brackets.push(c),
            _ => {}
        }
    }

    without_brackets
        .split_whitespace()
        .take_while(|word| !matches!(*word, "-" | "‐" | "‒" | "–" | "—" | "―"))
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod title_tests {
    use super::*;

    #[track_caller]
    fn check(mine: &str, theirs: &str, expected: bool) {
        assert_eq!(titles_match(mine, theirs), expected, "{mine:?} vs {theirs:?}");
    }

    #[test]
    fn case_and_spacing_do_not_matter() {
        check("Off the Grid", "Off The Grid", true);
        check("FATHER", "FATHER", true);
    }

    #[test]
    fn annotations_do_not_matter() {
        check("Off the Grid", "Off the Grid (feat. Playboi Carti)", true);
        check("Song", "Song [Remastered 2020]", true);
        check("Song", "Song - Live", true);
    }

    #[test]
    fn different_songs_do_not_match() {
        check("FATHER", "Waves", false);
        check("PABLO", "Waves", false);
    }

    #[test]
    fn a_missing_title_never_rejects() {
        check("FATHER", "", true);
    }

    #[test]
    fn a_title_containing_the_other_matches() {
        check(
            "Father Stretch My Hands",
            "Father Stretch My Hands, Pt. 1",
            true,
        );
    }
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

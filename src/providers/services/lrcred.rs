use crate::{
    config::{PluginConfig, ProviderParams},
    ext::TrackInfoExt,
    format::lrc,
    providers::{LyricsProvider, ProviderLyrics, ProviderResult, http::Http},
    types::{Lyrics, LyricsKind},
};
use nd_pdk::lyrics::TrackInfo;
use serde::Deserialize;
use std::time::Duration;

const BASE_URL: &str = "https://lrc.red";

const APOSTROPHES: [char; 6] = ['\'', '\u{2018}', '\u{2019}', '\u{02BC}', '`', '\u{00B4}'];

pub struct LrcRed;

impl LrcRed {
    pub fn create(_: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Self)
    }
}

impl LyricsProvider for LrcRed {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[
            LyricsKind::Ttml,
            LyricsKind::Elrc,
            LyricsKind::Lyricsfile,
            LyricsKind::Lrc,
            LyricsKind::Plain,
        ]
    }

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>> {
        if let Some(isrc) = track.isrc()
            && fetch_song(isrc)?.is_some_and(|song| song.matches_duration(track, cfg))
            && let Some(lyrics) = fetch_preferred_lyrics(isrc, cfg)?
        {
            return Ok(Some(lyrics.into()));
        }

        let Some(song) = search(track)?
            .into_iter()
            .find(|song| song.matches(track, cfg))
        else {
            return Ok(None);
        };
        Ok(fetch_preferred_lyrics(&song.isrc, cfg)?.map(Into::into))
    }
}

fn fetch_song(isrc: &str) -> ProviderResult<Option<Song>> {
    let response = Http::get(format!("{BASE_URL}/s/{isrc}.json")).send()?;

    match response.status {
        200 => response.json("song").map(Some),
        404 => Ok(None),
        _ => Err(response.error("the song endpoint")),
    }
}

fn search(track: &TrackInfo) -> ProviderResult<Vec<Song>> {
    let response = Http::get(format!("{BASE_URL}/search.json"))
        .param("q", search_query(track))
        .send()?;

    match response.status {
        200 => response.json::<SearchResponse>("search").map(|r| r.hits),
        _ => Err(response.error("the search endpoint")),
    }
}

fn search_query(track: &TrackInfo) -> String {
    let title = track.clean_title();

    track
        .first_artist()
        .into_iter()
        .chain([title.as_str()])
        .flat_map(str::split_whitespace)
        // The search misses words with an apostrophe inside, like "don't",
        .map(|word| word.replace(APOSTROPHES, ""))
        // and finds nothing at all when the query has the word "with" (#56).
        .filter(|word| !word.is_empty() && !word.eq_ignore_ascii_case("with"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn fetch_preferred_lyrics(isrc: &str, cfg: &PluginConfig) -> ProviderResult<Option<Lyrics>> {
    let mut lrc = None;

    for &kind in &cfg.lyrics_type_priority {
        let lyrics = match kind {
            LyricsKind::Ttml => Some(Lyrics::Ttml(fetch_file(isrc, "ttml")?)),
            LyricsKind::Lyricsfile => {
                Some(Lyrics::Lyricsfile(fetch_file(isrc, "lyricsfile.yaml")?))
            }
            LyricsKind::Elrc | LyricsKind::Lrc | LyricsKind::Plain => {
                if lrc.is_none() {
                    lrc = Some(fetch_file(isrc, "lrc")?);
                }
                lrc.as_deref().and_then(|text| lrc_file_as(kind, text))
            }
            LyricsKind::Srt | LyricsKind::Instrumental => None,
        };

        if lyrics.is_some() {
            return Ok(lyrics);
        }
    }

    Ok(None)
}

fn fetch_file(isrc: &str, extension: &str) -> ProviderResult<String> {
    let response = Http::get(format!("{BASE_URL}/s/{isrc}.{extension}")).send()?;

    match response.status {
        200 => Ok(response.text().into_owned()),
        _ => Err(response.error("the lyrics file")),
    }
}

/// The `.lrc` file can hold ELRC, LRC and plain lyrics.
fn lrc_file_as(kind: LyricsKind, text: &str) -> Option<Lyrics> {
    let line_synced = lrc::strip_word_tags(text);

    match kind {
        LyricsKind::Elrc if line_synced != text => Some(Lyrics::Elrc(text.to_owned())),
        LyricsKind::Lrc if lrc::is_synced(text) => Some(Lyrics::Lrc(line_synced.into_owned())),
        LyricsKind::Plain if !lrc::is_synced(text) => {
            Some(Lyrics::Plain(lrc::sanitize(text).trim().to_owned()))
        }
        _ => None,
    }
}

#[derive(Deserialize)]
struct SearchResponse {
    hits: Vec<Song>,
}

#[derive(Deserialize)]
struct Song {
    isrc: String,
    title: String,
    artist: String,
    album: String,
    duration: f32,
}

impl Song {
    fn matches(&self, track: &TrackInfo, cfg: &PluginConfig) -> bool {
        self.matches_duration(track, cfg)
            && track.matches_title(&self.title)
            && track.matches_artist(&self.artist)
            && (!cfg.require_album_match || track.matches_album(&self.album))
    }

    fn matches_duration(&self, track: &TrackInfo, cfg: &PluginConfig) -> bool {
        Duration::try_from_secs_f32(self.duration)
            .is_ok_and(|duration| track.matches_duration(duration, cfg.duration_tolerance))
    }
}

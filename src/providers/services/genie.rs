use crate::{
    config::{PluginConfig, ProviderParams},
    ext::TrackInfoExt,
    format::lrc,
    providers::{LyricsProvider, ProviderError, ProviderLyrics, ProviderResult, http::Http},
    types::{Lyrics, LyricsKind},
};
use nd_pdk::lyrics::TrackInfo;
use serde::Deserialize;
use std::{collections::BTreeMap, time::Duration};

const SEARCH_URL: &str = "https://app.genie.co.kr/search/category/songs.json";
const LYRICS_URL: &str = "https://dn.genie.co.kr/app/purchase/get_msl.asp";
const MAX_PROBE: usize = 5;

pub struct Genie;

impl Genie {
    pub fn create(_: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Self)
    }
}

impl LyricsProvider for Genie {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[LyricsKind::Lrc, LyricsKind::Plain]
    }

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>> {
        let Some(artist) = track.first_artist() else {
            return Err(ProviderError::other("track has no artist"));
        };

        let title = track.clean_title();
        if title.is_empty() {
            return Ok(None);
        }

        let songs: Vec<Song> = search(&format!("{title} {artist}"))?
            .into_iter()
            .filter(|song| song.matches(track, cfg))
            .collect();

        for &kind in &cfg.lyrics_type_priority {
            let lyrics = match kind {
                LyricsKind::Lrc => songs
                    .iter()
                    .take(MAX_PROBE)
                    .find_map(|song| fetch_lrc(song.id).transpose())
                    .transpose()?
                    .map(Lyrics::Lrc),
                LyricsKind::Plain => songs.iter().find_map(Song::plain_lyrics).map(Lyrics::Plain),
                _ => None,
            };

            if lyrics.is_some() {
                return Ok(lyrics.map(Into::into));
            }
        }

        Ok(None)
    }
}

fn search(query: &str) -> ProviderResult<Vec<Song>> {
    let response = Http::get(SEARCH_URL)
        .browser()
        .param("query", query)
        .send()?;

    match response.status {
        200 => parse_songs(&response.json("search")?),
        _ => Err(response.error("the search")),
    }
}

/// Empty queries get `"searchResult": {}`.
fn parse_songs(body: &serde_json::Value) -> ProviderResult<Vec<Song>> {
    body.pointer("/searchResult/result/songs/items")
        .map_or(Ok(Vec::new()), Vec::deserialize)
        .map_err(|e| ProviderError::other(format!("failed to parse the search songs: {e}")))
}

/// Unknown ids get 200 with "NOT FOUND LYRICS", malformed ones 500.
fn fetch_lrc(id: u64) -> ProviderResult<Option<String>> {
    let response = Http::get(LYRICS_URL)
        .browser()
        .param("songid", id.to_string())
        .send()?;

    match response.status {
        200 => Ok(parse_lrc(&response.text())),
        500 => Ok(None),
        _ => Err(response.error("the lyrics endpoint")),
    }
}

fn parse_lrc(jsonp: &str) -> Option<String> {
    let json = jsonp.get(jsonp.find('{')?..=jsonp.rfind('}')?)?;
    let lines: BTreeMap<i64, String> = serde_json::from_str(json).ok()?;

    let lrc = lines
        .iter()
        .map(|(&ms, text)| format!("[{}]{}", lrc::format_timestamp(ms), text.trim()))
        .collect::<Vec<_>>()
        .join("\n");
    (!lrc.is_empty()).then_some(lrc)
}

#[derive(Deserialize)]
struct Song {
    #[serde(rename = "song_id")]
    id: u64,
    #[serde(rename = "song_name")]
    title: Name,
    #[serde(rename = "album_name")]
    album: Name,
    duration: Length,
    service_available: Services,
    lyrics: String,
}

#[derive(Deserialize)]
struct Name {
    original: String,
}

#[derive(Deserialize)]
struct Length {
    time: u64,
}

#[derive(Deserialize)]
struct Services {
    lyrics_service_yn: String,
}

impl Song {
    fn matches(&self, track: &TrackInfo, cfg: &PluginConfig) -> bool {
        self.service_available.lyrics_service_yn == "Y"
            && track.matches_duration(
                Duration::from_secs(self.duration.time),
                cfg.duration_tolerance,
            )
            && self.matches_title(track)
            && (!cfg.require_album_match || track.matches_album(&self.album.original))
    }

    /// Titles are often romanized or translated, and the search already requires the artist.
    fn matches_title(&self, track: &TrackInfo) -> bool {
        let title = &self.title.original;
        track.matches_title(title) || track.title_in_other_script(title)
    }

    fn plain_lyrics(&self) -> Option<String> {
        let lyrics = self.lyrics.replace("\r\n", "\n").replace("&nbsp;", " ");
        let lyrics = lyrics.trim();
        (!lyrics.is_empty()).then(|| lyrics.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn search_hit(fields: Value) -> Song {
        let mut hit = json!({
            "song_id": 1,
            "song_name": { "original": "Born to Run" },
            "album_name": { "original": "Born To Run" },
            "duration": { "text": "4:31", "time": 271 },
            "service_available": { "lyrics_service_yn": "Y" },
            "lyrics": "",
        });
        if let (Some(hit), Value::Object(fields)) = (hit.as_object_mut(), fields) {
            hit.extend(fields);
        }

        let body = json!({ "searchResult": { "result": { "songs": { "items": [hit] } } } });
        parse_songs(&body).unwrap().remove(0)
    }

    #[track_caller]
    fn check_match(title: &str, fields: Value, expected: bool) {
        let track = TrackInfo {
            title: title.to_string(),
            album: "Born to Run".to_string(),
            duration: 270.0,
            ..Default::default()
        };
        let cfg = PluginConfig {
            require_album_match: true,
            ..Default::default()
        };
        assert_eq!(search_hit(fields).matches(&track, &cfg), expected);
    }

    #[track_caller]
    fn check_plain(lyrics: &str, expected: Option<&str>) {
        let hit = search_hit(json!({ "lyrics": lyrics }));
        assert_eq!(hit.plain_lyrics().as_deref(), expected);
    }

    #[track_caller]
    fn check_lrc(jsonp: &str, expected: Option<&str>) {
        assert_eq!(parse_lrc(jsonp).as_deref(), expected);
    }

    #[test]
    fn matching_hits_are_accepted() {
        check_match("Born to Run", json!({}), true);
        check_match(
            "JUMP",
            json!({ "song_name": { "original": "뛰어(JUMP)" } }),
            true,
        );
        check_match(
            "マリーゴールド",
            json!({ "song_name": { "original": "Marigold" } }),
            true,
        );
    }

    #[test]
    fn mismatched_hits_are_skipped() {
        check_match("Born to Run", json!({ "duration": { "time": 300 } }), false);
        check_match(
            "Born to Run",
            json!({ "song_name": { "original": "This & That" } }),
            false,
        );
        check_match(
            "Born to Run",
            json!({ "album_name": { "original": "Live" } }),
            false,
        );
        check_match(
            "Born to Run",
            json!({ "service_available": { "lyrics_service_yn": "N" } }),
            false,
        );
    }

    #[test]
    fn empty_search_has_no_hits() {
        let songs = parse_songs(&json!({ "searchResult": {} })).unwrap();
        assert!(songs.is_empty());
    }

    #[test]
    fn plain_lyrics_are_cleaned() {
        check_plain(
            "In&nbsp;the day
At night
",
            Some(
                "In the day
At night",
            ),
        );
        check_plain(
            "
", None,
        );
    }

    #[test]
    fn lrc_is_sorted_and_trimmed() {
        check_lrc(
            r#"null({"9020":"second line","1040":" first line "});"#,
            Some(
                "[00:01.04]first line
[00:09.02]second line",
            ),
        );
    }

    #[test]
    fn missing_lrc_is_none() {
        check_lrc("null({});", None);
        check_lrc("NOT FOUND LYRICS", None);
        check_lrc("}x{", None);
    }
}

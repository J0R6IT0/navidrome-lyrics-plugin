use super::ChineseTranslation;
use crate::{
    config::{PluginConfig, ProviderParams},
    ext::TrackInfoExt,
    format::lrc,
    providers::{LyricsProvider, ProviderError, ProviderLyrics, ProviderResult, http::Http},
    types::{Lyrics, LyricsKind},
};
use extism_pdk::info;
use nd_pdk::lyrics::TrackInfo;
use serde::Deserialize;
use std::time::Duration;

mod yrc;

const SEARCH_URL: &str = "https://music.163.com/api/search/get";
const LYRICS_URL: &str = "https://music.163.com/api/song/lyric/v1";
const REFERER: &str = "https://music.163.com";

pub struct NetEase {
    translation: ChineseTranslation,
}

impl NetEase {
    pub fn create(params: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Self {
            translation: ChineseTranslation::from_params(params),
        })
    }
}

impl LyricsProvider for NetEase {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[LyricsKind::Lrc, LyricsKind::Elrc]
    }

    fn log_params(&self) -> Vec<(&'static str, String)> {
        self.translation.log_params()
    }

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>> {
        let Some(artist) = track.first_artist() else {
            return Err(ProviderError::other("track has no artist"));
        };

        let Some(song) = search_songs(format!("{artist} {}", track.title))?
            .into_iter()
            .find(|song| song.matches(track, cfg))
        else {
            return Ok(None);
        };

        let response = fetch_song_lyrics(song.id)?;
        if response.pure_music {
            info!("netease: track is instrumental");
            return Ok(Some(Lyrics::Instrumental.into()));
        }

        let elrc = response
            .yrc
            .text()
            .map(|yrc| yrc::to_enhanced_lrc(&yrc))
            .filter(|elrc| !elrc.is_empty());
        let lrc = response.lrc.text().filter(|lrc| lrc::is_synced(lrc));

        for kind in &cfg.lyrics_type_priority {
            let (lyrics, translation) = match kind {
                LyricsKind::Elrc if let Some(elrc) = elrc => (Lyrics::Elrc(elrc), &response.ytlrc),
                LyricsKind::Lrc if let Some(lrc) = lrc => (Lyrics::Lrc(lrc), &response.tlyric),
                _ => continue,
            };
            return Ok(Some(
                self.translation.add(cfg, lyrics, || translation.text()),
            ));
        }

        Ok(None)
    }
}

fn search_songs(query: String) -> ProviderResult<Vec<Song>> {
    let response = Http::get(SEARCH_URL)
        .browser()
        .header("Referer", REFERER)
        .param("s", query)
        .param("type", "1")
        .param("limit", "20")
        .send()?;

    match response.status {
        200 => Ok(response.json::<SearchResponse>("search")?.result.songs),
        _ => Err(response.error("the search endpoint")),
    }
}

fn fetch_song_lyrics(id: u64) -> ProviderResult<LyricsResponse> {
    let response = Http::get(LYRICS_URL)
        .browser()
        .header("Referer", REFERER)
        .param("id", id.to_string())
        .param("lv", "-1")
        .param("tv", "-1")
        .param("yv", "-1")
        .send()?;

    match response.status {
        200 => response.json("lyrics"),
        _ => Err(response.error("the lyrics endpoint")),
    }
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    result: SearchResult,
}

#[derive(Debug, Deserialize)]
struct SearchResult {
    #[serde(default)]
    songs: Vec<Song>,
}

#[derive(Debug, Deserialize)]
struct Song {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    artists: Vec<Artist>,
    #[serde(default)]
    album: Album,
    #[serde(default, rename = "duration")]
    duration_ms: u64,
}

impl Song {
    fn matches(&self, track: &TrackInfo, cfg: &PluginConfig) -> bool {
        track.matches_duration(
            Duration::from_millis(self.duration_ms),
            cfg.duration_tolerance,
        ) && (!cfg.require_album_match || track.matches_album(&self.album.name))
            && self.names_match(track)
    }

    fn names_match(&self, track: &TrackInfo) -> bool {
        let credits = self
            .artists
            .iter()
            .map(|artist| artist.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");

        track.matches_song(&self.name, &credits)
            || track.matches_title(&self.name) && self.credits_korean_artist_in_chinese(track)
    }

    // NetEase writes many Korean artists in Chinese characters (검정치마 → 黑裙子).
    fn credits_korean_artist_in_chinese(&self, track: &TrackInfo) -> bool {
        let has_hangul = |text: &str| text.chars().any(|c| matches!(c, '\u{AC00}'..='\u{D7AF}'));
        let has_han = |text: &str| text.chars().any(|c| matches!(c, '\u{4E00}'..='\u{9FFF}'));

        track.artists.iter().any(|artist| has_hangul(&artist.name))
            && self
                .artists
                .iter()
                .any(|artist| has_han(&artist.name) && !has_hangul(&artist.name))
    }
}

#[derive(Debug, Deserialize)]
struct Artist {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Default, Deserialize)]
struct Album {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LyricsResponse {
    #[serde(default)]
    lrc: LyricContent,
    #[serde(default)]
    yrc: LyricContent,
    #[serde(default)]
    tlyric: LyricContent,
    #[serde(default)]
    ytlrc: LyricContent,
    #[serde(default)]
    pure_music: bool,
}

#[derive(Debug, Default, Deserialize)]
struct LyricContent {
    lyric: Option<String>,
}

impl LyricContent {
    // Credit lines come as JSON objects.
    fn text(&self) -> Option<String> {
        let text = self
            .lyric
            .as_deref()?
            .lines()
            .filter(|line| !line.trim_start().starts_with('{'))
            .collect::<Vec<_>>()
            .join("\n");
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nd_pdk::types::ArtistRef;

    #[track_caller]
    fn check_names(tags: (&str, &str), found: (&str, &[&str]), expected: bool) {
        let track = TrackInfo {
            title: tags.0.to_string(),
            artists: vec![ArtistRef {
                name: tags.1.to_string(),
                ..ArtistRef::default()
            }],
            ..TrackInfo::default()
        };
        let song: Song = serde_json::from_value(serde_json::json!({
            "id": 1,
            "name": found.0,
            "artists": found.1.iter().map(|name| serde_json::json!({ "name": name })).collect::<Vec<_>>(),
        }))
        .unwrap();

        assert_eq!(song.names_match(&track), expected, "{tags:?} {found:?}");
    }

    #[test]
    fn names_must_match() {
        check_names(("Good Goodbye", "HWASA"), ("Good Goodbye", &["华莎"]), true);
        check_names(
            ("Floating", "TAEYEON"),
            ("Floating", &["Alina Baraz", "Khalid"]),
            false,
        );
        check_names(
            ("No Rules", "TAEYEON"),
            ("November Rain", &["Taeyeon"]),
            false,
        );
    }

    #[test]
    fn korean_artists_written_in_chinese() {
        check_names(("거리에서", "성시경"), ("거리에서", &["成始璄"]), true);
        check_names(("외사랑", "진영"), ("외사랑", &["珍荣", "최유리"]), true);
        check_names(("널", "이소라"), ("다른 노래", &["李素罗"]), false);
    }

    #[test]
    fn chinese_covers_are_rejected() {
        check_names(("七里香", "周杰倫"), ("七里香", &["天逸"]), false);
    }

    #[track_caller]
    fn check_text(lyric: &str, expected: Option<&str>) {
        let content = LyricContent {
            lyric: Some(lyric.to_string()),
        };
        assert_eq!(content.text().as_deref(), expected);
    }

    #[test]
    fn json_lines_are_stripped() {
        check_text(
            "{\"t\":0,\"c\":[{\"tx\":\"foo: \"}]}\n[00:28.15]foo\n[00:32.38]bar",
            Some("[00:28.15]foo\n[00:32.38]bar"),
        );
        check_text("Hello\nWorld", Some("Hello\nWorld"));
    }

    #[test]
    fn credits_only_is_none() {
        check_text("{\"t\":-1,\"c\":[{\"tx\":\"作词: \"}]}\n  ", None);
    }
}

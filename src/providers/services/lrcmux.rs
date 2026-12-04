use crate::{
    config::{PluginConfig, ProviderParams},
    ext::TrackInfoExt,
    format::{elrc, lrc},
    providers::{LyricsProvider, ProviderError, ProviderLyrics, ProviderResult, http::Http},
    types::{self, Lyrics, LyricsKind},
};
use nd_pdk::lyrics::TrackInfo;
use serde::Deserialize;
use std::time::Duration;

const DEFAULT_BASE_URL: &str = "https://api.lrcmux.dev";
const KNOWN_SOURCES: &[&str] = &["deezer", "genius", "kugou", "lrclib", "netease", "ytmusic"];

pub struct Lrcmux {
    base_url: String,
    sources: Option<String>,
}

impl Lrcmux {
    pub fn create(params: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Self {
            base_url: params.base_url(DEFAULT_BASE_URL),
            sources: allowed_sources(params.get("sources")),
        })
    }

    fn find(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
        sources: &str,
    ) -> ProviderResult<Option<GetResponse>> {
        let url = format!("{}/get", self.base_url);

        if let Some(isrc) = track.isrc() {
            match send(Http::get(&url).param("isrc", isrc), sources) {
                Ok(Some(found)) if ensure_matches(track, &found.track, cfg).is_ok() => {
                    return Ok(Some(found));
                }
                Err(rate_limited @ ProviderError::RateLimited { .. }) => return Err(rate_limited),
                _ => {}
            }
        }

        let Some(artist) = track.first_artist() else {
            return Err(ProviderError::other("track has no artist"));
        };

        let search = Http::get(url)
            .param("artist", artist)
            .param("title", &track.title)
            .param("album", &track.album)
            .param("duration", track.duration().as_secs().to_string());

        let found = send(search, sources)?;
        if let Some(found) = &found {
            ensure_matches(track, &found.track, cfg)?;
        }
        Ok(found)
    }
}

impl LyricsProvider for Lrcmux {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[LyricsKind::Elrc, LyricsKind::Lrc, LyricsKind::Plain]
    }

    fn log_params(&self) -> Vec<(&'static str, String)> {
        let mut params = vec![("baseUrl", self.base_url.clone())];
        if let Some(sources) = &self.sources {
            params.push(("sources", sources.clone()));
        }
        params
    }

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>> {
        let Some(sources) = &self.sources else {
            return Ok(None);
        };

        let found = self.find(track, cfg, sources)?;
        Ok(found
            .and_then(|found| found.to_lyrics(&cfg.lyrics_type_priority))
            .map(Into::into))
    }
}

fn allowed_sources(configured: Option<&str>) -> Option<String> {
    let configured: Vec<&str> = configured
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|source| !source.is_empty())
        .collect();

    let allowed: Vec<&str> = KNOWN_SOURCES
        .iter()
        .copied()
        .filter(|known| configured.is_empty() || configured.contains(known))
        .collect();

    (!allowed.is_empty()).then(|| allowed.join(","))
}

fn send(request: Http, sources: &str) -> ProviderResult<Option<GetResponse>> {
    let response = request.param("sources", sources).send()?;
    let found: GetResponse = match response.status {
        200 => response.json("get")?,
        404 => return Ok(None),
        _ => return Err(response.error("the get endpoint")),
    };

    let source = &found.meta.source.id;
    if !sources.split(',').any(|requested| requested == source) {
        return Err(ProviderError::other(format!(
            "got lyrics from '{source}', which was not requested"
        )));
    }
    Ok(Some(found))
}

fn ensure_matches(track: &TrackInfo, found: &Track, cfg: &PluginConfig) -> ProviderResult<()> {
    if !track.matches_duration(Duration::from_secs(found.duration), cfg.duration_tolerance) {
        return Err(ProviderError::other(format!(
            "duration mismatch: expected {}s ±{}s, got {}s",
            track.duration().as_secs(),
            cfg.duration_tolerance.as_secs(),
            found.duration
        )));
    }

    if cfg.require_album_match && !track.matches_album(&found.album) {
        return Err(ProviderError::other(format!(
            "album mismatch: expected '{}', got '{}'",
            track.album, found.album
        )));
    }
    Ok(())
}

#[derive(Deserialize)]
struct GetResponse {
    track: Track,
    meta: Meta,
    lines: Vec<Line>,
}

impl GetResponse {
    fn to_lyrics(&self, order: &[LyricsKind]) -> Option<Lyrics> {
        if self.meta.instrumental {
            return Some(Lyrics::Instrumental);
        }

        let lines = &self.lines;
        order.iter().find_map(|kind| match (kind, self.meta.level) {
            (LyricsKind::Elrc, SyncLevel::Word) => Some(Lyrics::Elrc(render_elrc(lines))),
            (LyricsKind::Lrc, SyncLevel::Word | SyncLevel::Line) => {
                Some(Lyrics::Lrc(render_lrc(lines)))
            }
            (LyricsKind::Plain, _) => Some(Lyrics::Plain(render_plain(lines))),
            _ => None,
        })
    }
}

#[derive(Deserialize)]
struct Track {
    duration: u64,
    album: String,
}

#[derive(Deserialize)]
struct Meta {
    level: SyncLevel,
    source: Source,
    #[serde(default)]
    instrumental: bool,
}

#[derive(Deserialize)]
struct Source {
    id: String,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum SyncLevel {
    Word,
    Line,
    None,
}

#[derive(Deserialize)]
struct Line {
    text: String,
    start: Option<i64>,
    #[serde(default)]
    words: Vec<Word>,
}

#[derive(Deserialize)]
struct Word {
    text: String,
    start: i64,
    end: i64,
}

fn render_elrc(lines: &[Line]) -> String {
    lines
        .iter()
        .filter_map(|line| {
            let words: Vec<types::Word> = line
                .words
                .iter()
                .map(|word| types::Word::new(word.text.as_str(), word.start, word.end))
                .collect();
            elrc::render_line(line.start?, &words)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_lrc(lines: &[Line]) -> String {
    lines
        .iter()
        .filter_map(|line| {
            Some(format!(
                "[{}] {}",
                lrc::format_timestamp(line.start?),
                line.text
            ))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_plain(lines: &[Line]) -> String {
    lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use LyricsKind::{Elrc, Lrc, Plain, Srt, Ttml};

    const ALL_KINDS: &[LyricsKind] = &[Elrc, Lrc, Plain];
    const ALL_SOURCES: &str = "deezer,genius,kugou,lrclib,netease,ytmusic";

    const WORD_SYNCED: &str = r#"[
        {"text": "Is this", "start": 570, "end": 1500, "words": [
            {"text": "Is ", "start": 570, "end": 770},
            {"text": "this", "start": 770, "end": 1070}
        ]},
        {"text": "", "start": 1500, "end": 9000},
        {"text": "real", "start": 9000, "end": 9600, "words": [
            {"text": "real", "start": 9000, "end": 9400}
        ]}
    ]"#;

    const LINE_SYNCED: &str = r#"[
        {"text": "Is this", "start": 570, "end": 1500},
        {"text": "", "start": 1500, "end": 9000},
        {"text": "real", "start": 9000, "end": 9600}
    ]"#;

    const UNSYNCED: &str = r#"[{"text": "Is this"}, {"text": ""}, {"text": "real"}]"#;

    fn response(level: &str, lines: &str) -> String {
        format!(
            r#"{{
                "track": {{"duration": 180, "album": ""}},
                "meta": {{"source": {{"id": "kugou"}}, "level": "{level}"}},
                "lines": {lines}
            }}"#
        )
    }

    #[track_caller]
    fn check(response: &str, order: &[LyricsKind], expected: Option<Lyrics>) {
        let response: GetResponse = serde_json::from_str(response).unwrap();
        assert_eq!(response.to_lyrics(order), expected);
    }

    #[test]
    fn word_synced_lyrics_become_elrc() {
        check(
            &response("word", WORD_SYNCED),
            ALL_KINDS,
            Some(Lyrics::Elrc(
                "[00:00.57]<00:00.57>Is <00:00.77>this<00:01.07>\n\
                 [00:09.00]<00:09.00>real<00:09.40>"
                    .into(),
            )),
        );
    }

    #[test]
    fn line_synced_lyrics_become_lrc() {
        check(
            &response("line", LINE_SYNCED),
            ALL_KINDS,
            Some(Lyrics::Lrc(
                "[00:00.57] Is this\n[00:01.50] \n[00:09.00] real".into(),
            )),
        );
    }

    #[test]
    fn unsynced_lyrics_become_plain() {
        check(
            &response("none", UNSYNCED),
            ALL_KINDS,
            Some(Lyrics::Plain("Is this\n\nreal".into())),
        );
    }

    #[test]
    fn types_are_tried_in_the_configured_order() {
        check(
            &response("word", WORD_SYNCED),
            &[Ttml, Lrc, Elrc],
            Some(Lyrics::Lrc(
                "[00:00.57] Is this\n[00:01.50] \n[00:09.00] real".into(),
            )),
        );
        check(
            &response("word", WORD_SYNCED),
            &[Plain, Elrc],
            Some(Lyrics::Plain("Is this\n\nreal".into())),
        );
        check(&response("word", WORD_SYNCED), &[Ttml, Srt], None);
    }

    #[test]
    fn types_above_the_sync_level_are_skipped() {
        check(
            &response("line", LINE_SYNCED),
            &[Elrc, Plain],
            Some(Lyrics::Plain("Is this\n\nreal".into())),
        );
        check(&response("none", UNSYNCED), &[Elrc, Lrc], None);
    }

    #[test]
    fn instrumental_tracks_need_no_lines() {
        check(
            r#"{
                "track": {"duration": 180, "album": ""},
                "meta": {"source": {"id": "deezer"}, "level": "none", "instrumental": true},
                "lines": []
            }"#,
            ALL_KINDS,
            Some(Lyrics::Instrumental),
        );
    }

    #[track_caller]
    fn check_sources(configured: Option<&str>, expected: Option<&str>) {
        assert_eq!(
            allowed_sources(configured).as_deref(),
            expected,
            "{configured:?}"
        );
    }

    #[test]
    fn sources_default_to_all_known_ones() {
        check_sources(None, Some(ALL_SOURCES));
        check_sources(Some(" , , "), Some(ALL_SOURCES));
    }

    #[test]
    fn unknown_and_repeated_sources_are_dropped() {
        check_sources(
            Some("ytmusic, kugou,kugou,musixmatch"),
            Some("kugou,ytmusic"),
        );
        check_sources(Some("musixmatch"), None);
    }
}

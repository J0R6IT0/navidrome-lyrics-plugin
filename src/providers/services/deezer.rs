// Deezer lyrics provider based on the work in lrcmux
// (https://github.com/f1nniboy/lrcmux/tree/main/internal/providers/deezer)

use crate::{
    config::{PluginConfig, ProviderParams},
    ext::TrackInfoExt,
    format::{elrc, lrc},
    providers::{
        LyricsProvider, ProviderError, ProviderLyrics, ProviderResult, TokenError, http::Http,
        with_cached_token,
    },
    types::{Lyrics, LyricsKind, Word},
};
use extism_pdk::info;
use nd_pdk::lyrics::TrackInfo;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use std::time::Duration;

const API_URL: &str = "https://api.deezer.com";
const AUTH_URL: &str = "https://auth.deezer.com/login/anonymous?jo=p&rto=c&i=c";
const PIPE_URL: &str = "https://pipe.deezer.com/api";

const TOKEN_CACHE_KEY: &str = "deezer:token";
const TOKEN_TTL_SECS: i64 = 5 * 60;

const SEARCH_LIMIT: &str = "50";

const ERROR_QUOTA_EXCEEDED: i64 = 4;
const ERROR_NO_DATA: i64 = 800;

const LYRICS_BLOCK_RETRY_SECS: i64 = 60 * 60;

const LYRICS_QUERY: &str = "query GetLyrics($trackId: String!) {
  track(trackId: $trackId) {
    lyrics {
      text
      synchronizedWordByWordLines { start words { start end word } }
      synchronizedLines { line lineTranslated milliseconds }
    }
  }
}";

const TRANSLATIONS_QUERY: &str = "query GetTranslations($trackId: String!) {
  track(trackId: $trackId) {
    lyrics {
      text
      synchronizedLines { line lineTranslated milliseconds }
    }
  }
}";

const ENGLISH: &str = "en-US";

/// Line and word timings that are further apart than this usually mean a bad
/// word-sync. In that case we use the line-synced version.
const MAX_MEDIAN_DESYNC_MS: u64 = 2000;

const WORD_END_EXTENSION_MS: i64 = 300;

pub struct Deezer {
    translation_language: Option<String>,
}

impl Deezer {
    pub fn create(params: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Deezer {
            translation_language: params.choice("translationLanguage"),
        })
    }
}

impl LyricsProvider for Deezer {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[LyricsKind::Elrc, LyricsKind::Lrc, LyricsKind::Plain]
    }

    fn log_params(&self) -> Vec<(&'static str, String)> {
        self.translation_language
            .iter()
            .map(|lang| ("translationLanguage", lang.clone()))
            .collect()
    }

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>> {
        let Some(track_id) = find_track_id(track, cfg)? else {
            return Ok(None);
        };

        let translation_language = self
            .translation_language
            .as_deref()
            .filter(|_| cfg.wants(LyricsKind::Ttml));

        let lyrics = with_cached_token(TOKEN_CACHE_KEY, TOKEN_TTL_SECS, fetch_token, |token| {
            request_lyrics(track_id, token, translation_language)
        })?;

        Ok(lyrics.and_then(|lyrics| lyrics.into_provider_lyrics(cfg, translation_language)))
    }
}

fn find_track_id(track: &TrackInfo, cfg: &PluginConfig) -> ProviderResult<Option<i64>> {
    let matches_duration =
        |found: &ApiTrack| track.matches_duration(found.duration(), cfg.duration_tolerance);

    if let Some(isrc) = track.isrc()
        && let Some(found) = api_get::<ApiTrack>(
            Http::get(format!("{API_URL}/track/isrc:{isrc}")),
            "isrc lookup",
        )?
        && found.readable
        && matches_duration(&found)
    {
        return Ok(Some(found.id));
    }

    let Some(artist) = track.first_artist() else {
        return Err(ProviderError::other("track has no artist"));
    };

    let search = Http::get(format!("{API_URL}/search/track"))
        .param("q", format!("{artist} {}", track.title))
        .param("limit", SEARCH_LIMIT);

    Ok(api_get::<SearchResponse>(search, "search")?
        .into_iter()
        .flat_map(|response| response.data)
        .filter(matches_duration)
        .filter(|found| !cfg.require_album_match || track.matches_album(&found.album.title))
        .min_by_key(|found| found.duration().abs_diff(track.duration()))
        .map(|found| found.id))
}

fn api_get<T: DeserializeOwned>(request: Http, what: &str) -> ProviderResult<Option<T>> {
    match fetch_json(request, what)? {
        ApiResponse::Ok(value) => Ok(Some(value)),
        ApiResponse::Error { error } if error.code == ERROR_NO_DATA => Ok(None),
        ApiResponse::Error { error } => Err(error.into()),
    }
}

fn fetch_json<T: DeserializeOwned>(request: Http, what: &str) -> ProviderResult<T> {
    let response = request.browser().send()?;
    match response.status {
        200 => response.json(what),
        403 => Err(response.rate_limited()),
        _ => Err(response.error(what)),
    }
}

fn fetch_token() -> ProviderResult<String> {
    let auth: AuthResponse = fetch_json(Http::get(AUTH_URL), "auth")?;
    Ok(auth.jwt)
}

fn request_lyrics(
    track_id: i64,
    token: &str,
    translation_language: Option<&str>,
) -> Result<Option<LyricsData>, TokenError> {
    let Some(mut lyrics) = query_lyrics(LYRICS_QUERY, track_id, token, translation_language)?
    else {
        return Ok(None);
    };

    if let Some(lang) = translation_language
        && !lang.starts_with("en")
        && lyrics.has_translation()
        && query_lyrics(TRANSLATIONS_QUERY, track_id, token, Some(ENGLISH))?
            .is_some_and(|english| english.translations().eq(lyrics.translations()))
    {
        info!("deezer: no {lang} translation, discarding the english one served instead");
        lyrics.discard_translation();
    }

    Ok(Some(lyrics))
}

fn query_lyrics(
    query: &str,
    track_id: i64,
    token: &str,
    translation_language: Option<&str>,
) -> Result<Option<LyricsData>, TokenError> {
    let body = json!({ "query": query, "variables": { "trackId": track_id.to_string() } });

    let mut request = Http::post(PIPE_URL)
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .body(body.to_string().into_bytes());

    if let Some(lang) = translation_language {
        request = request.header("Accept-Language", lang);
    }

    let response: GraphQlResponse = fetch_json(request, "lyrics")?;

    for error in response.errors {
        match error.extensions.kind.as_str() {
            "LyricsNotFoundError" | "TrackNotFoundError" => {}
            "JwtTokenExpiredError" | "JwtTokenInvalidError" => return Err(TokenError::Rejected),
            "LyricsContentNotAvailableError" => {
                return Err(ProviderError::rate_limited(Some(LYRICS_BLOCK_RETRY_SECS)).into());
            }
            kind => {
                let message = format!("deezer graphql error {kind}: {}", error.message);
                return Err(ProviderError::other(message).into());
            }
        }
    }

    Ok(response
        .data
        .and_then(|data| data.track)
        .and_then(|track| track.lyrics))
}

impl LyricsData {
    fn translations(&self) -> impl Iterator<Item = Option<&str>> {
        self.lines
            .iter()
            .flatten()
            .map(|line| line.translation.as_deref())
    }

    fn has_translation(&self) -> bool {
        self.translations().flatten().any(|t| !t.is_empty())
    }

    fn discard_translation(&mut self) {
        for line in self.lines.iter_mut().flatten() {
            line.translation = None;
        }
    }

    fn into_provider_lyrics(
        self,
        cfg: &PluginConfig,
        translation_language: Option<&str>,
    ) -> Option<ProviderLyrics> {
        let translation_language = translation_language.filter(|_| self.has_translation());
        let word_lines = self.word_lines.unwrap_or_default();
        let lines = self.lines.unwrap_or_default();

        let aligned = lines.len() == word_lines.len();
        let lrc_usable = cfg.wants(LyricsKind::Lrc) && !lines.is_empty();
        let elrc_usable = cfg.wants(LyricsKind::Elrc)
            && !word_lines.is_empty()
            && !(aligned && median_desync_ms(&lines, &word_lines) >= MAX_MEDIAN_DESYNC_MS);
        let translation_needs_lrc = !aligned && translation_language.is_some() && lrc_usable;

        if elrc_usable && !translation_needs_lrc {
            let elrc = Lyrics::Elrc(render_elrc(&word_lines));
            let starts = word_lines.iter().map(|word_line| word_line.start);
            let lang = translation_language.filter(|_| aligned);
            return Some(with_translation(elrc, &lines, starts, lang));
        }

        if lrc_usable {
            let lrc = Lyrics::Lrc(render_lrc(&lines));
            let starts = lines.iter().map(|line| line.start);
            return Some(with_translation(lrc, &lines, starts, translation_language));
        }

        (cfg.wants(LyricsKind::Plain) && !self.text.trim().is_empty())
            .then(|| Lyrics::Plain(self.text).into())
    }
}

fn median_desync_ms(lines: &[SyncedLine], word_lines: &[WordLine]) -> u64 {
    let mut desyncs: Vec<u64> = lines
        .iter()
        .zip(word_lines)
        .map(|(line, word_line)| word_line.start.abs_diff(line.start))
        .collect();
    desyncs.sort_unstable();

    let middle = desyncs.len() / 2;
    if desyncs.len().is_multiple_of(2) {
        u64::midpoint(desyncs[middle - 1], desyncs[middle])
    } else {
        desyncs[middle]
    }
}

fn render_elrc(word_lines: &[WordLine]) -> String {
    let next_line_starts = word_lines.iter().skip(1).map(|line| Some(line.start));
    word_lines
        .iter()
        .zip(next_line_starts.chain([None]))
        .filter_map(|(line, next_line_start)| {
            let next_starts = line.words.iter().skip(1).map(|word| Some(word.start));
            let words: Vec<Word> = line
                .words
                .iter()
                .zip(next_starts.chain([next_line_start]))
                .enumerate()
                .map(|(i, (word, next_start))| {
                    let separator = if i + 1 < line.words.len() { " " } else { "" };
                    let text = format!("{}{separator}", word.text);
                    Word::new(text, word.start, word.sung_end(next_start))
                })
                .collect();
            elrc::render_line(line.start, &words)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_lrc(lines: &[SyncedLine]) -> String {
    lines
        .iter()
        .map(|line| lrc_line(line.start, &line.text))
        .collect::<Vec<_>>()
        .join("\n")
}

fn with_translation(
    lyrics: Lyrics,
    lines: &[SyncedLine],
    starts: impl Iterator<Item = i64>,
    lang: Option<&str>,
) -> ProviderLyrics {
    let lyrics = ProviderLyrics::from(lyrics);
    let Some(lang) = lang else {
        return lyrics;
    };

    let translation = lines
        .iter()
        .zip(starts)
        .filter_map(|(line, start)| Some(lrc_line(start, line.translation.as_deref()?)))
        .collect::<Vec<_>>()
        .join("\n");
    lyrics.with_translation(translation, lang.into())
}

fn lrc_line(start_ms: i64, text: &str) -> String {
    format!("[{}]{text}", lrc::format_timestamp(start_ms))
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ApiResponse<T> {
    Error { error: ApiError },
    Ok(T),
}

#[derive(Deserialize)]
struct ApiError {
    #[serde(rename = "type")]
    kind: String,
    message: String,
    code: i64,
}

impl From<ApiError> for ProviderError {
    fn from(error: ApiError) -> Self {
        match error.code {
            ERROR_QUOTA_EXCEEDED => ProviderError::rate_limited(None),
            _ => ProviderError::other(format!("deezer error {}: {}", error.kind, error.message)),
        }
    }
}

#[derive(Deserialize)]
struct SearchResponse {
    data: Vec<ApiTrack>,
}

#[derive(Deserialize)]
struct ApiTrack {
    id: i64,
    duration: u64,
    album: ApiAlbum,
    /// Unreadable tracks almost never have lyrics.
    readable: bool,
}

impl ApiTrack {
    fn duration(&self) -> Duration {
        Duration::from_secs(self.duration)
    }
}

#[derive(Deserialize)]
struct ApiAlbum {
    title: String,
}

#[derive(Deserialize)]
struct AuthResponse {
    jwt: String,
}

#[derive(Deserialize)]
struct GraphQlResponse {
    data: Option<GraphQlData>,
    #[serde(default)]
    errors: Vec<GraphQlError>,
}

#[derive(Deserialize)]
struct GraphQlData {
    track: Option<GraphQlTrack>,
}

#[derive(Deserialize)]
struct GraphQlTrack {
    lyrics: Option<LyricsData>,
}

#[derive(Deserialize)]
struct GraphQlError {
    message: String,
    extensions: GraphQlErrorExtensions,
}

#[derive(Deserialize)]
struct GraphQlErrorExtensions {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct LyricsData {
    text: String,
    #[serde(rename = "synchronizedWordByWordLines")]
    word_lines: Option<Vec<WordLine>>,
    #[serde(rename = "synchronizedLines")]
    lines: Option<Vec<SyncedLine>>,
}

#[derive(Deserialize)]
struct WordLine {
    start: i64,
    words: Vec<SyncedWord>,
}

#[derive(Deserialize)]
struct SyncedWord {
    #[serde(rename = "word")]
    text: String,
    start: i64,
    end: i64,
}

impl SyncedWord {
    /// Words end early, so extend them up to [`WORD_END_EXTENSION_MS`].
    fn sung_end(&self, next_start: Option<i64>) -> i64 {
        let end = self.end + WORD_END_EXTENSION_MS;
        next_start.map_or(end, |next| end.min(next)).max(self.end)
    }
}

#[derive(Deserialize)]
struct SyncedLine {
    #[serde(rename = "line")]
    text: String,
    #[serde(rename = "lineTranslated")]
    translation: Option<String>,
    #[serde(rename = "milliseconds")]
    start: i64,
}

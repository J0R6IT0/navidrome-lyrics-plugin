use crate::{
    config::{PluginConfig, ProviderParams},
    ext::TrackInfoExt,
    providers::{
        LyricsProvider, ProviderError, ProviderLyrics, ProviderResult, TokenError, http::Http,
        with_cached_token,
    },
    types::{Lyrics, LyricsKind},
};
use extism_pdk::info;
use nd_pdk::{host::cache, lyrics::TrackInfo};
use regex::Regex;
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    hash::{DefaultHasher, Hasher},
    time::Duration,
};

const WEB_URL: &str = "https://music.apple.com";
const API_URL: &str = "https://amp-api.music.apple.com/v1";

const SEARCH_LIMIT: &str = "25";

const DEV_TOKEN_CACHE_KEY: &str = "applemusic:dev-token";
const DEV_TOKEN_TTL_SECS: i64 = 7 * 24 * 3600;
const STOREFRONT_CACHE_PREFIX: &str = "applemusic:storefront:";
const STOREFRONT_TTL_SECS: i64 = 30 * 24 * 3600;

pub struct AppleMusic {
    media_user_token: Option<String>,
    translation_language: Option<String>,
    romanization_script: Option<String>,
    skip_machine_translations: bool,
}

impl AppleMusic {
    pub fn create(params: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Self {
            media_user_token: params.get("mediaUserToken").map(str::to_string),
            translation_language: params.choice("translationLanguage"),
            romanization_script: params.choice("romanizationScript"),
            skip_machine_translations: params.flag("skipMachineTranslations"),
        })
    }
}

impl LyricsProvider for AppleMusic {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[LyricsKind::Ttml]
    }

    fn log_params(&self) -> Vec<(&'static str, String)> {
        let skip = self.skip_machine_translations.then(|| "true".to_string());

        [
            ("translationLanguage", self.translation_language.clone()),
            ("romanizationScript", self.romanization_script.clone()),
            ("skipMachineTranslations", skip),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key, value?)))
        .collect()
    }

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>> {
        let Some(media_user_token) = self.media_user_token.as_deref() else {
            return Err(ProviderError::other(
                "a media-user-token is required, configure it in the provider settings",
            ));
        };

        let ttml = with_cached_token(
            DEV_TOKEN_CACHE_KEY,
            DEV_TOKEN_TTL_SECS,
            fetch_dev_token,
            |dev_token| {
                let session = Session {
                    dev_token,
                    media_user_token,
                };
                self.fetch_ttml(&session, track, cfg)
            },
        )?;

        Ok(ttml.map(|ttml| Lyrics::Ttml(ttml).into()))
    }
}

impl AppleMusic {
    fn fetch_ttml(
        &self,
        session: &Session,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> Result<Option<String>, TokenError> {
        let storefront = session.storefront()?;

        let Some(song) = find_song(session, &storefront, track, cfg)? else {
            return Ok(None);
        };

        let request = self.lyrics_request(&storefront, &song.id);
        let Some(lyrics) =
            session.fetch_as_user::<DataResponse<LyricsResource>>(request, "lyrics")?
        else {
            session.refresh_storefront()?;
            return Ok(None);
        };

        let ttml = lyrics
            .data
            .into_iter()
            .next()
            .and_then(|LyricsResource { attributes }| {
                attributes.ttml_localizations.or(attributes.ttml)
            });

        Ok(if self.skip_machine_translations {
            ttml.map(|ttml| drop_machine_made(&ttml))
        } else {
            ttml
        })
    }

    fn lyrics_request(&self, storefront: &str, song_id: &str) -> Http {
        let mut request = Http::get(format!(
            "{API_URL}/catalog/{storefront}/songs/{song_id}/syllable-lyrics"
        ));

        if self.translation_language.is_some() || self.romanization_script.is_some() {
            request = request.param("extend", "ttmlLocalizations");
        }
        if let Some(lang) = &self.translation_language {
            request = request.param("l[lyrics]", lang);
        }
        if let Some(script) = &self.romanization_script {
            request = request.param("l[script]", script);
        }

        request
    }
}

fn drop_machine_made(ttml: &str) -> String {
    Regex::new(
        r#"(?s)<(?:translation|transliteration)\b[^>]*\bautomaticallyCreated\s*=\s*["']true["'][^>]*?(?:/>|>.*?</(?:translation|transliteration)\s*>)"#,
    )
    .expect("the pattern is valid")
    .replace_all(ttml, "")
    .into_owned()
}

fn find_song(
    session: &Session,
    storefront: &str,
    track: &TrackInfo,
    cfg: &PluginConfig,
) -> Result<Option<Song>, TokenError> {
    if let Some(isrc) = track.isrc()
        && let Some(song) = best_match(session.songs_by_isrc(storefront, isrc)?, track, cfg)
    {
        return Ok(Some(song));
    }

    let Some(artist) = track.first_artist() else {
        return Err(ProviderError::other("track has no artist").into());
    };

    let mut songs = session.search(storefront, &format!("{} {artist}", track.clean_title()))?;
    songs.retain(|song| {
        track.matches_title(&song.attributes.name)
            && track.matches_artist(&song.attributes.artist_name)
    });
    Ok(best_match(songs, track, cfg))
}

fn best_match(songs: Vec<Song>, track: &TrackInfo, cfg: &PluginConfig) -> Option<Song> {
    songs
        .into_iter()
        .filter(|song| song.matches(track, cfg))
        .min_by_key(|song| {
            (
                !song.attributes.has_time_synced_lyrics,
                song.duration().abs_diff(track.duration()),
            )
        })
}

struct Session<'a> {
    dev_token: &'a str,
    media_user_token: &'a str,
}

impl Session<'_> {
    fn storefront(&self) -> Result<String, TokenError> {
        match cache::get_string(&self.storefront_cache_key()) {
            Ok(Some(cached)) => Ok(cached),
            _ => self.refresh_storefront(),
        }
    }

    fn refresh_storefront(&self) -> Result<String, TokenError> {
        let response: Option<DataResponse<Storefront>> =
            self.fetch_as_user(Http::get(format!("{API_URL}/me/storefront")), "storefront")?;
        let Some(storefront) = response.and_then(|r| r.data.into_iter().next()) else {
            return Err(ProviderError::other("could not detect the account's storefront").into());
        };

        info!("applemusic: caching storefront '{}'", storefront.id);
        let _ = cache::set_string(
            &self.storefront_cache_key(),
            &storefront.id,
            STOREFRONT_TTL_SECS,
        );
        Ok(storefront.id)
    }

    fn storefront_cache_key(&self) -> String {
        let mut hasher = DefaultHasher::new();
        hasher.write(self.media_user_token.as_bytes());
        format!("{STOREFRONT_CACHE_PREFIX}{:016x}", hasher.finish())
    }

    fn songs_by_isrc(&self, storefront: &str, isrc: &str) -> Result<Vec<Song>, TokenError> {
        let request =
            Http::get(format!("{API_URL}/catalog/{storefront}/songs")).param("filter[isrc]", isrc);
        let response: Option<DataResponse<Song>> = self.fetch(request, "isrc lookup")?;

        Ok(response.map(|r| r.data).unwrap_or_default())
    }

    fn search(&self, storefront: &str, term: &str) -> Result<Vec<Song>, TokenError> {
        let request = Http::get(format!("{API_URL}/catalog/{storefront}/search"))
            .param("types", "songs")
            .param("term", term)
            .param("limit", SEARCH_LIMIT);
        let response: Option<SearchResponse> = self.fetch(request, "search")?;

        Ok(response
            .and_then(|r| r.results.songs)
            .map(|songs| songs.data)
            .unwrap_or_default())
    }

    fn fetch_as_user<T: DeserializeOwned>(
        &self,
        request: Http,
        what: &str,
    ) -> Result<Option<T>, TokenError> {
        self.fetch(
            request.header("media-user-token", self.media_user_token),
            what,
        )
    }

    fn fetch<T: DeserializeOwned>(
        &self,
        request: Http,
        what: &str,
    ) -> Result<Option<T>, TokenError> {
        let response = request
            .browser()
            .header("Authorization", format!("Bearer {}", self.dev_token))
            .header("Origin", WEB_URL)
            .send()?;

        match response.status {
            200 => Ok(Some(response.json(what)?)),
            404 => Ok(None),
            401 => Err(TokenError::Rejected),
            403 => Err(ProviderError::other(
                "the media-user-token was rejected, update it in the provider settings",
            )
            .into()),
            _ => Err(response.error(what).into()),
        }
    }
}

fn fetch_dev_token() -> ProviderResult<String> {
    let home = Http::get(WEB_URL).browser().send()?;
    let html = home.text();
    let script_path = capture(
        r#"<script type="module" crossorigin src="(/assets/index[^"]+\.js)""#,
        &html,
        "the index script tag",
    )?;

    let script = Http::get(format!("{WEB_URL}{script_path}"))
        .browser()
        .send()?;
    find_dev_token(&script.text()).map(str::to_string)
}

fn find_dev_token(js: &str) -> ProviderResult<&str> {
    let var = capture(
        r"\.headers\.Authorization\s*=\s*`Bearer \$\{([A-Za-z0-9_$]+)\}`",
        js,
        "the dev token variable",
    )?;

    let assignment = format!(
        r#"(?:^|[^A-Za-z0-9_$]){}\s*=\s*"(eyJ[A-Za-z0-9._-]+)""#,
        regex::escape(var)
    );
    capture(&assignment, js, "the dev token")
}

fn capture<'a>(pattern: &str, haystack: &'a str, what: &str) -> ProviderResult<&'a str> {
    Regex::new(pattern)
        .expect("the pattern is valid")
        .captures(haystack)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .ok_or_else(|| ProviderError::other(format!("could not find {what}")))
}

#[derive(Deserialize)]
struct DataResponse<T> {
    data: Vec<T>,
}

#[derive(Deserialize)]
struct SearchResponse {
    results: SearchResults,
}

#[derive(Deserialize)]
struct SearchResults {
    songs: Option<DataResponse<Song>>,
}

#[derive(Deserialize)]
struct Song {
    id: String,
    attributes: SongAttributes,
}

impl Song {
    fn duration(&self) -> Duration {
        Duration::from_millis(self.attributes.duration_in_millis)
    }

    fn matches(&self, track: &TrackInfo, cfg: &PluginConfig) -> bool {
        self.attributes.has_lyrics
            && track.matches_duration(self.duration(), cfg.duration_tolerance)
            && (!cfg.require_album_match || track.matches_album(&self.attributes.album_name))
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SongAttributes {
    name: String,
    artist_name: String,
    album_name: String,
    duration_in_millis: u64,
    has_lyrics: bool,
    has_time_synced_lyrics: bool,
}

#[derive(Deserialize)]
struct Storefront {
    id: String,
}

#[derive(Deserialize)]
struct LyricsResource {
    attributes: LyricsAttributes,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LyricsAttributes {
    ttml: Option<String>,
    ttml_localizations: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check_lyrics_url(
        storefront: &str,
        translation_language: Option<&str>,
        romanization_script: Option<&str>,
        expected: &str,
    ) {
        let provider = AppleMusic {
            media_user_token: None,
            translation_language: translation_language.map(str::to_string),
            romanization_script: romanization_script.map(str::to_string),
            skip_machine_translations: false,
        };
        let url = provider.lyrics_request(storefront, "123").url();

        assert_eq!(
            url, expected,
            "{storefront} with {translation_language:?} and {romanization_script:?}"
        );
    }

    #[test]
    fn plain_lyrics_need_no_parameters() {
        check_lyrics_url(
            "us",
            None,
            None,
            "https://amp-api.music.apple.com/v1/catalog/us/songs/123/syllable-lyrics",
        );
    }

    #[test]
    fn a_translation_asks_for_the_localizations() {
        check_lyrics_url(
            "us",
            Some("en-US"),
            None,
            "https://amp-api.music.apple.com/v1/catalog/us/songs/123/syllable-lyrics\
             ?extend=ttmlLocalizations&l%5Blyrics%5D=en-US",
        );
    }

    #[test]
    fn a_romanization_asks_for_the_localizations() {
        check_lyrics_url(
            "us",
            None,
            Some("und-Latn"),
            "https://amp-api.music.apple.com/v1/catalog/us/songs/123/syllable-lyrics\
             ?extend=ttmlLocalizations&l%5Bscript%5D=und-Latn",
        );
    }

    #[test]
    fn a_translation_and_a_romanization_go_together() {
        check_lyrics_url(
            "gb",
            Some("es-ES"),
            Some("und-Latn"),
            "https://amp-api.music.apple.com/v1/catalog/gb/songs/123/syllable-lyrics\
             ?extend=ttmlLocalizations&l%5Blyrics%5D=es-ES&l%5Bscript%5D=und-Latn",
        );
    }

    enum Has {
        NoLyrics,
        Lyrics,
        SyncedLyrics,
    }

    fn song(id: &str, secs: u64, has: Has) -> Song {
        Song {
            id: id.to_string(),
            attributes: SongAttributes {
                album_name: "Born to Run".to_string(),
                duration_in_millis: secs * 1000,
                has_lyrics: !matches!(has, Has::NoLyrics),
                has_time_synced_lyrics: matches!(has, Has::SyncedLyrics),
                ..Default::default()
            },
        }
    }

    #[track_caller]
    fn check_best_match(cfg: &PluginConfig, songs: Vec<Song>, expected: Option<&str>) {
        let track = TrackInfo {
            album: "Born to Run".to_string(),
            duration: 200.0,
            ..Default::default()
        };
        let picked = best_match(songs, &track, cfg);

        assert_eq!(picked.map(|song| song.id).as_deref(), expected);
    }

    #[test]
    fn the_closest_duration_wins() {
        check_best_match(
            &PluginConfig::default(),
            vec![
                song("far", 202, Has::SyncedLyrics),
                song("near", 200, Has::SyncedLyrics),
            ],
            Some("near"),
        );
    }

    #[test]
    fn synced_lyrics_win_within_the_tolerance() {
        check_best_match(
            &PluginConfig::default(),
            vec![
                song("plain", 200, Has::Lyrics),
                song("synced", 202, Has::SyncedLyrics),
            ],
            Some("synced"),
        );
        check_best_match(
            &PluginConfig::default(),
            vec![
                song("plain", 200, Has::Lyrics),
                song("too far", 210, Has::SyncedLyrics),
            ],
            Some("plain"),
        );
    }

    #[test]
    fn songs_without_lyrics_are_skipped() {
        check_best_match(
            &PluginConfig::default(),
            vec![song("instrumental", 200, Has::NoLyrics)],
            None,
        );
    }

    #[test]
    fn the_album_must_match_when_required() {
        let mut live = song("live", 200, Has::SyncedLyrics);
        live.attributes.album_name = "Live 1975-85".to_string();
        let studio = song("studio", 202, Has::SyncedLyrics);
        let cfg = PluginConfig {
            require_album_match: true,
            ..Default::default()
        };

        check_best_match(&cfg, vec![live, studio], Some("studio"));
    }

    #[test]
    fn songs_deserialize_from_the_catalog() {
        let json = r#"{"data":[{"id":"1537460612","type":"songs","attributes":{
            "albumName":"Lemon - Single","artistName":"Kenshi Yonezu","durationInMillis":256116,
            "hasLyrics":true,"hasTimeSyncedLyrics":true,"name":"Lemon"}}]}"#;

        let songs: DataResponse<Song> = serde_json::from_str(json).unwrap();
        let [song] = songs.data.as_slice() else {
            panic!("expected one song");
        };
        let attributes = &song.attributes;

        assert_eq!(song.id, "1537460612");
        assert_eq!(attributes.name, "Lemon");
        assert_eq!(attributes.artist_name, "Kenshi Yonezu");
        assert_eq!(attributes.album_name, "Lemon - Single");
        assert_eq!(song.duration(), Duration::from_millis(256_116));
        assert!(attributes.has_lyrics && attributes.has_time_synced_lyrics);
    }

    #[test]
    fn a_search_without_hits_has_no_songs() {
        let json = r#"{"results":{},"meta":{"results":{"order":[],"rawOrder":[]}}}"#;

        let response: SearchResponse = serde_json::from_str(json).unwrap();

        assert!(response.results.songs.is_none());
    }

    #[test]
    fn the_dev_token_is_the_one_assigned_to_the_authorization_variable() {
        let js = r#"const Do="2646.9.0-external",U_e="eyJother.jwt",e="eyJreal.jwt";
            n.headers.Authorization=`Bearer ${e}`"#;

        assert_eq!(find_dev_token(js).unwrap(), "eyJreal.jwt");
    }

    #[test]
    fn the_dev_token_variable_may_contain_a_dollar_sign() {
        let js = r#"const $a="eyJreal.jwt";n.headers.Authorization=`Bearer ${$a}`"#;

        assert_eq!(find_dev_token(js).unwrap(), "eyJreal.jwt");
    }

    #[test]
    fn a_bundle_without_the_header_has_no_dev_token() {
        let js = r#"const e="eyJreal.jwt";"#;

        assert_eq!(
            find_dev_token(js).unwrap_err().to_string(),
            "could not find the dev token variable"
        );
    }
}

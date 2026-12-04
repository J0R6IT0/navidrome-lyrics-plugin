use crate::types::{Lyrics, LyricsKind};
use extism_pdk::warn;
use host::{get_bool, get_clamped_i64, get_optional_i32, get_parsed, get_raw_string, get_string};
use nd_pdk::lyrics::Error;
use std::{ops::RangeInclusive, time::Duration};

mod host;
mod providers;

pub use providers::{ProviderEntry, ProviderMode, ProviderParams};

type Result<T> = std::result::Result<T, Error>;

const DEFAULT_LYRICS_FORMATS: [LyricsKind; 6] = [
    LyricsKind::Ttml,
    LyricsKind::Elrc,
    LyricsKind::Lyricsfile,
    LyricsKind::Lrc,
    LyricsKind::Srt,
    LyricsKind::Plain,
];

const DEFAULT_PLAIN_EXTENSION: &str = "txt";
const DEFAULT_INSTRUMENTAL_EXTENSION: &str = "txt";

const DEFAULT_CACHE_TTL: i64 = 168;
const DEFAULT_NEGATIVE_CACHE_TTL: i64 = 24;
const CACHE_TTL_RANGE: RangeInclusive<i64> = 1..=1_000_000;
const DEFAULT_PER_KIND_CACHE_TTLS: CacheTtls = CacheTtls {
    plain: 72,
    lrc: 168,
    elrc: 336,
    ttml: 336,
    srt: 168,
    lyricsfile: 168,
    instrumental: 336,
};

const DEFAULT_FOLDER_TEMPLATE: &str = "_lyrics/{type}/{track:album_artist} - {track:album}/{track:disc_number:2} - {track:track_number:2} {track:title}";
const DEFAULT_INSTRUMENTAL_TEXT: &str = "Instrumental";

const DEFAULT_DURATION_TOLERANCE_SECS: i64 = 3;
const DURATION_TOLERANCE_SECS_RANGE: RangeInclusive<i64> = 1..=3600;

pub struct PluginConfig {
    pub lyrics_type_priority: Vec<LyricsKind>,
    pub write_lyrics: bool,
    pub upgrade_lyrics: bool,
    pub plain_extension: String,
    pub instrumental_extension: String,
    pub enable_cache: bool,
    pub cache_ttl_hours: CacheTtls,
    pub enable_negative_cache: bool,
    pub negative_cache_ttl_hours: i64,
    pub providers: Vec<ProviderEntry>,
    pub provider_mode: ProviderMode,
    pub prefer_uncensored: bool,
    pub write_to_specific_folder: bool,
    pub write_to_specific_folder_library_id: Option<i32>,
    pub write_to_specific_folder_template: String,
    pub strip_section_labels: bool,
    pub instrumental_text: Option<String>,
    pub duration_tolerance: Duration,
    pub require_album_match: bool,
}

impl PluginConfig {
    pub fn load() -> Result<Self> {
        Ok(Self {
            lyrics_type_priority: resolve_lyrics_type_priority()?,
            write_lyrics: get_bool("writeLyrics", false)?,
            upgrade_lyrics: get_bool("overwriteLyrics", false)?,
            plain_extension: resolve_extension("plainExtension", DEFAULT_PLAIN_EXTENSION)?,
            instrumental_extension: resolve_extension(
                "instrumentalExtension",
                DEFAULT_INSTRUMENTAL_EXTENSION,
            )?,
            enable_cache: get_bool("enableCache", true)?,
            cache_ttl_hours: resolve_cache_ttls()?,
            enable_negative_cache: get_bool("negativeCache", true)?,
            negative_cache_ttl_hours: resolve_cache_ttl(
                "negativeCacheTtlHours",
                DEFAULT_NEGATIVE_CACHE_TTL,
            )?,
            providers: providers::resolve_list()?,
            provider_mode: get_parsed("providerMode", "provider mode", ProviderMode::from_slug)?
                .unwrap_or_default(),
            prefer_uncensored: get_bool("preferUncensored", false)?,
            write_to_specific_folder: get_bool("writeToSpecificFolder", false)?,
            write_to_specific_folder_library_id: get_optional_i32(
                "writeToSpecificFolderLibraryId",
            )?,
            write_to_specific_folder_template: get_string("writeToSpecificFolderTemplate")?
                .unwrap_or_else(|| DEFAULT_FOLDER_TEMPLATE.to_string()),
            strip_section_labels: get_bool("stripSectionLabels", false)?,
            instrumental_text: resolve_instrumental_text()?,
            duration_tolerance: resolve_duration_tolerance()?,
            require_album_match: get_bool("requireAlbumMatch", false)?,
        })
    }

    pub fn wants(&self, kind: LyricsKind) -> bool {
        self.lyrics_type_priority.contains(&kind)
    }

    pub fn accepts(&self, lyrics: &Lyrics) -> bool {
        matches!(lyrics, Lyrics::Instrumental) || self.wants(lyrics.kind())
    }

    pub fn cache_ttl_hours_for(&self, kind: LyricsKind) -> i64 {
        self.cache_ttl_hours.get(kind)
    }

    pub fn skips_instrumental(&self) -> bool {
        self.instrumental_text.is_none()
    }

    pub fn extension_for(&self, kind: LyricsKind) -> &str {
        match kind {
            LyricsKind::Plain => self.plain_extension.as_str(),
            LyricsKind::Instrumental => self.instrumental_extension.as_str(),
            LyricsKind::Lrc => "lrc",
            LyricsKind::Elrc => "elrc",
            LyricsKind::Ttml => "ttml",
            LyricsKind::Srt => "srt",
            LyricsKind::Lyricsfile => "yml",
        }
    }
}

impl Default for PluginConfig {
    fn default() -> Self {
        Self {
            lyrics_type_priority: DEFAULT_LYRICS_FORMATS.to_vec(),
            write_lyrics: false,
            upgrade_lyrics: false,
            plain_extension: DEFAULT_PLAIN_EXTENSION.to_string(),
            instrumental_extension: DEFAULT_INSTRUMENTAL_EXTENSION.to_string(),
            enable_cache: true,
            cache_ttl_hours: CacheTtls::uniform(DEFAULT_CACHE_TTL),
            enable_negative_cache: true,
            negative_cache_ttl_hours: DEFAULT_NEGATIVE_CACHE_TTL,
            providers: vec![],
            provider_mode: ProviderMode::default(),
            prefer_uncensored: false,
            write_to_specific_folder: false,
            write_to_specific_folder_library_id: None,
            write_to_specific_folder_template: DEFAULT_FOLDER_TEMPLATE.to_string(),
            strip_section_labels: false,
            instrumental_text: Some(DEFAULT_INSTRUMENTAL_TEXT.to_string()),
            duration_tolerance: Duration::from_secs(DEFAULT_DURATION_TOLERANCE_SECS.unsigned_abs()),
            require_album_match: false,
        }
    }
}

/// Cache TTL in hours for each lyrics kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheTtls {
    plain: i64,
    lrc: i64,
    elrc: i64,
    ttml: i64,
    srt: i64,
    lyricsfile: i64,
    instrumental: i64,
}

impl CacheTtls {
    const fn uniform(hours: i64) -> Self {
        Self {
            plain: hours,
            lrc: hours,
            elrc: hours,
            ttml: hours,
            srt: hours,
            lyricsfile: hours,
            instrumental: hours,
        }
    }

    fn get(&self, kind: LyricsKind) -> i64 {
        match kind {
            LyricsKind::Plain => self.plain,
            LyricsKind::Lrc => self.lrc,
            LyricsKind::Elrc => self.elrc,
            LyricsKind::Ttml => self.ttml,
            LyricsKind::Srt => self.srt,
            LyricsKind::Lyricsfile => self.lyricsfile,
            LyricsKind::Instrumental => self.instrumental,
        }
    }
}

/// Read on its own to avoid loading the whole config on every playback event.
pub fn fetch_on_play() -> Result<bool> {
    get_bool("fetchOnPlay", false)
}

fn resolve_lyrics_type_priority() -> Result<Vec<LyricsKind>> {
    let order = get_string("lyricsFormats")?
        .map(|raw| parse_lyrics_formats(&raw))
        .unwrap_or_default();

    if order.is_empty() {
        let fallback = DEFAULT_LYRICS_FORMATS.map(LyricsKind::slug).join(" + ");
        warn!("no lyrics formats enabled, defaulting to {fallback}");
        return Ok(DEFAULT_LYRICS_FORMATS.to_vec());
    }

    Ok(order)
}

fn parse_lyrics_formats(raw: &str) -> Vec<LyricsKind> {
    let mut order = Vec::new();
    for kind in raw.split(',').filter_map(LyricsKind::from_slug) {
        if kind != LyricsKind::Instrumental && !order.contains(&kind) {
            order.push(kind);
        }
    }

    order
}

fn resolve_extension(key: &str, default: &str) -> Result<String> {
    Ok(get_parsed(key, "file extension", parse_extension)?.unwrap_or_else(|| default.to_string()))
}

fn parse_extension(raw: &str) -> Option<String> {
    let extension: String = raw
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        .collect();

    (!extension.is_empty()).then_some(extension)
}

fn resolve_cache_ttls() -> Result<CacheTtls> {
    if !get_bool("perTypeCacheTtl", false)? {
        let hours = resolve_cache_ttl("cacheTtlHours", DEFAULT_CACHE_TTL)?;
        return Ok(CacheTtls::uniform(hours));
    }

    let default = DEFAULT_PER_KIND_CACHE_TTLS;
    Ok(CacheTtls {
        plain: resolve_cache_ttl("plainCacheTtlHours", default.plain)?,
        lrc: resolve_cache_ttl("lrcCacheTtlHours", default.lrc)?,
        elrc: resolve_cache_ttl("elrcCacheTtlHours", default.elrc)?,
        ttml: resolve_cache_ttl("ttmlCacheTtlHours", default.ttml)?,
        srt: resolve_cache_ttl("srtCacheTtlHours", default.srt)?,
        lyricsfile: resolve_cache_ttl("lyricsfileCacheTtlHours", default.lyricsfile)?,
        instrumental: resolve_cache_ttl("instrumentalCacheTtlHours", default.instrumental)?,
    })
}

fn resolve_cache_ttl(key: &str, default: i64) -> Result<i64> {
    get_clamped_i64(key, default, CACHE_TTL_RANGE)
}

fn resolve_instrumental_text() -> Result<Option<String>> {
    Ok(match get_raw_string("instrumentalText")? {
        Some(text) if text.trim().is_empty() => None,
        Some(text) => Some(text),
        None => Some(DEFAULT_INSTRUMENTAL_TEXT.to_string()),
    })
}

fn resolve_duration_tolerance() -> Result<Duration> {
    let secs = get_clamped_i64(
        "durationToleranceSeconds",
        DEFAULT_DURATION_TOLERANCE_SECS,
        DURATION_TOLERANCE_SECS_RANGE,
    )?;

    Ok(Duration::from_secs(secs.unsigned_abs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check_formats(raw: &str, expected: &[LyricsKind]) {
        assert_eq!(parse_lyrics_formats(raw), expected, "formats from {raw:?}");
    }

    #[track_caller]
    fn check_extension(raw: &str, expected: Option<&str>) {
        assert_eq!(
            parse_extension(raw).as_deref(),
            expected,
            "extension from {raw:?}"
        );
    }

    #[track_caller]
    fn check_file_extension(kind: LyricsKind, expected: &str) {
        let config = PluginConfig {
            plain_extension: "text".to_string(),
            instrumental_extension: "inst".to_string(),
            ..PluginConfig::default()
        };

        assert_eq!(
            config.extension_for(kind),
            expected,
            "file extension for {kind:?}"
        );
    }

    #[track_caller]
    fn check_ttl(ttls: CacheTtls, kind: LyricsKind, expected: i64) {
        assert_eq!(ttls.get(kind), expected, "ttl for {kind:?}");
    }

    #[track_caller]
    fn check_cached_longer(longer: LyricsKind, shorter: LyricsKind) {
        let ttls = DEFAULT_PER_KIND_CACHE_TTLS;
        let (long, short) = (ttls.get(longer), ttls.get(shorter));
        assert!(
            long > short,
            "{longer:?} ({long}h) should outlive {shorter:?} ({short}h)"
        );
    }

    #[track_caller]
    fn check_accepted(enabled: &[LyricsKind], lyrics: &Lyrics, expected: bool) {
        let config = PluginConfig {
            lyrics_type_priority: enabled.to_vec(),
            ..PluginConfig::default()
        };

        assert_eq!(
            config.accepts(lyrics),
            expected,
            "{lyrics:?} with {enabled:?} enabled"
        );
    }

    #[test]
    fn formats_keep_their_order() {
        check_formats(
            "ttml,lyricsfile,elrc,lrc,srt,plain",
            &[
                LyricsKind::Ttml,
                LyricsKind::Lyricsfile,
                LyricsKind::Elrc,
                LyricsKind::Lrc,
                LyricsKind::Srt,
                LyricsKind::Plain,
            ],
        );
        check_formats("plain,lrc", &[LyricsKind::Plain, LyricsKind::Lrc]);
    }

    #[test]
    fn formats_ignore_case_and_padding() {
        check_formats(" LRC , Plain ", &[LyricsKind::Lrc, LyricsKind::Plain]);
    }

    #[test]
    fn duplicate_formats_are_dropped() {
        check_formats("lrc,lrc", &[LyricsKind::Lrc]);
        check_formats("lrc,plain,lrc", &[LyricsKind::Lrc, LyricsKind::Plain]);
    }

    #[test]
    fn unknown_formats_are_dropped() {
        check_formats("lrc,bogus,,plain", &[LyricsKind::Lrc, LyricsKind::Plain]);
        check_formats("bogus", &[]);
        check_formats("", &[]);
    }

    #[test]
    fn instrumental_is_not_a_format() {
        check_formats("instrumental,plain", &[LyricsKind::Plain]);
        check_formats("instrumental", &[]);
    }

    #[test]
    fn extensions_drop_leading_dots_and_padding() {
        check_extension("lrc", Some("lrc"));
        check_extension(".lrc", Some("lrc"));
        check_extension("...lrc", Some("lrc"));
        check_extension("  .txt  ", Some("txt"));
    }

    #[test]
    fn extensions_drop_path_and_reserved_characters() {
        check_extension("txt/../../evil", Some("txt....evil"));
        check_extension(r"txt\..\evil", Some("txt..evil"));
        check_extension("../../etc/passwd", Some("..etcpasswd"));
        check_extension(r#"a:*?"<>|b"#, Some("ab"));
        check_extension("a\tb", Some("ab"));
    }

    #[test]
    fn empty_extensions_are_rejected() {
        for raw in [".", "...", "///", "  "] {
            check_extension(raw, None);
        }
    }

    #[test]
    fn synced_formats_have_fixed_file_extensions() {
        check_file_extension(LyricsKind::Lrc, "lrc");
        check_file_extension(LyricsKind::Elrc, "elrc");
        check_file_extension(LyricsKind::Ttml, "ttml");
        check_file_extension(LyricsKind::Srt, "srt");
        check_file_extension(LyricsKind::Lyricsfile, "yml");
    }

    #[test]
    fn plain_and_instrumental_file_extensions_are_configurable() {
        check_file_extension(LyricsKind::Plain, "text");
        check_file_extension(LyricsKind::Instrumental, "inst");
    }

    #[test]
    fn max_ttl_fits_a_go_duration() {
        let max_hours = *CACHE_TTL_RANGE.end();
        assert!(
            max_hours.checked_mul(3_600_000_000_000).is_some(),
            "{max_hours}h overflows a Go duration"
        );
    }

    #[test]
    fn each_format_has_its_own_ttl() {
        let ttls = CacheTtls {
            plain: 1,
            lrc: 2,
            elrc: 3,
            ttml: 4,
            srt: 5,
            lyricsfile: 6,
            instrumental: 7,
        };

        check_ttl(ttls, LyricsKind::Plain, 1);
        check_ttl(ttls, LyricsKind::Lrc, 2);
        check_ttl(ttls, LyricsKind::Elrc, 3);
        check_ttl(ttls, LyricsKind::Ttml, 4);
        check_ttl(ttls, LyricsKind::Srt, 5);
        check_ttl(ttls, LyricsKind::Lyricsfile, 6);
        check_ttl(ttls, LyricsKind::Instrumental, 7);
    }

    #[test]
    fn a_uniform_ttl_covers_every_format() {
        let ttls = CacheTtls::uniform(168);

        check_ttl(ttls, LyricsKind::Plain, 168);
        check_ttl(ttls, LyricsKind::Lrc, 168);
        check_ttl(ttls, LyricsKind::Elrc, 168);
        check_ttl(ttls, LyricsKind::Ttml, 168);
        check_ttl(ttls, LyricsKind::Srt, 168);
        check_ttl(ttls, LyricsKind::Lyricsfile, 168);
        check_ttl(ttls, LyricsKind::Instrumental, 168);
    }

    #[test]
    fn synced_formats_are_cached_longer_by_default() {
        check_cached_longer(LyricsKind::Ttml, LyricsKind::Lrc);
        check_cached_longer(LyricsKind::Elrc, LyricsKind::Lrc);
        check_cached_longer(LyricsKind::Lrc, LyricsKind::Plain);
    }

    #[test]
    fn enabled_formats_are_accepted() {
        let enabled = [LyricsKind::Ttml, LyricsKind::Lrc];
        check_accepted(&enabled, &Lyrics::Ttml(String::new()), true);
        check_accepted(&enabled, &Lyrics::Lrc(String::new()), true);
    }

    #[test]
    fn disabled_formats_are_rejected() {
        let enabled = [LyricsKind::Ttml];
        check_accepted(&enabled, &Lyrics::Lrc(String::new()), false);
        check_accepted(&enabled, &Lyrics::Plain(String::new()), false);
    }

    #[test]
    fn instrumental_is_always_accepted() {
        check_accepted(&[LyricsKind::Ttml], &Lyrics::Instrumental, true);
        check_accepted(&[], &Lyrics::Instrumental, true);
    }
}

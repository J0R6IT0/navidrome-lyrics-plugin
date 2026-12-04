use crate::{
    config::{PluginConfig, ProviderParams},
    ext::TrackInfoExt,
    providers::{LyricsProvider, ProviderLyrics, ProviderResult, http::Http},
    types::{Lyrics, LyricsKind, SyncLevel},
};
use nd_pdk::lyrics::TrackInfo;
use serde::Deserialize;
use std::{ops::RangeInclusive, time::Duration};

const DEFAULT_BASE_URL: &str = "https://lrclib.net";

/// LRCLIB lookup rejects durations outside of this range.
const GET_DURATION_SECS: RangeInclusive<u64> = 1..=3600;

pub struct Lrclib {
    base_url: String,
}

impl Lrclib {
    pub fn create(params: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Self {
            base_url: params.base_url(DEFAULT_BASE_URL),
        })
    }

    fn get(&self, track: &TrackInfo) -> ProviderResult<Option<Record>> {
        let duration = track.duration().as_secs();
        if !GET_DURATION_SECS.contains(&duration) {
            return Ok(None);
        }

        let response = Http::get(format!("{}/api/get", self.base_url))
            .param("artist_name", track.all_artists(" "))
            .param("track_name", &track.title)
            .param("album_name", &track.album)
            .param("duration", duration.to_string())
            .send()?;

        match response.status {
            200 => response.json("get").map(Some),
            404 => Ok(None),
            _ => Err(response.error("the get endpoint")),
        }
    }

    fn search(&self, track: &TrackInfo, cfg: &PluginConfig) -> ProviderResult<Vec<Record>> {
        let mut request = Http::get(format!("{}/api/search", self.base_url))
            .param("track_name", track.clean_title())
            .param("artist_name", track.first_artist().unwrap_or_default());

        if cfg.require_album_match {
            request = request.param("album_name", &track.album);
        }

        let response = request.send()?;
        match response.status {
            200 => response.json("search"),
            _ => Err(response.error("the search endpoint")),
        }
    }
}

impl LyricsProvider for Lrclib {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[LyricsKind::Lrc, LyricsKind::Plain, LyricsKind::Lyricsfile]
    }

    fn log_params(&self) -> Vec<(&'static str, String)> {
        vec![("baseUrl", self.base_url.clone())]
    }

    fn fetch_lyrics(
        &self,
        track: &TrackInfo,
        cfg: &PluginConfig,
    ) -> ProviderResult<Option<ProviderLyrics>> {
        let exact = self.get(track)?;
        let lyrics = pick_lyrics(track, cfg, exact, || self.search(track, cfg))?;
        Ok(lyrics.map(Into::into))
    }
}

fn pick_lyrics(
    track: &TrackInfo,
    cfg: &PluginConfig,
    exact: Option<Record>,
    search: impl FnOnce() -> ProviderResult<Vec<Record>>,
) -> ProviderResult<Option<Lyrics>> {
    let order = &cfg.lyrics_type_priority;
    let lyrics = |record: Record| {
        let duration = Duration::try_from_secs_f32(record.duration?).ok()?;
        if !track.matches_duration(duration, cfg.duration_tolerance) {
            return None;
        }
        record.into_lyrics(order)
    };

    let exact = exact.and_then(lyrics);
    let synced_only = match &exact {
        None => false,
        Some(found) if is_unsynced(found) && prefers_synced(order) => true,
        Some(_) => return Ok(exact),
    };

    let found = search()?
        .into_iter()
        .filter_map(lyrics)
        .find(|found| !synced_only || found.sync_level() != SyncLevel::Plain);
    Ok(found.or(exact))
}

fn is_unsynced(lyrics: &Lyrics) -> bool {
    !matches!(lyrics, Lyrics::Instrumental) && lyrics.sync_level() == SyncLevel::Plain
}

fn prefers_synced(order: &[LyricsKind]) -> bool {
    order
        .iter()
        .take_while(|&&kind| kind != LyricsKind::Plain)
        .any(|kind| matches!(kind, LyricsKind::Lrc | LyricsKind::Lyricsfile))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
    lyricsfile: Option<String>,
    duration: Option<f32>,
    #[serde(default)]
    instrumental: bool,
}

impl Record {
    fn into_lyrics(self, order: &[LyricsKind]) -> Option<Lyrics> {
        if self.instrumental {
            return Some(Lyrics::Instrumental);
        }

        let nonblank = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
        let mut synced = nonblank(self.synced_lyrics);
        let mut plain = nonblank(self.plain_lyrics);
        let mut lyricsfile = nonblank(self.lyricsfile);

        order.iter().find_map(|kind| match kind {
            LyricsKind::Lrc => synced.take().map(Lyrics::Lrc),
            LyricsKind::Plain => plain.take().map(Lyrics::Plain),
            LyricsKind::Lyricsfile => lyricsfile.take().map(Lyrics::Lyricsfile),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use LyricsKind::{Lrc, Lyricsfile, Plain, Srt, Ttml};
    use serde_json::json;

    const DURATION: f32 = 180.0;

    fn synced(source: &str) -> Record {
        record(json!({
            "duration": DURATION,
            "plainLyrics": source,
            "syncedLyrics": format!("[00:01.00] {source}"),
            "lyricsfile": format!(
                "version: '1.0'\nlines:\n- text: {source}\n  start_ms: 1000\nplain: |-\n  {source}\n"
            ),
        }))
    }

    fn unsynced(source: &str) -> Record {
        record(json!({
            "duration": DURATION,
            "plainLyrics": source,
            "syncedLyrics": null,
            "lyricsfile": format!("version: '1.0'\nlines: []\nplain: |-\n  {source}\n"),
        }))
    }

    fn instrumental() -> Record {
        record(json!({
            "duration": DURATION,
            "instrumental": true,
            "plainLyrics": null,
            "syncedLyrics": null,
            "lyricsfile": "version: '1.0'\nmetadata:\n  instrumental: true\nlines: []\n",
        }))
    }

    fn record(json: serde_json::Value) -> Record {
        serde_json::from_value(json).unwrap()
    }

    #[track_caller]
    fn check(
        order: &[LyricsKind],
        exact: Option<Record>,
        search: Option<Vec<Record>>,
        expected: &str,
    ) {
        let track = TrackInfo {
            duration: DURATION,
            ..TrackInfo::default()
        };
        let cfg = PluginConfig {
            lyrics_type_priority: order.to_vec(),
            ..PluginConfig::default()
        };

        let picked = pick_lyrics(&track, &cfg, exact, || {
            Ok(search.expect("searched although the exact match was enough"))
        });

        let actual = match picked.unwrap() {
            None => "none".to_string(),
            Some(Lyrics::Instrumental) => "instrumental".to_string(),
            Some(lyrics) => {
                let text = lyrics.content().unwrap();
                let source = if text.contains("search") {
                    "search"
                } else {
                    "exact"
                };
                format!("{} {source}", lyrics.kind().slug())
            }
        };
        assert_eq!(actual, expected);
    }

    #[test]
    fn synced_match_skips_search() {
        check(&[Lrc, Plain], Some(synced("exact")), None, "lrc exact");
        check(
            &[Lyricsfile, Lrc],
            Some(synced("exact")),
            None,
            "lyricsfile exact",
        );
    }

    #[test]
    fn instrumental_match_skips_search() {
        check(&[Lrc, Plain], Some(instrumental()), None, "instrumental");
    }

    #[test]
    fn search_upgrades_unsynced_match() {
        let search = || Some(vec![unsynced("search"), synced("search")]);

        check(
            &[Lrc, Plain],
            Some(unsynced("exact")),
            search(),
            "lrc search",
        );
        check(
            &[Lyricsfile, Plain],
            Some(unsynced("exact")),
            search(),
            "lyricsfile search",
        );
        check(
            &[Lyricsfile],
            Some(unsynced("exact")),
            search(),
            "lyricsfile search",
        );
    }

    #[test]
    fn unsynced_match_is_the_fallback() {
        let search = || Some(vec![unsynced("search"), instrumental()]);

        check(
            &[Lrc, Plain],
            Some(unsynced("exact")),
            search(),
            "plain exact",
        );
        check(
            &[Lyricsfile, Plain],
            Some(unsynced("exact")),
            search(),
            "lyricsfile exact",
        );
    }

    #[test]
    fn plain_first_skips_search() {
        check(&[Plain, Lrc], Some(unsynced("exact")), None, "plain exact");
        check(
            &[Ttml, Plain, Lyricsfile],
            Some(unsynced("exact")),
            None,
            "plain exact",
        );
    }

    #[test]
    fn first_search_hit_wins() {
        check(
            &[Lrc, Plain],
            None,
            Some(vec![unsynced("search"), synced("search")]),
            "plain search",
        );
        check(
            &[Lrc, Plain],
            None,
            Some(vec![instrumental()]),
            "instrumental",
        );
        check(&[Lrc, Plain], None, Some(vec![]), "none");
    }

    #[test]
    fn wrong_durations_are_skipped() {
        let lasting = |duration| Record {
            duration,
            ..synced("exact")
        };

        check(
            &[Lrc],
            Some(lasting(Some(DURATION + 10.0))),
            Some(vec![lasting(None), lasting(Some(-1.0)), synced("search")]),
            "lrc search",
        );
    }

    #[test]
    fn priority_picks_the_type() {
        check(&[Plain, Lrc], Some(synced("exact")), None, "plain exact");
        check(&[Ttml, Srt], Some(synced("exact")), Some(vec![]), "none");
    }

    #[test]
    fn blank_lyrics_are_skipped() {
        let blank_synced = Record {
            synced_lyrics: Some(" \n\t".to_string()),
            ..unsynced("search")
        };

        check(
            &[Lrc, Plain],
            None,
            Some(vec![blank_synced]),
            "plain search",
        );
    }
}

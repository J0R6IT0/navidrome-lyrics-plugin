use crate::{
    config::{PluginConfig, ProviderParams},
    ext::TrackInfoExt,
    providers::{LyricsProvider, ProviderError, ProviderLyrics, ProviderResult, http::Http},
    types::{Lyrics, LyricsKind},
};
use nd_pdk::lyrics::TrackInfo;
use serde::{Deserialize, de::IgnoredAny};
use std::collections::HashSet;

const BASE_URL: &str = "https://stixoi.info";
const MAX_PROBE: usize = 8;

pub struct Stixoi;

impl Stixoi {
    pub fn create(_: &ProviderParams) -> Box<dyn LyricsProvider> {
        Box::new(Self)
    }
}

impl LyricsProvider for Stixoi {
    fn supported_kinds(&self) -> &'static [LyricsKind] {
        &[LyricsKind::Plain]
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

        let candidates = search(&format!("{title} {artist}"))?
            .into_iter()
            .filter(|result| titles_match(&title, &result.title))
            .take(MAX_PROBE);

        for candidate in candidates {
            let Some(song) = fetch_song(&candidate.id)? else {
                continue;
            };
            if song.matches(track, cfg) {
                return Ok(Some(Lyrics::Plain(song.lyrics).into()));
            }
        }

        Ok(None)
    }
}

fn search(query: &str) -> ProviderResult<Vec<SearchResult>> {
    let response = Http::get(format!("{BASE_URL}/search"))
        .browser()
        .header("RSC", "1")
        .param("q", query)
        .param("scope", "songs")
        .send()?;

    match response.status {
        200 => Ok(parse_search_results(&response.text())),
        _ => Err(response.error("the search")),
    }
}

/// Unknown ids still get 200, without the song.
fn fetch_song(id: &str) -> ProviderResult<Option<Song>> {
    let response = Http::get(format!("{BASE_URL}/songs/{id}"))
        .browser()
        .header("RSC", "1")
        .send()?;

    match response.status {
        200 => parse_song(&response.text(), id),
        _ => Err(response.error("the song page")),
    }
}

struct SearchResult {
    id: String,
    title: String,
}

/// A piece of a search result title, split around the highlighted words:
/// `["$","mark","0",{"children":"Θα"}]`.
#[derive(Deserialize)]
struct TitleFragment(IgnoredAny, IgnoredAny, IgnoredAny, Text);

#[derive(Deserialize)]
struct Text {
    children: String,
}

fn parse_search_results(body: &str) -> Vec<SearchResult> {
    const TITLE: &str = r#""className":"font-medium","children":"#;

    body.split(r#""href":"/songs/"#)
        .skip(1)
        .filter_map(|result| {
            let (id, rest) = result.split_once('"')?;
            let title = &rest[rest.find(TITLE)? + TITLE.len()..];
            let fragments: Vec<TitleFragment> =
                deserialize_prefix(follow_row_reference(body, title)?).ok()?;

            Some(SearchResult {
                id: id.to_string(),
                title: fragments.into_iter().map(|f| f.3.children).collect(),
            })
        })
        .collect()
}

#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Song {
    lyrics: String,
    singers: Vec<String>,
    composers: Vec<String>,
    lyricists: Vec<String>,
    albums: Vec<String>,
}

impl Song {
    fn matches(&self, track: &TrackInfo, cfg: &PluginConfig) -> bool {
        !self.lyrics.trim().is_empty()
            && track
                .first_artist()
                .is_some_and(|artist| self.credits(artist))
            && (!cfg.require_album_match || self.albums.iter().any(|a| track.matches_album(a)))
    }

    fn credits(&self, artist: &str) -> bool {
        let artist = name_words(artist);
        !artist.is_empty()
            && self
                .singers
                .iter()
                .chain(&self.composers)
                .chain(&self.lyricists)
                .any(|name| artist.is_subset(&name_words(name)))
    }
}

fn parse_song(body: &str, id: &str) -> ProviderResult<Option<Song>> {
    const KEY: &str = r#""song":"#;

    let Some(start) = body.find(&format!(r#"{KEY}{{"id":{id},"#)) else {
        return Ok(None);
    };

    let mut song: Song = deserialize_prefix(&body[start + KEY.len()..])
        .map_err(|e| ProviderError::other(format!("failed to parse the song: {e}")))?;

    if let Some(row) = song.lyrics.strip_prefix('$') {
        song.lyrics = text_row(body, row).unwrap_or_default();
    }

    Ok(Some(song))
}

/// Deserializes the JSON value at the start of `json`, ignoring whatever follows it.
fn deserialize_prefix<'a, T: Deserialize<'a>>(json: &'a str) -> serde_json::Result<T> {
    T::deserialize(&mut serde_json::Deserializer::from_str(json))
}

fn rsc_row<'a>(body: &'a str, id: &str) -> Option<&'a str> {
    let header = format!("\n{id}:");
    body.find(&header)
        .map(|start| &body[start + header.len()..])
}

fn follow_row_reference<'a>(body: &'a str, json: &'a str) -> Option<&'a str> {
    match json.strip_prefix(r#""$L"#) {
        Some(reference) => rsc_row(body, reference.split_once('"')?.0),
        None => Some(json),
    }
}

fn text_row(body: &str, id: &str) -> Option<String> {
    let row = rsc_row(body, id)?.strip_prefix('T')?;
    let (len, text) = row.split_once(',')?;
    let len = usize::from_str_radix(len, 16).ok()?;
    text.get(..len).map(str::to_string)
}

fn titles_match(mine: &str, theirs: &str) -> bool {
    let mine = title_key(mine);
    !mine.is_empty() && mine == title_key(theirs)
}

fn title_key(title: &str) -> String {
    folded(title).filter(|c| c.is_alphanumeric()).collect()
}

/// Collapses doubled letters so spelling variants like "Νατάσσα" and "Νατάσα" match.
fn name_words(name: &str) -> HashSet<String> {
    folded(name)
        .collect::<String>()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(collapse_doubled_letters)
        .collect()
}

fn folded(text: &str) -> impl Iterator<Item = char> {
    text.chars().flat_map(char::to_lowercase).map(base_letter)
}

fn base_letter(c: char) -> char {
    match c {
        'ά' => 'α',
        'έ' => 'ε',
        'ή' => 'η',
        'ί' | 'ϊ' | 'ΐ' => 'ι',
        'ό' => 'ο',
        'ύ' | 'ϋ' | 'ΰ' => 'υ',
        'ώ' => 'ω',
        'ς' => 'σ',

        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        other => other,
    }
}

fn collapse_doubled_letters(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    for c in word.chars() {
        if !out.ends_with(c) {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use nd_pdk::types::ArtistRef;

    fn track(text: &str) -> TrackInfo {
        let [title, artist, album] = fields(text);
        TrackInfo {
            title,
            album,
            artists: vec![ArtistRef {
                name: artist,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn song(text: &str) -> (String, Song) {
        let [title, credit, album] = fields(text);
        let song = Song {
            lyrics: "Στίχοι".to_string(),
            singers: vec![credit],
            albums: Some(album).filter(|a| !a.is_empty()).into_iter().collect(),
            ..Song::default()
        };
        (title, song)
    }

    fn fields(text: &str) -> [String; 3] {
        let mut fields = text.split(" / ").map(str::to_string);
        std::array::from_fn(|_| fields.next().unwrap_or_default())
    }

    #[track_caller]
    fn check_match(track: &str, song: &str, expected: bool) {
        check_match_with(&PluginConfig::default(), track, song, expected);
    }

    #[track_caller]
    fn check_match_with(cfg: &PluginConfig, track_text: &str, song_text: &str, expected: bool) {
        let track = track(track_text);
        let (title, song) = song(song_text);
        let actual = titles_match(&track.clean_title(), &title) && song.matches(&track, cfg);
        assert_eq!(actual, expected, "{track_text:?} against {song_text:?}");
    }

    #[test]
    fn titles_ignore_case_accents_and_punctuation() {
        check_match(
            "Θα 'ρθείς σαν ΧΑΡΑΥΓΉ (Live) / Νάντια Κωνσταντοπούλου",
            "θα ρθεις σαν χαραυγη / Κωνσταντοπούλου Νάντια",
            true,
        );
        check_match(
            "Ταξίδι / Αλκίνοος Ιωαννίδης",
            "Ταξίδια / Ιωαννίδης Αλκίνοος",
            false,
        );
    }

    #[test]
    fn artists_ignore_word_order() {
        check_match("Ναι / Δήμητρα Γαλάνη", "Ναι / Γαλάνη Δήμητρα", true);
    }

    #[test]
    fn artists_tolerate_spelling_variants() {
        check_match("Ναι / Νατάσσα Μποφίλιου", "Ναι / Μποφίλιου Νατάσα", true);
        check_match("Ναι / ΧΑΡΟΥΛΑ ΑΛΕΞΙΟΥ", "Ναι / Αλεξίου Χαρούλα", true);
    }

    #[test]
    fn artists_must_be_credited_in_full() {
        check_match("Ναι / Μποφίλιου", "Ναι / Μποφίλιου Νατάσα", true);
        check_match("Ναι / Γιάννης Πάριος", "Ναι / Πάριος", false);
        check_match("Ναι / Νατάσσα Μποφίλιου", "Ναι / Ρουβάς Σάκης", false);
        check_match("Ναι / Haris Alexiou", "Ναι / Αλεξίου Χαρούλα", false);
        check_match("Ναι / !!!", "Ναι / Αλεξίου Χαρούλα", false);
    }

    #[test]
    fn composers_and_lyricists_are_credits_too() {
        let track = track("Ναι / Μίκης Θεοδωράκης");
        let credit = || vec!["Θεοδωράκης Μίκης".to_string()];
        let lyrics = "Στίχοι".to_string();

        for song in [
            Song {
                lyrics: lyrics.clone(),
                composers: credit(),
                ..Song::default()
            },
            Song {
                lyrics,
                lyricists: credit(),
                ..Song::default()
            },
        ] {
            assert!(song.matches(&track, &PluginConfig::default()), "{song:?}");
        }
    }

    #[test]
    fn albums_must_match_when_required() {
        let cfg = PluginConfig {
            require_album_match: true,
            ..PluginConfig::default()
        };
        let track = "Ναι / Χαρούλα Αλεξίου / Μια θάλασσα μικρή";
        check_match_with(
            &cfg,
            track,
            "Ναι / Αλεξίου Χαρούλα / Μια θάλασσα μικρή (1982)",
            true,
        );
        check_match_with(
            &cfg,
            track,
            "Ναι / Αλεξίου Χαρούλα / Ανθολόγιο (2004)",
            false,
        );
        check_match_with(&cfg, track, "Ναι / Αλεξίου Χαρούλα", false);
    }

    #[test]
    fn blank_lyrics_do_not_match() {
        let (_, song) = song("Ναι / Αλεξίου Χαρούλα");
        let song = Song {
            lyrics: " \n".to_string(),
            ..song
        };
        let track = track("Ναι / Χαρούλα Αλεξίου");
        assert!(!song.matches(&track, &PluginConfig::default()));
    }

    #[track_caller]
    fn check_search_results(body: &str, expected: &[(&str, &str)]) {
        let actual: Vec<_> = parse_search_results(body)
            .into_iter()
            .map(|result| (result.id, result.title))
            .collect();
        let expected: Vec<_> = expected
            .iter()
            .map(|&(id, title)| (id.to_string(), title.to_string()))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn search_results() {
        check_search_results(
            r#"9:["$","a",null,{"href":"/songs/abc","children":"Τραγούδια"}]
3a:["$","ul",null,{"children":[["$","li","135756",{"className":"py-2","children":["$","$L1c",null,{"href":"/songs/135756","className":"block hover:text-[color:var(--color-accent)]","children":[["$","div",null,{"children":[["$","span",null,{"children":[["$","span",null,{"className":"font-medium","children":[["$","mark","0",{"children":"Θα"}],["$","$1","1",{"children":" '"}],["$","mark","2",{"children":"ρθείς"}]]}],["$","span",null,{"className":"ml-2 text-xs","children":["· ","Μωράκης Τάκης · Κωνσταντοπούλου Νάντια"]}]]}],null]}],null]}]}],["$","li","48740",{"className":"py-2","children":["$","$L1c",null,{"href":"/songs/48740","children":[["$","div",null,{"children":[["$","span",null,{"children":[["$","span",null,{"className":"font-medium","children":[["$","$1","0",{"children":"Θεσσαλονίκη"}]]}],false]}],["$","span",null,{"children":2003}]]}],null]}]}]]}]"#,
            &[("135756", "Θα 'ρθείς"), ("48740", "Θεσσαλονίκη")],
        );
    }

    #[test]
    fn search_result_title_in_another_row() {
        check_search_results(
            r#"2f:["$","li","65577",{"children":["$","$L1c",null,{"href":"/songs/65577","children":[["$","span",null,{"className":"font-medium","children":"$L3b"}],"$L3c"]}]}]
3b:[["$","$1","0",{"children":"Αλύπητος χρόνος"}]]"#,
            &[("65577", "Αλύπητος χρόνος")],
        );
    }

    #[track_caller]
    fn check_song(body: &str, id: &str, expected: Option<Song>) {
        assert_eq!(parse_song(body, id).unwrap(), expected);
    }

    #[test]
    fn song_fields() {
        check_song(
            r#"1:["$","div",null,{"count":1,"song":{"id":777,"title":"Τραγούδι","lyrics":"Πρώτη γραμμή\nΔεύτερη γραμμή","lyricists":["Γκάτσος Νίκος"],"composers":["Χατζιδάκις Μάνος"],"singers":["Αλεξίου Χαρούλα"],"albums":["Δίσκος (1987)"],"versions":[{"versionNumber":1,"youtubeId":null}]},"signedIn":false}]"#,
            "777",
            Some(Song {
                lyrics: "Πρώτη γραμμή\nΔεύτερη γραμμή".to_string(),
                singers: vec!["Αλεξίου Χαρούλα".to_string()],
                composers: vec!["Χατζιδάκις Μάνος".to_string()],
                lyricists: vec!["Γκάτσος Νίκος".to_string()],
                albums: vec!["Δίσκος (1987)".to_string()],
            }),
        );
        check_song(
            r#"{"song":{"id":42,"versions":[]}}"#,
            "42",
            Some(Song::default()),
        );
    }

    #[test]
    fn song_missing_from_page() {
        check_song(r#"1:["$","div",null,{"count":0}]"#, "777", None);
        check_song(r#"{"song":{"id":777,"lyrics":"Στίχοι"}}"#, "77", None);
    }

    #[test]
    fn malformed_song() {
        assert!(parse_song(r#"{"song":{"id":6,"lyrics":"Στίχοι",}}"#, "6").is_err());
        assert!(parse_song(r#"{"song":{"id":5,"lyrics":"Στί"#, "5").is_err());
    }

    #[track_caller]
    fn check_lyrics(rows: &str, value: &str, expected: &str) {
        let body = format!(
            r#"0:[]{rows}
1:{{"song":{{"id":7,"lyrics":"{value}"}}}}"#
        );
        let song = parse_song(&body, "7").unwrap().unwrap();
        assert_eq!(song.lyrics, expected, "{body:?}");
    }

    #[test]
    fn lyrics_in_text_row() {
        check_lyrics("\n50:Td,Line 1\nLine 2", "$50", "Line 1\nLine 2");
        check_lyrics("\n4f:T8,γειά", "$4f", "γειά");
    }

    #[test]
    fn lyrics_in_missing_text_row() {
        check_lyrics("", "$50", "");
        check_lyrics("\nx50:Td,Line 1\nLine 2", "$50", "");
        check_lyrics("\n4f:T7,γειά", "$4f", "");
    }
}

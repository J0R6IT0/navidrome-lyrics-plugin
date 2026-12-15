use extism_pdk::warn;
use nd_pdk::host::matcher::{self, MatchOptions};
use nd_pdk::lyrics::TrackInfo;
use nd_pdk::types::SongRef;
use std::sync::OnceLock;
use std::time::Duration;
use unicode_normalization::char::decompose_canonical;

static ISRC: OnceLock<Option<String>> = OnceLock::new();

const DASHES: [char; 7] = [
    '-', '\u{2010}', '\u{2011}', '\u{2012}', '\u{2013}', '\u{2014}', '\u{2015}',
];

pub const APOSTROPHES: [char; 6] = ['\'', '\u{2018}', '\u{2019}', '\u{02BC}', '`', '\u{00B4}'];

const CREDIT_SEPARATORS: [char; 3] = [',', '&', '、'];

const TRIBUTE_MARKERS: &[&str] = &[
    "tribute",
    "karaoke",
    "cover",
    "covers",
    "performs",
    "cast of",
    "in the style of",
    "made famous",
    "originally performed",
];

const RENDITION_MARKERS: &[&str] = &[
    "instrumental",
    "inst",
    "karaoke",
    "off vocal",
    "backing track",
    "piano version",
    "piano ver",
    "piano cover",
    "cover",
    "originally performed",
    "in the style of",
    "made famous",
    "tribute",
    "beat",
    "music box",
    "8 bit",
    "カラオケ",
    "伴奏",
    "原唱",
    "翻自",
    "翻唱",
    "原曲歌手",
    "オリジナル歌手",
    "オリジナルアーティスト",
    "ピアノ",
    "钢琴",
    "纯音乐",
    "オルゴール",
    "八音盒",
];

pub trait TrackInfoExt {
    fn label(&self) -> String;
    fn has_artist(&self) -> bool;
    fn first_artist(&self) -> Option<&str>;
    fn all_artists(&self, separator: &str) -> String;
    fn duration(&self) -> Duration;
    fn clean_title(&self) -> String;
    fn matches_duration(&self, other: Duration, tolerance: Duration) -> bool;
    fn matches_album(&self, other: &str) -> bool;
    fn matches_title(&self, other: &str) -> bool;
    fn matches_artist(&self, credits: &str) -> bool;
    fn matches_song(&self, title: &str, credits: &str) -> bool;
    fn title_in_other_script(&self, other: &str) -> bool;
    fn isrc(&self) -> Option<&str>;
}

impl TrackInfoExt for TrackInfo {
    fn label(&self) -> String {
        track_label(&self.id, &self.artist, &self.title)
    }

    fn has_artist(&self) -> bool {
        !self.artists.is_empty()
    }

    fn first_artist(&self) -> Option<&str> {
        self.artists.first().map(|a| a.name.as_str())
    }

    fn all_artists(&self, separator: &str) -> String {
        self.artists
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(separator)
    }

    fn duration(&self) -> Duration {
        Duration::try_from_secs_f32(self.duration).unwrap_or_default()
    }

    fn clean_title(&self) -> String {
        clean_title(&self.title)
    }

    fn matches_duration(&self, other: Duration, tolerance: Duration) -> bool {
        other.abs_diff(self.duration()) <= tolerance
    }

    fn matches_album(&self, other: &str) -> bool {
        albums_match(&self.album, other)
    }

    fn matches_title(&self, other: &str) -> bool {
        titles_match(&self.title, other) && !adds_marker(&self.title, other, RENDITION_MARKERS)
    }

    fn matches_artist(&self, credits: &str) -> bool {
        let names = artist_names(self);
        artist_credited(&names, credits) || written_in_other_scripts(&names, credits)
    }

    fn matches_song(&self, title: &str, credits: &str) -> bool {
        let names = artist_names(self);

        if names.is_empty() {
            self.matches_title(title)
        } else if artist_credited(&names, credits) {
            self.matches_title(title) || self.title_in_other_script(title)
        } else {
            written_in_other_scripts(&names, credits) && self.matches_title(title)
        }
    }

    fn title_in_other_script(&self, other: &str) -> bool {
        written_in_other_scripts(&[&self.clean_title()], &clean_title(other))
            && !adds_marker(&self.title, other, RENDITION_MARKERS)
    }

    fn isrc(&self) -> Option<&str> {
        ISRC.get_or_init(|| lookup_isrc(self)).as_deref()
    }
}

fn artist_names(track: &TrackInfo) -> Vec<&str> {
    track.artists.iter().map(|a| a.name.as_str()).collect()
}

fn lookup_isrc(track: &TrackInfo) -> Option<String> {
    let song = SongRef {
        id: track.id.clone(),
        ..Default::default()
    };

    match matcher::match_songs(vec![song], MatchOptions::default()) {
        Ok(matches) => matches
            .into_iter()
            .next()
            .flatten()?
            .tags
            .get("isrc")?
            .iter()
            .find_map(|isrc| normalize_isrc(isrc)),
        Err(err) => {
            warn!("failed to look up the ISRC for '{}': {err}", track.label());
            None
        }
    }
}

fn normalize_isrc(raw: &str) -> Option<String> {
    let isrc: String = raw
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();

    let bytes = isrc.as_bytes();
    let valid = bytes.len() == 12
        && bytes[..2].iter().all(u8::is_ascii_uppercase)
        && bytes[2..5].iter().all(u8::is_ascii_alphanumeric)
        && bytes[5..].iter().all(u8::is_ascii_digit);

    valid.then_some(isrc)
}

fn clean_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut depth = 0u32;

    for c in title.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }

    out.split_whitespace()
        .take_while(|word| !word.chars().all(|c| DASHES.contains(&c)))
        .collect::<Vec<_>>()
        .join(" ")
}

fn titles_match(mine: &str, other: &str) -> bool {
    match (title_words(mine), title_words(other)) {
        (Some(mine), Some(other)) => mine.contains(&other) || other.contains(&mine),
        _ => false,
    }
}

fn title_words(title: &str) -> Option<String> {
    let title = fold(&clean_title(title))
        .replace('&', " and ")
        .replace(APOSTROPHES, "");
    let words = words(&title).collect::<Vec<_>>().join(" ");
    (!words.is_empty()).then(|| format!(" {words} "))
}

fn artist_key(name: &str) -> String {
    fold(name)
        .replace('&', "and")
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());

    for c in fast2s::convert(text).chars().flat_map(char::to_lowercase) {
        match c {
            'ς' => out.push('σ'),
            '\0'..='\u{58F}' | '\u{1E00}'..='\u{1FFF}' => decompose_canonical(c, |c| {
                if !matches!(c, '\u{300}'..='\u{36F}') {
                    out.push(c);
                }
            }),
            _ => out.push(c),
        }
    }
    out
}

fn adds_marker(mine: &str, other: &str, markers: &[&str]) -> bool {
    let has = |text: &str| {
        let text = fold(text);
        let padded = format!(" {} ", words(&text).collect::<Vec<_>>().join(" "));
        move |marker: &str| {
            if marker.is_ascii() {
                padded.contains(&format!(" {marker} "))
            } else {
                text.contains(marker)
            }
        }
    };
    let (mine, other) = (has(mine), has(other));

    markers.iter().any(|&marker| other(marker) && !mine(marker))
}

fn artist_credited(names: &[&str], credits: &str) -> bool {
    let key = artist_key(credits);
    let credited_names: Vec<_> = credits.split(CREDIT_SEPARATORS).map(artist_key).collect();
    let tribute = adds_marker(&names.join(" "), credits, TRIBUTE_MARKERS);

    !key.is_empty()
        && names.iter().any(|name| {
            let whole = artist_key(name);
            !whole.is_empty()
                && (!tribute && (key.contains(&whole) || whole.contains(&key))
                    || name
                        .split(CREDIT_SEPARATORS)
                        .map(artist_key)
                        .any(|part| !part.is_empty() && credited_names.contains(&part)))
        })
}

fn written_in_other_scripts(names: &[&str], credits: &str) -> bool {
    let tagged: Vec<_> = names.iter().filter_map(|name| is_latin(name)).collect();

    !tagged.is_empty() && is_latin(credits).is_some_and(|latin| tagged.contains(&true) != latin)
}

fn is_latin(name: &str) -> Option<bool> {
    let mut letters = name.chars().filter(|c| c.is_alphabetic()).peekable();
    letters.peek()?;
    Some(letters.any(|c| matches!(c, 'A'..='Z' | 'a'..='z' | 'À'..='ɏ' | 'Ḁ'..='ỿ')))
}

pub fn track_label(id: &str, artist: &str, title: &str) -> String {
    match (artist.trim(), title.trim()) {
        ("", "") => id.to_string(),
        ("", title) => title.to_string(),
        (artist, "") => artist.to_string(),
        (artist, title) => format!("{artist} - {title}"),
    }
}

const ALBUM_STOPWORDS: &[&str] = &["the", "a", "an", "and"];

const EDITION_TERMS: &[&str] = &[
    "deluxe",
    "edition",
    "remaster",
    "remastered",
    "anniversary",
    "expanded",
    "bonus",
    "special",
    "explicit",
    "clean",
    "mono",
    "stereo",
    "digital",
    "vinyl",
    "reissue",
    "version",
    "ver",
    "collectors",
    "disc",
    "cd",
    "part",
    "volume",
    "vol",
    "track",
    "tracks",
    "of",
    "from",
    "super",
    "box",
    "set",
    "complete",
    "ultimate",
    "definitive",
    "legacy",
    "platinum",
    "gold",
    "single",
    "ep",
    "album",
    "黑胶版", // "vinyl edition", seen from chinese providers
];

const VERSION_MARKERS: &[&str] = &[
    "live",
    "remix",
    "acoustic",
    "instrumental",
    "demo",
    "karaoke",
    "cover",
    "unplugged",
    "session",
    "alternate",
    "bootleg",
    "extended",
    "orchestral",
    "reimagined",
];

const ALBUM_MIN_MATCHED_PERCENT: usize = 80;

fn albums_match(mine: &str, other: &str) -> bool {
    let mine = normalize_album(mine);
    let other = normalize_album(other);

    if mine.is_empty() || other.is_empty() {
        return false;
    }
    if mine == other {
        return true;
    }

    let (mine_numbers, mine_words) = significant_terms(&mine);
    let (other_numbers, other_words) = significant_terms(&other);

    if mine_numbers != other_numbers {
        return false;
    }

    let (smaller, larger) = if mine_words.len() <= other_words.len() {
        (&mine_words, &other_words)
    } else {
        (&other_words, &mine_words)
    };

    if smaller.is_empty() {
        return larger.is_empty();
    }

    if smaller.len() == 1 && mine_numbers.is_empty() {
        return larger.len() == 1 && words_similar(smaller[0], larger[0]);
    }

    if version_markers_differ(smaller, larger) {
        return false;
    }

    let mut unmatched = larger.clone();
    let matched = smaller
        .iter()
        .filter(|w| {
            let similar = unmatched.iter().position(|o| words_similar(w, o));
            similar.map(|i| unmatched.swap_remove(i)).is_some()
        })
        .count();

    matched * 100 >= smaller.len() * ALBUM_MIN_MATCHED_PERCENT
}

fn normalize_album(album: &str) -> String {
    let album = strip_edition_brackets(&fold(album));
    words(&album).collect::<Vec<_>>().join(" ")
}

/// Drops bracketed edition annotations and unwraps any other bracketed text.
fn strip_edition_brackets(mut text: &str) -> String {
    let mut out = String::with_capacity(text.len());

    while let Some((before, inner, after)) = split_first_bracket_group(text) {
        out.push_str(before);
        if !is_edition_annotation(inner) {
            out.push(' ');
            out.push_str(inner);
            out.push(' ');
        }
        text = after;
    }

    out.push_str(text);
    out
}

/// Splits `text` around its first balanced bracket group, as `(before, inside, after)`.
fn split_first_bracket_group(text: &str) -> Option<(&str, &str, &str)> {
    text.char_indices().find_map(|(start, open)| {
        let close = closing_bracket(open)?;
        let inner_start = start + open.len_utf8();
        let mut depth = 0u32;

        for (offset, c) in text[inner_start..].char_indices() {
            if c == open {
                depth += 1;
            } else if c == close {
                if depth == 0 {
                    let end = inner_start + offset;
                    return Some((
                        &text[..start],
                        &text[inner_start..end],
                        &text[end + close.len_utf8()..],
                    ));
                }
                depth -= 1;
            }
        }
        None
    })
}

fn closing_bracket(open: char) -> Option<char> {
    Some(match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '（' => '）',
        '【' => '】',
        _ => return None,
    })
}

fn is_edition_annotation(text: &str) -> bool {
    let mut words = words(text).peekable();
    words.peek().is_some()
        && words.all(|w| EDITION_TERMS.contains(&w) || w.starts_with(|c: char| c.is_ascii_digit()))
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

/// Splits a normalized album into its sorted numeric tokens and its distinctive words.
fn significant_terms(album: &str) -> (Vec<&str>, Vec<&str>) {
    let (mut numbers, words): (Vec<_>, Vec<_>) = album
        .split_whitespace()
        .filter(|w| !ALBUM_STOPWORDS.contains(w) && !EDITION_TERMS.contains(w))
        .partition(|w| w.contains(|c: char| c.is_ascii_digit()));
    numbers.sort_unstable();
    (numbers, words)
}

fn version_markers_differ(a: &[&str], b: &[&str]) -> bool {
    let has_unmatched_marker = |words: &[&str], others: &[&str]| {
        words
            .iter()
            .any(|w| VERSION_MARKERS.contains(w) && !others.iter().any(|o| words_similar(w, o)))
    };
    has_unmatched_marker(a, b) || has_unmatched_marker(b, a)
}

fn words_similar(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }

    let longest = a.chars().count().max(b.chars().count());
    longest >= 4 && levenshtein(a, b) * 5 <= longest
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];

    for (i, ca) in a.chars().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use nd_pdk::types::ArtistRef;

    #[track_caller]
    fn check_label(id: &str, artist: &str, title: &str, expected: &str) {
        let track = TrackInfo {
            id: id.to_string(),
            artist: artist.to_string(),
            title: title.to_string(),
            ..Default::default()
        };
        assert_eq!(track.label(), expected);
    }

    #[track_caller]
    fn check_duration(secs: f32, expected: Duration) {
        let track = TrackInfo {
            duration: secs,
            ..Default::default()
        };
        assert_eq!(track.duration(), expected, "{secs}");
    }

    #[track_caller]
    fn check_clean_title(title: &str, expected: &str) {
        let track = TrackInfo {
            title: title.to_string(),
            ..Default::default()
        };
        assert_eq!(track.clean_title(), expected, "{title:?}");
    }

    #[track_caller]
    fn check_album_match(a: &str, b: &str, expected: bool) {
        for (mine, other) in [(a, b), (b, a)] {
            let track = TrackInfo {
                album: mine.to_string(),
                ..Default::default()
            };
            assert_eq!(
                track.matches_album(other),
                expected,
                "{mine:?} vs {other:?}"
            );
        }
    }

    #[test]
    fn label_uses_whatever_is_tagged() {
        check_label("id", "Artist", "Song", "Artist - Song");
        check_label("id", " ", "Song", "Song");
        check_label("id", "Artist", "", "Artist");
        check_label("id", "", "", "id");
    }

    #[test]
    fn duration_is_in_seconds() {
        check_duration(215.5, Duration::from_millis(215_500));
        check_duration(0.0, Duration::ZERO);
    }

    #[test]
    fn invalid_duration_is_zero() {
        check_duration(-1.0, Duration::ZERO);
        check_duration(f32::NAN, Duration::ZERO);
        check_duration(f32::INFINITY, Duration::ZERO);
        check_duration(1e20, Duration::ZERO);
    }

    #[test]
    fn clean_title_drops_brackets() {
        check_clean_title("Song (Live)", "Song");
        check_clean_title("Song [Remastered 2020]", "Song");
        check_clean_title("Song {Deluxe}", "Song");
        check_clean_title("Song (feat. Artist [Live])", "Song");
        check_clean_title("Song [Remix] (2020)", "Song");
    }

    #[test]
    fn clean_title_drops_dash_suffix() {
        check_clean_title("Song - Remastered 2011", "Song");
        check_clean_title("Song - Live - 2011 Remaster", "Song");
        check_clean_title("Song \u{2013} Live", "Song");
        check_clean_title("Song \u{2014} Live", "Song");
        check_clean_title("Song (Live) - Remastered", "Song");
    }

    #[test]
    fn clean_title_keeps_attached_dashes() {
        check_clean_title("Song-Title", "Song-Title");
        check_clean_title("Song -Title", "Song -Title");
    }

    #[test]
    fn clean_title_collapses_whitespace() {
        check_clean_title("Song   (Live)   Version", "Song Version");
    }

    #[test]
    fn clean_title_keeps_plain_titles() {
        check_clean_title("Song Title", "Song Title");
        check_clean_title("", "");
    }

    #[track_caller]
    fn check_title_match(a: &str, b: &str, expected: bool) {
        for (mine, other) in [(a, b), (b, a)] {
            let track = TrackInfo {
                title: mine.to_string(),
                ..Default::default()
            };
            assert_eq!(
                track.matches_title(other),
                expected,
                "{mine:?} vs {other:?}"
            );
        }
    }

    #[test]
    fn titles_match_ignoring_case_punctuation_and_annotations() {
        check_title_match("Don't Stop Me Now", "don’t stop me now", true);
        check_title_match("FATHER", "Father (feat. Travis Scott)", true);
        check_title_match("Song - Remastered 2011", "Song [Live]", true);
    }

    #[test]
    fn titles_match_when_one_contains_the_other() {
        check_title_match(
            "Stateside + Zara Larsson",
            "Stateside (with Zara Larsson)",
            true,
        );
        check_title_match("X (feat. Maluma) Remix", "X (Remix) [feat. Maluma]", true);
    }

    #[test]
    fn titles_match_with_an_ampersand_for_and() {
        check_title_match("Spicks & Specks", "Spicks and Specks", true);
        check_title_match("Rock&Roll", "Rock and Roll", true);
    }

    #[test]
    fn titles_match_ignoring_accents() {
        check_title_match("Senorita", "Señorita", true);
        check_title_match("Drogas y Depresion", "Drogas y Depresión", true);
        check_title_match("Αγάπη", "ΑΓΑΠΗ", true);
    }

    #[test]
    fn titles_match_ignoring_apostrophes() {
        check_title_match("Dont Stop Me Now", "Don't Stop Me Now", true);
        check_title_match("L’amour toujours", "L'amour Toujours", true);
    }

    #[test]
    fn different_titles_do_not_match() {
        check_title_match("PABLO", "Waves", false);
        check_title_match("Wish You Were Here", "The Machine Song (Demo #2)", false);
        check_title_match("Love", "Lovely Day", false);
    }

    #[test]
    fn empty_titles_never_match() {
        check_title_match("", "Song", false);
        check_title_match("(Untitled)", "Song", false);
    }

    #[track_caller]
    fn check_artist_match(artists: &[&str], credits: &str, expected: bool) {
        let track = TrackInfo {
            title: "Song".to_string(),
            artists: artists
                .iter()
                .map(|name| ArtistRef {
                    name: name.to_string(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        assert_eq!(
            track.matches_song("Song", credits),
            expected,
            "{artists:?} vs {credits:?}"
        );
    }

    #[test]
    fn artists_match_ignoring_case_spaces_and_dashes() {
        check_artist_match(&["JAY Z"], "Jay-Z", true);
        check_artist_match(&["Ne-Yo"], "NeYo", true);
        check_artist_match(&["Bee Gees"], "bee gees", true);
    }

    #[test]
    fn artists_match_ignoring_accents() {
        check_artist_match(&["JAY Z"], "JAŸ-Z", true);
        check_artist_match(&["Beyonce"], "Beyoncé", true);
        check_artist_match(&["Νατάσα Θεοδωρίδου"], "ΝΑΤΑΣΑ ΘΕΟΔΩΡΙΔΟΥ", true);
        check_artist_match(&["아이유"], "아이유 (IU)", true);
    }

    #[test]
    fn artists_match_ignoring_punctuation() {
        check_artist_match(
            &["Siouxsie and The Banshees"],
            "Siouxsie & The Banshees",
            true,
        );
        check_artist_match(&["Why Don’t We"], "Why Don't We", true);
        check_artist_match(&["India Arie"], "India.Arie", true);
    }

    #[test]
    fn unsplit_tags_match_any_credited_name() {
        check_artist_match(&["Dua Lipa & Elton John"], "Elton John, Dua Lipa", true);
        check_artist_match(&["Earth, Wind & Fire"], "Arcade Fire", false);
    }

    #[test]
    fn kana_voicing_marks_are_kept() {
        check_artist_match(&["ガガ"], "カカ", false);
    }

    #[test]
    fn artists_match_when_one_credit_contains_the_other() {
        check_artist_match(&["Dua Lipa"], "Dua Lipa & Elton John", true);
        check_artist_match(&["Elton John", "Dua Lipa"], "Dua Lipa", true);
    }

    #[test]
    fn different_artists_do_not_match() {
        check_artist_match(&["Jacques Brel"], "Mort Shuman", false);
        check_artist_match(&["Bee Gees"], "", false);
    }

    #[test]
    fn tribute_acts_do_not_match() {
        check_artist_match(&["Garth Brooks"], "Garth Brooks Tribute", false);
        check_artist_match(&["KISS"], "Kiss Cover Show", false);
        check_artist_match(&["Pink Floyd"], "The Machine Performs Pink Floyd", false);
        check_artist_match(
            &["Queen"],
            "Galileéo, Scaramouche, Killer Queen & The Cast of \"We Will Rock You\"",
            false,
        );
    }

    #[test]
    fn exact_names_override_tribute_words() {
        check_artist_match(&["U2 Tribute Band"], "U2 Tribute Band", true);
        check_artist_match(
            &["Antonio Banderas"],
            "The Cast Of Journey To Bethlehem、Antonio Banderas、Joel Smallbone",
            true,
        );
    }

    #[test]
    fn names_in_other_scripts_match() {
        check_artist_match(&["米津玄師"], "Kenshi Yonezu", true);
        check_artist_match(&["Eden Ben Zaken"], "עדן בן זקן", true);
        check_artist_match(&["עדן בן זקן"], "Eden Ben Zaken", true);
        check_artist_match(&["Notis Sfakianakis"], "Νότης Σφακιανάκης", true);
    }

    #[test]
    fn names_in_one_script_must_match() {
        check_artist_match(&["Garth Brooks"], "Country Music Ensemble", false);
        check_artist_match(&["周杰倫"], "林俊杰", false);
        check_artist_match(&["Official髭男dism"], "OFFICIAL HIGE DANDISM", false);
        check_artist_match(&["米津玄師", "Kenshi Yonezu"], "Lisa", false);
        check_artist_match(&["112"], "Diddy", false);
    }

    #[test]
    fn chinese_names_match_across_variants() {
        check_artist_match(&["周杰倫"], "周杰伦", true);
        check_title_match("髮如雪", "发如雪", true);
    }

    #[track_caller]
    fn check_song_match(mine: (&str, &str), other: (&str, &str), expected: bool) {
        let track = TrackInfo {
            title: mine.0.to_string(),
            artists: vec![ArtistRef {
                name: mine.1.to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            track.matches_song(other.0, other.1),
            expected,
            "{mine:?} vs {other:?}"
        );
    }

    #[test]
    fn titles_in_other_scripts_match_the_same_artist() {
        check_song_match(
            ("ハッピーエンド", "back number"),
            ("Happy End", "back number"),
            true,
        );
        check_song_match(
            ("백화요란 (Inside Out)", "RESCENE"),
            ("Inside Out", "RESCENE"),
            true,
        );
    }

    #[test]
    fn renditions_do_not_match() {
        check_song_match(
            ("怪獣", "サカナクション"),
            ("怪獣 (Piano Version)", "Piano Echoes"),
            false,
        );
        check_song_match(
            ("Dynamite", "防彈少年團"),
            ("Dynamite (Instrumental)", "BTS"),
            false,
        );
        check_song_match(
            ("夜曲", "周杰倫"),
            ("夜曲 (鋼琴版) (原唱 : 周杰倫)", "纪钧瀚"),
            false,
        );
        check_song_match(
            ("Back In Black", "AC/DC"),
            ("Back In Black (Made Famous by AC/DC)", "AC/DC"),
            false,
        );
    }

    #[test]
    fn tagged_renditions_still_match() {
        check_song_match(
            ("Dynamite (Instrumental)", "BTS"),
            ("Dynamite (Instrumental)", "BTS"),
            true,
        );
        check_song_match(
            ("Beat It", "Michael Jackson"),
            ("Beat It", "Michael Jackson"),
            true,
        );
    }

    #[test]
    fn titles_in_other_scripts_need_a_named_artist() {
        check_song_match(
            ("꿈꾸던 어른이 되었나요?", "머무르"),
            ("The Adult I Dreamed Of", "meomuru"),
            false,
        );
        check_song_match(
            ("Happy End", "back number"),
            ("Blue Amber", "back number"),
            false,
        );
    }

    #[test]
    fn a_track_without_artists_matches_any_credits() {
        check_artist_match(&[], "Anyone", true);
    }

    #[test]
    fn albums_match_ignoring_case_and_punctuation() {
        check_album_match("Born to Run", "born to run", true);
        check_album_match("Born to Run", "Born, To Run!", true);
        check_album_match("Motorhead", "Motörhead", true);
    }

    #[test]
    fn albums_match_ignoring_edition() {
        check_album_match(
            "Born to Run",
            "Born to Run (30th Anniversary Edition)",
            true,
        );
        check_album_match("Born to Run", "Born To Run - Deluxe Edition", true);
        check_album_match("Born to Run", "Born to Run (Remastered)", true);
        check_album_match("Nevermind", "Nevermind (Super Deluxe Edition)", true);
        check_album_match("Metallica", "Metallica (Deluxe Box Set)", true);
        check_album_match("Fearless", "Fearless (Platinum Edition)", true);
        check_album_match("Paradise", "Paradise - Single", true);
        check_album_match("Some Title", "Some Title - EP", true);
    }

    #[test]
    fn albums_match_ignoring_artist_prefix() {
        check_album_match("Hotel California", "Eagles - Hotel California", true);
        check_album_match("Bohemian Rhapsody", "Queen - Bohemian Rhapsody", true);
    }

    #[test]
    fn albums_match_despite_typos() {
        check_album_match("Highway 61 Revisited", "Highway 61 Revisted", true);
    }

    #[test]
    fn albums_match_with_fewer_or_reordered_words() {
        check_album_match(
            "Bruce Springsteen & The E Street Band Live 1975-85",
            "Live/1975-85",
            true,
        );
        check_album_match("The Beatles", "Beatles, The", true);
        check_album_match("Thunder Road (Live)", "Thunder Road Live", true);
    }

    #[test]
    fn different_albums_do_not_match() {
        check_album_match("Born to Run", "Born in the U.S.A.", false);
        check_album_match("Highway 61 Revisited", "Highway to Hell", false);
    }

    #[test]
    fn other_versions_do_not_match() {
        check_album_match("Fearless", "Fearless (Taylor's Version)", false);
        check_album_match(
            "Ultimate Singer-Songwriters",
            "Ultimate Singer-Songwriters (Live)",
            false,
        );
        check_album_match("Born to Run", "Born to Run Live", false);
        check_album_match("Dynamite", "Dynamite (Remix)", false);
        check_album_match(
            "Dynamite (DayTime Ver.)",
            "Dynamite (NightTime Ver.)",
            false,
        );
        check_album_match("Live in New York City", "Love in New York City", false);
    }

    #[test]
    fn numbers_must_match_exactly() {
        check_album_match(
            "Bruce Springsteen & The E Street Band Live 1975-85",
            "Bruce Springsteen & The E Street Band Live 1978-85",
            false,
        );
        check_album_match("Live at Wembley 1985", "Live at Wembley", false);
        check_album_match("Hits 1 1 2", "Hits 1 2 2", false);
    }

    #[test]
    fn repeated_words_match_once() {
        check_album_match("Love Love Love", "Love Me Tender", false);
        check_album_match("Bang Bang", "Bang Your Head", false);
    }

    #[test]
    fn short_generic_names_do_not_match_longer_ones() {
        check_album_match("Live", "Wrecking Ball Live", false);
        check_album_match("Meet the Beatles", "The Beatles", false);
    }

    #[test]
    fn empty_albums_never_match() {
        check_album_match("", "Born to Run", false);
        check_album_match("", "", false);
    }

    #[track_caller]
    fn check_isrc(raw: &str, expected: Option<&str>) {
        assert_eq!(normalize_isrc(raw).as_deref(), expected);
    }

    #[test]
    fn isrcs_are_normalized() {
        check_isrc("USRC17607839", Some("USRC17607839"));
        check_isrc("US-RC1-76-07839", Some("USRC17607839"));
        check_isrc(" us-rc1-76-07839 ", Some("USRC17607839"));
        check_isrc("GB 2LD 06 00001", Some("GB2LD0600001"));
    }

    #[test]
    fn invalid_isrcs_are_rejected() {
        check_isrc("", None);
        check_isrc("USRC1760783", None);
        check_isrc("USRC176078390", None);
        check_isrc("1SRC17607839", None);
        check_isrc("USRC1760783X", None);
        check_isrc("US-RC!-76-07839", None);
    }
}

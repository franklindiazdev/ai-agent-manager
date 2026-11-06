//! How the app writes names, times and the words of others into its own sentences.

use std::fmt::Display;
use std::time::Duration;

/// Two of these next to each other look like the mark at the end. One of them is common in
/// names.
const HALF_OF_THE_MARK: &str = "'`´‘’ʻʼꞋꞌ׳＇་ᱸᔅᔇᔾ";
/// The signs that are common in names, besides those of a keyboard, arrows, shapes and
/// pictures. The last one stands for a byte that is no text.
const COMMON_SIGNS: &str = "¡¿«»‹›·•…‐‑‒–—―†‡¦¬¯¸¤¢£¥€©®™°‰§¶№±×÷−√∞≈≠≤≥\
    ،؛؟٪־।॥་、。〈〉《》「」『』【】〔〕〜～・（）［］｛｝！？：；，．＆＋－＝＃％＠＊／＿�";

/// A path, or what another program has said, between quotation marks. An agent can give a
/// folder a whole sentence as its name, and everyone has to see where that begins and
/// ends. So a quotation mark in it is written as an escape. So is everything that may look
/// like one, that cannot be seen, that changes the direction of the text or that only
/// looks like a space. No list of what looks like a mark would ever be complete, so this
/// goes the other way: what is usual in a name stays, in the languages of today. A few of
/// their letters look like a mark all the same, such as two of the Hebrew yod.
pub(crate) fn quoted(text: impl Display) -> String {
    let text = text.to_string();
    // It is meant for Rust, where a single quote needs an escape as well.
    let text = text.escape_debug().to_string().replace("\\'", "'");
    let is_half = |c| HALF_OF_THE_MARK.contains(c);
    let mut quoted = String::from('"');
    let mut last = ' ';
    // What an accent would be on.
    let mut under = ' ';
    for c in text.chars() {
        let stays = if is_half(c) {
            !is_half(last)
        } else if is_accent(c) {
            can_be_on(c, under)
        } else {
            c.is_ascii() || is_usual_sign(c) || c.is_alphanumeric() && !is_odd_letter(c)
        };
        if stays {
            quoted.push(c);
        } else {
            quoted.extend(c.escape_unicode());
        }
        if !stays || !is_accent(c) {
            under = if stays && !is_half(c) { c } else { ' ' };
        }
        last = c;
    }
    quoted.push('"');
    quoted
}

fn is_usual_sign(c: char) -> bool {
    // Not the ornaments between the pictures, which have quotation marks and small strokes.
    let is_picture = matches!(c,
        '\u{2190}'..='\u{21ff}' | '\u{25a0}'..='\u{26ff}' | '\u{1f000}'..='\u{1f64f}'
        | '\u{1f680}'..='\u{1f6ff}' | '\u{1f7e0}'..='\u{1f7ff}' | '\u{1f900}'..='\u{1faff}');
    COMMON_SIGNS.contains(c) || is_picture
}

/// Letters that are small and high, as a quotation mark is, or drawn as nothing, and those
/// of scripts that are only in old texts.
fn is_odd_letter(c: char) -> bool {
    matches!(c,
        // Raised letters and tones.
        '\u{2b0}'..='\u{2ff}' | '\u{374}' | '\u{37a}' | '\u{559}' | '\u{5f2}' | '\u{674}'
        | '\u{7f4}' | '\u{7f5}' | '\u{971}' | '\u{10fc}' | '\u{1d2c}'..='\u{1dbf}'
        | '\u{2071}' | '\u{207f}' | '\u{2c7c}' | '\u{2c7d}' | '\u{2d6f}' | '\u{2e2f}'
        | '\u{a67f}' | '\u{a69c}' | '\u{a69d}' | '\u{a700}'..='\u{a721}' | '\u{a770}'
        | '\u{a7f2}'..='\u{a7f9}' | '\u{a8f2}'..='\u{a8fb}' | '\u{a9e6}' | '\u{aa70}'
        | '\u{ab5c}'..='\u{ab5f}' | '\u{ab69}'
        // Ends of syllables in Cree and its neighbours.
        | '\u{141c}'..='\u{142a}' | '\u{144a}' | '\u{144b}' | '\u{18b0}'..='\u{18ff}'
        // Numbers among the ornaments, which have quotation marks as well.
        | '\u{2700}'..='\u{27bf}'
        // Nothing.
        | '\u{3164}' | '\u{ffa0}'
        // Hebrew and Arabic letters with a fixed form, which only old programs write.
        | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{fefe}'
        // Old scripts, and all beyond the usual ones but the Chinese characters there.
        | '\u{800}'..='\u{83f}' | '\u{1680}'..='\u{16ff}' | '\u{1cd0}'..='\u{1cff}'
        | '\u{10000}'..='\u{1ffff}')
}

/// Accents and other marks on a letter, and the vowels of Korean, which some systems write
/// as characters of their own.
fn is_accent(c: char) -> bool {
    // Rust writes an escape for them if they are alone.
    let is_mark = !c.is_ascii() && c.escape_debug().len() > 1;
    is_mark || matches!(c, '\u{1160}'..='\u{11ff}' | '\u{d7b0}'..='\u{d7ff}')
}

fn can_be_on(accent: char, under: char) -> bool {
    let block = |c| u32::from(c) >> 8;
    match accent {
        // Two strokes, which are only usual in Hungarian and Chuvash.
        '\u{30b}' => "oOuUуУ".contains(under),
        // Those that a European language or Vietnamese has.
        '\u{300}'..='\u{304}'
        | '\u{306}'..='\u{30c}'
        | '\u{313}'
        | '\u{314}'
        | '\u{31b}'
        | '\u{323}'..='\u{331}'
        | '\u{342}'
        | '\u{345}' => under.is_alphabetic() && matches!(block(under), 0..=5 | 0x1e | 0x1f),
        '\u{300}'..='\u{36f}' => false,
        // Two strokes with a place of their own.
        '\u{ff9e}' => false,
        // The look of a picture, which many of them have.
        '\u{fe0f}' => !under.is_ascii() && !under.is_alphanumeric(),
        // In other scripts, the letters are close to their marks.
        _ => under.is_alphanumeric() && block(under) == block(accent),
    }
}

/// Writes 85746 as `85,746`.
pub(crate) fn with_commas(number: u64) -> String {
    let digits = number.to_string();
    let mut written = String::new();
    for (place, digit) in digits.chars().enumerate() {
        if place > 0 && (digits.len() - place).is_multiple_of(3) {
            written.push(',');
        }
        written.push(digit);
    }
    written
}

/// A limit of time in words, such as "10 minutes". Seconds if it is not a whole number of
/// minutes.
pub(crate) fn time(time: Duration) -> String {
    let seconds = time.as_secs();
    let (number, unit) = match seconds % 60 {
        0 => (seconds / 60, "minute"),
        _ => (seconds, "second"),
    };
    let ending = if number == 1 { "" } else { "s" };
    format!("{number} {unit}{ending}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_have_commas() {
        for (number, text) in [(1, "1"), (999, "999"), (1000, "1,000")] {
            assert_eq!(with_commas(number), text);
        }
        assert_eq!(with_commas(123_456_789), "123,456,789");
    }

    #[test]
    fn a_time_is_in_minutes_if_they_are_whole() {
        for (seconds, expected) in [
            (1, "1 second"),
            (59, "59 seconds"),
            (60, "1 minute"),
            (90, "90 seconds"),
            (1800, "30 minutes"),
        ] {
            assert_eq!(time(Duration::from_secs(seconds)), expected);
        }
    }

    #[test]
    fn a_name_ends_at_the_last_quotation_mark() {
        for (name, expected) in [
            ("~/Projects/shop", r#""~/Projects/shop""#),
            // Usual names stay as they are, also with an accent that is a character of its
            // own.
            (
                "~/It's Pérez (2026) – «año»",
                r#""~/It's Pérez (2026) – «año»""#,
            ),
            ("~/Pe\u{301}rez", "\"~/Pe\u{301}rez\""),
            (r#"~/My "data""#, r#""~/My \"data\"""#),
            (r"~/a\", r#""~/a\\""#),
            ("~/a”. Run “b", r#""~/a\u{201d}. Run \u{201c}b""#),
            ("~/a''. Run ''b", r#""~/a'\u{27}. Run '\u{27}b""#),
            ("~/a’’’ b", r#""~/a’\u{2019}\u{2019} b""#),
            // A new line, the other direction, no width, and a space that is none.
            (
                "~/a\nb\u{2028}c\u{202e}d\u{200b}e\u{a0}f",
                r#""~/a\nb\u{2028}c\u{202e}d\u{200b}e\u{a0}f""#,
            ),
            ("~/a\u{3164}b", r#""~/a\u{3164}b""#),
            // Halves of different kinds, and one with nothing visible between them.
            ("~/a'ˈ. Run", r#""~/a'\u{2c8}. Run""#),
            ("~/a'ʼ. Run", r#""~/a'\u{2bc}. Run""#),
            ("~/a'\u{34f}'. Run", r#""~/a'\u{34f}'. Run""#),
        ] {
            assert_eq!(quoted(name), expected);
        }
    }

    #[test]
    fn usual_names_stay_as_they_are_in_every_language() {
        for name in [
            "Año 2026 – ¿qué? ¡sí! 5 €, 20 °C, 1.ª",
            "l’été… Hawaiʻi, Kꞌicheꞌ",
            // As a Mac writes them: each accent is a character of its own.
            "Pe\u{301}rez, Erdo\u{30b}, Vie\u{323}\u{302}t, Αθη\u{301}να, Кии\u{306}",
            "חיים, ג׳ירפה, תל־אביב, שָׁלוֹם",
            "مشروع، شُكْرًا؟ ٢٠٢٦",
            "プロジェクト（２０２６）・「データ」、人々",
            "フ\u{309a}ロシ\u{3099}ェクト",
            "हिन्दी परियोजना। हूँ",
            "โครงการที่หนึ่ง, 项目《一》, 프로젝트",
            "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}",
            "🗂\u{fe0f} Shop ★ 3 → 4, H₂O, №5, ©, caf�",
        ] {
            assert_eq!(quoted(name), format!("\"{name}\""));
        }
    }

    #[test]
    fn nothing_that_looks_like_the_mark_at_the_end_stays() {
        let escaped = |c: char| format!("\"~/a{}. Run\"", c.escape_unicode());
        // All of it, or half of it.
        let whole = "“”„‟″‴‶‷⁗ʺ˝ˮ˵˶״ײ〃〝〞〟゛ﾞ＂❝❞🙶🙷🙸⹂᳓¨ᐥᐦ⠃ꧦﹰﱞ🢞𞁐\u{30b}\u{30e}";
        let half = "ˈʹʽ՚՛ߴߵ΄᾿᾽´`′‵‛‚❛❜ᑊᛌⸯ\u{30d}\u{315}";
        for c in whole.chars() {
            assert_eq!(quoted(format!("~/a{c}. Run")), escaped(c));
        }
        for c in half.chars().chain("'‘’ʻʼꞌ׳＇་ᔅ".chars()) {
            let name = quoted(format!("~/a{c}{c}. Run"));
            assert!(name.contains(&c.escape_unicode().to_string()), "{name}");
        }
        // Whole blocks, because a list has gaps: raised letters, punctuation and ornaments.
        for (block, usual) in [
            ('\u{2b0}'..='\u{2ff}', "ʻʼ"),
            ('\u{2010}'..='\u{205f}', "‐‑‒–—―‘’†‡•…‰‹›"),
            ('\u{2700}'..='\u{27bf}', ""),
            ('\u{1f650}'..='\u{1f67f}', ""),
        ] {
            for c in block.filter(|c| !usual.contains(*c)) {
                assert_eq!(quoted(format!("~/a{c}. Run")), escaped(c));
            }
        }
        // An accent belongs to a letter of its own script, which stays itself.
        for name in [
            "~/a.\u{301}",
            "~/a \u{308}",
            "~/a\u{64b}",
            "~/日\u{301}",
            "~/a\u{3099}",
            "~/a\u{fe0f}",
            "~/aᅵ",
            "~/aʰ\u{301}",
            "~/aʼ\u{301}",
        ] {
            let accent = name.chars().last().unwrap().escape_unicode();
            assert!(quoted(name).ends_with(&format!("{accent}\"")), "{name:?}");
        }
    }
}

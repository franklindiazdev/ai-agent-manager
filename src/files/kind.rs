//! What a content is. Its name says nothing about that, because everybody can write there
//! what they want.

use std::borrow::Cow;

use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use serde::{Serialize, Serializer};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    /// One that agents can see. Which one, `image_type` says.
    Image,
    Pdf,
    Word,
    Excel,
    /// From before 2007.
    OldExcel,
    PowerPoint,
    Epub,
    Other,
}

impl Kind {
    const ALL: [Kind; 9] = [
        Kind::Text,
        Kind::Image,
        Kind::Pdf,
        Kind::Word,
        Kind::Excel,
        Kind::OldExcel,
        Kind::PowerPoint,
        Kind::Epub,
        Kind::Other,
    ];

    /// As it is stored, and as the browser and agents get it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Image => "image",
            Kind::Pdf => "pdf",
            Kind::Word => "word",
            Kind::Excel => "excel",
            Kind::OldExcel => "old-excel",
            Kind::PowerPoint => "powerpoint",
            Kind::Epub => "epub",
            Kind::Other => "other",
        }
    }
}

impl Serialize for Kind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl FromSql for Kind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Kind> {
        let name = value.as_str()?;
        Kind::ALL
            .into_iter()
            .find(|kind| kind.name() == name)
            .ok_or(FromSqlError::InvalidType)
    }
}

pub fn kind_of(content: &[u8]) -> Kind {
    if image_type(content).is_some() {
        return Kind::Image;
    }
    if content.starts_with(b"%PDF-") {
        return Kind::Pdf;
    }
    if let Some(kind) = kind_of_archive(content) {
        return kind;
    }
    // A workbook in the format that Office had for everything. Names are in UTF-16 there.
    if content.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1")
        && contains(content, b"W\0o\0r\0k\0b\0o\0o\0k\0")
    {
        return Kind::OldExcel;
    }
    if is_text(content) {
        Kind::Text
    } else {
        Kind::Other
    }
}

/// The media type of an image that agents can see.
pub fn image_type(content: &[u8]) -> Option<&'static str> {
    let begins = |begin: &[u8]| content.starts_with(begin);
    if begins(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if begins(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if begins(b"GIF87a") || begins(b"GIF89a") {
        Some("image/gif")
    } else if begins(b"RIFF") && content.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

/// Documents of today are archives with certain files in them. Nothing for others.
fn kind_of_archive(content: &[u8]) -> Option<Kind> {
    let first = content.strip_prefix(b"PK\x03\x04")?;
    // The name of the first file comes after 26 more bytes.
    if first
        .get(26..)
        .is_some_and(|name| name.starts_with(b"mimetypeapplication/epub+zip"))
    {
        return Some(Kind::Epub);
    }
    let names = names_in_archive(content).unwrap_or(content);
    [
        (&b"word/document.xml"[..], Kind::Word),
        (b"xl/workbook.xml", Kind::Excel),
        (b"ppt/presentation.xml", Kind::PowerPoint),
    ]
    .into_iter()
    .find_map(|(name, kind)| contains(names, name).then_some(kind))
}

/// The list at the end of an archive. A workbook inside a presentation is not in it.
fn names_in_archive(content: &[u8]) -> Option<&[u8]> {
    let end = content
        .windows(4)
        .rposition(|bytes| bytes == b"PK\x05\x06")?;
    let begin = content.get(end + 16..end + 20)?;
    let begin = u32::from_le_bytes(begin.try_into().ok()?);
    content.get(begin as usize..end)
}

fn contains(content: &[u8], part: &[u8]) -> bool {
    content.windows(part.len()).any(|bytes| bytes == part)
}

/// Whether it has none of the control characters that no text has.
fn is_text(content: &[u8]) -> bool {
    let is_usual = |byte: u8| byte >= b' ' || b"\t\n\r\x0c\x1b".contains(&byte);
    if is_utf16(content) {
        // There, half of the bytes are zero.
        to_text(content).bytes().all(is_usual)
    } else {
        content.iter().copied().all(is_usual)
    }
}

/// Whether it begins with the mark of UTF-16.
fn is_utf16(content: &[u8]) -> bool {
    Encoding::for_bom(content).is_some_and(|(encoding, _)| encoding != UTF_8)
}

/// UTF-8 with or without a mark, UTF-16 with one, and otherwise Windows-1252, which is
/// what Excel writes for CSV.
pub fn to_text(content: &[u8]) -> Cow<'_, str> {
    decode(content).0
}

/// `to_text`, and the name of the encoding if it is not UTF-8.
pub(crate) fn decode(content: &[u8]) -> (Cow<'_, str>, Option<&'static str>) {
    let (encoding, content) = match Encoding::for_bom(content) {
        Some((encoding, mark)) => (encoding, &content[mark..]),
        None => match str::from_utf8(content) {
            Ok(text) => return (Cow::Borrowed(text), None),
            Err(_) => (WINDOWS_1252, content),
        },
    };
    let (text, _) = encoding.decode_without_bom_handling(content);
    let name = match encoding {
        encoding if encoding == UTF_8 => None,
        encoding if encoding == WINDOWS_1252 => Some("Windows-1252"),
        // The only others that a mark can stand for.
        _ => Some("UTF-16"),
    };
    (text, name)
}

/// How known tokens begin, how many characters at least come after that, and which ones
/// besides letters and digits.
const TOKENS: [(&str, usize, &str); 11] = [
    // Less than half of one, because a terminal breaks it over two lines.
    ("sk-ant-", 40, "-_"),
    ("ghp_", 36, ""),
    ("gho_", 36, ""),
    ("github_pat_", 82, "_"),
    ("glpat-", 20, "-_"),
    ("xoxb-", 30, "-"),
    ("xoxp-", 36, "-"),
    ("AKIA", 16, ""),
    ("AIza", 35, "-_"),
    // Keys of age.
    ("AGE-SECRET-KEY-1", 58, ""),
    ("AGE-SECRET-KEY-PQ-1", 58, ""),
];

/// The length of the shortest text that is searched for.
const SHORTEST: usize = 20;

/// Whether agents should not see it before the operator has decided so. It does not find
/// every key.
pub fn looks_like_a_key(name: &str, content: &[u8]) -> bool {
    let name = name.trim().to_lowercase();
    if name == ".env" || name.starts_with(".env.") {
        return true;
    }
    // The second is the database of KeePass.
    if is_pkcs12(content) || content.starts_with(b"\x03\xd9\xa2\x9a") {
        return true;
    }
    let utf16 = is_utf16(content).then(|| to_text(content));
    let content = utf16.as_deref().map_or(content, str::as_bytes);
    // All that is searched for is ASCII. So it is the same in every other encoding, and also
    // in what is no text, in one of the pieces between the bytes that are no UTF-8. This
    // needs no copy of the content, which can be large.
    let mut texts = content.utf8_chunks().map(|chunk| chunk.valid());
    texts.any(|text| {
        text.len() >= SHORTEST
            && (has_private_key(text)
                || has_wireguard_key(text)
                || TOKENS.iter().any(|token| has_token(text, *token)))
    })
}

fn has_private_key(text: &str) -> bool {
    // Such as `RSA PRIVATE KEY` or `PGP PRIVATE KEY BLOCK`.
    let is_private = |(at, begin): (usize, &str)| {
        let label = text[at + begin.len()..].split(['-', '\n']).next();
        label.is_some_and(|label| label.contains("PRIVATE KEY"))
    };
    text.contains("PuTTY-User-Key-File-") || text.match_indices("-----BEGIN ").any(is_private)
}

/// `PrivateKey = ` and 32 bytes in base64. A `PublicKey` is no secret.
fn has_wireguard_key(text: &str) -> bool {
    let space = [' ', '\t'];
    let is_usual = |byte: &u8| byte.is_ascii_alphanumeric() || b"+/".contains(byte);
    text.match_indices("PrivateKey").any(|(at, begin)| {
        let rest = text[at + begin.len()..].trim_start_matches(space);
        let key = rest.strip_prefix('=').unwrap_or_default();
        let key = key.trim_start_matches(space).as_bytes();
        key.get(43) == Some(&b'=') && key[..43].iter().all(is_usual)
    })
}

fn has_token(text: &str, (begin, many, others): (&str, usize, &str)) -> bool {
    let is_plain = |c: char| c.is_ascii_alphanumeric();
    let is_usual = |c: &char| is_plain(*c) || others.contains(*c);
    text.match_indices(begin).any(|(at, _)| {
        let rest = &text[at + begin.len()..];
        if rest.chars().take(many).filter(is_usual).count() < many {
            return false;
        }
        // Four letters can be there by accident, in the middle of an image that is written
        // as text. A letter only before them can belong to an escape, such as `\n` or `%3D`.
        let accident = begin.chars().all(is_plain)
            && text[..at].ends_with(is_plain)
            && rest[many..].starts_with(is_plain);
        !accident
    })
}

/// A certificate with its key, such as `.p12` and `.pfx`: a sequence with the version 3 and
/// another sequence, which begins with one of the types of PKCS#7.
fn is_pkcs12(content: &[u8]) -> bool {
    in_sequence(content)
        .and_then(|content| content.strip_prefix(b"\x02\x01\x03"))
        .and_then(in_sequence)
        .is_some_and(|content| content.starts_with(b"\x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x07"))
}

/// What comes after the beginning of a sequence in DER or BER.
fn in_sequence(content: &[u8]) -> Option<&[u8]> {
    let [0x30, length, rest @ ..] = content else {
        return None;
    };
    // The length itself, or how many bytes it has that come now.
    let more = if *length > 0x80 { length & 0x7f } else { 0 };
    rest.get(usize::from(more)..)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/files");
        fs::read(folder.join(name)).unwrap()
    }

    #[test]
    fn a_kind_is_found_in_the_content() {
        for (name, kind) in [
            ("logo.png", Kind::Image),
            // The same one.
            ("logo.txt", Kind::Image),
            ("logo.jpg", Kind::Image),
            ("logo.gif", Kind::Image),
            ("logo.webp", Kind::Image),
            ("letter.pdf", Kind::Pdf),
            ("letter.docx", Kind::Word),
            ("prices.xlsx", Kind::Excel),
            ("prices.xls", Kind::OldExcel),
            ("slides.pptx", Kind::PowerPoint),
            ("book.epub", Kind::Epub),
            // From before 2007, which nothing reads.
            ("letter.doc", Kind::Other),
            ("prices-windows.csv", Kind::Text),
            ("prices-utf16.csv", Kind::Text),
        ] {
            assert_eq!(kind_of(&fixture(name)), kind, "{name}");
        }
        for (name, media_type) in [
            ("logo.txt", Some("image/png")),
            ("logo.jpg", Some("image/jpeg")),
            ("logo.gif", Some("image/gif")),
            ("logo.webp", Some("image/webp")),
            ("letter.pdf", None),
        ] {
            assert_eq!(image_type(&fixture(name)), media_type, "{name}");
        }
        for (content, kind) in [
            (&b""[..], Kind::Text),
            (b"<!doctype html><script></script>", Kind::Text),
            ("Año\t2026\r\n\x0c\x1b[1mbold".as_bytes(), Kind::Text),
            (b"\xef\xbb\xbfwith a mark", Kind::Text),
            // Its name is no proof.
            (b"PK is how word/document.xml begins", Kind::Text),
            (b"PK\x03\x04 nothing known in it", Kind::Other),
            (b"PK\x03\x04", Kind::Other),
            (b"a\0b", Kind::Other),
            (b"\x07", Kind::Other),
            // The mark, and then what is no text.
            (b"\xff\xfe\0\0a\0\0\0", Kind::Other),
        ] {
            let shown = content.escape_ascii();
            assert_eq!(kind_of(content), kind, "{shown}");
        }
    }

    /// Such as a presentation with a chart, or a folder with documents.
    #[test]
    fn a_document_inside_another_one_does_not_count() {
        // Stored as it is, which `zip` does with what cannot be made smaller.
        let inner = fixture("prices.xlsx");
        let outer = fixture("slides.pptx");
        let (first, rest) = outer.split_at(30);
        let end = outer.windows(4).rposition(|bytes| bytes == b"PK\x05\x06");
        let begin = u32::from_le_bytes(outer[end.unwrap() + 16..][..4].try_into().unwrap());
        let mut both = [first, &inner, rest].concat();
        let moved = (begin as usize + inner.len()) as u32;
        both[end.unwrap() + inner.len() + 16..][..4].copy_from_slice(&moved.to_le_bytes());
        assert!(contains(&both, b"xl/workbook.xml"));

        assert_eq!(kind_of(&both), Kind::PowerPoint);
    }

    #[test]
    fn text_from_windows_is_right() {
        let expected = "Land;Preis\r\nEspaña;5 €\r\n";
        for name in ["prices-windows.csv", "prices-utf16.csv"] {
            assert_eq!(to_text(&fixture(name)), expected, "{name}");
        }
        let big_endian = expected.encode_utf16().flat_map(u16::to_be_bytes);
        let big_endian: Vec<u8> = [0xfe, 0xff].into_iter().chain(big_endian).collect();
        assert_eq!(kind_of(&big_endian), Kind::Text);
        assert_eq!(to_text(&big_endian), expected);
        assert_eq!(to_text(expected.as_bytes()), expected);
        assert_eq!(to_text(format!("\u{feff}{expected}").as_bytes()), expected);
        assert_eq!(to_text(b""), "");
    }

    #[test]
    fn what_only_begins_like_a_key_is_none() {
        let long = "a1".repeat(60);
        for text in [
            "sk-ant-, ghp_, gho_, github_pat_, glpat-, xoxb-, xoxp-, AKIA and AIza".to_owned(),
            format!("ghp_{}", &long[..35]),
            format!("glpat-{} {}", &long[..19], &long[..19]),
            // In the middle of an image that is written as text.
            format!("url(data:image/png;base64,{long}AIza{long})"),
            "-----BEGIN PUBLIC KEY-----\nMIIB\n-----END PUBLIC KEY-----".to_owned(),
            "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----".to_owned(),
            "-----BEGIN A LIST-----\nPRIVATE KEYS are in the safe.".to_owned(),
            "-----BEGIN ".to_owned(),
            // Those that others may have, for WireGuard and age.
            format!(
                "[Peer]\nPublicKey = {}=\nAllowedIPs = 10.0.0.2/32",
                &long[..43]
            ),
            format!("# public key: age1{}", &long[..58]),
            "PrivateKey = is what the line begins with, and AGE-SECRET-KEY-1".to_owned(),
            format!("PrivateKey = {}=", &long[..42]),
            format!("AGE-SECRET-KEY-1{}", &long.to_uppercase()[..57]),
            // The newer ones of age, which are much longer.
            format!("# public key: age1pq1{long}{long}"),
            format!("AGE-SECRET-KEY-PQ-1{}", &long.to_uppercase()[..57]),
        ] {
            assert!(!looks_like_a_key("notes.txt", text.as_bytes()), "{text}");
        }
        for name in ["env", "my.env", ".envrc", ".environment"] {
            assert!(!looks_like_a_key(name, b"COLOR=blue"), "{name}");
        }
        // A certificate alone, and a signature, which begin in a similar way.
        for content in [
            &b"\x30\x82\x03\x05\x30\x82\x01\xed\xa0\x03\x02\x01\x02"[..],
            b"\x30\x82\x03\x2e\x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x07\x02",
            b"\x30",
            b"\x30\x84",
        ] {
            assert!(!looks_like_a_key("it", content), "{content:x?}");
        }
    }

    /// Made up, in the forms in which people have them.
    #[test]
    fn a_token_is_found_as_it_was_copied() {
        let long = "a1B2".repeat(30);
        let digits = "12".repeat(8);
        for text in [
            // From a terminal with 80 columns.
            format!("sk-ant-{}\n{}\n", &long[..73], &long[..28]),
            format!("xoxb-1234567890-{}", &long[..24]),
            // The letter or digit before it belongs to an escape.
            format!(r#"{{"env": "ID:\nAKIA{digits}"}}"#),
            format!("https://example.com/?id%3DAKIA{digits}&a=1"),
            format!(r#""\nAIza{}""#, &long[..35]),
            format!("key%3DAIza{}", &long[..35]),
            // Not alone at the beginning of a word, but alone at its end, and the other way.
            format!("xAKIA{digits} "),
            format!(" AKIA{digits}x"),
            // Of WireGuard, as its programs write it and as people do.
            format!(
                "[Interface]\nAddress = 10.0.0.1/24\nPrivateKey = {}=\n",
                &long[..43]
            ),
            format!("PrivateKey={}+/8=", &long[..40]),
            format!("PrivateKey \t=  {}=\r\n", &long[..43]),
            // Of age, as `age-keygen` writes it.
            format!(
                "# public key: age1{}\nAGE-SECRET-KEY-1{}\n",
                &long[..58],
                &long.to_uppercase()[..58]
            ),
            format!("AGE-SECRET-KEY-PQ-1{}\n", &long.to_uppercase()[..58]),
        ] {
            assert!(looks_like_a_key("notes.txt", text.as_bytes()), "{text}");
        }
        let inside = format!("xAKIA{digits}x");
        assert!(!looks_like_a_key("notes.txt", inside.as_bytes()));
        assert!(looks_like_a_key("\t.env.local ", b"COLOR=blue"));
    }

    #[test]
    fn a_key_is_found_in_every_encoding() {
        let text = format!("Clé: ghp_{}", "a1".repeat(18));
        let little = text.encode_utf16().flat_map(u16::to_le_bytes);
        let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain(little).collect();
        let (windows, _, _) = WINDOWS_1252.encode(&text);
        for content in [text.as_bytes(), &utf16, &windows] {
            assert!(looks_like_a_key("notes.txt", content), "{content:x?}");
        }
        // Between bytes that are no text.
        let bytes = [b"\0\xff\xc3\x28\xff", text.as_bytes(), b"\xff\xfe\0"].concat();
        assert!(looks_like_a_key("it", &bytes));
        let bytes = [b"\xff-----BEGIN RSA PRIVATE KEY-----\xff", &b"\xff\0"[..]].concat();
        assert!(looks_like_a_key("it", &bytes));
        assert!(looks_like_a_key("it", b"\xffPuTTY-User-Key-File-\xff"));
        let shortest = format!("AKIA{}", "12".repeat(8));
        let bytes = [b"\xff", shortest.as_bytes(), b"\xff"].concat();
        assert!(looks_like_a_key("it", &bytes));
        // Without a length, as some programs write it.
        let pkcs12 = b"\x30\x80\x02\x01\x03\x30\x80\x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x07\x01";
        assert!(looks_like_a_key("it", pkcs12));
    }
}

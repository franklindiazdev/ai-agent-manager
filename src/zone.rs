//! The time zone of this computer, for what agents see. Everything that is stored
//! stays in UTC.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

use jiff::Timestamp;
use jiff::tz::TimeZone;

/// Where the system keeps the zones. Sandboxes see this folder too.
const ZONES: &str = "/usr/share/zoneinfo/";
/// A link to the zone that is set for the whole computer.
const LOCAL: &str = "/etc/localtime";
const MAX_NAME_BYTES: usize = 64;

/// A zone with its summer time, or UTC if the one of the computer is unknown.
pub struct Zone(Option<(String, TimeZone)>);

impl Zone {
    /// As it is now: the operator may travel while the app runs.
    pub fn current() -> Zone {
        let link = fs::read_link(LOCAL).ok();
        Zone::find(env::var_os("TZ").as_deref(), link.as_deref())
    }

    /// `variable` is `TZ`, which wins over `link`, the target of `LOCAL`.
    fn find(variable: Option<&OsStr>, link: Option<&Path>) -> Zone {
        let variable = variable.map(|value| {
            let value = value.to_str().unwrap_or_default();
            value.strip_prefix(':').unwrap_or(value)
        });
        let name = match variable {
            Some(value) if value != LOCAL => value.strip_prefix(ZONES).unwrap_or(value),
            _ => link
                .and_then(Path::to_str)
                .and_then(|link| link.split_once("/zoneinfo/"))
                .map_or("", |(_, name)| name),
        };
        Zone(read(name).map(|rules| (name.to_owned(), rules)))
    }

    /// For `TZ`. `None` for UTC.
    pub fn into_variable(self) -> Option<String> {
        self.0.map(|(name, _)| name)
    }

    pub fn name(&self) -> &str {
        self.0.as_ref().map_or("UTC", |(name, _)| name)
    }

    /// The local time with the difference from UTC that the zone has at that
    /// moment, to the second.
    pub fn show(&self, moment: Timestamp) -> String {
        match &self.0 {
            Some((_, rules)) => moment
                .to_zoned_datetime(rules.clone())
                .strftime("%Y-%m-%dT%H:%M:%S%:z")
                .to_string(),
            None => moment.strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
        }
    }
}

/// The rules of the zone, if the name is one. It goes into the environment of a
/// sandbox, so it may only have the characters of such names. Without a dot, it
/// cannot lead out of the folder either.
fn read(name: &str) -> Option<TimeZone> {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_+-/".contains(c);
    if name.len() > MAX_NAME_BYTES || name.starts_with('/') || !name.chars().all(safe) {
        return None;
    }
    let path = Path::new(ZONES).join(name);
    // Reading something else could wait for ever.
    if !path.is_file() {
        return None;
    }
    TimeZone::tzif(name, &fs::read(path).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(variable: Option<&str>, link: Option<&str>) -> Zone {
        Zone::find(variable.map(OsStr::new), link.map(Path::new))
    }

    #[test]
    fn the_variable_wins_over_the_zone_of_the_computer() {
        let madrid = Some("/usr/share/zoneinfo/Europe/Madrid");
        for (variable, link, name) in [
            (None, madrid, "Europe/Madrid"),
            (None, Some("../usr/share/zoneinfo/Asia/Tokyo"), "Asia/Tokyo"),
            (Some("Asia/Tokyo"), madrid, "Asia/Tokyo"),
            (Some(":Asia/Tokyo"), madrid, "Asia/Tokyo"),
            (Some("/usr/share/zoneinfo/Etc/GMT+5"), madrid, "Etc/GMT+5"),
            (Some("/etc/localtime"), madrid, "Europe/Madrid"),
            (Some(":/etc/localtime"), madrid, "Europe/Madrid"),
        ] {
            let zone = find(variable, link);
            assert_eq!(zone.name(), name);
            assert_eq!(zone.into_variable().as_deref(), Some(name));
        }
    }

    #[test]
    fn anything_that_is_not_the_name_of_a_zone_is_utc() {
        let long = "a/".repeat(100);
        for variable in [
            "",
            "Nowhere/Town",
            "Europe",
            "Europe/Madrid ",
            "Europe/Madrid\nX=1",
            "Europe/../Europe/Madrid",
            "../../../etc/passwd",
            "/etc/passwd",
            "//etc/passwd",
            "CET-1CEST,M3.5.0,M10.5.0/3",
            "tzdata.zi",
            "zone1970.tab",
            &long,
        ] {
            let zone = find(Some(variable), Some("/usr/share/zoneinfo/Europe/Madrid"));
            assert_eq!(zone.name(), "UTC", "{variable:?}");
            assert_eq!(zone.show(Timestamp::UNIX_EPOCH), "1970-01-01T00:00:00Z");
            assert_eq!(zone.into_variable(), None);
        }
        for link in [None, Some("/somewhere/else"), Some("/usr/share/zoneinfo/")] {
            assert_eq!(find(None, link).name(), "UTC");
        }
    }

    #[test]
    fn each_moment_has_the_offset_of_its_season() {
        let zone = find(Some("America/New_York"), None);
        for (utc, local) in [
            ("2026-12-26T01:20:00Z", "2026-12-25T20:20:00-05:00"),
            ("2026-07-01T01:20:00Z", "2026-06-30T21:20:00-04:00"),
            // The clock goes back, and the same hour comes twice.
            ("2026-11-01T05:30:00Z", "2026-11-01T01:30:00-04:00"),
            ("2026-11-01T06:30:00Z", "2026-11-01T01:30:00-05:00"),
        ] {
            assert_eq!(zone.show(utc.parse().unwrap()), local);
        }
    }
}

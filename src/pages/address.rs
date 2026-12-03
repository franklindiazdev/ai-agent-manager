//! The address of a page: how an agent may write it, and where a link leads to.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use super::{MAX_ADDRESS_CHARS, MAX_QUOTE_CHARS, one_line};
use crate::access::{ascii_name, is_address, parse_port};

/// The address of a page, in the one form in which it is asked for and shown.
///
/// It reads an address as browsers do. Otherwise the site that is checked could be
/// another one than the site that is opened.
#[derive(Clone, Debug, PartialEq)]
pub struct Address {
    pub(super) is_encrypted: bool,
    /// In lower case and only with ASCII characters. An IPv6 address is in brackets.
    host: String,
    /// `None` if it is the usual one.
    port: Option<u16>,
    /// Starts with a slash.
    path: String,
    query: Option<String>,
    /// What comes after a `#`. Only a browser needs it.
    fragment: Option<String>,
}

/// Reads an address that an agent gives. An error is a sentence for the agent.
pub fn check_address(text: &str) -> Result<Address, String> {
    if text.chars().count() > MAX_ADDRESS_CHARS {
        return Err("The address is longer than 2,000 characters.".to_owned());
    }
    let text = without_breaks(text);
    let is_port = |text: &str| {
        let end = text.find(['/', '\\', '?', '#']).unwrap_or(text.len());
        end > 0 && text[..end].bytes().all(|byte| byte.is_ascii_digit())
    };
    match split_scheme(&text) {
        // `example.com:8080` also looks like one.
        Some((_, rest)) if !is_port(rest) => Address::parse(&text),
        _ if text.starts_with(['/', '\\']) => Err(no_site()),
        _ => Address::parse(&format!("https://{text}")),
    }
}

fn no_site() -> String {
    "Write the address of a page, such as https://example.com/page.".to_owned()
}

impl Address {
    /// The name of the site, or its address on the network.
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port.unwrap_or(match self.is_encrypted {
            true => 443,
            false => 80,
        })
    }

    /// The full address that a link on this page leads to. `None` if that is not
    /// something that can be read.
    pub fn join(&self, link: &str) -> Option<Address> {
        let link = without_breaks(link);
        if split_scheme(&link).is_some() {
            return Address::parse(&link).ok();
        }
        let is_slash = |c: char| c == '/' || c == '\\';
        if link.starts_with(is_slash) && link[1..].starts_with(is_slash) {
            return Address::parse(&format!("{}:{link}", self.scheme())).ok();
        }
        let (path, query, fragment) = split_path(&link);
        let mut full = self.clone();
        full.fragment = fragment;
        if !path.is_empty() || query.is_some() {
            full.query = query;
        }
        if path.starts_with('/') {
            full.path = without_dots(&path);
        } else if !path.is_empty() {
            let folder = self.path.rfind('/').map_or("", |end| &self.path[..end]);
            full.path = without_dots(&format!("{folder}/{path}"));
        }
        Some(full)
    }

    /// Reads an address with a scheme.
    pub(super) fn parse(text: &str) -> Result<Address, String> {
        let web_only = || "Only addresses with http or https can be read.".to_owned();
        let (scheme, rest) = split_scheme(text).ok_or_else(web_only)?;
        let is_encrypted = match scheme.to_ascii_lowercase().as_str() {
            "https" => true,
            "http" => false,
            _ => return Err(web_only()),
        };
        let rest = rest.trim_start_matches(['/', '\\']);
        let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
        let (site, rest) = rest.split_at(end);
        if site.contains('@') {
            return Err("The address must not have a user name or a password.".to_owned());
        }
        let (name, port) = match site.rsplit_once(':') {
            // Otherwise it belongs to an IPv6 address.
            Some((name, port)) if !name.starts_with('[') || name.ends_with(']') => (name, port),
            _ => (site, ""),
        };
        if name.is_empty() {
            return Err(no_site());
        }
        let host = usual_host(name).ok_or_else(|| {
            let why = match has_wrong_character(name) {
                true => " Between the dots, a name has only letters, digits and hyphens.",
                false => "",
            };
            let name = one_line(name, MAX_QUOTE_CHARS);
            format!("{name} is not the name of a site.{why}")
        })?;
        let port = match port {
            "" => None,
            port => Some(parse_port(&host, port)?),
        };
        let usual_port = if is_encrypted { 443 } else { 80 };
        let (path, query, fragment) = split_path(rest);
        Ok(Address {
            is_encrypted,
            host,
            port: port.filter(|port| *port != usual_port),
            path: without_dots(&path),
            query,
            fragment,
        })
    }

    fn scheme(&self) -> &'static str {
        if self.is_encrypted { "https" } else { "http" }
    }

    /// The site as the operator knows it from the settings of the agent, where the two
    /// ports of the web are not written.
    pub(super) fn site(&self) -> String {
        match self.port() {
            80 | 443 => self.host.clone(),
            port => format!("{}:{port}", self.host),
        }
    }

    /// As it is sent to a site.
    pub(super) fn without_fragment(&self) -> String {
        let address = Address {
            fragment: None,
            ..self.clone()
        };
        address.to_string()
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", self.scheme(), self.host)?;
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        f.write_str(&self.path)?;
        if let Some(query) = &self.query {
            write!(f, "?{query}")?;
        }
        if let Some(fragment) = &self.fragment {
            write!(f, "#{fragment}")?;
        }
        Ok(())
    }
}

/// Browsers leave these out, wherever they are in an address.
fn without_breaks(address: &str) -> String {
    let ends = |c: char| c.is_whitespace() || c.is_control();
    address.trim_matches(ends).replace(['\t', '\n', '\r'], "")
}

/// Splits `https://example.com` at its first colon. `None` if what is before it is
/// not a scheme.
pub(super) fn split_scheme(address: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = address.split_once(':')?;
    let is_scheme = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte));
    is_scheme.then_some((scheme, rest))
}

/// The path, the query and the fragment, with only the characters that an address may
/// have.
fn split_path(text: &str) -> (String, Option<String>, Option<String>) {
    let (text, fragment) = match text.split_once('#') {
        Some((text, fragment)) => (text, Some(encode(fragment))),
        None => (text, None),
    };
    let (path, query) = match text.split_once('?') {
        Some((path, query)) => (path, Some(encode(query))),
        None => (text, None),
    };
    (encode(&path.replace('\\', "/")), query, fragment)
}

/// Writes what an address may not have as numbers.
pub(super) fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}' => {
                encoded += &format!("%{byte:02X}");
            }
            b'!'..=b'~' => encoded.push(char::from(byte)),
            _ => encoded += &format!("%{byte:02X}"),
        }
    }
    encoded
}

/// Resolves the `.` and `..` in a path, which then starts with a slash.
fn without_dots(path: &str) -> String {
    let mut kept = Vec::new();
    let mut parts = path.strip_prefix('/').unwrap_or(path).split('/').peekable();
    while let Some(part) = parts.next() {
        match part {
            "." => {}
            ".." => {
                kept.pop();
            }
            part => {
                kept.push(part);
                continue;
            }
        }
        // What they lead to is a folder.
        if parts.peek().is_none() {
            kept.push("");
        }
    }
    format!("/{}", kept.join("/"))
}

/// Whether a character can be in no name, such as `_`. Of the letters of other languages,
/// not all can be in one either, but that is not for a sentence.
fn has_wrong_character(name: &str) -> bool {
    // An address of IPv6 has its own characters.
    let is_wrong = |c: char| c.is_ascii() && !c.is_ascii_alphanumeric() && c != '-' && c != '.';
    !name.starts_with('[') && name.contains(is_wrong)
}

/// The name of a site in its usual form. It may still be one that does not exist.
fn usual_host(name: &str) -> Option<String> {
    if let Some(address) = name.strip_prefix('[') {
        let address: Ipv6Addr = address.strip_suffix(']')?.parse().ok()?;
        return Some(format!("[{address}]"));
    }
    let host = ascii_name(name.strip_suffix('.').unwrap_or(name))?;
    // Programs do not agree on which address something like `127.1` is.
    let is_unusual = is_address(&host) && host.parse::<Ipv4Addr>().is_err();
    (!is_unusual).then_some(host)
}

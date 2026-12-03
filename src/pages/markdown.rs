//! Turns HTML into text for an agent, within limits of time and memory.

use std::fs;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use htmd::element_handler::{Context, ContextKind, Element, HandlerResult, Handlers};
use htmd::node::Node;
use htmd::options::{BulletListMarker, NestingDepthLimit, Options};
use htmd::{HtmlToMarkdown, HtmlToMarkdownBuilder};

use super::address::{Address, encode, split_scheme};
use super::one_line;

const MAX_TITLE_CHARS: usize = 300;

/// A usual page of 5 MB takes a quarter of a second and 100 MB, and one that is full of
/// tags 250 MB. But for some, time or memory grow with the square of their length.
const CONVERSION_TIME_LIMIT: Duration = Duration::from_secs(10);
const MAX_MEMORY_BYTES: u64 = 512 << 20;
/// How often the two are looked at.
const CONVERSION_CHECK: Duration = Duration::from_millis(50);
/// As in Chrome. The conversion calls itself for each level.
const MAX_LEVELS: usize = 512;
/// More than ten times of what so many levels need, also without optimization.
const STACK_BYTES: usize = 32 << 20;

const DAMAGED: &str = "This page is too large or too damaged to be turned into text.";

/// A page as Markdown.
#[derive(Debug)]
pub struct Markdown {
    pub title: Option<String>,
    pub text: String,
    /// Whether something is missing, because it was nested too deeply.
    pub incomplete: bool,
}

/// [`to_markdown`] with limits. An error is a sentence.
pub(super) fn convert(html: String, address: &Address) -> anyhow::Result<Markdown> {
    let (sender, converted) = mpsc::channel();
    let address = address.clone();
    thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || sender.send(to_markdown(&html, &address)))?;
    let end = Instant::now() + CONVERSION_TIME_LIMIT;
    loop {
        match converted.recv_timeout(CONVERSION_CHECK) {
            Ok(markdown) => return markdown.context(DAMAGED),
            Err(RecvTimeoutError::Timeout)
                if Instant::now() < end && memory_in_use() < MAX_MEMORY_BYTES => {}
            // Or it failed in a way that nobody has thought of.
            Err(_) => bail!(DAMAGED),
        }
    }
}

/// The memory that this program really uses. 0 if the system does not tell.
fn memory_in_use() -> u64 {
    // SAFETY: takes no pointers.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let pages = fs::read_to_string("/proc/self/statm").ok();
    let pages = pages.and_then(|sizes| sizes.split(' ').nth(1)?.parse::<u64>().ok());
    pages.unwrap_or_default() * page_size.unsigned_abs()
}

/// Turns HTML into Markdown. `address` is where the page is from, for its links.
///
/// This can take very long, and all of the memory. It needs a large stack.
pub fn to_markdown(html: &str, address: &Address) -> io::Result<Markdown> {
    let found = Arc::new(Found {
        address: address.clone(),
        base: OnceLock::new(),
        title: OnceLock::new(),
        is_in_table: AtomicBool::new(false),
    });
    let strict = converter(&found, NestingDepthLimit::Error(MAX_LEVELS));
    let tree = strict.html_to_tree(html)?;
    let (text, incomplete) = match strict.convert(&tree) {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            let limited = converter(&found, NestingDepthLimit::Omit(MAX_LEVELS));
            (limited.convert(&tree)?, true)
        }
        text => (text?, false),
    };
    Ok(Markdown {
        title: found.title.get().cloned(),
        text,
        incomplete,
    })
}

/// What the parts of a page need to know from other parts, or tell.
struct Found {
    address: Address,
    /// Where links start from, if the page says so.
    base: OnceLock<Address>,
    title: OnceLock<String>,
    /// Whether what is converted now is inside of a table that is written as one.
    is_in_table: AtomicBool,
}

fn converter(found: &Arc<Found>, levels: NestingDepthLimit) -> HtmlToMarkdown {
    let options = Options {
        bullet_list_marker: BulletListMarker::Dash,
        ul_bullet_spacing: 1,
        ol_number_spacing: 1,
        nesting_depth_limit: levels,
        ..Options::default()
    };
    let with = |handle: fn(&Found, &dyn Handlers, &Element) -> Option<HandlerResult>| {
        let found = found.clone();
        move |handlers: &dyn Handlers, element: &Element| handle(&found, handlers, element)
    };
    HtmlToMarkdownBuilder::new()
        .options(options)
        .skip_tags(vec![
            "script", "style", "noscript", "svg", "iframe", "template", "nav", "footer",
        ])
        .add_handler(vec!["base"], with(Found::base))
        .add_handler(vec!["title"], with(Found::title))
        .add_handler(vec!["a"], with(Found::link))
        .add_handler(vec!["img"], with(Found::picture))
        .add_handler(vec!["table"], with(Found::table))
        .build()
}

impl Found {
    /// The full address of a link, as [`Address::join`] gives it.
    fn full(&self, link: &str) -> Option<Address> {
        self.base.get().unwrap_or(&self.address).join(link)
    }

    fn base(&self, _: &dyn Handlers, element: &Element) -> Option<HandlerResult> {
        // Only the first one counts.
        if let Some(base) = element.node.attr("href").and_then(|link| self.full(&link)) {
            let _ = self.base.set(base);
        }
        None
    }

    fn title(&self, _: &dyn Handlers, element: &Element) -> Option<HandlerResult> {
        let children = element.node.children();
        let texts = children
            .iter()
            .filter_map(|child| Some(child.text()?.to_string()));
        let title = one_line(&texts.collect::<String>(), MAX_TITLE_CHARS);
        if !title.is_empty() {
            let _ = self.title.set(title);
        }
        None
    }

    fn link(&self, handlers: &dyn Handlers, element: &Element) -> Option<HandlerResult> {
        let link = element.node.attr("href");
        let target = link.and_then(|link| self.target(&link));
        // In a listing it would no longer be the code that is shown there.
        let target =
            target.filter(|_| !(element.context.literal && is_in(element.node, &["code"])));
        let Some(target) = target else {
            return Some(handlers.walk_children(element.node, element.context));
        };
        let inside = Context {
            kind: ContextKind::Inline,
            ..element.context
        };
        let text = handlers.walk_children_content(element.node, inside);
        if text.trim().is_empty() {
            // Nobody could tell what it leads to.
            return Some(text.into());
        }
        // Whole blocks can be in a link. The spaces around it separate it from others.
        let space = |has_space| if has_space { " " } else { "" };
        let before = space(text.starts_with(char::is_whitespace));
        let after = space(text.ends_with(char::is_whitespace));
        let text = on_one_line(&text);
        Some(format!("{before}[{text}]({target}){after}").into())
    }

    /// What to write as the target of a link. `None` if it leads to nothing that an
    /// agent does not already have, or could use.
    fn target(&self, link: &str) -> Option<String> {
        let link = link.trim();
        // Another place on the same page. Pages that are built by JavaScript also write
        // links to other pages like that, but with more than a name.
        if link.starts_with('#') && !link.starts_with("#/") && !link.starts_with("#!") {
            return None;
        }
        match split_scheme(link) {
            Some((scheme, _)) if scheme.eq_ignore_ascii_case("mailto") => Some(encode(link)),
            _ => Some(self.full(link)?.to_string()),
        }
    }

    /// Only the text of an image. Its address does not help an agent, and on some pages
    /// these would be longer than all the text.
    fn picture(&self, _: &dyn Handlers, element: &Element) -> Option<HandlerResult> {
        let text = on_one_line(&element.node.attr("alt")?);
        if text.is_empty() {
            return None;
        }
        // In the page, nobody would read it as one word with what is next to it.
        let is_letter = |letter: Option<char>| letter.is_some_and(char::is_alphanumeric);
        let before = element.node.prev_sibling().is_some_and(|node| {
            is_inline(&node)
                || node
                    .text()
                    .is_some_and(|text| is_letter(text.chars().last()))
        });
        let after = element.node.next_sibling().is_some_and(|node| {
            is_inline(&node)
                || node
                    .text()
                    .is_some_and(|text| is_letter(text.chars().next()))
        });
        let space = |is_needed| if is_needed { " " } else { "" };
        Some(format!("{}{text}{}", space(before), space(after)).into())
    }

    /// `htmd` can write tables, too, but it leaves out the names of the rows. And it
    /// makes all rows as long as the longest one, for which a hostile table needs more
    /// memory than any computer has.
    fn table(&self, handlers: &dyn Handlers, element: &Element) -> Option<HandlerResult> {
        // Markdown has no table in a table.
        if self.is_in_table.load(Ordering::Relaxed) {
            return Some(handlers.walk_children(element.node, element.context));
        }
        let mut rows = Vec::new();
        let mut parts = Vec::new();
        let mut has_names = false;
        for child in children(element.node) {
            match child.tag_name() {
                Some("caption") => {
                    parts.push(on_one_line(&content(handlers, &child)));
                }
                Some("tr") => rows.push(child),
                Some(section @ ("thead" | "tbody" | "tfoot")) => {
                    has_names |= section == "thead";
                    rows.extend(children(&child).filter(|row| row.tag_name() == Some("tr")));
                }
                _ => {}
            }
        }
        has_names |= rows
            .iter()
            .any(|row| children(row).any(|cell| cell.tag_name() == Some("th")));
        let table = match has_names {
            true => {
                self.is_in_table.store(true, Ordering::Relaxed);
                let table = table_with_names(handlers, &rows);
                self.is_in_table.store(false, Ordering::Relaxed);
                table
            }
            false => table_without_names(handlers, &rows),
        };
        parts.push(table.trim_matches('\n').to_owned());
        Some(format!("\n\n{}\n\n", parts.join("\n\n")).into())
    }
}

/// Names for the columns or the rows make it a table for Markdown.
fn table_with_names(handlers: &dyn Handlers, rows: &[Node]) -> String {
    let mut lines = String::new();
    for row in rows {
        let cells: Vec<String> = cells(row)
            .map(|cell| on_one_line(&content(handlers, &cell)))
            .collect();
        if cells.is_empty() {
            continue;
        }
        let is_first = lines.is_empty();
        lines += &table_row(&cells);
        // Markdown needs it to know that this is a table.
        if is_first {
            lines += &format!("|{}\n", " --- |".repeat(cells.len()));
        }
    }
    lines
}

/// Without names, a table holds values that belong together, or it arranges a page. So
/// only a row in which every place has a single line becomes one line.
fn table_without_names(handlers: &dyn Handlers, rows: &[Node]) -> String {
    let mut text = String::new();
    for row in rows {
        let cells: Vec<String> = cells(row)
            // A break in a line is written as two spaces and a new line.
            .map(|cell| content(handlers, &cell).trim().replace("  \n", " "))
            .collect();
        if cells.iter().all(String::is_empty) {
            continue;
        }
        if cells.iter().any(|cell| cell.contains('\n')) {
            let blocks = cells.iter().filter(|cell| !cell.is_empty());
            let blocks: Vec<&str> = blocks.map(String::as_str).collect();
            if !text.is_empty() && !text.ends_with("\n\n") {
                text.push('\n');
            }
            text += &format!("{}\n\n", blocks.join("\n\n"));
        } else if let [cell] = &cells[..] {
            text += &format!("{}\n", on_one_line(cell));
        } else {
            let cells: Vec<String> = cells.iter().map(|cell| on_one_line(cell)).collect();
            text += &table_row(&cells);
        }
    }
    text
}

fn table_row(cells: &[String]) -> String {
    let cells = cells
        .iter()
        .map(|cell| format!("| {} ", cell.replace('|', "\\|")));
    cells.collect::<String>() + "|\n"
}

fn cells<'a>(row: &Node<'a>) -> impl Iterator<Item = Node<'a>> {
    children(row).filter(|cell| matches!(cell.tag_name(), Some("td" | "th")))
}

/// What is in a part of a page, as Markdown.
fn content(handlers: &dyn Handlers, node: &Node) -> String {
    handlers.walk_children_content(node, Context::BLOCK)
}

fn on_one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn children<'a>(node: &Node<'a>) -> impl Iterator<Item = Node<'a>> {
    std::iter::successors(node.first_child(), Node::next_sibling)
}

/// Whether a node is a part of a line that has text of its own.
fn is_inline(node: &Node) -> bool {
    let names = [
        "a", "b", "code", "em", "i", "img", "small", "span", "strong",
    ];
    node.tag_name().is_some_and(|name| names.contains(&name))
}

/// Whether a node is somewhere inside of an element with one of these names.
fn is_in(node: &Node, names: &[&str]) -> bool {
    std::iter::successors(node.parent(), Node::parent)
        .any(|parent| parent.tag_name().is_some_and(|name| names.contains(&name)))
}

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use ai_agent_manager::access;
use ai_agent_manager::events::Event;
use ai_agent_manager::files::{self, FileError, NewFile, StoredFile};
use ai_agent_manager::section::{Section, Writer};
use reqwest::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, COOKIE, HOST, ORIGIN, X_CONTENT_TYPE_OPTIONS,
};
use reqwest::{Client, Method, Response, StatusCode, Url};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::{sleep, timeout};

mod common;

use common::{Server, repository, start, text};

const GENERAL: &str = "/api/general/files";
const MAX_SIZE: usize = 20 * 1024 * 1024;
const TAKEN: &str = "There is already a file with this name.";

/// The path of the files of the agent that every server has.
fn own(s: &Server) -> String {
    of(&s.agent_id)
}

fn of(agent_id: &str) -> String {
    format!("/api/agents/{agent_id}/files")
}

/// `options` are the parameters after the name, such as `secret`.
fn upload_url(s: &Server, path: &str, name: &str, options: &[&str]) -> Url {
    let mut url = Url::parse(&format!("{}{path}", s.url)).unwrap();
    url.query_pairs_mut()
        .append_pair("name", name)
        .extend_pairs(options.iter().map(|option| (option, "true")));
    url
}

async fn try_upload(
    s: &Server,
    path: &str,
    name: &str,
    options: &[&str],
    content: impl Into<Vec<u8>>,
) -> (StatusCode, Value) {
    let request = s.client.post(upload_url(s, path, name, options));
    let request = request.header(COOKIE, &s.cookie).body(content.into());
    let response = request.send().await.unwrap();
    (
        response.status(),
        response.json().await.unwrap_or(Value::Null),
    )
}

#[track_caller]
fn created((status, file): (StatusCode, Value)) -> Value {
    assert_eq!(status, StatusCode::CREATED, "{file}");
    file
}

async fn upload(s: &Server, path: &str, name: &str, content: impl Into<Vec<u8>>) -> Value {
    created(try_upload(s, path, name, &[], content).await)
}

#[track_caller]
fn assert_refused(answer: (StatusCode, Value), status: StatusCode, code: &str) -> String {
    assert_eq!((answer.0, &answer.1["code"]), (status, &json!(code)));
    text(&answer.1["message"])
}

/// The path of a file, with an end such as `/content`.
fn file_path(file: &Value, end: &str) -> String {
    format!("/api/files/{}{end}", file["id"].as_str().unwrap())
}

async fn get_content(s: &Server, file: &Value) -> Response {
    s.request(Method::GET, &file_path(file, "/content"), None)
        .await
}

async fn content(s: &Server, file: &Value) -> Vec<u8> {
    let response = get_content(s, file).await;
    assert_eq!(response.status(), StatusCode::OK);
    response.bytes().await.unwrap().into()
}

async fn list(s: &Server, path: &str) -> Value {
    let (status, files) = s.get(path).await;
    assert_eq!(status, StatusCode::OK, "{files}");
    files
}

async fn names(s: &Server, path: &str) -> Vec<String> {
    let files = list(s, path).await;
    let files = files.as_array().unwrap();
    files.iter().map(|file| text(&file["name"])).collect()
}

async fn delete(s: &Server, file: &Value) -> (StatusCode, Value) {
    s.send(Method::DELETE, &file_path(file, ""), None).await
}

async fn set_secret(s: &Server, file: &Value, secret: bool) -> (StatusCode, Value) {
    let body = json!({ "secret": secret });
    s.send(Method::PUT, &file_path(file, "/secret"), Some(body))
        .await
}

fn folder(s: &Server) -> PathBuf {
    s.app.config.data_dir.join("files")
}

/// What is in the folder with the contents.
fn stored(s: &Server) -> BTreeSet<String> {
    let entries = fs::read_dir(folder(s)).into_iter().flatten();
    entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

/// The names of the contents that the list has.
async fn listed(s: &Server) -> BTreeSet<String> {
    let ids = s.app.db.call(|c| {
        let mut ids = c.prepare("SELECT content_id FROM files")?;
        let ids = ids.query_map([], |row| row.get(0))?;
        Ok(ids.collect::<Result<_, _>>()?)
    });
    ids.await.unwrap()
}

async fn content_id(s: &Server, file: &Value) -> String {
    let id = text(&file["id"]);
    let sql = "SELECT content_id FROM files WHERE id = ?1";
    let found = s
        .app
        .db
        .call(move |c| Ok(c.query_row(sql, [id], |row| row.get(0))?));
    found.await.unwrap()
}

fn agent(id: &str) -> Writer {
    Writer::Agent(id.to_owned())
}

fn section(id: &str) -> Section {
    Section::Agent(id.to_owned())
}

/// A text as an agent saves one.
fn text_file(name: &str, content: &str, replace: bool) -> NewFile {
    NewFile {
        name: name.to_owned(),
        content: content.into(),
        secret: false,
        replace,
        seen: None,
        over_other_kinds: false,
    }
}

async fn save(
    s: &Server,
    section: &Section,
    writer: &Writer,
    new: NewFile,
) -> anyhow::Result<StoredFile> {
    files::save(&s.app, section, writer, new).await
}

#[track_caller]
fn assert_error<T: std::fmt::Debug>(done: anyhow::Result<T>, code: &str) -> String {
    let refusal = done.unwrap_err().downcast::<FileError>().unwrap();
    assert_eq!(refusal.code(), code, "{refusal}");
    refusal.to_string()
}

/// Turns the switch of this agent for General on or off.
async fn allow_general(s: &Server, agent_id: &str, general: bool) {
    let mut access = access::get(&s.app, agent_id).await.unwrap();
    access.general = general;
    access::set(&s.app, agent_id, access, false).await.unwrap();
}

fn fixture(name: &str) -> Vec<u8> {
    fs::read(repository("tests/fixtures/files").join(name)).unwrap()
}

#[tokio::test]
async fn what_was_uploaded_comes_back_unchanged() {
    let s = start().await;
    let mut random = vec![0; 100_000];
    getrandom::fill(&mut random).unwrap();
    // It begins like nothing that has a kind.
    random[0] = 0;
    let archive = b"PK\x03\x04\x14\0\0\0\x08\0 and what is in an archive".to_vec();
    let largest = vec![b'a'; MAX_SIZE];
    let contents = [
        ("site.zip", "other", archive),
        ("letter.docx", "word", fixture("letter.docx")),
        ("data.bin", "other", random),
        ("empty.txt", "text", Vec::new()),
        ("large.txt", "text", largest.clone()),
    ];
    for (name, kind, sent) in &contents {
        let file = upload(&s, &own(&s), name, sent.clone()).await;

        assert_eq!(file["name"], *name);
        assert_eq!(file["kind"], *kind);
        assert_eq!(file["size"], sent.len());
        assert_eq!(file["author"], "operator");
        for nothing in ["author_id", "author_name", "converted", "problem"] {
            assert_eq!(file[nothing], Value::Null, "{nothing}");
        }
        for no in ["secret", "missing"] {
            assert_eq!(file[no], false, "{no}");
        }
        assert!(content(&s, &file).await == *sent, "{name}");
        // The newest comes first, and is the same in the list.
        assert_eq!(list(&s, &own(&s)).await[0], file);
    }
    assert_eq!(names(&s, &own(&s)).await.len(), contents.len());

    let one_more = [largest, vec![b'a']].concat();
    let answer = try_upload(&s, &own(&s), "larger.txt", &[], one_more.clone()).await;
    let message = assert_refused(answer, StatusCode::PAYLOAD_TOO_LARGE, "too_large");
    assert_eq!(message, "A file can have at most 20 MB.");
    // Also one that does not come through the browser.
    let larger = NewFile {
        content: one_more,
        ..text_file("larger.txt", "", false)
    };
    assert_error(
        save(&s, &section(&s.agent_id), &Writer::Operator, larger).await,
        "too_large",
    );
    assert_eq!(stored(&s), listed(&s).await);
    assert_eq!(stored(&s).len(), contents.len());

    // Only for the account of the operator.
    let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(folder(&s)), 0o700);
    for name in stored(&s) {
        assert_eq!(mode(folder(&s).join(name)), 0o600);
    }
}

#[tokio::test]
async fn names_as_people_have_them_work() {
    let s = start().await;
    let longest = "é".repeat(100);
    let names_of_files = [
        "Año 2026 (final).pdf",
        "🎨 logo 👩‍👩‍👧.png",
        "Cafe\u{301}.txt",
        ".config",
        "-rf",
        "it's \"mine\".txt",
        r"C:\back\slash.txt",
        "50% + 1 & more; a=b?#.txt",
        "%2e%2e%2fclaude-token",
        "...",
        "请假单.docx",
        longest.as_str(),
    ];
    for (i, name) in names_of_files.into_iter().enumerate() {
        let file = upload(&s, &own(&s), name, format!("content {i}")).await;

        assert_eq!(file["name"], name);
        let response = get_content(&s, &file).await;
        assert_eq!(name_in(&response), name);
        assert_eq!(response.text().await.unwrap(), format!("content {i}"));
    }
    let mut expected: Vec<_> = names_of_files.into();
    expected.reverse();
    assert_eq!(names(&s, &own(&s)).await, expected);

    for name in [
        "",
        "   ",
        ".",
        "..",
        "../../claude-token",
        "/etc/passwd",
        "a\nb",
        "a\rb",
        "a\0b",
        "a\u{7f}b",
        "a\u{85}b",
        "a\u{2028}b",
        // They can make it look like `aexe.pdf`.
        "a\u{202e}fdp.exe",
        "a\u{202a}b",
        "a\u{2066}b",
        "a\u{2069}b",
        &"a".repeat(101),
        // 100 characters, but too long for the name of a real file.
        &"🎨".repeat(64),
        &"🎨".repeat(100),
    ] {
        let answer = try_upload(&s, &own(&s), name, &[], "x").await;
        let message = assert_refused(answer, StatusCode::UNPROCESSABLE_ENTITY, "invalid_file");
        assert!(message.ends_with('.'), "{name:?}: {message}");
    }
    // 255 bytes are not.
    upload(&s, &own(&s), &format!("{}abc", "🎨".repeat(63)), "x").await;
    let without = s.request(Method::POST, &own(&s), None).await;
    assert_eq!(without.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // The names are nowhere in the folder.
    assert_eq!(stored(&s), listed(&s).await);
    assert!(stored(&s).iter().all(|name| {
        name.len() == 32
            && name
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase())
    }));
    let token = fs::read_to_string(s.app.config.claude_token_file()).unwrap();
    assert_eq!(token, common::TOKEN);
}

/// The name under which a browser stores a download: that of `filename*`.
fn name_in(response: &Response) -> String {
    let header = response.headers()[CONTENT_DISPOSITION].to_str().unwrap();
    let (_, encoded) = header.split_once("; filename*=UTF-8''").unwrap();
    let mut bytes = Vec::new();
    let mut rest = encoded.bytes();
    while let Some(byte) = rest.next() {
        bytes.push(match byte {
            b'%' => {
                let digits = [rest.next().unwrap(), rest.next().unwrap()];
                u8::from_str_radix(str::from_utf8(&digits).unwrap(), 16).unwrap()
            }
            // What may stand there as it is, see RFC 8187.
            _ => {
                assert!(byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte));
                byte
            }
        });
    }
    String::from_utf8(bytes).unwrap()
}

#[tokio::test]
async fn the_same_name_asks_before_it_replaces() {
    let s = start().await;
    let first = upload(&s, &own(&s), "Año.txt", "first").await;
    let greek = upload(&s, &own(&s), "Οδός.txt", "greek").await;
    let conflict = StatusCode::CONFLICT;

    // Upper and lower case, and both ways to write an accent.
    let same = [
        "Año.txt",
        "AÑO.TXT",
        "An\u{303}o.txt",
        "an\u{303}o.TXT",
        "ΟΔΌΣ.TXT",
    ];
    for name in same {
        let answer = try_upload(&s, &own(&s), name, &[], "other").await;
        assert_eq!(assert_refused(answer, conflict, "name_taken"), TAKEN);
    }
    assert_eq!(content(&s, &first).await, b"first");
    upload(&s, &own(&s), "Ano.txt", "another name").await;
    let before = stored(&s);
    let old_content = content_id(&s, &first).await;

    let second = try_upload(&s, &own(&s), "AN\u{303}O.txt", &["replace"], "%PDF-1.7").await;
    let second = created(second);

    assert_eq!(second["id"], first["id"]);
    assert_eq!(second["name"], "AN\u{303}O.txt");
    assert_eq!(second["kind"], "pdf");
    assert_eq!(second["size"], 8);
    assert_eq!(content(&s, &second).await, b"%PDF-1.7");
    assert_eq!(names(&s, &own(&s)).await.len(), 3);
    // The old content is not in the folder any more.
    assert!(before.contains(&old_content));
    assert!(!stored(&s).contains(&old_content));
    assert_eq!(stored(&s), listed(&s).await);
    assert_eq!(s.number("SELECT count(*) FROM removed_contents").await, 0);

    // Nothing has to be there for it.
    created(try_upload(&s, &own(&s), "new.txt", &["replace"], "new").await);
    assert_eq!(content(&s, &greek).await, b"greek");
}

#[tokio::test]
async fn the_file_that_was_saved_last_comes_first() {
    let s = start().await;
    for name in ["one.txt", "two.txt", "three.txt"] {
        upload(&s, &own(&s), name, "x").await;
    }
    assert_eq!(
        names(&s, &own(&s)).await,
        ["three.txt", "two.txt", "one.txt"]
    );

    // Its row is the oldest one. More than a millisecond, which is what the time has.
    sleep(Duration::from_millis(2)).await;
    created(try_upload(&s, &own(&s), "one.txt", &["replace"], "y").await);

    assert_eq!(
        names(&s, &own(&s)).await,
        ["one.txt", "three.txt", "two.txt"]
    );
    let time = text(&list(&s, &own(&s)).await[0]["saved_at"]);
    assert_eq!(time.len(), "2026-12-26T00:00:00.000Z".len(), "{time}");

    // Those of the same moment stay in the order in which they were added.
    s.execute("UPDATE files SET saved_at = '2026-12-26T00:00:00.000Z'")
        .await;
    assert_eq!(
        names(&s, &own(&s)).await,
        ["three.txt", "two.txt", "one.txt"]
    );
}

/// The answer to a question about `file`, which may have changed since.
async fn replace_seen(s: &Server, file: &Value, content: &str) -> (StatusCode, Value) {
    let mut url = upload_url(s, &own(s), "plan.txt", &["replace"]);
    let seen = file["saved_at"].as_str().unwrap();
    url.query_pairs_mut().append_pair("seen", seen);
    let request = s.client.post(url).header(COOKIE, &s.cookie);
    let response = request.body(content.to_owned()).send().await.unwrap();
    (response.status(), response.json().await.unwrap())
}

#[tokio::test]
async fn an_answer_replaces_only_the_file_that_it_was_about() {
    let s = start().await;
    let first = upload(&s, &own(&s), "plan.txt", "one").await;

    let second = created(replace_seen(&s, &first, "two").await);
    assert_eq!(second["id"], first["id"]);

    // Somebody has saved another one since.
    let answer = replace_seen(&s, &first, "three").await;
    assert_eq!(
        assert_refused(answer, StatusCode::CONFLICT, "name_taken"),
        TAKEN
    );
    assert_eq!(content(&s, &first).await, b"two");
    assert_eq!(stored(&s), listed(&s).await);
    // The mark is no other content.
    set_secret(&s, &second, true).await;
    let third = created(replace_seen(&s, &second, "three").await);

    // Without it, the answer is about every file with this name.
    created(try_upload(&s, &own(&s), "plan.txt", &["replace"], "four").await);
    // It does not take the place of the answer.
    let mut url = upload_url(&s, &own(&s), "plan.txt", &[]);
    let seen = text(&list(&s, &own(&s)).await[0]["saved_at"]);
    url.query_pairs_mut().append_pair("seen", &seen);
    let request = s.client.post(url).header(COOKIE, &s.cookie).body("five");
    assert_eq!(request.send().await.unwrap().status(), StatusCode::CONFLICT);

    // Nothing is lost if there is none any more.
    assert_eq!(delete(&s, &third).await.0, StatusCode::NO_CONTENT);
    let new = created(replace_seen(&s, &third, "six").await);
    assert_ne!(new["id"], third["id"]);
    assert_eq!(content(&s, &new).await, b"six");
}

#[tokio::test]
async fn two_saves_of_a_file_never_have_the_same_time() {
    let s = start().await;
    upload(&s, &own(&s), "plan.txt", "one").await;
    // As if the clock had stood still or been set back since the last save.
    s.execute("UPDATE files SET saved_at = '2999-12-31T23:59:59.998Z'")
        .await;
    for expected in [
        "2999-12-31T23:59:59.999Z",
        "3000-01-01T00:00:00.000Z",
        "3000-01-01T00:00:00.001Z",
    ] {
        let file = try_upload(&s, &own(&s), "plan.txt", &["replace"], "x").await;
        assert_eq!(created(file)["saved_at"], expected);
    }
    // Another file has the time that it is.
    let other = upload(&s, &own(&s), "other.txt", "x").await;
    assert!(text(&other["saved_at"]).as_str() < "2999");
}

#[tokio::test]
async fn what_was_read_before_does_not_come_with_a_new_content() {
    let s = start().await;
    let scan = fixture("letter.pdf");
    let file = upload(&s, &own(&s), "letter.pdf", scan.clone()).await;
    let converted = "UPDATE files SET converted = 'failed', problem = 'This PDF has a password.'";
    s.execute(converted).await;
    let shown = list(&s, &own(&s)).await;
    assert_eq!(shown[0]["converted"], "failed");
    assert_eq!(shown[0]["problem"], "This PDF has a password.");

    let again = created(try_upload(&s, &own(&s), "letter.pdf", &["replace"], scan).await);
    assert_eq!(
        (&again["converted"], &again["problem"]),
        (&Value::Null, &Value::Null)
    );

    // The converted text goes with the mark and with the content.
    for remove in ["secret", "replace", "delete"] {
        s.execute("UPDATE files SET converted = 'text', problem = NULL")
            .await;
        let text_of = folder(&s).join(format!("{}.txt", content_id(&s, &file).await));
        fs::write(&text_of, "Dear all").unwrap();
        match remove {
            "secret" => {
                let (_, marked) = set_secret(&s, &file, true).await;
                assert_eq!(marked["converted"], Value::Null);
                assert_eq!(content(&s, &file).await, fixture("letter.pdf"));
            }
            "replace" => {
                let new = try_upload(&s, &own(&s), "letter.pdf", &["replace"], "x").await;
                created(new);
            }
            _ => assert_eq!(delete(&s, &file).await.0, StatusCode::NO_CONTENT),
        }
        assert!(!text_of.exists(), "{remove}");
    }
    assert!(stored(&s).is_empty());
}

#[tokio::test]
async fn a_file_is_only_ever_downloaded() {
    let s = start().await;
    let page = "<!doctype html><script>alert(1)</script>";
    let name = "Año \"1\"; a=b\\.html";
    let file = upload(&s, &own(&s), name, page).await;
    assert_eq!(file["kind"], "text");

    let response = get_content(&s, &file).await;

    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers();
    assert_eq!(headers[CONTENT_TYPE], "application/octet-stream");
    assert_eq!(headers[X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(headers[CACHE_CONTROL], "no-store");
    assert_eq!(
        headers[CONTENT_DISPOSITION],
        "attachment; filename=\"A_o _1_; a=b_.html\"; \
         filename*=UTF-8''A%C3%B1o%20%221%22%3B%20a%3Db%5C.html"
    );
    assert_eq!(response.text().await.unwrap(), page);
}

/// One of the texts that look like a key. Put together here, so that no program that looks
/// for keys finds one in this file.
fn with_a_key() -> Vec<(&'static str, String)> {
    let characters = |many| "aB3".repeat(many).chars().take(many).collect::<String>();
    let private = |kind| {
        format!(
            "Here it is:\n-----BEGIN {kind}PRIVATE KEY-----\nMIIE\n-----END {kind}PRIVATE KEY-----\n"
        )
    };
    let token = |begin, many| format!("TOKEN={begin}{}\n", characters(many));
    vec![
        ("pkcs8", private("")),
        ("rsa", private("RSA ")),
        ("encrypted", private("ENCRYPTED ")),
        ("openssh", private("OPENSSH ")),
        (
            "putty",
            format!("PuTTY-User-{}-File-3: ssh-ed25519\n", "Key"),
        ),
        ("claude", token("sk-ant-", 101)),
        ("github", token("ghp_", 36)),
        ("github-oauth", token("gho_", 36)),
        ("github-new", token("github_pat_", 82)),
        ("gitlab", token("glpat-", 20)),
        ("slack-bot", token("xoxb-", 50)),
        ("slack-user", token("xoxp-", 70)),
        ("aws", format!("id = AKIA{}\n", "Q7".repeat(8))),
        ("google", token("AIza", 35)),
    ]
}

#[tokio::test]
async fn a_key_is_secret_by_itself() {
    let s = start().await;
    let mut keys: Vec<(String, Vec<u8>)> = with_a_key()
        .into_iter()
        .map(|(name, text)| (format!("{name}.txt"), text.into()))
        .collect();
    keys.push((".env".into(), "COLOR=blue".into()));
    keys.push((".ENV.production".into(), "COLOR=blue".into()));
    keys.push((".env ".into(), "COLOR=blue".into()));
    keys.push((" .env".into(), "COLOR=blue".into()));
    keys.push((
        "vault.kdbx".into(),
        b"\x03\xd9\xa2\x9a\x67\xfb\x4b\xb5\x01\0".into(),
    ));
    let pkcs12 = b"\x30\x82\x09\xcf\x02\x01\x03\x30\x82\x09\x85\
                   \x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x07\x01\xa0\x82";
    keys.push(("client.p12".into(), pkcs12.into()));

    for (name, key) in &keys {
        let file = upload(&s, &own(&s), name, key.clone()).await;
        assert_eq!(file["secret"], true, "{name}");
        // The operator gets it as it is, can remove the mark, and set it again.
        assert_eq!(content(&s, &file).await, *key);
        for secret in [false, true] {
            let (status, changed) = set_secret(&s, &file, secret).await;
            assert_eq!(
                (status, &changed["secret"]),
                (StatusCode::OK, &json!(secret))
            );
            assert_eq!(changed["saved_at"], file["saved_at"]);
        }
    }
    assert_eq!(names(&s, &own(&s)).await.len(), keys.len());

    // Whoever saves it.
    let of_agent = (section(&s.agent_id), agent(&s.agent_id));
    let notes = text_file("notes.md", &with_a_key()[5].1, false);
    assert!(
        save(&s, &of_agent.0, &of_agent.1, notes)
            .await
            .unwrap()
            .secret
    );

    let file = upload(
        &s,
        GENERAL,
        "plain.txt",
        "sk-ant- and ghp_ are how they begin",
    )
    .await;
    assert_eq!(file["secret"], false);
    let asked = try_upload(&s, GENERAL, "asked.txt", &["secret"], "blue").await;
    assert_eq!(created(asked)["secret"], true);
}

#[tokio::test]
async fn nobody_gets_the_open_content_of_a_secret_file() {
    let s = start().await;
    let general = Section::General;
    let file = upload(&s, GENERAL, "Plan.txt", "blue").await;
    let (found, open) = files::open(&s.app, &general, "PLAN.txt").await.unwrap();
    assert_eq!(found.id, text(&file["id"]));
    // A change that comes later does not reach it.
    created(try_upload(&s, GENERAL, "Plan.txt", &["replace"], "green").await);
    assert_eq!(std::io::read_to_string(open.unwrap()).unwrap(), "blue");

    set_secret(&s, &file, true).await;

    let (found, open) = files::open(&s.app, &general, "Plan.txt").await.unwrap();
    assert!(found.secret && !found.missing && open.is_none());
}

#[tokio::test]
async fn a_replaced_secret_file_stays_secret() {
    let s = start().await;
    created(try_upload(&s, &own(&s), "plan.txt", &["secret"], "blue").await);

    let again = try_upload(&s, &own(&s), "plan.txt", &["replace"], "green").await;

    assert_eq!(created(again)["secret"], true);
    // An agent does not replace it, in its own section either.
    let (own, writer) = (section(&s.agent_id), agent(&s.agent_id));
    for over_other_kinds in [false, true] {
        let new = NewFile {
            over_other_kinds,
            ..text_file("plan.txt", "red", true)
        };
        assert_error(save(&s, &own, &writer, new).await, "secret");
    }
    let file = &list(&s, &of(&s.agent_id)).await[0];
    assert_eq!(content(&s, file).await, b"green");
}

#[tokio::test]
async fn general_and_agents_do_not_mix() {
    let s = start().await;
    let other = s.create_agent("bookkeeper").await;
    let paths = [own(&s), of(&other), GENERAL.to_owned()];
    for path in &paths {
        upload(&s, path, "plan.txt", path.as_str()).await;
    }
    for path in &paths {
        let files = list(&s, path).await;
        assert_eq!(files.as_array().unwrap().len(), 1);
        assert_eq!(content(&s, &files[0]).await, path.as_bytes());
    }
    // Replacing and deleting reach only the one that is meant.
    created(try_upload(&s, &paths[1], "plan.txt", &["replace"], "new").await);
    let general = &list(&s, GENERAL).await[0];
    assert_eq!(delete(&s, general).await.0, StatusCode::NO_CONTENT);
    assert!(names(&s, GENERAL).await.is_empty());
    assert_eq!(
        content(&s, &list(&s, &paths[0]).await[0]).await,
        paths[0].as_bytes()
    );

    let missing = StatusCode::NOT_FOUND;
    assert_refused(s.get(&of("none")).await, missing, "not_found");
    let answer = try_upload(&s, &of("none"), "a.txt", &[], "x").await;
    assert_refused(answer, missing, "not_found");
    let gone = general.clone();
    assert_refused(delete(&s, &gone).await, missing, "not_found");
    assert_refused(set_secret(&s, &gone, true).await, missing, "not_found");
    let answer = s.get(&file_path(&gone, "/content")).await;
    assert_refused(answer, missing, "not_found");
    let answer = s
        .send(Method::PUT, &file_path(&gone, "/secret"), Some(json!({})))
        .await;
    assert_refused(answer, StatusCode::UNPROCESSABLE_ENTITY, "invalid_file");
    let answer = s.send(Method::PATCH, GENERAL, None).await;
    assert_refused(answer, StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");

    // An agent writes nowhere but in its own section and General.
    let (theirs, mine) = (section(&other), agent(&s.agent_id));
    let done = save(&s, &theirs, &mine, text_file("a.txt", "x", false));
    assert_error(done.await, "not_found");
    let found = files::open(&s.app, &section(&s.agent_id), "a.txt").await;
    assert_error(found, "not_found");
    assert_eq!(stored(&s), listed(&s).await);
}

#[tokio::test]
async fn an_agent_replaces_only_its_own_files_in_general() {
    let s = start().await;
    let other = s.create_agent("bookkeeper").await;
    let mine = agent(&s.agent_id);
    let write = async |writer: &Writer, content: &str, replace| {
        let new = text_file("plan.txt", content, replace);
        save(&s, &Section::General, writer, new).await
    };
    let off = assert_error(write(&mine, "one", false).await, "general_off");
    assert!(off.contains("operator can allow it"), "{off}");
    assert!(names(&s, GENERAL).await.is_empty());

    allow_general(&s, &s.agent_id, true).await;
    allow_general(&s, &other, true).await;
    let file = write(&mine, "one", false).await.unwrap();
    assert_eq!(file.author, "agent");
    assert_eq!(file.author_id.as_ref(), Some(&s.agent_id));
    assert_eq!(file.author_name.as_deref(), Some("webmaster"));
    assert_eq!(
        assert_error(write(&mine, "two", false).await, "name_taken"),
        TAKEN
    );
    assert_eq!(write(&mine, "two", true).await.unwrap().id, file.id);
    assert_error(write(&agent(&other), "theirs", true).await, "not_yours");

    // The switch counts at each call.
    allow_general(&s, &s.agent_id, false).await;
    assert_error(write(&mine, "three", true).await, "general_off");
    allow_general(&s, &s.agent_id, true).await;

    // Whoever saved it last has it.
    write(&Writer::Operator, "of the operator", true)
        .await
        .unwrap();
    assert_error(write(&mine, "three", true).await, "not_yours");
    let files = list(&s, GENERAL).await;
    assert_eq!(files[0]["author_name"], Value::Null);
    assert_eq!(content(&s, &files[0]).await, b"of the operator");

    // In its own section it is every file, but no text over something else.
    let own_section = section(&s.agent_id);
    upload(&s, &own(&s), "plan.txt", "of the operator").await;
    upload(&s, &own(&s), "logo.png", fixture("logo.png")).await;
    let replace = async |name, over_other_kinds| {
        let new = NewFile {
            over_other_kinds,
            ..text_file(name, "of the agent", true)
        };
        save(&s, &own_section, &mine, new).await
    };
    assert_eq!(replace("plan.txt", false).await.unwrap().author, "agent");
    assert_error(replace("logo.png", false).await, "not_text");
    replace("logo.png", true).await.unwrap();
    assert_eq!(stored(&s), listed(&s).await);
}

#[tokio::test]
async fn an_agent_can_save_200_files() {
    let s = start().await;
    allow_general(&s, &s.agent_id, true).await;
    let mine = agent(&s.agent_id);
    let own_section = section(&s.agent_id);
    let write = async |section: &Section, name: &str, replace| {
        save(&s, section, &mine, text_file(name, "x", replace)).await
    };
    upload(&s, &own(&s), "of the operator.txt", "x").await;
    for i in 0..200 {
        write(&own_section, &format!("{i}.txt"), false)
            .await
            .unwrap();
    }

    let refused = assert_error(write(&own_section, "200.txt", false).await, "too_many");
    assert!(refused.contains("200 files"), "{refused}");
    // This would also be one more that it saved last.
    assert_error(
        write(&own_section, "of the operator.txt", true).await,
        "too_many",
    );
    write(&own_section, "7.txt", true).await.unwrap();
    // The other section has a limit of its own, and the operator none.
    write(&Section::General, "200.txt", false).await.unwrap();
    upload(&s, &own(&s), "200.txt", "x").await;

    let files = list(&s, &own(&s)).await;
    assert_eq!(files.as_array().unwrap().len(), 202);
    let seventh = files.as_array().unwrap().iter();
    let seventh = seventh.clone().find(|file| file["name"] == "7.txt");
    assert_eq!(delete(&s, seventh.unwrap()).await.0, StatusCode::NO_CONTENT);
    write(&own_section, "201.txt", false).await.unwrap();
}

#[tokio::test]
async fn files_of_an_archived_agent_can_be_downloaded_only() {
    let s = start().await;
    allow_general(&s, &s.agent_id, true).await;
    let file = upload(&s, &own(&s), "plan.txt", "blue").await;
    let mine = agent(&s.agent_id);
    let general = text_file("ours.txt", "x", false);
    save(&s, &Section::General, &mine, general).await.unwrap();
    let archive = format!("/api/agents/{}/archive", s.agent_id);
    assert_eq!(s.post(&archive).await.0, StatusCode::OK);

    assert_eq!(list(&s, &own(&s)).await, json!([file]));
    assert_eq!(content(&s, &file).await, b"blue");

    let conflict = StatusCode::CONFLICT;
    let answer = try_upload(&s, &own(&s), "new.txt", &[], "x").await;
    let message = assert_refused(answer, conflict, "archived");
    assert_eq!(message, "Restore this agent before changing its files.");
    let answer = try_upload(&s, &own(&s), "plan.txt", &["replace"], "x").await;
    assert_refused(answer, conflict, "archived");
    assert_refused(set_secret(&s, &file, true).await, conflict, "archived");
    assert_refused(delete(&s, &file).await, conflict, "archived");
    for section in [section(&s.agent_id), Section::General] {
        let new = text_file("new.txt", "x", false);
        assert_error(save(&s, &section, &mine, new).await, "archived");
    }
    assert_eq!(list(&s, &own(&s)).await, json!([file]));
    assert_eq!(stored(&s), listed(&s).await);

    // General does not depend on it, and still has its name.
    let ours = &list(&s, GENERAL).await[0];
    assert_eq!(ours["author_name"], "webmaster");
    assert_eq!(delete(&s, ours).await.0, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_missing_content_is_told() {
    let s = start().await;
    let gone = upload(&s, &own(&s), "gone.txt", "one").await;
    let other = upload(&s, &own(&s), "other.txt", "two").await;
    fs::remove_file(folder(&s).join(content_id(&s, &gone).await)).unwrap();

    let files = list(&s, &own(&s)).await;
    assert_eq!(files[1]["name"], "gone.txt");
    assert_eq!(
        (&files[1]["missing"], &files[0]["missing"]),
        (&json!(true), &json!(false))
    );
    let answer = s.get(&file_path(&gone, "/content")).await;
    let message = assert_refused(answer, StatusCode::NOT_FOUND, "not_found");
    assert_eq!(message, "The content of this file is missing.");
    let (found, open) = files::open(&s.app, &section(&s.agent_id), "gone.txt")
        .await
        .unwrap();
    assert!(found.missing && open.is_none());
    assert_eq!(content(&s, &other).await, b"two");

    // It can be replaced and deleted all the same.
    let again = created(try_upload(&s, &own(&s), "gone.txt", &["replace"], "new").await);
    assert_eq!(again["missing"], false);
    assert_eq!(content(&s, &again).await, b"new");
    fs::remove_file(folder(&s).join(content_id(&s, &again).await)).unwrap();
    assert_eq!(delete(&s, &again).await.0, StatusCode::NO_CONTENT);
    assert_eq!(names(&s, &own(&s)).await, ["other.txt"]);
}

#[tokio::test]
async fn a_broken_upload_leaves_nothing() {
    let s = start().await;
    let kept = upload(&s, &own(&s), "plan.txt", "blue").await;
    let before = stored(&s);

    // The connection ends in the middle.
    let address = s.url.strip_prefix("http://").unwrap();
    for sent in [0, 10, 200_000] {
        let mut connection = TcpStream::connect(address).unwrap();
        let head = format!(
            "POST {}?name=plan.txt&replace=true HTTP/1.1\r\nHost: {address}\r\n\
             Cookie: {}\r\nContent-Length: 300000\r\n\r\n",
            own(&s),
            s.cookie
        );
        connection.write_all(head.as_bytes()).unwrap();
        connection.write_all(&vec![b'a'; sent]).unwrap();
    }
    // The request is dropped while the content is being written, or later. In a runtime of
    // its own, which ends only when nothing of them is running any more.
    let (app, own_section) = (s.app.clone(), section(&s.agent_id));
    let dropped = move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            for i in 0..20 {
                let new = text_file(&format!("{i}.txt"), &"x".repeat(1_000_000), false);
                let saving = files::save(&app, &own_section, &Writer::Operator, new);
                let _ = timeout(Duration::from_millis(i * 2), saving).await;
            }
        });
    };
    tokio::task::spawn_blocking(dropped).await.unwrap();
    // Each of them is there as a whole or not at all.
    assert_eq!(stored(&s), listed(&s).await);
    for file in list(&s, &own(&s)).await.as_array().unwrap() {
        let size = if *file == kept { 4 } else { 1_000_000 };
        assert_eq!(content(&s, file).await.len(), size);
    }
    assert!(stored(&s).is_superset(&before));

    // The database cannot be written.
    let before = stored(&s);
    s.execute(
        "CREATE TRIGGER full BEFORE UPDATE ON files
         BEGIN SELECT raise(FAIL, 'the disk is full'); END",
    )
    .await;
    let answer = try_upload(&s, &own(&s), "plan.txt", &["replace"], "green").await;
    assert_refused(answer, StatusCode::INTERNAL_SERVER_ERROR, "internal");
    assert_eq!(stored(&s), before);
    s.execute("DROP TRIGGER full").await;

    // Nor the folder.
    fs::set_permissions(folder(&s), fs::Permissions::from_mode(0o500)).unwrap();
    let answer = try_upload(&s, &own(&s), "plan.txt", &["replace"], "green").await;
    fs::set_permissions(folder(&s), fs::Permissions::from_mode(0o700)).unwrap();
    assert_refused(answer, StatusCode::INTERNAL_SERVER_ERROR, "internal");
    assert_eq!(stored(&s), before);
    assert_eq!(content(&s, &kept).await, b"blue");
}

#[tokio::test]
async fn an_interrupted_save_or_deletion_is_finished_at_the_start() {
    let s = start().await;
    // Without the folder there is nothing to do.
    files::clean_up(&s.app).await.unwrap();
    let mut saved = Vec::new();
    for name in ["new", "replaced", "kept", "converted", "marked"] {
        saved.push(upload(&s, &own(&s), name, name).await);
    }
    let [new, replaced, kept, converted, marked] = saved.try_into().unwrap();
    let path = |name: &str| folder(&s).join(name);
    let write = |name: &str| fs::write(path(name), "left").unwrap();

    // Ended after the commit and before the content had its name.
    for file in [&new, &replaced] {
        let id = content_id(&s, file).await;
        fs::rename(path(&id), path(&format!("{id}.part"))).unwrap();
    }
    // One of them took the place of an older content, which is still there.
    s.execute("INSERT INTO removed_contents VALUES ('old'), ('gone'), ('halfway')")
        .await;
    for name in ["old", "old.txt", "halfway.txt"] {
        write(name);
    }
    // Ended before the commit.
    write("never.part");
    // Text of a conversion: one that holds, and one from before the mark as secret.
    let text_of = format!("{}.txt", content_id(&s, &converted).await);
    write(&text_of);
    let of_secret = format!("{}.txt", content_id(&s, &marked).await);
    write(&of_secret);
    s.execute("UPDATE files SET converted = 'text' WHERE name = 'converted'")
        .await;
    // Of a newer list than this one, or of the operator.
    write("unknown");
    fs::create_dir(path("views")).unwrap();
    write("views/plan.txt");

    for _ in 0..2 {
        files::clean_up(&s.app).await.unwrap();

        for (file, name) in [
            (&new, "new"),
            (&replaced, "replaced"),
            (&kept, "kept"),
            (&converted, "converted"),
            (&marked, "marked"),
        ] {
            assert_eq!(content(&s, file).await, name.as_bytes());
        }
        let mut expected = listed(&s).await;
        expected.extend([text_of.clone(), "unknown".into(), "views".into()]);
        assert_eq!(stored(&s), expected);
        assert!(path("views/plan.txt").exists());
        assert_eq!(s.number("SELECT count(*) FROM removed_contents").await, 0);
    }
}

#[tokio::test]
async fn a_content_that_cannot_be_removed_does_not_keep_the_others() {
    let s = start().await;
    let mut saved = Vec::new();
    for i in 0..4 {
        saved.push(upload(&s, &own(&s), &format!("{i}.txt"), "x").await);
    }
    let path = |name: &str| folder(&s).join(name);
    // Something that cannot be removed takes the place of the first content, and another one
    // is noted already.
    fs::remove_file(path(&content_id(&s, &saved[0]).await)).unwrap();
    s.execute("UPDATE files SET content_id = '0stuck' WHERE name = '0.txt'")
        .await;
    fs::create_dir(path("0stuck")).unwrap();
    fs::write(path("0stuck.txt"), "text").unwrap();
    s.execute("INSERT INTO removed_contents VALUES ('zstuck')")
        .await;
    fs::create_dir(path("zstuck")).unwrap();

    let mut gone = Vec::new();
    for file in &saved {
        gone.push(content_id(&s, file).await);
        assert_eq!(delete(&s, file).await.0, StatusCode::NO_CONTENT);
    }

    assert!(gone[1..].iter().all(|id| !path(id).exists()));
    assert!(!path("0stuck.txt").exists());
    // Only what is still there is tried again.
    let noted = "SELECT count(*) FROM removed_contents WHERE content_id LIKE '_stuck'";
    let all = "SELECT count(*) FROM removed_contents";
    assert_eq!((s.number(noted).await, s.number(all).await), (2, 2));

    // The same at the start, also with a content that cannot get its name.
    let kept = upload(&s, &own(&s), "kept.txt", "x").await;
    let id = content_id(&s, &kept).await;
    fs::remove_file(path(&id)).unwrap();
    fs::create_dir(path(&id)).unwrap();
    fs::write(path(&format!("{id}.part")), "x").unwrap();
    for i in 0..20 {
        fs::write(path(&format!("{i}.part")), "never").unwrap();
    }
    fs::write(path("old"), "old").unwrap();
    s.execute("INSERT INTO removed_contents VALUES ('old')")
        .await;

    files::clean_up(&s.app).await.unwrap();

    let left = [&id, &format!("{id}.part"), "0stuck", "zstuck"];
    assert_eq!(stored(&s), left.map(String::from).into());
    assert_eq!((s.number(noted).await, s.number(all).await), (2, 2));

    fs::remove_dir(path("0stuck")).unwrap();
    fs::remove_dir(path(&id)).unwrap();
    files::clean_up(&s.app).await.unwrap();
    assert_eq!(content(&s, &kept).await, b"x");
    assert_eq!(s.number(all).await, 1);
}

#[tokio::test]
async fn the_program_cleans_up_before_it_serves() {
    let s = start().await;
    let file = upload(&s, &own(&s), "plan.txt", "blue").await;
    let id = content_id(&s, &file).await;
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    fs::create_dir_all(data.join("files")).unwrap();
    let copy = data.join("manager.db").to_str().unwrap().to_owned();
    let copied = s
        .app
        .db
        .call(move |c| Ok(c.execute("VACUUM INTO ?1", [copy])?));
    copied.await.unwrap();
    fs::write(data.join("files").join(format!("{id}.part")), "blue").unwrap();
    fs::write(data.join("files/never.part"), "red").unwrap();

    let mut program = Command::new(env!("CARGO_BIN_EXE_ai-agent-manager"))
        .arg("serve")
        .env_clear()
        .env("HOME", tmp.path())
        .env("XDG_RUNTIME_DIR", tmp.path())
        .env("AGENT_MANAGER_DATA_DIR", &data)
        .env("AGENT_MANAGER_AGENTS_DIR", tmp.path().join("agents"))
        .env("AGENT_MANAGER_PORT", "0")
        .env("AGENT_MANAGER_TPM", tmp.path().join("no-tpm"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let mut output = BufReader::new(program.stdout.take().unwrap());
    output.read_line(&mut line).unwrap();
    let url = line
        .trim()
        .strip_prefix("Listening on ")
        .unwrap_or_default();
    let client = Client::builder().no_proxy().build().unwrap();
    let answer = client.get(format!("{url}/api/me")).send().await;
    program.kill().unwrap();
    program.wait().unwrap();

    assert_eq!(answer.unwrap().status(), StatusCode::UNAUTHORIZED);
    let left: Vec<_> = fs::read_dir(data.join("files")).unwrap().collect();
    assert_eq!(left.len(), 1);
    assert_eq!(fs::read(data.join("files").join(id)).unwrap(), b"blue");
}

#[tokio::test]
async fn every_change_tells_the_browser() {
    let s = start().await;
    allow_general(&s, &s.agent_id, true).await;
    let mut events = s.app.events.subscribe();
    let mut told = move || {
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let Event::FileChanged { agent_id } = event {
                told.push(agent_id);
            }
        }
        told
    };
    let id = s.agent_id.clone();
    for (path, agent_id) in [(own(&s), Some(id.clone())), (GENERAL.to_owned(), None)] {
        let changed = vec![agent_id];
        let file = upload(&s, &path, "plan.txt", "blue").await;
        assert_eq!(told(), changed);
        try_upload(&s, &path, "plan.txt", &["replace"], "green").await;
        assert_eq!(told(), changed);
        set_secret(&s, &file, true).await;
        assert_eq!(told(), changed);

        // Nothing for what only reads or is refused.
        content(&s, &file).await;
        list(&s, &path).await;
        let taken = try_upload(&s, &path, "plan.txt", &[], "red").await;
        assert_refused(taken, StatusCode::CONFLICT, "name_taken");
        assert!(told().is_empty());

        delete(&s, &file).await;
        assert_eq!(told(), changed);
        delete(&s, &file).await;
        assert!(told().is_empty());
    }
    let new = text_file("plan.txt", "x", false);
    save(&s, &Section::General, &agent(&id), new).await.unwrap();
    assert_eq!(told(), [None]);
}

#[tokio::test]
async fn an_upload_from_another_site_or_without_a_login_is_refused() {
    let s = start().await;
    let file = upload(&s, &own(&s), "plan.txt", "blue").await;
    let url = upload_url(&s, &own(&s), "plan.txt", &["replace"]);
    // The browser asks nobody before it sends these to another site.
    let types = [
        None,
        Some("text/plain"),
        Some("application/x-www-form-urlencoded"),
        Some("multipart/form-data; boundary=x"),
    ];
    for content_type in types {
        let request = || {
            let request = s.client.post(url.clone()).body("red");
            match content_type {
                Some(content_type) => request.header(CONTENT_TYPE, content_type),
                None => request,
            }
        };
        let logged_in = || request().header(COOKIE, &s.cookie);
        for (request, status) in [
            (request(), StatusCode::UNAUTHORIZED),
            (
                logged_in().header(ORIGIN, "https://evil.example"),
                StatusCode::FORBIDDEN,
            ),
            (logged_in().header(ORIGIN, "null"), StatusCode::FORBIDDEN),
            (
                logged_in().header("sec-fetch-site", "cross-site"),
                StatusCode::FORBIDDEN,
            ),
            (
                logged_in().header(HOST, "evil.example"),
                StatusCode::MISDIRECTED_REQUEST,
            ),
        ] {
            assert_eq!(request.send().await.unwrap().status(), status);
        }
    }
    assert_eq!(content(&s, &file).await, b"blue");
    for (method, end) in [
        (Method::GET, "/content"),
        (Method::PUT, "/secret"),
        (Method::DELETE, ""),
    ] {
        let url = format!("{}{}", s.url, file_path(&file, end));
        let request = s
            .client
            .request(method, url)
            .json(&json!({ "secret": true }));
        let status = request.send().await.unwrap().status();
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(list(&s, &own(&s)).await, json!([file]));
    assert_eq!(stored(&s), listed(&s).await);

    // The page itself, whatever type it gives to the body.
    let own_origin = s.client.post(url).body("green").header(ORIGIN, &s.url);
    let answer = own_origin.header(COOKIE, &s.cookie).send().await.unwrap();
    assert_eq!(answer.status(), StatusCode::CREATED);
    assert_eq!(content(&s, &file).await, b"green");
}

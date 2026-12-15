use ai_agent_manager::agents::role_file::{RoleError, RoleFile, content_hash};
use serde_yaml_ng::Value;

const HANDWRITTEN: &str = include_str!("fixtures/agents/handwritten.md");
const NO_HEADER: &str = include_str!("fixtures/agents/no-header.md");
const LIMIT: usize = 64 * 1024;

/// The header fields of a rendered file, in the order they are written.
fn header(text: &str) -> Vec<(String, Value)> {
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let inner = text.strip_prefix("---\n").expect("opening line");
    let (yaml, _) = inner.split_once("\n---\n").expect("closing line");
    let fields: serde_yaml_ng::Mapping = serde_yaml_ng::from_str(yaml).expect("valid YAML");
    fields
        .into_iter()
        .map(|(key, value)| (key.as_str().expect("text key").to_owned(), value))
        .collect()
}

fn keys(text: &str) -> Vec<String> {
    header(text).into_iter().map(|(key, _)| key).collect()
}

/// Every field except the four the app is allowed to replace.
fn others(text: &str) -> Vec<(String, Value)> {
    let mut fields = header(text);
    fields.retain(|(key, _)| !["name", "description", "model", "effort"].contains(&key.as_str()));
    fields
}

#[test]
fn round_trip_keeps_unknown_fields() {
    let mut file = RoleFile::parse(HANDWRITTEN).unwrap();
    file.body = "New instructions.\n".into();
    let rendered = file.render();

    let unchanged_header = HANDWRITTEN.split_inclusive("---\n").take(2);
    assert_eq!(
        rendered,
        unchanged_header.collect::<String>() + "New instructions.\n"
    );
    for field in ["tools:", "mcpServers:", "color:"] {
        assert!(rendered.contains(field), "{field} is missing");
    }
}

#[test]
fn round_trip_keeps_windows_line_endings() {
    let original = HANDWRITTEN.replace('\n', "\r\n");
    let mut file = RoleFile::parse(&original).unwrap();
    assert_eq!(file.render(), original);

    // A browser sends the edited text with plain newlines.
    file.body = "First line.\nSecond line.\n".into();
    file.description = "Looks after the shop".into();
    let rendered = file.render();

    assert!(rendered.ends_with("---\r\nFirst line.\r\nSecond line.\r\n"));
    assert_eq!(
        rendered.matches('\n').count(),
        rendered.matches("\r\n").count()
    );
    assert_eq!(others(&rendered), others(&original));
}

#[test]
fn file_without_header_is_refused() {
    for text in [NO_HEADER, "", "\n---\nname: ab\n---\n"] {
        let error = RoleFile::parse(text).unwrap_err();
        assert!(matches!(error, RoleError::NoHeader), "{error:?}");
        assert_eq!(error.to_string(), "This file has no agent header (---).");
    }
}

#[test]
fn description_with_colon_and_quotes_round_trips() {
    let description = r#"Says: "hi" #1"#;
    let file = RoleFile::new("web-master", description, Some("opus"), "Body.\n").unwrap();
    let parsed = RoleFile::parse(&file.render()).unwrap();

    assert_eq!(parsed.name, "web-master");
    assert_eq!(parsed.description, description);
    assert_eq!(parsed.model.as_deref(), Some("opus"));
    assert_eq!(parsed.body, "Body.\n");
    assert_eq!(keys(&file.render()), ["name", "description", "model"]);
}

#[test]
fn body_containing_three_dashes_round_trips() {
    let body = "\nAbove.\n---\nname: not-a-field\n---\nBelow, without a final newline";
    let file = RoleFile::new("web-master", "Helps", None, body).unwrap();
    let parsed = RoleFile::parse(&file.render()).unwrap();

    assert_eq!(parsed.body, body);
    assert_eq!(parsed.render(), file.render());
}

#[test]
fn bad_and_built_in_names_are_refused() {
    let too_long = "a".repeat(41);
    for name in [
        "Web Master",
        "../x",
        "a",
        "1ab",
        "-ab",
        "ab_c",
        "é-agent",
        &too_long,
        "claude",
        "claude-code-guide",
        "explore",
        "general-purpose",
        "plan",
        "statusline-setup",
        "web-fetch",
    ] {
        let result = RoleFile::new(name, "Helps", None, "");
        assert!(matches!(result, Err(RoleError::BadName)), "{name}");
    }
    for name in ["ab", "web-master-2", &"a".repeat(40)] {
        assert!(RoleFile::new(name, "Helps", None, "").is_ok(), "{name}");
    }
    let imported = RoleFile::parse("---\ndescription: Helps\n---\n");
    assert!(matches!(imported, Err(RoleError::BadName)));
}

#[test]
fn replacing_known_fields_keeps_order_values_and_types_of_the_others() {
    let original = "---\nenabled: true\nname: web-master\nlabel: 'true'\nmodel: sonnet\n\
                    version: '1.0'\nratio: 1.0\nnothing: null\nword: 'null'\n\
                    note: |\n  one\n  two\ndescription: Helps\nlast: [1, '2', yes]\n---\nBody.\n";
    let mut file = RoleFile::parse(original).unwrap();
    file.name = "shop-keeper".into();
    file.description = "Sells: things".into();
    file.model = Some("opus".into());
    let rendered = file.render();
    assert_eq!(keys(&rendered), keys(original));
    assert_eq!(others(&rendered), others(original));
    let reparsed = RoleFile::parse(&rendered).unwrap();
    assert_eq!(reparsed.name, "shop-keeper");
    assert_eq!(reparsed.description, "Sells: things");
    assert_eq!(reparsed.model.as_deref(), Some("opus"));
    assert_eq!(reparsed.body, "Body.\n");

    file.model = None;
    let without_model = file.render();
    let mut expected = keys(original);
    expected.retain(|key| key != "model");
    assert_eq!(keys(&without_model), expected);
    assert_eq!(others(&without_model), others(original));
}

#[test]
fn a_model_can_be_added() {
    let mut file = RoleFile::parse("---\nname: ab\ndescription: Helps\ncolor: red\n---\n").unwrap();
    file.model = Some("haiku".into());
    assert_eq!(
        file.render(),
        "---\nname: ab\ndescription: Helps\nmodel: haiku\ncolor: red\n---\n"
    );
}

#[test]
fn effort_is_kept_when_other_fields_change() {
    for value in ["high", "'high'   # why", "turbo", "High"] {
        let original = format!(
            "---\nname: ab\neffort: {value}\ndescription: Helps\nmodel: opus\n---\nBody.\n"
        );
        for original in [original.clone(), original.replace('\n', "\r\n")] {
            let mut file = RoleFile::parse(&original).unwrap();
            file.description = "New".into();
            file.model = None;
            file.body = "New.\n".into();

            assert!(file.validate().is_ok());
            let rendered = file.render();
            let line = original.lines().find(|line| line.starts_with("effort"));
            assert_eq!(rendered.lines().nth(2), line);
            assert_eq!(RoleFile::parse(&rendered).unwrap().effort, file.effort);
        }
    }
}

#[test]
fn effort_is_added_and_removed_without_touching_the_rest() {
    let original = "---\n# Keep me.\nname: ab\ndescription: 'Helps'   # why\nmodel: sonnet\n\
                    tools: [Read]\nhooks:\n  - a: '1'\n\n---\nBody.\n";
    for original in [original.to_owned(), original.replace('\n', "\r\n")] {
        let mut file = RoleFile::parse(&original).unwrap();
        assert_eq!(file.effort, None);
        file.effort = Some("xhigh".into());
        assert!(file.validate().is_ok());
        let with_effort = file.render();
        let eol = &original[3..original.find('#').unwrap()];
        assert_eq!(
            with_effort,
            original.replace("sonnet", &format!("sonnet{eol}effort: xhigh"))
        );

        let mut file = RoleFile::parse(&with_effort).unwrap();
        assert_eq!(file.effort.as_deref(), Some("xhigh"));
        file.effort = Some("low".into());
        assert_eq!(file.render(), with_effort.replace("xhigh", "low"));
        file.effort = None;
        assert_eq!(file.render(), original);
    }

    // Without a model, or with a new one, the order is that of a new file.
    let mut file = RoleFile::parse("---\nname: ab\ndescription: Helps\ncolor: red\n---\n").unwrap();
    file.effort = Some("max".into());
    assert_eq!(
        keys(&file.render()),
        ["name", "description", "effort", "color"]
    );
    file.model = Some("opus".into());
    let order = ["name", "description", "model", "effort", "color"];
    assert_eq!(keys(&file.render()), order);
    let mut file = RoleFile::new("ab", "Helps", Some("opus"), "").unwrap();
    file.effort = Some("max".into());
    assert_eq!(keys(&file.render()), order[..4]);
    assert_eq!(
        RoleFile::parse(&file.render()).unwrap().effort.as_deref(),
        Some("max")
    );
}

#[test]
fn a_file_with_an_effort_that_is_not_text_is_still_read() {
    for value in [
        "3",
        "1.5",
        "true",
        "null",
        "",
        "''",
        "'  '",
        "[low, high]",
        "\n  level: high",
        "\n  - low\n  # Keep me.\n  - high",
        "!level high",
        "|\n  low\n  high",
        "\"low\\nhigh\"",
    ] {
        let original =
            format!("---\nname: ab\ndescription: Helps\neffort: {value}\ncolor: red\n---\nBody.\n");
        let mut file = RoleFile::parse(&original).unwrap();
        assert_eq!(file.effort, None, "{value:?}");
        assert_eq!(file.render(), original);

        file.description = "New".into();
        file.model = Some("opus".into());
        assert!(file.validate().is_ok(), "{value:?}");
        let expected = original.replace("Helps", "New\nmodel: opus");
        assert_eq!(file.render(), expected);

        file.effort = Some("low".into());
        assert!(file.validate().is_ok(), "{value:?}");
        let chosen = RoleFile::parse(&file.render()).unwrap();
        assert_eq!(chosen.effort.as_deref(), Some("low"));
        let order = ["name", "description", "model", "effort", "color"];
        assert_eq!(keys(&chosen.render()), order);
    }
}

#[test]
fn an_unchanged_file_is_reproduced_byte_for_byte() {
    for text in [
        HANDWRITTEN.to_owned(),
        format!("\u{feff}{HANDWRITTEN}"),
        format!("\u{feff}{}", HANDWRITTEN.replace('\n', "\r\n")),
        "--- \nname: ab\ndescription: >\n  Folded\n  text\nmodel:\n---  \nmixed\r\nends\n".into(),
        "---\nname: ab\ndescription: Helps\n---".into(),
    ] {
        assert_eq!(RoleFile::parse(&text).unwrap().render(), text);
    }
}

#[test]
fn byte_order_mark_survives_an_edit() {
    let original = format!("\u{feff}{HANDWRITTEN}");
    let mut file = RoleFile::parse(&original).unwrap();
    file.name = "shop-keeper".into();
    assert_eq!(file.render(), original.replace("web-master", "shop-keeper"));
}

#[test]
fn body_added_to_a_file_that_ends_at_the_header_starts_on_a_new_line() {
    let mut file = RoleFile::parse("---\nname: ab\ndescription: Helps\n---").unwrap();
    file.body = "Text.".into();
    assert_eq!(
        file.render(),
        "---\nname: ab\ndescription: Helps\n---\nText."
    );
}

#[test]
fn bad_descriptions_are_refused() {
    let new = |description: &str| RoleFile::new("ab", description, None, "");
    for blank in ["", "   "] {
        assert!(matches!(new(blank), Err(RoleError::MissingDescription)));
    }
    for broken in ["one\ntwo", "one\rtwo", "one\u{2028}two", &"é".repeat(201)] {
        assert!(
            matches!(new(broken), Err(RoleError::BadHeader(_))),
            "{broken:?}"
        );
    }
    assert!(new(&"é".repeat(200)).is_ok());
    for header in ["name: ab", "name: ab\ndescription:"] {
        let result = RoleFile::parse(&format!("---\n{header}\n---\n"));
        assert!(
            matches!(result, Err(RoleError::MissingDescription)),
            "{header}"
        );
    }
}

#[test]
fn unreadable_headers_are_refused() {
    for text in [
        "---\nname: ab\ndescription: Helps\n",
        "---\nname: [\n---\n",
        "---\n- a list\n---\n",
        "---\nname: ab\nname: cd\ndescription: Helps\n---\n",
        "---\nname: ab\ndescription: [a, b]\n---\n",
        "---\nname: ab\ndescription: Helps\nmodel: 3\n---\n",
    ] {
        let result = RoleFile::parse(text);
        assert!(matches!(result, Err(RoleError::BadHeader(_))), "{text:?}");
    }
}

#[test]
fn validate_checks_edited_fields() {
    let mut file = RoleFile::parse(HANDWRITTEN).unwrap();
    assert!(file.validate().is_ok());
    file.name = "plan".into();
    assert!(matches!(file.validate(), Err(RoleError::BadName)));
    file.name = "web-master".into();
    file.model = Some(" ".into());
    assert!(matches!(file.validate(), Err(RoleError::BadHeader(_))));
    file.model = None;
    for effort in ["", " ", "low\nhigh", "low\u{2028}"] {
        file.effort = Some(effort.into());
        let error = file.validate().unwrap_err().to_string();
        assert!(error.contains("the effort must be one line"), "{error}");
    }
}

#[test]
fn files_over_64_kib_are_refused() {
    let empty = RoleFile::new("ab", "Helps", None, "").unwrap();
    let room = LIMIT - empty.render().len();

    let mut file = RoleFile::new("ab", "Helps", None, &"x".repeat(room)).unwrap();
    assert_eq!(
        RoleFile::parse(&file.render()).unwrap().render().len(),
        LIMIT
    );

    file.body.push('x');
    assert!(matches!(file.validate(), Err(RoleError::TooLarge)));
    assert!(matches!(
        RoleFile::parse(&file.render()),
        Err(RoleError::TooLarge)
    ));
    let result = RoleFile::new("ab", "Helps", None, &file.body);
    assert!(matches!(result, Err(RoleError::TooLarge)));
}

#[test]
fn content_hash_is_sha_256_in_hex() {
    assert_eq!(
        content_hash("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

const UNQUOTED: &str = "Use this agent when: you need help. Examples: \
                        <example>Context: a user asks</example>";

/// The three forms of description that Claude Code loads and people write.
fn real_files() -> [(String, String); 3] {
    let long = "Helps with many things. ".repeat(42).trim_end().to_owned();
    [
        (
            "---\nname: ab\ndescription: |\n  First line.\n  Second line.\nmodel: opus\n---\nBody.\n"
                .into(),
            "First line.\nSecond line.".into(),
        ),
        (format!("---\nname: ab\ndescription: {long}\n---\nBody.\n"), long),
        (
            format!("---\nname: ab\ndescription: {UNQUOTED}\ncolor: red # warm\n---\nBody.\n"),
            UNQUOTED.into(),
        ),
    ]
}

#[test]
fn descriptions_that_claude_code_accepts_are_accepted() {
    for (text, description) in real_files() {
        let file = RoleFile::parse(&text).unwrap();
        assert_eq!(file.description, description);
        assert!(file.validate().is_ok());
        assert_eq!(file.render(), text);
    }
}

#[test]
fn changing_the_body_of_a_real_file_leaves_its_header_unchanged() {
    for (text, _) in real_files() {
        let mut file = RoleFile::parse(&text).unwrap();
        file.body = "New.\n".into();
        assert!(file.validate().is_ok());
        assert_eq!(file.render(), text.replace("Body.\n", "New.\n"));
    }
}

#[test]
fn other_fields_of_a_file_with_an_unquoted_colon_survive_a_header_edit() {
    let [_, _, (text, _)] = real_files();
    let mut file = RoleFile::parse(&text).unwrap();
    file.description = "Helps".into();
    assert!(file.validate().is_ok());
    assert_eq!(file.render(), text.replace(UNQUOTED, "Helps"));
}

#[test]
fn changing_the_model_keeps_every_other_byte() {
    let original = "---\n# Keep me.\nname: ab\ndescription: 'Helps'   # why\nmodel: sonnet\n\
                    a: 'yes'\nb: '12:30'\nc: 0x1F\nd: \"1_000\"\nmcpServers:\n  - github\n\n\
                    \x20 # nested\n  - tracker:\n      env: {A: '1'}\n---\nBody.\n";
    for original in [original.to_owned(), original.replace('\n', "\r\n")] {
        let mut file = RoleFile::parse(&original).unwrap();
        file.model = Some("opus".into());
        assert!(file.validate().is_ok());
        assert_eq!(
            file.render(),
            original.replace("model: sonnet", "model: opus")
        );

        file.model = None;
        let without = original.replace("model: sonnet\r\n", "");
        assert_eq!(file.render(), without.replace("model: sonnet\n", ""));
    }
}

#[test]
fn replacing_a_multi_line_value_leaves_no_leftover_lines() {
    for value in [
        "|\n  One.\n  # not a comment\n\n  Two.",
        ">-\n  One.\n  Two.",
        "One\n  two",
        "\"One\n  two\"",
        "\n  One two",
    ] {
        let original = format!("---\nname: ab\ndescription: {value}\n\ncolor: red\n---\n");
        let mut file = RoleFile::parse(&original).unwrap();
        file.description = "New".into();
        assert!(file.validate().is_ok(), "{value:?}");
        assert_eq!(
            file.render(),
            "---\nname: ab\ndescription: New\n\ncolor: red\n---\n"
        );

        let mut file = RoleFile::parse(&original).unwrap();
        file.model = Some("opus".into());
        assert!(file.validate().is_ok(), "{value:?}");
        let expected = original.replace("\n\ncolor", "\nmodel: opus\n\ncolor");
        assert_eq!(file.render(), expected);
    }
}

#[test]
fn any_new_description_reads_back_exactly() {
    for description in [
        r#"Says "hi": often # really"#,
        "- not a list",
        "@someone",
        "'quoted'",
        "true",
        "null",
        "123",
        "[a]",
        "a \\ b\ttab",
        "One.\nTwo.\r\nThree: #3",
        "odd \u{85}\u{2028}\u{7f} characters",
        UNQUOTED,
    ] {
        for (text, _) in real_files() {
            let mut file = RoleFile::parse(&text).unwrap();
            file.description = description.into();
            assert!(file.validate().is_ok(), "{description:?}");
            let parsed = RoleFile::parse(&file.render()).unwrap();
            assert_eq!(parsed.description, description);
            assert_eq!(parsed.body, "Body.\n");
        }
    }
}

#[test]
fn a_name_that_yaml_reads_as_something_else_is_quoted() {
    for name in ["true", "null", "no", "off"] {
        let file = RoleFile::new(name, "Helps", None, "").unwrap();
        assert!(file.render().contains(&format!("name: \"{name}\"\n")));
        assert_eq!(RoleFile::parse(&file.render()).unwrap().name, name);
    }
}

#[test]
fn an_edit_that_cannot_be_made_safely_is_reported() {
    for original in [
        "---\nname: ab\ndescription: &d Helps\nsummary: *d\n---\n",
        "---\n{name: ab, description: Helps}\n---\n",
    ] {
        let mut file = RoleFile::parse(original).unwrap();
        file.description = "New".into();
        let error = file.validate().unwrap_err();
        assert!(matches!(error, RoleError::BadHeader(_)), "{error:?}");
        assert!(error.to_string().contains("by hand"), "{error}");
        assert_eq!(file.render(), original);
    }
}

#[test]
fn headers_broken_in_other_ways_are_still_refused() {
    for header in [
        "description: Use when: x\nbroken: [",
        "description: \"open: quote",
        "description: Use when: x\n  and more",
        "description: Use when: x\nname: cd",
    ] {
        let result = RoleFile::parse(&format!("---\nname: ab\n{header}\n---\n"));
        assert!(matches!(result, Err(RoleError::BadHeader(_))), "{header:?}");
    }
}

#[test]
fn comments_after_a_value_survive_its_replacement() {
    let mut lost = Vec::new();
    for (value, comment) in [
        ("'Helps'", "  # keep this comment\n"),
        ("\"Helps\"", "  # keep this comment\n"),
        ("'Helps\n  more'", "  # keep this comment\n"),
        ("|\n    Helps", "  # keep this comment\n"),
        ("|\n    # text\n    Helps", "\n  # one\n  # two\n"),
        ("Helps", "  # keep this comment\n"),
        ("*d", "  # keep this comment\n"),
    ] {
        let original =
            format!("---\nname: ab\nx: &d Old\ndescription: {value}\n{comment}color: red\n---\n");
        let mut file = RoleFile::parse(&original).unwrap();
        file.description = "New".into();
        assert!(file.validate().is_ok(), "{value:?}");
        let expected =
            format!("---\nname: ab\nx: &d Old\ndescription: New\n{comment}color: red\n---\n");
        if file.render() != expected {
            lost.push(value);
        }
    }
    assert_eq!(lost, Vec::<&str>::new());
}

#[test]
fn a_comment_between_a_key_and_its_value_survives() {
    let original = "---\nname: ab\ndescription:\n  # keep\n  Helps\ncolor: red\n---\n";
    let mut file = RoleFile::parse(original).unwrap();
    file.description = "New".into();
    assert!(file.validate().is_ok());
    assert_eq!(
        file.render(),
        "---\nname: ab\ndescription: New\n  # keep\ncolor: red\n---\n"
    );
}

#[test]
fn hash_lines_that_are_part_of_a_value_are_replaced_with_it() {
    for value in [
        "|\n    Text.\n    # text too",
        "|\n  Text.\n\n  # text too",
        ">\n  # only text",
        "'Text\n  # text too'",
        "\"Text\n  # text too\n  # and this\"",
    ] {
        let original = format!("---\nname: ab\ndescription: {value}\ncolor: red\n---\n");
        let mut file = RoleFile::parse(&original).unwrap();
        file.description = "New".into();
        assert!(file.validate().is_ok(), "{value:?}");
        assert_eq!(
            file.render(),
            "---\nname: ab\ndescription: New\ncolor: red\n---\n",
            "{value:?}"
        );
    }
}

#[test]
fn comments_are_not_read_as_text_when_the_header_is_not_strict_yaml() {
    let parse = |line: &str| {
        let other = "description: Use when: asked";
        RoleFile::parse(&format!("---\n{line}\n{other}\n---\n")).unwrap()
    };
    let file = parse("name: ab\nmodel: sonnet # fast");
    assert_eq!(file.model.as_deref(), Some("sonnet"));
    assert_eq!(parse("name: ab # mine").name, "ab");
    assert_eq!(parse("name: ab\nmodel: # default: sonnet").model, None);
    let file = parse("name: ab\nmodel: sonnet # default: opus");
    assert_eq!(file.model.as_deref(), Some("sonnet"));
}

#[test]
fn an_unquoted_value_with_a_colon_is_the_rest_of_the_line() {
    let file = RoleFile::parse("---\nname: ab\ndescription: Use when: asked #1\n---\n").unwrap();
    assert_eq!(file.description, "Use when: asked #1");
}

#[test]
fn a_comment_above_a_deeper_comment_survives() {
    for (value, between) in [("|", ""), (">", "\n")] {
        let comments = format!("  # one\n{between}    # two\n");
        let original =
            format!("---\nname: ab\ndescription: {value}\n    Helps\n{comments}color: red\n---\n");
        let mut file = RoleFile::parse(&original).unwrap();
        file.description = "New".into();
        assert!(file.validate().is_ok(), "{value}");
        let rendered = file.render();
        for comment in ["  # one\n", "    # two\n"] {
            assert!(rendered.contains(comment), "{value}: {rendered:?}");
        }
    }
}

#[test]
fn every_comment_after_a_value_survives_its_replacement() {
    const INDENTS: [usize; 4] = [0, 2, 4, 6];
    let values = [
        "Helps",
        "'Helps'",
        "\"Helps\"",
        "'Helps\n    more'",
        "|\n    Helps",
        "|-\n    Helps",
        ">\n    Helps",
        "|+\n    Helps",
        ">+\n    Helps",
        // A `#` line inside a quoted value goes with the value.
        "'Helps\n    # inside'",
        "\"Helps\n    # inside\"",
        "\"Helps\\\n    # inside\"",
        "'Helps\n    # inside' # after",
    ];
    // Every run of one, two and three indentations.
    let mut runs: Vec<Vec<usize>> = vec![Vec::new()];
    for start in 0..1 + 4 + 16 {
        for indent in INDENTS {
            let mut run = runs[start].clone();
            run.push(indent);
            runs.push(run);
        }
    }
    assert_eq!(runs.len(), 1 + 4 + 16 + 64);

    let mut lost = Vec::new();
    for value in values {
        for run in &runs[1..] {
            for (between, after, eol) in [
                ("", "", "\n"),
                ("\n", "", "\n"),
                ("", "\n", "\n"),
                ("\n", "\n", "\n"),
                ("", "", "\r\n"),
                ("\n", "\n", "\r\n"),
            ] {
                let lines: Vec<String> = run
                    .iter()
                    .enumerate()
                    .map(|(number, &indent)| format!("{:indent$}# c{number}\n", ""))
                    .collect();
                let header = format!(
                    "name: ab\ndescription: {value}\n{}{after}color: red\n",
                    lines.join(between)
                );
                // A line is a comment if its text did not end up in the value.
                let fields: serde_yaml_ng::Mapping = serde_yaml_ng::from_str(&header).unwrap();
                let description = fields["description"].as_str().unwrap();
                let comments: Vec<&str> = lines
                    .iter()
                    .map(String::as_str)
                    .filter(|line| !description.contains(line.trim()))
                    .collect();

                let original = format!("---\n{header}---\n").replace('\n', eol);
                let mut file = RoleFile::parse(&original).unwrap();
                file.description = "New".into();
                assert!(file.validate().is_ok(), "{header:?}");
                let rendered = file.render();
                let kept: Vec<&str> = rendered
                    .split_inclusive('\n')
                    .filter(|line| line.trim_start().starts_with('#'))
                    .collect();
                let comments: Vec<String> = comments
                    .iter()
                    .map(|line| line.replace('\n', eol))
                    .collect();
                if kept != comments {
                    lost.push(original);
                }
            }
        }
    }
    assert!(
        lost.is_empty(),
        "{} headers, first: {:?}",
        lost.len(),
        &lost[..lost.len().min(3)]
    );
}

#[test]
fn comments_survive_next_to_a_value_that_keeps_its_line_breaks() {
    for (value, comments) in [
        ("|+", "  # one\n  # two\n"),
        (">+", "  # one\n  # two\n"),
        ("|+", "  # one\n"),
        (">+", "  # one\n"),
    ] {
        let original = format!(
            "---\nname: ab\ndescription: {value}\n    Helps\n{comments}\ncolor: red\n---\n"
        );
        let mut file = RoleFile::parse(&original).unwrap();
        file.description = "New".into();
        assert!(file.validate().is_ok(), "{original:?}");
        assert_eq!(
            file.render(),
            format!("---\nname: ab\ndescription: New\n{comments}\ncolor: red\n---\n")
        );
    }
}

#[test]
fn a_file_that_could_not_be_read_again_is_refused() {
    let text = "---\r\nname: helper\r\ndescription: Helps\r\n---\r\nYou help.\r\n";
    for odd in ["Helps \u{fffe}", "Helps \u{ffff}"] {
        assert!(matches!(
            RoleFile::new("helper", odd, None, ""),
            Err(RoleError::BadHeader(_))
        ));
        for edit in [
            |role: &mut RoleFile, odd: &str| role.description = odd.into(),
            |role: &mut RoleFile, odd: &str| role.model = Some(odd.into()),
            |role: &mut RoleFile, odd: &str| role.effort = Some(odd.into()),
        ] {
            let mut role = RoleFile::parse(text).unwrap();
            edit(&mut role, odd);
            assert!(matches!(role.validate(), Err(RoleError::BadHeader(_))));
        }
        // Everything after the header is only text.
        let mut role = RoleFile::parse(text).unwrap();
        role.body = format!("{odd}\nin two lines\n");
        role.validate().unwrap();
    }
    // Line breaks that are written in another way are no difference.
    let mut role = RoleFile::parse(text).unwrap();
    role.description = "In two\nlines\n".into();
    role.validate().unwrap();
}

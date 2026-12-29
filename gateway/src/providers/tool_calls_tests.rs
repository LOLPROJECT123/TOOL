use super::*;
use crate::egress::WORKSPACE_CANARY_TOKEN as CANARY;
use crate::providers::{is_third_party_api, ChatMessage};
use std::collections::BTreeSet;

const HIDDEN: &str = "made-up-hidden-value-4821";

fn known() -> Vec<String> {
    vec![HIDDEN.to_string()]
}

fn request(provider: &str, roles: &[&str]) -> GenerationRequest {
    GenerationRequest {
        provider: provider.into(),
        model_id: "m".into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
        explanation_level: "Simple".into(),
        messages: roles
            .iter()
            .map(|r| ChatMessage {
                role: (*r).into(),
                content: "text".into(),
            })
            .collect(),
        temperature: 0.2,
        max_tokens: 1024,
        context_limit: 8192,
    }
}

fn tool(name: &str) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: "Reads a file.".into(),
        parameters: json!({ "type": "object" }),
    }
}

fn call(id: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: "zzname".into(),
        arguments: r#"{"zzarg":1}"#.into(),
        state: CallState::Good,
    }
}

fn result(id: &str) -> Extra {
    Extra::ResultFor { call_id: id.into() }
}

/// One full round: a question, the calls and a result.
fn round() -> (ToolContext, GenerationRequest) {
    let ctx = ToolContext {
        tools: vec![tool("zzname")],
        choice: None,
        extras: BTreeMap::from([(1, Extra::Calls(vec![call("c1")])), (2, result("c1"))]),
    };
    (ctx, request("openai", &["user", "assistant", "tool"]))
}

#[test]
fn a_canary_anywhere_beside_the_messages_refuses() {
    let (good, _) = round();
    assert!(good.redacted_with(&known()).is_ok());
    let mut places: Vec<ToolContext> = Vec::new();
    let mut with = |change: &dyn Fn(&mut ToolContext)| {
        let mut ctx = good.clone();
        change(&mut ctx);
        places.push(ctx);
    };
    with(&|c| c.tools[0].description = format!("see {CANARY}"));
    with(&|c| c.tools[0].parameters = json!({ "properties": { "a": { "enum": ["x", CANARY] } } }));
    with(&|c| c.tools[0].parameters = json!({ "properties": { CANARY: { "type": "string" } } }));
    with(&|c| c.tools[0].name = CANARY.into());
    with(&|c| c.choice = Some(ToolChoice::Named(CANARY.into())));
    with(&|c| {
        let mut bad = call("c1");
        bad.arguments = json!({ "text": CANARY }).to_string();
        c.extras.insert(1, Extra::Calls(vec![bad]));
    });
    // Behind a key given twice, and written with an escape.
    with(&|c| {
        let mut bad = call("c1");
        bad.arguments = format!(r#"{{"a":"{CANARY}","a":"x"}}"#);
        c.extras.insert(1, Extra::Calls(vec![bad]));
    });
    with(&|c| {
        let mut bad = call("c1");
        bad.arguments = format!(r#"{{"a":"\u0048{}"}}"#, &CANARY[1..]);
        c.extras.insert(1, Extra::Calls(vec![bad]));
    });
    with(&|c| {
        let mut bad = call("c1");
        bad.arguments = format!(r#"{{"a":"\u0048{}","a":"x"}}"#, &CANARY[1..]);
        c.extras.insert(1, Extra::Calls(vec![bad]));
    });
    for (i, ctx) in places.iter().enumerate() {
        let said = ctx
            .redacted_with(&known())
            .expect_err(&format!("place {i}"));
        assert!(
            said.contains("canary") && !said.contains(CANARY) && !said.contains("zz"),
            "{i}: {said}"
        );
    }
}

/// The arguments of one call as they would be sent, with `known` hidden.
fn sent(arguments: &str, known: &[String]) -> String {
    let (mut ctx, _) = round();
    let mut asked = call("c1");
    asked.arguments = arguments.into();
    ctx.extras.insert(1, Extra::Calls(vec![asked]));
    let out = ctx.redacted_with(known).unwrap();
    let Some(Extra::Calls(calls)) = out.extras.get(&1) else {
        panic!("{out:?}")
    };
    calls[0].arguments.clone()
}

#[test]
fn arguments_with_a_hit_anywhere_are_replaced_whole() {
    let digits = "731945682210".to_string();
    let long = "123456789012345678901234567890".to_string();
    let known = vec![HIDDEN.to_string(), digits.clone(), long.clone()];
    let (first, rest) = HIDDEN.split_at(10);
    // Made-up forms, put together here so that no scanner takes this file for one.
    let aws_id = format!("AKIA{}", "Q7".repeat(8));
    let aws_secret = "aB3/".repeat(10);
    let token = "t0k".repeat(8);
    let line = "MIIEvQ1aZ";
    let deep = |inside: &str| format!("{}\"{inside}\"{}", "[".repeat(200), "]".repeat(200));
    let escaped = format!(r#"\u006d{}"#, &HIDDEN[1..]);
    for (i, arguments) in [
        format!(r#"{{"path":"a {HIDDEN}","n":1}}"#),
        format!(r#"{{"pin":{digits}}}"#),
        format!(r#"{{"n":{long}}}"#),
        format!(r#"{{"{HIDDEN}":1}}"#),
        format!(r#"{{"{aws_id}": "{aws_secret}"}}"#),
        format!(r#"{{"scheme":"Bearer","token":"{token}"}}"#),
        // A key block, each line too short to count alone.
        format!(
            r#"["-----BEGIN PRIVATE KEY-----", {}, "-----END PRIVATE KEY-----"]"#,
            vec![format!("\"{line}\""); 6].join(", ")
        ),
        format!(r#"["{first}","{rest}"]"#),
        format!(r#"{{"a":"{escaped}","a":"x"}}"#),
        format!(r#"{{"path": "{escaped}"#),
        format!(r#"{{"path": "{HIDDEN}"#),
        deep(&escaped),
        // A stray quote: the value stands outside every string.
        format!(r#"{{"a": "x", "b: "{escaped}"}}"#),
    ]
    .into_iter()
    .enumerate()
    {
        // The case by its number: what stands for a secret is not printed.
        assert!(
            sent(&arguments, &known) == HIDDEN_ARGUMENTS,
            "case {i} was not replaced"
        );
    }
}

#[test]
fn arguments_with_nothing_hidden_go_out_exactly_as_written() {
    let deep = format!("{}1{}", "[".repeat(200), "]".repeat(200));
    for written in [
        r#"{ "n": 123456789012345678901234567890, "f": 1.50 }"#,
        r#"{"b": 1, "a": "first", "a": "say \"hi\" \u0041"}"#,
        r#"{"path": "cut o"#,
        r#"{"path": "cut \u00"#,
        r#"not json \"#,
        deep.as_str(),
    ] {
        assert_eq!(sent(written, &known()), written);
    }
}

/// Schemas as tools commonly have them: names that sound secret, nothing that
/// is.
fn ordinary_schemas() -> Vec<Value> {
    let text = |description: &str| json!({ "type": "string", "description": description });
    vec![
        json!({ "type": "object", "required": ["password"], "properties": {
            "password": text("The password of the account."),
            "token": text("Bearer token for the API"),
            "api_key": { "type": "string", "default": "" },
            "authorization": text("Value of the Authorization header, e.g. Bearer <token>."),
            "secret": { "type": "string", "writeOnly": true } } }),
        json!({ "type": "object", "properties": {
            "id": { "type": "string", "format": "uuid" },
            "when": { "type": "string", "pattern": "^\\d{4}-\\d{2}-\\d{2}T\\d{2}:\\d{2}(:\\d{2})?Z$" },
            "key": { "type": "string", "pattern": "^sk-[A-Za-z0-9]{20,}$" } } }),
        json!({ "type": "object", "properties": {
            "grant": { "enum": ["basic", "bearer", "client_credentials", "authorization_code"] },
            "scheme": { "type": "bearer", "authorization_url": "https://example.com/oauth/authorize?scope=a%20b" },
            "region": { "enum": ["us-east-1", "us-west-2", "eu-central-1", "ap-southeast-2", "sa-east-1"] },
            "level": { "enum": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10] } } }),
        json!({ "type": "object", "properties": {
            "url": { "type": "string", "default": "http://localhost:3000" },
            "email": { "type": "string", "default": "joe@example.com" },
            "bearer_token": { "type": "string", "description": "The Bearer token" },
            "authorization": { "type": "string", "description": "Sent as Bearer <token>." },
            "language": { "enum": ["cs-CZ", "en-US", "sk-SK", "sl-SI", "sv-SE"] },
            "auth": { "enum": ["bearer", "client_credentials"] } } }),
        json!({ "$ref": "#/definitions/request", "definitions": { "request": {
            "type": "object", "properties": { "next": { "$ref": "#/$defs/page_token" } } } },
            "$defs": { "page_token": { "type": "string", "maxLength": 2048, "default": "" } } }),
    ]
}

/// The tools of a usual server, forty of them.
fn ordinary_tools() -> Vec<ToolDef> {
    let names = [
        "read_file",
        "read_multiple_files",
        "write_file",
        "edit_file",
        "create_directory",
        "list_directory",
        "directory_tree",
        "move_file",
        "search_files",
        "get_file_info",
        "git_status",
        "git_diff",
        "git_commit",
        "git_log",
        "git_checkout",
        "git_create_branch",
        "create_issue",
        "list_issues",
        "update_issue",
        "add_issue_comment",
        "create_pull_request",
        "list_commits",
        "get_file_contents",
        "push_files",
        "fork_repository",
        "search_code",
        "search_users",
        "fetch",
        "browser_navigate",
        "browser_click",
        "browser_screenshot",
        "query",
        "list_tables",
        "describe_table",
        "send_message",
        "list_channels",
        "get_thread",
        "create_entities",
        "create_relations",
        "sequential_thinking",
    ];
    let schemas = ordinary_schemas();
    names
        .iter()
        .enumerate()
        .map(|(i, name)| ToolDef {
            name: (*name).into(),
            description: format!(
                "{name}: works with /home/user/projects/desk-tools. Needs a Bearer token; pass the API key as `api_key`."
            ),
            parameters: schemas[i % schemas.len()].clone(),
        })
        .collect()
}

#[test]
fn ordinary_tools_are_neither_refused_nor_changed() {
    let (mut ctx, req) = round();
    ctx.tools = ordinary_tools();
    ctx.tools.push(tool("zzname"));
    assert_eq!(ctx.check(&req), Ok(()));
    let out = ctx.redacted_with(&known()).unwrap();
    assert_eq!(out.tools, ctx.tools);
}

#[test]
fn ordinary_arguments_go_out_as_written() {
    for arguments in [
        json!({ "commit": "9fceb02d0ae598e95dc970b74767f19372d61af8", "short": "9f0ee08b" }),
        json!({ "id": "550e8400-e29b-41d4-a716-446655440000", "parent": "6ba7b810-9dad-11d1-80b4-00c04fd430c8" }),
        json!({ "path": "C:\\Users\\someone\\projects\\desk-tools\\src\\components\\settings\\AccountPanel.tsx" }),
        json!({ "image": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk" }),
        json!({ "url": "https://example.com/search?q=bearer+tokens&page=2&sort=updated_at#results" }),
        json!({ "file": "login.py", "code": "password = get()\ntoken = os.environ['API_TOKEN']\nheaders = {'Authorization': f'Bearer {token}'}\n" }),
        json!({ "auth": ["bearer", "client_credentials"], "Authorization": "Bearer", "next": "refresh_token_rotation" }),
        // Neighbours that would read as a secret if they were one text.
        json!({ "url": "http://localhost:3000", "email": "joe@example.com" }),
        json!({ "package": "react@19.3.1", "registry": "https://registry.npmjs.org:443" }),
        json!({ "auth": "bearer", "content_type": "application/json" }),
        json!(["bearer", "https://example.com/oauth/token"]),
        json!({ "cursor": "eyJwYWdlIjoyLCJsaW1pdCI6NTAsInNvcnQiOiJpZCJ9", "version": "1.2.3" }),
        json!({ "enum": ["bearer", "client_credentials"] }),
        json!({ "languages": ["cs-CZ", "en-US", "sk-SK", "sl-SI", "sv-SE", "tr-TR", "uk-UA", "vi-VN"] }),
        json!({ "password": "550e8400-e29b-41d4-a716-446655440000", "token": "9fceb02d0ae598e95dc970b74767f19372d61af8",
                "authorization": "6ba7b810-9dad-11d1-80b4-00c04fd430c8", "bearer_token": "d41d8cd98f00b204e9800998ecf8427e" }),
        json!({ "rows": [[1, 2], [3, 4]], "ids": [1001, 1002, 1003, 1004], "ratio": 0.25, "ok": true, "none": null }),
    ] {
        let written = arguments.to_string();
        assert_eq!(sent(&written, &known()), written);
    }
}

#[test]
fn a_key_block_counts_where_another_form_runs_into_it() {
    // Put together here so that no scanner takes this file for a key.
    let token = "t0k".repeat(8);
    let dashes = "-".repeat(5);
    let line = "MIIEvQ1aZ".repeat(6);
    let view = format!(
        "Bearer {token}{dashes}BEGIN PRIVATE KEY{dashes}\n{line}\n{dashes}END PRIVATE KEY{dashes}"
    );
    assert!(holds_across(&view, &[]));
}

#[test]
fn an_address_after_a_lone_bearer_is_not_a_token() {
    let address = format!("https://example.com/callback/{}", "a1b2".repeat(8));
    let written = json!(["bearer", address]).to_string();
    assert_eq!(sent(&written, &known()), written);
}

#[test]
fn a_description_is_cleaned_like_message_text() {
    let (mut ctx, _) = round();
    ctx.tools[0].description = format!("uses {HIDDEN}");
    assert_eq!(
        ctx.redacted_with(&known()).unwrap().tools[0].description,
        "uses [REDACTED_SECRET]"
    );
}

#[test]
fn a_hidden_value_in_a_schema_refuses_with_the_position() {
    let known = vec![HIDDEN.to_string(), "731945682210".to_string()];
    let (first, rest) = HIDDEN.split_at(10);
    for parameters in [
        json!({ "properties": { "a": { "const": 731945682210u64 } } }),
        json!({ "properties": { "a": { "enum": [1, 731945682210u64] } } }),
        json!({ "properties": { "a": { "default": 731945682210u64 } } }),
        json!({ "properties": { "a": { "default": HIDDEN } } }),
        json!({ "properties": { HIDDEN: { "type": "string" } } }),
        json!({ "properties": { "a": { "enum": [first, rest] } } }),
    ] {
        let (mut ctx, _) = round();
        ctx.tools.push(ToolDef {
            parameters: parameters.clone(),
            ..tool("zzother")
        });
        let said = ctx
            .redacted_with(&known)
            .expect_err(&parameters.to_string());
        assert_eq!(
            said,
            "Tool 2 holds a hidden value in its parameters, so nothing was sent."
        );
    }
}

#[test]
fn a_hidden_value_in_a_name_or_id_refuses() {
    let (good, _) = round();
    let refused = |change: &dyn Fn(&mut ToolContext)| {
        let mut ctx = good.clone();
        change(&mut ctx);
        let said = ctx.redacted_with(&known()).unwrap_err();
        assert!(!said.contains(HIDDEN) && !said.contains("zz"), "{said}");
    };
    refused(&|c| c.tools[0].name = HIDDEN.into());
    refused(&|c| drop(c.extras.insert(1, Extra::Calls(vec![call(HIDDEN)]))));
    refused(&|c| drop(c.extras.insert(2, result(HIDDEN))));
}

#[test]
fn results_come_directly_after_their_calls() {
    let two = |roles: &[&str], extras: Vec<(usize, Extra)>| {
        let (mut ctx, _) = round();
        ctx.extras = BTreeMap::from([(1, Extra::Calls(vec![call("c1"), call("c2")]))]);
        ctx.extras.extend(extras);
        ctx.check(&request("openai", roles))
    };
    // In either order.
    let both = vec![(2, result("c2")), (3, result("c1"))];
    assert_eq!(
        two(&["user", "assistant", "tool", "tool", "user"], both),
        Ok(())
    );
    for between in ["user", "system", "assistant"] {
        let late = vec![(2, result("c1")), (4, result("c2"))];
        let said = two(&["user", "assistant", "tool", between, "tool"], late).unwrap_err();
        assert!(
            said.starts_with("Message 4 comes before every call"),
            "{between}: {said}"
        );
    }
    let said = two(&["user", "assistant", "tool"], vec![(2, result("c1"))]).unwrap_err();
    assert!(said.starts_with("A call has no result."), "{said}");
}

#[test]
fn a_local_engine_is_sent_back_only_arguments_that_are_an_object() {
    for arguments in [r#"{"path": "cut o"#, "[1]", "", "7"] {
        let (mut ctx, req) = round();
        let mut bad = call("c1");
        bad.arguments = arguments.into();
        ctx.extras.insert(1, Extra::Calls(vec![bad]));
        assert_eq!(
            ctx.check(&req),
            Ok(()),
            "a hosted provider takes the text: {arguments}"
        );
        let local = GenerationRequest {
            provider: "ollama".into(),
            ..req
        };
        let said = ctx.check(&local).unwrap_err();
        assert!(
            said.contains("call 1 of message 2 are not a JSON object"),
            "{said}"
        );
    }
}

#[test]
fn a_request_that_does_not_fit_together_is_refused_without_names_or_values() {
    let (ctx, req) = round();
    assert_eq!(ctx.check(&req), Ok(()));
    let refused = |change: &dyn Fn(&mut ToolContext, &mut GenerationRequest), needle: &str| {
        let (mut ctx, mut req) = round();
        change(&mut ctx, &mut req);
        let said = ctx.check(&req).expect_err(needle);
        assert!(said.contains(needle), "{needle}: {said}");
        assert!(!said.contains("zz") && !said.contains("c1"), "{said}");
    };
    refused(&|c, _| drop(c.extras.remove(&1)), "no earlier message made");
    refused(
        &|c, r| {
            r.messages.push(r.messages[2].clone());
            c.extras.insert(3, result("c1"));
        },
        "already answered",
    );
    refused(
        &|c, _| {
            drop(
                c.extras
                    .insert(1, Extra::Calls(vec![call("c1"), call("c1")])),
            )
        },
        "id of an earlier call",
    );
    refused(
        &|c, _| drop(c.extras.insert(0, Extra::Calls(vec![call("c9")]))),
        "not from the assistant",
    );
    refused(
        &|c, _| drop(c.extras.insert(0, result("c1"))),
        "not a tool message",
    );
    refused(&|c, _| drop(c.extras.remove(&2)), "names no call");
    refused(
        &|c, _| drop(c.extras.insert(3, result("c1"))),
        "past the last message",
    );
    refused(
        &|c, _| drop(c.extras.insert(1, Extra::Calls(Vec::new()))),
        "empty list",
    );
    refused(
        &|c, _| drop(c.extras.insert(1, Extra::Calls(vec![call("")]))),
        "has no id",
    );
    for name in ["", "1zz", "zz name", "zz.name", &"z".repeat(65)] {
        refused(&|c, _| c.tools[0].name = name.into(), "1 to 64");
        refused(
            &|c, _| {
                let mut bad = call("c1");
                bad.name = name.into();
                c.extras.insert(1, Extra::Calls(vec![bad]));
            },
            "1 to 64",
        );
    }
    refused(&|c, _| c.tools.push(tool("zzname")), "same name");
    refused(
        &|c, _| c.tools = (0..129).map(|i| tool(&format!("zz{i}"))).collect(),
        "More than 128",
    );
    refused(
        &|c, _| c.tools[0].description = "d".repeat(MAX_DEFINITION_BYTES),
        "larger than 64 KiB",
    );
    refused(
        &|c, _| {
            c.tools = (0..9)
                .map(|i| ToolDef {
                    description: "d".repeat(60_000),
                    ..tool(&format!("zz{i}"))
                })
                .collect();
        },
        "together",
    );
    refused(
        &|c, _| c.tools[0].parameters = json!([]),
        "not a JSON object",
    );
    refused(
        &|c, _| c.choice = Some(ToolChoice::Named("zzother".into())),
        "was not given",
    );
    refused(&|c, _| c.tools.clear(), "without any tool");
    refused(
        &|_, r| r.provider = "gemini".into(),
        "cannot pass tools to Gemini",
    );
    refused(
        &|c, r| {
            r.provider = "ollama".into();
            c.choice = Some(ToolChoice::Required);
        },
        "may not follow",
    );
    // The limits themselves are allowed.
    let (mut ctx, req) = round();
    ctx.tools = (0..127).map(|i| tool(&format!("t{i}"))).collect();
    ctx.tools.push(tool("zzname"));
    assert_eq!(ctx.check(&req), Ok(()));
}

#[test]
fn a_text_only_request_passes_unless_it_holds_a_tool_message() {
    let empty = ToolContext::default();
    for provider in ["gemini", "openai", "local_builtin"] {
        assert_eq!(
            empty.check(&request(provider, &["system", "user", "assistant"])),
            Ok(())
        );
    }
    assert!(empty
        .check(&request("openai", &["user", "tool"]))
        .unwrap_err()
        .starts_with("Message 2"));
}

#[test]
fn only_auto_is_passed_to_a_local_engine() {
    let choices = [
        ToolChoice::None,
        ToolChoice::Required,
        ToolChoice::Named("a".into()),
    ];
    for engine in ["ollama", "llamacpp", "lmstudio", "vllm"] {
        assert_eq!(choice_support(engine, None), Ok(()));
        assert_eq!(choice_support(engine, Some(&ToolChoice::Auto)), Ok(()));
        for choice in &choices {
            assert!(
                choice_support(engine, Some(choice)).is_err(),
                "{engine} {choice:?}"
            );
        }
    }
    for choice in &choices {
        assert_eq!(choice_support("openai", Some(choice)), Ok(()));
    }
}

#[test]
fn tools_go_to_the_named_providers_only() {
    let yes: Vec<&str> = PROVIDERS
        .iter()
        .map(|p| p.0)
        .filter(|p| support(p).is_ok())
        .collect();
    assert_eq!(
        yes,
        [
            "openai",
            "openrouter",
            "ollama",
            "llamacpp",
            "lmstudio",
            "vllm"
        ]
    );
    let said = support("zzunknown").unwrap_err();
    assert!(
        said.contains("this provider") && !said.contains("zzunknown"),
        "{said}"
    );
}

/// The quoted words of lowercase letters, digits, `_` and `-` between `from` and the next
/// `to` of the provider source.
fn names_between(source: &str, from: &str, to: &str) -> BTreeSet<String> {
    let at = source
        .find(from)
        .unwrap_or_else(|| panic!("not found: {from}"));
    let rest = &source[at + from.len()..];
    let block = &rest[..rest.find(to).unwrap_or_else(|| panic!("no end: {from}"))];
    let words = block.split('"').skip(1).step_by(2);
    words
        .filter(|w| {
            !w.is_empty()
                && w.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
        })
        .map(str::to_string)
        .collect()
}

/// Read from the source, so that a provider added to the call path without an
/// answer here turns this red.
#[test]
fn every_provider_the_call_path_names_is_listed() {
    let source = include_str!("mod.rs");
    let listed: BTreeSet<String> = PROVIDERS.iter().map(|p| p.0.to_string()).collect();
    assert_eq!(listed.len(), PROVIDERS.len(), "a name is listed twice");
    let mut dispatched = names_between(
        source,
        "let mut sent = match req.provider.as_str() {",
        "}?;",
    );
    // The last arm takes every other name.
    dispatched.insert("local_builtin".into());
    assert_eq!(dispatched, listed);
    let mut sends = names_between(source, "pub fn is_local_engine(", "\n}");
    sends.extend(names_between(source, "pub fn is_third_party_api(", "\n}"));
    sends.insert("local_builtin".into());
    assert_eq!(sends, listed);
    for name in &listed {
        assert!(
            name == "local_builtin" || is_local_engine(name) || is_third_party_api(name),
            "{name}"
        );
    }
}

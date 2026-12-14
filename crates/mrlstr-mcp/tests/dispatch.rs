//! The dispatch boundary: addressing, disclosure, pre-checks, pairing, and
//! error mapping, through the real HTTP server and rmcp.
mod common;

use std::sync::Arc;

use common::{Mcp, Setup, TestResult, payload};
use mrlstr_core::{
    Actor, Field, FieldType, GrantLevel, ItemInput, Kind, ListInput,
    agents::{AgentInput, Agents, GrantChoice},
    item, list, space,
};
use mrlstr_mcp::ServerHandle;
use serde_json::{Value, json};
use ulid::Ulid;

/// Call a tool and return its structured content and `isError`.
async fn call(mcp: &Mcp, tool: &str, arguments: Value) -> TestResult<(Value, bool)> {
    let response = mcp
        .post(json!({"jsonrpc":"2.0","id":7,"method":"tools/call",
            "params":{"name":tool,"arguments":arguments}}))
        .await?;
    assert_eq!(response.status(), 200, "{tool}");
    let body = payload(response).await?;
    let result = body
        .get("result")
        .cloned()
        .ok_or_else(|| format!("no result: {body}"))?;
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let content = result
        .get("structuredContent")
        .cloned()
        .ok_or_else(|| format!("no structuredContent: {result}"))?;
    Ok((content, is_error))
}

async fn expect_code(mcp: &Mcp, tool: &str, arguments: Value, code: &str) -> TestResult<Value> {
    let (content, is_error) = call(mcp, tool, arguments).await?;
    assert!(is_error, "{tool}: {content}");
    assert_eq!(content["code"], code, "{tool}: {content}");
    Ok(content)
}

async fn expect_ok(mcp: &Mcp, tool: &str, arguments: Value) -> TestResult<Value> {
    let (content, is_error) = call(mcp, tool, arguments).await?;
    assert!(!is_error, "{tool}: {content}");
    Ok(content)
}

/// A Profile with two Spaces; the Agent holds a Grant on the first only.
struct World {
    setup: Setup,
    agents: Arc<Agents>,
    handle: ServerHandle,
    token: String,
    agent_id: Ulid,
    list_id: Ulid,
    item_id: Ulid,
    other_list_id: Ulid,
}

impl World {
    async fn new(level: GrantLevel) -> TestResult<Self> {
        let setup = Setup::new(2)?;
        let human = setup.human();
        let granted = setup.spaces[0];
        let (list_id, item_id) = seed(&setup, granted, &human)?;
        let (other_list_id, _) = seed_named(&setup, setup.spaces[1], &human, "Other")?;
        let agents = setup.agents()?;
        let issued = agents.create(
            AgentInput {
                name: "Scout".into(),
                instance: Some("laptop".into()),
                client_hint: None,
            },
            &[GrantChoice {
                space_id: granted,
                level,
            }],
            &human,
        )?;
        let handle = setup.serve(&agents).await?;
        Ok(Self {
            setup,
            agents,
            handle,
            token: issued.expose().to_owned(),
            agent_id: issued.agent_id,
            list_id,
            item_id,
            other_list_id,
        })
    }

    async fn client(&self) -> TestResult<Mcp> {
        let mut mcp = Mcp::new(&self.handle, Some(&self.token));
        mcp.initialize().await?;
        Ok(mcp)
    }

    fn granted(&self) -> Ulid {
        self.setup.spaces[0]
    }

    fn other(&self) -> Ulid {
        self.setup.spaces[1]
    }
}

/// A List "Reading" with one Secret Field and one Item in `space`.
fn seed(setup: &Setup, space_id: Ulid, human: &Actor) -> TestResult<(Ulid, Ulid)> {
    seed_named(setup, space_id, human, "Reading")
}

fn seed_named(
    setup: &Setup,
    space_id: Ulid,
    human: &Actor,
    name: &str,
) -> TestResult<(Ulid, Ulid)> {
    let opened = space::open(&setup.profile, space_id, human, None)?;
    let grant = mrlstr_core::Grant::implicit_human(space_id, human.identity())?;
    let created = list::create(
        &opened,
        ListInput {
            name: name.into(),
            kind: Kind::Checklist,
            completable: true,
            fields: vec![
                Field {
                    key: "pages".into(),
                    name: "Pages".into(),
                    field_type: FieldType::Number,
                    options: None,
                    sort: None,
                    secret: false,
                },
                Field {
                    key: "pin".into(),
                    name: "Pin".into(),
                    field_type: FieldType::Text,
                    options: None,
                    sort: None,
                    secret: true,
                },
            ],
            commit_template: None,
        },
        human,
        &grant,
    )?;
    let list_id = created.value.manifest.id;
    let added = item::add(
        &opened,
        list_id,
        vec![ItemInput {
            title: "Dune".into(),
            done: None,
            parent: None,
            fields: [(
                "pages".to_owned(),
                mrlstr_core::FieldValue::Number(412.into()),
            )]
            .into(),
            body: String::new(),
        }],
        human,
        &grant,
    )?;
    Ok((list_id, added.value[0].id))
}

#[tokio::test]
async fn whoami_and_list_spaces_show_grants_only() -> TestResult {
    let world = World::new(GrantLevel::Write).await?;
    let mcp = world.client().await?;
    let me = expect_ok(&mcp, "whoami", json!({})).await?;
    assert_eq!(me["agent_id"], world.agent_id.to_string());
    assert_eq!(me["name"], "Scout");
    assert_eq!(me["instance"], "laptop");
    assert_eq!(me["profile"], "Personal");
    assert_eq!(me["grants"].as_array().map(Vec::len), Some(1));
    assert_eq!(me["grants"][0]["space_id"], world.granted().to_string());
    assert_eq!(me["grants"][0]["space_name"], "Space 0");
    assert_eq!(me["grants"][0]["level"], "write");
    assert!(me["server_version"].is_string());
    let spaces = expect_ok(&mcp, "list_spaces", json!({})).await?;
    let spaces = spaces["spaces"].as_array().ok_or("spaces")?;
    assert_eq!(spaces.len(), 1);
    assert_eq!(spaces[0]["id"], world.granted().to_string());
    assert_eq!(spaces[0]["level"], "write");
    assert_eq!(spaces[0]["read_only"], false);
    world.handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn forbidden_space_outside_grant() -> TestResult {
    let world = World::new(GrantLevel::Write).await?;
    let mcp = world.client().await?;
    let nonexistent = Ulid::generate().to_string();
    let mut answers = vec![];
    for space in [
        world.other().to_string(),
        nonexistent,
        "Space 1".to_owned(),
        "space-1".to_owned(),
        "No Such Space".to_owned(),
    ] {
        for tool in ["list_lists", "context_list", "create_list"] {
            let args = if tool == "create_list" {
                json!({"space": space, "name": "X", "kind": "checklist"})
            } else {
                json!({"space": space})
            };
            let content = expect_code(&mcp, tool, args, "FORBIDDEN_SPACE").await?;
            answers.push(content);
        }
    }
    // Ungranted, nonexistent, by id, by slug, by name: byte-identical.
    let first = answers[0].to_string();
    for answer in &answers {
        assert_eq!(answer.to_string(), first);
    }
    assert!(!first.contains("Space 1") && !first.contains(&world.other().to_string()));
    // By List path into an ungranted Space: the same answer.
    let content = expect_code(
        &mcp,
        "get_list",
        json!({"list": "Space 1/Reading"}),
        "FORBIDDEN_SPACE",
    )
    .await?;
    assert_eq!(content.to_string(), first);
    // The granted Space resolves by id, slug, and name.
    for space in [
        world.granted().to_string(),
        "space-0".into(),
        "Space 0".into(),
    ] {
        let lists = expect_ok(&mcp, "list_lists", json!({"space": space})).await?;
        assert_eq!(lists["lists"][0]["name"], "Reading");
    }
    world.handle.flush_audit().await;
    let audit = world.agents.audit_recent(100)?;
    let forbidden: u32 = audit
        .iter()
        .filter(|event| event.code == "FORBIDDEN_SPACE")
        .map(|event| event.count)
        .sum();
    assert_eq!(forbidden, 16);
    assert!(
        audit
            .iter()
            .all(|event| event.space.is_none() && event.path.is_none())
    );
    world.handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn list_addressing_and_secret_fields_omitted() -> TestResult {
    let world = World::new(GrantLevel::Write).await?;
    let mcp = world.client().await?;
    let lists = expect_ok(&mcp, "list_lists", json!({"space": "Space 0"})).await?;
    let fields = lists["lists"][0]["fields"].as_array().ok_or("fields")?;
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[1]["key"], "pin");
    assert_eq!(fields[1]["secret"], true);
    assert_eq!(lists["lists"][0]["completable"], true);
    assert_eq!(lists["lists"][0]["kind"], "checklist");
    // An unknown List in a granted Space is NOT_FOUND; a known one by id,
    // slug path, and name path reaches the (not yet built) tool body, which
    // reports INTERNAL with the "next build" hint rather than NOT_FOUND.
    expect_code(
        &mcp,
        "get_list",
        json!({"list": "Space 0/Nope"}),
        "NOT_FOUND",
    )
    .await?;
    expect_code(
        &mcp,
        "get_list",
        json!({"list": Ulid::generate().to_string()}),
        "NOT_FOUND",
    )
    .await?;
    for list in [
        world.list_id.to_string(),
        "Space 0/reading".to_owned(),
        "space-0/Reading".to_owned(),
    ] {
        let content = expect_code(&mcp, "get_list", json!({"list": list}), "INTERNAL").await?;
        assert_eq!(
            content["hint"],
            "this tool arrives with the next Mr. Lister build"
        );
    }
    expect_code(&mcp, "get_list", json!({"list": "Reading"}), "VALIDATION").await?;
    // A write that touches the Secret Field is refused before core runs.
    let content = expect_code(
        &mcp,
        "add_items",
        json!({"list": world.list_id.to_string(),
            "items": [{"title": "Ok"}, {"title": "Leak", "fields": {"pin": "1234"}}]}),
        "VALIDATION",
    )
    .await?;
    assert_eq!(content["hint"], "secret writes arrive with encryption (M9)");
    let content = expect_code(
        &mcp,
        "update_items",
        json!({"list": world.list_id.to_string(),
            "patches": [{"id": world.item_id.to_string(), "fields": {"pin": null}}]}),
        "VALIDATION",
    )
    .await?;
    assert_eq!(content["hint"], "secret writes arrive with encryption (M9)");
    world.handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn batch_caps_and_propose_grant() -> TestResult {
    let world = World::new(GrantLevel::Write).await?;
    let mcp = world.client().await?;
    let items: Vec<Value> = (0..501)
        .map(|n| json!({"title": format!("Item {n}")}))
        .collect();
    let content = expect_code(
        &mcp,
        "add_items",
        json!({"list": world.list_id.to_string(), "items": items}),
        "VALIDATION",
    )
    .await?;
    assert_eq!(content["message"], "items must have 1 to 500 entries");
    expect_code(
        &mcp,
        "delete_items",
        json!({"list": world.list_id.to_string(), "ids": []}),
        "VALIDATION",
    )
    .await?;
    expect_code(
        &mcp,
        "delete_items",
        json!({"list": world.list_id.to_string(), "ids": ["not-a-ulid"]}),
        "VALIDATION",
    )
    .await?;
    world.handle.stop().await?;

    let world = World::new(GrantLevel::Propose).await?;
    let mcp = world.client().await?;
    for (tool, args) in [
        (
            "add_items",
            json!({"list": world.list_id.to_string(), "items": [{"title": "x"}]}),
        ),
        (
            "create_list",
            json!({"space": "Space 0", "name": "New", "kind": "table"}),
        ),
        (
            "context_set",
            json!({"space": "Space 0", "key": "notes", "value": "x"}),
        ),
        (
            "context_delete",
            json!({"space": "Space 0", "key": "notes"}),
        ),
    ] {
        let content = expect_code(&mcp, tool, args, "LEVEL_TOO_LOW").await?;
        assert_eq!(content["hint"], "Proposals arrive in M4", "{tool}");
    }
    // An ungranted Space is still FORBIDDEN_SPACE first, even for a write.
    expect_code(
        &mcp,
        "context_set",
        json!({"space": "Space 1", "key": "notes", "value": "x"}),
        "FORBIDDEN_SPACE",
    )
    .await?;
    // Reads still work under Propose.
    expect_ok(&mcp, "list_lists", json!({"space": "Space 0"})).await?;
    world.handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn pairing_tools_through_dispatch() -> TestResult {
    let world = World::new(GrantLevel::Read).await?;
    let anonymous = Mcp::new(&world.handle, None);
    // Without a bearer, whoami never reaches the dispatcher: 401 at the layer.
    let response = anonymous
        .post(json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"whoami","arguments":{}}}))
        .await?;
    assert_eq!(response.status(), 401);
    let ticket = expect_ok(
        &anonymous,
        "pair_request",
        json!({"name": "Copilot", "instance": "desk"}),
    )
    .await?;
    let request_id = ticket["request_id"]
        .as_str()
        .ok_or("request_id")?
        .to_owned();
    assert_eq!(ticket["expires_in"], 300);
    // Not approved yet: VALIDATION with a hint, no code leak.
    let content = expect_code(
        &anonymous,
        "pair_complete",
        json!({"request_id": request_id, "code": "000000"}),
        "VALIDATION",
    )
    .await?;
    assert_eq!(content["message"], "the user has not approved yet");
    let code = world.agents.approve(
        &request_id,
        &[GrantChoice {
            space_id: world.granted(),
            level: GrantLevel::Read,
        }],
        &world.setup.human(),
    )?;
    let wrong = if code.expose() == "111111" {
        "222222"
    } else {
        "111111"
    };
    let content = expect_code(
        &anonymous,
        "pair_complete",
        json!({"request_id": request_id, "code": wrong}),
        "VALIDATION",
    )
    .await?;
    assert_eq!(content["attempts_left"], 4);
    assert!(!content.to_string().contains(code.expose()));
    let spaced = format!("{} {}", &code.expose()[..3], &code.expose()[3..]);
    let done = expect_ok(
        &anonymous,
        "pair_complete",
        json!({"request_id": request_id, "code": spaced}),
    )
    .await?;
    assert_eq!(done["profile"], "Personal");
    assert_eq!(done["grants"][0]["space_name"], "Space 0");
    assert_eq!(done["grants"][0]["level"], "read");
    let token = done["token"].as_str().ok_or("token")?;
    assert!(token.starts_with("mrl_"));
    // Unknown request ids and reuse are PAIRING_EXPIRED.
    expect_code(
        &anonymous,
        "pair_complete",
        json!({"request_id": request_id, "code": code.expose()}),
        "PAIRING_EXPIRED",
    )
    .await?;
    let mut paired = Mcp::new(&world.handle, Some(token));
    paired.initialize().await?;
    let me = expect_ok(&paired, "whoami", json!({})).await?;
    assert_eq!(me["name"], "Copilot");
    assert_eq!(me["instance"], "desk");
    world.handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn validation_messages_carry_no_paths() -> TestResult {
    let world = World::new(GrantLevel::Write).await?;
    let mcp = world.client().await?;
    let probes = [
        ("list_lists", json!({"space": "../Space 0"})),
        ("list_lists", json!({"space": "Space 0/../Space 1"})),
        ("get_list", json!({"list": "Space 0/../_space.toml"})),
        (
            "get_item",
            json!({"list": world.list_id.to_string(), "id": "../../_space.toml"}),
        ),
        (
            "context_get",
            json!({"space": "Space 0", "key": "../_space.toml"}),
        ),
        ("list_lists", json!({"space": 42})),
        ("get_list", json!({})),
        (
            "add_items",
            json!({"list": world.list_id.to_string(), "items": "nope"}),
        ),
        (
            "get_item",
            json!({"list": "Space 0/Reading", "id": "lists/x"}),
        ),
        ("list_lists", json!({"space": "Space 0"})),
    ];
    // The last probe reaches a core Validation: a hand-made List directory
    // whose manifest names a path-bearing problem.
    let listed = space::list(&world.setup.profile, &world.setup.human(), &[])?;
    let granted = listed
        .iter()
        .find(|summary| summary.id == world.granted())
        .ok_or("granted")?;
    let bad = world
        .setup
        .profile
        .paths()
        .data
        .join(&granted.slug)
        .join("lists")
        .join("Bad Slug");
    std::fs::create_dir_all(&bad)?;
    std::fs::write(bad.join("_list.toml"), "format = 1\n")?;
    for (tool, args) in probes {
        let (content, is_error) = call(&mcp, tool, args.clone()).await?;
        assert!(is_error, "{tool} {args}");
        let text = content.to_string();
        assert!(
            !text.contains("_space.toml")
                && !text.contains("..")
                && !text.contains('\\')
                && !text.contains("lists/")
                && !text.contains("Bad Slug"),
            "{tool} {args}: {text}"
        );
        let code = content["code"].as_str().unwrap_or_default();
        assert!(
            ["VALIDATION", "FORBIDDEN_SPACE", "NOT_FOUND", "INTERNAL"].contains(&code),
            "{tool}: {text}"
        );
    }
    world.handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn unknown_tool_is_a_protocol_error() -> TestResult {
    let world = World::new(GrantLevel::Read).await?;
    let mcp = world.client().await?;
    let response = mcp
        .post(json!({"jsonrpc":"2.0","id":9,"method":"tools/call",
            "params":{"name":"drop_everything","arguments":{}}}))
        .await?;
    let body = payload(response).await?;
    assert_eq!(body["error"]["code"], -32602);
    world.handle.stop().await?;
    Ok(())
}

/// A Read Grant on a write tool is `LEVEL_TOO_LOW` before core, without the
/// M4 hint; `FORBIDDEN_SPACE` still wins for an ungranted Space.
#[tokio::test]
async fn read_grant_writes_are_level_too_low() -> TestResult {
    let world = World::new(GrantLevel::Read).await?;
    let mcp = world.client().await?;
    for (tool, args) in [
        (
            "add_items",
            json!({"list": world.list_id.to_string(), "items": [{"title": "x"}]}),
        ),
        (
            "delete_items",
            json!({"list": "Space 0/Reading", "ids": [world.item_id.to_string()]}),
        ),
        (
            "create_list",
            json!({"space": "Space 0", "name": "New", "kind": "table"}),
        ),
        (
            "context_set",
            json!({"space": "Space 0", "key": "notes", "value": "x"}),
        ),
    ] {
        let content = expect_code(&mcp, tool, args, "LEVEL_TOO_LOW").await?;
        assert!(content.get("hint").is_none(), "{tool}: {content}");
    }
    // A stray `space` key never stands in for the List's own Space.
    expect_code(
        &mcp,
        "add_items",
        json!({"space": "Space 0", "list": "Space 1/Other", "items": [{"title": "x"}]}),
        "FORBIDDEN_SPACE",
    )
    .await?;
    world.handle.stop().await?;
    Ok(())
}

/// A List ULID that exists only in an ungranted Space is `NOT_FOUND`, byte
/// for byte the same as a random ULID; a granted Space missing on disk is
/// `FORBIDDEN_SPACE`, byte for byte the same as an ungranted one.
#[tokio::test]
async fn disclosure_across_missing_and_ungranted_spaces() -> TestResult {
    let world = World::new(GrantLevel::Write).await?;
    let mcp = world.client().await?;
    let foreign = expect_code(
        &mcp,
        "get_list",
        json!({"list": world.other_list_id.to_string()}),
        "NOT_FOUND",
    )
    .await?;
    let random = expect_code(
        &mcp,
        "get_list",
        json!({"list": Ulid::generate().to_string()}),
        "NOT_FOUND",
    )
    .await?;
    assert_eq!(foreign.to_string(), random.to_string());
    let ungranted = expect_code(
        &mcp,
        "list_lists",
        json!({"space": world.other().to_string()}),
        "FORBIDDEN_SPACE",
    )
    .await?;
    // The granted Space disappears from disk.
    let listed = space::list(&world.setup.profile, &world.setup.human(), &[])?;
    let granted = listed
        .iter()
        .find(|summary| summary.id == world.granted())
        .ok_or("granted")?;
    std::fs::remove_dir_all(world.setup.profile.paths().data.join(&granted.slug))?;
    let missing = expect_code(
        &mcp,
        "list_lists",
        json!({"space": world.granted().to_string()}),
        "FORBIDDEN_SPACE",
    )
    .await?;
    assert_eq!(missing.to_string(), ungranted.to_string());
    let missing = expect_code(
        &mcp,
        "get_list",
        json!({"list": world.list_id.to_string()}),
        "NOT_FOUND",
    )
    .await?;
    assert_eq!(missing.to_string(), random.to_string());
    world.handle.stop().await?;
    Ok(())
}

/// `item_json` omits a Secret Field by key and any envelope value.
#[test]
fn secret_fields_omitted() {
    use mrlstr_core::{Field, FieldType, FieldValue, Item, Kind, List, ListManifest};
    let list = List {
        manifest: ListManifest {
            format: 1,
            id: Ulid::generate(),
            name: "Reading".into(),
            kind: Kind::Table,
            completable: false,
            fields: vec![
                Field {
                    key: "pages".into(),
                    name: "Pages".into(),
                    field_type: FieldType::Number,
                    options: None,
                    sort: None,
                    secret: false,
                },
                Field {
                    key: "pin".into(),
                    name: "Pin".into(),
                    field_type: FieldType::Text,
                    options: None,
                    sort: None,
                    secret: true,
                },
            ],
            views: vec![],
            commit: None,
        },
        slug: "reading".into(),
    };
    let item = Item {
        id: Ulid::generate(),
        title: "Dune".into(),
        done: None,
        sort: "a".into(),
        created: "2026-01-01T00:00:00Z".into(),
        parent: None,
        fields: [
            ("pages".to_owned(), FieldValue::Number(412.into())),
            ("pin".to_owned(), FieldValue::Text("1234".into())),
            (
                "stray".to_owned(),
                FieldValue::SecretEnvelope("age:cipher".into()),
            ),
        ]
        .into(),
        body: String::new(),
    };
    let shaped = mrlstr_mcp::dispatch::item_json(&item, &list);
    assert_eq!(shaped["fields"], json!({"pages": 412}));
    assert!(!shaped.to_string().contains("1234"));
    assert!(!shaped.to_string().contains("cipher"));
}

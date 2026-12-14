//! The read, write, Context, digest tools, resources, and the onboarding
//! prompt, through the real HTTP server and rmcp.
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

async fn rpc(mcp: &Mcp, method: &str, params: Value) -> TestResult<Value> {
    let response = mcp
        .post(json!({"jsonrpc":"2.0","id":11,"method":method,"params":params}))
        .await?;
    assert_eq!(response.status(), 200, "{method}");
    payload(response).await
}

struct World {
    setup: Setup,
    _agents: Arc<Agents>,
    handle: ServerHandle,
    token: String,
    list_id: Ulid,
    item_id: Ulid,
}

impl World {
    async fn new(level: GrantLevel, confirm_deletes: bool) -> TestResult<Self> {
        let setup = Setup::with_confirm_deletes(1, confirm_deletes)?;
        let human = setup.human();
        let granted = setup.spaces[0];
        let (list_id, item_id) = seed(&setup, granted, &human)?;
        let agents = setup.agents()?;
        let issued = agents.create(
            AgentInput {
                name: "Scout".into(),
                instance: None,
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
            _agents: agents,
            handle,
            token: issued.expose().to_owned(),
            list_id,
            item_id,
        })
    }

    async fn client(&self) -> TestResult<Mcp> {
        let mut mcp = Mcp::new(&self.handle, Some(&self.token));
        mcp.initialize().await?;
        Ok(mcp)
    }

    fn space(&self) -> String {
        self.setup.spaces[0].to_string()
    }
}

/// A Checklist "Reading" with a number Field, a select Field with choices,
/// a Secret Field, and three Items.
fn seed(setup: &Setup, space_id: Ulid, human: &Actor) -> TestResult<(Ulid, Ulid)> {
    let opened = space::open(&setup.profile, space_id, human, None)?;
    let grant = mrlstr_core::Grant::implicit_human(space_id, human.identity())?;
    let mut options = toml::Table::new();
    options.insert(
        "choices".into(),
        toml::Value::Array(vec!["todo".into(), "reading".into(), "done".into()]),
    );
    let created = list::create(
        &opened,
        ListInput {
            name: "Reading".into(),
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
                    key: "status".into(),
                    name: "Status".into(),
                    field_type: FieldType::Select,
                    options: Some(options),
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
    let inputs = ["Dune", "Emma", "Ulysses"]
        .into_iter()
        .map(|title| ItemInput {
            title: title.into(),
            done: None,
            parent: None,
            fields: [(
                "pages".to_owned(),
                mrlstr_core::FieldValue::Number(412.into()),
            )]
            .into(),
            body: String::new(),
        })
        .collect();
    let added = item::add(&opened, list_id, inputs, human, &grant)?;
    Ok((list_id, added.value[0].id))
}

#[tokio::test]
async fn onboarding_tool_and_prompt_agree() -> TestResult {
    let world = World::new(GrantLevel::Read, true).await?;
    let mcp = world.client().await?;
    let onboarding = expect_ok(&mcp, "get_onboarding", json!({})).await?;
    assert_eq!(onboarding["version"], "1");
    let prompts = rpc(&mcp, "prompts/list", json!({})).await?;
    assert_eq!(prompts["result"]["prompts"][0]["name"], "mrlstr:onboarding");
    let prompt = rpc(&mcp, "prompts/get", json!({"name": "mrlstr:onboarding"})).await?;
    assert_eq!(
        prompt["result"]["messages"][0]["content"]["text"],
        onboarding["prompt"]
    );
    world.handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn read_tools_shape_and_paging() -> TestResult {
    let world = World::new(GrantLevel::Read, true).await?;
    let mcp = world.client().await?;
    let list = expect_ok(&mcp, "get_list", json!({"list": world.list_id.to_string()})).await?;
    assert_eq!(list["name"], "Reading");
    assert_eq!(list["item_count"], 3);
    assert!(
        list["last_commit"]["oid"]
            .as_str()
            .is_some_and(|oid| oid.len() == 64)
    );
    assert_eq!(
        list["last_commit"]["subject"],
        "add_items: 3 items in Reading"
    );
    assert!(list["last_commit"]["when"].is_string());

    let item = expect_ok(
        &mcp,
        "get_item",
        json!({"list": "Space 0/Reading", "id": world.item_id.to_string()}),
    )
    .await?;
    assert_eq!(item["title"], "Dune");
    assert_eq!(item["fields"]["pages"], 412);
    assert!(item["fields"].get("pin").is_none());
    expect_code(
        &mcp,
        "get_item",
        json!({"list": "Space 0/Reading", "id": Ulid::generate().to_string()}),
        "NOT_FOUND",
    )
    .await?;

    let page = expect_ok(
        &mcp,
        "query_items",
        json!({"list": world.list_id.to_string(), "limit": 2}),
    )
    .await?;
    let first = page["items"].as_array().ok_or("items")?;
    assert_eq!(first.len(), 2);
    let cursor = page["next_cursor"].as_str().ok_or("cursor")?.to_owned();
    let page = expect_ok(
        &mcp,
        "query_items",
        json!({"list": world.list_id.to_string(), "limit": 2, "cursor": cursor}),
    )
    .await?;
    let second = page["items"].as_array().ok_or("items")?;
    assert_eq!(second.len(), 1);
    assert!(page["next_cursor"].is_null());
    let mut ids: Vec<&str> = first
        .iter()
        .chain(second)
        .filter_map(|item| item["id"].as_str())
        .collect();
    let seen = ids.len();
    ids.dedup();
    assert_eq!(seen, 3, "pages overlap");
    assert_eq!(ids.len(), 3);

    for (args, message) in [
        (
            json!({"list": world.list_id.to_string(), "filter": {"field": "pages", "op": "eq", "value": 1}}),
            "filters arrive in M2",
        ),
        (
            json!({"list": world.list_id.to_string(), "sort": []}),
            "filters arrive in M2",
        ),
    ] {
        let content = expect_code(&mcp, "query_items", args, "VALIDATION").await?;
        assert_eq!(content["hint"], message);
    }
    expect_code(
        &mcp,
        "query_items",
        json!({"list": world.list_id.to_string(), "cursor": "nope"}),
        "VALIDATION",
    )
    .await?;
    expect_code(
        &mcp,
        "query_items",
        json!({"list": world.list_id.to_string(), "limit": 501}),
        "VALIDATION",
    )
    .await?;
    world.handle.stop().await?;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn write_tools_round_trip() -> TestResult {
    let world = World::new(GrantLevel::Write, false).await?;
    let mcp = world.client().await?;
    let list = world.list_id.to_string();
    let added = expect_ok(
        &mcp,
        "add_items",
        json!({"list": list, "items": [
            {"title": "Hamlet", "fields": {"pages": 200, "status": "todo"}},
            {"title": "Odyssey", "done": true, "body": "epic"},
        ]}),
    )
    .await?;
    assert!(added["batch"].as_str().is_some_and(|b| b.len() == 26));
    assert!(added["commit"].as_str().is_some_and(|c| c.len() == 64));
    let items = added["items"].as_array().ok_or("items")?;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["title"], "Hamlet");
    let hamlet = items[0]["id"].as_str().ok_or("id")?.to_owned();

    let bad = expect_code(
        &mcp,
        "add_items",
        json!({"list": list, "items": [{"title": "X", "fields": {"status": "lost"}}]}),
        "VALIDATION",
    )
    .await?;
    let message = bad["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("status") && message.contains("lost"),
        "{message}"
    );
    expect_code(
        &mcp,
        "add_items",
        json!({"list": list, "items": [{"title": "X", "fields": {"pages": "many"}}]}),
        "VALIDATION",
    )
    .await?;
    expect_code(
        &mcp,
        "add_items",
        json!({"list": list, "items": [{"title": "X", "fields": {"pin": "1234"}}]}),
        "VALIDATION",
    )
    .await?;
    expect_code(
        &mcp,
        "add_items",
        json!({"list": list, "items": [{"title": "X", "fields": ["pages"]}]}),
        "VALIDATION",
    )
    .await?;
    expect_code(
        &mcp,
        "update_items",
        json!({"list": list, "patches": [{"id": hamlet, "title": "Y", "fields": "pages"}]}),
        "VALIDATION",
    )
    .await?;
    let still = expect_ok(&mcp, "get_item", json!({"list": list, "id": hamlet})).await?;
    assert_eq!(still["title"], "Hamlet");
    let updated = expect_ok(
        &mcp,
        "update_items",
        json!({"list": list, "patches": [
            {"id": hamlet, "title": "Hamlet, Prince", "done": true, "fields": {"status": "reading"}},
            {"id": world.item_id.to_string(), "fields": {"pages": null}},
        ]}),
    )
    .await?;
    assert!(updated["commit"].as_str().is_some_and(|c| c.len() == 64));
    let items = updated["items"].as_array().ok_or("items")?;
    assert_eq!(items[0]["title"], "Hamlet, Prince");
    assert_eq!(items[0]["done"], true);
    assert_eq!(items[0]["fields"]["status"], "reading");
    assert!(items[1]["fields"].get("pages").is_none());
    let cleared = expect_ok(
        &mcp,
        "update_items",
        json!({"list": list, "patches": [{"id": hamlet, "done": null}]}),
    )
    .await?;
    assert!(cleared["items"][0].get("done").is_none());

    let deleted = expect_ok(&mcp, "delete_items", json!({"list": list, "ids": [hamlet]})).await?;
    assert_eq!(deleted["deleted"], 1);
    assert!(deleted["commit"].as_str().is_some_and(|c| c.len() == 64));

    let created = expect_ok(
        &mcp,
        "create_list",
        json!({"space": world.space(), "name": "Bugs", "kind": "table",
            "fields": [{"key": "severity", "name": "Severity", "type": "select",
                        "options": {"choices": ["low", "high"]}}]}),
    )
    .await?;
    assert_eq!(created["list"]["slug"], "bugs");
    assert!(
        created["list"]["id"]
            .as_str()
            .is_some_and(|i| i.len() == 26)
    );
    let schema = expect_ok(&mcp, "get_list", json!({"list": "Space 0/Bugs"})).await?;
    assert_eq!(schema["fields"][0]["options"]["choices"][1], "high");
    assert_eq!(schema["item_count"], 0);
    expect_code(
        &mcp,
        "create_list",
        json!({"space": world.space(), "name": "Odd", "kind": "poster"}),
        "VALIDATION",
    )
    .await?;
    world.handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn confirm_deletes_space_refuses_agent_deletes() -> TestResult {
    let world = World::new(GrantLevel::Write, true).await?;
    let mcp = world.client().await?;
    expect_code(
        &mcp,
        "delete_items",
        json!({"list": world.list_id.to_string(), "ids": [world.item_id.to_string()]}),
        "CONFIRMATION_REQUIRED",
    )
    .await?;
    // Context deletes never ask.
    expect_ok(
        &mcp,
        "context_set",
        json!({"space": world.space(), "key": "scratch", "value": "x"}),
    )
    .await?;
    expect_ok(
        &mcp,
        "context_delete",
        json!({"space": world.space(), "key": "scratch"}),
    )
    .await?;
    world.handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn context_tools_round_trip() -> TestResult {
    let world = World::new(GrantLevel::Write, true).await?;
    let mcp = world.client().await?;
    let space = world.space();
    expect_code(
        &mcp,
        "context_get",
        json!({"space": space, "key": "missing"}),
        "NOT_FOUND",
    )
    .await?;
    let long = "x".repeat(300);
    let set = expect_ok(
        &mcp,
        "context_set",
        json!({"space": space, "key": "reading-plan", "value": long, "ttl_days": 30}),
    )
    .await?;
    assert!(set["commit"].as_str().is_some_and(|c| c.len() == 64));
    assert_eq!(set["entry"]["key"], "reading-plan");
    assert!(set["entry"]["expires"].is_string());
    assert!(
        set["entry"]["author"]
            .as_str()
            .is_some_and(|a| a.starts_with("agent:"))
    );
    let got = expect_ok(
        &mcp,
        "context_get",
        json!({"space": space, "key": "reading-plan"}),
    )
    .await?;
    assert_eq!(
        got["value"].as_str().map(str::trim_end),
        Some(long.as_str())
    );
    let listed = expect_ok(&mcp, "context_list", json!({"space": space})).await?;
    let entries = listed["entries"].as_array().ok_or("entries")?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["preview"].as_str().map(str::len), Some(200));
    assert!(entries[0].get("value").is_none());
    for args in [
        json!({"space": space, "key": "reading-plan", "value": "x", "ttl_days": 91}),
        json!({"space": space, "key": "reading-plan", "value": "x", "ttl_days": 0}),
        json!({"space": space, "key": "reading-plan", "value": "y".repeat(64 * 1024 + 1)}),
        json!({"space": space, "key": "Bad Key", "value": "x"}),
    ] {
        expect_code(&mcp, "context_set", args, "VALIDATION").await?;
    }
    expect_ok(
        &mcp,
        "context_delete",
        json!({"space": space, "key": "reading-plan"}),
    )
    .await?;
    expect_code(
        &mcp,
        "context_get",
        json!({"space": space, "key": "reading-plan"}),
        "NOT_FOUND",
    )
    .await?;
    world.handle.stop().await?;
    Ok(())
}

#[tokio::test]
async fn digest_and_resources() -> TestResult {
    let world = World::new(GrantLevel::Write, true).await?;
    let mcp = world.client().await?;
    let space = world.space();
    expect_ok(
        &mcp,
        "context_set",
        json!({"space": space, "key": "focus", "value": "novels"}),
    )
    .await?;
    let digest = expect_ok(&mcp, "get_digest", json!({"space": space})).await?;
    assert_eq!(digest["lists"][0]["name"], "Reading");
    assert_eq!(digest["lists"][0]["item_count"], 3);
    let changed = digest["changed"].as_array().ok_or("changed")?;
    assert_eq!(changed.len(), 3);
    assert_eq!(changed[0]["op"], "add");
    assert_eq!(changed[0]["list"], world.list_id.to_string());
    assert!(changed[0]["title"].is_string());
    assert_eq!(changed[0]["actor"]["kind"], "human");
    assert_eq!(digest["context"][0]["key"], "focus");
    assert_eq!(digest["open_proposals"], 0);
    assert_eq!(digest["truncated"], false);
    let tight = expect_ok(
        &mcp,
        "get_digest",
        json!({"space": space, "max_tokens": 60}),
    )
    .await?;
    assert_eq!(tight["truncated"], true);
    assert!(tight["cursor"].is_string());
    let future = expect_ok(
        &mcp,
        "get_digest",
        json!({"space": space, "since": "2999-01-01T00:00:00Z"}),
    )
    .await?;
    assert_eq!(future["changed"].as_array().map(Vec::len), Some(0));
    expect_code(
        &mcp,
        "get_digest",
        json!({"space": space, "since": "yesterday"}),
        "VALIDATION",
    )
    .await?;
    let stale = format!("{}:0", "a".repeat(64));
    for cursor in ["nope", stale.as_str(), ":x"] {
        expect_code(
            &mcp,
            "get_digest",
            json!({"space": space, "cursor": cursor}),
            "VALIDATION",
        )
        .await?;
    }
    expect_code(
        &mcp,
        "get_digest",
        json!({"space": space, "max_tokens": 1}),
        "VALIDATION",
    )
    .await?;
    let resources = rpc(&mcp, "resources/list", json!({})).await?;
    assert_eq!(
        resources["result"]["resources"][0]["uri"],
        "mrlstr://spaces"
    );
    let templates = rpc(&mcp, "resources/templates/list", json!({})).await?;
    assert_eq!(
        templates["result"]["resourceTemplates"]
            .as_array()
            .map(Vec::len),
        Some(4)
    );
    for (uri, key) in [
        ("mrlstr://spaces".to_owned(), "spaces"),
        (format!("mrlstr://space/{space}/lists"), "lists"),
        (format!("mrlstr://list/{}/schema", world.list_id), "fields"),
        (format!("mrlstr://space/{space}/context"), "entries"),
        (format!("mrlstr://space/{space}/digest"), "changed"),
    ] {
        let read = rpc(&mcp, "resources/read", json!({"uri": uri})).await?;
        let text = read["result"]["contents"][0]["text"]
            .as_str()
            .ok_or_else(|| format!("{uri}: {read}"))?;
        let value: Value = serde_json::from_str(text)?;
        assert!(value.get(key).is_some(), "{uri}: {value}");
    }
    let denied = rpc(
        &mcp,
        "resources/read",
        json!({"uri": format!("mrlstr://space/{}/lists", Ulid::generate())}),
    )
    .await?;
    assert_eq!(denied["error"]["code"], -32002, "{denied}");
    world.handle.stop().await?;
    Ok(())
}

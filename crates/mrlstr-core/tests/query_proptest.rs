//! Generated SQL results and sealed paging equal the independent Rust oracle.
mod common;
mod query_support;
use common::{human, human_grant};
use mrlstr_core::query::{Filter, GroupBy, QueryRequest, SortDir, SortKey};
use proptest::prelude::*;
use query_support::{FIELDS, QueryFixture};
use serde_json::{Value, json};

fn leaf_strategy() -> BoxedStrategy<Filter> {
    let mut leaves = Vec::new();
    for &(field, kind) in FIELDS.iter().chain(&[
        ("title", "text"),
        ("done", "checkbox"),
        ("created", "created"),
        ("parent", "parent"),
    ]) {
        for op in ["is_set", "is_empty"] {
            leaves.push(
                serde_json::from_value(json!({"field":field,"op":op})).expect("presence leaf"),
            );
        }
        if field == "private" {
            continue;
        }
        let ops: &[&str] = match kind {
            "text" | "url" => &["eq", "ne", "in", "contains", "starts_with"],
            "number" | "rating" | "date" | "created" => {
                &["eq", "ne", "in", "lt", "lte", "gt", "gte"]
            }
            "select" | "parent" => &["eq", "ne", "in"],
            "checkbox" => &["eq"],
            _ => &["has", "has_any", "has_all"],
        };
        let values = match kind {
            "number" | "rating" => vec![json!(-2), json!(0), json!(1.5)],
            "date" => vec![json!("2026-12-11"), json!("2026-12-12")],
            "created" => vec![
                json!("2026-12-12T00:00:00Z"),
                json!("2026-12-12T00:00:00.010Z"),
            ],
            "checkbox" => vec![json!(true), json!(false)],
            "relation" | "parent" => vec![json!(common::ITEM_ID)],
            "select" | "multiselect" => vec![json!("open"), json!("closed")],
            _ => vec![json!("Alpha"), json!("%_\\"), json!("é")],
        };
        for &op in ops {
            for value in &values {
                let value = if matches!(op, "in" | "has_any" | "has_all") {
                    json!([value, value])
                } else {
                    value.clone()
                };
                leaves.push(
                    serde_json::from_value(json!({"field":field,"op":op,"value":value}))
                        .expect("typed leaf"),
                );
            }
        }
    }
    prop::sample::select(leaves).boxed()
}

fn filter_strategy() -> BoxedStrategy<Filter> {
    leaf_strategy()
        .prop_recursive(3, 32, 4, |inner| {
            prop_oneof![
                inner.clone().prop_map(|f| Filter::Not { not: Box::new(f) }),
                prop::collection::vec(inner.clone(), 1..=3).prop_map(|and| Filter::And { and }),
                prop::collection::vec(inner, 1..=3).prop_map(|or| Filter::Or { or }),
            ]
        })
        .boxed()
}

fn data(seed: u16, mask: u16) -> Value {
    let mut value = json!({
        "title": (["Alpha","alpha","beta","éclair","%_\\"][usize::from(seed%5)]),
        "sort": if seed.is_multiple_of(2) {"a0"} else {"a1"},
        "created": (["2026-12-12T00:00:00Z","2026-12-12T00:00:00.1Z","2026-12-12T00:00:00.01Z","2026-12-11T12:00:00.123456789Z"][usize::from(seed%4)])
    });
    let values = [
        (
            "text",
            json!(["Alpha", "alpha", "é", "%_\\", ""][usize::from(seed % 5)]),
        ),
        ("num", json!(i32::from(seed % 9) - 4)),
        ("rating", json!(f64::from(seed % 9) / 2.0)),
        (
            "date",
            json!(if seed.is_multiple_of(2) {
                "2026-12-11"
            } else {
                "2026-12-12"
            }),
        ),
        (
            "status",
            json!(if seed.is_multiple_of(2) {
                "open"
            } else {
                "closed"
            }),
        ),
        (
            "tags",
            if seed.is_multiple_of(3) {
                json!([])
            } else if seed % 3 == 1 {
                json!(["open"])
            } else {
                json!(["open", "closed"])
            },
        ),
        ("check", json!(seed.is_multiple_of(2))),
        (
            "url",
            json!(if seed.is_multiple_of(2) {
                "HTTPS://A"
            } else {
                "https://b"
            }),
        ),
        (
            "related",
            if seed.is_multiple_of(2) {
                json!([])
            } else {
                json!([common::ITEM_ID])
            },
        ),
        ("private", json!("age:opaque")),
        ("done", json!(seed.is_multiple_of(2))),
        ("parent", json!(common::ITEM_ID)),
    ];
    for (n, (name, v)) in values.into_iter().enumerate() {
        if mask & (1 << n) != 0 {
            value[name] = v;
        }
    }
    if seed.is_multiple_of(3) {
        let prefix = if seed.is_multiple_of(2) {
            "x".repeat(300)
        } else {
            format!("{}€", "x".repeat(255))
        };
        let text = format!("{prefix}{}", seed % 7);
        value["title"] = json!(text);
        for name in ["text", "url"] {
            if !value[name].is_null() {
                value[name] = json!(text);
            }
        }
    }
    value
}

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(256)
}

fn config() -> ProptestConfig {
    let mut config = ProptestConfig::with_cases(cases());
    config.failure_persistence = Some(Box::new(
        proptest::test_runner::FileFailurePersistence::Direct(
            "tests/query_proptest.proptest-regressions",
        ),
    ));
    config
}

fn validator() -> &'static jsonschema::Validator {
    static VALIDATOR: std::sync::OnceLock<jsonschema::Validator> = std::sync::OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/schema/filter.schema.json");
        let schema: Value =
            serde_json::from_str(&std::fs::read_to_string(path).expect("request schema"))
                .expect("schema JSON");
        jsonschema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .should_validate_formats(true)
            .build(&schema)
            .expect("valid request schema")
    })
}

proptest! {
    #![proptest_config(config())]
    #[test]
    fn sql_and_paging_equal_oracle(
        seeds in prop::collection::vec((any::<u16>(),any::<u16>()),0..=40),
        choices in any::<bool>(),
        filter in prop::option::of(filter_strategy()),
        sorts in prop::collection::vec((0..12usize,any::<bool>()),0..=3),
        group in prop::option::of((0..6usize,any::<bool>())),
        limit in 1..=5u32,
    ) {
        let data = seeds.into_iter().map(|(seed,mask)| data(seed,mask)).collect::<Vec<_>>();
        let f = QueryFixture::new(&data,choices,true).expect("generated Space");
        let sortable = ["text","num","date","status","check","url","rating","title","done","created","sort","text"];
        let groupable = ["status","check","date","done","created","parent"];
        let dir = |desc| if desc {SortDir::Desc} else {SortDir::Asc};
        let request = QueryRequest {
            list:f.list.id,filter,
            sort: sorts.into_iter().map(|(n,desc)| SortKey{field:sortable[n].into(),dir:dir(desc)}).collect(),
            group_by:group.map(|(n,desc)| GroupBy{field:groupable[n].into(),dir:dir(desc)}),
            limit:Some(500),cursor:None,
        };
        prop_assert!(validator().is_valid(&serde_json::to_value(&request).expect("request JSON")));
        let expected = f.oracle(&request).expect("oracle");
        let page = f.page(request.clone()).expect("single SQL query");
        let actual = page.rows.into_iter().map(|r| r.item).collect::<Vec<_>>();
        prop_assert_eq!(&actual,&expected);
        let mut paged = request;
        paged.limit = Some(limit);
        let actual = f.all(&paged,&human_grant(),&human()).expect("sealed paging");
        prop_assert_eq!(actual,expected);
    }
}

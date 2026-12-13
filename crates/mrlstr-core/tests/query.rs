//! Filter compilation, ordering, sealed paging, and Read boundaries.
mod common;
mod query_support;

use common::{Fixture, TestResult, human, human_grant, space_id};
use mrlstr_core::{
    Error, Index, ListManifest,
    query::{self, QueryRequest},
};
use query_support::QueryFixture;
use serde_json::json;

fn request(value: serde_json::Value) -> TestResult<QueryRequest> {
    Ok(serde_json::from_value(value)?)
}

#[test]
fn undeclared_select_values_on_denied_items_fail_like_unknown_values() -> TestResult {
    use mrlstr_core::{Grant, GrantLevel, PathRule, RuleLevel};
    let f = QueryFixture::new(&[json!({"status":"archived"})], true, true)?;
    let grant = Grant::new(
        space_id(),
        common::agent().identity(),
        GrantLevel::Read,
        vec![PathRule::new("lists/**", RuleLevel::None)],
        false,
    )?;
    for op in ["eq", "in"] {
        let mut messages = Vec::new();
        for value in ["archived", "never-held"] {
            let value = if op == "in" {
                json!([value])
            } else {
                json!(value)
            };
            let result = query::items(
                &f.reader,
                &f.fixture.space,
                f.request(json!({"filter":{"field":"status","op":op,"value":value}}))?,
                &common::agent(),
                &grant,
            );
            let Err(Error::Validation(message)) = result else {
                return Err(format!("expected Validation, got {result:?}").into());
            };
            messages.push(message);
        }
        assert_eq!(messages[0], messages[1]);
    }
    Ok(())
}

#[test]
fn undeclared_select_values_on_readable_items_accept_eq_and_in() -> TestResult {
    use mrlstr_core::{Grant, GrantLevel, PathRule, RuleLevel};
    let f = QueryFixture::new(
        &[json!({"status":"archived"}), json!({"status":"open"})],
        true,
        true,
    )?;
    let item = &f.reader.items_in_list(space_id(), f.list.id)?[0];
    let grant = Grant::new(
        space_id(),
        common::agent().identity(),
        GrantLevel::Read,
        vec![
            PathRule::new("lists/**", RuleLevel::None),
            PathRule::new(&item.path, RuleLevel::Read),
        ],
        false,
    )?;
    for op in ["eq", "in"] {
        let value = if op == "in" {
            json!(["archived"])
        } else {
            json!("archived")
        };
        let page = query::items(
            &f.reader,
            &f.fixture.space,
            f.request(json!({"filter":{"field":"status","op":op,"value":value}}))?,
            &common::agent(),
            &grant,
        )?;
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0].item.id, item.id);
    }
    Ok(())
}

#[test]
fn sixty_four_distinct_filter_fields_support_sort_group_and_paging() -> TestResult {
    use std::fmt::Write as _;
    let fixture = Fixture::initialized()?;
    let mut manifest = common::LIST_TOML.replace("checklist", "table");
    for n in 0..70 {
        write!(
            manifest,
            "[[fields]]\nkey = \"k{n:02}\"\nname = \"k{n:02}\"\ntype = \"text\"\n"
        )?;
    }
    manifest.push_str("[[fields]]\nkey = \"k70\"\nname = \"k70\"\ntype = \"checkbox\"\n");
    let list = ListManifest::parse(&manifest)?;
    let mut changes = vec![common::write("lists/reading/_list.toml", manifest)];
    for n in 1..=3_u128 {
        let id = ulid::Ulid::from(n);
        let mut markdown = format!(
            "---\nid: \"{id}\"\ntitle: \"Item {n}\"\nsort: \"a0\"\ncreated: \"2026-12-12T00:00:00Z\"\n"
        );
        for k in 0..70 {
            writeln!(markdown, "k{k:02}: \"{}\"", 4 - n)?;
        }
        markdown.push_str("k70: true\n---\n");
        changes.push(common::write(
            &format!("lists/reading/items/{id}.md"),
            markdown,
        ));
    }
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &common::request(mrlstr_core::Op::CreateList, changes),
    )?;
    let dir = tempfile::tempdir()?;
    let mut index = Index::open_path(&dir.path().join("index.sqlite"))?;
    index.sync_space(&fixture.space)?;
    let reader = index.reader_factory().open()?;
    let leaves = (0..64)
        .map(|n| json!({"field":format!("k{n:02}"),"op":"is_set"}))
        .collect::<Vec<_>>();
    let mut request = request(
        json!({"list":list.id.to_string(),"filter":{"and":leaves},"sort":[{"field":"k64","dir":"asc"}],"group_by":{"field":"k70"},"limit":1}),
    )?;
    let mut expected = reader.items_in_list(space_id(), list.id)?;
    for item in &expected {
        assert!(query::matches(
            request.filter.as_ref().ok_or("missing filter")?,
            item,
            &list.fields,
            false
        )?);
    }
    expected.sort_by(|a, b| {
        query::compare(&request.sort, request.group_by.as_ref(), a, b, &list.fields)
    });
    let mut actual = Vec::new();
    loop {
        let page = query::items(
            &reader,
            &fixture.space,
            request.clone(),
            &human(),
            &human_grant(),
        )?;
        assert_eq!(page.groups.ok_or("missing groups")?[0].count, 3);
        actual.extend(page.rows.into_iter().map(|row| row.item));
        request.cursor = page.next_cursor;
        if request.cursor.is_none() {
            break;
        }
        assert!(actual.len() <= 3);
    }
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
fn every_operator_matches_the_oracle_and_invalid_types_name_the_field() -> TestResult {
    let f = QueryFixture::new(
        &[
            json!({"title":"Alpha %_\\","text":"aB%_\\","num":2.5,"rating":3,"date":"2026-12-12","status":"open","tags":["open","closed"],"check":true,"url":"HTTPS://a","related":[common::ITEM_ID],"parent":common::ITEM_ID,"private":"age:opaque","done":false}),
            json!({"title":"beta","text":"","num":-1,"rating":1,"date":"2026-12-11","status":"legacy","tags":[],"check":false,"url":"b","related":[],"created":"2026-12-12T00:00:00.1Z"}),
            json!({"title":"absent","created":"2026-12-12T00:00:00.01Z"}),
        ],
        true,
        true,
    )?;
    for (name, kind) in query_support::FIELDS.iter().copied().chain([
        ("title", "text"),
        ("done", "checkbox"),
        ("created", "created"),
        ("parent", "parent"),
    ]) {
        let ops: &[&str] = match kind {
            "text" | "url" if name != "private" => &[
                "eq",
                "ne",
                "in",
                "contains",
                "starts_with",
                "is_set",
                "is_empty",
            ],
            "number" | "rating" | "date" | "created" => &[
                "eq", "ne", "in", "lt", "lte", "gt", "gte", "is_set", "is_empty",
            ],
            "select" | "parent" => &["eq", "ne", "in", "is_set", "is_empty"],
            "checkbox" => &["eq", "is_set", "is_empty"],
            "multiselect" | "relation" => &["has", "has_any", "has_all", "is_set", "is_empty"],
            _ => &["is_set", "is_empty"],
        };
        for &op in ops {
            let mut leaf = json!({"field":name,"op":op});
            let value = match kind {
                "number" | "rating" => json!(2.5),
                "date" => json!("2026-12-12"),
                "created" => json!("2026-12-12T00:00:00.010Z"),
                "checkbox" => json!(false),
                "parent" | "relation" => json!(common::ITEM_ID),
                "select" | "multiselect" => json!("open"),
                _ => json!("%_\\"),
            };
            if !matches!(op, "is_set" | "is_empty") {
                leaf["value"] = if matches!(op, "in" | "has_any" | "has_all") {
                    json!([value.clone(), value])
                } else {
                    value
                };
            }
            for filter in [leaf.clone(), json!({"not":leaf})] {
                let request =
                    f.request(json!({"filter":filter,"sort":[{"field":"created","dir":"desc"}]}))?;
                assert_eq!(
                    f.page(request.clone())?
                        .rows
                        .into_iter()
                        .map(|r| r.item)
                        .collect::<Vec<_>>(),
                    f.oracle(&request)?,
                    "{filter}"
                );
            }
        }
        let invalid = json!({"field":name,"op":"eq","value":{}});
        let result = query::items(
            &f.reader,
            &f.fixture.space,
            f.request(json!({"filter":invalid}))?,
            &human(),
            &human_grant(),
        );
        let Err(Error::Validation(message)) = result else {
            return Err(format!("expected invalid {name}").into());
        };
        assert!(message.contains(name) && message.contains("eq"));
    }
    reject_invalid_operands(&f)?;
    Ok(())
}

fn reject_invalid_operands(f: &QueryFixture) -> TestResult {
    for filter in [
        json!({"field":"date","op":"eq","value":"2026-02-30"}),
        json!({"field":"related","op":"has","value":"bad"}),
        json!({"field":"status","op":"eq","value":"never-held"}),
        json!({"field":"tags","op":"has","value":"never-held"}),
        json!({"field":"private","op":"eq","value":"age:opaque"}),
        json!({"field":"num","op":"in","value":[]}),
    ] {
        assert!(matches!(
            query::items(
                &f.reader,
                &f.fixture.space,
                f.request(json!({"filter":filter}))?,
                &human(),
                &human_grant()
            ),
            Err(Error::Validation(_))
        ));
    }
    let noncompletable = QueryFixture::new(&[], false, false)?;
    for op in ["eq", "is_empty"] {
        let mut filter = json!({"field":"done","op":op});
        if op == "eq" {
            filter["value"] = json!(false);
        }
        assert!(matches!(
            query::items(
                &noncompletable.reader,
                &noncompletable.fixture.space,
                noncompletable.request(json!({"filter":filter}))?,
                &human(),
                &human_grant()
            ),
            Err(Error::Validation(_))
        ));
    }
    Ok(())
}

#[test]
fn refill_cap_cursor_hides_the_denied_anchor_and_continues() -> TestResult {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use mrlstr_core::{Grant, GrantLevel, PathRule, RuleLevel};
    let data = (0..=502)
        .map(|n| match n {
            0 => json!({"title":"A readable","sort":"a0"}),
            502 => json!({"title":"Z readable","sort":"a1"}),
            _ => json!({"title":format!("Denied {n}"),"sort":format!("zz{n:04}")}),
        })
        .collect::<Vec<_>>();
    let f = QueryFixture::new(&data, false, true)?;
    let all = f.reader.items_in_list(space_id(), f.list.id)?;
    let first = all
        .iter()
        .find(|item| item.id == ulid::Ulid::from(1_u128))
        .ok_or("missing first Item")?;
    let last = all
        .iter()
        .find(|item| item.id == ulid::Ulid::from(503_u128))
        .ok_or("missing last Item")?;
    let grant = Grant::new(
        space_id(),
        common::agent().identity(),
        GrantLevel::Read,
        vec![
            PathRule::new("lists/**", RuleLevel::None),
            PathRule::new(&first.path, RuleLevel::Read),
            PathRule::new(&last.path, RuleLevel::Read),
        ],
        false,
    )?;
    let mut request = f.request(json!({"limit":2,"sort":[{"field":"title","dir":"asc"}]}))?;
    let ordered = f.oracle(&request)?;
    let anchor = &ordered[499];
    // Title order puts Item 97 after 498 denied Items and the first readable Item.
    assert_eq!(anchor.id, ulid::Ulid::from(98_u128));
    assert_eq!(anchor.title, "Denied 97");
    assert_eq!(anchor.sort, "zz0097");
    let page = query::items(
        &f.reader,
        &f.fixture.space,
        request.clone(),
        &common::agent(),
        &grant,
    )?;
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].item.id, first.id);
    let cursor = page.next_cursor.ok_or("missing cap cursor")?;
    let decoded = URL_SAFE_NO_PAD.decode(&cursor.0)?;
    let anchor_id = anchor.id.to_string();
    for plaintext in [
        anchor_id.as_str(),
        anchor.title.as_str(),
        anchor.sort.as_str(),
        "Denied",
        "zz",
    ] {
        assert!(
            !decoded
                .windows(plaintext.len())
                .any(|bytes| bytes == plaintext.as_bytes())
        );
    }
    request.cursor = Some(cursor);
    let page = query::items(
        &f.reader,
        &f.fixture.space,
        request,
        &common::agent(),
        &grant,
    )?;
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].item.id, last.id);
    assert!(page.next_cursor.is_none());
    Ok(())
}

#[test]
fn rule_denied_list_with_more_items_than_the_cap_equals_an_empty_list() -> TestResult {
    use mrlstr_core::{Grant, GrantLevel, PathRule, RuleLevel};
    let data = (0..501)
        .map(|n| json!({"title":format!("Denied {n}")}))
        .collect::<Vec<_>>();
    let f = QueryFixture::new(&data, false, true)?;
    let grant = Grant::new(
        space_id(),
        common::agent().identity(),
        GrantLevel::Read,
        vec![PathRule::new("lists/**", RuleLevel::None)],
        false,
    )?;
    let page = query::items(
        &f.reader,
        &f.fixture.space,
        f.request(json!({"limit":1}))?,
        &common::agent(),
        &grant,
    )?;
    let empty = QueryFixture::new(&[], false, true)?;
    let empty_page = empty.page(empty.request(json!({"limit":1}))?)?;
    assert_eq!(page.rows, []);
    assert!(page.next_cursor.is_none());
    assert_eq!(empty_page.rows, []);
    assert!(empty_page.next_cursor.is_none());
    assert_eq!(page.rows, empty_page.rows);
    assert_eq!(page.next_cursor, empty_page.next_cursor);
    assert_eq!(page.groups, empty_page.groups);
    assert_eq!(page.groups_omitted, empty_page.groups_omitted);
    Ok(())
}

#[test]
fn cursor_size_is_bounded_even_for_json_escape_expansion() -> TestResult {
    let text = "\u{1}".repeat(300);
    let f = QueryFixture::new(
        &[
            json!({"text":format!("{text}z"),"status":text,"url":text,"title":format!("T{text}"),"sort":"a0"}),
            json!({"text":format!("{text}a"),"status":text,"url":text,"title":format!("T{text}"),"sort":"a9"}),
        ],
        false,
        true,
    )?;
    let request = f.request(json!({"group_by":{"field":"status"},"sort":[{"field":"text","dir":"asc"},{"field":"url","dir":"asc"},{"field":"title","dir":"asc"}],"limit":1}))?;
    assert_eq!(
        f.all(&request, &human_grant(), &human())?,
        f.oracle(&request)?
    );
    let cursor = f.page(request)?.next_cursor.ok_or("missing cursor")?;
    assert!(cursor.0.len() <= 4096);
    Ok(())
}

#[test]
fn explicit_group_scan_reports_cap_without_partial_counts() -> TestResult {
    use mrlstr_core::{Grant, GrantLevel, PathRule, RuleLevel};
    let f = QueryFixture::new(&[json!({})], false, true)?;
    let mut connection = rusqlite::Connection::open(f.dir.path().join("index.sqlite"))?;
    let transaction = connection.transaction()?;
    {
        let mut statement = transaction.prepare("INSERT INTO items (space_id,id,list_id,title,done,sort,created,created_instant,body,fields_json,path,blob_oid) SELECT space_id,?1,list_id,title,done,sort,created,created_instant,body,fields_json,?2,blob_oid FROM items WHERE id=?3")?;
        let source = ulid::Ulid::from(1_u128).to_string();
        for n in 2..=10_002_u128 {
            let id = ulid::Ulid::from(n).to_string();
            statement.execute(rusqlite::params![
                id,
                format!("lists/reading/items/{id}.md"),
                source
            ])?;
        }
    }
    transaction.commit()?;
    let grant = Grant::new(
        space_id(),
        common::agent().identity(),
        GrantLevel::Read,
        vec![
            PathRule::new("lists/**", RuleLevel::Read),
            PathRule::new("unrelated", RuleLevel::None),
        ],
        false,
    )?;
    let request = f.request(json!({"group_by":{"field":"done"},"limit":100}))?;
    let page = query::items(
        &f.reader,
        &f.fixture.space,
        request,
        &common::agent(),
        &grant,
    )?;
    assert_eq!(page.rows.len(), 100);
    assert!(page.groups.is_none());
    assert_eq!(
        page.groups_omitted,
        Some(query::GroupsOmitted::ScanCapExceeded)
    );
    let denied = Grant::new(
        space_id(),
        common::agent().identity(),
        GrantLevel::Read,
        vec![PathRule::new("lists/**", RuleLevel::None)],
        false,
    )?;
    let page = query::items(
        &f.reader,
        &f.fixture.space,
        f.request(json!({"group_by":{"field":"done"},"limit":100}))?,
        &common::agent(),
        &denied,
    )?;
    let empty = QueryFixture::new(&[], false, true)?;
    let empty_page = query::items(
        &empty.reader,
        &empty.fixture.space,
        empty.request(json!({"group_by":{"field":"done"},"limit":100}))?,
        &common::agent(),
        &denied,
    )?;
    assert_eq!(page.rows, empty_page.rows);
    assert_eq!(page.next_cursor, empty_page.next_cursor);
    assert_eq!(page.groups, Some(vec![]));
    assert_eq!(page.groups, empty_page.groups);
    assert_eq!(page.groups_omitted, empty_page.groups_omitted);
    Ok(())
}

#[test]
fn structural_limits_and_forbidden_sorts_and_groups_are_validated() -> TestResult {
    let f = QueryFixture::new(&[], true, true)?;
    let leaf = json!({"field":"title","op":"is_set"});
    let mut deep = leaf.clone();
    for _ in 0..8 {
        deep = json!({"not":deep});
    }
    for filter in [deep, json!({"and":vec![leaf;65]}), json!({"or":[]})] {
        assert!(matches!(
            query::items(
                &f.reader,
                &f.fixture.space,
                f.request(json!({"filter":filter}))?,
                &human(),
                &human_grant()
            ),
            Err(Error::Validation(_))
        ));
    }
    for value in [
        json!({"sort":[{"field":"tags","dir":"asc"}]}),
        json!({"sort":[{"field":"related","dir":"asc"}]}),
        json!({"sort":[{"field":"private","dir":"asc"}]}),
        json!({"sort":[{"field":"parent","dir":"asc"}]}),
        json!({"sort":vec![json!({"field":"title","dir":"asc"});4]}),
        json!({"group_by":{"field":"text"}}),
        json!({"group_by":{"field":"private"}}),
        json!({"group_by":{"field":"tags"}}),
        json!({"group_by":{"field":"related"}}),
        json!({"limit":0}),
        json!({"limit":501}),
    ] {
        assert!(
            matches!(
                query::items(
                    &f.reader,
                    &f.fixture.space,
                    f.request(value.clone())?,
                    &human(),
                    &human_grant()
                ),
                Err(Error::Validation(_))
            ),
            "{value}"
        );
    }
    Ok(())
}

#[test]
fn manual_sort_is_binary_and_a_deleted_short_anchor_still_continues() -> TestResult {
    let f = QueryFixture::new(
        &[
            json!({"sort":"a0"}),
            json!({"sort":"A0"}),
            json!({"sort":"B0"}),
        ],
        false,
        true,
    )?;
    let request = f.request(json!({"sort":[{"field":"sort","dir":"desc"}],"limit":1}))?;
    assert_eq!(
        f.all(&request, &human_grant(), &human())?,
        f.oracle(&request)?
    );
    let mut request = f.request(json!({"limit":1}))?;
    let first = f.page(request.clone())?;
    let id = first.rows[0].item.id;
    request.cursor = first.next_cursor;
    let connection = rusqlite::Connection::open(f.dir.path().join("index.sqlite"))?;
    connection.execute(
        "DELETE FROM items WHERE space_id=?1 AND id=?2",
        rusqlite::params![space_id().to_string(), id.to_string()],
    )?;
    assert_eq!(f.all(&request, &human_grant(), &human())?.len(), 2);
    Ok(())
}

#[test]
fn manual_sort_longer_than_the_text_prefix_is_not_truncated() -> TestResult {
    let prefix = "a".repeat(300);
    let f = QueryFixture::new(
        &[
            json!({"sort":format!("{prefix}z")}),
            json!({"sort":format!("{prefix}a")}),
        ],
        false,
        true,
    )?;
    for dir in ["asc", "desc"] {
        let request = f.request(json!({"sort":[{"field":"sort","dir":dir}],"limit":1}))?;
        assert_eq!(
            f.all(&request, &human_grant(), &human())?,
            f.oracle(&request)?
        );
    }
    Ok(())
}

#[test]
fn title_prefix_defines_order_even_when_suffix_disagrees_with_manual_sort() -> TestResult {
    let prefix = "x".repeat(300);
    let f = QueryFixture::new(
        &[
            json!({"title":format!("{prefix}z"),"sort":"a0"}),
            json!({"title":format!("{prefix}a"),"sort":"a9"}),
        ],
        false,
        true,
    )?;
    for dir in ["asc", "desc"] {
        let request = f.request(json!({"sort":[{"field":"title","dir":dir}],"limit":1}))?;
        let expected = f.oracle(&request)?;
        assert_eq!(expected[0].sort, "a0");
        assert_eq!(expected[1].sort, "a9");
        assert_eq!(f.all(&request, &human_grant(), &human())?, expected);
    }
    Ok(())
}

#[test]
fn multibyte_prefix_boundary_pages_and_deleted_long_anchor_continues() -> TestResult {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use chacha20poly1305::{
        XChaCha20Poly1305, XNonce,
        aead::{Aead, KeyInit, Payload},
    };
    use sha2::{Digest, Sha256};
    let prefix = "x".repeat(255);
    let f = QueryFixture::new(
        &[
            json!({"title":format!("{prefix}€z"),"sort":"a0"}),
            json!({"title":format!("{prefix}éa"),"sort":"a9"}),
            json!({"title":format!("{prefix}z"),"sort":"a1"}),
        ],
        false,
        true,
    )?;
    for dir in ["asc", "desc"] {
        let request = f.request(json!({"sort":[{"field":"title","dir":dir}],"limit":1}))?;
        assert_eq!(
            f.all(&request, &human_grant(), &human())?,
            f.oracle(&request)?
        );
    }
    let mut request = f.request(json!({"sort":[{"field":"title","dir":"asc"}],"limit":1}))?;
    let expected = f.oracle(&request)?;
    let first = f.page(request.clone())?;
    assert_eq!(first.rows[0].item.id, expected[0].id);
    let token = first.next_cursor.as_ref().ok_or("missing cursor")?;
    let bytes = URL_SAFE_NO_PAD.decode(&token.0)?;
    let aad = Sha256::digest(serde_json::to_vec(&(
        space_id().to_string(),
        request.list.to_string(),
        &request.filter,
        &request.sort,
        &request.group_by,
    ))?);
    let nonce: [u8; 24] = bytes[..24].try_into()?;
    let cipher = XChaCha20Poly1305::new_from_slice(f.reader.cursor_secret())?;
    let plain = cipher
        .decrypt(
            &XNonce::from(nonce),
            Payload {
                msg: &bytes[24..],
                aad: &aad,
            },
        )
        .map_err(|_| "cannot open test cursor")?;
    let components: Vec<serde_json::Value> = serde_json::from_slice(&plain)?;
    assert_eq!(
        URL_SAFE_NO_PAD.decode(components[0].as_str().ok_or("missing prefix")?)?,
        prefix.as_bytes()
    );
    request.cursor = first.next_cursor;
    let connection = rusqlite::Connection::open(f.dir.path().join("index.sqlite"))?;
    connection.execute(
        "DELETE FROM items WHERE space_id=?1 AND id=?2",
        rusqlite::params![space_id().to_string(), expected[0].id.to_string()],
    )?;
    assert_eq!(f.all(&request, &human_grant(), &human())?, expected[1..]);
    Ok(())
}

#[test]
fn absent_and_long_text_keys_page_without_gaps_in_both_directions() -> TestResult {
    let prefix = "é".repeat(128);
    let f = QueryFixture::new(
        &[
            json!({"text":format!("{prefix}z"),"sort":"a0"}),
            json!({"text":format!("{prefix}a"),"sort":"a9"}),
            json!({"text":format!("{prefix}b"),"sort":"a1"}),
            json!({"text":"Alpha","num":1}),
            json!({"text":"alpha","num":1}),
            json!({}),
            json!({}),
            json!({}),
        ],
        false,
        true,
    )?;
    for field in ["text", "num", "created", "done", "sort"] {
        for dir in ["asc", "desc"] {
            let request = f.request(json!({"sort":[{"field":field,"dir":dir}],"limit":1}))?;
            assert_eq!(
                f.all(&request, &human_grant(), &human())?,
                f.oracle(&request)?,
                "{field} {dir}"
            );
        }
    }
    Ok(())
}

#[test]
fn cursors_are_sealed_bound_and_reject_tampering() -> TestResult {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let f = QueryFixture::new(
        &[json!({"title":"Private title"}), json!({}), json!({})],
        false,
        true,
    )?;
    let request = f.request(json!({"sort":[{"field":"title","dir":"asc"}],"limit":1}))?;
    let cursor = f
        .page(request.clone())?
        .next_cursor
        .ok_or("missing cursor")?;
    let raw = URL_SAFE_NO_PAD.decode(&cursor.0)?;
    assert!(!String::from_utf8_lossy(&raw).contains("Private title"));
    let mut altered = raw;
    altered[25] ^= 1;
    for token in [
        query::Cursor(URL_SAFE_NO_PAD.encode(altered)),
        query::Cursor("invalid".into()),
    ] {
        let mut request = request.clone();
        request.cursor = Some(token);
        assert!(
            matches!(query::items(&f.reader,&f.fixture.space,request,&human(),&human_grant()),Err(Error::Validation(message)) if message == "cursor does not match this query; restart the query")
        );
    }
    for modification in [
        json!({"sort":[{"field":"title","dir":"desc"}],"limit":1}),
        json!({"filter":{"field":"title","op":"is_set"},"sort":[{"field":"title","dir":"asc"}],"limit":1}),
        json!({"group_by":{"field":"done"},"sort":[{"field":"title","dir":"asc"}],"limit":1}),
    ] {
        let mut request = f.request(modification)?;
        request.cursor = Some(cursor.clone());
        assert!(matches!(
            query::items(
                &f.reader,
                &f.fixture.space,
                request,
                &human(),
                &human_grant()
            ),
            Err(Error::Validation(_))
        ));
    }
    let other = Index::open_path(&f.dir.path().join("index.sqlite"))?;
    let reader = other.reader_factory().open()?;
    let mut request = request;
    request.cursor = Some(cursor);
    assert!(matches!(
        query::items(
            &reader,
            &f.fixture.space,
            request.clone(),
            &human(),
            &human_grant()
        ),
        Err(Error::Validation(_))
    ));
    request.limit = Some(2);
    assert_eq!(f.page(request)?.rows.len(), 2);
    Ok(())
}

#[test]
fn explicit_read_rules_refill_pages_and_exclude_denied_group_counts() -> TestResult {
    use mrlstr_core::{Grant, GrantLevel, PathRule, RuleLevel};
    let data = (0..20).map(|n| json!({"title":format!("Sensitive {n}"),"status":if n%2==0 {"open"} else {"closed"}})).collect::<Vec<_>>();
    let f = QueryFixture::new(&data, true, true)?;
    let all = f.reader.items_in_list(space_id(), f.list.id)?;
    let mut rules = PathRule::defaults(GrantLevel::Read);
    for item in all.iter().step_by(2) {
        rules.push(PathRule::new(&item.path, RuleLevel::None));
    }
    let grant = Grant::new(
        space_id(),
        common::agent().identity(),
        GrantLevel::Read,
        rules,
        false,
    )?;
    let request = f.request(json!({"group_by":{"field":"status"},"limit":3}))?;
    let page = query::items(
        &f.reader,
        &f.fixture.space,
        request.clone(),
        &common::agent(),
        &grant,
    )?;
    assert_eq!(page.rows.len(), 3);
    assert!(page.next_cursor.is_some());
    assert_eq!(
        page.groups
            .ok_or("missing groups")?
            .iter()
            .map(|g| g.count)
            .sum::<u64>(),
        10
    );
    assert_eq!(f.all(&request, &grant, &common::agent())?.len(), 10);
    let denied = Grant::new(
        space_id(),
        common::agent().identity(),
        GrantLevel::Read,
        vec![PathRule::new("lists/**", RuleLevel::None)],
        false,
    )?;
    let page = query::items(
        &f.reader,
        &f.fixture.space,
        request,
        &common::agent(),
        &denied,
    )?;
    assert!(
        page.rows.is_empty()
            && page.next_cursor.is_none()
            && page.groups.is_some_and(|g| g.is_empty())
    );
    for grant in [
        Grant::default_rules(
            ulid::Ulid::generate(),
            common::agent().identity(),
            GrantLevel::Read,
        ),
        Grant::default_rules(space_id(), human().identity(), GrantLevel::Read),
    ] {
        assert!(
            matches!(query::items(&f.reader,&f.fixture.space,f.request(json!({}))?,&common::agent(),&grant),Err(Error::Permission{path,level:RuleLevel::None}) if path.is_empty())
        );
    }
    Ok(())
}

#[test]
fn every_group_is_selectable_and_partitions_the_filtered_set() -> TestResult {
    let f = QueryFixture::new(
        &[
            json!({"status":"open","check":false,"date":"2026-12-11","done":true,"parent":common::ITEM_ID,"created":"2026-12-11T12:00:00Z"}),
            json!({"status":"legacy","check":true,"date":"2026-12-12","done":false,"created":"2026-12-12T00:00:00.1Z"}),
            json!({"status":"closed","created":"2026-12-12T00:00:00Z"}),
            json!({}),
        ],
        true,
        true,
    )?;
    for field in ["status", "check", "date", "done", "created", "parent"] {
        let request = f.request(json!({"group_by":{"field":field},"limit":1}))?;
        let groups = f.page(request)?.groups.ok_or("missing groups")?;
        let mut selected = std::collections::BTreeSet::new();
        for group in groups {
            let filter = if let Some(value) = &group.key {
                if field == "created" {
                    let day: jiff::civil::Date = value.as_str().ok_or("missing day")?.parse()?;
                    let next = day.checked_add(jiff::Span::new().days(1))?;
                    json!({"and":[{"field":"created","op":"gte","value":format!("{day}T00:00:00Z")},{"field":"created","op":"lt","value":format!("{next}T00:00:00Z")}]})
                } else {
                    json!({"field":field,"op":"eq","value":value})
                }
            } else {
                json!({"field":field,"op":"is_empty"})
            };
            let request = f.request(json!({"filter":filter,"limit":1}))?;
            let items = f.all(&request, &human_grant(), &human())?;
            assert_eq!(u64::try_from(items.len())?, group.count);
            for item in items {
                assert!(selected.insert(item.id));
            }
        }
        assert_eq!(selected.len(), 4, "{field}");
    }
    let secret = f.request(json!({"filter":{"field":"private","op":"is_empty"}}))?;
    let serialized = serde_json::to_string(&f.page(secret)?)?;
    assert!(!serialized.contains("age:"));
    Ok(())
}

#[test]
fn request_is_strict_and_defaults_are_queryable() -> TestResult {
    let fixture = Fixture::with_list()?;
    let list = ListManifest::parse(common::LIST_TOML)?.id;
    let dir = tempfile::tempdir()?;
    let mut index = Index::open_path(&dir.path().join("index.sqlite"))?;
    index.sync_space(&fixture.space)?;
    let reader = index.reader_factory().open()?;
    let page = query::items(
        &reader,
        &fixture.space,
        request(json!({"list":list.to_string()}))?,
        &human(),
        &human_grant(),
    )?;
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.state, reader.state(space_id())?);
    assert!(page.next_cursor.is_none());
    assert!(request(json!({"list":list.to_string(),"unexpected":true})).is_err());
    for filter in [
        json!({"field":"missing","op":"eq","value":"a"}),
        json!({"field":"title","op":"gt","value":"a"}),
        json!({"field":"created","op":"eq","value":"yesterday"}),
        json!({"field":"title","op":"eq","value":true}),
        json!({"field":"title","op":"is_set","value":null}),
    ] {
        let result = query::items(
            &reader,
            &fixture.space,
            request(json!({"list":list.to_string(),"filter":filter}))?,
            &human(),
            &human_grant(),
        );
        assert!(matches!(result, Err(Error::Validation(_))), "{result:?}");
    }
    Ok(())
}

#[test]
fn secret_fields_only_expose_presence_and_multiselect_choices_are_strict() -> TestResult {
    let f = QueryFixture::new(
        &[
            json!({"private":"age:opaque-content","tags":["legacy"]}),
            json!({}),
        ],
        true,
        true,
    )?;
    for (op, count) in [("is_set", 1), ("is_empty", 1)] {
        let page = f.page(f.request(json!({"filter":{"field":"private","op":op}}))?)?;
        assert_eq!(page.rows.len(), count);
        let serialized = serde_json::to_string(&page)?;
        assert!(!serialized.contains("age:") && !serialized.contains("opaque-content"));
    }
    assert!(matches!(
        query::items(
            &f.reader,
            &f.fixture.space,
            f.request(json!({"filter":{"field":"tags","op":"has","value":"legacy"}}))?,
            &human(),
            &human_grant()
        ),
        Err(Error::Validation(_))
    ));
    Ok(())
}

#[test]
fn sqlite_nul_text_semantics_match_the_oracle() -> TestResult {
    let f = QueryFixture::new(
        &[
            json!({"text":"a\u{0}z","sort":"a0"}),
            json!({"text":"a\u{0}a","sort":"a9"}),
            json!({"text":"a"}),
            json!({"text":"abc"}),
            json!({"text":format!("a\u{0}{}z", "x".repeat(300)),"sort":"a0"}),
            json!({"text":format!("a\u{0}{}a", "x".repeat(300)),"sort":"a9"}),
        ],
        false,
        true,
    )?;
    let request = f.request(json!({"sort":[{"field":"text","dir":"asc"}],"limit":1}))?;
    assert_eq!(
        f.all(&request, &human_grant(), &human())?,
        f.oracle(&request)?
    );
    for op in ["contains", "starts_with"] {
        for needle in ["z", "a\u{0}x"] {
            let request = f.request(json!({"filter":{"field":"text","op":op,"value":needle}}))?;
            let actual = f
                .page(request.clone())?
                .rows
                .into_iter()
                .map(|r| r.item)
                .collect::<Vec<_>>();
            assert_eq!(actual, f.oracle(&request)?);
        }
    }
    Ok(())
}

//! Small real-Writer query fixtures.
#![allow(dead_code)]
use crate::common::{self, Fixture, TestResult, human, human_grant, space_id};
use mrlstr_core::{
    Grant, Index, IndexedItem, ItemDocument, ListManifest, Op,
    index::IndexReader,
    query::{self, QueryRequest},
};
use serde_json::{Value, json};
use std::fmt::Write as _;
use tempfile::TempDir;
use ulid::Ulid;

pub const FIELDS: &[(&str, &str)] = &[
    ("text", "text"),
    ("num", "number"),
    ("date", "date"),
    ("status", "select"),
    ("tags", "multiselect"),
    ("check", "checkbox"),
    ("url", "url"),
    ("rating", "rating"),
    ("related", "relation"),
    ("private", "text"),
];

pub struct QueryFixture {
    pub fixture: Fixture,
    pub dir: TempDir,
    pub index: Index,
    pub reader: IndexReader,
    pub list: ListManifest,
}

impl QueryFixture {
    pub fn new(data: &[Value], choices: bool, completable: bool) -> TestResult<Self> {
        let fixture = Fixture::initialized()?;
        let mut manifest = common::LIST_TOML.replace("checklist", "table");
        if completable {
            manifest = format!("completable = true\n{manifest}");
        }
        for &(name, kind) in FIELDS {
            write!(
                manifest,
                "[[fields]]\nkey = \"{name}\"\nname = \"{name}\"\ntype = \"{kind}\"\n"
            )?;
            if name == "private" {
                manifest.push_str("secret = true\n");
            }
            if choices && matches!(name, "status" | "tags") {
                manifest.push_str("options = { choices = [\"open\", \"closed\"] }\n");
            }
        }
        let list = ListManifest::parse(&manifest)?;
        let mut changes = vec![common::write("lists/reading/_list.toml", manifest)];
        for (n, value) in data.iter().enumerate() {
            let id = Ulid::from(u128::try_from(n)? + 1);
            let mut object = value
                .as_object()
                .ok_or("fixture Item must be an object")?
                .clone();
            object.insert("id".into(), json!(id.to_string()));
            if !object.contains_key("title") {
                object.insert("title".into(), json!(format!("Item {n}")));
            }
            if !object.contains_key("sort") {
                object.insert("sort".into(), json!("a0"));
            }
            if !object.contains_key("created") {
                object.insert("created".into(), json!("2026-12-12T00:00:00Z"));
            }
            let mut markdown = "---\n".to_owned();
            for (name, value) in &object {
                writeln!(markdown, "{name}: {value}")?;
            }
            markdown.push_str("---\n");
            ItemDocument::parse(&markdown, &list)?;
            changes.push(common::write(
                &format!("lists/reading/items/{id}.md"),
                markdown,
            ));
        }
        fixture.writer().commit(
            &human(),
            &human_grant(),
            &common::request(Op::CreateList, changes),
        )?;
        let dir = tempfile::tempdir()?;
        let mut index = Index::open_path(&dir.path().join("index.sqlite"))?;
        index.sync_space(&fixture.space)?;
        let reader = index.reader_factory().open()?;
        Ok(Self {
            fixture,
            dir,
            index,
            reader,
            list,
        })
    }

    pub fn request(&self, mut value: Value) -> TestResult<QueryRequest> {
        value["list"] = json!(self.list.id.to_string());
        Ok(serde_json::from_value(value)?)
    }

    pub fn page(&self, request: QueryRequest) -> TestResult<query::QueryPage> {
        Ok(query::items(
            &self.reader,
            &self.fixture.space,
            request,
            &human(),
            &human_grant(),
        )?)
    }

    pub fn all(
        &self,
        request: &QueryRequest,
        grant: &Grant,
        actor: &mrlstr_core::Actor,
    ) -> TestResult<Vec<IndexedItem>> {
        let mut request = request.clone();
        let mut rows = Vec::new();
        let mut calls = 0;
        loop {
            calls += 1;
            assert!(calls <= 1000, "paging failed to advance");
            let page = query::items(
                &self.reader,
                &self.fixture.space,
                request.clone(),
                actor,
                grant,
            )?;
            if let Some(cursor) = &page.next_cursor {
                assert!(cursor.0.len() <= 4096);
            }
            rows.extend(page.rows.into_iter().map(|row| row.item));
            request.cursor = page.next_cursor;
            if request.cursor.is_none() {
                break;
            }
        }
        Ok(rows)
    }

    pub fn oracle(&self, request: &QueryRequest) -> TestResult<Vec<IndexedItem>> {
        let mut items = self.reader.items_in_list(space_id(), self.list.id)?;
        let mut selected = Vec::new();
        for item in items.drain(..) {
            if request
                .filter
                .as_ref()
                .map(|f| query::matches(f, &item, &self.list.fields, self.list.is_completable()))
                .transpose()?
                .unwrap_or(true)
            {
                selected.push(item);
            }
        }
        selected.sort_by(|a, b| {
            query::compare(
                &request.sort,
                request.group_by.as_ref(),
                a,
                b,
                &self.list.fields,
            )
        });
        Ok(selected)
    }
}

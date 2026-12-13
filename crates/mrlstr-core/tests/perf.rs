//! Release-only wall-clock gates; Windows measures the same public API paths.
mod common;

use std::time::{Duration, Instant};

use common::{Fixture, TestResult, human, human_grant, perf_budget};
use mrlstr_core::{Index, ItemInput, ItemPatch, ListManifest, item};

fn measure(name: &str, elapsed: Duration, base: Duration) {
    eprintln!("PERF {name}: {:.3}s", elapsed.as_secs_f64());
    if let Some(budget) = perf_budget(base) {
        assert!(
            elapsed < budget,
            "{name} took {elapsed:?}; budget {budget:?}"
        );
    }
}

#[test]
#[ignore = "release-only performance gate; run with --release --run-ignored all"]
fn insert_10k_and_index() -> TestResult {
    if cfg!(debug_assertions) {
        return Err("run this performance gate with --release".into());
    }
    let fixture = Fixture::with_list()?;
    let state = tempfile::tempdir()?;
    let mut index = Index::open_path(&state.path().join("index.sqlite"))?;
    index.sync_space(&fixture.space)?;
    let list_id = ListManifest::parse(common::LIST_TOML)?.id;
    let inputs = (0..10_000)
        .map(|n| ItemInput {
            title: format!("Item {n}"),
            ..ItemInput::default()
        })
        .collect();
    let start = Instant::now();
    let result = item::add(&fixture.space, list_id, inputs, &human(), &human_grant())?;
    let written = start.elapsed();
    index.after_write(&fixture.space, &result)?;
    let elapsed = start.elapsed();
    eprintln!(
        "PERF_PHASE insert_10k_and_index: write={:.3}s index={:.3}s",
        written.as_secs_f64(),
        elapsed
            .checked_sub(written)
            .ok_or("measurement clock went backwards")?
            .as_secs_f64()
    );
    assert_eq!(
        index.items_in_list(common::space_id(), list_id)?.len(),
        10_001
    );
    fixture.assert_clean()?;
    measure("insert_10k_and_index", elapsed, Duration::from_secs(3));
    Ok(())
}

#[test]
#[ignore = "release-only performance gate; run with --release --run-ignored all"]
fn single_edit_commit() -> TestResult {
    if cfg!(debug_assertions) {
        return Err("run this performance gate with --release".into());
    }
    let fixture = Fixture::with_list()?;
    let state = tempfile::tempdir()?;
    let mut index = Index::open_path(&state.path().join("index.sqlite"))?;
    let list_id = ListManifest::parse(common::LIST_TOML)?.id;
    item::add(
        &fixture.space,
        list_id,
        (0..99)
            .map(|n| ItemInput {
                title: format!("Item {n}"),
                ..ItemInput::default()
            })
            .collect(),
        &human(),
        &human_grant(),
    )?;
    index.sync_space(&fixture.space)?;
    let mut best = Duration::MAX;
    // Warm filesystem/libgit2/SQLite caches once, then use the minimum of five
    // complete writes to resist scheduler and antivirus outliers.
    for run in 0..=5 {
        let patch = ItemPatch {
            title: Some(format!("Edited {run}")),
            ..ItemPatch::new(common::ITEM_ID.parse()?)
        };
        let start = Instant::now();
        let result = item::update(
            &fixture.space,
            list_id,
            vec![patch],
            &human(),
            &human_grant(),
        )?;
        index.after_write(&fixture.space, &result)?;
        let elapsed = start.elapsed();
        if run > 0 {
            best = best.min(elapsed);
        }
    }
    assert_eq!(
        index
            .item(common::space_id(), common::ITEM_ID.parse()?)?
            .ok_or("missing item")?
            .title,
        "Edited 5"
    );
    fixture.assert_clean()?;
    measure("single_edit_commit", best, Duration::from_millis(20));
    Ok(())
}

#[test]
#[ignore = "release-only performance gate; run with --release --run-ignored all"]
fn reader_open_under_5ms() -> TestResult {
    if cfg!(debug_assertions) {
        return Err("run this performance gate with --release".into());
    }
    let state = tempfile::tempdir()?;
    let index = Index::open_path(&state.path().join("index.sqlite"))?;
    let factory = index.reader_factory();
    let mut best = Duration::MAX;
    for run in 0..=5 {
        let start = Instant::now();
        let reader = factory.open()?;
        let elapsed = start.elapsed();
        assert_eq!(reader.spaces()?.len(), 0);
        if run > 0 {
            best = best.min(elapsed);
        }
    }
    measure("reader_open_under_5ms", best, Duration::from_millis(5));
    Ok(())
}

#[test]
#[ignore = "release-only performance gate; run with --release --run-ignored all"]
fn readers_during_10k_rebuild() -> TestResult {
    if cfg!(debug_assertions) {
        return Err("run this performance gate with --release".into());
    }
    measure(
        "readers_during_10k_rebuild",
        common::reader_contention(10_000)?,
        Duration::from_secs(2),
    );
    Ok(())
}

#[test]
#[ignore = "release-only performance gate; run with --release --run-ignored all"]
fn filtered_sorted_grouped_query_under_50ms() -> TestResult {
    use mrlstr_core::query::{self, QueryRequest};
    if cfg!(debug_assertions) {
        return Err("run this performance gate with --release".into());
    }
    let fixture = Fixture::with_list()?;
    let list = ListManifest::parse(common::LIST_TOML)?.id;
    item::add(
        &fixture.space,
        list,
        (0..9999)
            .map(|n| ItemInput {
                title: format!("Item {n}"),
                ..ItemInput::default()
            })
            .collect(),
        &human(),
        &human_grant(),
    )?;
    let state = tempfile::tempdir()?;
    let mut index = Index::open_path(&state.path().join("index.sqlite"))?;
    index.sync_space(&fixture.space)?;
    let reader = index.reader_factory().open()?;
    let request: QueryRequest = serde_json::from_value(serde_json::json!({
        "list":list.to_string(),
        "filter":{"field":"title","op":"contains","value":"Item"},
        "sort":[{"field":"title","dir":"desc"}],
        "group_by":{"field":"created"},
        "limit":100
    }))?;
    let mut best = Duration::MAX;
    for run in 0..=5 {
        let start = Instant::now();
        let page = query::items(
            &reader,
            &fixture.space,
            request.clone(),
            &human(),
            &human_grant(),
        )?;
        let elapsed = start.elapsed();
        assert_eq!(page.rows.len(), 100);
        assert_eq!(
            page.groups
                .ok_or("missing groups")?
                .iter()
                .map(|g| g.count)
                .sum::<u64>(),
            9999
        );
        assert!(page.next_cursor.is_some());
        if run > 0 {
            best = best.min(elapsed);
        }
    }
    measure(
        "filtered_sorted_grouped_query_under_50ms",
        best,
        Duration::from_millis(50),
    );
    Ok(())
}

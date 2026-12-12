//! Manifest format contracts exercised through the public core API.

use std::error::Error;

use mrlstr_core::{ListManifest, ProfileManifest, SpaceManifest};

const PROFILE: &str = r#"format = 1
id = "01ARZ3NDEKTSV4RRFFQ69G5FAV"
[author]
name = "Fixture"
email = "fixture@mrlstr.local"
[[spaces]]
name = "Home"
slug = "home"
path = "home"
[[templates]]
name = "Reading"
kind = "table"
extra = { z = ["last", "first"], a = { quoted = "a\r\nb\"c" } }
[[templates]]
name = "Second"
"#;

const SPACE: &str = r#"name = "Home"
icon = "home"
id = "01ARZ3NDEKTSV4RRFFQ69G5FAW"
format = 1
confirm_deletes = true
color = "blue"
"#;

const LIST: &str = r#"name = "Reading"
kind = "checklist"
id = "01ARZ3NDEKTSV4RRFFQ69G5FAX"
format = 1
[commit]
template = "{op}: {count} items in {list}"
[[fields]]
key = "status"
name = "Status"
type = "select"
options = { choices = ["new", "reading", "finished"], nested = { z = 2, a = 1 } }
secret = false
sort = "a0"
[[fields]]
key = "private_note"
name = "Private note"
type = "text"
secret = true
[[views]]
name = "All"
extra = { z = [2, 1], a = { enabled = true } }
[[views]]
name = "Second"
"#;

#[test]
fn completable_manifest_round_trips_with_and_without_opt_in() -> Result<(), Box<dyn Error>> {
    let table = LIST.replace("checklist", "table");
    for (key, expected) in [
        ("", false),
        ("completable = false\n", false),
        ("completable = true\n", true),
    ] {
        let list = ListManifest::parse(&format!("{key}{table}"))?;
        assert_eq!(list.completable, expected);
        assert_eq!(list.is_completable(), expected);
        let output = list.to_toml()?;
        assert!(output.starts_with(&format!("completable = {expected}\nformat = 1\n")));
        assert_eq!(ListManifest::parse(&output)?, list);
    }
    for key in ["", "completable = false\n", "completable = true\n"] {
        let list = ListManifest::parse(&format!("{key}{LIST}"))?;
        assert!(list.is_completable());
        assert_eq!(ListManifest::parse(&list.to_toml()?)?, list);
    }
    Ok(())
}

#[test]
fn serializer_deterministic_lf() -> Result<(), Box<dyn Error>> {
    let profile = ProfileManifest::parse(PROFILE)?;
    let space = SpaceManifest::parse(SPACE)?;
    let list = ListManifest::parse(LIST)?;
    for (first, second, round_trip) in [
        (
            profile.to_toml()?,
            profile.to_toml()?,
            ProfileManifest::parse(&profile.to_toml()?)?.to_toml()?,
        ),
        (
            space.to_toml()?,
            space.to_toml()?,
            SpaceManifest::parse(&space.to_toml()?)?.to_toml()?,
        ),
        (
            list.to_toml()?,
            list.to_toml()?,
            ListManifest::parse(&list.to_toml()?)?.to_toml()?,
        ),
    ] {
        assert_eq!(first, second);
        assert_eq!(first, round_trip);
        assert!(!first.contains('\r'));
        assert!(first.ends_with('\n'));
        assert!(!first.ends_with("\n\n"));
        assert!(!first.starts_with('\u{feff}'));
    }
    assert_eq!(
        space.to_toml()?,
        "color = \"blue\"\nconfirm_deletes = true\nformat = 1\nicon = \"home\"\nid = \"01ARZ3NDEKTSV4RRFFQ69G5FAW\"\nname = \"Home\"\n"
    );
    let output = list.to_toml()?;
    assert!(
        output.find("[commit]").ok_or("missing commit")?
            < output.find("[[fields]]").ok_or("missing fields")?
    );
    assert!(
        output.find("[[fields]]").ok_or("missing fields")?
            < output.find("[[views]]").ok_or("missing views")?
    );
    assert!(output.find("a = 1").ok_or("missing a")? < output.find("z = 2").ok_or("missing z")?);
    assert!(output.contains("\"new\", \"reading\", \"finished\""));
    assert_eq!(
        list.to_toml()?,
        ListManifest::parse(&LIST.replace("z = 2, a = 1", "a = 1, z = 2"))?.to_toml()?
    );
    assert_eq!(
        profile.to_toml()?,
        ProfileManifest::parse(
            &PROFILE
                .replace("format = 1\nid =", "id =")
                .replace("[author]", "format = 1\n[author]")
        )?
        .to_toml()?
    );
    Ok(())
}

#[test]
fn reserved_sections_round_trip_without_changing_content() -> Result<(), Box<dyn Error>> {
    let profile = ProfileManifest::parse(PROFILE)?;
    let list = ListManifest::parse(LIST)?;
    assert_eq!(
        profile.templates,
        ProfileManifest::parse(&profile.to_toml()?)?.templates
    );
    assert_eq!(list.views, ListManifest::parse(&list.to_toml()?)?.views);
    assert_eq!(profile.templates.len(), 2);
    assert_eq!(list.views.len(), 2);
    Ok(())
}

#[test]
fn manifest_validation_rejects_bad_inputs() -> Result<(), Box<dyn Error>> {
    for key in [
        "id", "title", "done", "sort", "created", "parent", "Bad", "0bad", "bad-key", "",
    ] {
        assert!(
            ListManifest::parse(&LIST.replace("key = \"status\"", &format!("key = {key:?}")))
                .is_err(),
            "{key}"
        );
    }
    assert!(ListManifest::parse(&LIST.replace("private_note", "status")).is_err());
    for id in [
        "81ARZ3NDEKTSV4RRFFQ69G5FAX",
        "01ARZ3NDEKTSV4RRFFQ69G5FAI",
        "bad",
        "01arz3ndektsv4rrffq69g5fax",
    ] {
        assert!(ListManifest::parse(&LIST.replace("01ARZ3NDEKTSV4RRFFQ69G5FAX", id)).is_err());
    }
    for path in [
        "../outside",
        "/outside",
        "C:\\outside",
        "C:outside",
        "C:/outside",
        "//server/share",
        "\\\\server\\share",
        "..\\outside",
        "home/../../outside",
        ".",
        "home/.",
        "./home",
        "home/../inside",
        "home//inside",
        "home/",
        "",
    ] {
        assert!(
            ProfileManifest::parse(
                &PROFILE.replace("path = \"home\"", &format!("path = {path:?}"))
            )
            .is_err(),
            "{path}"
        );
    }
    for template in [
        "",
        "   ",
        "{unknown}",
        "{op",
        "op}",
        "{{op}}",
        "line\nline",
        "line\rline",
        "nul\0",
    ] {
        assert!(
            mrlstr_core::manifest::validate_commit_template(template).is_err(),
            "{template:?}"
        );
    }
    mrlstr_core::manifest::validate_commit_template("{op} {count} {kind} {list} {title}")?;
    assert!(ListManifest::parse(&LIST.replace("format = 1", "format = 1\nformat = 2")).is_err());
    assert!(ListManifest::parse(&LIST.replace("z = 2", "z = nan")).is_err());
    Ok(())
}

#[test]
fn profile_paths_validate_containment_and_parent_uniqueness() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let profile = ProfileManifest::parse(PROFILE)?;
    profile.validate_paths(directory.path())?;
    std::fs::create_dir(directory.path().join("home"))?;
    profile.validate_paths(directory.path())?;
    let mut duplicate = profile.clone();
    duplicate.spaces.push(profile.spaces[0].clone());
    assert!(duplicate.validate().is_err());
    duplicate.spaces[1].slug = "second".into();
    duplicate.spaces[1].path = "home/./".into();
    assert!(duplicate.validate().is_err());
    duplicate.spaces[1].path = "second".into();
    duplicate.validate()?;
    Ok(())
}

#[test]
fn profile_paths_reject_backslashes_on_every_platform() -> Result<(), Box<dyn Error>> {
    let input = PROFILE.replace("path = \"home\"", r"path = 'home\linked'");
    assert!(matches!(
        ProfileManifest::parse(&input),
        Err(mrlstr_core::Error::Validation(_))
    ));
    let mut profile = ProfileManifest::parse(PROFILE)?;
    profile.spaces[0].path = r"home\linked".into();
    let root = tempfile::tempdir()?;
    assert!(matches!(
        profile.validate_paths(root.path()),
        Err(mrlstr_core::Error::Validation(_))
    ));
    Ok(())
}

#[test]
fn profile_paths_accept_normal_nested_relative_paths() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    std::fs::create_dir_all(root.path().join("home/inside"))?;
    let input = PROFILE.replace("path = \"home\"", r#"path = "home/inside""#);
    ProfileManifest::parse(&input)?.validate_paths(root.path())?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn profile_paths_reject_symlink_named_with_literal_backslash() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    std::os::unix::fs::symlink(outside.path(), root.path().join(r"home\linked"))?;
    let mut profile = ProfileManifest::parse(PROFILE)?;
    profile.spaces[0].path = r"home\linked".into();
    assert!(matches!(
        profile.validate_paths(root.path()),
        Err(mrlstr_core::Error::Validation(_))
    ));
    Ok(())
}

#[cfg(unix)]
#[test]
fn profile_paths_reject_symlink_escapes() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    std::os::unix::fs::symlink(outside.path(), root.path().join("home"))?;
    assert!(
        ProfileManifest::parse(PROFILE)?
            .validate_paths(root.path())
            .is_err()
    );
    Ok(())
}

#[test]
fn opaque_values_keep_escaping_numbers_dates_and_nested_arrays() -> Result<(), Box<dyn Error>> {
    let profile = ProfileManifest::parse(PROFILE)?;
    let mut original = profile.clone();
    let extra: toml::Table = toml::from_str(
        r#"empty = {}
array = [{ z = 2, a = 1 }, { text = "second" }]
date = 2026-12-11T09:00:00Z
number = -0.0
whole_float = 2.0
"quoted.key" = "tab\tback\\quote\"control\u0001del\u007F"
"#,
    )?;
    original.templates.push(extra);
    let output = original.to_toml()?;
    let parsed = ProfileManifest::parse(&output)?;
    assert_eq!(original.templates, parsed.templates);
    assert_eq!(output, parsed.to_toml()?);
    assert!(!output.contains('\r'));
    assert!(output.contains("number = -0.0"));
    assert!(output.contains("whole_float = 2.0"));
    assert!(
        output.contains("\"quoted.key\" = \"tab\\tback\\\\quote\\\"control\\u0001del\\u007F\"")
    );
    Ok(())
}

#[test]
fn slugs_are_portable_and_choose_first_unused_collision() -> Result<(), Box<dyn Error>> {
    use mrlstr_core::slug::{SlugKind, derive, validate};
    for (name, expected) in [
        (" Hello,_WORLD!! ", "hello-world"),
        ("café déjà", "caf-d-j"),
        ("東京", "space"),
        ("CON", "con-space"),
        ("COM9", "com9-space"),
        ("LPT1", "lpt1-space"),
        ("COM0", "com0"),
    ] {
        assert_eq!(derive(name, SlugKind::Space, &[]), expected);
    }
    assert_eq!(derive("", SlugKind::List, &[]), "list");
    assert_eq!(
        derive("NUL", SlugKind::List, &["nul-list", "nul-list-3"]),
        "nul-list-2"
    );
    assert_eq!(
        derive("Home", SlugKind::Space, &["home", "home-2", "home-4"]),
        "home-3"
    );
    for invalid in [
        "",
        "CON",
        "con",
        "prn",
        "aux",
        "nul",
        "com1",
        "lpt9",
        "../escape",
        "a/b",
        "a\\b",
        "-home",
        "home-",
        "a--b",
        "é",
    ] {
        assert!(validate(invalid).is_err(), "{invalid}");
    }
    validate("home-2")?;
    Ok(())
}

#[test]
fn profile_rejects_unknown_top_level_keys() {
    let input = format!("typo = true\n{PROFILE}");
    assert!(ProfileManifest::parse(&input).is_err());
    assert!(ProfileManifest::read(&input).is_err());
}

#[test]
fn space_rejects_unknown_top_level_keys() {
    let input = format!("typo = true\n{SPACE}");
    assert!(SpaceManifest::parse(&input).is_err());
    assert!(SpaceManifest::read(&input).is_err());
}

#[test]
fn list_rejects_unknown_top_level_keys() {
    let input = format!("typo = true\n{LIST}");
    assert!(ListManifest::parse(&input).is_err());
    assert!(ListManifest::read(&input).is_err());
}

#[test]
fn typed_manifest_sections_reject_unknown_keys() {
    for input in [
        PROFILE.replace("[author]", "[author]\ntypo = true"),
        PROFILE.replace("[[spaces]]", "[[spaces]]\ntypo = true"),
    ] {
        assert!(ProfileManifest::parse(&input).is_err());
    }
    for input in [
        LIST.replace("[commit]", "[commit]\ntypo = true"),
        LIST.replace("[[fields]]", "[[fields]]\ntypo = true"),
    ] {
        assert!(ListManifest::parse(&input).is_err());
    }
}

#[test]
fn manifest_names_reject_whitespace_only_values() {
    for blank in ["", "   ", "\t"] {
        assert!(
            SpaceManifest::parse(&SPACE.replace("name = \"Home\"", &format!("name = {blank:?}")))
                .is_err()
        );
        assert!(
            ListManifest::parse(&LIST.replace("name = \"Reading\"", &format!("name = {blank:?}")))
                .is_err()
        );
        assert!(
            ListManifest::parse(&LIST.replace("name = \"Status\"", &format!("name = {blank:?}")))
                .is_err()
        );
        assert!(
            ProfileManifest::parse(
                &PROFILE.replace("name = \"Fixture\"", &format!("name = {blank:?}"))
            )
            .is_err()
        );
    }
}

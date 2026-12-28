//! Update marks and downgrade protection (#563).
use super::tests::{cache_delegating_example_labs, configure, fake_core, manifest};
use super::*;

const LOCAL: &str = "org.example.argocd";
const SIGNED: &str = "com.example-labs.gitops";
const GRANTS: [&str; 1] = ["k8s.listCustomResource"];

/// The example manifest as `id` at `version`.
fn at(id: &str, version: &str) -> String {
    let mut value: Value = serde_json::from_str(&manifest()).unwrap();
    value["id"] = json!(id);
    value["version"] = json!(version);
    value.to_string()
}

/// `extensions.configure`'s `install`, as the `@srelens/core` wrapper sends it, of an app
/// Example Labs signed when its namespace is theirs. The reviewed revision is the
/// installed one, which `configure` fills in.
fn install_input(id: &str, version: &str) -> Value {
    let source = at(id, version);
    let mut input = json!({"action": "install", "manifest": source, "grants": GRANTS});
    if id == SIGNED {
        let key = trust::testing::key(trust::testing::EXAMPLE_SEED);
        input["signature"] = json!(key.sign(source.as_bytes()).as_ref());
        input["keyId"] = json!(trust::testing::id(&key));
    }
    input
}

fn install(path: &Path, id: &str, version: &str) -> Result<Inventory, String> {
    configure(path, install_input(id, version))
}

fn install_confirmed(
    path: &Path,
    id: &str,
    version: &str,
    from: &str,
) -> Result<Inventory, String> {
    let mut input = install_input(id, version);
    input["downgradeFrom"] = json!(from);
    configure(path, input)
}

fn refused(result: Result<Inventory, String>) -> String {
    match result {
        Ok(_) => panic!("the change was allowed"),
        Err(reason) => reason,
    }
}

fn inventory_file() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("extensions.json");
    cache_delegating_example_labs(&path);
    (dir, path)
}

fn broker(path: &Path) -> Registry {
    let mut reg = Registry::new();
    register(
        &mut reg,
        path.to_path_buf(),
        fake_core(),
        srelens_kube::client_cache::ClientCache::new_many(vec![]),
    );
    reg
}

/// A cached catalog listing `releases`: an app ID, a version and an extension API range.
fn cache_listing(path: &Path, releases: &[(&str, &str, &str)]) {
    let fixture: Value = serde_json::from_slice(include_bytes!(
        "../../tests/fixtures/extension-catalog.json"
    ))
    .unwrap();
    let entries: Vec<Value> = releases
        .iter()
        .map(|(id, version, api)| {
            let mut entry = fixture["extensions"][0].clone();
            entry["id"] = json!(id);
            entry["release"]["version"] = json!(version);
            entry["release"]["srelensApiVersion"] = json!(api);
            entry["release"]["sha256"] = json!("ab".repeat(32));
            entry["release"]["prerelease"] = json!(false);
            entry
        })
        .collect();
    fs::write(
        path.with_extension("catalog.json"),
        catalog::test_cache(
            &[
                trust::testing::srelens_publisher(),
                trust::testing::example_publisher(),
            ],
            json!(entries),
            now(),
        ),
    )
    .unwrap();
}

#[test]
fn an_older_version_installs_only_once_the_downgrade_is_confirmed() {
    let (_dir, path) = inventory_file();
    install(&path, LOCAL, "0.10.0").unwrap();
    let before = fs::read(&path).unwrap();

    // By precedence, not as text: 0.9.0 is older than 0.10.0.
    let reason = refused(install(&path, LOCAL, "0.9.0"));
    assert!(reason.contains("0.9.0 is older than 0.10.0"), "{reason}");
    assert!(reason.contains("security"), "it names the risk: {reason}");
    // A confirmation names the version it goes back from; another one is stale.
    refused(install_confirmed(&path, LOCAL, "0.9.0", "0.9.5"));
    assert_eq!(fs::read(&path).unwrap(), before);

    let state = install_confirmed(&path, LOCAL, "0.9.0", "0.10.0").unwrap();
    assert_eq!(state.plugins[0].manifest.version, "0.9.0");
}

#[test]
fn the_same_or_a_newer_version_needs_no_confirmation() {
    let (_dir, path) = inventory_file();
    install(&path, LOCAL, "0.3.0").unwrap();
    install(&path, LOCAL, "0.3.0").unwrap();
    // Build metadata has no precedence in SemVer.
    install(&path, LOCAL, "0.3.0+a").unwrap();
    install(&path, LOCAL, "0.3.0").unwrap();
    install(&path, LOCAL, "0.4.0").unwrap();
}

#[test]
fn the_highest_verified_version_outlives_removing_the_app() {
    let (_dir, path) = inventory_file();
    install(&path, SIGNED, "0.3.0").unwrap();
    configure(&path, json!({"action": "remove", "id": SIGNED})).unwrap();
    let reason = refused(install(&path, SIGNED, "0.2.0"));
    assert!(reason.contains("0.2.0 is older than 0.3.0"), "{reason}");
    // A confirmed downgrade does not lower the record.
    install_confirmed(&path, SIGNED, "0.2.0", "0.3.0").unwrap();
    let reason = refused(install(&path, SIGNED, "0.2.5"));
    assert!(reason.contains("0.2.5 is older than 0.3.0"), "{reason}");
}

/// An inventory written before #563 records no versions, and its first change may be the
/// removal that would lose the one it has installed.
#[test]
fn an_app_installed_before_versions_were_recorded_is_recorded_by_the_next_change() {
    let (_dir, path) = inventory_file();
    install(&path, SIGNED, "0.3.0").unwrap();
    let mut stored: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(stored["highestVersions"][SIGNED], "0.3.0");
    stored.as_object_mut().unwrap().remove("highestVersions");
    fs::write(&path, stored.to_string()).unwrap();
    configure(&path, json!({"action": "remove", "id": SIGNED})).unwrap();
    refused(install(&path, SIGNED, "0.2.0"));
}

/// An inventory from before #563 whose app went back from signed 0.3.0 to 0.2.0: only the
/// kept version says so.
fn went_back_before_versions_were_recorded() -> (tempfile::TempDir, PathBuf, Value) {
    let (dir, path) = inventory_file();
    install(&path, SIGNED, "0.3.0").unwrap();
    install_confirmed(&path, SIGNED, "0.2.0", "0.3.0").unwrap();
    let mut stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    stored.as_object_mut().unwrap().remove("highestVersions");
    (dir, path, stored)
}

#[test]
fn a_newer_signed_version_kept_from_before_versions_were_recorded_counts() {
    let (_dir, path, stored) = went_back_before_versions_were_recorded();
    std::fs::write(&path, stored.to_string()).unwrap();
    let reason = refused(install(&path, SIGNED, "0.2.5"));
    assert!(reason.contains("older than 0.3.0"), "{reason}");
}

#[test]
fn a_kept_version_whose_signature_does_not_verify_does_not_count() {
    let (_dir, path, mut stored) = went_back_before_versions_were_recorded();
    let kept = &mut stored["plugins"][0]["history"][0];
    assert_eq!(kept["manifest"]["version"], "0.3.0");
    kept["manifest"]["version"] = json!("9.0.0");
    std::fs::write(&path, stored.to_string()).unwrap();
    install(&path, SIGNED, "0.2.5").unwrap();
}

/// Nobody vouched for an unsigned app's version, so it is not kept once the app is gone,
/// and an inventory with no signed app stays readable by a host from before #563.
#[test]
fn an_unsigned_version_is_not_recorded() {
    let (_dir, path) = inventory_file();
    install(&path, LOCAL, "9.0.0").unwrap();
    assert!(!fs::read_to_string(&path)
        .unwrap()
        .contains("highestVersions"));
    configure(&path, json!({"action": "remove", "id": LOCAL})).unwrap();
    install(&path, LOCAL, "0.1.0").unwrap();
}

#[test]
fn a_rollback_to_an_older_version_is_confirmed_too() {
    let (_dir, path) = inventory_file();
    let first = install(&path, LOCAL, "0.2.0").unwrap().plugins[0].revision;
    install(&path, LOCAL, "0.3.0").unwrap();
    let rollback = json!({"action": "rollback", "id": LOCAL, "revision": first, "grants": GRANTS});
    let reason = refused(configure(&path, rollback.clone()));
    assert!(reason.contains("0.2.0 is older than 0.3.0"), "{reason}");
    let mut confirmed = rollback;
    confirmed["downgradeFrom"] = json!("0.3.0");
    let state = configure(&path, confirmed).unwrap();
    assert_eq!(state.plugins[0].manifest.version, "0.2.0");
}

#[test]
fn a_confirmation_in_the_structs_own_spelling_is_refused() {
    let mut input = install_input(LOCAL, "0.1.0");
    input["downgrade_from"] = json!("0.2.0");
    assert!(serde_json::from_value::<Configure>(input).is_err());
}

#[tokio::test]
async fn validation_reports_what_a_version_goes_back_from() {
    let (_dir, path) = inventory_file();
    install(&path, LOCAL, "0.3.0").unwrap();
    let reg = broker(&path);
    for (version, from) in [("0.2.0", json!("0.3.0")), ("0.3.1", Value::Null)] {
        let report = reg
            .invoke(
                "extensions.validate",
                json!({"manifest": at(LOCAL, version), "grants": GRANTS}),
            )
            .await
            .unwrap();
        assert_eq!(report["errors"], json!([]), "{report}");
        assert_eq!(report["downgradeFrom"], from, "{version}: {report}");
    }
}

#[tokio::test]
async fn the_list_marks_an_app_the_cached_catalog_has_a_newer_compatible_version_of() {
    let (_dir, path) = inventory_file();
    let api = "^0.4";
    let marked = |listed: &Value| listed["plugins"][0]["update"].clone();
    install(&path, LOCAL, "0.9.0").unwrap();
    let reg = broker(&path);

    cache_listing(&path, &[(LOCAL, "0.10.0", api)]);
    let listed = reg.invoke("extensions.list", json!({})).await.unwrap();
    assert_eq!(
        marked(&listed),
        json!({"version": "0.10.0", "sha256": "ab".repeat(32), "prerelease": false})
    );
    // The same or an older release, one for another API, and another app's are not updates.
    for release in [
        (LOCAL, "0.9.0", api),
        (LOCAL, "0.8.0", api),
        (LOCAL, "0.10.0", "^99"),
        ("org.example.other", "0.10.0", api),
    ] {
        cache_listing(&path, &[release]);
        let listed = reg.invoke("extensions.list", json!({})).await.unwrap();
        assert_eq!(marked(&listed), Value::Null, "{release:?}");
    }
    // Nothing is known without a catalog, and the list still answers.
    fs::remove_file(path.with_extension("catalog.json")).unwrap();
    let listed = reg.invoke("extensions.list", json!({})).await.unwrap();
    assert_eq!(marked(&listed), Value::Null);
}

#[tokio::test]
async fn the_list_marks_the_kept_versions_that_would_be_a_downgrade() {
    let (_dir, path) = inventory_file();
    install(&path, LOCAL, "0.2.0").unwrap();
    install(&path, LOCAL, "0.3.0").unwrap();
    install_confirmed(&path, LOCAL, "0.2.5", "0.3.0").unwrap();
    let listed = broker(&path)
        .invoke("extensions.list", json!({}))
        .await
        .unwrap();
    let history = &listed["plugins"][0]["history"];
    assert_eq!(history[0]["manifest"]["version"], "0.3.0");
    assert_eq!(history[0]["downgradeFrom"], Value::Null);
    assert_eq!(history[1]["manifest"]["version"], "0.2.0");
    assert_eq!(history[1]["downgradeFrom"], "0.2.5");
}

/// Both marks are the host's to compute now: planted in the file they are ignored, and a
/// save never writes them, which would make the file unreadable to earlier hosts.
#[test]
fn marks_are_neither_read_from_the_inventory_file_nor_written_to_it() {
    let (_dir, path) = inventory_file();
    install(&path, LOCAL, "0.2.0").unwrap();
    install(&path, LOCAL, "0.3.0").unwrap();
    let mut planted: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    planted["plugins"][0]["update"] =
        json!({"version": "9.0.0", "sha256": "ab", "prerelease": false});
    planted["plugins"][0]["history"][0]["downgradeFrom"] = json!("9.0.0");
    fs::write(&path, planted.to_string()).unwrap();
    let mut state = read(&path).unwrap();
    assert!(state.plugins[0].update.is_none());
    assert!(state.plugins[0].history[0].downgrade_from.is_none());

    cache_listing(&path, &[(LOCAL, "0.4.0", "^0.4")]);
    updates::report(&Apps::from(path.clone()).catalog, &mut state);
    assert!(state.plugins[0].update.is_some());
    assert!(state.plugins[0].history[0].downgrade_from.is_some());
    write(&path, &state).unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    assert!(
        !saved.contains("\"update\"") && !saved.contains("downgradeFrom"),
        "{saved}"
    );
}

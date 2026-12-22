//! Which installed apps the catalog has a newer version of, and what an older version goes
//! back from (#563). Nothing here installs: an update is an install the reader reviews.
use super::catalog::CatalogCache;
use super::*;
use semver::Version;

/// Whether `a` is older than `b`. By SemVer precedence, in which build metadata has none.
fn older(a: &Version, b: &Version) -> bool {
    a.cmp_precedence(b).is_lt()
}

/// The version of `id` nothing older installs over unconfirmed: the installed one, or the
/// highest this host has verified a signature for, which outlives removing the app.
pub(super) fn floor(state: &Inventory, id: &str) -> Option<Version> {
    let installed = state
        .plugins
        .iter()
        .find(|app| app.manifest.id == id)
        .map(|app| &app.manifest.version);
    installed
        .into_iter()
        .chain(state.highest_versions.get(id))
        .filter_map(|version| Version::parse(version).ok())
        .max_by(Version::cmp_precedence)
}

/// `floor`, when `version` is older than it.
pub(super) fn downgrade_from(floor: Option<&Version>, version: &str) -> Option<String> {
    let version = Version::parse(version).ok()?;
    floor
        .filter(|floor| older(&version, floor))
        .map(Version::to_string)
}

/// Refuses `manifest` when it is older than `floor`, unless the caller `confirmed` going
/// back from exactly that version: a confirmation given before a later one was installed
/// was for a smaller step.
pub(super) fn check(
    floor: Option<&Version>,
    manifest: &Manifest,
    confirmed: Option<&str>,
) -> Result<(), String> {
    match downgrade_from(floor, &manifest.version) {
        Some(from) if confirmed != Some(from.as_str()) => Err(format!(
            "{} {} is older than {from}, which this host already has or had, and may bring back security problems fixed since. To go back anyway, review it again and confirm the downgrade (downgradeFrom {from:?})",
            manifest.id, manifest.version
        )),
        _ => Ok(()),
    }
}

/// Raises each app's highest verified version to the installed one, where a publisher
/// signature verified on this read vouches for it. Never lowers one.
pub(super) fn record(state: &mut Inventory) {
    let signed: Vec<String> = state
        .plugins
        .iter()
        .filter(|app| app.signed_by.is_some())
        .map(|app| app.manifest.id.clone())
        .collect();
    for id in signed {
        if let Some(version) = floor(state, &id) {
            state.highest_versions.insert(id, version.to_string());
        }
    }
}

/// Raises each app's highest verified version to a kept one that is newer and whose own
/// signature still verifies: an app that went back to an older version before versions were
/// recorded holds the newer one only there. Verifies nothing already recorded.
pub(super) fn record_kept(state: &mut Inventory, trust: &TrustRoot) {
    for app in &state.plugins {
        for kept in &app.history {
            let Some(proof) = &kept.signature_proof else {
                continue;
            };
            let Ok(version) = Version::parse(&kept.manifest.version) else {
                continue;
            };
            let recorded = state.highest_versions.get(&app.manifest.id);
            let newer = recorded
                .and_then(|recorded| Version::parse(recorded).ok())
                .is_none_or(|recorded| older(&recorded, &version));
            if newer && verify_proof(proof, &kept.manifest, kept.package.as_deref(), trust).is_ok()
            {
                state
                    .highest_versions
                    .insert(app.manifest.id.clone(), version.to_string());
            }
        }
    }
}

/// Marks, for `extensions.list`, each app the cached catalog has a newer version of that
/// this host can install, and each kept version that would be a downgrade. Never fetches:
/// opening or refreshing the catalog does.
pub(super) fn report(catalog: &CatalogCache, state: &mut Inventory) {
    let releases = if state.plugins.is_empty() {
        Default::default()
    } else {
        catalog.installable()
    };
    let floors: Vec<_> = state
        .plugins
        .iter()
        .map(|app| floor(state, &app.manifest.id))
        .collect();
    for (app, floor) in state.plugins.iter_mut().zip(floors) {
        let installed = Version::parse(&app.manifest.version).ok();
        app.update = releases
            .get(&app.manifest.id)
            .filter(|release| {
                let version = Version::parse(&release.version).ok();
                installed
                    .zip(version)
                    .is_some_and(|(installed, version)| older(&installed, &version))
            })
            .cloned();
        for version in &mut app.history {
            version.downgrade_from = downgrade_from(floor.as_ref(), &version.manifest.version);
        }
    }
}

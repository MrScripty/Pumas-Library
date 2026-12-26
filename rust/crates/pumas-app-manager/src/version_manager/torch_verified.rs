//! Torch runtime combinations Pumas has verified, kept as evidence.
//!
//! A record says which Torch release, build, Python and optional extras worked
//! together, with which package versions, and when. Records name adapters
//! from before every install carried all general modalities: a `nunchaku`
//! record is the Nunchaku extra, and any other record (such as `flux2`) is a
//! general install whose recorded packages were verified. It does not constrain an
//! installation unless the user opts into its versions: packages are
//! otherwise resolved when the user installs. "Verified" is a version match:
//! a selection matches a record only when its resolved packages include every
//! recorded package at the recorded version. It is not a hash or provenance
//! claim; install integrity comes from the per-install hash lock.

use super::TorchArtifact;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::LazyLock;

/// One verified combination, in the install dialog's selection terms.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorchVerifiedRuntime {
    /// Release tag, such as `v2.9.1`.
    pub tag: String,
    pub build: String,
    /// Managed Python choice, such as `python3.12`.
    pub python: String,
    pub adapters: Vec<String>,
    /// Optional extras the record verified, derived from `adapters`.
    pub extras: Vec<String>,
    /// ISO date of the verification.
    pub verified_on: String,
    /// What the verification exercised.
    pub scope: String,
    /// Source commit the verification ran against.
    pub source_commit: String,
    /// Direct package versions present when it was verified.
    pub packages: Vec<TorchVerifiedPackage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TorchVerifiedPackage {
    pub name: String,
    pub version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordFile {
    schema_version: u32,
    records: Vec<Record>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    torch: String,
    build: String,
    python: String,
    platform: String,
    adapters: Vec<String>,
    verified_on: String,
    source_commit: String,
    scope: String,
    packages: BTreeMap<String, String>,
}

const HOST_PLATFORM: &str = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    "linux-x86_64"
} else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
    "windows-x86_64"
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "macos-arm64"
} else {
    "unsupported"
};

#[cfg(not(test))]
const SOURCE: &str = include_str!("../../../../../torch-server/runtime/verified-runtimes.json");
/// Records that Pumas offered once, so tests do not depend on the current ones.
#[cfg(test)]
const SOURCE: &str = include_str!("torch_verified_sample.json");

static RECORDS: LazyLock<Vec<TorchVerifiedRuntime>> = LazyLock::new(|| {
    parse(SOURCE, HOST_PLATFORM).expect("source-controlled verified Torch runtime records")
});

fn parse(source: &str, platform: &str) -> Result<Vec<TorchVerifiedRuntime>, String> {
    let file: RecordFile = serde_json::from_str(source).map_err(|error| error.to_string())?;
    if file.schema_version != 1 {
        return Err(format!(
            "unsupported verified runtime schema {}",
            file.schema_version
        ));
    }
    Ok(file
        .records
        .into_iter()
        .filter(|record| record.platform == platform)
        .map(|record| TorchVerifiedRuntime {
            tag: format!("v{}", record.torch),
            build: record.build,
            python: format!("python{}", record.python),
            extras: record_extras(&record.adapters),
            adapters: record.adapters,
            verified_on: record.verified_on,
            scope: record.scope,
            source_commit: record.source_commit,
            packages: record
                .packages
                .into_iter()
                .map(|(name, version)| TorchVerifiedPackage { name, version })
                .collect(),
        })
        .collect())
}

/// The optional extras a record's legacy adapter names stand for.
fn record_extras(adapters: &[String]) -> Vec<String> {
    if adapters.iter().any(|adapter| adapter == "nunchaku") {
        vec!["nunchaku".to_owned()]
    } else {
        Vec::new()
    }
}

/// Verified combinations for this host's platform.
pub(crate) fn verified_torch_runtimes() -> Vec<TorchVerifiedRuntime> {
    RECORDS.clone()
}

/// The verified record for this exact selection, or `None` when no record
/// matches it. Opting into its versions pins every recorded package, so a
/// successful install is again a version match for this record.
pub(crate) fn verified_record(
    tag: &str,
    build: &str,
    python: &str,
    extras: &[String],
) -> Option<TorchVerifiedRuntime> {
    record_for(&RECORDS, tag, build, python, extras).cloned()
}

fn record_for<'a>(
    records: &'a [TorchVerifiedRuntime],
    tag: &str,
    build: &str,
    python: &str,
    extras: &[String],
) -> Option<&'a TorchVerifiedRuntime> {
    records.iter().find(|record| {
        record.tag == tag
            && record.build == build
            && record.python == python
            && record.extras == extras
    })
}

/// pip constraints (`name==version` lines) pinning a record's package versions.
pub(crate) fn pip_constraints(record: &TorchVerifiedRuntime) -> String {
    record
        .packages
        .iter()
        .map(|package| format!("{}=={}\n", package.name, package.version))
        .collect()
}

/// The verified record a resolved or installed runtime is a version match
/// for, if any. The selection matches the record, and every recorded package
/// is among the artifacts at the recorded version; a recorded package that is
/// absent fails the match.
pub(crate) fn matching_record(
    tag: &str,
    build: &str,
    python: &str,
    extras: &[String],
    artifacts: &[TorchArtifact],
) -> Option<TorchVerifiedRuntime> {
    matching(&RECORDS, tag, build, python, extras, artifacts).cloned()
}

fn matching<'a>(
    records: &'a [TorchVerifiedRuntime],
    tag: &str,
    build: &str,
    python: &str,
    extras: &[String],
    artifacts: &[TorchArtifact],
) -> Option<&'a TorchVerifiedRuntime> {
    let version_of = |name: &str| {
        artifacts
            .iter()
            .find(|artifact| artifact.name.eq_ignore_ascii_case(name))
            .map(|artifact| artifact.version.as_str())
    };
    version_of("torch")?;
    // Nothing makes a selection unique among records (a re-check may record
    // newer packages for it), so every record for the selection is a candidate.
    records.iter().find(|record| {
        record.tag == tag
            && record.build == build
            && record.python == python
            && record.extras == extras
            && record
                .packages
                .iter()
                .all(|package| version_of(&package.name) == Some(package.version.as_str()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact(name: &str, version: &str) -> TorchArtifact {
        TorchArtifact {
            name: name.into(),
            version: version.into(),
            url: format!("https://files.pythonhosted.org/packages/{name}.whl"),
            sha256: "a".repeat(64),
        }
    }

    #[test]
    fn the_offered_records_parse() {
        let offered = include_str!("../../../../../torch-server/runtime/verified-runtimes.json");
        for platform in ["linux-x86_64", "windows-x86_64", "macos-arm64"] {
            parse(offered, platform).unwrap();
        }
    }

    #[test]
    fn a_record_parses_for_its_platform() {
        let source = SOURCE;
        let linux = parse(source, "linux-x86_64").unwrap();
        assert_eq!(linux[0].tag, "v2.9.1");
        assert_eq!(linux[0].python, "python3.12");
        assert!(parse(source, "macos-arm64").unwrap().is_empty());
        assert!(parse(
            &source.replace("\"schema_version\": 1", "\"schema_version\": 2"),
            "linux-x86_64"
        )
        .is_err());
    }

    /// Every package a record names, at its recorded version, plus an
    /// unrecorded transitive dependency that a match ignores.
    fn installed_as_recorded(record: &TorchVerifiedRuntime) -> Vec<TorchArtifact> {
        record
            .packages
            .iter()
            .map(|package| artifact(&package.name, &package.version))
            .chain([artifact("filelock", "3.20.0")])
            .collect()
    }

    #[test]
    fn a_selection_is_verified_only_as_a_version_match_of_every_recorded_package() {
        let source = SOURCE;
        let records = parse(source, "linux-x86_64").unwrap();
        let record_with = |adapter: &str| {
            records
                .iter()
                .find(|record| record.adapters.iter().any(|recorded| recorded == adapter))
                .unwrap()
        };
        let flux2 = installed_as_recorded(record_with("flux2"));
        let nunchaku = installed_as_recorded(record_with("nunchaku"));
        let general: &[String] = &[];
        let with_nunchaku = &["nunchaku".to_owned()];
        let check = |tag, build, python, extras: &[String], artifacts: &[TorchArtifact]| {
            matching(&records, tag, build, python, extras, artifacts).is_some()
        };
        // A general install (no extras) is checked against the former Flux 2
        // record, whose image packages every install now carries.
        assert!(check("v2.9.1", "cu130", "python3.12", general, &flux2));
        // A match names the record it matched, which becomes the evidence.
        assert_eq!(
            matching(&records, "v2.9.1", "cu130", "python3.12", general, &flux2),
            Some(record_with("flux2"))
        );
        assert_eq!(
            matching(
                &records,
                "v2.9.1",
                "cu130",
                "python3.12",
                with_nunchaku,
                &nunchaku
            ),
            Some(record_with("nunchaku"))
        );
        assert!(check(
            "v2.9.1",
            "cu130",
            "python3.12",
            with_nunchaku,
            &nunchaku
        ));
        // A general install has no Nunchaku wheel, so it cannot match that record.
        assert!(!check(
            "v2.9.1",
            "cu130",
            "python3.12",
            with_nunchaku,
            &flux2
        ));
        assert!(!check("v2.9.1", "cpu", "python3.12", general, &flux2));
        assert!(!check("v2.9.1", "cu130", "python3.13", general, &flux2));
        assert!(!check("v2.10.0", "cu130", "python3.12", general, &flux2));

        let mut newer = flux2.clone();
        let pillow = newer.iter().position(|item| item.name == "pillow").unwrap();
        newer[pillow] = artifact("Pillow", "13.0.0");
        assert!(!check("v2.9.1", "cu130", "python3.12", general, &newer));

        // A later record for the same selection (a re-check with newer
        // packages) is a match too; the first record does not shadow it.
        let mut rechecked = record_with("flux2").clone();
        rechecked.verified_on = "2026-12-01".into();
        let pillow = rechecked
            .packages
            .iter()
            .position(|package| package.name.eq_ignore_ascii_case("pillow"))
            .unwrap();
        rechecked.packages[pillow].version = "13.0.0".into();
        let mut with_recheck = records.clone();
        with_recheck.push(rechecked.clone());
        assert_eq!(
            matching(
                &with_recheck,
                "v2.9.1",
                "cu130",
                "python3.12",
                general,
                &newer
            ),
            Some(&rechecked)
        );
        assert_eq!(
            matching(
                &with_recheck,
                "v2.9.1",
                "cu130",
                "python3.12",
                general,
                &flux2
            ),
            Some(record_with("flux2"))
        );

        // An absent recorded package fails the match.
        let mut missing = flux2.clone();
        missing.retain(|item| item.name != "diffusers");
        assert!(!check("v2.9.1", "cu130", "python3.12", general, &missing));
        assert_eq!(record_with("nunchaku").extras, vec!["nunchaku".to_owned()]);
        assert!(record_with("flux2").extras.is_empty());
    }

    #[test]
    fn verified_constraints_pin_exactly_the_matching_record() {
        let source = SOURCE;
        let records = parse(source, "linux-x86_64").unwrap();
        let nunchaku = &["nunchaku".to_owned()];
        let record = record_for(&records, "v2.9.1", "cu130", "python3.12", nunchaku).unwrap();
        assert_eq!(record.extras, nunchaku.to_vec());
        let constraints = pip_constraints(record);
        assert!(constraints.contains("torch==2.9.1+cu130\n"));
        assert!(constraints.contains("nunchaku==1.2.0+torch2.9\n"));
        let general = record_for(&records, "v2.9.1", "cu130", "python3.12", &[]).unwrap();
        assert!(!pip_constraints(general).contains("nunchaku"));
        assert!(record_for(&records, "v2.9.1", "auto", "python3.12", &[]).is_none());
        assert!(record_for(&records, "v2.9.1", "cu130", "python3.13", &[]).is_none());
    }
}

//! Upstream source locations and the content selected for the reference pack.

use std::collections::BTreeMap;

use crate::manifest::Source;

/// Return the supported sources without retrieval metadata.
#[must_use]
pub fn all() -> BTreeMap<String, Source> {
    [
        (
            "rust-style-guide",
            git(
                "https://github.com/rust-lang/rust.git",
                "main",
                &[
                    "src/doc/style-guide",
                    "COPYRIGHT",
                    "LICENSE-APACHE",
                    "LICENSE-MIT",
                ],
                "MIT OR Apache-2.0; see COPYRIGHT and license files",
            ),
        ),
        (
            "rust-api-guidelines",
            git(
                "https://github.com/rust-lang/api-guidelines.git",
                "master",
                &[],
                "MIT OR Apache-2.0",
            ),
        ),
        (
            "google-styleguide",
            git(
                "https://github.com/google/styleguide.git",
                "gh-pages",
                &[],
                concat!(
                    "Style guides: CC-BY-3.0; code samples and include/mdguide*.js: Apache-2.0; ",
                    "google-c-style.el: GPL-1.0-or-later OR Artistic (see file header); ",
                    "see README.md and file notices"
                ),
            ),
        ),
        // Keep one normative text for each specification. Superseded drafts
        // contradict the adopted versions, and the site sources carry package
        // manifests that raise dependency alerts in every project holding the pack.
        (
            "conventional-commits",
            git(
                "https://github.com/conventional-commits/conventionalcommits.org.git",
                "master",
                &["content/v1.0.0/index.md", "LICENSE"],
                "Repository LICENSE: MIT; published specification: CC-BY-3.0 (see site footer)",
            ),
        ),
        (
            "semver",
            git(
                "https://github.com/semver/semver.org.git",
                "gh-pages",
                &["spec/v2.0.0.md"],
                "CC-BY-3.0; see specification attribution",
            ),
        ),
        (
            "google-timeless-documentation",
            Source {
                kind: "web".into(),
                url: "https://developers.google.com/style/timeless-documentation".into(),
                license: "Text: CC-BY-4.0; code samples: Apache-2.0".into(),
                ..Source::default()
            },
        ),
    ]
    .map(|(id, source)| (id.to_owned(), source))
    .into()
}

/// Define a Git source; an empty `selection` keeps every tracked file.
fn git(url: &str, branch: &str, selection: &[&str], license: &str) -> Source {
    Source {
        kind: "git".into(),
        url: url.into(),
        branch: Some(branch.into()),
        selection: selection.iter().copied().map(String::from).collect(),
        license: license.into(),
        ..Source::default()
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    /// Files that dependency scanners read. Nothing installs them from a
    /// snapshot, yet they raise alerts in every repository that commits the pack.
    const PACKAGE_MANIFESTS: &[&str] = &[
        "Cargo.lock",
        "Cargo.toml",
        "Dockerfile",
        "Gemfile",
        "Gemfile.lock",
        "Pipfile",
        "Pipfile.lock",
        "composer.json",
        "composer.lock",
        "go.mod",
        "go.sum",
        "package-lock.json",
        "package.json",
        "pnpm-lock.yaml",
        "pom.xml",
        "pyproject.toml",
        "requirements.txt",
        "yarn.lock",
    ];

    #[test]
    fn snapshots_carry_no_package_manifests() -> Result<()> {
        let manifest = crate::manifest::read(crate::reference_root())?;
        assert!(!manifest.sources.is_empty());
        for (id, source) in manifest.sources {
            for path in source.files.keys() {
                let name = path.rsplit('/').next().unwrap_or(path);
                assert!(
                    !PACKAGE_MANIFESTS.contains(&name),
                    "{id} carries {path}; narrow its selection"
                );
            }
        }
        Ok(())
    }
}

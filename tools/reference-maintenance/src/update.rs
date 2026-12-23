//! Replace the packs installed in other projects with the committed pack.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::export::{self, PACK_NAME, Staged};
use crate::sync::{self, Differences};
use crate::{git, manifest};

/// Directories in an installed pack that hold only caches and build output.
const GENERATED: &[&str] = &[".cache", "target", "tools/reference-maintenance/target"];

/// The text that each project merges into its own instructions.
const TEMPLATE: &str = "templates/AGENTS.md";

/// Select reporting and overwrite behavior.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Report outdated and modified packs without replacing any.
    pub check: bool,
    /// Replace packs even if that discards local changes.
    pub force: bool,
}

/// The pack as one commit records it.
#[derive(Debug)]
struct Version {
    commit: String,
    /// The SHA-256 hash of each exported file, keyed by its path in the pack.
    files: BTreeMap<String, String>,
}

impl Version {
    fn label(&self) -> &str {
        self.commit.get(..12).unwrap_or(&self.commit)
    }
}

/// Every version of the pack that the reference repository has committed.
#[derive(Debug)]
struct History {
    latest: Version,
    /// The versions before `latest`, newest first.
    earlier: Vec<Version>,
}

impl History {
    fn read(root: &Path) -> Result<Self> {
        let prefix = git::output(Some(root), &["rev-parse", "--show-prefix"])
            .context("An update needs the Git history of the reference repository")?;
        ensure!(
            prefix.trim_ascii().is_empty(),
            "{} is a copied pack; update from the reference repository",
            root.display()
        );
        // Without its whole history, an old copy would look locally modified.
        let shallow = git::output(Some(root), &["rev-parse", "--is-shallow-repository"])?;
        ensure!(
            shallow.trim_ascii() != b"true",
            "The reference repository is a shallow clone; run git fetch --unshallow first"
        );
        let commits = String::from_utf8(git::output(Some(root), &["rev-list", "HEAD"])?)?;
        let mut digests = BTreeMap::new();
        let mut versions = commits.lines().map(|commit| {
            let mut files = git::tree_hashes(root, commit, &mut digests)?;
            files.retain(|name, _| export::includes(name));
            Ok(Version {
                commit: commit.to_owned(),
                files,
            })
        });
        let latest = versions
            .next()
            .context("The reference repository has no commits")??;
        let earlier = versions.collect::<Result<_>>()?;
        Ok(Self { latest, earlier })
    }

    /// Find the version with the fewest differences from `files`, preferring
    /// newer versions.
    fn closest(&self, files: &BTreeMap<String, String>) -> (&Version, Differences) {
        let mut closest = &self.latest;
        let mut differences = sync::compare(files, &closest.files);
        for version in &self.earlier {
            if differences.is_empty() {
                break;
            }
            let candidate = sync::compare(files, &version.files);
            if candidate.len() < differences.len() {
                (closest, differences) = (version, candidate);
            }
        }
        (closest, differences)
    }
}

/// Replace the pack in each project with the version committed at `HEAD`.
///
/// A pack that matches an earlier version exactly is outdated and gets replaced.
/// One that matches no version has local changes, which only `options.force`
/// discards. A project that fails does not stop the others.
///
/// # Errors
/// Returns an error if `root` is not a complete clone of the reference
/// repository, if its snapshots fail verification, or if any project's pack
/// could not be updated or, with `options.check`, is not current.
pub fn run(root: &Path, projects: &[PathBuf], options: Options) -> Result<()> {
    ensure!(
        !(options.check && options.force),
        "--check and --force cannot be combined"
    );
    let history = History::read(root)?;
    if !options.check {
        let verify = sync::Options {
            check: true,
            ..sync::Options::default()
        };
        sync::run(root, &[], verify)?;
    }
    let mut failures = 0_usize;
    for project in projects {
        if let Err(error) = update(root, project, &history, options) {
            failures += 1;
            eprintln!("{}: {error:#}", project.display());
        }
    }
    ensure!(
        failures == 0,
        "{failures} of {} reference packs {}",
        projects.len(),
        if options.check {
            "not current"
        } else {
            "not updated"
        }
    );
    Ok(())
}

fn update(root: &Path, project: &Path, history: &History, options: Options) -> Result<()> {
    let name = project.display();
    let (root, project) = export::resolve(root, project)?;
    let pack = project.join(PACK_NAME);
    ensure_replaceable(&pack)?;
    let latest = &history.latest;
    let mut change = format!("Replaced {name}: {}", latest.label());
    if !options.force {
        let installed = manifest::inventory_except(&pack, GENERATED)?;
        let (version, differences) = history.closest(&installed);
        ensure!(
            differences.is_empty(),
            "local changes detected since version {} ({}); \
             preserve them or use --force to replace",
            version.label(),
            differences.summary()
        );
        if version.commit == latest.commit {
            crate::report(format_args!("Current {name}: {}", latest.label()))?;
            return Ok(());
        }
        ensure!(
            !options.check,
            "outdated; matches version {}, and the latest is {}",
            version.label(),
            latest.label()
        );
        change = format!("Updated {name}: {} to {}", version.label(), latest.label());
    }

    let staged = export::stage(&root, &project)?;
    let uncommitted = sync::compare(&manifest::inventory(&staged.pack)?, &latest.files);
    ensure!(
        uncommitted.is_empty(),
        "the reference repository has uncommitted changes ({}); commit them first, \
         because a later update recognizes only committed versions",
        uncommitted.summary()
    );
    let template = fs::read(staged.pack.join(TEMPLATE)).ok();
    let template_changed = fs::read(pack.join(TEMPLATE)).ok() != template;
    replace(staged, &pack)?;

    crate::report(change)?;
    if template_changed {
        crate::report(format_args!(
            "Merge {PACK_NAME}/{TEMPLATE} into the project's AGENTS.md again; it changed."
        ))?;
    }
    let paths: Vec<_> = latest.files.keys().cloned().collect();
    export::warn_ignored(&export::ignored_files(&project, &paths));
    Ok(())
}

/// Require a pack that this tool may replace, whatever its content.
fn ensure_replaceable(pack: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(pack) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            bail!("no reference pack is installed; use export to add one")
        }
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot inspect {}", pack.display()));
        }
    };
    ensure!(
        metadata.is_dir(),
        "{} is a link or a file, not an installed pack",
        pack.display()
    );
    ensure!(
        fs::symlink_metadata(pack.join(".git")).is_err(),
        "{} is a Git checkout of its own; update it with Git",
        pack.display()
    );
    Ok(())
}

/// Put the staged pack in place of `pack`, or put `pack` back if that fails.
fn replace(staged: Staged, pack: &Path) -> Result<()> {
    let previous = staged.directory.path().join("previous");
    fs::rename(pack, &previous).with_context(|| format!("Cannot move {}", pack.display()))?;
    if let Err(error) = fs::rename(&staged.pack, pack) {
        if let Err(rollback) = fs::rename(&previous, pack) {
            bail!(
                "Cannot install the staged pack: {error}; cannot restore the previous pack: \
                 {rollback}; it is retained in {}",
                staged.directory.keep().display()
            );
        }
        return Err(error).context("Cannot install the staged pack; restored the previous one");
    }
    let leftover = staged.directory.path().to_path_buf();
    if let Err(error) = staged.directory.close() {
        eprintln!(
            "Warning: cannot remove the replaced pack at {}: {error}",
            leftover.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::export::tests::fixture_with_references;
    use crate::sync::tests::git;

    const FORCE: Options = Options {
        check: false,
        force: true,
    };
    const CHECK: Options = Options {
        check: true,
        force: false,
    };

    /// A reference repository whose first version is installed in a project.
    struct Fixture {
        temporary: TempDir,
        source: PathBuf,
        project: PathBuf,
    }

    impl Fixture {
        fn new() -> Result<Self> {
            let temporary = tempfile::tempdir()?;
            let source = fixture_with_references(temporary.path())?;
            fs::write(source.join("docs/policy.md"), "first version\n")?;
            fs::write(source.join("docs/retired.md"), "first version\n")?;
            fs::write(source.join(TEMPLATE), "template\n")?;
            // The exporter leaves these out, so they must not count as missing.
            fs::create_dir(source.join(".github"))?;
            fs::write(source.join(".github/checks.yml"), "workflow\n")?;
            fs::write(source.join("docs/.DS_Store"), "finder\n")?;
            fs::write(
                source.join("tools/reference-maintenance/src/legacy.py"),
                "legacy\n",
            )?;
            git(&source, &["init", "-q", "-b", "main"])?;
            git(&source, &["config", "user.email", "test@example.com"])?;
            git(&source, &["config", "user.name", "Reference tests"])?;
            let project = temporary.path().join("project");
            fs::create_dir(&project)?;
            fs::write(project.join("AGENTS.md"), "Project instructions\n")?;
            let fixture = Self {
                temporary,
                source,
                project,
            };
            fixture.commit()?;
            export::run(&fixture.source, &fixture.project)?;
            Ok(fixture)
        }

        fn commit(&self) -> Result<()> {
            git(&self.source, &["add", "-A", "-f"])?;
            git(&self.source, &["commit", "-q", "-m", "version"])
        }

        /// Commit a second version that edits, adds, and removes a policy.
        fn release(&self) -> Result<()> {
            fs::write(self.source.join("docs/policy.md"), "second version\n")?;
            fs::write(self.source.join("docs/added.md"), "second version\n")?;
            fs::remove_file(self.source.join("docs/retired.md"))?;
            self.commit()
        }

        fn pack(&self) -> PathBuf {
            self.project.join(PACK_NAME)
        }

        fn policy(&self) -> Result<String> {
            Ok(fs::read_to_string(self.pack().join("docs/policy.md"))?)
        }

        fn is_latest(&self) -> Result<bool> {
            let latest = History::read(&self.source)?.latest.files;
            Ok(manifest::inventory(&self.pack())? == latest)
        }

        fn update(&self, options: Options) -> Result<()> {
            let history = History::read(&self.source)?;
            update(&self.source, &self.project, &history, options)
        }

        fn failure(&self, options: Options) -> String {
            format!("{:#}", self.update(options).unwrap_err())
        }
    }

    #[test]
    fn replaces_an_earlier_version_and_nothing_else() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.update(CHECK)?;
        fixture.release()?;
        // Caches, build output, and desktop metadata are not local changes.
        for generated in [
            ".cache/upstreams/semver/HEAD",
            "tools/reference-maintenance/target/debug/tool",
            "docs/.DS_Store",
        ] {
            let path = fixture.pack().join(generated);
            fs::create_dir_all(path.parent().context("generated file has no parent")?)?;
            fs::write(path, "generated\n")?;
        }

        let error = fixture.failure(CHECK);
        assert!(error.contains("outdated"), "{error}");
        assert_eq!(fixture.policy()?, "first version\n");

        fixture.update(Options::default())?;

        assert!(fixture.is_latest()?);
        assert_eq!(fixture.policy()?, "second version\n");
        assert!(!fixture.pack().join("docs/retired.md").exists());
        assert_eq!(
            fs::read_to_string(fixture.project.join("AGENTS.md"))?,
            "Project instructions\n"
        );
        assert_eq!(fs::read_dir(&fixture.project)?.count(), 2);
        fixture.update(CHECK)?;
        Ok(())
    }

    #[test]
    fn keeps_local_changes_unless_forced() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.release()?;
        let pack = fixture.pack();
        fs::write(pack.join("docs/policy.md"), "project policy\n")?;
        fs::write(pack.join("notes.md"), "project notes\n")?;
        fs::remove_file(pack.join("LICENSE"))?;
        let before = manifest::inventory(&pack)?;

        for options in [Options::default(), CHECK] {
            let error = fixture.failure(options);
            for expected in ["local changes", "docs/policy.md", "notes.md", "LICENSE"] {
                assert!(error.contains(expected), "{error}");
            }
        }
        assert_eq!(manifest::inventory(&pack)?, before);

        fixture.update(FORCE)?;
        assert!(fixture.is_latest()?);
        Ok(())
    }

    #[test]
    fn installs_only_committed_versions() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.release()?;
        fs::write(fixture.source.join("docs/draft.md"), "draft\n")?;

        for options in [Options::default(), FORCE] {
            let error = fixture.failure(options);
            assert!(error.contains("uncommitted"), "{error}");
            assert!(error.contains("docs/draft.md"), "{error}");
        }
        assert_eq!(fixture.policy()?, "first version\n");
        assert_eq!(fs::read_dir(&fixture.project)?.count(), 2);
        Ok(())
    }

    #[test]
    fn rejects_missing_packs_and_separate_checkouts() -> Result<()> {
        let fixture = Fixture::new()?;
        fs::create_dir(fixture.pack().join(".git"))?;
        let error = fixture.failure(FORCE);
        assert!(error.contains("Git checkout"), "{error}");
        assert!(fixture.pack().join(".git").is_dir());

        fs::remove_dir_all(fixture.pack())?;
        let error = fixture.failure(FORCE);
        assert!(error.contains("use export"), "{error}");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_linked_pack() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.release()?;
        let shared = fixture.temporary.path().join("shared");
        fs::rename(fixture.pack(), &shared)?;
        std::os::unix::fs::symlink(&shared, fixture.pack())?;

        let error = fixture.failure(FORCE);

        assert!(error.contains("link"), "{error}");
        assert_eq!(fixture.policy()?, "first version\n");
        assert!(fs::symlink_metadata(fixture.pack())?.is_symlink());
        Ok(())
    }

    #[test]
    fn requires_a_complete_reference_repository() -> Result<()> {
        let fixture = Fixture::new()?;
        git(&fixture.project, &["init", "-q"])?;
        let error = format!("{:#}", History::read(&fixture.pack()).unwrap_err());
        assert!(error.contains("copied pack"), "{error}");

        let head = git::output(Some(&fixture.source), &["rev-parse", "HEAD"])?;
        fs::write(fixture.source.join(".git/shallow"), head)?;
        let error = format!("{:#}", History::read(&fixture.source).unwrap_err());
        assert!(error.contains("shallow"), "{error}");
        Ok(())
    }

    #[test]
    fn failed_replacement_restores_the_previous_pack() -> Result<()> {
        let fixture = Fixture::new()?;
        let before = manifest::inventory(&fixture.pack())?;
        let staged = export::stage(&fixture.source, &fixture.project)?;
        fs::remove_dir_all(&staged.pack)?;

        let error = format!("{:#}", replace(staged, &fixture.pack()).unwrap_err());

        assert!(error.contains("restored"), "{error}");
        assert_eq!(manifest::inventory(&fixture.pack())?, before);
        assert_eq!(fs::read_dir(&fixture.project)?.count(), 2);
        Ok(())
    }

    #[test]
    fn a_failing_project_does_not_stop_the_others() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.release()?;
        let empty = fixture.temporary.path().join("empty");
        fs::create_dir(&empty)?;
        let projects = [empty, fixture.project.clone()];

        let error = run(&fixture.source, &projects, Options::default()).unwrap_err();

        assert!(error.to_string().starts_with("1 of 2"), "{error}");
        assert!(fixture.is_latest()?);
        Ok(())
    }
}

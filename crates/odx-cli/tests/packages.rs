//! `odx lock` for git packages and the Odoo core source.

#![expect(clippy::unwrap_used, reason = "test helpers should fail loudly")]

use std::path::{Path, PathBuf};
use std::process::Command;

use odx_core::Exit;
use odx_core::fake::MapEnv;
use odx_core::system::OsFs;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "odx")
        .env("GIT_AUTHOR_EMAIL", "odx@example.com")
        .env("GIT_COMMITTER_NAME", "odx")
        .env("GIT_COMMITTER_EMAIL", "odx@example.com")
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn file_url(path: &Path) -> String {
    let text = path.display().to_string().replace('\\', "/");
    if text.starts_with('/') {
        format!("file://{text}")
    } else {
        format!("file:///{text}")
    }
}

struct Project {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    up: PathBuf,
    url: String,
    vault: PathBuf,
    env: MapEnv,
}

impl Project {
    /// An upstream with addons `pos_x` and `other` on 17.0 (tagged `v1`)
    /// and pull request 1 changing `pos_x`.
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        let up = tmp.path().join("up");
        for dir in [&root, &up.join("pos_x"), &up.join("other")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        git(&up, &["init", "--quiet", "--initial-branch=17.0"]);
        std::fs::write(up.join("pos_x").join("x.py"), "x").unwrap();
        std::fs::write(up.join("other").join("o.py"), "o").unwrap();
        git(&up, &["add", "-A"]);
        git(&up, &["commit", "--quiet", "-m", "base"]);
        git(&up, &["tag", "v1"]);
        let vault = tmp.path().join("vault.git");
        git(
            tmp.path(),
            &["init", "--quiet", "--bare", vault.to_str().unwrap()],
        );
        let env = MapEnv::default()
            .with(
                "ODX_CACHE_DIR",
                tmp.path().join("cache").display().to_string(),
            )
            .with("ODX_UV", if cfg!(windows) { "cmd" } else { "true" });
        let project = Self {
            url: file_url(&up),
            root,
            up,
            vault,
            env,
            _tmp: tmp,
        };
        project.push_pr("pr1");
        project
    }

    fn push_pr(&self, content: &str) -> String {
        git(&self.up, &["checkout", "--quiet", "--detach", "17.0"]);
        std::fs::write(self.up.join("pos_x").join("x.py"), content).unwrap();
        git(&self.up, &["commit", "--quiet", "-am", content]);
        let head = git(&self.up, &["rev-parse", "HEAD"]);
        git(&self.up, &["update-ref", "refs/pull/1/head", &head]);
        git(&self.up, &["checkout", "--quiet", "17.0"]);
        head
    }

    fn write(&self, mirror: bool, odoo: &str) {
        let url = &self.url;
        let base = git(&self.up, &["rev-parse", "17.0"]);
        let mirror = if mirror {
            format!(
                "[tool.odx.mirror]\nurl = \"{}\"\nref_style = \"tags\"\n",
                file_url(&self.vault)
            )
        } else {
            String::new()
        };
        let text = format!(
            r#"[project]
name = "client"
version = "1"

[project.optional-dependencies]
oca = [
  "odoo-addon-pos_x @ git+{url}@refs/pull/1/head#subdirectory=pos_x",
  "odoo-addon-norev @ git+{url}#subdirectory=other",
  "odoo-addon-branchy @ git+{url}@17.0#subdirectory=other",
  "odoo-addon-fixed @ git+{url}@{base}#subdirectory=other",
]

[tool.uv.sources]
{odoo}

[tool.odx]
odoo_version = "17.0"
{mirror}
[tool.odx.groups]
oca = "modules/oca"

[tool.odx.packages]
odoo-addon-other = {{ url = "{url}", tag = "v1", subdirectory = "other", group = "oca" }}
"#
        );
        std::fs::write(self.root.join("pyproject.toml"), text).unwrap();
    }

    fn run(&self, args: &[&str]) -> (Exit, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut command_line = vec!["odx"];
        command_line.extend_from_slice(args);
        let exit = odx_cli::run_with_env(
            command_line,
            &OsFs,
            &self.env,
            &self.root,
            &mut out,
            &mut err,
        );
        (
            exit,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.root.join(file)).unwrap()
    }
}

#[test]
fn packages_and_the_core_are_locked() {
    let project = Project::new();
    let base = git(&project.up, &["rev-parse", "17.0"]);
    let pr = git(&project.up, &["rev-parse", "refs/pull/1/head"]);
    project.write(
        false,
        &format!("odoo = {{ git = \"{}\", branch = \"17.0\" }}", project.url),
    );
    let before = project.read("pyproject.toml");
    let (exit, out, err) = project.run(&["lock"]);
    assert_eq!(exit, Exit::Success, "{err}");
    assert!(
        err.contains("odoo-addon-norev: a git direct reference needs a branch"),
        "{err}"
    );
    assert!(out.contains("locked odoo-addon-pos_x package at"), "{out}");
    assert!(out.contains("locked odoo core at"), "{out}");
    let lock = project.read("odx.lock");
    assert!(lock.contains("[packages.odoo-addon-pos_x]"), "{lock}");
    assert!(lock.contains(&format!("sha = \"{pr}\"")), "{lock}");
    assert!(lock.contains(&format!("rev = \"{base}\"")), "{lock}");
    assert!(lock.contains("source = { tag = \"v1\" }"), "{lock}");
    assert_eq!(
        project.read("pyproject.toml"),
        before,
        "nothing to point at without a vault"
    );
    let (_, out, _) = project.run(&["lock", "--bundle", "bundles"]);
    assert!(out.contains("bundled 2 commits of "), "{out}");

    // Pinned until --update.
    let moved = project.push_pr("pr2");
    let (_, out, _) = project.run(&["lock"]);
    assert_eq!(out, "");
    // Only what --update names moves.
    let (exit, _, err) = project.run(&["lock", "--update", "odoo,nope"]);
    assert_eq!(exit, Exit::Usage);
    assert!(
        err.contains("--update nope: no repository or package of that name"),
        "{err}"
    );
    let (exit, out, err) = project.run(&["lock", "--update", "odoo"]);
    assert_eq!((exit, out.as_str()), (Exit::Success, ""), "{err}");
    let (_, out, _) = project.run(&["lock", "--update", "Odoo_Addon.pos-x"]);
    assert!(out.contains("updated odoo-addon-pos_x package"), "{out}");
    assert!(project.read("odx.lock").contains(&moved));
}

#[test]
fn a_package_keeps_the_commit_uv_lock_resolved() {
    let project = Project::new();
    project.write(false, "");
    let base = git(&project.up, &["rev-parse", "17.0"]);
    // uv resolved the branch at `base`; it has moved on since.
    std::fs::write(project.up.join("other").join("o.py"), "o2").unwrap();
    git(&project.up, &["commit", "--quiet", "-am", "o2"]);
    let tip = git(&project.up, &["rev-parse", "17.0"]);
    let url = &project.url;
    std::fs::write(
        project.root.join("uv.lock"),
        format!(
            "version = 1\n\n\
             [[package]]\nname = \"odoo-addon-branchy\"\nversion = \"1\"\n\
             source = {{ git = \"{url}?subdirectory=other&branch=17.0#{base}\" }}\n\n\
             [[package]]\nname = \"odoo-addon-fixed\"\nversion = \"1\"\n\
             source = {{ git = \"https://elsewhere/other.git?subdirectory=other#{tip}\" }}\n\n\
             [[package]]\nname = \"odoo-addon-other\"\nversion = \"1\"\n\
             source = {{ git = \"{url}?subdirectory=other\" }}\n"
        ),
    )
    .unwrap();
    let (exit, _, err) = project.run(&["lock"]);
    assert_eq!(exit, Exit::Success, "{err}");
    let entry = |lock: &str| {
        lock.split("[packages.odoo-addon-branchy]")
            .nth(1)
            .and_then(|rest| rest.split("\n[").next())
            .unwrap_or_default()
            .to_owned()
    };
    let lock = project.read("odx.lock");
    assert!(entry(&lock).contains(&base), "{lock}");
    // --update follows the branch.
    let (exit, _, err) = project.run(&["lock", "--update"]);
    assert_eq!(exit, Exit::Success, "{err}");
    let lock = project.read("odx.lock");
    assert!(entry(&lock).contains(&tip), "{lock}");
}

#[test]
fn vaulted_packages_point_uv_at_the_vault() {
    let project = Project::new();
    project.write(true, "");
    let (exit, out, err) = project.run(&["lock"]);
    assert_eq!(exit, Exit::Success, "{err}");
    assert!(out.contains("vaulted odoo-addon-pos_x: 1 commits"), "{out}");
    assert!(
        out.contains("pointed packages at the vault in pyproject.toml"),
        "{out}"
    );
    let pr = git(&project.up, &["rev-parse", "refs/pull/1/head"]);
    let vault = file_url(&project.vault);
    let text = project.read("pyproject.toml");
    assert!(
        text.contains(&format!(
            "\"odoo-addon-pos_x @ git+{vault}@odx/{pr}#subdirectory=pos_x\""
        )),
        "{text}"
    );
    assert!(text.contains("odoo-addon-other = { git = "), "{text}");
    assert!(text.contains("  \"odoo-addon-other\""), "{text}");
    assert_eq!(
        git(
            &project.vault,
            &["rev-parse", &format!("refs/tags/odx/{pr}")]
        ),
        pr
    );

    // The rewritten reference still stands for pull request 1.
    let (exit, out, _) = project.run(&["lock"]);
    assert_eq!((exit, out.as_str()), (Exit::Success, ""));
    let lock = project.read("odx.lock");
    assert!(lock.contains("source = { pr = 1 }"), "{lock}");
    assert!(lock.contains("source = { branch = \"17.0\" }"), "{lock}");
    let moved = project.push_pr("pr2");
    let (_, out, _) = project.run(&["lock", "--update", "--no-uv"]);
    assert!(out.contains("updated odoo-addon-pos_x package"), "{out}");
    assert!(
        project
            .read("pyproject.toml")
            .contains(&format!("@odx/{moved}#"))
    );
}

#[test]
fn uv_is_found_by_its_name() {
    let mut project = Project::new();
    project.write(true, "");
    project.env = MapEnv::default().with(
        "ODX_CACHE_DIR",
        project
            .root
            .parent()
            .unwrap()
            .join("cache")
            .display()
            .to_string(),
    );
    // Whether uv is installed decides the outcome; either way it is asked.
    let (exit, _, err) = project.run(&["lock"]);
    assert!(
        exit == Exit::Success || err.contains("uv lock failed"),
        "{err}"
    );
}

#[test]
fn vaulting_and_rewriting_failures() {
    let project = Project::new();
    project.write(true, "");
    let text = project
        .read("pyproject.toml")
        .replace("[tool.uv.sources]\n", "[tool.uv]\nsources = \"none\"\n");
    std::fs::write(project.root.join("pyproject.toml"), &text).unwrap();
    let (exit, _, err) = project.run(&["lock"]);
    assert_eq!(exit, Exit::Failure);
    assert!(
        err.contains("odoo-addon-other: cannot point it at the vault"),
        "{err}"
    );

    std::fs::remove_file(project.root.join("odx.lock")).unwrap();
    std::fs::write(
        project.root.join("pyproject.toml"),
        text.replace(
            &file_url(&project.vault),
            "file:///nonexistent/odx/vault.git",
        ),
    )
    .unwrap();
    let (exit, _, err) = project.run(&["lock"]);
    assert_eq!(exit, Exit::Failure);
    assert!(err.contains("odoo-addon-pos_x: vaulting failed"), "{err}");

    // A pyproject.toml that cannot be written.
    std::fs::remove_file(project.root.join("odx.lock")).unwrap();
    project.write(true, "");
    let file = project.root.join("pyproject.toml");
    let mut permissions = std::fs::metadata(&file).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&file, permissions).unwrap();
    let (exit, _, err) = project.run(&["lock"]);
    assert_eq!(exit, Exit::Failure);
    assert!(err.contains("pyproject.toml"), "{err}");
}

#[test]
fn package_and_core_failures() {
    let mut project = Project::new();
    project.write(true, "");
    project.env = project.env.clone().with("ODX_UV", "odx-surely-missing-uv");
    let (exit, _, err) = project.run(&["lock"]);
    assert_eq!(exit, Exit::Failure);
    assert!(err.contains("odx-surely-missing-uv lock failed"), "{err}");
    project.env = project.env.clone().with("ODX_UV", "git");
    std::fs::remove_file(project.root.join("odx.lock")).unwrap();
    project.write(true, "");
    let (_, _, err) = project.run(&["lock"]);
    assert!(err.contains("git lock failed"), "{err}");
    let (_, _, err) = project.run(&["lock", "--update", "--no-uv"]);
    assert!(!err.contains("lock failed"), "{err}");

    for (odoo, expected) in [
        (
            format!("odoo = {{ git = \"{}\", branch = \"16.0\" }}", project.url),
            "has no 16.0",
        ),
        (
            "odoo = { git = \"file:///nonexistent/odx/ocb\", tag = \"x\" }".to_owned(),
            "odoo: git ls-remote failed",
        ),
    ] {
        let _ = std::fs::remove_file(project.root.join("odx.lock"));
        project.write(false, &odoo);
        let (exit, _, err) = project.run(&["lock"]);
        assert_eq!(exit, Exit::Failure, "{odoo}");
        assert!(err.contains(expected), "{err}");
    }
    // Offline, a branch or tag cannot be asked of the remote.
    let _ = std::fs::remove_file(project.root.join("odx.lock"));
    project.write(
        false,
        &format!("odoo = {{ git = \"{}\", tag = \"v1\" }}", project.url),
    );
    let (exit, _, err) = project.run(&["--offline", "lock"]);
    assert_eq!(exit, Exit::Failure);
    assert!(
        err.contains("v1 of file://") && err.ends_with("run without --offline\n"),
        "{err}"
    );
    let base = git(&project.up, &["rev-parse", "17.0"]);
    for odoo in [
        format!("odoo = {{ git = \"{}\", rev = \"{base}\" }}", project.url),
        format!("odoo = {{ git = \"{}\", tag = \"v1\" }}", project.url),
        format!("odoo = {{ git = \"{}\" }}", project.url),
    ] {
        project.write(false, &odoo);
        let (exit, _, err) = project.run(&["lock", "--update"]);
        assert_eq!(exit, Exit::Success, "{odoo}: {err}");
        assert!(
            project
                .read("odx.lock")
                .contains(&format!("rev = \"{base}\"")),
            "{odoo}"
        );
    }

    // A package whose ref does not exist, and an unreadable pyproject.
    std::fs::write(
        project.root.join("pyproject.toml"),
        project
            .read("pyproject.toml")
            .replace("tag = \"v1\"", "tag = \"v9\""),
    )
    .unwrap();
    let (exit, _, err) = project.run(&["lock", "--update"]);
    assert_eq!(exit, Exit::Failure);
    assert!(err.contains("odoo-addon-other: not resolved"), "{err}");
    assert!(err.contains("packages from "), "{err}");
}

#[test]
fn verify_checks_packages_and_uv_lock() {
    let project = Project::new();
    project.write(false, "");
    assert_eq!(project.run(&["lock"]).0, Exit::Success);
    let (exit, _, err) = project.run(&["verify"]);
    assert_eq!(exit, Exit::Failure);
    assert!(err.contains("uv.lock is missing"), "{err}");

    let lock = project.read("odx.lock");
    let sha_of = |dist: &str| {
        let start = lock.find(&format!("[packages.{dist}]")).unwrap();
        let line = lock[start..]
            .lines()
            .find(|l| l.starts_with("sha = "))
            .unwrap();
        line.trim_start_matches("sha = ")
            .trim_matches('"')
            .to_owned()
    };
    let uv_lock = |pos_x: &str| {
        use std::fmt::Write as _;
        let mut text = String::from("version = 1\n");
        // uv writes normalized names.
        for (name, dist) in [
            ("odoo-addon-pos-x", "odoo-addon-pos_x"),
            ("odoo-addon-branchy", "odoo-addon-branchy"),
            ("odoo-addon-fixed", "odoo-addon-fixed"),
            ("odoo-addon-other", "odoo-addon-other"),
        ] {
            let sha = if name == "odoo-addon-pos-x" {
                pos_x.to_owned()
            } else {
                sha_of(dist)
            };
            let _ = write!(
                text,
                "\n[[package]]\nname = \"{name}\"\nsource = {{ git = \"{}?subdirectory=x#{sha}\" }}\n",
                project.url
            );
        }
        // Entries that are not git packages, or are odd, are ignored.
        text.push_str(concat!(
            "\n[[package]]\nname = \"requests\"\nsource = { registry = \"https://pypi.org/simple\" }\n",
            "\n[[package]]\nversion = \"1\"\n",
            "\n[[package]]\nname = 1\n",
            "\n[[package]]\nname = \"no-source\"\n",
            "\n[[package]]\nname = \"odd-git\"\nsource = { git = 1 }\n",
            "\n[[package]]\nname = \"no-commit\"\nsource = { git = \"https://x/y.git\" }\n",
        ));
        text
    };
    let good = sha_of("odoo-addon-pos_x");
    std::fs::write(project.root.join("uv.lock"), uv_lock(&good)).unwrap();
    let (exit, out, err) = project.run(&["verify"]);
    assert_eq!(exit, Exit::Success, "{err}");
    assert!(out.starts_with("verified"), "{out}");

    std::fs::write(project.root.join("uv.lock"), uv_lock(&"0".repeat(40))).unwrap();
    let (_, _, err) = project.run(&["verify"]);
    assert!(
        err.contains("odoo-addon-pos_x: uv.lock has another commit"),
        "{err}"
    );
    std::fs::write(project.root.join("uv.lock"), "version = 1\n").unwrap();
    let (_, _, err) = project.run(&["verify"]);
    assert!(
        err.contains("odoo-addon-pos_x: not in uv.lock from git"),
        "{err}"
    );

    // Develop mode, a package changed in the configuration, one removed.
    let text = project.read("pyproject.toml").replace(
        "[tool.uv.sources]\n",
        "[tool.uv.sources]\nodoo-addon-other = { path = \"../other\", editable = true }\nunrelated = { path = \"../x\", editable = true }\n",
    );
    let text = text
        .replace("@refs/pull/1/head", "@17.0")
        .replace("  \"odoo-addon-fixed", "  \"#odoo-addon-fixed");
    std::fs::write(project.root.join("pyproject.toml"), text).unwrap();
    let (_, _, err) = project.run(&["verify"]);
    assert!(err.contains("odoo-addon-other: in develop mode"), "{err}");
    assert!(!err.contains("unrelated"), "{err}");
    assert!(
        err.contains("odoo-addon-pos_x: package not locked as configured"),
        "{err}"
    );
    assert!(
        err.contains("odoo-addon-fixed: package locked but no longer configured"),
        "{err}"
    );
}

/// With the real `uv`: the rewritten references resolve from the vault and
/// `odx verify` agrees with the uv.lock uv wrote. Needs `uv` on `PATH`; CI
/// runs it in the parity job.
#[test]
#[ignore = "needs uv; CI runs it with --ignored"]
fn real_uv_locks_the_vaulted_commits() {
    let mut project = Project::new();
    for (addon, dist) in [("pos_x", "odoo-addon-pos_x"), ("other", "odoo-addon-other")] {
        std::fs::write(
            project.up.join(addon).join("pyproject.toml"),
            format!("[project]\nname = \"{dist}\"\nversion = \"17.0.1.0.0\"\n\n[build-system]\nrequires = [\"hatchling\"]\nbuild-backend = \"hatchling.build\"\n\n[tool.hatch.build.targets.wheel]\ninclude = [\"*.py\"]\n"),
        )
        .unwrap();
    }
    git(&project.up, &["add", "-A"]);
    git(&project.up, &["commit", "--quiet", "-m", "packaging"]);
    git(&project.up, &["tag", "--force", "v1"]);
    project.push_pr("pr-packaged");
    project.write(true, "");
    // Only the packages uv can build: drop the test-only direct references.
    let text = project
        .read("pyproject.toml")
        .lines()
        .filter(|line| {
            !line.contains("norev") && !line.contains("branchy") && !line.contains("fixed")
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(project.root.join("pyproject.toml"), text + "\n").unwrap();
    project.env = MapEnv::default().with(
        "ODX_CACHE_DIR",
        project
            .root
            .parent()
            .unwrap()
            .join("cache")
            .display()
            .to_string(),
    );
    let (exit, _, err) = project.run(&["lock"]);
    assert_eq!(exit, Exit::Success, "{err}");
    let (exit, out, err) = project.run(&["verify"]);
    assert_eq!(exit, Exit::Success, "{out}{err}");
    // generic-wheels: the platform requirements are uv's export.
    let (exit, out, err) = project.run(&["vendor", "--requirements"]);
    assert_eq!(exit, Exit::Success, "{out}{err}");
    let requirements = project.read("dist/requirements.txt");
    assert!(
        requirements.contains("odoo-addon-pos-x @ git+"),
        "{requirements}"
    );
    let (exit, out, err) = project.run(&["verify", "--requirements"]);
    assert_eq!(exit, Exit::Success, "{out}{err}");
    // Wheels of the locked packages, with content-derived versions, twice
    // the same.
    let (exit, out, err) = project.run(&["build"]);
    assert_eq!(exit, Exit::Success, "{out}{err}");
    assert!(out.contains("+odx.pr1."), "{out}");
    let lock = project.read("odx.lock");
    assert!(lock.contains("[wheels.odoo-addon-pos-x]"), "{lock}");
    let (_, again, _) = project.run(&["build"]);
    assert_eq!(again, out);
    assert_eq!(project.read("odx.lock"), lock);
}

#[test]
fn develop_mode_round_trips() {
    let project = Project::new();
    project.write(true, "");
    let (exit, _, err) = project.run(&["lock", "--no-uv"]);
    assert_eq!(exit, Exit::Success, "{err}");
    let before = project.read("pyproject.toml");
    let pr = git(&project.up, &["rev-parse", "refs/pull/1/head"]);

    let (exit, out, err) = project.run(&["dev", "odoo-addon-pos_x", "--branch", "fix"]);
    assert_eq!((exit, err.as_str()), (Exit::Success, ""), "{out}");
    assert!(
        out.starts_with("cloned odoo-addon-pos-x into .src/odoo-addon-pos-x\n"),
        "{out}"
    );
    assert!(out.contains("odoo-addon-pos-x is on branch fix\n"), "{out}");
    assert!(
        out.contains("odoo-addon-pos-x now uses .src/odoo-addon-pos-x/pos_x (editable)"),
        "{out}"
    );
    let clone = project.root.join(".src/odoo-addon-pos-x");
    assert_eq!(git(&clone, &["rev-parse", "HEAD"]), pr);
    assert_eq!(git(&clone, &["branch", "--show-current"]), "fix");
    assert_eq!(git(&clone, &["remote", "get-url", "upstream"]), project.url);
    assert_eq!(
        git(&clone, &["remote", "get-url", "mirror"]),
        file_url(&project.vault)
    );
    let developing = project.read("pyproject.toml");
    assert!(
        developing.contains(
            "odoo-addon-pos-x = { path = \".src/odoo-addon-pos-x/pos_x\", editable = true }"
        ),
        "{developing}"
    );
    let (exit, _, err) = project.run(&["verify"]);
    assert_eq!(exit, Exit::Failure);
    assert!(err.contains("in develop mode"), "{err}");

    // Again, and on another branch: the clone is reused.
    let (_, out, _) = project.run(&["dev", "odoo-addon-pos_x"]);
    assert_eq!(
        out,
        "odoo-addon-pos-x already uses .src/odoo-addon-pos-x/pos_x (editable)\n"
    );
    let (_, out, _) = project.run(&["dev", "odoo-addon-pos_x", "--branch", "fix"]);
    assert!(
        out.starts_with("odoo-addon-pos-x is on branch fix\n"),
        "{out}"
    );
    let (exit, _, err) = project.run(&["dev", "odoo-addon-pos_x", "--branch", "bad..name"]);
    assert_eq!(exit, Exit::Failure);
    assert!(
        err.contains("cannot switch .src/odoo-addon-pos-x to bad..name"),
        "{err}"
    );

    let (exit, out, _) = project.run(&["dev", "--restore"]);
    assert_eq!(exit, Exit::Success);
    assert!(
        out.starts_with(
            "restored odoo-addon-pos-x; its clone stays in .src/odoo-addon-pos-x/pos_x\n"
        ),
        "{out}"
    );
    assert_eq!(project.read("pyproject.toml"), before);
    assert!(!project.root.join(".odx/develop.toml").exists());
    let (_, out, _) = project.run(&["dev", "--restore"]);
    assert_eq!(out, "no package is in develop mode\n");
    let (exit, _, err) = project.run(&["dev", "--restore", "odoo-addon-pos_x"]);
    assert_eq!(exit, Exit::Failure);
    assert!(
        err.contains("odoo-addon-pos_x is not in develop mode"),
        "{err}"
    );

    // Two packages, one restored at a time.
    project.run(&["dev", "odoo-addon-pos_x"]);
    project.run(&["dev", "odoo-addon-other"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Neither pyproject.toml nor the develop state can be written.
        let file = project.root.join("pyproject.toml");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
        let (exit, _, _) = project.run(&["dev", "--restore", "odoo-addon-other"]);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(exit, Exit::Failure);
        let state = project.root.join(".odx/develop.toml");
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o444)).unwrap();
        let (exit, _, _) = project.run(&["dev", "--restore", "odoo-addon-other"]);
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(exit, Exit::Failure);
        project.run(&["dev", "odoo-addon-other"]);
    }
    let (_, out, _) = project.run(&["dev", "--restore", "odoo-addon-other"]);
    assert!(out.starts_with("restored odoo-addon-other"), "{out}");
    assert!(
        project
            .read(".odx/develop.toml")
            .contains("odoo-addon-pos-x")
    );
    project.run(&["dev", "--restore"]);
    assert_eq!(project.read("pyproject.toml"), before);
}

#[test]
fn develop_mode_failures() {
    let project = Project::new();
    project.write(false, "");
    let (exit, _, err) = project.run(&["dev", "odoo-addon-pos_x"]);
    assert_eq!(exit, Exit::Failure);
    assert!(
        err.contains("odoo-addon-pos_x is not a locked package"),
        "{err}"
    );
    project.run(&["lock", "--no-uv"]);
    let pyproject = project.read("pyproject.toml");
    // A develop directory of its own, no mirror to add.
    std::fs::write(
        project.root.join("pyproject.toml"),
        format!("{pyproject}\n[tool.odx.dev]\ndev_dir = \"src\"\n"),
    )
    .unwrap();
    let (exit, out, err) = project.run(&["dev", "odoo-addon-pos_x"]);
    assert_eq!((exit, err.as_str()), (Exit::Success, ""), "{out}");
    assert!(out.contains("now uses src/odoo-addon-pos-x/pos_x"), "{out}");
    project.run(&["dev", "--restore"]);
    std::fs::write(project.root.join("blocked"), "").unwrap();
    std::fs::write(
        project.root.join("pyproject.toml"),
        format!("{pyproject}\n[tool.odx.dev]\ndev_dir = \"blocked/src\"\n"),
    )
    .unwrap();
    let (exit, _, err) = project.run(&["dev", "odoo-addon-pos_x"]);
    assert_eq!(exit, Exit::Failure);
    assert!(err.contains("blocked"), "{err}");
    std::fs::write(project.root.join("pyproject.toml"), &pyproject).unwrap();
    // The develop state cannot be written: pyproject.toml stays as it is.
    let _ = std::fs::remove_dir_all(project.root.join(".odx"));
    std::fs::write(project.root.join(".odx"), "").unwrap();
    let (exit, _, err) = project.run(&["dev", "odoo-addon-pos_x"]);
    assert_eq!(exit, Exit::Failure);
    assert!(err.contains(".odx/develop.toml"), "{err}");
    assert_eq!(project.read("pyproject.toml"), pyproject);
    std::fs::remove_file(project.root.join(".odx")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = project.root.join("pyproject.toml");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
        let (exit, _, err) = project.run(&["dev", "odoo-addon-pos_x"]);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(exit, Exit::Failure);
        assert!(err.contains("pyproject.toml"), "{err}");
        project.run(&["dev", "--restore"]);
    }
    // The cache is gone: nothing to clone from.
    let _ = std::fs::remove_dir_all(project.root.join(".src"));
    std::fs::remove_dir_all(project.root.parent().unwrap().join("cache")).unwrap();
    let (exit, _, err) = project.run(&["dev", "odoo-addon-pos_x"]);
    assert_eq!(exit, Exit::Failure);
    assert!(err.contains("cannot clone"), "{err}");
    std::fs::write(project.root.join(".odx/develop.toml"), "nonsense = 1").unwrap_or_else(|_| {
        std::fs::create_dir_all(project.root.join(".odx")).unwrap();
        std::fs::write(project.root.join(".odx/develop.toml"), "nonsense = 1").unwrap();
    });
    let (exit, _, err) = project.run(&["dev", "--restore"]);
    assert_eq!(exit, Exit::Usage);
    assert!(err.contains(".odx/develop.toml"), "{err}");
    let (exit, _, _) = project.run(&["dev", "odoo-addon-pos_x"]);
    assert_eq!(exit, Exit::Usage);
}

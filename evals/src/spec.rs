//! How to build and test one repository inside the eval container.

use serde::{Deserialize, Serialize};

use crate::testlog::LogParserKind;

/// Build and test settings for one repository.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvSpec {
    pub repo: String,
    pub language: Language,
    /// Image the eval image starts from (the toolchain), e.g. `rust:1.92-trixie`.
    pub toolchain_image: String,
    /// Extra Debian packages the build needs.
    #[serde(default)]
    pub system_packages: Vec<String>,
    /// Commands run while the task image is built, with network on (e.g. `cargo fetch`).
    #[serde(default)]
    pub setup: Vec<String>,
    /// Test command; `{scope}` is replaced by the task's test scope (e.g. `-p crate_a -p crate_b`).
    pub test_cmd: String,
    /// Compile-only command run before the tests; same `{scope}` placeholder.
    pub build_cmd: String,
    /// Globs of test files.
    pub test_paths: Vec<String>,
    pub log_parser: LogParserKind,
    /// Wall-clock limit for one test run.
    pub timeout_secs: u64,
    /// Memory limit of each container that builds the repo (gate, agent, grader), in MiB. A big
    /// workspace needs more than the default: linking two of its test binaries at once can take
    /// 10 GiB or more, and a linker killed for memory reads as code that does not compile. On
    /// Kubernetes the pod also requests this much, so raise it only for the repos that need it.
    #[serde(default = "default_memory_mib")]
    pub memory_mib: u32,
    /// Where the repository is checked out on this machine (images are built from it).
    #[serde(default)]
    pub local_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Rust,
    Python,
    #[serde(alias = "js", alias = "ts", alias = "javascript", alias = "typescript")]
    Node,
    Go,
}

/// Default Rust toolchain image when the repo pins none. Debian 13 (trixie), not 12: prebuilt
/// native libraries that crates download at build time (ONNX Runtime via `ort-sys`, for one)
/// need glibc 2.38+ and GCC 14's C++ runtime.
pub const DEFAULT_RUST_IMAGE: &str = "rust:1-trixie";
pub const DEFAULT_PYTHON_IMAGE: &str = "python:3.12-slim";
pub const DEFAULT_NODE_IMAGE: &str = "node:22-bookworm-slim";
pub const DEFAULT_GO_IMAGE: &str = "golang:1-trixie";

/// Proposes a spec from the files at the repo root; `toolchain` is the content of the
/// language's manifest or version pin (`rust-toolchain.toml`, `package.json`, `go.mod`, or
/// `.python-version`) when present. `None` for unsupported repos.
pub fn propose(repo: &str, root_files: &[String], toolchain: Option<&str>) -> Option<EnvSpec> {
    let has = |name: &str| root_files.iter().any(|f| f == name);
    if has("Cargo.toml") {
        return Some(propose_rust(repo, toolchain));
    }
    if has("go.mod") {
        return Some(propose_go(repo, toolchain));
    }
    if has("package.json") {
        return Some(propose_node(repo, toolchain));
    }
    if has("pyproject.toml") || has("setup.py") || has("setup.cfg") || has("requirements.txt") {
        return Some(propose_python(repo, toolchain));
    }
    None
}

fn propose_rust(repo: &str, toolchain: Option<&str>) -> EnvSpec {
    let image = toolchain
        .and_then(rust_channel)
        .map(|v| format!("rust:{v}-trixie"))
        .unwrap_or_else(|| DEFAULT_RUST_IMAGE.to_string());
    EnvSpec {
        repo: repo.to_string(),
        language: Language::Rust,
        toolchain_image: image,
        // `libprotobuf-dev` ships protobuf's well-known types (`google/protobuf/*.proto`), which
        // build scripts compiling `.proto` files import (`lance-encoding`, for one).
        system_packages: vec![
            "pkg-config".into(),
            "libssl-dev".into(),
            "protobuf-compiler".into(),
            "libprotobuf-dev".into(),
        ],
        setup: vec!["cargo fetch".into()],
        build_cmd: "cargo test {scope} --no-run".into(),
        test_cmd: "cargo test {scope} --no-fail-fast".into(),
        test_paths: vec![
            "**/tests/**".into(),
            "**/*_test.rs".into(),
            "**/*_tests.rs".into(),
            "**/tests.rs".into(),
        ],
        log_parser: LogParserKind::Cargo,
        timeout_secs: 1800,
        memory_mib: DEFAULT_MEMORY_MIB,
        local_path: None,
    }
}

fn propose_python(repo: &str, toolchain: Option<&str>) -> EnvSpec {
    let image = toolchain
        .and_then(python_version)
        .map(|v| format!("python:{v}-slim"))
        .unwrap_or_else(|| DEFAULT_PYTHON_IMAGE.to_string());
    EnvSpec {
        repo: repo.to_string(),
        language: Language::Python,
        toolchain_image: image,
        system_packages: Vec::new(),
        setup: vec![
            "pip install --no-cache-dir pytest && \
             if [ -f pyproject.toml ] || [ -f setup.py ]; then \
               pip install --no-cache-dir -e '.[test,dev]' 2>/dev/null || pip install --no-cache-dir -e .; \
             fi && \
             for req in requirements.txt requirements-dev.txt requirements-test.txt requirements/tests.txt; do \
               if [ -f \"$req\" ]; then pip install --no-cache-dir -r \"$req\"; fi; \
             done"
                .into(),
        ],
        build_cmd: "pytest --collect-only -q {scope}".into(),
        test_cmd: "pytest -v -rA {scope}".into(),
        test_paths: vec![
            "**/test_*.py".into(),
            "**/*_test.py".into(),
            "**/tests/**".into(),
        ],
        log_parser: LogParserKind::Pytest,
        timeout_secs: 1800,
        memory_mib: DEFAULT_MEMORY_MIB,
        local_path: None,
    }
}

fn propose_node(repo: &str, package_json: Option<&str>) -> EnvSpec {
    let uses_vitest = package_json.is_some_and(|json| json.contains("\"vitest\""));
    let (test_cmd, log_parser) = if uses_vitest {
        (
            "npx vitest run --reporter=verbose {scope}",
            LogParserKind::Vitest,
        )
    } else {
        ("npx jest --verbose {scope}", LogParserKind::Jest)
    };
    EnvSpec {
        repo: repo.to_string(),
        language: Language::Node,
        toolchain_image: DEFAULT_NODE_IMAGE.to_string(),
        system_packages: Vec::new(),
        setup: vec!["if [ -f package-lock.json ]; then npm ci; else npm install; fi".into()],
        build_cmd: "true".into(),
        test_cmd: test_cmd.into(),
        test_paths: vec![
            "**/*.test.js".into(),
            "**/*.test.ts".into(),
            "**/*.test.jsx".into(),
            "**/*.test.tsx".into(),
            "**/*.spec.js".into(),
            "**/*.spec.ts".into(),
            "**/*.spec.jsx".into(),
            "**/*.spec.tsx".into(),
            "**/__tests__/**".into(),
        ],
        log_parser,
        timeout_secs: 1800,
        memory_mib: DEFAULT_MEMORY_MIB,
        local_path: None,
    }
}

fn propose_go(repo: &str, go_mod: Option<&str>) -> EnvSpec {
    let image = go_mod
        .and_then(go_version)
        .map(|v| format!("golang:{v}-trixie"))
        .unwrap_or_else(|| DEFAULT_GO_IMAGE.to_string());
    EnvSpec {
        repo: repo.to_string(),
        language: Language::Go,
        toolchain_image: image,
        system_packages: Vec::new(),
        setup: vec!["go mod download".into()],
        build_cmd: "go test -run=^$ {scope}".into(),
        test_cmd: "go test -v -count=1 {scope}".into(),
        test_paths: vec!["**/*_test.go".into()],
        log_parser: LogParserKind::Go,
        timeout_secs: 1800,
        memory_mib: DEFAULT_MEMORY_MIB,
        local_path: None,
    }
}

/// The pinned version from `.python-version` (e.g. `3.12` or `3.12.1`).
pub fn python_version(text: &str) -> Option<String> {
    let value = text.lines().next()?.trim();
    let major_minor: Vec<&str> = value.split('.').take(2).collect();
    if major_minor.len() == 2
        && major_minor
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
    {
        Some(format!("{}.{}", major_minor[0], major_minor[1]))
    } else {
        None
    }
}

/// The `go 1.xx` directive from `go.mod`.
pub fn go_version(text: &str) -> Option<String> {
    let version = text
        .lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("go "))?
        .trim();
    let parts: Vec<&str> = version.split('.').take(2).collect();
    if parts.len() == 2
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
    {
        Some(format!("{}.{}", parts[0], parts[1]))
    } else {
        None
    }
}

/// Test scope for non-Rust repositories.
///
/// Runs the repository's full test suite (`./...` for Go, unscoped for Python/Node) so
/// `Pristine` never fails when a task introduces a new test file and `PASS_TO_PASS` catches
/// regressions across the rest of the codebase.
pub fn non_rust_test_scope(language: Language, _test_files: &[String]) -> Vec<String> {
    match language {
        Language::Rust | Language::Python | Language::Node => Vec::new(),
        Language::Go => vec!["./...".to_string()],
    }
}

/// A build container's memory limit unless the spec says otherwise.
pub const DEFAULT_MEMORY_MIB: u32 = 6144;

fn default_memory_mib() -> u32 {
    DEFAULT_MEMORY_MIB
}

/// The pinned version from `rust-toolchain(.toml)`: `channel = "1.92"` or a bare `1.92.0`.
/// Named channels (`stable`, `nightly-…`) give `None`.
pub fn rust_channel(text: &str) -> Option<String> {
    let value = text
        .lines()
        .map(str::trim)
        .find_map(|l| {
            l.strip_prefix("channel")
                .map(|r| r.trim_start_matches([' ', '=']))
        })
        .unwrap_or_else(|| text.trim())
        .trim_matches(['"', '\'', ' ']);
    value
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit())
        .then(|| value.to_string())
}

/// Fills `{scope}` in a command.
pub fn with_scope(cmd: &str, scope: &[String]) -> String {
    cmd.replace("{scope}", &scope.join(" ")).trim().to_string()
}

/// Cargo test scope for a set of package names: `-p a -p b`, or `--workspace` when empty.
pub fn cargo_scope(packages: &[String]) -> Vec<String> {
    if packages.is_empty() {
        return vec!["--workspace".into()];
    }
    packages.iter().map(|p| format!("-p {p}")).collect()
}

/// A file a task's fix or tests change, with the Cargo package that owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedFile {
    /// The file, from the repo root.
    pub path: String,
    /// The owning package's name.
    pub package: String,
    /// The owning package's `Cargo.toml`, from the repo root.
    pub manifest: String,
    /// Whether the change is in the task's tests (the test patch) rather than its fix.
    pub in_tests: bool,
}

/// The Cargo test scope of a task: the packages its fix and tests change ([`cargo_scope`]), or,
/// when they are one package and every test file is one of its integration tests
/// (`tests/<name>.rs` or `tests/<name>/main.rs`), just those test targets. A package's
/// integration tests are each a binary linking the whole package, so building all of them for a
/// task that changes one can outgrow the image builder; SWE-bench runs only the tests a task
/// names, too. `None` when no package owns any of the files: the task's tests would then be the
/// whole workspace's, which proves nothing about the task and can outgrow any builder.
pub fn task_test_scope(files: &[OwnedFile]) -> Option<Vec<String>> {
    let mut packages: Vec<String> = files.iter().map(|f| f.package.clone()).collect();
    packages.sort();
    packages.dedup();
    if packages.is_empty() {
        return None;
    }
    if let [package] = packages.as_slice() {
        let targets: Option<Vec<String>> = files
            .iter()
            .filter(|f| f.in_tests)
            .map(integration_test_target)
            .collect();
        if let Some(mut targets) = targets.filter(|t| !t.is_empty()) {
            targets.sort();
            targets.dedup();
            let mut scope = vec![format!("-p {package}")];
            scope.extend(targets.iter().map(|t| format!("--test {t}")));
            return Some(scope);
        }
    }
    Some(cargo_scope(&packages))
}

/// The integration test target `file` is, when it is one: `tests/<name>.rs` or
/// `tests/<name>/main.rs` under its package's folder. A shared helper (`tests/common/mod.rs`)
/// or an inline test module is none.
fn integration_test_target(file: &OwnedFile) -> Option<String> {
    let dir = file
        .manifest
        .strip_suffix("Cargo.toml")?
        .trim_end_matches('/');
    let rel = if dir.is_empty() {
        file.path.as_str()
    } else {
        file.path.strip_prefix(dir)?.strip_prefix('/')?
    };
    let rest = rel.strip_prefix("tests/")?;
    let name = match rest.split('/').collect::<Vec<_>>().as_slice() {
        [file] => file.strip_suffix(".rs")?,
        [name, "main.rs"] => name,
        _ => return None,
    };
    (!name.is_empty()).then(|| name.to_string())
}

/// The `Cargo.toml` paths that may own `path`, nearest first: each folder above it up to the
/// repo root. The first one that exists names the file's package.
pub fn manifests_above(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut dir = std::path::Path::new(path).parent();
    while let Some(d) = dir {
        out.push(if d.as_os_str().is_empty() {
            "Cargo.toml".to_string()
        } else {
            format!("{}/Cargo.toml", d.display())
        });
        dir = d.parent();
    }
    out
}

/// Exit codes of [`eval_script`] that are not the test command's own.
pub const EXIT_MODEL_PATCH: i32 = 10;
pub const EXIT_TEST_PATCH: i32 = 11;
pub const EXIT_BUILD: i32 = 12;

/// The grading script run in a fresh container. It applies `/eval/model.patch` (when present),
/// then `/eval/test.patch`, compiles, and runs the tests. SWE-bench keeps the same script per
/// row as `eval_script`.
pub fn eval_script(spec: &EnvSpec, scope: &[String]) -> String {
    format!(
        "#!/bin/bash\nset -uo pipefail\ncd /testbed\n\
         if [ -s /eval/model.patch ]; then git apply --whitespace=nowarn /eval/model.patch || exit {EXIT_MODEL_PATCH}; fi\n\
         if [ -s /eval/test.patch ]; then git apply --whitespace=nowarn /eval/test.patch || exit {EXIT_TEST_PATCH}; fi\n\
         {build} || exit {EXIT_BUILD}\n\
         {test}\n",
        build = with_scope(&spec.build_cmd, scope),
        test = with_scope(&spec.test_cmd, scope),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(path: &str, package: &str, manifest: &str, in_tests: bool) -> OwnedFile {
        OwnedFile {
            path: path.into(),
            package: package.into(),
            manifest: manifest.into(),
            in_tests,
        }
    }

    #[test]
    fn a_task_tested_by_integration_tests_builds_only_those() {
        let server = "oss/server/Cargo.toml";
        let files = [
            owned("oss/server/src/pricing.rs", "nasiko-server", server, false),
            owned(
                "oss/server/tests/pricing_sync.rs",
                "nasiko-server",
                server,
                true,
            ),
            owned(
                "oss/server/tests/budgets/main.rs",
                "nasiko-server",
                server,
                true,
            ),
        ];
        assert_eq!(
            task_test_scope(&files).unwrap(),
            ["-p nasiko-server", "--test budgets", "--test pricing_sync"]
        );
    }

    #[test]
    fn inline_tests_shared_helpers_and_several_packages_keep_the_package_scope() {
        let server = "oss/server/Cargo.toml";
        let inline = [owned("oss/server/src/a.rs", "nasiko-server", server, true)];
        assert_eq!(task_test_scope(&inline).unwrap(), ["-p nasiko-server"]);
        let helper = [owned(
            "oss/server/tests/common/mod.rs",
            "nasiko-server",
            server,
            true,
        )];
        assert_eq!(task_test_scope(&helper).unwrap(), ["-p nasiko-server"]);
        let two = [
            owned("oss/server/tests/a.rs", "nasiko-server", server, true),
            owned("oss/cli/src/b.rs", "nasiko", "oss/cli/Cargo.toml", false),
        ];
        assert_eq!(
            task_test_scope(&two).unwrap(),
            ["-p nasiko", "-p nasiko-server"]
        );
        let root = [owned("tests/smoke.rs", "app", "Cargo.toml", true)];
        assert_eq!(task_test_scope(&root).unwrap(), ["-p app", "--test smoke"]);
    }

    #[test]
    fn a_task_no_package_owns_has_no_scope_not_the_whole_workspace() {
        assert_eq!(task_test_scope(&[]), None);
    }

    #[test]
    fn manifests_are_listed_nearest_first() {
        assert_eq!(
            manifests_above("oss/x/src/lib.rs"),
            vec![
                "oss/x/src/Cargo.toml",
                "oss/x/Cargo.toml",
                "oss/Cargo.toml",
                "Cargo.toml"
            ]
        );
        assert_eq!(manifests_above("lib.rs"), vec!["Cargo.toml"]);
    }

    #[test]
    fn reads_pinned_channels_only() {
        assert_eq!(
            rust_channel("[toolchain]\nchannel = \"1.92\"\n").as_deref(),
            Some("1.92")
        );
        assert_eq!(rust_channel("1.90.0\n").as_deref(), Some("1.90.0"));
        assert_eq!(rust_channel("[toolchain]\nchannel = \"stable\"\n"), None);
    }

    #[test]
    fn proposes_rust_for_cargo_repos() {
        let spec =
            propose("o/r", &["Cargo.toml".into()], Some("channel = \"1.92\"")).expect("rust");
        assert_eq!(spec.language, Language::Rust);
        assert_eq!(spec.toolchain_image, "rust:1.92-trixie");
        assert!(propose("o/r", &["README.md".into()], None).is_none());
    }

    #[test]
    fn proposes_python_node_and_go_specs() {
        let py = propose("o/py", &["pyproject.toml".into()], Some("3.11.4\n")).expect("python");
        assert_eq!(py.language, Language::Python);
        assert_eq!(py.toolchain_image, "python:3.11-slim");
        assert_eq!(py.log_parser, LogParserKind::Pytest);
        assert_eq!(py.test_cmd, "pytest -v -rA {scope}");

        let jest = propose(
            "o/js",
            &["package.json".into()],
            Some(r#"{"devDependencies":{"jest":"^29.0.0"}}"#),
        )
        .expect("jest");
        assert_eq!(jest.language, Language::Node);
        assert_eq!(jest.log_parser, LogParserKind::Jest);
        assert_eq!(jest.test_cmd, "npx jest --verbose {scope}");

        let vitest = propose(
            "o/ts",
            &["package.json".into()],
            Some(r#"{"devDependencies":{"vitest":"^2.0.0"}}"#),
        )
        .expect("vitest");
        assert_eq!(vitest.language, Language::Node);
        assert_eq!(vitest.log_parser, LogParserKind::Vitest);
        assert_eq!(vitest.test_cmd, "npx vitest run --reporter=verbose {scope}");

        let go = propose(
            "o/go",
            &["go.mod".into()],
            Some("module o/go\n\ngo 1.23.2\n"),
        )
        .expect("go");
        assert_eq!(go.language, Language::Go);
        assert_eq!(go.toolchain_image, "golang:1.23-trixie");
        assert_eq!(go.log_parser, LogParserKind::Go);
        assert_eq!(go.test_cmd, "go test -v -count=1 {scope}");
    }

    #[test]
    fn non_rust_test_scope_runs_suite_for_regression_coverage() {
        assert_eq!(
            non_rust_test_scope(
                Language::Go,
                &["pkg/a/a_test.go".into(), "root_test.go".into()]
            ),
            vec!["./..."]
        );
        assert!(non_rust_test_scope(Language::Python, &["tests/test_a.py".into()]).is_empty());
        assert!(non_rust_test_scope(Language::Node, &["src/a.test.ts".into()]).is_empty());
    }

    #[test]
    fn a_spec_saved_before_memory_mib_reads_the_default() {
        let mut saved = serde_json::to_value(propose("o/r", &["Cargo.toml".into()], None)).unwrap();
        saved.as_object_mut().unwrap().remove("memory_mib");
        let spec: EnvSpec = serde_json::from_value(saved).expect("old spec");
        assert_eq!(spec.memory_mib, DEFAULT_MEMORY_MIB);
    }

    #[test]
    fn script_applies_patches_then_builds_then_tests() {
        let spec = propose("o/r", &["Cargo.toml".into()], None).expect("rust");
        let script = eval_script(&spec, &cargo_scope(&["nasiko-compress".into()]));
        let apply = script.find("model.patch").expect("applies model patch");
        let build = script.find("--no-run").expect("builds");
        let test = script.find("--no-fail-fast").expect("tests");
        assert!(apply < build && build < test);
        assert!(script.contains("cargo test -p nasiko-compress --no-fail-fast"));
        assert_eq!(cargo_scope(&[]), vec!["--workspace"]);
    }
}

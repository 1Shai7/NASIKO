//! Turning test-runner output into one status per test.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Which test runner wrote the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogParserKind {
    Cargo,
    Pytest,
    Jest,
    Vitest,
    Go,
}

impl LogParserKind {
    /// The matching parser's name in SWE-bench (`log_parser` field), so the public grader can
    /// re-check a dataset.
    pub fn swebench_name(self) -> &'static str {
        match self {
            LogParserKind::Cargo => "parse_log_cargo",
            LogParserKind::Pytest => "parse_log_pytest",
            LogParserKind::Jest => "parse_log_jest",
            LogParserKind::Vitest => "parse_log_vitest",
            LogParserKind::Go => "parse_log_go",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestStatus {
    Passed,
    Failed,
    Ignored,
}

/// Test name → status. Names are prefixed with their test binary (`crate::path::test`), since
/// two binaries can hold tests of the same name.
pub type TestResults = BTreeMap<String, TestStatus>;

pub fn parse(kind: LogParserKind, output: &str) -> TestResults {
    match kind {
        LogParserKind::Cargo => parse_cargo(output),
        LogParserKind::Pytest => parse_pytest(output),
        LogParserKind::Jest => parse_jest(output),
        LogParserKind::Vitest => parse_vitest(output),
        LogParserKind::Go => parse_go(output),
    }
}

/// Reads `cargo test` output: `Running … (target/debug/deps/<bin>-<hash>)` or
/// `Doc-tests <crate>` start a binary; `test <name> ... ok|FAILED|ignored` is one result.
fn parse_cargo(output: &str) -> TestResults {
    let mut results = TestResults::new();
    let mut binary = String::new();
    for line in output.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("Running ") {
            binary = binary_name(rest);
        } else if let Some(krate) = line.strip_prefix("Doc-tests ") {
            binary = format!("doc:{}", krate.trim());
        } else if let Some(rest) = line.strip_prefix("test ")
            && let Some((name, verdict)) = rest.rsplit_once(" ... ")
        {
            let status = match verdict.split([',', ' ']).next() {
                Some("ok") => TestStatus::Passed,
                Some("FAILED") => TestStatus::Failed,
                Some("ignored") => TestStatus::Ignored,
                _ => continue,
            };
            results.insert(format!("{binary}::{}", name.trim()), status);
        }
    }
    results
}

/// `unittests src/lib.rs (target/debug/deps/nasiko_compress-1a2b)` → `nasiko_compress`;
/// `tests/it.rs (target/debug/deps/it-9f)` → `it`.
fn binary_name(running: &str) -> String {
    let inside = running
        .rsplit_once('(')
        .map(|(_, r)| r.trim_end_matches(')'))
        .unwrap_or(running);
    let file = inside.rsplit('/').next().unwrap_or(inside);
    match file.rsplit_once('-') {
        Some((name, hash)) if hash.chars().all(|c| c.is_ascii_hexdigit()) => name.to_string(),
        _ => file.to_string(),
    }
}

/// Reads `pytest -v -rA` output: `<nodeid> PASSED|FAILED|SKIPPED|ERROR [ 50%]` and summary
/// lines (`PASSED <nodeid>`, `FAILED <nodeid> - reason`).
fn parse_pytest(output: &str) -> TestResults {
    let mut results = TestResults::new();
    for line in output.lines().map(str::trim) {
        if let Some((status, rest)) = pytest_summary_line(line) {
            let node = rest.split(" - ").next().unwrap_or(rest).trim();
            if node.contains("::") {
                results.insert(node.to_string(), status);
            }
            continue;
        }
        let without_pct = strip_trailing_bracket(line);
        if let Some((node, token)) = without_pct.rsplit_once(' ')
            && let Some(status) = pytest_status(token)
        {
            let node = node.trim();
            if node.contains("::") {
                results.insert(node.to_string(), status);
            }
        }
    }
    results
}

fn pytest_summary_line(line: &str) -> Option<(TestStatus, &str)> {
    for (prefix, status) in [
        ("PASSED ", TestStatus::Passed),
        ("XFAIL ", TestStatus::Passed),
        ("FAILED ", TestStatus::Failed),
        ("ERROR ", TestStatus::Failed),
        ("XPASS ", TestStatus::Failed),
        ("SKIPPED ", TestStatus::Ignored),
    ] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return Some((status, rest));
        }
    }
    None
}

fn pytest_status(token: &str) -> Option<TestStatus> {
    match token.trim() {
        "PASSED" | "XFAIL" => Some(TestStatus::Passed),
        "FAILED" | "ERROR" | "XPASS" => Some(TestStatus::Failed),
        "SKIPPED" => Some(TestStatus::Ignored),
        _ => None,
    }
}

fn strip_trailing_bracket(line: &str) -> &str {
    let trimmed = line.trim_end();
    if trimmed.ends_with(']')
        && let Some((head, tail)) = trimmed.rsplit_once('[')
        && tail.trim_end_matches(']').trim().ends_with('%')
    {
        return head.trim_end();
    }
    trimmed
}

/// Reads `go test -v` output: `--- PASS: TestFoo (0.00s)`, `--- FAIL: ...`, `--- SKIP: ...`.
fn parse_go(output: &str) -> TestResults {
    let mut results = TestResults::new();
    for line in output.lines().map(str::trim) {
        let (status, rest) = if let Some(r) = line.strip_prefix("--- PASS:") {
            (TestStatus::Passed, r)
        } else if let Some(r) = line.strip_prefix("--- FAIL:") {
            (TestStatus::Failed, r)
        } else if let Some(r) = line.strip_prefix("--- SKIP:") {
            (TestStatus::Ignored, r)
        } else {
            continue;
        };
        let name = strip_trailing_parens(rest.trim());
        if !name.is_empty() {
            results.insert(name.to_string(), status);
        }
    }
    results
}

/// Reads `jest --verbose` output: `PASS <file>` / `FAIL <file>` headers and `✓`/`✕`/`○` lines.
fn parse_jest(output: &str) -> TestResults {
    let mut results = TestResults::new();
    let mut current_file = String::new();
    for line in output.lines().map(str::trim) {
        if let Some(rest) = line
            .strip_prefix("PASS ")
            .or_else(|| line.strip_prefix("FAIL "))
        {
            current_file = strip_trailing_parens(rest.trim()).to_string();
            continue;
        }
        let Some((status, rest)) = parse_js_marker(line) else {
            continue;
        };
        let name = rest
            .strip_prefix("skipped ")
            .or_else(|| rest.strip_prefix("todo "))
            .unwrap_or(rest);
        let name = strip_trailing_parens(name.trim());
        if name.is_empty() {
            continue;
        }
        let key = if current_file.is_empty() {
            name.to_string()
        } else {
            format!("{current_file}::{name}")
        };
        results.insert(key, status);
    }
    results
}

/// Reads `vitest run --reporter=verbose` output: `✓ tests/a.test.ts > suite > case 2ms`.
fn parse_vitest(output: &str) -> TestResults {
    let mut results = TestResults::new();
    for line in output.lines().map(str::trim) {
        let Some((status, rest)) = parse_js_marker(line) else {
            continue;
        };
        let name = strip_trailing_duration(strip_trailing_parens(rest.trim()));
        if !name.is_empty() {
            results.insert(name.to_string(), status);
        }
    }
    results
}

fn parse_js_marker(line: &str) -> Option<(TestStatus, &str)> {
    for (marker, status) in [
        ("✓ ", TestStatus::Passed),
        ("√ ", TestStatus::Passed),
        ("✕ ", TestStatus::Failed),
        ("× ", TestStatus::Failed),
        ("○ ", TestStatus::Ignored),
        ("✎ ", TestStatus::Ignored),
        ("↓ ", TestStatus::Ignored),
    ] {
        if let Some(rest) = line.strip_prefix(marker) {
            return Some((status, rest));
        }
    }
    None
}

fn strip_trailing_parens(s: &str) -> &str {
    let trimmed = s.trim_end();
    if trimmed.ends_with(')')
        && let Some((head, _)) = trimmed.rsplit_once(" (")
    {
        return head.trim_end();
    }
    trimmed
}

fn strip_trailing_duration(s: &str) -> &str {
    let trimmed = s.trim_end();
    if let Some((head, tail)) = trimmed.rsplit_once(' ') {
        let is_duration = tail
            .strip_suffix("ms")
            .or_else(|| tail.strip_suffix('s'))
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit() || c == '.'));
        if is_duration {
            return head.trim_end();
        }
    }
    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "   Compiling x v0.1.0
     Running unittests src/lib.rs (target/debug/deps/nasiko_compress-0f1e2d3c)

running 3 tests
test detect::tests::finds_json ... ok
test policy::tests::slow ... ignored, needs network
test text::tests::wraps ... FAILED

     Running tests/it.rs (target/debug/deps/it-abc123)
test detect::tests::finds_json ... ok
   Doc-tests nasiko_compress
test src/lib.rs - compress (line 10) ... ok
";

    #[test]
    fn reads_every_binary_and_status() {
        let r = parse(LogParserKind::Cargo, OUT);
        assert_eq!(
            r.get("nasiko_compress::detect::tests::finds_json"),
            Some(&TestStatus::Passed)
        );
        assert_eq!(
            r.get("nasiko_compress::policy::tests::slow"),
            Some(&TestStatus::Ignored)
        );
        assert_eq!(
            r.get("nasiko_compress::text::tests::wraps"),
            Some(&TestStatus::Failed)
        );
        assert_eq!(
            r.get("it::detect::tests::finds_json"),
            Some(&TestStatus::Passed)
        );
        assert_eq!(
            r.get("doc:nasiko_compress::src/lib.rs - compress (line 10)"),
            Some(&TestStatus::Passed)
        );
        assert_eq!(r.len(), 5);
    }

    #[test]
    fn parses_pytest_verbose_and_summary_output() {
        let out = "\
tests/test_math.py::test_add PASSED                                      [ 33%]
tests/test_math.py::test_div FAILED                                      [ 66%]
tests/test_math.py::test_slow SKIPPED (needs gpu)                        [100%]
=== short test summary info ===
FAILED tests/test_math.py::test_div - ZeroDivisionError: division by zero
";
        let r = parse(LogParserKind::Pytest, out);
        assert_eq!(
            r.get("tests/test_math.py::test_add"),
            Some(&TestStatus::Passed)
        );
        assert_eq!(
            r.get("tests/test_math.py::test_div"),
            Some(&TestStatus::Failed)
        );
        assert_eq!(r.len(), 2);

        let skipped = parse(
            LogParserKind::Pytest,
            "SKIPPED tests/test_math.py::test_slow\nPASSED tests/test_math.py::test_ok\n",
        );
        assert_eq!(
            skipped.get("tests/test_math.py::test_slow"),
            Some(&TestStatus::Ignored)
        );
        assert_eq!(
            skipped.get("tests/test_math.py::test_ok"),
            Some(&TestStatus::Passed)
        );
    }

    #[test]
    fn parses_go_test_verbose_output() {
        let out = "\
=== RUN   TestAdd
--- PASS: TestAdd (0.00s)
=== RUN   TestSub
=== RUN   TestSub/negative
    --- FAIL: TestSub/negative (0.01s)
--- FAIL: TestSub (0.01s)
=== RUN   TestSkip
--- SKIP: TestSkip (0.00s)
";
        let r = parse(LogParserKind::Go, out);
        assert_eq!(r.get("TestAdd"), Some(&TestStatus::Passed));
        assert_eq!(r.get("TestSub/negative"), Some(&TestStatus::Failed));
        assert_eq!(r.get("TestSub"), Some(&TestStatus::Failed));
        assert_eq!(r.get("TestSkip"), Some(&TestStatus::Ignored));
        assert_eq!(r.len(), 4);
    }

    #[test]
    fn parses_jest_and_vitest_output() {
        let jest_out = "\
PASS src/math.test.ts (1.234 s)
  add
    ✓ adds numbers (5 ms)
    ○ skipped handles infinity
FAIL src/div.test.ts
  ✕ divides by zero (12 ms)
";
        let j = parse(LogParserKind::Jest, jest_out);
        assert_eq!(
            j.get("src/math.test.ts::adds numbers"),
            Some(&TestStatus::Passed)
        );
        assert_eq!(
            j.get("src/math.test.ts::handles infinity"),
            Some(&TestStatus::Ignored)
        );
        assert_eq!(
            j.get("src/div.test.ts::divides by zero"),
            Some(&TestStatus::Failed)
        );

        let vitest_out = "\
 ✓ src/math.test.ts > add > adds numbers 3ms
 × src/div.test.ts > divides by zero 11ms
 ↓ src/math.test.ts > slow test
";
        let v = parse(LogParserKind::Vitest, vitest_out);
        assert_eq!(
            v.get("src/math.test.ts > add > adds numbers"),
            Some(&TestStatus::Passed)
        );
        assert_eq!(
            v.get("src/div.test.ts > divides by zero"),
            Some(&TestStatus::Failed)
        );
        assert_eq!(
            v.get("src/math.test.ts > slow test"),
            Some(&TestStatus::Ignored)
        );
    }
}

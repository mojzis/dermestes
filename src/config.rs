//! The constitution's five config keys and nothing else.
//!
//! They live in `[tool.dermestes]` in `./pyproject.toml`, or at the top level
//! of `./dermestes.toml` (a Kotlin repository has no `pyproject.toml`). An
//! unknown key is an error, so a typo never silently widens or narrows what
//! gets reported.

use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::Deserialize;

/// Check ids this build knows. `disable` may only name these.
const CHECK_IDS: &[&str] = &["one-impl", "const-param", "pass-through", "dead-code"];

/// Indexed as evidence, never reported, whatever `exclude` says.
///
/// What an example teaches is the explicit parameter (11 % of const-param
/// findings on feast, 21 % on dlt), yet its calls and value references still
/// show how the code is used (dlt `rest_api_source`).
pub const EVIDENCE_ONLY: &[&str] = &["examples/**", "docs/**", "**/test/resources/**"];

/// Test files when `test-paths` is not set: pytest's layout for Python,
/// Gradle's source sets for Kotlin (`src/test`, `src/androidTest`, ...).
const PYTHON_TESTS: &[&str] = &["tests/**", "test_*.py", "*_test.py", "conftest.py"];
const KOTLIN_TESTS: &[&str] = &["src/test/**", "src/*Test/**", "src/testFixtures/**"];

/// The parsed config, with defaults filled in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Config {
    /// Globs for files never indexed: vendored or broken code.
    pub exclude: Vec<String>,
    /// Globs for files counted as tests, never as targets. `None` means each
    /// language's default layout.
    pub test_paths: Option<Vec<String>>,
    /// Decorators that do not exempt a function from the caller-counting
    /// checks (`functools.cache`); `one-impl` and single-use `pass-through`
    /// do not read it.
    pub ignore_decorators: Vec<String>,
    /// Globs treated as public API: nothing defined there is flagged.
    pub public: Vec<String>,
    /// Check ids to skip.
    pub disable: Vec<String>,
}

#[derive(Deserialize)]
struct Pyproject {
    tool: Option<Tool>,
}

#[derive(Deserialize)]
struct Tool {
    dermestes: Option<Config>,
}

impl Config {
    /// Load from `root/pyproject.toml` or `root/dermestes.toml`. Neither, or
    /// no table, means defaults; an unreadable file, a bad table or both
    /// configuring dermestes is an error.
    pub fn load(root: &Path) -> Result<Self> {
        let read = |name: &str| -> Result<Option<(String, String)>> {
            let path = root.join(name);
            if !path.exists() {
                return Ok(None);
            }
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            Ok(Some((text, format!("invalid {}", path.display()))))
        };
        let pyproject = match read("pyproject.toml")? {
            Some((text, invalid)) => Self::table(&text).context(invalid)?,
            None => None,
        };
        let Some((text, invalid)) = read("dermestes.toml")? else {
            return Ok(pyproject.unwrap_or_default());
        };
        if pyproject.is_some() {
            bail!("both pyproject.toml ([tool.dermestes]) and dermestes.toml configure dermestes; keep one");
        }
        toml::from_str(&text).map_err(anyhow::Error::from).and_then(Self::checked).context(invalid)
    }

    #[cfg(test)]
    fn parse(text: &str) -> Result<Self> {
        Ok(Self::table(text)?.unwrap_or_default())
    }

    /// The `[tool.dermestes]` table of a `pyproject.toml`, if it has one.
    fn table(text: &str) -> Result<Option<Self>> {
        let pyproject: Pyproject = toml::from_str(text)?;
        pyproject.tool.and_then(|tool| tool.dermestes).map(Self::checked).transpose()
    }

    fn checked(self) -> Result<Self> {
        if let Some(unknown) = self.disable.iter().find(|id| !CHECK_IDS.contains(&id.as_str())) {
            bail!("`disable` names unknown check id `{unknown}`");
        }
        Ok(self)
    }

    /// Whether `relative` is test code: never a target, and its usages are
    /// counted apart from production's.
    pub fn is_test(&self, relative: &str) -> bool {
        match &self.test_paths {
            Some(paths) => matches_any(relative, paths),
            None if is_kotlin(relative) => matches_any(relative, KOTLIN_TESTS),
            None => matches_any(relative, PYTHON_TESTS),
        }
    }

    /// Whether the check with this id runs.
    pub fn enabled(&self, id: &str) -> bool {
        !self.disable.iter().any(|disabled| disabled == id)
    }
}

/// Whether `relative` is a Kotlin source file: the index picks its extractor
/// by this.
pub(crate) fn is_kotlin(relative: &str) -> bool {
    Path::new(relative).extension().is_some_and(|ext| ext == "kt")
}

/// Whether `relative` (a `/`-separated path from the root) matches any glob.
///
/// A pattern also matches at any depth, the way `.gitignore` patterns do:
/// `test_*.py` covers `pkg/test_x.py`, `tests/**` covers `svc/tests/a.py`.
pub fn matches_any(relative: &str, patterns: &[impl AsRef<str>]) -> bool {
    patterns.iter().map(AsRef::as_ref).any(|pattern| {
        glob_match::glob_match(pattern, relative)
            || glob_match::glob_match(&format!("**/{pattern}"), relative)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_table_means_defaults() {
        let config = Config::parse("[project]\nname = \"x\"\n").expect("parses");
        assert_eq!(config, Config::default(), "no table, no changes");
    }

    #[test]
    fn keys_are_kebab_case_and_override_defaults() {
        let config = Config::parse("[tool.dermestes]\ntest-paths = [\"spec/**\"]\n").expect("ok");
        assert_eq!(
            config.test_paths,
            Some(vec!["spec/**".to_owned()]),
            "override replaces the default list"
        );
        assert!(config.is_test("spec/a.py") && !config.is_test("tests/a.py"), "for Python");
        assert!(config.is_test("spec/A.kt") && !config.is_test("src/test/A.kt"), "and Kotlin");
    }

    #[test]
    fn examples_are_never_reported_whatever_exclude_says() {
        assert!(Config::default().exclude.is_empty(), "nothing is dropped from the index");
        let config = Config::parse("[tool.dermestes]\nexclude = [\"gen/**\"]\n").expect("ok");
        assert_eq!(config.exclude, vec!["gen/**"], "only what was asked for");
        assert!(matches_any("examples/demo.py", EVIDENCE_ONLY), "examples");
        assert!(matches_any("site/docs/conf.py", EVIDENCE_ONLY), "docs at any depth");
        assert!(matches_any("pkg/test/resources/case.py", EVIDENCE_ONLY), "test resources");
        assert!(!matches_any("pkg/core.py", EVIDENCE_ONLY), "library code");
    }

    #[test]
    fn unknown_key_is_an_error() {
        let err = Config::parse("[tool.dermestes]\nverbose = true\n").expect_err("rejected");
        assert!(format!("{err:#}").contains("verbose"), "names the key: {err:#}");
    }

    #[test]
    fn disable_rejects_unknown_ids() {
        assert!(Config::parse("[tool.dermestes]\ndisable = [\"one-imp\"]\n").is_err(), "typo");
        let config = Config::parse("[tool.dermestes]\ndisable = [\"one-impl\"]\n").expect("ok");
        assert!(!config.enabled("one-impl"), "disabled");
    }

    #[test]
    fn globs_match_at_any_depth() {
        let tests = PYTHON_TESTS;
        assert!(matches_any("test_a.py", tests), "root-level test file");
        assert!(matches_any("pkg/test_a.py", tests), "nested test file");
        assert!(matches_any("tests/unit/a.py", tests), "tests dir");
        assert!(matches_any("svc/tests/a.py", tests), "nested tests dir");
        assert!(matches_any("pkg/conftest.py", tests), "conftest");
        assert!(!matches_any("pkg/testing.py", tests), "not a test");
        assert!(!matches_any("contests/a.py", tests), "no partial dir match");
    }

    #[test]
    fn default_test_paths_follow_the_language() {
        let config = Config::default();
        assert!(config.is_test("tests/a.py"), "pytest layout");
        assert!(!config.is_test("tests/A.kt"), "which is not Gradle's");
        assert!(config.is_test("src/test/kotlin/a/ATest.kt"), "root module");
        assert!(config.is_test("app/src/androidTest/kotlin/A.kt"), "any *Test source set");
        assert!(config.is_test("lib/src/testFixtures/kotlin/Fake.kt"), "fixtures");
        assert!(!config.is_test("app/src/main/kotlin/a/Contest.kt"), "production");
        assert!(!config.is_test("src/test/a.py"), "a Python file keeps Python's defaults");
    }

    #[test]
    fn dermestes_toml_holds_the_same_keys_at_top_level() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("dermestes.toml"), "disable = [\"one-impl\"]\n").expect("w");
        assert!(!Config::load(dir.path()).expect("loads").enabled("one-impl"), "read");
        std::fs::write(dir.path().join("pyproject.toml"), "[project]\nname = \"x\"\n").expect("w");
        assert!(Config::load(dir.path()).is_ok(), "a pyproject without our table is no conflict");
        std::fs::write(dir.path().join("pyproject.toml"), "[tool.dermestes]\n").expect("w");
        let err = Config::load(dir.path()).expect_err("both configure dermestes");
        assert!(format!("{err:#}").contains("keep one"), "says what to do: {err:#}");
        std::fs::remove_file(dir.path().join("pyproject.toml")).expect("rm");
        std::fs::write(dir.path().join("dermestes.toml"), "verbose = true\n").expect("w");
        let err = Config::load(dir.path()).expect_err("unknown key");
        assert!(format!("{err:#}").contains("verbose"), "names the key: {err:#}");
    }
}

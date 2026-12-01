//! Find the Python and Kotlin files to index. Copied from biston's walker: gitignore-aware
//! via the `ignore` crate, then filtered by the `exclude` globs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use ignore::WalkBuilder;
use rayon::prelude::*;

use crate::config::matches_any;
use crate::index::words;

/// Larger non-Python files are data, not text that names a function.
const MAX_TEXT: u64 = 2 * 1024 * 1024;

/// A discovered file: its path on disk and its `/`-separated path from the
/// root, which is what output, globs and git diffs all use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePath {
    pub path: PathBuf,
    pub relative: String,
}

/// What the walk found.
#[derive(Debug, Clone, Default)]
pub struct Tree {
    /// Every non-excluded `.py` and `.kt` file, sorted by relative path.
    pub files: Vec<SourcePath>,
    /// Directories holding a `pyproject.toml` (`""` for the root), each a
    /// project whose packages import from there: uv workspace members,
    /// feast's `sdk/python`.
    pub projects: Vec<String>,
    /// `[project.scripts]` and `[project.entry-points.*]` values of every
    /// `pyproject.toml` (`pkg.cli:main`): functions something outside the
    /// repository calls.
    pub entry_points: Vec<String>,
    /// Directories holding a `py.typed` marker, `/`-ended (`""` for the root):
    /// their packages promise an API to callers outside the repository.
    pub typed: Vec<String>,
    /// Every identifier-like word in the other text files (templates,
    /// TOML, YAML, Markdown): a function named there may be used by name.
    pub words: HashSet<String>,
    /// The words of `.java`, `.groovy`, `.scala` and `.kts` files, also in
    /// `words`: other JVM code that may call or implement a Kotlin name.
    pub jvm_words: HashSet<String>,
    /// Directories holding a `build.gradle(.kts)`, `/`-ended, and whether the
    /// build publishes a library (its text has `maven-publish` or
    /// `explicitApi`): public names there may be API.
    pub gradle: Vec<(String, bool)>,
}

impl Tree {
    /// Whether `relative` is in a library module: the nearest ancestor
    /// directory with a Gradle build file publishes one.
    pub fn in_library(&self, relative: &str) -> bool {
        let nearest = self
            .gradle
            .iter()
            .filter(|(dir, _)| relative.starts_with(dir.as_str()))
            .max_by_key(|(dir, _)| dir.len());
        nearest.is_some_and(|(_, library)| *library)
    }
}

/// Walk `root`. Hidden directories (`.venv`, `.tox`) and gitignored files are skipped.
pub fn discover(root: &Path, exclude: &[String]) -> Result<Tree> {
    let mut tree = Tree::default();
    let mut texts = Vec::new();
    for entry in WalkBuilder::new(root).build() {
        let entry = entry.context("error walking directory")?;
        let path = entry.into_path();
        let name = path.file_name().unwrap_or_default();
        let is_source = path.extension().is_some_and(|ext| ext == "py" || ext == "kt");
        if !path.is_file() {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if matches_any(&relative, exclude) {
            continue;
        }
        if is_source {
            tree.files.push(SourcePath { path, relative });
            continue;
        }
        if name == "build.gradle.kts" || name == "build.gradle" {
            let dir = relative.strip_suffix(&*name.to_string_lossy()).unwrap_or_default();
            let library = std::fs::read_to_string(&path)
                .is_ok_and(|text| text.contains("maven-publish") || text.contains("explicitApi"));
            tree.gradle.push((dir.to_owned(), library));
        }
        if name == "py.typed" {
            tree.typed.push(relative.strip_suffix("py.typed").unwrap_or_default().to_owned());
            continue;
        }
        if name == "pyproject.toml" {
            let dir = relative.strip_suffix("pyproject.toml").unwrap_or_default();
            tree.projects.push(dir.to_owned());
            // An unreadable one only loses exemptions; it is noted, like a bad `.py`.
            match std::fs::read_to_string(&path)
                .map_err(anyhow::Error::from)
                .and_then(|text| entry_points(&text).with_context(|| format!("invalid {relative}")))
            {
                Ok(found) => tree.entry_points.extend(found),
                Err(err) => eprintln!("dermestes: skipped entry points: {err:#}"),
            }
        }
        texts.push(path);
    }
    let union = |mut a: HashSet<String>, b| {
        a.extend(b);
        a
    };
    let (jvm, other): (Vec<&PathBuf>, Vec<&PathBuf>) = texts.iter().partition(|path| {
        let ext = path.extension().and_then(|ext| ext.to_str());
        matches!(ext, Some("java" | "groovy" | "scala" | "kts"))
    });
    tree.jvm_words = jvm.into_par_iter().fold(HashSet::new, add_words).reduce(HashSet::new, union);
    tree.words = other.into_par_iter().fold(HashSet::new, add_words).reduce(HashSet::new, union);
    tree.words.extend(tree.jvm_words.iter().cloned());
    tree.files.sort_by(|a, b| a.relative.cmp(&b.relative));
    tree.projects.sort();
    tree.typed.sort();
    Ok(tree)
}

/// The words of `path` if it is a small UTF-8 text file; anything else adds none.
#[allow(clippy::ptr_arg, reason = "the item type of the partitioned `Vec<&PathBuf>`")]
fn add_words(mut found: HashSet<String>, path: &PathBuf) -> HashSet<String> {
    let small = std::fs::metadata(path).is_ok_and(|meta| meta.len() <= MAX_TEXT);
    let Some(text) = small
        .then(|| std::fs::read(path).ok())
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
    else {
        return found;
    };
    for word in words(&text) {
        if !found.contains(word) {
            found.insert(word.to_owned());
        }
    }
    found
}

/// The values of `[project.scripts]`, `[project.gui-scripts]` and every
/// `[project.entry-points.<group>]` table.
fn entry_points(text: &str) -> Result<Vec<String>> {
    let pyproject: toml::Table = toml::from_str(text)?;
    let Some(project) = pyproject.get("project").and_then(toml::Value::as_table) else {
        return Ok(Vec::new());
    };
    let groups = ["scripts", "gui-scripts"].into_iter().filter_map(|key| project.get(key));
    let plugins = project
        .get("entry-points")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(|groups| groups.values());
    Ok(groups
        .chain(plugins)
        .filter_map(toml::Value::as_table)
        .flat_map(|table| table.values())
        .filter_map(toml::Value::as_str)
        .map(str::to_owned)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relatives(root: &Path, exclude: &[String]) -> Vec<String> {
        discover(root, exclude)
            .expect("walks")
            .files
            .into_iter()
            .map(|file| file.relative)
            .collect()
    }

    #[test]
    fn finds_python_files_sorted_and_excludes() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("pkg/migrations")).expect("mkdir");
        for file in ["z.py", "a.py", "notes.txt", "pkg/m.py", "pkg/migrations/0001.py"] {
            std::fs::write(dir.path().join(file), "").expect("write");
        }
        assert_eq!(
            relatives(dir.path(), &["migrations/**".to_owned()]),
            vec!["a.py", "pkg/m.py", "z.py"],
            "sorted, .py only, exclude applies at any depth"
        );
    }

    #[test]
    fn kotlin_is_source_and_other_jvm_files_are_words() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("lib/src")).expect("mkdir");
        for (file, text) in [
            ("A.kt", "fun kotlinName() = 1"),
            ("B.java", "class B { void javaName() {} }"),
            ("build.gradle.kts", "plugins { application }"),
            ("lib/build.gradle.kts", "plugins { `maven-publish` }"),
            ("lib/src/C.kt", ""),
            ("notes.md", "prose"),
        ] {
            std::fs::write(dir.path().join(file), text).expect("write");
        }
        let tree = discover(dir.path(), &[]).expect("walks");
        let files: Vec<&str> = tree.files.iter().map(|file| file.relative.as_str()).collect();
        assert_eq!(files, vec!["A.kt", "lib/src/C.kt"], ".kt is source; .java and .kts are text");
        assert!(tree.jvm_words.contains("javaName") && tree.words.contains("javaName"), "java");
        assert!(tree.jvm_words.contains("application"), "a .kts script is JVM code");
        assert!(tree.words.contains("prose") && !tree.jvm_words.contains("prose"), "markdown");
        assert!(!tree.words.contains("kotlinName"), "source is indexed, not read as words");
        assert!(tree.in_library("lib/src/C.kt"), "nearest build file publishes");
        assert!(!tree.in_library("A.kt"), "the root build is an application");
    }

    #[test]
    fn records_project_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("members/api")).expect("mkdir");
        std::fs::write(dir.path().join("pyproject.toml"), "").expect("write");
        std::fs::write(dir.path().join("members/api/pyproject.toml"), "").expect("write");
        let tree = discover(dir.path(), &[]).expect("walks");
        assert_eq!(tree.projects, vec!["", "members/api/"], "root and member, as prefixes");
    }

    #[test]
    fn reads_scripts_and_entry_points() {
        let text = "[project]\nname = \"x\"\n[project.scripts]\nda = \"esl.cli:da\"\n\
                    [project.entry-points.\"x.plugins\"]\ncsv = \"x.csv:Plugin\"\n";
        let found = entry_points(text).expect("parses");
        assert_eq!(found, vec!["esl.cli:da", "x.csv:Plugin"], "both tables");
        assert!(entry_points("[tool.x]\n").expect("parses").is_empty(), "no [project]");
    }

    #[test]
    fn skips_hidden_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join(".venv/site")).expect("mkdir");
        std::fs::write(dir.path().join(".venv/site/lib.py"), "").expect("write");
        std::fs::write(dir.path().join("main.py"), "").expect("write");
        assert_eq!(relatives(dir.path(), &[]), vec!["main.py"], "virtualenvs are not source");
    }
}

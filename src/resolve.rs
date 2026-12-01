//! Syntactic import resolution.
//!
//! A dotted expression becomes a class, function or constant in the index, a
//! well-known marker (`ABC`, `Protocol`, ...), or `Unknown`. `Unknown` is the
//! precision fence: nothing that depends on an unknown edge is ever flagged.

use std::collections::{HashMap, HashSet};

use crate::calls::FnId;
use crate::index::{Binding, ClassId, Index, Symbol};

/// Re-exports are followed at most this deep, which also stops import cycles.
const MAX_HOPS: usize = 16;

/// What a name or dotted expression refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Class(ClassId),
    Function(FnId),
    /// A module constant: its file and name are its identity.
    Constant(usize, String),
    Module(String),
    /// `abc.ABC`
    Abc,
    /// `abc.ABCMeta`
    AbcMeta,
    /// `typing.Protocol` or `typing_extensions.Protocol`
    Protocol,
    /// `object` or `typing.Generic`: adds nothing to a hierarchy.
    Object,
    /// A name looked up in a module that is not in the repository: unknown,
    /// but it cannot be any repository definition.
    External,
    Unknown,
}

pub struct Resolver<'a> {
    index: &'a Index,
    /// Module name to file; `None` when two files claim the same name.
    modules: HashMap<&'a str, Option<usize>>,
    /// Every proper dotted prefix of a module name: the namespace packages.
    namespaces: HashSet<&'a str>,
    /// Every proper dotted suffix of a module name (`jira.api` of
    /// `scripts.jira.api`): what the module is imported as when its parent
    /// directory is on `sys.path`.
    suffixes: HashSet<&'a str>,
    /// Kotlin: each package's top-level names, merged over its files, with
    /// the file that declares the name; `None` when two declare it.
    packages: HashMap<&'a str, HashMap<&'a str, Option<usize>>>,
}

impl<'a> Resolver<'a> {
    pub fn new(index: &'a Index) -> Self {
        let mut modules = HashMap::new();
        for (file, info) in index.files.iter().enumerate() {
            for module in &info.modules {
                modules
                    .entry(module.as_str())
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(file));
            }
        }
        let namespaces = modules
            .keys()
            .flat_map(|name| name.match_indices('.').map(|(end, _)| &name[..end]))
            .collect();
        let suffixes = modules
            .keys()
            .flat_map(|name| name.match_indices('.').map(|(dot, _)| &name[dot + 1..]))
            .collect();
        let mut packages: HashMap<&str, HashMap<&str, Option<usize>>> = HashMap::new();
        for (file, info) in index.files.iter().enumerate() {
            let Some(package) = &info.package else { continue };
            let names = packages.entry(package).or_default();
            for name in info.top.keys() {
                names.entry(name).and_modify(|slot| *slot = None).or_insert(Some(file));
            }
        }
        Self { index, modules, namespaces, suffixes, packages }
    }

    /// `name` among the top-level names of Kotlin `package`: `None` when the
    /// package does not declare it.
    fn in_package(&self, package: &str, name: &str) -> Option<Target> {
        let declared = self.packages.get(package)?.get(name)?;
        Some(declared.and_then(|file| self.top(file, name)).unwrap_or(Target::Unknown))
    }

    /// Whether `file`'s own Kotlin package declares `name`, in any file.
    pub fn package_declares(&self, file: usize, name: &str) -> bool {
        let package = self.index.files[file].package.as_deref();
        package.is_some_and(|package| self.in_package(package, name).is_some())
    }

    /// Kotlin `a.b.f`, fully qualified: `f` of repository package `a.b`.
    /// `None` when `parts` is not a repository package.
    pub fn qualified(&self, parts: &[String], name: &str) -> Option<Target> {
        let package = parts.join(".");
        self.packages.contains_key(package.as_str()).then(|| self.symbol(&package, name, 0))
    }

    /// Resolve `parts` (e.g. `["core", "sinks", "Sink"]`) in `file`'s module scope.
    pub fn dotted(&self, file: usize, parts: &[String]) -> Target {
        let Some((head, rest)) = parts.split_first() else { return Target::Unknown };
        rest.iter().fold(self.local(file, head), |target, part| self.member(target, part))
    }

    /// The file that is `module`, when exactly one is.
    pub fn module_file(&self, module: &str) -> Option<usize> {
        self.modules.get(module).copied().flatten()
    }

    /// `target.name`, where only a module's attributes are followed.
    pub fn member(&self, target: Target, name: &str) -> Target {
        match target {
            Target::Module(module) => self.symbol(&module, name, 0),
            Target::External => Target::External,
            _ => Target::Unknown,
        }
    }

    /// What an import binding refers to.
    pub fn binding(&self, binding: &Binding) -> Target {
        self.follow(binding, 0)
    }

    /// `name` in `file`'s module scope.
    pub fn local(&self, file: usize, name: &str) -> Target {
        if let Some(target) = self.top(file, name) {
            return target;
        }
        match self.index.files[file].bindings.get(name) {
            Some(binding) => self.follow(binding, 0),
            None if name == "object" => Target::Object,
            None => {
                let package = self.index.files[file].package.as_deref();
                package.and_then(|p| self.in_package(p, name)).unwrap_or(Target::Unknown)
            }
        }
    }

    /// A module-level definition of `name` in `file`, if there is one.
    fn top(&self, file: usize, name: &str) -> Option<Target> {
        Some(match self.index.files[file].top.get(name)? {
            Some(Symbol::Class(id)) => Target::Class(*id),
            Some(Symbol::Function(id)) => Target::Function(*id),
            Some(Symbol::Constant) => Target::Constant(file, name.to_owned()),
            None => Target::Unknown,
        })
    }

    fn follow(&self, binding: &Binding, hops: usize) -> Target {
        match binding {
            Binding::Module(module) => Target::Module(module.clone()),
            Binding::Symbol { module, name } => self.symbol(module, name, hops),
            Binding::Unknown => Target::Unknown,
        }
    }

    /// `name` looked up as an attribute of `module`.
    fn symbol(&self, module: &str, name: &str, hops: usize) -> Target {
        if hops > MAX_HOPS {
            return Target::Unknown;
        }
        if !self.packages.is_empty() {
            return self.in_package(module, name).unwrap_or_else(|| self.outside(module));
        }
        let submodule = format!("{module}.{name}");
        match self.modules.get(module) {
            Some(Some(file)) => {
                if let Some(target) = self.top(*file, name) {
                    return target;
                }
                if let Some(binding) = self.index.files[*file].bindings.get(name) {
                    return self.follow(binding, hops + 1);
                }
                if self.modules.contains_key(submodule.as_str()) {
                    return Target::Module(submodule);
                }
                Target::Unknown
            }
            Some(None) => Target::Unknown,
            // Not in the repository: a namespace package or a third-party module.
            None if self.modules.contains_key(submodule.as_str()) => Target::Module(submodule),
            None if self.namespaces.contains(module) => Target::Unknown,
            None => match well_known(module, name) {
                // `from jira import api` with `scripts/` on `sys.path` is
                // `scripts.jira.api`: it may be a repository definition.
                Target::External if self.suffixes.contains(module) => Target::Unknown,
                target => target,
            },
        }
    }
}

impl Resolver<'_> {
    /// A Kotlin import path no repository package declares. Under a
    /// repository package it may be a nested class, an `object` member or a
    /// name we do not index, so it is unknown; anywhere else it is external.
    fn outside(&self, path: &str) -> Target {
        let ends = path.match_indices('.').map(|(dot, _)| dot).chain([path.len()]);
        if ends.into_iter().any(|end| self.packages.contains_key(&path[..end])) {
            Target::Unknown
        } else {
            Target::External
        }
    }
}

/// The few names outside the repository that shape a class hierarchy.
fn well_known(module: &str, name: &str) -> Target {
    match (module, name) {
        ("abc", "ABC") => Target::Abc,
        ("abc", "ABCMeta") => Target::AbcMeta,
        ("typing" | "typing_extensions", "Protocol") => Target::Protocol,
        ("typing" | "typing_extensions", "Generic") | ("builtins", "object") => Target::Object,
        _ => Target::External,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::discovery::SourcePath;

    fn index(files: &[(&str, &str)]) -> (tempfile::TempDir, Index) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut paths = Vec::new();
        for (relative, source) in files {
            let path = dir.path().join(relative);
            std::fs::create_dir_all(path.parent().expect("has parent")).expect("mkdir");
            std::fs::write(&path, source).expect("write");
            paths.push(SourcePath { path, relative: (*relative).to_owned() });
        }
        let index = Index::build(&paths, &[], &Config::default());
        (dir, index)
    }

    fn parts(dotted: &str) -> Vec<String> {
        dotted.split('.').map(str::to_owned).collect()
    }

    #[test]
    fn follows_imports_and_reexports() {
        let (_dir, index) = index(&[
            ("pkg/__init__.py", "from .base import Base\n"),
            ("pkg/base.py", "class Base: ...\n"),
            ("app.py", "import pkg\nfrom pkg import Base as B\nimport pkg.base as pb\n"),
        ]);
        let resolver = Resolver::new(&index);
        let app = index.files.iter().position(|f| f.relative == "app.py").expect("app");
        assert_eq!(resolver.dotted(app, &parts("B")), Target::Class(0), "via __init__ re-export");
        assert_eq!(resolver.dotted(app, &parts("pkg.Base")), Target::Class(0), "attribute");
        assert_eq!(resolver.dotted(app, &parts("pkg.base.Base")), Target::Class(0), "submodule");
        assert_eq!(resolver.dotted(app, &parts("pb.Base")), Target::Class(0), "module alias");
        assert_eq!(resolver.dotted(app, &parts("Missing")), Target::Unknown, "undefined");
    }

    #[test]
    fn well_known_names_and_third_party() {
        let (_dir, index) = index(&[(
            "m.py",
            "import abc\nfrom typing import Protocol, Generic\nfrom pydantic import BaseModel\n",
        )]);
        let resolver = Resolver::new(&index);
        assert_eq!(resolver.dotted(0, &parts("abc.ABC")), Target::Abc, "abc.ABC");
        assert_eq!(resolver.dotted(0, &parts("Protocol")), Target::Protocol, "Protocol");
        assert_eq!(resolver.dotted(0, &parts("Generic")), Target::Object, "Generic");
        assert_eq!(resolver.dotted(0, &parts("BaseModel")), Target::External, "third party");
    }

    #[test]
    fn module_on_a_sys_path_dir_is_unknown_not_external() {
        let (_dir, index) = index(&[
            ("scripts/__init__.py", ""),
            ("scripts/jira/__init__.py", ""),
            ("scripts/jira/api.py", "def view(): ...\n"),
            ("pkg/__init__.py", ""),
            ("pkg/typing.py", ""),
            (
                "m.py",
                "from jira import api\nfrom jira.api import view\n\
                 from typing import Protocol\nfrom requests import get\n",
            ),
        ]);
        let resolver = Resolver::new(&index);
        let m = index.files.iter().position(|f| f.relative == "m.py").expect("m");
        assert_eq!(resolver.dotted(m, &parts("api.view")), Target::Unknown, "jira is scripts.jira");
        assert_eq!(resolver.dotted(m, &parts("view")), Target::Unknown, "from the suffix module");
        assert_eq!(resolver.dotted(m, &parts("Protocol")), Target::Protocol, "well-known first");
        assert_eq!(resolver.dotted(m, &parts("get")), Target::External, "no repo module ends so");
    }

    #[test]
    fn import_cycles_terminate() {
        let (_dir, index) = index(&[
            ("a.py", "from b import X\n"),
            ("b.py", "from a import X\n"),
            ("c.py", "from a import X\n"),
        ]);
        let resolver = Resolver::new(&index);
        assert_eq!(resolver.dotted(2, &parts("X")), Target::Unknown, "cycle is unknown");
    }
}
